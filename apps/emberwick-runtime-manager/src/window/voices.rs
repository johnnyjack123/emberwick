//! The voices on the module page Sprachausgabe: what `tts.voices` lists, own voices and
//! those of Windows, each with a sample.

use super::*;
use crate::VoiceRow;

pub fn wire(ui: &ManagerWindow) {
    let w = ui.as_weak();
    ui.global::<VoicesState>().on_preview(move |id| {
        if let Some(ui) = w.upgrade() {
            preview(&ui, &id);
        }
    });
}

/// Asks the runtime for its voices; once per visit of the page, it reads the disk.
pub fn load(ui: &ManagerWindow) {
    let weak = ui.as_weak();
    with(|c| {
        c.worker.run(move |rpc| {
            let r = rpc.call(method::TTS_VOICES, json!({}));
            let _ = weak.upgrade_in_event_loop(move |ui| {
                let state = ui.global::<VoicesState>();
                match r {
                    Ok(v) => {
                        with(|c| rows::update_eq(&c.voices, rows(&v)));
                        state.set_problem(if v["voices"].as_array().is_some_and(|l| !l.is_empty()) {
                            SharedString::new()
                        } else {
                            tr!(
                                "Keine Stimme installiert. Windows bringt Stimmen mit dem Sprachpaket mit (Einstellungen › Zeit und Sprache › Sprache).",
                                "No voice installed. Windows brings voices with the language pack (Settings › Time & language › Language)."
                            )
                            .into()
                        });
                    }
                    Err(e) => state.set_problem(
                        tr!(
                            "Die Stimmen lassen sich nicht lesen: {e}",
                            "Can't read the voices: {e}",
                            e = problem(&e)
                        )
                        .into(),
                    ),
                }
                state.set_loaded(true);
            });
        })
    });
}

/// "de-DE" → "Deutsch"; languages the app does not offer keep their tag.
fn language(tag: &str) -> String {
    let code = tag.split('-').next().unwrap_or_default();
    if emberwick_models::TTS_LANGUAGES.contains(&code) {
        language_name(code)
    } else {
        tag.to_string()
    }
}

/// Own voices first, the app's languages first, then by name.
fn rows(v: &Value) -> Vec<VoiceRow> {
    let defaults: Vec<&str> = v["defaults"]
        .as_object()
        .map(|o| o.values().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let mut voices: Vec<&Value> = v["voices"].as_array().into_iter().flatten().collect();
    let rank = |x: &Value| {
        let code = x["language"].as_str().unwrap_or_default().split('-').next().unwrap_or_default().to_string();
        let offered = emberwick_models::TTS_LANGUAGES
            .iter()
            .position(|l| *l == code)
            .unwrap_or(usize::MAX);
        (offered, code, x["engine"] != "pocket", x["name"].as_str().unwrap_or_default().to_string())
    };
    voices.sort_by_key(|x| rank(x));
    voices
        .iter()
        .map(|x| {
            let id = x["id"].as_str().unwrap_or_default();
            let mut detail = vec![language(x["language"].as_str().unwrap_or_default())];
            detail.push(if x["engine"] == "pocket" {
                tr!("eigene Stimme", "own voice").to_string()
            } else {
                tr!("Stimme von Windows", "Windows voice").to_string()
            });
            if defaults.contains(&id) {
                detail.push(tr!("Standard", "Default").to_string());
            }
            VoiceRow {
                id: id.into(),
                name: x["name"].as_str().unwrap_or_default().into(),
                detail: detail.join(" · ").into(),
            }
        })
        .collect()
}

/// Reads a sentence with voice `id`; a new sample replaces the last one.
fn preview(ui: &ManagerWindow, id: &str) {
    let german = id.contains(":de-");
    let text = if german {
        "Hallo, so klinge ich, wenn ich dir etwas vorlese."
    } else {
        "Hello, this is how I sound when I read something to you."
    };
    let params = json!({ "text": text, "format": "text", "voice": id });
    let weak = ui.as_weak();
    with(|c| {
        c.worker.run(move |rpc| {
            let r = rpc.call(method::TTS_SPEAK, params);
            if let Err(e) = r {
                let _ = weak.upgrade_in_event_loop(move |ui| toast(&ui, &problem(&e), CAUTION));
            }
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn own_voices_and_the_defaults_come_first() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let v = json!({
            "voices": [
                {"id": "onecore:fr-FR:Julie", "name": "Julie", "language": "fr-FR", "engine": "onecore"},
                {"id": "onecore:de-DE:Katja", "name": "Katja", "language": "de-DE", "engine": "onecore"},
                {"id": "pocket:en-US:george", "name": "George", "language": "en-US", "engine": "pocket"},
                {"id": "pocket:de-DE:george", "name": "George", "language": "de-DE", "engine": "pocket"},
            ],
            "defaults": {"de": "pocket:de-DE:george", "en": "pocket:en-US:george"},
        });
        let rows = rows(&v);
        let ids: Vec<&str> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            ["pocket:de-DE:george", "onecore:de-DE:Katja", "pocket:en-US:george", "onecore:fr-FR:Julie"]
        );
        assert_eq!(rows[0].detail, "Deutsch · eigene Stimme · Standard");
        assert_eq!(rows[1].detail, "Deutsch · Stimme von Windows");
        assert_eq!(rows[3].detail, "fr-FR · Stimme von Windows");
    }
}
