//! Opening what the user picked. Files and folders get a grant of their own first
//! (the launcher has no folder of its own to open things from).

use std::path::Path;

use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, w};

use emberwick_core::files::{self, Kind};
use emberwick_core::{app, info, tr, warn};

use super::notes::obsidian_uri;
use super::results::Target;

/// How Enter was pressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum How {
    /// Enter: the default program.
    Open,
    /// Ctrl+Enter: the folder it is in, with it selected.
    Folder,
    /// Shift+Enter on a note in a vault.
    Obsidian,
}

/// Opens `target`; the text says what went wrong. Questions for the assistant
/// are the caller's (they need the IPC window).
pub fn open(target: &Target, how: How) -> Result<(), String> {
    match target {
        Target::App { id } => shell(&format!("shell:AppsFolder\\{id}"), None),
        Target::File { path, .. } | Target::Note { path, .. } | Target::Photo { path } if how == How::Folder => {
            show_in_folder(path)
        }
        Target::Note {
            path,
            vault: Some(_),
        } if how == How::Obsidian => shell(&obsidian_uri(path), None).or_else(|e| {
            warn!("Obsidian nicht erreichbar ({e}), öffne mit dem Standardprogramm");
            open_path(path)
        }),
        Target::File { path, .. } | Target::Note { path, .. } | Target::Photo { path } => open_path(path),
        Target::Web(text) => match crate::circle::text_search_url(text) {
            Some(url) => shell(&url, None),
            None => Ok(()),
        },
        Target::AddFolders => open_app_search_page(),
        // The launcher asks the runtime itself and stays open meanwhile.
        Target::Ask(_) | Target::AddFolder(_) => Ok(()),
    }
}

fn open_path(path: &Path) -> Result<(), String> {
    // Read access to exactly this file or folder, for as long as it is handed over.
    let _grant = files::grant_read(path).map_err(|e| e.to_string())?;
    shell(&path.display().to_string(), None)
}

fn show_in_folder(path: &Path) -> Result<(), String> {
    let _grant = files::grant_read(path).map_err(|e| e.to_string())?;
    if files::probe(path) == Some(Kind::Dir) {
        return shell(&path.display().to_string(), None);
    }
    shell("explorer.exe", Some(&format!("/select,\"{}\"", path.display())))
}

fn open_app_search_page() -> Result<(), String> {
    let exe = emberwick_core::paths::client_exe();
    // A program to start, not a file to open: only whether it is there.
    if files::probe(&exe) != Some(Kind::File) {
        return Err(tr!("Die App ist nicht installiert.", "The app isn't installed.").into());
    }
    std::process::Command::new(&exe)
        .args([app::ARG_PAGE, "suche"])
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}

fn shell(target: &str, args: Option<&str>) -> Result<(), String> {
    let t = HSTRING::from(target);
    let a = args.map(HSTRING::from);
    // SAFETY: the strings outlive the call.
    let r = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &t,
            a.as_ref().map_or(PCWSTR::null(), |a| PCWSTR(a.as_ptr())),
            None,
            SW_SHOWNORMAL,
        )
    };
    // ShellExecute reports success as a value above 32.
    if r.0 as usize > 32 {
        info!("Geöffnet: {}", short(target));
        Ok(())
    } else {
        Err(format!("ShellExecute {}", r.0 as usize))
    }
}

/// Logs show what kind of thing was opened, not the user's file names in full.
fn short(target: &str) -> String {
    match target.split_once(':') {
        Some((scheme, _)) if scheme.len() > 1 => format!("{scheme}:…"),
        _ => Path::new(target)
            .extension()
            .map_or_else(|| "Datei".to_string(), |e| format!("*.{}", e.to_string_lossy())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logs_do_not_carry_file_names() {
        assert_eq!(short(r"C:\Tresor\Geheim.md"), "*.md");
        assert_eq!(short("obsidian://open?path=x"), "obsidian:…");
        assert_eq!(short("shell:AppsFolder\\x"), "shell:…");
        assert_eq!(short(r"C:\Ordner"), "Datei");
    }
}
