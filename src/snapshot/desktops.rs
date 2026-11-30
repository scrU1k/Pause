// snapshot/desktops.rs — virtual desktop enumeration via IVirtualDesktopManager COM

use crate::model::VirtualDesktop;
use tracing::warn;
use windows::core::GUID;
use windows::Win32::Foundation::{HWND, RPC_E_CHANGED_MODE, S_FALSE, S_OK};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoUninitialize, CLSCTX_ALL, COINIT_MULTITHREADED,
};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, IsWindowVisible};

/// RAII guard for COM initialization on the current thread.
struct ComGuard {
    should_uninit: bool,
}

impl ComGuard {
    fn init_mta() -> Self {
        unsafe {
            let hr = CoInitializeEx(None, COINIT_MULTITHREADED);
            let should_uninit = hr == S_OK || hr == S_FALSE;
            if hr.is_err() && hr != RPC_E_CHANGED_MODE {
                tracing::debug!("CoInitializeEx failed: {hr:?}");
            }
            Self { should_uninit }
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.should_uninit {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

/// Reusable COM session for querying window virtual desktop IDs without
/// re-initializing COM or recreating `IVirtualDesktopManager` per window.
/// NOTE: `mgr` MUST be declared before `_com` so the COM object is released
/// before `CoUninitialize()` runs on Drop.
pub struct DesktopSession {
    mgr: Option<IVirtualDesktopManager>,
    _com: ComGuard,
}

impl DesktopSession {
    pub fn new() -> Self {
        let _com = ComGuard::init_mta();
        let mgr = unsafe { CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL).ok() };
        Self { mgr, _com }
    }

    pub fn is_available(&self) -> bool {
        self.mgr.is_some()
    }

    pub fn get_window_desktop_id(&self, hwnd: HWND) -> anyhow::Result<String> {
        let Some(mgr) = &self.mgr else {
            anyhow::bail!("IVirtualDesktopManager unavailable");
        };
        unsafe {
            let guid = mgr.GetWindowDesktopId(hwnd)?;
            Ok(guid_to_string(&guid))
        }
    }
}

/// Move a window to a virtual desktop by GUID.
pub fn move_window_to_desktop(hwnd: HWND, desktop_guid: &str) -> anyhow::Result<()> {
    let guid = parse_guid(desktop_guid)?;
    let _com = ComGuard::init_mta();
    unsafe {
        let mgr: IVirtualDesktopManager =
            CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL)?;
        mgr.MoveWindowToDesktop(hwnd, &guid)?;
    }
    Ok(())
}

/// Enumerate all virtual desktops by collecting unique GUIDs from visible windows.
pub fn enumerate_virtual_desktops() -> anyhow::Result<Vec<VirtualDesktop>> {
    let hwnds = collect_top_level_hwnds();
    let session = DesktopSession::new();
    let mut seen: Vec<String> = Vec::new();

    if session.mgr.is_none() {
        warn!("IVirtualDesktopManager unavailable — using default desktop");
        return Ok(vec![VirtualDesktop {
            id: "00000000-0000-0000-0000-000000000000".to_string(),
            name: Some("Desktop 1".to_string()),
            index: 0,
        }]);
    }

    for hwnd in &hwnds {
        if let Ok(id) = session.get_window_desktop_id(*hwnd) {
            if !id.starts_with("00000000") && !seen.contains(&id) {
                seen.push(id);
            }
        }
    }

    if seen.is_empty() {
        return Ok(vec![VirtualDesktop {
            id: "00000000-0000-0000-0000-000000000000".to_string(),
            name: Some("Desktop 1".to_string()),
            index: 0,
        }]);
    }

    let desktops = seen
        .into_iter()
        .enumerate()
        .map(|(i, id)| VirtualDesktop {
            id,
            name: Some(format!("Desktop {}", i + 1)),
            index: i,
        })
        .collect();

    Ok(desktops)
}

// ─── helpers ─────────────────────────────────────────────────────────────────

pub fn guid_to_string(g: &GUID) -> String {
    format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{:02x}{:02x}{:02x}{:02x}{:02x}{:02x}",
        g.data1,
        g.data2,
        g.data3,
        g.data4[0],
        g.data4[1],
        g.data4[2],
        g.data4[3],
        g.data4[4],
        g.data4[5],
        g.data4[6],
        g.data4[7],
    )
}

pub fn parse_guid(s: &str) -> anyhow::Result<GUID> {
    let trimmed = s.trim();
    if !trimmed.is_ascii() {
        anyhow::bail!("invalid non-ASCII GUID string");
    }
    let hex: String = if trimmed.contains('-') {
        let parts: Vec<&str> = trimmed.split('-').collect();
        if parts.len() != 5
            || parts[0].len() != 8
            || parts[1].len() != 4
            || parts[2].len() != 4
            || parts[3].len() != 4
            || parts[4].len() != 12
        {
            anyhow::bail!("invalid hyphenated GUID string: {s}");
        }
        parts.concat()
    } else {
        trimmed.to_string()
    };

    if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        anyhow::bail!("invalid GUID hex string: {s}");
    }

    let bytes: Vec<u8> = (0..16)
        .map(|i| u8::from_str_radix(&hex[i * 2..i * 2 + 2], 16))
        .collect::<Result<_, _>>()?;
    Ok(GUID {
        data1: u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        data2: u16::from_be_bytes([bytes[4], bytes[5]]),
        data3: u16::from_be_bytes([bytes[6], bytes[7]]),
        data4: bytes[8..16].try_into().unwrap(),
    })
}

fn collect_top_level_hwnds() -> Vec<HWND> {
    use windows::core::w;
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, EnumDesktopWindows, OpenDesktopW, OpenInputDesktop, DESKTOP_ACCESS_FLAGS,
        DESKTOP_ENUMERATE, DESKTOP_READOBJECTS,
    };

    let mut hwnds: Vec<HWND> = Vec::new();
    unsafe {
        let ptr = &mut hwnds as *mut Vec<HWND>;
        let access = DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS.0 | DESKTOP_ENUMERATE.0);
        let hdesk = OpenInputDesktop(Default::default(), false, access)
            .or_else(|_| OpenDesktopW(w!("Default"), Default::default(), false, access.0));

        if let Ok(desk) = hdesk {
            let res = EnumDesktopWindows(
                desk,
                Some(collect_hwnd_callback),
                windows::Win32::Foundation::LPARAM(ptr as isize),
            );
            let _ = CloseDesktop(desk);
            if res.is_ok() || !hwnds.is_empty() {
                return hwnds;
            }
        }

        let _ = EnumWindows(
            Some(collect_hwnd_callback),
            windows::Win32::Foundation::LPARAM(ptr as isize),
        );
    }
    hwnds
}

unsafe extern "system" fn collect_hwnd_callback(
    hwnd: HWND,
    lparam: windows::Win32::Foundation::LPARAM,
) -> windows::Win32::Foundation::BOOL {
    if IsWindowVisible(hwnd).as_bool() {
        let hwnds = &mut *(lparam.0 as *mut Vec<HWND>);
        hwnds.push(hwnd);
    }
    true.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_guid_handles_valid_and_rejects_multibyte_utf8() {
        let g = parse_guid("01234567-89ab-cdef-0123-456789abcdef").unwrap();
        assert_eq!(guid_to_string(&g), "01234567-89ab-cdef-0123-456789abcdef");

        // 16 two-byte UTF-8 chars = 32 bytes; must return Err, never panic!
        let multibyte = "é".repeat(16);
        assert_eq!(multibyte.len(), 32);
        assert!(parse_guid(&multibyte).is_err());

        // Misplaced dashes must fail
        assert!(parse_guid("0123456789abcdef0123456789abcdef---").is_err());
    }
}
