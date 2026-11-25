// main.rs — Pause entry point
//
// Pause is a Windows session snapshot app. It captures running apps, window
// positions, virtual desktop layout, and browser tabs — then restores them
// after a restart.
//
// PRIVACY: Pause never connects to the internet. All network calls go to
// 127.0.0.1 (your own browser's DevTools port) only.

mod config;
mod failsafe;
mod gui;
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
use tracing::info;
use tray::{build_tray, resolve_command, TrayCommand};
use tray_icon::menu::MenuEvent;

fn main() -> anyhow::Result<()> {
    // ── Logging ───────────────────────────────────────────────────────────────
    let _log_guard = setup_logging();
    info!("Pause starting up — version {}", env!("CARGO_PKG_VERSION"));

    // ── Tokio Runtime for background / async tasks ────────────────────────────
    let rt = tokio::runtime::Runtime::new()?;
    let handle = rt.handle().clone();

    // ── CLI argument handling ──────────────────────────────────────────────────
    let args: Vec<String> = std::env::args().collect();
    if args.len() > 1 {
        let cmd = args[1].to_ascii_lowercase();
        match cmd.as_str() {
            "snapshot" | "save" => {
                rt.block_on(async {
                    println!("Pause: capturing snapshot...");
                    let cfg = Config::load();
                    let snap = snapshot::capture_all(SnapshotTrigger::Manual).await;
                    match store::save_snapshot(&snap, &cfg) {
                        Ok(path) => {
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
                        }
                        Err(e) => eprintln!("Failed to save snapshot: {e}"),
                    }
                });
                return Ok(());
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
                eprintln!("Unknown command: '{other}'. Run 'pause help' for usage.");
                return Ok(());
            }
        }
    }

    // ── First-launch privacy notice (non-blocking) ───────────────────────────
    let config = Arc::new(Mutex::new(Config::load()));
    {
        let mut cfg = config.lock().unwrap();
        if !cfg.privacy_notice_shown {
            cfg.privacy_notice_shown = true;
            let _ = cfg.save();
        }
    }

    // ── Failsafe check ────────────────────────────────────────────────────────
    if let Some(path) = failsafe::check_incomplete_restore() {
        let session_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("unknown session");
        info!("Incomplete restore detected: {session_name}");
    }

    // ── Shutdown / sleep trigger listener in background ─────────────────────
    {
        let cfg = config.lock().unwrap().clone();
        let config_clone = Arc::clone(&config);
        triggers::spawn_trigger_listener(cfg, move |trigger| {
            let cfg = config_clone.lock().unwrap().clone();
            tokio::spawn(async move {
                info!("Auto-capture triggered: {:?}", trigger);
                let snap = snapshot::capture_all(trigger).await;
                match store::save_snapshot(&snap, &cfg) {
                    Ok(path) => info!("Auto-snapshot saved: {}", path.display()),
                    Err(e) => tracing::error!("Failed to save auto-snapshot: {e}"),
                }
            });
        });
    }

    // ── Launch GUI Dashboard (Default) ────────────────────────────────────────
    info!("Launching Pause Modern GUI Dashboard...");
    gui::run_gui(handle).map_err(|e| anyhow::anyhow!("{e}"))?;

    Ok(())
}

fn run_tray_loop(rt: &tokio::runtime::Runtime) -> anyhow::Result<()> {
    let config = Arc::new(Mutex::new(Config::load()));
    let cfg = config.lock().unwrap().clone();
    let config_clone = Arc::clone(&config);
    triggers::spawn_trigger_listener(cfg, move |trigger| {
        let cfg = config_clone.lock().unwrap().clone();
        tokio::spawn(async move {
            info!("Auto-capture triggered: {:?}", trigger);
            let snap = snapshot::capture_all(trigger).await;
            match store::save_snapshot(&snap, &cfg) {
                Ok(path) => info!("Auto-snapshot saved: {}", path.display()),
                Err(e) => tracing::error!("Failed to save auto-snapshot: {e}"),
            }
        });
    });

    let sessions = store::list_sessions();
    let (_tray_icon, commands) = build_tray(&sessions)?;
    info!("Tray icon created — Pause running in tray");

    let menu_channel = MenuEvent::receiver();
    loop {
        if let Ok(event) = menu_channel.try_recv() {
            let id = event.id.as_ref();
            if let Some(cmd) = resolve_command(id, &commands) {
                match cmd {
                    TrayCommand::OpenDashboard => {
                        let exe = std::env::current_exe()?;
                        let _ = std::process::Command::new(exe).arg("gui").spawn();
                    }
                    TrayCommand::SaveNow => {
                        let cfg = config.lock().unwrap().clone();
                        rt.spawn(async move {
                            info!("Manual snapshot requested");
                            let snap = snapshot::capture_all(SnapshotTrigger::Manual).await;
                            match store::save_snapshot(&snap, &cfg) {
                                Ok(path) => {
                                    info!("Snapshot saved: {}", path.display());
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
                                    tracing::error!("Save failed: {e}");
                                    tray::notify("Pause — save failed", &e.to_string());
                                }
                            }
                        });
                    }
                    TrayCommand::RestoreSession(path) => {
                        rt.spawn(async move {
                            info!("Restore requested: {}", path.display());
                            if let Ok((mut snap, session_path)) = store::load_session(&path) {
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
                        });
                    }
                    TrayCommand::OpenSettings => {
                        let exe = std::env::current_exe()?;
                        let _ = std::process::Command::new(exe).arg("gui").spawn();
                    }
                    TrayCommand::Exit => {
                        info!("Exit requested — shutting down Pause");
                        std::process::exit(0);
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

// ─── Logging setup ────────────────────────────────────────────────────────────

fn setup_logging() -> tracing_appender::non_blocking::WorkerGuard {
    use tracing_appender::rolling::{RollingFileAppender, Rotation};
    use tracing_subscriber::{fmt, prelude::*, EnvFilter};

    let log_dir = config::data_dir().join("logs");
    std::fs::create_dir_all(&log_dir).ok();

    let file_appender = RollingFileAppender::new(Rotation::DAILY, &log_dir, "pause.log");
    let (non_blocking, guard) = tracing_appender::non_blocking(file_appender);

    tracing_subscriber::registry()
        .with(EnvFilter::new("pause=debug,info"))
        .with(fmt::layer().with_writer(non_blocking))
        .init();

    guard
}
