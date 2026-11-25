// snapshot/windows.rs — enumerate all visible top-level windows
// and collect their geometry, process info, and virtual desktop ID.

use crate::model::{AppKind, WindowEntry, WindowPlacement, WindowRect};
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use windows::Win32::Foundation::{HWND, LPARAM, RECT};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowLongPtrW, GetWindowPlacement, GetWindowTextW, GetWindowThreadProcessId,
    IsWindowVisible, GWL_EXSTYLE, SHOW_WINDOW_CMD, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED,
    WINDOWPLACEMENT, WS_EX_TOOLWINDOW,
};

use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, EnumDesktopWindows, OpenDesktopW, OpenInputDesktop, SetThreadDesktop,
    DESKTOP_ACCESS_FLAGS, DESKTOP_ENUMERATE, DESKTOP_READOBJECTS,
};
use windows::core::w;

/// Entry point: returns all visible, non-trivial top-level windows.
pub fn enumerate_windows() -> anyhow::Result<Vec<WindowEntry>> {
    let mut entries: Vec<WindowEntry> = Vec::new();

    unsafe {
        windows::Win32::Foundation::SetLastError(windows::Win32::Foundation::WIN32_ERROR(0));
        let ptr = &mut entries as *mut Vec<WindowEntry>;

        // Try to connect thread to the interactive input desktop (Default)
        let access = DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS.0 | DESKTOP_ENUMERATE.0);
        let hdesk = OpenInputDesktop(Default::default(), false, access)
            .or_else(|_| OpenDesktopW(w!("Default"), Default::default(), false, access.0));

        if let Ok(desk) = hdesk {
            let _ = SetThreadDesktop(desk);
            let res = EnumDesktopWindows(desk, Some(enum_windows_callback), LPARAM(ptr as isize));
            let _ = CloseDesktop(desk);
            if res.is_ok() || !entries.is_empty() {
                return Ok(entries);
            }
        }

        // Fallback to standard EnumWindows
        let res = EnumWindows(Some(enum_windows_callback), LPARAM(ptr as isize));
        if let Err(e) = res {
            tracing::warn!("EnumWindows returned error: {e:?}, entries collected so far: {}", entries.len());
            if entries.is_empty() {
                return Err(e.into());
            }
        }
    }

    Ok(entries)
}

unsafe extern "system" fn enum_windows_callback(hwnd: HWND, lparam: LPARAM) -> windows::Win32::Foundation::BOOL {
    let entries = &mut *(lparam.0 as *mut Vec<WindowEntry>);

    // Skip invisible windows.
    if !IsWindowVisible(hwnd).as_bool() {
        return true.into();
    }

    // Skip windows with WS_EX_TOOLWINDOW (tray popups, tooltips, etc.)
    let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    if ex_style & (WS_EX_TOOLWINDOW.0 as isize) != 0 {
        return true.into();
    }

    // Get window title — skip windows with empty titles.
    let mut title_buf = [0u16; 512];
    let title_len = GetWindowTextW(hwnd, &mut title_buf);
    if title_len == 0 {
        return true.into();
    }
    let title = OsString::from_wide(&title_buf[..title_len as usize])
        .to_string_lossy()
        .into_owned();

    // Skip our own tray window.
    if title.contains("Pause — session snapshot") {
        return true.into();
    }

    // Get PID then exe path.
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    let exe_path = get_exe_path(pid).unwrap_or_default();
    if exe_path.is_empty() {
        return true.into();
    }

    tracing::info!("Found visible window: '{}' (exe: '{}', pid: {})", title, exe_path, pid);

    // Window rect.
    let mut rect = RECT::default();
    let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(hwnd, &mut rect);
    let window_rect = WindowRect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };

    // Window placement (normal / min / max).
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    let _ = GetWindowPlacement(hwnd, &mut placement);
    let window_placement = match SHOW_WINDOW_CMD(placement.showCmd as i32) {
        SW_SHOWMINIMIZED => WindowPlacement::Minimized,
        SW_SHOWMAXIMIZED => WindowPlacement::Maximized,
        _ => WindowPlacement::Normal,
    };

    // Virtual desktop ID — handled separately in desktops.rs;
    // we store a placeholder here and fill it in after enumeration.
    let desktop_id = crate::snapshot::desktops::get_window_desktop_id(hwnd)
        .unwrap_or_else(|_| "unknown".to_string());

    // Cmdline args (best-effort — may be empty for elevated processes).
    let cmdline_args = get_cmdline(pid).unwrap_or_default();

    entries.push(WindowEntry {
        title,
        exe_path,
        cmdline_args,
        working_dir: None, // enriched by apps.rs where needed
        desktop_id,
        rect: window_rect,
        placement: window_placement,
        app_kind: AppKind::Generic, // classified by apps.rs
        browser_tabs: None,         // populated by browsers.rs
        open_file: None,            // populated by apps.rs
    });

    true.into()
}

/// Get the full exe path for a PID.
fn get_exe_path(pid: u32) -> Option<String> {
    unsafe {
        let handle =
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        QueryFullProcessImageNameW(handle, PROCESS_NAME_WIN32, windows::core::PWSTR(buf.as_mut_ptr()), &mut size).ok()?;
        let _ = windows::Win32::Foundation::CloseHandle(handle);
        Some(
            OsString::from_wide(&buf[..size as usize])
                .to_string_lossy()
                .into_owned(),
        )
    }
}

/// Get the command-line of a process (best-effort; fails for elevated procs).
/// Uses WMI via PowerShell to avoid needing SeDebugPrivilege.
fn get_cmdline(pid: u32) -> Option<Vec<String>> {
    // We deliberately use a quick PowerShell query rather than
    // NtQueryInformationProcess + ReadProcessMemory, which requires
    // matching or higher integrity level.
    let output = std::process::Command::new("powershell")
        .args([
            "-NoProfile",
            "-NonInteractive",
            "-Command",
            &format!(
                "(Get-WmiObject Win32_Process -Filter 'ProcessId={pid}').CommandLine"
            ),
        ])
        .output()
        .ok()?;

    let raw = String::from_utf8_lossy(&output.stdout).trim().to_string();
    if raw.is_empty() {
        return None;
    }

    // Split the raw command line into tokens (naive split on spaces for now;
    // a proper parser would handle quoted args).
    Some(shell_words_split(&raw))
}

/// Very simple command-line splitter that respects double-quoted tokens.
fn shell_words_split(s: &str) -> Vec<String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut in_quotes = false;

    for ch in s.chars() {
        match ch {
            '"' => in_quotes = !in_quotes,
            ' ' | '\t' if !in_quotes => {
                if !current.is_empty() {
                    args.push(current.clone());
                    current.clear();
                }
            }
            _ => current.push(ch),
        }
    }
    if !current.is_empty() {
        args.push(current);
    }
    args
}
