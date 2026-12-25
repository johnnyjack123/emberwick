//! The assistant's wake word: the Weckwort page (which of the user's wake words opens the
//! assistant, the switch that asks for consent, only on mains power, the state with the
//! microphone, and what the assistant may do) and its summary on the Assistent page
//! (`docs/ui-plan.md`, 4.3.1).
//!
//! The phrases live in the runtime and belong to the user, not to this app. Recording,
//! testing, the statistics and revoking are in the runtime's window, which this page
//! links to (`--page wakeword --record`, `--page programme`). The assistant uses a phrase
//! like any other program: switching it on asks the user, through the runtime manager,
//! for both consents (`wakeword.request`: being told and the audio after it) for this
//! program; the background process then subscribes without asking. The same identity
//! (name and program folder) is used for shared folders.

use std::cell::RefCell;
use std::time::Duration;

use emberwick_core::app::{DISPLAY_NAME, RUNTIME_DISPLAY_NAME};
use emberwick_core::config::{Config, WakeWord};
use emberwick_core::ipc::{self, Command};
use emberwick_core::privacy::{self, Subject};
use emberwick_core::{info, tr, warn};
use emberwick_runtime_client::protocol::{code, method};
use emberwick_runtime_client::wakeword::{self as phrase, MicAccess};
use emberwick_runtime_client::{Client, Error as RtError};
use serde_json::{Value, json};
use slint::{ComponentHandle, ModelRc, SharedString, Timer, VecModel};

use crate::ui::{self, Severity};
use crate::{AppWindow, WakeState};

/// The runtime's window: the form for a new wake word, and the programs with what each
/// may do (where consents are revoked).
const MANAGER_RECORD: &str = "--page wakeword --record";
const MANAGER_PROGRAMS: &str = "--page programme";

// Tones of the state and microphone lines, as ui/wake_state.slint reads them.
const NEUTRAL: i32 = 0;
const GOOD: i32 = 1;
const CAUTION: i32 = 2;
const CRITICAL: i32 = 3;

/// One of the user's wake words as `wakeword.phrases` describes it to this app.
#[derive(Clone, Debug, PartialEq)]
struct Phrase {
    id: String,
    name: String,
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
            Some(Phrase {
                id: p["id"].as_str()?.to_string(),
                name: p["phrase"].as_str().unwrap_or_default().to_string(),
                notify: p["consents"]["notify"] == true,
                audio: p["consents"]["audio"] == true,
            })
        })
        .collect()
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

/// Why the last attempt to switch the wake word on did not.
#[derive(Clone, Debug, PartialEq)]
enum Failure {
    /// The user declined in the runtime's window.
    Declined(String),
    /// Windows blocks the microphone: asking would not help.
    Microphone(String),
    /// No answer, no window, a busy runtime …
    Other(String, Severity),
}

/// What the button of the state line does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    None = 0,
    AskAgain = 1,
    MicrophoneSettings = 2,
}

/// Everything the state of the assistant's wake word follows from.
struct Facts<'a> {
    phrases: &'a [Phrase],
    loaded: bool,
    wake: &'a WakeWord,
    /// A consent request runs: the phrase's name.
    asking: Option<&'a str>,
    failed: Option<&'a Failure>,
    mic: Option<&'a MicAccess>,
    /// `modules.wakeword.listening` of `runtime.status`.
    listening: Option<&'a Value>,
}

/// The page's switch, choice and state line (4.3.1, 6.1, 6.2).
#[derive(Clone, Debug, PartialEq)]
struct View {
    switch: bool,
    choice: Option<usize>,
    state: String,
    tone: i32,
    help: String,
    action: Action,
}

impl View {
    fn new(switch: bool, choice: Option<usize>, state: impl Into<String>, tone: i32) -> View {
        View {
            switch,
            choice,
            state: state.into(),
            tone,
            help: String::new(),
            action: Action::None,
        }
    }

    fn help(mut self, help: impl Into<String>) -> View {
        self.help = help.into();
        self
    }

    fn action(mut self, action: Action) -> View {
        self.action = action;
        self
    }
}

/// Why the wake word is paused, from `wakeword.state`.
fn pause_reason(reason: &str) -> &'static str {
    match reason {
        "locked" => tr!("Bildschirm gesperrt", "Screen locked"),
        "screen_off" => tr!("Bildschirm aus", "Screen off"),
        "microphone_busy" => tr!(
            "Mikrofon wird von einem anderen Programm genutzt",
            "Microphone in use by another program"
        ),
        "battery" => tr!("Akkubetrieb", "On battery"),
        _ => tr!("Von einem Programm angehalten", "Paused by a program"),
    }
}

fn microphone_blocked(why: &str, switch: bool, choice: Option<usize>) -> View {
    View::new(
        switch,
        choice,
        tr!("Mikrofon von Windows gesperrt", "Microphone blocked by Windows"),
        CAUTION,
    )
    .help(why)
    .action(Action::MicrophoneSettings)
}

/// The state of the assistant's wake word, the first that applies.
fn view(f: &Facts) -> View {
    let choice = assistant_choice(f.phrases, f.wake);
    let chosen = choice.map(|i| &f.phrases[i]);
    let name = chosen.map_or(f.wake.phrase.as_str(), |p| p.name.as_str());
    if let Some(asking) = f.asking {
        // The switch stays on and locked until the answer is there.
        return View::new(
            true,
            choice,
            tr!(
                "Wartet auf deine Antwort im Fenster von {runtime} …",
                "Waiting for your answer in the {runtime} window…",
                runtime = RUNTIME_DISPLAY_NAME
            ),
            NEUTRAL,
        )
        .help(tr!(
            "Es fragt, ob der Assistent erfahren darf, wann du „{name}“ sagst, und ob er hören darf, was du direkt danach sagst.",
            "It asks whether the assistant may be told when you say \"{name}\", and whether it may hear what you say right after.",
            name = asking
        ));
    }
    match f.failed {
        Some(Failure::Declined(name)) => {
            return View::new(false, choice, tr!("Nicht freigegeben", "Not allowed"), CAUTION)
                .help(tr!(
                    "Du hast abgelehnt: Der Assistent hört nicht auf „{name}“.",
                    "You declined: the assistant won't listen for \"{name}\".",
                    name = name
                ))
                .action(Action::AskAgain);
        }
        Some(Failure::Microphone(why)) => return microphone_blocked(why, false, choice),
        Some(Failure::Other(text, severity)) => {
            let tone = if *severity == Severity::Error { CRITICAL } else { CAUTION };
            return View::new(false, choice, tr!("Nicht eingeschaltet", "Not turned on"), tone)
                .help(text.as_str())
                .action(Action::AskAgain);
        }
        None => {}
    }
    if !f.wake.enabled {
        return View::new(false, choice, tr!("Ausgeschaltet", "Turned off"), NEUTRAL).help(tr!(
            "Der Assistent öffnet sich nicht mit dem Weckwort.",
            "The assistant doesn't open with the wake word."
        ));
    }
    if let Some(MicAccess::Blocked(why)) = f.mic {
        return microphone_blocked(why, true, choice);
    }
    if f.loaded {
        match chosen {
            None => {
                return View::new(
                    true,
                    None,
                    tr!("Eingeschaltet, aber nicht freigegeben", "On, but not allowed"),
                    CAUTION,
                )
                .help(tr!(
                    "Das Weckwort „{name}“ gibt es nicht mehr. Wähle oben eines deiner Weckwörter.",
                    "The wake word \"{name}\" is gone. Choose one of your wake words above.",
                    name = name
                ));
            }
            Some(p) if !p.notify => {
                return View::new(
                    true,
                    choice,
                    tr!("Eingeschaltet, aber nicht freigegeben", "On, but not allowed"),
                    CAUTION,
                )
                .help(tr!(
                    "Der Assistent darf nicht erfahren, wann du „{name}“ sagst: Die Freigabe fehlt oder wurde in {runtime} widerrufen.",
                    "The assistant may not be told when you say \"{name}\": it was never allowed or was revoked in {runtime}.",
                    name = name,
                    runtime = RUNTIME_DISPLAY_NAME
                ))
                .action(Action::AskAgain);
            }
            Some(_) => {}
        }
    }
    let no_audio = chosen.is_some_and(|p| p.notify && !p.audio);
    let l = f.listening.unwrap_or(&Value::Null);
    match l["state"].as_str() {
        Some("listening") => {
            let help = if no_audio {
                tr!(
                    "Der Assistent darf nicht hören, was du direkt nach dem Weckwort sagst. Er öffnet sich trotzdem; warte dann kurz, bis er zuhört, bevor du sprichst.",
                    "The assistant may not hear what you say right after the wake word. It opens anyway; wait a moment until it listens before you speak."
                )
                .to_string()
            } else {
                tr!(
                    "Sag „{name}“, und der Assistent öffnet sich.",
                    "Say \"{name}\" and the assistant opens.",
                    name = name
                )
            };
            View::new(true, choice, tr!("Hört zu", "Listening"), GOOD).help(help)
        }
        Some("paused") => View::new(
            true,
            choice,
            tr!(
                "Pausiert: {why}",
                "Paused: {why}",
                why = pause_reason(l["reason"].as_str().unwrap_or_default())
            ),
            NEUTRAL,
        ),
        Some("error") => View::new(true, choice, tr!("Hört nicht zu", "Not listening"), CRITICAL)
            .help(l["message"].as_str().unwrap_or_default()),
        // The background process subscribes once it runs (and, if so set, on mains power).
        _ => View::new(true, choice, tr!("Eingeschaltet", "On"), NEUTRAL).help(if f.wake.only_on_ac {
            tr!(
                "Hört zu, sobald {app} im Hintergrund läuft und der Rechner am Netzteil ist.",
                "Listens once {app} runs in the background and the PC is plugged in.",
                app = DISPLAY_NAME
            )
        } else {
            tr!(
                "Hört zu, sobald {app} im Hintergrund läuft.",
                "Listens once {app} runs in the background.",
                app = DISPLAY_NAME
            )
        }),
    }
}

/// The microphone line: state, tone, what it means, and whether the settings button
/// shows. Empty while unknown.
fn microphone_row(mic: Option<&MicAccess>) -> (String, i32, String, bool) {
    match mic {
        None => (String::new(), NEUTRAL, String::new(), false),
        Some(MicAccess::Allowed) => (
            tr!("Von Windows erlaubt", "Allowed by Windows").into(),
            GOOD,
            tr!(
                "Solange der Assistent auf das Weckwort hört, ist das Mikrofon offen und Windows zeigt sein Symbol in der Taskleiste. Zugehört wird nur bei entsperrtem Bildschirm.",
                "While the assistant listens for the wake word, the microphone is open and Windows shows its icon in the taskbar. It only listens while the screen is unlocked."
            )
            .into(),
            false,
        ),
        Some(MicAccess::Ask) => (
            tr!("Windows fragt beim ersten Mal", "Windows asks the first time").into(),
            NEUTRAL,
            tr!(
                "Hört der Assistent zum ersten Mal zu, fragt Windows, ob {app} das Mikrofon nutzen darf.",
                "When the assistant listens for the first time, Windows asks whether {app} may use the microphone.",
                app = DISPLAY_NAME
            ),
            false,
        ),
        Some(MicAccess::Blocked(why)) => (tr!("Gesperrt", "Blocked").into(), CAUTION, why.clone(), true),
    }
}

/// "Erfährt vom Weckwort ✓ · Hört danach zu ✓"; empty without a phrase.
fn consents_text(p: Option<&Phrase>) -> String {
    let Some(p) = p else { return String::new() };
    let mark = |on: bool| if on { "✓" } else { "✗" };
    tr!(
        "Erfährt vom Weckwort {notify} · Hört danach zu {audio}",
        "Told about the wake word {notify} · Hears what follows {audio}",
        notify = mark(p.notify),
        audio = mark(p.audio)
    )
}

/// The Assistent page's line: the state with the phrase, or that there is none yet.
fn summary(v: &View, p: Option<&Phrase>, any: bool) -> String {
    match p {
        Some(p) if v.switch => format!("{} · „{}“", v.state, p.name),
        _ if !any => tr!("Noch kein Weckwort", "No wake word yet").into(),
        _ => v.state.clone(),
    }
}

/// The microphone as the runtime reports it for the wake word, else as this program
/// reads the switches of the background process (the runtime runs as `emberwick.exe`).
fn microphone_of(status: Option<&Value>, demo: bool) -> Option<MicAccess> {
    status
        .and_then(|s| phrase::microphone(&s["modules"]["wakeword"]["listening"]))
        .or_else(|| (!demo).then(|| privacy::microphone_for(&Subject::emberwick()).into()))
}

struct Page {
    /// `--wake-demo`: synthetic phrases, no runtime, nothing saved.
    demo: bool,
    phrases: Vec<Phrase>,
    loaded: bool,
    /// The ids of the last list, to choose a phrase recorded meanwhile in the runtime's
    /// window; `None` before the first.
    seen: Option<Vec<String>>,
    /// The assistant's wake word settings as saved.
    wake: WakeWord,
    asking: Option<String>,
    failed: Option<Failure>,
    mic: Option<MicAccess>,
    /// `runtime.status`, `modules.wakeword.listening`.
    listening: Option<Value>,
    refresh_timer: Timer,
}

thread_local! {
    static STATE: RefCell<Option<Page>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Page) -> R) -> Option<R> {
    STATE.with(|p| p.borrow_mut().as_mut().map(f))
}

pub fn init(ui: &AppWindow, config: &Config, demo: bool) {
    let state = ui.global::<WakeState>();
    STATE.with(|p| {
        *p.borrow_mut() = Some(Page {
            demo,
            phrases: Vec::new(),
            loaded: false,
            seen: None,
            wake: if demo { demo::wake() } else { config.wakeword.clone() },
            asking: None,
            failed: None,
            mic: None,
            listening: None,
            refresh_timer: Timer::default(),
        })
    });
    if demo {
        demo::fill();
    }
    show(ui);

    let w = ui.as_weak();
    state.on_toggled(move |on| set_enabled(&w.unwrap(), on));
    let w = ui.as_weak();
    state.on_assistant_phrase_chosen(move |i| choose_for_assistant(&w.unwrap(), i));
    let w = ui.as_weak();
    state.on_ac_toggled(move |on| save(&w.unwrap(), move |c| c.wakeword.only_on_ac = on));
    let w = ui.as_weak();
    state.on_state_action_clicked(move || {
        let ui = w.unwrap();
        match with(|p| view_of(p).action).unwrap_or(Action::None) {
            Action::AskAgain => set_enabled(&ui, true),
            Action::MicrophoneSettings => open_microphone_settings(&ui),
            Action::None => {}
        }
    });
    let w = ui.as_weak();
    state.on_open_microphone_settings(move || open_microphone_settings(&w.unwrap()));
    let w = ui.as_weak();
    state.on_record_new(move || open_manager(&w.unwrap(), MANAGER_RECORD));
    let w = ui.as_weak();
    state.on_open_programs(move || open_manager(&w.unwrap(), MANAGER_PROGRAMS));
    let w = ui.as_weak();
    state.on_open_wake_page(move || {
        let ui = w.unwrap();
        ui.global::<crate::AppState>().set_page(crate::page::WAKEWORD);
        crate::page_changed(&ui, crate::page::WAKEWORD);
    });
    let w = ui.as_weak();
    state.on_dismiss_status(move || status(&w.unwrap(), "", Severity::Info));
}

fn view_of(p: &Page) -> View {
    view(&Facts {
        phrases: &p.phrases,
        loaded: p.loaded,
        wake: &p.wake,
        asking: p.asking.as_deref(),
        failed: p.failed.as_ref(),
        mic: p.mic.as_ref(),
        listening: p.listening.as_ref(),
    })
}

/// Everything both pages show that follows from the page state.
fn show(ui: &AppWindow) {
    let state = ui.global::<WakeState>();
    with(|p| {
        let v = view_of(p);
        let chosen = v.choice.map(|i| &p.phrases[i]);
        let names: Vec<SharedString> = p.phrases.iter().map(|x| x.name.as_str().into()).collect();
        state.set_phrase_names(ModelRc::new(VecModel::from(names)));
        state.set_loaded(p.loaded);
        state.set_enabled(v.switch);
        state.set_asking(p.asking.is_some());
        state.set_assistant_phrase(v.choice.map_or(-1, |i| i as i32));
        state.set_only_on_ac(p.wake.only_on_ac);
        state.set_state(v.state.as_str().into());
        state.set_state_tone(v.tone);
        state.set_state_help(v.help.as_str().into());
        state.set_state_action(v.action as i32);
        let (mic, tone, help, blocked) = microphone_row(p.mic.as_ref());
        state.set_mic(mic.into());
        state.set_mic_tone(tone);
        state.set_mic_help(help.into());
        state.set_mic_blocked(blocked);
        state.set_consents(consents_text(chosen).into());
        state.set_summary(summary(&v, chosen, !p.phrases.is_empty()).into());
    });
}

fn status(ui: &AppWindow, text: &str, severity: Severity) {
    let state = ui.global::<WakeState>();
    state.set_status(text.into());
    state.set_status_severity(severity as i32);
}

/// The Weckwort page or the Assistent page is shown, or the window got the focus back
/// on one of them (perhaps after recording in the runtime's window): read again.
pub fn page_shown(ui: &AppWindow) {
    refresh(ui);
}

/// The window got the focus back: the user may have recorded or revoked in the runtime's
/// window.
pub fn refocused(ui: &AppWindow, page: i32) {
    if matches!(page, crate::page::WAKEWORD | crate::page::ASSISTANT) {
        refresh(ui);
    }
}

/// The Sprache page shows the microphone line too: as this program reads the switches of
/// the background process, without starting the runtime.
pub fn microphone_shown(ui: &AppWindow) {
    with(|p| {
        if !p.demo {
            p.mic = microphone_of(None, false);
        }
    });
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
            "{message} Die Modelle lädst du in {runtime} unter „Modelle“ herunter.",
            "{message} Download the models in {runtime} under \"Models\".",
            message = message,
            runtime = RUNTIME_DISPLAY_NAME
        ),
        RtError::Rpc { message, .. } => message.clone(),
        other => other.to_string(),
    }
}

/// A failed consent request, for people.
fn consent_failure(e: &RtError, name: &str) -> Failure {
    let RtError::Rpc { code: c, .. } = e else {
        return Failure::Other(error_text(e), Severity::Error);
    };
    match *c {
        code::CONSENT_DENIED => Failure::Declined(name.to_string()),
        code::CONSENT_TIMEOUT => Failure::Other(
            tr!(
                "Auf die Rückfrage kam keine Antwort. Bitte noch einmal versuchen.",
                "The request for permission wasn't answered. Please try again."
            )
            .into(),
            Severity::Warning,
        ),
        // The setup installs the manager; this is left for a broken or partial install.
        code::CONSENT_UNAVAILABLE => Failure::Other(
            tr!(
                "{runtime} ließ sich nicht starten. Es fragt dich, ob {app} auf ein Weckwort hören darf. Fehlt es, installiere {app} bitte neu.",
                "{runtime} couldn't be started. It asks you whether {app} may listen for a wake word. If it's missing, please reinstall {app}.",
                runtime = RUNTIME_DISPLAY_NAME,
                app = DISPLAY_NAME
            ),
            Severity::Error,
        ),
        code::BUSY => Failure::Other(
            tr!(
                "Gerade warten zu viele Rückfragen. Bitte gleich noch einmal versuchen.",
                "Too many requests are waiting right now. Please try again in a moment."
            )
            .into(),
            Severity::Warning,
        ),
        _ => Failure::Other(error_text(e), Severity::Error),
    }
}

/// The phrases this app may choose from and the state of the wake word.
fn refresh(ui: &AppWindow) {
    let demo = with(|p| p.demo).unwrap_or(false);
    with_runtime(
        ui,
        move |rt| {
            let phrases = rt.call(method::WAKEWORD_PHRASES, json!({}))?;
            // An older runtime without the state still lists the phrases.
            let status = rt.call(method::STATUS, json!({})).ok();
            let mic = microphone_of(status.as_ref(), demo);
            Ok((phrases, status, mic))
        },
        move |ui, r| match r {
            Ok((v, status, mic)) => {
                let list = parse_phrases(&v);
                status_clear(ui);
                let newest = with(|p| {
                    let newest = recorded_meanwhile(p.seen.as_deref(), &list);
                    p.seen = Some(list.iter().map(|x| x.id.clone()).collect());
                    p.phrases = list;
                    p.loaded = true;
                    p.mic = mic;
                    p.listening = status.map(|s| s["modules"]["wakeword"]["listening"].clone());
                    settle(p);
                    newest.filter(|_| !view_of(p).switch)
                })
                .flatten();
                show(ui);
                // Recorded in the runtime's window just now, while the assistant doesn't
                // listen: most likely the one the user wants for it.
                if let Some(new) = newest {
                    info!("Weckwort „{}“ neu aufgenommen: für den Assistenten vorgewählt", new.name);
                    save(ui, move |c| {
                        c.wakeword.phrase_id = new.id;
                        c.wakeword.phrase = new.name;
                    });
                }
            }
            Err(e) => {
                warn!("Weckwort-Seite: Laufzeit nicht erreichbar: {e}");
                with(|p| {
                    p.mic = microphone_of(None, p.demo);
                    settle(p);
                });
                show(ui);
                status(ui, &error_text(&e), Severity::Error);
            }
        },
    );
}

/// A failure the user has since fixed elsewhere (in the Windows settings, in the
/// runtime's window) no longer shows.
fn settle(p: &mut Page) {
    let fixed = match &p.failed {
        Some(Failure::Microphone(_)) => !matches!(p.mic, Some(MicAccess::Blocked(_))),
        Some(Failure::Declined(_)) => {
            assistant_choice(&p.phrases, &p.wake).is_some_and(|i| p.phrases[i].notify)
        }
        _ => false,
    };
    if fixed {
        p.failed = None;
    }
}

fn status_clear(ui: &AppWindow) {
    if ui.global::<WakeState>().get_status_severity() == Severity::Error as i32 {
        status(ui, "", Severity::Info);
    }
}

/// The phrase that came since the last list, the newest if several did.
fn recorded_meanwhile(seen: Option<&[String]>, list: &[Phrase]) -> Option<Phrase> {
    let seen = seen?;
    list.iter().rev().find(|p| !seen.contains(&p.id)).cloned()
}

/// After a change the background process subscribes anew; its state follows a little later.
fn refresh_soon(ui: &AppWindow) {
    let weak = ui.as_weak();
    with(|p| {
        p.refresh_timer.start(slint::TimerMode::SingleShot, Duration::from_millis(1500), move || {
            if let Some(ui) = weak.upgrade() {
                refresh(&ui);
            }
        })
    });
}

fn open_manager(ui: &AppWindow, args: &str) {
    if with(|p| p.demo).unwrap_or(false) {
        ui::toast(ui, tr!("Demo: Es wird nichts geöffnet.", "Demo: nothing is opened."), Severity::Info);
        return;
    }
    crate::info::open_runtime_manager(ui, args);
}

fn open_microphone_settings(ui: &AppWindow) {
    if with(|p| p.demo).unwrap_or(false) {
        ui::toast(ui, tr!("Demo: Es wird nichts geöffnet.", "Demo: nothing is opened."), Severity::Info);
        return;
    }
    if !emberwick_ui::clipboard::open_microphone_settings() {
        ui::toast(
            ui,
            tr!(
                "Die Windows-Einstellungen lassen sich nicht öffnen. Du findest es unter Datenschutz und Sicherheit › Mikrofon.",
                "Can't open Windows Settings. You'll find it under Privacy & security › Microphone."
            ),
            Severity::Warning,
        );
    }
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
    refresh_soon(ui);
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

/// The phrase the switch and the list mean right now: the chosen one, else the first.
fn assistant_phrase(p: &Page) -> Option<Phrase> {
    assistant_choice(&p.phrases, &p.wake)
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
    let Some((target, on)) = with(|p| {
        let target = usize::try_from(index).ok().and_then(|i| p.phrases.get(i)).cloned()?;
        Some((target, view_of(p).switch))
    })
    .flatten() else {
        return;
    };
    with(|p| p.failed = None);
    if on {
        ask_for_assistant(ui, target);
    } else {
        // Asked for once the wake word is switched on.
        save(ui, move |c| {
            c.wakeword.phrase_id = target.id;
            c.wakeword.phrase = target.name;
        });
    }
}

/// What switching on found: the consents, or that Windows blocks the microphone.
enum Asked {
    Consents { notify: bool, audio: bool },
    Microphone(String),
}

/// Asks the user, through the runtime manager, whether the assistant may be told about
/// `target` and hear what follows it; switches it on with the answer. First the
/// microphone: if Windows blocks it, a consent would not help, and the page says so.
fn ask_for_assistant(ui: &AppWindow, target: Phrase) {
    if with(|p| p.asking.is_some()).unwrap_or(true) {
        return;
    }
    with(|p| p.asking = Some(target.name.clone()));
    show(ui);
    let id = target.id.clone();
    let demo = with(|p| p.demo).unwrap_or(false);
    with_runtime(
        ui,
        move |rt| {
            let status = rt.call(method::STATUS, json!({})).ok();
            if let Some(MicAccess::Blocked(why)) = microphone_of(status.as_ref(), demo) {
                return Ok(Asked::Microphone(why));
            }
            let v = rt.call(method::WAKEWORD_REQUEST, json!({ "id": id, "audio": true }))?;
            Ok(Asked::Consents {
                notify: v["consents"]["notify"] == true,
                audio: v["consents"]["audio"] == true,
            })
        },
        move |ui, r| {
            with(|p| p.asking = None);
            match r {
                Ok(Asked::Consents { notify, audio }) => {
                    info!(
                        "Weckwort „{}“ für den Assistenten: Benachrichtigung {notify}, Ton {audio}",
                        target.name
                    );
                    with(|p| {
                        if let Some(x) = p.phrases.iter_mut().find(|x| x.id == target.id) {
                            x.notify = notify;
                            x.audio = audio;
                        }
                        if !notify {
                            p.failed = Some(Failure::Declined(target.name.clone()));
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
                Ok(Asked::Microphone(why)) => {
                    info!("Weckwort für den Assistenten nicht eingeschaltet: Windows sperrt das Mikrofon");
                    with(|p| {
                        p.mic = Some(MicAccess::Blocked(why.clone()));
                        p.failed = Some(Failure::Microphone(why));
                    });
                    show(ui);
                }
                Err(e) => {
                    info!("Weckwort „{}“ für den Assistenten nicht freigegeben: {e}", target.name);
                    let failed = consent_failure(&e, &target.name);
                    with(|p| p.failed = Some(failed));
                    show(ui);
                }
            }
        },
    );
}

// --------------------------------------------------------------------- demo

/// `--wake-demo`: three phrases, one of them recorded with another program; the
/// assistant listens for the first. Asking takes a moment and is granted. For
/// snapshots; nothing is saved and nothing opened.
mod demo {
    use super::*;

    pub struct Demo;

    fn phrases() -> Value {
        json!({ "phrases": [
            { "id": "3f2a91c0", "phrase": "Hey Pilo", "consents": { "notify": true, "audio": true } },
            { "id": "7b03e5d4", "phrase": "Computer", "consents": { "notify": false, "audio": false } },
            { "id": "c81d22af", "phrase": "Hallo Notizbuch", "consents": { "notify": false, "audio": false } },
        ]})
    }

    impl Rt for Demo {
        fn call(&mut self, method: &str, _params: Value) -> Result<Value, RtError> {
            Ok(match method {
                method::WAKEWORD_PHRASES => phrases(),
                method::STATUS => json!({ "modules": { "wakeword": { "enabled": true, "listening": {
                    "state": "listening", "subscriptions": 1, "paused_by": 0,
                    "microphone": { "access": "allowed", "blocker": null },
                }}}}),
                method::WAKEWORD_REQUEST => {
                    // Long enough for a snapshot of the waiting state.
                    std::thread::sleep(Duration::from_millis(2500));
                    json!({ "consents": { "notify": true, "audio": true } })
                }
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

    /// The first frame shows the list; the runtime's state follows as it would.
    pub fn fill() {
        with(|p| {
            p.phrases = parse_phrases(&phrases());
            p.loaded = true;
            p.seen = Some(p.phrases.iter().map(|x| x.id.clone()).collect());
            p.mic = Some(MicAccess::Allowed);
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::i18n::{self, Lang};

    fn phrase(id: &str, name: &str, notify: bool, audio: bool) -> Phrase {
        Phrase {
            id: id.into(),
            name: name.into(),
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

    fn facts<'a>(phrases: &'a [Phrase], wake: &'a WakeWord) -> Facts<'a> {
        Facts {
            phrases,
            loaded: true,
            wake,
            asking: None,
            failed: None,
            mic: None,
            listening: None,
        }
    }

    #[test]
    fn the_runtime_list_is_read_with_consents() {
        let list = parse_phrases(&json!({ "phrases": [
            { "id": "a", "phrase": "Hey Pilo", "editable": true,
              "consents": { "notify": true, "audio": false },
              "details": { "sensitivity": "strict", "takes": 3 } },
            { "id": "b", "phrase": "Computer", "editable": false,
              "consents": { "notify": false, "audio": false } },
            { "phrase": "without id" },
        ]}));
        assert_eq!(list, vec![phrase("a", "Hey Pilo", true, false), phrase("b", "Computer", false, false)]);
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

    /// Switching on: waiting for the answer, then listening (6.1).
    #[test]
    fn switching_on_waits_for_the_answer_then_listens() {
        let _l = i18n::scoped(Lang::De);
        let list = [phrase("a", "Hey Pilo", true, true)];
        let off = wake(false, "a", "");
        let mut f = facts(&list, &off);
        let v = view(&f);
        assert!(!v.switch && v.state == "Ausgeschaltet" && v.action == Action::None);

        f.asking = Some("Hey Pilo");
        let v = view(&f);
        assert!(v.switch, "on and locked while asking");
        assert!(v.state.starts_with("Wartet auf deine Antwort im Fenster von"), "{}", v.state);
        assert!(v.help.contains("„Hey Pilo“"));

        let on = wake(true, "a", "");
        let listening = json!({ "state": "listening", "subscriptions": 1 });
        let mut f = facts(&list, &on);
        f.listening = Some(&listening);
        let v = view(&f);
        assert_eq!((v.switch, v.choice, v.state.as_str(), v.tone), (true, Some(0), "Hört zu", GOOD));
        assert_eq!(summary(&v, Some(&list[0]), true), "Hört zu · „Hey Pilo“");

        // Before the background process subscribed.
        f.listening = None;
        let v = view(&f);
        assert_eq!((v.state.as_str(), v.tone), ("Eingeschaltet", NEUTRAL));
    }

    #[test]
    fn a_decline_turns_the_switch_off_and_offers_to_ask_again() {
        let _l = i18n::scoped(Lang::De);
        let list = [phrase("a", "Hey Pilo", false, false)];
        let off = wake(false, "a", "");
        let declined = Failure::Declined("Hey Pilo".into());
        let mut f = facts(&list, &off);
        f.failed = Some(&declined);
        let v = view(&f);
        assert!(!v.switch);
        assert_eq!((v.state.as_str(), v.action), ("Nicht freigegeben", Action::AskAgain));

        // On in the settings, but not shared (revoked in the runtime, or from before).
        let on = wake(true, "", "Hey Pilo");
        let v = view(&facts(&list, &on));
        assert!(v.switch && v.choice == Some(0));
        assert_eq!((v.state.as_str(), v.action), ("Eingeschaltet, aber nicht freigegeben", Action::AskAgain));

        // Deleted meanwhile: asking again would not help.
        let gone = wake(true, "zzz", "Hey Kilo");
        let v = view(&facts(&list, &gone));
        assert_eq!((v.choice, v.action), (None, Action::None));
        assert!(v.help.contains("„Hey Kilo“"), "{}", v.help);

        // Until the list is there, the settings speak.
        let mut f = facts(&[], &on);
        f.loaded = false;
        assert!(view(&f).switch);
    }

    /// Windows blocks the microphone: said before asking, and while switched on (6.2).
    #[test]
    fn a_blocked_microphone_is_said_instead_of_asking() {
        let _l = i18n::scoped(Lang::De);
        let list = [phrase("a", "Hey Pilo", true, true)];
        let why = privacy::Blocker::App.message();
        let blocked = MicAccess::Blocked(why.clone());
        let off = wake(false, "a", "");
        let failure = Failure::Microphone(why.clone());
        let mut f = facts(&list, &off);
        f.failed = Some(&failure);
        let v = view(&f);
        assert!(!v.switch);
        assert_eq!((v.state.as_str(), v.action), ("Mikrofon von Windows gesperrt", Action::MicrophoneSettings));
        assert_eq!(v.help, why);

        let on = wake(true, "a", "");
        let listening = json!({ "state": "listening" });
        let mut f = facts(&list, &on);
        f.mic = Some(&blocked);
        f.listening = Some(&listening);
        let v = view(&f);
        assert!(v.switch && v.action == Action::MicrophoneSettings);

        let (text, tone, help, button) = microphone_row(Some(&blocked));
        assert_eq!((text.as_str(), tone, help.as_str(), button), ("Gesperrt", CAUTION, why.as_str(), true));
        let (text, tone, _, button) = microphone_row(Some(&MicAccess::Allowed));
        assert_eq!((text.as_str(), tone, button), ("Von Windows erlaubt", GOOD, false));
        assert!(!microphone_row(Some(&MicAccess::Ask)).0.is_empty());
        assert!(microphone_row(None).0.is_empty(), "unknown: no line");

        // What the runtime reports goes first; the demo reads nothing of this machine.
        let status = json!({ "modules": { "wakeword": { "listening": {
            "state": "error", "reason": "microphone_denied", "blocker": "app" } } } });
        assert_eq!(microphone_of(Some(&status), true), Some(MicAccess::Blocked(why)));
        assert_eq!(microphone_of(None, true), None);
    }

    #[test]
    fn paused_and_refused_listening_read_for_people() {
        let _l = i18n::scoped(Lang::De);
        let list = [phrase("a", "Hey Pilo", true, false)];
        let on = wake(true, "a", "");
        let paused = json!({ "state": "paused", "reason": "locked" });
        let mut f = facts(&list, &on);
        f.listening = Some(&paused);
        assert_eq!(view(&f).state, "Pausiert: Bildschirm gesperrt");
        let listening = json!({ "state": "listening" });
        f.listening = Some(&listening);
        let v = view(&f);
        assert!(v.help.contains("warte dann kurz"), "no audio: {}", v.help);
        assert_eq!(consents_text(Some(&list[0])), "Erfährt vom Weckwort ✓ · Hört danach zu ✗");
        assert_eq!(consents_text(None), "");
        assert_eq!(summary(&view(&facts(&[], &wake(false, "", ""))), None, false), "Noch kein Weckwort");
    }

    #[test]
    fn a_failure_fixed_elsewhere_goes_away() {
        let mut p = Page {
            demo: true,
            phrases: vec![phrase("a", "Hey Pilo", false, false)],
            loaded: true,
            seen: None,
            wake: wake(false, "a", ""),
            asking: None,
            failed: Some(Failure::Microphone("x".into())),
            mic: Some(MicAccess::Blocked("x".into())),
            listening: None,
            refresh_timer: Timer::default(),
        };
        settle(&mut p);
        assert!(p.failed.is_some(), "still blocked");
        p.mic = Some(MicAccess::Allowed);
        settle(&mut p);
        assert_eq!(p.failed, None, "allowed in the Windows settings meanwhile");

        p.failed = Some(Failure::Declined("Hey Pilo".into()));
        settle(&mut p);
        assert!(p.failed.is_some(), "still not shared");
        p.phrases[0].notify = true;
        settle(&mut p);
        assert_eq!(p.failed, None, "shared meanwhile");
    }

    #[test]
    fn a_phrase_recorded_meanwhile_is_found() {
        let list = [phrase("a", "Hey Pilo", true, true), phrase("b", "Computer", false, false)];
        assert_eq!(recorded_meanwhile(None, &list), None, "the first list is not news");
        let seen = vec!["a".to_string()];
        assert_eq!(recorded_meanwhile(Some(&seen), &list), Some(list[1].clone()));
        let all = vec!["a".to_string(), "b".to_string()];
        assert_eq!(recorded_meanwhile(Some(&all), &list), None);
    }

    #[test]
    fn every_state_has_a_text_in_both_languages() {
        let list = [phrase("a", "Hey Pilo", true, true)];
        for lang in Lang::ALL {
            let _l = i18n::scoped(lang);
            let off = wake(false, "a", "");
            let on = wake(true, "a", "");
            let failures = [
                Failure::Declined("Hey Pilo".into()),
                Failure::Microphone("x".into()),
                consent_failure(
                    &RtError::Rpc { code: code::CONSENT_TIMEOUT, message: String::new(), data: None },
                    "Hey Pilo",
                ),
            ];
            for failure in &failures {
                let mut f = facts(&list, &off);
                f.failed = Some(failure);
                let v = view(&f);
                assert!(!v.state.is_empty() && !v.help.is_empty(), "{v:?}");
            }
            for state in ["listening", "paused", "error", "stopped"] {
                let l = json!({ "state": state, "message": "m" });
                let mut f = facts(&list, &on);
                f.listening = Some(&l);
                assert!(!view(&f).state.is_empty());
            }
            let mut f = facts(&list, &off);
            f.asking = Some("Hey Pilo");
            assert!(!view(&f).help.is_empty());
            assert_eq!(
                consent_failure(
                    &RtError::Rpc { code: code::CONSENT_DENIED, message: String::new(), data: None },
                    "Hey Pilo"
                ),
                Failure::Declined("Hey Pilo".into())
            );
        }
    }
}
