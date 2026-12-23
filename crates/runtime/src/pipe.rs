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
    ERROR_PIPE_CONNECTED, HANDLE, HLOCAL, INVALID_HANDLE_VALUE, LocalFree, WIN32_ERROR,
};
use windows::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
};
use windows::Win32::Security::{
    GetTokenInformation, PSECURITY_DESCRIPTOR, SECURITY_ATTRIBUTES, TOKEN_QUERY, TOKEN_USER,
    TokenUser,
};
use windows::Win32::Storage::FileSystem::{
    FILE_FLAG_FIRST_PIPE_INSTANCE, FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile,
};
use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult, OVERLAPPED};
use windows::Win32::System::Pipes::{
    ConnectNamedPipe, CreateNamedPipeW, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS,
    PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT,
};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcess, OpenProcessToken, ResetEvent, SetEvent,
};
use windows::core::{HSTRING, PWSTR};

use pilotlight_core::warn;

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
        let sid = current_user_sid()?;
        // Protected DACL with a single allow entry: nothing is inherited.
        let sddl = HSTRING::from(format!("D:P(A;;GA;;;{sid})"));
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

impl Drop for UserOnly {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptorToSecurityDescriptorW.
        unsafe { LocalFree(Some(HLOCAL(self.0.0))) };
    }
}

fn current_user_sid() -> windows::core::Result<String> {
    let mut token = HANDLE::default();
    // SAFETY: own process; the token handle is closed by `OwnedHandle`.
    unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token)? };
    let token = OwnedHandle(token);
    let mut len = 0u32;
    // SAFETY: the first call only reports the size.
    let _ = unsafe { GetTokenInformation(token.0, TokenUser, None, 0, &mut len) };
    // u64 elements: TOKEN_USER holds pointers and must be aligned.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    // SAFETY: `buf` holds `len` bytes.
    unsafe {
        GetTokenInformation(
            token.0,
            TokenUser,
            Some(buf.as_mut_ptr().cast()),
            len,
            &mut len,
        )?;
        let user = &*(buf.as_ptr() as *const TOKEN_USER);
        let mut text = PWSTR::null();
        ConvertSidToStringSidW(user.User.Sid, &mut text)?;
        let sid = text.to_string().unwrap_or_default();
        LocalFree(Some(HLOCAL(text.0.cast())));
        Ok(sid)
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

    /// Stops listening. A client that connected in the meantime is returned
    /// instead of being cut off.
    pub fn stop(mut self) -> Option<OwnedHandle> {
        let pipe = self.pipe.take()?;
        if self.ready {
            return Some(pipe);
        }
        let mut n = 0u32;
        // SAFETY: cancel the pending connect and wait until the kernel is done
        // with `ov`; success means it completed (a client) before the cancel.
        unsafe {
            let _ = CancelIoEx(pipe.0, Some(&*self.ov));
            GetOverlappedResult(pipe.0, &*self.ov, &mut n, true)
                .is_ok()
                .then_some(pipe)
        }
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
