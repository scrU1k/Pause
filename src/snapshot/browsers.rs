// snapshot/browsers.rs — capture browser tabs via Chrome DevTools Protocol (CDP)
//
// PRIVACY: ALL network calls in this file go strictly to 127.0.0.1 / [::1] only.
// No external DNS, no TLS to outside hosts.

use crate::config::BrowserConfig;
use crate::model::{AppKind, BrowserFlavor, BrowserTab, WindowEntry};
use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::sync::Semaphore;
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
        BrowserFlavor::Other => vec![],
    }
}

fn configured_port(flavor: &BrowserFlavor, cfg: &BrowserConfig) -> Option<u16> {
    match flavor {
        BrowserFlavor::Chrome => cfg.chrome_port,
        BrowserFlavor::Brave => cfg.brave_port,
        BrowserFlavor::Edge => cfg.edge_port,
        BrowserFlavor::Other => None,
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

// ─── Strict localhost WebSocket URL validation ────────────────────────────────

/// Verify that `ws_url` strictly targets loopback (`ws://127.0.0.1[:port]/...` or `ws://[::1][:port]/...`)
/// and cannot be bypassed via `ws://127.0.0.1.evil.com` or `ws://127.0.0.1@evil.com`.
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

// ─── HTTP GET to localhost /json ──────────────────────────────────────────────

/// Fetch and validate an HTTP/1.1 response from `127.0.0.1:<port>` with connect + read timeouts
/// and a strict maximum body size cap.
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

/// Get `video.currentTime` from a YouTube tab via CDP Runtime.evaluate.
async fn get_youtube_timestamp(ws_url: &str) -> Option<f64> {
    if !is_valid_local_ws_url(ws_url) {
        warn!("Rejected non-loopback CDP WebSocket URL");
        return None;
    }

    use futures_util::{SinkExt, StreamExt};
    use tokio_tungstenite::connect_async;
    use tokio_tungstenite::tungstenite::Message;

    let (mut ws, _) = tokio::time::timeout(
        std::time::Duration::from_secs(2),
        connect_async(ws_url),
    )
    .await
    .ok()?
    .ok()?;

    let msg_id = 1u64;
    let payload = serde_json::json!({
        "id": msg_id,
        "method": "Runtime.evaluate",
        "params": {
            "expression": "document.querySelector('video') ? document.querySelector('video').currentTime : -1",
            "returnByValue": true
        }
    });

    if ws.send(Message::Text(payload.to_string())).await.is_err() {
        let _ = ws.close(None).await;
        return None;
    }

    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(2);
    let mut result = None;
    while tokio::time::Instant::now() < deadline {
        let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
        let Ok(Some(Ok(frame))) = tokio::time::timeout(remaining, ws.next()).await else {
            break;
        };
        match frame {
            Message::Text(t) => {
                if let Ok(v) = serde_json::from_str::<serde_json::Value>(&t) {
                    if v.get("id").and_then(|id| id.as_u64()) == Some(msg_id) {
                        if let Some(time) = v["result"]["result"]["value"].as_f64() {
                            if time > 0.0 && time.is_finite() {
                                result = Some(time);
                            }
                        }
                        break;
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

    let _ = ws.close(None).await;
    result
}

// ─── Main entry point ─────────────────────────────────────────────────────────

/// For Browser window entries, discover CDP ports, fetch tabs once per browser
/// instance (preventing N× tab duplication), and populate `entry.browser_tabs`.
pub async fn attach_tabs(windows: &mut [WindowEntry], browser_cfg: &BrowserConfig) {
    let mut attached_ports: HashSet<(String, u16)> = HashSet::new();
    let sem = Arc::new(Semaphore::new(4));

    for entry in windows.iter_mut() {
        let (port_opt, flavor) = match &entry.app_kind {
            AppKind::Browser { cdp_port, flavor } => (*cdp_port, flavor.clone()),
            _ => continue,
        };

        let port = match port_opt
            .or_else(|| extract_cdp_port_from_cmdline(&entry.cmdline_args))
            .or_else(|| configured_port(&flavor, browser_cfg))
            .or_else(|| read_cdp_port(&flavor))
        {
            Some(p) => p,
            None => {
                debug!("{:?} — no CDP port found", flavor);
                continue;
            }
        };

        // CDP `/json` returns all tabs across all windows of that browser instance.
        // Attach tabs only to the first WindowEntry for each (flavor, port) pair.
        let key = (format!("{flavor:?}"), port);
        if !attached_ports.insert(key) {
            if let AppKind::Browser { cdp_port, .. } = &mut entry.app_kind {
                *cdp_port = Some(port);
            }
            continue;
        }

        let targets = match fetch_tab_list(port).await {
            Ok(t) => t,
            Err(e) => {
                warn!("CDP /json failed on port {port}: {e}");
                continue;
            }
        };

        if let AppKind::Browser { cdp_port, .. } = &mut entry.app_kind {
            *cdp_port = Some(port);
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

        let mut tasks = Vec::with_capacity(page_targets.len());
        for target in page_targets {
            let sem_clone = Arc::clone(&sem);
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

                BrowserTab {
                    url: target.url,
                    title: target.title,
                    cdp_target_id: target.id,
                    youtube_timestamp_secs: yt_timestamp,
                    is_active: false,
                }
            }));
        }

        let mut tabs = Vec::with_capacity(tasks.len());
        for task in tasks {
            if let Ok(tab) = task.await {
                tabs.push(tab);
            }
        }

        info!("CDP {:?} port {}: {} tabs captured", flavor, port, tabs.len());
        entry.browser_tabs = Some(tabs);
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
        // Split a 4-byte emoji (🔥 = F0 9F 94 A5) across two chunks!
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
}
