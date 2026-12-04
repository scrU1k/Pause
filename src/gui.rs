// gui.rs — Pause Minimal Modern Desktop GUI
// Built with eframe / egui for ultra-low footprint, 100% offline desktop management.

use crate::config::{sessions_dir, sync_launch_at_startup, Config, ConflictPolicy};
use crate::crash::{self, RuntimeSentinel};
use crate::failsafe;
use crate::icons::{paint_icon, paint_icon_in_rect, IconKind};
use crate::model::{
    AppKind, BrowserFlavor, RestoreStatus, SessionSnapshot, SnapshotTrigger, TabCaptureSource,
    VirtualDesktop, WindowEntry,
};
use crate::restore::{self, RestoreOptions, RestoreReport, RunningConflict};
use crate::store::{self, SessionMeta};
use crate::triggers::{parse_hotkey, TriggerHandle};
use eframe::egui::{
    self, Color32, CornerRadius, CursorIcon, Frame, Margin, Rect, RichText, ScrollArea, Sense,
    Stroke, StrokeKind, Vec2,
};
use std::collections::{BTreeMap, HashMap, HashSet};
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PrivacySubTab {
    Overview,
    PrivacyPolicy,
    TermsOfService,
    Limitations,
    License,
}

const KNOWN_LIMITATIONS: &[(&str, &str)] = &[
    (
        "Browser CDP vs Local Session-File Timing",
        "Exact live tabs and YouTube playback timestamps require --remote-debugging-port. Without CDP, Pause reads only the single newest on-disk browser session file (including standard and MSIX/Store Firefox profiles); tabs not yet flushed or profiles without 'Continue where you left off' may yield empty tab lists. Incognito/Private windows are excluded by design.",
    ),
    (
        "Chromium Split Tabs & Tab Groups",
        "Restoring browsers via --new-window preserves separate windows and exact tab order, whereas internal Chromium split-tab panes, tab groups, and non-CDP playback timestamps cannot be reproduced via launch flags.",
    ),
    (
        "Deleted Virtual Desktops (IVirtualDesktopManager)",
        "Public Windows IVirtualDesktopManager COM can move restored windows onto existing virtual desktops, not recreate Task View desktops that were deleted since capture; windows from missing desktops stay on the active desktop.",
    ),
    (
        "Elevated (Administrator) Apps & UIPI",
        "Pause runs as a standard user (asInvoker). Windows User Interface Privilege Isolation (UIPI) prevents non-elevated apps from inspecting command lines or moving windows belonging to Run-as-Administrator processes.",
    ),
    (
        "Shutdown Capture Window (WM_QUERYENDSESSION)",
        "Windows grants applications only a short grace window during shutdown or restart. Forced restarts or sudden power loss can interrupt capture, in which case Pause falls back to the latest dirty-checked auto-checkpoint.",
    ),
    (
        "Unsaved Buffers, UWP Apps & Monitor Changes",
        "Pause restores launched programs, window placements (scaled proportionally if monitor layouts change), virtual desktops, and supported file/URI targets — not unsaved in-memory edits or complex internal UWP panes.",
    ),
];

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
    privacy_subtab: PrivacySubTab,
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

    // Failsafe & crash recovery
    incomplete_restores: Vec<PathBuf>,
    unclean_sentinel: Option<RuntimeSentinel>,
    crash_logs: Vec<PathBuf>,

    // Selective restore + rename/pin + conflict modal
    selected_windows: HashSet<usize>,
    selected_tabs: HashMap<usize, HashSet<usize>>,
    expanded_tab_lists: HashSet<usize>,
    rename_input: String,
    conflict_prompt: Option<ConflictPrompt>,

    // Shared config + editable inputs
    shared_config: Arc<Mutex<Config>>,
    config: Config,
    chrome_port_input: String,
    brave_port_input: String,
    edge_port_input: String,
    hotkey_input: String,
    excluded_exes_input: String,
    trigger_handle: Option<TriggerHandle>,

    // Background communication
    brand_icon: egui::TextureHandle,
    egui_ctx: egui::Context,
    tokio_handle: tokio::runtime::Handle,
    event_tx: Sender<GuiEvent>,
    event_rx: Receiver<GuiEvent>,
}

struct ConflictPrompt {
    session_path: PathBuf,
    options: RestoreOptions,
    conflicts: Vec<RunningConflict>,
}

impl PauseApp {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        cc: &eframe::CreationContext<'_>,
        tokio_handle: tokio::runtime::Handle,
        shared_config: Arc<Mutex<Config>>,
        config_warning: Option<String>,
        incomplete_restores: Vec<PathBuf>,
        unclean_sentinel: Option<RuntimeSentinel>,
        crash_logs: Vec<PathBuf>,
        initial_tab: Tab,
        trigger_handle: Option<TriggerHandle>,
    ) -> Self {
        let (tx, rx) = channel();
        let sessions = store::list_sessions();
        let config = shared_config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone();

        Self::apply_fonts(&cc.egui_ctx);
        Self::apply_theme(&cc.egui_ctx);
        let brand_icon = load_brand_texture(&cc.egui_ctx);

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
        let hotkey_input = config.capture_hotkey.clone();
        let excluded_exes_input = config.excluded_exes.join(", ");

        let initial_status = config_warning.map(|w| (StatusKind::Warning, w, Instant::now()));

        let mut app = Self {
            active_tab: initial_tab,
            privacy_subtab: PrivacySubTab::Overview,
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
            unclean_sentinel,
            crash_logs,
            selected_windows: HashSet::new(),
            selected_tabs: HashMap::new(),
            expanded_tab_lists: HashSet::new(),
            rename_input: String::new(),
            conflict_prompt: None,
            shared_config,
            config,
            chrome_port_input,
            brave_port_input,
            edge_port_input,
            hotkey_input,
            excluded_exes_input,
            trigger_handle,
            brand_icon,
            egui_ctx: cc.egui_ctx.clone(),
            tokio_handle,
            event_tx: tx,
            event_rx: rx,
        };
        app.sync_selection_from_loaded();
        app
    }

    fn sync_selection_from_loaded(&mut self) {
        self.selected_windows.clear();
        self.selected_tabs.clear();
        self.expanded_tab_lists.clear();
        if let Some(snap) = &self.selected_session {
            self.rename_input = snap.name.clone().unwrap_or_default();
            for (idx, w) in snap.windows.iter().enumerate() {
                self.selected_windows.insert(idx);
                if let Some(tabs) = &w.browser_tabs {
                    self.selected_tabs
                        .insert(idx, (0..tabs.len()).collect::<HashSet<_>>());
                }
            }
        } else {
            self.rename_input.clear();
        }
    }

    fn apply_fonts(ctx: &egui::Context) {
        let mut fonts = egui::FontDefinitions::default();

        // Primary UI font: embedded Google Font (Fredoka, SIL OFL-1.1)
        const FREDOKA_REGULAR: &[u8] = include_bytes!("../assets/fonts/Fredoka-Regular.ttf");
        fonts.font_data.insert(
            "fredoka".to_owned(),
            Arc::new(egui::FontData::from_static(FREDOKA_REGULAR)),
        );
        if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
            list.insert(0, "fredoka".to_owned());
        }

        // System fallback for symbols/scripts outside Fredoka's glyph set
        let segoe_path = Path::new(r"C:\Windows\Fonts\segoeui.ttf");
        if let Ok(bytes) = std::fs::read(segoe_path) {
            fonts.font_data.insert(
                "segoe_ui".to_owned(),
                Arc::new(egui::FontData::from_owned(bytes)),
            );
            if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Proportional) {
                list.push("segoe_ui".to_owned());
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
        if let Some(list) = fonts.families.get_mut(&egui::FontFamily::Monospace) {
            list.push("fredoka".to_owned());
        }

        ctx.set_fonts(fonts);
    }

    fn apply_theme(ctx: &egui::Context) {
        let mut visuals = egui::Visuals::dark();
        visuals.override_text_color = Some(Color32::from_rgb(236, 242, 255));

        visuals.panel_fill = Color32::TRANSPARENT;
        visuals.window_fill = Color32::from_rgba_unmultiplied(24, 26, 32, 242);
        visuals.window_stroke = Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 42));
        visuals.window_corner_radius = CornerRadius::same(12);
        visuals.window_shadow = egui::Shadow {
            offset: [0, 10],
            blur: 24,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(0, 0, 0, 165),
        };
        visuals.faint_bg_color = Color32::from_rgba_unmultiplied(255, 255, 255, 10);
        visuals.extreme_bg_color = Color32::from_rgba_unmultiplied(14, 16, 20, 210);

        visuals.widgets.noninteractive.bg_fill = Color32::from_rgba_unmultiplied(255, 255, 255, 14);
        visuals.widgets.noninteractive.bg_stroke =
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 30));
        visuals.widgets.noninteractive.corner_radius = CornerRadius::same(8);

        visuals.widgets.inactive.bg_fill = Color32::from_rgba_unmultiplied(255, 255, 255, 18);
        visuals.widgets.inactive.bg_stroke =
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 38));
        visuals.widgets.inactive.corner_radius = CornerRadius::same(8);

        visuals.widgets.hovered.bg_fill = Color32::from_rgba_unmultiplied(255, 255, 255, 32);
        visuals.widgets.hovered.bg_stroke =
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(125, 211, 252, 155));
        visuals.widgets.hovered.corner_radius = CornerRadius::same(8);

        visuals.widgets.active.bg_fill = Color32::from_rgba_unmultiplied(96, 190, 255, 210);
        visuals.widgets.active.bg_stroke =
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(224, 242, 254, 210));
        visuals.widgets.active.corner_radius = CornerRadius::same(8);

        visuals.selection.bg_fill = Color32::from_rgba_unmultiplied(96, 185, 250, 170);
        visuals.selection.stroke =
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(186, 230, 253, 210));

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
        if let Some(ref th) = self.trigger_handle {
            th.reload_hotkey();
        }
        crate::send_ipc_command("RELOAD_CONFIG");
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
            let snap = crate::snapshot::capture_all_with_config(SnapshotTrigger::Manual, &cfg).await;
            match store::save_snapshot(&snap, &cfg) {
                Ok(path) => {
                    let _ = tx.send(GuiEvent::SnapshotCompleted(Ok((snap, path))));
                    crate::send_ipc_command("REFRESH_MENU");
                }
                Err(e) => {
                    let _ = tx.send(GuiEvent::SnapshotCompleted(Err(e.to_string())));
                }
            }
            ctx.request_repaint();
        });
    }

    fn trigger_restore(&mut self, path: PathBuf) {
        let options = if self.selected_session_path.as_ref() == Some(&path) {
            RestoreOptions {
                selected_windows: Some(self.selected_windows.clone()),
                selected_tabs: self.selected_tabs.clone(),
                conflict_policy: self.config.conflict_policy,
            }
        } else {
            RestoreOptions {
                conflict_policy: self.config.conflict_policy,
                ..Default::default()
            }
        };

        if options.conflict_policy == ConflictPolicy::Ask {
            if let Ok((snap, _)) = store::load_session(&path) {
                let conflicts = restore::detect_running_conflicts(
                    &snap,
                    options.selected_windows.as_ref(),
                );
                if !conflicts.is_empty() {
                    self.conflict_prompt = Some(ConflictPrompt {
                        session_path: path,
                        options,
                        conflicts,
                    });
                    return;
                }
            }
        }

        self.execute_restore(path, options);
    }

    fn execute_restore(&mut self, path: PathBuf, options: RestoreOptions) {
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
                    let report = restore::restore_session_with_options(
                        &mut snap,
                        &session_path,
                        options,
                    )
                    .await;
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
        let cfg = self.config.clone();

        self.tokio_handle.spawn(async move {
            let desktops =
                crate::snapshot::desktops::enumerate_virtual_desktops().unwrap_or_default();
            let res = match crate::snapshot::windows::enumerate_windows() {
                Ok(mut windows) => {
                    windows.retain(|w| !cfg.is_exe_excluded(&w.exe_path));
                    for w in &mut windows {
                        crate::snapshot::apps::classify_and_enrich(w);
                    }
                    crate::snapshot::browsers::attach_tabs(
                        &mut windows,
                        &cfg.browsers,
                        cfg.redact_secrets,
                    )
                    .await;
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
                            self.sync_selection_from_loaded();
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
                                    self.sync_selection_from_loaded();
                                }
                            }
                            if report.failed.is_empty() {
                                let msg = if report.skipped > 0 {
                                    format!(
                                        "Restored {} windows ({} skipped already-running).",
                                        report.succeeded, report.skipped
                                    )
                                } else {
                                    format!(
                                        "Restored all {} application windows successfully!",
                                        report.total
                                    )
                                };
                                self.set_status(StatusKind::Success, msg);
                            } else {
                                self.set_status(
                                    StatusKind::Warning,
                                    format!(
                                        "Restored {}/{} items ({} skipped). Unverified: {}",
                                        report.succeeded,
                                        report.total,
                                        report.skipped,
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
                                self.sync_selection_from_loaded();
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

        // Paint continuous sapphire-violet aurora backdrop behind all frosted glass panels
        paint_glassmorphic_backdrop(ui);

        // Top Navigation & Header (Frosted Charcoal Glass Bar)
        egui::Panel::top("header_panel")
            .frame(
                Frame::new()
                    .fill(Color32::from_rgba_unmultiplied(18, 20, 25, 198))
                    .stroke(Stroke::new(
                        1.0,
                        Color32::from_rgba_unmultiplied(255, 255, 255, 28),
                    ))
                    .inner_margin(Margin::symmetric(20, 12)),
            )
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.add(
                        egui::Image::from_texture(&self.brand_icon)
                            .fit_to_exact_size(Vec2::splat(30.0))
                            .corner_radius(CornerRadius::same(7)),
                    );
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Pause")
                            .size(20.0)
                            .strong()
                            .color(Color32::from_rgb(242, 247, 255)),
                    );
                    ui.label(
                        RichText::new(concat!("v", env!("CARGO_PKG_VERSION")))
                            .size(11.0)
                            .color(Color32::from_rgb(165, 182, 220)),
                    );

                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                        // Primary Capture Snapshot button — frosted icy cyan pill
                        let (fill, hover_fill, text_color, stroke, label) = if self.is_capturing {
                            (
                                Color32::from_rgba_unmultiplied(251, 191, 36, 230),
                                Color32::from_rgba_unmultiplied(252, 211, 77, 240),
                                Color32::from_rgb(24, 15, 6),
                                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 160)),
                                "Capturing...",
                            )
                        } else {
                            (
                                Color32::from_rgba_unmultiplied(112, 204, 255, 232),
                                Color32::from_rgba_unmultiplied(150, 222, 255, 245),
                                Color32::from_rgb(10, 18, 48),
                                Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 175)),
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
                                hover_fill,
                                stroke,
                                padding: Margin::symmetric(14, 9),
                                min_size: Vec2::new(150.0, 36.0),
                            },
                        );
                        if cap_resp.clicked() {
                            self.trigger_snapshot();
                        }

                        ui.add_space(10.0);
                        self.tab_button(ui, Tab::Privacy, IconKind::Shield, "Privacy & Legal");
                        self.tab_button(ui, Tab::Settings, IconKind::Sliders, "Settings");
                        self.tab_button(ui, Tab::LiveDesktops, IconKind::Desktop, "Live Desktops");
                        self.tab_button(ui, Tab::Snapshots, IconKind::Camera, "Snapshots");
                    });
                });

                if let Some((kind, text, _)) = &self.status {
                    ui.add_space(8.0);
                    let (bg, border, text_color, icon) = match kind {
                        StatusKind::Success => (
                            Color32::from_rgba_unmultiplied(16, 56, 52, 175),
                            Color32::from_rgba_unmultiplied(74, 222, 128, 190),
                            Color32::from_rgb(209, 250, 229),
                            IconKind::Check,
                        ),
                        StatusKind::Info => (
                            Color32::from_rgba_unmultiplied(22, 46, 94, 175),
                            Color32::from_rgba_unmultiplied(125, 211, 252, 190),
                            Color32::from_rgb(224, 242, 254),
                            IconKind::Info,
                        ),
                        StatusKind::Warning => (
                            Color32::from_rgba_unmultiplied(64, 42, 20, 180),
                            Color32::from_rgba_unmultiplied(251, 191, 36, 195),
                            Color32::from_rgb(254, 243, 199),
                            IconKind::Warning,
                        ),
                        StatusKind::Error => (
                            Color32::from_rgba_unmultiplied(72, 24, 44, 185),
                            Color32::from_rgba_unmultiplied(251, 113, 133, 205),
                            Color32::from_rgb(255, 228, 230),
                            IconKind::Error,
                        ),
                    };

                    Frame::new()
                        .fill(bg)
                        .stroke(Stroke::new(1.0, border))
                        .corner_radius(CornerRadius::same(8))
                        .inner_margin(Margin::symmetric(12, 7))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                paint_icon(ui, icon, 14.0, border);
                                ui.label(RichText::new(text).size(12.0).color(text_color));
                            });
                        });
                }
            });

        // Main Content Area (Transparent over the glassmorphic mesh)
        egui::CentralPanel::default()
            .frame(
                Frame::new()
                    .fill(Color32::TRANSPARENT)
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

        self.render_conflict_modal(ui);
    }
}

impl PauseApp {
    fn render_banners(&mut self, ui: &mut egui::Ui) {
        if !self.config.privacy_notice_shown {
            Frame::new()
                .fill(Color32::from_rgba_unmultiplied(30, 34, 42, 185))
                .stroke(Stroke::new(
                    1.0,
                    Color32::from_rgba_unmultiplied(165, 200, 230, 95),
                ))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    egui::Sides::new().shrink_left().show(
                        ui,
                        |ui| {
                            paint_icon(
                                ui,
                                IconKind::Lock,
                                14.0,
                                Color32::from_rgb(125, 211, 252),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(
                                        "Privacy Notice: Pause operates 100% offline. Snapshots stay locally in %APPDATA%\\Pause\\sessions\\ and may include window titles, file paths, and non-incognito browser URLs.",
                                    )
                                    .size(12.0)
                                    .color(Color32::from_rgb(215, 232, 255)),
                                )
                                .wrap(),
                            );
                        },
                        |ui| {
                            ui.horizontal(|ui| {
                                if ui.button("Privacy & Legal").clicked() {
                                    self.active_tab = Tab::Privacy;
                                    self.privacy_subtab = PrivacySubTab::PrivacyPolicy;
                                }
                                if ui.button("Got it").clicked() {
                                    self.config.privacy_notice_shown = true;
                                    self.persist_config("Privacy notice acknowledged");
                                }
                            });
                        },
                    );
                });
            ui.add_space(10.0);
        }

        if let Some(ref sentinel) = self.unclean_sentinel {
            let started = sentinel.started_at.format("%d %b %H:%M").to_string();
            Frame::new()
                .fill(Color32::from_rgba_unmultiplied(68, 22, 42, 180))
                .stroke(Stroke::new(
                    1.0,
                    Color32::from_rgba_unmultiplied(251, 113, 133, 175),
                ))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    egui::Sides::new().shrink_left().show(
                        ui,
                        |ui| {
                            paint_icon(
                                ui,
                                IconKind::Error,
                                14.0,
                                Color32::from_rgb(239, 68, 68),
                            );
                            ui.label(
                                RichText::new(format!(
                                    "Unexpected shutdown or crash detected (session started {started}). Recover from your latest checkpoint?"
                                ))
                                .size(12.0)
                                .color(Color32::from_rgb(254, 202, 202)),
                            );
                        },
                        |ui| {
                            if ui.button("Dismiss").clicked() {
                                self.unclean_sentinel = None;
                            }
                            if let Some(ckpt) = store::load_latest_checkpoint_meta() {
                                if ui
                                    .add_enabled(!self.is_restoring, egui::Button::new("Recover Checkpoint"))
                                    .clicked()
                                {
                                    self.unclean_sentinel = None;
                                    self.trigger_restore(ckpt.path);
                                }
                            }
                        },
                    );
                });
            ui.add_space(10.0);
        }

        if let Some(crash_path) = self.crash_logs.first().cloned() {
            let fname = crash_path
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("crash.log")
                .to_string();
            Frame::new()
                .fill(Color32::from_rgba_unmultiplied(60, 38, 22, 175))
                .stroke(Stroke::new(
                    1.0,
                    Color32::from_rgba_unmultiplied(251, 191, 36, 170),
                ))
                .corner_radius(CornerRadius::same(10))
                .inner_margin(Margin::symmetric(14, 10))
                .show(ui, |ui| {
                    egui::Sides::new().shrink_left().show(
                        ui,
                        |ui| {
                            paint_icon(ui, IconKind::Warning, 14.0, Color32::from_rgb(251, 191, 36));
                            ui.label(
                                RichText::new(format!(
                                    "Local panic diagnostic log saved from previous run: {fname}"
                                ))
                                .size(12.0)
                                .color(Color32::from_rgb(254, 240, 138)),
                            );
                        },
                        |ui| {
                            if ui.button("Acknowledge").clicked() {
                                let _ = crash::acknowledge_crash_log(&crash_path);
                                self.crash_logs.retain(|p| p != &crash_path);
                            }
                            if ui.button("Open Logs").clicked() {
                                let dir = crate::config::data_dir().join("logs");
                                let _ = std::process::Command::new("explorer").arg(dir).spawn();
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
                .fill(Color32::from_rgba_unmultiplied(64, 40, 22, 175))
                .stroke(Stroke::new(
                    1.0,
                    Color32::from_rgba_unmultiplied(251, 191, 36, 170),
                ))
                .corner_radius(CornerRadius::same(10))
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
            Color32::from_rgb(176, 232, 255)
        } else {
            Color32::from_rgb(185, 198, 226)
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
                    Color32::from_rgba_unmultiplied(125, 211, 252, 34)
                } else {
                    Color32::TRANSPARENT
                },
                hover_fill: Color32::from_rgba_unmultiplied(255, 255, 255, 24),
                stroke: if is_active {
                    Stroke::new(1.0, Color32::from_rgba_unmultiplied(125, 211, 252, 130))
                } else {
                    Stroke::NONE
                },
                padding: Margin::symmetric(10, 6),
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
                        text_color: Color32::from_rgb(226, 234, 250),
                        fill: Color32::from_rgba_unmultiplied(255, 255, 255, 18),
                        hover_fill: Color32::from_rgba_unmultiplied(255, 255, 255, 34),
                        stroke: Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 42)),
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
                        .color(Color32::from_rgb(168, 182, 214)),
                );
            });
        });

        ui.add_space(4.0);
        ui.label(
            RichText::new(
                "Click any snapshot card to inspect its windows, or save unsaved edits before capturing. Incognito/private tabs are never captured.",
            )
            .size(11.5)
            .color(Color32::from_rgb(168, 182, 214)),
        );
        ui.add_space(12.0);

        if self.sessions.is_empty() {
            glass_card_frame(Margin::symmetric(24, 36)).show(ui, |ui| {
                ui.vertical_centered(|ui| {
                    paint_icon(ui, IconKind::Camera, 36.0, Color32::from_rgb(125, 211, 252));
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
                        .color(Color32::from_rgb(176, 190, 222)),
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
                            text_color: Color32::from_rgb(10, 18, 48),
                            fill: Color32::from_rgba_unmultiplied(112, 204, 255, 232),
                            hover_fill: Color32::from_rgba_unmultiplied(150, 222, 255, 245),
                            stroke: Stroke::new(
                                1.0,
                                Color32::from_rgba_unmultiplied(255, 255, 255, 175),
                            ),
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
                                        Color32::from_rgba_unmultiplied(40, 48, 60, 205)
                                    } else if was_hovered {
                                        Color32::from_rgba_unmultiplied(36, 40, 48, 188)
                                    } else {
                                        Color32::from_rgba_unmultiplied(26, 29, 35, 170)
                                    })
                                    .stroke(Stroke::new(
                                        if is_selected { 1.4 } else { 1.0 },
                                        if is_selected {
                                            Color32::from_rgba_unmultiplied(148, 205, 240, 185)
                                        } else if was_hovered {
                                            Color32::from_rgba_unmultiplied(210, 222, 238, 82)
                                        } else {
                                            Color32::from_rgba_unmultiplied(255, 255, 255, 30)
                                        },
                                    ))
                                    .shadow(egui::Shadow {
                                        offset: [0, 4],
                                        blur: 14,
                                        spread: 0,
                                        color: Color32::from_rgba_unmultiplied(0, 0, 0, 95),
                                    })
                                    .corner_radius(CornerRadius::same(12))
                                    .inner_margin(Margin::symmetric(14, 11))
                                    .show(ui, |ui| {
                                        egui::Sides::new().shrink_left().show(
                                            ui,
                                            |ui| {
                                                let title_text = if let Some(name) = &meta.name {
                                                    format!("{name} · {}", meta.timestamp_display)
                                                } else {
                                                    meta.timestamp_display.clone()
                                                };
                                                if meta.pinned {
                                                    Frame::new()
                                                        .fill(Color32::from_rgba_unmultiplied(251, 191, 36, 38))
                                                        .stroke(Stroke::new(
                                                            1.0,
                                                            Color32::from_rgba_unmultiplied(251, 191, 36, 110),
                                                        ))
                                                        .corner_radius(CornerRadius::same(5))
                                                        .inner_margin(Margin::symmetric(5, 1))
                                                        .show(ui, |ui| {
                                                            ui.label(
                                                                RichText::new("PIN")
                                                                    .size(9.5)
                                                                    .strong()
                                                                    .color(Color32::from_rgb(253, 224, 71)),
                                                            );
                                                        });
                                                }
                                                ui.add(
                                                    egui::Label::new(
                                                        RichText::new(title_text)
                                                            .size(13.0)
                                                            .strong()
                                                            .color(Color32::WHITE),
                                                    )
                                                    .truncate(),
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
                                                .color(Color32::from_rgb(152, 168, 204)),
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
                                                    text_color: Color32::from_rgb(186, 230, 253),
                                                    fill: Color32::from_rgba_unmultiplied(125, 211, 252, 26),
                                                    hover_fill: Color32::from_rgba_unmultiplied(125, 211, 252, 48),
                                                    stroke: Stroke::new(
                                                        1.0,
                                                        Color32::from_rgba_unmultiplied(125, 211, 252, 105),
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
                                                                251, 146, 160,
                                                            ),
                                                            fill: Color32::from_rgba_unmultiplied(244, 63, 94, 24),
                                                            hover_fill: Color32::from_rgba_unmultiplied(
                                                                244, 63, 94, 52,
                                                            ),
                                                            stroke: Stroke::new(
                                                                1.0,
                                                                Color32::from_rgba_unmultiplied(251, 113, 133, 85),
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
                    let mut metadata_update: Option<(PathBuf, Option<String>, bool)> = None;
                    if let Some(snap) = self.selected_session.clone() {
                        egui::Sides::new().shrink_left().show(
                            ui,
                            |ui| {
                                ui.vertical(|ui| {
                                    ui.horizontal(|ui| {
                                        paint_window_dots(ui, 120);
                                        ui.add_space(4.0);
                                        ui.heading(RichText::new("Session Details").size(16.0).strong());
                                    });
                                    ui.label(
                                        RichText::new(format!(
                                            "Captured: {} · Trigger: {} · Schema v{} · Monitors: {}",
                                            snap.captured_at.format("%Y-%m-%d %H:%M:%S"),
                                            snap.trigger.label(),
                                            snap.schema_version,
                                            snap.monitors.len().max(1)
                                        ))
                                        .size(11.5)
                                        .color(Color32::from_rgb(168, 182, 214)),
                                    );
                                });
                            },
                            |ui| {
                                if let Some(path) = &self.selected_session_path {
                                    let sel_count = self.selected_windows.len();
                                    let btn_label = if self.is_restoring {
                                        "Restoring...".to_string()
                                    } else if sel_count < snap.windows.len() {
                                        format!("Restore Selected ({sel_count})")
                                    } else {
                                        "Restore This Session".to_string()
                                    };
                                    if icon_button(
                                        ui,
                                        !self.is_restoring && sel_count > 0,
                                        IconButtonStyle {
                                            icon: Some(IconKind::Play),
                                            icon_size: 13.0,
                                            text: &btn_label,
                                            text_size: 13.0,
                                            strong: true,
                                            text_color: Color32::from_rgb(10, 18, 48),
                                            fill: Color32::from_rgba_unmultiplied(112, 204, 255, 232),
                                            hover_fill: Color32::from_rgba_unmultiplied(150, 222, 255, 245),
                                            stroke: Stroke::new(
                                                1.0,
                                                Color32::from_rgba_unmultiplied(255, 255, 255, 175),
                                            ),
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

                        if let Some(path) = self.selected_session_path.clone() {
                            ui.add_space(6.0);
                            ui.horizontal(|ui| {
                                ui.label(RichText::new("Name:").size(11.5).color(Color32::from_rgb(140, 150, 165)));
                                ui.add(
                                    egui::TextEdit::singleline(&mut self.rename_input)
                                        .desired_width(160.0)
                                        .hint_text("Optional workspace name"),
                                );
                                if ui.button("Save Name").clicked() {
                                    let clean = self.rename_input.trim().to_string();
                                    let opt = if clean.is_empty() { None } else { Some(clean) };
                                    metadata_update = Some((path.clone(), opt, snap.pinned));
                                }
                                let pin_lbl = if snap.pinned { "★ Pinned (Unpin)" } else { "☆ Pin Snapshot" };
                                if ui.button(pin_lbl).clicked() {
                                    let clean = self.rename_input.trim().to_string();
                                    let opt = if clean.is_empty() { None } else { Some(clean) };
                                    metadata_update = Some((path, opt, !snap.pinned));
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    if ui.small_button("None").clicked() {
                                        self.selected_windows.clear();
                                    }
                                    if ui.small_button("All").clicked() {
                                        self.selected_windows = (0..snap.windows.len()).collect();
                                    }
                                });
                            });
                        }

                        ui.add_space(8.0);

                        ScrollArea::vertical()
                            .id_salt("snapshot_inspect_scroll")
                            .auto_shrink([false; 2])
                            .show(ui, |ui| {
                                self.render_snapshot_inspector(ui, &snap);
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

                    if let Some((path, new_name, new_pinned)) = metadata_update {
                        match store::set_snapshot_metadata(&path, new_name.clone(), new_pinned) {
                            Ok(()) => {
                                if let Some(s) = &mut self.selected_session {
                                    s.name = new_name;
                                    s.pinned = new_pinned;
                                }
                                self.refresh_sessions();
                                crate::send_ipc_command("REFRESH_MENU");
                                self.set_status(StatusKind::Success, "Snapshot metadata updated");
                            }
                            Err(e) => {
                                self.set_status(
                                    StatusKind::Error,
                                    format!("Failed to update snapshot metadata: {e}"),
                                );
                            }
                        }
                    }

                    if let Some(path) = restore_session_path {
                        self.trigger_restore(path);
                    }
                },
            );
        });
    }

    fn render_snapshot_inspector(&mut self, ui: &mut egui::Ui, snap: &SessionSnapshot) {
        ui.horizontal(|ui| {
            self.metric_chip(
                ui,
                "Selected",
                &format!("{}/{}", self.selected_windows.len(), snap.windows.len()),
            );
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

        let mut by_desktop: BTreeMap<String, Vec<(usize, &WindowEntry)>> = BTreeMap::new();
        for (idx, w) in snap.windows.iter().enumerate() {
            by_desktop
                .entry(w.desktop_id.clone())
                .or_default()
                .push((idx, w));
        }

        for (idx, vd) in snap.virtual_desktops.iter().enumerate() {
            let desktop_name = vd
                .name
                .clone()
                .unwrap_or_else(|| format!("Desktop {}", idx + 1));
            let windows = by_desktop.remove(&vd.id).unwrap_or_default();

            let frame_resp = glass_card_frame(Margin::symmetric(14, 11)).show(ui, |ui| {
                egui::Sides::new().shrink_left().show(
                    ui,
                    |ui| {
                        paint_window_dots(ui, 115);
                        ui.add_space(2.0);
                        paint_icon(
                            ui,
                            IconKind::Desktop,
                            14.0,
                            Color32::from_rgb(125, 211, 252),
                        );
                        ui.label(RichText::new(&desktop_name).size(14.0).strong());
                    },
                    |ui| {
                        ui.label(
                            RichText::new(format!("{} windows", windows.len()))
                                .size(11.0)
                                .color(Color32::from_rgb(168, 184, 218)),
                        );
                    },
                );

                ui.add_space(6.0);

                for (w_idx, w) in windows {
                    self.render_selectable_window_row(ui, w_idx, w);
                }
            });
            paint_glass_specular(ui, frame_resp.response.rect, 12.0);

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
            let frame_resp = glass_card_frame(Margin::symmetric(14, 11)).show(ui, |ui| {
                ui.horizontal(|ui| {
                    paint_window_dots(ui, 85);
                    ui.add_space(2.0);
                    paint_icon(
                        ui,
                        IconKind::Desktop,
                        14.0,
                        Color32::from_rgb(168, 184, 218),
                    );
                    ui.label(RichText::new(group_label).size(13.0).strong());
                    ui.label(
                        RichText::new(format!("({} windows)", windows.len()))
                            .size(11.0)
                            .color(Color32::from_rgb(168, 184, 218)),
                    );
                });
                ui.add_space(4.0);
                for (w_idx, w) in windows {
                    self.render_selectable_window_row(ui, w_idx, w);
                }
            });
            paint_glass_specular(ui, frame_resp.response.rect, 12.0);
            ui.add_space(8.0);
        }
    }

    fn metric_chip(&self, ui: &mut egui::Ui, label: &str, value: &str) {
        Frame::new()
            .fill(Color32::from_rgba_unmultiplied(255, 255, 255, 16))
            .stroke(Stroke::new(
                1.0,
                Color32::from_rgba_unmultiplied(255, 255, 255, 42),
            ))
            .corner_radius(CornerRadius::same(8))
            .inner_margin(Margin::symmetric(10, 6))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.label(
                        RichText::new(label)
                            .size(11.0)
                            .color(Color32::from_rgb(172, 188, 222)),
                    );
                    ui.label(
                        RichText::new(value)
                            .size(12.0)
                            .strong()
                            .color(Color32::from_rgb(165, 228, 255)),
                    );
                });
            });
    }

    fn render_selectable_window_row(&mut self, ui: &mut egui::Ui, idx: usize, w: &WindowEntry) {
        let mut checked = self.selected_windows.contains(&idx);
        let (app_label, badge_bg, badge_fg) = app_badge_style(w);

        egui::Sides::new().shrink_left().show(
            ui,
            |ui| {
                if ui.checkbox(&mut checked, "").changed() {
                    if checked {
                        self.selected_windows.insert(idx);
                    } else {
                        self.selected_windows.remove(&idx);
                    }
                }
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
                ui.add_space(36.0);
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
            let src_label = match w.tab_capture_source {
                TabCaptureSource::Cdp => "via CDP",
                TabCaptureSource::LocalSessionFile => "via local session file",
                TabCaptureSource::None => "captured",
            };
            let is_expanded = self.expanded_tab_lists.contains(&idx);
            let sel_tab_count = self
                .selected_tabs
                .get(&idx)
                .map(|s| s.len())
                .unwrap_or(tabs.len());

            ui.horizontal(|ui| {
                ui.add_space(36.0);
                let toggle_lbl = if is_expanded {
                    format!("▾ {sel_tab_count}/{} tabs ({src_label})", tabs.len())
                } else {
                    format!("▸ {sel_tab_count}/{} tabs ({src_label})", tabs.len())
                };
                if ui.small_button(toggle_lbl).clicked() {
                    if is_expanded {
                        self.expanded_tab_lists.remove(&idx);
                    } else {
                        self.expanded_tab_lists.insert(idx);
                    }
                }
            });

            if is_expanded {
                let tab_set = self
                    .selected_tabs
                    .entry(idx)
                    .or_insert_with(|| (0..tabs.len()).collect());
                for (t_idx, tab) in tabs.iter().enumerate() {
                    let mut t_checked = tab_set.contains(&t_idx);
                    ui.horizontal(|ui| {
                        ui.add_space(50.0);
                        if ui.checkbox(&mut t_checked, "").changed() {
                            if t_checked {
                                tab_set.insert(t_idx);
                            } else {
                                tab_set.remove(&t_idx);
                            }
                        }
                        let disp = if tab.title.is_empty() {
                            &tab.url
                        } else {
                            &tab.title
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(disp)
                                    .size(11.0)
                                    .color(Color32::from_rgb(155, 180, 215)),
                            )
                            .truncate(),
                        );
                    });
                }
            }
        }

        ui.add_space(3.0);
    }

    fn render_conflict_modal(&mut self, ui: &mut egui::Ui) {
        let Some(prompt) = self.conflict_prompt.as_ref() else {
            return;
        };
        let conflict_titles: Vec<String> = prompt
            .conflicts
            .iter()
            .map(|c| c.title.clone())
            .collect();
        let path = prompt.session_path.clone();
        let base_opts = prompt.options.clone();

        let mut chosen_policy: Option<ConflictPolicy> = None;
        let mut cancelled = false;

        egui::Window::new("Already-Running Applications")
            .collapsible(false)
            .resizable(false)
            .anchor(egui::Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ui.ctx(), |ui| {
                ui.set_min_width(420.0);
                ui.label(
                    RichText::new(format!(
                        "{} app(s) from this snapshot are already open:",
                        conflict_titles.len()
                    ))
                    .size(13.0)
                    .strong(),
                );
                ui.add_space(6.0);
                for t in conflict_titles.iter().take(8) {
                    ui.label(
                        RichText::new(format!("• {t}"))
                            .size(12.0)
                            .color(Color32::from_rgb(200, 210, 225)),
                    );
                }
                if conflict_titles.len() > 8 {
                    ui.label(
                        RichText::new(format!("...and {} more", conflict_titles.len() - 8))
                            .size(11.5)
                            .color(Color32::from_rgb(140, 150, 165)),
                    );
                }
                ui.add_space(12.0);
                ui.horizontal(|ui| {
                    if ui.button("Skip Running (Recommended)").clicked() {
                        chosen_policy = Some(ConflictPolicy::SkipRunning);
                    }
                    if ui.button("Focus Existing").clicked() {
                        chosen_policy = Some(ConflictPolicy::FocusExisting);
                    }
                    if ui.button("Launch Duplicates").clicked() {
                        chosen_policy = Some(ConflictPolicy::LaunchDuplicate);
                    }
                    if ui.button("Cancel").clicked() {
                        cancelled = true;
                    }
                });
            });

        if cancelled {
            self.conflict_prompt = None;
        } else if let Some(policy) = chosen_policy {
            self.conflict_prompt = None;
            let mut opts = base_opts;
            opts.conflict_policy = policy;
            self.execute_restore(path, opts);
        }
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
                            .color(Color32::from_rgb(168, 182, 214)),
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
                        text_color: Color32::from_rgb(220, 238, 255),
                        fill: Color32::from_rgba_unmultiplied(125, 211, 252, 26),
                        hover_fill: Color32::from_rgba_unmultiplied(125, 211, 252, 48),
                        stroke: Stroke::new(1.0, Color32::from_rgba_unmultiplied(125, 211, 252, 125)),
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

                        let frame_resp = glass_card_frame(Margin::symmetric(16, 12)).show(ui, |ui| {
                            egui::Sides::new().shrink_left().show(
                                ui,
                                |ui| {
                                    paint_window_dots(ui, 115);
                                    ui.add_space(2.0);
                                    paint_icon(
                                        ui,
                                        IconKind::Desktop,
                                        16.0,
                                        Color32::from_rgb(125, 211, 252),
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
                                            .color(Color32::from_rgb(145, 162, 198)),
                                    );
                                },
                                |ui| {
                                    ui.label(
                                        RichText::new(format!("{} open windows", wins.len()))
                                            .size(12.0)
                                            .color(Color32::from_rgb(165, 228, 255)),
                                    );
                                },
                            );

                            ui.add_space(8.0);

                            for w in wins {
                                self.render_window_row(ui, w);
                            }
                        });
                        paint_glass_specular(ui, frame_resp.response.rect, 12.0);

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
                        let frame_resp = glass_card_frame(Margin::symmetric(16, 12)).show(ui, |ui| {
                            ui.label(RichText::new(group_label).size(14.0).strong());
                            ui.add_space(6.0);
                            for w in wins {
                                self.render_window_row(ui, w);
                            }
                        });
                        paint_glass_specular(ui, frame_resp.response.rect, 12.0);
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
        let mut jump_to_limitations = false;

        ScrollArea::vertical()
            .id_salt("settings_scroll")
            .auto_shrink([false; 2])
            .show(ui, |ui| {
                let frame_resp = glass_card_frame(Margin::symmetric(20, 16)).show(ui, |ui| {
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

                        ui.label(RichText::new("Conflict Resolution, Tray, Hotkey & Checkpoints").size(15.0).strong());
                        ui.add_space(8.0);

                        ui.horizontal(|ui| {
                            ui.label("When restoring apps already running:");
                            egui::ComboBox::from_id_salt("conflict_policy_combo")
                                .selected_text(self.config.conflict_policy.label())
                                .show_ui(ui, |ui| {
                                    for p in [
                                        ConflictPolicy::Ask,
                                        ConflictPolicy::SkipRunning,
                                        ConflictPolicy::FocusExisting,
                                        ConflictPolicy::LaunchDuplicate,
                                    ] {
                                        if ui
                                            .selectable_value(
                                                &mut self.config.conflict_policy,
                                                p,
                                                p.label(),
                                            )
                                            .changed()
                                        {
                                            should_save = true;
                                        }
                                    }
                                });
                        });

                        ui.add_space(8.0);
                        if ui
                            .checkbox(
                                &mut self.config.minimize_to_tray_on_close,
                                "Keep Pause running in the system tray when closing the Dashboard",
                            )
                            .changed()
                        {
                            should_save = true;
                        }

                        ui.add_space(8.0);
                        let ckpt_resp = ui.add(
                            egui::Slider::new(&mut self.config.auto_checkpoint_mins, 0..=60)
                                .text("Auto-checkpoint interval (mins, 0 = off)"),
                        );
                        if ckpt_resp.drag_stopped()
                            || ckpt_resp.lost_focus()
                            || (ckpt_resp.changed() && !ckpt_resp.dragged())
                        {
                            should_save = true;
                        }

                        ui.add_space(8.0);
                        ui.horizontal(|ui| {
                            if ui
                                .checkbox(&mut self.config.hotkey_enabled, "Global capture hotkey:")
                                .changed()
                            {
                                should_save = true;
                            }
                            ui.add(
                                egui::TextEdit::singleline(&mut self.hotkey_input)
                                    .desired_width(140.0)
                                    .hint_text("Ctrl+Alt+Shift+P"),
                            );
                            if ui.button("Apply Hotkey").clicked() {
                                if parse_hotkey(&self.hotkey_input).is_some() {
                                    self.config.capture_hotkey = self.hotkey_input.trim().to_string();
                                    should_save = true;
                                } else {
                                    self.set_status(
                                        StatusKind::Error,
                                        "Invalid hotkey format (example: Ctrl+Alt+Shift+P or Ctrl+F9)",
                                    );
                                }
                            }
                        });

                        ui.add_space(16.0);
                        ui.separator();
                        ui.add_space(16.0);

                        ui.label(RichText::new("Privacy Redaction & App Exclusions").size(15.0).strong());
                        ui.add_space(6.0);
                        if ui
                            .checkbox(
                                &mut self.config.redact_secrets,
                                "Redact sensitive tokens/passwords in captured URLs and CLI arguments",
                            )
                            .changed()
                        {
                            should_save = true;
                        }
                        ui.add_space(6.0);
                        ui.horizontal(|ui| {
                            ui.label("Excluded apps (comma-separated):");
                            ui.add(
                                egui::TextEdit::singleline(&mut self.excluded_exes_input)
                                    .desired_width(320.0)
                                    .hint_text("discord.exe, spotify.exe"),
                            );
                            if ui.button("Apply Exclusions").clicked() {
                                self.config.excluded_exes = self
                                    .excluded_exes_input
                                    .split(',')
                                    .map(|s| s.trim().to_ascii_lowercase())
                                    .filter(|s| !s.is_empty())
                                    .collect();
                                should_save = true;
                            }
                        });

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
                                    text_color: Color32::from_rgb(228, 236, 252),
                                    fill: Color32::from_rgba_unmultiplied(255, 255, 255, 18),
                                    hover_fill: Color32::from_rgba_unmultiplied(255, 255, 255, 34),
                                    stroke: Stroke::new(
                                        1.0,
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 42),
                                    ),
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
                                    text_color: Color32::from_rgb(228, 236, 252),
                                    fill: Color32::from_rgba_unmultiplied(255, 255, 255, 18),
                                    hover_fill: Color32::from_rgba_unmultiplied(255, 255, 255, 34),
                                    stroke: Stroke::new(
                                        1.0,
                                        Color32::from_rgba_unmultiplied(255, 255, 255, 42),
                                    ),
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

                        ui.add_space(16.0);
                        ui.separator();
                        ui.add_space(12.0);

                        egui::CollapsingHeader::new(
                            RichText::new("Known Limitations & Possible Failure Modes")
                                .size(15.0)
                                .strong(),
                        )
                        .default_open(false)
                        .show(ui, |ui| {
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(
                                    "Pause respects Windows user-mode boundaries and browser sandboxes. Keep these operational limits in mind:",
                                )
                                .size(12.0)
                                .color(Color32::from_rgb(155, 165, 180)),
                            );
                            ui.add_space(8.0);
                            for (title, detail) in KNOWN_LIMITATIONS {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("•")
                                            .size(13.0)
                                            .color(Color32::from_rgb(245, 158, 11)),
                                    );
                                    ui.label(RichText::new(*title).size(12.5).strong());
                                });
                                ui.horizontal(|ui| {
                                    ui.add_space(14.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(*detail)
                                                .size(11.5)
                                                .color(Color32::from_rgb(145, 155, 170)),
                                        )
                                        .wrap(),
                                    );
                                });
                                ui.add_space(5.0);
                            }
                            ui.add_space(6.0);
                            if ui.button("Open Full Breakdown & Legal Docs ->").clicked() {
                                jump_to_limitations = true;
                            }
                        });
                    });
                paint_glass_specular(ui, frame_resp.response.rect, 12.0);
            });

        if jump_to_limitations {
            self.active_tab = Tab::Privacy;
            self.privacy_subtab = PrivacySubTab::Limitations;
        }
        if should_save {
            self.persist_config("Settings updated and saved");
        }
    }

    // ─────────────────────────────────────────────────────────────
    // Privacy, Legal & Limitations Tab
    // ─────────────────────────────────────────────────────────────
    fn render_privacy_tab(&mut self, ui: &mut egui::Ui) {
        ui.horizontal(|ui| {
            ui.heading(RichText::new("Privacy, Terms, License & Limitations").size(18.0).strong());
            ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                ui.label(
                    RichText::new("GPL-3.0-only · © 2026 U1krSh <dev@scrU1k.com>")
                        .size(11.5)
                        .color(Color32::from_rgb(130, 140, 155)),
                );
            });
        });
        ui.add_space(10.0);

        ui.horizontal_wrapped(|ui| {
            for (sub, label) in [
                (PrivacySubTab::Overview, "Offline Guarantee"),
                (PrivacySubTab::PrivacyPolicy, "Privacy Policy"),
                (PrivacySubTab::TermsOfService, "Terms of Service"),
                (PrivacySubTab::Limitations, "Failure Modes & Limitations"),
                (PrivacySubTab::License, "License & Fonts (GPLv3)"),
            ] {
                let selected = self.privacy_subtab == sub;
                let resp = icon_button(
                    ui,
                    true,
                    IconButtonStyle {
                        icon: None,
                        icon_size: 0.0,
                        text: label,
                        text_size: 12.5,
                        strong: selected,
                        text_color: if selected {
                            Color32::from_rgb(176, 232, 255)
                        } else {
                            Color32::from_rgb(196, 210, 236)
                        },
                        fill: if selected {
                            Color32::from_rgba_unmultiplied(125, 211, 252, 34)
                        } else {
                            Color32::from_rgba_unmultiplied(255, 255, 255, 14)
                        },
                        hover_fill: Color32::from_rgba_unmultiplied(255, 255, 255, 28),
                        stroke: Stroke::new(
                            1.0,
                            if selected {
                                Color32::from_rgba_unmultiplied(125, 211, 252, 145)
                            } else {
                                Color32::from_rgba_unmultiplied(255, 255, 255, 36)
                            },
                        ),
                        padding: Margin::symmetric(12, 6),
                        min_size: Vec2::ZERO,
                    },
                );
                if resp.clicked() {
                    self.privacy_subtab = sub;
                }
            }
        });
        ui.add_space(12.0);

        ScrollArea::vertical()
            .id_salt("privacy_legal_scroll")
            .auto_shrink([false; 2])
            .show(ui, |ui| match self.privacy_subtab {
                PrivacySubTab::Overview => {
                    let hero = Frame::new()
                        .fill(Color32::from_rgba_unmultiplied(32, 36, 44, 185))
                        .stroke(Stroke::new(
                            1.0,
                            Color32::from_rgba_unmultiplied(165, 200, 230, 105),
                        ))
                        .shadow(egui::Shadow {
                            offset: [0, 6],
                            blur: 18,
                            spread: 0,
                            color: Color32::from_rgba_unmultiplied(0, 0, 0, 105),
                        })
                        .corner_radius(CornerRadius::same(12))
                        .inner_margin(Margin::symmetric(20, 16))
                        .show(ui, |ui| {
                            ui.horizontal(|ui| {
                                paint_icon(
                                    ui,
                                    IconKind::Shield,
                                    26.0,
                                    Color32::from_rgb(125, 211, 252),
                                );
                                ui.add_space(6.0);
                                ui.vertical(|ui| {
                                    ui.label(
                                        RichText::new("Zero Network Connection · 100% Private")
                                            .size(15.0)
                                            .strong()
                                            .color(Color32::from_rgb(186, 230, 253)),
                                    );
                                    ui.label(
                                        RichText::new("Pause operates entirely locally on this computer. It contains no analytics, telemetry, or external connections.")
                                            .size(12.0)
                                            .color(Color32::from_rgb(208, 224, 248)),
                                    );
                                });
                            });
                        });
                    paint_glass_specular(ui, hero.response.rect, 12.0);

                    ui.add_space(14.0);

                    let body_card = glass_card_frame(Margin::symmetric(20, 16)).show(ui, |ui| {
                            ui.label(RichText::new("How Pause Safeguards Your Data").size(14.0).strong());
                            ui.add_space(8.0);

                            let points = [
                                ("No Outbound Sockets", "No network requests are ever dispatched to the internet. The Windows app manifest explicitly declares zero internetClient capabilities."),
                                ("Local Loopback Only", "Browser tab interrogation talks strictly to 127.0.0.1 / [::1] (your own browser's local DevTools port)."),
                                ("Transparent Storage", "All snapshots are human-readable JSON files stored strictly under %APPDATA%\\Pause\\sessions\\ on your local drive."),
                                ("No Incognito Tabs & Secret Redaction", "Incognito/private browser windows are excluded by design, and token/password URL params & CLI flags are redacted when enabled."),
                            ];

                            for (heading, body) in points {
                                ui.horizontal(|ui| {
                                    ui.label(
                                        RichText::new("•")
                                            .size(14.0)
                                            .color(Color32::from_rgb(125, 211, 252)),
                                    );
                                    ui.label(RichText::new(heading).size(13.0).strong());
                                });
                                ui.horizontal(|ui| {
                                    ui.add_space(14.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(body)
                                                .size(12.0)
                                                .color(Color32::from_rgb(172, 186, 216)),
                                        )
                                        .wrap(),
                                    );
                                });
                                ui.add_space(6.0);
                            }
                        });
                    paint_glass_specular(ui, body_card.response.rect, 12.0);
                }
                PrivacySubTab::PrivacyPolicy => {
                    Self::render_doc_card(
                        ui,
                        "Privacy Policy",
                        include_str!("../PRIVACY.md"),
                        false,
                    );
                }
                PrivacySubTab::TermsOfService => {
                    Self::render_doc_card(
                        ui,
                        "Terms of Service",
                        include_str!("../TERMS.md"),
                        false,
                    );
                }
                PrivacySubTab::Limitations => {
                    let lim_card = glass_card_frame(Margin::symmetric(20, 16)).show(ui, |ui| {
                            ui.label(
                                RichText::new("Known Limitations & Possible Failure Modes")
                                    .size(15.0)
                                    .strong(),
                            );
                            ui.add_space(4.0);
                            ui.label(
                                RichText::new(
                                    "Understanding OS and browser boundaries helps avoid surprises during capture or restore:",
                                )
                                .size(12.0)
                                .color(Color32::from_rgb(168, 182, 214)),
                            );
                            ui.add_space(10.0);

                            for (title, detail) in KNOWN_LIMITATIONS {
                                ui.horizontal(|ui| {
                                    paint_icon(
                                        ui,
                                        IconKind::Warning,
                                        13.0,
                                        Color32::from_rgb(251, 191, 36),
                                    );
                                    ui.label(RichText::new(*title).size(13.0).strong());
                                });
                                ui.horizontal(|ui| {
                                    ui.add_space(18.0);
                                    ui.add(
                                        egui::Label::new(
                                            RichText::new(*detail)
                                                .size(12.0)
                                                .color(Color32::from_rgb(186, 200, 228)),
                                        )
                                        .wrap(),
                                    );
                                });
                                ui.add_space(8.0);
                            }
                        });
                    paint_glass_specular(ui, lim_card.response.rect, 12.0);
                }
                PrivacySubTab::License => {
                    Self::render_doc_card(
                        ui,
                        "Third-Party & Font Notices (Fredoka OFL-1.1 + Crates)",
                        include_str!("../THIRD_PARTY_NOTICES.md"),
                        false,
                    );
                    ui.add_space(12.0);
                    Self::render_doc_card(
                        ui,
                        "GNU General Public License v3.0 only (GPL-3.0-only)",
                        include_str!("../LICENSE"),
                        true,
                    );
                }
            });
    }

    fn render_doc_card(ui: &mut egui::Ui, heading: &str, body: &str, monospace: bool) {
        let card = glass_card_frame(Margin::symmetric(20, 16)).show(ui, |ui| {
            ui.label(RichText::new(heading).size(15.0).strong());
            ui.add_space(8.0);
            let mut rt = RichText::new(body)
                .size(if monospace { 11.5 } else { 12.5 })
                .color(Color32::from_rgb(210, 222, 245));
            if monospace {
                rt = rt.monospace();
            }
            ui.add(egui::Label::new(rt).wrap());
        });
        paint_glass_specular(ui, card.response.rect, 12.0);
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
        painter.rect_filled(rect, CornerRadius::same(8), bg);
        if style.stroke != Stroke::NONE {
            painter.rect_stroke(rect, CornerRadius::same(8), style.stroke, StrokeKind::Inside);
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
    let (bg, fg, border) = match trigger_name {
        "Shutdown" => (
            Color32::from_rgba_unmultiplied(251, 146, 60, 34),
            Color32::from_rgb(253, 186, 116),
            Color32::from_rgba_unmultiplied(251, 146, 60, 95),
        ),
        "Sleep" => (
            Color32::from_rgba_unmultiplied(96, 165, 250, 34),
            Color32::from_rgb(147, 197, 253),
            Color32::from_rgba_unmultiplied(96, 165, 250, 95),
        ),
        "Hibernate" => (
            Color32::from_rgba_unmultiplied(56, 189, 248, 34),
            Color32::from_rgb(125, 211, 252),
            Color32::from_rgba_unmultiplied(56, 189, 248, 95),
        ),
        "Auto Checkpoint" => (
            Color32::from_rgba_unmultiplied(192, 132, 252, 34),
            Color32::from_rgb(216, 180, 254),
            Color32::from_rgba_unmultiplied(192, 132, 252, 95),
        ),
        _ => (
            Color32::from_rgba_unmultiplied(125, 211, 252, 30),
            Color32::from_rgb(186, 230, 253),
            Color32::from_rgba_unmultiplied(125, 211, 252, 95),
        ),
    };
    Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0, border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::symmetric(7, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(trigger_name).size(10.5).strong().color(fg));
        });
}

fn load_brand_texture(ctx: &egui::Context) -> egui::TextureHandle {
    const RGBA: &[u8] = include_bytes!("../assets/pause-64.rgba");
    let img = egui::ColorImage::from_rgba_unmultiplied([64, 64], RGBA);
    ctx.load_texture("pause_brand_icon", img, egui::TextureOptions::LINEAR)
}

fn glass_card_frame(inner_margin: Margin) -> Frame {
    Frame::new()
        .fill(Color32::from_rgba_unmultiplied(26, 29, 35, 175))
        .stroke(Stroke::new(
            1.0,
            Color32::from_rgba_unmultiplied(255, 255, 255, 30),
        ))
        .shadow(egui::Shadow {
            offset: [0, 6],
            blur: 18,
            spread: 0,
            color: Color32::from_rgba_unmultiplied(0, 0, 0, 105),
        })
        .corner_radius(CornerRadius::same(12))
        .inner_margin(inner_margin)
}

fn paint_glass_specular(ui: &egui::Ui, rect: Rect, corner_radius: f32) {
    if !ui.is_rect_visible(rect) || rect.width() < corner_radius * 2.5 {
        return;
    }
    let y = rect.top() + 1.0;
    let x0 = rect.left() + corner_radius;
    let x1 = rect.right() - corner_radius;
    if x1 > x0 {
        ui.painter().line_segment(
            [egui::Pos2::new(x0, y), egui::Pos2::new(x1, y)],
            Stroke::new(1.0, Color32::from_rgba_unmultiplied(255, 255, 255, 58)),
        );
    }
}

fn paint_window_dots(ui: &mut egui::Ui, alpha: u8) {
    let dot_size = 5.5;
    let gap = 4.0;
    let total_w = dot_size * 3.0 + gap * 2.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(total_w, 12.0), Sense::hover());
    if ui.is_rect_visible(rect) {
        let painter = ui.painter();
        let cy = rect.center().y;
        let fill = Color32::from_rgba_unmultiplied(235, 245, 255, alpha);
        for i in 0..3 {
            let cx = rect.left() + dot_size * 0.5 + (i as f32) * (dot_size + gap);
            painter.circle_filled(egui::Pos2::new(cx, cy), dot_size * 0.5, fill);
        }
    }
}

fn paint_soft_glow(painter: &egui::Painter, center: egui::Pos2, radius: f32, rgb: (u8, u8, u8), max_alpha: u8) {
    let steps = 7;
    for i in (1..=steps).rev() {
        let t = i as f32 / steps as f32;
        let r = radius * t;
        let falloff = (1.0 - t * 0.88).max(0.0);
        let a = ((max_alpha as f32) * falloff * falloff).round() as u8;
        if a > 0 {
            painter.circle_filled(center, r, Color32::from_rgba_unmultiplied(rgb.0, rgb.1, rgb.2, a));
        }
    }
}

fn paint_glassmorphic_backdrop(ui: &egui::Ui) {
    let rect = ui.max_rect();
    if !rect.is_positive() {
        return;
    }
    let painter = ui.ctx().layer_painter(egui::LayerId::background());

    // Deep muted charcoal-graphite gradient mesh (low saturation, high depth)
    let mut mesh = egui::Mesh::default();
    let tl = rect.left_top();
    let tr = rect.right_top();
    let br = rect.right_bottom();
    let bl = rect.left_bottom();

    mesh.colored_vertex(tl, Color32::from_rgb(23, 25, 31));
    mesh.colored_vertex(tr, Color32::from_rgb(19, 21, 26));
    mesh.colored_vertex(br, Color32::from_rgb(14, 15, 19));
    mesh.colored_vertex(bl, Color32::from_rgb(11, 12, 16));
    mesh.add_triangle(0, 1, 2);
    mesh.add_triangle(0, 2, 3);
    painter.add(egui::Shape::mesh(mesh));

    // Whisper-soft low-saturation ambient light behind the frosted glass panes
    let w = rect.width();
    let h = rect.height();
    paint_soft_glow(
        &painter,
        egui::Pos2::new(rect.left() + w * 0.45, rect.top() + h * 0.14),
        w * 0.36,
        (140, 165, 195),
        14,
    );
    paint_soft_glow(
        &painter,
        egui::Pos2::new(rect.left() + w * 0.18, rect.top() + h * 0.56),
        w * 0.32,
        (160, 148, 156),
        9,
    );
    paint_soft_glow(
        &painter,
        egui::Pos2::new(rect.left() + w * 0.54, rect.top() + h * 0.80),
        w * 0.34,
        (132, 148, 158),
        9,
    );
    paint_soft_glow(
        &painter,
        egui::Pos2::new(rect.left() + w * 0.85, rect.top() + h * 0.72),
        w * 0.36,
        (138, 144, 172),
        11,
    );
}

fn app_badge_style(w: &WindowEntry) -> (&'static str, Color32, Color32) {
    let exe_lower = Path::new(&w.exe_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    match &w.app_kind {
        AppKind::Browser { flavor, .. } => match flavor {
            BrowserFlavor::Chrome => ("Chrome", Color32::from_rgba_unmultiplied(96, 165, 250, 38), Color32::from_rgb(165, 210, 255)),
            BrowserFlavor::Brave => ("Brave", Color32::from_rgba_unmultiplied(251, 146, 60, 38), Color32::from_rgb(253, 186, 116)),
            BrowserFlavor::Edge => ("Edge", Color32::from_rgba_unmultiplied(56, 189, 248, 38), Color32::from_rgb(125, 222, 255)),
            BrowserFlavor::Firefox => ("Firefox", Color32::from_rgba_unmultiplied(251, 113, 60, 40), Color32::from_rgb(253, 178, 120)),
            BrowserFlavor::Other => ("Browser", Color32::from_rgba_unmultiplied(148, 163, 184, 34), Color32::from_rgb(205, 220, 242)),
        },
        AppKind::VSCode => ("VSCode", Color32::from_rgba_unmultiplied(96, 165, 250, 38), Color32::from_rgb(147, 197, 253)),
        AppKind::WindowsTerminal => ("Terminal", Color32::from_rgba_unmultiplied(226, 232, 240, 28), Color32::from_rgb(226, 235, 250)),
        AppKind::EditorWithFile => ("Editor", Color32::from_rgba_unmultiplied(192, 132, 252, 38), Color32::from_rgb(216, 180, 254)),
        AppKind::Generic => match exe_lower.as_str() {
            "firefox.exe" => ("Firefox", Color32::from_rgba_unmultiplied(251, 113, 60, 40), Color32::from_rgb(253, 178, 120)),
            "explorer.exe" => ("Explorer", Color32::from_rgba_unmultiplied(250, 204, 21, 36), Color32::from_rgb(253, 224, 110)),
            "antigravity.exe" => ("Antigravity", Color32::from_rgba_unmultiplied(45, 212, 191, 36), Color32::from_rgb(140, 242, 228)),
            _ => ("App", Color32::from_rgba_unmultiplied(255, 255, 255, 22), Color32::from_rgb(198, 210, 234)),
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

fn load_window_icon() -> egui::IconData {
    const RGBA: &[u8] = include_bytes!("../assets/pause-64.rgba");
    egui::IconData {
        rgba: RGBA.to_vec(),
        width: 64,
        height: 64,
    }
}

/// Launch the Pause GUI application
#[allow(clippy::too_many_arguments)]
pub fn run_gui(
    tokio_handle: tokio::runtime::Handle,
    shared_config: Arc<Mutex<Config>>,
    config_warning: Option<String>,
    incomplete_restores: Vec<PathBuf>,
    unclean_sentinel: Option<RuntimeSentinel>,
    crash_logs: Vec<PathBuf>,
    initial_tab: Tab,
    trigger_handle: Option<TriggerHandle>,
) -> eframe::Result {
    let native_options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_inner_size([960.0, 640.0])
            .with_min_inner_size([840.0, 520.0])
            .with_icon(Arc::new(load_window_icon()))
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
                unclean_sentinel,
                crash_logs,
                initial_tab,
                trigger_handle,
            )))
        }),
    )
}
