//! Foundry Local on demand: the server starts when the assistant needs it
//! and stops by itself after [`IDLE_MINUTES`] without requests. Only that
//! stop frees the model's memory (Phi-4-mini holds about 3.6 GB; the daemon
//! alone about 30 MB): `foundry model unload` keeps it, and loading again
//! takes another 3.6 GB.
//!
//! Measured on a Snapdragon X Elite (Foundry Local 0.14, Phi-4-mini on the
//! GPU): the server is up 1.8 s after `foundry server start`; loading the
//! model takes about 6 s, also when the file is still in the OS cache. A
//! chat request does not load a model by itself ("must be loaded before
//! inference"), and the API only knows model ids
//! (`Phi-4-mini-instruct-generic-gpu:5`), not aliases (`phi-4-mini`).
//! Hence: start, load through the CLI, and ask the CLI for the id.
//!
//! [`setup`] installs Foundry through winget, sets a fixed port and the idle
//! timeout, and downloads the model: the same commands a user would type, run
//! with fixed arguments and no shell, skipping what is already done.

use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use emberwick_core::tr;
use serde::Deserialize;

use crate::error::Error;
use crate::session::{Prepare, Prepared, Progress};

/// Minutes without requests until Foundry stops; [`setup`] writes the same
/// into Foundry's own settings.
pub const IDLE_MINUTES: u32 = 10;

/// Foundry Local's command.
pub const FOUNDRY: &str = "foundry";
/// Windows' package manager, which installs Foundry Local.
pub const WINGET: &str = "winget";
/// Where App Installer (with winget) comes from when it is missing.
pub const APP_INSTALLER_URL: &str = "https://apps.microsoft.com/detail/9nblggh4nns1";
/// Foundry Local's license terms, as winget lists them.
pub const LICENSE_URL: &str = "https://github.com/microsoft/Foundry-Local/blob/main/LICENSE";

/// The commands, behind a trait so the flows can be tested without Foundry
/// or winget.
pub trait Cli {
    /// Runs `program` (one of [`FOUNDRY`] and [`WINGET`]) with `args` and
    /// returns its standard output.
    fn run(&self, program: &str, args: &[&str], timeout: Duration, cancel: &dyn Fn() -> bool) -> Result<String, Error>;
}

/// The installed commands.
pub struct FoundryCli;

impl Cli for FoundryCli {
    fn run(&self, program: &str, args: &[&str], timeout: Duration, cancel: &dyn Fn() -> bool) -> Result<String, Error> {
        use std::os::windows::process::CommandExt;
        // The pill has no console; without this every call flashes one.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let mut child = Command::new(program)
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .map_err(|e| {
                emberwick_core::warn!("{program} nicht startbar: {e}");
                Error::LocalServer(missing(program))
            })?;
        // Read on threads: a full pipe would stall the child.
        let reader = |pipe: Option<Box<dyn Read + Send>>| {
            std::thread::spawn(move || {
                let mut s = String::new();
                if let Some(mut p) = pipe {
                    let _ = p.read_to_string(&mut s);
                }
                s
            })
        };
        let out = reader(child.stdout.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let err = reader(child.stderr.take().map(|p| Box::new(p) as Box<dyn Read + Send>));
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            if cancel() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::Cancelled);
            }
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                return Err(Error::LocalServer(tr!(
                    "{program} antwortet nicht rechtzeitig.",
                    "{program} didn't answer in time.",
                    program = display(program)
                )));
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        let out = out.join().unwrap_or_default();
        let err = err.join().unwrap_or_default();
        if !status.success() {
            let detail = strip_ansi(if err.trim().is_empty() { out.trim() } else { err.trim() });
            // winget prints progress bars; the last lines carry the reason.
            let lines: Vec<&str> = detail.lines().map(str::trim).filter(|l| !l.is_empty()).collect();
            let detail = lines[lines.len().saturating_sub(3)..].join(" ");
            emberwick_core::warn!("{program} {} fehlgeschlagen ({status}): {detail}", args.join(" "));
            return Err(Error::LocalServer(tr!(
                "{program} meldet einen Fehler ({code}): {detail}",
                "{program} reports an error ({code}): {detail}",
                program = display(program),
                code = status.code().map_or_else(|| "?".to_string(), |c| format!("{:#x}", c as u32)),
                detail = detail.chars().take(300).collect::<String>()
            )));
        }
        Ok(out)
    }
}

fn display(program: &str) -> &str {
    if program == FOUNDRY { "Foundry Local" } else { program }
}

/// Why `program` cannot be started.
fn missing(program: &str) -> String {
    if program == WINGET {
        tr!(
            "winget fehlt. Es kommt mit dem App-Installer aus dem Microsoft Store: {url}",
            "winget is missing. It comes with App Installer from the Microsoft Store: {url}",
            url = APP_INSTALLER_URL
        )
    } else {
        tr!(
            "Foundry Local ist nicht installiert. Im Tab „Assistent“ richtet „Foundry Local einrichten“ es ein.",
            "Foundry Local isn't installed. \"Set up Foundry Local\" on the Assistant tab sets it up."
        )
        .into()
    }
}

fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\u{1b}' {
            for c in chars.by_ref() {
                if c.is_ascii_alphabetic() {
                    break;
                }
            }
        } else {
            out.push(c);
        }
    }
    out
}

/// The port of a loopback base URL; Foundry is only started for these.
pub fn loopback_port(base_url: &str) -> Option<u16> {
    let rest = base_url.trim().strip_prefix("http://")?;
    let authority = rest.split('/').next()?;
    let (host, port) = authority.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    matches!(host, "127.0.0.1" | "localhost" | "[::1]").then_some(port)
}

fn listening(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok()
}

#[derive(Deserialize)]
struct Started {
    #[serde(default)]
    port: Option<u16>,
}

#[derive(Deserialize)]
struct Loaded {
    #[serde(default)]
    models: Vec<LoadedModel>,
}

#[derive(Deserialize)]
struct LoadedModel {
    #[serde(default)]
    alias: String,
    #[serde(default)]
    id: String,
}

/// The id of `model` (alias or id) among the loaded models.
fn loaded_id(json: &str, model: &str) -> Option<String> {
    let l: Loaded = serde_json::from_str(json.trim()).ok()?;
    l.models
        .into_iter()
        .find(|m| m.alias.eq_ignore_ascii_case(model) || m.id.eq_ignore_ascii_case(model))
        .map(|m| m.id)
}

/// Starts Foundry on `port` if nothing listens there, loads `model` if it is
/// not loaded, and returns the id the API expects.
pub fn ensure(cli: &dyn Cli, port: u16, model: &str, progress: &Progress) -> Result<String, Error> {
    let cancel = || progress.is_cancelled();
    let model = model.trim();
    if model.is_empty() {
        return Err(Error::LocalServer(
            tr!("Für Foundry Local ist kein Modell eingetragen.", "No model is set for Foundry Local.").into(),
        ));
    }
    if !listening(port) {
        progress.status(tr!("Foundry Local wird gestartet …", "Starting Foundry Local …"));
        let started = Instant::now();
        let (p, idle) = (port.to_string(), IDLE_MINUTES.to_string());
        let args = ["server", "start", "--port", &p, "--idle-timeout", &idle, "-o", "json"];
        let out = cli.run(FOUNDRY, &args, Duration::from_secs(60), &cancel)?;
        // Already running on another port (started by hand with `auto`): this
        // address would never answer.
        let running_on = serde_json::from_str::<Started>(out.trim()).ok().and_then(|s| s.port);
        if let Some(other) = running_on.filter(|&o| o != port) {
            return Err(Error::LocalServer(tr!(
                "Foundry Local läuft schon auf Port {other} statt {port}. Bitte „foundry server stop“ ausführen oder die Adresse anpassen.",
                "Foundry Local is already running on port {other} instead of {port}. Please run \"foundry server stop\" or change the address.",
                other = other,
                port = port
            )));
        }
        emberwick_core::info!("Foundry Local gestartet in {} ms", started.elapsed().as_millis());
    }
    let list = || cli.run(FOUNDRY, &["model", "list", "--loaded", "-o", "json"], Duration::from_secs(30), &cancel);
    if let Some(id) = loaded_id(&list()?, model) {
        return Ok(id);
    }
    progress.status(tr!("Modell wird geladen …", "Loading the model …"));
    let started = Instant::now();
    cli.run(FOUNDRY, &["model", "load", model, "-o", "json"], Duration::from_secs(300), &cancel)?;
    emberwick_core::info!("Foundry-Modell {model} geladen in {} ms", started.elapsed().as_millis());
    loaded_id(&list()?, model).ok_or_else(|| {
        Error::LocalServer(tr!(
            "Foundry Local hat „{model}“ nicht geladen. Ist das Modell heruntergeladen (foundry model download {model})?",
            "Foundry Local didn't load \"{model}\". Is the model downloaded (foundry model download {model})?",
            model = model
        ))
    })
}

/// The preparation step for a provider with Foundry Local as its server;
/// `None` for addresses that are not on this computer.
pub fn prepare(base_url: &str, model: &str) -> Option<Prepare> {
    let port = loopback_port(base_url)?;
    let model = model.to_string();
    Some(Box::new(move |p: &Progress| {
        let id = ensure(&FoundryCli, port, &model, p)?;
        Ok(Prepared { client: None, model: Some(id) })
    }))
}

/// What [`setup`] is doing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SetupStep {
    Check,
    Install,
    Configure,
    Download,
}

impl SetupStep {
    pub fn label(self) -> &'static str {
        match self {
            SetupStep::Check => tr!("Prüft, was schon da ist …", "Checking what's already there…"),
            SetupStep::Install => tr!("Installiert Foundry Local über winget …", "Installing Foundry Local through winget…"),
            SetupStep::Configure => tr!("Stellt Port und Leerlauf ein …", "Setting the port and idle time…"),
            SetupStep::Download => tr!("Lädt das Modell herunter …", "Downloading the model…"),
        }
    }
}

/// What [`setup`] found already done.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SetupReport {
    pub installed_before: bool,
    pub configured_before: bool,
    pub cached_before: bool,
}

#[derive(Deserialize)]
struct Settings {
    #[serde(default)]
    settings: Vec<Setting>,
}

#[derive(Deserialize)]
struct Setting {
    key: String,
    #[serde(default)]
    value: String,
}

#[derive(Deserialize)]
struct Status {
    #[serde(default)]
    running: bool,
}

/// winget's arguments: the package by its exact id from the official source,
/// without questions. winget checks the package's signature and hash.
const INSTALL: &[&str] = &[
    "install",
    "--id",
    "Microsoft.FoundryLocal",
    "--exact",
    "--source",
    "winget",
    "--accept-package-agreements",
    "--accept-source-agreements",
    "--silent",
    "--disable-interactivity",
];

/// Installs Foundry Local, gives it `port` and [`IDLE_MINUTES`], and downloads
/// `model`; steps already done are skipped. `free_bytes` says how much room
/// the model cache has (checked before a download, `None` = unknown). A
/// Foundry service this started is stopped again at the end.
pub fn setup(
    cli: &dyn Cli,
    port: u16,
    model: &str,
    free_bytes: &dyn Fn() -> Option<u64>,
    step: &dyn Fn(SetupStep),
    cancel: &dyn Fn() -> bool,
) -> Result<SetupReport, Error> {
    let quick = Duration::from_secs(60);
    let mut report = SetupReport::default();
    step(SetupStep::Check);
    report.installed_before = cli.run(FOUNDRY, &["--version"], quick, cancel).is_ok();
    if !report.installed_before {
        step(SetupStep::Install);
        cli.run(WINGET, &["--version"], quick, cancel)?;
        let started = Instant::now();
        cli.run(WINGET, INSTALL, Duration::from_secs(30 * 60), cancel)?;
        emberwick_core::info!("Foundry Local installiert in {} s", started.elapsed().as_secs());
        cli.run(FOUNDRY, &["--version"], quick, cancel).map_err(|_| {
            Error::LocalServer(
                tr!(
                    "Foundry Local ist installiert, aber noch nicht aufrufbar. Bitte die App neu starten und noch einmal einrichten.",
                    "Foundry Local is installed but can't be called yet. Please restart the app and set it up again."
                )
                .into(),
            )
        })?;
    }

    // The settings first: a service started later then listens on the port.
    let shown = cli.run(FOUNDRY, &["config", "show", "-o", "json"], quick, cancel)?;
    let current: Vec<Setting> = serde_json::from_str::<Settings>(shown.trim()).map(|s| s.settings).unwrap_or_default();
    let value = |key: &str| current.iter().find(|s| s.key == key).map(|s| s.value.trim().to_string());
    let wanted = [("port", port.to_string()), ("idle-timeout-minutes", IDLE_MINUTES.to_string())];
    let changes: Vec<&(&str, String)> = wanted.iter().filter(|(k, v)| value(k).as_deref() != Some(v.as_str())).collect();
    report.configured_before = changes.is_empty();
    if !changes.is_empty() {
        step(SetupStep::Configure);
        for (key, value) in changes {
            cli.run(FOUNDRY, &["config", "set", key, value, "--force", "-o", "json"], quick, cancel)?;
        }
    }

    // Listing the cache starts the service; it is stopped again unless it ran.
    let was_running = cli
        .run(FOUNDRY, &["server", "status", "-o", "json"], quick, cancel)
        .ok()
        .and_then(|s| serde_json::from_str::<Status>(s.trim()).ok())
        .is_some_and(|s| s.running);
    let result = download(cli, model, free_bytes, step, cancel, &mut report);
    if !was_running {
        let _ = cli.run(FOUNDRY, &["server", "stop"], quick, &|| false);
    }
    result.map(|_| report)
}

/// About what Phi-4-mini needs on disk, with room for Foundry's own files.
pub const MODEL_SPACE: u64 = 4_500 * 1024 * 1024;

fn download(
    cli: &dyn Cli,
    model: &str,
    free_bytes: &dyn Fn() -> Option<u64>,
    step: &dyn Fn(SetupStep),
    cancel: &dyn Fn() -> bool,
    report: &mut SetupReport,
) -> Result<(), Error> {
    let cached = cli.run(FOUNDRY, &["cache", "list", "-o", "json"], Duration::from_secs(120), cancel)?;
    report.cached_before = serde_json::from_str::<Loaded>(cached.trim())
        .is_ok_and(|l| l.models.iter().any(|m| m.alias.eq_ignore_ascii_case(model) || m.id.eq_ignore_ascii_case(model)));
    if report.cached_before {
        return Ok(());
    }
    if let Some(free) = free_bytes().filter(|&f| f < MODEL_SPACE) {
        return Err(Error::LocalServer(tr!(
            "Zu wenig freier Speicher für das Modell: {free} GB frei, nötig sind etwa {need} GB.",
            "Not enough free disk space for the model: {free} GB free, about {need} GB needed.",
            free = emberwick_core::i18n::fixed(free as f64 / 1e9, 1),
            need = emberwick_core::i18n::fixed(MODEL_SPACE as f64 / 1e9, 1)
        )));
    }
    step(SetupStep::Download);
    let started = Instant::now();
    cli.run(FOUNDRY, &["model", "download", model], Duration::from_secs(4 * 3600), cancel)?;
    emberwick_core::info!("Foundry-Modell {model} heruntergeladen in {} s", started.elapsed().as_secs());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Answers like Foundry 0.14 does; records the calls.
    struct FakeCli {
        calls: Mutex<Vec<String>>,
        loaded: Mutex<bool>,
        start_port: u16,
    }

    impl FakeCli {
        fn new(loaded: bool, start_port: u16) -> Self {
            FakeCli { calls: Mutex::default(), loaded: Mutex::new(loaded), start_port }
        }
    }

    impl Cli for FakeCli {
        fn run(&self, _: &str, args: &[&str], _: Duration, _: &dyn Fn() -> bool) -> Result<String, Error> {
            self.calls.lock().unwrap().push(args.join(" "));
            let loaded = *self.loaded.lock().unwrap();
            Ok(match args {
                ["server", "start", ..] => {
                    format!(r#"{{"running":true,"webUrls":["http://127.0.0.1:{0}"],"port":{0}}}"#, self.start_port)
                }
                ["model", "list", ..] if loaded => {
                    r#"{"models":[{"alias":"phi-4-mini","id":"Phi-4-mini-instruct-generic-gpu:5","device":"Gpu"}]}"#.into()
                }
                ["model", "list", ..] => r#"{"models":[]}"#.into(),
                ["model", "load", ..] => {
                    *self.loaded.lock().unwrap() = true;
                    r#"{"success":true,"message":"Loaded"}"#.into()
                }
                _ => String::new(),
            })
        }
    }

    fn free_port() -> u16 {
        std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port()
    }

    #[test]
    fn a_stopped_server_is_started_and_the_model_loaded() {
        let port = free_port();
        let cli = FakeCli::new(false, port);
        let id = crate::session::test_progress(|p| ensure(&cli, port, "phi-4-mini", p)).unwrap();
        assert_eq!(id, "Phi-4-mini-instruct-generic-gpu:5");
        assert_eq!(
            *cli.calls.lock().unwrap(),
            [
                format!("server start --port {port} --idle-timeout 10 -o json"),
                "model list --loaded -o json".into(),
                "model load phi-4-mini -o json".into(),
                "model list --loaded -o json".into(),
            ]
        );
    }

    #[test]
    fn a_running_server_with_the_model_costs_one_question() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let cli = FakeCli::new(true, port);
        let id = crate::session::test_progress(|p| ensure(&cli, port, "Phi-4-mini-instruct-generic-gpu:5", p)).unwrap();
        assert_eq!(id, "Phi-4-mini-instruct-generic-gpu:5");
        assert_eq!(*cli.calls.lock().unwrap(), ["model list --loaded -o json"]);
    }

    #[test]
    fn a_server_on_another_port_is_reported() {
        let port = free_port();
        let cli = FakeCli::new(true, 62799);
        let e = crate::session::test_progress(|p| ensure(&cli, port, "phi-4-mini", p)).unwrap_err();
        assert!(e.to_string().contains("62799"), "{e}");
    }

    #[test]
    fn only_loopback_addresses_are_started() {
        assert_eq!(loopback_port("http://127.0.0.1:5273/v1"), Some(5273));
        assert_eq!(loopback_port("http://localhost:5273"), Some(5273));
        assert_eq!(loopback_port("https://127.0.0.1:5273/v1"), None);
        assert_eq!(loopback_port("http://192.168.0.5:5273/v1"), None);
        assert_eq!(loopback_port("http://127.0.0.1/v1"), None);
        assert!(prepare("https://api.openai.com/v1", "gpt-5").is_none());
    }

    /// A machine as the setup finds it; records `program args`.
    #[derive(Default)]
    struct Machine {
        calls: Mutex<Vec<String>>,
        winget: bool,
        installed: Mutex<bool>,
        config: Mutex<(String, String)>,
        cached: Mutex<bool>,
        running: bool,
    }

    impl Cli for Machine {
        fn run(&self, program: &str, args: &[&str], _: Duration, _: &dyn Fn() -> bool) -> Result<String, Error> {
            self.calls.lock().unwrap().push(format!("{program} {}", args.join(" ")));
            let fail = || Err(Error::LocalServer(missing(program)));
            if program == WINGET {
                if !self.winget {
                    return fail();
                }
                if args.first() == Some(&"install") {
                    *self.installed.lock().unwrap() = true;
                }
                return Ok("v1.30".into());
            }
            if !*self.installed.lock().unwrap() {
                return fail();
            }
            Ok(match args {
                ["--version"] => "0.14.0".into(),
                ["config", "show", ..] => {
                    let c = self.config.lock().unwrap();
                    format!(
                        r#"{{"settings":[{{"key":"port","value":"{}","userSet":false}},{{"key":"idle-timeout-minutes","value":"{}","userSet":false}}]}}"#,
                        c.0, c.1
                    )
                }
                ["config", "set", "port", v, ..] => {
                    self.config.lock().unwrap().0 = v.to_string();
                    String::new()
                }
                ["config", "set", "idle-timeout-minutes", v, ..] => {
                    self.config.lock().unwrap().1 = v.to_string();
                    String::new()
                }
                ["server", "status", ..] => format!(r#"{{"running":{}}}"#, self.running),
                ["cache", "list", ..] if *self.cached.lock().unwrap() => {
                    r#"{"models":[{"alias":"phi-4-mini","id":"Phi-4-mini-instruct-generic-gpu:5","cached":true}]}"#.into()
                }
                ["cache", "list", ..] => r#"{"models":[]}"#.into(),
                ["model", "download", ..] => {
                    *self.cached.lock().unwrap() = true;
                    String::new()
                }
                _ => String::new(),
            })
        }
    }

    fn run_setup(m: &Machine, free: Option<u64>) -> (Result<SetupReport, Error>, Vec<SetupStep>) {
        let steps = Mutex::new(Vec::new());
        let r = setup(m, 5273, "phi-4-mini", &|| free, &|s| steps.lock().unwrap().push(s), &|| false);
        (r, steps.into_inner().unwrap())
    }

    #[test]
    fn a_fresh_machine_gets_everything_in_order() {
        let m = Machine {
            winget: true,
            config: Mutex::new(("auto".into(), "disabled".into())),
            ..Machine::default()
        };
        let (r, steps) = run_setup(&m, Some(100 << 30));
        assert_eq!(r.unwrap(), SetupReport::default());
        assert_eq!(steps, [SetupStep::Check, SetupStep::Install, SetupStep::Configure, SetupStep::Download]);
        let calls = m.calls.lock().unwrap().clone();
        assert_eq!(
            calls,
            [
                "foundry --version",
                "winget --version",
                "winget install --id Microsoft.FoundryLocal --exact --source winget --accept-package-agreements --accept-source-agreements --silent --disable-interactivity",
                "foundry --version",
                "foundry config show -o json",
                "foundry config set port 5273 --force -o json",
                "foundry config set idle-timeout-minutes 10 --force -o json",
                "foundry server status -o json",
                "foundry cache list -o json",
                "foundry model download phi-4-mini",
                "foundry server stop",
            ]
        );
    }

    #[test]
    fn what_is_done_is_skipped_and_a_running_service_keeps_running() {
        let m = Machine {
            installed: Mutex::new(true),
            config: Mutex::new(("5273".into(), "10".into())),
            cached: Mutex::new(true),
            running: true,
            ..Machine::default()
        };
        let (r, steps) = run_setup(&m, None);
        assert_eq!(
            r.unwrap(),
            SetupReport {
                installed_before: true,
                configured_before: true,
                cached_before: true
            }
        );
        assert_eq!(steps, [SetupStep::Check]);
        assert_eq!(
            *m.calls.lock().unwrap(),
            [
                "foundry --version",
                "foundry config show -o json",
                "foundry server status -o json",
                "foundry cache list -o json",
            ]
        );
    }

    #[test]
    fn missing_winget_and_a_full_disk_are_explained() {
        let m = Machine::default();
        let e = run_setup(&m, None).0.unwrap_err().to_string();
        assert!(e.contains(APP_INSTALLER_URL), "{e}");

        let m = Machine {
            installed: Mutex::new(true),
            config: Mutex::new(("5273".into(), "10".into())),
            ..Machine::default()
        };
        let e = run_setup(&m, Some(1 << 30)).0.unwrap_err().to_string();
        assert!(e.contains("GB"), "{e}");
        assert!(!m.calls.lock().unwrap().iter().any(|c| c.contains("download")));
        assert_eq!(m.calls.lock().unwrap().last().map(String::as_str), Some("foundry server stop"));
    }

    #[test]
    fn cli_output_loses_its_colours() {
        assert_eq!(strip_ansi("\u{1b}[1msuccess:\u{1b}[0m fertig"), "success: fertig");
    }
}
