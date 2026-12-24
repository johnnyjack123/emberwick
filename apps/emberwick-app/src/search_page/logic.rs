//! What the search page shows, from the runtime's answers and the local settings,
//! without any UI: the folders for the notes search with their state, the messages
//! for every outcome, the embedding model and the launcher hotkey. Tests drive it
//! with a fake runtime.

use std::path::Path;

use emberwick_core::app::{DISPLAY_NAME, RUNTIME_DISPLAY_NAME};
use emberwick_core::config::Config;
use emberwick_core::ipc::HotkeyState;
use emberwick_core::time::LocalTime;
use emberwick_core::tr;
use emberwick_runtime_client::protocol::{code, method};
use serde_json::{Value, json};

/// A runtime call that went wrong.
#[derive(Clone, Debug, PartialEq)]
pub enum Failure {
    /// The runtime answered with a JSON-RPC error; `message` is in the app's language.
    Rpc { code: i64, message: String },
    /// No answer: not running, not installed, connection lost. Already a sentence.
    Other(String),
}

impl From<emberwick_runtime_client::Error> for Failure {
    fn from(e: emberwick_runtime_client::Error) -> Self {
        match e {
            emberwick_runtime_client::Error::Rpc { code, message, .. } => {
                Failure::Rpc { code, message }
            }
            other => Failure::Other(other.to_string()),
        }
    }
}

/// The runtime as this page uses it.
pub trait Runtime {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, Failure>;
}

impl Runtime for emberwick_runtime_client::Client {
    fn call(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
        emberwick_runtime_client::Client::call(self, method, params).map_err(Failure::from)
    }
}

/// What the user did, for the wording of a failure.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Op {
    List,
    Add,
    Remove,
    Sync,
}

/// How a folder is doing; the UI picks icon and colour by it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tone {
    Good,
    Busy,
    Waiting,
}

impl Tone {
    /// Shared with `ui/search.slint`.
    pub fn as_int(self) -> i32 {
        match self {
            Tone::Good => 0,
            Tone::Busy => 1,
            Tone::Waiting => 2,
        }
    }
}

/// One folder of `index.list`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Folder {
    pub index: String,
    pub path: String,
    pub state: String,
    /// Notes in the index.
    pub files: u64,
    pub synced_at: Option<i64>,
    pub phase: String,
    pub done: u64,
    pub total: u64,
    pub pending_files: u64,
    /// Why the last sync stopped early (`battery`, `no_model`, `cancelled`).
    pub stopped: String,
}

impl Folder {
    fn from_json(v: &Value) -> Option<Folder> {
        let s = |key: &str| v[key].as_str().unwrap_or("").to_string();
        let n = |v: &Value| v.as_u64().unwrap_or(0);
        let index = s("index");
        let path = s("path");
        if index.is_empty() || path.is_empty() {
            return None;
        }
        Some(Folder {
            index,
            path,
            state: s("state"),
            files: n(&v["files"]),
            synced_at: v["synced_at"].as_i64(),
            phase: v["sync"]["phase"].as_str().unwrap_or("").to_string(),
            done: n(&v["sync"]["done"]),
            total: n(&v["sync"]["total"]),
            pending_files: n(&v["pending_files"]),
            stopped: v["last_sync"]["report"]["stopped"]
                .as_str()
                .unwrap_or("")
                .to_string(),
        })
    }

    /// The folder's own name, e.g. `Tresor` for `C:\Users\me\Tresor`.
    pub fn name(&self) -> String {
        Path::new(&self.path)
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| self.path.clone())
    }

    /// A sync is queued or running: worth asking again soon.
    pub fn busy(&self) -> bool {
        matches!(self.state.as_str(), "new" | "queued" | "syncing")
    }

    /// 0…1 while the runtime knows how far it is; negative while it does not.
    pub fn progress(&self) -> f32 {
        if self.state == "syncing" && self.total > 0 && self.phase != "scan" {
            (self.done as f32 / self.total as f32).clamp(0.0, 1.0)
        } else {
            -1.0
        }
    }

    /// The state line and its tone.
    pub fn status(&self) -> (String, Tone) {
        match self.state.as_str() {
            "new" | "queued" => (
                tr!("Abgleich wartet …", "Sync is waiting…").into(),
                Tone::Busy,
            ),
            "syncing" => {
                let text = match self.phase.as_str() {
                    "read" => tr!(
                        "Notizen werden gelesen ({done} von {total})",
                        "Reading notes ({done} of {total})",
                        done = self.done,
                        total = self.total
                    ),
                    "embed" => tr!(
                        "Notizen werden eingebettet ({done} von {total})",
                        "Embedding notes ({done} of {total})",
                        done = self.done,
                        total = self.total
                    ),
                    _ => tr!("Ordner wird durchgesehen …", "Looking through the folder…").into(),
                };
                (text, Tone::Busy)
            }
            "pending" => {
                let text = match self.stopped.as_str() {
                    "no_model" => tr!(
                        "{n} Notizen warten auf das Einbettungsmodell.",
                        "{n} notes are waiting for the embedding model.",
                        n = self.pending_files
                    ),
                    _ => tr!(
                        "{n} Notizen warten aufs Netzteil; neue Notizen werden nur am Netzteil eingebettet.",
                        "{n} notes are waiting for power; new notes are only embedded while plugged in.",
                        n = self.pending_files
                    ),
                };
                (text, Tone::Waiting)
            }
            "ready" => (tr!("Auf dem neuesten Stand", "Up to date").into(), Tone::Good),
            other => (other.to_string(), Tone::Waiting),
        }
    }

    /// Notes and the last complete sync.
    pub fn detail(&self) -> String {
        let notes = match self.files {
            1 => tr!("1 Notiz", "1 note").to_string(),
            n => tr!("{n} Notizen", "{n} notes", n = emberwick_core::i18n::int(n)),
        };
        match self.synced_at {
            Some(ms) if ms > 0 => tr!(
                "{notes} · zuletzt abgeglichen {when}",
                "{notes} · last synced {when}",
                notes = notes,
                when = LocalTime::from_unix_ms(ms).display()
            ),
            _ => tr!(
                "{notes} · noch nie ganz abgeglichen",
                "{notes} · never fully synced",
                notes = notes
            ),
        }
    }
}

/// The folders of an `index.list` answer, in its order.
pub fn parse_list(v: &Value) -> Vec<Folder> {
    v["indexes"]
        .as_array()
        .map(|a| a.iter().filter_map(Folder::from_json).collect())
        .unwrap_or_default()
}

/// Whether the page should ask again in a moment.
pub fn needs_poll(folders: &[Folder]) -> bool {
    folders.iter().any(Folder::busy)
}

pub fn list(rt: &mut dyn Runtime) -> Result<Vec<Folder>, Failure> {
    rt.call(method::INDEX_LIST, json!({})).map(|v| parse_list(&v))
}

/// The outcome of `index.add_folder`, as a sentence for the user.
pub fn add(rt: &mut dyn Runtime, folder: &Path) -> Result<String, Failure> {
    let v = rt.call(
        method::INDEX_ADD_FOLDER,
        json!({ "path": folder.display().to_string() }),
    )?;
    Ok(if v["approved"] == "before" {
        tr!(
            "Dieser Ordner war schon freigegeben.",
            "This folder was already shared."
        )
        .into()
    } else {
        tr!(
            "Ordner hinzugefügt. Der erste Abgleich läuft; neue Notizen werden nur am Netzteil eingebettet.",
            "Folder added. The first sync is running; new notes are only embedded while plugged in."
        )
        .into()
    })
}

pub fn remove(rt: &mut dyn Runtime, index: &str) -> Result<(), Failure> {
    rt.call(method::INDEX_REMOVE, json!({ "index": index }))
        .map(|_| ())
}

/// Starts a sync of one folder, or of all of them; how many are queued.
pub fn sync(rt: &mut dyn Runtime, index: Option<&str>) -> Result<u64, Failure> {
    let params = match index {
        Some(i) => json!({ "index": i }),
        None => json!({}),
    };
    rt.call(method::INDEX_SYNC, params)
        .map(|v| v["queued"].as_u64().unwrap_or(0))
}

/// A failure as the page shows it.
pub fn message(f: &Failure, op: Op) -> String {
    let (code, message) = match f {
        Failure::Other(text) => return text.clone(),
        Failure::Rpc { code, message } => (*code, message.as_str()),
    };
    match code {
        // The setup installs the manager; this is left for a broken or partial install.
        code::CONSENT_UNAVAILABLE => tr!(
            "Die Laufzeit-Verwaltung „{manager}“ ließ sich nicht starten. Sie fragt dich, ob {app} \
             einen Ordner durchsuchen darf. Fehlt sie, installiere {app} bitte neu.",
            "The runtime manager \"{manager}\" couldn't be started. It asks you whether {app} may \
             search a folder. If it's missing, please reinstall {app}.",
            manager = RUNTIME_DISPLAY_NAME,
            app = DISPLAY_NAME
        ),
        code::CONSENT_DENIED => tr!(
            "Die Freigabe wurde abgelehnt; der Ordner wird nicht durchsucht.",
            "Sharing was declined; the folder won't be searched."
        )
        .into(),
        code::CONSENT_TIMEOUT => tr!(
            "Auf die Rückfrage kam keine Antwort. Bitte noch einmal versuchen.",
            "The request for permission wasn't answered. Please try again."
        )
        .into(),
        code::INVALID_PARAMS if op == Op::Add => tr!(
            "Dieser Ordner lässt sich nicht durchsuchen: {message}",
            "This folder can't be searched: {message}",
            message = message
        ),
        code::INVALID_INPUT if op == Op::Add => tr!(
            "Der Ordner fehlt oder ist nicht lesbar.",
            "The folder is missing or can't be read."
        )
        .into(),
        code::NOT_APPROVED => tr!(
            "Dieser Ordner ist für {app} nicht mehr freigegeben.",
            "This folder isn't shared with {app} any more.",
            app = DISPLAY_NAME
        ),
        code::MODULE_DISABLED => tr!(
            "Die semantische Suche ist abgeschaltet (Einstellungen › Lokale KI-Laufzeit).",
            "Semantic search is turned off (Settings › Local AI runtime)."
        )
        .into(),
        code::METHOD_NOT_FOUND => tr!(
            "Die installierte KI-Laufzeit kennt die Notizsuche noch nicht. Bitte {app} aktualisieren.",
            "The installed AI runtime doesn't know the notes search yet. Please update {app}.",
            app = DISPLAY_NAME
        ),
        code::BUSY => tr!(
            "Gerade warten zu viele Rückfragen. Bitte gleich noch einmal versuchen.",
            "Too many requests are waiting right now. Please try again in a moment."
        )
        .into(),
        _ => tr!(
            "{message} (Code {code})",
            "{message} (code {code})",
            message = message,
            code = code
        ),
    }
}

/// The embedding model the settings choose.
#[derive(Clone, Debug, PartialEq)]
pub struct ModelState {
    pub name: String,
    pub text: String,
    /// 0 ready, 1 missing or incomplete (download on the Models page), 2 switched off.
    pub state: i32,
}

pub fn model_state(config: &Config, models_dir: &Path) -> ModelState {
    use emberwick_models::{PACKAGES, State};
    let package = PACKAGES
        .iter()
        .find(|p| p.id.starts_with("embed-") && (p.in_use)(config));
    let name = package.map(|p| p.name.get().to_string()).unwrap_or_default();
    if !config.runtime.embed.enabled || !config.runtime.index.enabled {
        return ModelState {
            name,
            text: tr!(
                "Die semantische Suche ist abgeschaltet (Einstellungen › Lokale KI-Laufzeit). Der Launcher findet Notizen dann nicht.",
                "Semantic search is turned off (Settings › Local AI runtime). The launcher won't find notes then."
            )
            .into(),
            state: 2,
        };
    }
    let Some(package) = package else {
        return ModelState {
            name,
            text: String::new(),
            state: 1,
        };
    };
    match package.scan(models_dir).state {
        State::Complete => ModelState {
            name,
            text: tr!(
                "Installiert. Es läuft auf diesem Gerät.",
                "Installed. It runs on this device."
            )
            .into(),
            state: 0,
        },
        State::Missing => ModelState {
            name,
            text: tr!(
                "Nicht installiert. Bis dahin findet der Launcher Notizen nur nach ihren Wörtern.",
                "Not installed. Until then the launcher finds notes by their words only."
            )
            .into(),
            state: 1,
        },
        State::Incomplete => ModelState {
            name,
            text: tr!(
                "Unvollständig. Bitte unter „Modelle“ ergänzen.",
                "Incomplete. Please complete it on the Models page."
            )
            .into(),
            state: 1,
        },
    }
}

/// A warning when the background process could not register the launcher hotkey.
pub fn hotkey_warning(hotkey: &str, enabled: bool, state: Option<HotkeyState>) -> String {
    if !enabled || hotkey.trim().is_empty() || state != Some(HotkeyState::Taken) {
        return String::new();
    }
    tr!(
        "{keys} ist schon von einem anderen Programm belegt, etwa von PowerToys Run. Bitte ein anderes Kürzel wählen oder es dort freigeben.",
        "{keys} is already taken by another program, for example PowerToys Run. Please choose another shortcut or free it there.",
        keys = emberwick_core::hotkey::display(hotkey)
    )
}

/// A runtime for `--search-demo` and the snapshots: a few folders in every state,
/// kept for the life of the process, never a real folder.
pub mod demo {
    use std::sync::Mutex;

    use super::*;

    static FOLDERS: Mutex<Option<Vec<Value>>> = Mutex::new(None);

    fn initial() -> Vec<Value> {
        let base = emberwick_core::time::now_ms();
        vec![
            json!({"index":"a1","path":r"C:\Users\Demo\Documents\Tresor","state":"ready","files":1834,
                   "synced_at": base - 7 * 60_000}),
            json!({"index":"b2","path":r"C:\Users\Demo\Documents\Projekte\Notizen 2026","state":"syncing",
                   "files":212,"synced_at": base - 26 * 3_600_000,
                   "sync":{"phase":"embed","done":120,"total":310}}),
            json!({"index":"c3","path":r"D:\Archiv\Rezepte","state":"pending","files":95,"pending_files":12,
                   "synced_at": null,"last_sync":{"report":{"stopped":"battery"}}}),
        ]
    }

    pub struct Demo;

    impl Runtime for Demo {
        fn call(&mut self, m: &str, params: Value) -> Result<Value, Failure> {
            let mut guard = FOLDERS.lock().unwrap_or_else(|e| e.into_inner());
            let folders = guard.get_or_insert_with(initial);
            match m {
                method::INDEX_LIST => Ok(json!({ "indexes": folders.clone() })),
                method::INDEX_REMOVE => {
                    folders.retain(|f| f["index"] != params["index"]);
                    Ok(json!({ "removed": true }))
                }
                method::INDEX_SYNC => Ok(json!({ "queued": 1 })),
                method::INDEX_ADD_FOLDER => Err(Failure::Rpc {
                    code: code::CONSENT_UNAVAILABLE,
                    message: "no manager".into(),
                }),
                _ => Err(Failure::Rpc {
                    code: code::METHOD_NOT_FOUND,
                    message: m.into(),
                }),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::VecDeque;

    use emberwick_core::i18n::{Lang, scoped};

    use super::*;

    /// Answers in order and records what was asked.
    #[derive(Default)]
    struct Fake {
        answers: VecDeque<Result<Value, Failure>>,
        calls: Vec<(String, Value)>,
    }

    impl Fake {
        fn with(answers: impl IntoIterator<Item = Result<Value, Failure>>) -> Fake {
            Fake {
                answers: answers.into_iter().collect(),
                calls: Vec::new(),
            }
        }
    }

    impl Runtime for Fake {
        fn call(&mut self, method: &str, params: Value) -> Result<Value, Failure> {
            self.calls.push((method.to_string(), params));
            self.answers
                .pop_front()
                .unwrap_or_else(|| Err(Failure::Other("no answer".into())))
        }
    }

    fn rpc(code: i64) -> Failure {
        Failure::Rpc {
            code,
            message: "Ordner nicht erlaubt".into(),
        }
    }

    fn listing() -> Value {
        json!({"indexes":[
            {"index":"78420129c992db41","path":"C:\\Users\\me\\Documents\\Tresor","state":"ready",
             "files":1834,"synced_at":1798073100000_i64,"pending_files":0},
            {"index":"2","path":"D:\\Notizen","state":"syncing","files":3,"synced_at":null,
             "sync":{"phase":"embed","done":30,"total":120}},
            {"index":"3","path":"E:\\Rezepte","state":"pending","files":1,"pending_files":4,
             "last_sync":{"report":{"stopped":"no_model"}}},
            {"index":"","path":"broken"}
        ]})
    }

    #[test]
    fn the_list_becomes_rows_with_their_state() {
        let _l = scoped(Lang::De);
        let mut rt = Fake::with([Ok(listing())]);
        let folders = list(&mut rt).unwrap();
        assert_eq!(rt.calls[0].0, "index.list");
        assert_eq!(folders.len(), 3, "a row without index is left out");

        let ready = &folders[0];
        assert_eq!(ready.name(), "Tresor");
        assert_eq!(ready.status(), ("Auf dem neuesten Stand".to_string(), Tone::Good));
        assert!(ready.detail().starts_with("1.834 Notizen · zuletzt abgeglichen "), "{}", ready.detail());
        assert!(!ready.busy());
        assert!(ready.progress() < 0.0);

        let syncing = &folders[1];
        assert_eq!(syncing.status().0, "Notizen werden eingebettet (30 von 120)");
        assert!((syncing.progress() - 0.25).abs() < 1e-6);
        assert_eq!(syncing.detail(), "3 Notizen · noch nie ganz abgeglichen");

        let pending = &folders[2];
        assert_eq!(pending.status(), ("4 Notizen warten auf das Einbettungsmodell.".into(), Tone::Waiting));
        assert_eq!(pending.detail(), "1 Notiz · noch nie ganz abgeglichen");

        assert!(needs_poll(&folders), "polls while a sync runs");
        assert!(!needs_poll(&folders[..1]));
        assert!(!needs_poll(&[]));

        let _l = scoped(Lang::En);
        assert_eq!(syncing.status().0, "Embedding notes (30 of 120)");
        assert_eq!(pending.detail(), "1 note · never fully synced");
    }

    #[test]
    fn every_state_has_words() {
        for lang in Lang::ALL {
            let _l = scoped(lang);
            for state in ["new", "queued", "syncing", "pending", "ready"] {
                for phase in ["scan", "read", "embed"] {
                    let f = Folder {
                        state: state.into(),
                        phase: phase.into(),
                        ..Folder::default()
                    };
                    assert!(!f.status().0.is_empty(), "{lang:?} {state} {phase}");
                }
            }
        }
        // Scanning has no count to show.
        let f = Folder {
            state: "syncing".into(),
            phase: "scan".into(),
            total: 4,
            ..Folder::default()
        };
        assert!(f.progress() < 0.0);
    }

    #[test]
    fn adding_asks_for_the_folder_and_explains_the_outcome() {
        let _l = scoped(Lang::De);
        let dir = emberwick_core::files::TestDir::new("search-page-add");
        let mut rt = Fake::with([
            Ok(json!({"index":"1","approved":"now","created":true})),
            Ok(json!({"index":"1","approved":"before","created":false})),
            Err(rpc(code::CONSENT_UNAVAILABLE)),
            Err(rpc(code::CONSENT_DENIED)),
            Err(rpc(code::CONSENT_TIMEOUT)),
            Err(rpc(code::INVALID_PARAMS)),
            Err(rpc(code::INVALID_INPUT)),
            Err(Failure::Other("Die lokale KI-Laufzeit ist nicht installiert.".into())),
        ]);
        assert!(add(&mut rt, dir.path()).unwrap().starts_with("Ordner hinzugefügt."));
        assert_eq!(rt.calls[0].0, "index.add_folder");
        assert_eq!(rt.calls[0].1["path"], dir.path().display().to_string());
        assert_eq!(add(&mut rt, dir.path()).unwrap(), "Dieser Ordner war schon freigegeben.");

        let mut texts = Vec::new();
        for _ in 0..6 {
            texts.push(message(&add(&mut rt, dir.path()).unwrap_err(), Op::Add));
        }
        assert!(texts[0].contains(RUNTIME_DISPLAY_NAME) && texts[0].contains("Laufzeit-Verwaltung"), "{}", texts[0]);
        assert!(texts[1].contains("abgelehnt"));
        assert!(texts[2].contains("keine Antwort"));
        assert_eq!(texts[3], "Dieser Ordner lässt sich nicht durchsuchen: Ordner nicht erlaubt");
        assert_eq!(texts[4], "Der Ordner fehlt oder ist nicht lesbar.");
        assert_eq!(texts[5], "Die lokale KI-Laufzeit ist nicht installiert.");
        // Every message exists in English too, and none is the bare code.
        let _l = scoped(Lang::En);
        for code in [
            code::CONSENT_UNAVAILABLE,
            code::CONSENT_DENIED,
            code::CONSENT_TIMEOUT,
            code::INVALID_PARAMS,
            code::INVALID_INPUT,
            code::NOT_APPROVED,
            code::MODULE_DISABLED,
            code::METHOD_NOT_FOUND,
            code::BUSY,
        ] {
            let text = message(&rpc(code), Op::Add);
            assert!(!text.contains("Ordner lassen") && !text.contains("(code"), "{code}: {text}");
        }
        assert_eq!(message(&rpc(-1), Op::List), "Ordner nicht erlaubt (code -1)");
    }

    #[test]
    fn remove_and_sync_name_the_folder() {
        let mut rt = Fake::with([
            Ok(json!({"removed":true})),
            Ok(json!({"queued":1,"indexes":["1"]})),
            Ok(json!({"queued":3})),
            Err(rpc(code::NOT_APPROVED)),
        ]);
        remove(&mut rt, "1").unwrap();
        assert_eq!(sync(&mut rt, Some("1")).unwrap(), 1);
        assert_eq!(sync(&mut rt, None).unwrap(), 3);
        assert!(matches!(sync(&mut rt, Some("9")), Err(Failure::Rpc { code: code::NOT_APPROVED, .. })));
        let methods: Vec<(&str, &Value)> = rt.calls.iter().map(|(m, p)| (m.as_str(), p)).collect();
        assert_eq!(methods[0], ("index.remove", &json!({"index":"1"})));
        assert_eq!(methods[1], ("index.sync", &json!({"index":"1"})));
        assert_eq!(methods[2], ("index.sync", &json!({})));
    }

    #[test]
    fn the_model_state_follows_the_settings_and_the_folder() {
        let _l = scoped(Lang::De);
        let dir = emberwick_core::files::TestDir::new("search-page-model");
        let mut config = Config::default();
        let missing = model_state(&config, dir.path());
        assert_eq!(missing.state, 1);
        assert!(missing.name.contains("EmbeddingGemma"), "{}", missing.name);
        assert!(missing.text.starts_with("Nicht installiert"));

        config.runtime.embed.model = emberwick_core::config::EmbedModelKind::E5;
        assert!(model_state(&config, dir.path()).name.contains("e5"));

        config.runtime.index.enabled = false;
        assert_eq!(model_state(&config, dir.path()).state, 2);
    }

    #[test]
    fn a_taken_hotkey_is_named() {
        let _l = scoped(Lang::De);
        let taken = Some(HotkeyState::Taken);
        let text = hotkey_warning("Alt+Leertaste", true, taken);
        assert!(text.starts_with("Alt+Leertaste ist schon"), "{text}");
        assert!(hotkey_warning("Alt+Leertaste", false, taken).is_empty());
        assert!(hotkey_warning("", true, taken).is_empty());
        assert!(hotkey_warning("Alt+Leertaste", true, Some(HotkeyState::Registered)).is_empty());
        assert!(hotkey_warning("Alt+Leertaste", true, None).is_empty(), "daemon not running");
        let _l = scoped(Lang::En);
        assert!(hotkey_warning("Alt+Leertaste", true, taken).starts_with("Alt+Space is already taken"));
    }

    #[test]
    fn the_demo_runtime_lists_and_forgets() {
        let mut rt = demo::Demo;
        let before = list(&mut rt).unwrap();
        assert_eq!(before.len(), 3);
        assert!(before.iter().all(|f| !f.path.is_empty()));
        assert!(matches!(add(&mut rt, Path::new(r"C:\x")), Err(Failure::Rpc { code: code::CONSENT_UNAVAILABLE, .. })));
    }
}
