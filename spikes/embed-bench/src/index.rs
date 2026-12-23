//! SQLite index for a Markdown folder: build, incremental sync by mtime/size
//! and content hash, embedding reuse by chunk hash, brute-force search.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Instant, UNIX_EPOCH};

use anyhow::{Context, Result};
use rusqlite::{Connection, OptionalExtension, params};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::bench::Sampler;
use crate::chunk::{self, Params};
use crate::embed::{self, Embedder, RunOpts, Spec};
use crate::eval::{dot_i8, quantize_i8};
use crate::sys;

const SCHEMA: &str = "
PRAGMA journal_mode=WAL;
PRAGMA synchronous=NORMAL;
PRAGMA foreign_keys=ON;
CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT NOT NULL);
CREATE TABLE IF NOT EXISTS files(
  id INTEGER PRIMARY KEY,
  path TEXT NOT NULL UNIQUE,
  mtime INTEGER NOT NULL,
  size INTEGER NOT NULL,
  hash BLOB NOT NULL,
  title TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS chunks(
  id INTEGER PRIMARY KEY,
  file_id INTEGER NOT NULL REFERENCES files(id) ON DELETE CASCADE,
  seq INTEGER NOT NULL,
  line INTEGER NOT NULL,
  heading TEXT NOT NULL,
  text TEXT NOT NULL,
  hash BLOB NOT NULL,
  emb BLOB NOT NULL
);
CREATE INDEX IF NOT EXISTS chunks_file ON chunks(file_id);
CREATE INDEX IF NOT EXISTS chunks_hash ON chunks(hash);
";

const FTS: &str = "
CREATE VIRTUAL TABLE IF NOT EXISTS chunks_fts USING fts5(text, content='chunks', content_rowid='id', tokenize='unicode61 remove_diacritics 2');
CREATE TRIGGER IF NOT EXISTS chunks_ai AFTER INSERT ON chunks BEGIN
  INSERT INTO chunks_fts(rowid, text) VALUES (new.id, new.text);
END;
CREATE TRIGGER IF NOT EXISTS chunks_ad AFTER DELETE ON chunks BEGIN
  INSERT INTO chunks_fts(chunks_fts, rowid, text) VALUES ('delete', old.id, old.text);
END;
";

#[derive(Clone, Copy, PartialEq, Debug, Serialize)]
pub enum Format {
    F32,
    I8,
}

impl Format {
    fn encode(self, v: &[f32]) -> Vec<u8> {
        match self {
            Format::F32 => v.iter().flat_map(|x| x.to_le_bytes()).collect(),
            Format::I8 => {
                let (q, scale) = quantize_i8(v);
                let mut b = scale.to_le_bytes().to_vec();
                b.extend(q.iter().map(|&x| x as u8));
                b
            }
        }
    }
}

struct Index<'a> {
    db: Connection,
    spec: &'static Spec,
    params: Params,
    fmt: Format,
    e: &'a mut Embedder,
    batch: usize,
}

#[derive(Serialize, Default, Debug)]
pub struct SyncStats {
    files_seen: usize,
    unchanged_stat: usize,
    touched_same_hash: usize,
    changed: usize,
    added: usize,
    removed: usize,
    chunks_total: usize,
    chunks_embedded: usize,
    chunks_reused: usize,
    tokens_embedded: usize,
    secs_scan: f64,
    secs_chunk: f64,
    secs_embed: f64,
    secs_db: f64,
    secs_total: f64,
    cpu_secs: f64,
    peak_private: f64,
    peak_ws: f64,
}

fn file_hash(bytes: &[u8]) -> Vec<u8> {
    Sha256::digest(bytes)[..16].to_vec()
}

fn walk(dir: &Path, out: &mut Vec<PathBuf>) -> Result<()> {
    for e in std::fs::read_dir(dir)? {
        let e = e?;
        let p = e.path();
        let name = e.file_name();
        let name = name.to_string_lossy();
        if name.starts_with('.') {
            continue; // .obsidian, .trash, .git
        }
        if e.file_type()?.is_dir() {
            walk(&p, out)?;
        } else if name.ends_with(".md") {
            out.push(p);
        }
    }
    Ok(())
}

impl Index<'_> {
    fn sync(&mut self, root: &Path) -> Result<SyncStats> {
        let sampler = Sampler::start();
        let cpu0 = sys::cpu_seconds();
        let t0 = Instant::now();
        let mut st = SyncStats::default();
        let mut paths = Vec::new();
        walk(root, &mut paths)?;
        st.files_seen = paths.len();

        let mut known: HashMap<String, (i64, i64, i64, Vec<u8>)> = HashMap::new();
        {
            let mut q = self.db.prepare("SELECT id, path, mtime, size, hash FROM files")?;
            let rows = q.query_map([], |r| Ok((r.get::<_, String>(1)?, (r.get(0)?, r.get(2)?, r.get(3)?, r.get(4)?))))?;
            for r in rows {
                let (p, v) = r?;
                known.insert(p, v);
            }
        }
        // Files to (re)index: (relative path, mtime, size, content, hash, existing id)
        let mut work: Vec<(String, i64, i64, String, Vec<u8>, Option<i64>)> = Vec::new();
        let mut touched: Vec<(i64, i64)> = Vec::new();
        for p in &paths {
            let rel = p.strip_prefix(root)?.to_string_lossy().replace('\\', "/");
            let md = std::fs::metadata(p)?;
            let mtime = md.modified()?.duration_since(UNIX_EPOCH)?.as_millis() as i64;
            let size = md.len() as i64;
            let old = known.remove(&rel);
            if let Some((_, om, os, _)) = &old {
                if *om == mtime && *os == size {
                    st.unchanged_stat += 1;
                    continue;
                }
            }
            let bytes = std::fs::read(p)?;
            let hash = file_hash(&bytes);
            if let Some((id, _, _, oh)) = &old {
                if *oh == hash {
                    st.touched_same_hash += 1;
                    touched.push((*id, mtime));
                    continue;
                }
                st.changed += 1;
            } else {
                st.added += 1;
            }
            work.push((rel, mtime, size, String::from_utf8_lossy(&bytes).into_owned(), hash, old.map(|o| o.0)));
        }
        let removed: Vec<i64> = known.values().map(|v| v.0).collect();
        st.removed = removed.len();
        st.secs_scan = t0.elapsed().as_secs_f64();

        // Chunk changed files; the embedding input includes the note title, so
        // the chunk hash covers everything that changes the vector.
        let t1 = Instant::now();
        let mut pending: Vec<(usize, String, chunk::Chunk, Vec<u8>)> = Vec::new();
        let mut titles = Vec::new();
        for (wi, w) in work.iter().enumerate() {
            let file_title = Path::new(&w.0).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
            let (meta, chunks) = chunk::chunk_note(&file_title, &w.3, &self.params, &self.e.tok);
            for c in chunks {
                let text = self.spec.doc_text(&meta.title, &c.text);
                let h = Sha256::digest(format!("{}\u{0}{text}", self.spec.name).as_bytes())[..16].to_vec();
                pending.push((wi, text, c, h));
            }
            titles.push(meta.title);
        }
        st.secs_chunk = t1.elapsed().as_secs_f64();
        st.chunks_total = pending.len();

        // Reuse vectors of identical chunks anywhere in the index (edits that
        // keep most paragraphs, renames, moves).
        let t2 = Instant::now();
        let mut reuse: HashMap<Vec<u8>, Vec<u8>> = HashMap::new();
        {
            let mut q = self.db.prepare("SELECT emb FROM chunks WHERE hash = ?1 LIMIT 1")?;
            for (_, _, _, h) in &pending {
                if !reuse.contains_key(h) {
                    if let Some(b) = q.query_row([h], |r| r.get::<_, Vec<u8>>(0)).optional()? {
                        reuse.insert(h.clone(), b);
                    }
                }
            }
        }
        let mut new_texts = Vec::new();
        let mut new_hashes = Vec::new();
        for (_, text, _, h) in &pending {
            if !reuse.contains_key(h) && !new_hashes.contains(h) {
                new_texts.push(text.clone());
                new_hashes.push(h.clone());
            }
        }
        st.secs_db += t2.elapsed().as_secs_f64();
        let t3 = Instant::now();
        let seqs = self.e.tok.encode_batch(&new_texts)?;
        st.tokens_embedded = seqs.iter().map(Vec::len).sum();
        let total = seqs.len();
        let mut last = 0;
        let vecs = self.e.embed_many(&seqs, self.batch, 4096, |d| {
            if d - last >= 1000 {
                last = d;
                eprintln!("  embedded {d}/{total} ({:.0} s)", t3.elapsed().as_secs_f64());
            }
        })?;
        st.secs_embed = t3.elapsed().as_secs_f64();
        st.chunks_embedded = vecs.len();
        st.chunks_reused = pending.len() - vecs.len();
        for (h, v) in new_hashes.into_iter().zip(vecs) {
            reuse.insert(h, self.fmt.encode(&v));
        }

        let t4 = Instant::now();
        let tx = self.db.transaction()?;
        for id in &removed {
            tx.execute("DELETE FROM files WHERE id = ?1", [id])?;
        }
        for (id, mtime) in &touched {
            tx.execute("UPDATE files SET mtime = ?2 WHERE id = ?1", params![id, mtime])?;
        }
        {
            let mut ins_file = tx.prepare("INSERT INTO files(path, mtime, size, hash, title) VALUES (?1, ?2, ?3, ?4, ?5)")?;
            let mut ins_chunk = tx.prepare("INSERT INTO chunks(file_id, seq, line, heading, text, hash, emb) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)")?;
            let mut file_ids = Vec::new();
            for (wi, w) in work.iter().enumerate() {
                if let Some(old) = w.5 {
                    tx.execute("DELETE FROM files WHERE id = ?1", [old])?;
                }
                ins_file.execute(params![w.0, w.1, w.2, w.4, titles[wi]])?;
                file_ids.push(tx.last_insert_rowid());
            }
            let mut seq = vec![0i64; work.len()];
            for (wi, _, c, h) in &pending {
                ins_chunk.execute(params![file_ids[*wi], seq[*wi], c.first_line as i64, c.heading, c.text, h, reuse[h]])?;
                seq[*wi] += 1;
            }
        }
        tx.commit()?;
        st.secs_db += t4.elapsed().as_secs_f64();
        st.secs_total = t0.elapsed().as_secs_f64();
        st.cpu_secs = sys::cpu_seconds() - cpu0;
        let (pp, pw) = sampler.take();
        st.peak_private = pp;
        st.peak_ws = pw;
        Ok(st)
    }
}

fn open(path: &Path, fts: bool) -> Result<Connection> {
    let db = Connection::open(path)?;
    db.execute_batch(SCHEMA)?;
    if fts {
        db.execute_batch(FTS)?;
    }
    Ok(db)
}

fn file_size(p: &Path) -> u64 {
    std::fs::metadata(p).map(|m| m.len()).unwrap_or(0)
}

/// Size after checkpoint and VACUUM, so free pages and the WAL do not count.
fn compact_size(db: &Connection, path: &Path) -> Result<u64> {
    db.execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM;")?;
    Ok(file_size(path))
}

fn copy_dir(from: &Path, to: &Path) -> Result<()> {
    if to.exists() {
        std::fs::remove_dir_all(to)?;
    }
    let mut files = Vec::new();
    walk(from, &mut files)?;
    for f in files {
        let rel = f.strip_prefix(from)?;
        let dst = to.join(rel);
        std::fs::create_dir_all(dst.parent().unwrap())?;
        std::fs::copy(&f, &dst)?;
    }
    Ok(())
}

/// Edits like a user would: touch without change, append, rewrite a
/// sentence, rename, delete, add.
fn mutate(root: &Path) -> Result<serde_json::Value> {
    let mut files = Vec::new();
    walk(root, &mut files)?;
    files.sort();
    let mut rng = crate::vault::Rng::new(99);
    let mut pick = |n: usize, files: &mut Vec<PathBuf>| -> Vec<PathBuf> { (0..n).map(|_| files.swap_remove(rng.below(files.len()))).collect() };
    let touched = pick(50, &mut files);
    let appended = pick(20, &mut files);
    let edited = pick(10, &mut files);
    let renamed = pick(10, &mut files);
    let deleted = pick(10, &mut files);
    std::thread::sleep(std::time::Duration::from_millis(20));
    for f in &touched {
        let b = std::fs::read(f)?;
        std::fs::write(f, b)?;
    }
    for f in &appended {
        let mut s = std::fs::read_to_string(f)?;
        s.push_str("\n## Nachtrag\n\nHeute ergänzt: Die Quelle widerspricht teilweise der Darstellung oben, das sollte ich beim nächsten Lesen prüfen und mit dem Lehrbuch vergleichen.\n");
        std::fs::write(f, s)?;
    }
    for f in &edited {
        let s = std::fs::read_to_string(f)?;
        // Change one word in the middle of the note.
        let mid = s.len() / 2;
        let at = s[mid..].find(" der ").map(|i| mid + i);
        let s = match at {
            Some(i) => format!("{} die {}", &s[..i], &s[i + 5..]),
            None => format!("{s}\nKleine Änderung.\n"),
        };
        std::fs::write(f, s)?;
    }
    for f in &renamed {
        let new = f.with_file_name(format!("umbenannt {}", f.file_name().unwrap().to_string_lossy()));
        std::fs::rename(f, new)?;
    }
    for f in &deleted {
        std::fs::remove_file(f)?;
    }
    for i in 0..10 {
        let p = root.join("Inbox").join(format!("Neue Notiz {i}.md"));
        std::fs::create_dir_all(p.parent().unwrap())?;
        std::fs::write(&p, format!("# Neue Notiz {i}\n\nGedanken zum Projekt {i}: Die semantische Suche soll auch Notizen finden, in denen andere Wörter stehen als in der Anfrage. Beispiel {i}: Ein Rezept für Linsensuppe mit Karotten und Kreuzkümmel.\n"))?;
    }
    Ok(serde_json::json!({"touched": 50, "appended": 20, "edited_one_word": 10, "renamed": 10, "deleted": 10, "added": 10}))
}

#[derive(Serialize)]
struct SearchStats {
    vectors: usize,
    load_vectors_ms: f64,
    vectors_mib: f64,
    query_embed_ms: f64,
    scan_ms: f64,
    fetch_top10_ms: f64,
    fts_ms: f64,
    mem_after_load: sys::Mem,
}

fn search(db: &Connection, e: &mut Embedder, spec: &Spec, fmt: Format) -> Result<SearchStats> {
    let t = Instant::now();
    let mut ids = Vec::new();
    let mut f32s: Vec<f32> = Vec::new();
    let mut i8s: Vec<i8> = Vec::new();
    let mut scales: Vec<f32> = Vec::new();
    {
        let mut q = db.prepare("SELECT id, emb FROM chunks")?;
        let mut rows = q.query([])?;
        while let Some(r) = rows.next()? {
            ids.push(r.get::<_, i64>(0)?);
            let b = r.get_ref(1)?.as_blob()?;
            match fmt {
                Format::F32 => f32s.extend(b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap()))),
                Format::I8 => {
                    scales.push(f32::from_le_bytes(b[..4].try_into().unwrap()));
                    i8s.extend(b[4..].iter().map(|&x| x as i8));
                }
            }
        }
    }
    let load_vectors_ms = t.elapsed().as_secs_f64() * 1e3;
    let dim = e.dim;
    let vectors_mib = (f32s.len() * 4 + i8s.len() + scales.len() * 4) as f64 / (1024.0 * 1024.0);
    let mem_after_load = sys::mem();
    let (mut te, mut ts, mut tf, mut tx) = (0.0, 0.0, 0.0, 0.0);
    let queries = crate::bench::QUERIES;
    let rounds = 5;
    for _ in 0..rounds {
        for qt in queries {
            let t = Instant::now();
            let qv = e.embed_texts(&[spec.query_text(qt)], 1)?.remove(0);
            te += t.elapsed().as_secs_f64();
            let t = Instant::now();
            let mut scored: Vec<(f32, usize)> = match fmt {
                Format::F32 => (0..ids.len()).map(|i| (embed::dot(&qv, &f32s[i * dim..(i + 1) * dim]), i)).collect(),
                Format::I8 => {
                    let (qq, _) = quantize_i8(&qv);
                    (0..ids.len()).map(|i| (dot_i8(&qq, &i8s[i * dim..(i + 1) * dim]) as f32 * scales[i], i)).collect()
                }
            };
            let k = 10.min(scored.len());
            scored.select_nth_unstable_by(k - 1, |a, b| b.0.total_cmp(&a.0));
            scored.truncate(k);
            scored.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
            ts += t.elapsed().as_secs_f64();
            let t = Instant::now();
            let mut q = db.prepare("SELECT c.text, c.heading, f.path FROM chunks c JOIN files f ON f.id = c.file_id WHERE c.id = ?1")?;
            for (_, i) in &scored {
                let _: (String, String, String) = q.query_row([ids[*i]], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
            }
            tf += t.elapsed().as_secs_f64();
            let t = Instant::now();
            let has_fts: bool = db.query_row("SELECT count(*) FROM sqlite_master WHERE name='chunks_fts'", [], |r| r.get::<_, i64>(0))? > 0;
            if has_fts {
                let mut q = db.prepare("SELECT rowid FROM chunks_fts WHERE chunks_fts MATCH ?1 ORDER BY bm25(chunks_fts) LIMIT 50")?;
                let _: Vec<i64> = q.query_map([crate::eval::fts_query(qt)], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
            }
            tx += t.elapsed().as_secs_f64();
        }
    }
    let n = (rounds * queries.len()) as f64;
    Ok(SearchStats {
        vectors: ids.len(),
        load_vectors_ms,
        vectors_mib,
        query_embed_ms: te / n * 1e3,
        scan_ms: ts / n * 1e3,
        fetch_top10_ms: tf / n * 1e3,
        fts_ms: tx / n * 1e3,
        mem_after_load,
    })
}

#[derive(Serialize)]
struct IndexReport {
    model: &'static str,
    threads: usize,
    batch: usize,
    eco: bool,
    format: Format,
    params: Params,
    vault_files: usize,
    vault_mib: f64,
    mem_after_load: sys::Mem,
    build: SyncStats,
    /// Share of all cores busy with other processes while building.
    build_foreign_load: f64,
    db_mib_f32_fts: f64,
    db_mib_f32: f64,
    db_mib_i8_fts: f64,
    db_mib_i8: f64,
    sync_noop: SyncStats,
    mutations: serde_json::Value,
    sync_after_edits: SyncStats,
    search: SearchStats,
}

pub fn run(args: &crate::Args) -> Result<()> {
    let spec = embed::spec(args.str_or("model", "granite-97m-r2"))?;
    let threads: usize = args.num("threads", 4)?;
    let batch: usize = args.num("batch", 1)?;
    let fmt = match args.str_or("format", "i8") {
        "f32" => Format::F32,
        _ => Format::I8,
    };
    let params = Params {
        max_tokens: args.num("max", 256)?,
        overlap_sentences: args.num("overlap", 0)?,
        header: args.num::<u8>("header", 1)? == 1,
        min_tokens: 48,
    };
    let src = args.testdata().join(args.str_or("vault", "vault"));
    anyhow::ensure!(src.exists(), "run `vault` first");
    let work_dir = args.out().join("index");
    let vault = work_dir.join("vault-work");
    copy_dir(&src, &vault)?;
    let mut files = Vec::new();
    walk(&vault, &mut files)?;
    let vault_mib = files.iter().map(|f| file_size(f)).sum::<u64>() as f64 / (1024.0 * 1024.0);

    let env = embed::ort_env(&args.ort())?;
    let mut e = Embedder::load(&env, &args.models(), spec, RunOpts { threads, arena: true })?;
    let mem_after_load = sys::mem();
    let db_path = work_dir.join(format!("{}-{:?}.db", spec.name, fmt).to_lowercase());
    for ext in ["", "-wal", "-shm"] {
        let _ = std::fs::remove_file(format!("{}{ext}", db_path.display()));
    }
    let db = open(&db_path, true)?;
    db.execute("INSERT OR REPLACE INTO meta(key, value) VALUES ('model', ?1), ('format', ?2), ('params', ?3)",
        params![spec.name, format!("{fmt:?}"), serde_json::to_string(&params)?])?;
    let mut idx = Index { db, spec, params, fmt, e: &mut e, batch };

    eprintln!("build: {} files, {vault_mib:.1} MiB", files.len());
    let probe = sys::LoadProbe::start();
    let build = idx.sync(&vault).context("build")?;
    let build_foreign_load = probe.foreign();
    eprintln!("build: {build:?}");
    let db_main = compact_size(&idx.db, &db_path)? as f64 / 1048576.0;

    // Size variants of the same content.
    let (db_f32_fts, db_f32, db_i8_fts, db_i8) = {
        let variant = |name: &str, sql: &str| -> Result<f64> {
            let p = work_dir.join(name);
            let _ = std::fs::remove_file(&p);
            idx.db.execute("VACUUM INTO ?1", [p.to_string_lossy()])?;
            let c = Connection::open(&p)?;
            c.execute_batch(sql)?;
            let s = compact_size(&c, &p)? as f64 / 1048576.0;
            drop(c);
            let _ = std::fs::remove_file(&p);
            Ok(s)
        };
        let drop_fts = "DROP TRIGGER chunks_ai; DROP TRIGGER chunks_ad; DROP TABLE chunks_fts;";
        // int8 payload is 4 + dim bytes; f32 is 4 * dim. zeroblob keeps sizes exact.
        let dim = idx.e.dim;
        let to_i8 = format!("UPDATE chunks SET emb = zeroblob({});", 4 + dim);
        let to_f32 = format!("UPDATE chunks SET emb = zeroblob({});", 4 * dim);
        (
            variant("v1.db", &to_f32)?,
            variant("v2.db", &format!("{drop_fts}{to_f32}"))?,
            variant("v3.db", &to_i8)?,
            variant("v4.db", &format!("{drop_fts}{to_i8}"))?,
        )
    };
    eprintln!("db: {db_main:.1} MiB as built; f32+fts {db_f32_fts:.1}, f32 {db_f32:.1}, i8+fts {db_i8_fts:.1}, i8 {db_i8:.1}");

    let sync_noop = idx.sync(&vault)?;
    eprintln!("noop sync: {:.3} s", sync_noop.secs_total);
    let mutations = mutate(&vault)?;
    let sync_after_edits = idx.sync(&vault)?;
    eprintln!("sync after edits: {sync_after_edits:?}");
    let search = search(&idx.db, idx.e, spec, fmt)?;
    eprintln!(
        "search: {} vectors, load {:.0} ms ({:.1} MiB), query embed {:.1} ms, scan {:.2} ms, fetch {:.2} ms, fts {:.2} ms",
        search.vectors, search.load_vectors_ms, search.vectors_mib, search.query_embed_ms, search.scan_ms, search.fetch_top10_ms, search.fts_ms
    );
    let report = IndexReport {
        model: spec.name,
        threads,
        batch,
        eco: args.get("eco") == Some("1"),
        format: fmt,
        params,
        vault_files: files.len(),
        vault_mib,
        mem_after_load,
        build,
        build_foreign_load,
        db_mib_f32_fts: db_f32_fts,
        db_mib_f32: db_f32,
        db_mib_i8_fts: db_i8_fts,
        db_mib_i8: db_i8,
        sync_noop,
        mutations,
        sync_after_edits,
        search,
    };
    let name = format!("{}-t{threads}-b{batch}{}", spec.name, if report.eco { "-eco" } else { "" });
    crate::write_json(&args.out().join("index").join(format!("{name}.json")), &report)?;
    Ok(())
}
