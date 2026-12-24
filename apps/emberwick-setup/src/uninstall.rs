//! Removes what the setup added: package registration, Explorer entry, autostart,
//! shortcut, uninstall entry and the program folder; on request also the user's data.
//! The certificate stays trusted: removing it needs admin rights again, and other
//! builds signed with it may still be installed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use emberwick_core::app::{APP_ID, RUNTIME_REG_KEY, RUNTIME_REG_MANAGER, RUNTIME_REG_PATH};
use emberwick_core::files::{self, Kind, TreeOptions};
use emberwick_core::ipc::{self, Command, IpcError};
use emberwick_core::{info, tr, warn};

use crate::env::{Env, RUN_KEY, UNINSTALL_KEY};
use crate::explorer;
use crate::install;
use crate::package;
use crate::progress::Progress;
use crate::protocol;
use crate::system;

pub fn run(env: &Env, delete_data: bool, progress: &Progress) -> Result<(), String> {
    let l = &env.layout;
    info!(
        "Deinstallation von {} ({}), Daten löschen: {delete_data}",
        l.install_dir.display(),
        if env.dry_run { "Probelauf" } else { "echt" }
    );

    progress.step(&install::stopping_step());
    if let Some(d) = system::daemon_process()
        && system::is_inside(&d.path, &l.install_dir)
    {
        env.change(
            &format!("Hintergrundprozess beenden (PID {})", d.pid),
            || {
                match ipc::send_to_daemon(Command::Quit) {
                    Ok(()) | Err(IpcError::NotRunning) => {}
                    Err(e) => return Err(install::cannot_stop(&e)),
                }
                if !system::wait_for_exit(d.pid, Duration::from_secs(10)) {
                    return Err(tr!(
                        "{name} reagiert nicht. Bitte schließen und erneut versuchen.",
                        "{name} isn't responding. Please close it and try again.",
                        name = emberwick_core::app::DISPLAY_NAME
                    ));
                }
                Ok(())
            },
        )?;
    }
    install::ensure_nothing_runs(l)?;

    progress.step(tr!(
        "Registrierung wird entfernt …",
        "Removing the registration…"
    ));
    match package::find() {
        Ok(Some(i))
            if i.external
                .as_deref()
                .is_some_and(|e| system::is_inside(Path::new(e), &l.install_dir)) =>
        {
            env.change(&format!("Paket {} entfernen", i.full_name), || {
                package::remove(&i.full_name)
            })?;
        }
        Ok(Some(i)) => info!("Paket {} zeigt auf {:?}: bleibt", i.full_name, i.external),
        Ok(None) => {}
        Err(e) => warn!("Paketsuche: {e}"),
    }
    explorer::remove(env)?;
    if system::reg_string(RUN_KEY, APP_ID)
        .is_some_and(|v| system::is_inside(Path::new(v.trim_matches('"')), &l.install_dir))
    {
        env.change(
            &format!("Autostart entfernen: HKCU\\{RUN_KEY} {APP_ID}"),
            || system::delete_reg_value(RUN_KEY, APP_ID),
        )?;
    }
    if system::reg_string(RUNTIME_REG_KEY, RUNTIME_REG_PATH)
        .is_some_and(|v| system::is_inside(Path::new(v.trim_matches('"')), &l.install_dir))
    {
        env.change(
            &format!("KI-Laufzeit abmelden: HKCU\\{RUNTIME_REG_KEY}"),
            || system::delete_reg_key(RUNTIME_REG_KEY),
        )?;
    } else if system::reg_string(RUNTIME_REG_KEY, RUNTIME_REG_MANAGER)
        .is_some_and(|v| system::is_inside(Path::new(v.trim_matches('"')), &l.install_dir))
    {
        // Another runtime stays registered, but this manager goes with the folder.
        env.change(
            &format!("Laufzeit-Verwaltung abmelden: HKCU\\{RUNTIME_REG_KEY} {RUNTIME_REG_MANAGER}"),
            || system::delete_reg_value(RUNTIME_REG_KEY, RUNTIME_REG_MANAGER),
        )?;
    }
    protocol::remove(env, &l.install_dir)?;
    // The runtime goes with the program folder; the task that wakes it for the
    // search indexes would only fail from now on.
    let (task_folder, task_name) = emberwick_core::sched::index_task();
    if emberwick_core::sched::exists(&task_folder, &task_name).unwrap_or(false)
        && let Err(e) = env.change(
            &format!("Aufgabe {task_folder}\\{task_name} entfernen"),
            || emberwick_core::sched::unregister(&task_folder, &task_name).map(|_| ()),
        )
    {
        warn!("Aufgabe für den Indexabgleich bleibt: {e}");
    }
    // Single-file roots of the setup; registered only if they were there at the start.
    for link in [&l.start_menu_link, &l.runtime_menu_link] {
        if files::probe(link).is_some() {
            files::delete_file(link).map_err(|e| format!("{}: {e}", link.display()))?;
            info!("Verknüpfung entfernt: {}", link.display());
        }
    }
    env.change(
        &format!("Deinstallationseintrag HKCU\\{UNINSTALL_KEY} entfernen"),
        || system::delete_reg_key(UNINSTALL_KEY),
    )?;

    progress.step(tr!("Dateien werden entfernt …", "Removing files…"));
    remove_program_folder(env)?;

    if delete_data {
        progress.step(tr!("Daten werden gelöscht …", "Deleting data…"));
        // The log lives in the data folder; keep logging from somewhere else.
        if system::is_inside(&l.logs_dir, &l.data_dir)
            && let Err(e) = files::log_elsewhere(&emberwick_core::paths::temp_dir(), "uninstall")
        {
            warn!("Protokoll bleibt im Datenordner: {e}");
        }
        remove_data(env)?;
        env.change(
            "API-Schlüssel aus der Anmeldeinformationsverwaltung löschen",
            || {
                emberwick_store::secrets::ALL_API_KEYS
                    .into_iter()
                    .try_for_each(|name| emberwick_store::secrets::delete(name).map(drop))
                    .map_err(|e| e.to_string())
            },
        )?;
    }
    info!("Deinstallation fertig");
    Ok(())
}

/// The user's data and settings. Only folders that carry the ownership marker (an
/// Emberwick program created them) are deleted, never through a link; otherwise
/// nothing is deleted and the reason is returned.
fn remove_data(env: &Env) -> Result<(), String> {
    let l = &env.layout;
    info!(
        "Daten löschen: {} und {}",
        l.data_dir.display(),
        l.config_dir.display()
    );
    clear_data(&l.data_dir, &l.config_dir).map_err(|e| {
        warn!("Nicht gelöscht: {} ({})", e.path().display(), e.code().as_str());
        e.to_string()
    })
}

fn clear_data(data_dir: &Path, config_dir: &Path) -> files::Result<()> {
    // The models make the data folder larger than the guard's default limit of
    // 1 GiB; these limits still stop a delete that went far beyond it.
    let data_limits = TreeOptions {
        max_files: Some(200_000),
        max_bytes: Some(64 << 30),
        ..TreeOptions::default()
    };
    files::remove_owned_dir(data_dir, data_limits)?;
    files::remove_owned_dir(config_dir, TreeOptions::default())?;
    Ok(())
}

/// The folder is always the computed one, never a path from the registry, so a
/// tampered entry cannot point the recursive delete elsewhere; and it is deleted
/// only if the setup created it (ownership marker) and is not a link.
fn remove_program_folder(env: &Env) -> Result<(), String> {
    let dir = &env.layout.install_dir;
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let left = clear_program_folder(dir, &me).map_err(|e| {
        warn!("Programmordner nicht gelöscht: {} ({})", dir.display(), e.code().as_str());
        e.to_string()
    })?;
    if !left.locked.is_empty() {
        // The package is gone, so Explorer loads the DLL no more after the next
        // sign-in; `rd` then finds the folder empty (a later install cancels this).
        let what = format!(
            "Explorer hat {} noch geladen: beim nächsten Anmelden löschen (HKCU\\{} {})",
            left.locked.iter().map(|p| p.display().to_string()).collect::<Vec<_>>().join(", "),
            system::RUN_ONCE_KEY,
            cleanup_name()
        );
        if let Err(e) = env.change(&what, || system::run_once(&cleanup_name(), &cleanup_line(dir)?)) {
            warn!("Aufräumen bei der Anmeldung nicht eingetragen: {e}");
        }
    }
    if left.me {
        env.change(
            &format!("Programmordner nach dem Beenden löschen: {}", dir.display()),
            || system::delete_after_exit(dir, &me),
        )
    } else {
        if left.locked.is_empty() {
            info!("Programmordner entfernt: {}", dir.display());
        }
        Ok(())
    }
}

/// The `RunOnce` value of the cleanup after an uninstall.
pub fn cleanup_name() -> String {
    format!("{APP_ID}Cleanup")
}

/// What the cleanup runs in cmd: from the folder, the Explorer DLL (and copies an
/// update set aside) and the marker, then the folder, which `rd` removes only if it is
/// empty. Nothing runs if the folder is gone.
fn cleanup_line(dir: &Path) -> Result<String, String> {
    let d = dir.display().to_string();
    if d.contains('"') {
        return Err(format!("{d}: Anführungszeichen im Pfad"));
    }
    Ok(format!(
        "cd /d \"{d}\" && (del /f /q {}* & del /f /q /a {} & cd .. & rd \"{d}\")",
        emberwick_core::app::SHELL_DLL_NAME,
        files::MARKER
    ))
}

/// What is left of the program folder.
#[derive(Debug, Default, PartialEq)]
struct Left {
    /// This program runs from it; it and the marker stay until it exits.
    me: bool,
    /// The Explorer DLL, which Explorer may keep loaded for a while after the package
    /// is gone (it can be renamed then, not deleted).
    locked: Vec<PathBuf>,
}

fn is_shell_dll(path: &Path) -> bool {
    path.file_name().is_some_and(|n| {
        n.to_string_lossy()
            .to_lowercase()
            .starts_with(emberwick_core::app::SHELL_DLL_NAME)
    })
}

/// Removes the program folder, except `me` if it runs from it and an Explorer DLL that
/// is still in use; the marker and the folder stay then.
fn clear_program_folder(dir: &Path, me: &Path) -> files::Result<Left> {
    if files::probe(dir).is_none() {
        return Ok(Left::default());
    }
    let inside = system::is_inside(me, dir);
    let shell_dll = files::list_dir(dir).is_ok_and(|l| l.iter().any(|e| is_shell_dll(&e.path)));
    if !inside && !shell_dll {
        files::remove_owned_dir(dir, TreeOptions::default())?;
        return Ok(Left::default());
    }
    // The checks of `remove_owned_dir` first, then everything but what must stay.
    if files::metadata(dir)?.kind != Kind::Dir {
        return Err(files::FileError::from_code(files::Code::LinkInPath, dir));
    }
    if !files::exists(dir.join(files::MARKER))? {
        return Err(files::FileError::from_code(files::Code::MarkerMissing, dir));
    }
    let mut left = Left {
        me: inside,
        locked: Vec::new(),
    };
    for entry in files::list_dir(dir)? {
        if inside && system::is_inside(me, &entry.path) && entry.kind == Kind::File {
            continue;
        }
        let result = if entry.kind == Kind::Dir {
            files::delete_tree(&entry.path, TreeOptions::default()).map(drop)
        } else {
            files::delete_file(&entry.path)
        };
        match result {
            Err(_) if entry.kind == Kind::File && is_shell_dll(&entry.path) => left.locked.push(entry.path),
            Err(e) => warn!("{}: {e}", entry.path.display()),
            Ok(()) => {}
        }
    }
    if !inside && left.locked.is_empty() {
        // Only the marker is left.
        files::remove_owned_dir(dir, TreeOptions::default())?;
    }
    Ok(left)
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::files::{Code, Perms, TestDir};
    use std::path::PathBuf;

    /// A folder with a file, created without the ownership marker (not by Emberwick).
    fn foreign(dir: &Path) {
        files::create_dirs(dir.parent().unwrap()).unwrap();
        let g = files::Guard::new();
        g.add_root(dir.parent().unwrap(), Perms::CREATE | Perms::MODIFY).unwrap();
        g.create_dir(dir).unwrap();
        g.write(dir.join("keep.txt"), b"keep").unwrap();
    }

    /// A marked folder `elsewhere` with a file, and `link` as a junction to it.
    fn linked(tmp: &TestDir, link: &Path) -> PathBuf {
        let elsewhere = tmp.join("elsewhere");
        files::create_dirs(&elsewhere).unwrap();
        files::write(elsewhere.join("keep.txt"), b"keep").unwrap();
        files::create_dirs(link.parent().unwrap()).unwrap();
        files::junction_for_tests(&elsewhere, link).unwrap();
        elsewhere
    }

    fn kept(dir: &Path) -> bool {
        files::read(dir.join("keep.txt")).is_ok_and(|b| b == b"keep")
    }

    /// The program folder of a dry run, and an uninstaller outside and inside it.
    fn program(tmp: &TestDir) -> (PathBuf, PathBuf, PathBuf) {
        let dir = tmp.join("Programs").join("Emberwick");
        (dir.clone(), tmp.join("setup.exe"), dir.join("uninstall.exe"))
    }

    #[test]
    fn an_unmarked_program_folder_is_not_deleted() {
        let tmp = TestDir::new("uninstall-unmarked");
        let (dir, outside, inside) = program(&tmp);
        foreign(&dir);
        for me in [&outside, &inside] {
            let e = clear_program_folder(&dir, me).unwrap_err();
            assert_eq!(e.code(), Code::MarkerMissing, "{e}");
            assert!(kept(&dir));
        }
    }

    #[test]
    fn a_program_folder_reached_through_a_junction_is_not_deleted() {
        let tmp = TestDir::new("uninstall-junction");
        let (dir, outside, inside) = program(&tmp);
        let elsewhere = linked(&tmp, &dir);
        let e = clear_program_folder(&dir, &outside).unwrap_err();
        assert_eq!(e.code(), Code::LinkInPath, "{e}");
        let e = clear_program_folder(&dir, &inside).unwrap_err();
        assert!(e.is_denied(), "{e}");
        assert!(kept(&elsewhere));
        assert!(files::exists(elsewhere.join(files::MARKER)).unwrap());
    }

    #[test]
    fn unmarked_or_linked_data_folders_are_not_deleted() {
        let tmp = TestDir::new("uninstall-data");
        let (data, config) = (tmp.join("data"), tmp.join("config"));
        foreign(&data);
        files::create_dirs(&config).unwrap();
        let e = clear_data(&data, &config).unwrap_err();
        assert_eq!(e.code(), Code::MarkerMissing, "{e}");
        assert!(kept(&data));

        let (data, config) = (tmp.join("data-link"), tmp.join("config-link"));
        let elsewhere = linked(&tmp, &data);
        files::create_dirs(&config).unwrap();
        let e = clear_data(&data, &config).unwrap_err();
        assert_eq!(e.code(), Code::LinkInPath, "{e}");
        assert!(kept(&elsewhere));
        // The settings come second: nothing was deleted at all.
        assert!(files::exists(&config).unwrap());
    }

    #[test]
    fn a_dll_explorer_still_holds_waits_for_the_next_sign_in() {
        use windows::Win32::Foundation::FreeLibrary;
        use windows::Win32::System::LibraryLoader::{LOAD_LIBRARY_AS_IMAGE_RESOURCE, LoadLibraryExW};
        use windows::core::HSTRING;

        let tmp = TestDir::new("uninstall-locked");
        let (dir, outside, inside) = program(&tmp);
        let me = std::env::current_exe().unwrap();
        let image = {
            let _read = files::grant_read(&me).unwrap();
            files::read(&me).unwrap()
        };
        for uninstaller in [&outside, &inside] {
            files::create_dirs(dir.join("sub")).unwrap();
            files::write(dir.join("emberwick.exe"), b"exe").unwrap();
            if uninstaller == &inside {
                files::write(&inside, b"exe").unwrap();
            }
            let dll = dir.join(emberwick_core::app::SHELL_DLL_NAME);
            files::write(&dll, &image).unwrap();
            files::check(files::Op::Read, &dll).unwrap();
            // Mapped as an image, like a DLL Explorer has loaded.
            // SAFETY: plain call; freed below.
            let m = unsafe { LoadLibraryExW(&HSTRING::from(dll.as_os_str()), None, LOAD_LIBRARY_AS_IMAGE_RESOURCE) }
                .unwrap();
            let left = clear_program_folder(&dir, uninstaller).unwrap();
            assert_eq!(left.me, uninstaller == &inside);
            assert_eq!(left.locked.len(), 1);
            assert!(is_shell_dll(&left.locked[0]));
            assert!(!files::exists(dir.join("emberwick.exe")).unwrap() && !files::exists(dir.join("sub")).unwrap());
            assert!(files::exists(dir.join(files::MARKER)).unwrap());
            // SAFETY: loaded above, freed once.
            unsafe { FreeLibrary(m) }.unwrap();
            // Free again: everything goes (from inside, all but the uninstaller).
            let left = clear_program_folder(&dir, uninstaller).unwrap();
            assert!(left.locked.is_empty());
            assert_eq!(files::exists(&dir).unwrap(), uninstaller == &inside);
        }
    }

    #[test]
    fn the_cleanup_fits_run_once_and_touches_only_the_folder() {
        let dir = Path::new(r"C:\Users\Maximilian Mustermann\AppData\Local\Programs\Emberwick");
        let line = cleanup_line(dir).unwrap();
        assert_eq!(
            line,
            r#"cd /d "C:\Users\Maximilian Mustermann\AppData\Local\Programs\Emberwick" && (del /f /q emberwick_shell.dll* & del /f /q /a .fsguard-owned & cd .. & rd "C:\Users\Maximilian Mustermann\AppData\Local\Programs\Emberwick")"#
        );
        assert!(format!("cmd.exe /d /c {line}").len() < 260);
        assert!(cleanup_line(Path::new(r#"C:\a"b"#)).is_err());
        assert_eq!(cleanup_name(), "EmberwickCleanup");
    }

    #[test]
    fn marked_folders_are_deleted() {
        let tmp = TestDir::new("uninstall-marked");
        let (dir, outside, inside) = program(&tmp);
        let (data, config) = (tmp.join("data"), tmp.join("config"));
        for d in [&dir, &data, &config] {
            files::create_dirs(d.join("sub")).unwrap();
            files::write(d.join("sub").join("f.txt"), b"x").unwrap();
        }
        assert_eq!(clear_program_folder(&dir, &outside).unwrap(), Left::default());
        clear_data(&data, &config).unwrap();
        for d in [&dir, &data, &config] {
            assert!(!files::exists(d).unwrap(), "{}", d.display());
        }

        // From inside: all but the uninstaller (and the marker) go now.
        files::create_dirs(dir.join("sub")).unwrap();
        files::write(dir.join("sub").join("f.txt"), b"x").unwrap();
        files::write(&inside, b"exe").unwrap();
        assert_eq!(clear_program_folder(&dir, &inside).unwrap(), Left { me: true, locked: vec![] });
        // Listings give resolved paths; `inside` may be spelled with 8.3 short names.
        let left: Vec<_> = files::list_dir(&dir)
            .unwrap()
            .into_iter()
            .map(|e| files::long_path(&e.path))
            .collect();
        assert_eq!(left, [files::long_path(&inside)]);
        assert!(files::exists(dir.join(files::MARKER)).unwrap());
    }
}
