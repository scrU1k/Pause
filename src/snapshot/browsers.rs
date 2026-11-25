// snapshot/browsers.rs — capture browser tabs via Chrome DevTools Protocol (CDP)
//
// PRIVACY: ALL network calls in this file go to 127.0.0.1 (localhost) only.
// No external DNS, no TLS to outside hosts. The CDP protocol talks to the
// user's own browser process running on this machine.

use crate::model::{AppKind, BrowserFlavor, BrowserTab, WindowEntry};
use std::path::PathBuf;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tracing::{debug, info, warn};

// ─── Port discovery ───────────────────────────────────────────────────────────

/// Known paths where Chrome-based browsers write DevToolsActivePort.
/// Format: line 1 = port number, line 2 = WebSocket path.
fn devtools_active_port_paths(flavor: &BrowserFlavor) -> Vec<PathBuf> {
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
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
        BrowserFlavor::Other => vec![],
    }
}

/// Read the CDP port from DevToolsActivePort file (if it exists and browser is running).
fn read_cdp_port(flavor: &BrowserFlavor) -> Option<u16> {
    for path in devtools_active_port_paths(flavor) {
        if let Ok(content) = std::fs::read_to_string(&path) {
            if let Some(first_line) = content.lines().next() {
                if let Ok(port) = first_line.trim().parse::<u16>() {
                    debug!("CDP port for {:?}: {}", flavor, port);
                    return Some(port);
                }
            }
        }
    }
    None
}

// ─── HTTP GET to localhost /json ──────────────────────────────────────────────

/// Fetch the tab list from `http://127.0.0.1:<port>/json`.
/// Uses raw TCP — no reqwest, no external DNS, stays on loopback.
async fn fetch_tab_list(port: u16) -> anyhow::Result<Vec<CdpTarget>> {
    use tokio::net::TcpStream;

    let mut stream = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        TcpStream::connect(format!("127.0.0.1:{port}")),
    )
    .await
    .map_err(|_| anyhow::anyhow!("CDP connect timeout on port {port}"))??;

    // Minimal HTTP/1.1 GET request.
    let request = format!(
        "GET /json HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await?;

    let mut response = String::new();
    stream.read_to_string(&mut response).await?;

    // Split headers from body.
    let body = response
        .split_once("\r\n\r\n")
        .map(|(_, b)| b)
        .unwrap_or(&response);

    let targets: Vec<CdpTarget> = serde_json::from_str(body)?;
    Ok(targets)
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

// ─── WebSocket CDP call for YouTube timestamp ─────────────────────────────────

/// Get `video.currentTime` from a YouTube tab via CDP Runtime.evaluate.
/// Returns None if the tab isn't a YouTube video or the call fails.
async fn get_youtube_timestamp(ws_url: &str) -> Option<f64> {
    if !ws_url.starts_with("ws://127.0.0.1") {
        // Safety check: never connect to anything outside localhost.
        return None;
    }

    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message;
    use futures_util::{SinkExt, StreamExt};

    let (mut ws, _) = tokio::time::timeout(
        std::time::Duration::from_secs(3),
        connect_async(ws_url),
    )
    .await
    .ok()?
    .ok()?;

    // CDP Runtime.evaluate message.
    let msg_id = 1u32;
    let payload = serde_json::json!({
        "id": msg_id,
        "method": "Runtime.evaluate",
        "params": {
            "expression": "document.querySelector('video') ? document.querySelector('video').currentTime : -1",
            "returnByValue": true
        }
    });

    ws.send(Message::Text(payload.to_string())).await.ok()?;

    // Wait for the response (timeout 2 s).
    let response = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        ws.next(),
    )
    .await
    .ok()??
    .ok()?;

    let text = match response {
        Message::Text(t) => t,
        _ => return None,
    };

    let v: serde_json::Value = serde_json::from_str(&text).ok()?;
    let time = v["result"]["result"]["value"].as_f64()?;
    if time >= 0.0 { Some(time) } else { None }
}

// ─── Main entry point ─────────────────────────────────────────────────────────

/// For every Browser window entry, discover its CDP port, fetch tabs,
/// optionally get YouTube timestamps, and populate `entry.browser_tabs`.
pub async fn attach_tabs(windows: &mut Vec<WindowEntry>) {
    for entry in windows.iter_mut() {
        let (port_opt, flavor) = match &entry.app_kind {
            AppKind::Browser { cdp_port, flavor } => (*cdp_port, flavor.clone()),
            _ => continue,
        };

        // Auto-discover port if not already known.
        let port = match port_opt.or_else(|| read_cdp_port(&flavor)) {
            Some(p) => p,
            None => {
                debug!(
                    "{:?} — no CDP port found (browser not started with --remote-debugging-port)",
                    flavor
                );
                continue;
            }
        };

        // Store the discovered port back into the entry.
        if let AppKind::Browser { cdp_port, .. } = &mut entry.app_kind {
            *cdp_port = Some(port);
        }

        // Fetch tab list.
        let targets = match fetch_tab_list(port).await {
            Ok(t) => t,
            Err(e) => {
                warn!("CDP /json failed on port {port}: {e}");
                continue;
            }
        };

        let mut tabs = Vec::new();
        for target in targets {
            // Only "page" type targets are user-visible tabs.
            if target.kind != "page" {
                continue;
            }
            // Skip devtools:// and chrome-extension:// URLs.
            if target.url.starts_with("devtools://")
                || target.url.starts_with("chrome-extension://")
                || target.url.starts_with("edge://")
                || target.url == "about:blank"
            {
                continue;
            }

            // YouTube timestamp.
            let yt_timestamp = if target.url.contains("youtube.com/watch") {
                if let Some(ws) = &target.ws_url {
                    get_youtube_timestamp(ws).await
                } else {
                    None
                }
            } else {
                None
            };

            tabs.push(BrowserTab {
                url: target.url,
                title: target.title,
                cdp_target_id: target.id,
                youtube_timestamp_secs: yt_timestamp,
                is_active: false, // TODO: determine active tab per window
            });
        }

        info!(
            "CDP {:?} port {}: {} tabs captured",
            flavor,
            port,
            tabs.len()
        );
        entry.browser_tabs = Some(tabs);
    }
}

/// Build the URL to restore a browser tab, appending `?t=Xs` for YouTube.
pub fn restore_url(tab: &BrowserTab) -> String {
    if let Some(secs) = tab.youtube_timestamp_secs {
        // Append or replace `t` query param.
        let base = tab
            .url
            .split('?')
            .next()
            .unwrap_or(&tab.url)
            .split('#')
            .next()
            .unwrap_or(&tab.url);
        // Preserve non-t query params.
        let other_params: Vec<&str> = tab
            .url
            .split_once('?')
            .map(|(_, q)| q)
            .unwrap_or("")
            .split('&')
            .filter(|p| !p.starts_with("t="))
            .collect();
        let mut url = format!("{base}?t={secs:.0}s");
        for p in other_params {
            url.push('&');
            url.push_str(p);
        }
        url
    } else {
        tab.url.clone()
    }
}
