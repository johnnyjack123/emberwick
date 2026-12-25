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
//! Installing Foundry and downloading the model is `emberwick_models::foundry`.

use std::net::{SocketAddr, TcpStream};
use std::time::{Duration, Instant};

use emberwick_core::tr;
use emberwick_models::foundry::{Cli, FOUNDRY, FoundryCli, IDLE_MINUTES, find_model};
use serde::Deserialize;

use crate::error::Error;
use crate::session::{Prepare, Prepared, Progress};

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
    if let Some(id) = find_model(&list()?, model) {
        return Ok(id);
    }
    progress.status(tr!("Modell wird geladen …", "Loading the model …"));
    let started = Instant::now();
    cli.run(FOUNDRY, &["model", "load", model, "-o", "json"], Duration::from_secs(300), &cancel)?;
    emberwick_core::info!("Foundry-Modell {model} geladen in {} ms", started.elapsed().as_millis());
    find_model(&list()?, model).ok_or_else(|| {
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

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_models::foundry;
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
        fn run(&self, _: &str, args: &[&str], _: Duration, _: &dyn Fn() -> bool) -> Result<String, foundry::Error> {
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
    fn a_missing_foundry_reaches_the_assistant_as_a_local_server_error() {
        struct Missing;
        impl Cli for Missing {
            fn run(&self, _: &str, _: &[&str], _: Duration, _: &dyn Fn() -> bool) -> Result<String, foundry::Error> {
                Err(foundry::Error::Failed("fehlt".into()))
            }
        }
        let port = free_port();
        let e = crate::session::test_progress(|p| ensure(&Missing, port, "phi-4-mini", p)).unwrap_err();
        assert!(matches!(&e, Error::LocalServer(t) if t == "fehlt"), "{e:?}");
        assert!(matches!(Error::from(foundry::Error::Cancelled), Error::Cancelled));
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
}
