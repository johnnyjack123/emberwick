//! Speaking into the history's reply field and hearing the answer (ui-plan 14.5). The
//! microphone button dictates as in the pill, with the same recognition and settings
//! ([`emberwick_assist::voice`], `speech.*`); a dictated question is sent once the pause
//! after it ends, and the answer is read aloud as there ([`emberwick_assist::read_aloud`],
//! `assistant.read_aloud`). While the field listens or reads, the wake word pauses, as it
//! does while the pill is open.
//!
//! Development runs read into nothing and never ask the user's runtime.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::time::Duration;

use emberwick_assist::read_aloud::{self, Ended, ReadAloud};
use emberwick_assist::voice::{self, Source, Voice, VoiceEvent};
use emberwick_core::config::{Config, ReadAloud as ReadMode};
use emberwick_core::files::UserFile;
use emberwick_core::{app, info, paths, tr, warn};
use emberwick_models::modules::{self, OffHint};
use emberwick_runtime_client::Client;
use emberwick_runtime_client::protocol::method;
use emberwick_speech::{Mode, SpeechError};
use serde_json::json;
use slint::{ComponentHandle, SharedString, Timer, TimerMode};

use crate::{AppWindow, HistoryState};

/// How long a look at the runtime may wait while all its pipe instances are busy.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);
/// How often the microphone button follows the input level.
const LEVEL_EVERY: Duration = Duration::from_millis(50);
/// The runtime module of speech recognition.
const STT: &str = "stt";

/// What the button of the notice above the field does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    None,
    /// The speech recognition models are missing: {Runtime} at its module, to install.
    Install,
    /// Speech recognition is turned off in {Runtime}: its page, where the switch is
    /// (B9, worded as in the other programs).
    Open,
    MicrophoneSettings,
}

struct Speech {
    voice: Option<Voice>,
    /// What the field held when the dictation started; the dictated words follow it.
    typed: String,
    read: ReadAloud,
    /// May pause the wake word in the user's runtime.
    use_runtime: bool,
    /// `wakeword.enabled` when the field last started listening or reading.
    wake_word: bool,
    pause: Option<WakePause>,
    /// Test audio instead of the microphone (`--dictate-wav`), with its read grant.
    wav: Option<(PathBuf, UserFile)>,
    level: Timer,
    act: Act,
}

thread_local! {
    static SPEECH: RefCell<Option<Speech>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Speech) -> R) -> Option<R> {
    SPEECH.with(|s| s.borrow_mut().as_mut().map(f))
}

/// `development`: snapshots and timed runs. `wav`: dictate this file instead of
/// listening to the microphone.
pub fn init(ui: &AppWindow, development: bool, wav: Option<PathBuf>) {
    let use_runtime = !development && crate::daemon::ours();
    let mut read = ReadAloud::new(development, notifier(ui));
    if !use_runtime {
        read = read.without_runtime();
    }
    let wav = wav.and_then(|p| match emberwick_core::files::grant_read(&p) {
        Ok(grant) => Some((p, grant)),
        Err(e) => {
            warn!("Testaudio {} nicht lesbar: {e}", p.display());
            None
        }
    });
    SPEECH.with(|s| {
        *s.borrow_mut() = Some(Speech {
            voice: None,
            typed: String::new(),
            read,
            use_runtime,
            wake_word: false,
            pause: None,
            wav,
            level: Timer::default(),
            act: Act::None,
        })
    });
    let state = ui.global::<HistoryState>();
    let w = ui.as_weak();
    state.on_dictate(move || dictate(&w.unwrap()));
    let w = ui.as_weak();
    state.on_stop_reading(move || stop_reading(&w.unwrap(), "vom Nutzer"));
    let w = ui.as_weak();
    state.on_reply_edited(move || {
        let ui = w.unwrap();
        take_over(&ui);
        // Typing means moving on, as in the pill.
        if with(|s| s.read.is_reading()).unwrap_or(false) {
            stop_reading(&ui, "Tippen");
        }
    });
    let w = ui.as_weak();
    state.on_voice_act(move || act(&w.unwrap()));
}

/// Wakes the UI thread for dictation and reading events; one wake-up at a time.
fn notifier(ui: &AppWindow) -> Arc<dyn Fn() + Send + Sync> {
    let pending = Arc::new(AtomicBool::new(false));
    let weak = ui.as_weak();
    Arc::new(move || {
        if pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = pending.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            pending.store(false, Ordering::Release);
            poll(&ui);
        });
    })
}

fn notice(ui: &AppWindow, text: &str, act: Act) {
    let state = ui.global::<HistoryState>();
    state.set_voice_notice(text.into());
    let label = match act {
        Act::None => "",
        Act::Install => tr!("Installieren ›", "Install ›"),
        Act::Open => OffHint::action(),
        Act::MicrophoneSettings => tr!("Windows-Einstellungen öffnen", "Open Windows settings"),
    };
    state.set_voice_action(label.into());
    with(|s| s.act = act);
}

fn clear_notice(ui: &AppWindow) {
    notice(ui, "", Act::None);
}

fn act(ui: &AppWindow) {
    let act = with(|s| std::mem::replace(&mut s.act, Act::None)).unwrap_or(Act::None);
    match act {
        Act::Install => crate::info::open_runtime_manager(ui, &format!("--install {STT}")),
        Act::Open => crate::info::open_runtime_manager(ui, &modules::manager_page(STT)),
        Act::MicrophoneSettings => {
            if !emberwick_ui::clipboard::open_microphone_settings() {
                warn!("Mikrofon-Einstellungen nicht geöffnet");
            }
        }
        Act::None => {}
    }
    clear_notice(ui);
}

/// The microphone button: starts listening, or ends it and sends what was heard.
fn dictate(ui: &AppWindow) {
    if with(|s| s.voice.as_mut().map(Voice::stop).is_some()).unwrap_or(false) {
        return;
    }
    let state = ui.global::<HistoryState>();
    if !state.get_reply_blocked().is_empty() || state.get_sending() {
        return;
    }
    clear_notice(ui);
    state.set_reply_error(SharedString::new());
    stop_reading(ui, "Diktat beginnt");
    let cfg = Config::load().config;
    // Turned off in the runtime means off for every program (B9), as in the pill.
    if let Some(hint) = modules::off_hint(&cfg, STT) {
        info!("Diktat im Verlauf: Spracherkennung ist ausgeschaltet");
        notice(ui, &hint.text, Act::Open);
        return;
    }
    let source = match with(|s| s.wav.as_ref().map(|(p, _)| p.clone())).flatten() {
        Some(path) => match Source::wav(&path, true) {
            Ok(source) => source,
            Err(e) => {
                notice(ui, &e, Act::None);
                return;
            }
        },
        None => Source::Microphone,
    };
    match Voice::start(&cfg.speech, Mode::Continuous, source, None, Some(notifier(ui))) {
        Ok(v) => {
            with(|s| {
                s.voice = Some(v);
                s.typed = state.get_reply_text().to_string();
                s.wake_word = cfg.wakeword.enabled;
                update_pause(s);
            });
            state.set_listening(true);
            follow_level(ui);
        }
        Err(e) => {
            let act = match e {
                SpeechError::ModelMissing(_) => Act::Install,
                _ => Act::None,
            };
            notice(ui, &voice::start_error_text(&e), act);
        }
    }
}

fn follow_level(ui: &AppWindow) {
    let weak = ui.as_weak();
    with(|s| {
        s.level.start(TimerMode::Repeated, LEVEL_EVERY, move || {
            let Some(ui) = weak.upgrade() else { return };
            let level = with(|s| s.voice.as_ref().map(Voice::level)).flatten();
            ui.global::<HistoryState>().set_mic_level(level.unwrap_or(0.0));
        })
    });
}

/// Listening ended; what was heard stays in the field.
fn end_listening(ui: &AppWindow) {
    with(|s| {
        s.voice = None;
        s.level.stop();
        update_pause(s);
    });
    let state = ui.global::<HistoryState>();
    state.set_listening(false);
    state.set_mic_level(0.0);
}

/// Typing, Enter or another conversation while dictating: keep what was heard as text
/// and stop listening.
pub fn take_over(ui: &AppWindow) {
    if with(|s| s.voice.is_some()).unwrap_or(false) {
        info!("Diktat im Verlauf durch Tippen beendet");
        end_listening(ui);
    }
}

fn poll(ui: &AppWindow) {
    let state = ui.global::<HistoryState>();
    let mut ready = None;
    let mut ended = false;
    let mut heard = None;
    let mut shown = None;
    let mut read_end = None;
    with(|s| {
        if let Some(v) = s.voice.as_mut() {
            let mut transcript = false;
            for ev in v.poll() {
                match ev {
                    VoiceEvent::Listening => info!("Diktat im Verlauf: Mikrofon offen"),
                    VoiceEvent::Transcript => transcript = true,
                    VoiceEvent::Ready(text) => ready = Some(voice::join_words(&s.typed, &text)),
                    VoiceEvent::NoSpeech => info!("Diktat im Verlauf: nichts gehört"),
                    VoiceEvent::Notice(t) => shown = Some((t, Act::None)),
                    VoiceEvent::MicUnavailable { text, denied } => {
                        let act = if denied { Act::MicrophoneSettings } else { Act::None };
                        shown = Some((text, act));
                    }
                    VoiceEvent::Failed(t) => shown = Some((t, Act::None)),
                    VoiceEvent::Ended => ended = true,
                }
            }
            if transcript && ready.is_none() {
                heard = Some(voice::join_words(&s.typed, &v.heard()));
            }
        }
        read_end = s.read.poll();
        if read_end.is_some() {
            update_pause(s);
        }
    });
    if let Some(text) = heard {
        state.set_reply_text(text.into());
    }
    if let Some((text, act)) = shown {
        notice(ui, &text, act);
    }
    if ended || ready.is_some() {
        // The recognition has released microphone and models by now.
        end_listening(ui);
    }
    if let Some(end) = read_end {
        state.set_reading(false);
        if let Ended::Failed(e) = end {
            notice(ui, &e, Act::None);
        }
    }
    if let Some(question) = ready {
        state.set_reply_text(question.as_str().into());
        if !question.trim().is_empty() {
            crate::reply::send_spoken(ui, question.trim());
        }
    }
}

/// An answer starts streaming: the previous one is no longer read, this one is if the
/// settings say so for this question.
pub fn answer_started(ui: &AppWindow, cfg: &Config, question: &str, by_voice: bool) {
    let read = match cfg.assistant.read_aloud {
        ReadMode::Off => false,
        ReadMode::Voice => by_voice,
        ReadMode::Always => true,
    };
    let started = with(|s| {
        s.read.stop("neue Frage");
        // Starts before the first token, so the voice is loaded by then.
        let r = read.then(|| {
            let req = read_aloud::request(cfg, question);
            s.read.start("", true, req, read_aloud::via_runtime(cfg))
        });
        s.wake_word = cfg.wakeword.enabled;
        update_pause(s);
        r
    })
    .flatten();
    ui.global::<HistoryState>().set_reading(matches!(started, Some(Ok(()))));
    if let Some(Err(e)) = started {
        notice(ui, &e, Act::None);
    }
}

/// More of the streaming answer.
pub fn answer_chunk(text: &str) {
    with(|s| s.read.append(text));
}

/// The answer ended: the rest is read if it is complete, else reading stops.
pub fn answer_ended(ui: &AppWindow, complete: bool) {
    if complete {
        with(|s| s.read.finish());
    } else {
        stop_reading(ui, "Antwort abgebrochen");
    }
}

fn stop_reading(ui: &AppWindow, why: &str) {
    with(|s| {
        s.read.stop(why);
        update_pause(s);
    });
    ui.global::<HistoryState>().set_reading(false);
}

/// Pauses the wake word while the field listens or reads, and lets it listen again after.
fn update_pause(s: &mut Speech) {
    let needed = s.use_runtime && s.wake_word && (s.voice.is_some() || s.read.is_reading());
    if needed && s.pause.is_none() {
        s.pause = Some(WakePause::start());
    } else if !needed {
        s.pause = None;
    }
}

/// Holds the wake word paused while it lives: a thread keeps the connection that set the
/// pause (a pause belongs to its connection), and dropping this ends the thread, the
/// connection and with it the pause.
struct WakePause {
    _hold: Sender<()>,
}

impl WakePause {
    fn start() -> Self {
        let (tx, rx) = channel::<()>();
        let spawned = std::thread::Builder::new()
            .name("wake-pause".into())
            .spawn(move || {
                // Never starts the runtime: the wake word listens only while it runs.
                let Ok(mut client) = Client::connect_to(&paths::runtime_pipe(), CONNECT_TIMEOUT) else {
                    return;
                };
                if client.hello(app::RUNTIME_CLIENT_NAME).is_err() {
                    return;
                }
                if let Err(e) = client.call(method::WAKEWORD_PAUSE, json!({})) {
                    info!("Weckwort: Pause nicht gesetzt: {e}");
                    return;
                }
                info!("Weckwort pausiert, solange der Verlauf zuhört oder vorliest");
                // Returns once the sender is dropped.
                let _ = rx.recv();
            });
        if let Err(e) = spawned {
            warn!("Weckwort-Pause startet nicht: {e}");
        }
        WakePause { _hold: tx }
    }
}
