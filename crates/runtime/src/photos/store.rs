//! The photo rows of a folder's index database (`photos`, `photos_fts`).
//!
//! A photo is known by its relative path, time and size; no content hash, because
//! reading every photo of a large collection only to hash it would cost more than
//! embedding it. A move keeps time and size, which is how a rename is recognised.

use std::collections::{HashMap, HashSet};

use rusqlite::{OptionalExtension, params};

use super::decode::Skip;
use crate::index::db::{self, Db, Result};
use crate::vector;

fn sql(e: rusqlite::Error) -> String {
    e.to_string()
}

/// A photo as the index knows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub id: i64,
    pub mtime: i64,
    pub size: i64,
    pub embedded: bool,
    pub skip: Option<String>,
}

/// What the model and the metadata gave for one photo.
#[derive(Clone, Debug)]
pub struct Info {
    pub width: u32,
    pub height: u32,
    pub taken: Option<String>,
    pub camera: String,
    pub emb: Vec<u8>,
    /// `tags::encode`.
    pub tags: String,
    /// `tags::searchable`.
    pub tag_text: String,
}

/// A photo for search results and `photos.tags`.
#[derive(Clone, Debug, PartialEq)]
pub struct Photo {
    pub id: i64,
    pub rel: String,
    pub mtime: i64,
    pub size: i64,
    pub width: u32,
    pub height: u32,
    pub taken: Option<String>,
    pub camera: String,
    pub tags: String,
    pub skip: Option<String>,
    pub embedded: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub photos: u64,
    pub embedded: u64,
    /// Waiting for the model.
    pub pending: u64,
    pub skipped: HashMap<&'static str, u64>,
}

impl Counts {
    pub fn skipped_total(&self) -> u64 {
        self.skipped.values().sum()
    }

    pub fn skipped_json(&self) -> serde_json::Value {
        let mut m = serde_json::Map::new();
        for s in Skip::ALL {
            m.insert(s.as_str().into(), self.skipped.get(s.as_str()).copied().unwrap_or(0).into());
        }
        serde_json::Value::Object(m)
    }
}

/// The searchable name of a photo: its path's words (folder names count:
/// `Urlaub 2023/IMG_0012.jpg`).
pub fn name_text(rel: &str) -> String {
    let stem = rel.rsplit_once('.').map_or(rel, |(s, _)| s);
    stem.replace(['/', '_', '-', '.'], " ")
}

/// Every photo by its relative path.
pub fn rows(db: &Db) -> Result<HashMap<String, Row>> {
    let mut q = db
        .conn
        .prepare("SELECT id, path, mtime, size, emb IS NOT NULL, skip FROM photos")
        .map_err(sql)?;
    let rows = q
        .query_map([], |r| {
            Ok((
                r.get::<_, String>(1)?,
                Row {
                    id: r.get(0)?,
                    mtime: r.get(2)?,
                    size: r.get(3)?,
                    embedded: r.get(4)?,
                    skip: r.get(5)?,
                },
            ))
        })
        .map_err(sql)?;
    rows.collect::<rusqlite::Result<HashMap<_, _>>>().map_err(sql)
}

/// What a sync found in the folder, applied in one transaction.
#[derive(Default)]
pub struct Changes<'a> {
    pub removed: Vec<i64>,
    /// (id, new path, mtime)
    pub renamed: Vec<(i64, &'a str, i64)>,
    /// (id, mtime, size): the content changed, so vector, tags and metadata go.
    pub changed: Vec<(i64, i64, i64)>,
    /// (path, mtime, size)
    pub added: Vec<(&'a str, i64, i64)>,
}

pub fn apply(db: &mut Db, c: &Changes<'_>) -> Result<()> {
    let tx = db.write_tx()?;
    for id in &c.removed {
        tx.execute("DELETE FROM photos WHERE id = ?1", [id]).map_err(sql)?;
    }
    for (id, path, mtime) in &c.renamed {
        tx.execute("UPDATE photos SET path = ?2, mtime = ?3 WHERE id = ?1", params![id, path, mtime])
            .map_err(sql)?;
        tx.execute("UPDATE photos_fts SET name = ?2 WHERE rowid = ?1", params![id, name_text(path)])
            .map_err(sql)?;
    }
    for (id, mtime, size) in &c.changed {
        tx.execute(
            "UPDATE photos SET mtime = ?2, size = ?3, width = 0, height = 0, taken = NULL, camera = '', \
             tags = '', skip = NULL, emb = NULL WHERE id = ?1",
            params![id, mtime, size],
        )
        .map_err(sql)?;
        tx.execute("UPDATE photos_fts SET tags = '' WHERE rowid = ?1", [id]).map_err(sql)?;
    }
    for (path, mtime, size) in &c.added {
        tx.execute("INSERT INTO photos(path, mtime, size) VALUES (?1, ?2, ?3)", params![path, mtime, size])
            .map_err(sql)?;
        let id = tx.last_insert_rowid();
        tx.execute(
            "INSERT INTO photos_fts(rowid, name, tags) VALUES (?1, ?2, '')",
            params![id, name_text(path)],
        )
        .map_err(sql)?;
    }
    tx.commit().map_err(sql)
}

/// Up to `limit` photos waiting for the model, newest first (by file time; the date
/// taken is only known after decoding).
pub fn pending(db: &Db, limit: usize, exclude: &HashSet<i64>) -> Result<Vec<(i64, String)>> {
    let mut q = db
        .conn
        .prepare("SELECT id, path FROM photos WHERE emb IS NULL AND skip IS NULL ORDER BY mtime DESC, id LIMIT ?1")
        .map_err(sql)?;
    let rows = q
        .query_map([(limit + exclude.len()) as i64], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .map_err(sql)?;
    let mut out = rows.collect::<rusqlite::Result<Vec<_>>>().map_err(sql)?;
    out.retain(|(id, _)| !exclude.contains(id));
    out.truncate(limit);
    Ok(out)
}

pub enum Outcome {
    Embedded(Info),
    Skipped(Skip),
}

/// Stores the results of a batch in one transaction.
pub fn store(db: &mut Db, results: &[(i64, Outcome)]) -> Result<()> {
    let tx = db.write_tx()?;
    for (id, outcome) in results {
        match outcome {
            Outcome::Embedded(i) => {
                tx.execute(
                    "UPDATE photos SET width = ?2, height = ?3, taken = ?4, camera = ?5, tags = ?6, skip = NULL, \
                     emb = ?7 WHERE id = ?1",
                    params![id, i.width, i.height, i.taken, i.camera, i.tags, i.emb],
                )
                .map_err(sql)?;
                tx.execute("UPDATE photos_fts SET tags = ?2 WHERE rowid = ?1", params![id, i.tag_text])
                    .map_err(sql)?;
            }
            Outcome::Skipped(s) => {
                tx.execute("UPDATE photos SET skip = ?2, emb = NULL WHERE id = ?1", params![id, s.as_str()])
                    .map_err(sql)?;
            }
        }
    }
    tx.commit().map_err(sql)
}

/// Another model: its vectors and the tags made from them are not comparable.
pub fn reset_vectors(db: &Db, model: &str) -> Result<()> {
    db.conn
        .execute_batch("UPDATE photos SET emb = NULL, tags = '' WHERE emb IS NOT NULL; UPDATE photos_fts SET tags = '';")
        .map_err(sql)?;
    db.set_meta(db::key::PHOTO_MODEL, model)?;
    db.set_meta(db::key::PHOTO_TAGS, "")
}

/// Every stored vector, for tagging them again.
pub fn vectors(db: &Db, dim: usize) -> Result<Vec<(i64, Vec<f32>)>> {
    let mut q = db
        .conn
        .prepare("SELECT id, emb FROM photos WHERE emb IS NOT NULL")
        .map_err(sql)?;
    let mut rows = q.query([]).map_err(sql)?;
    let mut out = Vec::new();
    while let Some(r) = rows.next().map_err(sql)? {
        let id: i64 = r.get(0).map_err(sql)?;
        let blob: Vec<u8> = r.get(1).map_err(sql)?;
        if let Some((scale, q)) = vector::from_blob(&blob, dim) {
            out.push((id, q.map(|x| x as f32 * scale).collect()));
        }
    }
    Ok(out)
}

/// The vector of one photo.
pub fn vector_of(db: &Db, id: i64, dim: usize) -> Result<Option<Vec<f32>>> {
    let blob: Option<Option<Vec<u8>>> = db
        .conn
        .query_row("SELECT emb FROM photos WHERE id = ?1", [id], |r| r.get(0))
        .optional()
        .map_err(sql)?;
    Ok(blob
        .flatten()
        .and_then(|b| vector::from_blob(&b, dim).map(|(s, q)| q.map(|x| x as f32 * s).collect())))
}

/// New tags for photos that keep their vectors (id, stored, searchable).
pub fn set_tags(db: &mut Db, rows: &[(i64, String, String)], table_id: &str) -> Result<()> {
    let tx = db.write_tx()?;
    for (id, tags, text) in rows {
        tx.execute("UPDATE photos SET tags = ?2 WHERE id = ?1", params![id, tags]).map_err(sql)?;
        tx.execute("UPDATE photos_fts SET tags = ?2 WHERE rowid = ?1", params![id, text]).map_err(sql)?;
    }
    tx.execute(
        "INSERT INTO meta(key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        params![db::key::PHOTO_TAGS, table_id],
    )
    .map_err(sql)?;
    tx.commit().map_err(sql)
}

pub fn counts(db: &Db) -> Result<Counts> {
    let (photos, embedded, pending): (i64, i64, i64) = db
        .conn
        .query_row(
            "SELECT count(*), count(emb), count(*) FILTER (WHERE emb IS NULL AND skip IS NULL) FROM photos",
            [],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .map_err(sql)?;
    let mut skipped = HashMap::new();
    let mut q = db
        .conn
        .prepare("SELECT skip, count(*) FROM photos WHERE skip IS NOT NULL GROUP BY skip")
        .map_err(sql)?;
    let rows = q
        .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
        .map_err(sql)?;
    for row in rows {
        let (s, n) = row.map_err(sql)?;
        if let Some(k) = Skip::parse(&s) {
            skipped.insert(k.as_str(), n as u64);
        }
    }
    Ok(Counts {
        photos: photos as u64,
        embedded: embedded as u64,
        pending: pending as u64,
        skipped,
    })
}

fn photo(r: &rusqlite::Row<'_>) -> rusqlite::Result<Photo> {
    Ok(Photo {
        id: r.get(0)?,
        rel: r.get(1)?,
        mtime: r.get(2)?,
        size: r.get(3)?,
        width: r.get(4)?,
        height: r.get(5)?,
        taken: r.get(6)?,
        camera: r.get(7)?,
        tags: r.get(8)?,
        skip: r.get(9)?,
        embedded: r.get(10)?,
    })
}

const PHOTO_COLUMNS: &str = "id, path, mtime, size, width, height, taken, camera, tags, skip, emb IS NOT NULL";

pub fn by_id(db: &Db, id: i64) -> Result<Option<Photo>> {
    db.conn
        .query_row(&format!("SELECT {PHOTO_COLUMNS} FROM photos WHERE id = ?1"), [id], photo)
        .optional()
        .map_err(sql)
}

/// By relative path, without regard to case (Windows paths).
pub fn by_path(db: &Db, rel: &str) -> Result<Option<Photo>> {
    db.conn
        .query_row(
            &format!("SELECT {PHOTO_COLUMNS} FROM photos WHERE path = ?1 COLLATE NOCASE"),
            [rel],
            photo,
        )
        .optional()
        .map_err(sql)
}

/// Ids of photos below a relative folder (lower case, `/`-separated); `None` means all.
pub fn allowed(db: &Db, prefix: Option<&str>) -> Result<Option<HashSet<i64>>> {
    let Some(prefix) = prefix.filter(|p| !p.is_empty()) else {
        return Ok(None);
    };
    let mut q = db.conn.prepare("SELECT id, path FROM photos").map_err(sql)?;
    let rows = q
        .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
        .map_err(sql)?;
    let want = format!("{}/", prefix.trim_end_matches('/'));
    let mut out = HashSet::new();
    for row in rows {
        let (id, path) = row.map_err(sql)?;
        if path.to_lowercase().starts_with(&want) {
            out.insert(id);
        }
    }
    Ok(Some(out))
}

/// Keyword search over names and shown tags (BM25), best first: (photo id, score).
pub fn keyword(db: &Db, query: &str, allowed: Option<&HashSet<i64>>, k: usize) -> Result<Vec<(i64, f32)>> {
    let fts = crate::index::search::fts_query(query);
    if fts.is_empty() {
        return Ok(Vec::new());
    }
    let mut q = db
        .conn
        .prepare("SELECT rowid, bm25(photos_fts) FROM photos_fts WHERE photos_fts MATCH ?1 ORDER BY bm25(photos_fts) LIMIT ?2")
        .map_err(sql)?;
    let rows = q
        .query_map(params![fts, (k * 4).max(50) as i64], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?)))
        .map_err(sql)?;
    let mut out = Vec::new();
    for row in rows {
        let (id, bm25) = row.map_err(sql)?;
        if allowed.is_none_or(|a| a.contains(&id)) {
            // bm25() is lower for better matches.
            out.push((id, -bm25 as f32));
        }
        if out.len() >= k {
            break;
        }
    }
    Ok(out)
}

/// Removes every photo (the folder is no longer shared for photos).
pub fn clear(db: &Db) -> Result<bool> {
    let n: i64 = db.conn.query_row("SELECT count(*) FROM photos", [], |r| r.get(0)).map_err(sql)?;
    if n == 0 {
        return Ok(false);
    }
    db.conn
        .execute_batch("DELETE FROM photos; DELETE FROM photos_fts;")
        .map_err(sql)?;
    for k in [db::key::PHOTO_MODEL, db::key::PHOTO_TAGS, db::key::PHOTOS_SYNCED_AT, db::key::PHOTOS_SCANNED_AT] {
        db.conn.execute("DELETE FROM meta WHERE key = ?1", [k]).map_err(sql)?;
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::files::TestDir;

    fn db(dir: &TestDir) -> Db {
        Db::open(&dir.join("t.db")).unwrap()
    }

    #[test]
    fn version_one_gains_the_photo_tables_and_keeps_its_notes() {
        let dir = TestDir::new("photo-store-migrate");
        let path = dir.join("old.db");
        {
            let db = Db::open(&path).unwrap();
            db.conn
                .execute(
                    "INSERT INTO files(path, mtime, size, hash, title) VALUES ('a.md', 1, 2, x'00', 'a')",
                    [],
                )
                .unwrap();
            // What a database of the first version looks like.
            db.conn.execute_batch("DROP TABLE photos_fts; DROP TABLE photos;").unwrap();
            db.set_meta(db::key::SCHEMA, "1").unwrap();
        }
        let db = Db::open(&path).unwrap();
        assert_eq!(db.meta(db::key::SCHEMA).unwrap().as_deref(), Some("2"));
        assert_eq!(db.counts().unwrap().files, 1, "notes kept");
        assert_eq!(counts(&db).unwrap(), Counts::default());
    }

    #[test]
    fn rows_change_and_count() {
        let dir = TestDir::new("photo-store");
        let mut db = db(&dir);
        apply(
            &mut db,
            &Changes {
                added: vec![("Urlaub 2023/IMG_0001.jpg", 10, 100), ("b.heic", 20, 200), ("c.png", 30, 300)],
                ..Default::default()
            },
        )
        .unwrap();
        let all = rows(&db).unwrap();
        assert_eq!(all.len(), 3);
        let (a, b, c) = (all["Urlaub 2023/IMG_0001.jpg"].id, all["b.heic"].id, all["c.png"].id);
        // Newest first.
        let p = pending(&db, 10, &HashSet::new()).unwrap();
        assert_eq!(p.iter().map(|x| x.0).collect::<Vec<_>>(), vec![c, b, a]);
        assert_eq!(pending(&db, 10, &HashSet::from([c])).unwrap().len(), 2);
        let mut v = vec![0f32; 4];
        v[0] = 1.0;
        store(
            &mut db,
            &[
                (
                    a,
                    Outcome::Embedded(Info {
                        width: 4000,
                        height: 3000,
                        taken: Some("2023-08-01T10:00:00".into()),
                        camera: "Apple iPhone 13".into(),
                        emb: vector::to_blob(&v),
                        tags: "dog:0.1000".into(),
                        tag_text: "Hund dog".into(),
                    }),
                ),
                (b, Outcome::Skipped(Skip::HeicCodec)),
            ],
        )
        .unwrap();
        let n = counts(&db).unwrap();
        assert_eq!((n.photos, n.embedded, n.pending, n.skipped_total()), (3, 1, 1, 1));
        assert_eq!(n.skipped_json()["heic_codec"], 1);
        assert_eq!(keyword(&db, "hund", None, 10).unwrap().first().map(|x| x.0), Some(a));
        assert_eq!(keyword(&db, "urlaub", None, 10).unwrap().first().map(|x| x.0), Some(a));
        assert!(keyword(&db, "hund", Some(&HashSet::from([b])), 10).unwrap().is_empty());
        assert_eq!(vector_of(&db, a, 4).unwrap().map(|v| v[0] > 0.99), Some(true));
        let photo = by_path(&db, "urlaub 2023/img_0001.JPG").unwrap().unwrap();
        assert_eq!((photo.width, photo.camera.as_str(), photo.embedded), (4000, "Apple iPhone 13", true));
        assert_eq!(allowed(&db, Some("urlaub 2023")).unwrap(), Some(HashSet::from([a])));

        // Renamed keeps the vector; changed loses it; removed is gone with its words.
        apply(
            &mut db,
            &Changes {
                renamed: vec![(a, "Italien/IMG_0001.jpg", 10)],
                changed: vec![(c, 31, 301)],
                removed: vec![b],
                ..Default::default()
            },
        )
        .unwrap();
        let n = counts(&db).unwrap();
        assert_eq!((n.photos, n.embedded, n.pending, n.skipped_total()), (2, 1, 1, 0));
        assert!(keyword(&db, "urlaub", None, 10).unwrap().is_empty());
        assert_eq!(keyword(&db, "italien hund", None, 10).unwrap().first().map(|x| x.0), Some(a));
        reset_vectors(&db, "other@1").unwrap();
        assert_eq!(counts(&db).unwrap().pending, 2);
        assert!(keyword(&db, "hund", None, 10).unwrap().is_empty(), "tags go with the vectors");
        assert!(clear(&db).unwrap());
        assert_eq!(counts(&db).unwrap().photos, 0);
        assert!(!clear(&db).unwrap());
    }

    #[test]
    fn names_are_searchable_words() {
        assert_eq!(name_text("Urlaub_2023/IMG-0012.jpg"), "Urlaub 2023 IMG 0012");
    }
}
