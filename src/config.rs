// config.rs — Pause user settings, stored in %APPDATA%\Pause\config.toml

use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Config {
    /// Maximum number of session snapshots to keep.
    /// Oldest is deleted when this limit is exceeded.
    /// Range: 3–20. Default: 10.
    pub max_sessions: usize,

    /// Auto-capture a snapshot when Windows shuts down or restarts.
    /// Default: true.
    pub capture_on_shutdown: bool,

    /// Auto-capture when the system goes to sleep or hibernates.
    /// Default: false — adds delay before sleep, not recommended.
    pub capture_on_sleep: bool,

    /// Launch Pause automatically when Windows starts.
    /// Default: true.
    pub launch_at_startup: bool,

    /// Browser-specific CDP settings.
    pub browsers: BrowserConfig,

    /// Whether Pause has shown the first-launch privacy notice.
    pub privacy_notice_shown: bool,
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
        }
    }
}

impl Config {
    /// Validate and clamp fields to their allowed ranges.
    pub fn sanitize(&mut self) {
        self.max_sessions = self.max_sessions.clamp(3, 20);
    }

    /// Path to config file: `%APPDATA%\Pause\config.toml`
    pub fn path() -> PathBuf {
        data_dir().join("config.toml")
    }

    pub fn load() -> Self {
        let path = Self::path();
        if path.exists() {
            match std::fs::read_to_string(&path)
                .ok()
                .and_then(|s| toml::from_str::<Config>(&s).ok())
            {
                Some(mut cfg) => {
                    cfg.sanitize();
                    cfg
                }
                None => {
                    tracing::warn!("Failed to parse config.toml — using defaults");
                    Self::default()
                }
            }
        } else {
            Self::default()
        }
    }

    pub fn save(&self) -> anyhow::Result<()> {
        let path = Self::path();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let s = toml::to_string_pretty(self)?;
        std::fs::write(&path, s)?;
        Ok(())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BrowserConfig {
    /// If set, Pause uses this fixed port for Chrome instead of auto-discovery.
    pub chrome_port: Option<u16>,
    /// If set, Pause uses this fixed port for Brave instead of auto-discovery.
    pub brave_port: Option<u16>,
    /// If set, Pause uses this fixed port for Edge instead of auto-discovery.
    pub edge_port: Option<u16>,
}

impl Default for BrowserConfig {
    fn default() -> Self {
        Self {
            chrome_port: None,
            brave_port: None,
            edge_port: None,
        }
    }
}

/// Returns `%APPDATA%\Pause`, creating it if needed.
pub fn data_dir() -> PathBuf {
    let base = std::env::var("APPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|_| {
            dirs::data_dir().unwrap_or_else(|| PathBuf::from("."))
        });
    base.join("Pause")
}

/// Returns `%APPDATA%\Pause\sessions\`
pub fn sessions_dir() -> PathBuf {
    data_dir().join("sessions")
}
