//! The user's wake words: the Weckwort tab (the list, recording a new phrase or one
//! again, sensitivity, a live test and the statistics of each) and the wake word card
//! of the Assistent tab (whether the assistant listens, and for which phrase).
//!
//! The phrases live in the runtime and belong to the user, not to this app. The
//! assistant uses one like any other program: switching it on asks the user, through
//! the runtime manager, for both consents (`wakeword.request`: being told and the audio
//! after it) for this program; the background process then subscribes without asking.
//! The same identity (name and program folder) is used for shared folders.

use std::cell::RefCell;
use std::os::windows::io::AsRawHandle;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emberwick_core::app::RUNTIME_DISPLAY_NAME;
use emberwick_core::config::{Config, WakeSensitivity, WakeWord};
use emberwick_core::ipc::{self, Command};
use emberwick_core::{info, tr, warn};
use emberwick_runtime_client::protocol::{base64, code, method};
use emberwick_runtime_client::{Client, Error as RtError, wakeword as phrase};
use emberwick_speech::capture::{CaptureConfig, CaptureMsg, MicCapture};
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, SharedString, Timer, TimerMode, VecModel, Weak};
use windows::Win32::Foundation::HANDLE;
use windows::Win32::System::IO::CancelSynchronousIo;

use crate::ui::{self, Severity};
use crate::{AppState, AppWindow, WakeDay, WakePhrase, WakeState, WakeTake};

const TAKES: usize = 3;
const RATE: usize = 16_000;
/// A take ends by itself after this long; the phrase takes one or two seconds.
const MAX_TAKE: Duration = Duration::from_secs(4);
const STATS_DAYS: u32 = 7;
/// The runtime manager's wake word page.
const MANAGER_PAGE: &str = "--page weckwort";

// WakeTake.state
const EMPTY: i32 = 0;
const RECORDING: i32 = 1;
const CHECKING: i32 = 2;
const GOOD: i32 = 3;
const PROBLEM: i32 = 4;

/// One of the user's wake words as `wakeword.phrases` describes it to this app.
#[derive(Clone, Debug, PartialEq)]
struct Phrase {
    id: String,
    name: String,
    /// Recorded with this app: it may record it again, change and delete it.
    editable: bool,
    sensitivity: Option<WakeSensitivity>,
    takes: usize,
    /// This app may be told when it is said, and hear what follows.
    notify: bool,
    audio: bool,
}

fn parse_phrases(v: &Value) -> Vec<Phrase> {
    v["phrases"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|p| {
            let d = &p["details"];
            Some(Phrase {
                id: p["id"].as_str()?.to_string(),
                name: p["phrase"].as_str().unwrap_or_default().to_string(),
                editable: p["editable"] == true,
                sensitivity: d["sensitivity"].as_str().and_then(sensitivity_named),
                takes: d["takes"].as_u64().unwrap_or(0) as usize,
                notify: p["consents"]["notify"] == true,
                audio: p["consents"]["audio"] == true,
            })
        })
        .collect()
}

fn sensitivity_named(s: &str) -> Option<WakeSensitivity> {
    WakeSensitivity::ALL.iter().copied().find(|x| x.as_str() == s)
}

/// The phrase the assistant uses: by id, else (settings from before phrases had ids)
/// by its text.
fn assistant_choice(phrases: &[Phrase], wake: &WakeWord) -> Option<usize> {
    let id = wake.phrase_id.trim();
    if !id.is_empty() {
        return phrases.iter().position(|p| p.id == id);
    }
    let norm = phrase::normalize(&wake.phrase);
    (!norm.is_empty())
        .then(|| phrases.iter().position(|p| phrase::normalize(&p.name) == norm))
        .flatten()
}

/// What the Assistent tab says under its wake word settings.
#[derive(Debug, PartialEq)]
enum AssistantNote {
    None,
    Asking(String),
    /// Switched on in the settings, but the phrase is gone or not shared any more.
    NotShared(String),
    /// Listens, but may not hear what follows the phrase.
    NoAudio,
    Failed(String, Severity),
}

/// The wake word card of the Assistent tab, from the phrases and the settings.
fn assistant_view(
    phrases: &[Phrase],
    loaded: bool,
    wake: &WakeWord,
    asking: Option<&str>,
    failed: Option<&(String, Severity)>,
) -> (bool, Option<usize>, AssistantNote) {
    let choice = assistant_choice(phrases, wake);
    let listens = if loaded {
        wake.enabled && choice.is_some_and(|i| phrases[i].notify)
    } else {
        wake.enabled
    };
    let note = if let Some(name) = asking {
        AssistantNote::Asking(name.to_string())
    } else if let Some((text, severity)) = failed {
        AssistantNote::Failed(text.clone(), *severity)
    } else if loaded && wake.enabled && !listens {
        AssistantNote::NotShared(
            choice
                .map(|i| phrases[i].name.clone())
                .unwrap_or_else(|| wake.phrase.clone()),
        )
    } else if listens && choice.is_some_and(|i| !phrases[i].audio) {
        AssistantNote::NoAudio
    } else {
        AssistantNote::None
    };
    (listens, choice, note)
}

fn note_text(note: &AssistantNote) -> (String, Severity) {
    match note {
        AssistantNote::None => (String::new(), Severity::Info),
        AssistantNote::Asking(name) => (
            tr!(
                "Die {runtime}-Verwaltung fragt dich gerade, ob der Assistent erfahren darf, wann du „{name}“ sagst, und danach, ob er hören darf, was du anschließend sagst. Antworte dort.",
                "The {runtime} manager is asking you whether the assistant may be told when you say \"{name}\", and then whether it may hear what you say next. Answer there.",
                runtime = RUNTIME_DISPLAY_NAME,
                name = name
            ),
            Severity::Info,
        ),
        AssistantNote::NotShared(name) => (
            tr!(
                "Der Assistent hört nicht auf „{name}“: Das Weckwort gibt es nicht mehr oder es ist ihm nicht freigegeben. Schalte „Weckwort verwenden“ ein, um zuzustimmen.",
                "The assistant isn't listening for \"{name}\": the wake word is gone or isn't shared with it. Turn on \"Use a wake word\" to give your consent.",
                name = name
            ),
            Severity::Warning,
        ),
        AssistantNote::NoAudio => (
            tr!(
                "Der Assistent darf nicht hören, was du direkt nach dem Weckwort sagst. Er öffnet sich trotzdem; warte dann kurz, bis er zuhört, bevor du sprichst.",
                "The assistant may not hear what you say right after the wake word. It opens anyway; wait a moment until it listens before you speak."
            )
            .to_string(),
            Severity::Warning,
        ),
        AssistantNote::Failed(text, severity) => (text.clone(), *severity),
    }
}

fn phrase_detail(p: &Phrase) -> String {
    if !p.editable {
        return tr!(
            "Mit einem anderen Programm aufgenommen",
            "Recorded with another program"
        )
        .into();
    }
    let sensitivity = p
        .sensitivity
        .map(|s| s.label().to_string())
        .unwrap_or_default();
    tr!(
        "{n} Aufnahmen · {sensitivity}",
        "{n} recordings · {sensitivity}",
        n = p.takes,
        sensitivity = sensitivity
    )
}

struct Recording {
    index: usize,
    capture: MicCapture,
    pcm: Arc<Mutex<Vec<f32>>>,
    level: Arc<Mutex<f32>>,
    started: Instant,
}

/// The live test: a test subscription on a thread of its own. Dropping it closes
/// the connection, which ends the subscription and lets the runtime stop listening.
struct Test {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Test {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            for _ in 0..5 {
                if t.is_finished() {
                    break;
                }
                // SAFETY: the handle is valid while the JoinHandle lives.
                let _ = unsafe { CancelSynchronousIo(HANDLE(t.as_raw_handle())) };
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

struct Page {
    /// `--wake-demo`: synthetic phrases, no runtime, nothing saved.
    demo: bool,
    phrases: Vec<Phrase>,
    loaded: bool,
    /// Id of the phrase shown below the list.
    selected: Option<String>,
    /// The takes are of the selected phrase again, not of a new one.
    rerecord: bool,
    /// The text of a new phrase as typed.
    new_text: String,
    /// The assistant's wake word settings as saved.
    wake: WakeWord,
    /// A consent request for the assistant runs: the phrase's name.
    asking: Option<String>,
    /// The last attempt to switch the assistant's wake word on failed.
    failed: Option<(String, Severity)>,
    /// A test asked for consent: the phrase, and whether it is the assistant's.
    test_asked: Option<(String, bool)>,
    pcm: [Option<Vec<f32>>; TAKES],
    takes: Rc<VecModel<WakeTake>>,
    recording: Option<Recording>,
    test: Option<Test>,
    ticker: Timer,
    playing: Arc<AtomicBool>,
    detected_until: Option<Instant>,
}

impl Page {
    fn selected(&self) -> Option<&Phrase> {
        let id = self.selected.as_deref()?;
        self.phrases.iter().find(|p| p.id == id)
    }

    /// The selected phrase is recorded again (and may be).
    fn rerecording(&self) -> Option<&Phrase> {
        self.selected().filter(|p| self.rerecord && p.editable)
    }

    /// The phrase the takes are of.
    fn phrase_text(&self) -> String {
        match self.rerecording() {
            Some(p) => p.name.clone(),
            None => self.new_text.clone(),
        }
    }

    /// Whom `add_samples` is for: the phrase recorded again, or a new text.
    fn target(&self) -> Value {
        match self.rerecording() {
            Some(p) => json!({ "id": p.id }),
            None if self.new_text.is_empty() => json!({ "phrase": "?" }),
            None => json!({ "phrase": self.new_text }),
        }
    }
}

thread_local! {
    static STATE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> Option<R> {
    STATE.with(|p| p.borrow_mut().as_mut().map(f))
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

fn sensitivity_names() -> Vec<SharedString> {
    WakeSensitivity::ALL
        .iter()
        .map(|s| SharedString::from(s.label()))
        .collect()
}

fn sensitivity_index(s: WakeSensitivity) -> i32 {
    WakeSensitivity::ALL
        .iter()
        .position(|x| *x == s)
        .map_or(1, |i| i as i32)
}

fn sensitivity_of(i: i32) -> WakeSensitivity {
    usize::try_from(i)
        .ok()
        .and_then(|i| WakeSensitivity::ALL.get(i).copied())
        .unwrap_or(WakeSensitivity::Normal)
}

pub fn init(ui: &AppWindow, config: &Config, demo: bool) {
    let state = ui.global::<WakeState>();
    let takes = Rc::new(VecModel::from(vec![empty_take(); TAKES]));
    state.set_takes(ModelRc::from(takes.clone()));
    state.set_sensitivities(ModelRc::new(VecModel::from(sensitivity_names())));
    STATE.with(|p| {
        *p.borrow_mut() = Some(Page {
            demo,
            phrases: Vec::new(),
            loaded: false,
            selected: None,
            rerecord: false,
            new_text: String::new(),
            wake: if demo { demo::wake() } else { config.wakeword.clone() },
            asking: None,
            failed: None,
            test_asked: None,
            pcm: Default::default(),
            takes,
            recording: None,
            test: None,
            ticker: Timer::default(),
            playing: Arc::new(AtomicBool::new(false)),
            detected_until: None,
        })
    });
    if demo {
        demo::fill(ui);
    }
    show(ui);

    let w = ui.as_weak();
    state.on_select(move |i| select(&w.unwrap(), i));
    let w = ui.as_weak();
    state.on_rerecord(move || set_rerecord(&w.unwrap(), true));
    let w = ui.as_weak();
    state.on_cancel_rerecord(move || set_rerecord(&w.unwrap(), false));
    let w = ui.as_weak();
    state.on_phrase_edited(move |text| {
        let ui = w.unwrap();
        with(|p| {
            if p.rerecording().is_none() {
                p.new_text = text.trim().to_string();
            }
        });
        update_phrase_note(&ui);
    });
    let w = ui.as_weak();
    state.on_record(move |i| start_recording(&w.unwrap(), i as usize));
    let w = ui.as_weak();
    state.on_stop_recording(move || stop_recording(&w.unwrap()));
    let w = ui.as_weak();
    state.on_play(move |i| play(&w.unwrap(), i as usize));
    let w = ui.as_weak();
    state.on_save_takes(move || save_takes(&w.unwrap()));
    let w = ui.as_weak();
    state.on_delete_phrase(move || {
        let ui = w.unwrap();
        let Some(name) = with(|p| p.selected().map(|s| s.name.clone())).flatten() else {
            return;
        };
        ui::confirm(
            &ui,
            &tr!("„{name}“ löschen?", "Delete \"{name}\"?", name = name),
            tr!(
                "Die gespeicherten Merkmale der Aufnahmen und alle Freigaben werden gelöscht. Jedes Programm, das auf dieses Weckwort hört, auch der Assistent, hört damit auf.",
                "The stored features of the recordings and every consent are deleted. Every program listening for this wake word, the assistant included, stops."
            ),
            tr!("Löschen", "Delete"),
            "delete-wakeword",
        )
    });
    let w = ui.as_weak();
    state.on_sensitivity_chosen(move |i| set_sensitivity(&w.unwrap(), sensitivity_of(i)));
    let w = ui.as_weak();
    state.on_test(move |on| set_test(&w.unwrap(), on));
    let w = ui.as_weak();
    state.on_refresh_stats(move || refresh(&w.unwrap(), true));
    let w = ui.as_weak();
    state.on_dismiss_status(move || status(&w.unwrap(), "", Severity::Info));

    let w = ui.as_weak();
    state.on_toggled(move |on| set_enabled(&w.unwrap(), on));
    let w = ui.as_weak();
    state.on_assistant_phrase_chosen(move |i| choose_for_assistant(&w.unwrap(), i));
    let w = ui.as_weak();
    state.on_ac_toggled(move |on| save(&w.unwrap(), move |c| c.wakeword.only_on_ac = on));
    let w = ui.as_weak();
    state.on_open_wake_page(move || {
        let ui = w.unwrap();
        ui.global::<AppState>().set_page(crate::page::WAKEWORD);
        crate::page_changed(&ui, crate::page::WAKEWORD);
    });
    let w = ui.as_weak();
    state.on_open_manager(move || crate::info::open_runtime_manager(&w.unwrap(), MANAGER_PAGE));
}

fn empty_take() -> WakeTake {
    WakeTake {
        state: EMPTY,
        text: tr!("Noch nicht aufgenommen", "Not recorded yet").into(),
    }
}

/// Everything the two tabs show that follows from the page state.
fn show(ui: &AppWindow) {
    let state = ui.global::<WakeState>();
    let Some(()) = with(|p| {
        let (listens, choice, note) = assistant_view(
            &p.phrases,
            p.loaded,
            &p.wake,
            p.asking.as_deref(),
            p.failed.as_ref(),
        );
        let items: Vec<WakePhrase> = p
            .phrases
            .iter()
            .enumerate()
            .map(|(i, x)| WakePhrase {
                id: x.id.as_str().into(),
                name: x.name.as_str().into(),
                detail: phrase_detail(x).into(),
                editable: x.editable,
                assistant: listens && choice == Some(i),
            })
            .collect();
        let names: Vec<SharedString> = p.phrases.iter().map(|x| x.name.as_str().into()).collect();
        let selected = p
            .selected
            .as_deref()
            .and_then(|id| p.phrases.iter().position(|x| x.id == id));
        state.set_phrases(ModelRc::new(VecModel::from(items)));
        state.set_phrase_names(ModelRc::new(VecModel::from(names)));
        state.set_selected(selected.map_or(-1, |i| i as i32));
        state.set_loaded(p.loaded);
        let sel = p.selected();
        state.set_sensitivity(sensitivity_index(
            sel.and_then(|s| s.sensitivity).unwrap_or(WakeSensitivity::Normal),
        ));
        state.set_owner_note(
            sel.filter(|s| !s.editable)
                .map(|s| {
                    tr!(
                        "„{name}“ wurde mit einem anderen Programm aufgenommen. Ändern, testen und löschen lässt es sich dort oder in der {runtime}-Verwaltung; ob der Assistent darauf hört, stellst du auf der Seite „Assistent“ ein.",
                        "\"{name}\" was recorded with another program. It can be changed, tested and deleted there or in the {runtime} manager; whether the assistant listens for it is set on the Assistant page.",
                        name = s.name,
                        runtime = RUNTIME_DISPLAY_NAME
                    )
                })
                .unwrap_or_default()
                .into(),
        );
        state.set_stored(
            sel.filter(|s| s.editable)
                .map(|s| {
                    tr!(
                        "Gespeichert sind die Merkmale von {n} Aufnahmen, keine Tonaufnahmen.",
                        "Stored are the features of {n} recordings, no audio.",
                        n = s.takes
                    )
                })
                .unwrap_or_default()
                .into(),
        );
        let again = p.rerecording().map(|s| s.name.clone()).unwrap_or_default();
        state.set_recording_for(again.into());
        state.set_phrase(p.phrase_text().into());

        state.set_enabled(listens);
        state.set_assistant_phrase(choice.map_or(-1, |i| i as i32));
        state.set_only_on_ac(p.wake.only_on_ac);
        state.set_asking(p.asking.is_some());
        let (text, severity) = note_text(&note);
        state.set_assistant_note(text.into());
        state.set_assistant_note_kind(severity as i32);
    }) else {
        return;
    };
    update_phrase_note(ui);
}

fn status(ui: &AppWindow, text: &str, severity: Severity) {
    let state = ui.global::<WakeState>();
    state.set_status(text.into());
    state.set_status_severity(severity as i32);
}

/// When the Weckwort tab is shown: the phrases and the statistics of the selected one.
pub fn page_shown(ui: &AppWindow) {
    refresh(ui, true);
}

/// When the Assistent tab is shown: the phrases its wake word card offers.
pub fn assistant_shown(ui: &AppWindow) {
    refresh(ui, false);
}

/// Leaving the page stops recording and testing: neither should go on unseen.
pub fn page_hidden(ui: &AppWindow) {
    let had = with(|p| {
        let had = p.recording.is_some() || p.test.is_some();
        p.recording = None;
        p.test = None;
        p.ticker.stop();
        had
    });
    if had == Some(true) {
        let state = ui.global::<WakeState>();
        state.set_testing(false);
        state.set_busy(false);
        for i in 0..TAKES {
            set_take_if(i, RECORDING, empty_take());
        }
    }
}

fn set_take(i: usize, take: WakeTake) {
    with(|p| p.takes.set_row_data(i, take));
}

fn set_take_if(i: usize, state: i32, take: WakeTake) {
    with(|p| {
        if p.takes.row_data(i).is_some_and(|t| t.state == state) {
            p.takes.set_row_data(i, take);
        }
    });
}

/// Forgets the takes: they were of another phrase.
fn clear_takes(ui: &AppWindow) {
    with(|p| {
        p.recording = None;
        p.ticker.stop();
        p.pcm = Default::default();
        for i in 0..TAKES {
            p.takes.set_row_data(i, empty_take());
        }
    });
    let state = ui.global::<WakeState>();
    state.set_similar("".into());
    state.set_busy(false);
}

fn update_phrase_note(ui: &AppWindow) {
    let text = with(|p| p.phrase_text()).unwrap_or_default();
    let state = ui.global::<WakeState>();
    let note = if text.is_empty() {
        None
    } else {
        phrase::length_note(&text)
    };
    state.set_phrase_note(note.unwrap_or_default().into());
    state.set_phrase_note_kind(if note.is_some() { 2 } else { 0 });
    update_can_save(ui);
}

fn update_can_save(ui: &AppWindow) {
    let ok = with(|p| {
        !p.phrase_text().is_empty()
            && p.pcm.iter().all(Option::is_some)
            && (0..TAKES).all(|i| p.takes.row_data(i).is_some_and(|t| t.state == GOOD))
    })
    .unwrap_or(false);
    ui.global::<WakeState>().set_can_save(ok);
}

fn select(ui: &AppWindow, index: i32) {
    let Some(id) = with(|p| {
        usize::try_from(index)
            .ok()
            .and_then(|i| p.phrases.get(i))
            .map(|x| x.id.clone())
    })
    .flatten() else {
        return;
    };
    if with(|p| p.selected.as_deref() == Some(id.as_str())) == Some(true) {
        return;
    }
    stop_test(ui);
    let was_rerecord = with(|p| {
        p.selected = Some(id);
        std::mem::replace(&mut p.rerecord, false)
    });
    if was_rerecord == Some(true) {
        clear_takes(ui);
    }
    show(ui);
    load_stats(ui);
}

fn set_rerecord(ui: &AppWindow, on: bool) {
    let changed = with(|p| {
        let before = p.rerecording().is_some();
        p.rerecord = on;
        before != p.rerecording().is_some()
    });
    if changed == Some(true) {
        clear_takes(ui);
    }
    show(ui);
}

// ------------------------------------------------------------------ runtime

/// The runtime, or the demo's stand-in.
trait Rt {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, RtError>;
}

impl Rt for Client {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, RtError> {
        Client::call(self, method, params)
    }
}

/// Runs `f` with a runtime connection on a thread, then `done` on the UI thread.
fn with_runtime<T: Send + 'static>(
    ui: &AppWindow,
    f: impl FnOnce(&mut dyn Rt) -> Result<T, RtError> + Send + 'static,
    done: impl FnOnce(&AppWindow, Result<T, RtError>) + Send + 'static,
) {
    let demo = with(|p| p.demo).unwrap_or(false);
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new()
        .name("wakeword-page".into())
        .spawn(move || {
            let result = if demo {
                f(&mut demo::Demo)
            } else {
                Client::connect().and_then(|mut c| {
                    c.hello(emberwick_core::app::RUNTIME_CLIENT_NAME)?;
                    f(&mut c)
                })
            };
            let _ = weak.upgrade_in_event_loop(move |ui| done(&ui, result));
        });
    if let Err(e) = spawned {
        warn!("Weckwort-Seite: Thread startet nicht: {e}");
    }
}

fn error_text(e: &RtError) -> String {
    match e {
        RtError::Rpc {
            code: c, message, ..
        } if *c == code::MODEL_MISSING => tr!(
            "{message} Die Modelle lädst du unten auf der Seite „Weckwort“ herunter.",
            "{message} Download the models at the bottom of the Wake word page.",
            message = message
        ),
        RtError::Rpc { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

/// A failed consent request, for people.
fn consent_error_text(e: &RtError, name: &str) -> (String, Severity) {
    let RtError::Rpc { code: c, .. } = e else {
        return (error_text(e), Severity::Error);
    };
    match *c {
        code::CONSENT_DENIED => (
            tr!(
                "Abgelehnt: Der Assistent hört nicht auf „{name}“.",
                "Declined: the assistant won't listen for \"{name}\".",
                name = name
            ),
            Severity::Warning,
        ),
        code::CONSENT_TIMEOUT => (
            tr!(
                "Auf die Rückfrage kam keine Antwort. Bitte noch einmal versuchen.",
                "The request for permission wasn't answered. Please try again."
            )
            .into(),
            Severity::Warning,
        ),
        // The setup installs the manager; this is left for a broken or partial install.
        code::CONSENT_UNAVAILABLE => (
            tr!(
                "Die Laufzeit-Verwaltung „{manager}“ ließ sich nicht starten. Sie fragt dich, ob {app} auf ein Weckwort hören darf. Fehlt sie, installiere {app} bitte neu.",
                "The runtime manager \"{manager}\" couldn't be started. It asks you whether {app} may listen for a wake word. If it's missing, please reinstall {app}.",
                manager = RUNTIME_DISPLAY_NAME,
                app = emberwick_core::app::DISPLAY_NAME
            ),
            Severity::Error,
        ),
        code::BUSY => (
            tr!(
                "Gerade warten zu viele Rückfragen. Bitte gleich noch einmal versuchen.",
                "Too many requests are waiting right now. Please try again in a moment."
            )
            .into(),
            Severity::Warning,
        ),
        _ => (error_text(e), Severity::Error),
    }
}

/// The phrases, and with `stats` the statistics of the selected one.
fn refresh(ui: &AppWindow, stats: bool) {
    with_runtime(
        ui,
        |rt| rt.call(method::WAKEWORD_PHRASES, json!({})),
        move |ui, r| match r {
            Ok(v) => {
                let list = parse_phrases(&v);
                with(|p| {
                    let keep = p
                        .selected
                        .as_deref()
                        .is_some_and(|id| list.iter().any(|x| x.id == id));
                    if !keep {
                        // The assistant's phrase first: it is the one most likely asked about.
                        p.selected = assistant_choice(&list, &p.wake)
                            .or((!list.is_empty()).then_some(0))
                            .map(|i| list[i].id.clone());
                        p.rerecord = false;
                    }
                    p.phrases = list;
                    p.loaded = true;
                });
                show(ui);
                if stats {
                    load_stats(ui);
                }
            }
            Err(e) => {
                warn!("Weckwort-Seite: Laufzeit nicht erreichbar: {e}");
                status(ui, &error_text(&e), Severity::Error);
            }
        },
    );
}

fn load_stats(ui: &AppWindow) {
    let state = ui.global::<WakeState>();
    let Some(id) = with(|p| p.selected.clone()).flatten() else {
        state.set_stats_summary("".into());
        state.set_days(ModelRc::default());
        return;
    };
    let asked = id.clone();
    with_runtime(
        ui,
        move |rt| rt.call(method::WAKEWORD_STATS, json!({ "id": asked, "days": STATS_DAYS })),
        move |ui, r| {
            // Another phrase may have been selected meanwhile.
            if with(|p| p.selected.as_deref() == Some(id.as_str())) != Some(true) {
                return;
            }
            match r {
                Ok(stats) => show_stats(ui, &stats),
                Err(e) => {
                    let text = match &e {
                        RtError::Rpc { code: c, .. } if *c == code::NOT_APPROVED => tr!(
                            "Wie oft es ausgelöst hat, sehen das Programm, mit dem es aufgenommen wurde, und die Programme, denen du es freigegeben hast.",
                            "How often it triggered is seen by the program it was recorded with and the programs you shared it with."
                        )
                        .to_string(),
                        _ => error_text(&e),
                    };
                    let state = ui.global::<WakeState>();
                    state.set_stats_summary(text.into());
                    state.set_days(ModelRc::default());
                }
            }
        },
    );
}

fn show_stats(ui: &AppWindow, stats: &Value) {
    let total = stats["detections"].as_u64().unwrap_or(0);
    let wrong = stats["false_triggers"].as_u64().unwrap_or(0);
    let per_day = wrong as f64 / STATS_DAYS as f64;
    let summary = if total == 0 {
        tr!(
            "In den letzten {days} Tagen hat dieses Weckwort nicht ausgelöst.",
            "This wake word hasn't triggered in the last {days} days.",
            days = STATS_DAYS
        )
    } else {
        tr!(
            "In den letzten {days} Tagen: {total}× ausgelöst, davon {wrong}× vermutlich versehentlich ({per_day} pro Tag), für alle Programme zusammen. Als versehentlich zählt, was ein Programm so meldet; der Assistent etwa, wenn du ihn danach ohne Frage schließt.",
            "In the last {days} days: triggered {total} times, {wrong} of them probably by mistake ({per_day} a day), for all programs together. A mistake is what a program reports as one; the assistant, for example, when you close it without asking anything.",
            days = STATS_DAYS,
            total = total,
            wrong = wrong,
            per_day = format!("{per_day:.1}")
        )
    };
    let days: Vec<WakeDay> = stats["days"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| WakeDay {
            date: d["date"].as_str().unwrap_or_default().into(),
            text: tr!(
                "{n}× ausgelöst, davon {f}× versehentlich",
                "triggered {n} times, {f} of them by mistake",
                n = d["detections"],
                f = d["false_triggers"]
            )
            .into(),
        })
        .collect();
    let state = ui.global::<WakeState>();
    state.set_stats_summary(summary.into());
    state.set_days(ModelRc::new(VecModel::from(days)));
}

// ----------------------------------------------------------------- settings

/// Applies `change` to the saved settings and tells the background process.
fn save(ui: &AppWindow, change: impl FnOnce(&mut Config)) {
    if with(|p| p.demo).unwrap_or(false) {
        let mut config = Config::default();
        with(|p| config.wakeword = p.wake.clone());
        change(&mut config);
        with(|p| p.wake = config.wakeword);
        show(ui);
        return;
    }
    // From disk, not from the settings page: its unsaved edits stay its own.
    let mut config = Config::load().config;
    change(&mut config);
    if let Err(e) = config.save_to(&emberwick_core::paths::config_file()) {
        emberwick_core::error!("Weckwort-Einstellungen nicht gespeichert: {e}");
        status(
            ui,
            &tr!("Speichern fehlgeschlagen: {e}", "Couldn't save: {e}", e = e),
            Severity::Error,
        );
        show(ui);
        return;
    }
    info!("Weckwort-Einstellungen gespeichert");
    crate::settings::adopt(ui, &config, &["wakeword", "runtime.wakeword"]);
    with(|p| p.wake = config.wakeword.clone());
    show(ui);
    nudge_daemon();
}

/// The background process reads the settings again; a subscription that gave up for
/// lack of consent starts anew.
fn nudge_daemon() {
    if with(|p| p.demo).unwrap_or(false) {
        return;
    }
    std::thread::spawn(|| {
        if let Err(e) = ipc::send_to_daemon(Command::ConfigChanged) {
            info!("ConfigChanged nicht zugestellt: {e}");
        }
    });
}

/// The phrase the assistant's switch and list mean right now.
fn assistant_phrase(p: &Page) -> Option<Phrase> {
    assistant_choice(&p.phrases, &p.wake)
        .or_else(|| {
            p.selected
                .as_deref()
                .and_then(|id| p.phrases.iter().position(|x| x.id == id))
        })
        .or((!p.phrases.is_empty()).then_some(0))
        .map(|i| p.phrases[i].clone())
}

fn set_enabled(ui: &AppWindow, on: bool) {
    with(|p| p.failed = None);
    if !on {
        save(ui, |c| c.wakeword.enabled = false);
        return;
    }
    match with(|p| assistant_phrase(p)).flatten() {
        Some(target) => ask_for_assistant(ui, target),
        None => show(ui),
    }
}

fn choose_for_assistant(ui: &AppWindow, index: i32) {
    let Some((target, listens)) = with(|p| {
        let target = usize::try_from(index).ok().and_then(|i| p.phrases.get(i)).cloned()?;
        let (listens, _, _) = assistant_view(&p.phrases, p.loaded, &p.wake, None, None);
        Some((target, listens))
    })
    .flatten() else {
        return;
    };
    with(|p| p.failed = None);
    if listens {
        ask_for_assistant(ui, target);
    } else {
        // Asked for once the wake word is switched on.
        save(ui, move |c| {
            c.wakeword.phrase_id = target.id;
            c.wakeword.phrase = target.name;
        });
    }
}

/// Asks the user, through the runtime manager, whether the assistant may be told about
/// `target` and hear what follows it; switches it on with the answer.
fn ask_for_assistant(ui: &AppWindow, target: Phrase) {
    if with(|p| p.asking.is_some()).unwrap_or(true) {
        return;
    }
    with(|p| p.asking = Some(target.name.clone()));
    show(ui);
    let id = target.id.clone();
    with_runtime(
        ui,
        move |rt| rt.call(method::WAKEWORD_REQUEST, json!({ "id": id, "audio": true })),
        move |ui, r| {
            with(|p| p.asking = None);
            match r {
                Ok(v) => {
                    let (notify, audio) = (
                        v["consents"]["notify"] == true,
                        v["consents"]["audio"] == true,
                    );
                    info!(
                        "Weckwort „{}“ für den Assistenten: Benachrichtigung {notify}, Ton {audio}",
                        target.name
                    );
                    with(|p| {
                        if let Some(x) = p.phrases.iter_mut().find(|x| x.id == target.id) {
                            x.notify = notify;
                            x.audio = audio;
                        }
                    });
                    save(ui, move |c| {
                        c.wakeword.enabled = notify;
                        c.wakeword.phrase_id = target.id;
                        c.wakeword.phrase = target.name;
                        if notify {
                            // Switching it on here means the runtime may provide it.
                            c.runtime.wakeword.enabled = true;
                        }
                    });
                }
                Err(e) => {
                    info!("Weckwort „{}“ für den Assistenten nicht freigegeben: {e}", target.name);
                    let failed = consent_error_text(&e, &target.name);
                    with(|p| p.failed = Some(failed));
                    show(ui);
                }
            }
        },
    );
}

// ---------------------------------------------------------------- recording

fn start_recording(ui: &AppWindow, index: usize) {
    if with(|p| p.recording.is_some() || p.test.is_some()).unwrap_or(true) {
        return;
    }
    let pcm = Arc::new(Mutex::new(Vec::<f32>::with_capacity(RATE * 5)));
    let level = Arc::new(Mutex::new(0.0f32));
    let failed = Arc::new(Mutex::new(None::<String>));
    let (p2, l2, f2) = (pcm.clone(), level.clone(), failed.clone());
    let capture = MicCapture::start(CaptureConfig::default(), move |msg| match msg {
        CaptureMsg::Audio(chunk) => {
            let rms = (chunk.iter().map(|s| s * s).sum::<f32>() / chunk.len().max(1) as f32).sqrt();
            // -60 dBFS … 0 dBFS onto 0 … 1.
            *lock(&l2) = ((20.0 * rms.max(1e-6).log10() + 60.0) / 60.0).clamp(0.0, 1.0);
            lock(&p2).extend_from_slice(&chunk);
        }
        CaptureMsg::Error(e) => *lock(&f2) = Some(e.to_string()),
        _ => {}
    });
    let capture = match capture {
        Ok(c) => c,
        Err(e) => {
            status(
                ui,
                &tr!(
                    "Das Mikrofon startet nicht: {e}",
                    "The microphone doesn't start: {e}",
                    e = e
                ),
                Severity::Error,
            );
            return;
        }
    };
    info!("Weckwort-Aufnahme {} beginnt", index + 1);
    set_take(
        index,
        WakeTake {
            state: RECORDING,
            text: tr!("Sprich jetzt die Phrase …", "Say the phrase now …").into(),
        },
    );
    with(|p| {
        p.recording = Some(Recording {
            index,
            capture,
            pcm,
            level,
            started: Instant::now(),
        });
        let weak = ui.as_weak();
        p.ticker
            .start(TimerMode::Repeated, Duration::from_millis(50), move || {
                if let Some(ui) = weak.upgrade() {
                    tick_recording(&ui, &failed);
                }
            });
    });
    ui.global::<WakeState>().set_busy(true);
}

fn tick_recording(ui: &AppWindow, failed: &Mutex<Option<String>>) {
    let Some((level, elapsed)) = with(|p| {
        p.recording
            .as_ref()
            .map(|r| (*lock(&r.level), r.started.elapsed()))
    })
    .flatten() else {
        return;
    };
    ui.global::<WakeState>().set_level(level);
    if let Some(e) = lock(failed).take() {
        status(
            ui,
            &tr!(
                "Aufnahme fehlgeschlagen: {e}",
                "Recording failed: {e}",
                e = e
            ),
            Severity::Error,
        );
        stop_recording(ui);
    } else if elapsed >= MAX_TAKE {
        stop_recording(ui);
    }
}

fn stop_recording(ui: &AppWindow) {
    let Some(rec) = with(|p| {
        p.ticker.stop();
        p.recording.take()
    })
    .flatten() else {
        return;
    };
    rec.capture.stop();
    let index = rec.index;
    // Joins the capture thread, which hands over the rest of the buffer first.
    drop(rec.capture);
    let pcm = std::mem::take(&mut *lock(&rec.pcm));
    info!(
        "Weckwort-Aufnahme {} beendet: {} ms",
        index + 1,
        pcm.len() * 1000 / RATE
    );
    ui.global::<WakeState>().set_busy(false);
    with(|p| p.pcm[index] = Some(pcm));
    check_takes(ui);
}

fn audio_json(pcm: &[f32]) -> Value {
    let bytes: Vec<u8> = pcm
        .iter()
        .flat_map(|s| ((s.clamp(-1.0, 1.0) * 32_767.0) as i16).to_le_bytes())
        .collect();
    json!({ "pcm16_base64": base64::encode(&bytes), "sample_rate": RATE, "channels": 1 })
}

/// Has the runtime check every recorded take (without storing anything), so each
/// row says whether it is usable, with three whether one sounds different, and
/// whether they sound like another of the user's wake words.
fn check_takes(ui: &AppWindow) {
    let Some((mut params, recorded)) = with(|p| {
        let recorded: Vec<(usize, Value)> = p
            .pcm
            .iter()
            .enumerate()
            .filter_map(|(i, pcm)| pcm.as_ref().map(|pcm| (i, audio_json(pcm))))
            .collect();
        (p.target(), recorded)
    }) else {
        return;
    };
    if recorded.is_empty() {
        return;
    }
    for (i, _) in &recorded {
        set_take(
            *i,
            WakeTake {
                state: CHECKING,
                text: tr!("Wird geprüft …", "Checking …").into(),
            },
        );
    }
    params["samples"] = json!(recorded.iter().map(|(_, v)| v.clone()).collect::<Vec<_>>());
    params["dry_run"] = json!(true);
    let indices: Vec<usize> = recorded.iter().map(|(i, _)| *i).collect();
    ui.global::<WakeState>().set_busy(true);
    with_runtime(
        ui,
        move |rt| rt.call(method::WAKEWORD_ADD_SAMPLES, params),
        move |ui, r| {
            let state = ui.global::<WakeState>();
            state.set_busy(false);
            match r {
                Ok(v) => {
                    show_take_report(&indices, &v);
                    state.set_similar(v["similar_message"].as_str().unwrap_or_default().into());
                }
                Err(e) => {
                    for i in &indices {
                        set_take(
                            *i,
                            WakeTake {
                                state: PROBLEM,
                                text: error_text(&e).into(),
                            },
                        );
                    }
                }
            }
            update_can_save(ui);
        },
    );
}

fn show_take_report(indices: &[usize], v: &Value) {
    let Some(report) = v["takes"].as_array() else {
        return;
    };
    for (i, t) in indices.iter().zip(report) {
        let take = if t["ok"] == true {
            let messages: Vec<&str> = t["messages"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .collect();
            let secs = t["speech_ms"].as_u64().unwrap_or(0) as f64 / 1000.0;
            if messages.is_empty() {
                WakeTake {
                    state: GOOD,
                    text: tr!(
                        "Gut ({s} s Sprache)",
                        "Good ({s} s of speech)",
                        s = format!("{secs:.1}")
                    )
                    .into(),
                }
            } else {
                // Usable, but worth redoing: still counts as good for saving.
                WakeTake {
                    state: GOOD,
                    text: messages.join(" ").into(),
                }
            }
        } else {
            WakeTake {
                state: PROBLEM,
                text: t["message"].as_str().unwrap_or_default().into(),
            }
        };
        set_take(*i, take);
    }
}

fn save_takes(ui: &AppWindow) {
    let Some((mut params, samples, text, assistant_has_one)) = with(|p| {
        let samples: Vec<Value> = p.pcm.iter().flatten().map(|pcm| audio_json(pcm)).collect();
        let has_one = p.wake.enabled && assistant_choice(&p.phrases, &p.wake).is_some();
        (p.target(), samples, p.phrase_text(), has_one)
    }) else {
        return;
    };
    if text.is_empty() || samples.len() < TAKES {
        return;
    }
    params["samples"] = json!(samples);
    params["replace"] = json!(true);
    ui.global::<WakeState>().set_busy(true);
    with_runtime(
        ui,
        move |rt| rt.call(method::WAKEWORD_ADD_SAMPLES, params),
        move |ui, r| {
            ui.global::<WakeState>().set_busy(false);
            match r {
                Ok(v) => {
                    let name = v["phrase"].as_str().unwrap_or(&text).to_string();
                    let saved = if assistant_has_one {
                        tr!(
                            "„{phrase}“ gespeichert. Gespeichert sind nur Merkmale der Aufnahmen, keine Tonaufnahmen.",
                            "\"{phrase}\" saved. Only features of the recordings are stored, no audio.",
                            phrase = name
                        )
                    } else {
                        tr!(
                            "„{phrase}“ gespeichert. Gespeichert sind nur Merkmale der Aufnahmen, keine Tonaufnahmen. Damit der Assistent darauf hört, schalte das Weckwort auf der Seite „Assistent“ ein.",
                            "\"{phrase}\" saved. Only features of the recordings are stored, no audio. For the assistant to listen for it, turn on the wake word on the Assistant page.",
                            phrase = name
                        )
                    };
                    status(ui, &saved, Severity::Success);
                    with(|p| {
                        if let Some(id) = v["id"].as_str() {
                            p.selected = Some(id.to_string());
                        }
                        p.rerecord = false;
                        p.new_text.clear();
                    });
                    clear_takes(ui);
                    show(ui);
                    refresh(ui, true);
                }
                Err(e) => {
                    if let RtError::Rpc { data: Some(d), .. } = &e {
                        show_take_report(&[0, 1, 2], d);
                    }
                    status(ui, &error_text(&e), Severity::Error);
                }
            }
        },
    );
}

/// After the confirmation dialog.
pub fn delete_confirmed(ui: &AppWindow) {
    let Some(target) = with(|p| p.selected().cloned()).flatten() else {
        return;
    };
    stop_test(ui);
    let id = target.id.clone();
    with_runtime(
        ui,
        move |rt| rt.call(method::WAKEWORD_DELETE, json!({ "id": id })),
        move |ui, r| match r {
            Ok(_) => {
                let was_assistants = with(|p| {
                    p.selected = None;
                    p.rerecord = false;
                    p.phrases.retain(|x| x.id != target.id);
                    p.wake.phrase_id == target.id
                });
                if was_assistants == Some(true) {
                    save(ui, |c| {
                        c.wakeword.enabled = false;
                        c.wakeword.phrase_id.clear();
                        c.wakeword.phrase.clear();
                    });
                }
                status(
                    ui,
                    &tr!(
                        "„{phrase}“ gelöscht.",
                        "\"{phrase}\" deleted.",
                        phrase = target.name
                    ),
                    Severity::Success,
                );
                clear_takes(ui);
                refresh(ui, true);
            }
            Err(e) => status(ui, &error_text(&e), Severity::Error),
        },
    );
}

fn set_sensitivity(ui: &AppWindow, sensitivity: WakeSensitivity) {
    let Some(id) = with(|p| p.selected().filter(|s| s.editable).map(|s| s.id.clone())).flatten()
    else {
        return;
    };
    with_runtime(
        ui,
        move |rt| {
            rt.call(
                method::WAKEWORD_UPDATE,
                json!({ "id": id, "sensitivity": sensitivity.as_str() }),
            )
        },
        move |ui, r| {
            match r {
                Ok(v) => {
                    with(|p| {
                        let id = v["id"].as_str().unwrap_or_default();
                        if let Some(x) = p.phrases.iter_mut().find(|x| x.id == id) {
                            x.sensitivity = v["details"]["sensitivity"]
                                .as_str()
                                .and_then(sensitivity_named);
                        }
                    });
                    // A running test listens with the new mark.
                    if let Some(t) = v["details"]["threshold"].as_f64() {
                        ui.global::<WakeState>().set_threshold(t as f32);
                    }
                }
                Err(e) => status(ui, &error_text(&e), Severity::Error),
            }
            show(ui);
        },
    );
}

fn play(ui: &AppWindow, index: usize) {
    let Some((pcm, playing)) =
        with(|p| p.pcm[index].clone().map(|pcm| (pcm, p.playing.clone()))).flatten()
    else {
        return;
    };
    if playing.swap(true, Ordering::AcqRel) {
        return;
    }
    ui.global::<WakeState>().set_playing(true);
    let weak: Weak<AppWindow> = ui.as_weak();
    std::thread::spawn(move || {
        let mut audio = emberwick_tts::Audio {
            samples: pcm
                .iter()
                .map(|s| (s.clamp(-1.0, 1.0) * 32_767.0) as i16)
                .collect(),
            rate: RATE as u32,
        };
        let mut sink = (emberwick_tts::player::Wasapi::factory())();
        let flow = || emberwick_tts::player::Flow::Play;
        if let Err(e) = sink.play(&mut audio, &mut emberwick_tts::player::complete, &flow, &mut || {}) {
            warn!("Wiedergabe der Aufnahme fehlgeschlagen: {e}");
        }
        sink.close();
        playing.store(false, Ordering::Release);
        let _ = weak.upgrade_in_event_loop(|ui| ui.global::<WakeState>().set_playing(false));
    });
}

// --------------------------------------------------------------------- test

fn stop_test(ui: &AppWindow) {
    with(|p| p.test = None);
    ui.global::<WakeState>().set_testing(false);
}

fn set_test(ui: &AppWindow, on: bool) {
    let state = ui.global::<WakeState>();
    if !on {
        stop_test(ui);
        return;
    }
    let Some(target) = with(|p| p.selected().filter(|s| s.editable).cloned()).flatten() else {
        return;
    };
    if with(|p| p.demo).unwrap_or(false) {
        return;
    }
    let assistants = with(|p| p.wake.enabled && assistant_choice(&p.phrases, &p.wake).is_some_and(|i| p.phrases[i].id == target.id))
        .unwrap_or(false);
    let id = target.id.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let weak = ui.as_weak();
    let send = move |m: TestMsg| {
        let _ = weak.upgrade_in_event_loop(move |ui| on_test_msg(&ui, m));
    };
    let thread = std::thread::Builder::new()
        .name("wakeword-test".into())
        .spawn(move || {
            let run = || -> Result<(), RtError> {
                let mut c = Client::connect()?;
                c.hello(emberwick_core::app::RUNTIME_CLIENT_NAME)?;
                // Asks for consent the first time: a test is told about detections too.
                let r = c.call(method::WAKEWORD_SUBSCRIBE, json!({ "id": id, "test": true }))?;
                send(TestMsg::Started(
                    r["threshold"].as_f64().unwrap_or(0.5) as f32
                ));
                while !flag.load(Ordering::Acquire) {
                    let n = c.wait_notification()?;
                    let p = &n.params;
                    let f = |k: &str| p[k].as_f64().unwrap_or(0.0) as f32;
                    match n.method.as_str() {
                        method::WAKEWORD_SCORE => send(TestMsg::Score {
                            confidence: f("confidence"),
                            level: f("level"),
                            gate: p["gate"] == true,
                        }),
                        method::WAKEWORD_DETECTED => send(TestMsg::Detected(f("confidence"))),
                        method::WAKEWORD_STATE => send(TestMsg::State(state_text(p))),
                        _ => {}
                    }
                }
                Ok(())
            };
            if let Err(e) = run()
                && !flag.load(Ordering::Acquire)
            {
                let text = match &e {
                    RtError::Rpc { code: c, .. }
                        if matches!(*c, code::CONSENT_DENIED | code::CONSENT_TIMEOUT | code::CONSENT_UNAVAILABLE | code::BUSY) =>
                    {
                        if *c == code::CONSENT_DENIED {
                            tr!(
                                "Abgelehnt: Ohne deine Zustimmung kann diese App das Weckwort nicht testen.",
                                "Declined: without your consent this app can't test the wake word."
                            )
                            .to_string()
                        } else {
                            consent_error_text(&e, "").0
                        }
                    }
                    _ => error_text(&e),
                };
                send(TestMsg::Failed(text));
            }
        });
    match thread {
        Ok(t) => {
            let asks = !target.notify;
            with(|p| {
                p.test = Some(Test {
                    stop,
                    thread: Some(t),
                })
            });
            state.set_testing(true);
            state.set_score(0.0);
            state.set_test_level(0.0);
            state.set_detected(false);
            state.set_test_text(
                if asks {
                    tr!(
                        "Die {runtime}-Verwaltung fragt dich, ob diese App erfahren darf, wann du „{name}“ sagst. Antworte dort.",
                        "The {runtime} manager asks you whether this app may be told when you say \"{name}\". Answer there.",
                        runtime = RUNTIME_DISPLAY_NAME,
                        name = target.name
                    )
                } else {
                    tr!("Verbinde …", "Connecting …").to_string()
                }
                .into(),
            );
            if asks {
                with(|p| p.test_asked = Some((target.id.clone(), assistants)));
            }
        }
        Err(e) => warn!("Weckwort-Test startet nicht: {e}"),
    }
}

enum TestMsg {
    Started(f32),
    Score {
        confidence: f32,
        level: f32,
        gate: bool,
    },
    Detected(f32),
    State(String),
    Failed(String),
}


/// A `wakeword.state` notification for people.
fn state_text(p: &Value) -> String {
    let reason = p["reason"].as_str().unwrap_or_default();
    match (p["state"].as_str().unwrap_or_default(), reason) {
        ("listening", _) => tr!(
            "Hört zu. Sag jetzt die Phrase.",
            "Listening. Say the phrase now."
        )
        .into(),
        ("paused", "locked") => tr!(
            "Pausiert: Der Bildschirm ist gesperrt.",
            "Paused: the screen is locked."
        )
        .into(),
        ("paused", "screen_off") => tr!(
            "Pausiert: Der Bildschirm ist aus.",
            "Paused: the screen is off."
        )
        .into(),
        ("paused", "microphone_busy") => tr!(
            "Pausiert: Ein anderes Programm nutzt gerade das Mikrofon.",
            "Paused: another program is using the microphone."
        )
        .into(),
        ("paused", "battery") => {
            tr!("Pausiert: Akkubetrieb.", "Paused: running on battery.").into()
        }
        ("paused", _) => tr!(
            "Pausiert, solange der Assistent offen ist.",
            "Paused while the assistant is open."
        )
        .into(),
        _ => p["message"]
            .as_str()
            .map(str::to_string)
            .unwrap_or_else(|| tr!("Hört gerade nicht zu.", "Not listening right now.").into()),
    }
}

fn on_test_msg(ui: &AppWindow, m: TestMsg) {
    let state = ui.global::<WakeState>();
    if !state.get_testing() {
        return;
    }
    let detected_until = with(|p| p.detected_until).flatten();
    let showing_hit = detected_until.is_some_and(|t| Instant::now() < t);
    match m {
        TestMsg::Started(threshold) => {
            // The user just agreed: the phrase is shared with this app now, and a
            // subscription of the assistant that gave up for lack of it may start.
            if let Some((id, assistants)) = with(|p| p.test_asked.take()).flatten() {
                with(|p| {
                    if let Some(x) = p.phrases.iter_mut().find(|x| x.id == id) {
                        x.notify = true;
                    }
                });
                if assistants {
                    nudge_daemon();
                }
                show(ui);
            }
            state.set_threshold(threshold);
            state.set_test_text(
                tr!(
                    "Hört zu. Sag jetzt die Phrase.",
                    "Listening. Say the phrase now."
                )
                .into(),
            );
        }
        TestMsg::Score {
            confidence,
            level,
            gate,
        } => {
            state.set_score(confidence);
            state.set_test_level(level);
            if !showing_hit {
                state.set_detected(false);
                state.set_test_text(
                    if gate {
                        tr!(
                            "Sprache erkannt, vergleiche …",
                            "Speech detected, comparing …"
                        )
                    } else {
                        tr!(
                            "Hört zu. Sag jetzt die Phrase.",
                            "Listening. Say the phrase now."
                        )
                    }
                    .into(),
                );
            }
        }
        // It fires as soon as the similarity crosses the mark; the bar keeps showing
        // how it goes on rising until the end of the word.
        TestMsg::Detected(confidence) => {
            with(|p| p.detected_until = Some(Instant::now() + Duration::from_millis(1500)));
            state.set_detected(true);
            state.set_score(confidence);
            state.set_test_text(
                tr!(
                    "Erkannt. Im Alltag reagieren jetzt die Programme, die auf dieses Weckwort hören.",
                    "Detected. Normally the programs listening for this wake word respond now."
                )
                .into(),
            );
        }
        TestMsg::State(text) => state.set_test_text(text.into()),
        TestMsg::Failed(text) => {
            with(|p| {
                p.test = None;
                p.test_asked = None;
            });
            state.set_testing(false);
            status(ui, &text, Severity::Error);
        }
    }
}

// --------------------------------------------------------------------- demo

/// `--wake-demo`: three phrases, one of them recorded with another program, and three
/// takes of a new phrase that sounds like one of them. For snapshots; nothing is saved.
mod demo {
    use super::*;

    pub struct Demo;

    fn phrases() -> Value {
        json!({ "phrases": [
            {
                "id": "3f2a91c0", "phrase": "Hey Pilo", "editable": true,
                "consents": { "notify": true, "audio": true },
                "details": { "sensitivity": "normal", "threshold": 0.5, "takes": 3 },
            },
            {
                "id": "7b03e5d4", "phrase": "Computer", "editable": true,
                "consents": { "notify": false, "audio": false },
                "details": { "sensitivity": "strict", "threshold": 0.6, "takes": 3 },
            },
            {
                "id": "c81d22af", "phrase": "Hallo Notizbuch", "editable": false,
                "consents": { "notify": false, "audio": false },
            },
        ]})
    }

    impl Rt for Demo {
        fn call(&mut self, method: &str, params: Value) -> Result<Value, RtError> {
            Ok(match method {
                method::WAKEWORD_PHRASES => phrases(),
                method::WAKEWORD_STATS => json!({
                    "phrase": params["id"],
                    "detections": 9,
                    "false_triggers": 2,
                    "days": [
                        { "date": "2026-12-23", "detections": 4, "false_triggers": 1 },
                        { "date": "2026-12-22", "detections": 3, "false_triggers": 0 },
                        { "date": "2026-12-20", "detections": 2, "false_triggers": 1 },
                    ],
                }),
                _ => json!({}),
            })
        }
    }

    pub fn wake() -> WakeWord {
        WakeWord {
            enabled: true,
            phrase_id: "3f2a91c0".into(),
            phrase: "Hey Pilo".into(),
            only_on_ac: false,
        }
    }

    pub fn fill(ui: &AppWindow) {
        with(|p| {
            p.phrases = parse_phrases(&phrases());
            p.loaded = true;
            p.selected = Some("3f2a91c0".into());
            p.new_text = "Hey Kilo".into();
            p.pcm = std::array::from_fn(|_| Some(Vec::new()));
            for (i, secs) in ["0.8", "0.7", "0.9"].iter().enumerate() {
                p.takes.set_row_data(
                    i,
                    WakeTake {
                        state: GOOD,
                        text: tr!("Gut ({s} s Sprache)", "Good ({s} s of speech)", s = secs).into(),
                    },
                );
            }
        });
        ui.global::<WakeState>().set_similar(
            tr!(
                "Klingt ähnlich wie „Hey Pilo“. Beide werden getrennt erkannt: Sagst du das eine, kann das andere mit auslösen. Eine deutlicher andere Phrase ist sicherer.",
                "Sounds similar to \"Hey Pilo\". Each is listened for on its own: saying one may also trigger the other. A clearly different phrase is safer."
            )
            .into(),
        );
        load_stats(ui);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phrase(id: &str, name: &str, notify: bool, audio: bool) -> Phrase {
        Phrase {
            id: id.into(),
            name: name.into(),
            editable: true,
            sensitivity: Some(WakeSensitivity::Normal),
            takes: 3,
            notify,
            audio,
        }
    }

    fn wake(enabled: bool, id: &str, text: &str) -> WakeWord {
        WakeWord {
            enabled,
            phrase_id: id.into(),
            phrase: text.into(),
            only_on_ac: false,
        }
    }

    #[test]
    fn the_runtime_list_is_read_with_consents_and_details() {
        let list = parse_phrases(&json!({ "phrases": [
            { "id": "a", "phrase": "Hey Pilo", "editable": true,
              "consents": { "notify": true, "audio": false },
              "details": { "sensitivity": "strict", "takes": 3 } },
            { "id": "b", "phrase": "Computer", "editable": false,
              "consents": { "notify": false, "audio": false } },
            { "phrase": "without id" },
        ]}));
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].sensitivity, Some(WakeSensitivity::Strict));
        assert!(list[0].notify && !list[0].audio && list[0].editable);
        assert!(!list[1].editable && list[1].sensitivity.is_none());
    }

    #[test]
    fn the_assistant_finds_its_phrase_by_id_or_by_old_text() {
        let list = [phrase("a", "Hey Pilo", true, true), phrase("b", "Hey Jarvis", false, false)];
        assert_eq!(assistant_choice(&list, &wake(true, "b", "")), Some(1));
        // Settings from before phrases had ids name only the text.
        assert_eq!(assistant_choice(&list, &wake(true, "", " hey  JARVIS")), Some(1));
        assert_eq!(assistant_choice(&list, &wake(true, "gone", "Hey Pilo")), None);
        assert_eq!(assistant_choice(&list, &wake(true, "", "")), None);
    }

    #[test]
    fn the_switch_shows_on_only_with_consent() {
        let list = [phrase("a", "Hey Pilo", true, true), phrase("b", "Hey Jarvis", false, false)];
        let (on, choice, note) = assistant_view(&list, true, &wake(true, "a", ""), None, None);
        assert!(on && choice == Some(0) && note == AssistantNote::None);

        // Migrated: switched on, but nothing shared yet.
        let (on, choice, note) = assistant_view(&list, true, &wake(true, "", "Hey Jarvis"), None, None);
        assert!(!on && choice == Some(1));
        assert_eq!(note, AssistantNote::NotShared("Hey Jarvis".into()));

        // Deleted meanwhile.
        let (on, _, note) = assistant_view(&list, true, &wake(true, "zzz", "Hey Kilo"), None, None);
        assert!(!on);
        assert_eq!(note, AssistantNote::NotShared("Hey Kilo".into()));

        // Until the list is there, the settings speak.
        let (on, _, note) = assistant_view(&[], false, &wake(true, "a", ""), None, None);
        assert!(on && note == AssistantNote::None);

        let audio_refused = [phrase("a", "Hey Pilo", true, false)];
        let (on, _, note) = assistant_view(&audio_refused, true, &wake(true, "a", ""), None, None);
        assert!(on && note == AssistantNote::NoAudio);

        let (_, _, note) = assistant_view(&list, true, &wake(false, "a", ""), Some("Hey Pilo"), None);
        assert_eq!(note, AssistantNote::Asking("Hey Pilo".into()));
    }

    #[test]
    fn every_note_has_a_text_in_both_languages() {
        use emberwick_core::i18n::{self, Lang};
        for lang in [Lang::De, Lang::En] {
            let _l = i18n::scoped(lang);
            for note in [
                AssistantNote::Asking("Hey Pilo".into()),
                AssistantNote::NotShared("Hey Pilo".into()),
                AssistantNote::NoAudio,
            ] {
                let (text, _) = note_text(&note);
                assert!(!text.is_empty());
            }
            let (denied, _) = consent_error_text(
                &RtError::Rpc {
                    code: code::CONSENT_DENIED,
                    message: String::new(),
                    data: None,
                },
                "Hey Pilo",
            );
            assert!(denied.contains("Hey Pilo"));
        }
        assert_eq!(note_text(&AssistantNote::None).0, "");
    }

    #[test]
    fn the_takes_go_to_the_phrase_recorded_again_or_to_the_new_text() {
        let mut page = Page {
            demo: true,
            phrases: vec![phrase("a", "Hey Pilo", true, true)],
            loaded: true,
            selected: Some("a".into()),
            rerecord: false,
            new_text: "Hallo Rechner".into(),
            wake: WakeWord::default(),
            asking: None,
            failed: None,
            test_asked: None,
            pcm: Default::default(),
            takes: Rc::new(VecModel::default()),
            recording: None,
            test: None,
            ticker: Timer::default(),
            playing: Arc::new(AtomicBool::new(false)),
            detected_until: None,
        };
        assert_eq!(page.target(), json!({ "phrase": "Hallo Rechner" }));
        page.rerecord = true;
        assert_eq!(page.target(), json!({ "id": "a" }));
        assert_eq!(page.phrase_text(), "Hey Pilo");
        // Only what this app may change is recorded again.
        page.phrases[0].editable = false;
        assert_eq!(page.target(), json!({ "phrase": "Hallo Rechner" }));
        page.new_text.clear();
        assert_eq!(page.target(), json!({ "phrase": "?" }));
    }

    #[test]
    fn sensitivities_map_both_ways() {
        for (i, s) in WakeSensitivity::ALL.iter().enumerate() {
            assert_eq!(sensitivity_index(*s), i as i32);
            assert_eq!(sensitivity_of(i as i32), *s);
            assert_eq!(sensitivity_named(s.as_str()), Some(*s));
        }
        assert_eq!(sensitivity_of(-1), WakeSensitivity::Normal);
    }
}
