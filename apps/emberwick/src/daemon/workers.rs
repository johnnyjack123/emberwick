//! Short-lived worker processes (`emberwick.exe --circle` / `--assist` / `--launcher`).
//!
//! At most one per mode. They run in a job object that kills them when the daemon
//! goes away, so nothing is orphaned; processes *they* start (the browser for Lens)
//! break away silently and are not affected.

use std::ffi::OsString;
use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND};
use windows::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
    JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};
use windows::Win32::System::Threading::{
    CREATE_SUSPENDED, CreateProcessW, GetExitCodeProcess, PROCESS_CREATION_FLAGS,
    PROCESS_INFORMATION, ResumeThread, STARTUPINFOW,
};
use windows::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, GetWindowThreadProcessId};
use windows::core::{PCWSTR, PWSTR};

use emberwick_core::app;
use emberwick_core::ipc::{self, Command, WorkerMode};
use emberwick_core::{error, info, warn};

use crate::Via;
use crate::win::OwnedHandle;

struct Worker {
    mode: WorkerMode,
    process: HANDLE,
    pid: u32,
    /// IPC window, known once the worker reported in.
    hwnd: Option<HWND>,
    /// What arrived before the worker was ready.
    pending: Vec<Delivery>,
    /// Window closed, still finishing background work: takes no more
    /// commands, and a new request starts a fresh worker next to it.
    leaving: bool,
}

/// What a worker is handed: a command, or a question for the assistant.
#[derive(Clone, Debug)]
enum Delivery {
    Cmd(Command),
    Ask(String),
}

impl Worker {
    fn deliver(&mut self, cmd: Command, daemon: HWND) {
        self.hand(Delivery::Cmd(cmd), daemon);
    }

    fn hand(&mut self, d: Delivery, daemon: HWND) {
        let Some(hwnd) = self.hwnd else {
            self.pending.push(d);
            return;
        };
        let (what, sent) = match &d {
            Delivery::Cmd(cmd) => (format!("{cmd:?}"), ipc::send(hwnd, Some(daemon), *cmd)),
            Delivery::Ask(text) => ("Frage".to_string(), ipc::send_ask(hwnd, Some(daemon), text)),
        };
        match sent {
            Ok(()) => info!("{what} an Worker {} weitergegeben", self.mode.name()),
            Err(e) => warn!("{what} an Worker {} fehlgeschlagen: {e}", self.mode.name()),
        }
    }
}

#[derive(Default)]
pub struct Workers {
    /// Created on first use, so an idle daemon that never spawned holds no job.
    job: Option<OwnedHandle>,
    running: Vec<Worker>,
}

impl Workers {
    /// Process handles to wait on.
    pub fn handles(&self) -> Vec<HANDLE> {
        self.running.iter().map(|w| w.process).collect()
    }

    /// Starts the worker for `mode`, or forwards `cmd` to it if it already runs.
    pub fn trigger(&mut self, mode: WorkerMode, cmd: Command, via: Via, daemon: HWND) {
        self.start_or_hand(mode, Delivery::Cmd(cmd), via, daemon);
    }

    /// Asks the assistant `text`: the open pill takes it, or a new one starts with it.
    pub fn ask(&mut self, text: String, daemon: HWND) {
        self.start_or_hand(WorkerMode::Assist, Delivery::Ask(text), Via::Launcher, daemon);
    }

    fn start_or_hand(&mut self, mode: WorkerMode, d: Delivery, via: Via, daemon: HWND) {
        if let Some(worker) = self.active(mode) {
            worker.hand(d, daemon);
            return;
        }
        match self.spawn(mode, via) {
            Ok(mut worker) => {
                // The worker learns what started it (OpenCircle, CopilotHoldStart,
                // AskAbout, a question, ...) as its first delivery once it reports in.
                worker.pending.push(d);
                info!(
                    "Worker {} gestartet (PID {}, via {})",
                    mode.name(),
                    worker.pid,
                    via.as_str()
                );
                self.running.push(worker);
            }
            Err(e) => error!("Worker {} konnte nicht starten: {e}", mode.name()),
        }
    }

    /// Sends `cmd` to the running worker of `mode`, if any.
    pub fn forward(&mut self, mode: WorkerMode, cmd: Command, daemon: HWND) {
        match self.active(mode) {
            Some(worker) => worker.deliver(cmd, daemon),
            None => info!("{cmd:?} verworfen, Worker {} läuft nicht mehr", mode.name()),
        }
    }

    pub fn forward_all(&mut self, cmd: Command, daemon: HWND) {
        for worker in self.running.iter_mut().filter(|w| !w.leaving) {
            worker.deliver(cmd, daemon);
        }
    }

    /// The worker of `mode` that still takes commands.
    fn active(&mut self, mode: WorkerMode) -> Option<&mut Worker> {
        self.running
            .iter_mut()
            .find(|w| w.mode == mode && !w.leaving)
    }

    /// A worker closed its window and only finishes background work.
    pub fn leaving(&mut self, mode: WorkerMode, hwnd: HWND) {
        let mut pid = 0u32;
        // SAFETY: plain query; an invalid window yields pid 0.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        match self
            .running
            .iter_mut()
            .find(|w| w.mode == mode && w.pid == pid)
        {
            Some(worker) => {
                worker.leaving = true;
                info!(
                    "Worker {} (PID {pid}) arbeitet ohne Fenster zu Ende",
                    mode.name()
                );
            }
            None => warn!(
                "Abmeldung eines unbekannten Workers ({}, PID {pid}) ignoriert",
                mode.name()
            ),
        }
    }

    /// A worker announced its IPC window; deliver what queued up meanwhile.
    pub fn on_ready(&mut self, mode: WorkerMode, hwnd: HWND, daemon: HWND) {
        let mut pid = 0u32;
        // SAFETY: plain query; an invalid window yields pid 0.
        unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
        let Some(worker) = self
            .running
            .iter_mut()
            .find(|w| w.mode == mode && w.pid == pid)
        else {
            warn!(
                "Anmeldung eines unbekannten Workers ({}, PID {pid}) ignoriert",
                mode.name()
            );
            return;
        };
        worker.hwnd = Some(hwnd);
        for d in std::mem::take(&mut worker.pending) {
            worker.hand(d, daemon);
        }
    }

    /// Removes the worker whose process handle signalled; returns its mode.
    pub fn reap(&mut self, process: HANDLE) -> Option<WorkerMode> {
        let index = self.running.iter().position(|w| w.process == process)?;
        let worker = self.running.swap_remove(index);
        let mut code = 0u32;
        // SAFETY: the process has exited; we own its handle and close it once.
        unsafe {
            let _ = GetExitCodeProcess(worker.process, &mut code);
            let _ = CloseHandle(worker.process);
        }
        info!("Worker {} beendet (Exit-Code {code})", worker.mode.name());
        Some(worker.mode)
    }

    fn job(&mut self) -> windows::core::Result<HANDLE> {
        if let Some(job) = &self.job {
            return Ok(job.0);
        }
        // SAFETY: anonymous job; the limit struct is fully initialised.
        let job = unsafe { CreateJobObjectW(None, PCWSTR::null())? };
        let job = OwnedHandle(job);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags =
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_SILENT_BREAKAWAY_OK;
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )?;
        }
        let handle = job.0;
        self.job = Some(job);
        Ok(handle)
    }

    fn spawn(&mut self, mode: WorkerMode, via: Via) -> Result<Worker, String> {
        let job = self.job().map_err(|e| format!("Job-Objekt: {e}"))?;
        let exe = std::env::current_exe().map_err(|e| format!("eigener Pfad: {e}"))?;
        // Suspended until it is in the job, so it cannot start anything outside it first.
        let pi = create_process(
            &exe,
            &[mode.arg(), app::ARG_VIA, via.as_str()],
            CREATE_SUSPENDED,
        )
        .map_err(|e| format!("CreateProcess: {e}"))?;
        // SAFETY: handles from CreateProcessW; the thread handle is closed here.
        unsafe {
            if let Err(e) = AssignProcessToJobObject(job, pi.hProcess) {
                warn!("Worker nicht im Job-Objekt: {e}");
            }
            ResumeThread(pi.hThread);
            let _ = CloseHandle(pi.hThread);
            let _ = AllowSetForegroundWindow(pi.dwProcessId);
        }
        Ok(Worker {
            mode,
            process: pi.hProcess,
            pid: pi.dwProcessId,
            hwnd: None,
            pending: Vec::new(),
            leaving: false,
        })
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        for worker in &self.running {
            // SAFETY: we own the handles; closing the job (field drop) ends the processes.
            let _ = unsafe { CloseHandle(worker.process) };
        }
    }
}

/// Starts `emberwick-app.exe` (history and settings). It is independent of the daemon and
/// handles its own single instance.
pub fn launch_client() {
    let exe = emberwick_core::paths::client_exe();
    // A program to start, not a file to open: only whether it is there.
    if emberwick_core::files::probe(&exe) != Some(emberwick_core::files::Kind::File) {
        warn!("Client-App nicht gefunden: {}", exe.display());
        return;
    }
    match create_process(&exe, &[], PROCESS_CREATION_FLAGS(0)) {
        Ok(pi) => {
            info!("Client-App gestartet (PID {})", pi.dwProcessId);
            // SAFETY: we do not track the client; close both handles.
            unsafe {
                let _ = AllowSetForegroundWindow(pi.dwProcessId);
                let _ = CloseHandle(pi.hThread);
                let _ = CloseHandle(pi.hProcess);
            }
        }
        Err(e) => error!("Client-App konnte nicht starten: {e}"),
    }
}

fn create_process(
    exe: &Path,
    args: &[&str],
    flags: PROCESS_CREATION_FLAGS,
) -> windows::core::Result<PROCESS_INFORMATION> {
    let application = emberwick_core::wide(exe);
    // The command line must be writable and starts with the quoted program path.
    let mut line = OsString::from("\"");
    line.push(exe.as_os_str());
    line.push("\"");
    for arg in args {
        line.push(" ");
        line.push(arg);
    }
    let mut line: Vec<u16> = line.encode_wide().chain(std::iter::once(0)).collect();
    let startup = STARTUPINFOW {
        cb: size_of::<STARTUPINFOW>() as u32,
        ..Default::default()
    };
    let mut pi = PROCESS_INFORMATION::default();
    // SAFETY: all buffers outlive the call; `line` is mutable as CreateProcessW requires.
    unsafe {
        CreateProcessW(
            PCWSTR(application.as_ptr()),
            Some(PWSTR(line.as_mut_ptr())),
            None,
            None,
            false,
            flags,
            None,
            PCWSTR::null(),
            &startup,
            &mut pi,
        )?;
    }
    Ok(pi)
}
