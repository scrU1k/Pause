// store.rs — session file rotation and listing

use crate::config::{sessions_dir, Config};
use crate::model::SessionSnapshot;
use std::path::{Path, PathBuf};
use tracing::{info, warn};

/// Save a snapshot to disk and rotate old sessions if over the limit.
pub fn save_snapshot(snap: &SessionSnapshot, config: &Config) -> anyhow::Result<PathBuf> {
    let dir = sessions_dir();
    std::fs::create_dir_all(&dir)?;

    // Filename: 2026-11-22_19-54-30_manual.json
    let ts = snap.captured_at.format("%Y-%m-%d_%H-%M-%S");
    let slug = snap.trigger.slug();
    let filename = format!("{ts}_{slug}.json");
    let path = dir.join(&filename);

    let json = serde_json::to_string_pretty(snap)?;
    std::fs::write(&path, json)?;
    info!("Snapshot saved: {}", path.display());

    // Rotate: delete oldest sessions beyond the limit.
    rotate_sessions(config);

    Ok(path)
}

/// List all saved sessions, newest first.
pub fn list_sessions() -> Vec<SessionMeta> {
    let dir = sessions_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return vec![];
    };

    let mut metas: Vec<SessionMeta> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s == "json")
                .unwrap_or(false)
        })
        .filter_map(|e| SessionMeta::from_path(e.path()))
        .collect();

    // Newest first.
    metas.sort_by(|a, b| b.filename.cmp(&a.filename));
    metas
}

/// Load the most recent session snapshot.
#[allow(dead_code)]
pub fn load_latest() -> anyhow::Result<(SessionSnapshot, PathBuf)> {
    let sessions = list_sessions();
    let meta = sessions
        .into_iter()
        .next()
        .ok_or_else(|| anyhow::anyhow!("No saved sessions found"))?;
    load_session(&meta.path)
}

/// Load a snapshot from a specific path.
pub fn load_session(path: &Path) -> anyhow::Result<(SessionSnapshot, PathBuf)> {
    let json = std::fs::read_to_string(path)?;
    let snap: SessionSnapshot = serde_json::from_str(&json)?;
    Ok((snap, path.to_path_buf()))
}

/// Delete oldest sessions until we're at or below `config.max_sessions`.
fn rotate_sessions(config: &Config) {
    let dir = sessions_dir();
    let Ok(entries) = std::fs::read_dir(&dir) else {
        return;
    };

    let mut paths: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s == "json")
                .unwrap_or(false)
        })
        .map(|e| e.path())
        .collect();

    // Sort oldest first (filename is timestamp-prefixed so lexicographic works).
    paths.sort();

    let max = config.max_sessions;
    while paths.len() > max {
        let oldest = paths.remove(0);
        match std::fs::remove_file(&oldest) {
            Ok(()) => info!("Rotated out old session: {}", oldest.display()),
            Err(e) => warn!("Could not delete old session {}: {e}", oldest.display()),
        }
    }
}

/// Lightweight metadata about a saved session (no full deserialization).
#[derive(Debug, Clone)]
pub struct SessionMeta {
    pub path: PathBuf,
    /// Bare filename like `2026-11-22_19-54-30_manual.json`
    pub filename: String,
    /// Human-readable label: "22 Nov 19:54 — Manual"
    pub label: String,
    /// Icon prefix from trigger slug.
    #[allow(dead_code)]
    pub icon: &'static str,
}

impl SessionMeta {
    fn from_path(path: PathBuf) -> Option<Self> {
        let filename = path.file_name()?.to_str()?.to_string();
        // Parse: YYYY-MM-DD_HH-MM-SS_<trigger>.json
        let stem = path.file_stem()?.to_str()?;
        let parts: Vec<&str> = stem.split('_').collect();
        if parts.len() < 3 {
            return None;
        }
        let date = parts[0]; // 2026-11-22
        let time_parts: Vec<&str> = parts[1].split('-').collect();
        let hour = time_parts.first().copied().unwrap_or("00");
        let min = time_parts.get(1).copied().unwrap_or("00");
        let _sec = time_parts.get(2).copied().unwrap_or("00");
        let trigger_slug = parts[2];

        // Build human label: "22 Nov 19:54 — Manual"
        let (icon, trigger_name) = match trigger_slug {
            "manual" => ("📌", "Manual"),
            "shutdown" => ("🔄", "Shutdown"),
            "sleep" => ("💤", "Sleep"),
            "hibernate" => ("❄️", "Hibernate"),
            _ => ("📋", "Snapshot"),
        };

        // Parse date components for display.
        let date_parts: Vec<&str> = date.split('-').collect();
        let month_name = match date_parts.get(1).copied().unwrap_or("") {
            "01" => "Jan", "02" => "Feb", "03" => "Mar", "04" => "Apr",
            "05" => "May", "06" => "Jun", "07" => "Jul", "08" => "Aug",
            "09" => "Sep", "10" => "Oct", "11" => "Nov", "12" => "Dec",
            _ => "???",
        };
        let day = date_parts.get(2).copied().unwrap_or("?");
        let label = format!(
            "{icon} {day} {month_name} {hour}:{min} — {trigger_name}"
        );

        Some(SessionMeta {
            path,
            filename,
            label,
            icon,
        })
    }
}
