// snapshot/mod.rs — orchestrates a full session capture

pub mod apps;
pub mod browsers;
pub mod desktops;
pub mod windows;

use crate::config::BrowserConfig;
use crate::model::{SessionSnapshot, SnapshotTrigger};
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
    let mut snap = SessionSnapshot::new(trigger);

    info!("Pause: starting snapshot (trigger={:?})", snap.trigger);

    // 1. Enumerate virtual desktops (must come before windows so we
    //    have the GUID→index mapping ready).
    match desktops::enumerate_virtual_desktops() {
        Ok(desktops) => {
            info!("  virtual desktops: {}", desktops.len());
            snap.virtual_desktops = desktops;
        }
        Err(e) => {
            warn!("  virtual desktop enumeration failed: {e} — desktop assignments will be lost");
        }
    }

    // 2. Enumerate all visible top-level windows.
    match windows::enumerate_windows() {
        Ok(mut entries) => {
            info!("  windows captured: {}", entries.len());

            // 3. Enrich each window with app-kind detection and open-file.
            for entry in &mut entries {
                apps::classify_and_enrich(entry);
            }

            snap.windows = entries;
        }
        Err(e) => {
            error!("  window enumeration failed: {e}");
        }
    }

    // 4. Browser tabs via CDP (async — connect to 127.0.0.1 only).
    browsers::attach_tabs(&mut snap.windows, browser_cfg).await;

    info!(
        "Pause: snapshot complete — {} windows, {} desktops",
        snap.windows.len(),
        snap.virtual_desktops.len()
    );

    snap
}
