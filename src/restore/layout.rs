// restore/layout.rs — restore window size, position, and show state

use crate::model::{WindowEntry, WindowPlacement};
use tracing::warn;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MoveWindow, ShowWindow, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
};

const ERROR_ACCESS_DENIED_HRESULT: i32 = 0x80070005u32 as i32;

/// Clamp a saved rect onto the nearest active monitor's work area with sane minimum bounds.
fn clamp_to_nearest_monitor(left: i32, top: i32, width: i32, height: i32) -> (i32, i32, i32, i32) {
    let w = width.max(160);
    let h = height.max(100);
    let desired = RECT {
        left,
        top,
        right: left.saturating_add(w),
        bottom: top.saturating_add(h),
    };

    unsafe {
        let hmon = MonitorFromRect(&desired, MONITOR_DEFAULTTONEAREST);
        let mut mi = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if GetMonitorInfoW(hmon, &mut mi).as_bool() {
            let work = mi.rcWork;
            let work_w = (work.right - work.left).max(160);
            let work_h = (work.bottom - work.top).max(100);
            let clamped_w = w.min(work_w);
            let clamped_h = h.min(work_h);
            let clamped_x = left.clamp(work.left, work.right - clamped_w);
            let clamped_y = top.clamp(work.top, work.bottom - clamped_h);
            return (clamped_x, clamped_y, clamped_w, clamped_h);
        }
    }

    (left, top, w, h)
}

/// Restore a window's position, size, and placement state.
pub fn restore_window_layout(hwnd: HWND, entry: &WindowEntry) -> anyhow::Result<()> {
    let r = &entry.rect;
    let (x, y, w, h) = clamp_to_nearest_monitor(r.left, r.top, r.width(), r.height());

    unsafe {
        let move_res = match entry.placement {
            WindowPlacement::Maximized => {
                // Restore first so a window initially launched maximized on Monitor 1
                // can actually relocate to Monitor 2 before re-maximizing.
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let res = MoveWindow(hwnd, x, y, w, h, false);
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
                res
            }
            WindowPlacement::Minimized => {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let res = MoveWindow(hwnd, x, y, w, h, false);
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
                res
            }
            WindowPlacement::Normal => {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                MoveWindow(hwnd, x, y, w, h, true)
            }
        };

        if let Err(e) = move_res {
            if e.code().0 == ERROR_ACCESS_DENIED_HRESULT {
                warn!("UIPI blocked MoveWindow for elevated window '{}'", entry.title);
                return Ok(());
            }
            return Err(e.into());
        }
    }
    Ok(())
}
