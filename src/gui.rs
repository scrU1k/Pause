// gui.rs — Pause Minimal Modern Desktop GUI
// Built with eframe / egui for ultra-low footprint, 100% offline desktop management.

use crate::config::{sessions_dir, Config};
use crate::model::{AppKind, RestoreStatus, SessionSnapshot, SnapshotTrigger, VirtualDesktop, WindowEntry};
use crate::restore::RestoreReport;
use crate::store::{self, SessionMeta};
use eframe::egui::{
    self, Color32, CornerRadius, Frame, Margin, RichText, ScrollArea, Stroke, Vec2,
};
use std::path::PathBuf;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tab {
    Snapshots,
    LiveDesktops,
    Settings,
    Privacy,
}

#[allow(dead_code)]
pub enum GuiEvent {
    SnapshotCompleted(Result<(SessionSnapshot, PathBuf), String>),
    RestoreCompleted(Result<RestoreReport, String>),
    LiveRefreshed(Result<(Vec<WindowEntry>, Vec<VirtualDesktop>), String>),
    SessionDeleted(PathBuf),
    SessionsReloaded(Vec<SessionMeta>),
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

    // Config
    config: Config,

    // Background communication
    tokio_handle: tokio::runtime::Handle,
    event_tx: Sender<GuiEvent>,
    event_rx: Receiver<GuiEvent>,
}

impl PauseApp {
    pub fn new(
        _cc: &eframe::CreationContext<'_>,
        tokio_handle: tokio::runtime::Handle,
    ) -> Self {
        let (tx, rx) = channel();
        let sessions = store::list_sessions();
        let config = Config::load();

        // Setup custom dark theme
        Self::apply_theme(&_cc.egui_ctx);

        Self {
            active_tab: Tab::Snapshots,
            sessions,
            selected_session_path: None,
            selected_session: None,
            live_windows: None,
            live_desktops: None,
            is_refreshing_live: false,
            status: None,
            is_capturing: false,
            is_restoring: false,
            config,
            tokio_handle,
            event_tx: tx,
            event_rx: rx,
        }
    }

    fn apply_theme(ctx: &egui::Context) {
        let mut visuals = egui::Visuals::dark();
        visuals.override_text_color = Some(Color32::from_rgb(230, 235, 240));

        // Backgrounds
        visuals.panel_fill = Color32::from_rgb(18, 20, 24);
        visuals.window_fill = Color32::from_rgb(22, 25, 30);
        visuals.faint_bg_color = Color32::from_rgb(28, 32, 40);
        visuals.extreme_bg_color = Color32::from_rgb(14, 16, 20);

        // Widgets
        visuals.widgets.noninteractive.bg_fill = Color32::from_rgb(26, 30, 36);
        visuals.widgets.noninteractive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(42, 48, 58));
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(6);

        visuals.widgets.inactive.bg_fill = Color32::from_rgb(30, 35, 42);
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0, Color32::from_rgb(48, 55, 68));
        visuals.widgets.inactive.corner_radius = CornerRadius::same(6);

        visuals.widgets.hovered.bg_fill = Color32::from_rgb(40, 48, 58);
        visuals.widgets.hovered.bg_stroke = Stroke::new(1.0, Color32::from_rgb(20, 184, 166)); // Teal highlight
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

    fn trigger_snapshot(&mut self) {
        if self.is_capturing {
            return;
        }
        self.is_capturing = true;
        self.set_status(StatusKind::Info, "Capturing active desktop state...");

        let tx = self.event_tx.clone();
        let cfg = self.config.clone();

        self.tokio_handle.spawn(async move {
            let snap = crate::snapshot::capture_all(SnapshotTrigger::Manual).await;
            match store::save_snapshot(&snap, &cfg) {
                Ok(path) => {
                    let _ = tx.send(GuiEvent::SnapshotCompleted(Ok((snap, path))));
                }
                Err(e) => {
                    let _ = tx.send(GuiEvent::SnapshotCompleted(Err(e.to_string())));
                }
            }
        });
    }

    fn trigger_restore(&mut self, path: PathBuf) {
        if self.is_restoring {
            return;
        }
        self.is_restoring = true;
        self.set_status(StatusKind::Info, "Restoring session windows and desktops...");

        let tx = self.event_tx.clone();

        self.tokio_handle.spawn(async move {
            match store::load_session(&path) {
                Ok((mut snap, session_path)) => {
                    let report = crate::restore::restore_session(&mut snap, &session_path).await;
                    let _ = tx.send(GuiEvent::RestoreCompleted(Ok(report)));
                }
                Err(e) => {
                    let _ = tx.send(GuiEvent::RestoreCompleted(Err(e.to_string())));
                }
            }
        });
    }

    fn trigger_live_refresh(&mut self) {
        if self.is_refreshing_live {
            return;
        }
        self.is_refreshing_live = true;
        self.set_status(StatusKind::Info, "Scanning live open windows and desktops...");

        let tx = self.event_tx.clone();

        self.tokio_handle.spawn(async move {
            let desktops = crate::snapshot::desktops::enumerate_virtual_desktops().unwrap_or_default();
            let windows = crate::snapshot::windows::enumerate_windows().unwrap_or_default();
            let _ = tx.send(GuiEvent::LiveRefreshed(Ok((windows, desktops))));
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
                        Ok(report) => {
                            if report.failed.is_empty() {
                                self.set_status(
                                    StatusKind::Success,
                                    format!("Restored all {} application windows successfully!", report.total),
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
                                format!("Discovered {count} active windows on {dcount} virtual desktops"),
                            );
                        }
                        Err(e) => {
                            self.set_status(StatusKind::Error, format!("Live inspect failed: {e}"));
                        }
                    }
                }
                GuiEvent::SessionDeleted(path) => {
                    let _ = std::fs::remove_file(&path);
                    if self.selected_session_path.as_ref() == Some(&path) {
                        self.selected_session_path = None;
                        self.selected_session = None;
                    }
                    self.refresh_sessions();
                    self.set_status(StatusKind::Info, "Session snapshot removed");
                }
                GuiEvent::SessionsReloaded(list) => {
                    self.sessions = list;
                }
            }
        }
    }
}

impl eframe::App for PauseApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.handle_events();

        // Expire status message after 6 seconds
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
                    // Logo & App Name
                    ui.label(RichText::new("⏸").size(22.0).color(Color32::from_rgb(20, 184, 166)));
                    ui.label(RichText::new("Pause").size(20.0).strong().color(Color32::WHITE));

                    ui.label(RichText::new("v0.1.0").size(11.0).color(Color32::from_rgb(120, 130, 145)));

                    // Offline status pill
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
                        // Quick Snapshot Action Button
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

                        // Navigation Tabs
                        ui.add_space(16.0);
                        self.tab_button(ui, Tab::Privacy, "🛡️ Privacy");
                        self.tab_button(ui, Tab::Settings, "⚙️ Settings");
                        self.tab_button(ui, Tab::LiveDesktops, "🪟 Live Desktops");
                        self.tab_button(ui, Tab::Snapshots, "📸 Snapshots");
                    });
                });

                // Status Banner (if present)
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
            .show(ui, |ui| match self.active_tab {
                Tab::Snapshots => self.render_snapshots_tab(ui),
                Tab::LiveDesktops => self.render_live_desktops_tab(ui),
                Tab::Settings => self.render_settings_tab(ui),
                Tab::Privacy => self.render_privacy_tab(ui),
            });
    }
}

impl PauseApp {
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

        // Two columns: Snapshot List on Left, Inspector Detail on Right
        let available_height = ui.available_height();
        let total_width = ui.available_width();
        let list_width = (total_width * 0.45).clamp(320.0, 480.0);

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
                                let is_selected = self.selected_session_path.as_ref() == Some(&meta.path);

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
                                            ui.label(RichText::new(&meta.label).size(14.0).strong());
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
                                            // Restore Button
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

                                            // View Details Button
                                            if ui.button(RichText::new("🔍 Inspect").size(12.0)).clicked() {
                                                inspect_target = Some(meta.path.clone());
                                            }

                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    // Delete Button
                                                    if ui
                                                        .button(
                                                            RichText::new("🗑")
                                                                .size(12.0)
                                                                .color(Color32::from_rgb(239, 68, 68)),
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
                                if let Ok((snap, p)) = store::load_session(&target) {
                                    self.selected_session = Some(snap);
                                    self.selected_session_path = Some(p);
                                }
                            }
                            if let Some(target) = delete_target {
                                let _ = self.event_tx.send(GuiEvent::SessionDeleted(target));
                            }
                        });
                },
            );

            ui.separator();

            // Right panel: Inspect Selected Session
            ui.allocate_ui_with_layout(
                Vec2::new(ui.available_width(), available_height),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    let mut restore_session_path = None;
                    if let Some(snap) = &self.selected_session {
                        ui.horizontal(|ui| {
                            ui.heading(RichText::new("Session Details").size(16.0).strong());
                            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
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
                            });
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
                        // Prompt to select
                        ui.vertical_centered(|ui| {
                            ui.add_space(60.0);
                            ui.label(RichText::new("👈 Select a Snapshot").size(16.0).color(Color32::from_rgb(130, 140, 155)));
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
        // Summary metrics
        ui.horizontal(|ui| {
            self.metric_chip(ui, "Windows", &snap.windows.len().to_string());
            self.metric_chip(ui, "Virtual Desktops", &snap.virtual_desktops.len().to_string());
            let status_str = match &snap.restore_status {
                RestoreStatus::NotRestored => "Ready",
                RestoreStatus::RestoreInProgress => "In Progress",
                RestoreStatus::RestoreComplete => "Restored",
                RestoreStatus::RestorePartial { .. } => "Partial",
            };
            self.metric_chip(ui, "Status", status_str);
        });

        ui.add_space(14.0);

        // Group windows by virtual desktop
        let mut by_desktop: std::collections::HashMap<String, Vec<&WindowEntry>> =
            std::collections::HashMap::new();

        for w in &snap.windows {
            by_desktop
                .entry(w.desktop_id.clone())
                .or_default()
                .push(w);
        }

        // Render each desktop
        for (idx, vd) in snap.virtual_desktops.iter().enumerate() {
            let desktop_name = vd.name.clone().unwrap_or_else(|| format!("Desktop {}", idx + 1));
            let windows = by_desktop.remove(&vd.id).unwrap_or_default();

            Frame::new()
                .fill(Color32::from_rgb(22, 26, 32))
                .stroke(Stroke::new(1.0, Color32::from_rgb(38, 44, 55)))
                .corner_radius(CornerRadius::same(8))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("🪟").size(14.0));
                        ui.label(RichText::new(format!("{desktop_name}")).size(14.0).strong());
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

        // Any windows on unmapped desktops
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
                    ui.label(RichText::new(label).size(11.0).color(Color32::from_rgb(140, 150, 165)));
                    ui.label(RichText::new(value).size(12.0).strong().color(Color32::from_rgb(45, 212, 191)));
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

            ui.label(RichText::new(&w.title).size(12.0).strong());

            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new(format!("{:?}", w.placement))
                        .size(10.0)
                        .color(Color32::from_rgb(110, 120, 135)),
                );
            });
        });

        // Show open file if detected
        if let Some(file) = &w.open_file {
            ui.horizontal(|ui| {
                ui.add_space(20.0);
                ui.label(
                    RichText::new(format!("📄 Open File: {file}"))
                        .size(11.0)
                        .color(Color32::from_rgb(140, 180, 160)),
                );
            });
        }

        // Show browser tab count if present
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
                        let dname = vd.name.clone().unwrap_or_else(|| format!("Desktop {}", idx + 1));
                        let wins = by_desktop.remove(&vd.id).unwrap_or_default();

                        Frame::new()
                            .fill(Color32::from_rgb(24, 28, 35))
                            .stroke(Stroke::new(1.0, Color32::from_rgb(40, 48, 60)))
                            .corner_radius(CornerRadius::same(8))
                            .inner_margin(Margin::symmetric(16, 12))
                            .show(ui, |ui| {
                                ui.horizontal(|ui| {
                                    ui.label(RichText::new("🪟").size(16.0));
                                    ui.label(RichText::new(&dname).size(15.0).strong().color(Color32::WHITE));
                                    ui.label(
                                        RichText::new(format!("GUID: {}", vd.id))
                                            .size(10.0)
                                            .color(Color32::from_rgb(100, 110, 125)),
                                    );
                                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                        ui.label(
                                            RichText::new(format!("{} open windows", wins.len()))
                                                .size(12.0)
                                                .color(Color32::from_rgb(45, 212, 191)),
                                        );
                                    });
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
                                ui.label(RichText::new(format!("Other Desktop: {desktop_id}")).size(14.0).strong());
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

        let mut config_dirty = false;

        Frame::new()
            .fill(Color32::from_rgb(24, 28, 35))
            .stroke(Stroke::new(1.0, Color32::from_rgb(40, 48, 60)))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(20, 16))
            .show(ui, |ui| {
                ui.label(RichText::new("Snapshot Retention Policy").size(15.0).strong());
                ui.add_space(4.0);
                ui.label(
                    RichText::new("Maximum number of snapshots kept. Older sessions are automatically rotated.")
                        .size(12.0)
                        .color(Color32::from_rgb(140, 150, 165)),
                );

                ui.add_space(8.0);
                let prev_max = self.config.max_sessions;
                ui.horizontal(|ui| {
                    ui.add(egui::Slider::new(&mut self.config.max_sessions, 3..=20).text("Max Snapshots"));
                });
                if self.config.max_sessions != prev_max {
                    config_dirty = true;
                }

                ui.add_space(16.0);
                ui.separator();
                ui.add_space(16.0);

                ui.label(RichText::new("Automated Triggers").size(15.0).strong());
                ui.add_space(6.0);

                if ui
                    .checkbox(
                        &mut self.config.capture_on_shutdown,
                        "Auto-capture before Windows Shutdown / Restart (Recommended)",
                    )
                    .changed()
                {
                    config_dirty = true;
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
                    config_dirty = true;
                }
                ui.label(
                    RichText::new("  ⚠️ Sleep is meant to be instant. This adds a delay before entering low-power mode.")
                        .size(11.0)
                        .color(Color32::from_rgb(245, 158, 11)),
                );

                ui.add_space(16.0);
                ui.separator();
                ui.add_space(16.0);

                ui.label(RichText::new("Storage & Directories").size(15.0).strong());
                ui.add_space(8.0);

                ui.horizontal(|ui| {
                    if ui.button("📂 Open Sessions Directory").clicked() {
                        let _ = std::process::Command::new("explorer")
                            .arg(sessions_dir())
                            .spawn();
                    }
                    if ui.button("📂 Open Config Directory").clicked() {
                        let _ = std::process::Command::new("explorer")
                            .arg(crate::config::data_dir())
                            .spawn();
                    }
                });
            });

        if config_dirty {
            let _ = self.config.save();
            self.set_status(StatusKind::Success, "Settings updated and saved");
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
                    ("Local Loopback Only", "Browser tab interrogation talks strictly to 127.0.0.1 (your own browser's local DevTools port)."),
                    ("Transparent Storage", "All snapshots are human-readable JSON files stored strictly under %APPDATA%\\Pause\\sessions\\ on your local drive."),
                    ("No Incognito Tabs", "Incognito / private browser windows are strictly excluded by design for privacy."),
                ];

                for (heading, body) in points {
                    ui.horizontal(|ui| {
                        ui.label(RichText::new("•").size(14.0).color(Color32::from_rgb(20, 184, 166)));
                        ui.label(RichText::new(heading).size(13.0).strong());
                    });
                    ui.horizontal(|ui| {
                        ui.add_space(14.0);
                        ui.label(RichText::new(body).size(12.0).color(Color32::from_rgb(140, 150, 165)));
                    });
                    ui.add_space(6.0);
                }
            });
    }
}

/// Launch the Pause GUI application
pub fn run_gui(tokio_handle: tokio::runtime::Handle) -> eframe::Result {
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
        Box::new(move |cc| Ok(Box::new(PauseApp::new(cc, tokio_handle)))),
    )
}
