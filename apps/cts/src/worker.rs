//! Worker modes (`--circle`, `--assist`). Phase 1 stubs: they announce themselves to
//! the daemon, log the commands they receive and exit shortly after. Phases 3 and 4
//! put the overlay and the assistant pill here.

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, MSG,
    PostQuitMessage, SetTimer, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COPYDATA,
    WM_DESTROY, WM_TIMER,
};
use windows::core::w;

use cts_core::ipc::{self, Command, WorkerMode};
use cts_core::{info, warn};

use crate::{process, win};

/// The stub exits this long after its last command.
const STUB_LIFETIME_MS: u32 = 3000;
const TIMER_EXIT: usize = 1;

pub fn run(mode: WorkerMode, via: &str) -> i32 {
    cts_core::log::init(mode.name());
    info!(
        "Worker {} gestartet (PID {}, via {via})",
        mode.name(),
        std::process::id()
    );
    if let Err(e) = process::set_eco_qos(false) {
        warn!("EcoQoS ließ sich nicht abschalten: {e}");
    }

    // Message-only: never visible, but reachable for WM_COPYDATA from the daemon.
    let hwnd = match win::create_window(
        mode.window_class(),
        w!(""),
        Some(wndproc),
        WINDOW_EX_STYLE(0),
        WINDOW_STYLE(0),
        Some(HWND_MESSAGE),
    ) {
        Ok(h) => h,
        Err(e) => {
            warn!("IPC-Fenster fehlgeschlagen: {e}");
            return 1;
        }
    };

    match ipc::find_daemon() {
        Some(daemon) => match ipc::send(daemon, Some(hwnd), Command::WorkerReady(mode)) {
            Ok(()) => info!("Beim Hintergrundprozess angemeldet"),
            Err(e) => warn!("Anmeldung beim Hintergrundprozess fehlgeschlagen: {e}"),
        },
        None => info!("Kein Hintergrundprozess, eigenständig gestartet"),
    }

    // SAFETY: valid window owned by this thread.
    unsafe { SetTimer(Some(hwnd), TIMER_EXIT, STUB_LIFETIME_MS, None) };
    let mut msg = MSG::default();
    // SAFETY: standard message loop on the thread that owns the window.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    info!("Worker {} beendet", mode.name());
    0
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            // SAFETY: lparam belongs to the WM_COPYDATA being handled.
            let Some(cmd) = (unsafe { ipc::decode_copydata(lparam) }) else {
                return LRESULT(0);
            };
            info!("Befehl erhalten: {cmd:?}");
            // SAFETY: own window on its thread.
            unsafe {
                if cmd == Command::Quit {
                    let _ = DestroyWindow(hwnd);
                } else {
                    SetTimer(Some(hwnd), TIMER_EXIT, STUB_LIFETIME_MS, None);
                }
            }
            LRESULT(1)
        }
        WM_TIMER if wparam.0 == TIMER_EXIT => {
            // SAFETY: own window on its thread.
            let _ = unsafe { DestroyWindow(hwnd) };
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: plain call.
            unsafe { PostQuitMessage(0) };
            LRESULT(0)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}
