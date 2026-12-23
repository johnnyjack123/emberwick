//! Where things live on disk.
//!
//! - Config (roams with the user): `%APPDATA%\Pilotlight\config.toml`
//! - Data (machine-local): `%LOCALAPPDATA%\Pilotlight\` with the history database,
//!   attachments, logs and the default models folder.
//!
//! Development overrides: `PILOTLIGHT_CONFIG_DIR`, `PILOTLIGHT_DATA_DIR`, `PILOTLIGHT_MODELS_DIR`, `PILOTLIGHT_ORT_DLL`,
//! `PILOTLIGHT_RUNTIME_PIPE`, `PILOTLIGHT_RUNTIME_EXE`.
//! Without them, models and ONNX Runtime fall back to the source checkout this crate
//! was built from, so dev builds find the large local assets without setup.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_RoamingAppData, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath,
};
use windows::core::GUID;

use crate::app::APP_ID;

/// Folder name of the ONNX Runtime release inside `third_party/`.
pub const ORT_DIST_DIR: &str = "onnxruntime-win-arm64-1.32.0";
const ORT_DLL: &str = "onnxruntime.dll";

pub const ENV_CONFIG_DIR: &str = "PILOTLIGHT_CONFIG_DIR";
pub const ENV_DATA_DIR: &str = "PILOTLIGHT_DATA_DIR";
pub const ENV_MODELS_DIR: &str = "PILOTLIGHT_MODELS_DIR";
pub const ENV_ORT_DLL: &str = "PILOTLIGHT_ORT_DLL";
/// Pipe of the local AI runtime, as a name or a full `\\.\pipe\…` path. Lets tests
/// run their own runtime next to an installed one.
pub const ENV_RUNTIME_PIPE: &str = "PILOTLIGHT_RUNTIME_PIPE";
/// Executable clients start when the runtime is not running, before the registry.
pub const ENV_RUNTIME_EXE: &str = "PILOTLIGHT_RUNTIME_EXE";

const PIPE_PREFIX: &str = r"\\.\pipe\";

/// `\\.\pipe\Pilotlight.Runtime.<SID>`, or what `PILOTLIGHT_RUNTIME_PIPE` says.
pub fn runtime_pipe() -> String {
    match std::env::var(ENV_RUNTIME_PIPE) {
        Ok(v) if !v.trim().is_empty() => pipe_path(v.trim()),
        _ => user_runtime_pipe(crate::user::current_sid().ok().as_deref()),
    }
}

/// The runtime pipe of the user with `sid`. Pipe names are machine-wide; with the
/// SID in it, a second signed-in user starts their own runtime instead of finding
/// the first user's pipe and being refused. Without a SID (never seen) the bare
/// name still works for a single user.
pub fn user_runtime_pipe(sid: Option<&str>) -> String {
    match sid {
        Some(sid) if !sid.is_empty() => {
            pipe_path(&format!("{}.{sid}", crate::app::RUNTIME_PIPE_NAME))
        }
        _ => pipe_path(crate::app::RUNTIME_PIPE_NAME),
    }
}

/// A full pipe path from a bare name; full paths pass through.
pub fn pipe_path(name: &str) -> String {
    if name
        .get(..PIPE_PREFIX.len())
        .is_some_and(|p| p.eq_ignore_ascii_case(PIPE_PREFIX))
    {
        name.to_string()
    } else {
        format!("{PIPE_PREFIX}{name}")
    }
}

/// `%APPDATA%\Pilotlight`.
pub fn config_dir() -> PathBuf {
    env_path(ENV_CONFIG_DIR)
        .unwrap_or_else(|| known_folder(&FOLDERID_RoamingAppData, "APPDATA").join(APP_ID))
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

/// `%LOCALAPPDATA%\Pilotlight`.
pub fn data_dir() -> PathBuf {
    env_path(ENV_DATA_DIR)
        .unwrap_or_else(|| known_folder(&FOLDERID_LocalAppData, "LOCALAPPDATA").join(APP_ID))
}

pub fn history_db() -> PathBuf {
    data_dir().join("history.db")
}

/// Attachment files; the database stores paths relative to this folder.
pub fn attachments_dir() -> PathBuf {
    data_dir().join("attachments")
}

/// Where the circle worker leaves a selection for the assistant
/// ([`crate::ipc::Command::AskAbout`]); the assistant deletes it after reading.
pub fn handoff_dir() -> PathBuf {
    data_dir().join("handoff")
}

pub fn logs_dir() -> PathBuf {
    data_dir().join("logs")
}

/// OCR and speech models (`ocr\`, `stt\`).
pub fn models_dir() -> PathBuf {
    if let Some(p) = env_path(ENV_MODELS_DIR) {
        return p;
    }
    let installed = data_dir().join("models");
    if installed.is_dir() {
        return installed;
    }
    dev_checkout()
        .map(|root| root.join("models"))
        .filter(|p| p.is_dir())
        .unwrap_or(installed)
}

/// `onnxruntime.dll`, loaded at runtime by the OCR and speech engines.
pub fn ort_dll() -> PathBuf {
    if let Some(p) = env_path(ENV_ORT_DLL) {
        return p;
    }
    let shipped = exe_dir().map(|d| d.join(ORT_DLL));
    if let Some(p) = shipped.as_ref().filter(|p| p.is_file()) {
        return p.clone();
    }
    dev_checkout()
        .map(|root| {
            root.join("third_party")
                .join(ORT_DIST_DIR)
                .join("lib")
                .join(ORT_DLL)
        })
        .filter(|p| p.is_file())
        .or(shipped)
        .unwrap_or_else(|| PathBuf::from(ORT_DLL))
}

/// Folder of the running executable.
pub fn exe_dir() -> Option<PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(Path::to_path_buf)
}

/// `pilotlight-app.exe` next to the running executable.
pub fn client_exe() -> PathBuf {
    exe_dir()
        .unwrap_or_default()
        .join(crate::app::CLIENT_EXE_NAME)
}

/// The source checkout this crate was compiled in, if it still exists.
///
/// Inside a git worktree (`<checkout>\.claude\worktrees\<name>`) the large local
/// assets only exist in the main checkout, so the worktree part is stripped.
pub fn dev_checkout() -> Option<PathBuf> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).parent()?.parent()?;
    let root = strip_worktree(root);
    root.is_dir().then_some(root)
}

fn strip_worktree(root: &Path) -> PathBuf {
    let parts: Vec<Component> = root.components().collect();
    for i in 0..parts.len().saturating_sub(1) {
        let is_claude = parts[i].as_os_str().eq_ignore_ascii_case(".claude");
        let is_worktrees = parts[i + 1].as_os_str().eq_ignore_ascii_case("worktrees");
        if is_claude && is_worktrees {
            return parts[..i].iter().collect();
        }
    }
    root.to_path_buf()
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn known_folder(id: &GUID, env_fallback: &str) -> PathBuf {
    // SAFETY: on success the buffer is ours and freed with CoTaskMemFree.
    unsafe {
        if let Ok(pwstr) = SHGetKnownFolderPath(id, KNOWN_FOLDER_FLAG(0), None) {
            let path = crate::from_wide_ptr(pwstr.0);
            CoTaskMemFree(Some(pwstr.0 as *const _));
            if !path.is_empty() {
                return PathBuf::from(path);
            }
        }
    }
    // Only reachable in broken profiles; the environment is the next best source.
    PathBuf::from(std::env::var_os(env_fallback).unwrap_or_else(|| OsString::from(".")))
}

/// Creates `dir` (and parents) if missing.
pub fn ensure_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn known_folders_resolve_to_absolute_app_dirs() {
        let cfg = known_folder(&FOLDERID_RoamingAppData, "APPDATA");
        let data = known_folder(&FOLDERID_LocalAppData, "LOCALAPPDATA");
        assert!(cfg.is_absolute() && cfg.is_dir(), "{cfg:?}");
        assert!(data.is_absolute() && data.is_dir(), "{data:?}");
        assert_ne!(cfg, data);
    }

    #[test]
    fn worktree_suffix_is_stripped() {
        let wt = Path::new(r"C:\src\pilotlight\.claude\worktrees\agent-1");
        assert_eq!(strip_worktree(wt), PathBuf::from(r"C:\src\pilotlight"));
        let plain = Path::new(r"C:\src\pilotlight");
        assert_eq!(strip_worktree(plain), plain.to_path_buf());
    }

    #[test]
    fn pipe_names_get_the_pipe_prefix_once() {
        assert_eq!(
            pipe_path("Pilotlight.Runtime"),
            r"\\.\pipe\Pilotlight.Runtime"
        );
        assert_eq!(pipe_path(r"\\.\pipe\x"), r"\\.\pipe\x");
        assert_eq!(pipe_path(r"\\.\PIPE\x"), r"\\.\PIPE\x");
        assert_eq!(pipe_path("Überall"), r"\\.\pipe\Überall");
    }

    #[test]
    fn the_runtime_pipe_belongs_to_the_user() {
        assert_eq!(
            user_runtime_pipe(Some("S-1-5-21-1-2-3-1001")),
            r"\\.\pipe\Pilotlight.Runtime.S-1-5-21-1-2-3-1001"
        );
        assert_eq!(user_runtime_pipe(None), r"\\.\pipe\Pilotlight.Runtime");
        if std::env::var_os(ENV_RUNTIME_PIPE).is_none() {
            let sid = crate::user::current_sid().unwrap();
            assert_eq!(runtime_pipe(), user_runtime_pipe(Some(&sid)));
        }
    }

    #[test]
    fn derived_paths_live_under_their_roots() {
        assert!(config_file().starts_with(config_dir()));
        for p in [history_db(), attachments_dir(), logs_dir()] {
            assert!(p.starts_with(data_dir()), "{p:?}");
        }
        assert!(ort_dll().ends_with(ORT_DLL));
    }
}
