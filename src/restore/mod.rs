// restore/mod.rs — orchestrates a full session restore

pub mod desktops;
pub mod launcher;
pub mod layout;

use crate::failsafe;
use crate::model::{RestoreStatus, SessionSnapshot, WindowEntry};
use crate::snapshot::browsers::restore_url;
use crate::model::AppKind;
use tracing::{info, warn};

pub struct RestoreReport {
    pub total: usize,
    pub succeeded: usize,
    pub failed: Vec<String>,
}

/// Restore a session snapshot. Marks restore-in-progress before starting
/// and restore-complete (or partial) when done — this is the failsafe sentinel.
pub async fn restore_session(
    snap: &mut SessionSnapshot,
    session_path: &std::path::Path,
) -> RestoreReport {
    info!("Pause: beginning restore of snapshot from {}", snap.captured_at);

    // ── Failsafe: mark in-progress before we touch anything ──────────────────
    snap.restore_status = RestoreStatus::RestoreInProgress;
    if let Err(e) = failsafe::write_status(session_path, &snap.restore_status) {
        warn!("Could not write restore sentinel: {e}");
    }

    let total = snap.windows.len();
    let mut failed: Vec<String> = Vec::new();

    for entry in &snap.windows {
        let label = entry.title.clone();
        match restore_one(entry).await {
            Ok(_) => {
                info!("  restored: {label}");
            }
            Err(e) => {
                warn!("  failed: {label} — {e}");
                failed.push(label);
            }
        }
    }

    // ── Failsafe: mark complete / partial ─────────────────────────────────────
    snap.restore_status = if failed.is_empty() {
        RestoreStatus::RestoreComplete
    } else {
        RestoreStatus::RestorePartial {
            failed: failed.clone(),
        }
    };
    if let Err(e) = failsafe::write_status(session_path, &snap.restore_status) {
        warn!("Could not write restore status: {e}");
    }

    let succeeded = total - failed.len();
    info!(
        "Pause: restore complete — {succeeded}/{total} succeeded, {} failed",
        failed.len()
    );

    RestoreReport { total, succeeded, failed }
}

/// Restore a single window entry.
async fn restore_one(entry: &WindowEntry) -> anyhow::Result<()> {
    match &entry.app_kind {
        AppKind::Browser { cdp_port, .. } => {
            restore_browser(entry, *cdp_port).await
        }
        _ => {
            // Launch the process.
            let hwnd = launcher::launch_and_wait(entry, std::time::Duration::from_secs(10)).await?;
            // Restore window position.
            if let Some(hwnd) = hwnd {
                layout::restore_window_layout(hwnd, entry)?;
                // Move to the correct virtual desktop.
                if let Err(e) = desktops::restore_desktop(hwnd, &entry.desktop_id) {
                    warn!("  could not move window to desktop {}: {e}", entry.desktop_id);
                }
            }
            Ok(())
        }
    }
}

/// Restore a browser: open tabs via CDP if the browser is running,
/// otherwise launch with URLs as arguments.
async fn restore_browser(
    entry: &WindowEntry,
    cdp_port: Option<u16>,
) -> anyhow::Result<()> {
    let tabs = match &entry.browser_tabs {
        Some(t) if !t.is_empty() => t,
        _ => return Ok(()), // nothing to restore
    };

    let urls: Vec<String> = tabs.iter().map(|t| restore_url(t)).collect();

    // Try CDP first (browser already running).
    if let Some(port) = cdp_port {
        if try_open_tabs_via_cdp(port, &urls).await.is_ok() {
            info!("  browser tabs restored via CDP (port {port})");
            return Ok(());
        }
    }

    // Fallback: launch browser with URLs as arguments.
    info!("  launching browser with {} URLs as args", urls.len());
    launcher::launch_browser(&entry.exe_path, &urls, cdp_port)?;
    Ok(())
}

/// Open tabs in a running browser via CDP Target.createTarget.
async fn try_open_tabs_via_cdp(port: u16, urls: &[String]) -> anyhow::Result<()> {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpStream;

    for url in urls {
        // POST /json/new?<url>  — CDP shorthand to open a new tab.
        let mut stream = TcpStream::connect(format!("127.0.0.1:{port}")).await?;
        let request = format!(
            "PUT /json/new?{url} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        stream.write_all(request.as_bytes()).await?;
        let mut _resp = String::new();
        stream.read_to_string(&mut _resp).await?;
    }
    Ok(())
}
