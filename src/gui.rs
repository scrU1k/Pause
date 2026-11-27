// gui.rs — Pause Minimal Modern Desktop GUI
// Built with eframe / egui for ultra-low footprint, 100% offline desktop management.

use crate::config::{sessions_dir, sync_launch_at_startup, Config};
use crate::failsafe;
use crate::model::{
    AppKind, RestoreStatus, SessionSnapshot, SnapshotTrigger, VirtualDesktop, WindowEntry,
};
use crate::restore::RestoreReport;
use crate::store::{self, SessionMeta};
use eframe::egui::{
    self, Color32, CornerRadius, Frame, Margin, RichText, ScrollArea, Stroke, Vec2,
};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Snapshots,
    LiveDesktops,
    Settings,
    Privacy,
}

pub enum GuiEvent {
    SnapshotCompleted(Result<(SessionSnapshot, PathBuf), String>),
    RestoreCompleted(Result<(RestoreReport, PathBuf), String>),
    LiveRefreshed(Result<(Vec<WindowEntry>, Vec<VirtualDesktop>), String>),
    SessionLoaded(Result<(SessionSnapshot, PathBuf), String>),
    SessionDeleted(Result<PathBuf, String>),
}

#[derive(Debug, Clone)]
pub enum StatusKind {
    Success,
    Info,
    Warning,
    Error,
}

pub struct PauseApp {
    active_tab: Tab,
    sessions: Vec<SessionMeta>,
    selected_session_path: Option<PathBuf>,
    selected_session: Option<SessionSnapshot>,

    // Live inspect state
    live_windows: Option<Vec<WindowEntry>>,
    live_desktops: Option<Vec<VirtualDesktop>>,
    is_refreshing_live: bool,

    // Status notifications
    status: Option<(StatusKind, String, Instant)>,

    // Async flags
    is_capturing: bool,
    is_restoring: bool,

    // Failsafe recovery
    incomplete_restores: Vec<PathBuf>,

    // Shared config + editable port inputs
    shared_config: Arc<Mutex<Config>>,
    config: Config,
    chrome_port_input: String,
    brave_port_input: String,
    edge_port_input: String,

    // Background communication
    egui_ctx: egui::Context,
    tokio_handle: tokio::runtime::Handle,
    event_tx: Sender<GuiEvent>,
    event_rx: Receiver<GuiEvent>,
}

impl PauseApp {
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        tokio_handle: tokio::runtime::Handle,
        shared_config: Arc<Mutex<Config>>,
        config_warning: Option<String>,
        incomplete_restores: Vec<PathBuf>,
    ) -> Self {
        let (tx, rx) = channel();
        let sessions = store::list_sessions();
        let config = shared_config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        Self::apply_theme(&cc.egui_ctx);

        let chrome_port_input = config
            .browsers
            .chrome_port
            .map(|p| p.to_string())
            .unwrap_or_default();
        let brave_port_input = config
            .browsers
            .brave_port
            .map(|p| p.to_string())
            .unwrap_or_default();
        let edge_port_input = config
            .browsers
            .edge_port
            .map(|p| p.to_string())
            .unwrap_or_default();

        let initial_status = config_warning.map(|w| (StatusKind::Warning, w, Instant::now()));

        Self {
            active_tab: Tab::Snapshots,
            sessions,
            selected_session_path: None,
            selected_session: None,
            live_windows: None,
            live_desktops: None,
            is_refreshing_live: false,
            status: initial_status,
            is_capturing: false,
            is_restoring: false,
            incomplete_restores,
            shared_config,
            config,
            chrome_port_input,
            brave_port_input,
            edge_port_input,
            egui_ctx: cc.egui_ctx.clone(),
            tokio_handle,
            event_tx: tx,
            event_rx: rx,
        }
    }

    fn apply_theme(ctx: &egui::Context) {
        let mut visuals = egui::Visuals::dark();
        visuals.override_text_color = Some(Color32::from_rgb(230, 235, 240));

        visuals.panel_fill = Color32::from_rgb(18, 20, 24);
        visuals.window_fill = Color32::from_rgb(22, 25, 30);
        visuals.faint_bg_color = Color32::from_rgb(28, 32, 40);
        visuals.extreme_bg_color = Color32::from_rgb(14, 16, 20);

        visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(26, 30, 36);
        visuals.widgets.noninteractive.bg_stroke =
            Stroke::new(1.0, Color32::from_rgb(42, 48, 58));
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

        visuals.widgets.inactive.bg_fill = Color32::from_rgb(30, 35, 42);
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(48, 55, 68));
        visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

        visuals.widgets.hovered.bg_fill = Color32::from_rgb(40, 48, 58);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(20, 184, 166));
        visuals.widgets.hovered.corner_radius = CornerRadius::same(6);

        visuals.widgets.active.bg_fill = Color32::from_rgb(20, 184, 166);
        visuals.widgets.active.bg_stroke = Stroke::new(1.0, Color32::from_rgb(45, 212, 191));
        visuals.widgets.active.corner_radius = CornerRadius::same(6);

        visuals.selection.bg_fill = Color32::from_rgb(20, 184, 166);
        visuals.selection.stroke = Stroke::new(1.0, Color32::from_rgb(45, 212, 191));

        ctx.set_visuals(visuals);
    }

    fn set_status(&mut self, kind: StatusKind, msg: impl Into<String>) {
        self.status = Some((kind, msg.into(), Instant::now()));
    }

    fn refresh_sessions(&mut self) {
        self.sessions = store::list_sessions();
    }

    fn persist_config(&mut self, status_msg: &str) {
        self.config.sanitize();
        if let Err(e) = self.config.save() {
            self.set_status(StatusKind::Error, format!("Failed to save config: {e}"));
            return;
        }
        {
            let mut guard = self.shared_config.lock().unwrap_or_else(|e| e.into_inner());
            *guard = self.config.clone();
        }
        self.set_status(StatusKind::Success, status_msg);
    }

    fn trigger_snapshot(&mut self) {
        if self.is_capturing {
            return;
        }
        self.is_capturing = true;
        self.set_status(StatusKind::Info, "Capturing active desktop state...");

        let tx = self.event_tx.clone();
        let cfg = self.config.clone();
        let ctx = self.egui_ctx.clone();

        self.tokio_handle.spawn(async move {
            let snap =
                crate::snapshot::capture_all_with_config(SnapshotTrigger::Manual, &cfg.browsers)
                    .await;
            match store::save_snapshot(&snap, &cfg) {
                Ok(path) => {
                    let _ = tx.send(GuiEvent::SnapshotCompleted(Ok((snap, path))));
                }
                Err(e) => {
                    let _ = tx.send(GuiEvent::SnapshotCompleted(Err(e.to_string())));
                }
            }
            ctx.request_repaint();
        });
    }

    fn trigger_restore(&mut self, path: PathBuf) {
        if self.is_restoring {
            return;
        }
        self.is_restoring = true;
        self.set_status(StatusKind::Info, "Restoring session windows and desktops...");

        let tx = self.event_tx.clone();
        let ctx = self.egui_ctx.clone();

        self.tokio_handle.spawn(async move {
            match store::load_session(&path) {
                Ok((mut snap, session_path)) => {
                    let report = crate::restore::restore_session(&mut snap, &session_path).await;
                    let _ = tx.send(GuiEvent::RestoreCompleted(Ok((report, session_path))));
                }
                Err(e) => {
                    let _ = tx.send(GuiEvent::RestoreCompleted(Err(e.to_string())));
                }
            }
            ctx.request_repaint();
        });
    }

    fn trigger_inspect(&mut self, path: PathBuf) {
        let tx = self.event_tx.clone();
        let ctx = self.egui_ctx.clone();
        self.tokio_handle.spawn(async move {
            let res = store::load_session(&path).map_err(|e| e.to_string());
            let _ = tx.send(GuiEvent::SessionLoaded(res));
            ctx.request_repaint();
        });
    }

    fn trigger_delete(&mut self, path: PathBuf) {
        let tx = self.event_tx.clone();
        let ctx = self.egui_ctx.clone();
        self.tokio_handle.spawn(async move {
            let res = std::fs::remove_file(&path)
                .map(|()| path)
                .map_err(|e| e.to_string());
            let _ = tx.send(GuiEvent::SessionDeleted(res));
            ctx.request_repaint();
        });
    }

    fn trigger_live_refresh(&mut self) {
        if self.is_refreshing_live {
            return;
        }
        self.is_refreshing_live = true;
        self.set_status(StatusKind::Info, "Scanning live open windows and desktops...");

        let tx = self.event_tx.clone();
        let ctx = self.egui_ctx.clone();
        let browser_cfg = self.config.browsers.clone();

        self.tokio_handle.spawn(async move {
            let desktops =
                crate::snapshot::desktops::enumerate_virtual_desktops().unwrap_or_default();
            let res = match crate::snapshot::windows::enumerate_windows() {
                Ok(mut windows) => {
                    for w in &mut windows {
                        crate::snapshot::apps::classify_and_enrich(w);
                    }
                    crate::snapshot::browsers::attach_tabs(&mut windows, &browser_cfg).await;
                    Ok((windows, desktops))
                }
                Err(e) => Err(e.to_string()),
            };
            let _ = tx.send(GuiEvent::LiveRefreshed(res));
            ctx.request_repaint();
        });
    }

    fn handle_events(&mut self) {
        while let Ok(event) = self.event_rx.try_recv() {
            match event {
                GuiEvent::SnapshotCompleted(res) => {
                    self.is_capturing = false;
                    match res {
                        Ok((snap, path)) => {
                            self.set_status(
                                StatusKind::Success,
                                format!(
                                    "Saved snapshot: {} windows across {} virtual desktops",
                                    snap.windows.len(),
                                    snap.virtual_desktops.len()
                                ),
                            );
                            self.refresh_sessions();
                            self.selected_session_path = Some(path);
                            self.selected_session = Some(snap);
                        }
                        Err(e) => {
                            self.set_status(StatusKind::Error, format!("Snapshot failed: {e}"));
                        }
                    }
                }
                GuiEvent::RestoreCompleted(res) => {
                    self.is_restoring = false;
                    match res {
                        Ok((report, restored_path)) => {
                            self.incomplete_restores.retain(|p| p != &restored_path);
                            if self.selected_session_path.as_ref() == Some(&restored_path) {
                                if let Ok((reloaded, _)) = store::load_session(&restored_path) {
                                    self.selected_session = Some(reloaded);
                                }
                            }
                            if report.failed.is_empty() {
                                self.set_status(
                                    StatusKind::Success,
                                    format!(
                                        "Restored all {} application windows successfully!",
                                        report.total
                                    ),
                                );
                            } else {
                                self.set_status(
                                    StatusKind::Warning,
                                    format!(
                                        "Restored {}/{} items. Unverified: {}",
                                        report.succeeded,
                                        report.total,
                                        report.failed.join(", ")
                                    ),
                                );
                            }
                        }
                        Err(e) => {
                            self.set_status(StatusKind::Error, format!("Restore failed: {e}"));
                        }
                    }
                }
                GuiEvent::LiveRefreshed(res) => {
                    self.is_refreshing_live = false;
                    match res {
                        Ok((windows, desktops)) => {
                            let count = windows.len();
                            let dcount = desktops.len();
                            self.live_windows = Some(windows);
                            self.live_desktops = Some(desktops);
                            self.set_status(
                                StatusKind::Success,
                                format!(
                                    "Discovered {count} active windows on {dcount} virtual desktops"
                                ),
                            );
                        }
                        Err(e) => {
                            self.set_status(StatusKind::Error, format!("Live inspect failed: {e}"));
                        }
                    }
                }
                GuiEvent::SessionLoaded(res) => match res {
                    Ok((snap, path)) => {
                        self.selected_session = Some(snap);
                        self.selected_session_path = Some(path);
                    }
                    Err(e) => {
                        self.set_status(StatusKind::Error, format!("Failed to load snapshot: {e}"));
                    }
                },
                GuiEvent::SessionDeleted(res) => match res {
                    Ok(path) => {
                        self.incomplete_restores.retain(|p| p != &path);
                        if self.selected_session_path.as_ref() == Some(&path) {
                            self.selected_session_path = None;
                            self.selected_session = None;
                        }
                        self.refresh_sessions();
                        self.set_status(StatusKind::Info, "Session snapshot removed");
                    }
                    Err(e) => {
                        self.set_status(StatusKind::Error, format!("Delete failed: {e}"));
                    }
                },
            }
        }
    }
}

impl eframe::App for PauseApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_events();

        if let Some((_, _, time)) = &self.status {
            if time.elapsed() > Duration::from_secs(6) {
                self.status = None;
            }
        }

        // Top Navigation & Header
        egui::Panel::top("header_panel")
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(15, 17, 21))
                    .inner_margin(Margin::symmetric(20, 14)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new("⏸")
                            .size(22.0)
                            .color(Color32::from_rgb(20, 184, 166)),
                    );
                    ui.label(
                        RichText::new("Pause")
                            .size(20.0)
                            .strong()
                            .color(Color32::WHITE),
                    );
                    ui.label(
                        RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                            .size(11.0)
                            .color(Color32::from_rgb(120, 130, 145)),
                    );

                    ui.add_space(8.0);
                    Frame::new()
                        .fill(Color32::from_rgb(20, 32, 34))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(20, 184, 166)))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(8, 2))
                        .show(ui, |ui| {
                            ui.label(
                                RichText::new("🔒 100% Offline")
                                    .size(11.0)
                                    .color(Color32::from_rgb(45, 212, 191)),
                            );
                        });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        let btn_text = if self.is_capturing {
                            "⏳ Capturing..."
                        } else {
                            "📸 Snapshot Now"
                        };

                        let btn = egui::Button::new(
                            RichText::new(btn_text)
                                .size(13.0)
                                .strong()
                                .color(Color32::from_rgb(10, 20, 20)),
                        )
                        .fill(if self.is_capturing {
                            Color32::from_rgb(245, 158, 11)
                        } else {
                            Color32::from_rgb(20, 184, 166)
                        })
                        .corner_radius(CornerRadius::same(8));

                        if ui.add_enabled(!self.is_capturing, btn).clicked() {
                            self.trigger_snapshot();
                        }

                        ui.add_space(16.0);
                        self.tab_button(ui, Tab::Privacy, "🛡️ Privacy");
                        self.tab_button(ui, Tab::Settings, "⚙️ Settings");
                        self.tab_button(ui, Tab::LiveDesktops, "🪟 Live Desktops");
                        self.tab_button(ui, Tab::Snapshots, "📸 Snapshots");
                    });
                });

                if let Some((kind, text, _)) = &self.status {
                    ui.add_space(8.0);
                    let (bg, border, text_color, icon) = match kind {
                        StatusKind::Success => (
                            Color32::from_rgb(16, 36, 28),
                            Color32::from_rgb(34, 197, 94),
                            Color32::from_rgb(187, 247, 208),
                            "✅",
                        ),
                        StatusKind::Info => (
                            Color32::from_rgb(16, 32, 44),
                            Color32::from_rgb(14, 165, 233),
                            Color32::from_rgb(186, 230, 253),
                            "ℹ️",
                        ),
                        StatusKind::Warning => (
                            Color32::from_rgb(42, 32, 16),
                            Color32::from_rgb(245, 158, 11),
                            Color32::from_rgb(254, 240, 138),
                            "⚠️",
                        ),
                        StatusKind::Error => (
                            Color32::from_rgb(44, 20, 24),
                            Color32::from_rgb(239, 68, 68),
                            Color32::from_rgb(254, 202, 202),
                            "❌",
                        ),
                    };

                    Frame::new()
                        .fill(bg)
                        .stroke(Stroke::new(1.0, border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.label(RichText::new(icon).size(13.0));
                                ui.label(RichText::new(text).size(12.0).color(text_color));
                            });
                        });
                }
            });

        // Main Content Area
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(18, 20, 24))
                    .inner_margin(Margin::symmetric(24, 16)),
            )
            .show(ui, |ui| {
                self.render_banners(ui);

                match self.active_tab {
                    Tab::Snapshots => self.render_snapshots_tab(ui),
                    Tab::LiveDesktops => self.render_live_desktops_tab(ui),
                    Tab::Settings => self.render_settings_tab(ui),
                    Tab::Privacy => self.render_privacy_tab(ui),
                }
            });
    }
}

impl PauseApp {
    fn render_banners(&mut self, ui: &mut egui::Ui) {
        // First-launch privacy notice banner
        if !self.config.privacy_notice_shown {
            Frame::new()
                .fill(Color32::from_rgb(18, 34, 38))
                .stroke(Stroke::new(1.0, Color32::from_rgb(20, 184, 166)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(
                                "🔒 Privacy Notice: Pause operates 100% offline. Snapshots stay locally in %APPDATA%\\Pause\\sessions\\ and may include window titles, file paths, and non-incognito browser URLs.",
                            )
                            .size(12.0)
                            .color(Color32::from_rgb(190, 235, 230)),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Got it").clicked() {
                                self.config.privacy_notice_shown = true;
                                self.persist_config("Privacy notice acknowledged");
                            }
                        });
                    });
                });
            ui.add_space(10.0);
        }

        // Failsafe incomplete restore banner
        if let Some(latest_incomplete) = self.incomplete_restores.first().cloned() {
            let name = latest_incomplete
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("unknown")
                .to_string();
            Frame::new()
                .fill(Color32::from_rgb(45, 30, 16))
                .stroke(Stroke::new(1.0, Color32::from_rgb(245, 158, 11)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "⚠️ Last restore didn't finish cleanly ({name})."
                            ))
                            .size(12.0)
                            .color(Color32::from_rgb(254, 240, 138)),
                        );
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                            if ui.button("Dismiss").clicked() {
                                match failsafe::dismiss_incomplete_restore(&latest_incomplete) {
                                    Ok(()) => {
                                        self.incomplete_restores.retain(|p| p != &latest_incomplete);
                                        self.set_status(
                                            StatusKind::Info,
                                            "Incomplete restore warning dismissed",
                                        );
                                    }
                                    Err(e) => {
                                        self.set_status(
                                            StatusKind::Error,
                                            format!("Could not dismiss warning: {e}"),
                                        );
                                    }
                                }
                            }
                            if ui
                                .add_enabled(!self.is_restoring, egui::Button::new("▶ Try Again"))
                                .clicked()
                            {
                                self.trigger_restore(latest_incomplete);
                            }
                        });
                    });
                });
            ui.add_space(10.0);
        }
    }

    fn tab_button(&mut self, ui: &mut egui::Ui, tab: Tab, label: &str) {
        let is_active = self.active_tab == tab;
        let text = RichText::new(label).size(13.0).color(if is_active {
            Color32::from_rgb(20, 184, 166)
        } else {
            Color32::from_rgb(160, 170, 185)
        });

        let btn = egui::Button::new(text)
            .fill(if is_active {
                Color32::from_rgb(24, 34, 40)
            } else {
                Color32::TRANSPARENT
            })
            .stroke(if is_active {
                Stroke::new(1.0, Color32::from_rgb(20, 184, 166))
            } else {
                Stroke::NONE
            })
            .corner_radius(CornerRadius::same(6));

        if ui.add(btn).clicked() {
            self.active_tab = tab;
            if tab == Tab::LiveDesktops && self.live_windows.is_none() {
                self.trigger_live_refresh();
            }
        }
    }

    // ─────────────────────────────────────────────────────────────
    // 📸 Snapshots Tab
    // ─────────────────────────────────────────────────────────────
    fn render_snapshots_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Saved Desktop Snapshots").size(18.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if ui.button("🔄 Refresh List").clicked() {
                    self.refresh_sessions();
                    self.set_status(StatusKind::Info, "Refreshed snapshot list");
                }
                ui.label(
                    RichText::new(format!("{} stored snapshots", self.sessions.len()))
                        .size(12.0)
                        .color(Color32::from_rgb(130, 140, 155)),
                );
            });
        });

        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Tip: Save unsaved edits before capturing. Incognito/private tabs are never captured.",
            )
            .size(11.0)
            .color(Color32::from_rgb(130, 140, 155)),
        );
        ui.add_space(10.0);

        if self.sessions.is_empty() {
            Frame::new()
                .fill(Color32::from_rgb(24, 28, 35))
                .stroke(Stroke::new(1.0, Color32::from_rgb(38, 44, 55)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(24, 32))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        ui.label(RichText::new("📸").size(36.0));
                        ui.add_space(8.0);
                        ui.label(
                            RichText::new("No Session Snapshots Yet")
                                .size(16.0)
                                .strong()
                                .color(Color32::WHITE),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Take a snapshot to capture all your open apps, windows, and virtual desktop layouts.",
                            )
                            .size(13.0)
                            .color(Color32::from_rgb(140, 150, 165)),
                        );
                        ui.add_space(14.0);
                        let btn = egui::Button::new(
                            RichText::new("📸 Take First Snapshot")
                                .size(13.0)
                                .color(Color32::BLACK)
                                .strong(),
                        )
                        .fill(Color32::from_rgb(20, 184, 166))
                        .corner_radius(CornerRadius::same(6));

                        if ui.add(btn).clicked() {
                            self.trigger_snapshot();
                        }
                    });
                });
            return;
        }

        let available_height = ui.available_height();
        let total_width = ui.available_width();
        let max_list = (total_width - 260.0).max(180.0);
        let list_width = (total_width * 0.45).min(max_list).clamp(180.0, 480.0);

        ui.horizontal(|ui| {
            // Left list of session cards
            ui.allocate_ui_with_layout(
                Vec2::new(list_width, available_height),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ScrollArea::vertical()
                        .id_salt("sessions_list")
                        .auto_shrink([false; 2])
                        .show(ui, |ui| {
                            let mut delete_target = None;
                            let mut restore_target = None;
                            let mut inspect_target = None;

                            for meta in &self.sessions {
                                let is_selected =
                                    self.selected_session_path.as_ref() == Some(&meta.path);

                                Frame::new()
                                    .fill(if is_selected {
                                        Color32::from_rgb(28, 38, 45)
                                    } else {
                                        Color32::from_rgb(24, 28, 34)
                                    })
                                    .stroke(Stroke::new(
                                        1.0,
                                        if is_selected {
                                            Color32::from_rgb(20, 184, 166)
                                        } else {
                                            Color32::from_rgb(38, 44, 54)
                                        },
                                    ))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(14, 10))
                                    .show(ui, |ui| {
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(&meta.label).size(14.0).strong(),
                                            );
                                        });

                                        ui.add_space(4.0);
                                        ui.horizontal(|ui| {
                                            ui.label(
                                                RichText::new(&meta.filename)
                                                    .size(11.0)
                                                    .color(Color32::from_rgb(120, 130, 145)),
                                            );
                                        });

                                        ui.add_space(8.0);
                                        ui.horizontal(|ui| {
                                            let r_btn = egui::Button::new(
                                                RichText::new("▶ Restore")
                                                    .size(12.0)
                                                    .color(Color32::from_rgb(20, 184, 166))
                                                    .strong(),
                                            )
                                            .fill(Color32::from_rgb(20, 34, 38));

                                            if ui.add_enabled(!self.is_restoring, r_btn).clicked() {
                                                restore_target = Some(meta.path.clone());
                                            }

                                            if ui
                                                .button(RichText::new("🔍 Inspect").size(12.0))
                                                .clicked()
                                            {
                                                inspect_target = Some(meta.path.clone());
                                            }

                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    if ui
                                                        .button(
                                                            RichText::new("🗑")
                                                                .size(12.0)
                                                                .color(Color32::from_rgb(
                                                                    239, 68, 68,
                                                                )),
                                                        )
                                                        .on_hover_text("Delete snapshot")
                                                        .clicked()
                                                    {
                                                        delete_target = Some(meta.path.clone());
                                                    }
                                                },
                                            );
                                        });
                                    });

                                ui.add_space(8.0);
                            }

                            if let Some(target) = restore_target {
                                self.trigger_restore(target);
                            }
                            if let Some(target) = inspect_target {
                                self.trigger_inspect(target);
                            }
                            if let Some(target) = delete_target {
                                self.trigger_delete(target);
                            }
                        });
                },
            );

            ui.separator();

            // Right panel: Inspect Selected Session
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width().max(120.0), available_height),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    let mut restore_session_path = None;
                    if let Some(snap) = &self.selected_session {
                        ui.horizontal(|ui| {
                            ui.heading(RichText::new("Session Details").size(16.0).strong());
                            ui.with_layout(
                                egui::Layout::right_to_left(egui::Align::Center),
                                |ui| {
                                    if let Some(path) = &self.selected_session_path {
                                        let btn = egui::Button::new(
                                            RichText::new("▶ Restore This Session")
                                                .size(13.0)
                                                .strong()
                                                .color(Color32::BLACK),
                                        )
                                        .fill(Color32::from_rgb(20, 184, 166))
                                        .corner_radius(CornerRadius::same(6));

                                        if ui.add_enabled(!self.is_restoring, btn).clicked() {
                                            restore_session_path = Some(path.clone());
                                        }
                                    }
                                },
                            );
                        });

                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "Captured: {} · Trigger: {:?} · Schema v{}",
                                    snap.captured_at.format("%Y-%m-%d %H:%M:%S"),
                                    snap.trigger,
                                    snap.schema_version
                                ))
                                .size(11.0)
                                .color(Color32::from_rgb(140, 150, 165)),
                            );
                        });

                        ui.add_space(10.0);

                        ScrollArea::vertical()
                            .id_salt("snapshot_inspect_scroll")
                            .auto_shrink([false; 2])
                            .show(ui, |ui| {
                                self.render_snapshot_inspector(ui, snap);
                            });
                    } else {
                        ui.vertical_centered(|ui| {
                            ui.add_space(60.0);
                            ui.label(
                                RichText::new("👈 Select a Snapshot")
                                    .size(16.0)
                                    .color(Color32::from_rgb(130, 140, 155)),
                            );
                            ui.add_space(6.0);
                            ui.label(
                                RichText::new("Click 'Inspect' on any session from the list to view its open windows, virtual desktop assignments, and browser tabs.")
                                    .size(12.0)
                                    .color(Color32::from_rgb(100, 110, 125)),
                            );
                        });
                    }

                    if let Some(path) = restore_session_path {
                        self.trigger_restore(path);
                    }
                },
            );
        });
    }

    fn render_snapshot_inspector(&self, ui: &mut egui::Ui, snap: &SessionSnapshot) {
        ui.horizontal(|ui| {
            self.metric_chip(ui, "Windows", &snap.windows.len().to_string());
            self.metric_chip(
                ui,
                "Virtual Desktops",
                &snap.virtual_desktops.len().to_string(),
            );
            let status_str = match &snap.restore_status {
                RestoreStatus::NotRestored => "Ready",
                RestoreStatus::RestoreInProgress => "In Progress",
                RestoreStatus::RestoreComplete => "Restored",
                RestoreStatus::RestorePartial { .. } => "Partial",
            };
            self.metric_chip(ui, "Status", status_str);
        });

        ui.add_space(14.0);

        let mut by_desktop: std::collections::HashMap<String, Vec<&WindowEntry>> =
            std::collections::HashMap::new();

        for w in &snap.windows {
            by_desktop
                .entry(w.desktop_id.clone())
                .or_default()
                .push(w);
        }

        for (idx, vd) in snap.virtual_desktops.iter().enumerate() {
            let desktop_name = vd
                .name
                .clone()
                .unwrap_or_else(|| format!("Desktop {}", idx + 1));
            let windows = by_desktop.remove(&vd.id).unwrap_or_default();

            Frame::new()
                .fill(Color32::from_rgb(22, 26, 32))
                .stroke(Stroke::new(1.0, Color32::from_rgb(38, 44, 55)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("🪟").size(14.0));
                        ui.label(RichText::new(&desktop_name).size(14.0).strong());
                        ui.label(
                            RichText::new(format!("({} windows)", windows.len()))
                                .size(11.0)
                                .color(Color32::from_rgb(130, 140, 155)),
                        );
                    });

                    ui.add_space(6.0);

                    for w in windows {
                        self.render_window_row(ui, w);
                    }
                });

            ui.add_space(8.0);
        }

        for (desktop_id, windows) in by_desktop {
            if windows.is_empty() {
                continue;
            }
            Frame::new()
                .fill(Color32::from_rgb(22, 26, 32))
                .stroke(Stroke::new(1.0, Color32::from_rgb(38, 44, 55)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.label(
                        RichText::new(format!("Other Windows ({desktop_id})"))
                            .size(13.0)
                            .strong(),
                    );
                    ui.add_space(4.0);
                    for w in windows {
                        self.render_window_row(ui, w);
                    }
                });
            ui.add_space(8.0);
        }
    }

    fn metric_chip(&self, ui: &mut egui::Ui, label: &str, value: &str) {
        Frame::new()
            .fill(Color32::from_rgb(26, 30, 38))
            .stroke(Stroke::new(1.0, Color32::from_rgb(42, 48, 60)))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(label)
                            .size(11.0)
                            .color(Color32::from_rgb(140, 150, 165)),
                    );
                    ui.label(
                        RichText::new(value)
                            .size(12.0)
                            .strong()
                            .color(Color32::from_rgb(45, 212, 191)),
                    );
                });
            });
    }

    fn render_window_row(&self, ui: &mut egui::Ui, w: &WindowEntry) {
        ui.horizontal(|ui| {
            let icon = match &w.app_kind {
                AppKind::Browser { flavor, .. } => match flavor {
                    crate::model::BrowserFlavor::Chrome => "🌐 Chrome",
                    crate::model::BrowserFlavor::Brave => "🦁 Brave",
                    crate::model::BrowserFlavor::Edge => "🌐 Edge",
                    _ => "🌐 Browser",
                },
                AppKind::VSCode => "💻 VSCode",
                AppKind::WindowsTerminal => "📟 Terminal",
                AppKind::EditorWithFile => "📝 Editor",
                AppKind::Generic => "🪟 App",
            };

            ui.label(
                RichText::new(icon)
                    .size(11.0)
                    .color(Color32::from_rgb(120, 180, 200)),
            );

            ui.add(egui::Label::new(RichText::new(&w.title).size(12.0).strong()).truncate());

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("{:?}", w.placement))
                        .size(10.0)
                        .color(Color32::from_rgb(110, 120, 135)),
                );
            });
        });

        if let Some(file) = &w.open_file {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("📄 Open File: {file}"))
                            .size(11.0)
                            .color(Color32::from_rgb(140, 180, 160)),
                    )
                    .truncate(),
                );
            });
        }

        if let Some(tabs) = &w.browser_tabs {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label(
                    RichText::new(format!("📑 {} tabs captured via CDP", tabs.len()))
                        .size(11.0)
                        .color(Color32::from_rgb(120, 160, 210)),
                );
            });
        }

        ui.add_space(2.0);
    }

    // ─────────────────────────────────────────────────────────────
    // 🪟 Live Desktops Tab
    // ─────────────────────────────────────────────────────────────
    fn render_live_desktops_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Live Desktop Inspector").size(18.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                let btn_text = if self.is_refreshing_live {
                    "⏳ Scanning..."
                } else {
                    "🔄 Refresh Live State"
                };

                let btn = egui::Button::new(RichText::new(btn_text).size(12.0).strong())
                    .fill(Color32::from_rgb(26, 36, 44))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(20, 184, 166)))
                    .corner_radius(CornerRadius::same(6));

                if ui.add_enabled(!self.is_refreshing_live, btn).clicked() {
                    self.trigger_live_refresh();
                }
            });
        });

        ui.add_space(4.0);
        ui.label(
            RichText::new("Real-time preview of open windows and Windows 11 Task View virtual desktop assignments.")
                .size(12.0)
                .color(Color32::from_rgb(140, 150, 165)),
        );

        ui.add_space(14.0);

        if let (Some(windows), Some(desktops)) = (&self.live_windows, &self.live_desktops) {
            ScrollArea::vertical()
                .id_salt("live_desktops_scroll")
                .auto_shrink([false; 2])
                .show(ui, |ui| {
                    let mut by_desktop: std::collections::HashMap<String, Vec<&WindowEntry>> =
                        std::collections::HashMap::new();

                    for w in windows {
                        by_desktop
                            .entry(w.desktop_id.clone())
                            .or_default()
                            .push(w);
                    }

                    for (idx, vd) in desktops.iter().enumerate() {
                        let dname = vd
                            .name
                            .clone()
                            .unwrap_or_else(|| format!("Desktop {}", idx + 1));
                        let wins = by_desktop.remove(&vd.id).unwrap_or_default();

                        Frame::new()
                            .fill(Color32::from_rgb(24, 28, 35))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(40, 48, 60)))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(16, 12))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("🪟").size(16.0));
                                    ui.label(
                                        RichText::new(&dname)
                                            .size(15.0)
                                            .strong()
                                            .color(Color32::WHITE),
                                    );
                                    ui.label(
                                        RichText::new(format!("GUID: {}", vd.id))
                                            .size(10.0)
                                            .color(Color32::from_rgb(100, 110, 125)),
                                    );
                                    ui.with_layout(
                                        egui::Layout::right_to_left(egui::Align::Center),
                                        |ui| {
                                            ui.label(
                                                RichText::new(format!("{} open windows", wins.len()))
                                                    .size(12.0)
                                                    .color(Color32::from_rgb(45, 212, 191)),
                                            );
                                        },
                                    );
                                });

                                ui.add_space(8.0);

                                for w in wins {
                                    self.render_window_row(ui, w);
                                }
                            });

                        ui.add_space(10.0);
                    }

                    for (desktop_id, wins) in by_desktop {
                        if wins.is_empty() {
                            continue;
                        }
                        Frame::new()
                            .fill(Color32::from_rgb(24, 28, 35))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(40, 48, 60)))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(16, 12))
                            .show(ui, |ui| {
                                ui.label(
                                    RichText::new(format!("Other Desktop: {desktop_id}"))
                                        .size(14.0)
                                        .strong(),
                                );
                                ui.add_space(6.0);
                                for w in wins {
                                    self.render_window_row(ui, w);
                                }
                            });
                        ui.add_space(10.0);
                    }
                });
        } else {
            ui.vertical_centered(|ui| {
                ui.add_space(40.0);
                ui.label(RichText::new("Scanning desktop state...").size(14.0));
            });
        }
    }

    // ─────────────────────────────────────────────────────────────
    // ⚙️ Settings Tab
    // ─────────────────────────────────────────────────────────────
    fn render_settings_tab(&mut self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("Application Settings").size(18.0).strong());
        ui.add_space(14.0);

        let mut should_save = false;

        ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                Frame::new()
                    .fill(Color32::from_rgb(24, 28, 35))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(40, 48, 60)))
                    .corner_radius(CornerRadius::same(8))
                    .inner_margin(Margin::symmetric(20, 16))
                    .show(ui, |ui| {
                        ui.label(RichText::new("Snapshot Retention Policy").size(15.0).strong());
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Maximum number of snapshots kept. Older sessions are automatically rotated.",
                            )
                            .size(12.0)
                            .color(Color32::from_rgb(140, 150, 165)),
                        );

                        ui.add_space(8.0);
                        let slider_resp = ui.add(
                            egui::Slider::new(&mut self.config.max_sessions, 3..=20)
                                .text("Max Snapshots"),
                        );
                        if slider_resp.drag_stopped() || slider_resp.lost_focus() {
                            store::rotate_sessions(&self.config);
                            self.refresh_sessions();
                            should_save = true;
                        }

                        ui.add_space(16.0);
                        ui.separator();
                        ui.add_space(16.0);

                        ui.label(RichText::new("Automated Triggers & Startup").size(15.0).strong());
                        ui.add_space(6.0);

                        if ui
                            .checkbox(
                                &mut self.config.capture_on_shutdown,
                                "Auto-capture before Windows Shutdown / Restart (Recommended)",
                            )
                            .changed()
                        {
                            should_save = true;
                        }
                        ui.label(
                            RichText::new("  Listens for WM_QUERYENDSESSION to preserve desktop state automatically before power-off.")
                                .size(11.0)
                                .color(Color32::from_rgb(120, 130, 145)),
                        );

                        ui.add_space(10.0);

                        if ui
                            .checkbox(
                                &mut self.config.capture_on_sleep,
                                "Auto-capture before Sleep / Hibernate (Not Recommended)",
                            )
                            .changed()
                        {
                            should_save = true;
                        }
                        ui.label(
                            RichText::new("  ⚠️ Sleep is meant to be instant. This adds a delay before entering low-power mode.")
                                .size(11.0)
                                .color(Color32::from_rgb(245, 158, 11)),
                        );

                        ui.add_space(10.0);

                        if ui
                            .checkbox(
                                &mut self.config.launch_at_startup,
                                "Launch Pause tray daemon automatically when Windows starts",
                            )
                            .changed()
                        {
                            if let Err(e) = sync_launch_at_startup(self.config.launch_at_startup) {
                                self.set_status(
                                    StatusKind::Warning,
                                    format!("Saved setting, but startup registry update failed: {e}"),
                                );
                            } else {
                                should_save = true;
                            }
                        }

                        ui.add_space(16.0);
                        ui.separator();
                        ui.add_space(16.0);

                        ui.label(
                            RichText::new("Browser CDP Fixed Ports (Optional)")
                                .size(15.0)
                                .strong(),
                        );
                        ui.add_space(4.0);
                        ui.label(
                            RichText::new(
                                "Leave blank for DevToolsActivePort auto-discovery, or specify a loopback port (e.g. 9222).",
                            )
                            .size(12.0)
                            .color(Color32::from_rgb(140, 150, 165)),
                        );
                        ui.add_space(8.0);

                        ui.horizontal(|ui| {
                            ui.label("Chrome:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.chrome_port_input)
                                    .desired_width(64.0)
                                    .hint_text("auto"),
                            );
                            ui.add_space(12.0);
                            ui.label("Brave:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.brave_port_input)
                                    .desired_width(64.0)
                                    .hint_text("auto"),
                            );
                            ui.add_space(12.0);
                            ui.label("Edge:");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.edge_port_input)
                                    .desired_width(64.0)
                                    .hint_text("auto"),
                            );
                            if ui.button("Apply Ports").clicked() {
                                match (
                                    parse_opt_port(&self.chrome_port_input),
                                    parse_opt_port(&self.brave_port_input),
                                    parse_opt_port(&self.edge_port_input),
                                ) {
                                    (Ok(c), Ok(b), Ok(e)) => {
                                        self.config.browsers.chrome_port = c;
                                        self.config.browsers.brave_port = b;
                                        self.config.browsers.edge_port = e;
                                        should_save = true;
                                    }
                                    _ => {
                                        self.set_status(
                                            StatusKind::Error,
                                            "Invalid port number (must be 1..65535 or blank)",
                                        );
                                    }
                                }
                            }
                        });

                        ui.add_space(16.0);
                        ui.separator();
                        ui.add_space(16.0);

                        ui.label(RichText::new("Storage & Directories").size(15.0).strong());
                        ui.add_space(8.0);

                        ui.horizontal(|ui| {
                            if ui.button("📂 Open Sessions Directory").clicked() {
                                let dir = sessions_dir();
                                let _ = std::fs::create_dir_all(&dir);
                                let _ = std::process::Command::new("explorer").arg(dir).spawn();
                            }
                            if ui.button("📂 Open Config Directory").clicked() {
                                let dir = crate::config::data_dir();
                                let _ = std::fs::create_dir_all(&dir);
                                let _ = std::process::Command::new("explorer").arg(dir).spawn();
                            }
                        });
                    });
            });

        if should_save {
            self.persist_config("Settings updated and saved");
        }
    }

    // ─────────────────────────────────────────────────────────────
    // 🛡️ Privacy & About Tab
    // ─────────────────────────────────────────────────────────────
    fn render_privacy_tab(&self, ui: &mut egui::Ui) {
        ui.heading(RichText::new("Privacy & Offline Guarantee").size(18.0).strong());
        ui.add_space(14.0);

        Frame::new()
            .fill(Color32::from_rgb(20, 28, 34))
            .stroke(Stroke::new(1.0, Color32::from_rgb(20, 184, 166)))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(20, 16))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(RichText::new("🔒").size(24.0));
                    ui.vertical(|ui| {
                        ui.label(
                            RichText::new("Zero Network Connection · 100% Private")
                                .size(15.0)
                                .strong()
                                .color(Color32::from_rgb(45, 212, 191)),
                        );
                        ui.label(
                            RichText::new("Pause operates entirely locally on this computer. It contains no analytics, telemetry, or external connections.")
                                .size(12.0)
                                .color(Color32::from_rgb(180, 220, 215)),
                        );
                    });
                });
            });

        ui.add_space(16.0);

        Frame::new()
            .fill(Color32::from_rgb(24, 28, 35))
            .stroke(Stroke::new(1.0, Color32::from_rgb(40, 48, 60)))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(20, 16))
            .show(ui, |ui| {
                ui.label(RichText::new("How Pause Safeguards Your Data").size(14.0).strong());
                ui.add_space(8.0);

                let points = [
                    ("No Outbound Sockets", "No network requests are ever dispatched to the internet. The Windows app manifest explicitly declares zero internetClient capabilities."),
                    ("Local Loopback Only", "Browser tab interrogation talks strictly to 127.0.0.1 / [::1] (your own browser's local DevTools port)."),
                    ("Transparent Storage", "All snapshots are human-readable JSON files stored strictly under %APPDATA%\\Pause\\sessions\\ on your local drive."),
                    ("No Incognito Tabs", "Incognito / private browser windows are strictly excluded by design for privacy."),
                ];

                for (heading, body) in points {
                    ui.horizontal(|ui| {
                        ui.label(
                            RichText::new("•")
                                .size(14.0)
                                .color(Color32::from_rgb(20, 184, 166)),
                        );
                        ui.label(RichText::new(heading).size(13.0).strong());
                    });
                    ui.horizontal(|ui| {
                        ui.add_space(14.0);
                        ui.label(
                            RichText::new(body)
                                .size(12.0)
                                .color(Color32::from_rgb(140, 150, 165)),
                        );
                    });
                    ui.add_space(6.0);
                }
            });
    }
}

fn parse_opt_port(s: &str) -> Result<Option<u16>, ()> {
    let t = s.trim();
    if t.is_empty() {
        return Ok(None);
    }
    let p = t.parse::<u16>().map_err(|_| ())?;
    if p == 0 {
        return Err(());
    }
    Ok(Some(p))
}

/// Launch the Pause GUI application
pub fn run_gui(
    tokio_handle: tokio::runtime::Handle,
    shared_config: Arc<Mutex<Config>>,
    config_warning: Option<String>,
    incomplete_restores: Vec<PathBuf>,
) -> eframe::Result {
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([940.0, 620.0])
            .with_min_inner_size([760.0, 480.0])
            .with_title("Pause — Windows Session Snapshot"),
        ..Default::default()
    };

    eframe::run_native(
        "Pause",
        native_options,
        Box::new(move |cc| {
            Ok(Box::new(PauseApp::new(
                cc,
                tokio_handle,
                shared_config,
                config_warning,
                incomplete_restores,
            )))
        }),
    )
}
