// snapshot/session_files.rs — read-only offline fallback parsers for local browser session files
// (Chromium SNSS `Sessions/Session_*` and Firefox `recovery.jsonlz4`) when CDP is disabled.

use crate::model::{BrowserFlavor, BrowserTab};
use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use tracing::debug;

const MAX_DECOMPRESSED_BYTES: usize = 64 * 1024 * 1024; // 64 MiB cap

#[derive(Debug, Clone)]
pub struct LocalBrowserWindow {
    pub window_id: i64,
    pub tabs: Vec<BrowserTab>,
}

/// Attempt to read open browser windows/tabs from the browser's local profile directory.
pub fn read_local_browser_windows(
    flavor: &BrowserFlavor,
    cmdline_args: &[String],
) -> Vec<LocalBrowserWindow> {
    match flavor {
        BrowserFlavor::Firefox => read_firefox_session(cmdline_args),
        BrowserFlavor::Chrome | BrowserFlavor::Brave | BrowserFlavor::Edge => {
            read_chromium_session(flavor, cmdline_args)
        }
        BrowserFlavor::Other => vec![],
    }
}

fn is_user_url(url: &str) -> bool {
    !url.is_empty()
        && !url.starts_with("devtools://")
        && !url.starts_with("chrome-extension://")
        && !url.starts_with("chrome://")
        && !url.starts_with("edge://")
        && !url.starts_with("about:")
        && url != "about:blank"
}

// ─── Chromium SNSS parser ─────────────────────────────────────────────────────

fn chromium_user_data_roots(flavor: &BrowserFlavor, custom_user_data: Option<PathBuf>) -> Vec<PathBuf> {
    if let Some(base) = custom_user_data {
        return vec![base];
    }
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    if local.trim().is_empty() {
        return vec![];
    }
    let root = PathBuf::from(local);
    match flavor {
        BrowserFlavor::Chrome => vec![
            root.join("Google/Chrome/User Data"),
            root.join("Google/Chrome SxS/User Data"),
        ],
        BrowserFlavor::Brave => vec![root.join("BraveSoftware/Brave-Browser/User Data")],
        BrowserFlavor::Edge => vec![root.join("Microsoft/Edge/User Data")],
        _ => vec![],
    }
}

fn newest_session_file_in_profile(profile_path: &Path) -> Option<(PathBuf, std::time::SystemTime)> {
    let sessions_sub = profile_path.join("Sessions");
    let mut best: Option<(PathBuf, std::time::SystemTime)> = None;
    if let Ok(entries) = std::fs::read_dir(&sessions_sub) {
        for e in entries.filter_map(|e| e.ok()) {
            let p = e.path();
            let is_session = p
                .file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("Session_"))
                .unwrap_or(false);
            if !is_session {
                continue;
            }
            let mtime = std::fs::metadata(&p)
                .and_then(|m| m.modified())
                .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
            if best.as_ref().is_none_or(|(_, best_t)| mtime > *best_t) {
                best = Some((p, mtime));
            }
        }
    }
    if best.is_some() {
        return best;
    }
    let legacy = profile_path.join("Current Session");
    if legacy.exists() {
        let mtime = std::fs::metadata(&legacy)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH);
        return Some((legacy, mtime));
    }
    None
}

fn read_chromium_session(
    flavor: &BrowserFlavor,
    cmdline_args: &[String],
) -> Vec<LocalBrowserWindow> {
    let mut iter = cmdline_args.iter().skip(1);
    let mut explicit_profile: Option<String> = None;
    let mut custom_user_data: Option<PathBuf> = None;

    while let Some(arg) = iter.next() {
        if let Some(v) = arg.strip_prefix("--user-data-dir=") {
            custom_user_data = Some(PathBuf::from(v));
        } else if arg == "--user-data-dir" {
            if let Some(v) = iter.next() {
                custom_user_data = Some(PathBuf::from(v));
            }
        } else if let Some(v) = arg.strip_prefix("--profile-directory=") {
            explicit_profile = Some(v.to_string());
        } else if arg == "--profile-directory" {
            if let Some(v) = iter.next() {
                explicit_profile = Some(v.to_string());
            }
        }
    }

    let mut newest_candidates: Vec<(PathBuf, std::time::SystemTime)> = Vec::new();
    for root in chromium_user_data_roots(flavor, custom_user_data) {
        if let Some(ref prof) = explicit_profile {
            if let Some(found) = newest_session_file_in_profile(&root.join(prof)) {
                newest_candidates.push(found);
            }
        } else if let Ok(entries) = std::fs::read_dir(&root) {
            for e in entries.filter_map(|e| e.ok()) {
                let p = e.path();
                if !p.is_dir() {
                    continue;
                }
                let name = p.file_name().and_then(|n| n.to_str()).unwrap_or("");
                if name == "Default" || name.starts_with("Profile ") {
                    if let Some(found) = newest_session_file_in_profile(&p) {
                        newest_candidates.push(found);
                    }
                }
            }
        }
    }

    // Pick ONLY the single most recently modified Session_* file across profiles —
    // NEVER fall back to older Session_* backup files from days-ago browser runs!
    newest_candidates.sort_by_key(|(_, mtime)| *mtime);
    let Some((newest_file, _)) = newest_candidates.pop() else {
        return vec![];
    };

    let Ok(bytes) = std::fs::read(&newest_file) else {
        return vec![];
    };
    let windows = parse_snss_session(&bytes);
    if !windows.is_empty() {
        debug!(
            "Parsed {} windows from newest Chromium SNSS file {}",
            windows.len(),
            newest_file.display()
        );
    }
    windows
}

/// Parse Chromium SNSS binary session records into grouped browser windows and tabs.
pub fn parse_snss_session(bytes: &[u8]) -> Vec<LocalBrowserWindow> {
    if bytes.len() < 8 || &bytes[0..4] != b"SNSS" {
        return vec![];
    }

    let mut pos = 8usize; // skip SNSS + u32 version
    let mut tab_window: HashMap<i32, i32> = HashMap::new();
    let mut tab_index: HashMap<i32, i32> = HashMap::new();
    let mut tab_navs: HashMap<(i32, i32), (String, String)> = HashMap::new();
    let mut tab_max_nav: HashMap<i32, i32> = HashMap::new();
    let mut tab_selected_nav: HashMap<i32, i32> = HashMap::new();
    let mut window_selected_idx: HashMap<i32, i32> = HashMap::new();
    let mut closed_tabs: std::collections::HashSet<i32> = std::collections::HashSet::new();
    let mut closed_windows: std::collections::HashSet<i32> = std::collections::HashSet::new();

    while pos + 3 <= bytes.len() {
        let size = u16::from_le_bytes([bytes[pos], bytes[pos + 1]]) as usize;
        pos += 2;
        if size == 0 || pos + size > bytes.len() {
            break;
        }
        let cmd_id = bytes[pos];
        let payload = &bytes[pos + 1..pos + size];
        pos += size;

        match cmd_id {
            // kCommandSetTabWindow = 0
            0 if payload.len() >= 8 => {
                let win_id = i32::from_le_bytes(payload[0..4].try_into().unwrap());
                let tab_id = i32::from_le_bytes(payload[4..8].try_into().unwrap());
                tab_window.insert(tab_id, win_id);
                closed_tabs.remove(&tab_id);
                closed_windows.remove(&win_id);
            }
            // kCommandSetTabIndexInWindow = 2
            2 if payload.len() >= 8 => {
                let tab_id = i32::from_le_bytes(payload[0..4].try_into().unwrap());
                let idx = i32::from_le_bytes(payload[4..8].try_into().unwrap());
                tab_index.insert(tab_id, idx);
            }
            // kCommandUpdateTabNavigation = 6 (Pickle format)
            6 => {
                if let Some((tab_id, nav_idx, url, title)) = parse_snss_nav_pickle(payload) {
                    tab_navs.insert((tab_id, nav_idx), (url, title));
                    let entry = tab_max_nav.entry(tab_id).or_insert(nav_idx);
                    if nav_idx > *entry {
                        *entry = nav_idx;
                    }
                }
            }
            // kCommandSetSelectedNavigationIndex = 7
            7 if payload.len() >= 8 => {
                let tab_id = i32::from_le_bytes(payload[0..4].try_into().unwrap());
                let nav_idx = i32::from_le_bytes(payload[4..8].try_into().unwrap());
                tab_selected_nav.insert(tab_id, nav_idx);
            }
            // kCommandSetSelectedTabInIndex = 8
            8 if payload.len() >= 8 => {
                let win_id = i32::from_le_bytes(payload[0..4].try_into().unwrap());
                let idx = i32::from_le_bytes(payload[4..8].try_into().unwrap());
                window_selected_idx.insert(win_id, idx);
            }
            // kCommandTabClosed = 16
            16 if payload.len() >= 4 => {
                let tab_id = i32::from_le_bytes(payload[0..4].try_into().unwrap());
                closed_tabs.insert(tab_id);
            }
            // kCommandWindowClosed = 17
            17 if payload.len() >= 4 => {
                let win_id = i32::from_le_bytes(payload[0..4].try_into().unwrap());
                closed_windows.insert(win_id);
            }
            _ => {}
        }
    }

    let mut grouped: BTreeMap<i32, Vec<(i32, i32, BrowserTab)>> = BTreeMap::new();
    for (tab_id, win_id) in tab_window {
        if closed_tabs.contains(&tab_id) || closed_windows.contains(&win_id) {
            continue;
        }
        let target_nav = tab_selected_nav
            .get(&tab_id)
            .copied()
            .or_else(|| tab_max_nav.get(&tab_id).copied());
        let Some((url, title)) = target_nav.and_then(|ni| tab_navs.get(&(tab_id, ni))) else {
            continue;
        };
        if !is_user_url(url) {
            continue;
        }
        let order = *tab_index.get(&tab_id).unwrap_or(&tab_id);
        grouped.entry(win_id).or_default().push((
            order,
            tab_id,
            BrowserTab {
                url: url.clone(),
                title: title.clone(),
                cdp_target_id: format!("snss-{tab_id}"),
                youtube_timestamp_secs: None,
                is_active: false,
            },
        ));
    }

    let mut result = Vec::new();
    for (win_id, mut list) in grouped {
        list.sort_by_key(|(order, id, _)| (*order, *id));
        let sel = window_selected_idx.get(&win_id).copied();
        let tabs: Vec<BrowserTab> = list
            .into_iter()
            .enumerate()
            .map(|(idx, (order, _, mut tab))| {
                if sel == Some(order) || (sel.is_none() && idx == 0) {
                    tab.is_active = true;
                }
                tab
            })
            .collect();
        if !tabs.is_empty() {
            result.push(LocalBrowserWindow {
                window_id: win_id as i64,
                tabs,
            });
        }
    }
    result
}

fn parse_snss_nav_pickle(payload: &[u8]) -> Option<(i32, i32, String, String)> {
    // Chromium Pickle starts with u32 payload_size
    if payload.len() < 12 {
        return None;
    }
    let mut off = 4usize; // skip pickle header size
    let tab_id = i32::from_le_bytes(payload.get(off..off + 4)?.try_into().ok()?);
    off += 4;
    let nav_index = i32::from_le_bytes(payload.get(off..off + 4)?.try_into().ok()?);
    off += 4;

    // Pickle String (UTF-8 URL): u32 byte_len + bytes padded to 4-byte boundary
    let url_len = u32::from_le_bytes(payload.get(off..off + 4)?.try_into().ok()?) as usize;
    off += 4;
    let url = std::str::from_utf8(payload.get(off..off + url_len)?)
        .ok()?
        .to_string();
    off += (url_len + 3) & !3;

    // Pickle String16 (UTF-16LE title): u32 char_count + u16*count padded to 4-byte boundary
    let title = if let Some(len_bytes) = payload.get(off..off + 4) {
        let char_count = u32::from_le_bytes(len_bytes.try_into().ok()?) as usize;
        off += 4;
        let byte_count = char_count.saturating_mul(2);
        if let Some(raw_u16) = payload.get(off..off + byte_count) {
            let units: Vec<u16> = raw_u16
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    Some((tab_id, nav_index, url, title))
}

// ─── Firefox recovery.jsonlz4 parser ──────────────────────────────────────────

fn firefox_profile_roots() -> Vec<PathBuf> {
    let appdata = std::env::var_os("APPDATA").map(PathBuf::from);
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    firefox_profile_roots_from(appdata.as_deref(), local.as_deref())
}

fn firefox_profile_roots_from(appdata: Option<&Path>, localappdata: Option<&Path>) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(roaming) = appdata {
        let standard = roaming.join("Mozilla/Firefox/Profiles");
        if standard.is_dir() {
            roots.push(standard);
        }
    }
    if let Some(local) = localappdata {
        let packages = local.join("Packages");
        if let Ok(entries) = std::fs::read_dir(&packages) {
            for entry in entries.filter_map(|e| e.ok()) {
                let path = entry.path();
                let is_firefox_pkg = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.to_ascii_lowercase().starts_with("mozilla.firefox_"))
                    .unwrap_or(false);
                if is_firefox_pkg && path.is_dir() {
                    let msix_profiles = path.join("LocalCache/Roaming/Mozilla/Firefox/Profiles");
                    if msix_profiles.is_dir() {
                        roots.push(msix_profiles);
                    }
                }
            }
        }
    }
    roots
}

fn read_firefox_session(cmdline_args: &[String]) -> Vec<LocalBrowserWindow> {
    let mut profile_hint: Option<String> = None;
    let mut iter = cmdline_args.iter().skip(1);
    while let Some(arg) = iter.next() {
        if arg == "-P" || arg == "--profile" {
            if let Some(v) = iter.next() {
                profile_hint = Some(v.to_ascii_lowercase());
            }
        }
    }

    let mut recovery_files: Vec<PathBuf> = firefox_profile_roots()
        .into_iter()
        .filter_map(|profiles_dir| std::fs::read_dir(&profiles_dir).ok())
        .flatten()
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| p.is_dir())
        .filter(|p| {
            profile_hint
                .as_ref()
                .map(|h| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .map(|n| n.to_ascii_lowercase().contains(h))
                        .unwrap_or(false)
                })
                .unwrap_or(true)
        })
        .flat_map(|p| {
            [
                p.join("sessionstore-backups/recovery.jsonlz4"),
                p.join("sessionstore-backups/recovery.baklz4"),
            ]
        })
        .filter(|p| p.exists())
        .collect();

    recovery_files.sort_by_key(|p| {
        std::fs::metadata(p)
            .and_then(|m| m.modified())
            .unwrap_or(std::time::SystemTime::UNIX_EPOCH)
    });
    // Inspect only the single newest Firefox recovery file (never older backups).
    let Some(file) = recovery_files.pop() else {
        return vec![];
    };
    if let Ok(bytes) = std::fs::read(&file) {
        if let Ok(json_bytes) = decode_moz_lz4(&bytes) {
            if let Ok(windows) = parse_firefox_session_json(&json_bytes) {
                if !windows.is_empty() {
                    debug!(
                        "Parsed {} windows from Firefox session {}",
                        windows.len(),
                        file.display()
                    );
                    return windows;
                }
            }
        }
    }
    vec![]
}

/// Decompress Mozilla `mozLz40\0` payload (`8-byte magic + u32 LE size + raw LZ4 block`).
pub fn decode_moz_lz4(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    if data.len() < 12 || &data[0..8] != b"mozLz40\0" {
        anyhow::bail!("Invalid mozLz40 header");
    }
    let expected_len = u32::from_le_bytes(data[8..12].try_into().unwrap()) as usize;
    if expected_len > MAX_DECOMPRESSED_BYTES {
        anyhow::bail!("mozLz40 uncompressed size exceeds safety limit");
    }
    decompress_lz4_block(&data[12..], expected_len)
}

pub fn decompress_lz4_block(src: &[u8], expected_len: usize) -> anyhow::Result<Vec<u8>> {
    let mut dst = Vec::with_capacity(expected_len.min(1024 * 1024));
    let mut i = 0usize;

    while i < src.len() {
        let token = src[i];
        i += 1;

        let mut lit_len = (token >> 4) as usize;
        if lit_len == 15 {
            loop {
                let b = *src.get(i).ok_or_else(|| anyhow::anyhow!("Truncated LZ4 literal len"))?;
                i += 1;
                lit_len = lit_len.saturating_add(b as usize);
                if b != 255 {
                    break;
                }
            }
        }

        if i + lit_len > src.len() || dst.len() + lit_len > MAX_DECOMPRESSED_BYTES {
            anyhow::bail!("Invalid LZ4 literal bounds");
        }
        dst.extend_from_slice(&src[i..i + lit_len]);
        i += lit_len;

        if i >= src.len() {
            break;
        }

        let offset = u16::from_le_bytes([
            *src.get(i).ok_or_else(|| anyhow::anyhow!("Truncated LZ4 offset"))?,
            *src.get(i + 1).ok_or_else(|| anyhow::anyhow!("Truncated LZ4 offset"))?,
        ]) as usize;
        i += 2;
        if offset == 0 || offset > dst.len() {
            anyhow::bail!("Invalid LZ4 match offset: {offset}");
        }

        let mut match_len = ((token & 0x0F) as usize) + 4;
        if (token & 0x0F) == 15 {
            loop {
                let b = *src.get(i).ok_or_else(|| anyhow::anyhow!("Truncated LZ4 match len"))?;
                i += 1;
                match_len = match_len.saturating_add(b as usize);
                if b != 255 {
                    break;
                }
            }
        }

        if dst.len() + match_len > MAX_DECOMPRESSED_BYTES {
            anyhow::bail!("LZ4 output exceeded safety limit");
        }
        for _ in 0..match_len {
            let b = dst[dst.len() - offset];
            dst.push(b);
        }
    }

    Ok(dst)
}

pub fn parse_firefox_session_json(json_bytes: &[u8]) -> anyhow::Result<Vec<LocalBrowserWindow>> {
    let v: serde_json::Value = serde_json::from_slice(json_bytes)?;
    let Some(windows) = v["windows"].as_array() else {
        return Ok(vec![]);
    };

    let mut out = Vec::new();
    for (w_idx, win) in windows.iter().enumerate() {
        let selected_tab = win["selected"].as_u64().unwrap_or(1) as usize; // 1-based in Firefox
        let Some(tabs_arr) = win["tabs"].as_array() else {
            continue;
        };
        let mut tabs = Vec::new();
        for (t_idx, tab) in tabs_arr.iter().enumerate() {
            let entry_idx = tab["index"].as_u64().unwrap_or(1).saturating_sub(1) as usize;
            let Some(entries) = tab["entries"].as_array() else {
                continue;
            };
            let Some(entry) = entries.get(entry_idx).or_else(|| entries.last()) else {
                continue;
            };
            let url = entry["url"].as_str().unwrap_or("").to_string();
            if !is_user_url(&url) {
                continue;
            }
            let title = entry["title"].as_str().unwrap_or(&url).to_string();
            tabs.push(BrowserTab {
                url,
                title,
                cdp_target_id: format!("ff-{w_idx}-{t_idx}"),
                youtube_timestamp_secs: None,
                is_active: t_idx + 1 == selected_tab,
            });
        }
        if !tabs.is_empty() {
            out.push(LocalBrowserWindow {
                window_id: (w_idx + 1) as i64,
                tabs,
            });
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_snss_record(cmd: u8, payload: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let size = (payload.len() + 1) as u16;
        out.extend_from_slice(&size.to_le_bytes());
        out.push(cmd);
        out.extend_from_slice(payload);
        out
    }

    fn make_nav_pickle(tab_id: i32, nav_idx: i32, url: &str, title: &str) -> Vec<u8> {
        let mut body = Vec::new();
        body.extend_from_slice(&tab_id.to_le_bytes());
        body.extend_from_slice(&nav_idx.to_le_bytes());
        body.extend_from_slice(&(url.len() as u32).to_le_bytes());
        body.extend_from_slice(url.as_bytes());
        while body.len() % 4 != 0 {
            body.push(0);
        }
        let u16s: Vec<u16> = title.encode_utf16().collect();
        body.extend_from_slice(&(u16s.len() as u32).to_le_bytes());
        for u in u16s {
            body.extend_from_slice(&u.to_le_bytes());
        }
        while body.len() % 4 != 0 {
            body.push(0);
        }
        let mut pickle = Vec::new();
        pickle.extend_from_slice(&(body.len() as u32).to_le_bytes());
        pickle.extend_from_slice(&body);
        pickle
    }

    #[test]
    fn parses_snss_multi_window_tabs() {
        let mut snss = Vec::from(&b"SNSS\x01\x00\x00\x00"[..]);
        // Win 10: tab 1, Win 20: tab 2
        let mut w1 = Vec::new();
        w1.extend_from_slice(&10i32.to_le_bytes());
        w1.extend_from_slice(&1i32.to_le_bytes());
        snss.extend_from_slice(&make_snss_record(0, &w1));

        let mut w2 = Vec::new();
        w2.extend_from_slice(&20i32.to_le_bytes());
        w2.extend_from_slice(&2i32.to_le_bytes());
        snss.extend_from_slice(&make_snss_record(0, &w2));

        snss.extend_from_slice(&make_snss_record(
            6,
            &make_nav_pickle(1, 0, "https://example.com/1", "One"),
        ));
        snss.extend_from_slice(&make_snss_record(
            6,
            &make_nav_pickle(2, 0, "https://example.com/2", "Two"),
        ));

        let wins = parse_snss_session(&snss);
        assert_eq!(wins.len(), 2);
        assert_eq!(wins[0].tabs[0].url, "https://example.com/1");
        assert_eq!(wins[1].tabs[0].url, "https://example.com/2");
    }

    #[test]
    fn snss_respects_selected_nav_index_and_tab_closed() {
        let mut snss = Vec::from(&b"SNSS\x01\x00\x00\x00"[..]);
        let mut w1 = Vec::new();
        w1.extend_from_slice(&10i32.to_le_bytes());
        w1.extend_from_slice(&1i32.to_le_bytes());
        snss.extend_from_slice(&make_snss_record(0, &w1));

        snss.extend_from_slice(&make_snss_record(
            6,
            &make_nav_pickle(1, 0, "https://back.example", "Back"),
        ));
        snss.extend_from_slice(&make_snss_record(
            6,
            &make_nav_pickle(1, 1, "https://forward.example", "Forward"),
        ));
        // User navigated back to index 0
        let mut sel = Vec::new();
        sel.extend_from_slice(&1i32.to_le_bytes());
        sel.extend_from_slice(&0i32.to_le_bytes());
        snss.extend_from_slice(&make_snss_record(7, &sel));

        let wins = parse_snss_session(&snss);
        assert_eq!(wins.len(), 1);
        assert_eq!(wins[0].tabs[0].url, "https://back.example");

        // Now close tab 1
        snss.extend_from_slice(&make_snss_record(16, &1i32.to_le_bytes()));
        assert!(parse_snss_session(&snss).is_empty());
    }

    #[test]
    fn decodes_moz_lz4_and_parses_firefox_windows() {
        let json = br#"{"windows":[{"selected":2,"tabs":[{"index":1,"entries":[{"url":"https://a.test","title":"A"}]},{"index":1,"entries":[{"url":"https://b.test","title":"B"}]}]}]}"#;
        // Raw uncompressed LZ4 block: token = (lit_len << 4) with extended length
        let mut block = Vec::new();
        let len = json.len();
        block.push(0xF0);
        let mut rem = len - 15;
        while rem >= 255 {
            block.push(255);
            rem -= 255;
        }
        block.push(rem as u8);
        block.extend_from_slice(json);

        let mut moz = Vec::from(&b"mozLz40\0"[..]);
        moz.extend_from_slice(&(len as u32).to_le_bytes());
        moz.extend_from_slice(&block);

        let decompressed = decode_moz_lz4(&moz).unwrap();
        let wins = parse_firefox_session_json(&decompressed).unwrap();
        assert_eq!(wins.len(), 1);
        assert_eq!(wins[0].tabs.len(), 2);
        assert!(!wins[0].tabs[0].is_active);
        assert!(wins[0].tabs[1].is_active);
    }

    #[test]
    fn discovers_standard_and_msix_firefox_profile_roots() {
        let base = std::env::temp_dir().join(format!("pause_ff_roots_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let appdata = base.join("Roaming");
        let local = base.join("Local");

        let std_profiles = appdata.join("Mozilla/Firefox/Profiles");
        let msix_profiles =
            local.join("Packages/Mozilla.Firefox_n80bbvh6b1yt2/LocalCache/Roaming/Mozilla/Firefox/Profiles");
        std::fs::create_dir_all(&std_profiles).unwrap();
        std::fs::create_dir_all(&msix_profiles).unwrap();

        let roots = firefox_profile_roots_from(Some(&appdata), Some(&local));
        assert!(roots.contains(&std_profiles));
        assert!(roots.contains(&msix_profiles));

        let _ = std::fs::remove_dir_all(&base);
    }
}
