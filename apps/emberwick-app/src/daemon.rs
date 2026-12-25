//! The background process (`emberwick.exe`: hotkeys, the Copilot key, the tray). The
//! Start menu opens this app, so a background process that is gone (ended by Windows,
//! crashed or quit) would otherwise stay gone until the next sign-in: the app starts it
//! from its own folder when it is not running. While the app is open it also logs when
//! the background process ends, with the exit code: 0 for a quit, an NTSTATUS such as
//! `0xc0000005` for a crash, and whatever code `TerminateProcess` was given when
//! another program or Windows ended it.

use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, E_ACCESSDENIED, HANDLE};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::Threading::{
    CREATE_BREAKAWAY_FROM_JOB, GetExitCodeProcess, INFINITE, OpenMutexW, OpenProcess,
    PROCESS_CREATION_FLAGS, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE,
    SYNCHRONIZATION_SYNCHRONIZE, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId;
use windows::core::PCWSTR;

use emberwick_core::files::{self, Kind};
use emberwick_core::{app, info, ipc, paths, warn};

/// Starts the background process if it is not running and watches it while the app
/// is open.
pub fn ensure_running() {
    let pid = if mutex_exists(app::DAEMON_MUTEX_W) {
        // A process that is still starting has no window yet; it goes unwatched.
        ipc::find_daemon().and_then(window_pid)
    } else {
        paths::exe_dir().and_then(|dir| start(&dir.join(app::EXE_NAME)))
    };
    if let Some(pid) = pid {
        watch(pid);
    }
}

/// Whether the background process for these settings runs. A run with its own data
/// folder (development, tests) has none: the user's background process reads the user's
/// settings, not these, and such a run never starts or messages it.
pub fn running() -> bool {
    ours() && mutex_exists(app::DAEMON_MUTEX_W)
}

/// Whether the user's background process serves this run's settings: not in a run with
/// its own data folder.
pub fn ours() -> bool {
    !paths::data_dir_redirected()
}

/// `toast-action-id` of "Starten".
pub const START: &str = "start-background";

/// Private bytes of the background process, if Windows tells.
pub fn memory() -> Option<u64> {
    if !ours() {
        return None;
    }
    let pid = ipc::find_daemon().and_then(window_pid)?;
    // SAFETY: plain call; the handle is closed below.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?;
    let mut c = PROCESS_MEMORY_COUNTERS_EX {
        cb: size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
        ..Default::default()
    };
    // SAFETY: the counters struct is sized and owned here; the handle is ours.
    let ok = unsafe {
        let ok = GetProcessMemoryInfo(
            process,
            (&raw mut c).cast::<PROCESS_MEMORY_COUNTERS>(),
            c.cb,
        );
        let _ = CloseHandle(process);
        ok
    };
    ok.is_ok().then_some(c.PrivateUsage as u64)
}

/// "Starten": starts the background process from the app's folder, as at the app's
/// start. Whether it started; a run with its own data folder never does.
pub fn start_now() -> bool {
    if !ours() {
        info!("Eigener Datenordner: Hintergrundprozess wird nicht gestartet");
        return false;
    }
    if mutex_exists(app::DAEMON_MUTEX_W) {
        return true;
    }
    match paths::exe_dir().and_then(|dir| start(&dir.join(app::EXE_NAME))) {
        Some(pid) => {
            watch(pid);
            true
        }
        None => false,
    }
}

/// Whether the named mutex exists. The background process creates its mutex before
/// anything else, so this sees one that is still starting.
fn mutex_exists(name: PCWSTR) -> bool {
    // SAFETY: plain call; the handle is closed right away.
    match unsafe { OpenMutexW(SYNCHRONIZATION_SYNCHRONIZE, false, name) } {
        Ok(handle) => {
            // SAFETY: the handle came from OpenMutexW.
            let _ = unsafe { CloseHandle(handle) };
            true
        }
        // Only someone else's mutex can refuse us; it exists all the same.
        Err(e) => e.code() == E_ACCESSDENIED,
    }
}

fn window_pid(hwnd: windows::Win32::Foundation::HWND) -> Option<u32> {
    let mut pid = 0u32;
    // SAFETY: plain query; an invalid window yields 0.
    unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (pid != 0).then_some(pid)
}

fn start(exe: &Path) -> Option<u32> {
    // A program to start, not a file to open: only whether it is there.
    if files::probe(exe) != Some(Kind::File) {
        warn!("Hintergrundprozess läuft nicht, und {} fehlt", exe.display());
        return None;
    }
    // Out of the app's job, if it has one: the background process outlives the app.
    let started = emberwick_runtime_client::spawn_program(exe, "", CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|_| emberwick_runtime_client::spawn_program(exe, "", PROCESS_CREATION_FLAGS(0)));
    match started {
        Ok(pid) => {
            info!(
                "Hintergrundprozess lief nicht, gestartet: {} (PID {pid})",
                exe.display()
            );
            Some(pid)
        }
        Err(e) => {
            warn!(
                "Hintergrundprozess lief nicht und ließ sich nicht starten: {}: {e}",
                exe.display()
            );
            None
        }
    }
}

/// Logs when process `pid` ends, from a thread that waits for it for the rest of the
/// app's life.
fn watch(pid: u32) {
    // SAFETY: plain call; the thread below closes the handle.
    let process = match unsafe {
        OpenProcess(
            PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION,
            false,
            pid,
        )
    } {
        Ok(h) => h,
        Err(e) => {
            warn!("Hintergrundprozess (PID {pid}) lässt sich nicht beobachten: {e}");
            return;
        }
    };
    // A HANDLE is a raw pointer and not Send; the value is.
    let raw = process.0 as isize;
    let spawned = std::thread::Builder::new()
        .name("hintergrund-wache".into())
        .stack_size(64 * 1024)
        .spawn(move || {
            let process = HANDLE(raw as *mut _);
            let mut code = 0u32;
            // SAFETY: the handle is ours and closed once, after the wait.
            unsafe {
                WaitForSingleObject(process, INFINITE);
                let _ = GetExitCodeProcess(process, &mut code);
                let _ = CloseHandle(process);
            }
            if code == 0 {
                info!("Hintergrundprozess (PID {pid}) beendet, Exit-Code 0");
            } else {
                warn!("Hintergrundprozess (PID {pid}) beendet, Exit-Code {code:#010x}");
            }
        });
    if let Err(e) = spawned {
        warn!("Wache für den Hintergrundprozess startet nicht: {e}");
        // SAFETY: the thread did not take the handle.
        let _ = unsafe { CloseHandle(process) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use windows::Win32::System::Threading::CreateMutexW;
    use windows::core::HSTRING;

    #[test]
    fn a_mutex_is_seen_while_it_exists() {
        let name = HSTRING::from(format!(
            "Local\\{}.DaemonTest.{}",
            app::APP_ID,
            std::process::id()
        ));
        assert!(!mutex_exists(PCWSTR(name.as_ptr())));
        // SAFETY: plain call; the handle is closed below.
        let mutex = unsafe { CreateMutexW(None, false, &name) }.unwrap();
        assert!(mutex_exists(PCWSTR(name.as_ptr())));
        // SAFETY: the handle came from CreateMutexW.
        unsafe { CloseHandle(mutex) }.unwrap();
        assert!(!mutex_exists(PCWSTR(name.as_ptr())));
    }

    #[test]
    fn a_process_that_ends_is_logged_with_its_exit_code() {
        let dir = files::TestDir::new("app-daemon-watch");
        emberwick_core::log::init_at(dir.path(), "wache", emberwick_core::log::MAX_BYTES);
        // Stands in for the background process: runs a second, then exits with 7.
        let cmd = Path::new(r"C:\Windows\System32\cmd.exe");
        let pid = emberwick_runtime_client::spawn_program(
            cmd,
            "/c ping -n 2 127.0.0.1 >nul & exit 7",
            PROCESS_CREATION_FLAGS(0),
        )
        .unwrap();
        watch(pid);
        let expected = format!("Hintergrundprozess (PID {pid}) beendet, Exit-Code 0x00000007");
        let log = dir.join("wache.log");
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(20);
        loop {
            let text = files::read_to_string(&log).unwrap_or_default();
            if text.contains(&expected) {
                break;
            }
            assert!(std::time::Instant::now() < deadline, "{text}");
            std::thread::sleep(std::time::Duration::from_millis(50));
        }
        emberwick_core::log::stop();
        assert_eq!(window_pid(windows::Win32::Foundation::HWND::default()), None);
    }
}
