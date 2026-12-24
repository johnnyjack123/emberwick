//! One SQLite database per indexed folder, under the runtime's `index\` folder:
//! files with size, time and content hash; chunks with text, heading path and
//! vector; FTS5 over the chunk texts for the keyword search.
//!
//! A chunk is stored before it is embedded (`emb` is NULL until then): keyword
//! search works right after reading, an interrupted build resumes with the chunks
//! still missing a vector, and a model change only clears the vectors.
//!
//! Photos of a photo folder live in tables of their own (`photos`, `photos_fts`, see
//! `crate::photos::store`): one vector per photo from another model, in another
//! vector space, with metadata and tags instead of chunks.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};

use emberwick_core::files;

use super::chunk::Chunk;

/// Bumped when the tables change; an older database is rebuilt from the notes.
/// Version 1 (notes only) gains the photo tables in place.
const SCHEMA_VERSION: &str = "2";
const SCHEMA_ADDS_PHOTOS: &str = "1";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS files(
  id INTEGER PRIMARY KEY,
  path TEXT NOT NULL UNIQUE,
  mtime INTEGER NOT NULL,
  size INTEGER NOT NULL,
  hash BLOB NOT NULL,
  title TEXT NOT NULL,
  kind TEXT NOT NULL DEFAULT 'note',
  tags TEXT NOT NULL DEFAULT ''
);
CREATE TABLE IF NOT EXISTS chunks(
  id INTEGER PRIMARY KEY,
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL,
  line INTEGER NOT NULL,
  heading TEXT NOT NULL,
  text TEXT NOT NULL,
  hash BLOB NOT NULL,
  emb BLOB
);
CREATE INDEX IF NOT EXISTS chunks_file ON chunks(file_id);
CREATE INDEX IF NOT EXISTS chunks_hash ON chunks(hash);
CREATE INDEX IF NOT EXISTS chunks_pending ON chunks(id) WHERE emb IS NULL;
CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(
  text, content='chunks', content_rowid='id', tokenize='unicode61 remove_diacritics 2'
);
CREATE TRIGGER IF NOT EXISTS chunks_ai AFTER INSERT ON chunks BEGIN
  INSERT INTO chunks_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER IF NOT EXISTS chunks_ad AFTER DELETE ON chunks BEGIN
  INSERT INTO chunks_fts(chunks_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
CREATE TABLE IF NOT EXISTS photos(
  id INTEGER PRIMARY KEY,
  path TEXT NOT NULL UNIQUE,
  mtime INTEGER NOT NULL,
  size INTEGER NOT NULL,
  width INTEGER NOT NULL DEFAULT 0,
  height INTEGER NOT NULL DEFAULT 0,
  taken TEXT,
  camera TEXT NOT NULL DEFAULT '',
  tags TEXT NOT NULL DEFAULT '',
  skip TEXT,
  emb BLOB
);
CREATE INDEX IF NOT EXISTS photos_pending ON photos(mtime) WHERE emb IS NULL AND skip IS NULL;
CREATE VIRTUAL TABLE IF NOT EXISTS photos_fts USING fts5(
  name, tags, tokenize='unicode61 remove_diacritics 2'
);
CREATE TRIGGER IF NOT EXISTS photos_ad AFTER DELETE ON photos BEGIN
  DELETE FROM photos_fts WHERE rowid = old.id;
END;
";

/// Keys of the `meta` table.
pub mod key {
    pub const SCHEMA: &str = "schema";
    /// `Spec::model_id` of the vectors in `chunks.emb`.
    pub const MODEL: &str = "model";
    pub const FOLDER: &str = "folder";
    /// Unix ms: the last sync that left nothing pending.
    pub const SYNCED_AT: &str = "synced_at";
    /// Unix ms: the last sync that read the folder, finished or not.
    pub const SCANNED_AT: &str = "scanned_at";
    /// New or changed files the last sync left for later (battery, no model).
    pub const PENDING_FILES: &str = "pending_files";
    /// `clip::model_id` of the vectors in `photos.emb`.
    pub const PHOTO_MODEL: &str = "photo_model";
    /// `tags::table_id` of the tags in `photos.tags`.
    pub const PHOTO_TAGS: &str = "photo_tags";
    /// Unix ms, like `synced_at` and `scanned_at`, for the photos.
    pub const PHOTOS_SYNCED_AT: &str = "photos_synced_at";
    pub const PHOTOS_SCANNED_AT: &str = "photos_scanned_at";
}

pub struct Db {
    pub conn: Connection,
    pub path: PathBuf,
}

/// A file as the index knows it.
#[derive(Clone, Debug)]
pub struct FileRow {
    pub id: i64,
    pub mtime: i64,
    pub size: i64,
    pub hash: Vec<u8>,
    pub title: String,
}

/// A chunk waiting for its vector.
pub struct Pending {
    pub id: i64,
    pub title: String,
    pub text: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Counts {
    pub files: u64,
    pub chunks: u64,
    pub embedded: u64,
}

pub type Result<T> = std::result::Result<T, String>;

fn sql(e: rusqlite::Error) -> String {
    e.to_string()
}

/// Where the database of the index `id` lives.
pub fn db_path(index_dir: &Path, id: &str) -> PathBuf {
    index_dir.join(format!("{id}.db"))
}

/// Deletes the database of an index with its SQLite side files.
pub fn delete(index_dir: &Path, id: &str) -> Result<()> {
    let db = db_path(index_dir, id);
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut p = db.clone().into_os_string();
        p.push(suffix);
        files::delete_file_if_present(PathBuf::from(p)).map_err(|e| e.to_string())?;
    }
    Ok(())
}

impl Db {
    pub fn open(path: &Path) -> Result<Db> {
        files::check_sqlite(path).map_err(|e| e.to_string())?;
        let conn = Connection::open(path).map_err(sql)?;
        conn.busy_timeout(Duration::from_secs(10)).map_err(sql)?;
        // journal_mode answers with a row, so it cannot go through execute.
        let _: String = conn
            .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
            .map_err(sql)?;
        conn.execute_batch("PRAGMA synchronous = NORMAL; PRAGMA foreign_keys = ON;")
            .map_err(sql)?;
        let db = Db {
            conn,
            path: path.to_path_buf(),
        };
        if db.meta(key::SCHEMA)?.as_deref() == Some(SCHEMA_VERSION) {
            // Nothing to write: readers next to a running sync do not wait for it.
            return Ok(db);
        }
        // One opener sets the tables up; another one (a status request next to the
        // first sync) waits for the lock and then finds them there.
        db.conn.execute_batch("BEGIN IMMEDIATE").map_err(sql)?;
        match db.set_up() {
            Ok(()) => db.conn.execute_batch("COMMIT").map_err(sql)?,
            Err(e) => {
                let _ = db.conn.execute_batch("ROLLBACK");
                return Err(e);
            }
        }
        Ok(db)
    }

    fn set_up(&self) -> Result<()> {
        let version = self.meta(key::SCHEMA)?;
        if version.as_deref() == Some(SCHEMA_VERSION) {
            return Ok(());
        }
        if version.is_some() && version.as_deref() != Some(SCHEMA_ADDS_PHOTOS) {
            // Another layout: start over, the notes and photos are still there to read.
            self.conn
                .execute_batch(
                    "DROP TABLE IF EXISTS chunks_fts; DROP TABLE IF EXISTS chunks; \
                     DROP TABLE IF EXISTS files; DROP TABLE IF EXISTS photos_fts; \
                     DROP TABLE IF EXISTS photos; DELETE FROM meta;",
                )
                .map_err(sql)?;
        }
        self.conn.execute_batch(SCHEMA).map_err(sql)?;
        self.set_meta(key::SCHEMA, SCHEMA_VERSION)
    }

    /// A transaction that takes the write lock at once. A deferred one that reads
    /// first fails at once with "database is locked" when another connection wrote
    /// in between, without waiting for the busy timeout.
    pub fn write_tx(&mut self) -> Result<Transaction<'_>> {
        self.conn
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(sql)
    }

    pub fn meta(&self, k: &str) -> Result<Option<String>> {
        // The table may not exist yet in a new file.
        let exists: bool = self
            .conn
            .query_row(
                "SELECT count(*) > 0 FROM sqlite_master WHERE type = 'table' AND name = 'meta'",
                [],
                |r| r.get(0),
            )
            .map_err(sql)?;
        if !exists {
            return Ok(None);
        }
        self.conn
            .query_row("SELECT value FROM meta WHERE key = ?1", [k], |r| r.get(0))
            .optional()
            .map_err(sql)
    }

    pub fn meta_i64(&self, k: &str) -> Option<i64> {
        self.meta(k).ok().flatten().and_then(|v| v.parse().ok())
    }

    pub fn set_meta(&self, k: &str, v: &str) -> Result<()> {
        self.conn
            .execute(
                "INSERT INTO meta(key, value) VALUES (?1, ?2) \
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![k, v],
            )
            .map(|_| ())
            .map_err(sql)
    }

    /// Every file by its path relative to the folder (`/`-separated).
    pub fn files(&self) -> Result<HashMap<String, FileRow>> {
        let mut q = self
            .conn
            .prepare("SELECT id, path, mtime, size, hash, title FROM files")
            .map_err(sql)?;
        let rows = q
            .query_map([], |r| {
                Ok((
                    r.get::<_, String>(1)?,
                    FileRow {
                        id: r.get(0)?,
                        mtime: r.get(2)?,
                        size: r.get(3)?,
                        hash: r.get(4)?,
                        title: r.get(5)?,
                    },
                ))
            })
            .map_err(sql)?;
        rows.collect::<rusqlite::Result<HashMap<_, _>>>()
            .map_err(sql)
    }

    pub fn delete_files(&mut self, ids: &[i64]) -> Result<()> {
        let tx = self.write_tx()?;
        for id in ids {
            tx.execute("DELETE FROM files WHERE id = ?1", [id])
                .map_err(sql)?;
        }
        tx.commit().map_err(sql)
    }

    /// A file that moved: same content, new path; its chunks and vectors stay.
    pub fn rename_file(&self, id: i64, path: &str, mtime: i64, title: &str) -> Result<()> {
        self.conn
            .execute(
                "UPDATE files SET path = ?2, mtime = ?3, title = ?4 WHERE id = ?1",
                params![id, path, mtime, title],
            )
            .map(|_| ())
            .map_err(sql)
    }

    /// Saved again without a change: only the time moves.
    pub fn touch_file(&self, id: i64, mtime: i64) -> Result<()> {
        self.conn
            .execute("UPDATE files SET mtime = ?2 WHERE id = ?1", params![id, mtime])
            .map(|_| ())
            .map_err(sql)
    }

    /// Stores a new or changed file with its chunks in one transaction. A chunk
    /// whose hash (model and embedded text) is already in the index takes over its
    /// vector; the others wait for one.
    #[allow(clippy::too_many_arguments)]
    pub fn put_file(
        &mut self,
        old: Option<i64>,
        path: &str,
        mtime: i64,
        size: i64,
        hash: &[u8],
        title: &str,
        tags: &str,
        chunks: &[(Chunk, Vec<u8>)],
    ) -> Result<usize> {
        let tx = self.write_tx()?;
        let reused = put_file_in(&tx, old, path, mtime, size, hash, title, tags, chunks)?;
        tx.commit().map_err(sql)?;
        Ok(reused)
    }

    /// Up to `limit` chunks without a vector, oldest first.
    pub fn pending(&self, limit: usize) -> Result<Vec<Pending>> {
        let mut q = self
            .conn
            .prepare(
                "SELECT c.id, f.title, c.text FROM chunks c JOIN files f ON f.id = c.file_id \
                 WHERE c.emb IS NULL ORDER BY c.id LIMIT ?1",
            )
            .map_err(sql)?;
        let rows = q
            .query_map([limit as i64], |r| {
                Ok(Pending {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    text: r.get(2)?,
                })
            })
            .map_err(sql)?;
        rows.collect::<rusqlite::Result<Vec<_>>>().map_err(sql)
    }

    /// Stores vectors (chunk id, hash of model and text, blob) in one transaction.
    pub fn set_vectors(&mut self, rows: &[(i64, Vec<u8>, Vec<u8>)]) -> Result<()> {
        let tx = self.write_tx()?;
        {
            let mut q = tx
                .prepare("UPDATE chunks SET hash = ?2, emb = ?3 WHERE id = ?1")
                .map_err(sql)?;
            for (id, hash, emb) in rows {
                q.execute(params![id, hash, emb]).map_err(sql)?;
            }
        }
        tx.commit().map_err(sql)
    }

    /// Another model: its vectors are not comparable, so all are made again.
    pub fn reset_vectors(&self, model: &str) -> Result<()> {
        self.conn
            .execute("UPDATE chunks SET emb = NULL WHERE emb IS NOT NULL", [])
            .map_err(sql)?;
        self.set_meta(key::MODEL, model)
    }

    /// Removes every note (the folder is no longer shared for notes); whether there were any.
    pub fn clear_notes(&self) -> Result<bool> {
        let n: i64 = self.conn.query_row("SELECT count(*) FROM files", [], |r| r.get(0)).map_err(sql)?;
        if n == 0 {
            return Ok(false);
        }
        self.conn.execute("DELETE FROM files", []).map_err(sql)?;
        for k in [key::SYNCED_AT, key::SCANNED_AT, key::PENDING_FILES] {
            self.conn.execute("DELETE FROM meta WHERE key = ?1", [k]).map_err(sql)?;
        }
        Ok(true)
    }

    pub fn counts(&self) -> Result<Counts> {
        self.conn
            .query_row(
                "SELECT (SELECT count(*) FROM files), (SELECT count(*) FROM chunks), \
                 (SELECT count(*) FROM chunks WHERE emb IS NOT NULL)",
                [],
                |r| {
                    Ok(Counts {
                        files: r.get::<_, i64>(0)? as u64,
                        chunks: r.get::<_, i64>(1)? as u64,
                        embedded: r.get::<_, i64>(2)? as u64,
                    })
                },
            )
            .map_err(sql)
    }
}

#[allow(clippy::too_many_arguments)]
fn put_file_in(
    tx: &Transaction<'_>,
    old: Option<i64>,
    path: &str,
    mtime: i64,
    size: i64,
    hash: &[u8],
    title: &str,
    tags: &str,
    chunks: &[(Chunk, Vec<u8>)],
) -> Result<usize> {
    // Vectors are looked up before the old version of the file goes, so an edit
    // that keeps most paragraphs embeds only what changed.
    let mut reuse: HashMap<&[u8], Vec<u8>> = HashMap::new();
    {
        let mut q = tx
            .prepare("SELECT emb FROM chunks WHERE hash = ?1 AND emb IS NOT NULL LIMIT 1")
            .map_err(sql)?;
        for (_, h) in chunks {
            if !reuse.contains_key(h.as_slice())
                && let Some(emb) = q
                    .query_row([h], |r| r.get::<_, Vec<u8>>(0))
                    .optional()
                    .map_err(sql)?
            {
                reuse.insert(h, emb);
            }
        }
    }
    if let Some(id) = old {
        tx.execute("DELETE FROM files WHERE id = ?1", [id])
            .map_err(sql)?;
    }
    tx.execute(
        "INSERT INTO files(path, mtime, size, hash, title, kind, tags) \
         VALUES (?1, ?2, ?3, ?4, ?5, 'note', ?6)",
        params![path, mtime, size, hash, title, tags],
    )
    .map_err(sql)?;
    let file_id = tx.last_insert_rowid();
    let mut q = tx
        .prepare(
            "INSERT INTO chunks(file_id, seq, line, heading, text, hash, emb) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )
        .map_err(sql)?;
    let mut reused = 0;
    for (seq, (c, h)) in chunks.iter().enumerate() {
        let emb = reuse.get(h.as_slice());
        reused += emb.is_some() as usize;
        q.execute(params![
            file_id,
            seq as i64,
            c.line as i64,
            c.heading,
            c.text,
            h,
            emb
        ])
        .map_err(sql)?;
    }
    Ok(reused)
}
