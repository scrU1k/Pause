// store.rs — atomic session persistence, pinning/naming, rotation, and listing

use crate::config::{sessions_dir, Config};
use crate::model::{SessionSnapshot, CURRENT_SCHEMA_VERSION};
use serde::Deserialize;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::{info, warn};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);
const MAX_AUTOSAVE_CHECKPOINTS: usize = 2;

/// Atomically write `bytes` to `path` via a unique temporary file in the same
/// directory, flushed with `sync_all`, then renamed over the target.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> anyhow::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("Invalid target path without parent: {}", path.display()))?;
    std::fs::create_dir_all(parent)?;

    let pid = std::process::id();
    let seq = TMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let fname = path
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("pause");
    let tmp_path = parent.join(format!(".{fname}.{pid}.{seq}.tmp"));

    let write_res = (|| -> anyhow::Result<()> {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&tmp_path)?;
        f.write_all(bytes)?;
        f.sync_all()?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = std::fs::remove_file(&tmp_path);
        return Err(e);
    }

    let mut last_err = None;
    for attempt in 0..4 {
        match std::fs::rename(&tmp_path, path) {
            Ok(()) => return Ok(()),
            Err(e) => {
                let code = e.raw_os_error().unwrap_or(0);
                if (code == 5 || code == 32) && attempt < 3 {
                    last_err = Some(e);
                    std::thread::sleep(std::time::Duration::from_millis(15));
                    continue;
                }
                let _ = std::fs::remove_file(&tmp_path);
                return Err(e.into());
            }
        }
    }
    let _ = std::fs::remove_file(&tmp_path);
    Err(last_err.unwrap().into())
}

/// Save a snapshot to disk and rotate old sessions if over the limit.
pub fn save_snapshot(snap: &SessionSnapshot, config: &Config) -> anyhow::Result<PathBuf> {
    save_snapshot_in_dir(snap, config, &sessions_dir())
}

pub fn save_snapshot_in_dir(
    snap: &SessionSnapshot,
    config: &Config,
    dir: &Path,
) -> anyhow::Result<PathBuf> {
    std::fs::create_dir_all(dir)?;

    let ts = snap.captured_at.format("%Y-%m-%d_%H-%M-%S");
    let slug = snap.trigger.slug();

    let mut path = dir.join(format!("{ts}_{slug}.json"));
    let mut suffix = 1usize;
    while path.exists() {
        path = dir.join(format!("{ts}_{slug}_{suffix:02}.json"));
        suffix += 1;
    }

    let json = serde_json::to_string_pretty(snap)?;
    write_atomic(&path, json.as_bytes())?;
    info!("Snapshot saved: {}", path.display());

    rotate_sessions_in_dir(config, dir);

    Ok(path)
}

/// Update `name` and `pinned` fields in an existing snapshot file atomically.
pub fn set_snapshot_metadata(
    session_path: &Path,
    name: Option<String>,
    pinned: bool,
) -> anyhow::Result<()> {
    let raw = std::fs::read_to_string(session_path)?;
    let mut v: serde_json::Value = serde_json::from_str(&raw)?;
    let clean_name = name.map(|s| s.trim().to_string()).filter(|s| !s.is_empty());
    v["name"] = serde_json::to_value(clean_name)?;
    v["pinned"] = serde_json::Value::Bool(pinned);
    let json = serde_json::to_string_pretty(&v)?;
    write_atomic(session_path, json.as_bytes())?;
    Ok(())
}

/// List all saved sessions, newest first (pinned items keep chronological order with pin badge).
pub fn list_sessions() -> Vec<SessionMeta> {
    list_sessions_in_dir(&sessions_dir())
}

pub fn list_sessions_in_dir(dir: &Path) -> Vec<SessionMeta> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return vec![];
    };

    let mut metas: Vec<SessionMeta> = entries
        .filter_map(|e| e.ok())
        .filter(|e| {
            e.path()
                .extension()
                .and_then(|s| s.to_str())
                .map(|s| s.eq_ignore_ascii_case("json"))
                .unwrap_or(false)
        })
        .filter_map(|e| SessionMeta::from_path(e.path()))
        .collect();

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

/// Load the newest auto-checkpoint (or newest snapshot overall if no autosave exists).
pub fn load_latest_checkpoint_meta() -> Option<SessionMeta> {
    let sessions = list_sessions();
    sessions
        .iter()
        .find(|m| m.is_autosave)
        .cloned()
        .or_else(|| sessions.into_iter().next())
}

/// Load a snapshot from a specific path, validating schema version (`1..=CURRENT_SCHEMA_VERSION`).
pub fn load_session(path: &Path) -> anyhow::Result<(SessionSnapshot, PathBuf)> {
    let json = std::fs::read_to_string(path)?;
    let snap: SessionSnapshot = serde_json::from_str(&json)?;
    if snap.schema_version == 0 || snap.schema_version > CURRENT_SCHEMA_VERSION {
        anyhow::bail!(
            "Unsupported snapshot schema_version {} (supported: 1..={CURRENT_SCHEMA_VERSION})",
            snap.schema_version
        );
    }
    Ok((snap, path.to_path_buf()))
}

/// Delete oldest unpinned sessions beyond `config.max_sessions` and keep at most
/// `MAX_AUTOSAVE_CHECKPOINTS` rolling auto-checkpoints separately.
pub fn rotate_sessions(config: &Config) {
    rotate_sessions_in_dir(config, &sessions_dir());
}

pub fn rotate_sessions_in_dir(config: &Config, dir: &Path) {
    let mut metas = list_sessions_in_dir(dir);
    // `list_sessions_in_dir` returns newest first; reverse for oldest first.
    metas.reverse();

    // 1. Rotate auto-checkpoints independently (keep MAX_AUTOSAVE_CHECKPOINTS newest unpinned).
    let autosaves: Vec<&SessionMeta> = metas.iter().filter(|m| m.is_autosave && !m.pinned).collect();
    let mut auto_count = autosaves.len();
    for meta in autosaves {
        if auto_count <= MAX_AUTOSAVE_CHECKPOINTS {
            break;
        }
        if crate::failsafe::is_restore_in_progress(&meta.path) {
            continue;
        }
        if std::fs::remove_file(&meta.path).is_ok() {
            info!("Rotated out old auto-checkpoint: {}", meta.path.display());
            auto_count -= 1;
        }
    }

    // 2. Rotate regular unpinned snapshots beyond `config.max_sessions`.
    let regular_unpinned: Vec<&SessionMeta> = metas
        .iter()
        .filter(|m| !m.is_autosave && !m.pinned)
        .collect();
    let max = config.max_sessions.clamp(3, 20);
    let mut count = regular_unpinned.len();
    for meta in regular_unpinned {
        if count <= max {
            break;
        }
        if crate::failsafe::is_restore_in_progress(&meta.path) {
            continue;
        }
        match std::fs::remove_file(&meta.path) {
            Ok(()) => {
                info!("Rotated out old session: {}", meta.path.display());
                count -= 1;
            }
            Err(e) => warn!("Could not delete old session {}: {e}", meta.path.display()),
        }
    }
}

#[derive(Deserialize, Default)]
struct SessionHeaderPeek {
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    pinned: bool,
}

/// Lightweight metadata about a saved session.
#[derive(Debug, Clone)]
pub struct SessionMeta {
    pub path: PathBuf,
    /// Bare filename like `2026-11-22_19-54-30_manual.json`
    pub filename: String,
    /// Human-readable label: "📌 22 Nov 2026 19:54:30 — Manual"
    pub label: String,
    /// Clean timestamp display for GUI cards without emoji: "22 Nov 2026 · 19:54:30"
    pub timestamp_display: String,
    /// Clean trigger label: "Manual", "Shutdown", "Sleep", "Hibernate", "Auto Checkpoint"
    pub trigger_name: &'static str,
    /// Optional custom workspace name.
    pub name: Option<String>,
    /// Whether this snapshot is pinned against rotation.
    pub pinned: bool,
    /// True for `autosave` periodic checkpoints.
    pub is_autosave: bool,
    /// Icon prefix from trigger slug.
    #[allow(dead_code)]
    pub icon: &'static str,
}

impl SessionMeta {
    pub fn from_path(path: PathBuf) -> Option<Self> {
        let filename = path.file_name()?.to_str()?.to_string();
        let stem = path.file_stem()?.to_str()?;
        let parts: Vec<&str> = stem.split('_').collect();
        if parts.len() < 3 || parts.len() > 4 {
            return None;
        }
        if parts.len() == 4 && parts[3].parse::<usize>().is_err() {
            return None;
        }

        let date = parts[0];
        let date_parts: Vec<&str> = date.split('-').collect();
        if date_parts.len() != 3 || date_parts[0].len() != 4 || date_parts[0].parse::<u32>().is_err()
        {
            return None;
        }
        let year = date_parts[0];
        let month_name = match date_parts[1] {
            "01" => "Jan",
            "02" => "Feb",
            "03" => "Mar",
            "04" => "Apr",
            "05" => "May",
            "06" => "Jun",
            "07" => "Jul",
            "08" => "Aug",
            "09" => "Sep",
            "10" => "Oct",
            "11" => "Nov",
            "12" => "Dec",
            _ => return None,
        };
        let day = date_parts[2];
        if day.len() != 2 || day.parse::<u32>().is_err() {
            return None;
        }

        let time_parts: Vec<&str> = parts[1].split('-').collect();
        if time_parts.len() != 3
            || time_parts
                .iter()
                .any(|p| p.len() != 2 || p.parse::<u32>().is_err())
        {
            return None;
        }
        let hour = time_parts[0];
        let min = time_parts[1];
        let sec = time_parts[2];

        let trigger_slug = parts[2];
        let (icon, trigger_name, is_autosave) = match trigger_slug {
            "manual" => ("📌", "Manual", false),
            "shutdown" => ("🔄", "Shutdown", false),
            "sleep" => ("💤", "Sleep", false),
            "hibernate" => ("❄️", "Hibernate", false),
            "autosave" => ("⏱", "Auto Checkpoint", true),
            _ => return None,
        };

        let peek: SessionHeaderPeek = std::fs::read_to_string(&path)
            .ok()
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();

        let suffix = if parts.len() == 4 {
            format!(" (#{})", parts[3])
        } else {
            String::new()
        };

        let timestamp_display = format!("{day} {month_name} {year} · {hour}:{min}:{sec}{suffix}");
        let name_prefix = peek
            .name
            .as_ref()
            .map(|n| format!("{n} — "))
            .unwrap_or_default();
        let pin_prefix = if peek.pinned { "★ " } else { "" };
        let label = format!(
            "{pin_prefix}{icon} {name_prefix}{day} {month_name} {year} {hour}:{min}:{sec} — {trigger_name}{suffix}"
        );

        Some(SessionMeta {
            path,
            filename,
            label,
            timestamp_display,
            trigger_name,
            name: peek.name,
            pinned: peek.pinned,
            is_autosave,
            icon,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{RestoreStatus, SnapshotTrigger};

    fn test_dir(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pause_store_{name}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    #[test]
    fn same_second_snapshots_do_not_overwrite() {
        let dir = test_dir("collision");
        let cfg = Config::default();
        let snap = SessionSnapshot::new(SnapshotTrigger::Manual);

        let p1 = save_snapshot_in_dir(&snap, &cfg, &dir).unwrap();
        let p2 = save_snapshot_in_dir(&snap, &cfg, &dir).unwrap();
        assert_ne!(p1, p2);
        assert!(p1.exists() && p2.exists());

        let listed = list_sessions_in_dir(&dir);
        assert_eq!(listed.len(), 2);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn same_second_suffixes_sort_chronologically_past_nine() {
        let dir = test_dir("collision_order");
        let cfg = Config {
            max_sessions: 20,
            ..Default::default()
        };
        let snap = SessionSnapshot::new(SnapshotTrigger::Manual);
        let mut paths = Vec::new();
        for _ in 0..12 {
            paths.push(save_snapshot_in_dir(&snap, &cfg, &dir).unwrap());
        }
        let listed = list_sessions_in_dir(&dir);
        assert_eq!(listed.len(), 12);
        assert_eq!(listed[0].path, paths[11]);
        assert_eq!(listed[11].path, paths[0]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn rotation_preserves_pinned_and_separates_autosaves() {
        let dir = test_dir("rotate");
        let cfg = Config {
            max_sessions: 3,
            ..Default::default()
        };

        let foreign = dir.join("notes.json");
        std::fs::write(&foreign, "{}").unwrap();

        let mut s1 = SessionSnapshot::new(SnapshotTrigger::Manual);
        s1.restore_status = RestoreStatus::RestoreInProgress;
        let p1 = dir.join("2026-01-01_10-00-00_manual.json");
        write_atomic(&p1, serde_json::to_string(&s1).unwrap().as_bytes()).unwrap();

        let mut s_pinned = SessionSnapshot::new(SnapshotTrigger::Manual);
        s_pinned.pinned = true;
        s_pinned.name = Some("Pinned Dev".to_string());
        let p_pin = dir.join("2026-01-02_10-00-00_manual.json");
        write_atomic(&p_pin, serde_json::to_string(&s_pinned).unwrap().as_bytes()).unwrap();

        for i in 3..=6 {
            let s = SessionSnapshot::new(SnapshotTrigger::Manual);
            let p = dir.join(format!("2026-01-0{i}_10-00-00_manual.json"));
            write_atomic(&p, serde_json::to_string(&s).unwrap().as_bytes()).unwrap();
        }

        // Save 4 autosaves; max 2 should remain without touching manual count
        for i in 1..=4 {
            let s = SessionSnapshot::new(SnapshotTrigger::AutoCheckpoint);
            let p = dir.join(format!("2026-01-0{i}_11-00-00_autosave.json"));
            write_atomic(&p, serde_json::to_string(&s).unwrap().as_bytes()).unwrap();
        }

        rotate_sessions_in_dir(&cfg, &dir);
        assert!(foreign.exists());
        assert!(p1.exists(), "RestoreInProgress sentinel must not be rotated");
        assert!(p_pin.exists(), "Pinned snapshot must not be rotated");

        let remaining = list_sessions_in_dir(&dir);
        let autosave_count = remaining.iter().filter(|m| m.is_autosave).count();
        let manual_count = remaining.iter().filter(|m| !m.is_autosave).count();
        assert_eq!(autosave_count, 2);
        assert_eq!(manual_count, 4); // 1 pinned + 3 unpinned max

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_session_rejects_future_schema() {
        let dir = test_dir("schema");
        let mut snap = SessionSnapshot::new(SnapshotTrigger::Manual);
        snap.schema_version = 99;
        let path = dir.join("2026-01-01_10-00-00_manual.json");
        write_atomic(&path, serde_json::to_string(&snap).unwrap().as_bytes()).unwrap();

        assert!(load_session(&path).is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
