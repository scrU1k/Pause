// snapshot/mod.rs — orchestrates a full session capture

pub mod apps;
pub mod browsers;
pub mod desktops;
pub mod monitors;
pub mod session_files;
pub mod windows;

use crate::config::Config;
use crate::model::{SessionSnapshot, SnapshotTrigger};
use std::time::Duration;
use tracing::{error, info, warn};

/// Capture the full current session using full `Config` (exclusions, secret redaction, browser ports).
pub async fn capture_all_with_config(
    trigger: SnapshotTrigger,
    cfg: &Config,
) -> SessionSnapshot {
    capture_all_with_budget(trigger, cfg, None).await
}

/// Capture monitors + virtual desktops + windows synchronously first, apply exclusions/redaction,
/// then enrich browser tabs via CDP / local session files within an optional `cdp_budget`.
pub async fn capture_all_with_budget(
    trigger: SnapshotTrigger,
    cfg: &Config,
    cdp_budget: Option<Duration>,
) -> SessionSnapshot {
    let mut snap = SessionSnapshot::new(trigger);

    info!("Pause: starting snapshot (trigger={:?})", snap.trigger);

    snap.monitors = monitors::enumerate_monitors();
    info!("  monitors: {}", snap.monitors.len());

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
            entries.retain(|e| !cfg.is_exe_excluded(&e.exe_path));
            info!("  windows captured (after exclusions): {}", entries.len());
            for entry in &mut entries {
                if cfg.redact_secrets {
                    entry.cmdline_args = entry
                        .cmdline_args
                        .iter()
                        .map(|a| browsers::redact_cmdline_arg(a))
                        .collect();
                }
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
            if tokio::time::timeout(
                budget,
                browsers::attach_tabs(&mut snap.windows, &cfg.browsers, cfg.redact_secrets),
            )
            .await
            .is_err()
            {
                warn!(
                    "  CDP tab capture timed out after {:?} — saving window snapshot anyway",
                    budget
                );
            }
        }
        None => {
            browsers::attach_tabs(&mut snap.windows, &cfg.browsers, cfg.redact_secrets).await;
        }
    }

    info!(
        "Pause: snapshot complete — {} windows, {} desktops",
        snap.windows.len(),
        snap.virtual_desktops.len()
    );

    snap
}
