//! Notes from the runtime's semantic search. Two connections: one answers by words at
//! once (BM25 needs no model), the other loads the embedding model as soon as the
//! launcher opens and answers by meaning once it is warm.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use emberwick_core::files::{self, Kind};
use emberwick_core::{app, info, tr, warn};
use emberwick_runtime_client::protocol::{code, method};
use emberwick_runtime_client::{Client, Error};

use super::results::NoteHit;

/// Typing pauses this long before a search by meaning starts.
const DEBOUNCE: Duration = Duration::from_millis(150);
const MAX_HITS: usize = 8;

/// A folder approved for this program, as `index.list` reports it.
#[derive(Clone, Debug, PartialEq)]
pub struct Folder {
    pub path: PathBuf,
    pub state: String,
    pub files: u64,
    pub synced_ms: i64,
}

/// How a launcher's `--folder` relates to the folders approved for the notes search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    /// An approved folder or a folder inside one: searched as a whole.
    Inside,
    /// It holds approved folders, which are searched; the rest of it is not.
    Contains,
    /// Nothing of it is approved: the notes search has nothing to look in.
    Outside,
}

pub fn coverage(folder: &Path, approved: &[Folder]) -> Coverage {
    let f = normalized(folder);
    if approved.iter().any(|a| within(&f, &normalized(&a.path))) {
        Coverage::Inside
    } else if approved.iter().any(|a| within(&normalized(&a.path), &f)) {
        Coverage::Contains
    } else {
        Coverage::Outside
    }
}

/// Whether a search limited to `scope` reaches the approved `folder`: the scope lies
/// inside it or holds it.
pub fn reaches(scope: Option<&Path>, folder: &Path) -> bool {
    scope.is_none_or(|s| {
        let (s, f) = (normalized(s), normalized(folder));
        within(&s, &f) || within(&f, &s)
    })
}

/// Lower case, backslashes, no `\\?\` and no trailing separator: Windows paths compare
/// without case, and `C:\` must match `C:\Daten`.
fn normalized(p: &Path) -> String {
    let s = p.to_string_lossy().replace('/', "\\");
    let s = s.strip_prefix(r"\\?\").unwrap_or(&s);
    s.trim_end_matches('\\').to_lowercase()
}

fn within(inner: &str, outer: &str) -> bool {
    inner == outer || inner.strip_prefix(outer).is_some_and(|rest| rest.starts_with('\\'))
}

/// Asks the runtime to add `folder` to the notes search; it asks the user first, in a
/// window of its own, and answers when they did (or after two minutes). `Ok`: added.
/// Either way the text says what happened.
pub fn add_folder(folder: &Path) -> Result<String, String> {
    let r = connect().and_then(|mut c| c.add_folder(folder));
    match &r {
        Ok(_) => info!("Launcher: Ordner für die Notizsuche hinzugefügt"),
        Err(e) => warn!("Launcher: Ordner nicht hinzugefügt: {e}"),
    }
    added(r)
}

pub fn added(r: Result<Value, Error>) -> Result<String, String> {
    match r {
        Ok(v) if v["approved"] == "before" => Ok(tr!(
            "Dieser Ordner war schon freigegeben.",
            "This folder was already shared."
        )
        .into()),
        Ok(_) => Ok(tr!(
            "Ordner hinzugefügt, er wird jetzt indexiert.",
            "Folder added, it's being indexed now."
        )
        .into()),
        Err(Error::Rpc { code: c, message, .. }) => Err(match c {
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
            code::CONSENT_UNAVAILABLE => tr!(
                "Die Laufzeit-Verwaltung „{manager}“ ließ sich nicht starten. Fehlt sie, installiere {app} bitte neu.",
                "The runtime manager \"{manager}\" couldn't be started. If it's missing, please reinstall {app}.",
                manager = app::RUNTIME_DISPLAY_NAME,
                app = app::DISPLAY_NAME
            ),
            code::MODULE_DISABLED => tr!(
                "Die semantische Suche ist abgeschaltet (Einstellungen › Lokale KI-Laufzeit).",
                "Semantic search is turned off (Settings › Local AI runtime)."
            )
            .into(),
            code::INVALID_PARAMS => tr!(
                "Dieser Ordner lässt sich nicht durchsuchen: {message}",
                "This folder can't be searched: {message}",
                message = message
            ),
            code::INVALID_INPUT => tr!(
                "Der Ordner fehlt oder ist nicht lesbar.",
                "The folder is missing or can't be read."
            )
            .into(),
            _ => tr!("Ordner nicht hinzugefügt: {message}", "Folder not added: {message}", message = message),
        }),
        Err(e) => Err(tr!(
            "Die lokale KI-Laufzeit ist nicht erreichbar: {e}",
            "The local AI runtime can't be reached: {e}",
            e = e
        )),
    }
}

#[derive(Debug)]
pub enum Event {
    /// The folders approved for the launcher (empty: none yet), or why the runtime
    /// is not reachable.
    Folders(Result<Vec<Folder>, String>),
    Hits {
        generation: u64,
        semantic: bool,
        hits: Vec<NoteHit>,
    },
    /// The model is loaded.
    Warm,
    /// No search by meaning (model missing, module off): words only.
    SemanticOff(String),
}

struct Query {
    generation: u64,
    text: String,
}

pub struct Notes {
    keyword: Sender<Query>,
    semantic: Option<Sender<Query>>,
    pub events: Receiver<Event>,
}

type Wake = Arc<dyn Fn() + Send + Sync>;

impl Notes {
    /// Connects in the background; `folder` limits every search (`--folder`).
    pub fn start(folder: Option<PathBuf>, semantic: bool, wake: Wake) -> Notes {
        let (tx, events) = channel();
        let (keyword, keyword_rx) = channel();
        {
            let (tx, wake, folder) = (tx.clone(), wake.clone(), folder.clone());
            spawn("emberwick-notes-words", move || keyword_loop(keyword_rx, folder, tx, wake));
        }
        let semantic = semantic.then(|| {
            let (stx, srx) = channel();
            spawn("emberwick-notes-meaning", move || semantic_loop(srx, folder, tx, wake));
            stx
        });
        Notes {
            keyword,
            semantic,
            events,
        }
    }

    pub fn search(&self, generation: u64, text: &str) {
        let q = || Query {
            generation,
            text: text.to_string(),
        };
        let _ = self.keyword.send(q());
        if let Some(s) = &self.semantic {
            let _ = s.send(q());
        }
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        warn!("Thread {name} startet nicht: {e}");
    }
}

fn connect() -> Result<Client, Error> {
    let mut c = Client::connect()?;
    c.hello(app::RUNTIME_CLIENT_NAME)?;
    Ok(c)
}

fn since_start() -> f64 {
    emberwick_ui::metrics::ms_since_process_start()
}

fn list(c: &mut Client) -> Result<Vec<Folder>, Error> {
    let v = c.call(method::INDEX_LIST, json!({}))?;
    Ok(folders(&v))
}

/// Whether an `index.list` entry may be read for `content` (`notes` or `photos`);
/// runtimes from before photos list notes folders only.
pub fn has_content(f: &Value, content: &str) -> bool {
    match f["content"].as_array() {
        Some(list) => list.iter().any(|c| c == content),
        None => content == "notes",
    }
}

pub fn folders(v: &Value) -> Vec<Folder> {
    v["indexes"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|f| has_content(f, "notes"))
                .filter_map(|f| {
                    Some(Folder {
                        path: PathBuf::from(f["path"].as_str()?),
                        state: f["state"].as_str().unwrap_or_default().to_string(),
                        files: f["files"].as_u64().unwrap_or(0),
                        synced_ms: f["synced_at"].as_i64().unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn keyword_loop(rx: Receiver<Query>, folder: Option<PathBuf>, tx: Sender<Event>, wake: Wake) {
    let t = Instant::now();
    let mut c = match connect() {
        Ok(c) => c,
        Err(e) => {
            warn!("Laufzeit nicht erreichbar: {e}");
            let _ = tx.send(Event::Folders(Err(e.to_string())));
            wake();
            return;
        }
    };
    let found = list(&mut c);
    info!(
        "Notizen: Laufzeit verbunden nach {} ms ({:.0} ms seit Start), {} Ordner",
        t.elapsed().as_millis(),
        since_start(),
        found.as_ref().map_or(0, Vec::len)
    );
    // A `--folder` outside every approved folder: the runtime would refuse each search.
    let none = found.as_ref().map_or(true, |f| !searchable(folder.as_deref(), f));
    let _ = tx.send(Event::Folders(found.map_err(|e| e.to_string())));
    wake();
    if none {
        return;
    }
    let mut vaults = Vaults::default();
    while let Some(q) = latest(&rx) {
        if q.text.trim().is_empty() {
            continue;
        }
        let t = Instant::now();
        match search(&mut c, &q.text, "keyword", folder.as_deref(), &mut vaults) {
            Ok(hits) => {
                info!(
                    "Notizen nach Wörtern: {} Treffer in {} ms",
                    hits.len(),
                    t.elapsed().as_millis()
                );
                let _ = tx.send(Event::Hits {
                    generation: q.generation,
                    semantic: false,
                    hits,
                });
                wake();
            }
            Err(e) => warn!("Notizsuche nach Wörtern fehlgeschlagen: {e}"),
        }
    }
}

fn semantic_loop(rx: Receiver<Query>, folder: Option<PathBuf>, tx: Sender<Event>, wake: Wake) {
    let mut c = match connect() {
        Ok(c) => c,
        Err(_) => return,
    };
    match list(&mut c) {
        // Not even the model is loaded for a folder that cannot be searched.
        Ok(f) if searchable(folder.as_deref(), &f) => {}
        _ => return,
    }
    // A search loads the model and the folder's vectors: the first real query
    // then costs only its own embedding.
    let t = Instant::now();
    let mut vaults = Vaults::default();
    match search(&mut c, "warm", "semantic", folder.as_deref(), &mut vaults) {
        Ok(_) => {
            info!(
                "Notizen: Modell warm nach {} ms ({:.0} ms seit Start)",
                t.elapsed().as_millis(),
                since_start()
            );
            let _ = tx.send(Event::Warm);
            wake();
        }
        Err(e) => {
            let off = matches!(&e, Error::Rpc { code: c, .. }
                if [code::MODEL_MISSING, code::MODULE_DISABLED, code::SERVICE_UNAVAILABLE].contains(c));
            warn!("Notizsuche nach Bedeutung nicht möglich: {e}");
            if off {
                let _ = tx.send(Event::SemanticOff(e.to_string()));
                wake();
                return;
            }
        }
    }
    let mut first = true;
    while let Some(mut q) = latest(&rx) {
        // Wait for a pause in typing; a newer query replaces this one.
        loop {
            match rx.recv_timeout(DEBOUNCE) {
                Ok(newer) => q = newer,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if q.text.trim().is_empty() {
            continue;
        }
        let t = Instant::now();
        match search(&mut c, &q.text, "semantic", folder.as_deref(), &mut vaults) {
            Ok(hits) => {
                info!(
                    "Notizen nach Bedeutung: {} Treffer in {} ms{}",
                    hits.len(),
                    t.elapsed().as_millis(),
                    if first {
                        format!(" (erste, {:.0} ms seit Start)", since_start())
                    } else {
                        String::new()
                    }
                );
                first = false;
                let _ = tx.send(Event::Hits {
                    generation: q.generation,
                    semantic: true,
                    hits,
                });
                wake();
            }
            Err(e) => warn!("Notizsuche nach Bedeutung fehlgeschlagen: {e}"),
        }
    }
}

/// Whether a search can find anything: some folder is approved and `folder`, if
/// given, has a part in one.
fn searchable(folder: Option<&Path>, approved: &[Folder]) -> bool {
    !approved.is_empty() && folder.is_none_or(|f| coverage(f, approved) != Coverage::Outside)
}

/// The newest query waiting; blocks for one if none is. `None`: the launcher is gone.
fn latest(rx: &Receiver<Query>) -> Option<Query> {
    let mut q = rx.recv().ok()?;
    while let Ok(newer) = rx.try_recv() {
        q = newer;
    }
    Some(q)
}

fn search(
    c: &mut Client,
    text: &str,
    mode: &str,
    folder: Option<&Path>,
    vaults: &mut Vaults,
) -> Result<Vec<NoteHit>, Error> {
    let mut params = json!({ "query": text, "mode": mode, "k": MAX_HITS });
    if let Some(f) = folder {
        params["folder"] = json!(f);
    }
    let v = c.call(method::INDEX_SEARCH, params)?;
    Ok(hits(&v, mode == "semantic", vaults))
}

pub fn hits(v: &Value, semantic: bool, vaults: &mut Vaults) -> Vec<NoteHit> {
    v["results"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|h| {
                    let path = PathBuf::from(h["path"].as_str()?);
                    let title = h["title"]
                        .as_str()
                        .filter(|t| !t.is_empty())
                        .map(str::to_string)
                        .or_else(|| Some(path.file_stem()?.to_string_lossy().into_owned()))?;
                    Some(NoteHit {
                        vault: vaults.of(&path),
                        title,
                        heading: h["heading"].as_str().unwrap_or_default().to_string(),
                        snippet: one_line(h["snippet"].as_str().unwrap_or_default()),
                        synced_ms: h["synced_at"].as_i64().unwrap_or(0),
                        semantic,
                        path,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

fn one_line(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Which Obsidian vault a note lies in: the nearest folder above it with an
/// `.obsidian` folder. Remembered per folder, since notes share their folders.
#[derive(Default)]
pub struct Vaults(HashMap<PathBuf, Option<PathBuf>>);

impl Vaults {
    pub fn of(&mut self, note: &Path) -> Option<PathBuf> {
        let mut walked = Vec::new();
        let mut found = None;
        let mut dir = note.parent();
        while let Some(d) = dir {
            if let Some(known) = self.0.get(d) {
                found = known.clone();
                break;
            }
            walked.push(d.to_path_buf());
            // Metadata only: whether the folder is there.
            if files::probe(d.join(".obsidian")) == Some(Kind::Dir) {
                found = Some(d.to_path_buf());
                break;
            }
            dir = d.parent();
        }
        for d in walked {
            self.0.insert(d, found.clone());
        }
        found
    }
}

/// `obsidian://open?path=…` for a note: Obsidian finds the vault itself.
pub fn obsidian_uri(note: &Path) -> String {
    let mut out = String::from("obsidian://open?path=");
    for b in note.to_string_lossy().bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::files::TestDir;

    #[test]
    fn vaults_are_found_above_a_note_and_remembered() {
        let dir = TestDir::new("launcher-vault");
        let vault = dir.join("Tresor");
        files::create_dirs(vault.join(".obsidian")).unwrap();
        files::create_dirs(vault.join("Reisen").join("Norwegen")).unwrap();
        files::create_dirs(dir.join("Lose")).unwrap();
        let mut v = Vaults::default();
        let deep = vault.join("Reisen").join("Norwegen").join("Packliste.md");
        assert_eq!(v.of(&deep).as_deref(), Some(vault.as_path()));
        assert_eq!(v.of(&vault.join("Brot.md")).as_deref(), Some(vault.as_path()));
        assert_eq!(v.of(&dir.join("Lose").join("Zettel.md")), None);
        // Remembered: the answer stays even when the folder goes.
        files::delete_dir(vault.join(".obsidian")).unwrap();
        assert_eq!(v.of(&deep).as_deref(), Some(vault.as_path()));
    }

    #[test]
    fn search_results_become_notes() {
        let dir = TestDir::new("launcher-hits");
        let mut vaults = Vaults::default();
        let note = dir.join("Rezepte").join("Brot.md");
        let v = json!({ "results": [
            { "path": note, "title": "Brot", "heading": "Sauerteig",
              "snippet": "Über Nacht\n  gehen lassen", "score": 0.6, "synced_at": 42 },
            { "path": dir.join("ohne-titel.md"), "title": "", "snippet": "" },
            { "title": "ohne Pfad" },
        ]});
        let h = hits(&v, true, &mut vaults);
        assert_eq!(h.len(), 2);
        assert_eq!((h[0].title.as_str(), h[0].heading.as_str()), ("Brot", "Sauerteig"));
        assert_eq!(h[0].snippet, "Über Nacht gehen lassen");
        assert_eq!((h[0].synced_ms, h[0].semantic, h[0].vault.is_none()), (42, true, true));
        assert_eq!(h[1].title, "ohne-titel");
        let f = folders(&json!({ "indexes": [{ "path": "C:\\T", "state": "ready", "files": 3, "synced_at": 7 }] }));
        assert_eq!(f, [Folder { path: "C:\\T".into(), state: "ready".into(), files: 3, synced_ms: 7 }]);
        assert!(folders(&json!({})).is_empty());
        let photos_only = json!({ "indexes": [{ "path": "C:\\B", "content": ["photos"] }] });
        assert!(folders(&photos_only).is_empty(), "photo folders are not notes folders");
    }

    #[test]
    fn a_folder_is_inside_holds_or_misses_the_approved_ones() {
        let approved = |paths: &[&str]| -> Vec<Folder> {
            paths
                .iter()
                .map(|p| Folder { path: p.into(), state: "ready".into(), files: 1, synced_ms: 1 })
                .collect()
        };
        let a = approved(&[r"C:\Users\Jörg\Tresor", r"D:\"]);
        let at = |p: &str| coverage(Path::new(p), &a);
        assert_eq!(at(r"C:\Users\Jörg\Tresor"), Coverage::Inside);
        assert_eq!(at(r"c:\users\jörg\tresor\"), Coverage::Inside);
        assert_eq!(at(r"C:\Users\Jörg\Tresor\Reisen\Norwegen"), Coverage::Inside);
        assert_eq!(at(r"\\?\C:\Users\Jörg\Tresor\Reisen"), Coverage::Inside);
        assert_eq!(at(r"D:\Fotos"), Coverage::Inside);
        assert_eq!(at(r"C:\Users\Jörg"), Coverage::Contains);
        assert_eq!(at(r"C:\"), Coverage::Contains);
        assert_eq!(at(r"C:\Users\Jörg\Tresor alt"), Coverage::Outside);
        assert_eq!(at(r"E:\Tresor"), Coverage::Outside);
        assert_eq!(coverage(Path::new(r"C:\x"), &[]), Coverage::Outside);
        assert!(searchable(None, &a) && !searchable(None, &[]));
        assert!(searchable(Some(Path::new(r"C:\Users")), &a));
        assert!(!searchable(Some(Path::new(r"E:\")), &a));
    }

    #[test]
    fn adding_a_folder_explains_the_outcome() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let rpc = |c: i64| Error::Rpc { code: c, message: "kaputt".into(), data: None };
        assert!(added(Ok(json!({ "index": "1", "approved": "consent" }))).unwrap().starts_with("Ordner hinzugefügt,"));
        assert_eq!(added(Ok(json!({ "approved": "before" }))).unwrap(), "Dieser Ordner war schon freigegeben.");
        assert!(added(Err(rpc(code::CONSENT_DENIED))).unwrap_err().contains("abgelehnt"));
        assert!(added(Err(rpc(code::CONSENT_TIMEOUT))).unwrap_err().contains("keine Antwort"));
        assert!(added(Err(rpc(code::CONSENT_UNAVAILABLE))).unwrap_err().contains(app::RUNTIME_DISPLAY_NAME));
        assert!(added(Err(rpc(code::INVALID_PARAMS))).unwrap_err().ends_with("kaputt"));
        assert!(added(Err(rpc(-1))).unwrap_err().ends_with("kaputt"));
        assert!(added(Err(Error::NotInstalled)).unwrap_err().starts_with("Die lokale KI-Laufzeit"));
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        assert!(added(Err(rpc(code::CONSENT_DENIED))).unwrap_err().starts_with("Sharing was declined"));
    }

    #[test]
    fn obsidian_links_carry_the_whole_path() {
        assert_eq!(
            obsidian_uri(Path::new(r"C:\Tresor\Größe & Preis.md")),
            "obsidian://open?path=C%3A%5CTresor%5CGr%C3%B6%C3%9Fe%20%26%20Preis.md"
        );
    }
}
