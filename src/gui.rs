// gui.rs — Pause Minimal Modern Desktop GUI
// Built with eframe / egui for ultra-low footprint, 100% offline desktop management.

use crate::config::{sessions_dir, sync_launch_at_startup, Config};
use crate::failsafe;
use crate::icons::{paint_icon, paint_icon_in_rect, IconKind};
use crate::model::{
    AppKind, BrowserFlavor, RestoreStatus, SessionSnapshot, SnapshotTrigger, VirtualDesktop,
    WindowEntry,
};
use crate::restore::RestoreReport;
use crate::store::{self, SessionMeta};
use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, Frame, Margin, Rect, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, Vec2,
};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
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
    SessionLoaded(u64, Result<(SessionSnapshot, PathBuf), String>),
    SessionDeleted(Result<PathBuf, String>),
}

#[derive(Debug, Clone, Copy)]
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
    inspect_request_seq: u64,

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
        initial_tab: Tab,
    ) -> Self {
        let (tx, rx) = channel();
        let sessions = store::list_sessions();
        let config = shared_config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        Self::apply_fonts(&cc.egui_ctx);
        Self::apply_theme(&cc.egui_ctx);

        // Auto-select the newest session on startup so the Inspector is immediately useful.
        let (selected_session_path, selected_session) = if let Some(first) = sessions.first() {
            match store::load_session(&first.path) {
                Ok((snap, path)) => (Some(path), Some(snap)),
                Err(_) => (None, None),
            }
        } else {
            (None, None)
        };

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
            active_tab: initial_tab,
            sessions,
            selected_session_path,
            selected_session,
            live_windows: None,
            live_desktops: None,
            is_refreshing_live: false,
            status: initial_status,
            is_capturing: false,
            is_restoring: false,
            inspect_request_seq: 0,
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

    fn apply_fonts(ctx: &egui::Context) {
        let mut fonts = egui::FontDefinitions::default();
        let segoe_path = Path::new(r"C:\Windows\Fonts\segoeui.ttf");
        if let Ok(bytes) = std::fs::read(segoe_path) {
            fonts.font_data.insert(
                "segoe_ui".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                list.insert(0, "segoe_ui".to_owned());
            }
        }
        let consola_path = Path::new(r"C:\Windows\Fonts\consola.ttf");
        if let Ok(bytes) = std::fs::read(consola_path) {
            fonts.font_data.insert(
                "consolas".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
                list.insert(0, "consolas".to_owned());
            }
        }
        ctx.set_fonts(fonts);
    }

    fn apply_theme(ctx: &egui::Context) {
        let mut visuals = egui::Visuals::dark();
        visuals.override_text_color = Some(Color32::from_rgb(232, 236, 242));

        visuals.panel_fill = Color32::from_rgb(17, 19, 24);
        visuals.window_fill = Color32::from_rgb(22, 25, 30);
        visuals.faint_bg_color = Color32::from_rgb(28, 32, 40);
        visuals.extreme_bg_color = Color32::from_rgb(13, 15, 19);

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
        self.inspect_request_seq = self.inspect_request_seq.wrapping_add(1);
        let req_seq = self.inspect_request_seq;
        let tx = self.event_tx.clone();
        let ctx = self.egui_ctx.clone();
        self.tokio_handle.spawn(async move {
            let res = store::load_session(&path).map_err(|e| e.to_string());
            let _ = tx.send(GuiEvent::SessionLoaded(req_seq, res));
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
                GuiEvent::SessionLoaded(seq, res) => {
                    if seq == self.inspect_request_seq {
                        match res {
                            Ok((snap, path)) => {
                                self.selected_session = Some(snap);
                                self.selected_session_path = Some(path);
                            }
                            Err(e) => {
                                self.set_status(
                                    StatusKind::Error,
                                    format!("Failed to load snapshot: {e}"),
                                );
                            }
                        }
                    }
                }
                GuiEvent::SessionDeleted(res) => match res {
                    Ok(path) => {
                        self.incomplete_restores.retain(|p| p != &path);
                        let deleted_selected = self.selected_session_path.as_ref() == Some(&path);
                        self.refresh_sessions();
                        if deleted_selected {
                            self.selected_session_path = None;
                            self.selected_session = None;
                            if let Some(first_path) = self.sessions.first().map(|m| m.path.clone()) {
                                self.trigger_inspect(first_path);
                            }
                        }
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
            let elapsed = time.elapsed();
            if elapsed > Duration::from_secs(6) {
                self.status = None;
            } else {
                let remaining = Duration::from_secs_f32((6.05 - elapsed.as_secs_f32()).max(0.05));
                ui.ctx().request_repaint_after(remaining);
            }
        }

        // Top Navigation & Header
        egui::Panel::top("header_panel")
            .frame(
                Frame::new()
                    .fill(Color32::from_rgb(14, 16, 20))
                    .stroke(Stroke::new(1.0, Color32::from_rgb(30, 35, 44)))
                    .inner_margin(Margin::symmetric(20, 12)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    paint_icon(ui, IconKind::PauseLogo, 26.0, Color32::from_rgb(20, 184, 166));
                    ui.add_space(4.0);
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
                        .fill(Color32::from_rgb(18, 30, 32))
                        .stroke(Stroke::new(1.0, Color32::from_rgb(20, 184, 166)))
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(10, 3))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                ui.spacing_mut().item_spacing.x = 5.0;
                                paint_icon(
                                    ui,
                                    IconKind::Lock,
                                    12.0,
                                    Color32::from_rgb(45, 212, 191),
                                );
                                ui.label(
                                    RichText::new("100% Offline")
                                        .size(11.0)
                                        .color(Color32::from_rgb(45, 212, 191)),
                                );
                            });
                        });

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Primary Capture Snapshot button — sized up for instant access
                        let (fill, text_color, label) = if self.is_capturing {
                            (
                                Color32::from_rgb(245, 158, 11),
                                Color32::from_rgb(20, 14, 6),
                                "Capturing...",
                            )
                        } else {
                            (
                                Color32::from_rgb(20, 184, 166),
                                Color32::from_rgb(10, 20, 20),
                                "Capture Snapshot",
                            )
                        };

                        let cap_resp = icon_button(
                            ui,
                            !self.is_capturing,
                            IconButtonStyle {
                                icon: Some(IconKind::Camera),
                                icon_size: 16.0,
                                text: label,
                                text_size: 14.0,
                                strong: true,
                                text_color,
                                fill,
                                hover_fill: Color32::from_rgb(45, 212, 191),
                                stroke: Stroke::NONE,
                                padding: Margin::symmetric(14, 9),
                                min_size: Vec2::new(150.0, 36.0),
                            },
                        );
                        if cap_resp.clicked() {
                            self.trigger_snapshot();
                        }

                        ui.add_space(10.0);
                        self.tab_button(ui, Tab::Privacy, IconKind::Shield, "Privacy");
                        self.tab_button(ui, Tab::Settings, IconKind::Sliders, "Settings");
                        self.tab_button(ui, Tab::LiveDesktops, IconKind::Desktop, "Live Desktops");
                        self.tab_button(ui, Tab::Snapshots, IconKind::Camera, "Snapshots");
                    });
                });

                if let Some((kind, text, _)) = &self.status {
                    ui.add_space(8.0);
                    let (bg, border, text_color, icon) = match kind {
                        StatusKind::Success => (
                            Color32::from_rgb(16, 36, 28),
                            Color32::from_rgb(34, 197, 94),
                            Color32::from_rgb(187, 247, 208),
                            IconKind::Check,
                        ),
                        StatusKind::Info => (
                            Color32::from_rgb(16, 32, 44),
                            Color32::from_rgb(14, 165, 233),
                            Color32::from_rgb(186, 230, 253),
                            IconKind::Info,
                        ),
                        StatusKind::Warning => (
                            Color32::from_rgb(42, 32, 16),
                            Color32::from_rgb(245, 158, 11),
                            Color32::from_rgb(254, 240, 138),
                            IconKind::Warning,
                        ),
                        StatusKind::Error => (
                            Color32::from_rgb(44, 20, 24),
                            Color32::from_rgb(239, 68, 68),
                            Color32::from_rgb(254, 202, 202),
                            IconKind::Error,
                        ),
                    };

                    Frame::new()
                        .fill(bg)
                        .stroke(Stroke::new(1.0, border))
                        .corner_radius(CornerRadius::same(6))
                        .inner_margin(Margin::symmetric(10, 6))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                paint_icon(ui, icon, 14.0, border);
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
        if !self.config.privacy_notice_shown {
            Frame::new()
                .fill(Color32::from_rgb(18, 34, 38))
                .stroke(Stroke::new(1.0, Color32::from_rgb(20, 184, 166)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    egui::Sides::new().shrink_left().show(
                        ui,
                        |ui| {
                            paint_icon(
                                ui,
                                IconKind::Lock,
                                14.0,
                                Color32::from_rgb(45, 212, 191),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(
                                        "Privacy Notice: Pause operates 100% offline. Snapshots stay locally in %APPDATA%\\Pause\\sessions\\ and may include window titles, file paths, and non-incognito browser URLs.",
                                    )
                                    .size(12.0)
                                    .color(Color32::from_rgb(190, 235, 230)),
                                )
                                .wrap(),
                            );
                        },
                        |ui| {
                            if ui.button("Got it").clicked() {
                                self.config.privacy_notice_shown = true;
                                self.persist_config("Privacy notice acknowledged");
                            }
                        },
                    );
                });
            ui.add_space(10.0);
        }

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
                    egui::Sides::new().shrink_left().show(
                        ui,
                        |ui| {
                            paint_icon(
                                ui,
                                IconKind::Warning,
                                14.0,
                                Color32::from_rgb(245, 158, 11),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "Last restore didn't finish cleanly ({name})."
                                ))
                                .size(12.0)
                                .color(Color32::from_rgb(254, 240, 138)),
                            );
                        },
                        |ui| {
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
                            if icon_button(
                                ui,
                                !self.is_restoring,
                                IconButtonStyle {
                                    icon: Some(IconKind::Play),
                                    icon_size: 11.0,
                                    text: "Try Again",
                                    text_size: 12.0,
                                    strong: true,
                                    text_color: Color32::from_rgb(254, 240, 138),
                                    fill: Color32::from_rgb(56, 38, 18),
                                    hover_fill: Color32::from_rgb(72, 48, 22),
                                    stroke: Stroke::new(1.0, Color32::from_rgb(245, 158, 11)),
                                    padding: Margin::symmetric(10, 5),
                                    min_size: Vec2::ZERO,
                                },
                            )
                            .clicked()
                            {
                                self.trigger_restore(latest_incomplete);
                            }
                        },
                    );
                });
            ui.add_space(10.0);
        }
    }

    fn tab_button(&mut self, ui: &mut egui::Ui, tab: Tab, icon: IconKind, label: &str) {
        let is_active = self.active_tab == tab;
        let color = if is_active {
            Color32::from_rgb(45, 212, 191)
        } else {
            Color32::from_rgb(165, 175, 190)
        };

        let resp = icon_button(
            ui,
            true,
            IconButtonStyle {
                icon: Some(icon),
                icon_size: 14.0,
                text: label,
                text_size: 13.0,
                strong: is_active,
                text_color: color,
                fill: if is_active {
                    Color32::from_rgb(22, 34, 40)
                } else {
                    Color32::TRANSPARENT
                },
                hover_fill: Color32::from_rgb(28, 34, 44),
                stroke: if is_active {
                    Stroke::new(1.0, Color32::from_rgb(20, 184, 166))
                } else {
                    Stroke::NONE
                },
                padding: Margin::symmetric(9, 6),
                min_size: Vec2::ZERO,
            },
        );

        if resp.clicked() {
            self.active_tab = tab;
            if tab == Tab::LiveDesktops && self.live_windows.is_none() {
                self.trigger_live_refresh();
            }
        }
    }

    // ─────────────────────────────────────────────────────────────
    // Snapshots Tab
    // ─────────────────────────────────────────────────────────────
    fn render_snapshots_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Saved Desktop Snapshots").size(18.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                if icon_button(
                    ui,
                    true,
                    IconButtonStyle {
                        icon: Some(IconKind::Refresh),
                        icon_size: 13.0,
                        text: "Refresh List",
                        text_size: 12.0,
                        strong: false,
                        text_color: Color32::from_rgb(220, 226, 235),
                        fill: Color32::from_rgb(28, 33, 42),
                        hover_fill: Color32::from_rgb(38, 45, 56),
                        stroke: Stroke::new(1.0, Color32::from_rgb(50, 58, 72)),
                        padding: Margin::symmetric(10, 5),
                        min_size: Vec2::ZERO,
                    },
                )
                .clicked()
                {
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
                "Click any snapshot card to inspect its windows, or save unsaved edits before capturing. Incognito/private tabs are never captured.",
            )
            .size(11.5)
            .color(Color32::from_rgb(130, 140, 155)),
        );
        ui.add_space(12.0);

        if self.sessions.is_empty() {
            Frame::new()
                .fill(Color32::from_rgb(24, 28, 35))
                .stroke(Stroke::new(1.0, Color32::from_rgb(38, 44, 55)))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(24, 36))
                .show(ui, |ui| {
                    ui.vertical_centered(|ui| {
                        paint_icon(ui, IconKind::Camera, 36.0, Color32::from_rgb(20, 184, 166));
                        ui.add_space(10.0);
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
                        ui.add_space(16.0);
                        if icon_button(
                            ui,
                            !self.is_capturing,
                            IconButtonStyle {
                                icon: Some(IconKind::Camera),
                                icon_size: 16.0,
                                text: "Take First Snapshot",
                                text_size: 14.0,
                                strong: true,
                                text_color: Color32::from_rgb(10, 20, 20),
                                fill: Color32::from_rgb(20, 184, 166),
                                hover_fill: Color32::from_rgb(45, 212, 191),
                                stroke: Stroke::NONE,
                                padding: Margin::symmetric(18, 10),
                                min_size: Vec2::new(190.0, 38.0),
                            },
                        )
                        .clicked()
                        {
                            self.trigger_snapshot();
                        }
                    });
                });
            return;
        }

        let available_height = ui.available_height();
        let total_width = ui.available_width();
        let max_list = (total_width - 280.0).max(200.0);
        let list_width = (total_width * 0.42).min(max_list).clamp(220.0, 440.0);

        ui.horizontal(|ui| {
            // Left list of clickable session cards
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
                                let hover_id = ui.make_persistent_id(("card_hover", &meta.filename));
                                let was_hovered =
                                    ui.data(|d| d.get_temp::<bool>(hover_id).unwrap_or(false));

                                let mut child_interacted = false;

                                let frame_resp = Frame::new()
                                    .fill(if is_selected {
                                        Color32::from_rgb(24, 36, 42)
                                    } else if was_hovered {
                                        Color32::from_rgb(28, 33, 41)
                                    } else {
                                        Color32::from_rgb(23, 27, 33)
                                    })
                                    .stroke(Stroke::new(
                                        if is_selected { 1.4 } else { 1.0 },
                                        if is_selected {
                                            Color32::from_rgb(20, 184, 166)
                                        } else if was_hovered {
                                            Color32::from_rgb(64, 78, 96)
                                        } else {
                                            Color32::from_rgb(38, 44, 54)
                                        },
                                    ))
                                    .corner_radius(CornerRadius::same(8))
                                    .inner_margin(Margin::symmetric(14, 11))
                                    .show(ui, |ui| {
                                        egui::Sides::new().shrink_left().show(
                                            ui,
                                            |ui| {
                                                ui.label(
                                                    RichText::new(&meta.timestamp_display)
                                                        .size(13.5)
                                                        .strong()
                                                        .color(Color32::WHITE),
                                                );
                                            },
                                            |ui| {
                                                render_trigger_badge(ui, meta.trigger_name);
                                            },
                                        );

                                        ui.add_space(4.0);
                                        ui.label(
                                            RichText::new(&meta.filename)
                                                .size(11.0)
                                                .color(Color32::from_rgb(118, 128, 145)),
                                        );

                                        ui.add_space(8.0);
                                        ui.horizontal(|ui| {
                                            let r_resp = icon_button(
                                                ui,
                                                !self.is_restoring,
                                                IconButtonStyle {
                                                    icon: Some(IconKind::Play),
                                                    icon_size: 11.0,
                                                    text: "Restore",
                                                    text_size: 12.0,
                                                    strong: true,
                                                    text_color: Color32::from_rgb(45, 212, 191),
                                                    fill: Color32::from_rgb(20, 36, 40),
                                                    hover_fill: Color32::from_rgb(26, 48, 52),
                                                    stroke: Stroke::new(
                                                        1.0,
                                                        Color32::from_rgb(26, 80, 78),
                                                    ),
                                                    padding: Margin::symmetric(10, 4),
                                                    min_size: Vec2::ZERO,
                                                },
                                            );
                                            if r_resp.hovered() || r_resp.clicked() {
                                                child_interacted = true;
                                            }
                                            if r_resp.clicked() {
                                                restore_target = Some(meta.path.clone());
                                            }

                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    let d_resp = icon_button(
                                                        ui,
                                                        true,
                                                        IconButtonStyle {
                                                            icon: Some(IconKind::Trash),
                                                            icon_size: 13.0,
                                                            text: "",
                                                            text_size: 12.0,
                                                            strong: false,
                                                            text_color: Color32::from_rgb(
                                                                239, 100, 100,
                                                            ),
                                                            fill: Color32::from_rgb(36, 24, 28),
                                                            hover_fill: Color32::from_rgb(
                                                                62, 28, 34,
                                                            ),
                                                            stroke: Stroke::new(
                                                                1.0,
                                                                Color32::from_rgb(72, 36, 42),
                                                            ),
                                                            padding: Margin::symmetric(7, 4),
                                                            min_size: Vec2::ZERO,
                                                        },
                                                    )
                                                    .on_hover_text("Delete snapshot");
                                                    if d_resp.hovered() || d_resp.clicked() {
                                                        child_interacted = true;
                                                    }
                                                    if d_resp.clicked() {
                                                        delete_target = Some(meta.path.clone());
                                                    }
                                                },
                                            );
                                        });
                                    });

                                let card_rect = frame_resp.response.rect;
                                let visible_rect = card_rect.intersect(ui.clip_rect());
                                let pointer_in_card =
                                    visible_rect.is_positive() && ui.rect_contains_pointer(visible_rect);
                                let card_hovered = pointer_in_card && !child_interacted;
                                ui.data_mut(|d| d.insert_temp(hover_id, card_hovered));

                                if card_hovered {
                                    ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
                                    if ui.input(|i| i.pointer.primary_clicked()) {
                                        inspect_target = Some(meta.path.clone());
                                    }
                                }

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
                        egui::Sides::new().shrink_left().show(
                            ui,
                            |ui| {
                                ui.vertical(|ui| {
                                    ui.heading(RichText::new("Session Details").size(16.0).strong());
                                    ui.label(
                                        RichText::new(format!(
                                            "Captured: {} · Trigger: {} · Schema v{}",
                                            snap.captured_at.format("%Y-%m-%d %H:%M:%S"),
                                            snap.trigger.label(),
                                            snap.schema_version
                                        ))
                                        .size(11.5)
                                        .color(Color32::from_rgb(140, 150, 165)),
                                    );
                                });
                            },
                            |ui| {
                                if let Some(path) = &self.selected_session_path {
                                    if icon_button(
                                        ui,
                                        !self.is_restoring,
                                        IconButtonStyle {
                                            icon: Some(IconKind::Play),
                                            icon_size: 13.0,
                                            text: if self.is_restoring {
                                                "Restoring..."
                                            } else {
                                                "Restore This Session"
                                            },
                                            text_size: 13.0,
                                            strong: true,
                                            text_color: Color32::from_rgb(10, 20, 20),
                                            fill: Color32::from_rgb(20, 184, 166),
                                            hover_fill: Color32::from_rgb(45, 212, 191),
                                            stroke: Stroke::NONE,
                                            padding: Margin::symmetric(14, 7),
                                            min_size: Vec2::new(155.0, 32.0),
                                        },
                                    )
                                    .clicked()
                                    {
                                        restore_session_path = Some(path.clone());
                                    }
                                }
                            },
                        );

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
                            paint_icon(
                                ui,
                                IconKind::Desktop,
                                32.0,
                                Color32::from_rgb(90, 102, 120),
                            );
                            ui.add_space(8.0);
                            ui.label(
                                RichText::new("Select a Snapshot")
                                    .size(16.0)
                                    .color(Color32::from_rgb(150, 160, 175)),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new("Click any session card on the left to view its open windows, virtual desktop assignments, and browser tabs.")
                                    .size(12.0)
                                    .color(Color32::from_rgb(105, 115, 130)),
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

        ui.add_space(12.0);

        // BTreeMap ensures deterministic iteration order across frames (prevents UI flicker).
        let mut by_desktop: BTreeMap<String, Vec<&WindowEntry>> = BTreeMap::new();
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
                        paint_icon(
                            ui,
                            IconKind::Desktop,
                            14.0,
                            Color32::from_rgb(45, 212, 191),
                        );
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
            let group_label = if desktop_id == "unknown" || desktop_id.starts_with("00000000") {
                "Unassigned / System Windows".to_string()
            } else {
                format!("Other Windows ({desktop_id})")
            };
            Frame::new()
                .fill(Color32::from_rgb(22, 26, 32))
                .stroke(Stroke::new(1.0, Color32::from_rgb(38, 44, 55)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        paint_icon(
                            ui,
                            IconKind::Desktop,
                            14.0,
                            Color32::from_rgb(130, 140, 155),
                        );
                        ui.label(RichText::new(group_label).size(13.0).strong());
                        ui.label(
                            RichText::new(format!("({} windows)", windows.len()))
                                .size(11.0)
                                .color(Color32::from_rgb(130, 140, 155)),
                        );
                    });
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
        let (app_label, badge_bg, badge_fg) = app_badge_style(w);

        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                Frame::new()
                    .fill(badge_bg)
                    .corner_radius(CornerRadius::same(4))
                    .inner_margin(Margin::symmetric(6, 2))
                    .show(ui, |ui| {
                        ui.label(RichText::new(app_label).size(10.5).strong().color(badge_fg));
                    });

                ui.add(
                    egui::Label::new(
                        RichText::new(&w.title)
                            .size(12.5)
                            .color(Color32::from_rgb(225, 230, 238)),
                    )
                    .truncate(),
                );
            },
            |ui| {
                ui.label(
                    RichText::new(format!("{:?}", w.placement))
                        .size(10.5)
                        .color(Color32::from_rgb(115, 125, 140)),
                );
            },
        );

        if let Some(file) = &w.open_file {
            ui.horizontal(|ui| {
                ui.add_space(16.0);
                ui.add(
                    egui::Label::new(
                        RichText::new(format!("Open File: {file}"))
                            .size(11.0)
                            .color(Color32::from_rgb(140, 185, 165)),
                    )
                    .truncate(),
                );
            });
        }

        if let Some(tabs) = &w.browser_tabs {
            ui.horizontal(|ui| {
                ui.add_space(16.0);
                ui.label(
                    RichText::new(format!("{} tabs captured via CDP", tabs.len()))
                        .size(11.0)
                        .color(Color32::from_rgb(120, 165, 215)),
                );
            });
        }

        ui.add_space(3.0);
    }

    // ─────────────────────────────────────────────────────────────
    // Live Desktops Tab
    // ─────────────────────────────────────────────────────────────
    fn render_live_desktops_tab(&mut self, ui: &mut egui::Ui) {
        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                ui.vertical(|ui| {
                    ui.heading(RichText::new("Live Desktop Inspector").size(18.0).strong());
                    ui.label(
                        RichText::new("Real-time preview of open windows and Windows 11 Task View virtual desktop assignments.")
                            .size(12.0)
                            .color(Color32::from_rgb(140, 150, 165)),
                    );
                });
            },
            |ui| {
                if icon_button(
                    ui,
                    !self.is_refreshing_live,
                    IconButtonStyle {
                        icon: Some(IconKind::Refresh),
                        icon_size: 13.0,
                        text: if self.is_refreshing_live {
                            "Scanning..."
                        } else {
                            "Refresh Live State"
                        },
                        text_size: 12.5,
                        strong: true,
                        text_color: Color32::from_rgb(230, 240, 240),
                        fill: Color32::from_rgb(24, 34, 42),
                        hover_fill: Color32::from_rgb(32, 46, 56),
                        stroke: Stroke::new(1.0, Color32::from_rgb(20, 184, 166)),
                        padding: Margin::symmetric(12, 6),
                        min_size: Vec2::ZERO,
                    },
                )
                .clicked()
                {
                    self.trigger_live_refresh();
                }
            },
        );

        ui.add_space(14.0);

        if let (Some(windows), Some(desktops)) = (&self.live_windows, &self.live_desktops) {
            ScrollArea::vertical()
                .id_salt("live_desktops_scroll")
                .auto_shrink([false; 2])
                .show(ui, |ui| {
                    let mut by_desktop: BTreeMap<String, Vec<&WindowEntry>> = BTreeMap::new();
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
                                egui::Sides::new().shrink_left().show(
                                    ui,
                                    |ui| {
                                        paint_icon(
                                            ui,
                                            IconKind::Desktop,
                                            16.0,
                                            Color32::from_rgb(45, 212, 191),
                                        );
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
                                    },
                                    |ui| {
                                        ui.label(
                                            RichText::new(format!("{} open windows", wins.len()))
                                                .size(12.0)
                                                .color(Color32::from_rgb(45, 212, 191)),
                                        );
                                    },
                                );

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
                        let group_label =
                            if desktop_id == "unknown" || desktop_id.starts_with("00000000") {
                                "Unassigned / System Windows".to_string()
                            } else {
                                format!("Other Desktop: {desktop_id}")
                            };
                        Frame::new()
                            .fill(Color32::from_rgb(24, 28, 35))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(40, 48, 60)))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(16, 12))
                            .show(ui, |ui| {
                                ui.label(RichText::new(group_label).size(14.0).strong());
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
    // Settings Tab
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
                        if slider_resp.drag_stopped()
                            || slider_resp.lost_focus()
                            || (slider_resp.changed() && !slider_resp.dragged())
                        {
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
                        ui.horizontal(|ui| {
                            ui.add_space(10.0);
                            paint_icon(
                                ui,
                                IconKind::Warning,
                                12.0,
                                Color32::from_rgb(245, 158, 11),
                            );
                            ui.label(
                                RichText::new("Sleep is meant to be instant. This adds a delay before entering low-power mode.")
                                    .size(11.0)
                                    .color(Color32::from_rgb(245, 158, 11)),
                            );
                        });

                        ui.add_space(10.0);

                        if ui
                            .checkbox(
                                &mut self.config.launch_at_startup,
                                "Launch Pause tray daemon automatically when Windows starts",
                            )
                            .changed()
                        {
                            let reg_res = sync_launch_at_startup(self.config.launch_at_startup);
                            self.persist_config("Settings updated and saved");
                            if let Err(e) = reg_res {
                                self.set_status(
                                    StatusKind::Warning,
                                    format!("Settings saved, but startup registry update failed: {e}"),
                                );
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
                            if icon_button(
                                ui,
                                true,
                                IconButtonStyle {
                                    icon: Some(IconKind::Folder),
                                    icon_size: 13.0,
                                    text: "Open Sessions Directory",
                                    text_size: 12.0,
                                    strong: false,
                                    text_color: Color32::from_rgb(220, 228, 238),
                                    fill: Color32::from_rgb(30, 35, 44),
                                    hover_fill: Color32::from_rgb(40, 46, 58),
                                    stroke: Stroke::new(1.0, Color32::from_rgb(52, 60, 74)),
                                    padding: Margin::symmetric(10, 6),
                                    min_size: Vec2::ZERO,
                                },
                            )
                            .clicked()
                            {
                                let dir = sessions_dir();
                                let _ = std::fs::create_dir_all(&dir);
                                let _ = std::process::Command::new("explorer").arg(dir).spawn();
                            }

                            if icon_button(
                                ui,
                                true,
                                IconButtonStyle {
                                    icon: Some(IconKind::Folder),
                                    icon_size: 13.0,
                                    text: "Open Config Directory",
                                    text_size: 12.0,
                                    strong: false,
                                    text_color: Color32::from_rgb(220, 228, 238),
                                    fill: Color32::from_rgb(30, 35, 44),
                                    hover_fill: Color32::from_rgb(40, 46, 58),
                                    stroke: Stroke::new(1.0, Color32::from_rgb(52, 60, 74)),
                                    padding: Margin::symmetric(10, 6),
                                    min_size: Vec2::ZERO,
                                },
                            )
                            .clicked()
                            {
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
    // Privacy & About Tab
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
                    paint_icon(ui, IconKind::Shield, 26.0, Color32::from_rgb(45, 212, 191));
                    ui.add_space(6.0);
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

struct IconButtonStyle<'a> {
    icon: Option<IconKind>,
    icon_size: f32,
    text: &'a str,
    text_size: f32,
    strong: bool,
    text_color: Color32,
    fill: Color32,
    hover_fill: Color32,
    stroke: Stroke,
    padding: Margin,
    min_size: Vec2,
}

fn icon_button(ui: &mut egui::Ui, enabled: bool, style: IconButtonStyle<'_>) -> egui::Response {
    let font_id = egui::FontId::proportional(style.text_size);
    let galley = if style.text.is_empty() {
        None
    } else {
        let mut rt = RichText::new(style.text)
            .font(font_id)
            .color(if enabled {
                style.text_color
            } else {
                style.text_color.gamma_multiply(0.55)
            });
        if style.strong {
            rt = rt.strong();
        }
        Some(egui::WidgetText::from(rt).into_galley(
            ui,
            Some(egui::TextWrapMode::Extend),
            f32::INFINITY,
            egui::TextStyle::Button,
        ))
    };

    let icon_w = if style.icon.is_some() {
        style.icon_size
    } else {
        0.0
    };
    let gap = if style.icon.is_some() && galley.is_some() {
        6.0
    } else {
        0.0
    };
    let text_w = galley.as_ref().map(|g| g.size().x).unwrap_or(0.0);
    let text_h = galley.as_ref().map(|g| g.size().y).unwrap_or(0.0);

    let content_w = icon_w + gap + text_w;
    let content_h = style.icon_size.max(text_h);
    let desired = Vec2::new(
        (content_w + style.padding.left as f32 + style.padding.right as f32).max(style.min_size.x),
        (content_h + style.padding.top as f32 + style.padding.bottom as f32).max(style.min_size.y),
    );

    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let (rect, resp) = ui.allocate_exact_size(desired, sense);

    if resp.hovered() && enabled {
        ui.ctx().set_cursor_icon(CursorIcon::PointingHand);
    }

    if ui.is_rect_visible(rect) {
        let bg = if !enabled {
            style.fill.gamma_multiply(0.75)
        } else if resp.hovered() {
            style.hover_fill
        } else {
            style.fill
        };
        let painter = ui.painter();
        painter.rect_filled(rect, CornerRadius::same(6), bg);
        if style.stroke != Stroke::NONE {
            painter.rect_stroke(rect, CornerRadius::same(6), style.stroke, StrokeKind::Inside);
        }

        let fg = if enabled {
            style.text_color
        } else {
            style.text_color.gamma_multiply(0.6)
        };

        let start_x = rect.center().x - content_w * 0.5;
        if let Some(icon) = style.icon {
            let icon_rect = Rect::from_center_size(
                egui::Pos2::new(start_x + style.icon_size * 0.5, rect.center().y),
                Vec2::splat(style.icon_size),
            );
            paint_icon_in_rect(painter, icon_rect, icon, fg);
        }
        if let Some(g) = galley {
            let text_pos = egui::Pos2::new(
                start_x + icon_w + gap,
                rect.center().y - g.size().y * 0.5,
            );
            painter.galley(text_pos, g, fg);
        }
    }

    resp
}

fn render_trigger_badge(ui: &mut egui::Ui, trigger_name: &str) {
    let (bg, fg) = match trigger_name {
        "Shutdown" => (Color32::from_rgb(42, 30, 18), Color32::from_rgb(245, 175, 65)),
        "Sleep" => (Color32::from_rgb(24, 30, 48), Color32::from_rgb(125, 165, 245)),
        "Hibernate" => (Color32::from_rgb(20, 36, 46), Color32::from_rgb(100, 210, 235)),
        _ => (Color32::from_rgb(22, 38, 38), Color32::from_rgb(45, 212, 191)),
    };
    Frame::new()
        .fill(bg)
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(trigger_name).size(10.5).strong().color(fg));
        });
}

fn app_badge_style(w: &WindowEntry) -> (&'static str, Color32, Color32) {
    let exe_lower = Path::new(&w.exe_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match &w.app_kind {
        AppKind::Browser { flavor, .. } => match flavor {
            BrowserFlavor::Chrome => ("Chrome", Color32::from_rgb(26, 38, 56), Color32::from_rgb(120, 180, 250)),
            BrowserFlavor::Brave => ("Brave", Color32::from_rgb(52, 28, 22), Color32::from_rgb(251, 146, 80)),
            BrowserFlavor::Edge => ("Edge", Color32::from_rgb(20, 42, 48), Color32::from_rgb(80, 205, 225)),
            BrowserFlavor::Other => ("Browser", Color32::from_rgb(28, 36, 48), Color32::from_rgb(160, 185, 220)),
        },
        AppKind::VSCode => ("VSCode", Color32::from_rgb(22, 38, 58), Color32::from_rgb(96, 175, 250)),
        AppKind::WindowsTerminal => ("Terminal", Color32::from_rgb(32, 34, 42), Color32::from_rgb(200, 210, 225)),
        AppKind::EditorWithFile => ("Editor", Color32::from_rgb(36, 30, 50), Color32::from_rgb(190, 155, 245)),
        AppKind::Generic => match exe_lower.as_str() {
            "firefox.exe" => ("Firefox", Color32::from_rgb(54, 30, 20), Color32::from_rgb(255, 150, 75)),
            "explorer.exe" => ("Explorer", Color32::from_rgb(46, 38, 20), Color32::from_rgb(245, 195, 75)),
            "antigravity.exe" => ("Antigravity", Color32::from_rgb(20, 42, 42), Color32::from_rgb(75, 220, 200)),
            _ => ("App", Color32::from_rgb(32, 36, 44), Color32::from_rgb(165, 178, 198)),
        },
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
    initial_tab: Tab,
) -> eframe::Result {
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 640.0])
            .with_min_inner_size([840.0, 520.0])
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
                initial_tab,
            )))
        }),
    )
}
