//! The link `emberwick-runtime:`, which starts the local AI runtime for clients that
//! may not start programs themselves (an Obsidian plugin opens the link instead).
//!
//! A classic per-user registration under `HKCU\Software\Classes`, not the package's
//! `windows.protocol`: it works without the package (which needs a trusted
//! certificate), and the package would hand the link to the program. The command
//! line is fixed and has no `%1`, so a link on a website cannot add arguments. The
//! runtime it starts is the one clients start, and exits when no client comes.

use std::path::{Path, PathBuf};

use emberwick_core::app::{self, RUNTIME_PROTOCOL};

use crate::env::Env;
use crate::system;

/// `Software\Classes\emberwick-runtime`, under HKCU.
pub fn key() -> String {
    format!(r"Software\Classes\{RUNTIME_PROTOCOL}")
}

fn command_key() -> String {
    format!(r"{}\shell\open\command", key())
}

/// What opening the link runs: the runtime as clients start it, nothing from the link.
pub fn command_line(exe: &Path) -> String {
    format!("\"{}\" {}", exe.display(), app::ARG_RUNTIME)
}

/// The values of the registration: key, value name (empty for the default), data.
pub fn entries(exe: &Path) -> [(String, &'static str, String); 3] {
    [
        (key(), "", app::runtime_protocol_title()),
        (key(), "URL Protocol", String::new()),
        (command_key(), "", command_line(exe)),
    ]
}

/// Registers the link for `exe`. An earlier registration goes first, so nothing but
/// these values remains: a `DelegateExecute` or another verb would change what
/// opening the link does.
pub fn apply(env: &Env, exe: &Path) -> Result<(), String> {
    let key = key();
    env.change(
        &format!(
            "URL-Schema {RUNTIME_PROTOCOL}: HKCU\\{key}, Befehl {}",
            command_line(exe)
        ),
        || {
            system::delete_reg_key(&key)?;
            entries(exe)
                .iter()
                .try_for_each(|(sub, name, value)| system::set_reg_string(sub, name, value))
        },
    )
}

/// Removes the link if it starts a program in `install_dir`; one that points
/// elsewhere belongs to another installation.
pub fn remove(env: &Env, install_dir: &Path) -> Result<(), String> {
    let Some(exe) = registered_exe() else {
        return Ok(());
    };
    if !system::is_inside(&exe, install_dir) {
        return Ok(());
    }
    let key = key();
    env.change(
        &format!("URL-Schema {RUNTIME_PROTOCOL} entfernen: HKCU\\{key}"),
        || system::delete_reg_key(&key),
    )
}

/// The program the registered link starts.
pub fn registered_exe() -> Option<PathBuf> {
    program_of(&system::reg_string(&command_key(), "")?)
}

/// The quoted program at the start of a command line.
fn program_of(line: &str) -> Option<PathBuf> {
    let rest = line.trim_start().strip_prefix('"')?;
    let end = rest.find('"')?;
    (end > 0).then(|| PathBuf::from(&rest[..end]))
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Users\Jörg Müller\AppData\Local\Programs\Emberwick\emberwick-runtime.exe";

    #[test]
    fn the_link_starts_the_runtime_without_passing_itself_on() {
        let [(key, title_name, title), (protocol_key, marker, empty), (command_key, default, line)] =
            entries(Path::new(EXE));
        assert_eq!(key, r"Software\Classes\emberwick-runtime");
        assert_eq!((title_name, title.starts_with("URL:")), ("", true));
        assert_eq!((protocol_key, marker, empty.as_str()), (key.clone(), "URL Protocol", ""));
        assert_eq!(command_key, r"Software\Classes\emberwick-runtime\shell\open\command");
        assert_eq!(default, "");
        assert_eq!(line, format!("\"{EXE}\" --runtime"));
        // No placeholder of any kind: the link never reaches the command line.
        assert!(!line.contains('%'), "{line}");
        assert_eq!(program_of(&line).as_deref(), Some(Path::new(EXE)));
    }

    #[test]
    fn the_title_exists_in_both_languages() {
        use emberwick_core::i18n::{self, Lang};
        for (lang, words) in [(Lang::De, "lokale KI-Laufzeit"), (Lang::En, "local AI runtime")] {
            let _lang = i18n::scoped(lang);
            let title = app::runtime_protocol_title();
            assert!(title.starts_with("URL:Emberwick Runtime"), "{title}");
            assert!(title.contains(words), "{title}");
        }
    }

    #[test]
    fn only_a_quoted_program_counts() {
        assert_eq!(program_of(r#"  "C:\a b\c.exe" --runtime"#), Some(PathBuf::from(r"C:\a b\c.exe")));
        assert_eq!(program_of(r"C:\a\c.exe --runtime"), None);
        assert_eq!(program_of(r#""""#), None);
        assert_eq!(program_of(r#""C:\a\c.exe"#), None);
    }

    #[test]
    fn a_dry_run_only_logs() {
        let tmp = emberwick_core::files::TestDir::new("setup-protocol");
        let env = Env::dry_run(tmp.path(), None);
        let before = system::reg_string(&command_key(), "");
        apply(&env, &env.layout.daemon_exe()).unwrap();
        assert_eq!(system::reg_string(&command_key(), ""), before);
        remove(&env, &env.layout.install_dir).unwrap();
        assert_eq!(system::reg_string(&command_key(), ""), before);
    }
}
