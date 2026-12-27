//! Message contract between `emberwick.exe` (resident), its workers and `emberwick-app.exe`.
//!
//! Commands travel as `WM_COPYDATA` to a window found by class name. That needs no
//! pipe server, no thread and no extra memory in the idle daemon, and the receiver
//! learns the sender's window from `wParam`.
//!
//! Wire format: `dwData` = [`MAGIC`], payload = `[PROTOCOL_VERSION, code, args…]`.
//! A question for the assistant (from the launcher) has its own tag, [`MAGIC_ASK`],
//! with `[PROTOCOL_VERSION, UTF-8 text…]`.

use std::fmt;

use windows::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows::Win32::System::DataExchange::COPYDATASTRUCT;
use windows::Win32::UI::WindowsAndMessaging::{
    FindWindowW, SMTO_ABORTIFHUNG, SMTO_NORMAL, SendMessageTimeoutW, WM_COPYDATA,
};
use windows::core::PCWSTR;

use crate::app;
use crate::config::App;

/// Arbitrary tag that rejects stray `WM_COPYDATA` from other programs.
pub const MAGIC: usize = 0x7A3C_9E01;
pub const PROTOCOL_VERSION: u8 = 1;
/// Tag of a question for the assistant ([`send_ask`]).
pub const MAGIC_ASK: usize = 0x7A3C_9E02;
/// Longest question that travels; the pill's own field takes no more either.
pub const MAX_ASK_BYTES: usize = 16 * 1024;

/// How long a sender waits for the receiver before giving up.
pub const SEND_TIMEOUT_MS: u32 = 2000;

/// A worker mode of `emberwick.exe`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum WorkerMode {
    Circle,
    Assist,
    Launcher,
}

impl WorkerMode {
    pub fn arg(self) -> &'static str {
        match self {
            WorkerMode::Circle => app::ARG_CIRCLE,
            WorkerMode::Assist => app::ARG_ASSIST,
            WorkerMode::Launcher => app::ARG_LAUNCHER,
        }
    }

    pub fn window_class(self) -> PCWSTR {
        match self {
            WorkerMode::Circle => app::CIRCLE_WINDOW_CLASS_W,
            WorkerMode::Assist => app::ASSIST_WINDOW_CLASS_W,
            WorkerMode::Launcher => app::LAUNCHER_WINDOW_CLASS_W,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            WorkerMode::Circle => "circle",
            WorkerMode::Assist => "assist",
            WorkerMode::Launcher => "launcher",
        }
    }

    fn code(self) -> u8 {
        match self {
            WorkerMode::Circle => 1,
            WorkerMode::Assist => 2,
            WorkerMode::Launcher => 3,
        }
    }

    fn from_code(code: u8) -> Option<WorkerMode> {
        match code {
            1 => Some(WorkerMode::Circle),
            2 => Some(WorkerMode::Assist),
            3 => Some(WorkerMode::Launcher),
            _ => None,
        }
    }
}

/// Which shortcuts of an app the daemon could not register because another program holds
/// them: bit `i` stands for entry `i` of the app's saved list. The answer to
/// [`Command::QueryShortcuts`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Taken(pub u32);

impl Taken {
    pub fn to_result(self) -> usize {
        // 0 means "not handled", so the mask is shifted past a set bit.
        1 | ((self.0 as usize) << 1)
    }

    pub fn from_result(r: usize) -> Option<Taken> {
        (r & 1 == 1).then_some(Taken((r >> 1) as u32))
    }

    pub fn has(self, index: usize) -> bool {
        index < 32 && self.0 & (1 << index) != 0
    }
}

fn app_code(app: App) -> u8 {
    match app {
        App::Assistant => 0,
        App::Circle => 1,
        App::Launcher => 2,
    }
}

fn app_from_code(code: u8) -> Option<App> {
    App::ALL.into_iter().find(|a| app_code(*a) == code)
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
    /// Start the launcher, or close it if it is open (the hotkey toggles it).
    OpenLauncher,
    /// App → daemon: which shortcuts of the app another program holds. The answer is the
    /// message result ([`Taken`], see [`query`]).
    QueryShortcuts(App),
    /// App → daemon: the settings record a shortcut; let the keys through until
    /// [`Command::ResumeShortcuts`] (or half a minute).
    PauseShortcuts,
    ResumeShortcuts,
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
            Command::WorkerReady(m) => (9, m.code()),
            Command::AskAbout => (10, 0),
            Command::WorkerLeaving(m) => (11, m.code()),
            Command::OpenLauncher => (12, 0),
            Command::QueryShortcuts(a) => (14, app_code(a)),
            Command::PauseShortcuts => (15, 0),
            Command::ResumeShortcuts => (16, 0),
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
            9 => Command::WorkerReady(WorkerMode::from_code(arg)?),
            10 => Command::AskAbout,
            11 => Command::WorkerLeaving(WorkerMode::from_code(arg)?),
            12 => Command::OpenLauncher,
            14 => Command::QueryShortcuts(app_from_code(arg)?),
            15 => Command::PauseShortcuts,
            16 => Command::ResumeShortcuts,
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

/// Parses a protocol activation such as `emberwick-copilotkey://?state=Tap`.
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
    match query(target, sender, cmd)? {
        1 => Ok(()),
        _ => Err(IpcError::Rejected),
    }
}

/// Like [`send`], returning the receiver's answer (0: not handled).
pub fn query(target: HWND, sender: Option<HWND>, cmd: Command) -> Result<usize, IpcError> {
    let result = send_raw(target, sender, MAGIC, &cmd.encode())?;
    if result == 0 {
        return Err(IpcError::Rejected);
    }
    Ok(result)
}

/// Asks the assistant `text`: to the daemon, which opens the pill with it, or from
/// the daemon to the pill.
pub fn send_ask(target: HWND, sender: Option<HWND>, text: &str) -> Result<(), IpcError> {
    let mut payload = Vec::with_capacity(text.len().min(MAX_ASK_BYTES) + 1);
    payload.push(PROTOCOL_VERSION);
    payload.extend_from_slice(truncate_utf8(text, MAX_ASK_BYTES).as_bytes());
    match send_raw(target, sender, MAGIC_ASK, &payload)? {
        1 => Ok(()),
        _ => Err(IpcError::Rejected),
    }
}

fn truncate_utf8(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn send_raw(target: HWND, sender: Option<HWND>, tag: usize, payload: &[u8]) -> Result<usize, IpcError> {
    let data = COPYDATASTRUCT {
        dwData: tag,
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
    match ok.0 {
        0 => Err(IpcError::Timeout),
        _ => Ok(result),
    }
}

/// Finds the resident process and sends it `cmd`.
pub fn send_to_daemon(cmd: Command) -> Result<(), IpcError> {
    let hwnd = find_daemon().ok_or(IpcError::NotRunning)?;
    send(hwnd, None, cmd)
}

/// Decodes a received question ([`send_ask`]); `None` for anything else.
///
/// # Safety
/// `lparam` must be the `lParam` of a `WM_COPYDATA` message being handled right now.
pub unsafe fn decode_ask(lparam: LPARAM) -> Option<String> {
    let data = lparam.0 as *const COPYDATASTRUCT;
    if data.is_null() {
        return None;
    }
    // SAFETY: per the caller, `lparam` points to a COPYDATASTRUCT valid for this call.
    let data = unsafe { &*data };
    if data.dwData != MAGIC_ASK || data.lpData.is_null() || data.cbData as usize > MAX_ASK_BYTES + 1 {
        return None;
    }
    // SAFETY: the system guarantees `cbData` readable bytes at `lpData`.
    let payload = unsafe { std::slice::from_raw_parts(data.lpData as *const u8, data.cbData as usize) };
    decode_ask_payload(payload)
}

fn decode_ask_payload(payload: &[u8]) -> Option<String> {
    let [version, text @ ..] = payload else {
        return None;
    };
    if *version != PROTOCOL_VERSION {
        return None;
    }
    let text = std::str::from_utf8(text).ok()?.trim();
    (!text.is_empty()).then(|| text.to_string())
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

    const ALL: [Command; 21] = [
        Command::AskAbout,
        Command::OpenLauncher,
        Command::QueryShortcuts(App::Assistant),
        Command::QueryShortcuts(App::Circle),
        Command::QueryShortcuts(App::Launcher),
        Command::PauseShortcuts,
        Command::ResumeShortcuts,
        Command::WorkerReady(WorkerMode::Launcher),
        Command::WorkerLeaving(WorkerMode::Launcher),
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
    fn questions_travel_whole_and_never_too_long() {
        let mut p = vec![PROTOCOL_VERSION];
        p.extend_from_slice("  Wie spät ist es in Tokio? ".as_bytes());
        assert_eq!(decode_ask_payload(&p).as_deref(), Some("Wie spät ist es in Tokio?"));
        assert_eq!(decode_ask_payload(&[PROTOCOL_VERSION, b' ']), None);
        assert_eq!(decode_ask_payload(&[PROTOCOL_VERSION + 1, b'a']), None);
        assert_eq!(decode_ask_payload(&[PROTOCOL_VERSION, 0xff]), None);
        let long = "ä".repeat(MAX_ASK_BYTES);
        let cut = truncate_utf8(&long, MAX_ASK_BYTES);
        assert_eq!(cut.len(), MAX_ASK_BYTES);
        assert_eq!(truncate_utf8("aä", 2), "a");
        for t in [Taken(0), Taken(0b101), Taken(u32::MAX >> 1)] {
            assert_eq!(Taken::from_result(t.to_result()), Some(t));
        }
        assert_eq!(Taken::from_result(0), None);
        assert!(Taken(0b100).has(2) && !Taken(0b100).has(1) && !Taken(u32::MAX).has(40));
    }

    #[test]
    fn copilot_uris_parse() {
        assert_eq!(
            command_from_uri("emberwick-copilotkey://?state=Tap"),
            Some(Command::CopilotTap)
        );
        assert_eq!(
            command_from_uri("EMBERWICK-COPILOTKEY://?state=down"),
            Some(Command::CopilotHoldStart)
        );
        assert_eq!(
            command_from_uri("\"emberwick-copilotkey://?state=Up/\""),
            Some(Command::CopilotHoldStop)
        );
        assert_eq!(
            command_from_uri("emberwick-copilotkey:?foo=1&state=Tap"),
            Some(Command::CopilotTap)
        );
        assert_eq!(
            command_from_uri("emberwick-copilotkey://?state=Sideways"),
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
        let class = w!("Emberwick.Test.IpcReceiver");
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
