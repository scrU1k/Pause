// tray.rs — system tray icon and right-click context menu
//
// Uses the `tray-icon` crate for a native Windows context menu.
// No egui dependency for the menu itself — egui is only used if a
// settings panel window is opened.

use crate::store::SessionMeta;
use tray_icon::{
    menu::{Menu, MenuItem, PredefinedMenuItem, Submenu},
    TrayIcon, TrayIconBuilder,
};
use tracing::info;

/// Commands emitted from the tray menu to the main event loop.
#[derive(Debug, Clone)]
pub enum TrayCommand {
    OpenDashboard,
    SaveNow,
    RestoreSession(std::path::PathBuf),
    OpenSettings,
    Exit,
}

/// Build and return the tray icon. Keep the returned `TrayIcon` alive —
/// dropping it removes the icon from the taskbar.
pub fn build_tray(sessions: &[SessionMeta]) -> anyhow::Result<(TrayIcon, Vec<(String, TrayCommand)>)> {
    // Load icon from embedded bytes (16×16 PNG).
    // For now we use a placeholder coloured square; replace with a real icon asset.
    let icon = load_icon()?;

    // ── Build the context menu ────────────────────────────────────────────────
    let menu = Menu::new();

    // Header (non-clickable label)
    let title_item = MenuItem::new("⏸  Pause", false, None);
    menu.append(&title_item)?;
    menu.append(&PredefinedMenuItem::separator())?;

    // Open Dashboard
    let dashboard_item = MenuItem::new("🖥️  Open Dashboard", true, None);
    menu.append(&dashboard_item)?;
    menu.append(&PredefinedMenuItem::separator())?;

    // Save State Now
    let save_item = MenuItem::new("💾  Save State Now", true, None);
    menu.append(&save_item)?;

    // Restore Session submenu
    let restore_sub = Submenu::new("📂  Restore Session", true);
    let mut restore_commands: Vec<(String, TrayCommand)> = vec![];

    if sessions.is_empty() {
        let no_sessions = MenuItem::new("   (no saved sessions)", false, None);
        restore_sub.append(&no_sessions)?;
    } else {
        for meta in sessions.iter().take(20) {
            let item = MenuItem::new(&meta.label, true, None);
            restore_sub.append(&item)?;
            restore_commands.push((
                item.id().as_ref().to_string(),
                TrayCommand::RestoreSession(meta.path.clone()),
            ));
        }
    }
    menu.append(&restore_sub)?;
    menu.append(&PredefinedMenuItem::separator())?;

    // Settings
    let settings_item = MenuItem::new("⚙  Settings", true, None);
    menu.append(&settings_item)?;

    menu.append(&PredefinedMenuItem::separator())?;

    // Privacy footer (non-clickable)
    let privacy_item = MenuItem::new("🔒  100% offline — no internet access", false, None);
    menu.append(&privacy_item)?;

    menu.append(&PredefinedMenuItem::separator())?;

    // Exit
    let exit_item = MenuItem::new("✕  Exit", true, None);
    menu.append(&exit_item)?;

    // ── Build a command lookup table ──────────────────────────────────────────
    let mut commands: Vec<(String, TrayCommand)> = restore_commands;
    commands.push((dashboard_item.id().as_ref().to_string(), TrayCommand::OpenDashboard));
    commands.push((save_item.id().as_ref().to_string(), TrayCommand::SaveNow));
    commands.push((settings_item.id().as_ref().to_string(), TrayCommand::OpenSettings));
    commands.push((exit_item.id().as_ref().to_string(), TrayCommand::Exit));

    // ── Create tray icon ──────────────────────────────────────────────────────
    let tray = TrayIconBuilder::new()
        .with_menu(Box::new(menu))
        .with_tooltip("Pause — session snapshot")
        .with_icon(icon)
        .build()?;

    Ok((tray, commands))
}

/// Resolve a MenuEvent id to a TrayCommand.
pub fn resolve_command(event_id: &str, commands: &[(String, TrayCommand)]) -> Option<TrayCommand> {
    commands
        .iter()
        .find(|(id, _)| id == event_id)
        .map(|(_, cmd)| cmd.clone())
}

/// Show a Windows balloon notification from the tray icon.
/// Falls back to a no-op on failure.
pub fn notify(title: &str, body: &str) {
    // tray-icon doesn't expose balloon notifications directly;
    // we use the Windows API via a simple winapi call.
    #[cfg(target_os = "windows")]
    {
        // Best-effort: log to console for now. A proper implementation
        // would use Shell_NotifyIcon with NIF_INFO.
        info!("[Notification] {title}: {body}");
    }
}

// ─── Icon loading ─────────────────────────────────────────────────────────────

fn load_icon() -> anyhow::Result<tray_icon::Icon> {
    // Embedded 32×32 RGBA placeholder icon (all pixels = Pause brand teal).
    // Replace with a real icon by embedding a PNG via include_bytes!.
    const W: u32 = 32;
    const H: u32 = 32;
    // Teal: #0D9488
    let rgba: Vec<u8> = (0..W * H)
        .flat_map(|_| [0x0D_u8, 0x94, 0x88, 0xFF])
        .collect();
    Ok(tray_icon::Icon::from_rgba(rgba, W, H)?)
}
