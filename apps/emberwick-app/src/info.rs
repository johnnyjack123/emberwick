//! Info on the Allgemein tab: version, the app's folders and the way to the runtime
//! manager.

use emberwick_core::tr;
use slint::{ComponentHandle, ModelRc, VecModel};

use crate::ui::{self, Severity};
use crate::{AppWindow, InfoPath, InfoState};

fn folders() -> Vec<(&'static str, &'static str, std::path::PathBuf)> {
    use emberwick_core::paths;
    vec![
        ("logs", tr!("Protokolle", "Logs"), paths::logs_dir()),
        (
            "data",
            tr!(
                "Daten (Verlauf, Bilder, Zwischenspeicher)",
                "Data (history, images, cache)"
            ),
            paths::data_dir(),
        ),
        (
            "config",
            tr!("Einstellungsdatei", "Settings file"),
            paths::config_dir(),
        ),
        ("models", tr!("Modelle", "Models"), paths::models_dir()),
    ]
}

thread_local! {
    static RENDERER: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

pub fn init(ui: &AppWindow, renderer: &str) {
    let state = ui.global::<InfoState>();
    state.set_version(env!("CARGO_PKG_VERSION").into());
    RENDERER.with(|r| *r.borrow_mut() = renderer.to_string());
    refresh(ui);
    let w = ui.as_weak();
    state.on_open_runtime_manager(move || open_runtime_manager(&w.unwrap(), ""));
    let w = ui.as_weak();
    state.on_start_background(move || start_background(&w.unwrap()));
    let w = ui.as_weak();
    state.on_open_path(move |id| {
        let Some((_, _, path)) = folders().into_iter().find(|(i, _, _)| *i == id.as_str()) else {
            return;
        };
        // The config folder holds only the file; showing it selected is clearer.
        let target = if id == "config" && emberwick_core::files::is_file(emberwick_core::paths::config_file()) {
            emberwick_core::paths::config_file()
        } else {
            path
        };
        if emberwick_core::files::probe(&target).is_none() || !crate::win::open_in_explorer(&target) {
            ui::toast(
                &w.unwrap(),
                tr!(
                    "Der Ordner existiert noch nicht.",
                    "The folder doesn't exist yet."
                ),
                Severity::Info,
            );
        }
    });
}

/// Opens the runtime manager with `args` (e.g. `--page weckwort`); says so if it can't.
pub fn open_runtime_manager(ui: &AppWindow, args: &str) {
    if let Err(e) = spawn_runtime_manager(args) {
        emberwick_core::warn!("Laufzeit-Verwaltung nicht gestartet: {e}");
        ui::toast(
            ui,
            &tr!(
                "{runtime} lässt sich nicht öffnen: {e}",
                "Can't open {runtime}: {e}",
                runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME,
                e = e
            ),
            Severity::Warning,
        );
    }
}

/// The installed runtime manager, else the one next to this program (a build folder).
pub fn spawn_runtime_manager(args: &str) -> Result<(), String> {
    use emberwick_core::app;
    let beside = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join(app::MANAGER_EXE_NAME)));
    let exe = emberwick_runtime_client::registered_path(app::RUNTIME_REG_MANAGER)
        .into_iter()
        .chain(beside)
        .find(|p| emberwick_core::files::probe(p) == Some(emberwick_core::files::Kind::File))
        .ok_or_else(|| tr!("nicht installiert", "not installed").to_string())?;
    emberwick_runtime_client::spawn_program(&exe, args, Default::default())
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// What Allgemein says about the background process.
fn background_text(running: bool, starting: bool, memory: Option<u64>) -> String {
    if starting {
        return tr!("Wird gestartet …", "Starting…").into();
    }
    match (running, memory) {
        (true, Some(bytes)) => tr!(
            "Läuft · {size}",
            "Running · {size}",
            size = emberwick_models::human_size(bytes)
        ),
        (true, None) => tr!("Läuft", "Running").into(),
        (false, _) => tr!(
            "Läuft nicht. Tastenkürzel, Copilot-Taste und Weckwort reagieren nicht.",
            "Not running. Shortcuts, the Copilot key and the wake word don't respond."
        )
        .into(),
    }
}

fn show_background(ui: &AppWindow) {
    let state = ui.global::<InfoState>();
    let running = crate::daemon::running();
    let memory = if running { crate::daemon::memory() } else { None };
    let text = background_text(running, state.get_background_starting(), memory);
    state.set_background_running(running);
    if state.get_background_state() != text.as_str() {
        state.set_background_state(text.into());
    }
}

thread_local! {
    static BACKGROUND_TIMER: slint::Timer = slint::Timer::default();
}

/// Keeps the state of the background process current while Allgemein is visible: it
/// may end while the app is open.
fn watch_background(ui: &AppWindow) {
    show_background(ui);
    let weak = ui.as_weak();
    BACKGROUND_TIMER.with(|t| {
        t.start(
            slint::TimerMode::Repeated,
            std::time::Duration::from_secs(2),
            move || {
                let Some(ui) = weak.upgrade() else { return };
                if ui.global::<crate::AppState>().get_page() == crate::page::GENERAL {
                    show_background(&ui);
                } else {
                    BACKGROUND_TIMER.with(slint::Timer::stop);
                }
            },
        )
    });
}

/// "Starten" in Allgemein and in the toast after saving.
pub fn start_background(ui: &AppWindow) {
    let state = ui.global::<InfoState>();
    if state.get_background_starting() {
        return;
    }
    state.set_background_starting(true);
    show_background(ui);
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let mut running = crate::daemon::start_now();
        if running {
            // It creates its mutex first thing; a few seconds cover a slow start.
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
            while !crate::daemon::running() && std::time::Instant::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            running = crate::daemon::running();
        }
        let _ = weak.upgrade_in_event_loop(move |ui| {
            ui.global::<InfoState>().set_background_starting(false);
            show_background(&ui);
            if running {
                ui::toast(
                    &ui,
                    &tr!(
                        "{app} läuft im Hintergrund.",
                        "{app} is running in the background.",
                        app = emberwick_core::app::DISPLAY_NAME
                    ),
                    Severity::Success,
                );
            } else {
                ui::toast(
                    &ui,
                    &tr!(
                        "{app} ließ sich nicht im Hintergrund starten. Mehr dazu steht im Protokoll.",
                        "{app} couldn't start in the background. The log has the details.",
                        app = emberwick_core::app::DISPLAY_NAME
                    ),
                    Severity::Warning,
                );
            }
        });
    });
}

pub fn refresh(ui: &AppWindow) {
    watch_background(ui);
    let renderer = RENDERER.with(|r| r.borrow().clone());
    ui.global::<InfoState>().set_details(
        tr!(
            "{name} für Windows on ARM · Oberfläche mit Slint ({renderer})",
            "{name} for Windows on Arm · UI built with Slint ({renderer})",
            name = emberwick_core::app::DISPLAY_NAME,
            renderer = renderer
        )
        .into(),
    );
    let licenses: Vec<String> = emberwick_models::PACKAGES
        .iter()
        .map(|p| {
            tr!(
                "{name}: {source}, Lizenz {license}",
                "{name}: {source}, licence {license}",
                name = p.name.get(),
                source = p.source.get(),
                license = p.license
            )
        })
        .collect();
    ui.global::<InfoState>()
        .set_licenses(licenses.join("\n").into());
    let rows: Vec<InfoPath> = folders()
        .into_iter()
        .map(|(id, label, path)| InfoPath {
            id: id.into(),
            label: label.into(),
            // Only whether it is there: a folder may lie outside this process's roots.
            exists: emberwick_core::files::probe(&path).is_some(),
            path: path.display().to_string().into(),
        })
        .collect();
    ui.global::<InfoState>()
        .set_paths(ModelRc::new(VecModel::from(rows)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::i18n::{Lang, scoped};

    #[test]
    fn the_background_line_says_what_stops_working() {
        let _de = scoped(Lang::De);
        assert_eq!(background_text(true, false, Some(2_900_000)), "Läuft · 2,9 MB");
        assert_eq!(background_text(true, false, None), "Läuft");
        assert!(background_text(false, false, None).contains("Tastenkürzel"));
        assert_eq!(background_text(false, true, None), "Wird gestartet …");
        drop(_de);
        let _en = scoped(Lang::En);
        assert_eq!(background_text(true, false, Some(2_900_000)), "Running · 2.9 MB");
        assert!(background_text(false, false, None).starts_with("Not running."));
    }
}
