//! Every file access of every Emberwick program goes through this module. It wraps
//! fsguard (<https://github.com/johnnyjack123/fsguard>), a guard that denies everything
//! until roots are registered, so a wrong path, an empty variable or an unchecked name
//! from outside cannot reach a file the program did not register.
//!
//! - Each process calls [`init`] once at startup with its [`Role`]. [`policy`] says which
//!   folders a role gets and with which permissions; it is the only place that decides
//!   that. The policy per role is described in `docs/files.md`.
//! - Code reads and writes through the functions here ([`read`], [`write`], [`open`],
//!   [`list_dir`], [`delete_file`] …), never through `std::fs`; clippy's
//!   `disallowed_methods` and the bypass scan check that.
//! - Code that hands a path to a library which opens the file itself (ONNX Runtime,
//!   SQLite, the shell, the browser) calls [`check`] first.
//! - Files the user names (command line, dialogs, runtime clients) get a grant of their
//!   own ([`grant_read`], [`write_user_file`]), revoked after use.
//!
//! Safety nets: writes are atomic; every folder Emberwick creates carries fsguard's
//! ownership marker with Emberwick's own id ([`MARKER_ID`]), and recursive deletes need it
//! ([`remove_owned_dir`]); markers of fsguard 0.1.0 are upgraded ([`upgrade_own_markers`]);
//! the circuit breaker of `delete_tree` stays at its defaults unless a call says why; names
//! from outside are joined with [`safe_join`]; sensitive names ([`DENY`]) are never touched.

use std::fmt;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

pub use fsguard::{
    Code, DeleteStats, DirEntry, Grant, Guard, Kind, MARKER, Metadata, Op, OpenMode, Perms,
    TreeOptions,
};
use fsguard::{DirOptions, MoveOptions, RootOptions, WriteOptions};

use crate::app::DISPLAY_NAME;
use crate::paths;
use crate::tr;

mod markers;
pub use markers::Upgraded;

/// Never touched below any root, whatever the role: version control, secrets and keys.
pub const DENY: &[&str] = &[".git", ".env", ".env.*", "*.key", "*.pem", "*.pfx", "*.p12"];

/// The id in Emberwick's ownership markers (`fsguard-owned:Emberwick`). fsguard accepts a
/// marker only with its guard's id, so a recursive delete never takes a folder that another
/// program using fsguard marked as its own, nor the other way round.
pub const MARKER_ID: &str = crate::app::APP_ID;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// A refused or failed file operation. `Display` is for the user (German or English);
/// [`FileError::code`] is the stable reason.
#[derive(Debug)]
pub struct FileError {
    code: Code,
    path: PathBuf,
    // Boxed: keeps `Result<T, FileError>` small on the happy path.
    inner: Option<Box<fsguard::Error>>,
}

pub type Result<T, E = FileError> = std::result::Result<T, E>;

impl FileError {
    /// An error of `code` for `path`, for checks made outside fsguard.
    pub fn from_code(code: Code, path: impl Into<PathBuf>) -> FileError {
        FileError::new(code, path)
    }

    fn new(code: Code, path: impl Into<PathBuf>) -> FileError {
        FileError {
            code,
            path: path.into(),
            inner: None,
        }
    }

    /// The fsguard reason code (`outside-roots`, `not-found` …).
    pub fn code(&self) -> Code {
        self.code
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn is_not_found(&self) -> bool {
        self.code == Code::NotFound
    }

    /// The policy refused the operation: a bug or a wrong path, not a missing file.
    pub fn is_denied(&self) -> bool {
        self.code.is_denial()
            || matches!(
                self.code,
                Code::MarkerMissing | Code::DeleteLimitExceeded | Code::InvalidPolicy
            )
    }

    fn io_kind(&self) -> io::ErrorKind {
        match self.code {
            Code::NotFound => io::ErrorKind::NotFound,
            Code::AlreadyExists => io::ErrorKind::AlreadyExists,
            Code::IsADirectory => io::ErrorKind::IsADirectory,
            Code::NotADirectory => io::ErrorKind::NotADirectory,
            Code::DirectoryNotEmpty => io::ErrorKind::DirectoryNotEmpty,
            Code::CrossDevice => io::ErrorKind::CrossesDevices,
            Code::InvalidPath
            | Code::AmbiguousPath
            | Code::DeviceNamespace
            | Code::AlternateDataStream
            | Code::TrailingDotOrSpace
            | Code::DeviceName
            | Code::AbsolutePath
            | Code::ParentReference => io::ErrorKind::InvalidInput,
            _ if self.is_denied() => io::ErrorKind::PermissionDenied,
            _ => match self
                .inner
                .as_deref()
                .and_then(std::error::Error::source)
                .and_then(|s| s.downcast_ref::<io::Error>())
            {
                Some(e) => e.kind(),
                None => io::ErrorKind::Other,
            },
        }
    }
}

impl From<fsguard::Error> for FileError {
    fn from(e: fsguard::Error) -> FileError {
        FileError {
            code: e.code(),
            path: e.path().to_path_buf(),
            inner: Some(Box::new(e)),
        }
    }
}

impl From<FileError> for io::Error {
    fn from(e: FileError) -> io::Error {
        io::Error::new(e.io_kind(), e)
    }
}

impl fmt::Display for FileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let path = self.path.display();
        let code = self.code.as_str();
        let text = match self.code {
            Code::NotFound => tr!(
                "„{path}“ gibt es nicht.",
                "\"{path}\" doesn't exist.",
                path = path
            ),
            Code::AlreadyExists => tr!(
                "„{path}“ gibt es schon.",
                "\"{path}\" already exists.",
                path = path
            ),
            Code::MarkerMissing => tr!(
                "„{path}“ wurde nicht von {name} angelegt und wird deshalb nicht gelöscht.",
                "\"{path}\" wasn't created by {name}, so it isn't deleted.",
                path = path,
                name = DISPLAY_NAME
            ),
            Code::DeleteLimitExceeded => tr!(
                "„{path}“ ist größer als erwartet und wird deshalb nicht gelöscht.",
                "\"{path}\" is larger than expected, so it isn't deleted.",
                path = path
            ),
            c if c.is_denial() || c == Code::InvalidPolicy => tr!(
                "{name} darf auf „{path}“ nicht zugreifen ({code}).",
                "{name} may not access \"{path}\" ({code}).",
                name = DISPLAY_NAME,
                path = path,
                code = code
            ),
            Code::InvalidPath
            | Code::AmbiguousPath
            | Code::DeviceNamespace
            | Code::AlternateDataStream
            | Code::TrailingDotOrSpace
            | Code::DeviceName
            | Code::AbsolutePath
            | Code::ParentReference => tr!(
                "Ungültiger Dateiname „{path}“ ({code}).",
                "Invalid file name \"{path}\" ({code}).",
                path = path,
                code = code
            ),
            _ => {
                let cause = self
                    .inner
                    .as_deref()
                    .and_then(std::error::Error::source)
                    .map_or_else(|| code.to_string(), ToString::to_string);
                tr!(
                    "„{path}“: {cause}",
                    "\"{path}\": {cause}",
                    path = path,
                    cause = cause
                )
            }
        };
        f.write_str(&text)
    }
}

impl std::error::Error for FileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.inner
            .as_deref()
            .map(|e| e as &(dyn std::error::Error + 'static))
    }
}

// ---------------------------------------------------------------------------
// Roles and their policy
// ---------------------------------------------------------------------------

/// What a process is; decides its roots.
#[derive(Clone, Debug)]
pub enum Role {
    /// The resident process: its log and the settings.
    Daemon,
    /// `--circle`: screen search.
    Circle,
    /// `--assist`: the pill.
    Assist,
    /// `--launcher`: the search window. No data folder but its own cache: every
    /// result it opens gets a grant of its own.
    Launcher,
    /// `emberwick-app.exe`: history, settings and models.
    App,
    /// The local AI runtime.
    Runtime,
    /// `emberwick-runtime-manager.exe`: the runtime's modules, models, approvals and index.
    Manager,
    /// `emberwick-runtime-manager.exe --consent`: only shows a consent request.
    ManagerConsent,
    /// `emberwick.exe --rpc`: reads the settings; a parameter file gets a grant of its own.
    Rpc,
    /// The Explorer entry (`emberwick_shell.dll`) inside explorer.exe: reads the settings
    /// for the language. Creates no folder and keeps no log open in Explorer.
    Shell,
    /// Install, update and uninstall.
    Setup(Box<SetupPaths>),
    /// The setup's elevated helper that trusts the certificate: its log and its own
    /// file (which carries the certificate).
    Elevated(PathBuf),
    /// Build tools and examples: no roots; every file they touch gets a grant of its own.
    Tool,
}

impl Role {
    fn log(&self, layout: &Layout) -> Option<(PathBuf, &'static str)> {
        let name = match self {
            Role::Daemon => "daemon",
            Role::Circle => "circle",
            Role::Assist => "assist",
            Role::Launcher => "launcher",
            Role::App => "app",
            Role::Runtime => "runtime",
            Role::Manager | Role::ManagerConsent => "manager",
            Role::Setup(s) => return Some((s.logs_dir.clone(), "setup")),
            Role::Elevated(_) => "setup",
            Role::Rpc | Role::Shell | Role::Tool => return None,
        };
        Some((layout.logs_dir(), name))
    }
}

/// The folders of the app, as [`policy`] sees them. [`Layout::current`] takes them from
/// [`crate::paths`]; tests build their own below a temporary folder.
#[derive(Clone, Debug)]
pub struct Layout {
    pub config_dir: PathBuf,
    pub data_dir: PathBuf,
    pub models_dir: PathBuf,
    /// `%TEMP%\Emberwick`.
    pub temp_dir: PathBuf,
    pub ort_dll: PathBuf,
}

impl Layout {
    pub fn current() -> Layout {
        Layout {
            config_dir: paths::config_dir(),
            data_dir: paths::data_dir(),
            models_dir: paths::models_dir(),
            temp_dir: paths::temp_dir(),
            ort_dll: paths::ort_dll(),
        }
    }

    /// Everything below `dir`, as tests need it.
    pub fn below(dir: &Path) -> Layout {
        let data_dir = dir.join("data");
        Layout {
            config_dir: dir.join("config"),
            models_dir: data_dir.join(paths::MODELS),
            data_dir,
            temp_dir: dir.join("temp"),
            ort_dll: dir.join("onnxruntime.dll"),
        }
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.data_dir.join(paths::LOGS)
    }
    pub fn history_dir(&self) -> PathBuf {
        self.data_dir.join(paths::HISTORY)
    }
    pub fn handoff_dir(&self) -> PathBuf {
        self.data_dir.join(paths::HANDOFF)
    }
    pub fn cache_dir(&self) -> PathBuf {
        self.data_dir.join(paths::CACHE)
    }
    pub fn index_dir(&self) -> PathBuf {
        self.data_dir.join(paths::INDEX)
    }
    pub fn modules_dir(&self) -> PathBuf {
        self.data_dir.join(paths::MODULES)
    }
    pub fn lens_dir(&self) -> PathBuf {
        self.temp_dir.join(paths::LENS)
    }
}

/// Where the setup works; see `emberwick-setup`'s `env::Layout`.
#[derive(Clone, Debug)]
pub struct SetupPaths {
    /// `%LOCALAPPDATA%\Programs\Emberwick`.
    pub install_dir: PathBuf,
    pub start_menu_link: PathBuf,
    /// The runtime manager's entry next to it.
    pub runtime_menu_link: PathBuf,
    pub config_dir: PathBuf,
    /// The user's settings, read also in a dry run (then outside `config_dir`).
    pub config_source: PathBuf,
    pub data_dir: PathBuf,
    pub models_dir: PathBuf,
    /// A dry run only checks the real models folder.
    pub models_read_only: bool,
    pub logs_dir: PathBuf,
    /// Unpacked package for the registration; removed afterwards.
    pub scratch: PathBuf,
    /// The running setup or uninstaller, which carries the payload.
    pub own_exe: PathBuf,
    /// Installing creates the program, settings and scratch folders; an uninstall
    /// only works on what is there.
    pub installing: bool,
}

/// One root of a role.
#[derive(Clone, Debug)]
pub struct RootSpec {
    pub name: &'static str,
    pub path: PathBuf,
    pub perms: Perms,
    /// Created (with ownership markers) when missing; otherwise registered only if it
    /// exists.
    pub create: bool,
}

fn spec(name: &'static str, path: PathBuf, perms: Perms, create: bool) -> RootSpec {
    RootSpec {
        name,
        path,
        perms,
        create,
    }
}

fn perms(list: &[Perms]) -> Perms {
    list.iter().fold(Perms::NONE, |a, &p| a | p)
}

/// Log files are appended to; `rename` and `delete` only rotate the full file to
/// `<name>.old.log`, replacing the previous one.
pub fn log_perms() -> Perms {
    perms(&[Perms::CREATE, Perms::MODIFY, Perms::RENAME, Perms::DELETE])
}

/// The roots of `role`. Least privilege: every permission beyond `read` is needed by
/// something the role does today; `delete` and `rename` say why.
pub fn policy(role: &Role, l: &Layout) -> Vec<RootSpec> {
    let (r, c, m, d, rn) = (
        Perms::READ,
        Perms::CREATE,
        Perms::MODIFY,
        Perms::DELETE,
        Perms::RENAME,
    );
    // The default models folder is ours and may be created; an override or the
    // development checkout is only used when it exists.
    let own_models = l.models_dir == l.data_dir.join(paths::MODELS);
    let logs = spec("logs", l.logs_dir(), log_perms(), true);
    let config_read = spec("config", l.config_dir.clone(), r, true);
    let models_read = spec("models", l.models_dir.clone(), r, own_models);
    let ort = spec("onnxruntime", l.ort_dll.clone(), r, false);
    match role {
        Role::Daemon => vec![logs, config_read],
        Role::Circle => vec![
            logs,
            config_read,
            models_read,
            ort,
            // `delete`: a part of the selection that is missing this time goes, so
            // the assistant cannot pair a new image with older text.
            spec("handoff", l.handoff_dir(), perms(&[c, m, d]), true),
            // The browser loads the page after the worker has exited, so it stays;
            // `read` and `delete` let the next search remove stale pages.
            spec("lens", l.lens_dir(), perms(&[r, c, d]), true),
        ],
        Role::Assist => vec![
            logs,
            config_read,
            models_read,
            ort,
            // `delete`: purging conversations older than the user's setting, and
            // SQLite removing its `-wal`/`-shm` files.
            spec("history", l.history_dir(), perms(&[r, c, m, d]), true),
            // `delete`: the selection is taken once.
            spec("handoff", l.handoff_dir(), perms(&[r, d]), true),
            spec("cache", l.cache_dir(), perms(&[r, c, m]), true),
        ],
        Role::App => vec![
            // `read`: the info page shows and opens the app's folders.
            spec("data", l.data_dir.clone(), r, true),
            spec("logs", l.logs_dir(), perms(&[r]) | log_perms(), true),
            spec("config", l.config_dir.clone(), perms(&[r, c, m]), true),
            // `delete`: deleting conversations and SQLite's side files.
            spec("history", l.history_dir(), perms(&[r, c, m, d]), true),
            // Downloads go to `<file>.part` and are renamed into place once verified;
            // a failed or cancelled part is deleted.
            spec(
                "models",
                l.models_dir.clone(),
                perms(&[r, c, m, rn, d]),
                own_models,
            ),
            spec("cache", l.cache_dir(), perms(&[r, c, m]), true),
            // Dictation in the history's reply field recognizes speech in this process.
            ort,
        ],
        Role::Runtime => vec![
            logs,
            config_read,
            models_read,
            ort,
            // `delete`: index databases are rebuilt and removed with their folders.
            spec("index", l.index_dir(), perms(&[r, c, m, d]), true),
            // The modules' own data (`modules\<id>`); `delete` as for the index.
            spec("modules", l.modules_dir(), perms(&[r, c, m, d]), true),
        ],
        Role::Manager => vec![
            logs,
            // `modify`: the embedding model and the module switches. The setup writes the
            // file, so nothing new is created here.
            spec("config", l.config_dir.clone(), perms(&[r, m]), true),
            // As in the app: verified downloads are renamed from `<file>.part` into place and
            // a failed part is deleted; `delete` also removes the packages of a module the
            // user uninstalls.
            spec("models", l.models_dir.clone(), model_download_perms(), own_models),
            // Only `delete`: uninstalling a module removes its data folders, after the runtime
            // gave up what it held there. Nothing in them is read or written.
            spec("index", l.index_dir(), d, false),
            spec("modules", l.modules_dir(), d, false),
        ],
        // The dialog only reads the language and the theme; the answer goes over the pipe.
        Role::ManagerConsent => vec![logs, config_read],
        Role::Launcher => vec![
            logs,
            config_read,
            // Only the list of programs in Start, so they show before the shell has
            // listed them again (~0.35 s); no `delete`, nothing of the user's.
            spec(
                "launcher-cache",
                l.cache_dir().join(paths::LAUNCHER_CACHE),
                perms(&[r, c, m]),
                true,
            ),
        ],
        Role::Rpc => vec![config_read],
        // Only an existing settings folder: nothing of the app's appears because
        // someone right-clicked a folder.
        Role::Shell => vec![spec("config", l.config_dir.clone(), r, false)],
        Role::Setup(s) => setup_policy(s),
        Role::Elevated(own_exe) => vec![logs, spec("setup-exe", own_exe.clone(), r, false)],
        Role::Tool => Vec::new(),
    }
}

/// The setup's scratch folder for the package registration.
pub fn setup_scratch_perms() -> Perms {
    perms(&[
        Perms::READ,
        Perms::CREATE,
        Perms::MODIFY,
        Perms::RENAME,
        Perms::DELETE,
    ])
}

fn setup_policy(s: &SetupPaths) -> Vec<RootSpec> {
    let (r, c, m, d, rn) = (
        Perms::READ,
        Perms::CREATE,
        Perms::MODIFY,
        Perms::DELETE,
        Perms::RENAME,
    );
    let mut out = vec![
        spec("logs", s.logs_dir.clone(), log_perms(), true),
        // `rename`: a running program steps aside as `.old` before the new one moves
        // in, and unpacked files move from `<name>.new` into place; `delete`: leftover
        // `.old` files and the uninstall.
        spec(
            "install",
            s.install_dir.clone(),
            perms(&[r, c, m, rn, d]),
            s.installing,
        ),
        spec(
            "config",
            s.config_dir.clone(),
            perms(&[r, c, m]),
            s.installing,
        ),
        spec("setup-exe", s.own_exe.clone(), r, false),
        // The package for the registration is unpacked like the program files;
        // the folder itself goes with `remove_owned_dir`. Created only when a package
        // is registered (`grant_dir` with `setup_scratch_perms`), so a run without one
        // leaves nothing behind.
        spec(
            "scratch",
            s.scratch.clone(),
            setup_scratch_perms(),
            false,
        ),
        // Updated in place, removed by the uninstall; a new one is checked against
        // its folder when it is created (`check_new_file`).
        spec(
            "shortcut",
            s.start_menu_link.clone(),
            perms(&[r, m, d]),
            false,
        ),
        spec(
            "runtime-shortcut",
            s.runtime_menu_link.clone(),
            perms(&[r, m, d]),
            false,
        ),
    ];
    if !s.config_source.starts_with(&s.config_dir) {
        out.push(spec("config-source", s.config_source.clone(), r, false));
    }
    out.push(if s.models_read_only {
        spec("models", s.models_dir.clone(), r, false)
    } else {
        // As in the app: verified downloads are renamed into place, broken parts deleted.
        spec(
            "models",
            s.models_dir.clone(),
            perms(&[r, c, m, rn, d]),
            s.installing,
        )
    });
    out
}

// ---------------------------------------------------------------------------
// The process-wide guard
// ---------------------------------------------------------------------------

static GUARD: OnceLock<Guard> = OnceLock::new();
static ROLE: OnceLock<String> = OnceLock::new();

/// The process-wide guard. Until [`init`] it allows nothing.
pub fn guard() -> &'static Guard {
    GUARD.get_or_init(|| {
        let g = new_guard().expect("the deny patterns and the marker id are valid");
        // A recursive delete always needs the ownership marker.
        g.set_require_marker(true);
        g
    })
}

/// A guard without roots that denies [`DENY`] and writes and accepts Emberwick's markers.
fn new_guard() -> Result<Guard> {
    let g = Guard::new();
    g.add_global_deny(DENY)?;
    g.set_marker_id(MARKER_ID)?;
    Ok(g)
}

/// Registers the roots of `role` and starts the role's log. Missing folders that are
/// Emberwick's own are created with ownership markers. A root that cannot be
/// registered is logged and left out, so access there fails instead of the process.
pub fn init(role: Role) {
    let layout = Layout::current();
    if ROLE.set(format!("{role:?}")).is_err() {
        crate::warn!("Dateizugriff: Rolle schon gesetzt, {role:?} ignoriert");
        return;
    }
    let problems = register(guard(), &policy(&role, &layout));
    markers::set_own(own_dirs(&role, &layout));
    if let Some((dir, name)) = role.log(&layout) {
        crate::log::init_at(&dir, name, crate::log::MAX_BYTES);
    }
    for p in problems {
        crate::warn!("Dateizugriff: {p}");
    }
}

/// The folders Emberwick creates for `role`, in which markers of fsguard 0.1.0 are upgraded.
/// Tools and the helpers without folders of their own get none.
fn own_dirs(role: &Role, l: &Layout) -> Vec<PathBuf> {
    match role {
        // A dry run's folders lie in its target; the models folder there may be the real one,
        // which the dry run only reads, so it is left out (an own one lies in `data_dir`).
        Role::Setup(s) => vec![
            s.install_dir.clone(),
            s.config_dir.clone(),
            s.data_dir.clone(),
        ],
        Role::Shell | Role::Elevated(_) | Role::Tool => Vec::new(),
        _ => vec![l.data_dir.clone(), l.config_dir.clone(), l.temp_dir.clone()],
    }
}

/// Upgrades the ownership markers of fsguard 0.1.0 in Emberwick's own folders (see
/// [`init`]), as the setup does once per run. Deletes there upgrade on their own when an
/// old marker stops them, so other programs need not call this.
pub fn upgrade_own_markers() -> Upgraded {
    markers::upgrade_own()
}

/// Runs `op`, a delete of `path`; when it fails because of a marker of fsguard 0.1.0 in
/// Emberwick's own folders, upgrades the markers below `path` and runs it once more.
fn upgrading<T>(path: &Path, op: impl Fn() -> Result<T>) -> Result<T> {
    match op() {
        Err(e) if markers::upgrade_for(path, e.code()) => op(),
        other => other,
    }
}

/// A fresh guard with the roots of `role`, for tests of the policy.
pub fn build(role: &Role, layout: &Layout) -> Result<Guard> {
    let g = new_guard()?;
    g.set_require_marker(true);
    if let Some(p) = register(&g, &policy(role, layout)).into_iter().next() {
        return Err(FileError::new(Code::InvalidPolicy, p));
    }
    Ok(g)
}

/// Registers `specs` on `g`; returns what went wrong, in German for the log.
fn register(g: &Guard, specs: &[RootSpec]) -> Vec<String> {
    let mut problems = Vec::new();
    for s in specs {
        if s.create
            && let Err(e) = create_owned(&s.path)
        {
            problems.push(format!("{} nicht angelegt: {e}", s.name));
            continue;
        }
        if !exists_unguarded(&s.path) {
            continue;
        }
        let opts = RootOptions::new(s.perms).name(s.name);
        if let Err(e) = g.add_root_with(&s.path, opts) {
            problems.push(format!("{} nicht freigegeben: {e}", s.name));
        }
    }
    problems
}

/// `path` with every 8.3 short name (`RUNNER~1`) spelled out, for comparing paths from
/// different sources: listings and `current_exe` give long names, `%TEMP%` and typed paths
/// can be short. Only names are looked up, nothing is opened; the part of `path` that does
/// not exist is kept as given.
pub fn long_path(path: &Path) -> PathBuf {
    let mut tail = Vec::new();
    let mut cur = path;
    loop {
        if let Some(mut long) = long_name(cur) {
            long.extend(tail.iter().rev());
            return long;
        }
        match (cur.parent(), cur.file_name()) {
            (Some(parent), Some(name)) if !parent.as_os_str().is_empty() => {
                tail.push(name.to_owned());
                cur = parent;
            }
            _ => return path.to_path_buf(),
        }
    }
}

fn long_name(path: &Path) -> Option<PathBuf> {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use windows::Win32::Storage::FileSystem::GetLongPathNameW;
    use windows::core::PCWSTR;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = vec![0u16; 512];
    loop {
        // SAFETY: `wide` is NUL-terminated and outlives the call; `buf` is writable.
        let n = unsafe { GetLongPathNameW(PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
        if n == 0 {
            return None;
        }
        if n < buf.len() {
            buf.truncate(n);
            return Some(PathBuf::from(std::ffi::OsString::from_wide(&buf)));
        }
        buf.resize(n, 0);
    }
}

/// What `path` is, for choosing which path becomes a root (the models folder, ONNX
/// Runtime, the build checkout) or where creating starts, before any root exists: a
/// guard of its own that may read only this path's metadata.
pub fn probe(path: impl AsRef<Path>) -> Option<Kind> {
    let path = path.as_ref();
    let g = Guard::new();
    let root = single_use_root(path, Perms::READ);
    g.add_root_with(path, root).ok()?;
    // A link at the root's place is followed when the root is registered; the
    // metadata of the link itself would say `Link`.
    match g.metadata(path) {
        Ok(m) => Some(m.kind),
        Err(_) => g
            .roots()
            .first()
            .and_then(|(_, p, _)| g.metadata(p).ok())
            .map(|m| m.kind),
    }
}

/// `path` with links, junctions and short names resolved, as fsguard registers a root
/// there; `None` if it does not exist. Only names are resolved, nothing is read.
pub fn resolved(path: impl AsRef<Path>) -> Option<PathBuf> {
    let path = path.as_ref();
    let g = Guard::new();
    let root = single_use_root(path, Perms::READ);
    g.add_root_with(path, root).ok()?;
    g.roots().into_iter().next().map(|(_, p, _)| p)
}

/// The root of a guard that serves one call on a path the caller names. A drive root
/// (`D:\`, searched from Explorer, or the folder of a file saved at the top of a drive) is
/// allowed: fsguard refuses one unless asked, against an empty variable that turns a path
/// into a drive, but these guards only ever touch the one path they were made for.
fn single_use_root(path: &Path, perms: Perms) -> RootOptions {
    RootOptions::new(perms).allow_filesystem_root(path.parent().is_none())
}

/// Whether `a` and `b` name the same file or folder, whatever links, junctions, short names
/// or case say. Paths that do not exist are compared as spelled out (long names, any case);
/// one that exists is never the same as one that does not.
pub fn same_location(a: impl AsRef<Path>, b: impl AsRef<Path>) -> bool {
    fn spelled(p: &Path) -> String {
        p.to_string_lossy()
            .replace('/', "\\")
            .trim_end_matches('\\')
            .to_lowercase()
    }
    let (a, b) = (a.as_ref(), b.as_ref());
    match (resolved(a), resolved(b)) {
        (Some(a), Some(b)) => spelled(&a) == spelled(&b),
        (None, None) => spelled(&long_path(a)) == spelled(&long_path(b)),
        _ => false,
    }
}

fn exists_unguarded(path: &Path) -> bool {
    probe(path).is_some()
}

/// Creates `dir` and its missing parents with ownership markers, outside any root (the
/// target folder of a setup dry run, before its roots exist).
pub fn create_owned_dir(dir: impl AsRef<Path>) -> Result<()> {
    create_owned(dir.as_ref())
}

/// Continues the log in `dir` (created if missing) as `<name>.log`, for when the log's
/// own folder is about to be deleted (uninstall with "delete data").
pub fn log_elsewhere(dir: &Path, name: &str) -> Result<()> {
    const NAME: &str = "logs-elsewhere";
    create_owned(dir)?;
    let g = guard();
    if !g.roots().iter().any(|(n, _, _)| n == NAME) {
        g.add_root_with(dir, RootOptions::new(log_perms()).name(NAME))?;
    }
    crate::log::init_at(dir, name, crate::log::MAX_BYTES);
    Ok(())
}

/// A guard of its own for one operation on `path`, rooted at its parent folder with only
/// `perms`: for what no root can cover beforehand (a folder being created or removed as
/// a whole, a file the user names that does not exist yet). It lives only as long as
/// the caller's closure, so nothing else can use it.
fn with_parent<T>(path: &Path, perms: Perms, f: impl FnOnce(&Guard) -> Result<T>) -> Result<T> {
    // A relative path (a file named on the command line) is relative to the working folder.
    let abs = std::path::absolute(path).map_err(|_| FileError::new(Code::InvalidPath, path))?;
    let parent = abs
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .ok_or_else(|| FileError::new(Code::InvalidPath, path))?;
    let g = new_guard()?;
    g.add_root_with(parent, single_use_root(parent, perms).name("parent"))?;
    f(&g)
}

/// Creates `dir` and its missing parents, each with the ownership marker, starting below
/// the nearest folder that exists. Folders that exist are left as they are.
fn create_owned(dir: &Path) -> Result<()> {
    if exists_unguarded(dir) {
        return Ok(());
    }
    let mut missing = vec![dir.to_path_buf()];
    let mut cur = dir;
    while let Some(parent) = cur.parent().filter(|p| !p.as_os_str().is_empty()) {
        if exists_unguarded(parent) {
            break;
        }
        missing.push(parent.to_path_buf());
        cur = parent;
    }
    let top = missing.last().expect("one entry").clone();
    with_parent(&top, Perms::CREATE, |g| {
        for d in missing.iter().rev() {
            g.create_dir_with(
                d,
                DirOptions {
                    parents: false,
                    exist_ok: true,
                    marker: true,
                },
            )?;
        }
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Operations on the process-wide guard
// ---------------------------------------------------------------------------

pub fn read(path: impl AsRef<Path>) -> Result<Vec<u8>> {
    Ok(guard().read(path)?)
}

pub fn read_to_string(path: impl AsRef<Path>) -> Result<String> {
    Ok(guard().read_to_string(path)?)
}

/// Writes atomically: readers see the old or the new content, never a mix.
pub fn write(path: impl AsRef<Path>, data: impl AsRef<[u8]>) -> Result<()> {
    Ok(guard().write(path, data)?)
}

/// Like [`write`], but fails with `already-exists` instead of replacing a file.
pub fn write_new(path: impl AsRef<Path>, data: impl AsRef<[u8]>) -> Result<()> {
    let opts = WriteOptions {
        overwrite: false,
        ..WriteOptions::default()
    };
    Ok(guard().write_with(path, data, opts)?)
}

/// A file handle, opened and verified through the guard.
pub fn open(path: impl AsRef<Path>, mode: OpenMode) -> Result<File> {
    Ok(guard().open(path, mode)?)
}

/// Metadata without following a final link.
pub fn metadata(path: impl AsRef<Path>) -> Result<Metadata> {
    Ok(guard().metadata(path)?)
}

/// Whether an entry exists. A path outside the roots is an error, not `false`.
pub fn exists(path: impl AsRef<Path>) -> Result<bool> {
    Ok(guard().exists(path)?)
}

/// Whether `path` is a regular file. A refused check counts as "no" and is logged,
/// because it means a wrong path or a missing root.
pub fn is_file(path: impl AsRef<Path>) -> bool {
    kind_is(path.as_ref(), Kind::File)
}

/// Whether `path` is a folder; see [`is_file`].
pub fn is_dir(path: impl AsRef<Path>) -> bool {
    kind_is(path.as_ref(), Kind::Dir)
}

fn kind_is(path: &Path, kind: Kind) -> bool {
    match guard().metadata(path) {
        Ok(m) => m.kind == kind,
        Err(e) => {
            let e = FileError::from(e);
            if e.is_denied() {
                crate::warn!(
                    "Dateizugriff verweigert: {} ({})",
                    path.display(),
                    e.code().as_str()
                );
            }
            false
        }
    }
}

/// Entries sorted by name, without denied ones and without the ownership marker.
pub fn list_dir(path: impl AsRef<Path>) -> Result<Vec<DirEntry>> {
    Ok(guard().list_dir(path)?)
}

/// Creates `dir` and its missing parents inside a root that allows `create`, each with
/// the ownership marker.
pub fn create_dirs(dir: impl AsRef<Path>) -> Result<()> {
    let dir = dir.as_ref();
    // An existing folder needs no `create` permission (a root itself, for example).
    if guard().metadata(dir).is_ok_and(|m| m.kind == Kind::Dir) {
        return Ok(());
    }
    let opts = DirOptions {
        parents: false,
        exist_ok: true,
        marker: true,
    };
    match guard().create_dir_with(dir, opts) {
        Err(e) if e.code() == Code::NotFound => {
            let parent = dir
                .parent()
                .ok_or_else(|| FileError::new(Code::InvalidPath, dir))?;
            create_dirs(parent)?;
            Ok(guard().create_dir_with(dir, opts)?)
        }
        other => Ok(other?),
    }
}

/// Moves `src` to `dst`, replacing a file there if `overwrite`.
pub fn rename(src: impl AsRef<Path>, dst: impl AsRef<Path>, overwrite: bool) -> Result<()> {
    Ok(guard().rename_with(src, dst, MoveOptions { overwrite })?)
}

pub fn delete_file(path: impl AsRef<Path>) -> Result<()> {
    Ok(guard().delete_file(path)?)
}

/// Deletes a file if it is there; `Ok(false)` if it was not.
pub fn delete_file_if_present(path: impl AsRef<Path>) -> Result<bool> {
    match guard().delete_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.code() == Code::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

/// Deletes an empty folder (one that holds only the ownership marker counts as empty).
pub fn delete_dir(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    upgrading(path, || Ok(guard().delete_dir(path)?))
}

/// Deletes recursively inside a root: never follows links, needs the ownership marker
/// and stays below the circuit breaker's limits unless `opts` raises them.
pub fn delete_tree(path: impl AsRef<Path>, opts: TreeOptions) -> Result<DeleteStats> {
    let path = path.as_ref();
    upgrading(path, || Ok(guard().delete_tree_with(path, opts)?))
}

/// For paths handed to code that opens the file itself (ONNX Runtime, SQLite, WIC, the
/// shell, the browser): fails like the operation would. The gap between this check and
/// the library's open is accepted; the libraries only get paths that passed it.
pub fn check(op: Op, path: impl AsRef<Path>) -> Result<PathBuf> {
    Ok(guard().check(op, path, None)?)
}

/// [`check`] for an SQLite database: SQLite opens or creates it and creates, changes and
/// deletes its side files (`-wal`, `-shm`, `-journal`) next to it.
pub fn check_sqlite(db: impl AsRef<Path>) -> Result<()> {
    let db = db.as_ref();
    let g = guard();
    let mode = if g.exists(db)? {
        OpenMode::ReadWrite
    } else {
        OpenMode::CreateNew
    };
    g.check(Op::Open(mode), db, None)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut name = db.as_os_str().to_owned();
        name.push(suffix);
        let side = PathBuf::from(name);
        g.check(Op::Write, &side, None)?;
        g.check(Op::DeleteFile, &side, None)?;
    }
    Ok(())
}

/// Joins names that come from outside (a catalogue, an archive, a database, a
/// download) below `base`: no absolute paths, no `..`, no device names or streams.
pub fn safe_join(base: impl AsRef<Path>, name: &str) -> Result<PathBuf> {
    Ok(fsguard::safe_join(base, [name])?)
}

// ---------------------------------------------------------------------------
// Files the user names
// ---------------------------------------------------------------------------

/// Access to one file or folder the user named (command line, dialog, a runtime
/// client), as long as this value lives.
#[must_use = "the grant ends when this is dropped"]
pub struct UserFile {
    path: PathBuf,
    /// The grant's root name; `None` when a root of the role already covers the path.
    grant: Option<String>,
}

impl UserFile {
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for UserFile {
    fn drop(&mut self) {
        let Some(name) = self.grant.take() else {
            return;
        };
        let mut grants = GRANTS.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(i) = grants.iter().position(|g| g.grant.name() == name) {
            grants[i].users -= 1;
            if grants[i].users == 0 {
                // Dropping the grant revokes it.
                grants.swap_remove(i);
            }
        }
    }
}

/// Grants are shared: fsguard registers a location once, and two requests of the
/// runtime may name the same file at the same time.
struct Shared {
    grant: Grant,
    perms: Perms,
    users: usize,
}

static GRANTS: Mutex<Vec<Shared>> = Mutex::new(Vec::new());

/// Read access to one existing file the user named, until the result is dropped.
pub fn grant_read(path: impl AsRef<Path>) -> Result<UserFile> {
    grant(path, Perms::READ)
}

fn grant(path: impl AsRef<Path>, perms: Perms) -> Result<UserFile> {
    let path = path.as_ref().to_path_buf();
    let g = guard();
    let mut grants = GRANTS.lock().unwrap_or_else(|e| e.into_inner());
    let decision = g.explain(Op::Read, &path, None);
    if let Some(root) = decision.root.as_deref().filter(|_| decision.allowed) {
        match grants.iter_mut().find(|s| s.grant.name() == root) {
            Some(shared) if shared.perms.contains(perms) => {
                shared.users += 1;
                return Ok(UserFile {
                    path,
                    grant: Some(root.to_string()),
                });
            }
            Some(_) => {}
            // A root of the role covers it with these permissions (a model, an
            // attachment): no grant, so its permissions stay as they are.
            None if g
                .roots()
                .iter()
                .any(|(name, _, p)| name == root && p.contains(perms)) =>
            {
                return Ok(UserFile { path, grant: None });
            }
            None => {}
        }
    }
    let grant = g.grant(&path, perms)?;
    let name = grant.name().to_string();
    grants.push(Shared {
        grant,
        perms,
        users: 1,
    });
    Ok(UserFile {
        path,
        grant: Some(name),
    })
}

/// A folder the user named for output (`--snapshot <dir>`): created if missing and
/// writable (`create`, `modify`) until the result is dropped.
pub fn grant_output_dir(dir: impl AsRef<Path>) -> Result<UserFile> {
    grant_dir(dir, perms(&[Perms::READ, Perms::CREATE, Perms::MODIFY]))
}

/// A folder the user named, created if missing, with `perms` until the result is
/// dropped.
pub fn grant_dir(dir: impl AsRef<Path>, perms: Perms) -> Result<UserFile> {
    let dir = dir.as_ref();
    create_owned(dir)?;
    grant(dir, perms)
}

/// What a models folder needs while packages are downloaded: verified files are
/// renamed from `<file>.part` into place, failed parts deleted.
pub fn model_download_perms() -> Perms {
    perms(&[
        Perms::READ,
        Perms::CREATE,
        Perms::MODIFY,
        Perms::RENAME,
        Perms::DELETE,
    ])
}

/// A folder the user opted in to have indexed by the runtime: readable (never
/// writable) until the result is dropped. Deny patterns apply inside it as everywhere.
pub fn grant_index_folder(dir: impl AsRef<Path>) -> Result<UserFile> {
    let dir = dir.as_ref();
    if probe(dir) != Some(Kind::Dir) {
        return Err(FileError::new(Code::NotADirectory, dir));
    }
    grant(dir, Perms::READ)
}

/// Writes one file the user named (an export, a report): its folder is writable for
/// this one call only.
pub fn write_user_file(path: impl AsRef<Path>, data: impl AsRef<[u8]>) -> Result<()> {
    let path = path.as_ref();
    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
        create_owned(parent)?;
    }
    with_parent(path, perms(&[Perms::CREATE, Perms::MODIFY]), |g| {
        Ok(g.write(path, data)?)
    })
}

/// Appends to one file the user named (a measurement log); see [`write_user_file`].
pub fn append_user_file(path: impl AsRef<Path>, data: impl AsRef<[u8]>) -> Result<()> {
    let path = path.as_ref();
    with_parent(path, perms(&[Perms::CREATE, Perms::MODIFY]), |g| {
        Ok(g.append(path, data)?)
    })
}

/// Checks that a file which a library is about to create or replace in a folder outside
/// the roots may be written there (the Start-menu shortcut).
pub fn check_new_file(path: impl AsRef<Path>) -> Result<()> {
    let path = path.as_ref();
    if guard().check(Op::Write, path, None).is_ok() {
        return Ok(());
    }
    with_parent(path, perms(&[Perms::CREATE, Perms::MODIFY]), |g| {
        g.check(Op::Write, path, None)?;
        Ok(())
    })
}

// ---------------------------------------------------------------------------
// Whole folders
// ---------------------------------------------------------------------------

/// Removes a folder Emberwick created (the program folder, the data and settings
/// folders, a scratch folder) with everything in it, through a guard that may only
/// delete in its parent. Refuses (and deletes nothing) if the folder lacks the
/// ownership marker, is a link, or exceeds `limits`; a missing folder is fine.
pub fn remove_owned_dir(dir: impl AsRef<Path>, limits: TreeOptions) -> Result<DeleteStats> {
    let dir = dir.as_ref();
    upgrading(dir, || owned_dir(dir, limits, false))
}

/// The checks of [`remove_owned_dir`] without deleting anything: what it would delete,
/// or why it would refuse. fsguard reserves the marker's name, so this is how to see that
/// a folder carries a valid marker. Upgrades markers of fsguard 0.1.0 like it.
pub fn check_owned_dir(dir: impl AsRef<Path>, limits: TreeOptions) -> Result<DeleteStats> {
    let dir = dir.as_ref();
    upgrading(dir, || owned_dir(dir, limits, true))
}

fn owned_dir(dir: &Path, limits: TreeOptions, dry_run: bool) -> Result<DeleteStats> {
    if !exists_unguarded(dir) {
        // A dangling link "exists" for fsguard but not for the probe; treat it alike.
        return with_parent(dir, perms(&[Perms::READ, Perms::DELETE]), |g| {
            match g.metadata(dir) {
                Ok(m) if m.kind == Kind::Link => Err(FileError::new(Code::LinkInPath, dir)),
                _ => Ok(DeleteStats::default()),
            }
        });
    }
    with_parent(dir, perms(&[Perms::READ, Perms::DELETE]), |g| {
        g.set_dry_run(dry_run);
        // A junction or symlink at the folder's place would be deleted as a link and
        // leave its target alone, but it is not the folder we created: refuse.
        if g.metadata(dir)?.kind != Kind::Dir {
            return Err(FileError::new(Code::LinkInPath, dir));
        }
        let opts = TreeOptions {
            require_marker: Some(true),
            missing_ok: true,
            permanent: true,
            ..limits
        };
        Ok(g.delete_tree_with(dir, opts)?)
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

static TEST_INIT: OnceLock<()> = OnceLock::new();

/// For tests and examples: read access to the models, ONNX Runtime and the source
/// checkout (test data), nothing else; [`TestDir`] and grants add the rest.
pub fn init_for_tests() {
    TEST_INIT.get_or_init(|| {
        let mut specs = vec![
            spec("models", paths::models_dir(), Perms::READ, false),
            spec("onnxruntime", paths::ort_dll(), Perms::READ, false),
        ];
        let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .and_then(Path::parent)
            .map(Path::to_path_buf);
        if let Some(w) = workspace {
            specs.push(spec("workspace", w, Perms::READ, false));
        }
        if let Some(c) = paths::dev_checkout() {
            specs.push(spec("checkout", c, Perms::READ, false));
        }
        // The same folder twice (the checkout is the workspace) is simply skipped.
        let _ = register(guard(), &specs);
    });
}

/// A temporary folder for a test, writable through the guard and removed with
/// everything in it when dropped.
pub struct TestDir {
    path: PathBuf,
    root: String,
}

static TEST_DIRS: AtomicU32 = AtomicU32::new(0);
static TEST_LOCK: Mutex<()> = Mutex::new(());

impl TestDir {
    pub fn new(tag: &str) -> TestDir {
        init_for_tests();
        let n = TEST_DIRS.fetch_add(1, Ordering::Relaxed);
        let path = paths::temp_dir()
            .with_file_name("emberwick-tests")
            .join(format!("{tag}-{}-{n}", std::process::id()));
        let _lock = TEST_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let _ = remove_owned_dir(&path, TreeOptions::default());
        create_owned(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let root = guard()
            .add_root_with(
                &path,
                RootOptions::new(Perms::READ_WRITE).name(format!("test-{tag}-{n}")),
            )
            .unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        TestDir { path, root }
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn join(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.path.join(rel)
    }
}

/// Creates a junction `link` → `target` (`mklink /J`), for tests that try to escape
/// through one.
#[doc(hidden)]
pub fn junction_for_tests(target: &Path, link: &Path) -> io::Result<()> {
    // fsguard: allow(test helper: fsguard creates no links, and these tests need one to escape through)
    let status = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .arg(link)
        .arg(target)
        .stdout(std::process::Stdio::null())
        .status()?;
    if status.success() {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "mklink /J {}: {status}",
            link.display()
        )))
    }
}

impl Drop for TestDir {
    fn drop(&mut self) {
        let _ = guard().remove_root(&self.root);
        // Tests may leave models-sized files behind; the marker makes this safe.
        let limits = TreeOptions {
            max_files: Some(1_000_000),
            max_bytes: Some(64 << 30),
            ..TreeOptions::default()
        };
        if let Err(e) = remove_owned_dir(&self.path, limits) {
            eprintln!("{}: {e}", self.path.display());
        }
    }
}

#[cfg(test)]
mod tests;
