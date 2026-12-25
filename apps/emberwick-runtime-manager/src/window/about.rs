//! The overview's state of the runtime, hints and storage line, and the page Info.

use super::*;
use emberwick_models::PACKAGES;
use crate::{HintRow, InfoFolder, InfoState, OverviewState};

pub fn wire(ui: &ManagerWindow) {
    let w = ui.as_weak();
    ui.global::<InfoState>().on_open_folder(move |id| {
        let Some(ui) = w.upgrade() else { return };
        let opened = folders()
            .into_iter()
            .find(|(i, _, _)| *i == id.as_str())
            .is_some_and(|(_, _, dir)| open_folder(&dir));
        if !opened {
            toast(
                &ui,
                tr!(
                    "Der Ordner lässt sich nicht öffnen.",
                    "Can't open the folder."
                ),
                NEUTRAL,
            );
        }
    });
}

fn folders() -> Vec<(&'static str, &'static str, std::path::PathBuf)> {
    use emberwick_core::paths;
    vec![
        ("logs", tr!("Protokolle", "Logs"), paths::logs_dir()),
        ("data", tr!("Daten", "Data"), paths::data_dir()),
        ("models", tr!("Modelle", "Models"), paths::models_dir()),
    ]
}

/// What does not change while the window is open.
pub fn show_info(ui: &ManagerWindow) {
    let state = ui.global::<InfoState>();
    state.set_version(format!("{} {}", app::RUNTIME_DISPLAY_NAME, env!("CARGO_PKG_VERSION")).into());
    state.set_interface(
        tr!(
            "Programme verbinden sich über die Named Pipe {pipe} (JSON-RPC 2.0); beschrieben ist das in docs/runtime-api.md im Quellcode von {app}.",
            "Programs connect through the named pipe {pipe} (JSON-RPC 2.0); docs/runtime-api.md in the source code of {app} describes it.",
            pipe = emberwick_core::paths::runtime_pipe(),
            app = app::DISPLAY_NAME
        )
        .into(),
    );
    let rows: Vec<InfoFolder> = folders()
        .into_iter()
        .map(|(id, label, dir)| InfoFolder {
            id: id.into(),
            label: label.into(),
            // Explorer opens only what this program may list itself.
            openable: files::check(files::Op::ListDir, &dir).is_ok() && files::is_dir(&dir),
            path: dir.display().to_string().into(),
        })
        .collect();
    state.set_folders(ModelRc::new(VecModel::from(rows)));
    let licenses: Vec<String> = PACKAGES
        .iter()
        .filter(|p| offered(p))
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
    state.set_licenses(licenses.join("\n").into());
}

/// "Läuft · 2 Programme verbunden · 640 MB im Arbeitsspeicher" and its tone.
fn runtime_line(status: Option<&Result<Value, Error>>) -> (String, i32) {
    match status {
        Some(Ok(s)) => {
            // This window is one of the connections.
            let others = s["clients"].as_u64().unwrap_or(1).saturating_sub(1);
            let mut parts = vec![tr!("Läuft", "Running").to_string()];
            parts.push(match others {
                0 => tr!("kein anderes Programm verbunden", "no other program connected").to_string(),
                1 => tr!("1 Programm verbunden", "1 program connected").to_string(),
                n => tr!("{n} Programme verbunden", "{n} programs connected", n = n),
            });
            if let Some(bytes) = s["memory"]["private_bytes"].as_u64() {
                parts.push(tr!(
                    "{size} im Arbeitsspeicher",
                    "{size} in memory",
                    size = human_size(bytes)
                ));
            }
            (parts.join(" · "), GOOD)
        }
        Some(Err(e)) => (
            tr!("Nicht erreichbar: {e}", "Not reachable: {e}", e = problem(e)),
            CRITICAL,
        ),
        None => (tr!("Wird verbunden …", "Connecting…").into(), NEUTRAL),
    }
}

/// What needs a look: modules that cannot load, languages without own voices.
fn hints(status: Option<&Value>, scans: &Scans, config: &Config, mic: Option<&MicAccess>) -> Vec<HintRow> {
    let mut hints = Vec::new();
    // Only while the wake word is on: then a blocked microphone keeps it from listening.
    let wake_on = status
        .and_then(|s| s["modules"]["wakeword"]["enabled"].as_bool())
        .unwrap_or(config.runtime.wakeword.enabled);
    if wake_on && let Some(MicAccess::Blocked(why)) = mic {
        hints.push(HintRow {
            text: tr!(
                "Weckwort: Windows erlaubt das Mikrofon nicht. {why}",
                "Wake word: Windows doesn't allow the microphone. {why}",
                why = why
            )
            .into(),
            severity: 2,
            action: tr!("Windows-Einstellungen öffnen", "Open Windows Settings").into(),
            // Not a page: ui/overview.slint opens the settings.
            page: -1,
            group: SharedString::new(),
        });
    }
    for (i, id) in pages::MODULE_ORDER.iter().enumerate() {
        let Some(m) = Module::by_id(id) else { continue };
        let s = status.map(|s| &s["modules"][m.id]);
        if s.and_then(|s| s["state"].as_str()) == Some("unavailable") {
            let why = s.and_then(|s| s["problem"].as_str()).unwrap_or_default();
            hints.push(HintRow {
                text: format!("{}: {why}", m.name()).into(),
                severity: 2,
                action: tr!("Öffnen", "Open").into(),
                page: i as i32 + 1,
                group: SharedString::new(),
            });
        }
    }
    let speaks = status
        .and_then(|s| s["modules"]["tts"]["enabled"].as_bool())
        .unwrap_or(config.runtime.tts.enabled);
    let without: Vec<String> = emberwick_models::TTS_LANGUAGES
        .iter()
        .filter(|l| config.runtime.speaks(l))
        .filter(|l| {
            !emberwick_models::tts_package(l).is_some_and(|p| scans.of(p).state == State::Complete)
        })
        .map(|l| language_name(l))
        .collect();
    if speaks && !without.is_empty() {
        hints.push(HintRow {
            text: tr!(
                "Sprachausgabe: Für {langs} fehlen eigene Stimmen; vorgelesen wird mit den Stimmen von Windows.",
                "Speech output: own voices for {langs} are missing; Windows voices read aloud instead.",
                langs = without.join(", ")
            )
            .into(),
            severity: 0,
            action: tr!("Modelle", "Models").into(),
            page: pages::MODELS,
            group: "tts".into(),
        });
    }
    hints
}

/// The overview's lines; the version on Info once the runtime named its own.
pub fn show_overview(
    ui: &ManagerWindow,
    status: Option<&Result<Value, Error>>,
    scans: &Scans,
    config: &Config,
    mic: Option<&MicAccess>,
) {
    let state = ui.global::<OverviewState>();
    let (line, tone) = runtime_line(status);
    state.set_runtime(line.into());
    state.set_runtime_tone(tone);
    let ok = status.and_then(|r| r.as_ref().ok());
    let rows = hints(ok, scans, config, mic);
    let model = state.get_hints();
    if model.row_count() != rows.len() || model.iter().zip(&rows).any(|(a, b)| a != *b) {
        state.set_hints(ModelRc::new(VecModel::from(rows)));
    }
    let present: u64 = PACKAGES.iter().map(|p| scans.of(p).present).sum();
    let mut storage = tr!("Modelle {size}", "Models {size}", size = human_size(present));
    if let Some(free) = emberwick_models::free_disk_space(scans.dir()) {
        storage.push_str(&tr!(" · frei {size}", " · {size} free", size = human_size(free)));
    }
    state.set_storage(storage.into());
    if let Some(s) = ok
        && let (Some(version), Some(protocol)) = (s["version"].as_str(), s["protocol"].as_u64())
    {
        ui.global::<InfoState>().set_version(
            tr!(
                "{runtime} {version} · Protokoll {protocol}",
                "{runtime} {version} · protocol {protocol}",
                runtime = app::RUNTIME_DISPLAY_NAME,
                version = version,
                protocol = protocol
            )
            .into(),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_runtime_line_does_not_count_this_window() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let s = |clients: u64| Some(Ok(json!({"clients": clients, "memory": {"private_bytes": 640_000_000}})));
        assert_eq!(runtime_line(s(1).as_ref()).0, "Läuft · kein anderes Programm verbunden · 640 MB im Arbeitsspeicher");
        assert_eq!(runtime_line(s(2).as_ref()).0, "Läuft · 1 Programm verbunden · 640 MB im Arbeitsspeicher");
        assert_eq!(runtime_line(s(3).as_ref()).1, GOOD);
        assert_eq!(runtime_line(None).1, NEUTRAL);
    }

    #[test]
    fn a_blocked_microphone_shows_on_the_overview_while_the_wake_word_is_on() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let dir = files::TestDir::new("manager-hints");
        let scans = Scans::new(dir.path().to_path_buf());
        let config = Config::default();
        let blocked = MicAccess::Blocked("Der Schalter ist aus.".into());
        let status = |on: bool| json!({ "modules": { "wakeword": { "enabled": on } } });
        let mic_hints = |s: &Value, mic: Option<&MicAccess>| -> Vec<HintRow> {
            hints(Some(s), &scans, &config, mic)
                .into_iter()
                .filter(|h| h.page < 0)
                .collect()
        };
        let shown = mic_hints(&status(true), Some(&blocked));
        assert_eq!(shown.len(), 1);
        assert!(shown[0].text.starts_with("Weckwort: Windows erlaubt das Mikrofon nicht."), "{}", shown[0].text);
        assert!(shown[0].text.contains("Der Schalter ist aus."));
        assert_eq!(shown[0].severity, 2);
        assert!(mic_hints(&status(false), Some(&blocked)).is_empty(), "the wake word is off");
        assert!(mic_hints(&status(true), Some(&MicAccess::Allowed)).is_empty());
        assert!(mic_hints(&status(true), None).is_empty());
    }
}
