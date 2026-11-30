// main.rs — Pause entry point
//
// PRIVACY: Pause never connects to the internet. All network calls go strictly
// to 127.0.0.1 (your own browser's DevTools port) only.

#![windows_subsystem = "windows"]

mod config;
mod failsafe;
mod gui;
mod icons;
mod model;
mod restore;
mod snapshot;
mod store;
mod tray;
mod triggers;

use config::Config;
use model::SnapshotTrigger;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{error, info, warn};
use tray::{build_tray, rebuild_menu, resolve_command, TrayCommand};
use tray_icon::menu::MenuEvent;
use windows::core::w;
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, PeekMessageW, TranslateMessage, MSG, PM_REMOVE,
};

struct SingleInstanceGuard(HANDLE);

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = CloseHandle(self.0);
            }
        }
    }
}

fn acquire_single_instance(name: windows::core::PCWSTR) -> Option<SingleInstanceGuard> {
    unsafe {
        let Ok(handle) = CreateMutexW(None, false, name) else {
            return None;
        };
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(handle);
            return None;
        }
        Some(SingleInstanceGuard(handle))
    }
}

fn attach_parent_console_if_cli(args: &[String]) {
    if args.len() > 1 {
        let cmd = args[1].to_ascii_lowercase();
        if cmd != "gui" && cmd != "tray" {
            unsafe {
                let _ = windows::Win32::System::Console::AttachConsole(
                    windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
                );
            }
        }
    }
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    attach_parent_console_if_cli(&args);

    let _log_guard = setup_logging();
    info!("Pause starting up — version {}", env!("CARGO_PKG_VERSION"));

    let rt = tokio::runtime::Runtime::new()?;
    let handle = rt.handle().clone();

    if args.len() > 1 {
        let cmd = args[1].to_ascii_lowercase();
        match cmd.as_str() {
            "snapshot" | "save" => {
                let save_result: anyhow::Result<()> = rt.block_on(async {
                    println!("Pause: capturing snapshot...");
                    let cfg = Config::load();
                    let snap =
                        snapshot::capture_all_with_config(SnapshotTrigger::Manual, &cfg.browsers)
                            .await;
                    let path = store::save_snapshot(&snap, &cfg)?;
                    println!("Snapshot successfully saved!");
                    println!("  File: {}", path.display());
                    println!("  Windows captured: {}", snap.windows.len());
                    println!("  Virtual desktops: {}", snap.virtual_desktops.len());
                    for w in &snap.windows {
                        let tabs_str = w
                            .browser_tabs
                            .as_ref()
                            .map(|t| format!(" ({} tabs)", t.len()))
                            .unwrap_or_default();
                        println!("    - [{}] {}{}", w.desktop_id, w.title, tabs_str);
                    }
                    Ok(())
                });
                return save_result;
            }
            "list" | "ls" => {
                let sessions = store::list_sessions();
                if sessions.is_empty() {
                    println!(
                        "No saved sessions found in {}",
                        config::sessions_dir().display()
                    );
                } else {
                    println!("Saved Pause sessions ({}):", sessions.len());
                    for (i, meta) in sessions.iter().enumerate() {
                        println!("  [{}] {}", i + 1, meta.label);
                        println!("      Path: {}", meta.path.display());
                    }
                }
                return Ok(());
            }
            "restore" => {
                let target = args.get(2).map(|s| s.as_str()).unwrap_or("latest");
                let (mut snap, session_path) = if target == "latest" {
                    store::load_latest()?
                } else {
                    let p = std::path::PathBuf::from(target);
                    if p.exists() {
                        store::load_session(&p)?
                    } else {
                        let in_dir = config::sessions_dir().join(target);
                        if in_dir.exists() {
                            store::load_session(&in_dir)?
                        } else {
                            anyhow::bail!("Session not found: {target}");
                        }
                    }
                };

                rt.block_on(async {
                    println!(
                        "Pause: restoring session from {} ({} windows)...",
                        snap.captured_at,
                        snap.windows.len()
                    );
                    let report = restore::restore_session(&mut snap, &session_path).await;
                    println!(
                        "Restore finished: {}/{} succeeded.",
                        report.succeeded, report.total
                    );
                    if !report.failed.is_empty() {
                        println!(
                            "The following windows could not be verified: {}",
                            report.failed.join(", ")
                        );
                    }
                });
                return Ok(());
            }
            "tray" => {
                run_tray_loop(&rt)?;
                return Ok(());
            }
            "help" | "--help" | "-h" => {
                println!("Pause - Windows Session Snapshot\n");
                println!("Usage:");
                println!("  pause                    Launch the interactive GUI dashboard (default)");
                println!("  pause snapshot           Capture current window/app state and save snapshot");
                println!("  pause list               List all saved snapshots");
                println!("  pause restore [latest]   Restore the most recent snapshot");
                println!("  pause restore <path>     Restore from a specific snapshot JSON");
                println!("  pause tray               Run as system tray background daemon only");
                println!("  pause help               Show this help message");
                return Ok(());
            }
            "gui" => {
                // proceed below to launch GUI
            }
            other => {
                anyhow::bail!("Unknown command: '{other}'. Run 'pause help' for usage.");
            }
        }
    }

    let (loaded_cfg, cfg_warning) = Config::load_checked();
    let config = Arc::new(Mutex::new(loaded_cfg));

    // Check incomplete restores across all sessions and pass to GUI for recovery UI.
    let incomplete_restores = failsafe::check_incomplete_restore();

    // Only spawn the shutdown/sleep trigger listener if the tray daemon isn't already holding it.
    let _gui_trigger_guard = acquire_single_instance(w!("Local\\PauseSessionSnapshotTrigger"));
    let trigger_handle = if _gui_trigger_guard.is_some() {
        Some(triggers::spawn_trigger_listener(
            Arc::clone(&config),
            handle.clone(),
            |trigger, cfg, rt_h| {
                triggers::run_capture_bounded(trigger, cfg, rt_h);
            },
        ))
    } else {
        info!("Another Pause instance already owns the trigger listener");
        None
    };

    info!("Launching Pause Modern GUI Dashboard...");
    let gui_res = gui::run_gui(handle, config, cfg_warning, incomplete_restores);

    if let Some(th) = trigger_handle {
        th.stop();
    }

    gui_res.map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

fn run_tray_loop(rt: &tokio::runtime::Runtime) -> anyhow::Result<()> {
    let Some(_instance_guard) = acquire_single_instance(w!("Local\\PauseSessionSnapshotDaemon"))
    else {
        anyhow::bail!("Pause tray daemon is already running");
    };

    let config = Arc::new(Mutex::new(Config::load()));
    let (refresh_tx, refresh_rx) = std::sync::mpsc::channel::<()>();

    let _trigger_guard = acquire_single_instance(w!("Local\\PauseSessionSnapshotTrigger"));
    let refresh_tx_trig = refresh_tx.clone();
    let trigger_handle = triggers::spawn_trigger_listener(
        Arc::clone(&config),
        rt.handle().clone(),
        move |trigger, cfg, rt_h| {
            triggers::run_capture_bounded(trigger, cfg, rt_h);
            let _ = refresh_tx_trig.send(());
        },
    );

    let sessions = store::list_sessions();
    let (tray_icon, mut commands) = build_tray(&sessions)?;
    info!("Tray icon created — Pause running in tray");

    let menu_channel = MenuEvent::receiver();
    loop {
        // Pump Win32 messages on the tray thread so tray-icon mouse/menu events fire!
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        while refresh_rx.try_recv().is_ok() {
            let updated = store::list_sessions();
            match rebuild_menu(&tray_icon, &updated) {
                Ok(new_cmds) => commands = new_cmds,
                Err(e) => warn!("Failed to rebuild tray menu: {e}"),
            }
        }

        if let Ok(event) = menu_channel.try_recv() {
            let id = event.id.as_ref();
            if let Some(cmd) = resolve_command(id, &commands) {
                match cmd {
                    TrayCommand::OpenDashboard | TrayCommand::OpenSettings => {
                        if let Ok(exe) = std::env::current_exe() {
                            if let Err(e) = std::process::Command::new(exe).arg("gui").spawn() {
                                warn!("Failed to launch GUI: {e}");
                            }
                        }
                    }
                    TrayCommand::SaveNow => {
                        let cfg = config.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        let tx = refresh_tx.clone();
                        rt.spawn(async move {
                            info!("Manual snapshot requested");
                            let snap = snapshot::capture_all_with_config(
                                SnapshotTrigger::Manual,
                                &cfg.browsers,
                            )
                            .await;
                            match store::save_snapshot(&snap, &cfg) {
                                Ok(path) => {
                                    info!("Snapshot saved: {}", path.display());
                                    let _ = tx.send(());
                                    tray::notify(
                                        "Pause",
                                        &format!(
                                            "Saved {} windows across {} desktops",
                                            snap.windows.len(),
                                            snap.virtual_desktops.len()
                                        ),
                                    );
                                }
                                Err(e) => {
                                    error!("Save failed: {e}");
                                    tray::notify("Pause — save failed", &e.to_string());
                                }
                            }
                        });
                    }
                    TrayCommand::RestoreSession(path) => {
                        rt.spawn(async move {
                            info!("Restore requested: {}", path.display());
                            match store::load_session(&path) {
                                Ok((mut snap, session_path)) => {
                                    let report =
                                        restore::restore_session(&mut snap, &session_path).await;
                                    if report.failed.is_empty() {
                                        tray::notify(
                                            "Pause — restored",
                                            &format!("All {} items restored", report.total),
                                        );
                                    } else {
                                        tray::notify(
                                            "Pause — partial restore",
                                            &format!(
                                                "{}/{} restored. Failed: {}",
                                                report.succeeded,
                                                report.total,
                                                report.failed.join(", ")
                                            ),
                                        );
                                    }
                                }
                                Err(e) => {
                                    error!("Failed to load session {}: {e}", path.display());
                                    tray::notify("Pause — restore failed", &e.to_string());
                                }
                            }
                        });
                    }
                    TrayCommand::Exit => {
                        info!("Exit requested — shutting down Pause");
                        break;
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(25));
    }

    trigger_handle.stop();
    drop(tray_icon);
    Ok(())
}

// ─── Logging setup + retention ────────────────────────────────────────────────

fn setup_logging() -> tracing_appender::non_blocking::WorkerGuard {
    use tracing_appender::rolling::{RollingFileAppender, Rotation};
    use tracing_subscriber::{fmt, prelude::*, EnvFilter};

    let log_dir = config::data_dir().join("logs");
    std::fs::create_dir_all(&log_dir).ok();
    prune_old_logs(&log_dir, 7);

    let file_appender = RollingFileAppender::new(Rotation::DAILY, &log_dir, "pause.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    tracing_subscriber::registry()
        .with(EnvFilter::new("pause=info,warn"))
        .with(fmt::layer().with_writer(non_blocking))
        .init();

    guard
}

fn prune_old_logs(log_dir: &std::path::Path, keep_files: usize) {
    let Ok(entries) = std::fs::read_dir(log_dir) else {
        return;
    };
    let mut logs: Vec<std::path::PathBuf> = entries
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .filter(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .map(|n| n.starts_with("pause.log"))
                .unwrap_or(false)
        })
        .collect();
    logs.sort();
    while logs.len() > keep_files {
        let oldest = logs.remove(0);
        let _ = std::fs::remove_file(oldest);
    }
}
