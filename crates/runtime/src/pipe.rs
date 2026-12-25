//! Named-pipe plumbing of the local AI runtime: listening instances, waited on by
//! the main loop together with its other events, and overlapped reads and writes
//! on connected instances, done by the connection threads.
//!
//! Instances are overlapped so the main loop can wait for clients and timers at
//! once. That mode belongs to the instance, so reads and writes are overlapped
//! too; separate events let a connection read and write at the same time.

use std::io;

use windows::Win32::Foundation::{
    ERROR_BROKEN_PIPE, ERROR_IO_INCOMPLETE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED,
    ERROR_PIPE_BUSY, ERROR_PIPE_CONNECTED, GENERIC_READ, GENERIC_WRITE, HANDLE, HLOCAL,
    INVALID_HANDLE_VALUE, LocalFree, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, FILE_SHARE_NONE,
    OPEN_EXISTING, PIPE_ACCESS_DUPLEX, ReadFile, SECURITY_ANONYMOUS, SECURITY_SQOS_PRESENT,
    WriteFile,
};
use windows::Win32::System::IO::{
    CancelIoEx, GetOverlappedResult, GetOverlappedResultEx, OVERLAPPED,
};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT, PeekNamedPipe,
};
use windows::Win32::System::Threading::{CreateEventW, ResetEvent, SetEvent};
use windows::core::HSTRING;

use emberwick_core::warn;

use crate::handle::OwnedHandle;

/// Advisory buffer sizes; the kernel grows them as needed.
const BUFFER_BYTES: u32 = 64 * 1024;

/// Win32 error code of a `windows` error, for matching.
pub fn win32_code(e: &windows::core::Error) -> WIN32_ERROR {
    WIN32_ERROR::from_error(e).unwrap_or(WIN32_ERROR(0))
}

fn io_error(e: windows::core::Error) -> io::Error {
    match WIN32_ERROR::from_error(&e) {
        Some(code) => io::Error::from_raw_os_error(code.0 as i32),
        None => io::Error::other(e),
    }
}

/// A security descriptor that grants the current user, and nobody else, full
/// access. Other users, services and AppContainers cannot open the pipe.
pub struct UserOnly(PSECURITY_DESCRIPTOR);

impl UserOnly {
    pub fn new() -> windows::core::Result<Self> {
        let sid = emberwick_core::user::current_sid()?;
        let sddl = HSTRING::from(sddl(&sid));
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: valid string; on success `sd` is LocalAlloc'ed and ours.
        unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                &sddl,
                SDDL_REVISION_1,
                &mut sd,
                None,
            )?;
        }
        Ok(Self(sd))
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0.0,
            bInheritHandle: false.into(),
        }
    }
}

/// Owned by the user, also when the runtime runs elevated (whose objects would
/// otherwise belong to the Administrators group): clients check the owner, and only
/// the user, or an administrator, can create an object that names the user as owner.
/// Protected DACL with a single allow entry: nothing is inherited.
fn sddl(sid: &str) -> String {
    format!("O:{sid}D:P(A;;GA;;;{sid})")
}

impl Drop for UserOnly {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

fn create_instance(
    name: &HSTRING,
    security: &UserOnly,
    first: bool,
) -> windows::core::Result<OwnedHandle> {
    let sa = security.attributes();
    let mut mode = PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED;
    if first {
        // Fails if anyone else already created the name: nobody can squat it
        // before us and read what clients send.
        mode |= FILE_FLAG_FIRST_PIPE_INSTANCE;
    }
    // SAFETY: valid name and attributes for the call.
    let handle = unsafe {
        CreateNamedPipeW(
            name,
            mode,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER_BYTES,
            BUFFER_BYTES,
            0,
            Some(&sa),
        )
    };
    if handle == INVALID_HANDLE_VALUE || handle.is_invalid() {
        return Err(windows::core::Error::from_thread());
    }
    Ok(OwnedHandle(handle))
}

/// A listening instance, waited on through [`Listener::event`]. A connected
/// instance is replaced before it is handed out, so the pipe name never
/// disappears while the runtime accepts clients. Clients that find every
/// listening instance taken get `ERROR_PIPE_BUSY` and wait (`WaitNamedPipe`,
/// which Node's `net` does too).
pub struct Listener {
    name: HSTRING,
    security: UserOnly,
    pipe: Option<OwnedHandle>,
    event: OwnedHandle,
    /// Boxed: the kernel writes to it while the connect is pending.
    ov: Box<OVERLAPPED>,
    /// `ConnectNamedPipe` found a client already connected.
    ready: bool,
}

impl Listener {
    /// `first`: no instance of ours exists yet, so the name must be free.
    pub fn new(name: &str, first: bool) -> windows::core::Result<Self> {
        // SAFETY: anonymous manual-reset event, as overlapped I/O requires.
        let event = OwnedHandle(unsafe { CreateEventW(None, true, false, None)? });
        let security = UserOnly::new()?;
        let name = HSTRING::from(name);
        let pipe = create_instance(&name, &security, first)?;
        let mut listener = Self {
            name,
            security,
            pipe: Some(pipe),
            event,
            ov: Box::default(),
            ready: false,
        };
        listener.arm()?;
        Ok(listener)
    }

    /// Signalled when a client connected (or the attempt failed); then call
    /// [`Listener::accept`].
    pub fn event(&self) -> HANDLE {
        self.event.0
    }

    /// Whether an instance waits for clients. After a failed re-arm the caller
    /// drops the listener and tries again later.
    pub fn listening(&self) -> bool {
        self.pipe.is_some()
    }

    fn arm(&mut self) -> windows::core::Result<()> {
        let Some(pipe) = &self.pipe else {
            return Ok(());
        };
        self.ready = false;
        *self.ov = OVERLAPPED {
            hEvent: self.event.0,
            ..Default::default()
        };
        // SAFETY: own event; `ov` is boxed and outlives the pending connect
        // (cancelled and awaited in `close_pipe`).
        unsafe {
            ResetEvent(self.event.0)?;
            match ConnectNamedPipe(pipe.0, Some(&mut *self.ov)) {
                Ok(()) => self.ready = true,
                Err(e) if win32_code(&e) == ERROR_IO_PENDING => {}
                Err(e) if win32_code(&e) == ERROR_PIPE_CONNECTED => self.ready = true,
                Err(e) => return Err(e),
            }
            if self.ready {
                SetEvent(self.event.0)?;
            }
        }
        Ok(())
    }

    /// The connected client after [`Listener::event`] fired, if any. A fresh
    /// instance takes its place first; if that fails, [`Listener::listening`]
    /// turns false.
    pub fn accept(&mut self) -> Option<OwnedHandle> {
        let pipe = self.pipe.as_ref()?;
        let connected = self.ready || {
            let mut n = 0u32;
            // SAFETY: `ov` belongs to the connect on `pipe`; no waiting.
            match unsafe { GetOverlappedResult(pipe.0, &*self.ov, &mut n, false) } {
                Ok(()) => true,
                Err(e) if win32_code(&e) == ERROR_IO_INCOMPLETE => return None,
                // The client gave up before we noticed; recycle the instance.
                Err(_) => false,
            }
        };
        let old = self.pipe.take();
        self.replace();
        if connected { old } else { None }
    }

    /// Creates and arms a new instance. A client may connect and leave between
    /// the two steps, hence the retries.
    fn replace(&mut self) {
        for _ in 0..3 {
            match create_instance(&self.name, &self.security, false) {
                Ok(pipe) => {
                    self.pipe = Some(pipe);
                    match self.arm() {
                        Ok(()) => return,
                        Err(e) => {
                            warn!("Laufzeit-Pipe: Warten auf Clients fehlgeschlagen: {e}");
                            self.close_pipe();
                        }
                    }
                }
                Err(e) => {
                    warn!("Laufzeit-Pipe: neue Instanz fehlgeschlagen: {e}");
                    break;
                }
            }
        }
        // SAFETY: own event; nothing is pending any more.
        let _ = unsafe { ResetEvent(self.event.0) };
    }

    /// The client on this instance once [`stop`] has taken every listening instance,
    /// unless it is the runtime itself. `plugged`: no instance listens any more, so
    /// the connect has completed or is about to.
    fn finish(mut self, plugged: bool) -> Option<OwnedHandle> {
        let pipe = self.pipe.take()?;
        let mut n = 0u32;
        // SAFETY: `ov` belongs to the connect on `pipe`. It completes in the
        // connecting thread, possibly just after the instance stopped listening,
        // hence the wait; a connect still pending after it is cancelled and awaited
        // before the handle closes.
        let connected = self.ready
            || unsafe {
                let wait = if plugged { SETTLE_MS } else { 0 };
                GetOverlappedResultEx(pipe.0, &*self.ov, &mut n, wait, false).is_ok() || {
                    let _ = CancelIoEx(pipe.0, Some(&*self.ov));
                    GetOverlappedResult(pipe.0, &*self.ov, &mut n, true).is_ok()
                }
            };
        (connected && !is_own(&pipe)).then_some(pipe)
    }

    fn close_pipe(&mut self) {
        if let Some(pipe) = self.pipe.take() {
            let mut n = 0u32;
            // SAFETY: the connect may still be pending; cancel it and wait until the
            // kernel no longer touches `ov` before the handle closes.
            unsafe {
                if CancelIoEx(pipe.0, Some(&*self.ov)).is_ok() {
                    let _ = GetOverlappedResult(pipe.0, &*self.ov, &mut n, true);
                }
            }
        }
    }
}

impl Drop for Listener {
    fn drop(&mut self) {
        self.close_pipe();
    }
}

/// How long [`Listener::finish`] waits for a connect that has taken its instance
/// but not completed yet; normally a matter of microseconds.
const SETTLE_MS: u32 = 2000;

/// Written through the runtime's own connections while it stops, to tell them from
/// clients: a client sends JSON, which never starts with a zero byte.
const OWN_MARKER: &[u8] = b"\0\0runtime stops\0\0";

/// Stops listening without losing a client; returns those that connected in the
/// meantime. Cancelling a pending connect does not stop an instance from listening:
/// a client could still connect until the handle closes and would then find the
/// pipe closed before its first answer. So the runtime first connects to its own
/// listening instances until none is left. A client that comes now gets
/// `ERROR_PIPE_BUSY` and waits (`WaitNamedPipe`), which returns once the pipe is gone
/// or listens again. Only then does it look at what each instance holds.
pub fn stop(listeners: Vec<Listener>) -> Vec<OwnedHandle> {
    let plugs = Plugs::take(&listeners);
    plugs.finish(listeners)
}

/// The runtime's own connections to its listening instances while it stops.
struct Plugs {
    handles: Vec<OwnedHandle>,
    /// No instance listens any more.
    complete: bool,
}

impl Plugs {
    fn take(listeners: &[Listener]) -> Plugs {
        let listening = listeners.iter().filter(|l| l.listening()).count();
        let mut plugs = Plugs {
            handles: Vec::new(),
            complete: false,
        };
        let Some(name) = listeners.iter().find(|l| l.listening()).map(|l| &l.name) else {
            plugs.complete = true;
            return plugs;
        };
        // One attempt more than there are instances: it has to find none left.
        for _ in 0..=listening {
            match connect_own(name) {
                Ok(handle) => plugs.handles.push(handle),
                Err(e) if win32_code(&e) == ERROR_PIPE_BUSY => {
                    plugs.complete = true;
                    return plugs;
                }
                Err(e) => {
                    warn!("Laufzeit-Pipe: eigene Instanzen nicht belegt: {e}");
                    return plugs;
                }
            }
        }
        warn!("Laufzeit-Pipe: mehr wartende Instanzen als erwartet");
        plugs
    }

    /// Hands out the clients that connected, closes the rest and then the runtime's
    /// own connections.
    fn finish(self, listeners: Vec<Listener>) -> Vec<OwnedHandle> {
        let late = listeners
            .into_iter()
            .filter_map(|l| l.finish(self.complete))
            .collect();
        drop(self.handles);
        late
    }
}

/// Connects to the runtime's own pipe and marks the connection as its own.
fn connect_own(name: &HSTRING) -> windows::core::Result<OwnedHandle> {
    // SAFETY: valid name; the handle is owned from here on.
    let handle = OwnedHandle(unsafe {
        // fsguard: allow(the runtime's own named pipe, not a file)
        CreateFileW(
            name,
            (GENERIC_READ | GENERIC_WRITE).0,
            FILE_SHARE_NONE,
            None,
            OPEN_EXISTING,
            SECURITY_SQOS_PRESENT | SECURITY_ANONYMOUS,
            None,
        )?
    });
    let mut written = 0u32;
    // A marker that does not arrive leaves the instance looking like a client that
    // has said nothing yet: it is served and ends when the handle closes.
    // SAFETY: synchronous handle; the pipe's buffer takes the few bytes at once.
    let _ = unsafe { WriteFile(handle.0, Some(OWN_MARKER), Some(&mut written), None) };
    Ok(handle)
}

/// Whether the client on this connected instance is the runtime itself.
fn is_own(pipe: &OwnedHandle) -> bool {
    let mut buf = [0u8; OWN_MARKER.len()];
    let mut read = 0u32;
    // SAFETY: the buffer outlives the call; peeking leaves the data in the pipe.
    let peeked = unsafe {
        PeekNamedPipe(
            pipe.0,
            Some(buf.as_mut_ptr().cast()),
            buf.len() as u32,
            Some(&mut read),
            None,
            None,
        )
    };
    peeked.is_ok() && buf.get(..read as usize) == Some(OWN_MARKER)
}

/// One direction of overlapped I/O on a pipe handle: its own event, so a read
/// and a write in flight at the same time do not wake each other.
pub struct Overlapped {
    ov: OVERLAPPED,
    event: OwnedHandle,
}

// SAFETY: the OVERLAPPED only holds an event handle and offsets; an operation
// never outlives the call that started it (it is waited for or cancelled before
// returning), so the struct may move to and be used from another thread.
unsafe impl Send for Overlapped {}

impl Overlapped {
    pub fn new() -> io::Result<Self> {
        // SAFETY: anonymous manual-reset event.
        let event = unsafe { CreateEventW(None, true, false, None) }.map_err(io_error)?;
        Ok(Self {
            ov: OVERLAPPED::default(),
            event: OwnedHandle(event),
        })
    }

    fn start(&mut self) -> *mut OVERLAPPED {
        self.ov = OVERLAPPED {
            hEvent: self.event.0,
            ..Default::default()
        };
        &mut self.ov
    }

    /// Waits for the operation started with `started` (the result of the
    /// `ReadFile`/`WriteFile` call) and returns the bytes transferred.
    fn finish(&mut self, pipe: HANDLE, started: windows::core::Result<()>) -> io::Result<usize> {
        if let Err(e) = started
            && win32_code(&e) != ERROR_IO_PENDING
        {
            return Err(io_error(e));
        }
        let mut n = 0u32;
        // SAFETY: `ov` belongs to the operation just started on `pipe`; waiting
        // here keeps `self` and the buffer borrowed until the kernel is done.
        unsafe { GetOverlappedResult(pipe, &self.ov, &mut n, true) }.map_err(io_error)?;
        Ok(n as usize)
    }
}

/// Reads what is available, at most `buf.len()` bytes. `Ok(0)` means the client
/// closed its end (or the read was cancelled).
pub fn read(pipe: HANDLE, buf: &mut [u8], io: &mut Overlapped) -> io::Result<usize> {
    let ov = io.start();
    // SAFETY: `buf` and `ov` stay valid until `finish` has waited for completion.
    let started = unsafe { ReadFile(pipe, Some(buf), None, Some(ov)) };
    match io.finish(pipe, started) {
        Err(e)
            if e.raw_os_error() == Some(ERROR_BROKEN_PIPE.0 as i32)
                || e.raw_os_error() == Some(ERROR_OPERATION_ABORTED.0 as i32) =>
        {
            Ok(0)
        }
        other => other,
    }
}

pub fn write_all(pipe: HANDLE, mut data: &[u8], io: &mut Overlapped) -> io::Result<()> {
    while !data.is_empty() {
        // Large writes go in pieces; the kernel copies each into its buffer.
        let chunk = &data[..data.len().min(1 << 20)];
        let ov = io.start();
        // SAFETY: `chunk` and `ov` stay valid until `finish` has waited.
        let started = unsafe { WriteFile(pipe, Some(chunk), None, Some(ov)) };
        let n = io.finish(pipe, started)?;
        if n == 0 {
            return Err(io::Error::from(io::ErrorKind::WriteZero));
        }
        data = &data[n..];
    }
    Ok(())
}

/// Wakes a blocked [`read`] on `pipe` from another thread; it returns `Ok(0)`.
pub fn cancel_io(pipe: HANDLE) {
    // SAFETY: plain call; cancelling nothing is harmless.
    let _ = unsafe { CancelIoEx(pipe, None) };
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_NO_DATA};
    use windows::Win32::Storage::FileSystem::FILE_FLAGS_AND_ATTRIBUTES;
    use windows::Win32::System::Pipes::WaitNamedPipeW;

    use super::*;

    fn test_pipe(tag: &str) -> String {
        format!(r"\\.\pipe\Emberwick.Test.{tag}.{}", std::process::id())
    }

    /// Opens the pipe as a simple client does: once, without retrying when busy.
    fn open(name: &str) -> Result<OwnedHandle, WIN32_ERROR> {
        // SAFETY: valid name; the handle is owned from here on.
        unsafe {
            // fsguard: allow(the test's named pipe, not a file)
            CreateFileW(
                &HSTRING::from(name),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_NONE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            )
        }
        .map(OwnedHandle)
        .map_err(|e| win32_code(&e))
    }

    /// Writes from a client's (synchronous) end.
    fn send(client: &OwnedHandle, data: &[u8]) -> Result<(), WIN32_ERROR> {
        let mut n = 0u32;
        // SAFETY: synchronous handle; `data` outlives the call.
        unsafe { WriteFile(client.0, Some(data), Some(&mut n), None) }.map_err(|e| win32_code(&e))
    }

    #[test]
    fn a_cancelled_connect_still_lets_a_client_in() {
        // Why stopping does not just cancel and close: the instance keeps listening,
        // and a client that comes in between finds the pipe closed before any answer
        // (what clients saw when the runtime exited at that moment).
        let name = test_pipe("Cancel");
        let mut listener = Listener::new(&name, true).unwrap();
        let pipe = listener.pipe.take().unwrap();
        let mut n = 0u32;
        // SAFETY: cancel the pending connect and wait until the kernel is done with `ov`.
        unsafe {
            CancelIoEx(pipe.0, Some(&*listener.ov)).unwrap();
            assert!(GetOverlappedResult(pipe.0, &*listener.ov, &mut n, true).is_err());
        }
        let client = open(&name).expect("the instance still listens");
        drop(pipe);
        assert_eq!(send(&client, b"{}\n"), Err(ERROR_NO_DATA));
    }

    #[test]
    fn stopping_hands_over_a_client_that_already_connected() {
        let name = test_pipe("Stop.Early");
        let listeners = vec![
            Listener::new(&name, true).unwrap(),
            Listener::new(&name, false).unwrap(),
        ];
        // Connected before the runtime decided to exit, not accepted yet.
        let client = open(&name).unwrap();
        let late = stop(listeners);
        assert_eq!(late.len(), 1, "the client, not the runtime's own connections");
        send(&client, b"{\"id\":1}\n").unwrap();
        let (mut buf, mut io) = ([0u8; 64], Overlapped::new().unwrap());
        let n = read(late[0].0, &mut buf, &mut io).unwrap();
        assert_eq!(&buf[..n], b"{\"id\":1}\n");
    }

    #[test]
    fn a_client_that_comes_while_the_runtime_stops_waits_and_finds_the_pipe_gone() {
        let name = test_pipe("Stop.Late");
        let listeners = vec![
            Listener::new(&name, true).unwrap(),
            Listener::new(&name, false).unwrap(),
        ];
        let plugs = Plugs::take(&listeners);
        assert!(plugs.complete);
        assert_eq!(open(&name).err(), Some(ERROR_PIPE_BUSY));
        let waiting = {
            let name = HSTRING::from(&name);
            std::thread::spawn(move || {
                let started = Instant::now();
                // SAFETY: plain call with a valid string.
                let free = unsafe { WaitNamedPipeW(&name, 10_000) }.as_bool();
                (free, windows::core::Error::from_thread(), started.elapsed())
            })
        };
        // Let the client wait before the pipe goes.
        std::thread::sleep(Duration::from_millis(100));
        assert!(plugs.finish(listeners).is_empty());
        let (free, error, waited) = waiting.join().unwrap();
        assert!(!free);
        assert_eq!(win32_code(&error), ERROR_FILE_NOT_FOUND);
        assert!(waited < Duration::from_secs(5), "{waited:?}");
        // From here on a client starts the next runtime.
        assert_eq!(open(&name).err(), Some(ERROR_FILE_NOT_FOUND));
    }

    #[test]
    fn the_descriptor_names_the_user_as_owner_and_only_grants_them() {
        assert_eq!(
            sddl("S-1-5-21-1-2-3-1001"),
            "O:S-1-5-21-1-2-3-1001D:P(A;;GA;;;S-1-5-21-1-2-3-1001)"
        );
    }

    #[test]
    fn clients_accept_the_pipe_and_nobody_takes_over_its_name() {
        let name = format!(r"\\.\pipe\Emberwick.Test.Owner.{}", std::process::id());
        let _listener = Listener::new(&name, true).unwrap();
        assert!(Listener::new(&name, true).is_err());
        // The client checks that the user owns the pipe.
        let client = emberwick_runtime_client::Client::connect_to(&name, Duration::from_secs(2));
        assert!(client.is_ok(), "{:?}", client.err());
    }
}
