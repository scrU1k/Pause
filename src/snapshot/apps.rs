// snapshot/apps.rs — classify windows by app kind and extract open file paths

use crate::model::{AppKind, BrowserFlavor, WindowEntry};
use std::path::Path;

/// Classify a window entry by its exe name and enrich it with open-file info.
/// Called after window enumeration, before browser tab capture.
pub fn classify_and_enrich(entry: &mut WindowEntry) {
    let exe_name = Path::new(&entry.exe_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    entry.app_kind = match exe_name.as_str() {
        // ── Browsers ──────────────────────────────────────────────────────────
        "chrome.exe" => AppKind::Browser {
            cdp_port: None,
            flavor: BrowserFlavor::Chrome,
        },
        "brave.exe" => AppKind::Browser {
            cdp_port: None,
            flavor: BrowserFlavor::Brave,
        },
        "msedge.exe" => AppKind::Browser {
            cdp_port: None,
            flavor: BrowserFlavor::Edge,
        },
        "firefox.exe" => AppKind::Browser {
            cdp_port: None,
            flavor: BrowserFlavor::Firefox,
        },

        // ── VSCode ────────────────────────────────────────────────────────────
        "code.exe" => {
            extract_vscode_workspace(entry);
            AppKind::VSCode
        }

        // ── Windows Terminal ──────────────────────────────────────────────────
        "windowsterminal.exe" => AppKind::WindowsTerminal,

        // ── Editors that accept a file path argument ──────────────────────────
        "winword.exe" | "excel.exe" | "powerpnt.exe" | "onenote.exe"
        | "blender.exe" | "photoshop.exe"
        | "affinity photo.exe" | "affinity designer.exe" | "affinity publisher.exe"
        | "mspaint.exe" | "notepad.exe" | "notepad++.exe"
        | "sublime_text.exe" | "vim.exe" | "nvim.exe" => {
            extract_open_file_from_title(entry);
            AppKind::EditorWithFile
        }

        // ── Everything else ───────────────────────────────────────────────────
        _ => AppKind::Generic,
    };
}

/// For VSCode: try to extract the workspace / folder from cmdline args (skipping argv[0]).
fn extract_vscode_workspace(entry: &mut WindowEntry) {
    let args: Vec<&String> = entry.cmdline_args.iter().skip(1).collect();

    for (i, arg) in args.iter().enumerate() {
        if *arg == "--folder-uri" {
            if let Some(uri) = args.get(i + 1) {
                let decoded = decode_file_uri(uri);
                entry.open_file = Some(decoded);
                return;
            }
        }
    }

    // Fallback: last non-flag arg (excluding argv[0]) that looks like a path.
    for arg in args.iter().rev() {
        if !arg.starts_with('-') && (arg.contains('\\') || arg.contains('/')) {
            entry.open_file = Some((*arg).clone());
            return;
        }
    }
}

/// For most editors: check cmdline file args first (skipping argv[0]), then parse title.
fn extract_open_file_from_title(entry: &mut WindowEntry) {
    // Prefer explicit existing file path from cmdline args (skipping argv[0]).
    for arg in entry.cmdline_args.iter().skip(1) {
        if arg.starts_with('-') || arg.starts_with('/') {
            continue;
        }
        let p = Path::new(arg);
        if p.is_absolute() && p.exists() {
            entry.open_file = Some(arg.clone());
            return;
        }
        if let Some(cwd) = &entry.working_dir {
            let joined = Path::new(cwd).join(arg);
            if joined.exists() {
                entry.open_file = Some(joined.to_string_lossy().into_owned());
                return;
            }
        }
    }

    let title = &entry.title;
    if let Some(pos) = title.rfind(" - ") {
        let c1 = strip_dirty_prefix(title[..pos].trim());
        if let Some(resolved) = validate_title_candidate(c1, entry.working_dir.as_deref()) {
            entry.open_file = Some(resolved);
            return;
        }
        let c2 = strip_dirty_prefix(title[pos + 3..].trim());
        if let Some(resolved) = validate_title_candidate(c2, entry.working_dir.as_deref()) {
            entry.open_file = Some(resolved);
        }
    }
}

fn strip_dirty_prefix(s: &str) -> &str {
    s.trim_start_matches(['*', '●', '•', ' ']).trim()
}

fn validate_title_candidate(candidate: &str, working_dir: Option<&str>) -> Option<String> {
    if !looks_like_file(candidate) {
        return None;
    }
    let p = Path::new(candidate);
    if p.is_absolute() {
        return if p.exists() {
            Some(candidate.to_string())
        } else {
            None
        };
    }
    // Resolve bare filename against working_dir only if the file actually exists there.
    if let Some(cwd) = working_dir {
        let joined = Path::new(cwd).join(candidate);
        if joined.exists() {
            return Some(joined.to_string_lossy().into_owned());
        }
    }
    None
}

/// Heuristic: does this string look like a file path or filename with extension?
pub fn looks_like_file(s: &str) -> bool {
    if s.is_empty() || s.len() > 260 {
        return false;
    }
    let lower = s.to_ascii_lowercase();
    if matches!(
        lower.as_str(),
        "untitled" | "document1" | "book1" | "presentation1"
    ) {
        return false;
    }

    let bytes = s.as_bytes();
    let has_drive = bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/');
    let is_unc = s.starts_with("\\\\");

    let has_ext = Path::new(s)
        .extension()
        .and_then(|e| e.to_str())
        .map(|ext| !ext.is_empty() && !ext.contains(' ') && ext.len() <= 12)
        .unwrap_or(false);

    has_drive || is_unc || has_ext
}

fn decode_file_uri(uri: &str) -> String {
    if let Some(raw) = uri.strip_prefix("file:///") {
        percent_decode_str(raw).replace('/', "\\")
    } else {
        // Preserve non-file remote URIs (e.g., vscode-remote://wsl+ubuntu/...) verbatim.
        uri.to_string()
    }
}

fn encode_file_uri(path: &str) -> String {
    // Preserve remote URIs verbatim rather than wrapping them in file:///.
    if path.contains("://") {
        return path.to_string();
    }
    let normalized = path.replace('\\', "/");
    let mut out = String::from("file:///");
    for byte in normalized.as_bytes() {
        match *byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'/' | b':' => {
                out.push(*byte as char)
            }
            b => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn percent_decode_str(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(hex) = std::str::from_utf8(&bytes[i + 1..i + 3]) {
                if let Ok(val) = u8::from_str_radix(hex, 16) {
                    out.push(val);
                    i += 3;
                    continue;
                }
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Build the restore command-line args for a given entry.
pub fn build_launch_args(entry: &WindowEntry) -> Vec<String> {
    match &entry.app_kind {
        AppKind::VSCode => {
            let mut args = vec![];
            if let Some(path) = &entry.open_file {
                args.push("--folder-uri".to_string());
                args.push(encode_file_uri(path));
            }
            args
        }
        AppKind::EditorWithFile => {
            if let Some(path) = &entry.open_file {
                vec![path.clone()]
            } else {
                vec![]
            }
        }
        AppKind::Browser { .. } => entry
            .cmdline_args
            .iter()
            .skip(1)
            .cloned()
            .collect(),
        _ => entry.cmdline_args.iter().skip(1).cloned().collect(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{WindowPlacement, WindowRect};

    fn dummy_entry(exe: &str, title: &str, cmdline: Vec<&str>) -> WindowEntry {
        WindowEntry {
            title: title.to_string(),
            exe_path: exe.to_string(),
            cmdline_args: cmdline.into_iter().map(String::from).collect(),
            working_dir: None,
            desktop_id: "00000000-0000-0000-0000-000000000000".to_string(),
            rect: WindowRect {
                left: 0,
                top: 0,
                right: 800,
                bottom: 600,
            },
            placement: WindowPlacement::Normal,
            app_kind: AppKind::Generic,
            browser_tabs: None,
            browser_window_id: None,
            tab_capture_source: crate::model::TabCaptureSource::None,
            open_file: None,
        }
    }

    #[test]
    fn skips_argv0_for_notepad_and_vscode() {
        let mut notepad = dummy_entry(
            r"C:\Windows\System32\notepad.exe",
            "Untitled - Notepad",
            vec![r"C:\Windows\System32\notepad.exe"],
        );
        classify_and_enrich(&mut notepad);
        assert_eq!(notepad.open_file, None);

        let mut code = dummy_entry(
            r"C:\Program Files\Microsoft VS Code\Code.exe",
            "Visual Studio Code",
            vec![r"C:\Program Files\Microsoft VS Code\Code.exe"],
        );
        classify_and_enrich(&mut code);
        assert_eq!(code.open_file, None);
    }

    #[test]
    fn file_uri_round_trip_with_spaces() {
        let uri = encode_file_uri(r"D:\My Projects\Pause App");
        assert_eq!(uri, "file:///D:/My%20Projects/Pause%20App");
        assert_eq!(decode_file_uri(&uri), r"D:\My Projects\Pause App");
    }

    #[test]
    fn preserves_vscode_remote_uris() {
        let remote = "vscode-remote://wsl+ubuntu/home/user/proj";
        assert_eq!(decode_file_uri(remote), remote);
        assert_eq!(encode_file_uri(remote), remote);
    }

    #[test]
    fn looks_like_file_supports_any_drive_and_rejects_version_title() {
        assert!(looks_like_file(r"D:\Docs\Report"));
        assert!(looks_like_file("notes.txt"));
        assert!(!looks_like_file("My v1.2 Project"));
        assert!(!looks_like_file("Untitled"));
    }
}
