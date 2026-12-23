//! Finding and starting the runtime executable.

use std::path::{Path, PathBuf};

use windows::Win32::Foundation::CloseHandle;
use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, CreateProcessW, PROCESS_CREATION_FLAGS, PROCESS_INFORMATION,
    STARTUPINFOW,
};
use windows::core::{HSTRING, PCWSTR, PWSTR};

use pilotlight_core::app;

use crate::Error;

/// The program that runs the runtime with `--runtime`, in this order:
/// `PILOTLIGHT_RUNTIME_EXE`; the installer's registry value
/// (`HKCU\Software\Pilotlight\Runtime`, `Path`); `pilotlight-runtime.exe` or
/// `pilotlight.exe` next to the current program (development builds).
pub fn runtime_exe() -> Option<PathBuf> {
    if let Some(p) =
        std::env::var_os(pilotlight_core::paths::ENV_RUNTIME_EXE).filter(|p| !p.is_empty())
    {
        return Some(PathBuf::from(p));
    }
    if let Some(p) = registered_exe().filter(|p| p.is_file()) {
        return Some(p);
    }
    let dir = std::env::current_exe().ok()?.parent()?.to_path_buf();
    [app::RUNTIME_EXE_NAME, app::EXE_NAME]
        .into_iter()
        .map(|name| dir.join(name))
        .find(|p| p.is_file())
}

fn registered_exe() -> Option<PathBuf> {
    let key = HSTRING::from(app::RUNTIME_REG_KEY);
    let value = HSTRING::from(app::RUNTIME_REG_PATH);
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
/// can serve other clients after this one has exited.
pub fn start_runtime() -> Result<(), Error> {
    let exe = runtime_exe().ok_or(Error::NotInstalled)?;
    // Breaking away fails in jobs that forbid it; then the runtime lives with
    // the client's job.
    spawn(&exe, CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| spawn(&exe, PROCESS_CREATION_FLAGS(0)))
        .map_err(|e| Error::Start(format!("{}: {e}", exe.display())))
}

/// `CreateProcessW` without handle inheritance: `std::process::Command` passes on
/// every inheritable handle, e.g. the client's redirected stdout, and a shell
/// waiting for that pipe would then wait for the runtime to exit.
fn spawn(exe: &Path, flags: PROCESS_CREATION_FLAGS) -> windows::core::Result<()> {
    let app = HSTRING::from(exe.as_os_str());
    let mut line: Vec<u16> = format!("\"{}\" {}", exe.display(), app::ARG_RUNTIME)
        .encode_utf16()
        .chain([0])
        .collect();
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
    Ok(())
}
