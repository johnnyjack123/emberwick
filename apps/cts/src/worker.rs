//! Worker modes (`--circle`, `--assist`): short-lived processes the daemon
//! starts on demand and that exit once their window closes.
//!
//! This module holds what both modes share: logging, priority, and the
//! message-only IPC window through which the daemon forwards commands (the
//! command that started the worker arrives here too, right after
//! registration). The UI lives in [`crate::circle`] and [`crate::assist`].

use std::cell::RefCell;
use std::collections::VecDeque;

use windows::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows::Win32::UI::WindowsAndMessaging::{
    DefWindowProcW, DestroyWindow, DispatchMessageW, GetMessageW, HWND_MESSAGE, KillTimer, MSG,
    PostQuitMessage, SetTimer, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COPYDATA,
    WM_TIMER,
};
use windows::core::w;

use cts_core::ipc::{self, Command, IpcError, WorkerMode};
use cts_core::{info, warn};

use crate::{process, win};

pub fn run(mode: WorkerMode, via: &str) -> i32 {
    cts_core::log::init(mode.name());
    info!(
        "Worker {} gestartet (PID {}, via {via})",
        mode.name(),
        std::process::id()
    );
    // Interactive UI: never let Windows park it on the efficiency cores.
    if let Err(e) = process::set_eco_qos(false) {
        warn!("EcoQoS ließ sich nicht abschalten: {e}");
    }
    let ipc = match Ipc::start(mode) {
        Ok(ipc) => ipc,
        Err(e) => {
            warn!("IPC-Fenster fehlgeschlagen: {e}");
            return 1;
        }
    };
    let code = match mode {
        WorkerMode::Circle => crate::circle::run(&ipc, via),
        WorkerMode::Assist => crate::assist::run(&ipc, via),
    };
    info!("Worker {} beendet", mode.name());
    code
}

thread_local! {
    /// Filled by the IPC window procedure, which runs on the UI thread inside
    /// the UI's message pump; drained by the scene.
    static INBOX: RefCell<VecDeque<Command>> = const { RefCell::new(VecDeque::new()) };
    /// Called after a command was queued, typically `cts_ui::host::Waker::wake`,
    /// so a sleeping frame loop picks the command up at once.
    static ON_COMMAND: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

/// The worker's message-only window: reachable by the daemon via
/// `WM_COPYDATA`, never visible. Must be used on the thread that created it.
pub struct Ipc {
    hwnd: HWND,
}

impl Ipc {
    /// Creates the window and registers it with the daemon. Without a daemon
    /// (started by hand) the worker still runs.
    pub fn start(mode: WorkerMode) -> windows::core::Result<Self> {
        let hwnd = win::create_window(
            mode.window_class(),
            w!(""),
            Some(wndproc),
            WINDOW_EX_STYLE(0),
            WINDOW_STYLE(0),
            Some(HWND_MESSAGE),
        )?;
        match ipc::find_daemon() {
            Some(daemon) => match ipc::send(daemon, Some(hwnd), Command::WorkerReady(mode)) {
                Ok(()) => info!("Beim Hintergrundprozess angemeldet"),
                Err(e) => warn!("Anmeldung beim Hintergrundprozess fehlgeschlagen: {e}"),
            },
            None => info!("Kein Hintergrundprozess, eigenständig gestartet"),
        }
        Ok(Self { hwnd })
    }

    /// Commands received since the last call, oldest first.
    pub fn take_commands(&self) -> Vec<Command> {
        INBOX.with(|q| q.borrow_mut().drain(..).collect())
    }

    /// Registers what to call when a command arrives (replaces the previous one).
    pub fn on_command(&self, f: impl Fn() + 'static) {
        ON_COMMAND.with(|c| *c.borrow_mut() = Some(Box::new(f)));
    }

    /// Sends a command to the daemon, e.g. [`Command::AskAbout`].
    #[allow(dead_code, reason = "first caller arrives with the circle worker")]
    pub fn send_to_daemon(&self, cmd: Command) -> Result<(), IpcError> {
        let daemon = ipc::find_daemon().ok_or(IpcError::NotRunning)?;
        ipc::send(daemon, Some(self.hwnd), cmd)
    }
}

impl Drop for Ipc {
    fn drop(&mut self) {
        ON_COMMAND.with(|c| c.borrow_mut().take());
        // SAFETY: own window on its thread.
        let _ = unsafe { DestroyWindow(self.hwnd) };
    }
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    match msg {
        WM_COPYDATA => {
            // SAFETY: lparam belongs to the WM_COPYDATA being handled.
            let Some(cmd) = (unsafe { ipc::decode_copydata(lparam) }) else {
                return LRESULT(0);
            };
            info!("Befehl erhalten: {cmd:?}");
            INBOX.with(|q| q.borrow_mut().push_back(cmd));
            // try_borrow: the callback must not re-enter if it pumps messages.
            ON_COMMAND.with(|c| {
                if let Ok(c) = c.try_borrow()
                    && let Some(f) = c.as_ref()
                {
                    f();
                }
            });
            LRESULT(1)
        }
        // SAFETY: default handling for everything else.
        _ => unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) },
    }
}

/// Placeholder UI for a mode that is not built yet: stays alive while
/// commands keep arriving and exits `lifetime_ms` after the last one.
pub fn placeholder_loop(ipc: &Ipc, lifetime_ms: u32) -> i32 {
    const TIMER_EXIT: usize = 1;
    // A thread timer (no window): WM_TIMER arrives in GetMessageW below.
    // SAFETY: plain calls on this thread.
    let timer = unsafe { SetTimer(None, TIMER_EXIT, lifetime_ms, None) };
    ipc.on_command(move || {
        if INBOX.with(|q| q.borrow().contains(&Command::Quit)) {
            // SAFETY: plain call on the UI thread.
            unsafe { PostQuitMessage(0) };
        } else {
            // SAFETY: re-arms the thread timer created above.
            unsafe { SetTimer(None, timer, lifetime_ms, None) };
        }
    });
    let mut msg = MSG::default();
    // SAFETY: standard message loop on the thread that owns the IPC window.
    unsafe {
        while GetMessageW(&mut msg, None, 0, 0).as_bool() {
            if msg.message == WM_TIMER && msg.hwnd.is_invalid() {
                let _ = KillTimer(None, timer);
                PostQuitMessage(0);
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    if ipc.take_commands().contains(&Command::Quit) {
        info!("Beendet auf Anweisung");
    }
    0
}
