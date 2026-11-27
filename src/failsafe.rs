// failsafe.rs — crash sentinel and restore verification

use crate::model::RestoreStatus;
use std::path::{Path, PathBuf};
use tracing::warn;

/// Write just the `restore_status` field back to an existing session JSON atomically.
pub fn write_status(session_path: &Path, status: &RestoreStatus) -> anyhow::Result<()> {
    let raw = std::fs::read_to_string(session_path)?;
    let mut v: serde_json::Value = serde_json::from_str(&raw)?;
    v["restore_status"] = serde_json::to_value(status)?;
    let json = serde_json::to_string_pretty(&v)?;
    crate::store::write_atomic(session_path, json.as_bytes())?;
    Ok(())
}

/// Returns true if the given snapshot file has a `RestoreInProgress` sentinel.
pub fn is_restore_in_progress(path: &Path) -> bool {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return false;
    };
    let Ok(v) = serde_json::from_str::<serde_json::Value>(&raw) else {
        return false;
    };
    if v["restore_status"].as_str() == Some("RestoreInProgress") {
        return true;
    }
    v["restore_status"].get("RestoreInProgress").is_some()
}

/// Scan all saved sessions (newest first) for any dangling `RestoreInProgress` sentinel.
pub fn check_incomplete_restore() -> Vec<PathBuf> {
    check_incomplete_restore_in_dir(&crate::config::sessions_dir())
}

pub fn check_incomplete_restore_in_dir(dir: &Path) -> Vec<PathBuf> {
    let sessions = crate::store::list_sessions_in_dir(dir);
    let mut found = Vec::new();
    for meta in sessions {
        if is_restore_in_progress(&meta.path) {
            warn!("Incomplete restore detected in: {}", meta.path.display());
            found.push(meta.path);
        }
    }
    found
}

/// Clear a dangling `RestoreInProgress` sentinel after user dismisses the warning.
pub fn dismiss_incomplete_restore(session_path: &Path) -> anyhow::Result<()> {
    write_status(
        session_path,
        &RestoreStatus::RestorePartial {
            failed: vec!["Interrupted before completion (dismissed)".to_string()],
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{SessionSnapshot, SnapshotTrigger};

    #[test]
    fn finds_incomplete_restore_even_when_newer_session_exists() {
        let dir = std::env::temp_dir().join(format!("pause_failsafe_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        let older = dir.join("2026-01-01_10-00-00_manual.json");
        let newer = dir.join("2026-01-02_10-00-00_manual.json");

        let s_old = SessionSnapshot::new(SnapshotTrigger::Manual);
        let s_new = SessionSnapshot::new(SnapshotTrigger::Manual);
        crate::store::write_atomic(&older, serde_json::to_string(&s_old).unwrap().as_bytes()).unwrap();
        crate::store::write_atomic(&newer, serde_json::to_string(&s_new).unwrap().as_bytes()).unwrap();

        write_status(&older, &RestoreStatus::RestoreInProgress).unwrap();

        let found = check_incomplete_restore_in_dir(&dir);
        assert_eq!(found, vec![older.clone()]);

        dismiss_incomplete_restore(&older).unwrap();
        assert!(check_incomplete_restore_in_dir(&dir).is_empty());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
