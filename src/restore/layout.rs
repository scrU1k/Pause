// restore/layout.rs — restore window size, position, and show state

use crate::model::{WindowEntry, WindowPlacement};
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::{
    MoveWindow, ShowWindow,
    SW_MAXIMIZE, SW_MINIMIZE, SW_RESTORE,
};

/// Restore a window's position, size, and placement state.
pub fn restore_window_layout(hwnd: HWND, entry: &WindowEntry) -> anyhow::Result<()> {
    let r = &entry.rect;
    unsafe {
        match entry.placement {
            WindowPlacement::Maximized => {
                // First move to the right monitor region, then maximise.
                MoveWindow(hwnd, r.left, r.top, r.width(), r.height(), false)?;
                let _ = ShowWindow(hwnd, SW_MAXIMIZE);
            }
            WindowPlacement::Minimized => {
                MoveWindow(hwnd, r.left, r.top, r.width(), r.height(), false)?;
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
            WindowPlacement::Normal => {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                MoveWindow(hwnd, r.left, r.top, r.width(), r.height(), true)?;
            }
        }
    }
    Ok(())
}
