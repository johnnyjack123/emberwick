//! Removes what the setup added: package registration, autostart, shortcut,
//! uninstall entry and the program folder; on request also the user's data.
//! The certificate stays trusted: removing it needs admin rights again, and other
//! builds signed with it may still be installed.

use std::path::Path;
use std::time::Duration;

use pilotlight_core::app::{APP_ID, RUNTIME_REG_KEY, RUNTIME_REG_PATH};
use pilotlight_core::ipc::{self, Command, IpcError};
use pilotlight_core::{info, tr, warn};

use crate::env::{Env, RUN_KEY, UNINSTALL_KEY};
use crate::install;
use crate::package;
use crate::progress::Progress;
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
                        name = pilotlight_core::app::DISPLAY_NAME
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
    }
    if l.start_menu_link.exists() {
        std::fs::remove_file(&l.start_menu_link)
            .map_err(|e| format!("{}: {e}", l.start_menu_link.display()))?;
        info!("Verknüpfung entfernt: {}", l.start_menu_link.display());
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
        if system::is_inside(&l.logs_dir, &l.data_dir) {
            pilotlight_core::log::init_at(
                &std::env::temp_dir(),
                &format!("{APP_ID}-uninstall"),
                pilotlight_core::log::MAX_BYTES,
            );
        }
        info!(
            "Daten löschen: {} und {}",
            l.data_dir.display(),
            l.config_dir.display()
        );
        for dir in [&l.data_dir, &l.config_dir] {
            if dir.exists() {
                std::fs::remove_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
        }
        env.change(
            "API-Schlüssel aus der Anmeldeinformationsverwaltung löschen",
            || {
                pilotlight_store::secrets::ALL_API_KEYS
                    .into_iter()
                    .try_for_each(|name| pilotlight_store::secrets::delete(name).map(drop))
                    .map_err(|e| e.to_string())
            },
        )?;
    }
    info!("Deinstallation fertig");
    Ok(())
}

/// The folder is always the computed one, never a path from the registry, so a
/// tampered entry cannot point the recursive delete elsewhere.
fn remove_program_folder(env: &Env) -> Result<(), String> {
    let dir = &env.layout.install_dir;
    if !dir.exists() {
        return Ok(());
    }
    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    if !system::is_inside(&me, dir) {
        std::fs::remove_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        info!("Programmordner entfernt: {}", dir.display());
        return Ok(());
    }
    // Running from the folder (uninstall.exe): delete the rest now, the folder later.
    for entry in std::fs::read_dir(dir).map_err(|e| e.to_string())?.flatten() {
        let path = entry.path();
        if system::is_inside(&me, &path) && path.is_file() {
            continue;
        }
        let result = if path.is_dir() {
            std::fs::remove_dir_all(&path)
        } else {
            std::fs::remove_file(&path)
        };
        if let Err(e) = result {
            warn!("{}: {e}", path.display());
        }
    }
    env.change(
        &format!("Programmordner nach dem Beenden löschen: {}", dir.display()),
        || system::delete_after_exit(dir),
    )
}
