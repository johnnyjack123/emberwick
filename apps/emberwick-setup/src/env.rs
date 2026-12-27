//! Where the setup puts things, and the switch between a real run and a dry run.
//!
//! A dry run unpacks and writes files for real, but only below its target folder,
//! and every change outside it (registry, package, certificate, processes,
//! Settings) goes through [`Env::change`], which then only logs it.

use std::path::{Path, PathBuf};

use windows::Win32::UI::Shell::{FOLDERID_Programs, FOLDERID_UserProgramFiles};

use emberwick_core::app::{APP_ID, DISPLAY_NAME, RUNTIME_DISPLAY_NAME};
use emberwick_core::info;

use crate::system;

/// Uninstall entry and the autostart value, both under HKCU.
pub const UNINSTALL_KEY: &str = emberwick_core::app::UNINSTALL_REG_KEY;
pub const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";

/// The setup without payload, left in the install folder for the uninstall entry.
pub const UNINSTALLER: &str = "uninstall.exe";

#[derive(Clone, Debug)]
pub struct Layout {
    /// `%LOCALAPPDATA%\Programs\Emberwick`.
    pub install_dir: PathBuf,
    pub start_menu_link: PathBuf,
    /// The runtime manager's entry, "Emberwick Runtime".
    pub runtime_menu_link: PathBuf,
    /// `%APPDATA%\Emberwick`.
    pub config_dir: PathBuf,
    /// `%LOCALAPPDATA%\Emberwick`.
    pub data_dir: PathBuf,
    pub models_dir: PathBuf,
    pub logs_dir: PathBuf,
    /// Unpacked package for the registration; removed afterwards.
    pub scratch: PathBuf,
}

impl Layout {
    pub fn for_user() -> Layout {
        let programs = system::known_folder(&FOLDERID_UserProgramFiles).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join("Programs")
        });
        let start_menu = system::known_folder(&FOLDERID_Programs).unwrap_or_else(|| {
            PathBuf::from(std::env::var_os("APPDATA").unwrap_or_default())
                .join(r"Microsoft\Windows\Start Menu\Programs")
        });
        let data_dir = emberwick_core::paths::data_dir();
        Layout {
            install_dir: programs.join(APP_ID),
            start_menu_link: start_menu.join(format!("{DISPLAY_NAME}.lnk")),
            runtime_menu_link: start_menu.join(format!("{RUNTIME_DISPLAY_NAME}.lnk")),
            config_dir: emberwick_core::paths::config_dir(),
            // Not paths::models_dir(): that falls back to a dev checkout.
            models_dir: data_dir.join(emberwick_core::paths::MODELS),
            logs_dir: emberwick_core::paths::logs_dir(),
            data_dir,
            scratch: emberwick_core::paths::temp_dir().join(format!("setup-{}", std::process::id())),
        }
    }

    /// Everything below `target`, except the models: a dry run only reads the
    /// real models folder, unless `models_dir` names another one.
    pub fn dry_run(target: &Path, real: &Layout, models_dir: Option<&Path>) -> Layout {
        Layout {
            install_dir: target.join("Programs").join(APP_ID),
            start_menu_link: target.join("Startmenü").join(format!("{DISPLAY_NAME}.lnk")),
            runtime_menu_link: target
                .join("Startmenü")
                .join(format!("{RUNTIME_DISPLAY_NAME}.lnk")),
            config_dir: target.join("config"),
            data_dir: target.join("data"),
            models_dir: models_dir.map_or_else(|| real.models_dir.clone(), Path::to_path_buf),
            logs_dir: target.to_path_buf(),
            scratch: target.join("scratch"),
        }
    }

    pub fn config_file(&self) -> PathBuf {
        self.config_dir.join("config.toml")
    }

    pub fn daemon_exe(&self) -> PathBuf {
        self.install_dir.join(emberwick_core::app::EXE_NAME)
    }

    /// The local AI runtime that clients start.
    pub fn runtime_exe(&self) -> PathBuf {
        self.install_dir.join(emberwick_core::app::RUNTIME_EXE_NAME)
    }

    pub fn client_exe(&self) -> PathBuf {
        self.install_dir.join(emberwick_core::app::CLIENT_EXE_NAME)
    }

    pub fn manager_exe(&self) -> PathBuf {
        self.install_dir.join(emberwick_core::app::MANAGER_EXE_NAME)
    }
}

pub struct Env {
    pub dry_run: bool,
    pub layout: Layout,
    /// Models may only be checked, not downloaded (a dry run on the real folder).
    pub models_read_only: bool,
    /// Where the user's current config is read from (the real one, also in a dry run).
    pub config_source: PathBuf,
}

impl Env {
    pub fn real() -> Env {
        let layout = Layout::for_user();
        Env {
            dry_run: false,
            config_source: layout.config_file(),
            layout,
            models_read_only: false,
        }
    }

    pub fn dry_run(target: &Path, models_dir: Option<&Path>) -> Env {
        let real = Layout::for_user();
        Env {
            dry_run: true,
            layout: Layout::dry_run(target, &real, models_dir),
            models_read_only: models_dir.is_none(),
            config_source: real.config_file(),
        }
    }

    /// Applies a change to the system, or in a dry run only logs it.
    pub fn change<T: Default>(
        &self,
        what: &str,
        apply: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        if self.dry_run {
            info!("Probelauf, nicht ausgeführt: {what}");
            return Ok(T::default());
        }
        info!("{what}");
        apply()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn user_layout_matches_the_app() {
        let l = Layout::for_user();
        assert!(
            l.install_dir.ends_with(r"Programs\Emberwick"),
            "{:?}",
            l.install_dir
        );
        assert!(l.start_menu_link.ends_with("Emberwick.lnk"));
        assert!(l.runtime_menu_link.ends_with("Emberwick Runtime.lnk"));
        assert_eq!(l.runtime_menu_link.parent(), l.start_menu_link.parent());
        assert!(l.manager_exe().ends_with("emberwick-runtime-manager.exe"));
        assert_eq!(l.config_file(), emberwick_core::paths::config_file());
        assert!(l.models_dir.starts_with(&l.data_dir));
        assert!(l.daemon_exe().ends_with("emberwick.exe"));
        assert_eq!(l.runtime_exe().parent(), Some(l.install_dir.as_path()));
        assert!(l.runtime_exe().ends_with("emberwick-runtime.exe"));
    }

    #[test]
    fn dry_runs_stay_in_the_target() {
        let real = Layout::for_user();
        let target = Path::new(r"C:\tmp\probe");
        let l = Layout::dry_run(target, &real, None);
        for p in [
            &l.install_dir,
            &l.start_menu_link,
            &l.runtime_menu_link,
            &l.config_dir,
            &l.data_dir,
            &l.logs_dir,
            &l.scratch,
        ] {
            assert!(p.starts_with(target), "{p:?}");
        }
        assert_eq!(l.models_dir, real.models_dir);
        let m = Layout::dry_run(target, &real, Some(Path::new(r"C:\tmp\m")));
        assert_eq!(m.models_dir, PathBuf::from(r"C:\tmp\m"));
    }

    #[test]
    fn dry_run_changes_are_not_applied() {
        let env = Env::dry_run(Path::new(r"C:\tmp\probe"), None);
        let mut ran = false;
        let r: Result<u32, String> = env.change("Test", || {
            ran = true;
            Ok(5)
        });
        assert_eq!(r, Ok(0));
        assert!(!ran && env.models_read_only);
    }
}
