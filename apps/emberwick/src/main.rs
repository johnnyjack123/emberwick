//! Resident process (hotkey, tray) plus the short-lived screen search and assistant modes.
//!
//! - `emberwick.exe`: resident process (see `daemon`).
//! - `emberwick.exe emberwick-copilotkey://?state=Tap`: protocol activation; forwarded to the
//!   running daemon, or this process becomes it.
//! - `emberwick.exe --circle | --assist [--via x]`: worker, started by the daemon.
//! - `emberwick.exe --quit`: stops the running daemon.
//! - `emberwick.exe --send <circle|assist|reload|app|quit>`: sends a command to the running
//!   daemon (scripts, shortcuts, tests).
//! - `emberwick.exe --runtime`: the local AI runtime for other programs. Hands over to
//!   `emberwick-runtime.exe` next to it (see [`runtime`]), else runs it in this process.
//!   Independent of the daemon.
//! - `emberwick.exe --rpc <method> [params]`: calls the local runtime and prints the JSON result.
//! - `--for <seconds>`: hidden debug flag, the daemon exits by itself.

#![windows_subsystem = "windows"]

mod assist;
mod circle;
mod daemon;
mod launcher;
mod manager;
mod process;
mod win;
mod worker;

use emberwick_core::app;
use emberwick_core::ipc::{self, Command, WorkerMode};

/// What triggered a worker; passed on as `--via`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Via {
    Tap,
    Hold,
    Menu,
    Hotkey,
    Ipc,
    /// The assistant asked from the launcher: no dictation.
    Launcher,
    /// The wake word (from the runtime).
    Wake,
}

impl Via {
    pub fn as_str(self) -> &'static str {
        match self {
            Via::Tap => "tap",
            Via::Hold => "hold",
            Via::Menu => "menu",
            Via::Hotkey => "hotkey",
            Via::Ipc => "ipc",
            Via::Launcher => "launcher",
            Via::Wake => "wake",
        }
    }
}

#[derive(Debug, PartialEq)]
enum Launch {
    Daemon {
        initial: Option<Command>,
        run_for: Option<u32>,
        ignored: Vec<String>,
    },
    Worker {
        mode: WorkerMode,
        via: String,
    },
    Send(Option<Command>),
    Runtime,
    Rpc(Vec<String>),
    IndexSync,
}

fn command_by_name(name: &str) -> Option<Command> {
    match name {
        "circle" => Some(Command::OpenCircle),
        "assist" => Some(Command::OpenAssist),
        "launcher" => Some(Command::OpenLauncher),
        "reload" => Some(Command::ConfigChanged),
        "app" => Some(Command::ShowApp),
        "quit" => Some(Command::Quit),
        _ => None,
    }
}

impl Launch {
    fn parse(args: &[String]) -> Launch {
        match args.first().map(String::as_str) {
            Some(a) if a == app::ARG_RUNTIME => return Launch::Runtime,
            Some(a) if a == app::ARG_RPC => return Launch::Rpc(args[1..].to_vec()),
            Some(a) if a == app::ARG_INDEX_SYNC => return Launch::IndexSync,
            _ => {}
        }
        let mut initial = None;
        let mut run_for = None;
        let mut via = String::from("ipc");
        let mut mode = None;
        let mut send = None;
        let mut ignored = Vec::new();
        let mut it = args.iter();
        while let Some(arg) = it.next() {
            match arg.as_str() {
                a if a == app::ARG_CIRCLE => mode = Some(WorkerMode::Circle),
                a if a == app::ARG_ASSIST => mode = Some(WorkerMode::Assist),
                a if a == app::ARG_LAUNCHER => mode = Some(WorkerMode::Launcher),
                // Read by the launcher itself.
                a if a == app::ARG_FOLDER => {
                    it.next();
                }
                a if a == app::ARG_VIA => via = it.next().cloned().unwrap_or(via),
                "--for" => run_for = it.next().and_then(|v| v.parse().ok()),
                "--quit" => send = Some(Some(Command::Quit)),
                // Read by `emberwick_core::i18n::from_args`.
                a if a == emberwick_core::i18n::ARG_LANG => {
                    it.next();
                }
                "--send" => send = Some(it.next().and_then(|n| command_by_name(n))),
                a => match ipc::command_from_uri(a) {
                    Some(cmd) => initial = Some(cmd),
                    None => ignored.push(a.to_string()),
                },
            }
        }
        match (mode, send) {
            (Some(mode), _) => Launch::Worker { mode, via },
            (None, Some(cmd)) => Launch::Send(cmd),
            (None, None) => Launch::Daemon {
                initial,
                run_for,
                ignored,
            },
        }
    }
}

/// `--runtime`: the installed runtime is `emberwick-runtime.exe`, with an application of
/// its own in the package. Older links, registry values and programs that start
/// `emberwick.exe --runtime` get that one too, so one runtime with one identity serves
/// everybody. Without it (a build of this crate alone) the runtime runs here.
fn runtime() -> i32 {
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(app::RUNTIME_EXE_NAME)));
    if let Some(exe) = beside.filter(|p| emberwick_core::files::probe(p).is_some())
        && emberwick_runtime_client::start_runtime_at(&exe).is_ok()
    {
        return 0;
    }
    emberwick_runtime::run()
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match Launch::parse(&args) {
        Launch::Worker { mode, via } => worker::run(mode, &via),
        Launch::Send(None) => 2,
        Launch::Send(Some(cmd)) => match ipc::send_to_daemon(cmd) {
            Ok(()) => 0,
            Err(ipc::IpcError::NotRunning) if cmd == Command::Quit => 0,
            Err(_) => 1,
        },
        Launch::Runtime => runtime(),
        Launch::Rpc(args) => emberwick_runtime::cli::run(&args),
        Launch::IndexSync => emberwick_runtime::cli::index_sync(),
        Launch::Daemon {
            initial,
            run_for,
            ignored,
        } => daemon::run(daemon::Options {
            initial,
            run_for,
            ignored,
        }),
    };
    std::process::exit(code);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> Launch {
        Launch::parse(&args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn parses_launch_modes() {
        assert_eq!(
            parse(&[]),
            Launch::Daemon {
                initial: None,
                run_for: None,
                ignored: vec![]
            }
        );
        assert_eq!(
            parse(&["--for", "15"]),
            Launch::Daemon {
                initial: None,
                run_for: Some(15),
                ignored: vec![]
            }
        );
        assert_eq!(
            parse(&["emberwick-copilotkey://?state=Down"]),
            Launch::Daemon {
                initial: Some(Command::CopilotHoldStart),
                run_for: None,
                ignored: vec![]
            }
        );
        assert_eq!(
            parse(&["--circle", "--via", "hold"]),
            Launch::Worker {
                mode: WorkerMode::Circle,
                via: "hold".into()
            }
        );
        assert_eq!(
            parse(&["--assist"]),
            Launch::Worker {
                mode: WorkerMode::Assist,
                via: "ipc".into()
            }
        );
        assert_eq!(
            parse(&["--launcher", "--folder", r"C:\Notizen", "--via", "hotkey"]),
            Launch::Worker {
                mode: WorkerMode::Launcher,
                via: "hotkey".into()
            }
        );
        assert_eq!(parse(&["--send", "launcher"]), Launch::Send(Some(Command::OpenLauncher)));
        assert_eq!(parse(&["--quit"]), Launch::Send(Some(Command::Quit)));
        assert_eq!(
            parse(&["--send", "reload"]),
            Launch::Send(Some(Command::ConfigChanged))
        );
        assert_eq!(parse(&["--send", "nonsense"]), Launch::Send(None));
        assert_eq!(parse(&["--runtime"]), Launch::Runtime);
        // The `emberwick-runtime:` link runs `--runtime` and nothing else; were a link
        // ever appended, nothing after it would count.
        assert_eq!(
            parse(&["--runtime", "emberwick-runtime:x", "--rpc", "--send", "quit"]),
            Launch::Runtime
        );
        assert_eq!(parse(&["--index-sync"]), Launch::IndexSync);
        assert_eq!(
            parse(&["--rpc", "runtime.status", "{}"]),
            Launch::Rpc(vec!["runtime.status".into(), "{}".into()])
        );
        assert_eq!(
            parse(&["--bogus"]),
            Launch::Daemon {
                initial: None,
                run_for: None,
                ignored: vec!["--bogus".into()]
            }
        );
    }
}
