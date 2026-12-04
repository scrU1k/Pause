// triggers.rs — listen for Windows shutdown, sleep/hibernate, and global capture hotkey
//
// Registers a hidden top-level WS_OVERLAPPED window (not HWND_MESSAGE) so Windows
// delivers WM_QUERYENDSESSION, WM_ENDSESSION, WM_POWERBROADCAST, and WM_HOTKEY.

use crate::config::Config;
use crate::model::SnapshotTrigger;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{error, info, warn};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{
    GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    RegisterHotKey, UnregisterHotKey, HOT_KEY_MODIFIERS, MOD_ALT, MOD_CONTROL, MOD_NOREPEAT,
    MOD_SHIFT, MOD_WIN,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassW, TranslateMessage, MSG, WM_APP, WM_CLOSE, WM_DESTROY,
    WM_ENDSESSION, WM_HOTKEY, WM_POWERBROADCAST, WM_QUERYENDSESSION, WNDCLASSW, WS_OVERLAPPED,
};

const PBT_APMSUSPEND: usize = 4;
const HOTKEY_ID: i32 = 1;
const WM_APP_RELOAD_HOTKEY: u32 = WM_APP + 10;

const SHUTDOWN_OVERALL_TIMEOUT: Duration = Duration::from_millis(3800);
const SHUTDOWN_CDP_BUDGET: Duration = Duration::from_millis(1500);
const SLEEP_OVERALL_TIMEOUT: Duration = Duration::from_millis(1800);
const SLEEP_CDP_BUDGET: Duration = Duration::from_millis(700);

type TriggerCallback = Box<dyn Fn(SnapshotTrigger, Config, tokio::runtime::Handle) + Send + Sync>;

struct TriggerState {
    config: Arc<Mutex<Config>>,
    rt_handle: tokio::runtime::Handle,
    on_trigger: TriggerCallback,
    on_hotkey: Option<Box<dyn Fn(Config, tokio::runtime::Handle) + Send + Sync>>,
}

/// Handle to signal or update the trigger listener thread cleanly.
#[derive(Clone)]
pub struct TriggerHandle {
    hwnd_raw: isize,
}

impl TriggerHandle {
    pub fn reload_hotkey(&self) {
        if self.hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(self.hwnd_raw as *mut std::ffi::c_void),
                    WM_APP_RELOAD_HOTKEY,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }

    pub fn stop(&self) {
        if self.hwnd_raw != 0 {
            unsafe {
                let _ = PostMessageW(
                    HWND(self.hwnd_raw as *mut std::ffi::c_void),
                    WM_CLOSE,
                    WPARAM(0),
                    LPARAM(0),
                );
            }
        }
    }
}

/// Parse a human hotkey string like `"Ctrl+Alt+Shift+P"` into Win32 modifiers + VK code.
pub fn parse_hotkey(spec: &str) -> Option<(HOT_KEY_MODIFIERS, u32)> {
    let mut mods = MOD_NOREPEAT;
    let mut vk: Option<u32> = None;

    for part in spec.split('+').map(|p| p.trim()).filter(|p| !p.is_empty()) {
        match part.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods |= MOD_CONTROL,
            "alt" => mods |= MOD_ALT,
            "shift" => mods |= MOD_SHIFT,
            "win" | "super" => mods |= MOD_WIN,
            key => {
                if key.len() == 1 {
                    let ch = key.as_bytes()[0].to_ascii_uppercase();
                    if ch.is_ascii_alphanumeric() {
                        vk = Some(ch as u32);
                    }
                } else if let Some(num) = key.strip_prefix('f') {
                    if let Ok(n) = num.parse::<u32>() {
                        if (1..=12).contains(&n) {
                            vk = Some(0x6F + n); // VK_F1 = 0x70
                        }
                    }
                }
            }
        }
    }

    vk.map(|k| (mods, k))
}

unsafe fn sync_hotkey(hwnd: HWND, cfg: &Config) {
    let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
    if cfg.hotkey_enabled {
        if let Some((mods, vk)) = parse_hotkey(&cfg.capture_hotkey) {
            if RegisterHotKey(hwnd, HOTKEY_ID, mods, vk).is_err() {
                warn!("Could not register global hotkey '{}'", cfg.capture_hotkey);
            } else {
                info!("Registered global capture hotkey: {}", cfg.capture_hotkey);
            }
        }
    }
}

/// Spawn the Windows trigger & hotkey message loop on a dedicated OS thread.
pub fn spawn_trigger_listener(
    config: Arc<Mutex<Config>>,
    rt_handle: tokio::runtime::Handle,
    on_trigger: impl Fn(SnapshotTrigger, Config, tokio::runtime::Handle) + Send + Sync + 'static,
    on_hotkey: Option<Box<dyn Fn(Config, tokio::runtime::Handle) + Send + Sync>>,
) -> TriggerHandle {
    let (tx, rx) = std::sync::mpsc::sync_channel::<isize>(1);
    let callback: TriggerCallback = Box::new(on_trigger);

    std::thread::spawn(move || {
        if let Err(e) = run_message_loop(config, rt_handle, callback, on_hotkey, tx) {
            warn!("Trigger listener exited with error: {e}");
        }
    });

    let hwnd_raw = rx.recv_timeout(Duration::from_secs(2)).unwrap_or(0);
    TriggerHandle { hwnd_raw }
}

fn run_message_loop(
    config: Arc<Mutex<Config>>,
    rt_handle: tokio::runtime::Handle,
    on_trigger: TriggerCallback,
    on_hotkey: Option<Box<dyn Fn(Config, tokio::runtime::Handle) + Send + Sync>>,
    hwnd_tx: std::sync::mpsc::SyncSender<isize>,
) -> anyhow::Result<()> {
    unsafe {
        let class_name: Vec<u16> = "PauseTriggerWindow\0".encode_utf16().collect();
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };

        let atom = RegisterClassW(&wc);
        if atom == 0 {
            let err = GetLastError();
            if err != ERROR_CLASS_ALREADY_EXISTS {
                anyhow::bail!("RegisterClassW failed: {err:?}");
            }
        }

        let window_name: Vec<u16> = "Pause trigger window\0".encode_utf16().collect();

        let hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(window_name.as_ptr()),
            WS_OVERLAPPED,
            0,
            0,
            0,
            0,
            None,
            None,
            None,
            None,
        )?;

        {
            let cfg_snap = config.lock().unwrap_or_else(|e| e.into_inner()).clone();
            sync_hotkey(hwnd, &cfg_snap);
        }

        TRIGGER_STATE.with(|cell| {
            *cell.borrow_mut() = Some(TriggerState {
                config,
                rt_handle,
                on_trigger,
                on_hotkey,
            });
        });

        let _ = hwnd_tx.send(hwnd.0 as isize);

        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }

        TRIGGER_STATE.with(|cell| {
            *cell.borrow_mut() = None;
        });
    }
    Ok(())
}

thread_local! {
    static TRIGGER_STATE: std::cell::RefCell<Option<TriggerState>> =
        const { std::cell::RefCell::new(None) };
}

fn invoke_trigger_sync(trigger: SnapshotTrigger) {
    TRIGGER_STATE.with(|cell| {
        if let Some(state) = cell.borrow().as_ref() {
            let cfg = state
                .config
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clone();

            let enabled = match trigger {
                SnapshotTrigger::Shutdown => cfg.capture_on_shutdown,
                SnapshotTrigger::Sleep | SnapshotTrigger::Hibernate => cfg.capture_on_sleep,
                SnapshotTrigger::Manual | SnapshotTrigger::AutoCheckpoint => true,
            };

            if enabled {
                (state.on_trigger)(trigger, cfg, state.rt_handle.clone());
            }
        }
    });
}

/// Synchronously execute snapshot capture + save within Windows' shutdown/sleep budget.
pub fn run_capture_bounded(
    trigger: SnapshotTrigger,
    cfg: Config,
    rt_handle: tokio::runtime::Handle,
) {
    info!("Auto-capture triggered synchronously: {:?}", trigger);
    let (overall_timeout, cdp_budget) = match trigger {
        SnapshotTrigger::Sleep | SnapshotTrigger::Hibernate => {
            (SLEEP_OVERALL_TIMEOUT, SLEEP_CDP_BUDGET)
        }
        _ => (SHUTDOWN_OVERALL_TIMEOUT, SHUTDOWN_CDP_BUDGET),
    };

    let res = rt_handle.block_on(async move {
        tokio::time::timeout(overall_timeout, async move {
            let snap =
                crate::snapshot::capture_all_with_budget(trigger, &cfg, Some(cdp_budget)).await;
            crate::store::save_snapshot(&snap, &cfg)
        })
        .await
    });

    match res {
        Ok(Ok(path)) => info!("Auto-snapshot saved: {}", path.display()),
        Ok(Err(e)) => error!("Failed to save auto-snapshot: {e}"),
        Err(_) => warn!("Auto-snapshot timed out after {:?}", overall_timeout),
    }
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_QUERYENDSESSION => {
            info!("WM_QUERYENDSESSION received — capturing shutdown snapshot");
            let _ = ShutdownBlockReasonCreate(hwnd, w!("Saving desktop session snapshot..."));
            invoke_trigger_sync(SnapshotTrigger::Shutdown);
            let _ = ShutdownBlockReasonDestroy(hwnd);
            LRESULT(1)
        }

        WM_ENDSESSION => {
            info!("WM_ENDSESSION received (ending={})", wparam.0 != 0);
            if wparam.0 != 0 {
                crate::crash::mark_clean_exit();
            }
            LRESULT(0)
        }

        WM_POWERBROADCAST => {
            if wparam.0 == PBT_APMSUSPEND {
                info!("WM_POWERBROADCAST PBT_APMSUSPEND — system entering sleep");
                invoke_trigger_sync(SnapshotTrigger::Sleep);
            }
            LRESULT(1)
        }

        WM_HOTKEY => {
            if wparam.0 as i32 == HOTKEY_ID {
                TRIGGER_STATE.with(|cell| {
                    if let Some(state) = cell.borrow().as_ref() {
                        let cfg = state
                            .config
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .clone();
                        if let Some(cb) = &state.on_hotkey {
                            cb(cfg, state.rt_handle.clone());
                        }
                    }
                });
            }
            LRESULT(0)
        }

        WM_APP_RELOAD_HOTKEY => {
            TRIGGER_STATE.with(|cell| {
                if let Some(state) = cell.borrow().as_ref() {
                    let cfg = state
                        .config
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .clone();
                    sync_hotkey(hwnd, &cfg);
                }
            });
            LRESULT(0)
        }

        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }

        WM_DESTROY => {
            let _ = UnregisterHotKey(hwnd, HOTKEY_ID);
            PostQuitMessage(0);
            LRESULT(0)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_hotkey_combinations() {
        let (mods, vk) = parse_hotkey("Ctrl+Alt+Shift+P").unwrap();
        assert!(mods.contains(MOD_CONTROL));
        assert!(mods.contains(MOD_ALT));
        assert!(mods.contains(MOD_SHIFT));
        assert_eq!(vk, b'P' as u32);

        let (m2, vk2) = parse_hotkey("Ctrl+F9").unwrap();
        assert!(m2.contains(MOD_CONTROL));
        assert_eq!(vk2, 0x78);

        assert!(parse_hotkey("Ctrl+Alt").is_none());
    }
}
