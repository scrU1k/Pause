// snapshot/browsers.rs — capture browser tabs via CDP (grouped per window)
// with read-only local session-file fallback and secret redaction.
//
// PRIVACY: ALL network calls in this file go strictly to 127.0.0.1 / [::1] only.

use crate::config::BrowserConfig;
use crate::model::{
    AppKind, BrowserFlavor, BrowserTab, TabCaptureSource, WindowEntry, WindowRect,
};
use crate::snapshot::session_files;
use futures_util::{SinkExt, StreamExt};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
use tokio_tungstenite::connect_async;
use tokio_tungstenite::tungstenite::Message;
use tracing::{debug, info, warn};

const MAX_HTTP_RESPONSE_BYTES: usize = 8 * 1024 * 1024; // 8 MiB safety cap

// ─── Port discovery ───────────────────────────────────────────────────────────

fn devtools_active_port_paths(flavor: &BrowserFlavor) -> Vec<PathBuf> {
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    if local.trim().is_empty() {
        return vec![];
    }
    match flavor {
        BrowserFlavor::Chrome => vec![
            PathBuf::from(&local).join("Google/Chrome/User Data/DevToolsActivePort"),
            PathBuf::from(&local).join("Google/Chrome SxS/User Data/DevToolsActivePort"),
        ],
        BrowserFlavor::Brave => vec![
            PathBuf::from(&local).join("BraveSoftware/Brave-Browser/User Data/DevToolsActivePort"),
        ],
        BrowserFlavor::Edge => vec![
            PathBuf::from(&local).join("Microsoft/Edge/User Data/DevToolsActivePort"),
        ],
        BrowserFlavor::Firefox | BrowserFlavor::Other => vec![],
    }
}

fn configured_port(flavor: &BrowserFlavor, cfg: &BrowserConfig) -> Option<u16> {
    match flavor {
        BrowserFlavor::Chrome => cfg.chrome_port,
        BrowserFlavor::Brave => cfg.brave_port,
        BrowserFlavor::Edge => cfg.edge_port,
        BrowserFlavor::Firefox | BrowserFlavor::Other => None,
    }
}

fn extract_cdp_port_from_cmdline(args: &[String]) -> Option<u16> {
    let mut iter = args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if let Some(val) = arg.strip_prefix("--remote-debugging-port=") {
            if let Ok(port) = val.trim().parse::<u16>() {
                if port > 0 {
                    return Some(port);
                }
            }
        } else if arg == "--remote-debugging-port" {
            if let Some(val) = iter.next() {
                if let Ok(port) = val.trim().parse::<u16>() {
                    if port > 0 {
                        return Some(port);
                    }
                }
            }
        }
    }
    None
}

fn read_cdp_port(flavor: &BrowserFlavor) -> Option<u16> {
    for path in devtools_active_port_paths(flavor) {
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Some(first_line) = content.lines().next() {
                if let Ok(port) = first_line.trim().parse::<u16>() {
                    if port > 0 {
                        debug!("CDP port for {:?}: {}", flavor, port);
                        return Some(port);
                    }
                }
            }
        }
    }
    None
}

fn read_devtools_ws_path(flavor: &BrowserFlavor, port: u16) -> Option<String> {
    for path in devtools_active_port_paths(flavor) {
        if let Ok(content) = std::fs::read_to_string(&path) {
            let mut lines = content.lines();
            let p = lines.next().and_then(|l| l.trim().parse::<u16>().ok());
            let ws_path = lines.next().map(|l| l.trim().to_string());
            if p == Some(port) {
                if let Some(w) = ws_path.filter(|s| s.starts_with('/')) {
                    return Some(format!("ws://127.0.0.1:{port}{w}"));
                }
            }
        }
    }
    None
}

// ─── Strict localhost WebSocket URL validation ────────────────────────────────

pub fn is_valid_local_ws_url(ws_url: &str) -> bool {
    let Some(rest) = ws_url.strip_prefix("ws://") else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') {
        return false;
    }
    if let Some(port_str) = authority.strip_prefix("127.0.0.1:") {
        !port_str.is_empty() && port_str.parse::<u16>().is_ok()
    } else if authority == "127.0.0.1" || authority == "[::1]" {
        true
    } else if let Some(port_str) = authority.strip_prefix("[::1]:") {
        !port_str.is_empty() && port_str.parse::<u16>().is_ok()
    } else {
        false
    }
}

// ─── HTTP GET/PUT to localhost ────────────────────────────────────────────────

pub async fn local_http_request(
    port: u16,
    method: &str,
    target_path: &str,
) -> anyhow::Result<(u16, String)> {
    use tokio::net::TcpStream;

    let mut stream = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        TcpStream::connect(format!("127.0.0.1:{port}")),
    )
    .await
    .map_err(|_| anyhow::anyhow!("CDP connect timeout on port {port}"))??;

    let request = format!(
        "{method} {target_path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    tokio::time::timeout(
        std::time::Duration::from_secs(2),
        stream.write_all(request.as_bytes()),
    )
    .await
    .map_err(|_| anyhow::anyhow!("CDP write timeout on port {port}"))??;

    let mut raw = Vec::new();
    let mut limited = stream.take((MAX_HTTP_RESPONSE_BYTES + 1) as u64);
    tokio::time::timeout(std::time::Duration::from_secs(2), limited.read_to_end(&mut raw))
        .await
        .map_err(|_| anyhow::anyhow!("CDP read timeout on port {port}"))??;

    if raw.len() > MAX_HTTP_RESPONSE_BYTES {
        anyhow::bail!("CDP HTTP response exceeded {MAX_HTTP_RESPONSE_BYTES} bytes");
    }

    let split_pos = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| anyhow::anyhow!("Malformed HTTP response from 127.0.0.1:{port}"))?;

    let headers = String::from_utf8_lossy(&raw[..split_pos]);
    let body_bytes = &raw[split_pos + 4..];

    let status_line = headers.lines().next().unwrap_or("");
    let status_code = status_line
        .split_whitespace()
        .nth(1)
        .and_then(|s| s.parse::<u16>().ok())
        .ok_or_else(|| anyhow::anyhow!("Invalid HTTP status line: {status_line}"))?;

    let is_chunked = headers.lines().any(|l| {
        let low = l.to_ascii_lowercase();
        low.starts_with("transfer-encoding:") && low.contains("chunked")
    });

    let decoded_body = if is_chunked {
        let decoded_bytes = decode_chunked_bytes(body_bytes)?;
        String::from_utf8_lossy(&decoded_bytes).into_owned()
    } else {
        String::from_utf8_lossy(body_bytes).into_owned()
    };

    Ok((status_code, decoded_body))
}

fn decode_chunked_bytes(mut rest: &[u8]) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::new();
    while let Some(pos) = rest.windows(2).position(|w| w == b"\r\n") {
        let size_line = std::str::from_utf8(&rest[..pos])
            .map_err(|_| anyhow::anyhow!("Non-UTF-8 chunk size line"))?;
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let size = usize::from_str_radix(size_hex, 16)
            .map_err(|_| anyhow::anyhow!("Invalid chunk size: {size_hex}"))?;
        let after_size = &rest[pos + 2..];
        if size == 0 {
            break;
        }
        if after_size.len() < size {
            anyhow::bail!("Truncated chunked HTTP response");
        }
        out.extend_from_slice(&after_size[..size]);
        let rem = &after_size[size..];
        rest = rem.strip_prefix(b"\r\n").unwrap_or(rem);
    }
    Ok(out)
}

async fn fetch_tab_list(port: u16) -> anyhow::Result<Vec<CdpTarget>> {
    let (status, body) = local_http_request(port, "GET", "/json").await?;
    if !(200..300).contains(&status) {
        anyhow::bail!("CDP /json returned HTTP {status}");
    }
    let targets: Vec<CdpTarget> = serde_json::from_str(&body)?;
    Ok(targets)
}

/// Fetch the browser-level CDP WebSocket URL from `/json/version` (or `DevToolsActivePort`).
pub async fn get_browser_ws_url(flavor: &BrowserFlavor, port: u16) -> Option<String> {
    if let Ok((status, body)) = local_http_request(port, "GET", "/json/version").await {
        if (200..300).contains(&status) {
            if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body) {
                if let Some(ws) = v["webSocketDebuggerUrl"].as_str() {
                    if is_valid_local_ws_url(ws) {
                        return Some(ws.to_string());
                    }
                }
            }
        }
    }
    read_devtools_ws_path(flavor, port).filter(|u| is_valid_local_ws_url(u))
}

#[derive(Debug, serde::Deserialize)]
struct CdpTarget {
    id: String,
    #[serde(rename = "type")]
    kind: String,
    url: String,
    title: String,
    #[serde(rename = "webSocketDebuggerUrl")]
    ws_url: Option<String>,
}

// ─── Browser-level CDP window grouping ────────────────────────────────────────

type WsStream =
    tokio_tungstenite::WebSocketStream<tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>>;

async fn cdp_call(
    ws: &mut WsStream,
    msg_id: u64,
    method: &str,
    params: serde_json::Value,
) -> Option<serde_json::Value> {
    let payload = serde_json::json!({
        "id": msg_id,
        "method": method,
        "params": params,
    });
    if ws.send(Message::Text(payload.to_string())).await.is_err() {
        return None;
    }

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(Some(Ok(frame))) = tokio::time::timeout(remaining, ws.next()).await else {
            break;
        };
        match frame {
            Message::Text(t) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                    if v.get("id").and_then(|id| id.as_u64()) == Some(msg_id) {
                        return Some(v);
                    }
                }
            }
            Message::Ping(p) => {
                let _ = ws.send(Message::Pong(p)).await;
            }
            Message::Close(_) => break,
            _ => {}
        }
    }
    None
}

async fn map_targets_to_cdp_windows(
    browser_ws_url: &str,
    target_ids: &[String],
) -> (HashMap<String, i64>, HashMap<i64, WindowRect>) {
    let mut target_to_win: HashMap<String, i64> = HashMap::new();
    let mut win_bounds: HashMap<i64, WindowRect> = HashMap::new();

    if !is_valid_local_ws_url(browser_ws_url) {
        return (target_to_win, win_bounds);
    }

    let Ok(Ok((mut ws, _))) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        connect_async(browser_ws_url),
    )
    .await
    else {
        return (target_to_win, win_bounds);
    };

    for (id, tid) in (1u64..).zip(target_ids.iter()) {
        if let Some(resp) = cdp_call(
            &mut ws,
            id,
            "Browser.getWindowForTarget",
            serde_json::json!({ "targetId": tid }),
        )
        .await
        {
            if let Some(wid) = resp["result"]["windowId"].as_i64() {
                target_to_win.insert(tid.clone(), wid);
                if let std::collections::hash_map::Entry::Vacant(e) = win_bounds.entry(wid) {
                    let b = &resp["result"]["bounds"];
                    if let (Some(l), Some(t), Some(w), Some(h)) = (
                        b["left"].as_i64(),
                        b["top"].as_i64(),
                        b["width"].as_i64(),
                        b["height"].as_i64(),
                    ) {
                        e.insert(WindowRect {
                            left: l as i32,
                            top: t as i32,
                            right: (l + w) as i32,
                            bottom: (t + h) as i32,
                        });
                    }
                }
            }
        }
    }

    let _ = ws.close(None).await;
    (target_to_win, win_bounds)
}

fn rect_distance(a: &WindowRect, b: &WindowRect) -> i64 {
    (a.left - b.left).abs() as i64
        + (a.top - b.top).abs() as i64
        + (a.width() - b.width()).abs() as i64
        + (a.height() - b.height()).abs() as i64
}

// ─── WebSocket CDP call for YouTube timestamp ─────────────────────────────────

fn is_youtube_watch_url(raw_url: &str) -> bool {
    let Some(rest) = raw_url
        .strip_prefix("https://")
        .or_else(|| raw_url.strip_prefix("http://"))
    else {
        return false;
    };
    let (host, path_and_q) = rest.split_once('/').unwrap_or((rest, ""));
    let host_no_port = host.split(':').next().unwrap_or("").to_ascii_lowercase();
    let is_yt_host = matches!(
        host_no_port.as_str(),
        "youtube.com" | "www.youtube.com" | "m.youtube.com" | "music.youtube.com"
    );
    is_yt_host
        && (path_and_q == "watch"
            || path_and_q.starts_with("watch?")
            || path_and_q.starts_with("watch/"))
}

async fn get_youtube_timestamp(ws_url: &str) -> Option<f64> {
    if !is_valid_local_ws_url(ws_url) {
        warn!("Rejected non-loopback CDP WebSocket URL");
        return None;
    }

    let (mut ws, _) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        connect_async(ws_url),
    )
    .await
    .ok()?
    .ok()?;

    let resp = cdp_call(
        &mut ws,
        1,
        "Runtime.evaluate",
        serde_json::json!({
            "expression": "document.querySelector('video') ? document.querySelector('video').currentTime : -1",
            "returnByValue": true
        }),
    )
    .await;

    let _ = ws.close(None).await;

    let time = resp?["result"]["result"]["value"].as_f64()?;
    if time > 0.0 && time.is_finite() {
        Some(time)
    } else {
        None
    }
}

// ─── Secret redaction ─────────────────────────────────────────────────────────

const SENSITIVE_KEYS: &[&str] = &[
    "token",
    "access_token",
    "refresh_token",
    "id_token",
    "code",
    "secret",
    "client_secret",
    "api_key",
    "apikey",
    "password",
    "passwd",
    "sig",
    "auth",
    "session_id",
];

pub fn redact_url_secrets(raw_url: &str) -> String {
    let (without_frag, frag) = match raw_url.split_once('#') {
        Some((u, f)) => (u, Some(f)),
        None => (raw_url, None),
    };
    let Some((base, query)) = without_frag.split_once('?') else {
        return raw_url.to_string();
    };
    let redacted_params: Vec<String> = query
        .split('&')
        .map(|pair| {
            if let Some((k, _)) = pair.split_once('=') {
                let kl = k.to_ascii_lowercase();
                if SENSITIVE_KEYS.iter().any(|sk| kl == *sk || kl.ends_with(&format!("_{sk}"))) {
                    return format!("{k}=[REDACTED]");
                }
            }
            pair.to_string()
        })
        .collect();
    let mut out = format!("{base}?{}", redacted_params.join("&"));
    if let Some(f) = frag {
        out.push('#');
        out.push_str(f);
    }
    out
}

pub fn redact_cmdline_arg(arg: &str) -> String {
    if let Some((k, _)) = arg.split_once('=') {
        let kl = k.trim_start_matches('-').to_ascii_lowercase().replace('-', "_");
        if SENSITIVE_KEYS.iter().any(|sk| kl.contains(sk)) {
            return format!("{k}=[REDACTED]");
        }
    }
    arg.to_string()
}

// ─── Main entry point ─────────────────────────────────────────────────────────

/// Capture browser tabs via CDP (grouped per browser window when available) and
/// fall back to read-only local session files when CDP is unavailable.
pub async fn attach_tabs(
    windows: &mut [WindowEntry],
    browser_cfg: &BrowserConfig,
    redact_secrets: bool,
) {
    let sem = Arc::new(Semaphore::new(4));

    // Group WindowEntry indices by (flavor, discovered_port)
    let mut cdp_groups: BTreeMap<(String, u16), (BrowserFlavor, Vec<usize>)> = BTreeMap::new();
    let mut non_cdp_groups: BTreeMap<String, (BrowserFlavor, Vec<usize>)> = BTreeMap::new();

    for (idx, entry) in windows.iter().enumerate() {
        let AppKind::Browser { cdp_port, flavor } = &entry.app_kind else {
            continue;
        };
        let discovered = (*cdp_port)
            .or_else(|| extract_cdp_port_from_cmdline(&entry.cmdline_args))
            .or_else(|| configured_port(flavor, browser_cfg))
            .or_else(|| read_cdp_port(flavor));

        if let Some(port) = discovered {
            cdp_groups
                .entry((format!("{flavor:?}"), port))
                .or_insert_with(|| (flavor.clone(), Vec::new()))
                .1
                .push(idx);
        } else {
            non_cdp_groups
                .entry(format!("{flavor:?}"))
                .or_insert_with(|| (flavor.clone(), Vec::new()))
                .1
                .push(idx);
        }
    }

    // 1. CDP groups (with per-window grouping)
    for ((_, port), (flavor, indices)) in cdp_groups {
        let Ok(targets) = fetch_tab_list(port).await else {
            warn!("CDP /json failed on port {port} — falling back to local session file");
            non_cdp_groups
                .entry(format!("{flavor:?}"))
                .or_insert_with(|| (flavor.clone(), Vec::new()))
                .1
                .extend(indices);
            continue;
        };

        for &idx in &indices {
            if let AppKind::Browser { cdp_port, .. } = &mut windows[idx].app_kind {
                *cdp_port = Some(port);
            }
        }

        let page_targets: Vec<CdpTarget> = targets
            .into_iter()
            .filter(|t| {
                t.kind == "page"
                    && !t.url.starts_with("devtools://")
                    && !t.url.starts_with("chrome-extension://")
                    && !t.url.starts_with("edge://")
                    && t.url != "about:blank"
            })
            .collect();

        let target_ids: Vec<String> = page_targets.iter().map(|t| t.id.clone()).collect();
        let (target_to_win, win_bounds) =
            if let Some(browser_ws) = get_browser_ws_url(&flavor, port).await {
                map_targets_to_cdp_windows(&browser_ws, &target_ids).await
            } else {
                (HashMap::new(), HashMap::new())
            };

        let mut tasks = Vec::with_capacity(page_targets.len());
        for target in page_targets {
            let sem_clone = Arc::clone(&sem);
            let wid = target_to_win.get(&target.id).copied();
            tasks.push(tokio::spawn(async move {
                let yt_timestamp = if is_youtube_watch_url(&target.url) {
                    if let Some(ws) = &target.ws_url {
                        let _permit = sem_clone.acquire().await.ok();
                        get_youtube_timestamp(ws).await
                    } else {
                        None
                    }
                } else {
                    None
                };
                let url = if redact_secrets {
                    redact_url_secrets(&target.url)
                } else {
                    target.url
                };
                (
                    wid,
                    BrowserTab {
                        url,
                        title: target.title,
                        cdp_target_id: target.id,
                        youtube_timestamp_secs: yt_timestamp,
                        is_active: false,
                    },
                )
            }));
        }

        let mut tabs_by_win: BTreeMap<i64, Vec<BrowserTab>> = BTreeMap::new();
        let mut ungrouped_tabs: Vec<BrowserTab> = Vec::new();
        for task in tasks {
            if let Ok((wid_opt, tab)) = task.await {
                if let Some(wid) = wid_opt {
                    tabs_by_win.entry(wid).or_default().push(tab);
                } else {
                    ungrouped_tabs.push(tab);
                }
            }
        }

        if tabs_by_win.is_empty() {
            // Browser-level grouping unavailable: attach flat tab list to primary window
            if let Some(&first_idx) = indices.first() {
                info!(
                    "CDP {:?} port {}: {} tabs captured (flat)",
                    flavor,
                    port,
                    ungrouped_tabs.len()
                );
                windows[first_idx].browser_tabs = Some(ungrouped_tabs);
                windows[first_idx].tab_capture_source = TabCaptureSource::Cdp;
            }
            continue;
        }

        // Match each CDP windowId to the closest WindowEntry by bounds (greedy closest match)
        let mut remaining_entries: HashSet<usize> = indices.iter().copied().collect();
        for (wid, mut tabs) in tabs_by_win {
            let target_idx = if let Some(b_rect) = win_bounds.get(&wid) {
                remaining_entries
                    .iter()
                    .copied()
                    .min_by_key(|&i| rect_distance(&windows[i].rect, b_rect))
            } else {
                remaining_entries.iter().copied().min()
            };

            if let Some(entry_idx) = target_idx {
                remaining_entries.remove(&entry_idx);
                if !ungrouped_tabs.is_empty() {
                    tabs.append(&mut ungrouped_tabs);
                }
                windows[entry_idx].browser_window_id = Some(wid);
                windows[entry_idx].tab_capture_source = TabCaptureSource::Cdp;
                windows[entry_idx].browser_tabs = Some(tabs);
            } else if let Some(&first_idx) = indices.first() {
                windows[first_idx]
                    .browser_tabs
                    .get_or_insert_with(Vec::new)
                    .extend(tabs);
            }
        }

        info!(
            "CDP {:?} port {}: tabs grouped across {} window(s)",
            flavor,
            port,
            indices.len()
        );
    }

    // 2. Offline local session-file fallback for non-CDP browsers (Chrome/Brave/Edge/Firefox)
    for (_, (flavor, indices)) in non_cdp_groups {
        let Some(&first_idx) = indices.first() else {
            continue;
        };
        let cmdline = windows[first_idx].cmdline_args.clone();
        let mut local_wins = session_files::read_local_browser_windows(&flavor, &cmdline);
        if local_wins.is_empty() {
            continue;
        }
        if redact_secrets {
            for lw in &mut local_wins {
                for t in &mut lw.tabs {
                    t.url = redact_url_secrets(&t.url);
                }
            }
        }

        // Match local session windows strictly by window title so stale/unmatched
        // local session windows never attach phantom tabs onto unrelated OS windows.
        let mut remaining_local: Vec<Option<session_files::LocalBrowserWindow>> =
            local_wins.into_iter().map(Some).collect();
        let mut attached_count = 0usize;

        for &entry_idx in &indices {
            let win_title_lower = windows[entry_idx].title.to_ascii_lowercase();
            let matched_pos = remaining_local.iter().position(|opt| {
                let Some(lw) = opt else {
                    return false;
                };
                lw.tabs.iter().any(|t| {
                    let tl = t.title.trim().to_ascii_lowercase();
                    !tl.is_empty() && win_title_lower.contains(&tl)
                })
            });

            if let Some(pos) = matched_pos {
                if let Some(lw) = remaining_local[pos].take() {
                    windows[entry_idx].browser_window_id = Some(lw.window_id);
                    windows[entry_idx].tab_capture_source = TabCaptureSource::LocalSessionFile;
                    windows[entry_idx].browser_tabs = Some(lw.tabs);
                    attached_count += 1;
                }
            }
        }
        info!(
            "Local session fallback for {:?}: matched {} of {} open window(s)",
            flavor,
            attached_count,
            indices.len()
        );
    }
}

/// Build the URL to restore a browser tab, preserving `#fragment` and appending `?t=Xs` for YouTube.
pub fn restore_url(tab: &BrowserTab) -> String {
    let Some(secs) = tab.youtube_timestamp_secs else {
        return tab.url.clone();
    };
    if !secs.is_finite() || secs <= 0.0 {
        return tab.url.clone();
    }

    let (without_frag, frag) = match tab.url.split_once('#') {
        Some((u, f)) => (u, Some(f)),
        None => (tab.url.as_str(), None),
    };
    let (base, query) = match without_frag.split_once('?') {
        Some((b, q)) => (b, Some(q)),
        None => (without_frag, None),
    };

    let other_params: Vec<&str> = query
        .unwrap_or("")
        .split('&')
        .filter(|p| !p.is_empty() && !p.starts_with("t="))
        .collect();

    let mut url = format!("{base}?t={secs:.0}s");
    for p in other_params {
        url.push('&');
        url.push_str(p);
    }
    if let Some(f) = frag {
        url.push('#');
        url.push_str(f);
    }
    url
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_spoofed_localhost_ws_urls() {
        assert!(is_valid_local_ws_url("ws://127.0.0.1:9222/devtools/page/1"));
        assert!(is_valid_local_ws_url("ws://127.0.0.1/devtools/page/1"));
        assert!(is_valid_local_ws_url("ws://[::1]:9222/devtools/page/1"));

        assert!(!is_valid_local_ws_url("ws://127.0.0.1.evil.com/x"));
        assert!(!is_valid_local_ws_url("ws://127.0.0.1@evil.com/x"));
        assert!(!is_valid_local_ws_url("wss://127.0.0.1:9222/x"));
        assert!(!is_valid_local_ws_url("ws://example.com:9222/x"));
    }

    #[test]
    fn restore_url_preserves_fragment_and_avoids_trailing_ampersand() {
        let t1 = BrowserTab {
            url: "https://www.youtube.com/watch?v=abc&t=12s#player".to_string(),
            title: "YT".to_string(),
            cdp_target_id: "1".to_string(),
            youtube_timestamp_secs: Some(45.0),
            is_active: false,
        };
        assert_eq!(restore_url(&t1), "https://www.youtube.com/watch?t=45s&v=abc#player");

        let t2 = BrowserTab {
            url: "https://www.youtube.com/watch?t=10".to_string(),
            title: "YT".to_string(),
            cdp_target_id: "2".to_string(),
            youtube_timestamp_secs: Some(30.0),
            is_active: false,
        };
        assert_eq!(restore_url(&t2), "https://www.youtube.com/watch?t=30s");
    }

    #[test]
    fn decode_chunked_body_works_across_split_utf8() {
        let raw = b"2\r\n\xF0\x9F\r\n2\r\n\x94\xA5\r\n0\r\n\r\n";
        let decoded = decode_chunked_bytes(raw).unwrap();
        assert_eq!(String::from_utf8(decoded).unwrap(), "🔥");
    }

    #[test]
    fn extracts_cdp_port_from_cmdline_flags() {
        assert_eq!(
            extract_cdp_port_from_cmdline(&[
                "chrome.exe".into(),
                "--remote-debugging-port=9333".into(),
            ]),
            Some(9333)
        );
        assert_eq!(
            extract_cdp_port_from_cmdline(&[
                "chrome.exe".into(),
                "--remote-debugging-port".into(),
                "9444".into(),
            ]),
            Some(9444)
        );
    }

    #[test]
    fn redacts_sensitive_url_params_and_cli_flags() {
        assert_eq!(
            redact_url_secrets("https://app.test/cb?code=secret123&view=1#top"),
            "https://app.test/cb?code=[REDACTED]&view=1#top"
        );
        assert_eq!(
            redact_cmdline_arg("--api-key=supersecret"),
            "--api-key=[REDACTED]"
        );
        assert_eq!(redact_cmdline_arg("--profile=work"), "--profile=work");
    }
}
