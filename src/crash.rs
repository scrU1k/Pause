// crash.rs — local-only unclean-shutdown sentinel and panic crash log capture

use chrono::{DateTime, Local};
use serde::{Deserialize, Serialize};
use std::backtrace::Backtrace;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};
use tracing::warn;
use windows::core::PWSTR;
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::System::Threading::{
    GetExitCodeProcess, OpenProcess, QueryFullProcessImageNameW, PROCESS_NAME_WIN32,
    PROCESS_QUERY_LIMITED_INFORMATION,
};

const STILL_ACTIVE_CODE: u32 = 259;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeSentinel {
    pub pid: u32,
    pub started_at: DateTime<Local>,
    pub clean_exit: bool,
}

pub fn sentinel_path() -> PathBuf {
    crate::config::data_dir().join("runtime_state.json")
}

/// Check whether a previous Pause session exited uncleanly (BSOD, power loss, or crash)
/// and immediately arm a new sentinel with `clean_exit: false` for this process.
pub fn check_and_arm_sentinel() -> Option<RuntimeSentinel> {
    check_and_arm_sentinel_at(&sentinel_path())
}

pub fn check_and_arm_sentinel_at(path: &Path) -> Option<RuntimeSentinel> {
    let previous = std::fs::read_to_string(path)
        .ok()
        .and_then(|raw| serde_json::from_str::<RuntimeSentinel>(&raw).ok())
        .filter(|s| !s.clean_exit && !is_pause_pid_alive(s.pid));

    if let Some(ref prev) = previous {
        warn!(
            "Unclean shutdown/crash detected from prior session (pid={}, started={})",
            prev.pid, prev.started_at
        );
    }

    let current = RuntimeSentinel {
        pid: std::process::id(),
        started_at: Local::now(),
        clean_exit: false,
    };
    if let Ok(json) = serde_json::to_string_pretty(&current) {
        let _ = crate::store::write_atomic(path, json.as_bytes());
    }

    previous
}

/// Mark the current runtime sentinel as cleanly exited (`clean_exit: true`).
pub fn mark_clean_exit() {
    mark_clean_exit_at(&sentinel_path());
}

pub fn mark_clean_exit_at(path: &Path) {
    let current = RuntimeSentinel {
        pid: std::process::id(),
        started_at: Local::now(),
        clean_exit: true,
    };
    if let Ok(json) = serde_json::to_string_pretty(&current) {
        let _ = crate::store::write_atomic(path, json.as_bytes());
    }
}

fn is_pause_pid_alive(pid: u32) -> bool {
    if pid == 0 || pid == std::process::id() {
        return false;
    }
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let _guard = HandleGuard(handle);
        let mut code = 0u32;
        if GetExitCodeProcess(handle, &mut code).is_err() || code != STILL_ACTIVE_CODE {
            return false;
        }
        let mut buf = [0u16; 1024];
        let mut size = buf.len() as u32;
        if QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut size,
        )
        .is_err()
        {
            return false;
        }
        let exe = OsString::from_wide(&buf[..size as usize])
            .to_string_lossy()
            .to_ascii_lowercase();
        exe.contains("pause")
    }
}

struct HandleGuard(HANDLE);

impl Drop for HandleGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

/// Install a local-only panic hook that captures panic info + backtrace to
/// `%APPDATA%\Pause\logs\crash_<timestamp>.log`.
pub fn install_panic_hook() {
    let default_hook = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let log_dir = crate::config::data_dir().join("logs");
        let _ = std::fs::create_dir_all(&log_dir);
        let ts = Local::now().format("%Y-%m-%d_%H-%M-%S");
        let path = log_dir.join(format!("crash_{ts}.log"));

        let thread = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "unknown".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "non-string panic payload".to_string()
        };
        let bt = Backtrace::force_capture();
        let report = format!(
            "Pause Crash Report ({ts})\nThread: {thread}\nLocation: {location}\nPanic: {payload}\n\nBacktrace:\n{bt}\n"
        );
        let _ = crate::store::write_atomic(&path, report.as_bytes());

        default_hook(info);
    }));
}

/// Return unacknowledged local crash logs (`crash_*.log`, excluding `.ack.log`), newest first.
pub fn recent_crash_logs() -> Vec<PathBuf> {
    let log_dir = crate::config::data_dir().join("logs");
    let Ok(entries) = std::fs::read_dir(&log_dir) else {
        return vec![];
    };
    let mut logs: Vec<PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("crash_") && n.ends_with(".log") && !n.ends_with(".ack.log"))
                .unwrap_or(false)
        })
        .collect();
    logs.sort();
    logs.reverse();
    logs
}

/// Mark a local crash log as acknowledged so its banner does not reappear on next launch.
pub fn acknowledge_crash_log(path: &Path) -> anyhow::Result<()> {
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("crash");
    let ack_path = path.with_file_name(format!("{stem}.ack.log"));
    std::fs::rename(path, ack_path)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unclean_sentinel_detected_when_pid_dead_and_cleared_on_clean_exit() {
        let dir = std::env::temp_dir().join(format!("pause_crash_test_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("runtime_state.json");

        // Write a stale unclean sentinel for a guaranteed non-existent PID
        let stale = RuntimeSentinel {
            pid: 999_999,
            started_at: Local::now(),
            clean_exit: false,
        };
        crate::store::write_atomic(&path, serde_json::to_string(&stale).unwrap().as_bytes())
            .unwrap();

        let detected = check_and_arm_sentinel_at(&path);
        assert!(detected.is_some());

        // Subsequent clean exit marks clean_exit = true so next boot finds nothing
        mark_clean_exit_at(&path);
        assert!(check_and_arm_sentinel_at(&path).is_none());

        let _ = std::fs::remove_dir_all(&dir);
    }
}
