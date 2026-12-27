//! Foundry Local, Microsoft's local model server, through its command line: installing it
//! through winget, setting its port and idle time, downloading a model into its cache and
//! removing it again, and whether it holds the model and stopping it. The user sees the
//! model in the runtime manager on the page Models (group "Lokales Sprachmodell") and on
//! its page Sprachmodell; that it runs through Foundry is a detail. Starting Foundry and
//! loading the model for a program is [`ensure`], which the runtime's module `llm` calls.
//!
//! [`setup`] runs the same commands a user would type, with fixed arguments and no shell,
//! skipping what is already done. Everything goes through [`Cli`], so the flows are
//! tested without Foundry or winget.

use std::fmt;
use std::io::Read;
use std::net::{SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use emberwick_core::tr;
use serde::Deserialize;

/// The whole minutes Foundry gets for `[runtime.llm] idle_s`: it counts in minutes, and 0
/// would keep it running for good.
pub fn idle_minutes(idle_s: u32) -> u32 {
    idle_s.div_ceil(60).clamp(1, 24 * 60)
}

/// The port of a loopback base URL; Foundry is only started and stopped for these.
pub fn loopback_port(base_url: &str) -> Option<u16> {
    let rest = base_url.trim().strip_prefix("http://")?;
    let authority = rest.split('/').next()?;
    let (host, port) = authority.rsplit_once(':')?;
    let port: u16 = port.parse().ok()?;
    matches!(host, "127.0.0.1" | "localhost" | "[::1]").then_some(port)
}

/// Whether something listens on `port` on this computer: Foundry's server, if it is
/// its port. Cheaper than any command, and it starts nothing.
pub fn listening(port: u16) -> bool {
    let addr = SocketAddr::from(([127, 0, 0, 1], port));
    TcpStream::connect_timeout(&addr, Duration::from_millis(400)).is_ok()
}

/// Foundry Local's command.
pub const FOUNDRY: &str = "foundry";
/// Windows' package manager, which installs Foundry Local.
pub const WINGET: &str = "winget";
/// Where App Installer (with winget) comes from when it is missing.
pub const APP_INSTALLER_URL: &str = "https://apps.microsoft.com/detail/9nblggh4nns1";
/// Foundry Local's license terms, as winget lists them.
pub const LICENSE_URL: &str = "https://github.com/microsoft/Foundry-Local/blob/main/LICENSE";

/// What went wrong with Foundry Local or winget.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// A command is missing, failed or took too long; the text is for the user.
    Failed(String),
    /// Foundry Local or the model is not installed; the text says which and where to get it.
    Missing(String),
    /// The user stopped a command before it finished.
    Cancelled,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Failed(text) | Error::Missing(text) => f.write_str(text),
            Error::Cancelled => f.write_str(tr!("Abgebrochen.", "Cancelled.")),
        }
    }
}

impl std::error::Error for Error {}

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
                Error::Failed(missing(program))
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
            if let Some(status) = child.try_wait().map_err(|e| Error::Failed(e.to_string()))? {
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
                return Err(Error::Failed(tr!(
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
            return Err(Error::Failed(tr!(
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
            "Foundry Local ist nicht installiert. Es kommt mit dem lokalen Sprachmodell: in {runtime} unter „Modelle“.",
            "Foundry Local isn't installed. It comes with the local language model: in {runtime} under Models.",
            runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
        )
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

#[derive(Deserialize)]
struct Models {
    #[serde(default)]
    models: Vec<Model>,
}

#[derive(Deserialize)]
struct Model {
    #[serde(default)]
    alias: String,
    #[serde(default)]
    id: String,
}

/// The id of `model` (alias or id) in a model list as `foundry model list --loaded` and
/// `foundry cache list` print it with `-o json`.
pub fn find_model(json: &str, model: &str) -> Option<String> {
    let l: Models = serde_json::from_str(json.trim()).ok()?;
    l.models
        .into_iter()
        .find(|m| m.alias.eq_ignore_ascii_case(model) || m.id.eq_ignore_ascii_case(model))
        .map(|m| m.id)
}

/// Whether Foundry Local can be called.
pub fn installed(cli: &dyn Cli, cancel: &dyn Fn() -> bool) -> bool {
    cli.run(FOUNDRY, &["--version"], Duration::from_secs(60), cancel).is_ok()
}

/// Whether `model` (alias or id) is in Foundry's cache. Listing the cache starts Foundry's
/// service if it is not running; [`setup`] stops it again.
pub fn cached(cli: &dyn Cli, model: &str, cancel: &dyn Fn() -> bool) -> Result<bool, Error> {
    let list = cli.run(FOUNDRY, &["cache", "list", "-o", "json"], Duration::from_secs(120), cancel)?;
    Ok(find_model(&list, model).is_some())
}

/// Whether `model` is in Foundry's cache, asked the way [`setup`] asks: a service the
/// question started is stopped again, so checking leaves nothing running.
pub fn check(cli: &dyn Cli, model: &str, cancel: &dyn Fn() -> bool) -> Result<bool, Error> {
    let was_running = running(cli, cancel);
    let result = cached(cli, model, cancel);
    if !was_running {
        let _ = cli.run(FOUNDRY, &["server", "stop"], Duration::from_secs(60), &|| false);
    }
    result
}

/// Removes `model` from Foundry's cache without a question on the console (there is none).
/// Foundry Local itself stays installed; Windows' settings uninstall it.
pub fn remove(cli: &dyn Cli, model: &str, cancel: &dyn Fn() -> bool) -> Result<(), Error> {
    let was_running = running(cli, cancel);
    let result = cli
        .run(FOUNDRY, &["cache", "remove", model, "--force"], Duration::from_secs(300), cancel)
        .map(|_| emberwick_core::info!("Foundry-Modell {model} entfernt"));
    if !was_running {
        let _ = cli.run(FOUNDRY, &["server", "stop"], Duration::from_secs(60), &|| false);
    }
    result
}

/// Whether the running server holds `model` (alias or id). Ask only while it runs
/// ([`listening`]): the question would start it otherwise.
pub fn loaded(cli: &dyn Cli, model: &str, cancel: &dyn Fn() -> bool) -> Result<bool, Error> {
    let list = cli.run(FOUNDRY, &["model", "list", "--loaded", "-o", "json"], Duration::from_secs(30), cancel)?;
    Ok(find_model(&list, model).is_some())
}

/// Stops Foundry's server, which is the only way to free the model's memory:
/// `foundry model unload` keeps it (see [`ensure`]). The next question of the
/// assistant starts it again.
pub fn stop(cli: &dyn Cli) -> Result<(), Error> {
    cli.run(FOUNDRY, &["server", "stop"], Duration::from_secs(60), &|| false)
        .map(|_| emberwick_core::info!("Foundry Local beendet"))
}

#[derive(Deserialize)]
struct Started {
    #[serde(default)]
    port: Option<u16>,
}

/// Starts Foundry on `port` with `idle_minutes` if nothing listens there, loads `model` if
/// it is not loaded, and returns the id the API expects. A server that runs already keeps
/// the idle time it was started with. `status` hears each step for the user. Never
/// downloads: Foundry or a model that is not there is [`Error::Missing`].
///
/// Measured on a Snapdragon X Elite (Foundry Local 0.14, Phi-4-mini on the GPU): the
/// server is up 1.8 s after `foundry server start`; loading the model takes about 6 s,
/// also when the file is still in the OS cache. A chat request does not load a model by
/// itself ("must be loaded before inference"), and the API only knows model ids
/// (`Phi-4-mini-instruct-generic-gpu:5`), not aliases (`phi-4-mini`). Hence: start, load
/// through the CLI, and ask the CLI for the id. Only stopping the server frees the
/// model's memory (about 3.6 GB): `foundry model unload` keeps it.
pub fn ensure(
    cli: &dyn Cli,
    port: u16,
    idle_minutes: u32,
    model: &str,
    status: &dyn Fn(&str),
    cancel: &dyn Fn() -> bool,
) -> Result<String, Error> {
    let model = model.trim();
    if model.is_empty() {
        return Err(Error::Failed(
            tr!("Für Foundry Local ist kein Modell eingetragen.", "No model is set for Foundry Local.").into(),
        ));
    }
    if !listening(port) {
        if !installed(cli, cancel) {
            return Err(Error::Missing(tr!(
                "Foundry Local ist nicht installiert. Herunterladen in {runtime} unter „Modelle“.",
                "Foundry Local isn't installed. Download it in {runtime} under Models.",
                runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
            )));
        }
        status(tr!("Foundry Local wird gestartet …", "Starting Foundry Local …"));
        let started = Instant::now();
        let (p, idle) = (port.to_string(), idle_minutes.to_string());
        let args = ["server", "start", "--port", &p, "--idle-timeout", &idle, "-o", "json"];
        let out = cli.run(FOUNDRY, &args, Duration::from_secs(60), cancel)?;
        // Already running on another port (started by hand with `auto`): this address
        // would never answer.
        let running_on = serde_json::from_str::<Started>(out.trim()).ok().and_then(|s| s.port);
        if let Some(other) = running_on.filter(|&o| o != port) {
            return Err(Error::Failed(tr!(
                "Foundry Local läuft schon auf Port {other} statt {port}. Bitte „foundry server stop“ ausführen.",
                "Foundry Local is already running on port {other} instead of {port}. Please run \"foundry server stop\".",
                other = other,
                port = port
            )));
        }
        emberwick_core::info!("Foundry Local gestartet in {} ms", started.elapsed().as_millis());
    }
    let list = || cli.run(FOUNDRY, &["model", "list", "--loaded", "-o", "json"], Duration::from_secs(30), cancel);
    if let Some(id) = find_model(&list()?, model) {
        return Ok(id);
    }
    // `model load` of a model that is not in the cache might fetch gigabytes; downloads
    // happen on the page Models, with the user's go-ahead.
    if !cached(cli, model, cancel)? {
        return Err(Error::Missing(tr!(
            "„{model}“ ist nicht heruntergeladen. Herunterladen in {runtime} unter „Modelle“.",
            "\"{model}\" isn't downloaded. Download it in {runtime} under Models.",
            model = model,
            runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
        )));
    }
    status(tr!("Modell wird geladen …", "Loading the model …"));
    let started = Instant::now();
    cli.run(FOUNDRY, &["model", "load", model, "-o", "json"], Duration::from_secs(300), cancel)?;
    emberwick_core::info!("Foundry-Modell {model} geladen in {} ms", started.elapsed().as_millis());
    find_model(&list()?, model).ok_or_else(|| {
        Error::Failed(tr!(
            "Foundry Local hat „{model}“ nicht geladen.",
            "Foundry Local didn't load \"{model}\".",
            model = model
        ))
    })
}

/// Whether Foundry's service runs; listing or removing starts it.
fn running(cli: &dyn Cli, cancel: &dyn Fn() -> bool) -> bool {
    cli.run(FOUNDRY, &["server", "status", "-o", "json"], Duration::from_secs(60), cancel)
        .ok()
        .and_then(|s| serde_json::from_str::<Status>(s.trim()).ok())
        .is_some_and(|s| s.running)
}

/// Where Foundry keeps its models unless told otherwise (`foundry cache cd`).
pub fn cache_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".foundry").join("cache").join("models"))
}

/// Whether Phi-4-mini looks to be in Foundry's default cache, without Foundry: after Foundry
/// was uninstalled its cache stays, and only the folder tells. Each candidate is looked at
/// through its own guard that may read only that path's metadata ([`files::probe`]), so
/// nothing else of the user's profile is opened. The layout is not a documented interface;
/// a miss only means the model counts as not installed.
///
/// [`files::probe`]: emberwick_core::files::probe
pub fn cached_on_disk(cache: &Path) -> bool {
    let publisher = cache.join("Microsoft");
    if emberwick_core::files::probe(&publisher) != Some(emberwick_core::files::Kind::Dir) {
        return false;
    }
    CACHE_VARIANTS.iter().any(|variant| {
        (1..=9).any(|version| {
            let dir = publisher.join(format!("Phi-4-mini-instruct-{variant}-{version}"));
            emberwick_core::files::probe(dir) == Some(emberwick_core::files::Kind::Dir)
        })
    })
}

/// The builds of Phi-4-mini Foundry picks for the hardware, as they are named in its cache
/// (model id with `:` as `-`, such as `Phi-4-mini-instruct-generic-gpu-5`).
const CACHE_VARIANTS: &[&str] = &["generic-gpu", "generic-cpu", "qnn-npu", "cuda-gpu", "openvino-npu", "openvino-gpu", "vitis-npu"];

/// Where the local language model stands, for its group on the page Models.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Local {
    /// Neither Foundry nor the model.
    NotInstalled,
    /// Foundry is there, the model is not.
    FoundryOnly,
    /// Foundry and the model.
    Installed,
    /// The model is in the cache, but Foundry was uninstalled.
    FoundryMissing,
}

/// What [`Local`] Foundry and its cache say: `cached` from [`check`] when Foundry runs, else
/// from [`cached_on_disk`].
pub fn local(installed: bool, cached: bool) -> Local {
    match (installed, cached) {
        (true, true) => Local::Installed,
        (true, false) => Local::FoundryOnly,
        (false, true) => Local::FoundryMissing,
        (false, false) => Local::NotInstalled,
    }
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

/// Installs Foundry Local, gives it `port` and `idle_minutes` ([`idle_minutes`]), and
/// downloads `model`; steps already done are skipped. `free_bytes` says how much room
/// the model cache has (checked before a download, `None` = unknown). A
/// Foundry service this started is stopped again at the end.
pub fn setup(
    cli: &dyn Cli,
    port: u16,
    idle_minutes: u32,
    model: &str,
    free_bytes: &dyn Fn() -> Option<u64>,
    step: &dyn Fn(SetupStep),
    cancel: &dyn Fn() -> bool,
) -> Result<SetupReport, Error> {
    let quick = Duration::from_secs(60);
    let mut report = SetupReport::default();
    step(SetupStep::Check);
    report.installed_before = installed(cli, cancel);
    if !report.installed_before {
        step(SetupStep::Install);
        cli.run(WINGET, &["--version"], quick, cancel)?;
        let started = Instant::now();
        cli.run(WINGET, INSTALL, Duration::from_secs(30 * 60), cancel)?;
        emberwick_core::info!("Foundry Local installiert in {} s", started.elapsed().as_secs());
        cli.run(FOUNDRY, &["--version"], quick, cancel).map_err(|_| {
            Error::Failed(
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
    let wanted = [("port", port.to_string()), ("idle-timeout-minutes", idle_minutes.to_string())];
    let changes: Vec<&(&str, String)> = wanted.iter().filter(|(k, v)| value(k).as_deref() != Some(v.as_str())).collect();
    report.configured_before = changes.is_empty();
    if !changes.is_empty() {
        step(SetupStep::Configure);
        for (key, value) in changes {
            cli.run(FOUNDRY, &["config", "set", key, value, "--force", "-o", "json"], quick, cancel)?;
        }
    }

    // Listing the cache starts the service; it is stopped again unless it ran.
    let was_running = running(cli, cancel);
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
    report.cached_before = cached(cli, model, cancel)?;
    if report.cached_before {
        return Ok(());
    }
    if let Some(free) = free_bytes().filter(|&f| f < MODEL_SPACE) {
        return Err(Error::Failed(tr!(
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

    /// Answers like Foundry 0.14 does for starting and loading; records the calls.
    struct Server {
        calls: Mutex<Vec<String>>,
        loaded: Mutex<bool>,
        cached: bool,
        start_port: u16,
    }

    impl Server {
        fn new(loaded: bool, start_port: u16) -> Self {
            Server { calls: Mutex::default(), loaded: Mutex::new(loaded), cached: true, start_port }
        }
    }

    impl Cli for Server {
        fn run(&self, _: &str, args: &[&str], _: Duration, _: &dyn Fn() -> bool) -> Result<String, Error> {
            self.calls.lock().unwrap().push(args.join(" "));
            let loaded = *self.loaded.lock().unwrap();
            const PHI: &str = r#"{"models":[{"alias":"phi-4-mini","id":"Phi-4-mini-instruct-generic-gpu:5","device":"Gpu"}]}"#;
            Ok(match args {
                ["--version"] => "0.14.0".into(),
                ["server", "start", ..] => {
                    format!(r#"{{"running":true,"webUrls":["http://127.0.0.1:{0}"],"port":{0}}}"#, self.start_port)
                }
                ["model", "list", ..] if loaded => PHI.into(),
                ["cache", "list", ..] if self.cached => PHI.into(),
                ["model", "list", ..] | ["cache", "list", ..] => r#"{"models":[]}"#.into(),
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

    fn ensure_on(cli: &dyn Cli, port: u16, idle: u32, model: &str) -> (Result<String, Error>, Vec<String>) {
        let said = Mutex::new(Vec::new());
        let r = ensure(cli, port, idle, model, &|s| said.lock().unwrap().push(s.to_string()), &|| false);
        (r, said.into_inner().unwrap())
    }

    #[test]
    fn a_stopped_server_is_started_and_the_model_loaded() {
        let port = free_port();
        let cli = Server::new(false, port);
        let (id, said) = ensure_on(&cli, port, 3, "phi-4-mini");
        assert_eq!(id.unwrap(), "Phi-4-mini-instruct-generic-gpu:5");
        assert_eq!(
            *cli.calls.lock().unwrap(),
            [
                "--version".to_string(),
                format!("server start --port {port} --idle-timeout 3 -o json"),
                "model list --loaded -o json".into(),
                "cache list -o json".into(),
                "model load phi-4-mini -o json".into(),
                "model list --loaded -o json".into(),
            ]
        );
        assert_eq!(said, ["Foundry Local wird gestartet …", "Modell wird geladen …"]);
    }

    #[test]
    fn a_running_server_with_the_model_costs_one_question() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let cli = Server::new(true, port);
        let (id, said) = ensure_on(&cli, port, 10, "Phi-4-mini-instruct-generic-gpu:5");
        assert_eq!(id.unwrap(), "Phi-4-mini-instruct-generic-gpu:5");
        assert_eq!(*cli.calls.lock().unwrap(), ["model list --loaded -o json"]);
        assert!(said.is_empty());
    }

    #[test]
    fn what_is_missing_is_named_and_nothing_is_downloaded() {
        let port = free_port();
        let mut cli = Server::new(false, port);
        cli.cached = false;
        let (r, _) = ensure_on(&cli, port, 10, "phi-4-mini");
        assert!(matches!(&r, Err(Error::Missing(t)) if t.contains("phi-4-mini") && t.contains("Modelle")), "{r:?}");
        assert!(!cli.calls.lock().unwrap().iter().any(|c| c.starts_with("model load") || c.contains("download")));

        let (r, _) = ensure_on(&Machine::default(), free_port(), 10, "phi-4-mini");
        assert!(matches!(&r, Err(Error::Missing(t)) if t.contains("Foundry Local ist nicht installiert")), "{r:?}");
    }

    #[test]
    fn a_server_on_another_port_is_reported() {
        let port = free_port();
        let cli = Server::new(true, 62799);
        let (r, _) = ensure_on(&cli, port, 10, "phi-4-mini");
        assert!(r.unwrap_err().to_string().contains("62799"));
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
            let fail = || Err(Error::Failed(missing(program)));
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
                ["cache", "remove", ..] => {
                    *self.cached.lock().unwrap() = false;
                    String::new()
                }
                _ => String::new(),
            })
        }
    }

    fn run_setup(m: &Machine, free: Option<u64>) -> (Result<SetupReport, Error>, Vec<SetupStep>) {
        let steps = Mutex::new(Vec::new());
        let r = setup(m, 5273, 10, "phi-4-mini", &|| free, &|s| steps.lock().unwrap().push(s), &|| false);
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

    #[test]
    fn models_are_found_by_alias_or_id() {
        let list = r#"{"models":[{"alias":"phi-4-mini","id":"Phi-4-mini-instruct-generic-gpu:5","device":"Gpu"}]}"#;
        assert_eq!(find_model(list, "Phi-4-Mini").as_deref(), Some("Phi-4-mini-instruct-generic-gpu:5"));
        assert_eq!(find_model(list, "phi-4-mini-instruct-generic-gpu:5").as_deref(), Some("Phi-4-mini-instruct-generic-gpu:5"));
        assert_eq!(find_model(list, "phi-4"), None);
        assert_eq!(find_model("not json", "phi-4-mini"), None);
        assert_eq!(find_model(r#"{"models":[]}"#, "phi-4-mini"), None);
    }

    #[test]
    fn installed_and_cached_ask_the_cli() {
        let m = Machine::default();
        assert!(!installed(&m, &|| false));
        assert!(cached(&m, "phi-4-mini", &|| false).is_err(), "no Foundry, no cache list");
        let m = Machine {
            installed: Mutex::new(true),
            cached: Mutex::new(true),
            ..Machine::default()
        };
        assert!(installed(&m, &|| false));
        assert_eq!(cached(&m, "phi-4-mini", &|| false), Ok(true));
        assert_eq!(cached(&m, "qwen2.5-0.5b", &|| false), Ok(false));
    }

    #[test]
    fn checking_and_removing_leave_no_service_running() {
        let m = Machine {
            installed: Mutex::new(true),
            cached: Mutex::new(true),
            ..Machine::default()
        };
        assert_eq!(check(&m, "phi-4-mini", &|| false), Ok(true));
        assert_eq!(remove(&m, "phi-4-mini", &|| false), Ok(()));
        assert_eq!(check(&m, "phi-4-mini", &|| false), Ok(false));
        assert_eq!(
            *m.calls.lock().unwrap(),
            [
                "foundry server status -o json",
                "foundry cache list -o json",
                "foundry server stop",
                "foundry server status -o json",
                "foundry cache remove phi-4-mini --force",
                "foundry server stop",
                "foundry server status -o json",
                "foundry cache list -o json",
                "foundry server stop",
            ]
        );
        // A service that ran before keeps running.
        let m = Machine {
            installed: Mutex::new(true),
            cached: Mutex::new(true),
            running: true,
            ..Machine::default()
        };
        assert_eq!(remove(&m, "phi-4-mini", &|| false), Ok(()));
        assert!(!m.calls.lock().unwrap().iter().any(|c| c.contains("stop")));
        // Without Foundry there is nothing to remove, and the reason names where it comes from.
        let e = remove(&Machine::default(), "phi-4-mini", &|| false).unwrap_err().to_string();
        assert!(e.contains(emberwick_core::app::RUNTIME_DISPLAY_NAME), "{e}");
    }

    #[test]
    fn the_idle_time_becomes_whole_minutes_and_never_zero() {
        assert_eq!(idle_minutes(600), 10);
        assert_eq!(idle_minutes(61), 2, "rounded up, never sooner than asked");
        assert_eq!(idle_minutes(0), 1, "0 would keep Foundry running for good");
        assert_eq!(idle_minutes(30), 1);
        assert_eq!(idle_minutes(u32::MAX), 24 * 60);
    }

    #[test]
    fn only_loopback_addresses_count_as_this_computer() {
        assert_eq!(loopback_port("http://127.0.0.1:5273/v1"), Some(5273));
        assert_eq!(loopback_port("http://localhost:5273"), Some(5273));
        assert_eq!(loopback_port("https://127.0.0.1:5273/v1"), None);
        assert_eq!(loopback_port("http://192.168.0.5:5273/v1"), None);
        assert_eq!(loopback_port("http://127.0.0.1/v1"), None);
    }

    #[test]
    fn a_listening_port_is_seen_without_a_command() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        assert!(listening(port));
        drop(l);
        assert!(!listening(port));
    }

    #[test]
    fn loaded_asks_the_running_server_and_stop_ends_it() {
        struct Server(Mutex<Vec<String>>);
        impl Cli for Server {
            fn run(&self, program: &str, args: &[&str], _: Duration, _: &dyn Fn() -> bool) -> Result<String, Error> {
                self.0.lock().unwrap().push(format!("{program} {}", args.join(" ")));
                Ok(match args {
                    ["model", "list", "--loaded", ..] => {
                        r#"{"models":[{"alias":"phi-4-mini","id":"Phi-4-mini-instruct-generic-gpu:5"}]}"#.into()
                    }
                    _ => String::new(),
                })
            }
        }
        let s = Server(Mutex::default());
        assert_eq!(loaded(&s, "phi-4-mini", &|| false), Ok(true));
        assert_eq!(loaded(&s, "qwen2.5-0.5b", &|| false), Ok(false));
        assert_eq!(stop(&s), Ok(()));
        assert_eq!(
            *s.0.lock().unwrap(),
            [
                "foundry model list --loaded -o json",
                "foundry model list --loaded -o json",
                "foundry server stop",
            ]
        );
        let e = stop(&Machine::default()).unwrap_err().to_string();
        assert!(e.contains(emberwick_core::app::RUNTIME_DISPLAY_NAME), "without Foundry: {e}");
    }

    #[test]
    fn foundry_and_its_cache_give_one_state() {
        assert_eq!(local(false, false), Local::NotInstalled);
        assert_eq!(local(true, false), Local::FoundryOnly);
        assert_eq!(local(true, true), Local::Installed);
        assert_eq!(local(false, true), Local::FoundryMissing);
    }

    #[test]
    fn the_cache_folder_tells_without_foundry() {
        let dir = emberwick_core::files::TestDir::new("foundry-cache");
        assert!(!cached_on_disk(dir.path()));
        emberwick_core::files::create_dirs(dir.join("Microsoft").join("qwen2.5-0.5b-instruct-generic-cpu-4")).unwrap();
        assert!(!cached_on_disk(dir.path()));
        emberwick_core::files::create_dirs(dir.join("Microsoft").join("Phi-4-mini-instruct-generic-gpu-5").join("v5")).unwrap();
        assert!(cached_on_disk(dir.path()));
        assert!(!cached_on_disk(&dir.join("missing")));
        assert!(cache_dir().is_some_and(|d| d.ends_with(r".foundry\cache\models")));
    }

    #[test]
    fn a_cancelled_step_ends_the_setup_and_stops_the_service() {
        /// Cancels as soon as the download starts, like the real command would.
        struct Cancelling(Machine);
        impl Cli for Cancelling {
            fn run(&self, program: &str, args: &[&str], t: Duration, c: &dyn Fn() -> bool) -> Result<String, Error> {
                if args.first() == Some(&"model") {
                    self.0.calls.lock().unwrap().push(format!("{program} {}", args.join(" ")));
                    return Err(Error::Cancelled);
                }
                self.0.run(program, args, t, c)
            }
        }
        let m = Cancelling(Machine {
            installed: Mutex::new(true),
            config: Mutex::new(("5273".into(), "10".into())),
            ..Machine::default()
        });
        let r = setup(&m, 5273, 10, "phi-4-mini", &|| None, &|_| {}, &|| false);
        assert_eq!(r, Err(Error::Cancelled));
        let calls = m.0.calls.lock().unwrap();
        assert_eq!(calls.last().map(String::as_str), Some("foundry server stop"));
        assert_eq!(Error::Cancelled.to_string(), tr!("Abgebrochen.", "Cancelled."));
    }
}
