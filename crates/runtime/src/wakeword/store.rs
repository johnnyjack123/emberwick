//! What the module keeps on disk, in `modules\wakeword`: the user's phrases (the
//! templates of their recordings, embeddings without audio, and which programs the
//! user allowed to use each one) and the trigger log (time and confidence of each
//! detection, no audio). Everything goes through the file guard.
//!
//! Until version 1 a phrase belonged to the program that recorded it. Loading such a
//! file turns its phrases into the user's (the newest recording of each text wins)
//! and writes version 2; no program keeps a consent it never asked for.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use emberwick_core::config::WakeSensitivity;
use emberwick_core::files;
use emberwick_runtime_client::protocol::base64;

use super::features::DIM;
use super::matcher::{self, Template};
use crate::index::registry::{App, same_path};

const ENROLLMENTS: &str = "enrollments.json";
const TRIGGERS: &str = "triggers.jsonl";
const VERSION: u64 = 2;
/// More takes add little (spike: 5 instead of 3 changed recall by ±1 point).
pub const MAX_TAKES: usize = 5;
/// The log keeps this many days and lines, whichever is less.
const LOG_DAYS: u64 = 90;
const LOG_LINES: usize = 5_000;

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

#[derive(Debug, Clone, PartialEq)]
pub struct StoredTake {
    pub raw: Vec<[f32; DIM]>,
    /// Where the speech ends ([`super::enroll::Take::end_frame`]); unknown for takes
    /// stored before it was kept.
    pub end_frame: Option<usize>,
    pub speech_ms: u64,
}

/// What a program may do with a phrase. Each needs the user's own consent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Grant {
    /// Be told when the user says the phrase (`wakeword.subscribe`).
    Notify,
    /// Get what the user says after it (`wakeword.take_audio`).
    Audio,
}

impl Grant {
    pub const ALL: [Grant; 2] = [Grant::Notify, Grant::Audio];

    pub fn as_str(self) -> &'static str {
        match self {
            Grant::Notify => "notify",
            Grant::Audio => "audio",
        }
    }

    pub fn parse(s: &str) -> Option<Grant> {
        Grant::ALL.into_iter().find(|g| g.as_str() == s)
    }
}

/// A program's consents for one phrase.
#[derive(Clone, Debug, PartialEq)]
pub struct Approval {
    pub app: App,
    pub approved_ms: i64,
    /// `consent` or `dev-auto-approve`, as for folders.
    pub via: String,
    /// Sorted, never empty.
    pub grants: Vec<Grant>,
}

/// The program a phrase was recorded with: besides the runtime manager the only one
/// that may record it again, change or delete it.
#[derive(Clone, Debug, PartialEq)]
pub struct Recorder {
    pub name: String,
    /// Empty for phrases taken over from version 1, which kept only name and folder.
    pub exe: String,
    pub dir: String,
}

impl Recorder {
    pub fn of(app: &App) -> Recorder {
        Recorder {
            name: app.name.clone(),
            exe: app.exe.clone(),
            dir: app.dir(),
        }
    }

    /// The same program in the sense of approvals: name and folder of the executable.
    pub fn is(&self, app: &App) -> bool {
        self.name.eq_ignore_ascii_case(&app.name) && same_path(&self.dir, &app.dir())
    }

    pub fn to_json(&self) -> Value {
        json!({ "name": self.name, "exe": self.exe, "dir": self.dir })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Phrase {
    /// Stable, 16 hex digits; what programs subscribe to.
    pub id: String,
    /// Normalised text ([`emberwick_runtime_client::wakeword::normalize`]), unique.
    pub phrase: String,
    /// As the user typed it.
    pub display: String,
    pub sensitivity: WakeSensitivity,
    pub created_ms: u64,
    pub recorded_by: Option<Recorder>,
    pub takes: Vec<StoredTake>,
    pub apps: Vec<Approval>,
}

pub fn sensitivity_of(s: &str) -> Option<WakeSensitivity> {
    WakeSensitivity::ALL.iter().copied().find(|x| x.as_str() == s)
}

/// A new phrase id; unique, not secret.
pub fn new_id(norm: &str) -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    let mut h = Sha256::new();
    h.update(norm.as_bytes());
    h.update(n.to_le_bytes());
    h.update(std::process::id().to_le_bytes());
    h.update(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
            .to_le_bytes(),
    );
    hex8(&h.finalize())
}

fn hex8(digest: &[u8]) -> String {
    digest[..8].iter().map(|b| format!("{b:02x}")).collect()
}

impl Phrase {
    /// The recordings as the matcher compares them.
    pub fn templates(&self) -> Vec<Template> {
        self.takes
            .iter()
            .map(|t| Template::new(t.raw.iter().map(matcher::normalize).collect(), t.end_frame))
            .collect()
    }

    pub fn approval(&self, app: &App) -> Option<&Approval> {
        self.apps.iter().find(|a| a.app.same(app))
    }

    pub fn allows(&self, app: &App, g: Grant) -> bool {
        self.approval(app).is_some_and(|a| a.grants.contains(&g))
    }

    /// Adds `g` to what `app` may do; false if it had it already.
    pub fn grant(&mut self, app: &App, g: Grant, via: &str, now: i64) -> bool {
        match self.apps.iter_mut().find(|a| a.app.same(app)) {
            Some(a) if a.grants.contains(&g) => false,
            Some(a) => {
                a.grants.push(g);
                a.grants.sort();
                true
            }
            None => {
                self.apps.push(Approval {
                    app: app.clone(),
                    approved_ms: now,
                    via: via.to_string(),
                    grants: vec![g],
                });
                true
            }
        }
    }

    /// Takes back `g` (or everything) from `app` (or every program). Without being
    /// told, a program cannot use the audio either, so taking back `Notify` takes back
    /// the approval as a whole. Returns the programs that lost something.
    pub fn revoke(&mut self, app: Option<&App>, g: Option<Grant>) -> Vec<App> {
        let mut lost = Vec::new();
        for a in self.apps.iter_mut().filter(|a| app.is_none_or(|x| a.app.same(x))) {
            match g {
                Some(Grant::Audio) => {
                    if a.grants.contains(&Grant::Audio) {
                        a.grants.retain(|x| *x != Grant::Audio);
                        lost.push(a.app.clone());
                    }
                }
                _ => {
                    a.grants.clear();
                    lost.push(a.app.clone());
                }
            }
        }
        self.apps.retain(|a| !a.grants.is_empty());
        lost
    }
}

pub struct Store {
    dir: PathBuf,
}

fn encode(raw: &[[f32; DIM]]) -> String {
    let mut bytes = Vec::with_capacity(raw.len() * DIM * 4);
    for v in raw {
        for x in v {
            bytes.extend_from_slice(&x.to_le_bytes());
        }
    }
    base64::encode(&bytes)
}

fn decode(text: &str) -> Option<Vec<[f32; DIM]>> {
    let bytes = base64::decode(text).ok()?;
    if bytes.len() % (DIM * 4) != 0 {
        return None;
    }
    Some(
        bytes
            .as_chunks::<{ DIM * 4 }>()
            .0
            .iter()
            .map(|c| {
                let mut v = [0f32; DIM];
                for (x, b) in v.iter_mut().zip(c.as_chunks::<4>().0) {
                    *x = f32::from_le_bytes(*b);
                }
                v
            })
            .collect(),
    )
}

fn takes_from(v: &Value) -> Vec<StoredTake> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|t| {
            Some(StoredTake {
                raw: decode(t["embeddings"].as_str()?)?,
                end_frame: t["end_frame"].as_u64().map(|n| n as usize),
                speech_ms: t["speech_ms"].as_u64().unwrap_or(0),
            })
        })
        .collect()
}

fn phrase_from(p: &Value) -> Option<Phrase> {
    let apps = p["apps"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let mut grants: Vec<Grant> = a["consents"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|g| g.as_str().and_then(Grant::parse))
                .collect();
            grants.sort();
            grants.dedup();
            (!grants.is_empty()).then_some(())?;
            Some(Approval {
                app: App::from_json(&a["app"])?,
                approved_ms: a["approved_ms"].as_i64().unwrap_or(0),
                via: a["via"].as_str().unwrap_or("consent").to_string(),
                grants,
            })
        })
        .collect();
    let recorded_by = p["recorded_by"].as_object().map(|r| Recorder {
        name: r.get("name").and_then(Value::as_str).unwrap_or_default().to_string(),
        exe: r.get("exe").and_then(Value::as_str).unwrap_or_default().to_string(),
        dir: r.get("dir").and_then(Value::as_str).unwrap_or_default().to_string(),
    });
    Some(Phrase {
        id: p["id"].as_str()?.to_string(),
        phrase: p["phrase"].as_str()?.to_string(),
        display: p["display"].as_str().unwrap_or_default().to_string(),
        sensitivity: p["sensitivity"]
            .as_str()
            .and_then(sensitivity_of)
            .unwrap_or(WakeSensitivity::Normal),
        created_ms: p["created_ms"].as_u64().unwrap_or(0),
        recorded_by,
        takes: takes_from(&p["takes"]),
        apps,
    })
    .filter(|p| !p.takes.is_empty())
}

/// Version 1: one entry per program and phrase, `program` = `name|folder` in lower case.
/// The newest recording of each text becomes the user's phrase, recorded by that program.
fn migrate(doc: &Value) -> Vec<Phrase> {
    let mut out: Vec<Phrase> = Vec::new();
    for e in doc["enrollments"].as_array().into_iter().flatten() {
        let (Some(program), Some(norm)) = (e["program"].as_str(), e["phrase"].as_str()) else {
            continue;
        };
        let takes = takes_from(&e["takes"]);
        if takes.is_empty() {
            continue;
        }
        let (name, dir) = program.split_once('|').unwrap_or((program, ""));
        let phrase = Phrase {
            // Derived from the text: the same phrase keeps its id if this runs twice.
            id: hex8(&Sha256::digest(format!("phrase:{norm}").as_bytes())),
            phrase: norm.to_string(),
            display: e["display"].as_str().unwrap_or(norm).to_string(),
            sensitivity: WakeSensitivity::Normal,
            created_ms: e["created_ms"].as_u64().unwrap_or(0),
            recorded_by: Some(Recorder {
                name: name.to_string(),
                exe: String::new(),
                dir: dir.to_string(),
            }),
            takes,
            apps: Vec::new(),
        };
        match out.iter_mut().find(|p| p.phrase == phrase.phrase) {
            Some(old) if old.created_ms < phrase.created_ms => *old = phrase,
            Some(_) => {}
            None => out.push(phrase),
        }
    }
    out
}

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn ensure_dir(&self) -> Result<(), String> {
        files::create_dirs(&self.dir).map_err(|e| e.to_string())
    }

    /// The user's phrases; a file of version 1 is converted (and written back).
    pub fn load(&self) -> Vec<Phrase> {
        let path = self.dir.join(ENROLLMENTS);
        let Ok(text) = files::read_to_string(&path) else {
            return Vec::new();
        };
        let Ok(doc) = serde_json::from_str::<Value>(&text) else {
            emberwick_core::warn!(
                "Weckwort: {} ist beschädigt und wird ignoriert",
                path.display()
            );
            return Vec::new();
        };
        if doc["version"].as_u64().unwrap_or(1) < VERSION {
            let phrases = migrate(&doc);
            match self.save(&phrases) {
                Ok(()) => emberwick_core::info!(
                    "Weckwort: {} Aufnahme(n) von Programmen zu Phrasen des Nutzers umgestellt",
                    phrases.len()
                ),
                Err(e) => emberwick_core::warn!("Weckwort: Umstellung nicht gespeichert: {e}"),
            }
            return phrases;
        }
        doc["phrases"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(phrase_from)
            .collect()
    }

    pub fn save(&self, all: &[Phrase]) -> Result<(), String> {
        self.ensure_dir()?;
        let doc = json!({
            "version": VERSION,
            "phrases": all.iter().map(|p| json!({
                "id": p.id,
                "phrase": p.phrase,
                "display": p.display,
                "sensitivity": p.sensitivity.as_str(),
                "created_ms": p.created_ms,
                "recorded_by": p.recorded_by.as_ref().map(Recorder::to_json),
                "takes": p.takes.iter().map(|t| json!({
                    "speech_ms": t.speech_ms,
                    "end_frame": t.end_frame,
                    "embeddings": encode(&t.raw),
                })).collect::<Vec<_>>(),
                "apps": p.apps.iter().map(|a| json!({
                    "app": a.app.to_json(),
                    "approved_ms": a.approved_ms,
                    "via": a.via,
                    "consents": a.grants.iter().map(|g| g.as_str()).collect::<Vec<_>>(),
                })).collect::<Vec<_>>(),
            })).collect::<Vec<_>>(),
        });
        files::write(self.dir.join(ENROLLMENTS), doc.to_string()).map_err(|e| e.to_string())
    }

    fn log_lines(&self) -> Vec<Value> {
        let Ok(text) = files::read_to_string(self.dir.join(TRIGGERS)) else {
            return Vec::new();
        };
        text.lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok())
            .collect()
    }

    /// Appends to the trigger log and trims it. Detections are rare (a few a day), so
    /// rewriting the small file atomically is cheaper than keeping it open.
    pub fn log(&self, entry: Value) -> Result<(), String> {
        self.ensure_dir()?;
        let mut lines = self.log_lines();
        lines.push(entry);
        let oldest = now_ms().saturating_sub(LOG_DAYS * 86_400_000);
        lines.retain(|l| l["time_ms"].as_u64().unwrap_or(0) >= oldest);
        if lines.len() > LOG_LINES {
            lines.drain(..lines.len() - LOG_LINES);
        }
        let mut text = String::new();
        for l in &lines {
            text.push_str(&l.to_string());
            text.push('\n');
        }
        files::write(self.dir.join(TRIGGERS), text).map_err(|e| e.to_string())
    }

    /// Detections of `phrase` per day (local calendar day) over the last `days` days,
    /// newest first, with how many a program reported as false triggers. Lines from
    /// before phrases had ids count by their text.
    pub fn stats(&self, phrase: &Phrase, days: u32) -> Value {
        let lines = self.log_lines();
        let false_ids: Vec<&str> = lines
            .iter()
            .filter(|l| l["false_trigger"] == true)
            .filter_map(|l| l["detection"].as_str())
            .collect();
        let since = now_ms().saturating_sub(days as u64 * 86_400_000);
        let mine = |l: &Value| match l["phrase_id"].as_str() {
            Some(id) => id == phrase.id,
            None => l["phrase"]
                .as_str()
                .is_some_and(|t| emberwick_runtime_client::wakeword::normalize(t) == phrase.phrase),
        };
        let mut per_day: std::collections::BTreeMap<String, (u32, u32, f64)> = Default::default();
        let (mut total, mut false_total) = (0u32, 0u32);
        for l in &lines {
            if l.get("confidence").is_none() || !mine(l) {
                continue;
            }
            let t = l["time_ms"].as_u64().unwrap_or(0);
            if t < since {
                continue;
            }
            let day = local_day(t);
            let e = per_day.entry(day).or_default();
            e.0 += 1;
            e.2 += l["confidence"].as_f64().unwrap_or(0.0);
            total += 1;
            if l["detection"]
                .as_str()
                .is_some_and(|d| false_ids.contains(&d))
            {
                e.1 += 1;
                false_total += 1;
            }
        }
        json!({
            "phrase": phrase.id,
            "days": per_day.iter().rev().map(|(day, (n, f, sum))| json!({
                "date": day,
                "detections": n,
                "false_triggers": f,
                "mean_confidence": (sum / (*n).max(1) as f64 * 1000.0).round() / 1000.0,
            })).collect::<Vec<_>>(),
            "detections": total,
            "false_triggers": false_total,
            "period_days": days,
        })
    }
}

/// `YYYY-MM-DD` of a Unix time in the local time zone.
pub fn local_day(ms: u64) -> String {
    use windows::Win32::Foundation::{FILETIME, SYSTEMTIME};
    use windows::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
    // FILETIME counts 100 ns since 1601.
    let ft = ms * 10_000 + 116_444_736_000_000_000;
    let ft = FILETIME {
        dwLowDateTime: ft as u32,
        dwHighDateTime: (ft >> 32) as u32,
    };
    let mut utc = SYSTEMTIME::default();
    let mut local = SYSTEMTIME::default();
    // SAFETY: plain conversions between local structs.
    unsafe {
        if FileTimeToSystemTime(&ft, &mut utc).is_err()
            || SystemTimeToTzSpecificLocalTime(None, &utc, &mut local).is_err()
        {
            local = utc;
        }
    }
    format!("{:04}-{:02}-{:02}", local.wYear, local.wMonth, local.wDay)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(name: &str, exe: &str) -> App {
        App {
            name: name.into(),
            exe: exe.into(),
        }
    }

    fn phrase(id: &str, norm: &str) -> Phrase {
        let mut v = [0f32; DIM];
        v[3] = -1.5;
        Phrase {
            id: id.into(),
            phrase: norm.into(),
            display: "Hey Pille".into(),
            sensitivity: WakeSensitivity::Strict,
            created_ms: 42,
            recorded_by: Some(Recorder::of(&app("Emberwick", r"C:\P\Emberwick\emberwick-app.exe"))),
            takes: vec![StoredTake {
                raw: vec![v, [0.25; DIM]],
                end_frame: Some(1),
                speech_ms: 640,
            }],
            apps: Vec::new(),
        }
    }

    #[test]
    fn phrases_and_their_consents_survive_a_round_trip() {
        let tmp = files::TestDir::new("wakeword-store");
        let store = Store::new(tmp.join("modules").join("wakeword"));
        assert!(store.load().is_empty());
        let mut p = phrase("0123456789abcdef", "hey pille");
        let plugin = app("plugin", r"C:\Obsidian\Obsidian.exe");
        assert!(p.grant(&plugin, Grant::Notify, "consent", 7));
        assert!(p.grant(&plugin, Grant::Audio, "consent", 8));
        assert!(!p.grant(&plugin, Grant::Audio, "consent", 9), "had it already");
        store.save(std::slice::from_ref(&p)).unwrap();
        let back = store.load();
        assert_eq!(back, vec![p.clone()]);
        assert_eq!(back[0].apps[0].grants, [Grant::Notify, Grant::Audio]);
        assert_eq!(back[0].apps[0].approved_ms, 7);
        assert_eq!(back[0].templates()[0].end, 1);
    }

    #[test]
    fn consents_belong_to_a_program_and_can_be_taken_back_one_by_one() {
        let mut p = phrase("a", "hey pille");
        let app_a = app("Emberwick", r"C:\P\Emberwick\emberwick.exe");
        let app_b = app("plugin", r"C:\Obsidian\Obsidian.exe");
        p.grant(&app_a, Grant::Notify, "consent", 1);
        p.grant(&app_a, Grant::Audio, "consent", 1);
        p.grant(&app_b, Grant::Notify, "consent", 1);
        // The app and the background process next to it are one program.
        let app_a2 = app("emberwick", r"c:\p\emberwick\EMBERWICK-APP.EXE");
        assert!(p.allows(&app_a2, Grant::Audio));
        assert!(!p.allows(&app_b, Grant::Audio));
        // The same name elsewhere is another program.
        assert!(!p.allows(&app("Emberwick", r"C:\Temp\emberwick.exe"), Grant::Notify));
        // Audio alone goes; being told stays.
        assert_eq!(p.revoke(Some(&app_a), Some(Grant::Audio)), vec![app_a.clone()]);
        assert!(p.allows(&app_a, Grant::Notify) && !p.allows(&app_a, Grant::Audio));
        // Taking back "notify" takes back the whole approval.
        p.grant(&app_a, Grant::Audio, "consent", 2);
        assert_eq!(p.revoke(Some(&app_a), Some(Grant::Notify)).len(), 1);
        assert!(p.approval(&app_a).is_none());
        assert!(p.allows(&app_b, Grant::Notify));
        assert_eq!(p.revoke(None, None), vec![app_b.clone()]);
        assert!(p.apps.is_empty());
    }

    #[test]
    fn the_recorder_is_a_program_like_for_approvals() {
        let p = phrase("a", "hey pille");
        let r = p.recorded_by.unwrap();
        assert!(r.is(&app("emberwick", r"C:\P\Emberwick\emberwick.exe")));
        assert!(!r.is(&app("Emberwick", r"C:\Q\emberwick.exe")));
        assert!(!r.is(&app("plugin", r"C:\P\Emberwick\emberwick.exe")));
    }

    #[test]
    fn version_1_becomes_phrases_of_the_user_without_consents() {
        let tmp = files::TestDir::new("wakeword-migrate");
        let dir = tmp.join("wakeword");
        files::create_dirs(&dir).unwrap();
        let take = |x: f32| json!({ "speech_ms": 700, "embeddings": encode(&[[x; DIM]]) });
        let v1 = json!({ "version": 1, "enrollments": [
            { "program": r"emberwick|c:\p\emberwick", "phrase": "hey jarvis", "display": "Hey Jarvis",
              "created_ms": 10, "takes": [take(0.1), take(0.2), take(0.3)] },
            // The same text recorded later by another program: the newer one wins.
            { "program": r"tool|c:\t", "phrase": "hey jarvis", "display": "hey Jarvis",
              "created_ms": 20, "takes": [take(0.4)] },
            { "program": r"tool|c:\t", "phrase": "hallo rechner", "display": "Hallo Rechner",
              "created_ms": 5, "takes": [take(0.5)] },
            // Nothing usable.
            { "program": r"tool|c:\t", "phrase": "leer", "takes": [] },
        ]});
        files::write(dir.join(ENROLLMENTS), v1.to_string()).unwrap();
        let store = Store::new(dir.clone());
        let phrases = store.load();
        assert_eq!(phrases.len(), 2);
        let jarvis = &phrases[0];
        assert_eq!((jarvis.phrase.as_str(), jarvis.display.as_str()), ("hey jarvis", "hey Jarvis"));
        assert_eq!(jarvis.takes.len(), 1);
        assert_eq!(jarvis.takes[0].end_frame, None);
        assert!(jarvis.apps.is_empty(), "no consent without asking");
        assert_eq!(jarvis.sensitivity, WakeSensitivity::Normal);
        assert!(jarvis.recorded_by.as_ref().unwrap().is(&app("Tool", r"C:\T\tool.exe")));
        assert_eq!(jarvis.id.len(), 16);
        // Written back as version 2, with the same ids.
        let text = files::read_to_string(dir.join(ENROLLMENTS)).unwrap();
        assert!(text.contains("\"version\":2") && !text.contains("\"program\""), "{text}");
        let again = store.load();
        assert_eq!(again, phrases);
        // An Emberwick recording on its own keeps Emberwick as the program it came from.
        let only = json!({ "version": 1, "enrollments": [v1["enrollments"][0].clone()] });
        files::write(dir.join(ENROLLMENTS), only.to_string()).unwrap();
        let p = &store.load()[0];
        assert_eq!(p.display, "Hey Jarvis");
        assert!(p.recorded_by.as_ref().unwrap().is(&app("Emberwick", r"C:\P\Emberwick\emberwick-app.exe")));
        assert_eq!(p.id, jarvis.id, "the id follows the text");
    }

    #[test]
    fn statistics_count_detections_and_reported_false_triggers_per_phrase() {
        let tmp = files::TestDir::new("wakeword-log");
        let store = Store::new(tmp.join("wakeword"));
        let now = now_ms();
        let x = phrase("x1", "hey pille");
        let y = phrase("y1", "hallo rechner");
        for (id, phrase_id) in [("a", "x1"), ("b", "x1"), ("c", "y1")] {
            store
                .log(json!({"time_ms": now, "program": "p", "phrase_id": phrase_id, "detection": id, "confidence": 0.6}))
                .unwrap();
        }
        // From before phrases had ids: counted by text.
        store
            .log(json!({"time_ms": now, "program": "p", "phrase": "Hey  Pille", "detection": "d", "confidence": 0.6}))
            .unwrap();
        store
            .log(json!({"time_ms": now, "detection": "b", "false_trigger": true}))
            .unwrap();
        // Too old for the log: dropped on the next write.
        store
            .log(json!({"time_ms": 1000, "phrase_id": "x1", "detection": "z", "confidence": 0.9}))
            .unwrap();
        let s = store.stats(&x, 7);
        assert_eq!(s["detections"], 3);
        assert_eq!(s["false_triggers"], 1);
        assert_eq!(s["days"][0]["date"], local_day(now));
        assert_eq!(s["days"][0]["mean_confidence"], 0.6);
        assert_eq!(store.stats(&y, 7)["detections"], 1);
        assert_eq!(store.log_lines().len(), 5);
    }
}
