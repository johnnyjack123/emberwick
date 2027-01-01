//! Registration of the sparse package through the WinRT `PackageManager`, the
//! same service `Add-AppxPackage` uses, without starting PowerShell.
//!
//! Windows neither updates nor removes a package while a process runs with its
//! identity: it waits for the process (about 90 s) and then refuses the update
//! (0x80073D02). Besides the daemon, which the setup stops first, that is the
//! Explorer menu's COM surrogate (`dllhost.exe`, application `ContextMenu`),
//! which stays a while after every right-click. So every change here first ends
//! what runs with the package's identity.

use std::path::Path;

use windows::Foundation::Uri;
use windows::Management::Deployment::{
    AddPackageOptions, DeploymentResult, PackageManager, RemovalOptions,
};
use windows::Win32::Foundation::{
    CloseHandle, ERROR_INSUFFICIENT_BUFFER, ERROR_SUCCESS, HANDLE, WAIT_OBJECT_0,
};
use windows::Win32::Storage::Packaging::Appx::GetPackageFamilyName;
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE,
    TerminateProcess, WaitForSingleObject,
};
use windows::core::{HSTRING, PWSTR};

use emberwick_core::app::{PACKAGE_NAME, PACKAGE_PUBLISHER};

use crate::appx::{Installed, Plan, Version};

fn fail(e: windows::core::Error) -> String {
    e.message()
}

fn init() {
    // SAFETY: plain call; the worker thread may already be initialized.
    let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
}

/// The package as registered for the current user, if it is.
pub fn find() -> Result<Option<Installed>, String> {
    init();
    let pm = PackageManager::new().map_err(fail)?;
    let found = pm
        .FindPackagesByUserSecurityIdNamePublisher(
            &HSTRING::new(),
            &HSTRING::from(PACKAGE_NAME),
            &HSTRING::from(PACKAGE_PUBLISHER),
        )
        .map_err(fail)?;
    let it = found.First().map_err(fail)?;
    if !it.HasCurrent().map_err(fail)? {
        return Ok(None);
    }
    let p = it.Current().map_err(fail)?;
    let id = p.Id().map_err(fail)?;
    let v = id.Version().map_err(fail)?;
    Ok(Some(Installed {
        full_name: id.FullName().map_err(fail)?.to_string_lossy(),
        family_name: id.FamilyName().map_err(fail)?.to_string_lossy(),
        version: Version {
            major: v.Major,
            minor: v.Minor,
            build: v.Build,
            revision: v.Revision,
        },
        // Not every package has one; an error here just means "none".
        external: p
            .EffectiveExternalPath()
            .ok()
            .map(|s| s.to_string_lossy())
            .filter(|s| !s.is_empty()),
        dev_mode: p.IsDevelopmentMode().unwrap_or(false),
    }))
}

fn file_uri(path: &Path) -> Result<Uri, String> {
    let mut text = String::from("file:///");
    for c in path.to_string_lossy().chars() {
        match c {
            '\\' => text.push('/'),
            ' ' => text.push_str("%20"),
            '%' => text.push_str("%25"),
            '#' => text.push_str("%23"),
            c => text.push(c),
        }
    }
    Uri::CreateUri(&HSTRING::from(text)).map_err(fail)
}

fn check(result: DeploymentResult) -> Result<(), String> {
    let code = result.ExtendedErrorCode().map_err(fail)?;
    if code.is_ok() {
        return Ok(());
    }
    let text = result
        .ErrorText()
        .map(|t| t.to_string_lossy())
        .unwrap_or_default();
    Err(format!("{} ({code})", text.trim()))
}

/// Brings the registration from `installed` to `msix` as `plan` says, with
/// `dir` as the folder of the programs. `note` gets what happened on the way,
/// for the log.
pub fn apply(
    plan: Plan,
    installed: Option<&Installed>,
    msix: &Path,
    dir: &Path,
    note: &mut dyn FnMut(String),
) -> Result<(), String> {
    if plan == Plan::Keep {
        return Ok(());
    }
    if let Some(i) = installed {
        end_processes(&i.family_name, note);
        if plan == Plan::Reinstall {
            remove(&i.full_name)?;
        }
    }
    match (register(msix, dir, plan == Plan::Downgrade), installed) {
        // Like register-signed.ps1: an update Windows refuses (for example a
        // move to another folder) works as remove and register.
        (Err(e), Some(i)) if matches!(plan, Plan::Update | Plan::Downgrade) => {
            note(format!("Aktualisieren abgelehnt ({e}), neu registrieren"));
            end_processes(&i.family_name, note);
            remove(&i.full_name)?;
            register(msix, dir, false)
        }
        (result, _) => result,
    }
}

/// Removes the registration `installed`, ending what runs with it first.
pub fn unregister(installed: &Installed, note: &mut dyn FnMut(String)) -> Result<(), String> {
    end_processes(&installed.family_name, note);
    remove(&installed.full_name)
}

/// Registers `msix` with `external_dir` as the folder of its programs. With
/// `any_version`, a lower version may replace a higher one in place.
fn register(msix: &Path, external_dir: &Path, any_version: bool) -> Result<(), String> {
    init();
    let pm = PackageManager::new().map_err(fail)?;
    let options = AddPackageOptions::new().map_err(fail)?;
    options
        .SetExternalLocationUri(&file_uri(external_dir)?)
        .map_err(fail)?;
    options
        .SetForceUpdateFromAnyVersion(any_version)
        .map_err(fail)?;
    // A process that started with the identity after `end_processes` (a
    // right-click in between) is ended by Windows instead of waited for.
    options.SetForceTargetAppShutdown(true).map_err(fail)?;
    let op = pm
        .AddPackageByUriAsync(&file_uri(msix)?, &options)
        .map_err(fail)?;
    check(op.join().map_err(fail)?)
}

fn remove(full_name: &str) -> Result<(), String> {
    init();
    let pm = PackageManager::new().map_err(fail)?;
    let op = pm
        .RemovePackageWithOptionsAsync(&HSTRING::from(full_name), RemovalOptions::None)
        .map_err(fail)?;
    check(op.join().map_err(fail)?)
}

/// The package family a process runs as, if it has an identity.
fn family_of(process: HANDLE) -> Option<String> {
    let mut len = 0u32;
    // SAFETY: the first call only asks for the length; the buffer of the
    // second has that length.
    unsafe {
        if GetPackageFamilyName(process, &mut len, None) != ERROR_INSUFFICIENT_BUFFER {
            return None;
        }
        let mut buf = vec![0u16; len as usize];
        if GetPackageFamilyName(process, &mut len, Some(PWSTR(buf.as_mut_ptr()))) != ERROR_SUCCESS
        {
            return None;
        }
        let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
        Some(String::from_utf16_lossy(&buf[..end]))
    }
}

/// Ends every process running as `family` and waits for each to be gone.
fn end_processes(family: &str, note: &mut dyn FnMut(String)) {
    // SAFETY: snapshot and process handles are closed below; the entry
    // carries its size.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let pid = entry.th32ProcessID;
            let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE | PROCESS_SYNCHRONIZE;
            // Processes of other users or elevated ones do not open; none of
            // them runs as this user's package.
            if pid != std::process::id()
                && let Ok(h) = OpenProcess(access, false, pid)
            {
                if family_of(h).is_some_and(|f| f.eq_ignore_ascii_case(family)) {
                    let len = entry.szExeFile.iter().position(|&c| c == 0).unwrap_or(0);
                    let name = String::from_utf16_lossy(&entry.szExeFile[..len]);
                    let ended = TerminateProcess(h, 1).is_ok()
                        && WaitForSingleObject(h, 5000) == WAIT_OBJECT_0;
                    note(if ended {
                        format!("{name} (PID {pid}) lief mit der Paket-Identität: beendet")
                    } else {
                        format!("{name} (PID {pid}) läuft mit der Paket-Identität und ließ sich nicht beenden")
                    });
                }
                let _ = CloseHandle(h);
            }
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_uris_escape_what_uris_cannot_hold() {
        let uri = file_uri(Path::new(
            r"C:\Users\Jörg K\AppData\Local\Programs\Emberwick",
        ))
        .unwrap();
        let text = uri.AbsoluteUri().unwrap().to_string_lossy();
        assert!(text.starts_with("file:///C:/Users/J"), "{text}");
        assert!(
            text.contains("K/AppData/Local/Programs/Emberwick"),
            "{text}"
        );
        assert!(!text.contains(' '));
    }

    /// Read-only: lists the registration of this user, if any.
    #[test]
    fn lookup_does_not_fail() {
        let found = find().unwrap();
        if let Some(i) = found {
            assert!(i.full_name.starts_with(PACKAGE_NAME));
        }
    }

    /// Only reads: this test process has no package identity.
    #[test]
    fn processes_without_identity_have_no_family() {
        // SAFETY: the pseudo handle of the own process needs no closing.
        let own = unsafe { windows::Win32::System::Threading::GetCurrentProcess() };
        assert_eq!(family_of(own), None);
    }
}
