// restore/launcher.rs — launch processes and wait for their window to appear

use crate::model::WindowEntry;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use std::time::Duration;
use tracing::{debug, warn};
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Threading::{
    CreateProcessW, PROCESS_INFORMATION, STARTUPINFOW,
    NORMAL_PRIORITY_CLASS,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GetWindowThreadProcessId, IsWindowVisible,
};
use windows::Win32::Foundation::LPARAM;

/// Launch an app and wait up to `timeout` for its window to appear.
/// Returns the HWND of the new window, or None if it didn't appear in time.
pub async fn launch_and_wait(
    entry: &WindowEntry,
    timeout: Duration,
) -> anyhow::Result<Option<HWND>> {
    let args = crate::snapshot::apps::build_launch_args(entry);
    let pid = launch_process(&entry.exe_path, &args)?;

    // Poll for the window to appear.
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        if let Some(hwnd) = find_window_for_pid(pid) {
            return Ok(Some(hwnd));
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    warn!(
        "Window for '{}' (pid {}) did not appear within {:?}",
        entry.title, pid, timeout
    );
    Ok(None)
}

/// Launch a browser with a list of URLs as command-line arguments.
pub fn launch_browser(
    exe_path: &str,
    urls: &[String],
    cdp_port: Option<u16>,
) -> anyhow::Result<u32> {
    let mut args = vec![];
    if let Some(port) = cdp_port {
        args.push(format!("--remote-debugging-port={port}"));
        args.push("--remote-debugging-address=127.0.0.1".to_string());
    }
    args.extend_from_slice(urls);
    launch_process(exe_path, &args)
}

/// Create a new process and return its PID.
fn launch_process(exe_path: &str, args: &[String]) -> anyhow::Result<u32> {
    // Build the command-line string: `"exe_path" arg1 arg2 ...`
    let cmdline = build_cmdline(exe_path, args);
    let mut cmdline_wide: Vec<u16> = OsStr::new(&cmdline)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let exe_wide: Vec<u16> = OsStr::new(exe_path)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();

    let si = STARTUPINFOW {
        cb: std::mem::size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();

    unsafe {
        CreateProcessW(
            windows::core::PCWSTR(exe_wide.as_ptr()),
            windows::core::PWSTR(cmdline_wide.as_mut_ptr()),
            None,
            None,
            false,
            NORMAL_PRIORITY_CLASS,
            None,
            None,
            &si,
            &mut pi,
        )?;
        let pid = pi.dwProcessId;
        let _ = windows::Win32::Foundation::CloseHandle(pi.hProcess);
        let _ = windows::Win32::Foundation::CloseHandle(pi.hThread);
        debug!("Launched '{}' — pid {}", exe_path, pid);
        Ok(pid)
    }
}

fn build_cmdline(exe: &str, args: &[String]) -> String {
    let mut s = format!("\"{exe}\"");
    for a in args {
        if a.contains(' ') {
            s.push_str(&format!(" \"{a}\""));
        } else {
            s.push(' ');
            s.push_str(a);
        }
    }
    s
}

/// Find the first visible top-level window belonging to a PID.
fn find_window_for_pid(target_pid: u32) -> Option<HWND> {
    let mut result: Option<HWND> = None;
    unsafe {
        let ptr = &mut result as *mut Option<HWND>;
        // We pack (pid, result_ptr) into a single LPARAM via a Box.
        let state = Box::new((target_pid, ptr));
        let _ = EnumWindows(
            Some(find_window_callback),
            LPARAM(Box::into_raw(state) as isize),
        );
    }
    result
}

unsafe extern "system" fn find_window_callback(
    hwnd: HWND,
    lparam: LPARAM,
) -> windows::Win32::Foundation::BOOL {
    let state = &mut *(lparam.0 as *mut (u32, *mut Option<HWND>));
    let target_pid = state.0;
    let result_ptr = state.1;

    if !IsWindowVisible(hwnd).as_bool() {
        return true.into();
    }
    let mut pid = 0u32;
    GetWindowThreadProcessId(hwnd, Some(&mut pid));
    if pid == target_pid {
        *result_ptr = Some(hwnd);
        return false.into(); // stop enumeration
    }
    true.into()
}
