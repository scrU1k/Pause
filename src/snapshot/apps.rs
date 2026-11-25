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
            cdp_port: None, // filled in by browsers.rs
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

        // ── VSCode ────────────────────────────────────────────────────────────
        "code.exe" => {
            // VSCode restores its own state; we pass the workspace path
            // extracted from the cmdline args if present.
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

/// For VSCode: try to extract the workspace / folder from cmdline args.
/// VSCode is launched as: `code.exe [--folder-uri file:///C:/path | /path]`
fn extract_vscode_workspace(entry: &mut WindowEntry) {
    for (i, arg) in entry.cmdline_args.iter().enumerate() {
        if arg == "--folder-uri" {
            if let Some(uri) = entry.cmdline_args.get(i + 1) {
                // Convert file:///C:/path → C:\path
                let path = uri
                    .strip_prefix("file:///")
                    .unwrap_or(uri)
                    .replace('/', "\\");
                entry.open_file = Some(path);
                return;
            }
        }
    }
    // Fallback: last non-flag arg that looks like a path
    for arg in entry.cmdline_args.iter().rev() {
        if !arg.starts_with('-') && (arg.contains('\\') || arg.contains('/')) {
            entry.open_file = Some(arg.clone());
            return;
        }
    }
}

/// For most editors: the open file is in the window title as
/// "filename - AppName" or "AppName - filename".
/// We try common patterns and validate the result looks like a file path.
fn extract_open_file_from_title(entry: &mut WindowEntry) {
    let title = &entry.title;

    // Pattern 1: "filename.ext - App Name"
    if let Some(pos) = title.rfind(" - ") {
        let candidate = title[..pos].trim();
        if looks_like_file(candidate) {
            entry.open_file = Some(candidate.to_string());
            return;
        }
        // Pattern 2: "App Name - filename.ext"
        let candidate2 = title[pos + 3..].trim();
        if looks_like_file(candidate2) {
            entry.open_file = Some(candidate2.to_string());
            return;
        }
    }

    // Pattern 3: check cmdline args for a file path
    for arg in &entry.cmdline_args {
        let p = Path::new(arg);
        if p.is_absolute() && p.exists() {
            entry.open_file = Some(arg.clone());
            return;
        }
    }
}

/// A quick heuristic: does this string look like a file name?
fn looks_like_file(s: &str) -> bool {
    if s.is_empty() || s.len() > 260 {
        return false;
    }
    // Contains a dot that isn't the first char → likely has an extension
    let has_ext = s.rfind('.').map(|i| i > 0 && i < s.len() - 1).unwrap_or(false);
    // Or it looks like a full path
    let is_path = s.starts_with('C') && s.contains('\\')
        || s.starts_with('/')
        || s.starts_with("\\\\");
    has_ext || is_path
}

/// Build the restore command-line args for a given entry.
/// Called by the restore engine.
pub fn build_launch_args(entry: &WindowEntry) -> Vec<String> {
    match &entry.app_kind {
        AppKind::VSCode => {
            let mut args = vec![];
            if let Some(path) = &entry.open_file {
                args.push("--folder-uri".to_string());
                args.push(format!("file:///{}", path.replace('\\', "/")));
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
        AppKind::Browser { .. } => {
            // Browser restore args are handled by browsers.rs; here we
            // just return the existing cmdline args (which include --profile etc.)
            entry
                .cmdline_args
                .iter()
                .skip(1) // skip argv[0] (the exe path itself)
                .cloned()
                .collect()
        }
        _ => entry
            .cmdline_args
            .iter()
            .skip(1)
            .cloned()
            .collect(),
    }
}
