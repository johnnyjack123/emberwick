//! The provider "Auf diesem Gerät" (Foundry Local): a state line under its settings, like a
//! module's (`docs/ui-plan.md`, 7.5). Foundry Local and its model are installed only in
//! {Runtime} under Modelle (`--install llm`), so there is one place for downloads.
//!
//! Looking asks `foundry --version` and Foundry's cache folder, as {Runtime} does when its
//! page shows: neither starts Foundry's service, and nothing here runs winget. Development
//! runs never call Foundry at all.

use std::cell::RefCell;

use emberwick_core::app::RUNTIME_DISPLAY_NAME;
use emberwick_core::{info, tr};
use emberwick_models::foundry::{self, FoundryCli, Local};
use emberwick_models::human_size;
use slint::ComponentHandle;

use crate::{AppWindow, ModuleLine, NeedsState};

/// `ModuleLine.id` of the line: the buttons lead to {Runtime}'s Modelle (needs.rs).
pub const ID: &str = "llm";

/// `Glyph.robot` of the shared theme, which Rust can't read from Slint.
const ROBOT: &str = "\u{E99A}";

/// What `--llm-demo` shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Look(pub Local);

impl Look {
    pub fn parse(s: &str) -> Option<Look> {
        Some(Look(match s {
            "none" => Local::NotInstalled,
            "foundry" => Local::FoundryOnly,
            "installed" => Local::Installed,
            "missing" => Local::FoundryMissing,
            _ => return None,
        }))
    }
}

struct Ctl {
    /// Fixed in demo and development runs.
    fixed: Option<Local>,
    local: Option<Local>,
    looking: bool,
}

thread_local! {
    static CTL: RefCell<Option<Ctl>> = const { RefCell::new(None) };
}

fn with<R>(f: impl FnOnce(&mut Ctl) -> R) -> Option<R> {
    CTL.with(|c| c.borrow_mut().as_mut().map(f))
}

/// `ask_foundry` is off in development runs; without a demo they show "not installed".
pub fn init(ui: &AppWindow, demo: Option<Look>, ask_foundry: bool) {
    let fixed = demo.map(|d| d.0).or((!ask_foundry).then_some(Local::NotInstalled));
    CTL.with(|c| {
        *c.borrow_mut() = Some(Ctl {
            fixed,
            local: fixed,
            looking: false,
        })
    });
    show(ui);
}

/// Antworten became visible or got the focus back: look again, if a provider runs on
/// Foundry Local; the user may come back from loading the model in {Runtime}.
pub fn refresh(ui: &AppWindow) {
    let uses_foundry = emberwick_core::config::Config::load()
        .config
        .assistant
        .providers
        .iter()
        .any(|p| p.local_server() == emberwick_core::config::LocalServer::Foundry)
        || crate::settings::edits_foundry();
    if !uses_foundry {
        return;
    }
    let start = with(|c| c.fixed.is_none() && !std::mem::replace(&mut c.looking, true)).unwrap_or(false);
    if !start {
        show(ui);
        return;
    }
    show(ui);
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new().name("foundry-look".into()).spawn(move || {
        let installed = foundry::installed(&FoundryCli, &|| false);
        let cached = foundry::cache_dir().is_some_and(|d| foundry::cached_on_disk(&d));
        let local = foundry::local(installed, cached);
        info!("Lokales Sprachmodell: {local:?}");
        let _ = weak.upgrade_in_event_loop(move |ui| {
            with(|c| {
                c.looking = false;
                c.local = Some(local);
            });
            show(&ui);
        });
    });
    if spawned.is_err() {
        with(|c| c.looking = false);
    }
}

/// Texts in the current language after it changed.
pub fn relabel(ui: &AppWindow) {
    show(ui);
}

fn show(ui: &AppWindow) {
    let Some((local, looking)) = with(|c| (c.local, c.looking)) else { return };
    let line = line(local, looking);
    let state = ui.global::<NeedsState>();
    if state.get_llm() != line {
        state.set_llm(line);
    }
}

/// The line: the model's state and, unless it is there, the way to {Runtime}.
fn line(local: Option<Local>, looking: bool) -> ModuleLine {
    const GOOD: i32 = 1;
    const CAUTION: i32 = 2;
    const INFO: i32 = 4;
    let load = tr!("In {runtime} laden", "Get it in {runtime}", runtime = RUNTIME_DISPLAY_NAME);
    let (status, tone, help, action): (String, i32, String, String) = match (local, looking) {
        (None, _) | (_, true) => (tr!("Wird geprüft …", "Checking…").into(), INFO, String::new(), String::new()),
        (Some(Local::Installed), _) => (
            tr!("Installiert", "Installed").into(),
            GOOD,
            tr!(
                "Läuft auf diesem Gerät über Foundry Local von Microsoft. Es startet mit der ersten Frage und beendet sich nach {minutes} Minuten ohne Frage.",
                "Runs on this device through Foundry Local from Microsoft. It starts with the first question and stops after {minutes} minutes without one.",
                minutes = foundry::IDLE_MINUTES
            ),
            String::new(),
        ),
        (Some(Local::FoundryOnly), _) => (
            tr!("Nicht installiert", "Not installed").into(),
            CAUTION,
            tr!(
                "Foundry Local ist installiert, das Modell fehlt ({size}).",
                "Foundry Local is installed; the model is missing ({size}).",
                size = human_size(foundry::MODEL_SPACE)
            ),
            load,
        ),
        (Some(Local::FoundryMissing), _) => (
            tr!("Foundry fehlt", "Foundry missing").into(),
            CAUTION,
            tr!(
                "Das Modell liegt noch im Ordner von Foundry Local, aber Foundry Local ist nicht mehr installiert.",
                "The model is still in Foundry Local's folder, but Foundry Local is no longer installed."
            )
            .into(),
            load,
        ),
        (Some(Local::NotInstalled), _) => (
            tr!("Nicht installiert", "Not installed").into(),
            CAUTION,
            tr!(
                "Antworten kommen dann von Phi-4-mini über Foundry Local von Microsoft, offline auf diesem Gerät. Beides lädst du in {runtime} unter „Modelle“ ({size}).",
                "Answers then come from Phi-4-mini through Foundry Local from Microsoft, offline on this device. You get both in {runtime} under Models ({size}).",
                runtime = RUNTIME_DISPLAY_NAME,
                size = human_size(foundry::MODEL_SPACE)
            ),
            load,
        ),
    };
    ModuleLine {
        id: ID.into(),
        glyph: ROBOT.into(),
        name: tr!("Lokales Sprachmodell", "Local language model").into(),
        status: status.into(),
        tone,
        help: help.into(),
        action: action.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::i18n::{Lang, scoped};

    #[test]
    fn every_state_reads_in_both_languages_and_leads_to_the_runtime() {
        for lang in Lang::ALL {
            let _l = scoped(lang);
            for local in [Local::NotInstalled, Local::FoundryOnly, Local::Installed, Local::FoundryMissing] {
                let l = line(Some(local), false);
                assert!(!l.status.is_empty() && !l.help.is_empty(), "{local:?}");
                assert_eq!(l.action.is_empty(), local == Local::Installed, "{local:?}");
                if !l.action.is_empty() {
                    assert!(l.action.contains(RUNTIME_DISPLAY_NAME));
                }
                assert_eq!(l.id, ID);
            }
            assert!(line(None, false).action.is_empty());
            assert_eq!(line(Some(Local::Installed), true).tone, 4, "looking");
        }
    }

    #[test]
    fn the_demo_names_every_state() {
        assert_eq!(Look::parse("none"), Some(Look(Local::NotInstalled)));
        assert_eq!(Look::parse("foundry"), Some(Look(Local::FoundryOnly)));
        assert_eq!(Look::parse("installed"), Some(Look(Local::Installed)));
        assert_eq!(Look::parse("missing"), Some(Look(Local::FoundryMissing)));
        assert_eq!(Look::parse("x"), None);
    }
}
