// main.rs — Pause entry point
//
// PRIVACY: Pause never connects to the internet. All network calls go strictly
// to 127.0.0.1 (your own browser's DevTools port) only.

#![windows_subsystem = "windows"]

mod config;
mod crash;
mod failsafe;
mod gui;
mod icons;
mod model;
mod restore;
mod snapshot;
mod store;
mod tray;
mod triggers;

use config::{Config, ConflictPolicy};
use model::SnapshotTrigger;
use std::collections::hash_map::DefaultHasher;
use std::ffi::OsStr;
use std::hash::{Hash, Hasher};
use std::os::windows::ffi::OsStrExt;
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::net::windows::named_pipe::{ClientOptions, ServerOptions};
use tracing::{error, info, warn};
use tray::{build_tray, rebuild_menu, resolve_command, TrayCommand};
use tray_icon::menu::MenuEvent;
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE, LPARAM, WAIT_OBJECT_0, WPARAM,
};
use windows::Win32::Storage::FileSystem::{
    FindCloseChangeNotification, FindFirstChangeNotificationW, FindNextChangeNotification,
    FILE_NOTIFY_CHANGE_FILE_NAME, FILE_NOTIFY_CHANGE_LAST_WRITE,
};
use windows::Win32::System::Threading::{CreateMutexW, GetCurrentThreadId};
use windows::Win32::UI::WindowsAndMessaging::{
    DispatchMessageW, FindWindowW, MessageBoxW, MsgWaitForMultipleObjectsEx, PeekMessageW,
    PostThreadMessageW, SetForegroundWindow, ShowWindow, TranslateMessage, MB_ICONERROR, MB_OK,
    MSG, MWMO_INPUTAVAILABLE, PM_REMOVE, QS_ALLINPUT, SW_RESTORE, WM_APP,
};

const WM_APP_WAKE: u32 = WM_APP + 1;
const IPC_PIPE_NAME: &str = r"\\.\pipe\PauseSessionSnapshotIpc";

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

struct DirWatchGuard(HANDLE);

impl Drop for DirWatchGuard {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            unsafe {
                let _ = FindCloseChangeNotification(self.0);
            }
        }
    }
}

fn acquire_single_instance(name: PCWSTR) -> Option<SingleInstanceGuard> {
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

fn attach_parent_console_if_cli(args: &[String]) -> bool {
    if args.len() > 1 {
        let cmd = args[1].to_ascii_lowercase();
        if cmd != "gui" && cmd != "tray" {
            unsafe {
                let _ = windows::Win32::System::Console::AttachConsole(
                    windows::Win32::System::Console::ATTACH_PARENT_PROCESS,
                );
            }
            return true;
        }
    }
    false
}

fn show_error_dialog(message: &str) {
    let title: Vec<u16> = "Pause — Error\0".encode_utf16().collect();
    let body: Vec<u16> = OsStr::new(message)
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let _ = MessageBoxW(
            None,
            PCWSTR(body.as_ptr()),
            PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONERROR,
        );
    }
}

fn focus_existing_gui_window() {
    unsafe {
        if let Ok(hwnd) = FindWindowW(None, w!("Pause — Windows Session Snapshot")) {
            if !hwnd.is_invalid() {
                let _ = ShowWindow(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
        }
    }
}

fn parse_gui_initial_tab(args: &[String]) -> gui::Tab {
    for arg in args.iter().skip(1) {
        let lower = arg.to_ascii_lowercase();
        if lower == "--tab=settings" || lower == "settings" {
            return gui::Tab::Settings;
        }
        if lower == "--tab=live" || lower == "live" {
            return gui::Tab::LiveDesktops;
        }
        if lower == "--tab=privacy" || lower == "privacy" {
            return gui::Tab::Privacy;
        }
    }
    gui::Tab::Snapshots
}

fn parse_cli_conflict_policy(args: &[String]) -> ConflictPolicy {
    for arg in args.iter().skip(2) {
        if let Some(val) = arg.strip_prefix("--conflict=") {
            match val.to_ascii_lowercase().as_str() {
                "skip" => return ConflictPolicy::SkipRunning,
                "focus" => return ConflictPolicy::FocusExisting,
                "relaunch" | "duplicate" => return ConflictPolicy::LaunchDuplicate,
                _ => {}
            }
        }
    }
    ConflictPolicy::LaunchDuplicate
}

/// Notify a running tray daemon over local Named Pipe IPC (best-effort).
pub fn send_ipc_command(cmd: &str) {
    let cmd = cmd.to_string();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
        else {
            return;
        };
        rt.block_on(async move {
            if let Ok(mut client) = ClientOptions::new().open(IPC_PIPE_NAME) {
                let _ = client.write_all(format!("{cmd}\n").as_bytes()).await;
            }
        });
    });
}

fn main() -> ExitCode {
    crash::install_panic_hook();

    let args: Vec<String> = std::env::args().collect();
    let is_cli_mode = attach_parent_console_if_cli(&args);

    let _log_guard = setup_logging();
    info!("Pause starting up — version {}", env!("CARGO_PKG_VERSION"));

    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            error!("Fatal error: {e:#}");
            if is_cli_mode {
                eprintln!("Error: {e:#}");
            } else {
                show_error_dialog(&format!("{e:#}"));
            }
            ExitCode::FAILURE
        }
    }
}

fn run(args: &[String]) -> anyhow::Result<()> {
    let rt = tokio::runtime::Runtime::new()?;
    let handle = rt.handle().clone();

    if args.len() > 1 {
        let cmd = args[1].to_ascii_lowercase();
        match cmd.as_str() {
            "snapshot" | "save" => {
                let save_result: anyhow::Result<()> = rt.block_on(async {
                    println!("Pause: capturing snapshot...");
                    let cfg = Config::load();
                    let snap = snapshot::capture_all_with_config(SnapshotTrigger::Manual, &cfg).await;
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
                let target = args
                    .get(2)
                    .filter(|s| !s.starts_with("--"))
                    .map(|s| s.as_str())
                    .unwrap_or("latest");
                let conflict_policy = parse_cli_conflict_policy(args);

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
                    let conflicts = restore::detect_running_conflicts(&snap, None);
                    if !conflicts.is_empty() {
                        println!(
                            "Already-running apps detected ({}): {}",
                            conflicts.len(),
                            conflicts
                                .iter()
                                .map(|c| c.title.as_str())
                                .collect::<Vec<_>>()
                                .join(", ")
                        );
                        println!("Conflict policy: {:?}", conflict_policy);
                    }
                    let report = restore::restore_session_with_options(
                        &mut snap,
                        &session_path,
                        restore::RestoreOptions {
                            conflict_policy,
                            ..Default::default()
                        },
                    )
                    .await;
                    println!(
                        "Restore finished: {}/{} restored ({} skipped).",
                        report.succeeded, report.total, report.skipped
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
                println!("Pause v{} - Windows Session Snapshot\n", env!("CARGO_PKG_VERSION"));
                println!("Usage:");
                println!("  pause                    Launch the interactive GUI dashboard (default)");
                println!("  pause snapshot           Capture current window/app state and save snapshot");
                println!("  pause list               List all saved snapshots");
                println!("  pause restore [latest] [--conflict=skip|focus|relaunch]");
                println!("  pause restore <path>     Restore from a specific snapshot JSON");
                println!("  pause tray               Run as system tray background daemon only");
                println!("  pause --version          Print version information");
                println!("  pause help               Show this help message");
                return Ok(());
            }
            "version" | "--version" | "-V" => {
                println!("pause {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            "gui" => {}
            other => {
                anyhow::bail!("Unknown command: '{other}'. Run 'pause help' for usage.");
            }
        }
    }

    let Some(_gui_guard) = acquire_single_instance(w!("Local\\PauseSessionSnapshotGui")) else {
        focus_existing_gui_window();
        return Ok(());
    };

    let config_existed = Config::path().exists();
    let (loaded_cfg, cfg_warning) = Config::load_checked();
    if !config_existed && loaded_cfg.launch_at_startup {
        if let Err(e) = config::sync_launch_at_startup(true) {
            warn!("Initial startup registration skipped: {e}");
        }
    }
    let config = Arc::new(Mutex::new(loaded_cfg));

    let incomplete_restores = failsafe::check_incomplete_restore();
    let crash_logs = crash::recent_crash_logs();
    let initial_tab = parse_gui_initial_tab(args);

    let _gui_trigger_guard = acquire_single_instance(w!("Local\\PauseSessionSnapshotTrigger"));
    let (unclean_sentinel, trigger_handle, checkpoint_stop) = if _gui_trigger_guard.is_some() {
        let unclean = crash::check_and_arm_sentinel();
        let th = triggers::spawn_trigger_listener(
            Arc::clone(&config),
            handle.clone(),
            |trigger, cfg, rt_h| {
                triggers::run_capture_bounded(trigger, cfg, rt_h);
            },
            Some(Box::new(|cfg, rt_h| {
                rt_h.spawn(async move {
                    let snap =
                        snapshot::capture_all_with_config(SnapshotTrigger::Manual, &cfg).await;
                    if let Ok(path) = store::save_snapshot(&snap, &cfg) {
                        info!("Hotkey snapshot saved: {}", path.display());
                        tray::notify(
                            "Pause — Hotkey Snapshot",
                            &format!(
                                "Saved {} windows across {} desktops",
                                snap.windows.len(),
                                snap.virtual_desktops.len()
                            ),
                        );
                    }
                });
            })),
        );
        let stop_flag = spawn_auto_checkpoint_task(&handle, Arc::clone(&config), None, 0);
        (unclean, Some(th), Some(stop_flag))
    } else {
        info!("Another Pause instance already owns the trigger listener");
        (None, None, None)
    };

    info!("Launching Pause Modern GUI Dashboard...");
    let gui_res = gui::run_gui(
        handle,
        Arc::clone(&config),
        cfg_warning,
        incomplete_restores,
        unclean_sentinel,
        crash_logs,
        initial_tab,
        trigger_handle.clone(),
    );

    if let Some(flag) = checkpoint_stop {
        flag.store(true, Ordering::Relaxed);
    }
    if let Some(th) = trigger_handle {
        th.stop();
        crash::mark_clean_exit();
    }

    // If minimize_to_tray_on_close is enabled and no tray daemon is running, spawn it seamlessly.
    let spawn_tray = {
        let cfg = config.lock().unwrap_or_else(|e| e.into_inner());
        cfg.minimize_to_tray_on_close
    };
    if gui_res.is_ok() && spawn_tray {
        if let Some(probe) = acquire_single_instance(w!("Local\\PauseSessionSnapshotDaemon")) {
            drop(probe);
            if let Ok(exe) = std::env::current_exe() {
                let _ = std::process::Command::new(exe).arg("tray").spawn();
            }
        }
    }

    gui_res.map_err(|e| anyhow::anyhow!("{e}"))?;
    Ok(())
}

/// Compute a fast fingerprint of the current visible layout to avoid redundant auto-checkpoints.
fn layout_fingerprint(cfg: &Config) -> Option<u64> {
    let entries = snapshot::windows::enumerate_windows().ok()?;
    let mut hasher = DefaultHasher::new();
    for e in entries {
        if cfg.is_exe_excluded(&e.exe_path) {
            continue;
        }
        e.exe_path.hash(&mut hasher);
        e.desktop_id.hash(&mut hasher);
        e.title.hash(&mut hasher);
        e.rect.left.hash(&mut hasher);
        e.rect.top.hash(&mut hasher);
        e.rect.right.hash(&mut hasher);
        e.rect.bottom.hash(&mut hasher);
        (e.placement as u8).hash(&mut hasher);
    }
    Some(hasher.finish())
}

fn spawn_auto_checkpoint_task(
    rt_handle: &tokio::runtime::Handle,
    config: Arc<Mutex<Config>>,
    refresh_tx: Option<std::sync::mpsc::Sender<()>>,
    tray_thread_id: u32,
) -> Arc<std::sync::atomic::AtomicBool> {
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop_clone = Arc::clone(&stop);

    rt_handle.spawn(async move {
        let mut last_hash: Option<u64> = None;
        let mut last_run = std::time::Instant::now();

        loop {
            tokio::time::sleep(Duration::from_secs(30)).await;
            if stop_clone.load(Ordering::Relaxed) {
                break;
            }
            let cfg = config.lock().unwrap_or_else(|e| e.into_inner()).clone();
            if cfg.auto_checkpoint_mins == 0 {
                continue;
            }
            let interval = Duration::from_secs(cfg.auto_checkpoint_mins as u64 * 60);
            if last_run.elapsed() < interval {
                continue;
            }
            last_run = std::time::Instant::now();

            let fp = layout_fingerprint(&cfg);
            if fp.is_some() && fp == last_hash {
                continue;
            }
            last_hash = fp;

            let snap =
                snapshot::capture_all_with_config(SnapshotTrigger::AutoCheckpoint, &cfg).await;
            if !snap.windows.is_empty() {
                if let Ok(path) = store::save_snapshot(&snap, &cfg) {
                    info!("Dirty-checked auto-checkpoint saved: {}", path.display());
                    if let Some(ref tx) = refresh_tx {
                        let _ = tx.send(());
                        if tray_thread_id != 0 {
                            unsafe {
                                let _ = PostThreadMessageW(
                                    tray_thread_id,
                                    WM_APP_WAKE,
                                    WPARAM(0),
                                    LPARAM(0),
                                );
                            }
                        }
                    }
                }
            }
        }
    });

    stop
}

fn spawn_ipc_server(
    rt_handle: &tokio::runtime::Handle,
    cmd_tx: std::sync::mpsc::Sender<String>,
    tray_thread_id: u32,
) {
    rt_handle.spawn(async move {
        loop {
            let Ok(server) = ServerOptions::new()
                .first_pipe_instance(false)
                .create(IPC_PIPE_NAME)
            else {
                tokio::time::sleep(Duration::from_millis(500)).await;
                continue;
            };
            if server.connect().await.is_err() {
                continue;
            }
            let tx = cmd_tx.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(server);
                let mut line = String::new();
                if reader.read_line(&mut line).await.is_ok() {
                    let trimmed = line.trim().to_string();
                    if !trimmed.is_empty() {
                        let _ = tx.send(trimmed);
                        unsafe {
                            let _ =
                                PostThreadMessageW(tray_thread_id, WM_APP_WAKE, WPARAM(0), LPARAM(0));
                        }
                    }
                }
            });
        }
    });
}

fn config_mtime() -> Option<SystemTime> {
    std::fs::metadata(Config::path()).ok()?.modified().ok()
}

fn watch_data_dir() -> Option<DirWatchGuard> {
    let dir = config::data_dir();
    let _ = std::fs::create_dir_all(&dir);
    let wide: Vec<u16> = dir
        .as_os_str()
        .encode_wide()
        .chain(std::iter::once(0))
        .collect();
    unsafe {
        let handle = FindFirstChangeNotificationW(
            PCWSTR(wide.as_ptr()),
            true,
            FILE_NOTIFY_CHANGE_FILE_NAME | FILE_NOTIFY_CHANGE_LAST_WRITE,
        )
        .ok()?;
        Some(DirWatchGuard(handle))
    }
}

fn run_tray_loop(rt: &tokio::runtime::Runtime) -> anyhow::Result<()> {
    let Some(_instance_guard) = acquire_single_instance(w!("Local\\PauseSessionSnapshotDaemon"))
    else {
        anyhow::bail!("Pause tray daemon is already running");
    };

    let config = Arc::new(Mutex::new(Config::load()));
    let mut last_cfg_mtime = config_mtime();
    let tray_thread_id = unsafe { GetCurrentThreadId() };

    let (refresh_tx, refresh_rx) = std::sync::mpsc::channel::<()>();
    let (menu_tx, menu_rx) = std::sync::mpsc::channel::<MenuEvent>();
    let (ipc_tx, ipc_rx) = std::sync::mpsc::channel::<String>();

    MenuEvent::set_event_handler(Some(move |ev: MenuEvent| {
        let _ = menu_tx.send(ev);
        unsafe {
            let _ = PostThreadMessageW(tray_thread_id, WM_APP_WAKE, WPARAM(0), LPARAM(0));
        }
    }));

    let _trigger_guard = acquire_single_instance(w!("Local\\PauseSessionSnapshotTrigger"));
    let _unclean = crash::check_and_arm_sentinel();

    let refresh_tx_trig = refresh_tx.clone();
    let refresh_tx_hk = refresh_tx.clone();
    let active_tasks = Arc::new(AtomicUsize::new(0));
    let hk_tasks = Arc::clone(&active_tasks);

    let trigger_handle = triggers::spawn_trigger_listener(
        Arc::clone(&config),
        rt.handle().clone(),
        move |trigger, cfg, rt_h| {
            triggers::run_capture_bounded(trigger, cfg, rt_h);
            let _ = refresh_tx_trig.send(());
            unsafe {
                let _ = PostThreadMessageW(tray_thread_id, WM_APP_WAKE, WPARAM(0), LPARAM(0));
            }
        },
        Some(Box::new(move |cfg, rt_h| {
            let tx = refresh_tx_hk.clone();
            let tasks = Arc::clone(&hk_tasks);
            tasks.fetch_add(1, Ordering::Relaxed);
            rt_h.spawn(async move {
                let snap = snapshot::capture_all_with_config(SnapshotTrigger::Manual, &cfg).await;
                match store::save_snapshot(&snap, &cfg) {
                    Ok(path) => {
                        info!("Hotkey snapshot saved: {}", path.display());
                        let _ = tx.send(());
                        unsafe {
                            let _ = PostThreadMessageW(
                                tray_thread_id,
                                WM_APP_WAKE,
                                WPARAM(0),
                                LPARAM(0),
                            );
                        }
                        tray::notify(
                            "Pause — Hotkey Snapshot",
                            &format!(
                                "Saved {} windows across {} desktops",
                                snap.windows.len(),
                                snap.virtual_desktops.len()
                            ),
                        );
                    }
                    Err(e) => {
                        error!("Hotkey save failed: {e}");
                        tray::notify("Pause — save failed", &e.to_string());
                    }
                }
                tasks.fetch_sub(1, Ordering::Relaxed);
            });
        })),
    );

    let checkpoint_stop = spawn_auto_checkpoint_task(
        rt.handle(),
        Arc::clone(&config),
        Some(refresh_tx.clone()),
        tray_thread_id,
    );
    spawn_ipc_server(rt.handle(), ipc_tx, tray_thread_id);

    let sessions = store::list_sessions();
    let mut last_session_names: Vec<String> = sessions.iter().map(|s| s.label.clone()).collect();
    let (tray_icon, mut commands) = build_tray(&sessions)?;
    info!("Tray icon created — Pause running in tray");

    let dir_watch = watch_data_dir();
    let mut exiting = false;

    while !exiting {
        unsafe {
            let mut wait_handles = [HANDLE::default()];
            let wait_opt = if let Some(ref w) = dir_watch {
                wait_handles[0] = w.0;
                Some(&wait_handles[..])
            } else {
                None
            };
            let wait_ms = if wait_opt.is_none() { 250 } else { u32::MAX };
            let res = MsgWaitForMultipleObjectsEx(
                wait_opt,
                wait_ms,
                QS_ALLINPUT,
                MWMO_INPUTAVAILABLE,
            );

            if wait_opt.is_some() && res == WAIT_OBJECT_0 {
                let _ = FindNextChangeNotification(wait_handles[0]);
                let current_mtime = config_mtime();
                if current_mtime != last_cfg_mtime {
                    last_cfg_mtime = current_mtime;
                    let (new_cfg, warn_msg) = Config::load_checked();
                    if let Some(w) = warn_msg {
                        warn!("Tray config reload warning: {w}");
                    } else {
                        *config.lock().unwrap_or_else(|e| e.into_inner()) = new_cfg;
                        trigger_handle.reload_hotkey();
                        info!("Reloaded config.toml & hotkey into running tray daemon");
                    }
                }
                let _ = refresh_tx.send(());
            }

            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }

        while let Ok(ipc_cmd) = ipc_rx.try_recv() {
            match ipc_cmd.as_str() {
                "RELOAD_CONFIG" => {
                    let (new_cfg, warn_msg) = Config::load_checked();
                    if warn_msg.is_none() {
                        *config.lock().unwrap_or_else(|e| e.into_inner()) = new_cfg;
                        trigger_handle.reload_hotkey();
                        info!("IPC reloaded config & hotkey");
                    }
                }
                "OPEN_GUI" => {
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = std::process::Command::new(exe).arg("gui").spawn();
                    }
                }
                "OPEN_SETTINGS" => {
                    if let Ok(exe) = std::env::current_exe() {
                        let _ = std::process::Command::new(exe)
                            .args(["gui", "--tab=settings"])
                            .spawn();
                    }
                }
                "REFRESH_MENU" => {
                    let _ = refresh_tx.send(());
                }
                _ => {}
            }
        }

        while refresh_rx.try_recv().is_ok() {
            let updated = store::list_sessions();
            let updated_names: Vec<String> = updated.iter().map(|s| s.label.clone()).collect();
            if updated_names != last_session_names {
                last_session_names = updated_names;
                match rebuild_menu(&tray_icon, &updated) {
                    Ok(new_cmds) => commands = new_cmds,
                    Err(e) => warn!("Failed to rebuild tray menu: {e}"),
                }
            }
        }

        while let Ok(event) = menu_rx.try_recv() {
            let id = event.id.as_ref();
            if let Some(cmd) = resolve_command(id, &commands) {
                match cmd {
                    TrayCommand::OpenDashboard => {
                        if let Ok(exe) = std::env::current_exe() {
                            if let Err(e) = std::process::Command::new(exe).arg("gui").spawn() {
                                warn!("Failed to launch GUI: {e}");
                            }
                        }
                    }
                    TrayCommand::OpenSettings => {
                        if let Ok(exe) = std::env::current_exe() {
                            if let Err(e) = std::process::Command::new(exe)
                                .args(["gui", "--tab=settings"])
                                .spawn()
                            {
                                warn!("Failed to launch Settings GUI: {e}");
                            }
                        }
                    }
                    TrayCommand::SaveNow => {
                        let cfg = config.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        let tx = refresh_tx.clone();
                        let tasks = Arc::clone(&active_tasks);
                        tasks.fetch_add(1, Ordering::Relaxed);
                        rt.spawn(async move {
                            info!("Manual snapshot requested");
                            let snap = snapshot::capture_all_with_config(
                                SnapshotTrigger::Manual,
                                &cfg,
                            )
                            .await;
                            match store::save_snapshot(&snap, &cfg) {
                                Ok(path) => {
                                    info!("Snapshot saved: {}", path.display());
                                    let _ = tx.send(());
                                    unsafe {
                                        let _ = PostThreadMessageW(
                                            tray_thread_id,
                                            WM_APP_WAKE,
                                            WPARAM(0),
                                            LPARAM(0),
                                        );
                                    }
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
                            tasks.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    TrayCommand::RestoreSession(path) => {
                        let tasks = Arc::clone(&active_tasks);
                        tasks.fetch_add(1, Ordering::Relaxed);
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
                            tasks.fetch_sub(1, Ordering::Relaxed);
                        });
                    }
                    TrayCommand::Exit => {
                        info!("Exit requested — shutting down Pause");
                        exiting = true;
                        break;
                    }
                }
            }
        }
    }

    checkpoint_stop.store(true, Ordering::Relaxed);

    let drain_deadline = std::time::Instant::now() + Duration::from_secs(5);
    while active_tasks.load(Ordering::Relaxed) > 0 && std::time::Instant::now() < drain_deadline {
        std::thread::sleep(Duration::from_millis(50));
    }

    MenuEvent::set_event_handler(None::<fn(MenuEvent)>);
    trigger_handle.stop();
    crash::mark_clean_exit();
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
