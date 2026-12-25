//! The wake word from the assistant's side. A pill opened by the wake word fetches
//! what was said after the phrase from the runtime (`wakeword.take_audio`, which needs
//! the user's consent to the audio), so the start of the sentence spoken right after it
//! is not lost. The runtime hands out the audio from where the phrase ended; should a
//! bit of the phrase still reach the transcript, it is stripped there. Every pill pauses
//! the wake word while it is open (the connection holds the pause; closing it resumes
//! listening), and a wake pill that closes without any input reports a probable false
//! trigger for the statistics.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde_json::json;

use emberwick_core::config::Config;
use emberwick_core::{info, warn};
use emberwick_runtime_client::protocol::{base64, method};
use emberwick_runtime_client::{Client, wakeword as phrase};
use emberwick_speech::{Prefix, PrefixLink};

struct Link {
    client: Option<Client>,
    detection: Option<String>,
    /// The phrase that was said (from the runtime), else the one in the settings.
    phrase: String,
    via_wake: bool,
    /// The first transcript still starts with the phrase.
    strip_pending: bool,
    /// After a transcript with only the phrase, listen once more.
    retried: bool,
}

static LINK: Mutex<Option<Link>> = Mutex::new(None);
static PREFIX: Mutex<Option<PrefixLink>> = Mutex::new(None);

/// The microphone may take a moment to open; without it the prefix is taken anyway.
const MIC_WAIT: Duration = Duration::from_millis(1500);

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Connects to the runtime if it runs (it does while the wake word listens; never
/// starts it), takes the audio of a wake pill and pauses the wake word.
pub fn start(config: &Config, via: &str) {
    let via_wake = via == "wake";
    if !config.wakeword.enabled && !via_wake {
        return;
    }
    // With speech recognition off there is no dictation (B9): the audio after the phrase
    // stays in the runtime, and a pill closed without a question was no false trigger.
    let dictates = emberwick_models::modules::off_hint(config, "stt").is_none();
    let link: Option<(Sender<Prefix>, Receiver<()>)> = (via_wake && dictates).then(|| {
        let (tx, rx) = channel();
        let (ready_tx, ready_rx) = channel();
        *lock(&PREFIX) = Some(PrefixLink {
            mic_ready: ready_tx,
            prefix: rx,
        });
        (tx, ready_rx)
    });
    *lock(&LINK) = Some(Link {
        client: None,
        detection: None,
        phrase: config.wakeword.phrase.clone(),
        via_wake,
        strip_pending: via_wake,
        retried: false,
    });
    let spawned = std::thread::Builder::new()
        .name("wakeword-link".into())
        .spawn(move || {
            let pipe = emberwick_core::paths::runtime_pipe();
            let mut client = match Client::connect_to(&pipe, Duration::from_millis(1500)) {
                Ok(c) => c,
                Err(e) => {
                    info!("Weckwort: Laufzeit nicht erreichbar ({e}); Diktat ohne Vorlauf");
                    return;
                }
            };
            let _ = client.hello(emberwick_core::app::RUNTIME_CLIENT_NAME);
            let mut detection = None;
            if let Some((tx, mic_ready)) = link {
                // Taken once the microphone runs, so the two overlap.
                let _ = mic_ready.recv_timeout(MIC_WAIT);
                match client.call(method::WAKEWORD_TAKE_AUDIO, json!({})) {
                    Ok(r) => {
                        let pcm: Vec<f32> =
                            base64::decode(r["pcm16_base64"].as_str().unwrap_or_default())
                                .unwrap_or_default()
                                .as_chunks::<2>()
                                .0
                                .iter()
                                .map(|b| i16::from_le_bytes(*b) as f32 / 32_768.0)
                                .collect();
                        let end =
                            UNIX_EPOCH + Duration::from_millis(r["end_ms"].as_u64().unwrap_or(0));
                        info!(
                            "Weckwort: {} ms nach der Phrase übernommen ({} ms alt)",
                            pcm.len() / 16,
                            SystemTime::now()
                                .duration_since(end)
                                .unwrap_or_default()
                                .as_millis()
                        );
                        detection = r["detection"].as_str().map(str::to_string);
                        // Before the audio goes to the dictation: its transcript is
                        // checked against the phrase that was actually said.
                        if let Some(said) = r["phrase"].as_str().filter(|p| !p.is_empty())
                            && let Some(l) = lock(&LINK).as_mut()
                        {
                            l.phrase = said.to_string();
                        }
                        let _ = tx.send(Prefix { pcm, end });
                    }
                    Err(e) => warn!("Weckwort: Vorlauf nicht verfügbar: {e}"),
                }
            }
            if let Err(e) = client.call(method::WAKEWORD_PAUSE, json!({})) {
                info!("Weckwort: Pause nicht gesetzt: {e}");
            }
            let mut link = lock(&LINK);
            match link.as_mut() {
                Some(l) => {
                    l.client = Some(client);
                    l.detection = detection;
                }
                // The pill already closed: dropping the client resumes listening.
                None => drop(client),
            }
        });
    if let Err(e) = spawned {
        warn!("Weckwort-Verbindung startet nicht: {e}");
    }
}

/// The audio before the microphone opened, for the first dictation of a wake pill.
pub fn take_prefix() -> Option<PrefixLink> {
    lock(&PREFIX).take()
}

pub fn via_wake() -> bool {
    lock(&LINK).as_ref().is_some_and(|l| l.via_wake)
}

/// `text` without the wake phrase at its start, for the first dictation of a wake
/// pill; `last` once the transcript is final.
pub fn strip(text: &str, last: bool) -> String {
    let mut link = lock(&LINK);
    let Some(l) = link.as_mut().filter(|l| l.strip_pending) else {
        return text.to_string();
    };
    let out = phrase::strip_phrase(text, &l.phrase);
    if last {
        l.strip_pending = false;
    }
    out
}

/// After a transcript that was only the phrase: whether to listen once more.
pub fn listen_again() -> bool {
    let mut link = lock(&LINK);
    match link.as_mut() {
        Some(l) if l.via_wake && !l.retried => {
            l.retried = true;
            true
        }
        _ => false,
    }
}

/// The pill closes. `no_input`: nothing was asked or typed.
pub fn finish(no_input: bool) {
    let link = lock(&LINK).take();
    let Some(mut l) = link else {
        return;
    };
    if l.via_wake
        && no_input
        && let (Some(c), Some(d)) = (l.client.as_mut(), l.detection.as_ref())
    {
        match c.call(
            method::WAKEWORD_FEEDBACK,
            json!({ "detection": d, "false_trigger": true }),
        ) {
            Ok(_) => info!("Weckwort: Pille ohne Eingabe geschlossen, als Fehlauslösung gemeldet"),
            Err(e) => warn!("Weckwort: Rückmeldung fehlgeschlagen: {e}"),
        }
    }
    // Dropping the client ends the pause.
}
