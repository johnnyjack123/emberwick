//! Info page: version and the app's folders.

use slint::{ComponentHandle, ModelRc, VecModel};

use crate::ui::{self, Severity};
use crate::{AppWindow, InfoPath, InfoState};

fn folders() -> Vec<(&'static str, &'static str, std::path::PathBuf)> {
    use cts_core::paths;
    vec![
        ("logs", "Protokolle", paths::logs_dir()),
        ("data", "Daten (Verlauf, Bilder, Zwischenspeicher)", paths::data_dir()),
        ("config", "Einstellungsdatei", paths::config_dir()),
        ("models", "Modelle", paths::models_dir()),
    ]
}

pub fn init(ui: &AppWindow, renderer: &str) {
    let state = ui.global::<InfoState>();
    state.set_version(format!("Version {}", env!("CARGO_PKG_VERSION")).into());
    state.set_details(
        format!(
            "{} für Windows on ARM · Oberfläche mit Slint ({renderer})",
            cts_core::app::DISPLAY_NAME
        )
        .into(),
    );
    refresh(ui);
    let w = ui.as_weak();
    state.on_open_path(move |id| {
        let Some((_, _, path)) = folders().into_iter().find(|(i, _, _)| *i == id.as_str()) else {
            return;
        };
        // The config folder holds only the file; showing it selected is clearer.
        let target = if id == "config" && cts_core::paths::config_file().is_file() {
            cts_core::paths::config_file()
        } else {
            path
        };
        if !target.exists() || !crate::win::open_in_explorer(&target) {
            ui::toast(&w.unwrap(), "Der Ordner existiert noch nicht.", Severity::Info);
        }
    });
}

pub fn refresh(ui: &AppWindow) {
    let rows: Vec<InfoPath> = folders()
        .into_iter()
        .map(|(id, label, path)| InfoPath {
            id: id.into(),
            label: label.into(),
            exists: path.exists(),
            path: path.display().to_string().into(),
        })
        .collect();
    ui.global::<InfoState>()
        .set_paths(ModelRc::new(VecModel::from(rows)));
}
