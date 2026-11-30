// restore/mod.rs — orchestrates a full session restore

pub mod desktops;
pub mod launcher;
pub mod layout;

use crate::failsafe;
use crate::model::{AppKind, RestoreStatus, SessionSnapshot, WindowEntry};
use crate::snapshot::browsers::{local_http_request, restore_url};
use std::collections::HashSet;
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

    snap.restore_status = RestoreStatus::RestoreInProgress;
    if let Err(e) = failsafe::write_status(session_path, &snap.restore_status) {
        warn!("Could not write restore sentinel: {e}");
    }

    // Pre-scan which `(flavor, port)` pairs already have a primary entry carrying CDP tabs.
    // Because we iterate back-to-front (`.rev()`), secondary entries (`browser_tabs: None`)
    // would otherwise be visited BEFORE the primary entry and trigger duplicate launches!
    let cdp_ports_with_tabs: HashSet<(String, u16)> = snap
        .windows
        .iter()
        .filter_map(|w| match &w.app_kind {
            AppKind::Browser {
                cdp_port: Some(port),
                flavor,
            } if w.browser_tabs.as_ref().is_some_and(|t| !t.is_empty()) => {
                Some((format!("{flavor:?}"), *port))
            }
            _ => None,
        })
        .collect();

    let total = snap.windows.len();
    let mut failed: Vec<String> = Vec::new();
    let mut restored_cdp_ports: HashSet<(String, u16)> = HashSet::new();

    // Restore back-to-front so the captured frontmost window remains on top (Z-order).
    for entry in snap.windows.iter().rev() {
        let label = entry.title.clone();
        match restore_one(entry, &cdp_ports_with_tabs, &mut restored_cdp_ports).await {
            Ok(_) => {
                info!("  restored: {label}");
            }
            Err(e) => {
                warn!("  failed: {label} — {e}");
                failed.push(label);
            }
        }
    }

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

    RestoreReport {
        total,
        succeeded,
        failed,
    }
}

/// Restore a single window entry.
async fn restore_one(
    entry: &WindowEntry,
    cdp_ports_with_tabs: &HashSet<(String, u16)>,
    restored_cdp_ports: &mut HashSet<(String, u16)>,
) -> anyhow::Result<()> {
    match &entry.app_kind {
        AppKind::Browser { cdp_port, flavor } => {
            restore_browser(
                entry,
                *cdp_port,
                &format!("{flavor:?}"),
                cdp_ports_with_tabs,
                restored_cdp_ports,
            )
            .await
        }
        _ => {
            let hwnd = launcher::launch_and_wait(entry, std::time::Duration::from_secs(10)).await?;
            layout::restore_window_layout(hwnd, entry)?;
            if let Err(e) = desktops::restore_desktop(hwnd, &entry.desktop_id) {
                warn!("  could not move window to desktop {}: {e}", entry.desktop_id);
            }
            Ok(())
        }
    }
}

/// Restore a browser: open tabs via verified CDP if the browser is running,
/// otherwise launch with URLs + preserved profile args and apply layout/desktop,
/// or launch bare exe when no tabs were captured.
async fn restore_browser(
    entry: &WindowEntry,
    cdp_port: Option<u16>,
    flavor_key: &str,
    cdp_ports_with_tabs: &HashSet<(String, u16)>,
    restored_cdp_ports: &mut HashSet<(String, u16)>,
) -> anyhow::Result<()> {
    let tabs = match &entry.browser_tabs {
        Some(t) if !t.is_empty() => t,
        _ => {
            // Skip secondary window entries covered by a primary CDP-tab entry on the same browser.
            if let Some(port) = cdp_port {
                let key = (flavor_key.to_string(), port);
                if cdp_ports_with_tabs.contains(&key) || restored_cdp_ports.contains(&key) {
                    return Ok(());
                }
            }
            let hwnd = launcher::launch_and_wait(entry, std::time::Duration::from_secs(10)).await?;
            layout::restore_window_layout(hwnd, entry)?;
            if let Err(e) = desktops::restore_desktop(hwnd, &entry.desktop_id) {
                warn!("  could not move browser to desktop {}: {e}", entry.desktop_id);
            }
            return Ok(());
        }
    };

    let urls: Vec<String> = tabs.iter().map(restore_url).collect();

    if let Some(port) = cdp_port {
        let key = (flavor_key.to_string(), port);
        if !restored_cdp_ports.insert(key) {
            return Ok(());
        }
        match try_open_tabs_via_cdp(port, &urls).await {
            Ok(()) => {
                info!("  browser tabs restored via CDP (port {port})");
                return Ok(());
            }
            Err(e) => {
                warn!("  CDP tab restore on port {port} unavailable ({e}) — launching browser");
            }
        }
    }

    info!("  launching browser with {} URLs", urls.len());
    let existing = launcher::snapshot_hwnds_for_exe(&entry.exe_path);
    let pid = launcher::launch_browser(
        &entry.exe_path,
        &entry.cmdline_args,
        entry.working_dir.as_deref(),
        &urls,
        cdp_port,
    )?;

    if let Some(hwnd) = launcher::wait_for_window(
        &entry.exe_path,
        pid,
        &existing,
        std::time::Duration::from_secs(10),
    )
    .await
    {
        layout::restore_window_layout(hwnd, entry)?;
        if let Err(e) = desktops::restore_desktop(hwnd, &entry.desktop_id) {
            warn!("  could not move browser to desktop {}: {e}", entry.desktop_id);
        }
        Ok(())
    } else {
        anyhow::bail!("Browser window did not appear within 10s")
    }
}

/// Percent-encode unsafe/control characters so an arbitrary URL cannot break HTTP request lines.
fn encode_request_query_url(url: &str) -> anyhow::Result<String> {
    if url.chars().any(|c| matches!(c, '\r' | '\n' | '\0')) {
        anyhow::bail!("URL contains forbidden control characters");
    }
    let mut out = String::with_capacity(url.len());
    for byte in url.as_bytes() {
        match *byte {
            b' ' | b'"' | b'<' | b'>' | b'\\' | b'^' | b'`' | b'{' | b'|' | b'}' => {
                out.push_str(&format!("%{byte:02X}"));
            }
            0x00..=0x1F | 0x7F..=0xFF => {
                out.push_str(&format!("%{byte:02X}"));
            }
            b => out.push(b as char),
        }
    }
    Ok(out)
}

/// Verify CDP is active on `port` via `/json/version`, then open tabs via `PUT /json/new?<url>`.
async fn try_open_tabs_via_cdp(port: u16, urls: &[String]) -> anyhow::Result<()> {
    let (ver_status, ver_body) = local_http_request(port, "GET", "/json/version").await?;
    if !(200..300).contains(&ver_status) || !ver_body.contains("Protocol-Version") {
        anyhow::bail!("Port {port} did not identify as a Chromium CDP endpoint");
    }

    for url in urls {
        let safe_url = encode_request_query_url(url)?;
        let target = format!("/json/new?{safe_url}");
        let (status, _) = local_http_request(port, "PUT", &target).await?;
        if !(200..300).contains(&status) {
            anyhow::bail!("CDP /json/new returned HTTP {status}");
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_crlf_in_cdp_url_and_encodes_spaces() {
        assert!(encode_request_query_url("https://example.com\r\nEvil: 1").is_err());
        assert_eq!(
            encode_request_query_url("https://example.com/a b").unwrap(),
            "https://example.com/a%20b"
        );
    }
}
