// snapshot/desktops.rs — virtual desktop enumeration via IVirtualDesktopManager COM

use crate::model::VirtualDesktop;
use tracing::warn;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_ALL, COINIT_MULTITHREADED};
use windows::Win32::UI::Shell::{IVirtualDesktopManager, VirtualDesktopManager};
use windows::core::GUID;

/// Get the virtual desktop GUID for a specific window.
pub fn get_window_desktop_id(hwnd: HWND) -> anyhow::Result<String> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mgr: IVirtualDesktopManager = match CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL) {
            Ok(m) => m,
            Err(e) => {
                tracing::debug!("CoCreateInstance VirtualDesktopManager failed: {e}");
                return Err(e.into());
            }
        };
        match mgr.GetWindowDesktopId(hwnd) {
            Ok(guid) => Ok(guid_to_string(&guid)),
            Err(e) => {
                tracing::debug!("GetWindowDesktopId failed for hwnd {hwnd:?}: {e}");
                Err(e.into())
            }
        }
    }
}

/// Move a window to a virtual desktop by GUID.
pub fn move_window_to_desktop(hwnd: HWND, desktop_guid: &str) -> anyhow::Result<()> {
    let guid = parse_guid(desktop_guid)?;
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mgr: IVirtualDesktopManager =
            CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL)?;
        mgr.MoveWindowToDesktop(hwnd, &guid)?;
    }
    Ok(())
}

/// Enumerate all virtual desktops by collecting unique GUIDs from visible windows.
pub fn enumerate_virtual_desktops() -> anyhow::Result<Vec<VirtualDesktop>> {
    let hwnds = collect_top_level_hwnds();
    tracing::info!("collect_top_level_hwnds found {} windows", hwnds.len());
    let mut seen: Vec<String> = Vec::new();

    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        let mgr: Result<IVirtualDesktopManager, _> =
            CoCreateInstance(&VirtualDesktopManager, None, CLSCTX_ALL);

        let mgr = match mgr {
            Ok(m) => m,
            Err(e) => {
                warn!("IVirtualDesktopManager unavailable: {e}");
                return Ok(vec![VirtualDesktop {
                    id: "00000000-0000-0000-0000-000000000000".to_string(),
                    name: Some("Desktop 1".to_string()),
                    index: 0,
                }]);
            }
        };

        for hwnd in &hwnds {
            match mgr.GetWindowDesktopId(*hwnd) {
                Ok(guid) => {
                    let id = guid_to_string(&guid);
                    if !id.starts_with("00000000") && !seen.contains(&id) {
                        tracing::info!("Discovered virtual desktop ID: {id}");
                        seen.push(id);
                    }
                }
                Err(e) => {
                    tracing::info!("enumerate_virtual_desktops: GetWindowDesktopId failed for hwnd {:?}: {}", hwnd, e);
                }
            }
        }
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

fn guid_to_string(g: &GUID) -> String {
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

fn parse_guid(s: &str) -> anyhow::Result<GUID> {
    let s = s.replace('-', "");
    if s.len() != 32 {
        anyhow::bail!("invalid GUID string: {s}");
    }
    let bytes: Vec<u8> = (0..16)
        .map(|i| u8::from_str_radix(&s[i * 2..i * 2 + 2], 16))
        .collect::<Result<_, _>>()?;
    Ok(GUID {
        data1: u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
        data2: u16::from_be_bytes([bytes[4], bytes[5]]),
        data3: u16::from_be_bytes([bytes[6], bytes[7]]),
        data4: bytes[8..16].try_into().unwrap(),
    })
}

fn collect_top_level_hwnds() -> Vec<HWND> {
    use windows::Win32::System::StationsAndDesktops::{
        CloseDesktop, EnumDesktopWindows, OpenDesktopW, OpenInputDesktop, SetThreadDesktop,
        DESKTOP_ACCESS_FLAGS, DESKTOP_ENUMERATE, DESKTOP_READOBJECTS,
    };
    use windows::Win32::UI::WindowsAndMessaging::EnumWindows;
    use windows::core::w;

    let mut hwnds: Vec<HWND> = Vec::new();
    unsafe {
        let ptr = &mut hwnds as *mut Vec<HWND>;

        let access = DESKTOP_ACCESS_FLAGS(DESKTOP_READOBJECTS.0 | DESKTOP_ENUMERATE.0);
        let hdesk = OpenInputDesktop(Default::default(), false, access)
            .or_else(|_| OpenDesktopW(w!("Default"), Default::default(), false, access.0));

        if let Ok(desk) = hdesk {
            let _ = SetThreadDesktop(desk);
            let _ = EnumDesktopWindows(desk, Some(collect_hwnd_callback), windows::Win32::Foundation::LPARAM(ptr as isize));
            let _ = CloseDesktop(desk);
            if !hwnds.is_empty() {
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
    use windows::Win32::UI::WindowsAndMessaging::IsWindowVisible;
    if IsWindowVisible(hwnd).as_bool() {
        let hwnds = &mut *(lparam.0 as *mut Vec<HWND>);
        hwnds.push(hwnd);
    }
    true.into()
}
