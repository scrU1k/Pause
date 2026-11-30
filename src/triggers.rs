// triggers.rs — listen for Windows shutdown and sleep/hibernate events
//
// Registers a hidden top-level WS_OVERLAPPED window (not HWND_MESSAGE, which does
// not receive Windows broadcast messages) so Windows reliably delivers
// WM_QUERYENDSESSION, WM_ENDSESSION, and WM_POWERBROADCAST.

use crate::config::Config;
use crate::model::SnapshotTrigger;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tracing::{error, info, warn};
use windows::core::{w, PCWSTR};
use windows::Win32::Foundation::{GetLastError, ERROR_CLASS_ALREADY_EXISTS, HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::Shutdown::{ShutdownBlockReasonCreate, ShutdownBlockReasonDestroy};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, PostMessageW,
    PostQuitMessage, RegisterClassW, TranslateMessage, MSG, WM_CLOSE, WM_DESTROY, WM_ENDSESSION,
    WM_POWERBROADCAST, WM_QUERYENDSESSION, WNDCLASSW, WS_OVERLAPPED,
};

const PBT_APMSUSPEND: usize = 4;
const SHUTDOWN_OVERALL_TIMEOUT: Duration = Duration::from_millis(3800);
const SHUTDOWN_CDP_BUDGET: Duration = Duration::from_millis(1500);
const SLEEP_OVERALL_TIMEOUT: Duration = Duration::from_millis(1800);
const SLEEP_CDP_BUDGET: Duration = Duration::from_millis(700);

type TriggerCallback = Box<dyn Fn(SnapshotTrigger, Config, tokio::runtime::Handle) + Send + Sync>;

struct TriggerState {
    config: Arc<Mutex<Config>>,
    rt_handle: tokio::runtime::Handle,
    on_trigger: TriggerCallback,
}

/// Handle to signal the trigger listener thread to shut down cleanly.
pub struct TriggerHandle {
    hwnd_raw: isize,
}

impl TriggerHandle {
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

/// Spawn the Windows trigger message loop on a dedicated OS thread.
pub fn spawn_trigger_listener(
    config: Arc<Mutex<Config>>,
    rt_handle: tokio::runtime::Handle,
    on_trigger: impl Fn(SnapshotTrigger, Config, tokio::runtime::Handle) + Send + Sync + 'static,
) -> TriggerHandle {
    let (tx, rx) = std::sync::mpsc::sync_channel::<isize>(1);
    let callback: TriggerCallback = Box::new(on_trigger);

    std::thread::spawn(move || {
        if let Err(e) = run_message_loop(config, rt_handle, callback, tx) {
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

        // Hidden top-level window (never shown) so broadcast WM_QUERYENDSESSION /
        // WM_POWERBROADCAST messages are delivered.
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

        TRIGGER_STATE.with(|cell| {
            *cell.borrow_mut() = Some(TriggerState {
                config,
                rt_handle,
                on_trigger,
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
                SnapshotTrigger::Manual => true,
            };

            if enabled {
                (state.on_trigger)(trigger, cfg, state.rt_handle.clone());
            }
        }
    });
}

/// Synchronously execute snapshot capture + save within Windows' shutdown/sleep budget.
/// CDP capture uses a tight inner budget so slow/closing browsers never cause the whole
/// window/desktop snapshot to be discarded.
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
            let snap = crate::snapshot::capture_all_with_budget(
                trigger,
                &cfg.browsers,
                Some(cdp_budget),
            )
            .await;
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
            LRESULT(0)
        }

        WM_POWERBROADCAST => {
            if wparam.0 == PBT_APMSUSPEND {
                info!("WM_POWERBROADCAST PBT_APMSUSPEND — system entering sleep");
                invoke_trigger_sync(SnapshotTrigger::Sleep);
            }
            LRESULT(1)
        }

        WM_CLOSE => {
            let _ = DestroyWindow(hwnd);
            LRESULT(0)
        }

        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
