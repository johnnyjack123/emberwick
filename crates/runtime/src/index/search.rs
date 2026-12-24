//! Searching an index: by meaning (all vectors in RAM, brute force over int8), by
//! keyword (FTS5, BM25) or both (reciprocal rank fusion).
//!
//! The prototype measured brute force at a few milliseconds for 100,000 chunks,
//! so there is no ANN index. Hybrid helps questions in the language of the notes
//! and hurts across languages, which is why meaning alone is the default.

use std::collections::{HashMap, HashSet};

use rusqlite::params;

use super::db::{self, Db};
use crate::vector;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Semantic,
    Hybrid,
    Keyword,
}

impl Mode {
    pub fn parse(s: &str) -> Option<Mode> {
        match s {
            "semantic" => Some(Mode::Semantic),
            "hybrid" => Some(Mode::Hybrid),
            "keyword" => Some(Mode::Keyword),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Semantic => "semantic",
            Mode::Hybrid => "hybrid",
            Mode::Keyword => "keyword",
        }
    }

    pub fn needs_model(self) -> bool {
        self != Mode::Keyword
    }
}

/// Reciprocal rank fusion constant, as in the prototype.
const RRF_K: f32 = 60.0;
/// Weight of the keyword ranking in hybrid mode (the prototype found 0.25–0.5 best
/// for questions in the notes' language).
const BM25_WEIGHT: f32 = 0.5;
/// Candidates each ranking contributes before notes are grouped.
const CANDIDATES: usize = 200;
const SNIPPET_CHARS: usize = 280;

/// The vectors of one index, as the search keeps them in memory.
pub struct Vectors {
    pub model: String,
    pub dim: usize,
    chunk_ids: Vec<i64>,
    file_ids: Vec<i64>,
    data: Vec<i8>,
    scales: Vec<f32>,
}

impl Vectors {
    /// The vectors of `model`; none if the index holds another model's.
    pub fn load(db: &Db, model: &str, dim: usize) -> Result<Vectors, String> {
        Self::load_from(db, db::key::MODEL, "SELECT id, file_id, emb FROM chunks WHERE emb IS NOT NULL", model, dim)
    }

    /// The photo vectors of `model` (photo ids in place of chunk and file ids).
    pub fn load_photos(db: &Db, model: &str, dim: usize) -> Result<Vectors, String> {
        Self::load_from(db, db::key::PHOTO_MODEL, "SELECT id, id, emb FROM photos WHERE emb IS NOT NULL", model, dim)
    }

    fn load_from(db: &Db, meta_key: &str, select: &str, model: &str, dim: usize) -> Result<Vectors, String> {
        let mut v = Vectors {
            model: model.to_string(),
            dim,
            chunk_ids: Vec::new(),
            file_ids: Vec::new(),
            data: Vec::new(),
            scales: Vec::new(),
        };
        if db.meta(meta_key)?.as_deref() != Some(model) {
            return Ok(v);
        }
        let mut q = db.conn.prepare(select).map_err(|e| e.to_string())?;
        let mut rows = q.query([]).map_err(|e| e.to_string())?;
        while let Some(r) = rows.next().map_err(|e| e.to_string())? {
            let blob = r.get_ref(2).and_then(|b| b.as_blob().map_err(Into::into));
            let Ok(blob) = blob else {
                continue;
            };
            let Some((scale, q)) = vector::from_blob(blob, dim) else {
                continue;
            };
            v.chunk_ids.push(r.get(0).map_err(|e| e.to_string())?);
            v.file_ids.push(r.get(1).map_err(|e| e.to_string())?);
            v.scales.push(scale);
            v.data.extend(q);
        }
        Ok(v)
    }

    pub fn len(&self) -> usize {
        self.chunk_ids.len()
    }

    pub fn bytes(&self) -> usize {
        self.data.len() + self.scales.len() * 4 + self.chunk_ids.len() * 16
    }

    /// The best `k` chunks by cosine similarity, among `allowed` files if given.
    pub fn top(&self, query: &[f32], allowed: Option<&HashSet<i64>>, k: usize) -> Vec<(i64, f32)> {
        if query.len() != self.dim || self.chunk_ids.is_empty() || k == 0 {
            return Vec::new();
        }
        let (q, qscale) = vector::quantize(query);
        let mut scored: Vec<(f32, usize)> = (0..self.chunk_ids.len())
            .filter(|&i| allowed.is_none_or(|a| a.contains(&self.file_ids[i])))
            .map(|i| {
                let row = &self.data[i * self.dim..(i + 1) * self.dim];
                (vector::dot_i8(&q, row) as f32 * qscale * self.scales[i], i)
            })
            .collect();
        let k = k.min(scored.len());
        if k == 0 {
            return Vec::new();
        }
        scored.select_nth_unstable_by(k - 1, |a, b| b.0.total_cmp(&a.0));
        scored.truncate(k);
        scored.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
        scored.into_iter().map(|(s, i)| (self.chunk_ids[i], s)).collect()
    }
}

/// Restricts a search to part of an index.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    /// Relative folder inside the index (`Projekte/2026`), `/`-separated.
    pub path_prefix: Option<String>,
    /// File kind; only `note` lives in `files` (photos have tables of their own).
    pub kind: Option<String>,
}

impl Filter {
    fn is_empty(&self) -> bool {
        self.path_prefix.is_none() && self.kind.is_none()
    }
}

/// The files a filter lets through; `None` means all.
pub fn allowed_files(db: &Db, f: &Filter) -> Result<Option<HashSet<i64>>, String> {
    if f.is_empty() {
        return Ok(None);
    }
    let prefix = f
        .path_prefix
        .as_deref()
        .map(|p| p.trim_matches('/').to_lowercase())
        .unwrap_or_default();
    let mut q = db
        .conn
        .prepare("SELECT id, path, kind FROM files")
        .map_err(|e| e.to_string())?;
    let rows = q
        .query_map([], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?))
        })
        .map_err(|e| e.to_string())?;
    let mut out = HashSet::new();
    for row in rows {
        let (id, path, kind) = row.map_err(|e| e.to_string())?;
        let path = path.to_lowercase();
        let in_folder = prefix.is_empty()
            || path
                .strip_prefix(&prefix)
                .is_some_and(|rest| rest.starts_with('/'));
        if in_folder && f.kind.as_deref().is_none_or(|k| k == kind) {
            out.insert(id);
        }
    }
    Ok(Some(out))
}

/// FTS5 query from free text: every word of two or more characters, any of them.
pub fn fts_query(text: &str) -> String {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .take(32)
        .map(|w| format!("\"{}\"", w.to_lowercase()))
        .collect();
    words.join(" OR ")
}

/// Chunks by BM25 (higher is better), among `allowed` files if given.
pub fn keyword(db: &Db, query: &str, allowed: Option<&HashSet<i64>>, k: usize) -> Result<Vec<(i64, f32)>, String> {
    let m = fts_query(query);
    if m.is_empty() {
        return Ok(Vec::new());
    }
    let mut q = db
        .conn
        .prepare(
            "SELECT f.rowid, bm25(chunks_fts), c.file_id FROM chunks_fts f \
             JOIN chunks c ON c.id = f.rowid WHERE chunks_fts MATCH ?1 \
             ORDER BY bm25(chunks_fts) LIMIT ?2",
        )
        .map_err(|e| e.to_string())?;
    // More than needed, so a filter still leaves enough.
    let limit = if allowed.is_some() { k * 10 } else { k };
    let rows = q
        .query_map(params![m, limit as i64], |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, f64>(1)?, r.get::<_, i64>(2)?))
        })
        .map_err(|e| e.to_string())?;
    let mut out = Vec::new();
    for row in rows {
        let (id, bm25, file) = row.map_err(|e| e.to_string())?;
        if allowed.is_none_or(|a| a.contains(&file)) {
            // SQLite's bm25 is negative; larger magnitude is better.
            out.push((id, -bm25 as f32));
        }
        if out.len() == k {
            break;
        }
    }
    Ok(out)
}

/// Reciprocal rank fusion of a dense and a keyword ranking.
pub fn fuse(dense: &[(i64, f32)], lexical: &[(i64, f32)]) -> Vec<(i64, f32)> {
    let mut scores: HashMap<i64, f32> = HashMap::new();
    for (r, (id, _)) in dense.iter().enumerate() {
        *scores.entry(*id).or_default() += 1.0 / (RRF_K + r as f32 + 1.0);
    }
    for (r, (id, _)) in lexical.iter().enumerate() {
        *scores.entry(*id).or_default() += BM25_WEIGHT / (RRF_K + r as f32 + 1.0);
    }
    let mut out: Vec<(i64, f32)> = scores.into_iter().collect();
    out.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
    out
}

/// One result.
#[derive(Clone, Debug)]
pub struct Hit {
    pub score: f32,
    /// Relative to the indexed folder, `/`-separated.
    pub rel: String,
    pub title: String,
    pub heading: String,
    pub line: i64,
    pub snippet: String,
}

/// Turns ranked chunks into results: with `per_note`, only the best chunk of each
/// note; at most `k`.
pub fn hits(db: &Db, ranked: &[(i64, f32)], query: &str, per_note: bool, k: usize) -> Result<Vec<Hit>, String> {
    let mut q = db
        .conn
        .prepare(
            "SELECT c.file_id, c.heading, c.line, c.text, f.path, f.title FROM chunks c \
             JOIN files f ON f.id = c.file_id WHERE c.id = ?1",
        )
        .map_err(|e| e.to_string())?;
    let words: Vec<String> = query
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .map(str::to_lowercase)
        .collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for &(id, score) in ranked {
        if out.len() >= k {
            break;
        }
        let row = q.query_row([id], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
            ))
        });
        // A chunk deleted by a sync since the vectors were loaded.
        let Ok((file, heading, line, text, rel, title)) = row else {
            continue;
        };
        if per_note && !seen.insert(file) {
            continue;
        }
        out.push(Hit {
            score,
            snippet: snippet(&text, &heading, &words),
            rel,
            title,
            heading,
            line,
        });
    }
    Ok(out)
}

/// The chunk text without its heading line, around the first query word if one occurs.
pub fn snippet(text: &str, heading: &str, words: &[String]) -> String {
    let body = match text.split_once('\n') {
        Some((first, rest)) if !heading.is_empty() && first == heading => rest,
        _ => text,
    };
    let body: String = body.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = body.chars().collect();
    if chars.len() <= SNIPPET_CHARS {
        return body;
    }
    let lower = body.to_lowercase();
    let start = words
        .iter()
        .filter_map(|w| lower.find(w.as_str()))
        .min()
        .map_or(0, |byte| lower[..byte].chars().count().saturating_sub(SNIPPET_CHARS / 4));
    let end = (start + SNIPPET_CHARS).min(chars.len());
    let start = end.saturating_sub(SNIPPET_CHARS);
    let mut s: String = chars[start..end].iter().collect();
    if start > 0 {
        s.insert(0, '…');
    }
    if end < chars.len() {
        s.push('…');
    }
    s
}

/// How many candidates to rank before grouping by note.
pub fn candidates(k: usize, per_note: bool) -> usize {
    if per_note { (k * 8).max(CANDIDATES) } else { k }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::embed::{self, Embedder};
    use crate::index::chunk::{self, Chunk, NoteMeta};
    use crate::index::sync::tests::{FakeModel, bag_of_words, sync, vault, write};
    use crate::index::sync::{self, Model};
    use crate::power::tests::FakePower;
    use emberwick_core::files::TestDir;

    fn search(db: &Db, v: &Vectors, q: &[f32], filter: &Filter, k: usize) -> Vec<Hit> {
        let allowed = allowed_files(db, filter).unwrap();
        let dense = v.top(q, allowed.as_ref(), candidates(k, true));
        hits(db, &dense, "", true, k).unwrap()
    }

    #[test]
    fn meaning_keywords_and_filters_find_the_right_note() {
        let dir = TestDir::new("search-vault");
        let data = TestDir::new("search-db");
        vault(&dir);
        write(&dir, "Rezepte/Suppe.md", "# Suppe\n\nKürbis, Ingwer und Kokosmilch eine halbe Stunde köcheln.\n");
        let mut db = Db::open(&db::db_path(data.path(), "t")).unwrap();
        sync(&mut db, dir.path(), Some(&mut FakeModel::default()), &FakePower::new(true));

        let v = Vectors::load(&db, "fake@0", 64).unwrap();
        assert_eq!(v.len() as u64, db.counts().unwrap().chunks);
        assert!(v.bytes() > 0);
        let q = bag_of_words("Sauerteig backen Grad");
        let found = search(&db, &v, &q, &Filter::default(), 3);
        assert_eq!(found[0].rel, "Rezepte/Brot.md");
        assert_eq!(found[0].title, "Brot");
        assert!(found[0].score > found[1].score);
        assert!(found.windows(2).all(|w| w[0].rel != w[1].rel), "one hit per note");

        // A folder filter keeps the rest out, also when it fits better.
        let only = Filter {
            path_prefix: Some("REZEPTE/".into()),
            kind: Some("note".into()),
        };
        let q = bag_of_words("Fjorde Fähren Mitternachtssonne");
        let found = search(&db, &v, &q, &only, 5);
        assert!(!found.is_empty() && found.iter().all(|h| h.rel.starts_with("Rezepte/")));
        let none = Filter {
            path_prefix: Some("Rezep".into()),
            kind: None,
        };
        assert!(allowed_files(&db, &none).unwrap().unwrap().is_empty(), "prefixes are folders");

        // Keywords: diacritics folded, heading and snippet with the hit.
        let lexical = keyword(&db, "fahren", None, 5).unwrap();
        let found = hits(&db, &lexical, "fahren", true, 5).unwrap();
        assert_eq!(found[0].rel, "Reisen.md");
        assert_eq!(found[0].heading, "Reisen › Norwegen", "the H1 differs from the title");
        assert!(found[0].snippet.contains("Fähren"), "{}", found[0].snippet);
        assert!(keyword(&db, "\"*)(", None, 5).unwrap().is_empty(), "no FTS syntax from users");

        // Hybrid lifts what both rankings agree on.
        let dense = v.top(&bag_of_words("Brot backen"), None, 50);
        let lexical = keyword(&db, "Brot backen", None, 50).unwrap();
        let fused = fuse(&dense, &lexical);
        let top = hits(&db, &fused, "Brot backen", true, 1).unwrap();
        assert_eq!(top[0].rel, "Rezepte/Brot.md");

        // Vectors of another model are not mixed in.
        assert_eq!(Vectors::load(&db, "anderes@1", 64).unwrap().len(), 0);
    }

    /// The runtime's embedder as the sync's model.
    struct Real(Embedder);

    impl Model for Real {
        fn id(&self) -> String {
            self.0.spec.model_id()
        }
        fn chunk(&mut self, title: &str, text: &str, markdown: bool) -> Result<(NoteMeta, Vec<Chunk>), String> {
            Ok(chunk::chunk_note(title, text, markdown, &chunk::PARAMS, &self.0.tok))
        }
        fn doc_text(&self, title: &str, text: &str) -> String {
            self.0.spec.doc_text(title, text)
        }
        fn embed(&mut self, doc_text: &str) -> Result<Vec<f32>, String> {
            self.0.embed(doc_text).map(|(v, _)| v).map_err(|e| e.message)
        }
    }

    fn ranks_notes_by_meaning(spec: &'static embed::Spec) {
        let Some(e) = embed::tests::embedder(spec) else {
            eprintln!("{} fehlt; übersprungen", spec.name);
            return;
        };
        let dir = TestDir::new("search-real");
        let data = TestDir::new("search-real-db");
        vault(&dir);
        write(&dir, "Rezepte/Suppe.md", "# Suppe\n\nKürbis, Ingwer und Kokosmilch eine halbe Stunde köcheln.\n");
        write(&dir, "Arbeit/Meeting.md", "# Projekt Alpha\n\n## Termine\n\nDas Kickoff mit dem Kunden ist am Montag um neun.\n");
        let mut db = Db::open(&db::db_path(data.path(), "t")).unwrap();
        let mut model = Real(e);
        let r = sync::tests::sync(&mut db, dir.path(), Some(&mut model), &FakePower::new(true));
        assert!(r.complete, "{r:?}");
        let v = Vectors::load(&db, &model.id(), spec.dim).unwrap();
        for (query, want) in [
            ("Wie backe ich Brot?", "Rezepte/Brot.md"),
            ("vacation in Scandinavia", "Reisen.md"),
            ("Wann ist das Treffen mit dem Kunden?", "Arbeit/Meeting.md"),
            ("warmes Essen mit Gemüse", "Rezepte/Suppe.md"),
        ] {
            let q = model.0.embed(&spec.query_text(query)).unwrap().0;
            let found = search(&db, &v, &q, &Filter::default(), 3);
            assert_eq!(found[0].rel, want, "{}: „{query}“ → {found:?}", spec.name);
        }
    }

    #[test]
    fn gemma_ranks_notes_by_meaning() {
        ranks_notes_by_meaning(&embed::GEMMA);
    }

    #[test]
    fn e5_ranks_notes_by_meaning() {
        ranks_notes_by_meaning(&embed::E5);
    }
}
