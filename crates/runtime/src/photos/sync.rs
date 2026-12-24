//! Bringing the photos of a folder's index up to date, like the notes' sync:
//! directory entries (time and size) say what changed; deleted and moved photos
//! leave the index at once, also on battery; new and changed photos are decoded and
//! embedded only on mains power, newest first, committed in small batches, so a
//! stopped sync resumes where it was. Photos are opened for reading only.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use serde_json::{Value, json};

use emberwick_core::warn;

use super::decode::{self, Failure, Wic};
use super::store::{self, Changes, Counts, Info, Outcome};
use super::tags::{self, Table};
use crate::index::db::{self, Db};
use crate::index::sync::{Hooks, Phase, Stop, now_ms, scan_matching};
use crate::vector;

/// More photos than this in one folder are refused (the notes allow 200,000 files).
pub const MAX_PHOTOS: usize = 500_000;
/// Photos committed together: a stop loses at most this many (~2 s of work).
const BATCH: usize = 8;

/// What the sync needs from the vision tower.
pub trait Model {
    /// Model and revision; vectors of another id are made again.
    fn id(&self) -> String;
    /// A unit vector for a decoded photo (`decode::to_chw`).
    fn embed(&mut self, chw: Vec<f32>) -> Result<Vec<f32>, String>;
    /// Photos of a batch decoded at once before the model sees them. With fast indexing
    /// the model is quick enough (~60 ms a photo) that decoding one after another took
    /// almost half the time.
    fn decoders(&self) -> usize {
        1
    }
}

#[derive(Clone, Debug, Default)]
pub struct Report {
    pub photos: usize,
    pub unchanged: usize,
    pub added: usize,
    pub changed: usize,
    pub renamed: usize,
    pub removed: usize,
    pub embedded: usize,
    /// Tagged again from their stored vectors (new vocabulary or thresholds).
    pub retagged: usize,
    /// Locked or gone while reading: tried again next time.
    pub retry: usize,
    /// In the index afterwards.
    pub counts: Counts,
    pub stopped: Option<Stop>,
    pub complete: bool,
    pub ms: u64,
}

impl Report {
    pub fn to_json(&self) -> Value {
        json!({
            "photos": self.photos,
            "unchanged": self.unchanged,
            "added": self.added,
            "changed": self.changed,
            "renamed": self.renamed,
            "removed": self.removed,
            "embedded": self.embedded,
            "retagged": self.retagged,
            "retry": self.retry,
            "pending": self.counts.pending,
            "skipped": self.counts.skipped_json(),
            "stopped": self.stopped.map(Stop::as_str),
            "complete": self.complete,
            "ms": self.ms,
        })
    }
}

fn is_photo(name: &str) -> bool {
    decode::is_photo(name)
}

/// One sync of the photos below `root` into `db`. `model` is `None` when the vision
/// tower cannot run; `table` is `None` while the tag vectors are not there (the
/// photos are tagged from their vectors later).
pub fn run(
    db: &mut Db,
    root: &Path,
    model: Option<&mut dyn Model>,
    table: Option<&Table>,
    mut hooks: Hooks<'_>,
) -> Result<Report, String> {
    let started = Instant::now();
    let mut r = Report::default();
    (hooks.progress)(Phase::Scan, 0, 0);
    let entries = scan_matching(root, is_photo, MAX_PHOTOS, "Fotos")?;
    r.photos = entries.len();
    (hooks.progress)(Phase::Scan, entries.len(), entries.len());

    let mut known = store::rows(db)?;
    let mut changes = Changes::default();
    let mut fresh = Vec::new();
    for e in &entries {
        match known.remove(&e.rel) {
            Some(row) if row.mtime == e.mtime && row.size == e.size => r.unchanged += 1,
            Some(row) => changes.changed.push((row.id, e.mtime, e.size)),
            None => fresh.push(e),
        }
    }
    // What is left vanished. A new photo with the time and size of a vanished one
    // is the same photo, moved: only its path changes.
    let mut vanished: HashMap<(i64, i64), Vec<i64>> = HashMap::new();
    for row in known.into_values() {
        vanished.entry((row.size, row.mtime)).or_default().push(row.id);
    }
    for e in fresh {
        match vanished.get_mut(&(e.size, e.mtime)).and_then(Vec::pop) {
            Some(id) => changes.renamed.push((id, e.rel.as_str(), e.mtime)),
            None => changes.added.push((e.rel.as_str(), e.mtime, e.size)),
        }
    }
    changes.removed = vanished.into_values().flatten().collect();
    (r.added, r.changed, r.renamed, r.removed) =
        (changes.added.len(), changes.changed.len(), changes.renamed.len(), changes.removed.len());
    if r.added + r.changed + r.renamed + r.removed > 0 {
        store::apply(db, &changes)?;
        (hooks.changed)();
    }

    if let Some(id) = model.as_ref().map(|m| m.id())
        && db.meta(db::key::PHOTO_MODEL)?.as_deref() != Some(id.as_str())
    {
        store::reset_vectors(db, &id)?;
        (hooks.changed)();
    }
    if let Some(t) = table {
        r.retagged = retag(db, t)?;
        if r.retagged > 0 {
            (hooks.changed)();
        }
    }

    let total = store::counts(db)?.pending as usize;
    if total > 0 {
        r.stopped = embed(db, root, model, table, total, &mut r, &mut hooks)?;
    }
    r.counts = store::counts(db)?;
    let now = now_ms().to_string();
    db.set_meta(db::key::PHOTOS_SCANNED_AT, &now)?;
    r.complete = r.counts.pending == 0 && r.retry == 0;
    if r.complete {
        db.set_meta(db::key::PHOTOS_SYNCED_AT, &now)?;
    }
    r.ms = started.elapsed().as_millis() as u64;
    Ok(r)
}

fn embed(
    db: &mut Db,
    root: &Path,
    model: Option<&mut dyn Model>,
    table: Option<&Table>,
    total: usize,
    r: &mut Report,
    hooks: &mut Hooks<'_>,
) -> Result<Option<Stop>, String> {
    let Some(model) = model else {
        return Ok(Some(Stop::NoModel));
    };
    if !hooks.power.on_ac() {
        return Ok(Some(Stop::Battery));
    }
    let wic = Wic::new()?;
    if table.is_none() {
        // Photos embedded now get their tags once the table is there.
        db.set_meta(db::key::PHOTO_TAGS, "")?;
    }
    let mut later = HashSet::new();
    let mut done = 0;
    (hooks.progress)(Phase::Photos, 0, total);
    loop {
        let batch = store::pending(db, BATCH, &later)?;
        if batch.is_empty() {
            return Ok(None);
        }
        let path = |rel: &str| root.join(rel.replace('/', "\\"));
        // One decoder decodes each photo just before the model needs it, as before.
        let mut decoded = (model.decoders() > 1).then(|| {
            let paths: Vec<PathBuf> = batch.iter().map(|(_, rel)| path(rel)).collect();
            decode_all(&paths, model.decoders()).into_iter()
        });
        let mut results = Vec::with_capacity(batch.len());
        let mut stop = None;
        let mut failed = None;
        for (id, rel) in batch {
            if (hooks.cancel)() {
                stop = Some(Stop::Cancelled);
                break;
            }
            if !hooks.power.on_ac() {
                stop = Some(Stop::Battery);
                break;
            }
            let d = match decoded.as_mut() {
                Some(all) => all.next().flatten().unwrap_or_else(|| wic.decode(&path(&rel))),
                None => wic.decode(&path(&rel)),
            };
            match d {
                Ok(d) => match model.embed(decode::to_chw(&d.rgb)) {
                    Ok(v) => {
                        let found = table.map(|t| t.tag(&v)).unwrap_or_default();
                        results.push((
                            id,
                            Outcome::Embedded(Info {
                                width: d.width,
                                height: d.height,
                                taken: d.taken,
                                camera: d.camera,
                                emb: vector::to_blob(&v),
                                tags: table.map(|t| tags::encode(t, &found)).unwrap_or_default(),
                                tag_text: table.map(|t| tags::searchable(t, &found)).unwrap_or_default(),
                            }),
                        ));
                        r.embedded += 1;
                    }
                    Err(e) => {
                        failed = Some(e);
                        break;
                    }
                },
                Err(Failure::Skip(s, why)) => {
                    warn!("Foto übersprungen ({}): {rel}: {why}", s.as_str());
                    results.push((id, Outcome::Skipped(s)));
                }
                Err(Failure::Later(why)) => {
                    warn!("Foto später noch einmal: {rel}: {why}");
                    later.insert(id);
                    r.retry += 1;
                }
            }
            done += 1;
            (hooks.progress)(Phase::Photos, done.min(total), total);
        }
        if !results.is_empty() {
            store::store(db, &results)?;
            (hooks.changed)();
        }
        if let Some(e) = failed {
            return Err(format!("Bildmodell: {e}"));
        }
        if stop.is_some() {
            return Ok(stop);
        }
    }
}

type Decoded = Result<decode::Decoded, Failure>;

/// Decodes `paths` in their order on up to `threads` threads, each with its own WIC
/// factory; `None` for a path no thread got to (no factory, no thread).
fn decode_all(paths: &[PathBuf], threads: usize) -> Vec<Option<Decoded>> {
    let threads = threads.clamp(1, paths.len().max(1));
    let next = AtomicUsize::new(0);
    let done: Vec<Vec<(usize, Decoded)>> = std::thread::scope(|scope| {
        let handles: Vec<_> = (0..threads)
            .map(|_| {
                let next = &next;
                let work = move || {
                    let mut out = Vec::new();
                    let Ok(own) = Wic::new() else {
                        return out;
                    };
                    loop {
                        let i = next.fetch_add(1, Ordering::Relaxed);
                        let Some(path) = paths.get(i) else {
                            return out;
                        };
                        out.push((i, own.decode(path)));
                    }
                };
                std::thread::Builder::new().name("photo-decode".into()).spawn_scoped(scope, work)
            })
            .collect();
        handles
            .into_iter()
            .filter_map(|h| h.ok()?.join().ok())
            .collect()
    });
    let mut out: Vec<Option<Decoded>> = paths.iter().map(|_| None).collect();
    for (i, d) in done.into_iter().flatten() {
        out[i] = Some(d);
    }
    out
}

/// Tags every stored vector again if the table changed; returns how many photos.
pub fn retag(db: &mut Db, table: &Table) -> Result<usize, String> {
    let id = tags::table_id();
    if db.meta(db::key::PHOTO_TAGS)?.as_deref() == Some(id.as_str()) {
        return Ok(0);
    }
    let rows: Vec<(i64, String, String)> = store::vectors(db, super::clip::DIM)?
        .into_iter()
        .map(|(photo, v)| {
            let found = table.tag(&v);
            (photo, tags::encode(table, &found), tags::searchable(table, &found))
        })
        .collect();
    store::set_tags(db, &rows, &id)?;
    Ok(rows.len())
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::photos::clip::DIM;
    use crate::photos::decode::tests::write_quadrants;
    use crate::power::tests::FakePower;
    use emberwick_core::files::{self, TestDir};

    /// A vector from the mean colour of the photo: alike photos come out alike.
    pub struct FakeModel {
        pub calls: usize,
    }

    impl Model for FakeModel {
        fn id(&self) -> String {
            "fake@1".into()
        }

        fn embed(&mut self, chw: Vec<f32>) -> Result<Vec<f32>, String> {
            self.calls += 1;
            let n = chw.len() / 3;
            let mut v = vec![0.01f32; DIM];
            for c in 0..3 {
                v[c] = chw[c * n..(c + 1) * n].iter().sum::<f32>() / n as f32 + 1.0;
            }
            vector::normalize(&mut v);
            Ok(v)
        }
    }

    pub fn sync(db: &mut Db, root: &Path, model: Option<&mut dyn Model>, table: Option<&Table>, power: &FakePower) -> Report {
        let cancel = || false;
        let mut progress = |_: Phase, _: usize, _: usize| {};
        let mut changed = || {};
        let hooks = Hooks {
            power,
            cancel: &cancel,
            progress: &mut progress,
            changed: &mut changed,
        };
        run(db, root, model, table, hooks).unwrap()
    }

    #[test]
    fn photo_folders_follow_adds_changes_moves_and_deletes() {
        let dir = TestDir::new("photo-sync");
        let root = dir.join("Fotos");
        files::create_dirs(root.join("Urlaub")).unwrap();
        write_quadrants(&root.join(r"Urlaub\a.jpg"), 320, 240, Some(6), false);
        write_quadrants(&root.join("b.png"), 300, 300, None, true);
        files::write(root.join("notiz.md"), "# keine Fotos").unwrap();
        files::write(root.join("handy.heic"), b"kein HEIC").unwrap();
        write_quadrants(&root.join("icon.png"), 32, 32, None, true);
        files::create_dirs(root.join(".versteckt")).unwrap();
        write_quadrants(&root.join(r".versteckt\c.jpg"), 300, 300, None, false);
        let mut db = Db::open(&dir.join("i.db")).unwrap();
        let power = FakePower::new(true);
        let mut model = FakeModel { calls: 0 };

        // On battery nothing is decoded.
        power.set(false);
        let r = sync(&mut db, &root, Some(&mut model), None, &power);
        assert_eq!((r.photos, r.added, r.stopped, model.calls), (4, 4, Some(Stop::Battery), 0));
        assert_eq!(r.counts.pending, 4);

        power.set(true);
        let r = sync(&mut db, &root, Some(&mut model), None, &power);
        assert_eq!((r.embedded, model.calls, r.stopped), (2, 2, None));
        assert_eq!(r.counts.skipped_json(), json!({ "heic_codec": 1, "codec": 0, "too_small": 1, "unreadable": 0 }));
        assert!(r.complete);
        assert!(db.meta_i64(db::key::PHOTOS_SYNCED_AT).is_some());
        let a = store::by_path(&db, "Urlaub/a.jpg").unwrap().unwrap();
        assert_eq!((a.width, a.height, a.taken.as_deref()), (240, 320, Some("2024-06-01T12:34:56")));

        // Nothing changed: nothing decoded, skipped photos are not tried again.
        let r = sync(&mut db, &root, Some(&mut model), None, &power);
        assert_eq!((r.unchanged, r.embedded, model.calls), (4, 0, 2));

        // Moved keeps its vector; changed is embedded again; deleted goes.
        files::create_dirs(root.join("Italien")).unwrap();
        files::rename(root.join(r"Urlaub\a.jpg"), root.join(r"Italien\a.jpg"), false).unwrap();
        write_quadrants(&root.join("b.png"), 400, 300, None, true);
        files::delete_file(root.join("icon.png")).unwrap();
        let r = sync(&mut db, &root, Some(&mut model), None, &power);
        assert_eq!((r.renamed, r.changed, r.removed, r.embedded), (1, 1, 1, 1));
        assert_eq!(model.calls, 3);
        assert!(store::by_path(&db, "Italien/a.jpg").unwrap().unwrap().embedded);
        assert_eq!(r.counts.skipped_total(), 1);

        // Another model: everything again.
        struct Other(FakeModel);
        impl Model for Other {
            fn id(&self) -> String {
                "other@2".into()
            }
            fn embed(&mut self, chw: Vec<f32>) -> Result<Vec<f32>, String> {
                self.0.embed(chw)
            }
        }
        let mut other = Other(FakeModel { calls: 0 });
        let r = sync(&mut db, &root, Some(&mut other), None, &power);
        assert_eq!((r.embedded, other.0.calls), (2, 2));

        // Without a model the photos wait.
        files::delete_file(root.join("b.png")).unwrap();
        write_quadrants(&root.join("d.jpg"), 300, 300, None, false);
        let r = sync(&mut db, &root, None, None, &power);
        assert_eq!((r.removed, r.added, r.stopped, r.counts.pending), (1, 1, Some(Stop::NoModel), 1));
        assert!(!r.complete);
    }

    #[test]
    fn photos_decoded_at_once_come_out_as_one_by_one() {
        let dir = TestDir::new("photo-sync-decoders");
        let root = dir.join("Fotos");
        for (i, (w, h)) in [(320, 240), (300, 300), (240, 320), (400, 300), (300, 200), (256, 256)].into_iter().enumerate() {
            write_quadrants(&root.join(format!("{i}.jpg")), w, h, (i == 2).then_some(6), false);
        }
        files::write(root.join("kaputt.jpg"), b"kein JPEG").unwrap();
        write_quadrants(&root.join("klein.png"), 32, 32, None, true);
        files::write(root.join("handy.heic"), b"kein HEIC").unwrap();

        /// The fake model with several decoders.
        struct Parallel(FakeModel);
        impl Model for Parallel {
            fn id(&self) -> String {
                self.0.id()
            }
            fn embed(&mut self, chw: Vec<f32>) -> Result<Vec<f32>, String> {
                self.0.embed(chw)
            }
            fn decoders(&self) -> usize {
                3
            }
        }
        let power = FakePower::new(true);
        let mut one = Db::open(&dir.join("one.db")).unwrap();
        let r1 = sync(&mut one, &root, Some(&mut FakeModel { calls: 0 }), None, &power);
        let mut many = Db::open(&dir.join("many.db")).unwrap();
        let mut parallel = Parallel(FakeModel { calls: 0 });
        let r2 = sync(&mut many, &root, Some(&mut parallel), None, &power);
        assert_eq!((r2.embedded, parallel.0.calls, r2.complete), (6, 6, true));
        assert_eq!(r1.counts.skipped_json(), r2.counts.skipped_json());
        for i in 0..6 {
            let (a, b) = (
                store::by_path(&one, &format!("{i}.jpg")).unwrap().unwrap(),
                store::by_path(&many, &format!("{i}.jpg")).unwrap().unwrap(),
            );
            assert_eq!((a.width, a.height, &a.taken), (b.width, b.height, &b.taken), "{i}.jpg");
            assert_eq!(store::vector_of(&one, a.id, DIM).unwrap(), store::vector_of(&many, b.id, DIM).unwrap());
        }
    }

    #[test]
    fn tags_follow_the_table() {
        let dir = TestDir::new("photo-sync-tags");
        let root = dir.join("Fotos");
        write_quadrants(&root.join("a.jpg"), 300, 300, None, false);
        let mut db = Db::open(&dir.join("i.db")).unwrap();
        let power = FakePower::new(true);
        let mut model = FakeModel { calls: 0 };
        // Embedded before the table exists: no tags yet.
        sync(&mut db, &root, Some(&mut model), None, &power);
        let a = store::by_path(&db, "a.jpg").unwrap().unwrap();
        assert_eq!(a.tags, "");
        // A table whose first word points where the fake model puts every photo.
        let photo = store::vector_of(&db, a.id, DIM).unwrap().unwrap();
        let mut words = tags::vocabulary();
        words.truncate(2);
        let mut away = vec![0f32; DIM];
        away[DIM - 1] = 1.0;
        let table = Table::from_template_vectors(words, &[photo.clone(), photo, away.clone(), away]).unwrap();
        let r = sync(&mut db, &root, Some(&mut model), Some(&table), &power);
        assert_eq!((r.retagged, r.embedded, model.calls), (1, 0, 1), "tagged from the stored vector");
        let a = store::by_path(&db, "a.jpg").unwrap().unwrap();
        assert!(a.tags.starts_with("plant:"), "{}", a.tags);
        assert_eq!(store::keyword(&db, "pflanze", None, 5).unwrap().len(), 1);
        // The same table again: nothing to do.
        let r = sync(&mut db, &root, Some(&mut model), Some(&table), &power);
        assert_eq!(r.retagged, 0);
    }
}
