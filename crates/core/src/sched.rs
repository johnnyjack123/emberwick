//! The scheduled task that keeps the semantic search indexes current: every 15
//! minutes, only on mains power, it runs the runtime with `--index-sync`.
//!
//! Registered through the Task Scheduler's COM interface (no `schtasks` command
//! lines), as the signed-in user with a limited token, so it needs no password and
//! no admin rights. The runtime registers it with the first indexed folder and
//! removes it with the last; the setup removes it on uninstall.

use std::path::Path;

use windows::Win32::Foundation::{RPC_E_CHANGED_MODE, VARIANT_FALSE, VARIANT_TRUE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::System::TaskScheduler::{
    IExecAction, ITaskFolder, ITaskService, TASK_ACTION_EXEC, TASK_CREATE_OR_UPDATE,
    TASK_INSTANCES_IGNORE_NEW, TASK_LOGON_INTERACTIVE_TOKEN, TASK_RUNLEVEL_LUA, TASK_TRIGGER_TIME,
    TaskScheduler,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{BSTR, Interface};

use crate::app;

/// What to register.
pub struct TaskSpec<'a> {
    /// Task Scheduler folder, e.g. `\Emberwick`; created if missing.
    pub folder: &'a str,
    pub name: &'a str,
    pub exe: &'a Path,
    pub args: &'a str,
    pub every_minutes: u32,
    pub description: &'a str,
}

/// The index task of the current user: folder and name (the SID keeps the tasks of
/// several users on one machine apart).
pub fn index_task() -> (String, String) {
    let sid = crate::user::current_sid().unwrap_or_default();
    let name = if sid.is_empty() {
        app::INDEX_TASK_NAME.to_string()
    } else {
        format!("{} {sid}", app::INDEX_TASK_NAME)
    };
    (app::INDEX_TASK_FOLDER.to_string(), name)
}

/// COM on this thread for as long as it lives.
struct Com(bool);

impl Com {
    fn init() -> Result<Com, String> {
        // SAFETY: plain call; balanced by CoUninitialize in drop when it succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr == RPC_E_CHANGED_MODE {
            // Already initialised as an STA on this thread: usable as it is.
            return Ok(Com(false));
        }
        hr.ok().map_err(|e| e.message())?;
        Ok(Com(true))
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx of `init`.
            unsafe { CoUninitialize() };
        }
    }
}

fn service() -> Result<ITaskService, String> {
    // SAFETY: COM is initialised by the caller; the empty variants mean "this
    // machine, the current user".
    unsafe {
        let s: ITaskService =
            CoCreateInstance(&TaskScheduler, None, CLSCTX_INPROC_SERVER).map_err(|e| e.message())?;
        let none = VARIANT::default();
        s.Connect(&none, &none, &none, &none)
            .map_err(|e| e.message())?;
        Ok(s)
    }
}

fn folder(s: &ITaskService, path: &str, create: bool) -> Result<Option<ITaskFolder>, String> {
    // SAFETY: plain COM calls with owned BSTRs.
    unsafe {
        if let Ok(f) = s.GetFolder(&BSTR::from(path)) {
            return Ok(Some(f));
        }
        if !create {
            return Ok(None);
        }
        let root = s.GetFolder(&BSTR::from("\\")).map_err(|e| e.message())?;
        let name = path.trim_start_matches('\\');
        root.CreateFolder(&BSTR::from(name), &VARIANT::default())
            .map(Some)
            .map_err(|e| e.message())
    }
}

/// The time the repetition starts from, in the Task Scheduler's format (local time).
fn start_boundary() -> String {
    let t = crate::time::LocalTime::now();
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}",
        t.year, t.month, t.day, t.hour, t.minute, t.second
    )
}

/// Creates or updates the task.
pub fn register(spec: &TaskSpec<'_>) -> Result<(), String> {
    let _com = Com::init()?;
    let s = service()?;
    let f = folder(&s, spec.folder, true)?.ok_or("Aufgabenordner fehlt")?;
    let e = |e: windows::core::Error| e.message();
    // SAFETY: COM calls on interfaces obtained above; strings are owned BSTRs.
    unsafe {
        let def = s.NewTask(0).map_err(e)?;
        let info = def.RegistrationInfo().map_err(e)?;
        info.SetDescription(&BSTR::from(spec.description)).map_err(e)?;
        info.SetAuthor(&BSTR::from(app::RUNTIME_DISPLAY_NAME)).map_err(e)?;

        let settings = def.Settings().map_err(e)?;
        // Only on mains power: building an index costs minutes of CPU. A run that
        // is stopped by unplugging resumes next time.
        settings.SetDisallowStartIfOnBatteries(VARIANT_TRUE).map_err(e)?;
        settings.SetStopIfGoingOnBatteries(VARIANT_TRUE).map_err(e)?;
        // Missed runs (machine off or asleep) happen when it is back.
        settings.SetStartWhenAvailable(VARIANT_TRUE).map_err(e)?;
        settings.SetMultipleInstances(TASK_INSTANCES_IGNORE_NEW).map_err(e)?;
        // The program only hands the work to the runtime and exits.
        settings.SetExecutionTimeLimit(&BSTR::from("PT5M")).map_err(e)?;
        settings.SetHidden(VARIANT_FALSE).map_err(e)?;

        let trigger = def.Triggers().map_err(e)?.Create(TASK_TRIGGER_TIME).map_err(e)?;
        trigger.SetStartBoundary(&BSTR::from(start_boundary())).map_err(e)?;
        let every = format!("PT{}M", spec.every_minutes.max(1));
        trigger.Repetition().map_err(e)?.SetInterval(&BSTR::from(every)).map_err(e)?;

        let action: IExecAction = def
            .Actions()
            .map_err(e)?
            .Create(TASK_ACTION_EXEC)
            .map_err(e)?
            .cast()
            .map_err(e)?;
        action.SetPath(&BSTR::from(spec.exe.to_string_lossy().as_ref())).map_err(e)?;
        action.SetArguments(&BSTR::from(spec.args)).map_err(e)?;

        let principal = def.Principal().map_err(e)?;
        principal.SetLogonType(TASK_LOGON_INTERACTIVE_TOKEN).map_err(e)?;
        principal.SetRunLevel(TASK_RUNLEVEL_LUA).map_err(e)?;

        let none = VARIANT::default();
        f.RegisterTaskDefinition(
            &BSTR::from(spec.name),
            &def,
            TASK_CREATE_OR_UPDATE.0,
            &none,
            &none,
            TASK_LOGON_INTERACTIVE_TOKEN,
            &none,
        )
        .map_err(e)?;
    }
    Ok(())
}

/// Whether the task exists.
pub fn exists(folder_path: &str, name: &str) -> Result<bool, String> {
    let _com = Com::init()?;
    let s = service()?;
    let Some(f) = folder(&s, folder_path, false)? else {
        return Ok(false);
    };
    // SAFETY: plain COM call.
    Ok(unsafe { f.GetTask(&BSTR::from(name)) }.is_ok())
}

/// Removes the task, and its folder once that is empty. `Ok(false)` if there was none.
pub fn unregister(folder_path: &str, name: &str) -> Result<bool, String> {
    let _com = Com::init()?;
    let s = service()?;
    let Some(f) = folder(&s, folder_path, false)? else {
        return Ok(false);
    };
    // SAFETY: plain COM calls with owned BSTRs.
    unsafe {
        let removed = f.GetTask(&BSTR::from(name)).is_ok();
        if removed {
            f.DeleteTask(&BSTR::from(name), 0)
                .map_err(|e| e.message())?;
        }
        // Hidden tasks count too (flag 1); the folder stays while anything is in it.
        let empty = f.GetTasks(1).and_then(|t| t.Count()).is_ok_and(|n| n == 0)
            && f.GetFolders(0).and_then(|c| c.Count()).is_ok_and(|n| n == 0);
        if empty && let Ok(root) = s.GetFolder(&BSTR::from("\\")) {
            let _ = root.DeleteFolder(&BSTR::from(folder_path.trim_start_matches('\\')), 0);
        }
        Ok(removed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_task_name_carries_the_user() {
        let (folder, name) = index_task();
        assert_eq!(folder, r"\Emberwick");
        assert!(name.starts_with("Index Sync S-1-5-"), "{name}");
        assert_eq!(start_boundary().len(), 19);
    }

    /// Registers a real task in a folder of its own and removes both again. Ignored:
    /// it changes the Task Scheduler of the machine it runs on (briefly).
    #[test]
    #[ignore]
    fn registers_and_removes_a_real_task() {
        let folder = format!(r"\EmberwickTest{}", std::process::id());
        let name = "Index Sync Test";
        let exe = std::env::current_exe().unwrap();
        let spec = TaskSpec {
            folder: &folder,
            name,
            exe: &exe,
            args: "--index-sync",
            every_minutes: 15,
            description: "Test, wird sofort wieder gelöscht",
        };
        let result = std::panic::catch_unwind(|| {
            assert!(!exists(&folder, name).unwrap());
            register(&spec).unwrap();
            assert!(exists(&folder, name).unwrap());
            let xml = task_xml(&folder, name);
            for part in [
                "<DisallowStartIfOnBatteries>true</DisallowStartIfOnBatteries>",
                "<StopIfGoingOnBatteries>true</StopIfGoingOnBatteries>",
                "<Interval>PT15M</Interval>",
                "<StartWhenAvailable>true</StartWhenAvailable>",
                "<MultipleInstancesPolicy>IgnoreNew</MultipleInstancesPolicy>",
                "<LogonType>InteractiveToken</LogonType>",
                "<Arguments>--index-sync</Arguments>",
            ] {
                assert!(xml.contains(part), "{part} fehlt in\n{xml}");
            }
            assert!(!xml.contains("HighestAvailable"), "no elevation");
            // Registering again updates, it does not fail or duplicate.
            register(&spec).unwrap();
        });
        // Clean up whatever happened above.
        let removed = unregister(&folder, name);
        result.unwrap();
        assert!(removed.unwrap());
        assert!(!exists(&folder, name).unwrap());
        assert!(!unregister(&folder, name).unwrap());
        let _com = Com::init().unwrap();
        assert!(
            folder_gone(&folder),
            "the test folder is removed with its last task"
        );
    }

    fn task_xml(folder_path: &str, name: &str) -> String {
        let _com = Com::init().unwrap();
        let s = service().unwrap();
        let f = folder(&s, folder_path, false).unwrap().unwrap();
        // SAFETY: plain COM calls.
        let xml = unsafe { f.GetTask(&BSTR::from(name)).unwrap().Xml().unwrap() };
        String::from_utf16_lossy(&xml)
    }

    fn folder_gone(path: &str) -> bool {
        service().is_ok_and(|s| folder(&s, path, false).is_ok_and(|f| f.is_none()))
    }
}
