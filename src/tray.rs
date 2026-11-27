// tray.rs — system tray icon and right-click context menu

use crate::store::SessionMeta;
use tracing::info;
use tray_icon::{
    menu::{Menu, MenuItem, PredefinedMenuItem, Submenu},
    TrayIcon, TrayIconBuilder,
};

/// Commands emitted from the tray menu to the main event loop.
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

/// Build and return the tray icon. Keep the returned `TrayIcon` alive.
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

/// Rebuild the tray context menu dynamically when snapshots change.
pub fn rebuild_menu(
    tray: &TrayIcon,
    sessions: &[SessionMeta],
) -> anyhow::Result<Vec<(String, TrayCommand)>> {
    let (menu, commands) = build_menu(sessions)?;
    tray.set_menu(Some(Box::new(menu)));
    Ok(commands)
}

/// Resolve a MenuEvent id to a TrayCommand.
pub fn resolve_command(event_id: &str, commands: &[(String, TrayCommand)]) -> Option<TrayCommand> {
    commands
        .iter()
        .find(|(id, _)| id == event_id)
        .map(|(_, cmd)| cmd.clone())
}

/// Log a tray status notification.
pub fn notify(title: &str, body: &str) {
    info!("[Notification] {title}: {body}");
}

fn load_icon() -> anyhow::Result<tray_icon::Icon> {
    const W: u32 = 32;
    const H: u32 = 32;
    let rgba: Vec<u8> = (0..W * H)
        .flat_map(|_| [0x0D_u8, 0x94, 0x88, 0xFF])
        .collect();
    Ok(tray_icon::Icon::from_rgba(rgba, W, H)?)
}
