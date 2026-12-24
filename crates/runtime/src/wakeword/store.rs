//! What the module keeps on disk, in `modules\wakeword`: the templates of every
//! enrolled phrase (embeddings, no audio) and the trigger log (time and confidence
//! of each detection, no audio). Everything goes through the file guard.

use std::path::PathBuf;
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Value, json};

use emberwick_core::files;
use emberwick_runtime_client::protocol::base64;

use super::features::DIM;

const ENROLLMENTS: &str = "enrollments.json";
const TRIGGERS: &str = "triggers.jsonl";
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
    pub speech_ms: u64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Enrollment {
    /// Program folder (lower case) of the program that enrolled it; programs in the
    /// same folder (the app and its background process) share their phrases.
    pub folder: String,
    /// Normalised phrase ([`emberwick_runtime_client::wakeword::normalize`]).
    pub phrase: String,
    /// As the user typed it.
    pub display: String,
    pub created_ms: u64,
    pub takes: Vec<StoredTake>,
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

impl Store {
    pub fn new(dir: PathBuf) -> Self {
        Self { dir }
    }

    fn ensure_dir(&self) -> Result<(), String> {
        files::create_dirs(&self.dir).map_err(|e| e.to_string())
    }

    pub fn load(&self) -> Vec<Enrollment> {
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
        doc["enrollments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|e| {
                Some(Enrollment {
                    folder: e["folder"].as_str()?.to_string(),
                    phrase: e["phrase"].as_str()?.to_string(),
                    display: e["display"].as_str().unwrap_or_default().to_string(),
                    created_ms: e["created_ms"].as_u64().unwrap_or(0),
                    takes: e["takes"]
                        .as_array()?
                        .iter()
                        .filter_map(|t| {
                            Some(StoredTake {
                                raw: decode(t["embeddings"].as_str()?)?,
                                speech_ms: t["speech_ms"].as_u64().unwrap_or(0),
                            })
                        })
                        .collect(),
                })
            })
            .filter(|e| !e.takes.is_empty())
            .collect()
    }

    pub fn save(&self, all: &[Enrollment]) -> Result<(), String> {
        self.ensure_dir()?;
        let doc = json!({
            "version": 1,
            "enrollments": all.iter().map(|e| json!({
                "folder": e.folder,
                "phrase": e.phrase,
                "display": e.display,
                "created_ms": e.created_ms,
                "takes": e.takes.iter().map(|t| json!({
                    "speech_ms": t.speech_ms,
                    "embeddings": encode(&t.raw),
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

    /// Detections per day (local calendar day) of the programs in `folder` over the
    /// last `days` days, newest first, with how many were reported as false triggers.
    pub fn stats(&self, folder: &str, days: u32) -> Value {
        let lines = self.log_lines();
        let false_ids: Vec<&str> = lines
            .iter()
            .filter(|l| l["false_trigger"] == true)
            .filter_map(|l| l["detection"].as_str())
            .collect();
        let since = now_ms().saturating_sub(days as u64 * 86_400_000);
        let mut per_day: std::collections::BTreeMap<String, (u32, u32, f64)> = Default::default();
        let (mut total, mut false_total) = (0u32, 0u32);
        for l in &lines {
            if l["folder"].as_str() != Some(folder) || l.get("confidence").is_none() {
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

    #[test]
    fn enrollments_survive_a_round_trip() {
        let tmp = files::TestDir::new("wakeword-store");
        let store = Store::new(tmp.join("modules").join("wakeword"));
        assert!(store.load().is_empty());
        let mut v = [0f32; DIM];
        v[3] = -1.5;
        let e = Enrollment {
            folder: r"c:\apps\demo".into(),
            phrase: "hey pille".into(),
            display: "Hey Pille".into(),
            created_ms: 42,
            takes: vec![StoredTake {
                raw: vec![v, [0.25; DIM]],
                speech_ms: 640,
            }],
        };
        store.save(std::slice::from_ref(&e)).unwrap();
        assert_eq!(store.load(), vec![e]);
    }

    #[test]
    fn statistics_count_detections_and_reported_false_triggers_per_program() {
        let tmp = files::TestDir::new("wakeword-log");
        let store = Store::new(tmp.join("wakeword"));
        let now = now_ms();
        for (id, folder) in [("a", "x"), ("b", "x"), ("c", "y")] {
            store
                .log(json!({"time_ms": now, "folder": folder, "detection": id, "confidence": 0.6}))
                .unwrap();
        }
        store
            .log(json!({"time_ms": now, "detection": "b", "false_trigger": true}))
            .unwrap();
        // Too old for the log: dropped on the next write.
        store
            .log(json!({"time_ms": 1000, "folder": "x", "detection": "z", "confidence": 0.9}))
            .unwrap();
        let s = store.stats("x", 7);
        assert_eq!(s["detections"], 2);
        assert_eq!(s["false_triggers"], 1);
        assert_eq!(s["days"][0]["date"], local_day(now));
        assert_eq!(s["days"][0]["mean_confidence"], 0.6);
        assert_eq!(store.log_lines().len(), 4);
    }
}
