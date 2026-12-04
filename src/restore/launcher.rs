// restore/launcher.rs — launch processes and wait for their window to appear

use crate::model::WindowEntry;
use std::collections::HashSet;
use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::Path;
use std::time::Duration;
use tracing::{debug, warn};
use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM};
use windows::Win32::System::Threading::{
    CreateProcessW, GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW,
    NORMAL_PRIORITY_CLASS, PROCESS_INFORMATION, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW,
};
use windows::Win32::UI::Shell::{ShellExecuteExW, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible, SetForegroundWindow, ShowWindow,
    SW_RESTORE, SW_SHOWNORMAL,
};

const STILL_ACTIVE_CODE: u32 = 259;
const ERROR_ELEVATION_REQUIRED_CODE: i32 = 0x800702E4u32 as i32; // HRESULT_FROM_WIN32(740)
const MAX_SAFE_CMDLINE_CHARS: usize = 28_000;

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

/// Snapshot of currently visible HWNDs matching `exe_path` before launch,
/// used to detect newly opened windows if the spawned launcher PID hands off.
pub fn snapshot_hwnds_for_exe(exe_path: &str) -> HashSet<isize> {
    let target_name = Path::new(exe_path)
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    let mut set = HashSet::new();
    if target_name.is_empty() {
        return set;
    }
    let mut state = (target_name, &mut set);
    unsafe {
        let _ = EnumWindows(
            Some(collect_exe_hwnds_callback),
            LPARAM(&mut state as *mut _ as isize),
        );
    }
    set
}

unsafe extern "system" fn collect_exe_hwnds_callback(
    hwnd: HWND,
    lparam: LPARAM,
) -> windows::Win32::Foundation::BOOL {
    let state = &mut *(lparam.0 as *mut (String, &mut HashSet<isize>));
    if !IsWindowVisible(hwnd).as_bool() {
        return true.into();
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if let Some(exe) = exe_basename_for_pid(pid) {
        if exe == state.0 {
            state.1.insert(hwnd.0 as isize);
        }
    }
    true.into()
}

fn exe_basename_for_pid(pid: u32) -> Option<String> {
    if pid == 0 {
        return None;
    }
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
        let path = std::ffi::OsString::from_wide(&buf[..size as usize])
            .to_string_lossy()
            .into_owned();
        Path::new(&path)
            .file_name()
            .and_then(|n| n.to_str())
            .map(|s| s.to_ascii_lowercase())
    }
}

/// Wait for either `pid` or any newly-appeared visible window matching `exe_path`.
/// Returns `Err` immediately if the launched process exits with a non-zero crash code
/// and no handoff window appears within a brief grace period.
pub async fn wait_for_window(
    exe_path: &str,
    pid: u32,
    existing: &HashSet<isize>,
    timeout: Duration,
) -> anyhow::Result<HWND> {
    let deadline = tokio::time::Instant::now() + timeout;
    let mut exited_at: Option<(tokio::time::Instant, u32)> = None;

    while tokio::time::Instant::now() < deadline {
        if let Some(hwnd) = find_window_for_pid(pid) {
            return Ok(hwnd);
        }

        let current = snapshot_hwnds_for_exe(exe_path);
        if let Some(&new_raw) = current.difference(existing).next() {
            return Ok(HWND(new_raw as *mut std::ffi::c_void));
        }

        if pid != 0 {
            if let Some(exit_code) = process_exit_code(pid) {
                let (since, recorded_code) =
                    *exited_at.get_or_insert((tokio::time::Instant::now(), exit_code));
                if recorded_code != 0 && since.elapsed() >= Duration::from_millis(1500) {
                    anyhow::bail!(
                        "Process exited shortly after launch (exit code 0x{recorded_code:08X})"
                    );
                }
            }
        }

        tokio::time::sleep(Duration::from_millis(250)).await;
    }

    anyhow::bail!("Window did not appear within {}s", timeout.as_secs())
}

/// Launch an app and wait up to `timeout` for its window to appear.
pub async fn launch_and_wait(entry: &WindowEntry, timeout: Duration) -> anyhow::Result<HWND> {
    let args = crate::snapshot::apps::build_launch_args(entry);
    let existing = snapshot_hwnds_for_exe(&entry.exe_path);
    let pid = launch_process(&entry.exe_path, &args, entry.working_dir.as_deref())?;

    match wait_for_window(&entry.exe_path, pid, &existing, timeout).await {
        Ok(hwnd) => Ok(hwnd),
        Err(e) => {
            warn!("Launch/window wait failed for '{}' (pid {}): {e}", entry.title, pid);
            Err(e)
        }
    }
}

fn process_exit_code(pid: u32) -> Option<u32> {
    if pid == 0 {
        return None;
    }
    unsafe {
        let Ok(raw) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return Some(0);
        };
        let handle = OwnedHandle(raw);
        let mut code = 0u32;
        if GetExitCodeProcess(handle.0, &mut code).is_ok() && code != STILL_ACTIVE_CODE {
            Some(code)
        } else {
            None
        }
    }
}

/// Bring an existing window to the foreground (used by ConflictPolicy::FocusExisting).
pub fn focus_hwnd_raw(hwnd_raw: isize) {
    if hwnd_raw == 0 {
        return;
    }
    unsafe {
        let hwnd = HWND(hwnd_raw as *mut std::ffi::c_void);
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
    }
}

/// Launch a browser with preserved profile flags, optional `--new-window`, and URLs batched
/// within the Windows `CreateProcessW` command-line character limit.
pub fn launch_browser(
    exe_path: &str,
    orig_cmdline_args: &[String],
    working_dir: Option<&str>,
    urls: &[String],
    cdp_port: Option<u16>,
    new_window: bool,
) -> anyhow::Result<u32> {
    // Preserve profile/user-data flags while dropping argv[0], old remote debugging flags, and raw URLs.
    let mut base_args: Vec<String> = orig_cmdline_args
        .iter()
        .skip(1)
        .filter(|a| {
            !a.starts_with("--remote-debugging-port")
                && !a.starts_with("--remote-debugging-address")
                && !a.starts_with("http://")
                && !a.starts_with("https://")
        })
        .cloned()
        .collect();

    if new_window && !base_args.iter().any(|a| a == "--new-window" || a == "-new-window") {
        let is_firefox = Path::new(exe_path)
            .file_name()
            .and_then(|n| n.to_str())
            .map(|n| n.eq_ignore_ascii_case("firefox.exe"))
            .unwrap_or(false);
        base_args.push(if is_firefox { "-new-window" } else { "--new-window" }.to_string());
    }

    if let Some(port) = cdp_port {
        base_args.push(format!("--remote-debugging-port={port}"));
        base_args.push("--remote-debugging-address=127.0.0.1".to_string());
    }

    if urls.is_empty() {
        return launch_process(exe_path, &base_args, working_dir);
    }

    // Batch URLs so no CreateProcessW invocation exceeds MAX_SAFE_CMDLINE_CHARS,
    // while keeping profile/data-dir flags (`profile_args`) on every batch.
    let profile_args: Vec<String> = base_args
        .iter()
        .filter(|a| {
            !a.starts_with("--remote-debugging-port")
                && !a.starts_with("--remote-debugging-address")
        })
        .cloned()
        .collect();

    let mut first_pid = None;
    let mut batch: Vec<String> = base_args.clone();
    let mut batch_len = build_cmdline(exe_path, &batch).len();

    for url in urls {
        let quoted_len = quote_win_arg(url).len() + 1;
        if batch.len() > profile_args.len() && batch_len + quoted_len > MAX_SAFE_CMDLINE_CHARS {
            let pid = launch_process(exe_path, &batch, working_dir)?;
            if first_pid.is_none() {
                first_pid = Some(pid);
            }
            batch = profile_args.clone();
            batch_len = build_cmdline(exe_path, &batch).len();
        }
        batch.push(url.clone());
        batch_len += quoted_len;
    }

    if !batch.is_empty() {
        let pid = launch_process(exe_path, &batch, working_dir)?;
        if first_pid.is_none() {
            first_pid = Some(pid);
        }
    }

    first_pid.ok_or_else(|| anyhow::anyhow!("Failed to launch browser"))
}

/// Create a new process and return its PID, falling back to UAC `ShellExecuteExW`
/// if `CreateProcessW` returns `ERROR_ELEVATION_REQUIRED`.
pub fn launch_process(
    exe_path: &str,
    args: &[String],
    working_dir: Option<&str>,
) -> anyhow::Result<u32> {
    let cmdline = build_cmdline(exe_path, args);
    let mut cmdline_wide: Vec<u16> = OsStr::new(&cmdline)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let exe_wide: Vec<u16> = OsStr::new(exe_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let valid_cwd_wide: Option<Vec<u16>> = working_dir
        .filter(|d| Path::new(d).is_dir())
        .map(|d| OsStr::new(d).encode_wide().chain(std::iter::once(0)).collect());
    let cwd_pcwstr = valid_cwd_wide
        .as_ref()
        .map(|v| PCWSTR(v.as_ptr()))
        .unwrap_or(PCWSTR::null());

    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();

    unsafe {
        match CreateProcessW(
            PCWSTR(exe_wide.as_ptr()),
            PWSTR(cmdline_wide.as_mut_ptr()),
            None,
            None,
            false,
            NORMAL_PRIORITY_CLASS,
            None,
            cwd_pcwstr,
            &si,
            &mut pi,
        ) {
            Ok(()) => {
                let pid = pi.dwProcessId;
                let _ = CloseHandle(pi.hProcess);
                let _ = CloseHandle(pi.hThread);
                debug!("Launched '{}' — pid {}", exe_path, pid);
                Ok(pid)
            }
            Err(e) if e.code().0 == ERROR_ELEVATION_REQUIRED_CODE => {
                debug!("Elevation required for '{}', invoking ShellExecuteExW", exe_path);
                launch_elevated(exe_path, args, working_dir)
            }
            Err(e) => Err(e.into()),
        }
    }
}

unsafe fn launch_elevated(
    exe_path: &str,
    args: &[String],
    working_dir: Option<&str>,
) -> anyhow::Result<u32> {
    use windows::Win32::System::Threading::GetProcessId;

    let params_str: String = args
        .iter()
        .map(|a| quote_win_arg(a))
        .collect::<Vec<_>>()
        .join(" ");
    let exe_wide: Vec<u16> = OsStr::new(exe_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let params_wide: Vec<u16> = OsStr::new(&params_str)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    let cwd_wide: Option<Vec<u16>> = working_dir
        .filter(|d| Path::new(d).is_dir())
        .map(|d| OsStr::new(d).encode_wide().chain(std::iter::once(0)).collect());

    let mut sei = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe_wide.as_ptr()),
        lpParameters: if args.is_empty() {
            PCWSTR::null()
        } else {
            PCWSTR(params_wide.as_ptr())
        },
        lpDirectory: cwd_wide
            .as_ref()
            .map(|v| PCWSTR(v.as_ptr()))
            .unwrap_or(PCWSTR::null()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };

    ShellExecuteExW(&mut sei)?;
    if sei.hProcess.is_invalid() {
        return Ok(0);
    }
    let handle = OwnedHandle(sei.hProcess);
    let pid = GetProcessId(handle.0);
    Ok(pid)
}

/// Escape a single argument according to Windows `CommandLineToArgvW` rules.
pub fn quote_win_arg(arg: &str) -> String {
    if arg.is_empty() {
        return "\"\"".to_string();
    }
    if !arg
        .chars()
        .any(|c| matches!(c, ' ' | '\t' | '\n' | '\u{000B}' | '"'))
    {
        return arg.to_string();
    }

    let mut out = String::with_capacity(arg.len() + 4);
    out.push('"');
    let mut backslashes = 0usize;
    for ch in arg.chars() {
        match ch {
            '\\' => {
                backslashes += 1;
            }
            '"' => {
                for _ in 0..(backslashes * 2 + 1) {
                    out.push('\\');
                }
                out.push('"');
                backslashes = 0;
            }
            other => {
                for _ in 0..backslashes {
                    out.push('\\');
                }
                out.push(other);
                backslashes = 0;
            }
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push('\\');
    }
    out.push('"');
    out
}

pub fn build_cmdline(exe: &str, args: &[String]) -> String {
    let mut s = quote_win_arg(exe);
    for a in args {
        s.push(' ');
        s.push_str(&quote_win_arg(a));
    }
    s
}

struct FindState {
    target_pid: u32,
    result: Option<HWND>,
}

/// Find the first visible top-level window belonging to `target_pid` (zero heap allocation).
fn find_window_for_pid(target_pid: u32) -> Option<HWND> {
    if target_pid == 0 {
        return None;
    }
    let mut state = FindState {
        target_pid,
        result: None,
    };
    unsafe {
        let _ = EnumWindows(
            Some(find_window_callback),
            LPARAM(&mut state as *mut FindState as isize),
        );
    }
    state.result
}

unsafe extern "system" fn find_window_callback(
    hwnd: HWND,
    lparam: LPARAM,
) -> windows::Win32::Foundation::BOOL {
    let state = &mut *(lparam.0 as *mut FindState);
    if !IsWindowVisible(hwnd).as_bool() {
        return true.into();
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == state.target_pid {
        state.result = Some(hwnd);
        return false.into();
    }
    true.into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::windows::split_win_cmdline;

    #[test]
    fn quote_and_split_round_trip() {
        let args = vec![
            r"C:\Program Files\My App\app.exe".to_string(),
            "".to_string(),
            r#"--msg=hello "world""#.to_string(),
            r"C:\Trailing Slash\".to_string(),
            "tab\targ".to_string(),
        ];
        let cmdline = build_cmdline(&args[0], &args[1..]);
        let parsed = split_win_cmdline(&cmdline);
        assert_eq!(parsed, args);
    }
}
