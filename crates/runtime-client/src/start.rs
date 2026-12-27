//! Finding and starting the runtime executable.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CREATE_NO_WINDOW, CreateProcessW, PROCESS_CREATION_FLAGS,
    PROCESS_INFORMATION, STARTUPINFOW,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

use emberwick_core::app;

use crate::Error;

/// The program that runs the runtime with `--runtime`, in this order:
/// `EMBERWICK_RUNTIME_EXE`; the installer's registry value
/// (`HKCU\Software\Emberwick\Runtime`, `Path`); `emberwick-runtime.exe` or
/// `emberwick.exe` next to the current program (development builds).
pub fn runtime_exe() -> Option<PathBuf> {
    if let Some(p) =
        std::env::var_os(emberwick_core::paths::ENV_RUNTIME_EXE).filter(|p| !p.is_empty())
    {
        return Some(PathBuf::from(p));
    }
    if let Some(p) = registered_exe().filter(|p| is_program(p)) {
        return Some(p);
    }
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    [app::RUNTIME_EXE_NAME, app::EXE_NAME]
        .into_iter()
        .map(|name| dir.join(name))
        .find(|p| is_program(p))
}

/// A program to start, not a file to open: only whether it is there.
fn is_program(p: &std::path::Path) -> bool {
    emberwick_core::files::probe(p) == Some(emberwick_core::files::Kind::File)
}

fn registered_exe() -> Option<PathBuf> {
    registered_path(app::RUNTIME_REG_PATH)
}

/// A path the installer recorded under `HKCU\Software\Emberwick\Runtime` (`Path`,
/// `Manager`), without surrounding quotes.
pub fn registered_path(name: &str) -> Option<PathBuf> {
    let key = HSTRING::from(app::RUNTIME_REG_KEY);
    let value = HSTRING::from(name);
    let mut len = 0u32;
    // SAFETY: size query, then a read into a buffer of that size.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &value,
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut len),
        )
        .ok()
        .ok()?;
        let mut buf = vec![0u16; (len as usize).div_ceil(2)];
        RegGetValueW(
            HKEY_CURRENT_USER,
            &key,
            &value,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut len),
        )
        .ok()
        .ok()?;
        let text = String::from_utf16_lossy(&buf);
        let text = text.trim_end_matches('\0').trim().trim_matches('"');
        (!text.is_empty()).then(|| PathBuf::from(text))
    }
}

/// Starts the runtime ([`runtime_exe`] with `--runtime`) without waiting for it.
/// A second start while one runs is harmless: the newcomer exits. It breaks away
/// from the client's job object (terminals, IDEs, Electron apps use them), so it
/// can serve other clients after this one has exited. Logged in the client's log:
/// a runtime that vanished without a word in its own log shows up here as the
/// moment the next client found it gone.
pub fn start_runtime() -> Result<(), Error> {
    let exe = runtime_exe().ok_or(Error::NotInstalled)?;
    let pid = start_runtime_at(&exe)?;
    emberwick_core::info!(
        "Laufzeit lief nicht, gestartet: {} (PID {pid})",
        exe.display()
    );
    Ok(())
}

/// Starts `exe --runtime` as [`start_runtime`] does, out of the caller's job if it may.
/// Returns the process id.
pub fn start_runtime_at(exe: &Path) -> Result<u32, Error> {
    // Breaking away fails in jobs that forbid it; then the runtime lives with
    // the client's job.
    spawn(exe, CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| spawn(exe, PROCESS_CREATION_FLAGS(0)))
        .map_err(|e| Error::Start(format!("{}: {e}", exe.display())))
}

/// `CreateProcessW` without handle inheritance: `std::process::Command` passes on
/// every inheritable handle, e.g. the client's redirected stdout, and a shell
/// waiting for that pipe would then wait for the runtime to exit.
fn spawn(exe: &Path, flags: PROCESS_CREATION_FLAGS) -> windows::core::Result<u32> {
    spawn_program(exe, app::ARG_RUNTIME, flags)
}

/// The runtime manager ("Emberwick Runtime"): the installer's registry value
/// (`HKCU\Software\Emberwick\Runtime`, `Manager`), else `emberwick-runtime-manager.exe`
/// next to the current program (development builds).
pub fn manager_exe() -> Option<PathBuf> {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(app::MANAGER_EXE_NAME)));
    registered_path(app::RUNTIME_REG_MANAGER)
        .into_iter()
        .chain(beside)
        .find(|p| is_program(p))
}

/// Opens the runtime manager with `args` (`--page ocr`, `--install stt`) without waiting;
/// a window that is open already takes the arguments over. Returns the process id;
/// without a manager the error is [`std::io::ErrorKind::NotFound`].
pub fn spawn_manager(args: &str) -> std::io::Result<u32> {
    let exe = manager_exe().ok_or_else(|| {
        std::io::Error::new(
            std::io::ErrorKind::NotFound,
            emberwick_core::tr!("nicht installiert", "not installed"),
        )
    })?;
    Ok(spawn_program(&exe, args, PROCESS_CREATION_FLAGS(0))?)
}

/// Starts `exe` with `args` without waiting and without passing on handles; its
/// working folder is its own. A console program gets no window. Returns the process id.
pub fn spawn_program(
    exe: &Path,
    args: &str,
    flags: PROCESS_CREATION_FLAGS,
) -> windows::core::Result<u32> {
    let app = HSTRING::from(exe.as_os_str());
    let mut line: Vec<u16> = format!("\"{}\" {args}", exe.display())
        .encode_utf16()
        .chain([0])
        .collect();
    let flags = flags | CREATE_NO_WINDOW;
    // Not the client's folder, which the runtime would otherwise keep in use.
    let dir = exe.parent().map(|d| HSTRING::from(d.as_os_str()));
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: valid strings, a writable command line and out-structs that live
    // for the call; the returned handles are closed right away.
    unsafe {
        CreateProcessW(
            &app,
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            None,
            dir.as_ref().map_or(PCWSTR::null(), |d| PCWSTR(d.as_ptr())),
            &startup,
            &mut info,
        )?;
        let _ = CloseHandle(info.hThread);
        let _ = CloseHandle(info.hProcess);
    }
    Ok(info.dwProcessId)
}
