//! "Benötigte Module" on the feature pages: each runtime module a page relies on, with its
//! main state (`docs/ui-plan.md`, 5.2) and at most one action, both leading into
//! {Runtime}. The app downloads nothing itself (7.6); it sees new files when a page shows
//! again.
//!
//! The state comes from the settings and the models folder, and from `runtime.status`
//! while the runtime runs: the app only connects ([`Client::connect_to`]) and never starts
//! the runtime just to show a state (5.1). Development runs don't ask it at all.

use std::cell::RefCell;
use std::rc::Rc;
use std::time::Duration;

use emberwick_core::config::Config;
use emberwick_core::{app, info, paths, tr};
use emberwick_models::groups::{self, Disk};
use emberwick_models::modules::{Module, pause_reason};
use emberwick_models::{Package, State, human_size};
use emberwick_runtime_client::Client;
use emberwick_runtime_client::protocol::method;
use serde_json::{Value, json};
use slint::{ComponentHandle, Model, ModelRc, VecModel};

use crate::{AppWindow, ModuleLine, NeedsState};

/// The order of `NeedsState.modules` in ui/needs.slint.
pub const ORDER: [&str; 7] = ["ocr", "stt", "tts", "wakeword", "embed", "index", "photos"];

// Tones of ui/needs.slint.
const NEUTRAL: i32 = 0;
const GOOD: i32 = 1;
const CAUTION: i32 = 2;
const CRITICAL: i32 = 3;
const INFO: i32 = 4;

/// How long a look at the runtime may wait while all its pipe instances are busy.
const CONNECT_TIMEOUT: Duration = Duration::from_millis(300);

/// What a line's button does in {Runtime}.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    None,
    /// `--install <module>`: Models at the module's group, with the confirmation.
    Install,
    /// `--page <module>`, where the switch is.
    TurnOn,
}

struct Ctl {
    rows: Rc<VecModel<ModuleLine>>,
    actions: [Action; ORDER.len()],
    /// The last `runtime.status`, while the runtime ran.
    status: Option<Value>,
    ask_runtime: bool,
    asking: bool,
}

thread_local! {
    static CTL: RefCell<Option<Ctl>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Ctl) -> R) -> Option<R> {
    CTL.with(|c| c.borrow_mut().as_mut().map(f))
}

/// `ask_runtime` is off in development runs: they leave the user's runtime alone.
pub fn init(ui: &AppWindow, ask_runtime: bool) {
    let rows = Rc::new(VecModel::from(vec![ModuleLine::default(); ORDER.len()]));
    let state = ui.global::<NeedsState>();
    state.set_modules(ModelRc::from(rows.clone()));
    state.set_runtime(app::RUNTIME_DISPLAY_NAME.into());
    CTL.with(|c| {
        *c.borrow_mut() = Some(Ctl {
            rows,
            actions: [Action::None; ORDER.len()],
            status: None,
            ask_runtime,
            asking: false,
        })
    });
    let w = ui.as_weak();
    state.on_act(move |id| {
        let Some(ui) = w.upgrade() else { return };
        let action = ORDER
            .iter()
            .position(|m| *m == id.as_str())
            .and_then(|i| with(|c| c.actions[i]))
            .unwrap_or(Action::None);
        match action {
            Action::Install => crate::info::open_runtime_manager(&ui, &format!("--install {id}")),
            Action::TurnOn => crate::info::open_runtime_manager(&ui, &format!("--page {id}")),
            Action::None => {}
        }
    });
    let w = ui.as_weak();
    state.on_open(move |id| {
        if let Some(ui) = w.upgrade() {
            crate::info::open_runtime_manager(&ui, &format!("--page {id}"));
        }
    });
    show();
}

/// A page with module lines became visible, or the language changed: the models folder
/// again, and the runtime's view if it runs.
pub fn refresh(ui: &AppWindow) {
    show();
    let ask = with(|c| c.ask_runtime && !std::mem::replace(&mut c.asking, true)).unwrap_or(false);
    if !ask {
        return;
    }
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new()
        .name("needs".into())
        .spawn(move || {
            let status = runtime_status();
            let _ = weak.upgrade_in_event_loop(move |_| {
                with(|c| {
                    c.asking = false;
                    c.status = status;
                });
                show();
            });
        });
    if spawned.is_err() {
        with(|c| c.asking = false);
    }
}

/// `runtime.status` if the runtime runs; never starts it.
fn runtime_status() -> Option<Value> {
    let mut client = Client::connect_to(&paths::runtime_pipe(), CONNECT_TIMEOUT).ok()?;
    client.hello(app::RUNTIME_CLIENT_NAME).ok()?;
    match client.call(method::STATUS, json!({})) {
        Ok(status) => Some(status),
        Err(e) => {
            info!("Module: Zustand der Laufzeit nicht lesbar: {e}");
            None
        }
    }
}

fn show() {
    let cfg = emberwick_speech::engine::effective_config(&Config::load().config);
    let dir = paths::models_dir();
    with(|c| {
        for (i, id) in ORDER.iter().enumerate() {
            let Some(m) = Module::by_id(id) else { continue };
            let status = c.status.as_ref().map(|s| &s["modules"][*id]);
            let (row, action) = line(m, &cfg, &dir, status);
            c.actions[i] = action;
            if c.rows.row_data(i).as_ref() != Some(&row) {
                c.rows.set_row_data(i, row);
            }
        }
    });
}

/// One module's line and what its button does.
fn line(m: &'static Module, cfg: &Config, disk: &dyn Disk, status: Option<&Value>) -> (ModuleLine, Action) {
    let (text, tone, help, action) = state(m, cfg, disk, status);
    let plan = || groups::install_plan(m, cfg, disk);
    let size = || human_size(groups::plan_size(&plan(), disk));
    let label = match action {
        // Speech output needs no model (Windows has voices); the button only adds own ones.
        Action::Install if m.id == "tts" => {
            tr!("Stimmen laden … ({size})", "Get voices… ({size})", size = size())
        }
        Action::Install => tr!("Installieren … ({size})", "Install… ({size})", size = size()),
        Action::TurnOn => tr!("Einschalten …", "Turn on…").into(),
        Action::None => String::new(),
    };
    let row = ModuleLine {
        id: m.id.into(),
        glyph: m.glyph().into(),
        name: m.name().into(),
        status: text.into(),
        tone,
        help: help.into(),
        action: label.into(),
    };
    (row, action)
}

/// The one main state of a module: text, tone, help and action, the first that applies in
/// the order of `docs/ui-plan.md` (5.2). Downloads run in {Runtime}, so the app doesn't
/// see them.
fn state(m: &'static Module, cfg: &Config, disk: &dyn Disk, status: Option<&Value>) -> (String, i32, String, Action) {
    let required: Vec<&'static Package> = (m.required)(cfg).into_iter().filter_map(Package::by_id).collect();
    let missing: Vec<&'static Package> = required
        .iter()
        .copied()
        .filter(|p| disk.scan(p).state != State::Complete)
        .collect();
    if !missing.is_empty() {
        let size: u64 = groups::plan_size(&missing, disk);
        // Part of it on the disk, a file or a whole package: the rest completes it.
        if required.iter().any(|p| disk.scan(p).state != State::Missing) {
            return (
                tr!("Unvollständig", "Incomplete").into(),
                CAUTION,
                tr!("Es fehlen Dateien ({size}).", "Files are missing ({size}).", size = human_size(size)),
                Action::Install,
            );
        }
        return (
            tr!("Nicht installiert", "Not installed").into(),
            CAUTION,
            tr!("Die Modelle fehlen ({size}).", "The models are missing ({size}).", size = human_size(size)),
            Action::Install,
        );
    }
    // The runtime reads the same settings; what it reports is what holds.
    let enabled = status
        .and_then(|s| s["enabled"].as_bool())
        .unwrap_or_else(|| m.enabled(cfg));
    if !enabled {
        // Text recognition and speech recognition run in the own apps' processes: turned
        // off, they only stop other programs, so there's nothing to turn on for this app.
        let (help, action) = if m.in_process {
            (
                tr!(
                    "Andere Programme können es nicht nutzen; {app} ist nicht betroffen.",
                    "Other programs can't use it; {app} isn't affected.",
                    app = app::DISPLAY_NAME
                ),
                Action::None,
            )
        } else {
            (
                tr!(
                    "Kein Programm kann es nutzen, auch {app} nicht.",
                    "No program can use it, {app} included.",
                    app = app::DISPLAY_NAME
                ),
                Action::TurnOn,
            )
        };
        return (tr!("Ausgeschaltet", "Turned off").into(), NEUTRAL, help, action);
    }
    let s = status;
    if m.id == "wakeword"
        && let Some(l) = s.map(|s| &s["listening"])
        && (l["reason"] == "microphone_denied" || l["microphone"]["access"] == "blocked")
    {
        return (
            tr!("Mikrofon von Windows gesperrt", "Microphone blocked by Windows").into(),
            CAUTION,
            tr!(
                "Erlauben lässt es sich in den Windows-Einstellungen unter Datenschutz und Sicherheit › Mikrofon.",
                "You can allow it in Windows Settings under Privacy & security › Microphone."
            )
            .into(),
            Action::None,
        );
    }
    match s.and_then(|s| s["state"].as_str()).unwrap_or_default() {
        "unavailable" => {
            let why = s.and_then(|s| s["problem"].as_str()).unwrap_or_default();
            return (tr!("Nicht verfügbar", "Unavailable").into(), CAUTION, why.into(), Action::None);
        }
        "loading" => return (tr!("Wird geladen …", "Loading…").into(), INFO, String::new(), Action::None),
        _ => {}
    }
    if m.id == "wakeword"
        && let Some(l) = s.map(|s| &s["listening"])
    {
        match l["state"].as_str() {
            Some("listening") => return (tr!("Hört zu", "Listening").into(), GOOD, String::new(), Action::None),
            Some("paused") => {
                let why = pause_reason(l["reason"].as_str().unwrap_or_default());
                return (tr!("Pausiert: {why}", "Paused: {why}", why = why), NEUTRAL, String::new(), Action::None);
            }
            Some("error") => {
                let why = l["message"].as_str().unwrap_or_default();
                return (tr!("Fehler beim Zuhören", "Listening failed").into(), CRITICAL, why.into(), Action::None);
            }
            _ => {}
        }
    }
    let help = voices(m, cfg, disk).unwrap_or_else(|| {
        tr!(
            "Wird geladen, sobald ein Programm es braucht.",
            "Loads as soon as a program needs it."
        )
        .into()
    });
    if s.and_then(|s| s["state"].as_str()) == Some("loaded") {
        return (tr!("Aktiv · im Arbeitsspeicher", "Active · in memory").into(), GOOD, help, Action::None);
    }
    // Missing own voices are no fault: Windows reads aloud instead. The button fetches them.
    let action = if m.id == "tts" && !groups::install_plan(m, cfg, disk).is_empty() {
        Action::Install
    } else {
        Action::None
    };
    (tr!("Bereit", "Ready").into(), GOOD, help, action)
}

/// Speech output: which languages have own voices, and which fall back to Windows.
fn voices(m: &Module, cfg: &Config, disk: &dyn Disk) -> Option<String> {
    if m.id != "tts" {
        return None;
    }
    let mut with = Vec::new();
    let mut without = Vec::new();
    for code in &cfg.runtime.languages {
        if let Some(p) = emberwick_models::tts_package(code) {
            // A voice package speaks only together with the decoder it requires.
            let complete = p.with_requirements().iter().all(|q| disk.scan(q).state == State::Complete);
            let list = if complete { &mut with } else { &mut without };
            list.push(emberwick_models::language_name(code));
        }
    }
    Some(match (with.is_empty(), without.is_empty()) {
        (true, _) => tr!(
            "Ohne eigene Stimmen liest Windows mit seinen Stimmen vor.",
            "Without own voices, Windows reads aloud with its voices."
        )
        .into(),
        (false, true) => tr!("Eigene Stimmen: {langs}.", "Own voices: {langs}.", langs = with.join(", ")),
        (false, false) => tr!(
            "Eigene Stimmen: {with}. Für {without} liest Windows vor.",
            "Own voices: {with}. Windows reads {without} aloud.",
            with = with.join(", "),
            without = without.join(", ")
        ),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::i18n::{Lang, scoped};
    use emberwick_models::Scan;
    use std::collections::HashMap;

    /// A models folder as a table: what is not listed is missing.
    struct Table(HashMap<&'static str, State>);

    impl Disk for Table {
        fn scan(&self, p: &'static Package) -> Scan {
            let state = self.0.get(p.id).copied().unwrap_or(State::Missing);
            let total = p.total_size();
            let (present, missing) = match state {
                State::Complete => (total, 0),
                State::Missing => (0, total),
                State::Incomplete => (total - p.files[0].size, p.files[0].size),
            };
            Scan { state, present, missing, problems: Vec::new() }
        }
    }

    fn table(entries: &[(&'static str, State)]) -> Table {
        Table(entries.iter().copied().collect())
    }

    fn at(id: &str, cfg: &Config, disk: &Table, status: Option<Value>) -> (String, i32, String, Action) {
        state(Module::by_id(id).unwrap(), cfg, disk, status.as_ref())
    }

    #[test]
    fn each_line_has_one_main_state_in_the_planned_order() {
        let _l = scoped(Lang::De);
        let cfg = Config::default();
        let none = table(&[]);
        let (text, tone, help, action) = at("wakeword", &cfg, &none, None);
        assert_eq!((text.as_str(), tone, action), ("Nicht installiert", CAUTION, Action::Install));
        assert!(help.contains("MB"), "{help}");
        // The wake word needs speech recognition's VAD; without it the module isn't whole.
        let half = table(&[("wakeword", State::Complete), ("vad", State::Incomplete)]);
        assert_eq!(at("wakeword", &cfg, &half, None).0, "Unvollständig");
        let without_vad = table(&[("wakeword", State::Complete)]);
        assert_eq!(at("wakeword", &cfg, &without_vad, None).0, "Unvollständig");
        let all = table(&[("wakeword", State::Complete), ("vad", State::Complete)]);
        // Not running: an installed module that is on counts as ready (5.1).
        assert_eq!(at("wakeword", &cfg, &all, None).0, "Bereit");
        let listening = json!({ "enabled": true, "state": "loaded", "listening": { "state": "listening" } });
        assert_eq!(at("wakeword", &cfg, &all, Some(listening)).0, "Hört zu");
        let paused = json!({ "enabled": true, "listening": { "state": "paused", "reason": "battery" } });
        assert_eq!(at("wakeword", &cfg, &all, Some(paused)).0, "Pausiert: Akkubetrieb");
        let off = json!({ "enabled": false, "state": "loaded" });
        assert_eq!(at("wakeword", &cfg, &all, Some(off.clone())).3, Action::TurnOn);
        // Missing models come before the switch.
        assert_eq!(at("wakeword", &cfg, &none, Some(off)).0, "Nicht installiert");
        let loaded = json!({ "enabled": true, "state": "loaded" });
        assert_eq!(at("wakeword", &cfg, &all, Some(loaded)).1, GOOD);
    }

    #[test]
    fn modules_the_own_apps_load_themselves_need_no_switching_on() {
        let _l = scoped(Lang::De);
        let cfg = Config::default();
        let ocr = table(&[("ocr", State::Complete)]);
        let off = json!({ "enabled": false });
        let (text, _, help, action) = at("ocr", &cfg, &ocr, Some(off));
        assert_eq!((text.as_str(), action), ("Ausgeschaltet", Action::None));
        assert!(help.contains("nicht betroffen"), "{help}");
    }

    #[test]
    fn speech_output_is_ready_without_own_voices_and_offers_them() {
        let _l = scoped(Lang::De);
        let mut cfg = Config::default();
        cfg.runtime.languages = vec!["de".into(), "en".into()];
        let de = table(&[("tts-pocket-mimi", State::Complete), ("tts-pocket-de", State::Complete)]);
        let (text, tone, help, action) = at("tts", &cfg, &de, None);
        assert_eq!((text.as_str(), tone, action), ("Bereit", GOOD, Action::Install));
        assert_eq!(help, "Eigene Stimmen: Deutsch. Für Englisch liest Windows vor.");
        let (row, _) = line(Module::by_id("tts").unwrap(), &cfg, &de, None);
        assert!(row.action.starts_with("Stimmen laden … ("), "{}", row.action);
        // Without the decoder the German voices don't speak either.
        let no_decoder = table(&[("tts-pocket-de", State::Complete)]);
        assert_eq!(at("tts", &cfg, &no_decoder, None).2, "Ohne eigene Stimmen liest Windows mit seinen Stimmen vor.");
        let both = table(&[
            ("tts-pocket-mimi", State::Complete),
            ("tts-pocket-de", State::Complete),
            ("tts-pocket-en", State::Complete),
        ]);
        let (_, _, help, action) = at("tts", &cfg, &both, None);
        assert_eq!((help.as_str(), action), ("Eigene Stimmen: Deutsch, Englisch.", Action::None));
        let _l = scoped(Lang::En);
        assert_eq!(at("tts", &cfg, &table(&[]), None).2, "Without own voices, Windows reads aloud with its voices.");
    }

    #[test]
    fn note_search_has_no_models_of_its_own() {
        let _l = scoped(Lang::En);
        let (text, _, _, action) = at("index", &Config::default(), &table(&[]), None);
        assert_eq!((text.as_str(), action), ("Ready", Action::None));
    }
}
