//! Where things live on disk.
//!
//! - Config (roams with the user): `%APPDATA%\Emberwick\config.toml`
//! - Data (machine-local): `%LOCALAPPDATA%\Emberwick\` with one folder per purpose, so each
//!   process can be given exactly the folders it needs ([`crate::files`]): `history\` (database
//!   and attachments), `handoff\`, `cache\`, `logs\`, `index\` and the default `models\`.
//! - Temporary files: `%TEMP%\Emberwick\` (the Lens page in `lens\`).
//!
//! Development overrides: `EMBERWICK_CONFIG_DIR`, `EMBERWICK_DATA_DIR`, `EMBERWICK_MODELS_DIR`, `EMBERWICK_ORT_DLL`,
//! `EMBERWICK_RUNTIME_PIPE`, `EMBERWICK_RUNTIME_EXE`.
//! Without them, models and ONNX Runtime fall back to the source checkout this crate
//! was built from, so dev builds find the large local assets without setup.

use std::ffi::OsString;
use std::path::{Component, Path, PathBuf};
use std::sync::OnceLock;

use windows::Win32::System::Com::CoTaskMemFree;
use windows::Win32::UI::Shell::{
    FOLDERID_LocalAppData, FOLDERID_RoamingAppData, KNOWN_FOLDER_FLAG, SHGetKnownFolderPath,
};
use windows::core::GUID;

use crate::app::APP_ID;

/// Folder name of the ONNX Runtime release inside `third_party/`.
pub const ORT_DIST_DIR: &str = "onnxruntime-win-arm64-1.32.0";
const ORT_DLL: &str = "onnxruntime.dll";

pub const ENV_CONFIG_DIR: &str = "EMBERWICK_CONFIG_DIR";
pub const ENV_DATA_DIR: &str = "EMBERWICK_DATA_DIR";
pub const ENV_MODELS_DIR: &str = "EMBERWICK_MODELS_DIR";
pub const ENV_ORT_DLL: &str = "EMBERWICK_ORT_DLL";
/// Pipe of the local AI runtime, as a name or a full `\\.\pipe\…` path. Lets tests
/// run their own runtime next to an installed one.
pub const ENV_RUNTIME_PIPE: &str = "EMBERWICK_RUNTIME_PIPE";
/// Executable clients start when the runtime is not running, before the registry.
pub const ENV_RUNTIME_EXE: &str = "EMBERWICK_RUNTIME_EXE";

const PIPE_PREFIX: &str = r"\\.\pipe\";

/// The runtime pipe of the user this process runs as ([`user_runtime_pipe`] of
/// [`runtime_account`]), or what `EMBERWICK_RUNTIME_PIPE` says.
pub fn runtime_pipe() -> String {
    match std::env::var(ENV_RUNTIME_PIPE) {
        Ok(v) if !v.trim().is_empty() => pipe_path(v.trim()),
        _ => own_runtime_pipe().clone(),
    }
}

/// Looked up once: the account of a process does not change, and a lookup may ask
/// the domain.
fn own_runtime_pipe() -> &'static String {
    static PIPE: OnceLock<String> = OnceLock::new();
    PIPE.get_or_init(|| user_runtime_pipe(runtime_account().as_deref()))
}

/// Whose runtime this process uses: the account of its token (`DOMAIN\name`,
/// [`crate::user::current_account`]); if Windows cannot name it, `USERDOMAIN\USERNAME`
/// from the environment; without those (some service contexts) the SID.
///
/// The token comes first because every process inherits its environment from whoever
/// started it: with the variables, a client could start a second runtime of the same
/// user under another name, working on the same data. Clients that cannot ask Windows
/// (an Obsidian plugin without `child_process`) take the variables, which Windows sets
/// at sign-in from the same account; the name ignores the case of A–Z, in which they
/// may differ (see `docs/runtime-api.md`, "Pipe-Name").
pub fn runtime_account() -> Option<String> {
    crate::user::current_account()
        .ok()
        .or_else(|| {
            env_account(
                std::env::var("USERDOMAIN").ok().as_deref(),
                std::env::var("USERNAME").ok().as_deref(),
            )
        })
        .or_else(|| crate::user::current_sid().ok())
}

/// `DOMAIN\name` from the variables, if both are set.
fn env_account(domain: Option<&str>, name: Option<&str>) -> Option<String> {
    match (domain, name) {
        (Some(d), Some(n)) if !d.is_empty() && !n.is_empty() => Some(format!("{d}\\{n}")),
        _ => None,
    }
}

/// The runtime pipe of `account` (`DOMAIN\name`): `\\.\pipe\Emberwick.Runtime.` and
/// [`account_hash`]. Pipe names are machine-wide; with the account in it, a second
/// signed-in user starts their own runtime instead of finding the first user's pipe
/// and being refused. The name is no protection: the access list and
/// `FILE_FLAG_FIRST_PIPE_INSTANCE` are. Without an account (never seen) the bare name
/// still works for a single user.
pub fn user_runtime_pipe(account: Option<&str>) -> String {
    match account {
        Some(a) if !a.is_empty() => pipe_path(&format!(
            "{}.{}",
            crate::app::RUNTIME_PIPE_NAME,
            account_hash(a)
        )),
        _ => pipe_path(crate::app::RUNTIME_PIPE_NAME),
    }
}

/// The first 16 hex digits (lowercase) of SHA-256 over the UTF-8 bytes of `account`
/// with A–Z turned into a–z and every other character kept. Only ASCII, so every
/// language computes the same: full Unicode lowercasing differs between libraries and
/// versions. A hash keeps the name short, free of `\` and spaces, and does not show
/// the user name in the machine's list of pipes.
pub fn account_hash(account: &str) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(account.to_ascii_lowercase().as_bytes())
        .iter()
        .take(8)
        .map(|b| format!("{b:02x}"))
        .collect()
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

/// `%APPDATA%\Emberwick`.
pub fn config_dir() -> PathBuf {
    env_path(ENV_CONFIG_DIR)
        .unwrap_or_else(|| known_folder(&FOLDERID_RoamingAppData, "APPDATA").join(APP_ID))
}

pub fn config_file() -> PathBuf {
    config_dir().join("config.toml")
}

/// `%LOCALAPPDATA%\Emberwick`.
pub fn data_dir() -> PathBuf {
    env_path(ENV_DATA_DIR)
        .unwrap_or_else(|| known_folder(&FOLDERID_LocalAppData, "LOCALAPPDATA").join(APP_ID))
}

/// Whether `EMBERWICK_DATA_DIR` moves the data to a folder other than the user's own
/// `%LOCALAPPDATA%\Emberwick`. Overrides that would decide approvals only count then: they
/// reach a test folder, never the approvals of the user (a program that starts its own copy
/// of the runtime with them gains nothing).
pub fn data_dir_redirected() -> bool {
    let own = known_folder(&FOLDERID_LocalAppData, "LOCALAPPDATA").join(APP_ID);
    redirected(env_path(ENV_DATA_DIR).as_deref(), &own)
}

fn redirected(over: Option<&Path>, own: &Path) -> bool {
    over.is_some_and(|over| !crate::files::same_location(over, own))
}

/// Folder names below the data folder.
pub const HISTORY: &str = "history";
pub const HANDOFF: &str = "handoff";
pub const CACHE: &str = "cache";
pub const LOGS: &str = "logs";
pub const MODELS: &str = "models";
pub const INDEX: &str = "index";
/// The runtime modules' own data ([`crate::files::Role::Runtime`]).
pub const MODULES: &str = "modules";
/// Below [`temp_dir`].
pub const LENS: &str = "lens";
pub const HISTORY_DB: &str = "history.db";
pub const ATTACHMENTS: &str = "attachments";

/// The history database with its SQLite side files and the attachments; a folder of
/// its own, so the processes that keep the history get exactly this.
pub fn history_dir() -> PathBuf {
    data_dir().join(HISTORY)
}

pub fn history_db() -> PathBuf {
    history_dir().join(HISTORY_DB)
}

/// Attachment files; the database stores paths relative to this folder.
pub fn attachments_dir() -> PathBuf {
    history_dir().join(ATTACHMENTS)
}

/// Where the circle worker leaves a selection for the assistant
/// ([`crate::ipc::Command::AskAbout`]); the assistant deletes it after reading.
pub fn handoff_dir() -> PathBuf {
    data_dir().join(HANDOFF)
}

/// Caches that can be fetched again (the model list of the LLM service).
pub fn cache_dir() -> PathBuf {
    data_dir().join(CACHE)
}

/// The launcher's own cache (the programs in Start), inside [`cache_dir`].
pub fn launcher_cache_dir() -> PathBuf {
    cache_dir().join(LAUNCHER_CACHE)
}

pub const LAUNCHER_CACHE: &str = "launcher";

pub fn logs_dir() -> PathBuf {
    data_dir().join(LOGS)
}

/// The search indexes of the local AI runtime.
pub fn index_dir() -> PathBuf {
    data_dir().join(INDEX)
}

/// `%TEMP%\Emberwick`.
// Only the location: the folders below it are created and used through the guard, and
// fsguard's own temp files are not wanted here (the Lens page outlives the process).
#[allow(clippy::disallowed_methods)]
pub fn temp_dir() -> PathBuf {
    std::env::temp_dir().join(APP_ID) // fsguard: allow(only the location of %TEMP%\Emberwick)
}

/// The Lens page of the screen search; the browser loads it after the worker has exited.
pub fn lens_dir() -> PathBuf {
    temp_dir().join(LENS)
}

fn is_dir(p: &Path) -> bool {
    crate::files::probe(p) == Some(crate::files::Kind::Dir)
}

fn is_file(p: &Path) -> bool {
    crate::files::probe(p) == Some(crate::files::Kind::File)
}

/// OCR and speech models (`ocr\`, `stt\`).
pub fn models_dir() -> PathBuf {
    if let Some(p) = env_path(ENV_MODELS_DIR) {
        return p;
    }
    let installed = data_dir().join(MODELS);
    if is_dir(&installed) {
        return installed;
    }
    dev_checkout()
        .map(|root| root.join("models"))
        .filter(|p| is_dir(p))
        .unwrap_or(installed)
}

/// `onnxruntime.dll`, loaded at runtime by the OCR and speech engines.
pub fn ort_dll() -> PathBuf {
    if let Some(p) = env_path(ENV_ORT_DLL) {
        return p;
    }
    let shipped = exe_dir().map(|d| d.join(ORT_DLL));
    if let Some(p) = shipped.as_ref().filter(|p| is_file(p)) {
        return p.clone();
    }
    dev_checkout()
        .map(|root| {
            root.join("third_party")
                .join(ORT_DIST_DIR)
                .join("lib")
                .join(ORT_DLL)
        })
        .filter(|p| is_file(p))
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

/// `emberwick-app.exe` next to the running executable.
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
    is_dir(&root).then_some(root)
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_another_data_folder_counts_as_redirected() {
        crate::files::init_for_tests();
        let tmp = crate::files::TestDir::new("redirected");
        let own = tmp.join("Emberwick");
        crate::files::create_dirs(&own).unwrap();
        assert!(!redirected(None, &own));
        // The user's own folder, spelled differently, is no redirection.
        let upper = PathBuf::from(own.display().to_string().to_uppercase());
        assert!(!redirected(Some(&upper), &own));
        assert!(!redirected(Some(&own.join("")), &own));
        assert!(redirected(Some(&tmp.join("test-data")), &own));
    }

    #[test]
    fn known_folders_resolve_to_absolute_app_dirs() {
        let cfg = known_folder(&FOLDERID_RoamingAppData, "APPDATA");
        let data = known_folder(&FOLDERID_LocalAppData, "LOCALAPPDATA");
        let guard = fsguard::Guard::new();
        for dir in [&cfg, &data] {
            assert!(dir.is_absolute(), "{dir:?}");
            // Registering a root fails for a folder that does not exist.
            guard.add_root(dir, fsguard::Perms::READ).unwrap();
        }
        assert_ne!(cfg, data);
    }

    #[test]
    fn worktree_suffix_is_stripped() {
        let wt = Path::new(r"C:\src\emberwick\.claude\worktrees\agent-1");
        assert_eq!(strip_worktree(wt), PathBuf::from(r"C:\src\emberwick"));
        let plain = Path::new(r"C:\src\emberwick");
        assert_eq!(strip_worktree(plain), plain.to_path_buf());
    }

    #[test]
    fn pipe_names_get_the_pipe_prefix_once() {
        assert_eq!(
            pipe_path("Emberwick.Runtime"),
            r"\\.\pipe\Emberwick.Runtime"
        );
        assert_eq!(pipe_path(r"\\.\pipe\x"), r"\\.\pipe\x");
        assert_eq!(pipe_path(r"\\.\PIPE\x"), r"\\.\PIPE\x");
        assert_eq!(pipe_path("Überall"), r"\\.\pipe\Überall");
    }

    /// The test vectors of `docs/runtime-api.md` ("Pipe-Name"); other languages
    /// reimplement the name from them.
    #[test]
    fn the_runtime_pipe_belongs_to_the_account() {
        let vectors = [
            (r"DESKTOP-ABC123\Jonas", r"\\.\pipe\Emberwick.Runtime.754cd07360a89ac4"),
            (r"desktop-abc123\JONAS", r"\\.\pipe\Emberwick.Runtime.754cd07360a89ac4"),
            // Only A–Z change case: Ö stays as it is.
            (r"AzureAD\JörgÖlmann", r"\\.\pipe\Emberwick.Runtime.11130cd084906963"),
            (r"CONTOSO\j.doe", r"\\.\pipe\Emberwick.Runtime.a71cbf2098e9dbb7"),
        ];
        for (account, pipe) in vectors {
            assert_eq!(user_runtime_pipe(Some(account)), pipe, "{account}");
        }
        assert_ne!(
            user_runtime_pipe(Some(r"AzureAD\JörgÖlmann")),
            user_runtime_pipe(Some(r"AzureAD\JörgöLmann"))
        );
        assert_eq!(user_runtime_pipe(None), r"\\.\pipe\Emberwick.Runtime");
        assert_eq!(user_runtime_pipe(Some("")), r"\\.\pipe\Emberwick.Runtime");
        if std::env::var_os(ENV_RUNTIME_PIPE).is_none() {
            let account = crate::user::current_account().unwrap();
            assert_eq!(runtime_pipe(), user_runtime_pipe(Some(&account)));
            // What a client computes from its environment, as the docs describe it.
            if let Some(env) = env_account(
                std::env::var("USERDOMAIN").ok().as_deref(),
                std::env::var("USERNAME").ok().as_deref(),
            ) {
                assert_eq!(user_runtime_pipe(Some(&env)), runtime_pipe());
            }
        }
    }

    #[test]
    fn the_environment_names_an_account_only_with_both_variables() {
        assert_eq!(
            env_account(Some("PC"), Some("jonas")).as_deref(),
            Some(r"PC\jonas")
        );
        assert_eq!(env_account(None, Some("jonas")), None);
        assert_eq!(env_account(Some("PC"), Some("")), None);
        assert_eq!(env_account(Some(""), None), None);
    }

    #[test]
    fn derived_paths_live_under_their_roots() {
        assert!(config_file().starts_with(config_dir()));
        for p in [history_db(), attachments_dir(), logs_dir(), cache_dir(), index_dir()] {
            assert!(p.starts_with(data_dir()), "{p:?}");
        }
        assert!(history_db().starts_with(history_dir()));
        assert!(attachments_dir().starts_with(history_dir()));
        assert!(lens_dir().starts_with(temp_dir()));
        assert!(ort_dll().ends_with(ORT_DLL));
    }
}
