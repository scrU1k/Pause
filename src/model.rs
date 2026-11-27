// model.rs — Pause session snapshot data model
// All types are serde-serialisable so they round-trip through JSON.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

// ─────────────────────────────────────────────────────────────
// Top-level snapshot
// ─────────────────────────────────────────────────────────────

pub const CURRENT_SCHEMA_VERSION: u32 = 1;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshot {
    /// Semantic version of the snapshot format — bump when breaking changes land.
    pub schema_version: u32,
    /// Wall-clock time when the snapshot was taken.
    pub captured_at: DateTime<Local>,
    /// What caused this snapshot to be taken.
    pub trigger: SnapshotTrigger,
    /// Failsafe field: written before restore begins, cleared on completion.
    pub restore_status: RestoreStatus,
    /// Every virtual desktop that was open at capture time.
    pub virtual_desktops: Vec<VirtualDesktop>,
    /// All top-level windows captured, in z-order (front → back).
    pub windows: Vec<WindowEntry>,
}

impl SessionSnapshot {
    pub fn new(trigger: SnapshotTrigger) -> Self {
        Self {
            schema_version: CURRENT_SCHEMA_VERSION,
            captured_at: Local::now(),
            trigger,
            restore_status: RestoreStatus::NotRestored,
            virtual_desktops: Vec::new(),
            windows: Vec::new(),
        }
    }
}

// ─────────────────────────────────────────────────────────────
// What caused the snapshot
// ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotTrigger {
    /// User clicked "Save State Now" in the tray menu.
    Manual,
    /// Auto-captured because Windows is shutting down / restarting.
    /// ON by default.
    Shutdown,
    /// Auto-captured because the system is going to sleep.
    /// OFF by default — opt-in only.
    Sleep,
    /// Auto-captured because the system is hibernating.
    /// OFF by default — opt-in only.
    Hibernate,
}

#[allow(dead_code)]
impl SnapshotTrigger {
    pub fn icon(&self) -> &'static str {
        match self {
            Self::Manual => "📌",
            Self::Shutdown => "🔄",
            Self::Sleep => "💤",
            Self::Hibernate => "❄️",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Shutdown => "Shutdown",
            Self::Sleep => "Sleep",
            Self::Hibernate => "Hibernate",
        }
    }

    /// Used in the session filename: `2026-11-22_19-54-30_manual.json`
    pub fn slug(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Shutdown => "shutdown",
            Self::Sleep => "sleep",
            Self::Hibernate => "hibernate",
        }
    }
}

// ─────────────────────────────────────────────────────────────
// Failsafe / restore status
// ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RestoreStatus {
    /// This snapshot has never been used to restore.
    NotRestored,
    /// Set at the very start of a restore. If Pause sees this on next
    /// launch, the previous restore didn't complete (crash sentinel).
    RestoreInProgress,
    /// All windows confirmed to have appeared after restore.
    RestoreComplete,
    /// Some processes were launched but their windows never appeared.
    RestorePartial {
        /// Titles / exe names of windows that didn't come back.
        failed: Vec<String>,
    },
}

// ─────────────────────────────────────────────────────────────
// Virtual desktop
// ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VirtualDesktop {
    /// GUID string from IVirtualDesktopManager, e.g.
    /// "01234567-89ab-cdef-0123-456789abcdef"
    pub id: String,
    /// User-visible name (Windows 11 lets users rename desktops).
    /// We capture it but cannot restore it via COM.
    pub name: Option<String>,
    /// 0-based position in the Task View strip.
    pub index: usize,
}

// ─────────────────────────────────────────────────────────────
// Window entry
// ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WindowEntry {
    /// Window title at capture time.
    pub title: String,
    /// Full path to the executable, e.g. `C:\Program Files\...`
    pub exe_path: String,
    /// Command-line arguments the process was launched with.
    /// May be empty for elevated processes (WinAPI restriction).
    pub cmdline_args: Vec<String>,
    /// Working directory at capture time.
    pub working_dir: Option<String>,
    /// Virtual desktop GUID this window was on.
    pub desktop_id: String,
    /// Window position and size (in screen coordinates).
    pub rect: WindowRect,
    /// Whether the window was normal / minimized / maximised.
    pub placement: WindowPlacement,
    /// App-specific category — drives restoration logic.
    pub app_kind: AppKind,
    /// Browser tabs, populated only for AppKind::Browser entries
    /// where CDP was reachable.
    pub browser_tabs: Option<Vec<BrowserTab>>,
    /// For editor apps: the file open in this window, if determinable.
    pub open_file: Option<String>,
}

// ─────────────────────────────────────────────────────────────
// Window geometry
// ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub struct WindowRect {
    pub left: i32,
    pub top: i32,
    pub right: i32,
    pub bottom: i32,
}

impl WindowRect {
    pub fn width(&self) -> i32 {
        self.right - self.left
    }
    pub fn height(&self) -> i32 {
        self.bottom - self.top
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum WindowPlacement {
    Normal,
    Minimized,
    Maximized,
}

// ─────────────────────────────────────────────────────────────
// App classification
// ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AppKind {
    /// A Chromium-based browser (Chrome, Brave, Edge).
    /// `cdp_port` is set when we found an active DevToolsActivePort file.
    Browser {
        cdp_port: Option<u16>,
        /// Browser flavour for icon / label purposes only.
        flavor: BrowserFlavor,
    },
    /// Visual Studio Code — restores its own state; we pass the workspace arg.
    VSCode,
    /// Windows Terminal — has its own persistedWindowLayout mechanism.
    WindowsTerminal,
    /// Any app that accepts a file path as the first CLI argument.
    /// We detect open files from the window title or file handles.
    EditorWithFile,
    /// Everything else — restore by exe path + cmdline only.
    Generic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowserFlavor {
    Chrome,
    Brave,
    Edge,
    Other,
}

// ─────────────────────────────────────────────────────────────
// Browser tab (from CDP)
// ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserTab {
    /// Full URL of the tab.
    pub url: String,
    /// Tab title at capture time.
    pub title: String,
    /// CDP target / window ID.
    pub cdp_target_id: String,
    /// For YouTube tabs: `video.currentTime` in seconds, injected via CDP.
    /// On restore the URL becomes `...?t=<seconds>s`.
    pub youtube_timestamp_secs: Option<f64>,
    /// True when this tab was the active/focused tab in its window.
    pub is_active: bool,
}
