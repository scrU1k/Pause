// triggers.rs — listen for Windows shutdown and sleep/hibernate events
//
// We register a hidden message-only window (HWND_MESSAGE) so Windows can
// deliver WM_QUERYENDSESSION (shutdown) and WM_POWERBROADCAST (sleep) to us.

use crate::config::Config;
use crate::model::SnapshotTrigger;
use tracing::{info, warn};
use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DispatchMessageW, GetMessageW,
    PostQuitMessage, RegisterClassW, HWND_MESSAGE, MSG, WM_DESTROY, WM_POWERBROADCAST,
    WM_QUERYENDSESSION, WM_ENDSESSION, WNDCLASSW,
};
use windows::core::PCWSTR;

// PBT_APMSUSPEND = 4 (system is suspending / going to sleep)
const PBT_APMSUSPEND: usize = 4;

/// State shared between the message loop and the async runtime.
struct TriggerState {
    config: Config,
    /// Callback to invoke when a trigger fires. The runtime calls
    /// `snapshot::capture_all(trigger)` and saves the result.
    on_trigger: Box<dyn Fn(SnapshotTrigger) + Send + Sync>,
}

/// Spawn the Windows message loop on a dedicated OS thread.
/// Returns immediately; the thread runs until the app exits.
pub fn spawn_trigger_listener(config: Config, on_trigger: impl Fn(SnapshotTrigger) + Send + Sync + 'static) {
    std::thread::spawn(move || {
        if let Err(e) = run_message_loop(config, Box::new(on_trigger)) {
            warn!("Trigger listener exited with error: {e}");
        }
    });
}

fn run_message_loop(
    config: Config,
    on_trigger: Box<dyn Fn(SnapshotTrigger) + Send + Sync>,
) -> anyhow::Result<()> {
    unsafe {
        // Register window class.
        let class_name: Vec<u16> = "PauseTriggerWindow\0"
            .encode_utf16()
            .collect();

        let wc = WNDCLASSW {
            lpfnWndProc: Some(wnd_proc),
            lpszClassName: PCWSTR(class_name.as_ptr()),
            ..Default::default()
        };
        RegisterClassW(&wc);

        let window_name: Vec<u16> = "Pause trigger window\0"
            .encode_utf16()
            .collect();

        // Create message-only window (invisible, no taskbar entry).
        let _hwnd = CreateWindowExW(
            Default::default(),
            PCWSTR(class_name.as_ptr()),
            PCWSTR(window_name.as_ptr()),
            Default::default(),
            0, 0, 0, 0,
            HWND_MESSAGE, // message-only window
            None,
            None,
            None,
        )?;

        // Store state in a thread-local so the wndproc can access it.
        TRIGGER_STATE.with(|cell| {
            *cell.borrow_mut() = Some(TriggerState {
                config,
                on_trigger,
            });
        });

        // Message loop.
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

thread_local! {
    static TRIGGER_STATE: std::cell::RefCell<Option<TriggerState>> =
        std::cell::RefCell::new(None);
}

unsafe extern "system" fn wnd_proc(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match msg {
        WM_QUERYENDSESSION => {
            // Windows is shutting down or restarting.
            info!("WM_QUERYENDSESSION received — capturing shutdown snapshot");
            TRIGGER_STATE.with(|cell| {
                if let Some(state) = cell.borrow().as_ref() {
                    if state.config.capture_on_shutdown {
                        (state.on_trigger)(SnapshotTrigger::Shutdown);
                    }
                }
            });
            // Return TRUE to allow shutdown to proceed.
            LRESULT(1)
        }

        WM_ENDSESSION => {
            // Shutdown confirmed — flush and exit cleanly.
            info!("WM_ENDSESSION — flushing and exiting");
            LRESULT(0)
        }

        WM_POWERBROADCAST => {
            if wparam.0 == PBT_APMSUSPEND {
                info!("WM_POWERBROADCAST PBT_APMSUSPEND — system going to sleep");
                TRIGGER_STATE.with(|cell| {
                    if let Some(state) = cell.borrow().as_ref() {
                        if state.config.capture_on_sleep {
                            (state.on_trigger)(SnapshotTrigger::Sleep);
                        }
                    }
                });
            }
            LRESULT(1)
        }

        WM_DESTROY => {
            PostQuitMessage(0);
            LRESULT(0)
        }

        _ => DefWindowProcW(hwnd, msg, wparam, lparam),
    }
}
