//! The local language model: Phi-4-mini through Foundry Local, installed with winget on the
//! first download. Its group "Lokales Sprachmodell" on the page Models (`docs/ui-plan.md`,
//! 7.5) downloads and removes it; its page Sprachmodell (7.7), listed with the modules, shows
//! whether it holds memory, unloads it and sets when Foundry Local unloads by itself. Every
//! command goes through `emberwick_models::foundry`, on a thread of this window.
//!
//! Looking only asks `foundry --version` and probes Foundry's cache folder: asking Foundry
//! for its cache starts its service, so that happens only on "Prüfen" and in the setup.
//! Whether it runs is a connection to its port; only a running server is asked for its
//! models. `--demo` shows a fixed state (`--demo-llm`) and runs no command.

use std::cell::RefCell;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use emberwick_core::config::{Config, FOUNDRY_MODEL, FOUNDRY_PORT, LocalServer};
use emberwick_core::{app, info, tr, warn};
use emberwick_models::foundry::{self, FoundryCli, Local, SetupStep};
use slint::ComponentHandle;

use super::{
    ACCENT, CAUTION, CRITICAL, GOOD, NEUTRAL, confirm_with_link, demo_only, end_job, start_job, toast,
};
use crate::{LlmState, ManagerWindow, ModelsState, ModuleRow};

/// `ModuleRow.id` of the language model, and its group on the page Models.
pub const ID: &str = "llm";

/// `Glyph.robot` of the shared theme, which Rust can't read from Slint.
const ROBOT: &str = "\u{E99A}";

/// Whether Foundry Local runs and holds the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Run {
    Stopped,
    /// Its server listens; `loaded` when it holds the model.
    Running { loaded: bool },
}

/// How often a running server is asked for its models again: soon while the model may be
/// loading (the assistant starts the server first), rarely once it is there.
const ASK_LOADING: Duration = Duration::from_secs(10);
const ASK_LOADED: Duration = Duration::from_secs(60);

/// The job id of a setup, a check or a removal.
const JOB: &str = "llm";

/// A state `--demo` shows instead of asking Foundry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Demo {
    State(Local),
    Step(SetupStep),
    Failed,
    /// Installed, running and holding the model, for the assistant.
    Loaded,
}

impl Demo {
    /// `--demo-llm none|foundry|installed|loaded|missing|installing|downloading|failed`.
    pub fn parse(name: &str) -> Option<Demo> {
        Some(match name {
            "none" => Demo::State(Local::NotInstalled),
            "foundry" => Demo::State(Local::FoundryOnly),
            "installed" => Demo::State(Local::Installed),
            "loaded" => Demo::Loaded,
            "missing" => Demo::State(Local::FoundryMissing),
            "installing" => Demo::Step(SetupStep::Install),
            "downloading" => Demo::Step(SetupStep::Download),
            "failed" => Demo::Failed,
            _ => return None,
        })
    }
}

#[derive(Default)]
struct Llm {
    /// What the last look found; `None` until then.
    local: Option<Local>,
    looking: bool,
    step: Option<SetupStep>,
    removing: bool,
    /// Why the last setup or removal failed.
    failed: Option<String>,
    demo: Option<Demo>,
    /// `None` until first asked.
    run: Option<Run>,
    polling: bool,
    unloading: bool,
    /// When the running server was last asked for its models.
    asked: Option<Instant>,
    /// The assistant answers through it (its active provider runs on Foundry Local).
    assistant: bool,
    /// The module's switch is off: the runtime starts it for no program.
    off: bool,
    /// Who asked the runtime for it since the runtime started (`runtime.status`).
    callers: Vec<String>,
}

thread_local! {
    static LLM: RefCell<Llm> = RefCell::new(Llm::default());
}

pub fn init(ui: &ManagerWindow, demo: Option<Demo>) {
    LLM.with(|l| {
        let mut l = l.borrow_mut();
        match &demo {
            Some(Demo::State(s)) => l.local = Some(*s),
            Some(Demo::Loaded) => {
                l.local = Some(Local::Installed);
                l.run = Some(Run::Running { loaded: true });
                l.assistant = true;
            }
            Some(Demo::Step(s)) => {
                l.local = Some(Local::NotInstalled);
                l.step = Some(*s);
            }
            Some(Demo::Failed) => {
                l.local = Some(Local::NotInstalled);
                l.failed = Some(tr!(
                    "winget meldet einen Fehler (0x8a15000f): Die Quelle ist nicht erreichbar.",
                    "winget reports an error (0x8a15000f): the source can't be reached."
                )
                .into());
            }
            None => {}
        }
        if demo.is_some() {
            l.run.get_or_insert(Run::Stopped);
        } else {
            l.assistant = super::with(|c| assistant_uses(&c.config)).unwrap_or(false);
        }
        l.demo = demo;
    });
    let state = ui.global::<ModelsState>();
    state.set_llm_facts(
        tr!(
            "ca. 3,8 GB · über Foundry Local · Lizenz: MIT",
            "about 3.8 GB · through Foundry Local · Licence: MIT"
        )
        .into(),
    );
    let w = ui.as_weak();
    state.on_llm_setup(move || {
        if let Some(ui) = w.upgrade() {
            ask_setup(&ui);
        }
    });
    state.on_llm_cancel(|| super::cancel(JOB));
    let w = ui.as_weak();
    state.on_llm_check(move || {
        if let Some(ui) = w.upgrade() {
            look(&ui, true);
        }
    });
    let w = ui.as_weak();
    state.on_llm_remove(move || {
        if let Some(ui) = w.upgrade() {
            ask_remove(&ui);
        }
    });
    let page = ui.global::<LlmState>();
    let w = ui.as_weak();
    page.on_unload(move || {
        if let Some(ui) = w.upgrade() {
            unload(&ui);
        }
    });
    let w = ui.as_weak();
    page.on_set_idle(move |text| {
        if let Some(ui) = w.upgrade()
            && let Some(minutes) = idle_minutes_typed(&text)
        {
            super::set_idle_soon(&ui, ID, minutes * 60);
        }
    });
    show(ui);
}

/// The page Models, the page Sprachmodell or the overview became visible: look once per
/// window whether Foundry and the model are there.
pub fn page_shown(ui: &ManagerWindow) {
    let first = LLM.with(|l| {
        let l = l.borrow();
        l.local.is_none() && !l.looking
    });
    if first {
        look(ui, false);
    }
}

/// Whether the assistant answers through Foundry Local.
/// "Genutzt von": who asked the runtime for it, then the assistant if it answers through
/// it (it may not have asked since the runtime started).
fn users(l: &Llm) -> String {
    let mut out = l.callers.clone();
    let assistant = tr!("{app} ({assistant})", "{app} ({assistant})", app = app::DISPLAY_NAME, assistant = app::ASSISTANT.get());
    // "Emberwick (verbunden)" already names Emberwick.
    if l.assistant && !out.iter().any(|o| o == app::DISPLAY_NAME || o.starts_with(&format!("{} (", app::DISPLAY_NAME))) {
        out.push(assistant);
    }
    out.join(", ")
}

fn assistant_uses(config: &Config) -> bool {
    config
        .assistant
        .active_provider()
        .is_some_and(|p| p.local_server() == LocalServer::Foundry)
}

/// The minutes a typed text stands for, if Foundry takes them.
fn idle_minutes_typed(text: &str) -> Option<u32> {
    text.trim().parse::<u32>().ok().filter(|m| (1..=24 * 60).contains(m))
}

/// Asks whether Foundry Local runs and holds the model, on a thread: a connection to its
/// port, and the server's model list only when that may have changed. The page
/// Sprachmodell and the overview call it with every refresh.
pub fn poll(ui: &ManagerWindow) {
    let start = LLM.with(|l| {
        let mut l = l.borrow_mut();
        if l.demo.is_some() || l.polling || l.unloading {
            return None;
        }
        l.polling = true;
        Some((l.run, l.asked))
    });
    let Some((run, asked)) = start else { return };
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new().name("foundry-poll".into()).spawn(move || {
        let assistant = assistant_uses(&Config::load().config);
        let (run, asked_now) = next_run(run, asked, foundry::listening(FOUNDRY_PORT), || {
            foundry::loaded(&FoundryCli, FOUNDRY_MODEL, &|| false).unwrap_or(false)
        });
        let _ = weak.upgrade_in_event_loop(move |ui| {
            LLM.with(|l| {
                let mut l = l.borrow_mut();
                l.polling = false;
                l.assistant = assistant;
                // An unload that started meanwhile knows better.
                if !l.unloading {
                    if l.run != Some(run) {
                        info!("Foundry Local: {run:?}");
                    }
                    l.run = Some(run);
                }
                if asked_now {
                    l.asked = Some(Instant::now());
                }
            });
            show(&ui);
        });
    });
    if spawned.is_err() {
        LLM.with(|l| l.borrow_mut().polling = false);
    }
}

/// What a poll finds: not listening is stopped; a listening server is asked for its models
/// when it just started or the last answer is old enough. Also whether it was asked.
fn next_run(last: Option<Run>, asked: Option<Instant>, listening: bool, ask: impl FnOnce() -> bool) -> (Run, bool) {
    if !listening {
        return (Run::Stopped, false);
    }
    let again = match last {
        Some(Run::Running { loaded }) => {
            asked.is_none_or(|t| t.elapsed() >= if loaded { ASK_LOADED } else { ASK_LOADING })
        }
        _ => true,
    };
    if again {
        (Run::Running { loaded: ask() }, true)
    } else {
        (last.unwrap_or(Run::Running { loaded: false }), false)
    }
}

/// "Jetzt entladen": stops Foundry Local, which frees the model's memory. No question: the
/// next question of a program loads it again.
fn unload(ui: &ManagerWindow) {
    if demo_only(ui) {
        return;
    }
    let start = LLM.with(|l| {
        let mut l = l.borrow_mut();
        !std::mem::replace(&mut l.unloading, true)
    });
    if !start {
        return;
    }
    show(ui);
    info!("Lokales Sprachmodell wird entladen");
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let result = foundry::stop(&FoundryCli);
        let _ = weak.upgrade_in_event_loop(move |ui| {
            LLM.with(|l| {
                let mut l = l.borrow_mut();
                l.unloading = false;
                if result.is_ok() {
                    l.run = Some(Run::Stopped);
                }
            });
            match result {
                Ok(()) => toast(
                    &ui,
                    tr!(
                        "Phi-4-mini ist entladen. Die nächste Frage lädt es wieder.",
                        "Phi-4-mini is unloaded. The next question loads it again."
                    ),
                    NEUTRAL,
                ),
                Err(e) => {
                    warn!("Foundry Local nicht beendet: {e}");
                    toast(&ui, &e.to_string(), CRITICAL);
                }
            }
            show(&ui);
        });
    });
}

/// Whether Foundry and the model are there; `full` asks Foundry for its cache, which starts
/// its service for a moment.
fn look(ui: &ManagerWindow, full: bool) {
    if LLM.with(|l| l.borrow().demo.is_some()) {
        show(ui);
        return;
    }
    let Some(cancel) = start_job(JOB) else { return };
    LLM.with(|l| l.borrow_mut().looking = true);
    show(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let stop = || cancel.load(Ordering::Relaxed);
        let installed = foundry::installed(&FoundryCli, &stop);
        let cached = if installed && full {
            foundry::check(&FoundryCli, FOUNDRY_MODEL, &stop).unwrap_or_else(|e| {
                warn!("Foundry-Cache nicht lesbar: {e}");
                false
            })
        } else {
            foundry::cache_dir().is_some_and(|d| foundry::cached_on_disk(&d))
        };
        let local = foundry::local(installed, cached);
        info!("Lokales Sprachmodell: {local:?}");
        let _ = weak.upgrade_in_event_loop(move |ui| {
            end_job(JOB);
            LLM.with(|l| {
                let mut l = l.borrow_mut();
                l.looking = false;
                l.local = Some(local);
            });
            show(&ui);
        });
    });
}

fn show(ui: &ManagerWindow) {
    let (idle_s, off, callers) = super::with(|c| {
        let llm = &c.config.runtime.llm;
        (llm.idle_s, !llm.enabled, super::llm_callers(c))
    })
    .unwrap_or_else(|| (Config::default().runtime.llm.idle_s, false, Vec::new()));
    let minutes = foundry::idle_minutes(idle_s);
    let ((status, tone, help, action, busy, cancellable), page) = LLM.with(|l| {
        let mut l = l.borrow_mut();
        l.off = off;
        l.callers = callers;
        (state_of(&l), page_of(&l, minutes))
    });
    let state = ui.global::<ModelsState>();
    state.set_llm_status(status.into());
    state.set_llm_tone(tone);
    state.set_llm_help(help.into());
    state.set_llm_action(action);
    state.set_llm_busy(busy);
    state.set_llm_cancellable(cancellable);
    state.set_llm_note(note(minutes).into());
    let llm = ui.global::<LlmState>();
    if llm.get_row() != page.row {
        llm.set_row(page.row);
    }
    llm.set_can_unload(page.can_unload);
    llm.set_unloading(page.unloading);
    llm.set_idle_min(minutes as i32);
    llm.set_idle_help(idle_help().into());
}

/// Under the setting "Aus dem Arbeitsspeicher nehmen nach".
pub fn idle_help() -> &'static str {
    tr!(
        "So lange ohne Anfrage bleibt das Modell im Arbeitsspeicher (rund 4 GB), dann beendet sich Foundry Local. In ganzen Minuten; eine neue Zeit gilt ab dem nächsten Start.",
        "How long the model stays in memory without a request (about 4 GB); then Foundry Local stops. In whole minutes; a new time applies from the next start."
    )
}

/// Under the group on the page Models.
fn note(minutes: u32) -> String {
    tr!(
        "Programme mit OpenAI-kompatibler Schnittstelle erreichen es unter http://127.0.0.1:{port}, auch der {assistant}. Foundry Local startet, wenn ein Programm fragt, und beendet sich nach {idle} Minuten ohne Anfrage.",
        "Programs with an OpenAI-compatible interface reach it at http://127.0.0.1:{port}, the {assistant} too. Foundry Local starts when a program asks and ends after {idle} minutes without a request.",
        assistant = app::ASSISTANT.get(),
        port = FOUNDRY_PORT,
        idle = minutes
    )
}

/// The page Sprachmodell and its line on the overview.
struct Page {
    row: ModuleRow,
    can_unload: bool,
    unloading: bool,
}

/// The words of a module's state ("Bereit", "Aktiv · im Arbeitsspeicher"), so the page reads
/// like the others; while it is not installed, the state of its group on Models.
fn page_of(l: &Llm, minutes: u32) -> Page {
    let (install_status, install_tone, install_help, action, setting_up, _) = state_of(l);
    let installed = l.local == Some(Local::Installed);
    let loaded = l.run == Some(Run::Running { loaded: true });
    let running = matches!(l.run, Some(Run::Running { .. }));
    let busy = setting_up || l.unloading;
    let (status, tone, help): (String, i32, String) = if l.unloading {
        (tr!("Wird entladen …", "Unloading…").into(), ACCENT, String::new())
    } else if setting_up || l.local.is_none() {
        (install_status, install_tone, install_help)
    } else if loaded {
        (
            tr!("Aktiv · im Arbeitsspeicher", "Active · in memory").into(),
            GOOD,
            tr!(
                "Hält rund 4 GB Arbeitsspeicher. Foundry Local beendet sich nach {idle} Minuten ohne Anfrage.",
                "Holds about 4 GB of memory. Foundry Local stops after {idle} minutes without a request.",
                idle = minutes
            ),
        )
    } else if !installed {
        let help = if install_help.is_empty() {
            tr!(
                "Phi-4-mini und Foundry Local lädst du unter „Modelle“ herunter.",
                "You download Phi-4-mini and Foundry Local under Models."
            )
            .to_string()
        } else {
            install_help
        };
        (install_status, install_tone, help)
    } else if l.off {
        (
            tr!("Aus", "Off").into(),
            NEUTRAL,
            tr!(
                "{runtime} startet es für kein Programm, bis du es wieder einschaltest.",
                "{runtime} doesn't start it for any program until you turn it back on.",
                runtime = app::RUNTIME_DISPLAY_NAME
            ),
        )
    } else if running {
        (
            tr!("Bereit", "Ready").into(),
            GOOD,
            tr!(
                "Foundry Local läuft, hat das Modell aber nicht geladen und braucht so kaum Arbeitsspeicher. Es beendet sich nach {idle} Minuten ohne Anfrage.",
                "Foundry Local is running but hasn't loaded the model, so it needs hardly any memory. It stops after {idle} minutes without a request.",
                idle = minutes
            ),
        )
    } else if l.run.is_none() {
        (tr!("Wird geprüft …", "Checking…").into(), ACCENT, String::new())
    } else {
        (
            tr!("Bereit", "Ready").into(),
            GOOD,
            tr!(
                "Wird geladen, sobald ein Programm es braucht; das dauert rund 8 Sekunden.",
                "Loads as soon as a program needs it; that takes about 8 seconds."
            )
            .into(),
        )
    };
    let row = ModuleRow {
        id: ID.into(),
        name: tr!("Sprachmodell", "Language model").into(),
        description: tr!(
            "Beantwortet Fragen auf diesem Gerät, ohne Internet: Phi-4-mini über Foundry Local von Microsoft. {runtime} startet es für jedes Programm, das fragt; der {assistant} nutzt es mit dem Anbieter „Foundry Local“.",
            "Answers questions on this device, without the internet: Phi-4-mini through Foundry Local from Microsoft. {runtime} starts it for every program that asks; the {assistant} uses it with the provider \"Foundry Local\".",
            runtime = app::RUNTIME_DISPLAY_NAME,
            assistant = app::ASSISTANT.get()
        )
        .into(),
        glyph: ROBOT.into(),
        status: status.into(),
        tone,
        status_help: help.into(),
        model: if installed {
            tr!("Phi-4-mini über Foundry Local · rund 3,8 GB", "Phi-4-mini through Foundry Local · about 3.8 GB")
        } else {
            tr!("Phi-4-mini über Foundry Local · nicht installiert", "Phi-4-mini through Foundry Local · not installed")
        }
        .into(),
        access: tr!("Alle Programme", "All programs").into(),
        access_help: tr!(
            "Programme lassen es von {runtime} starten und schicken ihre Fragen dann an http://127.0.0.1:{port}/v1. Foundry Local fragt nicht nach Freigaben; jedes Programm auf diesem Gerät erreicht es dort, solange es läuft.",
            "Programs have {runtime} start it and then send their questions to http://127.0.0.1:{port}/v1. Foundry Local doesn't ask for approvals; every program on this device reaches it there while it runs.",
            runtime = app::RUNTIME_DISPLAY_NAME,
            port = FOUNDRY_PORT
        )
        .into(),
        users: users(l).into(),
        installed,
        enabled: !l.off,
        switch_help: emberwick_models::modules::Module::by_id(ID).map(|m| m.switch_help()).unwrap_or_default().into(),
        downloadable: !busy && !l.looking && !loaded && matches!(action, 1 | 3 | 4),
        install_text: if action == 3 {
            tr!("Foundry installieren …", "Install Foundry…")
        } else {
            tr!("Herunterladen …", "Download…")
        }
        .into(),
        removable: installed,
        uninstall_text: tr!(
            "Löscht Phi-4-mini aus dem Ordner von Foundry Local, rund 3,8 GB. Foundry Local selbst bleibt installiert; entfernen lässt es sich in den Windows-Einstellungen unter Apps.",
            "Deletes Phi-4-mini from Foundry Local's folder, about 3.8 GB. Foundry Local itself stays installed; you can remove it in Windows Settings under Apps."
        )
        .into(),
        busy,
        ..ModuleRow::default()
    };
    Page {
        row,
        can_unload: running && !busy,
        unloading: l.unloading,
    }
}

/// Status, tone, help, action (`ModelsState.llm-action`), busy and cancellable.
fn state_of(l: &Llm) -> (String, i32, String, i32, bool, bool) {
    if let Some(step) = l.step {
        let status = match step {
            SetupStep::Install => tr!("Foundry wird installiert …", "Installing Foundry…"),
            SetupStep::Download => tr!("Wird heruntergeladen …", "Downloading…"),
            SetupStep::Check | SetupStep::Configure => tr!("Wird eingerichtet …", "Setting up…"),
        };
        return (status.into(), ACCENT, step.label().into(), 0, true, true);
    }
    if l.removing {
        return (tr!("Wird entfernt …", "Removing…").into(), ACCENT, String::new(), 0, true, false);
    }
    if l.looking {
        return (tr!("Wird geprüft …", "Checking…").into(), ACCENT, String::new(), 0, true, false);
    }
    let local = l.local.unwrap_or(Local::NotInstalled);
    let action = match local {
        Local::NotInstalled => 1,
        Local::Installed => 2,
        Local::FoundryMissing => 3,
        Local::FoundryOnly => 4,
    };
    if let Some(why) = &l.failed
        && local != Local::Installed
    {
        return (
            tr!("Fehlgeschlagen", "Failed").into(),
            CRITICAL,
            why.clone(),
            action,
            false,
            false,
        );
    }
    let (status, tone, help) = match local {
        Local::NotInstalled => (tr!("Nicht installiert", "Not installed"), NEUTRAL, String::new()),
        Local::FoundryOnly => (
            tr!("Nicht installiert", "Not installed"),
            NEUTRAL,
            tr!("Foundry Local ist installiert, das Modell fehlt.", "Foundry Local is installed; the model is missing.").into(),
        ),
        Local::Installed => (tr!("Installiert", "Installed"), GOOD, String::new()),
        Local::FoundryMissing => (
            tr!("Foundry fehlt", "Foundry missing"),
            CAUTION,
            tr!(
                "Das Modell liegt noch im Ordner von Foundry Local, aber Foundry Local ist nicht mehr installiert.",
                "The model is still in Foundry Local's folder, but Foundry Local is no longer installed."
            )
            .into(),
        ),
    };
    (status.into(), tone, help, action, false, false)
}

fn gb(bytes: u64) -> String {
    emberwick_core::i18n::fixed(bytes as f64 / 1e9, 1)
}

/// What the confirmation says will happen; `foundry_missing` when only Foundry comes back.
pub fn plan_text(foundry_missing: bool, free: Option<u64>, idle_minutes: u32) -> String {
    let space = match free {
        Some(f) if f < foundry::MODEL_SPACE && !foundry_missing => tr!(
            "Achtung: Auf dem Laufwerk sind nur {free} GB frei, das Modell braucht etwa {need} GB.",
            "Warning: only {free} GB are free on the drive; the model needs about {need} GB.",
            free = gb(f),
            need = gb(foundry::MODEL_SPACE)
        ),
        Some(f) => tr!("Freier Speicher: {free} GB.", "Free disk space: {free} GB.", free = gb(f)),
        None => String::new(),
    };
    let steps = if foundry_missing {
        tr!(
            "Das Modell liegt schon im Ordner von Foundry Local. Installiert wird nur Foundry Local von Microsoft, über winget (Lizenz: proprietär).",
            "The model is already in Foundry Local's folder. Only Foundry Local from Microsoft is installed, through winget (licence: proprietary)."
        )
        .to_string()
    } else {
        tr!(
            "1. Fehlt Foundry Local von Microsoft, wird es über winget installiert (Lizenz: proprietär).\n\
             2. Das Modell Phi-4-mini (MIT-Lizenz) wird heruntergeladen, etwa 3,8 GB. Geladen braucht es etwa 4 GB Arbeitsspeicher.",
            "1. If Foundry Local from Microsoft is missing, it is installed through winget (licence: proprietary).\n\
             2. The model Phi-4-mini (MIT licence) is downloaded, about 3.8 GB. Loaded, it needs about 4 GB of memory."
        )
        .to_string()
    };
    tr!(
        "{steps}\n\nFoundry Local ist danach unter 127.0.0.1:{port} erreichbar und beendet sich nach {idle} Minuten ohne Anfrage. Was schon erledigt ist, wird übersprungen. {space}",
        "{steps}\n\nFoundry Local then answers at 127.0.0.1:{port} and ends after {idle} minutes without a request. Whatever is already done is skipped. {space}",
        steps = steps,
        port = FOUNDRY_PORT,
        idle = idle_minutes,
        space = space
    )
    .trim_end()
    .to_string()
}

/// "Herunterladen …", "Foundry installieren …" and `--install llm`.
pub fn ask_setup(ui: &ManagerWindow) {
    let (busy, local) = LLM.with(|l| {
        let l = l.borrow();
        (l.step.is_some() || l.removing, l.local)
    });
    if busy {
        return;
    }
    if local == Some(Local::Installed) {
        toast(ui, tr!("Phi-4-mini ist schon installiert.", "Phi-4-mini is already installed."), GOOD);
        return;
    }
    let missing = local == Some(Local::FoundryMissing);
    let free = foundry::cache_dir().and_then(|d| emberwick_models::free_disk_space(&d));
    let idle = foundry::idle_minutes(super::with(|c| c.config.runtime.llm.idle_s).unwrap_or(600));
    let (title, button) = if missing {
        (tr!("Foundry Local installieren?", "Install Foundry Local?"), tr!("Installieren", "Install"))
    } else {
        (tr!("Phi-4-mini herunterladen?", "Download Phi-4-mini?"), tr!("Herunterladen", "Download"))
    };
    confirm_with_link(
        ui,
        title,
        &plan_text(missing, free, idle),
        button,
        "llm-setup",
        Some((
            tr!("Lizenz von Foundry Local lesen", "Read Foundry Local's licence"),
            foundry::LICENSE_URL.to_string(),
        )),
    );
}

/// After the confirmation: the steps of `foundry::setup` on a thread.
pub fn setup(ui: &ManagerWindow) {
    if demo_only(ui) {
        return;
    }
    let Some(cancel) = start_job(JOB) else { return };
    LLM.with(|l| {
        let mut l = l.borrow_mut();
        l.step = Some(SetupStep::Check);
        l.failed = None;
    });
    show(ui);
    info!("Lokales Sprachmodell wird eingerichtet");
    let idle = foundry::idle_minutes(super::with(|c| c.config.runtime.llm.idle_s).unwrap_or(600));
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let free = || foundry::cache_dir().and_then(|d| emberwick_models::free_disk_space(&d));
        let w = weak.clone();
        let step = move |s: SetupStep| {
            let _ = w.upgrade_in_event_loop(move |ui| {
                LLM.with(|l| l.borrow_mut().step = Some(s));
                show(&ui);
            });
        };
        let result = foundry::setup(
            &FoundryCli,
            FOUNDRY_PORT,
            idle,
            FOUNDRY_MODEL,
            &free,
            &step,
            &|| cancel.load(Ordering::Relaxed),
        );
        let _ = weak.upgrade_in_event_loop(move |ui| {
            end_job(JOB);
            LLM.with(|l| l.borrow_mut().step = None);
            match result {
                Ok(_) => {
                    LLM.with(|l| l.borrow_mut().local = Some(Local::Installed));
                    toast(
                        &ui,
                        &tr!(
                            "Phi-4-mini ist bereit. Programme erreichen es unter http://127.0.0.1:{port}/v1.",
                            "Phi-4-mini is ready. Programs reach it at http://127.0.0.1:{port}/v1.",
                            port = FOUNDRY_PORT
                        ),
                        GOOD,
                    );
                    show(&ui);
                }
                Err(foundry::Error::Cancelled) => {
                    toast(&ui, tr!("Abgebrochen.", "Cancelled."), NEUTRAL);
                    look(&ui, false);
                }
                Err(foundry::Error::Failed(why) | foundry::Error::Missing(why)) => {
                    warn!("Lokales Sprachmodell: {why}");
                    LLM.with(|l| l.borrow_mut().failed = Some(why.clone()));
                    toast(&ui, &why, CRITICAL);
                    look(&ui, false);
                }
            }
        });
    });
}

fn ask_remove(ui: &ManagerWindow) {
    super::confirm_with_link(
        ui,
        tr!("Phi-4-mini entfernen?", "Remove Phi-4-mini?"),
        &tr!(
            "Das Modell wird aus dem Ordner von Foundry Local gelöscht, etwa 3,8 GB. Programme, die es nutzen, etwa der {assistant} mit dem Anbieter „Foundry Local“, antworten danach nicht mehr, bis du es wieder herunterlädst. Foundry Local selbst bleibt installiert; entfernen lässt es sich in den Windows-Einstellungen unter Apps.",
            "The model is deleted from Foundry Local's folder, about 3.8 GB. Programs that use it, such as the {assistant} with the provider \"Foundry Local\", stop answering until you download it again. Foundry Local itself stays installed; you can remove it in Windows Settings under Apps.",
            assistant = app::ASSISTANT.get()
        ),
        tr!("Entfernen", "Remove"),
        "llm-remove",
        None,
    );
}

/// After the confirmation: `foundry cache remove`.
pub fn remove(ui: &ManagerWindow) {
    if demo_only(ui) {
        return;
    }
    let Some(cancel) = start_job(JOB) else { return };
    LLM.with(|l| {
        let mut l = l.borrow_mut();
        l.removing = true;
        l.failed = None;
    });
    show(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let result = foundry::remove(&FoundryCli, FOUNDRY_MODEL, &|| cancel.load(Ordering::Relaxed));
        let _ = weak.upgrade_in_event_loop(move |ui| {
            end_job(JOB);
            LLM.with(|l| l.borrow_mut().removing = false);
            match result {
                Ok(()) => {
                    LLM.with(|l| l.borrow_mut().local = Some(Local::FoundryOnly));
                    toast(&ui, tr!("Phi-4-mini ist entfernt.", "Phi-4-mini is removed."), NEUTRAL);
                    show(&ui);
                }
                Err(e) => {
                    toast(&ui, &e.to_string(), CRITICAL);
                    look(&ui, true);
                }
            }
        });
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::i18n::{Lang, scoped};

    #[test]
    fn every_state_reads_as_the_plan_says() {
        let _l = scoped(Lang::De);
        let at = |local: Local| state_of(&Llm { local: Some(local), ..Llm::default() });
        assert_eq!((at(Local::NotInstalled).0.as_str(), at(Local::NotInstalled).3), ("Nicht installiert", 1));
        assert_eq!((at(Local::Installed).0.as_str(), at(Local::Installed).1), ("Installiert", GOOD));
        assert_eq!((at(Local::FoundryMissing).0.as_str(), at(Local::FoundryMissing).3), ("Foundry fehlt", 3));
        assert_eq!(at(Local::FoundryOnly).3, 4);
        let installing = state_of(&Llm { step: Some(SetupStep::Install), ..Llm::default() });
        assert_eq!(installing.0, "Foundry wird installiert …");
        assert_eq!(installing.2, SetupStep::Install.label());
        assert!(installing.4 && installing.5);
        let downloading = state_of(&Llm { step: Some(SetupStep::Download), ..Llm::default() });
        assert_eq!(downloading.0, "Wird heruntergeladen …");
        let failed = state_of(&Llm { local: Some(Local::NotInstalled), failed: Some("x".into()), ..Llm::default() });
        assert_eq!((failed.1, failed.2.as_str(), failed.3), (CRITICAL, "x", 1));
        for name in ["none", "foundry", "installed", "loaded", "missing", "installing", "downloading", "failed"] {
            assert!(Demo::parse(name).is_some(), "{name}");
        }
        assert_eq!(Demo::parse("x"), None);
    }

    #[test]
    fn the_confirmation_names_licence_size_port_and_space() {
        let _l = scoped(Lang::De);
        let text = plan_text(false, Some(2_000_000_000), 10);
        for part in ["winget", "Phi-4-mini", "MIT", "3,8 GB", "5273", "10 Minuten", "nur 2,0 GB frei"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let text = plan_text(true, None, 10);
        assert!(text.contains("nur Foundry Local"), "{text}");
        assert!(!text.contains("3,8 GB"), "{text}");
        let _l = scoped(Lang::En);
        assert!(plan_text(false, None, 10).contains("about 3.8 GB"));
    }

    #[test]
    fn the_page_reads_like_a_module_and_offers_what_fits() {
        let _l = scoped(Lang::De);
        let installed = |run| Llm { local: Some(Local::Installed), run, ..Llm::default() };
        let page = page_of(&installed(Some(Run::Running { loaded: true })), 7);
        assert_eq!(page.row.status, "Aktiv · im Arbeitsspeicher");
        assert!(page.row.status_help.contains("7 Minuten"), "{}", page.row.status_help);
        assert!(page.can_unload && !page.row.downloadable && page.row.removable);
        let page = page_of(&installed(Some(Run::Stopped)), 10);
        assert_eq!((page.row.status.as_str(), page.row.tone), ("Bereit", GOOD));
        assert!(!page.can_unload, "nothing to unload");
        let page = page_of(&installed(Some(Run::Running { loaded: false })), 10);
        assert!(page.can_unload, "a running Foundry can be stopped");
        assert_eq!(page_of(&installed(None), 10).row.status, "Wird geprüft …");
        let unloading = Llm { unloading: true, ..installed(Some(Run::Running { loaded: true })) };
        let page = page_of(&unloading, 10);
        assert!(page.row.busy && !page.can_unload && page.unloading);
        // Not installed: the download leads to Modelle; nothing to unload or remove.
        let page = page_of(&Llm { local: Some(Local::NotInstalled), run: Some(Run::Stopped), ..Llm::default() }, 10);
        assert_eq!(page.row.status, "Nicht installiert");
        assert!(page.row.downloadable && !page.row.removable && !page.can_unload);
        assert!(page.row.status_help.contains("Modelle"), "{}", page.row.status_help);
        let page = page_of(&Llm { local: Some(Local::FoundryMissing), ..Llm::default() }, 10);
        assert_eq!(page.row.install_text, "Foundry installieren …");
        // A server that holds the model counts, even if the folder looked empty.
        let page = page_of(&Llm { local: Some(Local::NotInstalled), run: Some(Run::Running { loaded: true }), ..Llm::default() }, 10);
        assert!(page.can_unload && !page.row.downloadable);
        assert_eq!(page.row.users, "", "nobody known");
        let used = Llm { assistant: true, ..installed(Some(Run::Stopped)) };
        assert!(page_of(&used, 10).row.users.contains(app::ASSISTANT.get()));
        // Who asked the runtime comes first; the assistant's program is named once.
        let callers = vec![format!("{} (verbunden)", app::DISPLAY_NAME), "Obsidian".into()];
        let asked = Llm { callers, ..used };
        assert_eq!(page_of(&asked, 10).row.users, format!("{} (verbunden), Obsidian", app::DISPLAY_NAME));
        // Switched off: the runtime starts it for nobody, but a loaded model still counts.
        let off = Llm { off: true, ..installed(Some(Run::Stopped)) };
        let page = page_of(&off, 10);
        assert_eq!((page.row.status.as_str(), page.row.enabled), ("Aus", false));
        assert!(page.row.switch_help.contains("startet das Sprachmodell für kein Programm"), "{}", page.row.switch_help);
        let off_loaded = Llm { off: true, ..installed(Some(Run::Running { loaded: true })) };
        assert!(page_of(&off_loaded, 10).can_unload);
        assert_eq!(page_of(&off_loaded, 10).row.status, "Aktiv · im Arbeitsspeicher");
        for lang in Lang::ALL {
            let _l = scoped(lang);
            let row = page_of(&installed(Some(Run::Stopped)), 10).row;
            assert!(!row.name.is_empty() && !row.description.is_empty() && !row.access_help.is_empty());
        }
    }

    #[test]
    fn a_poll_asks_the_server_only_when_its_answer_may_have_changed() {
        let asked = std::cell::Cell::new(0);
        let ask = |loaded: bool| {
            let asked = &asked;
            move || {
                asked.set(asked.get() + 1);
                loaded
            }
        };
        let fresh = Some(Instant::now());
        assert_eq!(next_run(None, None, false, ask(true)), (Run::Stopped, false));
        assert_eq!(asked.get(), 0, "a closed port needs no command");
        assert_eq!(next_run(Some(Run::Stopped), None, true, ask(false)), (Run::Running { loaded: false }, true));
        let loaded = Some(Run::Running { loaded: true });
        assert_eq!(next_run(loaded, fresh, true, ask(false)), (Run::Running { loaded: true }, false));
        assert_eq!(asked.get(), 1, "a fresh answer is kept");
        let old = Instant::now().checked_sub(ASK_LOADED);
        assert_eq!(next_run(loaded, old, true, ask(false)), (Run::Running { loaded: false }, true));
        let loading = Some(Run::Running { loaded: false });
        let a_while = Instant::now().checked_sub(ASK_LOADING);
        assert_eq!(next_run(loading, a_while, true, ask(true)), (Run::Running { loaded: true }, true));
        assert_eq!(asked.get(), 3);
    }

    #[test]
    fn typed_minutes_are_taken_within_what_foundry_accepts() {
        assert_eq!(idle_minutes_typed(" 15 "), Some(15));
        assert_eq!(idle_minutes_typed("0"), None);
        assert_eq!(idle_minutes_typed("1441"), None);
        assert_eq!(idle_minutes_typed("x"), None);
    }
}
