//! Reading answers aloud (`assistant.read_aloud`), in the pill and in the history's
//! reply field. Reading starts with the first finished sentence while the answer still
//! streams. Nothing is loaded until something is read; dropping the [`ReadAloud`] (the
//! pill closes) stops reading.
//!
//! The local voices (Pocket TTS) run only in the runtime, whose speech output module
//! unloads them after a while: with them installed and the module on, the runtime reads
//! (`tts.speak`, `tts.append`). Otherwise, or if the runtime fails, Windows' voices read
//! in the caller's process. A worker thread does either, so connecting or starting the
//! runtime never holds the UI.

use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::json;

use emberwick_core::config::Config;
use emberwick_core::i18n::{self, Lang};
use emberwick_core::{info, warn};
use emberwick_runtime_client::Client;
use emberwick_runtime_client::protocol::method;
use emberwick_tts::{Event, Prosody, Reason, Request, Speaker};

/// Wakes the UI thread to [`poll`](ReadAloud::poll).
pub type Notify = Arc<dyn Fn() + Send + Sync>;

pub struct ReadAloud {
    /// Plays into nothing (`--tts-silent`, measurements, development runs).
    silent: bool,
    /// Never asks the runtime (development runs leave the user's runtime alone).
    no_runtime: bool,
    notify: Notify,
    worker: Option<Sender<Cmd>>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    current: Option<Utterance>,
    next_id: u64,
}

struct Utterance {
    id: u64,
    /// The answer still streams: more text follows with [`ReadAloud::append`].
    open: bool,
    since: Instant,
}

/// How reading ended, from [`ReadAloud::poll`].
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    Done,
    /// Shown to the user, e.g. no voice for the language.
    Failed(String),
}

enum Cmd {
    Start {
        id: u64,
        text: String,
        open: bool,
        req: Box<Request>,
        via_runtime: bool,
    },
    Append(u64, String),
    Finish(u64),
    Stop(u64, Reason),
}

impl ReadAloud {
    pub fn new(silent: bool, notify: Notify) -> Self {
        let (tx, rx) = channel();
        ReadAloud {
            silent,
            no_runtime: false,
            notify,
            worker: None,
            tx,
            rx,
            current: None,
            next_id: 1,
        }
    }

    /// Reads with Windows' voices only, never through the runtime.
    pub fn without_runtime(mut self) -> Self {
        self.no_runtime = true;
        self
    }

    pub fn is_reading(&self) -> bool {
        self.current.is_some()
    }

    fn send(&mut self, cmd: Cmd) -> Result<(), String> {
        if self.worker.is_none() {
            let (cmd_tx, cmd_rx) = channel();
            let events = self.tx.clone();
            let notify = self.notify.clone();
            let (silent, no_runtime) = (self.silent, self.no_runtime);
            std::thread::Builder::new()
                .name("read-aloud".into())
                .spawn(move || worker(&cmd_rx, &events, &notify, silent, no_runtime))
                .map_err(|e| e.to_string())?;
            self.worker = Some(cmd_tx);
        }
        if let Some(w) = &self.worker {
            let _ = w.send(cmd);
        }
        Ok(())
    }

    /// Reads `text`, replacing what was being read. `open`: the answer still
    /// streams and [`append`](Self::append) and [`finish`](Self::finish) follow.
    /// `via_runtime`: the local voices are there ([`via_runtime`]).
    pub fn start(
        &mut self,
        text: &str,
        open: bool,
        req: Request,
        via_runtime: bool,
    ) -> Result<(), String> {
        if let Some(u) = self.current.take() {
            self.send(Cmd::Stop(u.id, Reason::Replaced))?;
        }
        // Silent readings never go to the runtime either: it would be heard.
        let via_runtime = via_runtime && !self.no_runtime && !self.silent;
        let id = self.next_id;
        self.next_id += 1;
        self.send(Cmd::Start {
            id,
            text: text.to_string(),
            open,
            req: Box::new(req),
            via_runtime,
        })?;
        info!(
            "Vorlesen startet ({} Zeichen{}{})",
            text.chars().count(),
            if open { ", Antwort läuft noch" } else { "" },
            if via_runtime { ", über die Laufzeit" } else { "" }
        );
        self.current = Some(Utterance {
            id,
            open,
            since: Instant::now(),
        });
        Ok(())
    }

    /// More of the streaming answer.
    pub fn append(&mut self, chunk: &str) {
        if let Some(u) = &self.current
            && u.open
        {
            let id = u.id;
            let _ = self.send(Cmd::Append(id, chunk.to_string()));
        }
    }

    /// The answer is complete: read the rest.
    pub fn finish(&mut self) {
        if let Some(u) = self.current.as_mut()
            && u.open
        {
            u.open = false;
            let id = u.id;
            let _ = self.send(Cmd::Finish(id));
        }
    }

    pub fn stop(&mut self, why: &str) {
        if let Some(u) = self.current.take() {
            info!(
                "Vorlesen beendet ({why}) nach {} ms",
                u.since.elapsed().as_millis()
            );
            let _ = self.send(Cmd::Stop(u.id, Reason::Stopped));
        }
    }

    /// Takes the speaker's news; `Some` once the current reading ended by itself.
    pub fn poll(&mut self) -> Option<Ended> {
        let mut ended = None;
        while let Ok(e) = self.rx.try_recv() {
            let Event::Done { utterance, reason } = e else {
                continue;
            };
            let Some(u) = self.current.as_ref().filter(|u| u.id == utterance) else {
                continue;
            };
            info!(
                "Vorlesen fertig ({}) nach {} ms",
                reason.as_str(),
                u.since.elapsed().as_millis()
            );
            self.current = None;
            ended = Some(match reason {
                Reason::Error(e) => {
                    warn!("Vorlesen fehlgeschlagen: {e}");
                    Ended::Failed(e)
                }
                _ => Ended::Done,
            });
        }
        ended
    }
}

/// Where an utterance is being read.
enum Target {
    /// The runtime's utterance (`u17`).
    Runtime(String),
    /// The local speaker's utterance.
    Local(u64),
}

struct Worker<'a> {
    events: &'a Sender<Event>,
    notify: &'a Notify,
    silent: bool,
    client: Option<Client>,
    /// Gave up on the runtime (it is not running and does not start, or its speech
    /// output is off), or must not ask it.
    no_runtime: bool,
    local: Option<Speaker>,
    /// The local speaker's news, with its own utterance ids.
    local_tx: Sender<Event>,
    local_rx: Receiver<Event>,
    /// The caller's utterance ids and where they are read.
    live: Vec<(u64, Target)>,
}

/// How often the worker looks for `tts.done` from the runtime.
const POLL: Duration = Duration::from_millis(100);

fn worker(cmds: &Receiver<Cmd>, events: &Sender<Event>, notify: &Notify, silent: bool, no_runtime: bool) {
    let (local_tx, local_rx) = channel();
    let mut w = Worker {
        events,
        notify,
        silent,
        client: None,
        no_runtime,
        local: None,
        local_tx,
        local_rx,
        live: Vec::new(),
    };
    loop {
        match cmds.recv_timeout(POLL) {
            Ok(cmd) => w.handle(cmd),
            Err(RecvTimeoutError::Timeout) => {}
            // The owner went away: the speaker and the connection end with the worker,
            // which stops what they read.
            Err(RecvTimeoutError::Disconnected) => return,
        }
        w.poll_runtime();
        w.poll_local();
    }
}

impl Worker<'_> {
    fn report(&self, id: u64, reason: Reason) {
        let _ = self.events.send(Event::Done {
            utterance: id,
            reason,
        });
        (self.notify)();
    }

    fn handle(&mut self, cmd: Cmd) {
        match cmd {
            Cmd::Start {
                id,
                text,
                open,
                req,
                via_runtime,
            } => {
                if via_runtime
                    && !self.silent
                    && !self.no_runtime
                    && let Some(name) = self.speak_runtime(&text, open, &req)
                {
                    self.live.push((id, Target::Runtime(name)));
                    return;
                }
                match self.speak_local(&text, open, *req) {
                    Ok(local) => self.live.push((id, Target::Local(local))),
                    Err(e) => self.report(id, Reason::Error(e)),
                }
            }
            Cmd::Append(id, text) => self.append(id, &text, false),
            Cmd::Finish(id) => self.append(id, "", true),
            Cmd::Stop(id, reason) => {
                let Some(k) = self.live.iter().position(|(i, _)| *i == id) else {
                    return;
                };
                let (_, target) = self.live.remove(k);
                match target {
                    Target::Runtime(name) => {
                        if let Some(c) = self.client.as_mut() {
                            let _ = c.call(method::TTS_STOP, json!({ "utterance": name }));
                        }
                    }
                    Target::Local(local) => {
                        if let Some(s) = &self.local {
                            s.stop(local, reason);
                        }
                    }
                }
            }
        }
    }

    /// Starts reading in the runtime; `None` to read locally instead.
    fn speak_runtime(&mut self, text: &str, open: bool, req: &Request) -> Option<String> {
        if self.client.is_none() {
            let t = Instant::now();
            // Starts the runtime if needed; its speech output loads while the answer
            // is still on its way.
            match Client::connect() {
                Ok(mut c) => {
                    let _ = c.hello(emberwick_core::app::RUNTIME_CLIENT_NAME);
                    info!(
                        "Vorlesen: mit der Laufzeit verbunden in {} ms",
                        t.elapsed().as_millis()
                    );
                    self.client = Some(c);
                }
                Err(e) => {
                    warn!("Vorlesen: Laufzeit nicht erreichbar ({e}), lese mit Windows-Stimmen");
                    self.no_runtime = true;
                    return None;
                }
            }
        }
        let client = self.client.as_mut()?;
        match client.call(method::TTS_SPEAK, speak_params(text, open, req)) {
            Ok(r) => r["utterance"].as_str().map(str::to_string),
            Err(e) => {
                warn!("Vorlesen: Laufzeit liest nicht ({e}), lese mit Windows-Stimmen");
                self.no_runtime = true;
                self.client = None;
                None
            }
        }
    }

    fn speak_local(&mut self, text: &str, open: bool, req: Request) -> Result<u64, String> {
        if self.local.is_none() {
            let events = self.local_tx.clone();
            let forward = move |e: Event| {
                let _ = events.send(e);
            };
            let made = if self.silent {
                emberwick_tts::silent_speaker(forward)
            } else {
                emberwick_tts::speaker(forward)
            };
            let speaker = made.map_err(|e| e.to_string())?;
            speaker.warm_up();
            self.local = Some(speaker);
        }
        let speaker = self.local.as_ref().ok_or("Sprachausgabe fehlt")?;
        Ok(speaker.speak(text, !open, req))
    }

    fn append(&mut self, id: u64, text: &str, last: bool) {
        let Some((_, target)) = self.live.iter().find(|(i, _)| *i == id) else {
            return;
        };
        match target {
            Target::Runtime(name) => {
                let params = json!({ "utterance": name, "text": text, "final": last });
                if let Some(c) = self.client.as_mut()
                    && let Err(e) = c.call(method::TTS_APPEND, params)
                {
                    info!("Vorlesen: tts.append abgelehnt ({e})");
                }
            }
            Target::Local(local) => {
                if let Some(s) = &self.local {
                    s.append(*local, text, last);
                }
            }
        }
    }

    /// Hands the local speaker's ends to the caller, under the caller's ids.
    fn poll_local(&mut self) {
        while let Ok(e) = self.local_rx.try_recv() {
            let Event::Done { utterance, reason } = e else {
                continue;
            };
            let found = self
                .live
                .iter()
                .position(|(_, t)| matches!(t, Target::Local(l) if *l == utterance));
            if let Some(k) = found {
                let (id, _) = self.live.remove(k);
                self.report(id, reason);
            }
        }
    }

    /// Hands the runtime's `tts.done` to the caller.
    fn poll_runtime(&mut self) {
        let Some(client) = self.client.as_mut() else {
            return;
        };
        let notes = match client.poll_notifications() {
            Ok(n) => n,
            Err(e) => {
                warn!("Vorlesen: Verbindung zur Laufzeit verloren ({e})");
                self.client = None;
                let gone: Vec<u64> = self
                    .live
                    .iter()
                    .filter(|(_, t)| matches!(t, Target::Runtime(_)))
                    .map(|(i, _)| *i)
                    .collect();
                self.live.retain(|(_, t)| !matches!(t, Target::Runtime(_)));
                for id in gone {
                    self.report(id, Reason::Error(e.to_string()));
                }
                return;
            }
        };
        for n in notes.into_iter().filter(|n| n.method == method::TTS_DONE) {
            let name = n.params["utterance"].as_str().unwrap_or_default();
            let Some(k) = self
                .live
                .iter()
                .position(|(_, t)| matches!(t, Target::Runtime(u) if u == name))
            else {
                continue;
            };
            let (id, _) = self.live.remove(k);
            let reason = match n.params["reason"].as_str() {
                Some("error") => Reason::Error(
                    n.params["error"]
                        .as_str()
                        .unwrap_or_default()
                        .to_string(),
                ),
                Some("replaced") => Reason::Replaced,
                Some("stopped") => Reason::Stopped,
                _ => Reason::End,
            };
            self.report(id, reason);
        }
    }
}

/// Whether to read through the runtime: only its local voices need it, and only if its
/// speech output is on.
pub fn via_runtime(config: &Config) -> bool {
    config.runtime.tts.enabled
        && !emberwick_tts::pocket::voices(&emberwick_core::paths::models_dir()).is_empty()
}

/// How to read an answer to `question`: its language is detected from the
/// answer, sentence by sentence; the question's (or else the interface's) language is
/// the fallback. Voices and rate are the assistant's own; the runtime has none.
pub fn request(config: &Config, question: &str) -> Request {
    let a = &config.assistant;
    Request {
        lang: None,
        fallback: Some(emberwick_tts::lang::detect(question).unwrap_or_else(i18n::lang)),
        voice_de: a.voice(Lang::De).map(str::to_string),
        voice_en: a.voice(Lang::En).map(str::to_string),
        prosody: Prosody {
            rate: a.speech_rate_factor(),
            volume: 1.0,
        },
        plain: false,
    }
}

/// `tts.speak` with the voices and rate of `req`, the same ones the Windows voices in the
/// caller's process read with. A voice left automatic goes as `null`, so the runtime
/// chooses.
fn speak_params(text: &str, open: bool, req: &Request) -> serde_json::Value {
    json!({
        "text": text,
        "final": !open,
        "queue": false,
        "voices": { "de": req.voice_de, "en": req.voice_en },
        "rate": req.prosody.rate,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_follow_the_settings() {
        let mut config = Config::default();
        config.assistant.voice_en = "onecore:en-GB:Hazel".into();
        config.assistant.speech_rate = 150;
        let r = request(&config, "What is the weather like in Munich tomorrow?");
        assert_eq!(r.fallback, Some(Lang::En));
        assert_eq!(r.voice_de, None);
        assert_eq!(r.voice_en.as_deref(), Some("onecore:en-GB:Hazel"));
        assert_eq!(r.prosody.rate, 1.5);
        assert_eq!(r.lang, None);
        // The runtime gets the same voices and rate.
        let p = speak_params("Hello.", true, &r);
        assert_eq!(p["voices"], json!({ "de": null, "en": "onecore:en-GB:Hazel" }));
        assert_eq!((p["rate"].as_f64(), p["final"].as_bool()), (Some(1.5), Some(false)));
        let r = request(&config, "Wie wird das Wetter morgen in München?");
        assert_eq!(r.fallback, Some(Lang::De));
        config.runtime.tts.enabled = false;
        assert!(!via_runtime(&config));
    }

    #[test]
    fn nothing_is_loaded_until_something_is_read() {
        let mut r = ReadAloud::new(true, Arc::new(|| {}));
        r.append("Hallo.");
        r.finish();
        r.stop("Test");
        assert!(r.worker.is_none());
        assert!(!r.is_reading());
        assert_eq!(r.poll(), None);
    }

    #[test]
    fn a_silent_reading_ends_with_done() {
        let mut r = ReadAloud::new(true, Arc::new(|| {}));
        // Silent readings never go to the runtime (it would be heard).
        r.start("Kurz.", false, request(&Config::default(), ""), true)
            .unwrap();
        let t = Instant::now();
        let ended = loop {
            if let Some(e) = r.poll() {
                break e;
            }
            assert!(t.elapsed() < Duration::from_secs(20), "no end");
            std::thread::sleep(Duration::from_millis(20));
        };
        // Without any Windows voice the end is an error; either way it ends.
        assert!(matches!(ended, Ended::Done | Ended::Failed(_)), "{ended:?}");
        assert!(!r.is_reading());
    }
}
