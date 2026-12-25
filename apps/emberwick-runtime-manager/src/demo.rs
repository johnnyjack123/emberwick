//! `--demo`: sample data in place of the runtime, for snapshots and measurements. Nothing
//! here touches the runtime, the settings or a file.

use std::collections::HashMap;

use emberwick_runtime_client::Error;
use emberwick_runtime_client::consent::ConsentApi;
use emberwick_runtime_client::protocol::code;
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
                        "emberwick-runtime",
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
        "app": {"name": "emberwick", "exe": r"C:\Users\Anna\AppData\Local\Programs\Emberwick\emberwick-app.exe"},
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

/// A runtime with every module, two folders, three programs and three wake words.
pub struct Runtime {
    folders: Vec<Value>,
    syncing: HashMap<String, u32>,
    phrases: Vec<Value>,
}

impl Default for Runtime {
    fn default() -> Self {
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
            "emberwick-runtime",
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
                    "apps": [obsidian, app("emberwick-runtime", r"C:\Users\Anna\AppData\Local\Programs\Emberwick\emberwick.exe", 3)],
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
            "recorded_by": {"name": "emberwick", "dir": emberwick},
            "details": details("normal", 3), "detections_7d": 9, "false_triggers_7d": 2,
            "apps": [
                app("emberwick", &format!(r"{emberwick}\emberwick.exe"), 20, &["notify", "audio"], true),
                app("hausautomation", r"C:\Users\Anna\Tools\Licht\licht.exe", 4, &["notify"], false),
            ],
        }),
        json!({
            "id": "7b03e5d4", "phrase": "Computer",
            "recorded_by": {"name": "emberwick", "dir": emberwick},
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
    fn status(&self) -> Value {
        let module = |state: &str, loaded: bool| json!({"state": state, "installed": state != "not_installed", "enabled": state != "disabled", "loaded": loaded});
        let mut wakeword = module("loaded", true);
        wakeword["listening"] = json!({"state": "listening", "reason": null, "subscriptions": 1, "paused_by": 0});
        // Three connections: this window and two programs.
        let now = emberwick_core::time::now_ms();
        let emberwick = r"C:\Users\Anna\AppData\Local\Programs\Emberwick";
        let obsidian = r"C:\Users\Anna\AppData\Local\Programs\Obsidian";
        let programs = json!([
            {"name": "emberwick-runtime", "exe": format!(r"{emberwick}\emberwick.exe"), "dir": emberwick,
             "modules": ["wakeword", "tts", "index"], "last_ms": now - 40_000, "connected": true},
            {"name": "emberwick", "exe": format!(r"{emberwick}\emberwick-app.exe"), "dir": emberwick,
             "modules": ["photos"], "last_ms": now - 3_600_000, "connected": true},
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
