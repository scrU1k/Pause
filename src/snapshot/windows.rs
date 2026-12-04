// snapshot/windows.rs — enumerate all visible top-level windows
// and collect their geometry, process info, and virtual desktop ID.

use crate::model::{AppKind, WindowEntry, WindowPlacement, WindowRect};
use crate::snapshot::desktops::DesktopSession;
use std::ffi::{c_void, OsString};
use std::os::windows::ffi::OsStringExt;
use windows::core::{s, w, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DwmGetWindowAttribute, DWMWA_CLOAKED, DWM_CLOAKED_APP, DWM_CLOAKED_INHERITED,
};
use windows::Win32::System::Diagnostics::Debug::ReadProcessMemory;
use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, EnumDesktopWindows, OpenDesktopW, OpenInputDesktop, DESKTOP_ACCESS_FLAGS,
    DESKTOP_ENUMERATE, DESKTOP_READOBJECTS,
};
use windows::Win32::System::Threading::{
    OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_VM_READ,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetClassNameW, GetWindow, GetWindowLongPtrW, GetWindowPlacement, GetWindowRect,
    GetWindowTextW, GetWindowThreadProcessId, IsWindowVisible, GWL_EXSTYLE, GW_OWNER,
    SHOW_WINDOW_CMD, SW_SHOWMAXIMIZED, SW_SHOWMINIMIZED, WINDOWPLACEMENT, WS_EX_TOOLWINDOW,
};

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

struct EnumContext<'a> {
    entries: &'a mut Vec<WindowEntry>,
    desktops: &'a DesktopSession,
    self_pid: u32,
}

/// Entry point: returns all visible, non-trivial top-level windows.
pub fn enumerate_windows() -> anyhow::Result<Vec<WindowEntry>> {
    let mut entries: Vec<WindowEntry> = Vec::new();
    let desktops = DesktopSession::new();
    let mut ctx = EnumContext {
        entries: &mut entries,
        desktops: &desktops,
        self_pid: std::process::id(),
    };

    unsafe {
        let ptr = &mut ctx as *mut EnumContext<'_>;

        // Prefer EnumDesktopWindows on the interactive desktop without mutating
        // the calling Tokio worker thread's desktop via SetThreadDesktop.
        let access = DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS.0 | DESKTOP_ENUMERATE.0);
        let hdesk = OpenInputDesktop(Default::default(), false, access)
            .or_else(|_| OpenDesktopW(w!("Default"), Default::default(), false, access.0));

        if let Ok(desk) = hdesk {
            let res = EnumDesktopWindows(desk, Some(enum_windows_callback), LPARAM(ptr as isize));
            let _ = CloseDesktop(desk);
            if res.is_ok() || !ctx.entries.is_empty() {
                return Ok(entries);
            }
        }

        let res = EnumWindows(Some(enum_windows_callback), LPARAM(ptr as isize));
        if let Err(e) = res {
            tracing::warn!(
                "EnumWindows returned error: {e:?}, entries collected: {}",
                ctx.entries.len()
            );
            if ctx.entries.is_empty() {
                return Err(e.into());
            }
        }
    }

    Ok(entries)
}

unsafe extern "system" fn enum_windows_callback(
    hwnd: HWND,
    lparam: LPARAM,
) -> windows::Win32::Foundation::BOOL {
    let ctx = &mut *(lparam.0 as *mut EnumContext<'_>);

    // Skip invisible windows.
    if !IsWindowVisible(hwnd).as_bool() {
        return true.into();
    }

    // Skip owned secondary windows (dialogs/popups) and tool windows.
    if GetWindow(hwnd, GW_OWNER).is_ok() {
        return true.into();
    }
    let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
    if ex_style & (WS_EX_TOOLWINDOW.0 as isize) != 0 {
        return true.into();
    }

    // Skip suspended UWP / inherited cloaked windows while keeping windows
    // on other virtual desktops (`DWM_CLOAKED_SHELL`).
    let mut cloaked: u32 = 0;
    if DwmGetWindowAttribute(
        hwnd,
        DWMWA_CLOAKED,
        &mut cloaked as *mut u32 as *mut c_void,
        std::mem::size_of::<u32>() as u32,
    )
    .is_ok()
        && (cloaked & (DWM_CLOAKED_APP | DWM_CLOAKED_INHERITED)) != 0
    {
        return true.into();
    }

    // Get window title — skip windows with empty titles.
    let mut title_buf = [0u16; 512];
    let title_len = GetWindowTextW(hwnd, &mut title_buf);
    if title_len <= 0 {
        return true.into();
    }
    let title = OsString::from_wide(&title_buf[..title_len as usize])
        .to_string_lossy()
        .into_owned();

    // Get PID and skip our own process (GUI, tray, trigger windows).
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == 0 || pid == ctx.self_pid {
        return true.into();
    }

    let exe_path = get_exe_path(pid).unwrap_or_default();
    if exe_path.is_empty() {
        return true.into();
    }

    let class_name = get_window_class_name(hwnd);

    let desktop_id = ctx
        .desktops
        .get_window_desktop_id(hwnd)
        .unwrap_or_else(|_| "unknown".to_string());

    if is_background_os_window(
        &class_name,
        &exe_path,
        &desktop_id,
        ctx.desktops.is_available(),
    ) {
        return true.into();
    }

    // Window placement (normal / min / max).
    let mut placement = WINDOWPLACEMENT {
        length: std::mem::size_of::<WINDOWPLACEMENT>() as u32,
        ..Default::default()
    };
    let has_placement = GetWindowPlacement(hwnd, &mut placement).is_ok();
    let window_placement = if has_placement {
        match SHOW_WINDOW_CMD(placement.showCmd as i32) {
            SW_SHOWMINIMIZED => WindowPlacement::Minimized,
            SW_SHOWMAXIMIZED => WindowPlacement::Maximized,
            _ => WindowPlacement::Normal,
        }
    } else {
        WindowPlacement::Normal
    };

    // For minimized/maximized windows, use rcNormalPosition so we never record
    // minimized (-32000, -32000) off-screen coordinates or resize-border overhangs.
    let mut rect = RECT::default();
    if window_placement == WindowPlacement::Normal || !has_placement {
        let _ = GetWindowRect(hwnd, &mut rect);
    } else {
        rect = placement.rcNormalPosition;
    }

    if rect.right <= rect.left || rect.bottom <= rect.top {
        return true.into();
    }

    let window_rect = WindowRect {
        left: rect.left,
        top: rect.top,
        right: rect.right,
        bottom: rect.bottom,
    };

    tracing::debug!("Captured window (pid={pid}, exe='{}')", exe_path);

    // Fast in-memory PEB read for cmdline & working_dir (no child processes!).
    let (cmdline_args, working_dir) = get_process_cmdline_and_cwd(pid);

    ctx.entries.push(WindowEntry {
        title,
        exe_path,
        cmdline_args: cmdline_args.unwrap_or_default(),
        working_dir,
        desktop_id,
        rect: window_rect,
        placement: window_placement,
        app_kind: AppKind::Generic,
        browser_tabs: None,
        browser_window_id: None,
        tab_capture_source: crate::model::TabCaptureSource::None,
        open_file: None,
    });

    true.into()
}

fn get_window_class_name(hwnd: HWND) -> String {
    unsafe {
        let mut buf = [0u16; 256];
        let len = GetClassNameW(hwnd, &mut buf);
        if len <= 0 {
            return String::new();
        }
        OsString::from_wide(&buf[..len as usize])
            .to_string_lossy()
            .into_owned()
    }
}

/// Filter out Windows OS background hosts, shell surfaces, and suspended/unassigned UWP frames
/// that Windows manages automatically rather than user-opened application windows.
pub(crate) fn is_background_os_window(
    class_name: &str,
    exe_path: &str,
    desktop_id: &str,
    has_vd_mgr: bool,
) -> bool {
    if matches!(
        class_name,
        "Windows.UI.Core.CoreWindow"
            | "Progman"
            | "WorkerW"
            | "Shell_TrayWnd"
            | "Shell_SecondaryTrayWnd"
    ) {
        return true;
    }

    let exe_name = std::path::Path::new(exe_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();

    if matches!(
        exe_name.as_str(),
        "textinputhost.exe"
            | "searchhost.exe"
            | "searchapp.exe"
            | "searchui.exe"
            | "startmenuexperiencehost.exe"
            | "shellexperiencehost.exe"
            | "shellhost.exe"
            | "lockapp.exe"
            | "widgets.exe"
            | "widgetservice.exe"
            | "crossdeviceresume.exe"
            | "gamebar.exe"
            | "gamebarpresencewriter.exe"
            | "systemsettings.exe"
    ) {
        return true;
    }

    let unassigned_desktop = desktop_id == "unknown" || desktop_id.starts_with("00000000");
    if has_vd_mgr
        && unassigned_desktop
        && (class_name == "ApplicationFrameWindow"
            || exe_name == "applicationframehost.exe"
            || exe_name == "phoneexperiencehost.exe")
    {
        return true;
    }

    false
}

/// Get the full exe path for a PID without leaking the process handle.
fn get_exe_path(pid: u32) -> Option<String> {
    unsafe {
        let raw = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let handle = OwnedHandle(raw);
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        QueryFullProcessImageNameW(
            handle.0,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .ok()?;
        Some(
            OsString::from_wide(&buf[..size as usize])
                .to_string_lossy()
                .into_owned(),
        )
    }
}

type NtQueryInfoFn = unsafe extern "system" fn(
    HANDLE,
    u32,
    *mut c_void,
    u32,
    *mut u32,
) -> i32;

#[repr(C)]
#[derive(Default)]
struct ProcessBasicInformation {
    exit_status: isize,
    peb_base_address: usize,
    affinity_mask: usize,
    base_priority: isize,
    unique_process_id: usize,
    inherited_from_unique_process_id: usize,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UnicodeString64 {
    length: u16,
    maximum_length: u16,
    _pad: u32,
    buffer: u64,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct UnicodeString32 {
    length: u16,
    maximum_length: u16,
    buffer: u32,
}

static NT_QUERY_INFO: std::sync::OnceLock<Option<NtQueryInfoFn>> = std::sync::OnceLock::new();

fn nt_query_info_process() -> Option<NtQueryInfoFn> {
    *NT_QUERY_INFO.get_or_init(|| unsafe {
        let ntdll = GetModuleHandleW(w!("ntdll.dll")).ok()?;
        let proc_addr = GetProcAddress(ntdll, s!("NtQueryInformationProcess"))?;
        Some(std::mem::transmute::<
            unsafe extern "system" fn() -> isize,
            NtQueryInfoFn,
        >(proc_addr))
    })
}

/// Resolve a potentially non-normalized `RTL_USER_PROCESS_PARAMETERS` buffer address.
fn resolve_proc_param_ptr(params_addr: usize, flags: u32, raw_buf: usize) -> usize {
    if raw_buf == 0 {
        return 0;
    }
    // RTL_USER_PROC_PARAMS_NORMALIZED = 0x01; if unset, Buffer is an offset from params_addr.
    if (flags & 1) == 0 && raw_buf < params_addr {
        params_addr.saturating_add(raw_buf)
    } else {
        raw_buf
    }
}

/// Read a process's command line and current working directory directly from its PEB.
/// Returns `(None, None)` gracefully for elevated/protected processes.
fn get_process_cmdline_and_cwd(pid: u32) -> (Option<Vec<String>>, Option<String>) {
    unsafe {
        let Ok(raw_handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_VM_READ, false, pid) else {
            return (None, None);
        };
        let handle = OwnedHandle(raw_handle);

        let Some(nt_query) = nt_query_info_process() else {
            return (None, None);
        };

        // Check if target is 32-bit WoW64 (ProcessWow64Information = 26).
        let mut wow64_peb: usize = 0;
        let mut ret_len = 0u32;
        let status_wow = nt_query(
            handle.0,
            26,
            &mut wow64_peb as *mut usize as *mut c_void,
            std::mem::size_of::<usize>() as u32,
            &mut ret_len,
        );

        if status_wow >= 0 && wow64_peb != 0 {
            // 32-bit PEB layout: ProcessParameters @ 0x10;
            // Flags @ 0x08; CurrentDirectory.DosPath @ 0x24; CommandLine @ 0x40.
            let Some(params_addr) = read_pod::<u32>(handle.0, wow64_peb + 0x10) else {
                return (None, None);
            };
            if params_addr == 0 {
                return (None, None);
            }
            let flags = read_pod::<u32>(handle.0, params_addr as usize + 0x08).unwrap_or(1);
            let cwd = read_pod::<UnicodeString32>(handle.0, params_addr as usize + 0x24)
                .and_then(|u| {
                    let ptr = resolve_proc_param_ptr(params_addr as usize, flags, u.buffer as usize);
                    read_remote_utf16(handle.0, ptr, u.length)
                });
            let cmd = read_pod::<UnicodeString32>(handle.0, params_addr as usize + 0x40)
                .and_then(|u| {
                    let ptr = resolve_proc_param_ptr(params_addr as usize, flags, u.buffer as usize);
                    read_remote_utf16(handle.0, ptr, u.length)
                })
                .map(|raw| split_win_cmdline(&raw));
            return (cmd, cwd);
        }

        // 64-bit ProcessBasicInformation = 0.
        let mut pbi = ProcessBasicInformation::default();
        let status = nt_query(
            handle.0,
            0,
            &mut pbi as *mut ProcessBasicInformation as *mut c_void,
            std::mem::size_of::<ProcessBasicInformation>() as u32,
            &mut ret_len,
        );
        if status < 0 || pbi.peb_base_address == 0 {
            return (None, None);
        }

        // 64-bit PEB layout: ProcessParameters @ 0x20;
        // Flags @ 0x08; CurrentDirectory.DosPath @ 0x38; CommandLine @ 0x70.
        let Some(params_addr) = read_pod::<u64>(handle.0, pbi.peb_base_address + 0x20) else {
            return (None, None);
        };
        if params_addr == 0 {
            return (None, None);
        }
        let flags = read_pod::<u32>(handle.0, params_addr as usize + 0x08).unwrap_or(1);
        let cwd = read_pod::<UnicodeString64>(handle.0, params_addr as usize + 0x38)
            .and_then(|u| {
                let ptr = resolve_proc_param_ptr(params_addr as usize, flags, u.buffer as usize);
                read_remote_utf16(handle.0, ptr, u.length)
            });
        let cmd = read_pod::<UnicodeString64>(handle.0, params_addr as usize + 0x70)
            .and_then(|u| {
                let ptr = resolve_proc_param_ptr(params_addr as usize, flags, u.buffer as usize);
                read_remote_utf16(handle.0, ptr, u.length)
            })
            .map(|raw| split_win_cmdline(&raw));

        (cmd, cwd)
    }
}

unsafe fn read_pod<T: Copy + Default>(process: HANDLE, addr: usize) -> Option<T> {
    if addr == 0 {
        return None;
    }
    let mut val = T::default();
    let mut read = 0usize;
    ReadProcessMemory(
        process,
        addr as *const c_void,
        &mut val as *mut T as *mut c_void,
        std::mem::size_of::<T>(),
        Some(&mut read),
    )
    .ok()?;
    if read == std::mem::size_of::<T>() {
        Some(val)
    } else {
        None
    }
}

unsafe fn read_remote_utf16(process: HANDLE, addr: usize, byte_len: u16) -> Option<String> {
    if addr == 0 || byte_len == 0 || !byte_len.is_multiple_of(2) {
        return None;
    }
    let count = (byte_len / 2) as usize;
    let mut buf = vec![0u16; count];
    let mut read = 0usize;
    ReadProcessMemory(
        process,
        addr as *const c_void,
        buf.as_mut_ptr() as *mut c_void,
        byte_len as usize,
        Some(&mut read),
    )
    .ok()?;
    let units = read / 2;
    let s = OsString::from_wide(&buf[..units])
        .to_string_lossy()
        .trim_end_matches('\0')
        .to_string();
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

/// Split a Windows command line according to `CommandLineToArgvW` rules
/// (handling backslashes before quotes, escaped quotes, tabs, and empty `""`).
pub fn split_win_cmdline(s: &str) -> Vec<String> {
    let mut args = Vec::new();
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        while i < chars.len() && (chars[i] == ' ' || chars[i] == '\t') {
            i += 1;
        }
        if i >= chars.len() {
            break;
        }

        let mut arg = String::new();
        let mut in_quotes = false;

        while i < chars.len() {
            let ch = chars[i];
            if !in_quotes && (ch == ' ' || ch == '\t') {
                break;
            }
            if ch == '\\' {
                let mut slashes = 0usize;
                while i < chars.len() && chars[i] == '\\' {
                    slashes += 1;
                    i += 1;
                }
                if i < chars.len() && chars[i] == '"' {
                    for _ in 0..(slashes / 2) {
                        arg.push('\\');
                    }
                    if slashes % 2 == 1 {
                        arg.push('"');
                        i += 1;
                    } else {
                        in_quotes = !in_quotes;
                        i += 1;
                    }
                } else {
                    for _ in 0..slashes {
                        arg.push('\\');
                    }
                }
            } else if ch == '"' {
                if in_quotes && i + 1 < chars.len() && chars[i + 1] == '"' {
                    arg.push('"');
                    i += 2;
                } else {
                    in_quotes = !in_quotes;
                    i += 1;
                }
            } else {
                arg.push(ch);
                i += 1;
            }
        }

        args.push(arg);
    }

    args
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_win_cmdline_handles_quotes_backslashes_and_empty() {
        let parsed = split_win_cmdline(
            r#""C:\Program Files\App\app.exe" --flag="hello \"world\"" "" "C:\My Dir\\" plain"#,
        );
        assert_eq!(
            parsed,
            vec![
                r"C:\Program Files\App\app.exe",
                r#"--flag=hello "world""#,
                "",
                r"C:\My Dir\",
                "plain",
            ]
        );
    }

    #[test]
    fn filters_background_os_and_suspended_uwp_windows() {
        assert!(is_background_os_window(
            "Windows.UI.Core.CoreWindow",
            r"C:\Windows\SystemApps\MicrosoftWindows.Client.CBS\TextInputHost.exe",
            "unknown",
            true,
        ));
        assert!(is_background_os_window(
            "ApplicationFrameWindow",
            r"C:\Windows\System32\ApplicationFrameHost.exe",
            "00000000-0000-0000-0000-000000000000",
            true,
        ));
        assert!(!is_background_os_window(
            "ApplicationFrameWindow",
            r"C:\Windows\System32\ApplicationFrameHost.exe",
            "0547bb52-7eb8-4f06-b66c-86a2513c850c",
            true,
        ));
        assert!(!is_background_os_window(
            "Chrome_WidgetWin_1",
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            "0547bb52-7eb8-4f06-b66c-86a2513c850c",
            true,
        ));
    }
}
