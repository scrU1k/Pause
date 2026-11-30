// snapshot/mod.rs — orchestrates a full session capture

pub mod apps;
pub mod browsers;
pub mod desktops;
pub mod windows;

use crate::config::BrowserConfig;
use crate::model::{SessionSnapshot, SnapshotTrigger};
use std::time::Duration;
use tracing::{error, info, warn};

/// Capture the full current session and return a populated snapshot.
#[allow(dead_code)]
pub async fn capture_all(trigger: SnapshotTrigger) -> SessionSnapshot {
    capture_all_with_config(trigger, &BrowserConfig::default()).await
}

pub async fn capture_all_with_config(
    trigger: SnapshotTrigger,
    browser_cfg: &BrowserConfig,
) -> SessionSnapshot {
    capture_all_with_budget(trigger, browser_cfg, None).await
}

/// Capture virtual desktops + windows synchronously first, then enrich browser tabs via CDP
/// within an optional `cdp_budget` so a slow/closing browser during Windows shutdown never
/// discards already-captured desktop and window state.
pub async fn capture_all_with_budget(
    trigger: SnapshotTrigger,
    browser_cfg: &BrowserConfig,
    cdp_budget: Option<Duration>,
) -> SessionSnapshot {
    let mut snap = SessionSnapshot::new(trigger);

    info!("Pause: starting snapshot (trigger={:?})", snap.trigger);

    match desktops::enumerate_virtual_desktops() {
        Ok(desktops) => {
            info!("  virtual desktops: {}", desktops.len());
            snap.virtual_desktops = desktops;
        }
        Err(e) => {
            warn!("  virtual desktop enumeration failed: {e} — desktop assignments will be lost");
        }
    }

    match windows::enumerate_windows() {
        Ok(mut entries) => {
            info!("  windows captured: {}", entries.len());
            for entry in &mut entries {
                apps::classify_and_enrich(entry);
            }
            snap.windows = entries;
        }
        Err(e) => {
            error!("  window enumeration failed: {e}");
        }
    }

    match cdp_budget {
        Some(budget) => {
            if tokio::time::timeout(budget, browsers::attach_tabs(&mut snap.windows, browser_cfg))
                .await
                .is_err()
            {
                warn!("  CDP tab capture timed out after {:?} — saving window snapshot anyway", budget);
            }
        }
        None => {
            browsers::attach_tabs(&mut snap.windows, browser_cfg).await;
        }
    }

    info!(
        "Pause: snapshot complete — {} windows, {} desktops",
        snap.windows.len(),
        snap.virtual_desktops.len()
    );

    snap
}
