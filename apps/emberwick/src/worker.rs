//! Worker modes (`--circle`, `--assist`, `--launcher`): short-lived processes the daemon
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
    DefWindowProcW, DestroyWindow, HWND_MESSAGE, WINDOW_EX_STYLE, WINDOW_STYLE, WM_COPYDATA,
};
use windows::core::w;

use emberwick_core::ipc::{self, Command, IpcError, WorkerMode};
use emberwick_core::{info, warn};

use crate::{process, win};

pub fn run(mode: WorkerMode, via: &str) -> i32 {
    emberwick_core::files::init(match mode {
        WorkerMode::Circle => emberwick_core::files::Role::Circle,
        WorkerMode::Assist => emberwick_core::files::Role::Assist,
        WorkerMode::Launcher => emberwick_core::files::Role::Launcher,
    });
    // Snapshot modes render before any config is read; `--lang` still applies.
    if let Some(lang) = emberwick_core::i18n::from_args() {
        emberwick_core::i18n::set(lang);
    }
    info!(
        "Worker {} gestartet (PID {}, via {via})",
        mode.name(),
        std::process::id()
    );
    // Interactive UI: never let Windows park it on the efficiency cores.
    if let Err(e) = process::set_eco_qos(false) {
        warn!("EcoQoS ließ sich nicht abschalten: {e}");
    }
    // Offscreen snapshots have no window and run next to the user's own background
    // process, which would take them for a live worker and send them its commands.
    let offscreen = std::env::args().any(|a| a == "--snapshot");
    let ipc = match Ipc::start(mode, !offscreen) {
        Ok(ipc) => ipc,
        Err(e) => {
            warn!("IPC-Fenster fehlgeschlagen: {e}");
            return 1;
        }
    };
    let code = match mode {
        WorkerMode::Circle => crate::circle::run(&ipc, via),
        WorkerMode::Assist => crate::assist::run(&ipc, via),
        WorkerMode::Launcher => crate::launcher::run(&ipc, via),
    };
    info!("Worker {} beendet", mode.name());
    code
}

thread_local! {
    /// Filled by the IPC window procedure, which runs on the UI thread inside
    /// the UI's message pump; drained by the scene.
    static INBOX: RefCell<VecDeque<Command>> = const { RefCell::new(VecDeque::new()) };
    /// Questions for the assistant (from the launcher), oldest first.
    static QUESTIONS: RefCell<VecDeque<String>> = const { RefCell::new(VecDeque::new()) };
    /// Called after a command was queued, typically `emberwick_ui::host::Waker::wake`,
    /// so a sleeping frame loop picks the command up at once.
    static ON_COMMAND: RefCell<Option<Box<dyn Fn()>>> = const { RefCell::new(None) };
}

/// The worker's message-only window: reachable by the daemon via
/// `WM_COPYDATA`, never visible. Must be used on the thread that created it.
pub struct Ipc {
    hwnd: HWND,
}

impl Ipc {
    /// Creates the window and, with `register`, registers it with the daemon. Without a
    /// daemon (started by hand) the worker still runs.
    pub fn start(mode: WorkerMode, register: bool) -> windows::core::Result<Self> {
        let hwnd = win::create_window(
            mode.window_class(),
            w!(""),
            Some(wndproc),
            WINDOW_EX_STYLE(0),
            WINDOW_STYLE(0),
            Some(HWND_MESSAGE),
        )?;
        if !register {
            info!("Offscreen, nicht beim Hintergrundprozess angemeldet");
            return Ok(Self { hwnd });
        }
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

    /// Questions received since the last call, oldest first.
    pub fn take_questions(&self) -> Vec<String> {
        QUESTIONS.with(|q| q.borrow_mut().drain(..).collect())
    }

    /// Asks the assistant `text` through the daemon, which opens the pill with it.
    pub fn ask_assistant(&self, text: &str) -> Result<(), IpcError> {
        let daemon = ipc::find_daemon().ok_or(IpcError::NotRunning)?;
        ipc::send_ask(daemon, Some(self.hwnd), text)
    }

    /// Registers what to call when a command arrives (replaces the previous one).
    pub fn on_command(&self, f: impl Fn() + 'static) {
        ON_COMMAND.with(|c| *c.borrow_mut() = Some(Box::new(f)));
    }

    /// Sends a command to the daemon, e.g. [`Command::AskAbout`].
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
            if let Some(cmd) = unsafe { ipc::decode_copydata(lparam) } {
                info!("Befehl erhalten: {cmd:?}");
                INBOX.with(|q| q.borrow_mut().push_back(cmd));
            // SAFETY: as above.
            } else if let Some(text) = unsafe { ipc::decode_ask(lparam) } {
                info!("Frage erhalten ({} Zeichen)", text.chars().count());
                QUESTIONS.with(|q| q.borrow_mut().push_back(text));
            } else {
                return LRESULT(0);
            }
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
