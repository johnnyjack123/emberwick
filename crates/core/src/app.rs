//! App identity. Everything visible or shared between processes is defined here, so
//! the product name lives in this file, the Cargo package names, the manifests and
//! resource scripts, the packaging scripts and the docs; renaming is a search and
//! replace of `Emberwick`, `emberwick` and `EMBERWICK`.

use windows::core::{PCWSTR, w};

use crate::i18n::Text;

/// Defines a `&str` constant and its UTF-16 twin from one literal, so the two can
/// never drift apart.
macro_rules! name_pair {
    ($(#[$meta:meta])* $name:ident, $wide:ident = $lit:literal) => {
        $(#[$meta])*
        pub const $name: &str = $lit;
        $(#[$meta])*
        pub const $wide: PCWSTR = w!($lit);
    };
}

/// Name shown to the user (tray tooltip, window titles, exported files). Product
/// name, the same in every language; user-visible text interpolates it.
pub const DISPLAY_NAME: &str = "Emberwick";

/// The local AI runtime as a product of its own, as `runtime.hello` reports it.
pub const RUNTIME_DISPLAY_NAME: &str = "Emberwick Runtime";

/// The two features as the UI names them. Descriptive on purpose: the screen
/// search must not borrow the name of Google's feature.
pub const SCREEN_SEARCH: Text = Text::new("Bildschirmsuche", "Screen search");
pub const ASSISTANT: Text = Text::new("Assistent", "Assistant");
/// The search window on the launcher hotkey (`--launcher`). "Launcher" is jargon in
/// German, and "Suche" alone is mistaken for Windows Search; the config keeps `[launcher]`.
pub const LAUNCHER: Text = Text::new("Schnellsuche", "Quick search");

/// Folder name under %APPDATA% / %LOCALAPPDATA%, credential prefix, autostart value name.
pub const APP_ID: &str = "Emberwick";

/// The resident process and its worker modes.
pub const EXE_NAME: &str = "emberwick.exe";

/// The client app with history and settings.
pub const CLIENT_EXE_NAME: &str = "emberwick-app.exe";

/// Identity of the sparse package; must match `packaging/AppxManifest.xml` and the
/// `<msix>` element in `apps/emberwick/app.manifest`.
pub const PACKAGE_NAME: &str = "Emberwick.App";
pub const PACKAGE_PUBLISHER: &str = "CN=Emberwick";

/// Scheme Windows uses to launch us for the Copilot key when no instance is running.
pub const COPILOT_PROTOCOL: &str = "emberwick-copilotkey";

name_pair!(
    /// Hidden top-level window of the resident process. Top-level (not message-only)
    /// because the shell looks up the Copilot fast-path property on it and
    /// `FindWindowW` only sees top-level windows.
    DAEMON_WINDOW_CLASS,
    DAEMON_WINDOW_CLASS_W = "Emberwick.Daemon"
);
name_pair!(
    /// IPC window of the `--circle` worker.
    CIRCLE_WINDOW_CLASS,
    CIRCLE_WINDOW_CLASS_W = "Emberwick.Worker.Circle"
);
name_pair!(
    /// IPC window of the `--assist` worker.
    ASSIST_WINDOW_CLASS,
    ASSIST_WINDOW_CLASS_W = "Emberwick.Worker.Assist"
);
name_pair!(
    /// IPC window of the `--launcher` worker.
    LAUNCHER_WINDOW_CLASS,
    LAUNCHER_WINDOW_CLASS_W = "Emberwick.Worker.Launcher"
);
name_pair!(
    /// Full-screen overlay of the `--circle` worker.
    CIRCLE_OVERLAY_CLASS,
    CIRCLE_OVERLAY_CLASS_W = "Emberwick.Overlay.Circle"
);
name_pair!(
    /// Input pill of the `--assist` worker.
    ASSIST_OVERLAY_CLASS,
    ASSIST_OVERLAY_CLASS_W = "Emberwick.Overlay.Assist"
);
name_pair!(
    /// Search window of the `--launcher` worker.
    LAUNCHER_OVERLAY_CLASS,
    LAUNCHER_OVERLAY_CLASS_W = "Emberwick.Overlay.Launcher"
);
name_pair!(
    /// Window title of the hidden daemon window.
    DAEMON_WINDOW_TITLE,
    DAEMON_WINDOW_TITLE_W = "Emberwick"
);
name_pair!(
    /// Single-instance guard of the resident process, per session.
    DAEMON_MUTEX,
    DAEMON_MUTEX_W = "Local\\Emberwick.Daemon"
);

/// Message the shell sends for the Copilot key ("fast path"), stored as a window
/// property on the daemon window. WM_APP + 1, as in Microsoft's sample.
pub const WM_COPILOT_KEY: u32 = 0x8001;

/// `wParam` values of [`WM_COPILOT_KEY`], as declared in the package manifest.
pub const COPILOT_TAP: usize = 0;
pub const COPILOT_HOLD_START: usize = 1;
pub const COPILOT_HOLD_STOP: usize = 2;

/// Command-line switches of `emberwick.exe`.
pub const ARG_CIRCLE: &str = "--circle";
pub const ARG_ASSIST: &str = "--assist";
/// The search window on the launcher hotkey.
pub const ARG_LAUNCHER: &str = "--launcher";
/// With [`ARG_LAUNCHER`]: searches only this folder (`--folder <path>`).
pub const ARG_FOLDER: &str = "--folder";
/// The client app opens on this page (`--page schnellsuche`).
pub const ARG_PAGE: &str = "--page";
/// How a worker was triggered (`tap`, `hold`, `menu`, `hotkey`, `ipc`).
pub const ARG_VIA: &str = "--via";
/// Runs the local AI runtime (in `emberwick.exe` and in its own `emberwick-runtime.exe`).
pub const ARG_RUNTIME: &str = "--runtime";
/// Calls a runtime method and prints the result (`emberwick.exe --rpc <method> [params]`).
pub const ARG_RPC: &str = "--rpc";
/// Brings the semantic search indexes up to date (started by the scheduled task):
/// asks the runtime, starting it if needed, and exits.
pub const ARG_INDEX_SYNC: &str = "--index-sync";
/// How the runtime starts the runtime manager for a consent request:
/// `<manager> --consent <id>`.
pub const ARG_CONSENT: &str = "--consent";

// The local AI runtime is a product of its own: clients start it on demand and it
// exits when idle; the daemon above has nothing to do with it.

/// How Emberwick's own programs introduce themselves to the runtime (`runtime.hello`).
/// The app and the launcher send the same name from the same folder, so the runtime
/// treats them as one program and a folder approved in one is approved in the other.
pub const RUNTIME_CLIENT_NAME: &str = "Emberwick";

/// How the runtime manager introduces itself. Together with its registered executable it
/// is the user's own window onto the runtime: it needs no consent to the user's wake words.
pub const RUNTIME_MANAGER_CLIENT_NAME: &str = "emberwick-runtime-manager";

/// Named pipe of the local AI runtime: `\\.\pipe\` + this name + `.` + a hash of the
/// user's account ([`crate::paths::runtime_pipe`]), so every signed-in user has their own
/// runtime. Other programs compute it themselves, so a rename breaks them; see
/// `docs/runtime-api.md`.
pub const RUNTIME_PIPE_NAME: &str = "Emberwick.Runtime";

/// Prefix of the runtime's single-instance mutex; the pipe name follows, so a test
/// runtime on another pipe does not collide with the real one. Per session.
pub const RUNTIME_MUTEX_PREFIX: &str = "Local\\";

/// Executable of the runtime on its own.
pub const RUNTIME_EXE_NAME: &str = "emberwick-runtime.exe";

/// The runtime manager, shown as [`RUNTIME_DISPLAY_NAME`] in the Start menu: modules,
/// models, approvals and the index; the runtime starts it for consent requests.
pub const MANAGER_EXE_NAME: &str = "emberwick-runtime-manager.exe";

/// Per-user registry key (under HKCU) where the installer records how to start the
/// runtime: value [`RUNTIME_REG_PATH`] is the executable, started with [`ARG_RUNTIME`].
pub const RUNTIME_REG_KEY: &str = "Software\\Emberwick\\Runtime";
pub const RUNTIME_REG_PATH: &str = "Path";
/// Value with the full pipe path, for clients that would rather read it than compute it.
pub const RUNTIME_REG_PIPE: &str = "Pipe";
/// Value with the executable of the runtime manager, the only client that may answer
/// consent requests and change approvals.
pub const RUNTIME_REG_MANAGER: &str = "Manager";

/// URL scheme that starts the runtime (`emberwick-runtime:`), for clients that may not
/// start programs themselves (an Obsidian plugin). The installer registers it per user
/// with a fixed command line: the link never reaches the program, so opening it does
/// nothing but start the runtime, which exits again when unused.
pub const RUNTIME_PROTOCOL: &str = "emberwick-runtime";

/// Task Scheduler folder and task (with the user's SID appended) that keep the
/// semantic search indexes current while at least one folder is indexed.
pub const INDEX_TASK_FOLDER: &str = "\\Emberwick";
pub const INDEX_TASK_NAME: &str = "Index Sync";

/// The installer's entry under `HKCU\…\Uninstall`.
pub const UNINSTALL_REG_KEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Emberwick";

/// The Explorer context menu entry on folders: an in-process COM server next to
/// [`EXE_NAME`] that Explorer loads through the sparse package. The class id must
/// match `packaging/AppxManifest.xml`.
pub const SHELL_DLL_NAME: &str = "emberwick_shell.dll";
pub const EXPLORER_COMMAND_CLSID: u128 = 0x621C4D24_7FB9_4FA9_BB47_0C3F56E3BA13;
/// [`ARG_VIA`] of a launcher the Explorer entry starts.
pub const VIA_EXPLORER: &str = "explorer";

/// Name of the [`RUNTIME_PROTOCOL`] link type, as the installer registers it.
pub fn runtime_protocol_title() -> String {
    crate::tr!(
        "URL:{name} (lokale KI-Laufzeit starten)",
        "URL:{name} (start the local AI runtime)",
        name = RUNTIME_DISPLAY_NAME
    )
}

/// The Explorer entry's title in the current language, the same in Windows 11's menu
/// (the COM class) and in the classic one (the setup's static verb).
pub fn explorer_command_title() -> String {
    crate::tr!(
        "Mit {name} durchsuchen",
        "Search with {name}",
        name = DISPLAY_NAME
    )
}

/// User agent of our HTTP requests, `emberwick/<version>`.
pub fn user_agent() -> String {
    format!("{}/{}", APP_ID.to_lowercase(), env!("CARGO_PKG_VERSION"))
}
