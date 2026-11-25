// failsafe.rs — crash sentinel and restore verification

use crate::model::RestoreStatus;
use std::path::Path;
use tracing::warn;

/// Write just the `restore_status` field back to an existing session JSON.
/// We do a full re-parse + re-serialize to avoid partial writes corrupting the file.
pub fn write_status(session_path: &Path, status: &RestoreStatus) -> anyhow::Result<()> {
    let raw = std::fs::read_to_string(session_path)?;
    let mut v: serde_json::Value = serde_json::from_str(&raw)?;
    v["restore_status"] = serde_json::to_value(status)?;
    std::fs::write(session_path, serde_json::to_string_pretty(&v)?)?;
    Ok(())
}

/// Check the most recent session for a dangling RestoreInProgress sentinel.
/// Returns Some(path) if the last restore didn't complete cleanly.
pub fn check_incomplete_restore() -> Option<std::path::PathBuf> {
    let sessions = crate::store::list_sessions();
    let latest = sessions.into_iter().next()?;

    let raw = std::fs::read_to_string(&latest.path).ok()?;
    let v: serde_json::Value = serde_json::from_str(&raw).ok()?;

    // Check if restore_status == "RestoreInProgress"
    let status = v["restore_status"].as_str().unwrap_or("");
    if status == "RestoreInProgress" {
        warn!(
            "Incomplete restore detected in: {}",
            latest.path.display()
        );
        return Some(latest.path);
    }
    // Also handle the tagged-enum JSON form: {"RestoreInProgress": null}
    if v["restore_status"].get("RestoreInProgress").is_some() {
        return Some(latest.path);
    }

    None
}
