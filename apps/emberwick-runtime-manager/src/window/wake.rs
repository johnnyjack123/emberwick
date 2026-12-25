//! The wake words on the module page Weckwort: who recorded each, how often it triggered
//! (the week, and day by day), and the programs it is shared with and with which consents;
//! revoking either consent, the sensitivity and deleting a phrase. The manager may change
//! every phrase. The page Programme shows the same consents per program. Recording and
//! testing are in `record.rs`.

use emberwick_core::config::WakeSensitivity;
use slint::{Model, ModelRc, SharedString, VecModel};

use super::*;
use crate::{WakeAppRow, WakeDay, WakeWordRow, WakeWordsState};

/// The days shown per phrase.
const STATS_DAYS: u32 = 7;

thread_local! {
    /// Each phrase's week day by day (`wakeword.stats`), asked for once per visit of the
    /// page: the list refreshes every few seconds, the days need not.
    static DAYS: RefCell<HashMap<String, Vec<WakeDay>>> = RefCell::default();
    static ASKED: RefCell<HashSet<String>> = RefCell::default();
}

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
    let rows = DAYS.with(|d| phrase_rows(v, &d.borrow()));
    rows::update(model, rows, |a, b| {
        (&a.id, &a.name, &a.recorded, &a.stats, a.sensitivity) == (&b.id, &b.name, &b.recorded, &b.stats, b.sensitivity)
            && rows::same_rows(&a.apps, &b.apps)
            && rows::same_rows(&a.days, &b.days)
    });
    state.set_loaded(true);
}

/// The page shows (or a phrase was saved): every phrase's days anew.
pub fn load_days(ui: &ManagerWindow) {
    ASKED.with(|a| a.borrow_mut().clear());
    ask_days(ui);
}

/// Asks for the days of the phrases on the page that were not asked for yet. Not from
/// inside `with`: it hands the requests to the worker.
pub fn ask_days(ui: &ManagerWindow) {
    if pages::module_at(ui.global::<ManagerState>().get_page()) != Some("wakeword") {
        return;
    }
    let ids: Vec<String> = ui
        .global::<WakeWordsState>()
        .get_phrases()
        .iter()
        .map(|p| p.id.to_string())
        .filter(|id| ASKED.with(|a| a.borrow_mut().insert(id.clone())))
        .collect();
    for id in ids {
        let weak = ui.as_weak();
        with(|c| {
            c.worker.run(move |rpc| {
                let r = rpc.call(method::WAKEWORD_STATS, json!({ "id": id, "days": STATS_DAYS }));
                let _ = weak.upgrade_in_event_loop(move |ui| match r {
                    Ok(v) => show_days(&ui, &id, day_rows(&v, emberwick_core::time::now_ms())),
                    // Older phrases or a runtime without the method: the week's total stays.
                    Err(e) => warn!("Weckwort-Statistik für {id} nicht lesbar: {e}"),
                });
            })
        });
    }
}

fn show_days(ui: &ManagerWindow, id: &str, days: Vec<WakeDay>) {
    DAYS.with(|d| d.borrow_mut().insert(id.to_string(), days.clone()));
    let phrases = ui.global::<WakeWordsState>().get_phrases();
    if let Some(i) = phrases.iter().position(|p| p.id == id)
        && let Some(mut row) = phrases.row_data(i)
    {
        row.days = ModelRc::new(VecModel::from(days));
        phrases.set_row_data(i, row);
    }
}

/// "Heute", "Gestern", else the day as people write it.
fn day_label(date: &str, now_ms: i64) -> String {
    let ymd = |t: &emberwick_core::time::LocalTime| format!("{:04}-{:02}-{:02}", t.year, t.month, t.day);
    let at = |days: i64| ymd(&emberwick_core::time::LocalTime::from_unix_ms(now_ms - days * 86_400_000));
    if date == at(0) {
        return tr!("Heute", "Today").into();
    }
    if date == at(1) {
        return tr!("Gestern", "Yesterday").into();
    }
    let mut parts = date.splitn(3, '-').map(|p| p.parse::<u32>().unwrap_or(0));
    let (_, month, day) = (parts.next(), parts.next().unwrap_or(0), parts.next().unwrap_or(0));
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    match emberwick_core::i18n::lang() {
        emberwick_core::i18n::Lang::De => format!("{day}.{month}."),
        emberwick_core::i18n::Lang::En => format!(
            "{} {day}",
            MONTHS.get(month.saturating_sub(1) as usize).copied().unwrap_or_default()
        ),
    }
}

/// The days of `wakeword.stats`, the latest first, as the runtime sends them.
fn day_rows(v: &Value, now_ms: i64) -> Vec<WakeDay> {
    v["days"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|d| {
            let n = d["detections"].as_u64().unwrap_or(0);
            let f = d["false_triggers"].as_u64().unwrap_or(0);
            WakeDay {
                date: day_label(d["date"].as_str().unwrap_or_default(), now_ms).into(),
                text: day_count(n, f).into(),
            }
        })
        .collect()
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

fn phrase_rows(v: &Value, days: &HashMap<String, Vec<WakeDay>>) -> Vec<WakeWordRow> {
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
            let stats = week_count(total, wrong);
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
            let id = p["id"].as_str().unwrap_or_default();
            WakeWordRow {
                id: id.into(),
                name: p["phrase"].as_str().unwrap_or_default().into(),
                recorded: recorded.into(),
                stats: stats.into(),
                days: ModelRc::new(VecModel::from(days.get(id).cloned().unwrap_or_default())),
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

/// One day of the statistics: "triggered 5 times, 1 of them by mistake", "triggered once".
fn day_count(n: u64, wrong: u64) -> String {
    match (n, wrong) {
        (1, 0) => tr!("1× ausgelöst", "triggered once").into(),
        (1, _) => tr!("1× ausgelöst, versehentlich", "triggered once, by mistake").into(),
        (n, 0) => tr!("{n}× ausgelöst", "triggered {n} times", n = n),
        (n, f) => tr!(
            "{n}× ausgelöst, davon {f}× versehentlich",
            "triggered {n} times, {f} of them by mistake",
            n = n,
            f = f
        ),
    }
}

/// The last seven days in one line.
fn week_count(n: u64, wrong: u64) -> String {
    match (n, wrong) {
        (0, _) => tr!("In den letzten 7 Tagen nicht ausgelöst", "Not triggered in the last 7 days").into(),
        (1, 0) => tr!("In den letzten 7 Tagen 1× ausgelöst", "Triggered once in the last 7 days").into(),
        (1, _) => tr!(
            "In den letzten 7 Tagen 1× ausgelöst, vermutlich versehentlich",
            "Triggered once in the last 7 days, probably by mistake"
        )
        .into(),
        (n, 0) => tr!(
            "In den letzten 7 Tagen {n}× ausgelöst",
            "Triggered {n} times in the last 7 days",
            n = n
        ),
        (n, f) => tr!(
            "In den letzten 7 Tagen {n}× ausgelöst, davon {f}× vermutlich versehentlich",
            "Triggered {n} times in the last 7 days, {f} of them probably by mistake",
            n = n,
            f = f
        ),
    }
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
        let days = HashMap::from([("3f2a91c0".to_string(), vec![WakeDay { date: "Heute".into(), text: "4× ausgelöst".into() }])]);
        let rows = phrase_rows(&v, &days);
        assert_eq!(rows.len(), 1);
        let p = &rows[0];
        assert_eq!(p.sensitivity, 2);
        // Our own program under the name the user knows.
        assert!(p.recorded.contains(app::DISPLAY_NAME) && p.recorded.contains('3'), "{}", p.recorded);
        assert_eq!(p.days.row_count(), 1);
        assert!(p.stats.contains('9') && p.stats.contains('2'), "{}", p.stats);
        let apps: Vec<WakeAppRow> = p.apps.iter().collect();
        assert!(apps[0].audio && apps[0].listening);
        assert_eq!(apps[0].name, app::DISPLAY_NAME);
        assert!(!apps[1].audio && apps[1].name == "Ein Programm");
        // Only what identifies the program goes back to the runtime.
        let id: Value = serde_json::from_str(&apps[0].app).unwrap();
        assert_eq!(id, json!({"name": "emberwick", "exe": r"C:\P\emberwick.exe"}));
    }

    #[test]
    fn days_read_like_a_calendar() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let now = emberwick_core::time::now_ms();
        let today = emberwick_core::time::LocalTime::from_unix_ms(now);
        let ymd = |t: &emberwick_core::time::LocalTime| format!("{:04}-{:02}-{:02}", t.year, t.month, t.day);
        let yesterday = emberwick_core::time::LocalTime::from_unix_ms(now - 86_400_000);
        let v = json!({ "days": [
            { "date": ymd(&today), "detections": 4, "false_triggers": 1 },
            { "date": ymd(&yesterday), "detections": 2, "false_triggers": 0 },
            { "date": "2026-03-07", "detections": 1, "false_triggers": 0 },
        ]});
        let rows = day_rows(&v, now);
        assert_eq!((rows[0].date.as_str(), rows[0].text.as_str()), ("Heute", "4× ausgelöst, davon 1× versehentlich"));
        assert_eq!((rows[1].date.as_str(), rows[1].text.as_str()), ("Gestern", "2× ausgelöst"));
        assert_eq!(rows[2].date, "7.3.");
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        assert_eq!(day_rows(&v, now)[2].date, "Mar 7");
        assert_eq!(day_rows(&v, now)[2].text, "triggered once");
        assert!(day_rows(&json!({}), now).is_empty());
    }

    #[test]
    fn counts_read_in_both_languages() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        assert_eq!(day_count(1, 1), "triggered once, by mistake");
        assert_eq!(day_count(3, 0), "triggered 3 times");
        assert_eq!(week_count(1, 0), "Triggered once in the last 7 days");
        assert_eq!(week_count(9, 0), "Triggered 9 times in the last 7 days");
        assert_eq!(week_count(9, 2), "Triggered 9 times in the last 7 days, 2 of them probably by mistake");
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        assert_eq!(week_count(0, 0), "In den letzten 7 Tagen nicht ausgelöst");
        assert_eq!(week_count(4, 0), "In den letzten 7 Tagen 4× ausgelöst");
        assert_eq!(day_count(2, 1), "2× ausgelöst, davon 1× versehentlich");
    }
}
