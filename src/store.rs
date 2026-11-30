// store.rs — atomic session persistence, rotation, and listing

use crate::config::{sessions_dir, Config};
use crate::model::{SessionSnapshot, CURRENT_SCHEMA_VERSION};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use tracing::{info, warn};

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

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

    // Retry briefly on transient Windows AV/Explorer sharing/access violations.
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

    // Avoid same-second filename collisions with zero-padded suffix for chronological sorting.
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

/// List all saved sessions, newest first.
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

/// Load a snapshot from a specific path, validating schema version.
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

/// Delete oldest sessions until we're at or below `config.max_sessions`.
pub fn rotate_sessions(config: &Config) {
    rotate_sessions_in_dir(config, &sessions_dir());
}

pub fn rotate_sessions_in_dir(config: &Config, dir: &Path) {
    let mut metas = list_sessions_in_dir(dir);
    // `list_sessions_in_dir` returns newest first; reverse for oldest first.
    metas.reverse();

    let max = config.max_sessions.clamp(3, 20);
    let mut count = metas.len();
    for meta in metas {
        if count <= max {
            break;
        }
        // Never silently prune a session holding an active/crashed restore sentinel.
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

/// Lightweight metadata about a saved session (no full deserialization).
#[derive(Debug, Clone)]
pub struct SessionMeta {
    pub path: PathBuf,
    /// Bare filename like `2026-11-22_19-54-30_manual.json`
    pub filename: String,
    /// Human-readable label: "📌 22 Nov 2026 19:54:30 — Manual"
    pub label: String,
    /// Clean timestamp display for GUI cards without emoji: "22 Nov 2026 · 19:54:30"
    pub timestamp_display: String,
    /// Clean trigger label: "Manual", "Shutdown", "Sleep", "Hibernate"
    pub trigger_name: &'static str,
    /// Icon prefix from trigger slug.
    #[allow(dead_code)]
    pub icon: &'static str,
}

impl SessionMeta {
    pub fn from_path(path: PathBuf) -> Option<Self> {
        let filename = path.file_name()?.to_str()?.to_string();
        // Parse: YYYY-MM-DD_HH-MM-SS_<trigger>[_<n>].json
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
        if date_parts.len() != 3 || date_parts[0].len() != 4 || date_parts[0].parse::<u32>().is_err() {
            return None;
        }
        let year = date_parts[0];
        let month_name = match date_parts[1] {
            "01" => "Jan", "02" => "Feb", "03" => "Mar", "04" => "Apr",
            "05" => "May", "06" => "Jun", "07" => "Jul", "08" => "Aug",
            "09" => "Sep", "10" => "Oct", "11" => "Nov", "12" => "Dec",
            _ => return None,
        };
        let day = date_parts[2];
        if day.len() != 2 || day.parse::<u32>().is_err() {
            return None;
        }

        let time_parts: Vec<&str> = parts[1].split('-').collect();
        if time_parts.len() != 3 || time_parts.iter().any(|p| p.len() != 2 || p.parse::<u32>().is_err()) {
            return None;
        }
        let hour = time_parts[0];
        let min = time_parts[1];
        let sec = time_parts[2];

        let trigger_slug = parts[2];
        let (icon, trigger_name) = match trigger_slug {
            "manual" => ("📌", "Manual"),
            "shutdown" => ("🔄", "Shutdown"),
            "sleep" => ("💤", "Sleep"),
            "hibernate" => ("❄️", "Hibernate"),
            _ => return None,
        };

        let suffix = if parts.len() == 4 {
            format!(" (#{})", parts[3])
        } else {
            String::new()
        };

        let timestamp_display = format!("{day} {month_name} {year} · {hour}:{min}:{sec}{suffix}");
        let label = format!(
            "{icon} {day} {month_name} {year} {hour}:{min}:{sec} — {trigger_name}{suffix}"
        );

        Some(SessionMeta {
            path,
            filename,
            label,
            timestamp_display,
            trigger_name,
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
    fn rotation_ignores_unrelated_json_and_preserves_in_progress() {
        let dir = test_dir("rotate");
        let cfg = Config {
            max_sessions: 3,
            ..Default::default()
        };

        // Unrelated JSON must survive rotation
        let foreign = dir.join("notes.json");
        std::fs::write(&foreign, "{}").unwrap();

        let mut s1 = SessionSnapshot::new(SnapshotTrigger::Manual);
        s1.restore_status = RestoreStatus::RestoreInProgress;
        let p1 = dir.join("2026-01-01_10-00-00_manual.json");
        write_atomic(&p1, serde_json::to_string(&s1).unwrap().as_bytes()).unwrap();

        for i in 2..=5 {
            let s = SessionSnapshot::new(SnapshotTrigger::Manual);
            let p = dir.join(format!("2026-01-0{i}_10-00-00_manual.json"));
            write_atomic(&p, serde_json::to_string(&s).unwrap().as_bytes()).unwrap();
        }

        rotate_sessions_in_dir(&cfg, &dir);
        assert!(foreign.exists());
        assert!(p1.exists(), "RestoreInProgress sentinel must not be rotated");
        assert_eq!(list_sessions_in_dir(&dir).len(), 3);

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
