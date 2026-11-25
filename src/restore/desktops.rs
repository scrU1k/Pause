// restore/desktops.rs — move a restored window to the correct virtual desktop

use crate::snapshot::desktops::move_window_to_desktop;
use windows::Win32::Foundation::HWND;

/// Move a window to its saved virtual desktop.
/// Non-fatal — if this fails, the window is still restored, just on the wrong desktop.
pub fn restore_desktop(hwnd: HWND, desktop_id: &str) -> anyhow::Result<()> {
    if desktop_id == "unknown" || desktop_id.starts_with("00000000-0000-0000-0000-000000000000") {
        return Ok(()); // nothing meaningful to restore
    }
    move_window_to_desktop(hwnd, desktop_id)
}
