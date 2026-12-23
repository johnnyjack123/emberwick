//! App identity. Everything visible or shared between processes is defined here, so
//! the product name lives in this file, the Cargo package names, the manifests and
//! resource scripts, the packaging scripts and the docs; renaming is a search and
//! replace of `Pilotlight`, `pilotlight` and `PILOTLIGHT`.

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
pub const DISPLAY_NAME: &str = "Pilotlight";

/// The local AI runtime as a product of its own, as `runtime.hello` reports it.
pub const RUNTIME_DISPLAY_NAME: &str = "Pilotlight Runtime";

/// The two features as the UI names them. Descriptive on purpose: the screen
/// search must not borrow the name of Google's feature.
pub const SCREEN_SEARCH: Text = Text::new("Bildschirmsuche", "Screen search");
pub const ASSISTANT: Text = Text::new("Assistent", "Assistant");

/// Folder name under %APPDATA% / %LOCALAPPDATA%, credential prefix, autostart value name.
pub const APP_ID: &str = "Pilotlight";

/// The resident process and its worker modes.
pub const EXE_NAME: &str = "pilotlight.exe";

/// The client app with history and settings.
pub const CLIENT_EXE_NAME: &str = "pilotlight-app.exe";

/// Identity of the sparse package; must match `packaging/AppxManifest.xml` and the
/// `<msix>` element in `apps/pilotlight/app.manifest`.
pub const PACKAGE_NAME: &str = "Pilotlight.App";
pub const PACKAGE_PUBLISHER: &str = "CN=Pilotlight";

/// Scheme Windows uses to launch us for the Copilot key when no instance is running.
pub const COPILOT_PROTOCOL: &str = "pilotlight-copilotkey";

name_pair!(
    /// Hidden top-level window of the resident process. Top-level (not message-only)
    /// because the shell looks up the Copilot fast-path property on it and
    /// `FindWindowW` only sees top-level windows.
    DAEMON_WINDOW_CLASS,
    DAEMON_WINDOW_CLASS_W = "Pilotlight.Daemon"
);
name_pair!(
    /// IPC window of the `--circle` worker.
    CIRCLE_WINDOW_CLASS,
    CIRCLE_WINDOW_CLASS_W = "Pilotlight.Worker.Circle"
);
name_pair!(
    /// IPC window of the `--assist` worker.
    ASSIST_WINDOW_CLASS,
    ASSIST_WINDOW_CLASS_W = "Pilotlight.Worker.Assist"
);
name_pair!(
    /// Full-screen overlay of the `--circle` worker.
    CIRCLE_OVERLAY_CLASS,
    CIRCLE_OVERLAY_CLASS_W = "Pilotlight.Overlay.Circle"
);
name_pair!(
    /// Input pill of the `--assist` worker.
    ASSIST_OVERLAY_CLASS,
    ASSIST_OVERLAY_CLASS_W = "Pilotlight.Overlay.Assist"
);
name_pair!(
    /// Window title of the hidden daemon window.
    DAEMON_WINDOW_TITLE,
    DAEMON_WINDOW_TITLE_W = "Pilotlight"
);
name_pair!(
    /// Single-instance guard of the resident process, per session.
    DAEMON_MUTEX,
    DAEMON_MUTEX_W = "Local\\Pilotlight.Daemon"
);

/// Message the shell sends for the Copilot key ("fast path"), stored as a window
/// property on the daemon window. WM_APP + 1, as in Microsoft's sample.
pub const WM_COPILOT_KEY: u32 = 0x8001;

/// `wParam` values of [`WM_COPILOT_KEY`], as declared in the package manifest.
pub const COPILOT_TAP: usize = 0;
pub const COPILOT_HOLD_START: usize = 1;
pub const COPILOT_HOLD_STOP: usize = 2;

/// Command-line switches of `pilotlight.exe`.
pub const ARG_CIRCLE: &str = "--circle";
pub const ARG_ASSIST: &str = "--assist";
/// How a worker was triggered (`tap`, `hold`, `menu`, `hotkey`, `ipc`).
pub const ARG_VIA: &str = "--via";
/// Runs the local AI runtime (in `pilotlight.exe` and in its own `pilotlight-runtime.exe`).
pub const ARG_RUNTIME: &str = "--runtime";
/// Calls a runtime method and prints the result (`pilotlight.exe --rpc <method> [params]`).
pub const ARG_RPC: &str = "--rpc";

// The local AI runtime is a product of its own: clients start it on demand and it
// exits when idle; the daemon above has nothing to do with it.

/// Named pipe of the local AI runtime: `\\.\pipe\` + this name + `.` + the user's SID
/// ([`crate::paths::runtime_pipe`]), so every signed-in user has their own runtime.
/// Other programs connect to it, so a rename breaks them; see `docs/runtime-api.md`.
pub const RUNTIME_PIPE_NAME: &str = "Pilotlight.Runtime";

/// Prefix of the runtime's single-instance mutex; the pipe name follows, so a test
/// runtime on another pipe does not collide with the real one. Per session.
pub const RUNTIME_MUTEX_PREFIX: &str = "Local\\";

/// Executable of the runtime on its own.
pub const RUNTIME_EXE_NAME: &str = "pilotlight-runtime.exe";

/// Per-user registry key (under HKCU) where the installer records how to start the
/// runtime: value [`RUNTIME_REG_PATH`] is the executable, started with [`ARG_RUNTIME`].
pub const RUNTIME_REG_KEY: &str = "Software\\Pilotlight\\Runtime";
pub const RUNTIME_REG_PATH: &str = "Path";
/// Value with the full pipe path, for clients that cannot look up the SID.
pub const RUNTIME_REG_PIPE: &str = "Pipe";

/// The installer's entry under `HKCU\…\Uninstall`.
pub const UNINSTALL_REG_KEY: &str =
    "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\Pilotlight";

/// User agent of our HTTP requests, `pilotlight/<version>`.
pub fn user_agent() -> String {
    format!("{}/{}", APP_ID.to_lowercase(), env!("CARGO_PKG_VERSION"))
}
