//! The Explorer entry on folders ("Search with Emberwick").
//!
//! Windows 11's menu gets it from the package: `windows.fileExplorerContextMenus` in
//! `packaging/AppxManifest.xml` names the COM class in `emberwick_shell.dll`, which
//! Explorer loads. Such an entry also shows in the classic menu ("Show more
//! options"). Without the package (no Copilot key and no trusted certificate, an
//! unsigned setup) the classic menu gets a static verb under HKCU instead; never
//! both, or the classic menu would list it twice.

use std::path::Path;

use emberwick_core::app::{self, APP_ID};
use emberwick_core::info;

use crate::env::Env;
use crate::system;

/// Where Explorer shows the entry after the install.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Entry {
    /// Windows 11's menu, through the package.
    #[default]
    Modern,
    /// Only the classic menu, through the static verb.
    Classic,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub entry: Entry,
    /// There was no entry before this install.
    pub new: bool,
}

/// The static verbs: on a folder, and on the background of an open folder.
pub fn verb_keys() -> [String; 2] {
    [
        format!(r"Software\Classes\Directory\shell\{APP_ID}"),
        format!(r"Software\Classes\Directory\Background\shell\{APP_ID}"),
    ]
}

/// The verb's command. `%V` is the folder; it comes last because Explorer quotes a
/// drive as `"C:\"`, which the launcher repairs only at the end of the line.
pub fn command_line(exe: &Path) -> String {
    format!(
        "\"{}\" {} {} {} {} \"%V\"",
        exe.display(),
        app::ARG_LAUNCHER,
        app::ARG_VIA,
        app::VIA_EXPLORER,
        app::ARG_FOLDER
    )
}

/// Whether a registered package of the app serves the COM class of the entry; also
/// one that points to a development build.
pub fn served_by_package() -> bool {
    let clsid = format!("{{{:?}}}", windows::core::GUID::from_u128(app::EXPLORER_COMMAND_CLSID));
    let prefix = format!("{}_", app::PACKAGE_NAME).to_lowercase();
    system::classes_subkeys(&format!(r"PackagedCom\ClassIndex\{clsid}"))
        .iter()
        .any(|p| p.to_lowercase().starts_with(&prefix))
}

fn classic_present() -> bool {
    verb_keys()
        .iter()
        .any(|k| system::reg_string(&format!(r"{k}\command"), "").is_some())
}

/// Sets up the entry for `exe`. `package` says whether the package just registered
/// serves it (and Explorer can load the DLL); else a registered one may still do.
pub fn apply(env: &Env, exe: &Path, package: bool) -> Result<Outcome, String> {
    let served_before = served_by_package();
    let new = !served_before && !classic_present();
    let modern = package || served_before;
    info!(
        "Explorer-Eintrag: {} (Paket dieses Setups: {package}, registriertes Paket: {served_before})",
        if modern { "Windows-11-Menü über das Paket" } else { "klassisches Menü" }
    );
    if modern {
        remove(env)?;
        return Ok(Outcome { entry: Entry::Modern, new });
    }
    let title = app::explorer_command_title();
    let icon = format!("\"{}\",0", exe.display());
    let command = command_line(exe);
    for key in verb_keys() {
        env.change(
            &format!("Explorer-Eintrag HKCU\\{key}: „{title}“, {command}"),
            || {
                system::set_reg_string(&key, "", &title)?;
                system::set_reg_string(&key, "Icon", &icon)?;
                system::set_reg_string(&key, "MultiSelectModel", "Single")?;
                system::set_reg_string(&format!(r"{key}\command"), "", &command)
            },
        )?;
    }
    Ok(Outcome { entry: Entry::Classic, new })
}

/// Removes the static verbs (the package's entry goes with the package).
pub fn remove(env: &Env) -> Result<(), String> {
    for key in verb_keys() {
        if system::reg_string(&format!(r"{key}\command"), "").is_some() {
            env.change(&format!("Explorer-Eintrag HKCU\\{key} entfernen"), || {
                system::delete_reg_key(&key)
            })?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_verb_starts_the_launcher_on_the_folder() {
        let line = command_line(Path::new(r"C:\Users\Jörg Müller\AppData\Local\Programs\Emberwick\emberwick.exe"));
        assert_eq!(
            line,
            r#""C:\Users\Jörg Müller\AppData\Local\Programs\Emberwick\emberwick.exe" --launcher --via explorer --folder "%V""#
        );
        let [folder, background] = verb_keys();
        assert_eq!(folder, r"Software\Classes\Directory\shell\Emberwick");
        assert_eq!(background, r"Software\Classes\Directory\Background\shell\Emberwick");
    }

    #[test]
    fn the_class_index_is_read_without_errors() {
        // Whatever this machine has registered: the lookup only reads.
        let _ = served_by_package();
        assert!(system::classes_subkeys(r"PackagedCom\ClassIndex\{00000000-0000-0000-0000-000000000000}").is_empty());
        assert!(!system::classes_subkeys("CLSID").is_empty());
    }

    #[test]
    fn a_dry_run_only_logs() {
        let tmp = emberwick_core::files::TestDir::new("setup-explorer");
        let env = Env::dry_run(tmp.path(), None);
        let before = classic_present();
        let exe = env.layout.daemon_exe();
        let out = apply(&env, &exe, false).unwrap();
        let expected = if served_by_package() { Entry::Modern } else { Entry::Classic };
        assert_eq!(out.entry, expected);
        assert_eq!(apply(&env, &exe, true).unwrap().entry, Entry::Modern);
        remove(&env).unwrap();
        assert_eq!(classic_present(), before);
    }
}
