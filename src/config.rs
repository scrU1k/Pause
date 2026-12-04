// config.rs — Pause user settings, stored in %APPDATA%\Pause\config.toml

use serde::{Deserialize, Serialize};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum ConflictPolicy {
    #[default]
    Ask,
    SkipRunning,
    FocusExisting,
    LaunchDuplicate,
}

impl ConflictPolicy {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ask => "Ask before restoring",
            Self::SkipRunning => "Skip already-running apps",
            Self::FocusExisting => "Focus existing windows",
            Self::LaunchDuplicate => "Launch duplicates anyway",
        }
    }
}

fn default_true() -> bool {
    true
}

fn default_checkpoint_mins() -> u16 {
    10
}

fn default_capture_hotkey() -> String {
    "Ctrl+Alt+Shift+P".to_string()
}

fn default_excluded_exes() -> Vec<String> {
    vec![
        "discord.exe".to_string(),
        "steamwebhelper.exe".to_string(),
        "spotify.exe".to_string(),
        "nvidia overlay.exe".to_string(),
    ]
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Maximum number of manual/shutdown session snapshots to keep.
    /// Range: 3–20. Default: 10.
    pub max_sessions: usize,

    /// Auto-capture a snapshot when Windows shuts down or restarts.
    pub capture_on_shutdown: bool,

    /// Auto-capture when the system goes to sleep or hibernates.
    pub capture_on_sleep: bool,

    /// Launch Pause automatically when Windows starts.
    pub launch_at_startup: bool,

    /// Browser-specific CDP settings.
    pub browsers: BrowserConfig,

    /// Whether Pause has shown the first-launch privacy notice.
    pub privacy_notice_shown: bool,

    /// Exe basenames or full paths to exclude from snapshot capture.
    #[serde(default = "default_excluded_exes")]
    pub excluded_exes: Vec<String>,

    /// Redact sensitive tokens/secrets in captured CLI args and URLs before saving.
    #[serde(default = "default_true")]
    pub redact_secrets: bool,

    /// Periodic dirty-checked auto-checkpoint interval in minutes (0 = disabled).
    #[serde(default = "default_checkpoint_mins")]
    pub auto_checkpoint_mins: u16,

    /// Register global capture hotkey in the tray daemon.
    #[serde(default = "default_true")]
    pub hotkey_enabled: bool,

    /// Global capture hotkey combination (e.g., "Ctrl+Alt+Shift+P").
    #[serde(default = "default_capture_hotkey")]
    pub capture_hotkey: String,

    /// How restore handles applications that are already running.
    #[serde(default)]
    pub conflict_policy: ConflictPolicy,

    /// Closing the GUI window minimizes to tray (spawns/keeps tray daemon) instead of exiting.
    #[serde(default = "default_true")]
    pub minimize_to_tray_on_close: bool,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            max_sessions: 10,
            capture_on_shutdown: true,
            capture_on_sleep: false,
            launch_at_startup: true,
            browsers: BrowserConfig::default(),
            privacy_notice_shown: false,
            excluded_exes: default_excluded_exes(),
            redact_secrets: true,
            auto_checkpoint_mins: default_checkpoint_mins(),
            hotkey_enabled: true,
            capture_hotkey: default_capture_hotkey(),
            conflict_policy: ConflictPolicy::Ask,
            minimize_to_tray_on_close: true,
        }
    }
}

impl Config {
    /// Validate and clamp fields to their allowed ranges.
    pub fn sanitize(&mut self) {
        self.max_sessions = self.max_sessions.clamp(3, 20);
        self.auto_checkpoint_mins = self.auto_checkpoint_mins.min(120);
        if self.capture_hotkey.trim().is_empty() {
            self.capture_hotkey = default_capture_hotkey();
        }
        self.excluded_exes = self
            .excluded_exes
            .iter()
            .map(|s| s.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .collect();
        if self.browsers.chrome_port == Some(0) {
            self.browsers.chrome_port = None;
        }
        if self.browsers.brave_port == Some(0) {
            self.browsers.brave_port = None;
        }
        if self.browsers.edge_port == Some(0) {
            self.browsers.edge_port = None;
        }
    }

    pub fn is_exe_excluded(&self, exe_path: &str) -> bool {
        let full_lower = exe_path.to_ascii_lowercase();
        let base_lower = Path::new(&full_lower)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("");
        self.excluded_exes
            .iter()
            .any(|ex| ex == &full_lower || ex == base_lower)
    }

    /// Path to config file: `%APPDATA%\Pause\config.toml`
    pub fn path() -> PathBuf {
        data_dir().join("config.toml")
    }

    pub fn load() -> Self {
        Self::load_checked().0
    }

    /// Load config from disk, returning any parse/read warning rather than silently discarding it.
    pub fn load_checked() -> (Self, Option<String>) {
        Self::load_from_path(&Self::path())
    }

    pub fn load_from_path(path: &Path) -> (Self, Option<String>) {
        if !path.exists() {
            return (Self::default(), None);
        }
        match std::fs::read_to_string(path) {
            Ok(raw) => match toml::from_str::<Config>(&raw) {
                Ok(mut cfg) => {
                    cfg.sanitize();
                    (cfg, None)
                }
                Err(e) => {
                    let msg = format!("Failed to parse {}: {e} — using defaults", path.display());
                    tracing::warn!("{msg}");
                    (Self::default(), Some(msg))
                }
            },
            Err(e) => {
                let msg = format!("Failed to read {}: {e} — using defaults", path.display());
                tracing::warn!("{msg}");
                (Self::default(), Some(msg))
            }
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        self.save_to_path(&Self::path())
    }

    pub fn save_to_path(&self, path: &Path) -> anyhow::Result<()> {
        let mut copy = self.clone();
        copy.sanitize();
        let s = toml::to_string_pretty(&copy)?;
        crate::store::write_atomic(path, s.as_bytes())?;
        Ok(())
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BrowserConfig {
    /// If set, Pause uses this fixed port for Chrome instead of auto-discovery.
    pub chrome_port: Option<u16>,
    /// If set, Pause uses this fixed port for Brave instead of auto-discovery.
    pub brave_port: Option<u16>,
    /// If set, Pause uses this fixed port for Edge instead of auto-discovery.
    pub edge_port: Option<u16>,
}

/// Returns `%APPDATA%\Pause`, avoiding unsafe current-working-directory fallbacks.
pub fn data_dir() -> PathBuf {
    let base = std::env::var("APPDATA")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(dirs::data_dir)
        .or_else(|| dirs::home_dir().map(|h| h.join("AppData").join("Roaming")))
        .unwrap_or_else(std::env::temp_dir);
    base.join("Pause")
}

/// Returns `%APPDATA%\Pause\sessions\`
pub fn sessions_dir() -> PathBuf {
    data_dir().join("sessions")
}

/// Register or unregister Pause (`pause.exe tray`) in HKCU\...\Run.
pub fn sync_launch_at_startup(enabled: bool) -> anyhow::Result<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows::core::PCWSTR;
    use windows::Win32::System::Registry::{
        RegCloseKey, RegDeleteValueW, RegOpenKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER,
        KEY_SET_VALUE, REG_SZ,
    };

    let subkey: Vec<u16> = OsStr::new(r"Software\Microsoft\Windows\CurrentVersion\Run")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let value_name: Vec<u16> = OsStr::new("Pause")
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    unsafe {
        let mut hkey = HKEY::default();
        let status = RegOpenKeyExW(
            HKEY_CURRENT_USER,
            PCWSTR(subkey.as_ptr()),
            0,
            KEY_SET_VALUE,
            &mut hkey,
        );
        if status.is_err() {
            anyhow::bail!("RegOpenKeyExW failed: {status:?}");
        }

        let res = if enabled {
            let exe = std::env::current_exe()?;
            let cmd = format!("\"{}\" tray", exe.display());
            let wide: Vec<u16> = OsStr::new(&cmd)
                .encode_wide()
                .chain(std::iter::once(0))
                .collect();
            let bytes =
                std::slice::from_raw_parts(wide.as_ptr() as *const u8, wide.len() * 2);
            RegSetValueExW(hkey, PCWSTR(value_name.as_ptr()), 0, REG_SZ, Some(bytes))
        } else {
            let st = RegDeleteValueW(hkey, PCWSTR(value_name.as_ptr()));
            if st.0 == 2 {
                windows::Win32::Foundation::ERROR_SUCCESS
            } else {
                st
            }
        };

        let _ = RegCloseKey(hkey);
        if res.is_err() {
            anyhow::bail!("Registry update failed: {res:?}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sanitize_clamps_max_sessions_and_zero_ports() {
        let mut cfg = Config {
            max_sessions: 1,
            auto_checkpoint_mins: 999,
            browsers: BrowserConfig {
                chrome_port: Some(0),
                brave_port: Some(9222),
                edge_port: Some(0),
            },
            ..Default::default()
        };
        cfg.sanitize();
        assert_eq!(cfg.max_sessions, 3);
        assert_eq!(cfg.auto_checkpoint_mins, 120);
        assert_eq!(cfg.browsers.chrome_port, None);
        assert_eq!(cfg.browsers.brave_port, Some(9222));
        assert_eq!(cfg.browsers.edge_port, None);

        cfg.max_sessions = 99;
        cfg.sanitize();
        assert_eq!(cfg.max_sessions, 20);
    }

    #[test]
    fn load_malformed_toml_returns_warning_and_defaults() {
        let dir = std::env::temp_dir().join(format!("pause_cfg_test_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, "max_sessions = [not valid").unwrap();

        let (cfg, warn) = Config::load_from_path(&path);
        assert!(warn.is_some());
        assert_eq!(cfg.max_sessions, 10);
        assert!(cfg.redact_secrets);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_and_reload_round_trip() {
        let dir = std::env::temp_dir().join(format!("pause_cfg_rt_{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");

        let mut cfg = Config {
            max_sessions: 15,
            redact_secrets: false,
            conflict_policy: ConflictPolicy::SkipRunning,
            ..Default::default()
        };
        cfg.browsers.chrome_port = Some(9222);
        cfg.save_to_path(&path).unwrap();

        let (loaded, warn) = Config::load_from_path(&path);
        assert!(warn.is_none());
        assert_eq!(loaded.max_sessions, 15);
        assert!(!loaded.redact_secrets);
        assert_eq!(loaded.conflict_policy, ConflictPolicy::SkipRunning);
        assert_eq!(loaded.browsers.chrome_port, Some(9222));

        let _ = std::fs::remove_dir_all(&dir);
    }
}
