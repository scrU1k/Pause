// restore/mod.rs — orchestrates a full or selective session restore with conflict handling

pub mod desktops;
pub mod launcher;
pub mod layout;

use crate::config::ConflictPolicy;
use crate::failsafe;
use crate::model::{
    AppKind, BrowserFlavor, BrowserTab, MonitorInfo, RestoreStatus, SessionSnapshot, WindowEntry,
};
use crate::snapshot::browsers::{get_browser_ws_url, is_valid_local_ws_url, local_http_request, restore_url};
use futures_util::{SinkExt, StreamExt};
use std::collections::{HashMap, HashSet};
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

pub struct RestoreReport {
    pub total: usize,
    pub succeeded: usize,
    pub skipped: usize,
    pub failed: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct RunningConflict {
    pub window_index: usize,
    pub title: String,
    #[allow(dead_code)]
    pub exe_path: String,
    pub live_hwnd_raw: isize,
}

#[derive(Debug, Clone, Default)]
pub struct RestoreOptions {
    /// If `Some`, only restore windows whose snapshot index is in this set.
    pub selected_windows: Option<HashSet<usize>>,
    /// Optional per-window subset of browser tab indices to restore.
    pub selected_tabs: HashMap<usize, HashSet<usize>>,
    /// Policy for non-browser apps that are already open.
    pub conflict_policy: ConflictPolicy,
}

/// Inspect live visible windows and return entries in `snap` whose non-browser
/// executables are currently running.
pub fn detect_running_conflicts(
    snap: &SessionSnapshot,
    selected_windows: Option<&HashSet<usize>>,
) -> Vec<RunningConflict> {
    let mut conflicts = Vec::new();
    let mut cache: HashMap<String, Option<isize>> = HashMap::new();

    for (idx, entry) in snap.windows.iter().enumerate() {
        if let Some(sel) = selected_windows {
            if !sel.contains(&idx) {
                continue;
            }
        }
        // Browsers open new tabs/windows alongside existing instances safely.
        if matches!(entry.app_kind, AppKind::Browser { .. }) {
            continue;
        }
        let key = entry.exe_path.to_ascii_lowercase();
        let live = *cache.entry(key).or_insert_with(|| {
            launcher::snapshot_hwnds_for_exe(&entry.exe_path)
                .into_iter()
                .next()
        });
        if let Some(hwnd_raw) = live {
            conflicts.push(RunningConflict {
                window_index: idx,
                title: entry.title.clone(),
                exe_path: entry.exe_path.clone(),
                live_hwnd_raw: hwnd_raw,
            });
        }
    }
    conflicts
}

/// Restore all windows in a session snapshot with default options.
pub async fn restore_session(
    snap: &mut SessionSnapshot,
    session_path: &std::path::Path,
) -> RestoreReport {
    restore_session_with_options(snap, session_path, RestoreOptions::default()).await
}

/// Restore a session snapshot according to `options` (selective windows/tabs + conflict policy).
pub async fn restore_session_with_options(
    snap: &mut SessionSnapshot,
    session_path: &std::path::Path,
    options: RestoreOptions,
) -> RestoreReport {
    info!("Pause: beginning restore of snapshot from {}", snap.captured_at);

    snap.restore_status = RestoreStatus::RestoreInProgress;
    if let Err(e) = failsafe::write_status(session_path, &snap.restore_status) {
        warn!("Could not write restore sentinel: {e}");
    }

    let conflicts: HashMap<usize, isize> = if matches!(
        options.conflict_policy,
        ConflictPolicy::SkipRunning | ConflictPolicy::FocusExisting
    ) {
        detect_running_conflicts(snap, options.selected_windows.as_ref())
            .into_iter()
            .map(|c| (c.window_index, c.live_hwnd_raw))
            .collect()
    } else {
        HashMap::new()
    };

    // Pre-scan which `(flavor, port)` pairs carry flat (ungrouped) CDP tabs so
    // secondary ungrouped browser windows aren't launched redundantly before the primary runs.
    let ungrouped_cdp_ports: HashSet<(String, u16)> = snap
        .windows
        .iter()
        .enumerate()
        .filter_map(|(idx, w)| {
            if let Some(sel) = &options.selected_windows {
                if !sel.contains(&idx) {
                    return None;
                }
            }
            match &w.app_kind {
                AppKind::Browser {
                    cdp_port: Some(port),
                    flavor,
                } if w.browser_window_id.is_none()
                    && w.browser_tabs.as_ref().is_some_and(|t| !t.is_empty()) =>
                {
                    Some((format!("{flavor:?}"), *port))
                }
                _ => None,
            }
        })
        .collect();

    let mut total = 0usize;
    let mut skipped = 0usize;
    let mut failed: Vec<String> = Vec::new();
    let mut restored_ungrouped_ports: HashSet<(String, u16)> = HashSet::new();
    let saved_monitors = snap.monitors.clone();

    // Restore back-to-front so the captured frontmost window remains on top (Z-order).
    for (idx, entry) in snap.windows.iter().enumerate().rev() {
        if let Some(sel) = &options.selected_windows {
            if !sel.contains(&idx) {
                continue;
            }
        }

        total += 1;

        if let Some(&live_hwnd) = conflicts.get(&idx) {
            match options.conflict_policy {
                ConflictPolicy::SkipRunning => {
                    info!("  skipped already-running: {}", entry.title);
                    skipped += 1;
                    continue;
                }
                ConflictPolicy::FocusExisting => {
                    info!("  focused existing: {}", entry.title);
                    launcher::focus_hwnd_raw(live_hwnd);
                    continue;
                }
                _ => {}
            }
        }

        let tab_filter = options.selected_tabs.get(&idx);
        let label = entry.title.clone();
        match restore_one(
            entry,
            tab_filter,
            &saved_monitors,
            &ungrouped_cdp_ports,
            &mut restored_ungrouped_ports,
        )
        .await
        {
            Ok(_) => info!("  restored: {label}"),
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

    let succeeded = total.saturating_sub(failed.len() + skipped);
    info!(
        "Pause: restore complete — {succeeded}/{total} restored, {skipped} skipped, {} failed",
        failed.len()
    );

    RestoreReport {
        total,
        succeeded,
        skipped,
        failed,
    }
}

async fn restore_one(
    entry: &WindowEntry,
    tab_filter: Option<&HashSet<usize>>,
    saved_monitors: &[MonitorInfo],
    ungrouped_cdp_ports: &HashSet<(String, u16)>,
    restored_ungrouped_ports: &mut HashSet<(String, u16)>,
) -> anyhow::Result<()> {
    match &entry.app_kind {
        AppKind::Browser { cdp_port, flavor } => {
            restore_browser(
                entry,
                *cdp_port,
                flavor,
                tab_filter,
                saved_monitors,
                ungrouped_cdp_ports,
                restored_ungrouped_ports,
            )
            .await
        }
        _ => {
            let hwnd = launcher::launch_and_wait(entry, std::time::Duration::from_secs(10)).await?;
            layout::restore_window_layout(hwnd, entry, saved_monitors)?;
            if let Err(e) = desktops::restore_desktop(hwnd, &entry.desktop_id) {
                warn!("  could not move window to desktop {}: {e}", entry.desktop_id);
            }
            Ok(())
        }
    }
}

async fn restore_browser(
    entry: &WindowEntry,
    cdp_port: Option<u16>,
    flavor: &BrowserFlavor,
    tab_filter: Option<&HashSet<usize>>,
    saved_monitors: &[MonitorInfo],
    ungrouped_cdp_ports: &HashSet<(String, u16)>,
    restored_ungrouped_ports: &mut HashSet<(String, u16)>,
) -> anyhow::Result<()> {
    let flavor_key = format!("{flavor:?}");
    let filtered_tabs: Vec<&BrowserTab> = match &entry.browser_tabs {
        Some(t) => t
            .iter()
            .enumerate()
            .filter(|(i, _)| tab_filter.map(|f| f.contains(i)).unwrap_or(true))
            .map(|(_, tab)| tab)
            .collect(),
        None => Vec::new(),
    };

    if filtered_tabs.is_empty() {
        if entry.browser_window_id.is_none() {
            if let Some(port) = cdp_port {
                let key = (flavor_key, port);
                if ungrouped_cdp_ports.contains(&key) || restored_ungrouped_ports.contains(&key) {
                    return Ok(());
                }
            }
        }
        let hwnd = launcher::launch_and_wait(entry, std::time::Duration::from_secs(10)).await?;
        layout::restore_window_layout(hwnd, entry, saved_monitors)?;
        if let Err(e) = desktops::restore_desktop(hwnd, &entry.desktop_id) {
            warn!("  could not move browser to desktop {}: {e}", entry.desktop_id);
        }
        return Ok(());
    }

    let urls: Vec<String> = filtered_tabs.iter().map(|t| restore_url(t)).collect();
    let active_idx = filtered_tabs.iter().position(|t| t.is_active);
    let has_window_grouping = entry.browser_window_id.is_some();

    if let Some(port) = cdp_port {
        if !has_window_grouping && !restored_ungrouped_ports.insert((flavor_key.clone(), port)) {
            return Ok(());
        }

        // If grouped per window, open a dedicated new window via browser-level CDP WS so
        // Window 1 (5 tabs) and Window 2 (6 tabs) stay in separate browser windows!
        if has_window_grouping {
            if let Some(browser_ws) = get_browser_ws_url(flavor, port).await {
                let existing = launcher::snapshot_hwnds_for_exe(&entry.exe_path);
                if try_open_new_window_via_cdp_ws(&browser_ws, &urls, active_idx)
                    .await
                    .is_ok()
                {
                    if let Ok(hwnd) = launcher::wait_for_window(
                        &entry.exe_path,
                        0,
                        &existing,
                        std::time::Duration::from_secs(4),
                    )
                    .await
                    {
                        let _ = layout::restore_window_layout(hwnd, entry, saved_monitors);
                        let _ = desktops::restore_desktop(hwnd, &entry.desktop_id);
                    }
                    info!(
                        "  browser window ({} tabs) restored via CDP (port {port})",
                        urls.len()
                    );
                    return Ok(());
                }
            }
        } else if try_open_tabs_via_cdp(port, &urls).await.is_ok() {
            info!("  browser tabs restored via CDP (port {port})");
            return Ok(());
        }
    }

    // Cold launch fallback: launch with `--new-window` + exact tabs for this window,
    // wait for the new HWND, and apply its exact monitor layout and virtual desktop.
    info!("  launching browser window with {} URLs", urls.len());
    let existing = launcher::snapshot_hwnds_for_exe(&entry.exe_path);
    let pid = launcher::launch_browser(
        &entry.exe_path,
        &entry.cmdline_args,
        entry.working_dir.as_deref(),
        &urls,
        cdp_port,
        true,
    )?;

    let hwnd = launcher::wait_for_window(
        &entry.exe_path,
        pid,
        &existing,
        std::time::Duration::from_secs(10),
    )
    .await?;
    layout::restore_window_layout(hwnd, entry, saved_monitors)?;
    if let Err(e) = desktops::restore_desktop(hwnd, &entry.desktop_id) {
        warn!("  could not move browser to desktop {}: {e}", entry.desktop_id);
    }
    Ok(())
}

async fn try_open_new_window_via_cdp_ws(
    browser_ws_url: &str,
    urls: &[String],
    active_idx: Option<usize>,
) -> anyhow::Result<()> {
    if !is_valid_local_ws_url(browser_ws_url) || urls.is_empty() {
        anyhow::bail!("Invalid browser WS URL or empty tabs");
    }
    let (mut ws, _) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        connect_async(browser_ws_url),
    )
    .await??;

    // 1. Create the new browser window with the first URL
    let first_id = 1u64;
    let create_req = serde_json::json!({
        "id": first_id,
        "method": "Target.createTarget",
        "params": { "url": urls[0], "newWindow": true }
    });
    ws.send(Message::Text(create_req.to_string())).await?;
    let first_target_id = read_cdp_target_id(&mut ws, first_id).await?;

    // 2. Query its CDP windowId so remaining tabs open inside this exact window
    let win_req_id = 2u64;
    let win_req = serde_json::json!({
        "id": win_req_id,
        "method": "Browser.getWindowForTarget",
        "params": { "targetId": first_target_id }
    });
    ws.send(Message::Text(win_req.to_string())).await?;
    let window_id = read_cdp_window_id(&mut ws, win_req_id).await?;

    let mut created_targets = vec![first_target_id];
    let mut msg_id = 3u64;
    for url in &urls[1..] {
        let req = serde_json::json!({
            "id": msg_id,
            "method": "Target.createTarget",
            "params": { "url": url, "windowId": window_id }
        });
        ws.send(Message::Text(req.to_string())).await?;
        if let Ok(tid) = read_cdp_target_id(&mut ws, msg_id).await {
            created_targets.push(tid);
        }
        msg_id += 1;
    }

    if let Some(a_idx) = active_idx {
        if let Some(tid) = created_targets.get(a_idx) {
            let act_req = serde_json::json!({
                "id": msg_id,
                "method": "Target.activateTarget",
                "params": { "targetId": tid }
            });
            let _ = ws.send(Message::Text(act_req.to_string())).await;
        }
    }

    let _ = ws.close(None).await;
    Ok(())
}

async fn read_cdp_response(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    expected_id: u64,
) -> anyhow::Result<serde_json::Value> {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let rem = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Some(Ok(frame)) = tokio::time::timeout(rem, ws.next()).await? else {
            break;
        };
        if let Message::Text(t) = frame {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                if v.get("id").and_then(|i| i.as_u64()) == Some(expected_id) {
                    if let Some(err) = v.get("error") {
                        anyhow::bail!("CDP error: {err}");
                    }
                    return Ok(v);
                }
            }
        }
    }
    anyhow::bail!("CDP response timeout for id {expected_id}")
}

async fn read_cdp_target_id(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    expected_id: u64,
) -> anyhow::Result<String> {
    let v = read_cdp_response(ws, expected_id).await?;
    v["result"]["targetId"]
        .as_str()
        .map(String::from)
        .ok_or_else(|| anyhow::anyhow!("Missing targetId in CDP response"))
}

async fn read_cdp_window_id(
    ws: &mut tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    expected_id: u64,
) -> anyhow::Result<i64> {
    let v = read_cdp_response(ws, expected_id).await?;
    v["result"]["windowId"]
        .as_i64()
        .ok_or_else(|| anyhow::anyhow!("Missing windowId in CDP response"))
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

    #[test]
    fn selective_window_filter_skips_unselected_entries() {
        let mut snap = SessionSnapshot::new(crate::model::SnapshotTrigger::Manual);
        snap.windows.push(WindowEntry {
            title: "Win 0".into(),
            exe_path: r"C:\nonexistent_0.exe".into(),
            cmdline_args: vec![],
            working_dir: None,
            desktop_id: "unknown".into(),
            rect: crate::model::WindowRect {
                left: 0,
                top: 0,
                right: 400,
                bottom: 300,
            },
            placement: crate::model::WindowPlacement::Normal,
            app_kind: AppKind::Generic,
            browser_tabs: None,
            browser_window_id: None,
            tab_capture_source: crate::model::TabCaptureSource::None,
            open_file: None,
        });
        snap.windows.push(WindowEntry {
            title: "Win 1".into(),
            exe_path: r"C:\nonexistent_1.exe".into(),
            cmdline_args: vec![],
            working_dir: None,
            desktop_id: "unknown".into(),
            rect: crate::model::WindowRect {
                left: 0,
                top: 0,
                right: 400,
                bottom: 300,
            },
            placement: crate::model::WindowPlacement::Normal,
            app_kind: AppKind::Generic,
            browser_tabs: None,
            browser_window_id: None,
            tab_capture_source: crate::model::TabCaptureSource::None,
            open_file: None,
        });

        let mut selected = HashSet::new();
        selected.insert(1);
        let rt = tokio::runtime::Runtime::new().unwrap();
        let tmp = std::env::temp_dir().join(format!("pause_sel_test_{}.json", std::process::id()));
        crate::store::write_atomic(&tmp, serde_json::to_string(&snap).unwrap().as_bytes())
            .unwrap();

        let report = rt.block_on(restore_session_with_options(
            &mut snap,
            &tmp,
            RestoreOptions {
                selected_windows: Some(selected),
                ..Default::default()
            },
        ));
        assert_eq!(report.total, 1);
        assert_eq!(report.failed, vec!["Win 1".to_string()]);
        let _ = std::fs::remove_file(&tmp);
    }
}
