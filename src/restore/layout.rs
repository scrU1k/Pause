// restore/layout.rs — restore window size, position, show state, and monitor scaling

use crate::model::{MonitorInfo, WindowEntry, WindowPlacement, WindowRect};
use tracing::warn;
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::{
    GetMonitorInfoW, MonitorFromRect, MONITORINFO, MONITOR_DEFAULTTONEAREST,
};
use windows::Win32::UI::WindowsAndMessaging::{
    MoveWindow, ShowWindow, SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
};

const ERROR_ACCESS_DENIED_HRESULT: i32 = 0x80070005u32 as i32;

fn rect_contains_point(r: &WindowRect, x: i32, y: i32) -> bool {
    x >= r.left && x < r.right && y >= r.top && y < r.bottom
}

/// Proportionally scale `(left, top, width, height)` from `src_work` into `dst_work`
/// when a previously attached monitor is disconnected (e.g., desk dual-monitor -> laptop).
pub fn scale_rect_between_work_areas(
    win: &WindowRect,
    src_work: &WindowRect,
    dst_work: &WindowRect,
) -> (i32, i32, i32, i32) {
    let sw = src_work.width().max(1) as f64;
    let sh = src_work.height().max(1) as f64;
    let dw = dst_work.width().max(160) as f64;
    let dh = dst_work.height().max(100) as f64;

    let rel_x = (win.left - src_work.left) as f64 / sw;
    let rel_y = (win.top - src_work.top) as f64 / sh;
    let rel_w = win.width().max(160) as f64 / sw;
    let rel_h = win.height().max(100) as f64 / sh;

    let new_w = (rel_w * dw).round().clamp(160.0, dw) as i32;
    let new_h = (rel_h * dh).round().clamp(100.0, dh) as i32;
    let new_x = (dst_work.left as f64 + rel_x * dw)
        .round()
        .clamp(dst_work.left as f64, (dst_work.right - new_w) as f64) as i32;
    let new_y = (dst_work.top as f64 + rel_y * dh)
        .round()
        .clamp(dst_work.top as f64, (dst_work.bottom - new_h) as f64) as i32;

    (new_x, new_y, new_w, new_h)
}

/// Compute target `(x, y, w, h)` considering disconnected monitors and nearest monitor work area.
fn resolve_target_rect(entry: &WindowEntry, saved_monitors: &[MonitorInfo]) -> (i32, i32, i32, i32) {
    let r = &entry.rect;
    let cx = r.left.saturating_add(r.width() / 2);
    let cy = r.top.saturating_add(r.height() / 2);

    if !saved_monitors.is_empty() {
        let live_monitors = crate::snapshot::monitors::enumerate_monitors();
        let center_on_live = live_monitors
            .iter()
            .any(|m| rect_contains_point(&m.work_rect, cx, cy));

        if !center_on_live {
            if let Some(src_mon) = saved_monitors
                .iter()
                .find(|m| rect_contains_point(&m.work_rect, cx, cy))
            {
                if let Some(dst_mon) = live_monitors
                    .iter()
                    .find(|m| m.is_primary)
                    .or_else(|| live_monitors.first())
                {
                    return scale_rect_between_work_areas(r, &src_mon.work_rect, &dst_mon.work_rect);
                }
            }
        }
    }

    clamp_to_nearest_monitor(r.left, r.top, r.width(), r.height())
}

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

/// Restore a window's position, size, and placement state (scaling across monitor topologies if needed).
pub fn restore_window_layout(
    hwnd: HWND,
    entry: &WindowEntry,
    saved_monitors: &[MonitorInfo],
) -> anyhow::Result<()> {
    let (x, y, w, h) = resolve_target_rect(entry, saved_monitors);

    unsafe {
        let move_res = match entry.placement {
            WindowPlacement::Maximized => {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scales_secondary_4k_monitor_window_onto_1080p_laptop() {
        let src = WindowRect {
            left: 2560,
            top: 0,
            right: 6400,
            bottom: 2100,
        };
        let dst = WindowRect {
            left: 0,
            top: 0,
            right: 1920,
            bottom: 1040,
        };
        let win = WindowRect {
            left: 2560,
            top: 0,
            right: 4480, // half width on 4K
            bottom: 1050, // half height on 4K
        };
        let (x, y, w, h) = scale_rect_between_work_areas(&win, &src, &dst);
        assert_eq!((x, y, w, h), (0, 0, 960, 520));
    }
}
