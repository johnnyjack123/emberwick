//! `--demo`: sample data in place of the runtime, for snapshots and measurements. Nothing
//! here touches the runtime, the settings or a file.

use std::collections::HashMap;

use emberwick_core::app;
use emberwick_core::privacy::Blocker;
use emberwick_runtime_client::Error;
use emberwick_runtime_client::consent::ConsentApi;
use emberwick_runtime_client::protocol::code;
use emberwick_runtime_client::wakeword::normalize;
use serde_json::{Value, json};

use crate::rpc::Rpc;

const DAY_MS: i64 = 86_400_000;

/// Several programs asking at once: for folders (`--consent demo-1`), and for a wake
/// word and the audio after it (`demo-4`, `demo-5`).
pub struct Consent {
    open: Vec<Value>,
}

impl Default for Consent {
    fn default() -> Self {
        let request = |id: &str, name: &str, exe: &str, folder: &str, ms: u64| {
            json!({
                "id": id, "kind": "index.folder", "app": {"name": name, "exe": exe},
                "folder": folder, "expires_in_ms": ms, "answered": false,
            })
        };
        Consent {
            open: vec![
                request(
                    "demo-1",
                    "obsidian-semantic-search",
                    r"C:\Users\Anna\AppData\Local\Programs\Obsidian\Obsidian.exe",
                    r"C:\Users\Anna\Documents\Tresor",
                    114_000,
                ),
                request(
                    "demo-2",
                    "",
                    r"C:\Users\Anna\Tools\notizen-suche.exe",
                    r"D:\Projekte\Notizen",
                    118_000,
                ),
                {
                    let mut photos = request(
                        "demo-3",
                        app::RUNTIME_CLIENT_NAME,
                        r"C:\Users\Anna\AppData\Local\Programs\Emberwick\emberwick.exe",
                        r"C:\Users\Anna\Pictures",
                        119_000,
                    );
                    photos["content"] = json!("photos");
                    photos
                },
                wake("demo-4", "wakeword.notify", 117_000),
                wake("demo-5", "wakeword.audio", 116_000),
            ],
        }
    }
}

fn wake(id: &str, kind: &str, ms: u64) -> Value {
    json!({
        "id": id, "kind": kind,
        "app": {"name": app::RUNTIME_CLIENT_NAME, "exe": r"C:\Users\Anna\AppData\Local\Programs\Emberwick\emberwick-app.exe"},
        "phrase": {"id": "3f2a91c0", "name": "Hey Pilo"},
        "expires_in_ms": ms, "answered": false,
    })
}

impl ConsentApi for Consent {
    fn list(&mut self) -> Result<Vec<Value>, Error> {
        Ok(self.open.clone())
    }

    fn get(&mut self, id: &str) -> Result<Option<Value>, Error> {
        Ok(self.open.iter().find(|r| r["id"] == id).cloned())
    }

    fn answer(&mut self, id: &str, allow: bool) -> Result<bool, Error> {
        let before = self.open.len();
        self.open.retain(|r| r["id"] != id);
        emberwick_core::info!(
            "Demo: Anfrage {id} {}",
            if allow { "erlaubt" } else { "abgelehnt" }
        );
        Ok(self.open.len() < before)
    }
}

/// A runtime with every module, three folders, our own program and two others, and
/// three wake words. Our programs introduce themselves as `app::RUNTIME_CLIENT_NAME`, as
/// the real ones do; this window as `crate::CLIENT_NAME`.
pub struct Runtime {
    folders: Vec<Value>,
    syncing: HashMap<String, u32>,
    phrases: Vec<Value>,
    /// What Windows allows the runtime: `allowed`, `ask` or `blocked` (`--demo-mic`).
    microphone: String,
}

impl Default for Runtime {
    fn default() -> Self {
        Self::new("allowed")
    }
}

impl Runtime {
    pub fn new(microphone: &str) -> Self {
        let now = emberwick_core::time::now_ms();
        let app = |name: &str, exe: &str, days: i64| {
            let dir = exe.rsplit_once('\\').map(|(d, _)| d).unwrap_or_default();
            json!({"name": name, "exe": exe, "dir": dir, "approved_ms": now - days * DAY_MS, "via": "consent"})
        };
        let obsidian = app(
            "obsidian-semantic-search",
            r"C:\Users\Anna\AppData\Local\Programs\Obsidian\Obsidian.exe",
            12,
        );
        let mut photo_app = app(
            app::RUNTIME_CLIENT_NAME,
            r"C:\Users\Anna\AppData\Local\Programs\Emberwick\emberwick.exe",
            2,
        );
        photo_app["content"] = json!(["photos"]);
        Runtime {
            folders: vec![
                json!({
                    "index": "78420129c992db41", "path": r"C:\Users\Anna\Documents\Tresor",
                    "state": "ready", "files": 1834, "chunks": 2710, "embedded": 2710,
                    "pending_files": 0, "pending_chunks": 0, "synced_at": now - 9 * 60_000,
                    "db_bytes": 14_200_000,
                    "apps": [obsidian, app(app::RUNTIME_CLIENT_NAME, r"C:\Users\Anna\AppData\Local\Programs\Emberwick\emberwick.exe", 3)],
                }),
                json!({
                    "index": "c1f0a8e2d4b65a17", "path": r"D:\Projekte\Notizen",
                    "state": "pending", "files": 412, "chunks": 655, "embedded": 590,
                    "pending_files": 7, "pending_chunks": 65, "synced_at": now - 2 * DAY_MS,
                    "db_bytes": 3_900_000,
                    "apps": [app("", r"C:\Users\Anna\Tools\notizen-suche.exe", 1)],
                }),
                json!({
                    "index": "5be0d17a9c3f2e48", "path": r"C:\Users\Anna\Pictures",
                    "state": "ready", "db_bytes": 13_600_000,
                    "photos": {"photos": 4211, "embedded": 4180, "pending": 0, "synced_at": now - 40 * 60_000,
                               "skipped": {"heic_codec": 27, "codec": 0, "too_small": 4, "unreadable": 0}},
                    "synced_at": now - 40 * 60_000,
                    "apps": [photo_app],
                }),
            ],
            syncing: HashMap::new(),
            phrases: wake_words(now),
            microphone: microphone.to_string(),
        }
    }
}

fn wake_words(now: i64) -> Vec<Value> {
    let emberwick = r"C:\Users\Anna\AppData\Local\Programs\Emberwick";
    let app = |name: &str, exe: &str, days: i64, consents: &[&str], listening: bool| {
        let dir = exe.rsplit_once('\\').map(|(d, _)| d).unwrap_or_default();
        json!({
            "name": name, "exe": exe, "dir": dir, "approved_ms": now - days * DAY_MS,
            "via": "consent", "consents": consents, "listening": listening,
        })
    };
    let details = |sensitivity: &str, takes: u64| {
        json!({ "sensitivity": sensitivity, "takes": takes, "created_ms": now - 20 * DAY_MS })
    };
    vec![
        json!({
            "id": "3f2a91c0", "phrase": "Hey Pilo",
            "recorded_by": {"name": app::RUNTIME_CLIENT_NAME, "dir": emberwick},
            "details": details("normal", 3), "detections_7d": 9, "false_triggers_7d": 2,
            "apps": [
                app(app::RUNTIME_CLIENT_NAME, &format!(r"{emberwick}\emberwick.exe"), 20, &["notify", "audio"], true),
                app("hausautomation", r"C:\Users\Anna\Tools\Licht\licht.exe", 4, &["notify"], false),
            ],
        }),
        json!({
            "id": "7b03e5d4", "phrase": "Computer",
            "recorded_by": {"name": app::RUNTIME_MANAGER_CLIENT_NAME, "dir": emberwick},
            "details": details("strict", 3), "detections_7d": 0, "false_triggers_7d": 0,
            "apps": [],
        }),
        json!({
            "id": "c81d22af", "phrase": "Hallo Notizbuch",
            "recorded_by": {"name": "obsidian-semantic-search", "dir": r"C:\Users\Anna\AppData\Local\Programs\Obsidian"},
            "details": details("sensitive", 3), "detections_7d": 3, "false_triggers_7d": 1,
            "apps": [app(
                "obsidian-semantic-search",
                r"C:\Users\Anna\AppData\Local\Programs\Obsidian\Obsidian.exe",
                6,
                &["notify", "audio"],
                false,
            )],
        }),
    ]
}

impl Runtime {
    fn listening(&self) -> Value {
        let mut l = json!({
            "state": "listening", "reason": null, "subscriptions": 1, "paused_by": 0,
            "microphone": {"access": self.microphone, "blocker": null},
        });
        if self.microphone == "blocked" {
            // As the runtime reports a listener Windows refused.
            let b = Blocker::App;
            l["state"] = json!("error");
            l["reason"] = json!("microphone_denied");
            l["blocker"] = json!(b.id());
            l["message"] = json!(b.message());
            l["microphone"]["blocker"] = json!(b.id());
        }
        l
    }

    fn status(&self) -> Value {
        let module = |state: &str, loaded: bool| json!({"state": state, "installed": state != "not_installed", "enabled": state != "disabled", "loaded": loaded});
        let mut wakeword = module("loaded", true);
        wakeword["listening"] = self.listening();
        // The runtime counts programs by name and folder: the app and the background
        // process of Emberwick are one program; this window is left out of the pages.
        let now = emberwick_core::time::now_ms();
        let emberwick = r"C:\Users\Anna\AppData\Local\Programs\Emberwick";
        let obsidian = r"C:\Users\Anna\AppData\Local\Programs\Obsidian";
        let programs = json!([
            {"name": crate::CLIENT_NAME, "exe": format!(r"{emberwick}\emberwick-runtime-manager.exe"), "dir": emberwick,
             "modules": [], "last_ms": now, "connected": true},
            {"name": app::RUNTIME_CLIENT_NAME, "exe": format!(r"{emberwick}\emberwick.exe"), "dir": emberwick,
             "modules": ["wakeword", "tts", "index", "photos"], "last_ms": now - 40_000, "connected": true},
            {"name": "obsidian-semantic-search", "exe": format!(r"{obsidian}\Obsidian.exe"), "dir": obsidian,
             "modules": ["index", "embed"], "last_ms": now - 2 * 3_600_000, "connected": false},
        ]);
        json!({
            "programs": programs,
            "runtime": emberwick_core::app::RUNTIME_DISPLAY_NAME, "version": env!("CARGO_PKG_VERSION"), "protocol": 1,
            "clients": 3, "memory": {"private_bytes": 412_000_000, "working_set": 455_000_000},
            "modules": {
                "ocr": module("idle", false),
                "stt": module("disabled", false),
                "embed": module("loaded", true),
                "index": module("idle", false),
                "tts": module("idle", false),
                "wakeword": wakeword,
                "photos": module("idle", false),
            },
        })
    }
}

impl Rpc for Runtime {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, Error> {
        match method {
            "runtime.status" => Ok(self.status()),
            "runtime.approvals.list" => {
                let mut folders = self.folders.clone();
                for f in &mut folders {
                    let id = f["index"].as_str().unwrap_or_default().to_string();
                    if let Some(n) = self.syncing.get_mut(&id) {
                        f["state"] = json!("syncing");
                        f["sync"] = json!({"phase": "embed", "done": 40 * *n, "total": 200});
                        *n += 1;
                        if *n > 5 {
                            self.syncing.remove(&id);
                        }
                    }
                }
                Ok(json!({ "folders": folders }))
            }
            "runtime.approvals.revoke" => {
                let id = params["index"].as_str().unwrap_or_default();
                let app = &params["app"];
                for f in &mut self.folders {
                    if f["index"] == id
                        && let Some(apps) = f["apps"].as_array_mut()
                    {
                        apps.retain(|a| !(a["name"] == app["name"] && a["dir"] == app["dir"]));
                    }
                }
                self.folders
                    .retain(|f| f["apps"].as_array().is_some_and(|a| !a.is_empty()));
                Ok(json!({ "index": id, "revoked": 1 }))
            }
            "runtime.wakeword.list" => Ok(json!({ "phrases": self.phrases })),
            "runtime.wakeword.revoke" => {
                let id = params["id"].as_str().unwrap_or_default();
                let only_audio = params["consent"] == "audio";
                let app = &params["app"];
                let mut revoked = 0;
                for p in self.phrases.iter_mut().filter(|p| p["id"] == id) {
                    if let Some(apps) = p["apps"].as_array_mut() {
                        for a in apps.iter_mut().filter(|a| a["name"] == app["name"] && a["exe"] == app["exe"]) {
                            revoked += 1;
                            a["consents"] = if only_audio { json!(["notify"]) } else { json!([]) };
                        }
                        apps.retain(|a| a["consents"].as_array().is_some_and(|c| !c.is_empty()));
                    }
                }
                Ok(json!({ "id": id, "revoked": revoked }))
            }
            "wakeword.update" => {
                let id = params["id"].as_str().unwrap_or_default();
                for p in self.phrases.iter_mut().filter(|p| p["id"] == id) {
                    p["details"]["sensitivity"] = params["sensitivity"].clone();
                }
                Ok(json!({ "id": id }))
            }
            "wakeword.delete" => {
                let id = params["id"].as_str().unwrap_or_default().to_string();
                self.phrases.retain(|p| p["id"] != id.as_str());
                Ok(json!({ "deleted": 1, "id": id }))
            }
            "wakeword.add_samples" => Ok(self.add_samples(&params)),
            "wakeword.stats" => {
                let id = params["id"].as_str().unwrap_or_default();
                let p = self.phrases.iter().find(|p| p["id"] == id).cloned().unwrap_or_default();
                Ok(stats(&p))
            }
            "tts.voices" => Ok(json!({
                "voices": [
                    {"id": "pocket:de-DE:george", "name": "George", "language": "de-DE", "gender": "male", "engine": "pocket"},
                    {"id": "pocket:de-DE:vera", "name": "Vera", "language": "de-DE", "gender": "female", "engine": "pocket"},
                    {"id": "onecore:de-DE:Katja", "name": "Katja", "language": "de-DE", "gender": "female", "engine": "onecore"},
                    {"id": "onecore:en-US:Zira", "name": "Zira", "language": "en-US", "gender": "female", "engine": "onecore"},
                ],
                "defaults": {"de": "pocket:de-DE:george", "en": "onecore:en-US:Zira"},
            })),
            // Nothing plays in the demo.
            "tts.speak" => Ok(json!({ "utterance": "u1" })),
            "index.sync" => {
                let id = params["index"].as_str().unwrap_or_default().to_string();
                self.syncing.insert(id.clone(), 0);
                Ok(json!({ "queued": 1, "indexes": [id] }))
            }
            _ => Err(Error::Rpc {
                code: code::METHOD_NOT_FOUND,
                message: format!("Demo: {method}"),
                data: None,
            }),
        }
    }
}

impl Runtime {
    /// Every take is usable; a phrase that starts like one of the user's sounds similar.
    /// Saving keeps the phrase under its text, as the runtime does.
    fn add_samples(&mut self, params: &Value) -> Value {
        let by_id = params["id"].as_str().and_then(|id| self.phrases.iter().position(|p| p["id"] == id));
        let text = match by_id {
            Some(i) => self.phrases[i]["phrase"].as_str().unwrap_or_default().to_string(),
            None => params["phrase"].as_str().unwrap_or_default().trim().to_string(),
        };
        let n = params["samples"].as_array().map_or(0, Vec::len);
        let takes: Vec<Value> = (0..n)
            .map(|i| json!({ "ok": true, "speech_ms": 820 + 70 * i as u64, "messages": [] }))
            .collect();
        let first = |t: &str| normalize(t).split(' ').next().unwrap_or_default().to_string();
        let similar: Vec<String> = self
            .phrases
            .iter()
            .enumerate()
            .filter(|(i, _)| Some(*i) != by_id)
            .filter_map(|(_, p)| p["phrase"].as_str())
            .filter(|p| normalize(p) != normalize(&text) && first(p) == first(&text))
            .map(|p| emberwick_core::tr!("„{p}“", "\"{p}\"", p = p))
            .collect();
        let similar_message = (!similar.is_empty()).then(|| {
            emberwick_core::tr!(
                "Klingt ähnlich wie {names}. Beide werden getrennt erkannt: Sagst du das eine, kann das andere mit auslösen. Eine deutlicher andere Phrase ist sicherer.",
                "Sounds similar to {names}. Each is listened for on its own: saying one may also trigger the other. A clearly different phrase is safer.",
                names = similar.join(", ")
            )
        });
        let mut result = json!({
            "id": by_id.map(|i| self.phrases[i]["id"].clone()),
            "phrase": text, "takes": takes, "similar_message": similar_message, "stored": 0,
        });
        if params["dry_run"] == true {
            return result;
        }
        let now = emberwick_core::time::now_ms();
        let same = self.phrases.iter().position(|p| p["phrase"].as_str().is_some_and(|p| normalize(p) == normalize(&text)));
        match by_id.or(same) {
            Some(i) => {
                self.phrases[i]["details"]["takes"] = json!(n);
                self.phrases[i]["phrase"] = json!(text);
                result["id"] = self.phrases[i]["id"].clone();
            }
            None => {
                let id = format!("{:08x}", now as u64 & 0xffff_ffff);
                self.phrases.push(json!({
                    "id": id, "phrase": text,
                    "recorded_by": {"name": crate::CLIENT_NAME, "dir": r"C:\Users\Anna\AppData\Local\Programs\Emberwick"},
                    "details": { "sensitivity": "normal", "takes": n, "created_ms": now },
                    "detections_7d": 0, "false_triggers_7d": 0, "apps": [],
                }));
                result["id"] = json!(id);
            }
        }
        result["stored"] = json!(n);
        result
    }
}

/// The week of a phrase, spread over the days its counts allow.
fn stats(p: &Value) -> Value {
    let total = p["detections_7d"].as_u64().unwrap_or(0);
    let wrong = p["false_triggers_7d"].as_u64().unwrap_or(0);
    let now = emberwick_core::time::now_ms();
    let mut days = Vec::new();
    let (mut left, mut wrong_left) = (total, wrong);
    for d in 0..7i64 {
        if left == 0 {
            break;
        }
        let n = left.div_ceil(2).min(left);
        let f = wrong_left.min(1);
        left -= n;
        wrong_left -= f;
        let date = emberwick_core::time::LocalTime::from_unix_ms(now - d * DAY_MS);
        days.push(json!({
            "date": format!("{:04}-{:02}-{:02}", date.year, date.month, date.day),
            "detections": n, "false_triggers": f, "mean_confidence": 0.71,
        }));
    }
    json!({ "phrase": p["id"], "days": days, "detections": total, "false_triggers": wrong, "period_days": 7 })
}
