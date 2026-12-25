//! The wake words on the module page Weckwort: who recorded each, how often it triggered,
//! and the programs it is shared with and with which consents; revoking either consent,
//! the sensitivity and deleting a phrase. The manager may change every phrase. The page
//! Programme shows the same consents per program.

use emberwick_core::config::WakeSensitivity;
use slint::{Model, ModelRc, SharedString, VecModel};

use super::*;
use crate::{WakeAppRow, WakeWordRow, WakeWordsState};

/// Pages that show wake words or count their programs: only there is the list worth
/// asking for on every refresh.
pub fn wanted_on(page: i32) -> bool {
    page == pages::OVERVIEW || page == pages::PROGRAMS || pages::module_at(page) == Some("wakeword")
}

pub fn wanted(ui: &ManagerWindow) -> bool {
    wanted_on(ui.global::<ManagerState>().get_page())
}

pub fn init(ui: &ManagerWindow) {
    let state = ui.global::<WakeWordsState>();
    let names: Vec<SharedString> = WakeSensitivity::ALL
        .iter()
        .map(|s| SharedString::from(s.label()))
        .collect();
    state.set_sensitivities(ModelRc::new(VecModel::from(names)));
    let w = ui.as_weak();
    state.on_revoke(move |id, app, audio| {
        if let Some(ui) = w.upgrade() {
            ask_revoke(&ui, &id, &app, audio);
        }
    });
    let w = ui.as_weak();
    state.on_set_sensitivity(move |id, i| {
        if let Some(ui) = w.upgrade() {
            set_sensitivity(&ui, &id, i);
        }
    });
    let w = ui.as_weak();
    state.on_delete(move |id| {
        if let Some(ui) = w.upgrade() {
            ask_delete(&ui, &id);
        }
    });
}

/// What `runtime.wakeword.list` reported.
pub fn show(ui: &ManagerWindow, model: &VecModel<WakeWordRow>, list: Option<&Result<Value, Error>>) {
    let state = ui.global::<WakeWordsState>();
    let Some(Ok(v)) = list else {
        // Unknown: keep what is shown, unless the runtime refused.
        if let Some(Err(_)) = list {
            state.set_loaded(false);
        }
        return;
    };
    rows::update(model, phrase_rows(v), |a, b| {
        (&a.id, &a.name, &a.recorded, &a.stats, a.sensitivity) == (&b.id, &b.name, &b.recorded, &b.stats, b.sensitivity)
            && rows::same_rows(&a.apps, &b.apps)
    });
    state.set_loaded(true);
}

fn sensitivity_index(s: &str) -> i32 {
    WakeSensitivity::ALL
        .iter()
        .position(|x| x.as_str() == s)
        .map_or(1, |i| i as i32)
}

/// The program of an approval without its date, origin and state: what
/// `runtime.wakeword.revoke` takes back.
pub fn identity(a: &Value) -> Value {
    json!({ "name": a["name"], "exe": a["exe"] })
}

/// What a program may do with a wake word, and whether that includes the audio.
pub fn consents(a: &Value) -> (String, bool) {
    let has = |g: &str| {
        a["consents"]
            .as_array()
            .is_some_and(|c| c.iter().any(|x| x == g))
    };
    let audio = has("audio");
    let text = match (has("notify"), audio) {
        (true, true) => tr!(
            "Erfährt vom Weckwort und hört, was du danach sagst",
            "Is told about the wake word and hears what you say next"
        ),
        (true, false) => tr!("Erfährt vom Weckwort", "Is told about the wake word"),
        _ => tr!("Keine Freigabe", "Nothing shared"),
    };
    (text.to_string(), audio)
}

/// "Freigegeben am 24.12.2026, 14:05"
pub fn since(a: &Value) -> String {
    let when = a["approved_ms"].as_i64().map(format::when).unwrap_or_default();
    if a["via"] == "dev-auto-approve" {
        tr!(
            "Ohne Rückfrage freigegeben (Entwicklung) am {when}",
            "Approved without asking (development) on {when}",
            when = when
        )
    } else {
        tr!("Freigegeben am {when}", "Approved on {when}", when = when)
    }
}

fn phrase_rows(v: &Value) -> Vec<WakeWordRow> {
    v["phrases"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let d = &p["details"];
            let takes = d["takes"].as_u64().unwrap_or(0);
            let recorded = match p["recorded_by"]["name"].as_str() {
                Some(name) => tr!(
                    "Aufgenommen mit „{app}“ · {n} Aufnahmen",
                    "Recorded with \"{app}\" · {n} recordings",
                    app = format::app_name(name),
                    n = takes
                ),
                None => tr!("{n} Aufnahmen", "{n} recordings", n = takes),
            };
            let (total, wrong) = (
                p["detections_7d"].as_u64().unwrap_or(0),
                p["false_triggers_7d"].as_u64().unwrap_or(0),
            );
            let stats = if total == 0 {
                tr!(
                    "In den letzten 7 Tagen nicht ausgelöst",
                    "Not triggered in the last 7 days"
                )
                .to_string()
            } else {
                tr!(
                    "In den letzten 7 Tagen {total}× ausgelöst, davon {wrong}× vermutlich versehentlich",
                    "Triggered {total} times in the last 7 days, {wrong} of them probably by mistake",
                    total = total,
                    wrong = wrong
                )
            };
            let apps: Vec<WakeAppRow> = p["apps"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| {
                    let (consents, audio) = consents(a);
                    let since = since(a);
                    WakeAppRow {
                        name: format::app_name(a["name"].as_str().unwrap_or_default()).into(),
                        exe: a["exe"].as_str().unwrap_or_default().into(),
                        consents: consents.into(),
                        since: since.into(),
                        audio,
                        listening: a["listening"] == true,
                        app: identity(a).to_string().into(),
                    }
                })
                .collect();
            WakeWordRow {
                id: p["id"].as_str().unwrap_or_default().into(),
                name: p["phrase"].as_str().unwrap_or_default().into(),
                recorded: recorded.into(),
                stats: stats.into(),
                sensitivity: sensitivity_index(d["sensitivity"].as_str().unwrap_or("normal")),
                apps: ModelRc::new(VecModel::from(apps)),
            }
        })
        .collect()
}

fn phrase_name(ui: &ManagerWindow, id: &str) -> String {
    ui.global::<WakeWordsState>()
        .get_phrases()
        .iter()
        .find(|p| p.id == id)
        .map(|p| p.name.to_string())
        .unwrap_or_default()
}

fn ask_revoke(ui: &ManagerWindow, id: &str, app: &str, audio: bool) {
    let name = serde_json::from_str::<Value>(app)
        .ok()
        .and_then(|a| a["name"].as_str().map(str::to_string))
        .unwrap_or_default();
    let (app_name, phrase) = (format::app_name(&name), phrase_name(ui, id));
    let (title, text) = if audio {
        (
            tr!("Ton entziehen?", "Take back the audio?"),
            tr!(
                "„{app}“ erfährt weiterhin, wann du „{phrase}“ sagst, hört aber nicht mehr, was du danach sagst. Will es das wieder, muss es neu fragen.",
                "\"{app}\" is still told when you say \"{phrase}\", but no longer hears what you say next. If it wants that again, it has to ask anew.",
                app = app_name,
                phrase = phrase
            ),
        )
    } else {
        (
            tr!("Freigabe widerrufen?", "Revoke access?"),
            tr!(
                "„{app}“ erfährt nicht mehr, wann du „{phrase}“ sagst, und hört sofort auf zuzuhören. Will es das Weckwort wieder nutzen, muss es neu fragen.",
                "\"{app}\" is no longer told when you say \"{phrase}\" and stops listening at once. If it wants to use the wake word again, it has to ask anew.",
                app = app_name,
                phrase = phrase
            ),
        )
    };
    confirm(
        ui,
        title,
        &text,
        if audio {
            tr!("Entziehen", "Take back")
        } else {
            tr!("Widerrufen", "Revoke")
        },
        &format!("wake-revoke:{id}\0{}\0{app}", if audio { "audio" } else { "" }),
    );
}

pub fn revoke(ui: &ManagerWindow, arg: &str) {
    // Phrase id, the consent ("" for all), then the program as JSON; NUL is in none.
    let mut parts = arg.splitn(3, '\0');
    let (Some(id), Some(consent), Some(app)) = (parts.next(), parts.next(), parts.next()) else {
        return;
    };
    let Ok(app) = serde_json::from_str::<Value>(app) else {
        warn!("Weckwort-Freigabe widerrufen: Programm nicht lesbar");
        return;
    };
    let mut params = json!({ "id": id, "app": app });
    if !consent.is_empty() {
        params["consent"] = json!(consent);
    }
    let audio = consent == "audio";
    let weak = ui.as_weak();
    with(|c| {
        c.worker.run(move |rpc| {
            let r = rpc.call(method::WAKEWORD_REVOKE, params);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                match r {
                    Ok(_) if audio => toast(&ui, tr!("Der Ton ist entzogen.", "The audio is taken back."), GOOD),
                    Ok(_) => toast(&ui, tr!("Die Freigabe ist widerrufen.", "Access is revoked."), GOOD),
                    Err(e) => toast(&ui, &problem(&e), CRITICAL),
                }
                refresh(&ui);
            });
        })
    });
}

fn set_sensitivity(ui: &ManagerWindow, id: &str, index: i32) {
    let Some(s) = usize::try_from(index)
        .ok()
        .and_then(|i| WakeSensitivity::ALL.get(i))
    else {
        return;
    };
    let params = json!({ "id": id, "sensitivity": s.as_str() });
    let weak = ui.as_weak();
    with(|c| {
        c.worker.run(move |rpc| {
            let r = rpc.call(method::WAKEWORD_UPDATE, params);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if let Err(e) = r {
                    toast(&ui, &problem(&e), CRITICAL);
                }
                refresh(&ui);
            });
        })
    });
}

fn ask_delete(ui: &ManagerWindow, id: &str) {
    let phrase = phrase_name(ui, id);
    confirm(
        ui,
        &tr!("„{phrase}“ löschen?", "Delete \"{phrase}\"?", phrase = phrase),
        tr!(
            "Die gespeicherten Merkmale der Aufnahmen und alle Freigaben werden gelöscht. Jedes Programm, das auf dieses Weckwort hört, hört damit auf.",
            "The stored features of the recordings and every consent are deleted. Every program listening for this wake word stops."
        ),
        tr!("Löschen", "Delete"),
        &format!("wake-delete:{id}"),
    );
}

pub fn delete(ui: &ManagerWindow, id: &str) {
    let params = json!({ "id": id });
    let weak = ui.as_weak();
    with(|c| {
        c.worker.run(move |rpc| {
            let r = rpc.call(method::WAKEWORD_DELETE, params);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                match r {
                    Ok(_) => toast(&ui, tr!("Das Weckwort ist gelöscht.", "The wake word is deleted."), GOOD),
                    Err(e) => toast(&ui, &problem(&e), CRITICAL),
                }
                refresh(&ui);
            });
        })
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phrases_show_their_programs_and_revoke_what_the_runtime_listed() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let v = json!({ "phrases": [{
            "id": "3f2a91c0", "phrase": "Hey Pilo",
            "recorded_by": {"name": "emberwick", "exe": r"C:\P\emberwick-app.exe", "dir": r"C:\P"},
            "details": {"sensitivity": "strict", "takes": 3},
            "detections_7d": 9, "false_triggers_7d": 2,
            "apps": [
                {"name": "emberwick", "exe": r"C:\P\emberwick.exe", "dir": r"C:\P", "approved_ms": 0,
                 "via": "consent", "consents": ["notify", "audio"], "listening": true},
                {"name": "", "exe": r"C:\T\licht.exe", "dir": r"C:\T", "approved_ms": 0,
                 "via": "consent", "consents": ["notify"], "listening": false},
            ],
        }]});
        let rows = phrase_rows(&v);
        assert_eq!(rows.len(), 1);
        let p = &rows[0];
        assert_eq!(p.sensitivity, 2);
        assert!(p.recorded.contains("emberwick") && p.recorded.contains('3'), "{}", p.recorded);
        assert!(p.stats.contains('9') && p.stats.contains('2'), "{}", p.stats);
        let apps: Vec<WakeAppRow> = p.apps.iter().collect();
        assert!(apps[0].audio && apps[0].listening);
        assert!(!apps[1].audio && apps[1].name == "Ein Programm");
        // Only what identifies the program goes back to the runtime.
        let id: Value = serde_json::from_str(&apps[0].app).unwrap();
        assert_eq!(id, json!({"name": "emberwick", "exe": r"C:\P\emberwick.exe"}));
    }
}
