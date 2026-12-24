//! Development overrides (`EMBERWICK_*` environment variables) and installed programs.
//!
//! Clients start the runtime with their own environment, and the runtime starts the
//! runtime manager with its own. An installed runtime or manager therefore takes no
//! `EMBERWICK_*` variable from its environment: a program that starts it could otherwise
//! point it at other data, models or another manager, or approve folders without asking
//! the user. Development and test builds (from `target\`) are not the registered programs
//! and keep their overrides.

use std::ffi::OsStr;
use std::path::Path;

/// Every development override starts with this, in any case (Windows ignores the case of
/// variable names).
pub const PREFIX: &str = "EMBERWICK_";

/// Whether this process runs the program the installer registered under `value`
/// (`HKCU\Software\Emberwick\Runtime`, `Path` for the runtime, `Manager` for the manager).
pub fn installed_as(value: &str) -> bool {
    let Ok(me) = std::env::current_exe() else {
        return false;
    };
    crate::registered_path(value).is_some_and(|registered| is_same_program(&me, &registered))
}

/// Whether `running` is the `registered` program: the same file, whatever links, short
/// names or case say.
pub fn is_same_program(running: &Path, registered: &Path) -> bool {
    emberwick_core::files::same_location(running, registered)
}

/// The development overrides among `names`.
pub fn override_names<I, S>(names: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<OsStr>,
{
    names
        .into_iter()
        .filter_map(|n| n.as_ref().to_str().map(str::to_string))
        .filter(|n| {
            n.get(..PREFIX.len())
                .is_some_and(|p| p.eq_ignore_ascii_case(PREFIX))
        })
        .collect()
}

/// Removes every development override from this process's environment, so neither this
/// process nor the programs it starts see them. Returns their names, for the log.
///
/// # Safety
///
/// No other thread may read or change the environment meanwhile: call it first thing in
/// `main`, before any thread is started.
pub unsafe fn remove_overrides() -> Vec<String> {
    let names = override_names(std::env::vars_os().map(|(name, _)| name));
    for name in &names {
        // SAFETY: the caller guarantees that no other thread touches the environment.
        unsafe { std::env::remove_var(name) };
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_emberwick_variable_is_an_override() {
        let names = override_names([
            "EMBERWICK_DATA_DIR",
            "emberwick_dev_auto_approve",
            "Emberwick_Runtime_Manager",
            "EMBERWICK_CONSENT_TIMEOUT_MS",
            "PATH",
            "EMBERWICKX",
            "MY_EMBERWICK_DATA_DIR",
            "",
        ]);
        assert_eq!(
            names,
            [
                "EMBERWICK_DATA_DIR",
                "emberwick_dev_auto_approve",
                "Emberwick_Runtime_Manager",
                "EMBERWICK_CONSENT_TIMEOUT_MS",
            ]
        );
    }

    #[test]
    fn the_registered_program_is_recognized_in_any_spelling() {
        emberwick_core::files::init_for_tests();
        let me = std::env::current_exe().unwrap();
        assert!(is_same_program(&me, &me));
        let upper = std::path::PathBuf::from(me.display().to_string().to_uppercase());
        assert!(is_same_program(&me, &upper));
        // A copy elsewhere, or a program that is not there, is not the installed one.
        let other = me.with_file_name("emberwick-runtime-copy.exe");
        assert!(!is_same_program(&me, &other));
        assert!(!is_same_program(
            &me,
            Path::new(r"C:\gibt\es\nicht\emberwick.exe")
        ));
        // Nothing registered here for a made-up value.
        assert!(!installed_as("EmberwickTestValueThatDoesNotExist"));
    }
}
