//! Message contract between `pilotlight.exe` (resident), its workers and `pilotlight-app.exe`.
//!
//! Commands travel as `WM_COPYDATA` to a window found by class name. That needs no
//! pipe server, no thread and no extra memory in the idle daemon, and the receiver
//! learns the sender's window from `wParam`.
//!
//! Wire format: `dwData` = [`MAGIC`], payload = `[PROTOCOL_VERSION, code, args…]`.

use std::fmt;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW, WM_COPYDATA,
};
use windows::core::PCWSTR;

use crate::app;

/// Arbitrary tag that rejects stray `WM_COPYDATA` from other programs.
pub const MAGIC: usize = 0x7A3C_9E01;
pub const PROTOCOL_VERSION: u8 = 1;

/// How long a sender waits for the receiver before giving up.
pub const SEND_TIMEOUT_MS: u32 = 2000;

/// A worker mode of `pilotlight.exe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorkerMode {
    Circle,
    Assist,
}

impl WorkerMode {
    pub fn arg(self) -> &'static str {
        match self {
            WorkerMode::Circle => app::ARG_CIRCLE,
            WorkerMode::Assist => app::ARG_ASSIST,
        }
    }

    pub fn window_class(self) -> PCWSTR {
        match self {
            WorkerMode::Circle => app::CIRCLE_WINDOW_CLASS_W,
            WorkerMode::Assist => app::ASSIST_WINDOW_CLASS_W,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            WorkerMode::Circle => "circle",
            WorkerMode::Assist => "assist",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    /// Start (or forward to) the screen search.
    OpenCircle,
    /// Start (or forward to) the assistant.
    OpenAssist,
    /// Copilot key tapped.
    CopilotTap,
    /// Copilot key held past the hold threshold.
    CopilotHoldStart,
    /// Copilot key released after a hold; ends push-to-talk in the worker.
    CopilotHoldStop,
    /// The config file changed; reload it.
    ConfigChanged,
    /// Open the client app.
    ShowApp,
    /// Stop the receiver.
    Quit,
    /// Worker → daemon: my IPC window (the `wParam` of the message) is ready.
    WorkerReady(WorkerMode),
    /// Worker → daemon: my window is gone, I only finish background work
    /// (an answer still streaming into the history). The next request needs
    /// a new worker.
    WorkerLeaving(WorkerMode),
    /// Circle worker → daemon: open the assistant with the selection the
    /// circle worker left in [`crate::paths::handoff_dir`]. The payload does
    /// not fit the three-byte wire format, hence the files.
    AskAbout,
}

impl Command {
    fn encode(self) -> [u8; 3] {
        let (code, arg) = match self {
            Command::OpenCircle => (1, 0),
            Command::OpenAssist => (2, 0),
            Command::CopilotTap => (3, 0),
            Command::CopilotHoldStart => (4, 0),
            Command::CopilotHoldStop => (5, 0),
            Command::ConfigChanged => (6, 0),
            Command::ShowApp => (7, 0),
            Command::Quit => (8, 0),
            Command::WorkerReady(WorkerMode::Circle) => (9, 1),
            Command::WorkerReady(WorkerMode::Assist) => (9, 2),
            Command::AskAbout => (10, 0),
            Command::WorkerLeaving(WorkerMode::Circle) => (11, 1),
            Command::WorkerLeaving(WorkerMode::Assist) => (11, 2),
        };
        [PROTOCOL_VERSION, code, arg]
    }

    fn decode(payload: &[u8]) -> Option<Command> {
        let [version, code, rest @ ..] = payload else {
            return None;
        };
        if *version != PROTOCOL_VERSION {
            return None;
        }
        let arg = rest.first().copied().unwrap_or(0);
        Some(match code {
            1 => Command::OpenCircle,
            2 => Command::OpenAssist,
            3 => Command::CopilotTap,
            4 => Command::CopilotHoldStart,
            5 => Command::CopilotHoldStop,
            6 => Command::ConfigChanged,
            7 => Command::ShowApp,
            8 => Command::Quit,
            9 => match arg {
                1 => Command::WorkerReady(WorkerMode::Circle),
                2 => Command::WorkerReady(WorkerMode::Assist),
                _ => return None,
            },
            10 => Command::AskAbout,
            11 => match arg {
                1 => Command::WorkerLeaving(WorkerMode::Circle),
                2 => Command::WorkerLeaving(WorkerMode::Assist),
                _ => return None,
            },
            _ => return None,
        })
    }

    /// Maps the Copilot key's `wParam` to a command.
    pub fn from_copilot_wparam(wparam: usize) -> Option<Command> {
        match wparam {
            app::COPILOT_TAP => Some(Command::CopilotTap),
            app::COPILOT_HOLD_START => Some(Command::CopilotHoldStart),
            app::COPILOT_HOLD_STOP => Some(Command::CopilotHoldStop),
            _ => None,
        }
    }
}

/// Parses a protocol activation such as `pilotlight-copilotkey://?state=Tap`.
pub fn command_from_uri(uri: &str) -> Option<Command> {
    let uri = uri.trim().trim_matches('"');
    let (scheme, rest) = uri.split_once(':')?;
    if !scheme.eq_ignore_ascii_case(app::COPILOT_PROTOCOL) {
        return None;
    }
    let query = rest.split_once('?').map(|(_, q)| q).unwrap_or(rest);
    let state = query
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .find(|(k, _)| k.eq_ignore_ascii_case("state"))
        .map(|(_, v)| v.trim_end_matches('/'))?;
    match state.to_ascii_lowercase().as_str() {
        "tap" => Some(Command::CopilotTap),
        "down" => Some(Command::CopilotHoldStart),
        "up" => Some(Command::CopilotHoldStop),
        _ => None,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IpcError {
    /// No window of that class exists (the process is not running).
    NotRunning,
    /// The receiver did not answer in time or is hung.
    Timeout,
    /// The receiver answered but did not accept the command.
    Rejected,
}

impl fmt::Display for IpcError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            IpcError::NotRunning => crate::tr!("Empfänger läuft nicht", "Receiver is not running"),
            IpcError::Timeout => {
                crate::tr!("Empfänger antwortet nicht", "Receiver does not respond")
            }
            IpcError::Rejected => crate::tr!("Befehl wurde abgelehnt", "Command was rejected"),
        })
    }
}

impl std::error::Error for IpcError {}

/// Finds a top-level window by class name.
pub fn find_window(class: PCWSTR) -> Option<HWND> {
    // SAFETY: `class` is a valid null-terminated string.
    unsafe { FindWindowW(class, PCWSTR::null()) }
        .ok()
        .filter(|h| !h.is_invalid())
}

/// The resident process' window, if it is running.
pub fn find_daemon() -> Option<HWND> {
    find_window(app::DAEMON_WINDOW_CLASS_W)
}

/// Sends `cmd` to `target` and waits until it is handled. `sender` is passed as
/// `wParam`, as `WM_COPYDATA` specifies.
pub fn send(target: HWND, sender: Option<HWND>, cmd: Command) -> Result<(), IpcError> {
    let payload = cmd.encode();
    let data = COPYDATASTRUCT {
        dwData: MAGIC,
        cbData: payload.len() as u32,
        lpData: payload.as_ptr() as *mut _,
    };
    let mut result = 0usize;
    // SAFETY: `data` and `payload` outlive the synchronous send; the system copies
    // them into the receiver's address space.
    let ok = unsafe {
        SendMessageTimeoutW(
            target,
            WM_COPYDATA,
            WPARAM(sender.map_or(0, |h| h.0 as usize)),
            LPARAM(&data as *const COPYDATASTRUCT as isize),
            SMTO_NORMAL | SMTO_ABORTIFHUNG,
            SEND_TIMEOUT_MS,
            Some(&mut result),
        )
    };
    match (ok.0, result) {
        (0, _) => Err(IpcError::Timeout),
        (_, 1) => Ok(()),
        _ => Err(IpcError::Rejected),
    }
}

/// Finds the resident process and sends it `cmd`.
pub fn send_to_daemon(cmd: Command) -> Result<(), IpcError> {
    let hwnd = find_daemon().ok_or(IpcError::NotRunning)?;
    send(hwnd, None, cmd)
}

/// Decodes a received `WM_COPYDATA`. Returns `None` for messages that are not ours;
/// the window procedure should then return 0 (not handled).
///
/// # Safety
/// `lparam` must be the `lParam` of a `WM_COPYDATA` message being handled right now.
pub unsafe fn decode_copydata(lparam: LPARAM) -> Option<Command> {
    let data = lparam.0 as *const COPYDATASTRUCT;
    if data.is_null() {
        return None;
    }
    // SAFETY: per the caller, `lparam` points to a COPYDATASTRUCT valid for this call.
    let data = unsafe { &*data };
    if data.dwData != MAGIC || data.lpData.is_null() || data.cbData as usize > 64 {
        return None;
    }
    // SAFETY: the system guarantees `cbData` readable bytes at `lpData`.
    let payload =
        unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) };
    Command::decode(payload)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU8, Ordering};
    use windows::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows::Win32::UI::WindowsAndMessaging::{
        CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, MSG, PM_REMOVE,
        PeekMessageW, RegisterClassW, WINDOW_EX_STYLE, WNDCLASSW, WS_OVERLAPPED,
    };
    use windows::core::w;

    const ALL: [Command; 13] = [
        Command::AskAbout,
        Command::OpenCircle,
        Command::OpenAssist,
        Command::CopilotTap,
        Command::CopilotHoldStart,
        Command::CopilotHoldStop,
        Command::ConfigChanged,
        Command::ShowApp,
        Command::Quit,
        Command::WorkerReady(WorkerMode::Circle),
        Command::WorkerReady(WorkerMode::Assist),
        Command::WorkerLeaving(WorkerMode::Circle),
        Command::WorkerLeaving(WorkerMode::Assist),
    ];

    #[test]
    fn every_command_round_trips() {
        for cmd in ALL {
            assert_eq!(Command::decode(&cmd.encode()), Some(cmd));
        }
    }

    #[test]
    fn foreign_payloads_are_rejected() {
        assert_eq!(Command::decode(&[]), None);
        assert_eq!(Command::decode(&[PROTOCOL_VERSION]), None);
        assert_eq!(Command::decode(&[PROTOCOL_VERSION + 1, 1, 0]), None);
        assert_eq!(Command::decode(&[PROTOCOL_VERSION, 200, 0]), None);
        assert_eq!(Command::decode(&[PROTOCOL_VERSION, 9, 7]), None);
    }

    #[test]
    fn copilot_uris_parse() {
        assert_eq!(
            command_from_uri("pilotlight-copilotkey://?state=Tap"),
            Some(Command::CopilotTap)
        );
        assert_eq!(
            command_from_uri("PILOTLIGHT-COPILOTKEY://?state=down"),
            Some(Command::CopilotHoldStart)
        );
        assert_eq!(
            command_from_uri("\"pilotlight-copilotkey://?state=Up/\""),
            Some(Command::CopilotHoldStop)
        );
        assert_eq!(
            command_from_uri("pilotlight-copilotkey:?foo=1&state=Tap"),
            Some(Command::CopilotTap)
        );
        assert_eq!(
            command_from_uri("pilotlight-copilotkey://?state=Sideways"),
            None
        );
        assert_eq!(command_from_uri("https://example.com/?state=Tap"), None);
        assert_eq!(command_from_uri("--circle"), None);
    }

    #[test]
    fn copilot_wparams_map() {
        assert_eq!(Command::from_copilot_wparam(0), Some(Command::CopilotTap));
        assert_eq!(
            Command::from_copilot_wparam(1),
            Some(Command::CopilotHoldStart)
        );
        assert_eq!(
            Command::from_copilot_wparam(2),
            Some(Command::CopilotHoldStop)
        );
        assert_eq!(Command::from_copilot_wparam(3), None);
    }

    static RECEIVED: AtomicU8 = AtomicU8::new(0);

    unsafe extern "system" fn test_wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> windows::Win32::Foundation::LRESULT {
        if msg == WM_COPYDATA {
            return match unsafe { decode_copydata(lparam) } {
                Some(Command::Quit) => windows::Win32::Foundation::LRESULT(0),
                Some(cmd) => {
                    RECEIVED.store(cmd.encode()[1], Ordering::SeqCst);
                    windows::Win32::Foundation::LRESULT(1)
                }
                None => windows::Win32::Foundation::LRESULT(0),
            };
        }
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    #[test]
    fn send_reaches_a_window_found_by_class() {
        let class = w!("Pilotlight.Test.IpcReceiver");
        unsafe {
            let instance = GetModuleHandleW(None).unwrap();
            let wc = WNDCLASSW {
                lpfnWndProc: Some(test_wndproc),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            };
            RegisterClassW(&wc);
            // Never shown: no WS_VISIBLE.
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!(""),
                WS_OVERLAPPED,
                0,
                0,
                0,
                0,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();

            assert_eq!(find_window(class), Some(hwnd));
            let target = hwnd.0 as usize;
            // Sent from another thread, so this thread must pump to receive it.
            let sender = std::thread::spawn(move || {
                let target = HWND(target as *mut _);
                (
                    send(target, None, Command::ShowApp),
                    send(target, None, Command::Quit),
                )
            });
            let mut msg = MSG::default();
            while !sender.is_finished() {
                while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    DispatchMessageW(&msg);
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            let (shown, quit) = sender.join().unwrap();
            assert_eq!(shown, Ok(()));
            assert_eq!(quit, Err(IpcError::Rejected), "receiver returned 0");
            assert_eq!(
                RECEIVED.load(Ordering::SeqCst),
                Command::ShowApp.encode()[1]
            );
            let _ = DestroyWindow(hwnd);
        }
        assert_eq!(find_window(class), None);
    }
}
