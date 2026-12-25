//! The group "Lokales Sprachmodell" on the page Models (`docs/ui-plan.md`, 7.5): Phi-4-mini
//! through Foundry Local, installed with winget on the first download. Every command goes
//! through `emberwick_models::foundry`, on a thread of this window.
//!
//! Looking only asks `foundry --version` and probes Foundry's cache folder: asking Foundry
//! for its cache starts its service, so that happens only on "Prüfen" and in the setup.
//! `--demo` shows a fixed state (`--demo-llm`) and runs no command.

use std::cell::RefCell;
use std::sync::atomic::Ordering;

use emberwick_core::config::{FOUNDRY_MODEL, FOUNDRY_PORT};
use emberwick_core::{app, info, tr, warn};
use emberwick_models::foundry::{self, FoundryCli, Local, SetupStep};
use slint::ComponentHandle;

use super::{
    ACCENT, CAUTION, CRITICAL, GOOD, NEUTRAL, confirm_with_link, demo_only, end_job, start_job, toast,
};
use crate::{ManagerWindow, ModelsState};

/// The job id of a setup, a check or a removal.
const JOB: &str = "llm";

/// A state `--demo` shows instead of asking Foundry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Demo {
    State(Local),
    Step(SetupStep),
    Failed,
}

impl Demo {
    /// `--demo-llm none|foundry|installed|missing|installing|downloading|failed`.
    pub fn parse(name: &str) -> Option<Demo> {
        Some(match name {
            "none" => Demo::State(Local::NotInstalled),
            "foundry" => Demo::State(Local::FoundryOnly),
            "installed" => Demo::State(Local::Installed),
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
}

thread_local! {
    static LLM: RefCell<Llm> = RefCell::new(Llm::default());
}

pub fn init(ui: &ManagerWindow, demo: Option<Demo>) {
    LLM.with(|l| {
        let mut l = l.borrow_mut();
        match &demo {
            Some(Demo::State(s)) => l.local = Some(*s),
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
    state.set_llm_note(
        tr!(
            "Programme mit OpenAI-kompatibler Schnittstelle erreichen es unter http://127.0.0.1:{port}, auch der {assistant}. Foundry Local startet, wenn ein Programm fragt, und beendet sich nach {idle} Minuten ohne Anfrage.",
            "Programs with an OpenAI-compatible interface reach it at http://127.0.0.1:{port}, the {assistant} too. Foundry Local starts when a program asks and ends after {idle} minutes without a request.",
            assistant = app::ASSISTANT.get(),
            port = FOUNDRY_PORT,
            idle = foundry::IDLE_MINUTES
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
    show(ui);
}

/// The page Models became visible: look once per window.
pub fn page_shown(ui: &ManagerWindow) {
    let first = LLM.with(|l| {
        let l = l.borrow();
        l.local.is_none() && !l.looking
    });
    if first {
        look(ui, false);
    }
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
    let (status, tone, help, action, busy, cancellable) = LLM.with(|l| {
        let l = l.borrow();
        state_of(&l)
    });
    let state = ui.global::<ModelsState>();
    state.set_llm_status(status.into());
    state.set_llm_tone(tone);
    state.set_llm_help(help.into());
    state.set_llm_action(action);
    state.set_llm_busy(busy);
    state.set_llm_cancellable(cancellable);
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
pub fn plan_text(foundry_missing: bool, free: Option<u64>) -> String {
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
        idle = foundry::IDLE_MINUTES,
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
    let (title, button) = if missing {
        (tr!("Foundry Local installieren?", "Install Foundry Local?"), tr!("Installieren", "Install"))
    } else {
        (tr!("Phi-4-mini herunterladen?", "Download Phi-4-mini?"), tr!("Herunterladen", "Download"))
    };
    confirm_with_link(
        ui,
        title,
        &plan_text(missing, free),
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
                Err(foundry::Error::Failed(why)) => {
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
            "Das Modell wird aus dem Ordner von Foundry Local gelöscht, etwa 3,8 GB. Programme, die es nutzen, etwa der {assistant} mit „Auf diesem Gerät“, antworten danach nicht mehr, bis du es wieder herunterlädst. Foundry Local selbst bleibt installiert; entfernen lässt es sich in den Windows-Einstellungen unter Apps.",
            "The model is deleted from Foundry Local's folder, about 3.8 GB. Programs that use it, such as the {assistant} with \"On this device\", stop answering until you download it again. Foundry Local itself stays installed; you can remove it in Windows Settings under Apps.",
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
        for name in ["none", "foundry", "installed", "missing", "installing", "downloading", "failed"] {
            assert!(Demo::parse(name).is_some(), "{name}");
        }
        assert_eq!(Demo::parse("x"), None);
    }

    #[test]
    fn the_confirmation_names_licence_size_port_and_space() {
        let _l = scoped(Lang::De);
        let text = plan_text(false, Some(2_000_000_000));
        for part in ["winget", "Phi-4-mini", "MIT", "3,8 GB", "5273", "10 Minuten", "nur 2,0 GB frei"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let text = plan_text(true, None);
        assert!(text.contains("nur Foundry Local"), "{text}");
        assert!(!text.contains("3,8 GB"), "{text}");
        let _l = scoped(Lang::En);
        assert!(plan_text(false, None).contains("about 3.8 GB"));
    }
}
