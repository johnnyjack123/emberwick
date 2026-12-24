//! Blocking client: one request at a time, notifications collected on the way.

use std::collections::VecDeque;
use std::fmt;
#[allow(clippy::disallowed_types)]
// fsguard: allow(opens the runtime's named pipe, not a file)
use std::fs::{File, OpenOptions};
use std::io::{Read, Write};
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::Pipes::{PeekNamedPipe, WaitNamedPipeW};
use windows::core::HSTRING;

use crate::protocol::{Frame, LineBuffer, MAX_MESSAGE_BYTES, PROTOCOL_VERSION, method};

const ERROR_FILE_NOT_FOUND: i32 = 2;
/// A cold start of the runtime takes well under a second; this leaves room for
/// a busy machine and for an exiting instance to hand over.
const START_TIMEOUT: Duration = Duration::from_secs(15);
/// Start again if the pipe has not appeared after this long (the first start may
/// have met an instance that was about to exit).
const RESTART_AFTER: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(25);
const ERROR_PIPE_BUSY: i32 = 231;
/// `SECURITY_IDENTIFICATION`: whoever owns the pipe may learn who we are, but
/// cannot act as us. Guards against a program that squats the pipe name.
const SECURITY_IDENTIFICATION: u32 = 0x0001_0000;

/// A message the runtime sent without being asked, e.g. `stt.segment`.
#[derive(Debug, Clone, PartialEq)]
pub struct Notification {
    pub method: String,
    pub params: Value,
}

#[derive(Debug)]
pub enum Error {
    /// Nothing listens on the pipe, and the runtime did not come up in time (or
    /// was not to be started).
    NotRunning {
        pipe: String,
    },
    /// No runtime executable found: neither installed nor next to this program.
    NotInstalled,
    /// The runtime executable could not be started.
    Start(String),
    /// Every instance of the pipe stayed busy until the timeout.
    Busy {
        pipe: String,
    },
    /// The pipe does not belong to this user: another program took the name first.
    Foreign {
        pipe: String,
    },
    Io(std::io::Error),
    /// The runtime answered with a JSON-RPC error.
    Rpc {
        code: i64,
        message: String,
        data: Option<Value>,
    },
    /// The runtime sent something that is not JSON-RPC, or hung up.
    Protocol(String),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        use emberwick_core::tr;
        let text = match self {
            Error::NotRunning { pipe } => tr!(
                "Die lokale KI-Laufzeit ist nicht erreichbar ({pipe}); sie ließ sich nicht rechtzeitig starten.",
                "The local AI runtime can't be reached ({pipe}); it didn't start in time.",
                pipe = pipe
            ),
            Error::NotInstalled => tr!(
                "Die lokale KI-Laufzeit ist nicht installiert. Bitte {name} installieren.",
                "The local AI runtime isn't installed. Please install {name}.",
                name = emberwick_core::app::DISPLAY_NAME
            ),
            Error::Start(detail) => tr!(
                "Die lokale KI-Laufzeit startet nicht: {detail}",
                "The local AI runtime doesn't start: {detail}",
                detail = detail
            ),
            Error::Busy { pipe } => tr!(
                "Die lokale KI-Laufzeit ist ausgelastet ({pipe}).",
                "The local AI runtime is busy ({pipe}).",
                pipe = pipe
            ),
            Error::Foreign { pipe } => tr!(
                "Ein fremdes Programm belegt den Namen der lokalen KI-Laufzeit ({pipe}); keine Verbindung.",
                "Another program holds the name of the local AI runtime ({pipe}); not connecting.",
                pipe = pipe
            ),
            Error::Io(e) => tr!(
                "Verbindung zur lokalen KI-Laufzeit gestört: {e}",
                "Connection to the local AI runtime failed: {e}",
                e = e
            ),
            Error::Rpc { code, message, .. } => tr!(
                "{message} (Code {code})",
                "{message} (code {code})",
                message = message,
                code = code
            ),
            Error::Protocol(detail) => tr!(
                "Unerwartete Antwort der lokalen KI-Laufzeit: {detail}",
                "Unexpected response from the local AI runtime: {detail}",
                detail = detail
            ),
        };
        f.write_str(&text)
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(e: std::io::Error) -> Self {
        Error::Io(e)
    }
}

/// Refuses a pipe that this user does not own. The runtime names the user as its
/// owner (also when it runs elevated), which nobody but the user or an administrator
/// can do; a program of another user that took the name first would otherwise read
/// what this client sends. The name protects nothing: anyone can compute it.
fn check_owner(pipe: &File, name: &str) -> Result<(), Error> {
    let handle = HANDLE(pipe.as_raw_handle());
    let owner = emberwick_core::user::owner_sid(handle).map_err(std::io::Error::other)?;
    let me = emberwick_core::user::current_sid().map_err(std::io::Error::other)?;
    if owner.eq_ignore_ascii_case(&me) {
        return Ok(());
    }
    emberwick_core::warn!("Pipe {name} gehört {owner}, nicht diesem Benutzer: keine Verbindung");
    Err(Error::Foreign { pipe: name.into() })
}

pub struct Client {
    pipe: File,
    lines: LineBuffer,
    /// Complete lines received but not handled yet.
    inbox: VecDeque<Vec<u8>>,
    notifications: VecDeque<Notification>,
    next_id: u64,
    read_buf: Vec<u8>,
}

impl Client {
    /// Connects to the runtime of this user (`\\.\pipe\Emberwick.Runtime.<hash>`,
    /// [`emberwick_core::paths::runtime_pipe`], or `EMBERWICK_RUNTIME_PIPE`) and starts it
    /// first if it is not running ([`crate::start_runtime`]).
    pub fn connect() -> Result<Client, Error> {
        Self::connect_or_start(
            &emberwick_core::paths::runtime_pipe(),
            START_TIMEOUT,
            &mut crate::start_runtime,
        )
    }

    /// Connects to `pipe` (a full `\\.\pipe\…` path) without starting anything,
    /// waiting up to `timeout` while all of its instances are busy.
    pub fn connect_to(pipe: &str, timeout: Duration) -> Result<Client, Error> {
        Self::connect_or_start(pipe, timeout, &mut || {
            Err(Error::NotRunning { pipe: pipe.into() })
        })
    }

    /// Connects to `pipe`; while it does not exist, calls `start` (again after a
    /// few seconds if the pipe still does not show up) until `timeout`. Refuses a
    /// pipe that this user does not own ([`Error::Foreign`]).
    pub fn connect_or_start(
        pipe: &str,
        timeout: Duration,
        start: &mut dyn FnMut() -> Result<(), Error>,
    ) -> Result<Client, Error> {
        let deadline = Instant::now() + timeout;
        let mut started: Option<Instant> = None;
        loop {
            // A named pipe, not a file: outside what the guard is for.
            #[allow(clippy::disallowed_methods, clippy::disallowed_types)]
            // fsguard: allow(the runtime's named pipe, not a file)
            let opened = OpenOptions::new()
                .read(true)
                .write(true)
                .security_qos_flags(SECURITY_IDENTIFICATION)
                .open(pipe);
            let left = deadline.saturating_duration_since(Instant::now());
            match opened {
                Ok(file) => {
                    check_owner(&file, pipe)?;
                    return Ok(Client {
                        pipe: file,
                        lines: LineBuffer::new(MAX_MESSAGE_BYTES),
                        inbox: VecDeque::new(),
                        notifications: VecDeque::new(),
                        next_id: 1,
                        read_buf: vec![0; 64 * 1024],
                    });
                }
                // Not running, or an idle runtime just stopped accepting: start
                // one. A runtime that is still exiting hands over to it.
                Err(e) if e.raw_os_error() == Some(ERROR_FILE_NOT_FOUND) => {
                    if started.is_none_or(|t| t.elapsed() >= RESTART_AFTER) {
                        start()?;
                        started = Some(Instant::now());
                    }
                    if left.is_zero() {
                        return Err(Error::NotRunning { pipe: pipe.into() });
                    }
                    std::thread::sleep(POLL.min(left));
                }
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY) => {
                    if left.is_zero() {
                        return Err(Error::Busy { pipe: pipe.into() });
                    }
                    // Returns once an instance is free (or the pipe vanished); the
                    // next open attempt tells which.
                    // SAFETY: plain call with a valid string.
                    let _ = unsafe {
                        WaitNamedPipeW(
                            &HSTRING::from(pipe),
                            left.as_millis().clamp(1, u32::MAX as u128) as u32,
                        )
                    };
                }
                Err(e) => return Err(Error::Io(e)),
            }
        }
    }

    /// Introduces this client; the result names the runtime's version, protocol
    /// and services.
    pub fn hello(&mut self, client_name: &str) -> Result<Value, Error> {
        self.call(
            method::HELLO,
            json!({
                "client": client_name,
                "version": env!("CARGO_PKG_VERSION"),
                "protocol": PROTOCOL_VERSION,
            }),
        )
    }

    /// Calls `method` and waits for its result. Notifications that arrive meanwhile
    /// are kept for [`Client::take_notifications`].
    pub fn call(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        let mut seen = Vec::new();
        let result = self.call_with(method, params, &mut |n| seen.push(n));
        self.notifications.extend(seen);
        result
    }

    /// Like [`Client::call`], with notifications handed to `on_notification` as
    /// they arrive (e.g. `stt.segment` during a long transcription).
    pub fn call_with(
        &mut self,
        method: &str,
        params: Value,
        on_notification: &mut dyn FnMut(Notification),
    ) -> Result<Value, Error> {
        let id = self.next_id;
        self.next_id += 1;
        let mut line = serde_json::to_vec(&json!({
            "jsonrpc": "2.0",
            "id": id,
            "method": method,
            "params": params,
        }))
        .map_err(|e| Error::Protocol(e.to_string()))?;
        line.push(b'\n');
        self.pipe.write_all(&line)?;
        loop {
            let message = self.next_message()?;
            if let Some(name) = message.get("method").and_then(Value::as_str) {
                if message.get("id").is_none() {
                    on_notification(Notification {
                        method: name.to_string(),
                        params: message.get("params").cloned().unwrap_or(Value::Null),
                    });
                }
                continue;
            }
            // `null` answers a message the runtime could not even parse: ours.
            let reply_id = message.get("id");
            if reply_id != Some(&json!(id)) && reply_id != Some(&Value::Null) {
                continue;
            }
            if let Some(err) = message.get("error") {
                return Err(Error::Rpc {
                    code: err.get("code").and_then(Value::as_i64).unwrap_or(0),
                    message: err
                        .get("message")
                        .and_then(Value::as_str)
                        .unwrap_or("unbekannter Fehler")
                        .to_string(),
                    data: err.get("data").cloned(),
                });
            }
            return message
                .get("result")
                .cloned()
                .ok_or_else(|| Error::Protocol("Antwort ohne „result“".into()));
        }
    }

    /// Notifications received during earlier calls, oldest first.
    /// Blocks until the runtime sends a notification (a subscription's `wakeword.detected`)
    /// and returns it; those that arrived during earlier calls come first. Replies are
    /// skipped: call it only while no call of this client is waiting.
    pub fn wait_notification(&mut self) -> Result<Notification, Error> {
        if let Some(n) = self.notifications.pop_front() {
            return Ok(n);
        }
        loop {
            let message = self.next_message()?;
            if message.get("id").is_some() {
                continue;
            }
            if let Some(name) = message.get("method").and_then(Value::as_str) {
                return Ok(Notification {
                    method: name.to_string(),
                    params: message.get("params").cloned().unwrap_or(Value::Null),
                });
            }
        }
    }

    pub fn take_notifications(&mut self) -> Vec<Notification> {
        self.notifications.drain(..).collect()
    }

    /// Notifications that have arrived by now, without waiting: reads only what the pipe
    /// already holds (for a client that also has other things to do, e.g. one that
    /// follows `tts.done` while it appends text). Call it only while no call is waiting.
    pub fn poll_notifications(&mut self) -> Result<Vec<Notification>, Error> {
        loop {
            let mut available = 0u32;
            // SAFETY: the handle is the open pipe; only the byte count is written.
            unsafe {
                PeekNamedPipe(
                    HANDLE(self.pipe.as_raw_handle()),
                    None,
                    0,
                    None,
                    Some(&mut available),
                    None,
                )
            }
            .map_err(|e| Error::Io(std::io::Error::from_raw_os_error(e.code().0)))?;
            if available == 0 {
                break;
            }
            let want = (available as usize).min(self.read_buf.len());
            let n = self.pipe.read(&mut self.read_buf[..want])?;
            if n == 0 {
                return Err(Error::Protocol("Verbindung wurde beendet".into()));
            }
            let (lines, inbox) = (&mut self.lines, &mut self.inbox);
            let mut too_large = false;
            lines.push(&self.read_buf[..n], |frame| match frame {
                Frame::Line(l) => inbox.push_back(l.to_vec()),
                Frame::TooLarge => too_large = true,
            });
            if too_large {
                return Err(Error::Protocol("Antwort zu groß".into()));
            }
        }
        while let Some(line) = self.inbox.pop_front() {
            let message: Value =
                serde_json::from_slice(&line).map_err(|e| Error::Protocol(e.to_string()))?;
            // Replies of calls that gave up waiting are of no use any more.
            if message.get("id").is_some() {
                continue;
            }
            if let Some(name) = message.get("method").and_then(Value::as_str) {
                self.notifications.push_back(Notification {
                    method: name.to_string(),
                    params: message.get("params").cloned().unwrap_or(Value::Null),
                });
            }
        }
        Ok(self.take_notifications())
    }

    /// `embed.texts` as `f32` vectors of unit length. `query` selects the query
    /// prefix of the model instead of the document one.
    pub fn embed(&mut self, texts: &[&str], query: bool) -> Result<Vec<Vec<f32>>, Error> {
        let r = self.call(
            method::EMBED_TEXTS,
            json!({
                "texts": texts,
                "kind": if query { "query" } else { "document" },
                "format": "f32",
            }),
        )?;
        let vectors = r["vectors"].as_array().ok_or_else(|| {
            Error::Protocol(format!("embed.texts ohne Vektoren: {r}"))
        })?;
        Ok(vectors
            .iter()
            .map(|v| {
                v.as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|x| x.as_f64().map(|x| x as f32))
                    .collect()
            })
            .collect())
    }

    /// `index.add_folder`: shares a folder with this program for the semantic search.
    /// The first time, the user is asked; the call waits for the answer (up to two
    /// minutes).
    pub fn add_folder(&mut self, folder: &std::path::Path) -> Result<Value, Error> {
        self.allow_foreground();
        self.call(method::INDEX_ADD_FOLDER, json!({ "path": folder }))
    }

    /// Lets the runtime bring the consent dialog it starts to the front. Windows only
    /// lets the program the user is working in hand the foreground on; without this the
    /// dialog may open behind it and only flash in the taskbar.
    fn allow_foreground(&self) {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::Pipes::GetNamedPipeServerProcessId;
        use windows::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow;
        let mut pid = 0u32;
        // SAFETY: the pipe handle stays open for the call; both calls only take values.
        unsafe {
            if GetNamedPipeServerProcessId(HANDLE(self.pipe.as_raw_handle()), &mut pid).is_ok()
                && pid != 0
            {
                // Fails when this program is not in the foreground itself; then nothing
                // can be handed on anyway.
                let _ = AllowSetForegroundWindow(pid);
            }
        }
    }

    /// `index.search` over this program's folders; `options` adds `mode`, `k`,
    /// `folder`, `path_prefix` and the other parameters of the method.
    pub fn search(&mut self, query: &str, options: Value) -> Result<Value, Error> {
        let mut params = match options {
            Value::Object(map) => map,
            _ => serde_json::Map::new(),
        };
        params.insert("query".into(), json!(query));
        self.call(method::INDEX_SEARCH, Value::Object(params))
    }

    fn next_message(&mut self) -> Result<Value, Error> {
        loop {
            if let Some(line) = self.inbox.pop_front() {
                return serde_json::from_slice(&line).map_err(|e| Error::Protocol(e.to_string()));
            }
            let n = self.pipe.read(&mut self.read_buf)?;
            if n == 0 {
                return Err(Error::Protocol("Verbindung wurde beendet".into()));
            }
            let (lines, inbox) = (&mut self.lines, &mut self.inbox);
            let mut too_large = false;
            lines.push(&self.read_buf[..n], |frame| match frame {
                Frame::Line(l) => inbox.push_back(l.to_vec()),
                Frame::TooLarge => too_large = true,
            });
            if too_large {
                return Err(Error::Protocol("Antwort zu groß".into()));
            }
        }
    }
}
