//! `--demo`: sample data in place of the runtime, for snapshots and measurements. Nothing
//! here touches the runtime, the settings or a file.

use std::collections::HashMap;

use emberwick_runtime_client::Error;
use emberwick_runtime_client::consent::ConsentApi;
use emberwick_runtime_client::protocol::code;
use serde_json::{Value, json};

use crate::rpc::Rpc;

const DAY_MS: i64 = 86_400_000;

/// Two programs asking at once.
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
            ],
        }
    }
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

/// A runtime with every module, two folders and three programs.
pub struct Runtime {
    folders: Vec<Value>,
    syncing: HashMap<String, u32>,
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
        }
    }
}

impl Runtime {
    fn status(&self) -> Value {
        let module = |state: &str, loaded: bool| json!({"state": state, "installed": state != "not_installed", "enabled": state != "disabled", "loaded": loaded});
        json!({"modules": {
            "ocr": module("idle", false),
            "stt": module("disabled", false),
            "embed": module("loaded", true),
            "index": module("idle", false),
            "tts": module("idle", false),
            "photos": module("idle", false),
        }})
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
