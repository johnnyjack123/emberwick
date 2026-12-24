//! "Set up Foundry Local" on the assistant tab: after the user confirmed what
//! will happen, installs Foundry Local through winget, sets its port and idle
//! time and downloads the model ([`emberwick_net::foundry::setup`]), then fills
//! in the provider entry. Runs on a thread of this app; the background process
//! is not involved. Nothing is downloaded and run as a script: winget installs
//! the signed package by its exact id.

use std::cell::RefCell;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use emberwick_core::config::{FOUNDRY_MODEL, FOUNDRY_PORT};
use emberwick_core::tr;
use emberwick_net::foundry::{self, FoundryCli, SetupStep};
use slint::ComponentHandle;

use crate::AppWindow;
use crate::SettingRow;
use crate::ui::{self, Severity};

/// Dialog action of the confirmation.
pub const ACTION: &str = "foundry-setup";

#[derive(Default)]
struct State {
    /// The provider entry the setup fills in.
    provider: String,
    running: Option<Arc<AtomicBool>>,
    step: Option<SetupStep>,
    /// Last outcome: text and 1 good / 2 problem.
    result: Option<(String, i32)>,
}

thread_local! {
    static STATE: RefCell<State> = RefCell::new(State::default());
}

pub fn busy() -> bool {
    STATE.with(|s| s.borrow().running.is_some())
}

/// Where Foundry keeps models, for the free space: its own default, since
/// asking Foundry needs it installed.
fn cache_dir() -> Option<PathBuf> {
    std::env::var_os("USERPROFILE").map(|home| PathBuf::from(home).join(".foundry").join("cache").join("models"))
}

fn free_bytes() -> Option<u64> {
    cache_dir().and_then(|d| emberwick_models::free_disk_space(&d))
}

fn gb(bytes: u64) -> String {
    emberwick_core::i18n::fixed(bytes as f64 / 1e9, 1)
}

/// What the confirmation says will happen.
pub fn plan_text(free: Option<u64>) -> String {
    let space = match free {
        Some(f) if f < foundry::MODEL_SPACE => tr!(
            "Achtung: Auf dem Laufwerk sind nur {free} GB frei, das Modell braucht etwa {need} GB.",
            "Warning: only {free} GB are free on the drive; the model needs about {need} GB.",
            free = gb(f),
            need = gb(foundry::MODEL_SPACE)
        ),
        Some(f) => tr!("Freier Speicher: {free} GB.", "Free disk space: {free} GB.", free = gb(f)),
        None => String::new(),
    };
    tr!(
        "1. Foundry Local von Microsoft wird über winget installiert. Lizenz: proprietär, Bedingungen unter {license}\n\
         2. Das Modell Phi-4-mini (MIT-Lizenz) wird heruntergeladen, etwa 3,8 GB. Geladen braucht es etwa 4 GB Arbeitsspeicher.\n\
         3. Foundry Local bekommt den festen Port {port} und beendet sich nach {idle} Minuten ohne Frage.\n\
         4. Dieser Eintrag wird ausgefüllt und ausgewählt; gespeichert wird mit „Speichern“.\n\n\
         Was schon erledigt ist, wird übersprungen. {space}",
        "1. Foundry Local from Microsoft is installed through winget. License: proprietary, terms at {license}\n\
         2. The model Phi-4-mini (MIT license) is downloaded, about 3.8 GB. Loaded, it needs about 4 GB of memory.\n\
         3. Foundry Local gets the fixed port {port} and stops after {idle} minutes without a question.\n\
         4. This entry is filled in and selected; \"Save\" keeps it.\n\n\
         Whatever is already done is skipped. {space}",
        license = foundry::LICENSE_URL,
        port = FOUNDRY_PORT,
        idle = foundry::IDLE_MINUTES,
        space = space
    )
    .trim_end()
    .to_string()
}

/// The button: asks first, or cancels a running setup.
pub fn clicked(ui: &AppWindow, provider: &str) {
    if let Some(cancel) = STATE.with(|s| s.borrow().running.clone()) {
        cancel.store(true, Ordering::Relaxed);
        return;
    }
    STATE.with(|s| s.borrow_mut().provider = provider.to_string());
    ui::confirm(
        ui,
        tr!("Foundry Local einrichten?", "Set up Foundry Local?"),
        &plan_text(free_bytes()),
        tr!("Einrichten", "Set up"),
        ACTION,
    );
}

/// After the confirmation: runs the steps on a thread.
pub fn confirmed(ui: &AppWindow) {
    let cancel = Arc::new(AtomicBool::new(false));
    let started = STATE.with(|s| {
        let mut s = s.borrow_mut();
        if s.running.is_some() {
            return false;
        }
        s.running = Some(cancel.clone());
        s.step = Some(SetupStep::Check);
        s.result = None;
        true
    });
    if !started {
        return;
    }
    emberwick_core::info!("Foundry Local wird eingerichtet");
    crate::settings::refresh_setup();
    let weak = ui.as_weak();
    let spawned = std::thread::Builder::new()
        .name("foundry-setup".into())
        .spawn(move || {
            let step = |step: SetupStep| {
                let _ = weak.upgrade_in_event_loop(move |_| {
                    STATE.with(|s| s.borrow_mut().step = Some(step));
                    crate::settings::refresh_setup();
                });
            };
            let result = foundry::setup(
                &FoundryCli,
                FOUNDRY_PORT,
                FOUNDRY_MODEL,
                &free_bytes,
                &step,
                &|| cancel.load(Ordering::Relaxed),
            );
            let _ = weak.upgrade_in_event_loop(move |ui| finished(&ui, result));
        });
    if let Err(e) = spawned {
        finished(ui, Err(emberwick_net::Error::LocalServer(e.to_string())));
    }
}

fn finished(ui: &AppWindow, result: Result<foundry::SetupReport, emberwick_net::Error>) {
    let provider = STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.running = None;
        s.step = None;
        s.provider.clone()
    });
    let (text, kind) = match result {
        Ok(report) => {
            emberwick_core::info!("Foundry Local eingerichtet: {report:?}");
            crate::settings::foundry_ready(ui, &provider);
            ui::toast(
                ui,
                tr!(
                    "Foundry Local ist eingerichtet. Mit „Speichern“ übernehmen.",
                    "Foundry Local is set up. Select \"Save\" to keep it."
                ),
                Severity::Success,
            );
            let text = if report.installed_before && report.configured_before && report.cached_before {
                tr!(
                    "Alles war schon eingerichtet; der Eintrag ist ausgefüllt.",
                    "Everything was already set up; the entry is filled in."
                )
            } else {
                tr!("Eingerichtet.", "Set up.")
            };
            (text.to_string(), 1)
        }
        Err(emberwick_net::Error::Cancelled) => (tr!("Abgebrochen.", "Cancelled.").to_string(), 0),
        Err(e) => {
            emberwick_core::warn!("Foundry Local nicht eingerichtet: {e}");
            (e.to_string(), 2)
        }
    };
    STATE.with(|s| s.borrow_mut().result = Some((text, kind)));
    crate::settings::refresh_setup();
}

/// Fills the setup card (kind 13) of the provider being edited.
pub fn fill_row(row: &mut SettingRow, provider: &str) {
    row.kind = 13;
    row.key = provider.into();
    row.label = tr!("Foundry Local einrichten", "Set up Foundry Local").into();
    row.help = tr!(
        "Installiert Foundry Local über winget, lädt Phi-4-mini herunter und stellt Port und Leerlauf ein. Vorher siehst du, was genau passiert.",
        "Installs Foundry Local through winget, downloads Phi-4-mini and sets the port and idle time. You see exactly what happens first."
    )
    .into();
    STATE.with(|s| {
        let s = s.borrow();
        row.busy = s.running.is_some();
        let (note, kind) = match (s.step, &s.result) {
            (Some(step), _) => (step.label().to_string(), 0),
            (None, Some((text, kind))) => (text.clone(), *kind),
            (None, None) => (String::new(), 0),
        };
        row.note = note.into();
        row.note_kind = kind;
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_plan_names_license_model_space_and_settings() {
        let _de = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let text = plan_text(Some(2_000_000_000));
        for part in [foundry::LICENSE_URL, "Phi-4-mini", "MIT", "5273", "10 Minuten", "nur 2,0 GB frei"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        let _en = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        assert!(plan_text(Some(200_000_000_000)).ends_with("Free disk space: 200.0 GB."));
        assert!(!plan_text(None).contains("Free disk space"), "no line without a figure");
    }
}
