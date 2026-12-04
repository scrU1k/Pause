// model.rs — Pause session snapshot data model
// All types are serde-serialisable so they round-trip through JSON.

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};

// ─────────────────────────────────────────────────────────────
// Top-level snapshot
// ─────────────────────────────────────────────────────────────

pub const CURRENT_SCHEMA_VERSION: u32 = 2;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionSnapshot {
    /// Semantic version of the snapshot format — bump when breaking changes land.
    pub schema_version: u32,
    /// Wall-clock time when the snapshot was taken.
    pub captured_at: DateTime<Local>,
    /// What caused this snapshot to be taken.
    pub trigger: SnapshotTrigger,
    /// Optional user-assigned workspace name (e.g., "Thesis Writing").
    #[serde(default)]
    pub name: Option<String>,
    /// Pinned snapshots are exempt from retention rotation.
    #[serde(default)]
    pub pinned: bool,
    /// Failsafe field: written before restore begins, cleared on completion.
    pub restore_status: RestoreStatus,
    /// Active display monitors at capture time (for cross-topology scaling).
    #[serde(default)]
    pub monitors: Vec<MonitorInfo>,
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
            name: None,
            pinned: false,
            restore_status: RestoreStatus::NotRestored,
            monitors: Vec::new(),
            virtual_desktops: Vec::new(),
            windows: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MonitorInfo {
    pub device_name: String,
    pub work_rect: WindowRect,
    pub is_primary: bool,
    pub dpi: u32,
}

// ─────────────────────────────────────────────────────────────
// What caused the snapshot
// ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum SnapshotTrigger {
    /// User clicked "Save State Now" in the tray menu.
    Manual,
    /// Auto-captured because Windows is shutting down / restarting.
    Shutdown,
    /// Auto-captured because the system is going to sleep.
    Sleep,
    /// Auto-captured because the system is hibernating.
    Hibernate,
    /// Background dirty-checked periodic checkpoint for crash recovery.
    AutoCheckpoint,
}

#[allow(dead_code)]
impl SnapshotTrigger {
    pub fn icon(&self) -> &'static str {
        match self {
            Self::Manual => "📌",
            Self::Shutdown => "🔄",
            Self::Sleep => "💤",
            Self::Hibernate => "❄️",
            Self::AutoCheckpoint => "⏱",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            Self::Manual => "Manual",
            Self::Shutdown => "Shutdown",
            Self::Sleep => "Sleep",
            Self::Hibernate => "Hibernate",
            Self::AutoCheckpoint => "Auto Checkpoint",
        }
    }

    /// Used in the session filename: `2026-11-22_19-54-30_manual.json`
    pub fn slug(&self) -> &'static str {
        match self {
            Self::Manual => "manual",
            Self::Shutdown => "shutdown",
            Self::Sleep => "sleep",
            Self::Hibernate => "hibernate",
            Self::AutoCheckpoint => "autosave",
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
    pub name: Option<String>,
    /// 0-based position in the Task View strip.
    pub index: usize,
}

// ─────────────────────────────────────────────────────────────
// Window entry
// ─────────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum TabCaptureSource {
    #[default]
    None,
    Cdp,
    LocalSessionFile,
}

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
    /// Browser tabs, populated for AppKind::Browser entries via CDP or local session files.
    pub browser_tabs: Option<Vec<BrowserTab>>,
    /// CDP browser window ID grouping tabs belonging to this OS browser window.
    #[serde(default)]
    pub browser_window_id: Option<i64>,
    /// How `browser_tabs` were obtained.
    #[serde(default)]
    pub tab_capture_source: TabCaptureSource,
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
    Browser {
        cdp_port: Option<u16>,
        flavor: BrowserFlavor,
    },
    /// Visual Studio Code — restores its own state; we pass the workspace arg.
    VSCode,
    /// Windows Terminal — has its own persistedWindowLayout mechanism.
    WindowsTerminal,
    /// Any app that accepts a file path as the first CLI argument.
    EditorWithFile,
    /// Everything else — restore by exe path + cmdline only.
    Generic,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BrowserFlavor {
    Chrome,
    Brave,
    Edge,
    Firefox,
    Other,
}

// ─────────────────────────────────────────────────────────────
// Browser tab (from CDP or local session file)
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
    pub youtube_timestamp_secs: Option<f64>,
    /// True when this tab was the active/focused tab in its window.
    pub is_active: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn v1_snapshot_deserializes_with_v2_defaults() {
        let v1_json = r#"{
            "schema_version": 1,
            "captured_at": "2026-11-22T19:54:30+05:30",
            "trigger": "Manual",
            "restore_status": "NotRestored",
            "virtual_desktops": [],
            "windows": [{
                "title": "Test",
                "exe_path": "C:\\Windows\\System32\\notepad.exe",
                "cmdline_args": [],
                "working_dir": null,
                "desktop_id": "00000000-0000-0000-0000-000000000000",
                "rect": {"left": 0, "top": 0, "right": 500, "bottom": 400},
                "placement": "Normal",
                "app_kind": "Generic",
                "browser_tabs": null,
                "open_file": null
            }]
        }"#;
        let snap: SessionSnapshot = serde_json::from_str(v1_json).unwrap();
        assert_eq!(snap.schema_version, 1);
        assert_eq!(snap.name, None);
        assert!(!snap.pinned);
        assert!(snap.monitors.is_empty());
        assert_eq!(snap.windows[0].browser_window_id, None);
        assert_eq!(snap.windows[0].tab_capture_source, TabCaptureSource::None);
    }
}
