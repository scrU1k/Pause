// tray.rs — system tray icon, right-click context menu, and Windows balloon notifications

use crate::store::SessionMeta;
use std::ffi::OsStr;
use std::os::windows::ffi::OsStrExt;
use tracing::info;
use tray_icon::{
    menu::{Menu, MenuItem, PredefinedMenuItem, Submenu},
    TrayIcon, TrayIconBuilder,
};
use windows::core::PCWSTR;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    Shell_NotifyIconW, NIIF_INFO, NIF_ICON, NIF_INFO, NIF_TIP, NIM_ADD, NIM_DELETE,
    NOTIFYICONDATAW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, LoadIconW, IDI_APPLICATION, WS_OVERLAPPED,
};

#[derive(Debug, Clone)]
pub enum TrayCommand {
    OpenDashboard,
    SaveNow,
    RestoreSession(std::path::PathBuf),
    OpenSettings,
    Exit,
}

fn build_menu(sessions: &[SessionMeta]) -> anyhow::Result<(Menu, Vec<(String, TrayCommand)>)> {
    let menu = Menu::new();

    let title_item = MenuItem::new("⏸  Pause", false, None);
    menu.append(&title_item)?;
    menu.append(&PredefinedMenuItem::separator())?;

    let dashboard_item = MenuItem::new("🖥️  Open Dashboard", true, None);
    menu.append(&dashboard_item)?;
    menu.append(&PredefinedMenuItem::separator())?;

    let save_item = MenuItem::new("💾  Save State Now", true, None);
    menu.append(&save_item)?;

    let restore_sub = Submenu::new("📂  Restore Session", true);
    let mut commands: Vec<(String, TrayCommand)> = vec![];

    if sessions.is_empty() {
        let no_sessions = MenuItem::new("   (no saved sessions)", false, None);
        restore_sub.append(&no_sessions)?;
    } else {
        for meta in sessions.iter().take(20) {
            let item = MenuItem::new(&meta.label, true, None);
            restore_sub.append(&item)?;
            commands.push((
                item.id().as_ref().to_string(),
                TrayCommand::RestoreSession(meta.path.clone()),
            ));
        }
    }
    menu.append(&restore_sub)?;
    menu.append(&PredefinedMenuItem::separator())?;

    let settings_item = MenuItem::new("⚙  Settings", true, None);
    menu.append(&settings_item)?;

    menu.append(&PredefinedMenuItem::separator())?;

    let privacy_item = MenuItem::new("🔒  100% offline — no internet access", false, None);
    menu.append(&privacy_item)?;

    menu.append(&PredefinedMenuItem::separator())?;

    let exit_item = MenuItem::new("✕  Exit", true, None);
    menu.append(&exit_item)?;

    commands.push((
        dashboard_item.id().as_ref().to_string(),
        TrayCommand::OpenDashboard,
    ));
    commands.push((save_item.id().as_ref().to_string(), TrayCommand::SaveNow));
    commands.push((
        settings_item.id().as_ref().to_string(),
        TrayCommand::OpenSettings,
    ));
    commands.push((exit_item.id().as_ref().to_string(), TrayCommand::Exit));

    Ok((menu, commands))
}

pub fn build_tray(
    sessions: &[SessionMeta],
) -> anyhow::Result<(TrayIcon, Vec<(String, TrayCommand)>)> {
    let icon = load_icon()?;
    let (menu, commands) = build_menu(sessions)?;

    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Pause — session snapshot")
        .with_icon(icon)
        .build()?;

    Ok((tray, commands))
}

pub fn rebuild_menu(
    tray: &TrayIcon,
    sessions: &[SessionMeta],
) -> anyhow::Result<Vec<(String, TrayCommand)>> {
    let (menu, commands) = build_menu(sessions)?;
    tray.set_menu(Some(Box::new(menu)));
    Ok(commands)
}

pub fn resolve_command(event_id: &str, commands: &[(String, TrayCommand)]) -> Option<TrayCommand> {
    commands
        .iter()
        .find(|(id, _)| id == event_id)
        .map(|(_, cmd)| cmd.clone())
}

fn fill_wide_buf<const N: usize>(buf: &mut [u16; N], s: &str) {
    let encoded: Vec<u16> = OsStr::new(s).encode_wide().collect();
    let len = encoded.len().min(N.saturating_sub(1));
    buf[..len].copy_from_slice(&encoded[..len]);
    buf[len] = 0;
}

/// Show a real non-blocking Windows notification balloon via `Shell_NotifyIconW` (`NIF_INFO`).
pub fn notify(title: &str, body: &str) {
    info!("[Notification] {title}: {body}");
    let title = title.to_string();
    let body = body.to_string();

    std::thread::spawn(move || unsafe {
        let class_name: Vec<u16> = "STATIC\0".encode_utf16().collect();
        let Ok(hwnd) = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR::null(),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        ) else {
            return;
        };

        let mut nid = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: hwnd,
            uID: 0x5041_5553,
            uFlags: NIF_ICON | NIF_INFO | NIF_TIP,
            dwInfoFlags: NIIF_INFO,
            ..Default::default()
        };
        let app_icon = GetModuleHandleW(None).ok().and_then(|hmod| {
            // MAKEINTRESOURCEW(1): winres::set_icon embeds the primary app icon at integer ID 1.
            LoadIconW(Some(&hmod.into()), PCWSTR(std::ptr::without_provenance(1))).ok()
        });
        if let Some(icon) = app_icon {
            nid.hIcon = icon;
        } else if let Ok(icon) = LoadIconW(None, IDI_APPLICATION) {
            nid.hIcon = icon;
        }
        fill_wide_buf(&mut nid.szTip, "Pause");
        fill_wide_buf(&mut nid.szInfoTitle, &title);
        fill_wide_buf(&mut nid.szInfo, &body);

        if Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
            std::thread::sleep(std::time::Duration::from_secs(6));
            let _ = Shell_NotifyIconW(NIM_DELETE, &nid);
        }
        let _ = DestroyWindow(hwnd);
    });
}

fn load_icon() -> anyhow::Result<tray_icon::Icon> {
    const W: u32 = 64;
    const H: u32 = 64;
    const RGBA: &[u8] = include_bytes!("../assets/pause-64.rgba");
    Ok(tray_icon::Icon::from_rgba(RGBA.to_vec(), W, H)?)
}
