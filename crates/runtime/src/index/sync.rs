//! Bringing an index up to date with its folder.
//!
//! A sync reads only the directory entries (time and size) to find what changed.
//! Deleted and renamed files leave the index at once, also on battery: they cost
//! nothing, and a search must not offer a note that is gone. New and changed
//! notes are read, cut into chunks and embedded only on mains power; everything
//! is committed as it goes, so a sync that stops (battery, exit, removal) resumes
//! where it was.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use sha2::{Digest, Sha256};

use emberwick_core::files::{self, Kind};

use super::chunk::{Chunk, NoteMeta};
use super::db::{self, Db};
use crate::power::Power;
use crate::vector;

/// File types read as notes; `.txt` without Markdown.
pub const EXTENSIONS: &[&str] = &["md", "markdown", "txt"];
/// Larger files are recorded but not read (logs, exports, pasted data).
pub const MAX_NOTE_BYTES: u64 = 2 * 1024 * 1024;
/// More files than this in one folder: not a notes folder; the sync refuses it.
pub const MAX_FILES: usize = 200_000;
/// Deeper than this, folders are not entered (and loops are impossible anyway,
/// since links are never followed).
const MAX_DEPTH: usize = 64;
/// Vectors committed together when the model embeds one at a time; a stop loses at most
/// this many.
const EMBED_BATCH: usize = 16;

/// What the sync needs from the embedding model.
pub trait Model {
    /// Model and revision; vectors of another id are made again.
    fn id(&self) -> String;
    fn chunk(&mut self, file_title: &str, text: &str, markdown: bool) -> Result<(NoteMeta, Vec<Chunk>), String>;
    /// The text the model embeds for a chunk (title and prefixes included).
    fn doc_text(&self, title: &str, text: &str) -> String;
    /// A unit vector.
    fn embed(&mut self, doc_text: &str) -> Result<Vec<f32>, String>;
    /// Called once before `pending` chunks are embedded: how many texts each
    /// [`Model::embed_many`] call should get, `None` for one at a time.
    fn plan(&mut self, _pending: usize) -> Option<usize> {
        None
    }
    /// Unit vectors for `texts`, in their order; a model that runs several at once
    /// overrides it. May end early, but only after an error.
    fn embed_many(&mut self, texts: &[String]) -> Vec<Result<Vec<f32>, String>> {
        embed_each(self, texts)
    }
}

/// [`Model::embed_many`] one text after another, stopping at the first error.
pub fn embed_each<M: Model + ?Sized>(m: &mut M, texts: &[String]) -> Vec<Result<Vec<f32>, String>> {
    let mut out = Vec::with_capacity(texts.len());
    for text in texts {
        let v = m.embed(text);
        let failed = v.is_err();
        out.push(v);
        if failed {
            break;
        }
    }
    out
}

/// A note file as the directory lists it.
#[derive(Clone, Debug)]
pub struct Entry {
    /// Relative to the folder, `/`-separated, as stored in the index.
    pub rel: String,
    pub path: PathBuf,
    pub mtime: i64,
    pub size: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Scan,
    /// Reading and chunking new and changed notes.
    Read,
    Embed,
    /// Decoding and embedding new and changed photos.
    Photos,
    /// Computing the tag vectors (once per model) and tagging the photos.
    Tags,
}

impl Phase {
    pub fn as_str(self) -> &'static str {
        match self {
            Phase::Scan => "scan",
            Phase::Read => "read",
            Phase::Embed => "embed",
            Phase::Photos => "photos",
            Phase::Tags => "tags",
        }
    }
}

/// Why a sync left work for later.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stop {
    /// Running on battery: deletes and renames were applied, nothing embedded.
    Battery,
    /// The embedding model is missing or switched off.
    NoModel,
    /// The index was removed or the runtime is exiting.
    Cancelled,
}

impl Stop {
    pub fn as_str(self) -> &'static str {
        match self {
            Stop::Battery => "battery",
            Stop::NoModel => "no_model",
            Stop::Cancelled => "cancelled",
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub files: usize,
    pub unchanged: usize,
    pub added: usize,
    pub changed: usize,
    /// Saved again without a change in content.
    pub touched: usize,
    pub renamed: usize,
    pub removed: usize,
    /// Unreadable or too large.
    pub skipped: usize,
    pub chunks_new: usize,
    pub chunks_reused: usize,
    pub chunks_embedded: usize,
    pub pending_files: usize,
    pub pending_chunks: u64,
    pub stopped: Option<Stop>,
    pub complete: bool,
    pub ms: u64,
}

impl Report {
    pub fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "files": self.files,
            "unchanged": self.unchanged,
            "added": self.added,
            "changed": self.changed,
            "touched": self.touched,
            "renamed": self.renamed,
            "removed": self.removed,
            "skipped": self.skipped,
            "chunks_new": self.chunks_new,
            "chunks_reused": self.chunks_reused,
            "chunks_embedded": self.chunks_embedded,
            "pending_files": self.pending_files,
            "pending_chunks": self.pending_chunks,
            "stopped": self.stopped.map(Stop::as_str),
            "complete": self.complete,
            "ms": self.ms,
        })
    }
}

/// Callbacks of a running sync.
pub struct Hooks<'a> {
    pub power: &'a dyn Power,
    pub cancel: &'a dyn Fn() -> bool,
    /// Phase, done, total.
    pub progress: &'a mut dyn FnMut(Phase, usize, usize),
    /// The database changed (searches must reload their vectors).
    pub changed: &'a mut dyn FnMut(),
}

pub fn now_ms() -> i64 {
    emberwick_core::time::now_ms()
}

/// Content hash of a file: the first 16 bytes of its SHA-256.
fn file_hash(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes)[..16].to_vec()
}

/// Identifies a vector: model and the exact text it embedded.
pub fn chunk_hash(model: &str, doc_text: &str) -> Vec<u8> {
    let mut h = Sha256::new();
    h.update(model.as_bytes());
    h.update([0]);
    h.update(doc_text.as_bytes());
    h.finalize()[..16].to_vec()
}

fn extension(name: &str) -> Option<String> {
    let (stem, ext) = name.rsplit_once('.')?;
    (!stem.is_empty()).then(|| ext.to_ascii_lowercase())
}

/// The note's file name without its extension: the title unless the front matter has one.
pub fn file_title(rel: &str) -> String {
    let name = rel.rsplit('/').next().unwrap_or(rel);
    name.rsplit_once('.').map_or(name, |(s, _)| s).to_string()
}

/// Lists the notes below `root`. Hidden entries (`.obsidian`, `.trash`, `.git`, any
/// name starting with a dot) are skipped, links and junctions never followed, and
/// names the file guard denies (keys, `.env`) never even listed.
pub fn scan(root: &Path) -> Result<Vec<Entry>, String> {
    scan_matching(root, is_note, MAX_FILES, "Notizen")
}

fn is_note(name: &str) -> bool {
    extension(name).is_some_and(|x| EXTENSIONS.contains(&x.as_str()))
}

/// Like [`scan`] for the files `accept` takes by name; more than `max` of them is an error
/// (`what` names them in it, German like every log).
pub fn scan_matching(root: &Path, accept: fn(&str) -> bool, max: usize, what: &str) -> Result<Vec<Entry>, String> {
    let mut out = Vec::new();
    let mut stack: Vec<(PathBuf, String, usize)> = vec![(root.to_path_buf(), String::new(), 0)];
    while let Some((dir, rel, depth)) = stack.pop() {
        let entries = match files::list_dir(&dir) {
            Ok(e) => e,
            // The folder itself must be readable; a subfolder that is not is skipped.
            Err(e) if depth == 0 => return Err(e.to_string()),
            Err(_) => continue,
        };
        for e in entries {
            let name = e.name.to_string_lossy().into_owned();
            if name.starts_with('.') {
                continue;
            }
            let child_rel = if rel.is_empty() {
                name.clone()
            } else {
                format!("{rel}/{name}")
            };
            match e.kind {
                Kind::Dir if depth < MAX_DEPTH => stack.push((e.path, child_rel, depth + 1)),
                Kind::File if accept(&name) => {
                    let Ok(m) = files::metadata(&e.path) else {
                        continue;
                    };
                    let mtime = m
                        .modified
                        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                        .map_or(0, |d| d.as_millis() as i64);
                    out.push(Entry {
                        rel: child_rel,
                        path: e.path,
                        mtime,
                        size: m.size as i64,
                    });
                    if out.len() > max {
                        return Err(format!("Mehr als {max} {what} in {}: zu viele für einen Index", root.display()));
                    }
                }
                _ => {}
            }
        }
    }
    out.sort_by(|a, b| a.rel.cmp(&b.rel));
    Ok(out)
}

/// One sync of `root` into `db`. `model` is `None` when no embedding model can run.
pub fn run(
    db: &mut Db,
    root: &Path,
    model: Option<&mut dyn Model>,
    mut hooks: Hooks<'_>,
) -> Result<Report, String> {
    let started = Instant::now();
    let mut r = Report::default();
    (hooks.progress)(Phase::Scan, 0, 0);
    let entries = scan(root)?;
    r.files = entries.len();
    (hooks.progress)(Phase::Scan, entries.len(), entries.len());

    let mut known = db.files()?;
    let mut fresh: Vec<&Entry> = Vec::new();
    let mut changed: Vec<(&Entry, db::FileRow)> = Vec::new();
    for e in &entries {
        match known.remove(&e.rel) {
            Some(row) if row.mtime == e.mtime && row.size == e.size => r.unchanged += 1,
            Some(row) => changed.push((e, row)),
            None => fresh.push(e),
        }
    }

    // What is left in `known` vanished. A new file with the content of a vanished
    // one is the same note under another name: only its path changes.
    let mut vanished_by_size: HashMap<i64, Vec<(String, db::FileRow)>> = HashMap::new();
    for (rel, row) in known {
        vanished_by_size.entry(row.size).or_default().push((rel, row));
    }
    let mut renamed: HashSet<i64> = HashSet::new();
    let mut still_new = Vec::new();
    for e in fresh {
        let hit = vanished_by_size.get_mut(&e.size).and_then(|cands| {
            let bytes = files::read(&e.path).ok()?;
            let h = file_hash(&bytes);
            let pos = cands.iter().position(|(_, row)| row.hash == h)?;
            Some(cands.swap_remove(pos))
        });
        match hit {
            Some((old_rel, row)) => {
                // A title taken from the old file name follows the new one.
                let title = if row.title == file_title(&old_rel) {
                    file_title(&e.rel)
                } else {
                    row.title.clone()
                };
                db.rename_file(row.id, &e.rel, e.mtime, &title)?;
                renamed.insert(row.id);
                r.renamed += 1;
            }
            None => still_new.push(e),
        }
    }
    let removed: Vec<i64> = vanished_by_size
        .into_values()
        .flatten()
        .map(|(_, row)| row.id)
        .filter(|id| !renamed.contains(id))
        .collect();
    r.removed = removed.len();
    db.delete_files(&removed)?;
    if r.removed + r.renamed > 0 {
        (hooks.changed)();
    }

    let mut todo: Vec<(&Entry, Option<db::FileRow>)> = still_new.into_iter().map(|e| (e, None)).collect();
    todo.extend(changed.into_iter().map(|(e, row)| (e, Some(row))));
    let stop = if (hooks.cancel)() {
        Some(Stop::Cancelled)
    } else if model.is_none() {
        Some(Stop::NoModel)
    } else if !hooks.power.on_ac() {
        Some(Stop::Battery)
    } else {
        None
    };
    r.stopped = stop;
    if let (None, Some(m)) = (stop, model) {
        let id = m.id();
        if db.meta(db::key::MODEL)?.as_deref() != Some(id.as_str()) {
            db.reset_vectors(&id)?;
            (hooks.changed)();
        }
        let total = todo.len();
        let mut done = 0;
        for (e, row) in &todo {
            if let Some(s) = stopped(&hooks) {
                r.stopped = Some(s);
                break;
            }
            read_one(db, m, &id, e, row.as_ref(), &mut r)?;
            done += 1;
            (hooks.changed)();
            (hooks.progress)(Phase::Read, done, total);
        }
        r.pending_files = total - done;
        if r.stopped.is_none() {
            embed_pending(db, m, &id, &mut hooks, &mut r)?;
        }
    } else {
        r.pending_files = todo.len();
    }

    let counts = db.counts()?;
    r.pending_chunks = counts.chunks - counts.embedded;
    r.complete = r.stopped.is_none() && r.pending_files == 0 && r.pending_chunks == 0;
    let now = now_ms().to_string();
    db.set_meta(db::key::SCANNED_AT, &now)?;
    db.set_meta(db::key::PENDING_FILES, &r.pending_files.to_string())?;
    if r.complete {
        db.set_meta(db::key::SYNCED_AT, &now)?;
    }
    r.ms = started.elapsed().as_millis() as u64;
    Ok(r)
}

fn stopped(hooks: &Hooks<'_>) -> Option<Stop> {
    if (hooks.cancel)() {
        Some(Stop::Cancelled)
    } else if !hooks.power.on_ac() {
        Some(Stop::Battery)
    } else {
        None
    }
}

/// Reads one new or changed note and stores its chunks.
fn read_one(
    db: &mut Db,
    m: &mut dyn Model,
    model_id: &str,
    e: &Entry,
    row: Option<&db::FileRow>,
    r: &mut Report,
) -> Result<(), String> {
    let title = file_title(&e.rel);
    if e.size as u64 > MAX_NOTE_BYTES {
        // Recorded without chunks, so it is not read again until it changes.
        db.put_file(row.map(|r| r.id), &e.rel, e.mtime, e.size, &[], &title, "", &[])?;
        r.skipped += 1;
        return Ok(());
    }
    let bytes = match files::read(&e.path) {
        Ok(b) => b,
        // Gone or locked since the scan: the next sync sees it again.
        Err(_) => {
            r.skipped += 1;
            return Ok(());
        }
    };
    let hash = file_hash(&bytes);
    if let Some(row) = row
        && row.hash == hash
    {
        db.touch_file(row.id, e.mtime)?;
        r.touched += 1;
        return Ok(());
    }
    let text = String::from_utf8_lossy(&bytes);
    let text = text.trim_start_matches('\u{feff}');
    let markdown = extension(&e.rel).is_some_and(|x| x != "txt");
    let (meta, chunks) = m.chunk(&title, text, markdown)?;
    let chunks: Vec<(Chunk, Vec<u8>)> = chunks
        .into_iter()
        .map(|c| {
            let h = chunk_hash(model_id, &m.doc_text(&meta.title, &c.text));
            (c, h)
        })
        .collect();
    let reused = db.put_file(
        row.map(|r| r.id),
        &e.rel,
        e.mtime,
        e.size,
        &hash,
        &meta.title,
        &meta.tags.join(","),
        &chunks,
    )?;
    r.chunks_new += chunks.len() - reused;
    r.chunks_reused += reused;
    if row.is_some() {
        r.changed += 1;
    } else {
        r.added += 1;
    }
    Ok(())
}

/// Embeds the chunks still without a vector, a few at a time (as many as the model
/// runs at once, if it runs several).
fn embed_pending(
    db: &mut Db,
    m: &mut dyn Model,
    model_id: &str,
    hooks: &mut Hooks<'_>,
    r: &mut Report,
) -> Result<(), String> {
    let counts = db.counts()?;
    let total = (counts.chunks - counts.embedded) as usize;
    let per_batch = m.plan(total).unwrap_or(EMBED_BATCH).max(1);
    let mut done = 0;
    loop {
        if let Some(s) = stopped(hooks) {
            r.stopped = Some(s);
            return Ok(());
        }
        let batch = db.pending(per_batch)?;
        if batch.is_empty() {
            return Ok(());
        }
        let texts: Vec<String> = batch.iter().map(|p| m.doc_text(&p.title, &p.text)).collect();
        let mut rows = Vec::with_capacity(batch.len());
        let mut failed = None;
        for ((p, text), v) in batch.iter().zip(&texts).zip(m.embed_many(&texts)) {
            match v {
                Ok(v) => rows.push((p.id, chunk_hash(model_id, text), vector::to_blob(&v))),
                Err(e) => {
                    failed.get_or_insert(e);
                }
            }
        }
        // What was embedded is kept even if another one failed.
        db.set_vectors(&rows)?;
        r.chunks_embedded += rows.len();
        done += rows.len();
        (hooks.changed)();
        if let Some(e) = failed {
            return Err(e);
        }
        (hooks.progress)(Phase::Embed, done, total);
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::index::chunk::{self, tests::Words};
    use crate::power::tests::FakePower;
    use emberwick_core::files::TestDir;

    /// Words hashed into a small vector: texts that share words point the same way.
    pub fn bag_of_words(text: &str) -> Vec<f32> {
        let mut v = vec![0f32; 64];
        for w in text.split(|c: char| !c.is_alphanumeric()).filter(|w| w.len() > 2) {
            let h = Sha256::digest(w.to_lowercase().as_bytes());
            v[h[0] as usize % 64] += 1.0;
        }
        crate::vector::normalize(&mut v);
        v
    }

    /// The real sync with a stand-in model: word tokens, bag-of-words vectors.
    #[derive(Default)]
    pub struct FakeModel {
        pub embedded: usize,
        pub version: u32,
    }

    impl Model for FakeModel {
        fn id(&self) -> String {
            format!("fake@{}", self.version)
        }
        fn chunk(&mut self, title: &str, text: &str, markdown: bool) -> Result<(NoteMeta, Vec<Chunk>), String> {
            Ok(chunk::chunk_note(title, text, markdown, &chunk::PARAMS, &Words))
        }
        fn doc_text(&self, title: &str, text: &str) -> String {
            format!("{title}\n{text}")
        }
        fn embed(&mut self, doc_text: &str) -> Result<Vec<f32>, String> {
            self.embedded += 1;
            Ok(bag_of_words(doc_text))
        }
    }

    pub fn write(dir: &TestDir, rel: &str, text: &str) {
        let path = dir.join(rel);
        if let Some(parent) = path.parent() {
            files::create_dirs(parent).unwrap();
        }
        files::write(&path, text).unwrap();
    }

    pub fn sync(db: &mut Db, root: &Path, model: Option<&mut dyn Model>, power: &dyn Power) -> Report {
        let cancel = || false;
        let mut progress = |_: Phase, _: usize, _: usize| {};
        let mut changed = || {};
        run(
            db,
            root,
            model,
            Hooks {
                power,
                cancel: &cancel,
                progress: &mut progress,
                changed: &mut changed,
            },
        )
        .unwrap()
    }

    fn paths(db: &Db) -> Vec<String> {
        let mut p: Vec<String> = db.files().unwrap().into_keys().collect();
        p.sort();
        p
    }

    /// A small vault: notes, a text file, things that are no notes, and things
    /// that must never be read.
    pub fn vault(dir: &TestDir) {
        write(dir, "Rezepte/Brot.md", "# Brot\n\nSauerteig über Nacht gehen lassen, dann bei 250 Grad backen.\n");
        write(dir, "Reisen.md", "---\ntitle: Reiseziele\ntags: [urlaub]\n---\n# Reisen\n\n## Norwegen\n\nFjorde, Fähren und Mitternachtssonne im Juni.\n");
        write(dir, "Einkauf.txt", "Milch, Eier, Mehl und Hefe für das Brot.");
        write(dir, ".obsidian/workspace.md", "geheimer Arbeitsbereich");
        write(dir, ".trash/alt.md", "gelöschte Notiz");
        write(dir, "Bild.png", "kein Text");
        write(dir, "Zugang.env.md", "harmlos, nur der Name erinnert an .env");
    }

    #[test]
    fn sync_follows_adds_changes_deletes_and_renames() {
        let dir = TestDir::new("sync-vault");
        let data = TestDir::new("sync-db");
        vault(&dir);
        let mut db = Db::open(&db::db_path(data.path(), "test")).unwrap();
        let ac = FakePower::new(true);
        let mut m = FakeModel::default();

        let r = sync(&mut db, dir.path(), Some(&mut m), &ac);
        assert_eq!((r.files, r.added, r.changed, r.removed), (4, 4, 0, 0));
        assert!(r.complete && r.stopped.is_none());
        assert_eq!(paths(&db), ["Einkauf.txt", "Reisen.md", "Rezepte/Brot.md", "Zugang.env.md"]);
        let counts = db.counts().unwrap();
        assert_eq!(counts.chunks, counts.embedded);
        assert_eq!(m.embedded as u64, counts.chunks);
        let synced = db.meta_i64(db::key::SYNCED_AT).unwrap();
        assert_eq!(db.meta(db::key::MODEL).unwrap().as_deref(), Some("fake@0"));

        // Nothing changed: nothing is read or embedded.
        let r = sync(&mut db, dir.path(), Some(&mut m), &ac);
        assert_eq!((r.unchanged, r.added, r.changed, r.chunks_embedded), (4, 0, 0, 0));
        assert!(db.meta_i64(db::key::SYNCED_AT).unwrap() >= synced);

        // Change one, delete one, rename one, add one.
        write(&dir, "Rezepte/Brot.md", "# Brot\n\nRoggenbrot braucht länger, etwa zwei Tage Sauerteig.\n");
        files::delete_file(dir.join("Einkauf.txt")).unwrap();
        files::rename(dir.join("Reisen.md"), dir.join("Urlaub.md"), false).unwrap();
        write(&dir, "Neu/Idee.md", "# Idee\n\nEine App, die Notizen nach Bedeutung durchsucht.\n");
        let before = m.embedded;
        let r = sync(&mut db, dir.path(), Some(&mut m), &ac);
        assert_eq!((r.added, r.changed, r.removed, r.renamed), (1, 1, 1, 1), "{r:?}");
        assert!(r.complete);
        assert_eq!(paths(&db), ["Neu/Idee.md", "Rezepte/Brot.md", "Urlaub.md", "Zugang.env.md"]);
        // The renamed note kept its vectors; only the new and the changed one were embedded.
        assert_eq!(m.embedded - before, r.chunks_embedded);
        assert!(r.chunks_embedded <= 2, "{r:?}");
        let urlaub = &db.files().unwrap()["Urlaub.md"];
        assert_eq!(urlaub.title, "Reiseziele", "a title from the front matter stays");

        // Another model: every vector is made again, nothing is read again.
        m.version = 1;
        let r = sync(&mut db, dir.path(), Some(&mut m), &ac);
        assert_eq!((r.added, r.changed), (0, 0));
        assert_eq!(r.chunks_embedded as u64, db.counts().unwrap().chunks);
    }

    #[test]
    fn on_battery_deletes_apply_and_embedding_waits() {
        let dir = TestDir::new("sync-battery");
        let data = TestDir::new("sync-battery-db");
        vault(&dir);
        let mut db = Db::open(&db::db_path(data.path(), "test")).unwrap();
        let power = FakePower::new(true);
        let mut m = FakeModel::default();
        sync(&mut db, dir.path(), Some(&mut m), &power);
        let synced = db.meta_i64(db::key::SYNCED_AT).unwrap();

        power.set(false);
        files::delete_file(dir.join("Reisen.md")).unwrap();
        write(&dir, "Neu.md", "# Neu\n\nGeschrieben unterwegs im Zug.\n");
        let embedded = m.embedded;
        let r = sync(&mut db, dir.path(), Some(&mut m), &power);
        assert_eq!(r.removed, 1, "deletes do not wait for power");
        assert_eq!((r.added, r.pending_files), (0, 1));
        assert_eq!(r.stopped, Some(Stop::Battery));
        assert!(!r.complete);
        assert_eq!(m.embedded, embedded, "no model work on battery");
        assert!(!paths(&db).contains(&"Reisen.md".to_string()));
        assert_eq!(db.meta_i64(db::key::SYNCED_AT), Some(synced), "not a complete sync");
        assert_eq!(db.meta_i64(db::key::PENDING_FILES), Some(1));

        // Without a model it is the same, and the reason says so.
        let r = sync(&mut db, dir.path(), None, &FakePower::new(true));
        assert_eq!((r.stopped, r.pending_files), (Some(Stop::NoModel), 1));

        power.set(true);
        let r = sync(&mut db, dir.path(), Some(&mut m), &power);
        assert_eq!((r.added, r.pending_files), (1, 0));
        assert!(r.complete);
        assert!(db.meta_i64(db::key::SYNCED_AT).unwrap() >= synced);
    }

    #[test]
    fn unplugging_stops_a_sync_that_resumes_later() {
        let dir = TestDir::new("sync-resume");
        let data = TestDir::new("sync-resume-db");
        for i in 0..40 {
            write(&dir, &format!("n{i:02}.md"), &format!("# Notiz {i}\n\nInhalt Nummer {i} mit Wörtern.\n"));
        }
        let mut db = Db::open(&db::db_path(data.path(), "test")).unwrap();
        let power = FakePower::new(true);
        let mut m = FakeModel::default();
        let cancel = || false;
        let mut n = 0;
        let mut progress = |phase: Phase, _: usize, _: usize| {
            if phase == Phase::Read {
                n += 1;
                if n == 10 {
                    power.set(false);
                }
            }
        };
        let mut changed = || {};
        let r = run(&mut db, dir.path(), Some(&mut m), Hooks {
            power: &power,
            cancel: &cancel,
            progress: &mut progress,
            changed: &mut changed,
        })
        .unwrap();
        assert_eq!(r.stopped, Some(Stop::Battery));
        assert_eq!((r.added, r.pending_files), (10, 30));
        power.set(true);
        let r = sync(&mut db, dir.path(), Some(&mut m), &power);
        assert_eq!((r.added, r.unchanged), (30, 10));
        assert!(r.complete);
        assert_eq!(db.counts().unwrap().files, 40);
    }

    #[test]
    fn a_failed_section_keeps_the_rest_of_its_batch() {
        /// Embeds several at once and fails on one text while `fail` is set.
        struct Batches {
            inner: FakeModel,
            fail: bool,
            planned: Vec<usize>,
            calls: Vec<usize>,
        }
        impl Model for Batches {
            fn id(&self) -> String {
                self.inner.id()
            }
            fn chunk(&mut self, title: &str, text: &str, markdown: bool) -> Result<(NoteMeta, Vec<Chunk>), String> {
                self.inner.chunk(title, text, markdown)
            }
            fn doc_text(&self, title: &str, text: &str) -> String {
                self.inner.doc_text(title, text)
            }
            fn embed(&mut self, _: &str) -> Result<Vec<f32>, String> {
                unreachable!("embed_many is overridden")
            }
            fn plan(&mut self, pending: usize) -> Option<usize> {
                self.planned.push(pending);
                Some(5)
            }
            fn embed_many(&mut self, texts: &[String]) -> Vec<Result<Vec<f32>, String>> {
                self.calls.push(texts.len());
                texts
                    .iter()
                    .map(|t| match self.fail && t.contains("Nummer 7 ") {
                        true => Err("kaputt".to_string()),
                        false => self.inner.embed(t),
                    })
                    .collect()
            }
        }
        let dir = TestDir::new("sync-batches");
        let data = TestDir::new("sync-batches-db");
        for i in 0..12 {
            write(&dir, &format!("n{i:02}.md"), &format!("# Notiz {i}\n\nInhalt Nummer {i} mit Wörtern.\n"));
        }
        let mut db = Db::open(&db::db_path(data.path(), "test")).unwrap();
        let power = FakePower::new(true);
        let mut m = Batches { inner: FakeModel::default(), fail: true, planned: Vec::new(), calls: Vec::new() };
        let cancel = || false;
        let mut progress = |_: Phase, _: usize, _: usize| {};
        let mut changed = || {};
        let hooks = Hooks { power: &power, cancel: &cancel, progress: &mut progress, changed: &mut changed };
        let err = run(&mut db, dir.path(), Some(&mut m), hooks).unwrap_err();
        assert_eq!(err, "kaputt");
        assert_eq!((m.planned.as_slice(), m.calls.as_slice()), (&[12][..], &[5, 5][..]), "stops after the failed batch");
        assert_eq!(db.counts().unwrap().embedded, 9, "the batch's other four are kept");

        m.fail = false;
        m.calls.clear();
        let r = sync(&mut db, dir.path(), Some(&mut m), &power);
        assert!(r.complete, "{r:?}");
        assert_eq!((r.chunks_embedded, m.planned.as_slice(), m.calls.as_slice()), (3, &[12, 3][..], &[3][..]));
        let counts = db.counts().unwrap();
        assert_eq!(counts.embedded, counts.chunks);
    }

    /// Removes what the guard may not touch (denied names, the junction) before
    /// the test folder goes, also when the test fails.
    struct Unguarded(PathBuf);

    impl Drop for Unguarded {
        fn drop(&mut self) {
            // Test cleanup: files the guard refuses to delete.
            #[allow(clippy::disallowed_methods)]
            {
                let _ = std::fs::remove_dir(self.0.join("Verknüpfung")); // fsguard: allow(test cleanup)
                for rel in [".env", "zugang.key", "server.pem", "notiz.md.pfx", ".git/notes.md"] {
                    let _ = std::fs::remove_file(self.0.join(rel)); // fsguard: allow(test cleanup)
                }
                let _ = std::fs::remove_dir(self.0.join(".git")); // fsguard: allow(test cleanup)
            }
        }
    }

    #[test]
    fn secrets_hidden_folders_and_links_are_never_read() {
        let dir = TestDir::new("sync-secrets");
        let outside = TestDir::new("sync-outside");
        let data = TestDir::new("sync-secrets-db");
        write(&dir, "Notiz.md", "# Notiz\n\nGanz normal.\n");
        // Names the file guard denies, also when they look like notes. The guard
        // refuses to write them too, so the fixture goes around it.
        for (rel, text) in [
            (".env", "TOKEN=streng-geheim"),
            ("zugang.key", "streng-geheim"),
            ("server.pem", "streng-geheim"),
            ("notiz.md.pfx", "streng-geheim"),
            (".git/notes.md", "streng-geheim"),
        ] {
            let path = dir.join(rel);
            // Test fixture: files the guard must refuse to read.
            #[allow(clippy::disallowed_methods)]
            {
                std::fs::create_dir_all(path.parent().unwrap()).unwrap(); // fsguard: allow(test fixture)
                std::fs::write(&path, text).unwrap(); // fsguard: allow(test fixture)
            }
        }
        write(&outside, "Draussen.md", "# Draußen\n\nstreng-geheim außerhalb des Ordners\n");
        files::junction_for_tests(outside.path(), &dir.join("Verknüpfung")).unwrap();
        let _cleanup = Unguarded(dir.path().to_path_buf());
        let mut db = Db::open(&db::db_path(data.path(), "test")).unwrap();
        let mut m = FakeModel::default();
        let r = sync(&mut db, dir.path(), Some(&mut m), &FakePower::new(true));
        assert_eq!(r.files, 1, "{r:?}");
        assert_eq!(paths(&db), ["Notiz.md"]);
        let leaked: i64 = db
            .conn
            .query_row("SELECT count(*) FROM chunks WHERE text LIKE '%geheim%'", [], |r| r.get(0))
            .unwrap();
        assert_eq!(leaked, 0);
        // The guard refuses them even when asked directly.
        assert!(files::read(dir.join(".env")).is_err());
        assert!(files::read(dir.join("zugang.key")).is_err());
    }
}
