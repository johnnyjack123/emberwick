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
use emberwick_core::{app, info, warn};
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
    let none = found.as_ref().map_or(true, Vec::is_empty);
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
        Ok(f) if !f.is_empty() => {}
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
    fn obsidian_links_carry_the_whole_path() {
        assert_eq!(
            obsidian_uri(Path::new(r"C:\Tresor\Größe & Preis.md")),
            "obsidian://open?path=C%3A%5CTresor%5CGr%C3%B6%C3%9Fe%20%26%20Preis.md"
        );
    }
}
