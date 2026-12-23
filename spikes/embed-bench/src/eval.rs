//! Retrieval quality: embeddings of the test corpora, recall@k / MRR@10,
//! vector formats (int8, binary, shorter vectors) and BM25 hybrid search.

use std::collections::HashMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::data::{self, Doc, Query};
use crate::embed::{self, Embedder, RunOpts, Spec};
use crate::sys;

pub struct Set {
    pub name: &'static str,
    pub queries: &'static str,
    pub corpus: &'static str,
}

pub const SETS: &[Set] = &[
    Set { name: "GermanQuAD", queries: "q_gq", corpus: "corpus_de" },
    Set { name: "XQuAD-de", queries: "q_xq_de", corpus: "corpus_de" },
    Set { name: "XQuAD-en", queries: "q_xq_en", corpus: "corpus_en" },
    Set { name: "XQuAD en->de", queries: "q_xq_en2de", corpus: "corpus_de" },
];

#[derive(Serialize, Clone, Copy, Default, Debug)]
pub struct Metrics {
    pub r1: f64,
    pub r5: f64,
    pub r10: f64,
    pub mrr10: f64,
    pub ndcg10: f64,
}

impl Metrics {
    /// `ranks` are 0-based ranks of the (single) relevant document.
    pub fn from_ranks(ranks: &[usize]) -> Self {
        let n = ranks.len().max(1) as f64;
        let frac = |k: usize| ranks.iter().filter(|&&r| r < k).count() as f64 / n;
        Self {
            r1: frac(1),
            r5: frac(5),
            r10: frac(10),
            mrr10: ranks.iter().filter(|&&r| r < 10).map(|&r| 1.0 / (r + 1) as f64).sum::<f64>() / n,
            ndcg10: ranks.iter().filter(|&&r| r < 10).map(|&r| 1.0 / ((r + 2) as f64).log2()).sum::<f64>() / n,
        }
    }

    pub fn short(&self) -> String {
        format!("R@1 {:.3} R@5 {:.3} R@10 {:.3} MRR@10 {:.3}", self.r1, self.r5, self.r10, self.mrr10)
    }
}

pub struct Matrix {
    pub n: usize,
    pub dim: usize,
    pub data: Vec<f32>,
}

impl Matrix {
    pub fn row(&self, i: usize) -> &[f32] {
        &self.data[i * self.dim..(i + 1) * self.dim]
    }

    pub fn from_rows(rows: Vec<Vec<f32>>) -> Self {
        let dim = rows.first().map_or(0, Vec::len);
        Self { n: rows.len(), dim, data: rows.into_iter().flatten().collect() }
    }

    fn save(&self, path: &Path) -> Result<()> {
        std::fs::create_dir_all(path.parent().unwrap())?;
        let mut f = std::io::BufWriter::new(std::fs::File::create(path)?);
        f.write_all(&(self.n as u32).to_le_bytes())?;
        f.write_all(&(self.dim as u32).to_le_bytes())?;
        for v in &self.data {
            f.write_all(&v.to_le_bytes())?;
        }
        Ok(())
    }

    pub fn load(path: &Path) -> Result<Self> {
        let mut bytes = Vec::new();
        std::fs::File::open(path).with_context(|| path.display().to_string())?.read_to_end(&mut bytes)?;
        let n = u32::from_le_bytes(bytes[0..4].try_into()?) as usize;
        let dim = u32::from_le_bytes(bytes[4..8].try_into()?) as usize;
        let data = bytes[8..].chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
        Ok(Self { n, dim, data })
    }

    /// First `dim` components, re-normalised (Matryoshka truncation).
    pub fn truncate(&self, dim: usize) -> Self {
        let mut data = Vec::with_capacity(self.n * dim);
        for i in 0..self.n {
            let mut v = self.row(i)[..dim].to_vec();
            embed::normalize(&mut v);
            data.extend(v);
        }
        Self { n: self.n, dim, data }
    }
}

/// Ranks of the relevant doc for every query, by any score function.
pub fn ranks_by(queries: &[Query], ids: &HashMap<String, usize>, n_docs: usize, score: impl Fn(usize, &mut Vec<f32>) + Sync) -> Vec<usize> {
    let threads = std::thread::available_parallelism().map_or(4, |n| n.get()).min(8);
    let per = queries.len().div_ceil(threads);
    let mut out = vec![0usize; queries.len()];
    std::thread::scope(|s| {
        for (t, slot) in out.chunks_mut(per).enumerate() {
            let score = &score;
            s.spawn(move || {
                let mut scores = vec![0f32; n_docs];
                for (k, r) in slot.iter_mut().enumerate() {
                    let qi = t * per + k;
                    score(qi, &mut scores);
                    let pos: Vec<usize> = queries[qi].pos.iter().filter_map(|p| ids.get(p).copied()).collect();
                    let best = pos.iter().map(|&p| scores[p]).fold(f32::NEG_INFINITY, f32::max);
                    // Ties count against the relevant doc (pessimistic).
                    *r = scores.iter().enumerate().filter(|(i, s)| **s >= best && !pos.contains(i)).count();
                }
            });
        }
    });
    out
}

fn emb_dir(args: &crate::Args, spec: &Spec) -> PathBuf {
    args.out().join("emb").join(spec.name)
}

#[derive(Serialize)]
struct CorpusStats {
    corpus: String,
    docs: usize,
    truncated: usize,
    avg_tokens: f64,
    secs: f64,
    docs_per_sec: f64,
}

#[derive(Serialize)]
struct EvalResult {
    model: &'static str,
    threads: usize,
    dim: usize,
    corpora: Vec<CorpusStats>,
    sets: Vec<(String, usize, Metrics)>,
    peak_private: f64,
    peak_ws: f64,
}

pub fn run(args: &crate::Args) -> Result<()> {
    let spec = embed::spec(args.str_or("model", "e5-small"))?;
    let threads: usize = args.num("threads", 8)?;
    let td = args.testdata();
    let env = embed::ort_env(&args.ort())?;
    let mut e = Embedder::load(&env, &args.models(), spec, RunOpts { threads, arena: true })?;
    let dir = emb_dir(args, spec);
    let mut corpora = Vec::new();
    for corpus in ["corpus_de", "corpus_en"] {
        let path = dir.join(format!("{corpus}.f32"));
        if path.exists() {
            continue;
        }
        let docs: Vec<Doc> = data::jsonl(&td.join(format!("{corpus}.jsonl")))?;
        let texts: Vec<String> = docs.iter().map(|d| spec.doc_text(&d.title, &d.text)).collect();
        let seqs = e.tok.encode_batch(&texts)?;
        let truncated = seqs.iter().filter(|s| s.len() >= spec.max_len).count();
        let avg_tokens = seqs.iter().map(Vec::len).sum::<usize>() as f64 / seqs.len() as f64;
        let t = Instant::now();
        let mut last = 0;
        let rows = e.embed_many(&seqs, 8, 4096, |done| {
            if done - last >= 500 {
                last = done;
                eprintln!("  {corpus}: {done}/{} ({:.0} s)", seqs.len(), t.elapsed().as_secs_f64());
            }
        })?;
        let secs = t.elapsed().as_secs_f64();
        Matrix::from_rows(rows).save(&path)?;
        eprintln!("{} {corpus}: {} docs in {secs:.0} s ({:.1}/s), {truncated} truncated", spec.name, docs.len(), docs.len() as f64 / secs);
        corpora.push(CorpusStats { corpus: corpus.into(), docs: docs.len(), truncated, avg_tokens, secs, docs_per_sec: docs.len() as f64 / secs });
    }
    for qset in ["q_gq", "q_xq_de", "q_xq_en", "q_xq_en2de"] {
        let path = dir.join(format!("{qset}.f32"));
        if path.exists() {
            continue;
        }
        let qs: Vec<Query> = data::jsonl(&td.join(format!("{qset}.jsonl")))?;
        let texts: Vec<String> = qs.iter().map(|q| spec.query_text(&q.text)).collect();
        Matrix::from_rows(e.embed_texts(&texts, 32)?).save(&path)?;
    }
    let sets = score_sets(args, spec, |q, c| Ok(ranks_dense(q, c)))?;
    let m = sys::mem();
    let res = EvalResult { model: spec.name, threads, dim: e.dim, corpora, sets, peak_private: m.peak_private, peak_ws: m.peak_ws };
    let path = args.out().join("eval").join(format!("{}.json", spec.name));
    // Keep corpus stats from an earlier run when embeddings were cached.
    if res.corpora.is_empty() && path.exists() {
        let mut old: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path)?)?;
        old["sets"] = serde_json::to_value(&res.sets)?;
        crate::write_json(&path, &old)?;
    } else {
        crate::write_json(&path, &res)?;
    }
    Ok(())
}

pub fn ranks_dense(q: &MatrixQ, c: &Matrix) -> Vec<usize> {
    ranks_by(q.queries, q.ids, c.n, |qi, scores| {
        let qv = q.m.row(qi);
        for (d, s) in scores.iter_mut().enumerate() {
            *s = embed::dot(qv, c.row(d));
        }
    })
}

pub struct MatrixQ<'a> {
    pub m: &'a Matrix,
    pub queries: &'a [Query],
    pub ids: &'a HashMap<String, usize>,
    pub docs: &'a [Doc],
}

/// Loads cached embeddings for every set and scores them with `rank`.
pub fn score_sets(
    args: &crate::Args,
    spec: &Spec,
    rank: impl Fn(&MatrixQ, &Matrix) -> Result<Vec<usize>>,
) -> Result<Vec<(String, usize, Metrics)>> {
    let td = args.testdata();
    let dir = emb_dir(args, spec);
    let mut out = Vec::new();
    let mut cache: HashMap<&str, (Vec<Doc>, HashMap<String, usize>, Matrix)> = HashMap::new();
    for set in SETS {
        if !cache.contains_key(set.corpus) {
            let docs: Vec<Doc> = data::jsonl(&td.join(format!("{}.jsonl", set.corpus)))?;
            let ids = docs.iter().enumerate().map(|(i, d)| (d.id.clone(), i)).collect();
            let m = Matrix::load(&dir.join(format!("{}.f32", set.corpus)))?;
            cache.insert(set.corpus, (docs, ids, m));
        }
        let (docs, ids, cm) = &cache[set.corpus];
        let qs: Vec<Query> = data::jsonl(&td.join(format!("{}.jsonl", set.queries)))?;
        let qm = Matrix::load(&dir.join(format!("{}.f32", set.queries)))?;
        let mq = MatrixQ { m: &qm, queries: &qs, ids, docs };
        let ranks = rank(&mq, cm)?;
        let m = Metrics::from_ranks(&ranks);
        eprintln!("{:22} {:14} n={:4} {}", spec.name, set.name, qs.len(), m.short());
        out.push((set.name.to_string(), qs.len(), m));
    }
    Ok(out)
}

// ---------------------------------------------------------------------------
// Vector formats
// ---------------------------------------------------------------------------

/// Per-vector symmetric int8: v ≈ scale * q.
pub fn quantize_i8(v: &[f32]) -> (Vec<i8>, f32) {
    let max = v.iter().fold(0f32, |m, x| m.max(x.abs())).max(1e-12);
    let scale = max / 127.0;
    (v.iter().map(|x| (x / scale).round().clamp(-127.0, 127.0) as i8).collect(), scale)
}

pub fn dot_i8(a: &[i8], b: &[i8]) -> i32 {
    #[cfg(target_arch = "aarch64")]
    if std::arch::is_aarch64_feature_detected!("dotprod") {
        // SAFETY: the CPU supports the feature checked above.
        return unsafe { dot_i8_dotprod(a, b) };
    }
    dot_i8_portable(a, b)
}

// Slicing each 16-byte block first removes the per-element bounds checks,
// which is what lets LLVM vectorise the widening multiply-add.
#[inline(always)]
fn dot_i8_portable(a: &[i8], b: &[i8]) -> i32 {
    let mut acc = [0i32; 16];
    let chunks = a.len() / 16;
    for c in 0..chunks {
        let (x, y) = (&a[c * 16..c * 16 + 16], &b[c * 16..c * 16 + 16]);
        for k in 0..16 {
            acc[k] += x[k] as i32 * y[k] as i32;
        }
    }
    let mut s: i32 = acc.iter().sum();
    for k in chunks * 16..a.len() {
        s += a[k] as i32 * b[k] as i32;
    }
    s
}

/// Same loop compiled with the Armv8.4 dot-product instructions (SDOT) available.
#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "dotprod")]
unsafe fn dot_i8_dotprod(a: &[i8], b: &[i8]) -> i32 {
    dot_i8_portable(a, b)
}

pub fn mean_vector(c: &Matrix) -> Vec<f32> {
    let mut m = vec![0f32; c.dim];
    for i in 0..c.n {
        for (a, v) in m.iter_mut().zip(c.row(i)) {
            *a += v;
        }
    }
    m.iter_mut().for_each(|a| *a /= c.n.max(1) as f32);
    m
}

fn centered(v: &[f32], mean: &[f32]) -> Vec<f32> {
    v.iter().zip(mean).map(|(a, b)| a - b).collect()
}

pub fn to_bits(v: &[f32]) -> Vec<u64> {
    let mut out = vec![0u64; v.len().div_ceil(64)];
    for (i, x) in v.iter().enumerate() {
        if *x > 0.0 {
            out[i / 64] |= 1 << (i % 64);
        }
    }
    out
}

pub fn hamming(a: &[u64], b: &[u64]) -> u32 {
    a.iter().zip(b).map(|(x, y)| (x ^ y).count_ones()).sum()
}

#[derive(Serialize)]
struct FormatRow {
    format: String,
    bytes_per_vector: usize,
    sets: Vec<(String, usize, Metrics)>,
}

pub fn vecfmt(args: &crate::Args) -> Result<()> {
    let spec = embed::spec(args.str_or("model", "e5-small"))?;
    let mut rows = Vec::new();
    let dim0 = Matrix::load(&emb_dir(args, spec).join("corpus_de.f32"))?.dim;

    rows.push(FormatRow { format: "f32".into(), bytes_per_vector: dim0 * 4, sets: score_sets(args, spec, |q, c| Ok(ranks_dense(q, c)))? });

    rows.push(FormatRow {
        format: "int8 (je Vektor skaliert)".into(),
        bytes_per_vector: dim0 + 4,
        sets: score_sets(args, spec, |q, c| {
            let docs: Vec<(Vec<i8>, f32)> = (0..c.n).map(|i| quantize_i8(c.row(i))).collect();
            Ok(ranks_by(q.queries, q.ids, c.n, |qi, scores| {
                let (qq, _) = quantize_i8(q.m.row(qi));
                for (d, s) in scores.iter_mut().enumerate() {
                    *s = dot_i8(&qq, &docs[d].0) as f32 * docs[d].1;
                }
            }))
        })?,
    });

    rows.push(FormatRow {
        format: "binär (Hamming)".into(),
        bytes_per_vector: dim0 / 8,
        sets: score_sets(args, spec, |q, c| {
            let docs: Vec<Vec<u64>> = (0..c.n).map(|i| to_bits(c.row(i))).collect();
            Ok(ranks_by(q.queries, q.ids, c.n, |qi, scores| {
                let qb = to_bits(q.m.row(qi));
                for (d, s) in scores.iter_mut().enumerate() {
                    *s = -(hamming(&qb, &docs[d]) as f32);
                }
            }))
        })?,
    });

    // Sign bits of mean-centred vectors: many models put every text into a
    // narrow cone, so raw signs carry little information.
    rows.push(FormatRow {
        format: "binär, zentriert (Hamming)".into(),
        bytes_per_vector: dim0 / 8,
        sets: score_sets(args, spec, |q, c| {
            let mean = mean_vector(c);
            let docs: Vec<Vec<u64>> = (0..c.n).map(|i| to_bits(&centered(c.row(i), &mean))).collect();
            Ok(ranks_by(q.queries, q.ids, c.n, |qi, scores| {
                let qb = to_bits(&centered(q.m.row(qi), &mean));
                for (d, s) in scores.iter_mut().enumerate() {
                    *s = -(hamming(&qb, &docs[d]) as f32);
                }
            }))
        })?,
    });
    rows.push(FormatRow {
        format: "binär, zentriert + int8-Nachbewertung der besten 100".into(),
        bytes_per_vector: dim0 / 8 + dim0 + 4,
        sets: score_sets(args, spec, |q, c| {
            let mean = mean_vector(c);
            let bits: Vec<Vec<u64>> = (0..c.n).map(|i| to_bits(&centered(c.row(i), &mean))).collect();
            let i8s: Vec<(Vec<i8>, f32)> = (0..c.n).map(|i| quantize_i8(c.row(i))).collect();
            Ok(ranks_by(q.queries, q.ids, c.n, |qi, scores| {
                let qv = q.m.row(qi);
                let qb = to_bits(&centered(qv, &mean));
                let (qq, _) = quantize_i8(qv);
                let mut order: Vec<(u32, usize)> = (0..c.n).map(|d| (hamming(&qb, &bits[d]), d)).collect();
                order.select_nth_unstable(100.min(c.n - 1));
                scores.iter_mut().for_each(|s| *s = f32::NEG_INFINITY);
                for &(_, d) in &order[..100.min(c.n)] {
                    scores[d] = dot_i8(&qq, &i8s[d].0) as f32 * i8s[d].1;
                }
            }))
        })?,
    });

    for rescore in [50usize, 200] {
        rows.push(FormatRow {
            format: format!("binär + int8-Nachbewertung der besten {rescore}"),
            bytes_per_vector: dim0 / 8 + dim0 + 4,
            sets: score_sets(args, spec, |q, c| {
                let bits: Vec<Vec<u64>> = (0..c.n).map(|i| to_bits(c.row(i))).collect();
                let i8s: Vec<(Vec<i8>, f32)> = (0..c.n).map(|i| quantize_i8(c.row(i))).collect();
                Ok(ranks_by(q.queries, q.ids, c.n, |qi, scores| {
                    let qv = q.m.row(qi);
                    let qb = to_bits(qv);
                    let (qq, _) = quantize_i8(qv);
                    let mut order: Vec<(u32, usize)> = (0..c.n).map(|d| (hamming(&qb, &bits[d]), d)).collect();
                    order.select_nth_unstable(rescore.min(c.n - 1));
                    scores.iter_mut().for_each(|s| *s = f32::NEG_INFINITY);
                    for &(_, d) in &order[..rescore.min(c.n)] {
                        scores[d] = dot_i8(&qq, &i8s[d].0) as f32 * i8s[d].1;
                    }
                }))
            })?,
        });
    }

    let dims: Vec<usize> = [512usize, 256, 128].into_iter().filter(|&d| d < dim0).collect();
    for d in dims {
        rows.push(FormatRow {
            format: format!("f32, gekürzt auf {d} Dim."),
            bytes_per_vector: d * 4,
            sets: score_sets(args, spec, |q, c| {
                let ct = c.truncate(d);
                let qt = q.m.truncate(d);
                let mq = MatrixQ { m: &qt, queries: q.queries, ids: q.ids, docs: q.docs };
                Ok(ranks_dense(&mq, &ct))
            })?,
        });
        rows.push(FormatRow {
            format: format!("int8, gekürzt auf {d} Dim."),
            bytes_per_vector: d + 4,
            sets: score_sets(args, spec, |q, c| {
                let ct = c.truncate(d);
                let docs: Vec<(Vec<i8>, f32)> = (0..ct.n).map(|i| quantize_i8(ct.row(i))).collect();
                Ok(ranks_by(q.queries, q.ids, ct.n, |qi, scores| {
                    let mut qv = q.m.row(qi)[..d].to_vec();
                    embed::normalize(&mut qv);
                    let (qq, _) = quantize_i8(&qv);
                    for (k, s) in scores.iter_mut().enumerate() {
                        *s = dot_i8(&qq, &docs[k].0) as f32 * docs[k].1;
                    }
                }))
            })?,
        });
    }

    // Lexical and hybrid search on the same corpora (FTS5 BM25, reciprocal rank fusion).
    rows.push(FormatRow { format: "BM25 (FTS5) allein".into(), bytes_per_vector: 0, sets: score_sets(args, spec, |q, _| hybrid(q, None, 1.0, 0))? });
    for w in [1.0f32, 0.5, 0.25] {
        rows.push(FormatRow {
            format: format!("hybrid: Vektor + BM25 (RRF, BM25-Gewicht {w})"),
            bytes_per_vector: dim0 * 4,
            sets: score_sets(args, spec, |q, c| hybrid(q, Some(c), w, 0))?,
        });
    }

    crate::write_json(&args.out().join("vecfmt").join(format!("{}.json", spec.name)), &rows)?;
    Ok(())
}

/// Words for an FTS5 OR query; quoting keeps FTS5 syntax characters inert.
pub fn fts_query(text: &str) -> String {
    let words: Vec<String> = text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 2)
        .map(|w| format!("\"{}\"", w.to_lowercase()))
        .collect();
    words.join(" OR ")
}

/// `restrict > 0` lets BM25 only reorder documents that are already among the
/// dense top `restrict`, so lexical hits cannot push out cross-lingual matches.
fn hybrid(q: &MatrixQ, dense: Option<&Matrix>, bm25_weight: f32, restrict: usize) -> Result<Vec<usize>> {
    let db = rusqlite::Connection::open_in_memory()?;
    db.execute_batch("CREATE VIRTUAL TABLE fts USING fts5(title, text, tokenize='unicode61 remove_diacritics 2');")?;
    {
        let tx = db.unchecked_transaction()?;
        let mut ins = tx.prepare("INSERT INTO fts(rowid, title, text) VALUES (?1, ?2, ?3)")?;
        for (i, d) in q.docs.iter().enumerate() {
            ins.execute(rusqlite::params![i as i64, d.title, d.text])?;
        }
        drop(ins);
        tx.commit()?;
    }
    let mut stmt = db.prepare("SELECT rowid FROM fts WHERE fts MATCH ?1 ORDER BY bm25(fts) LIMIT 100")?;
    let mut lexical: Vec<Vec<usize>> = Vec::new();
    for query in q.queries {
        let m = fts_query(&query.text);
        let hits: Vec<usize> = if m.is_empty() {
            Vec::new()
        } else {
            stmt.query_map([m], |r| r.get::<_, i64>(0))?.map(|r| r.map(|v| v as usize)).collect::<rusqlite::Result<_>>()?
        };
        lexical.push(hits);
    }
    let n = q.docs.len();
    Ok(ranks_by(q.queries, q.ids, n, |qi, scores| {
        scores.iter_mut().for_each(|s| *s = 0.0);
        const K: f32 = 60.0;
        let mut allowed = vec![restrict == 0; n];
        if let Some(c) = dense {
            let qv = q.m.row(qi);
            let mut dense_scores: Vec<(f32, usize)> = (0..c.n).map(|d| (embed::dot(qv, c.row(d)), d)).collect();
            dense_scores.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
            for (r, &(_, d)) in dense_scores.iter().take(100).enumerate() {
                scores[d] += 1.0 / (K + r as f32 + 1.0);
                if r < restrict {
                    allowed[d] = true;
                }
            }
        }
        for (r, &d) in lexical[qi].iter().enumerate() {
            if allowed[d] {
                scores[d] += bm25_weight / (K + r as f32 + 1.0);
            }
        }
        // Unranked docs keep 0; break ties among them arbitrarily low.
        for s in scores.iter_mut() {
            if *s == 0.0 {
                *s = -1.0;
            }
        }
    }))
}

/// Fusion variants only, written next to the `vecfmt` results.
pub fn hybrid_variants(args: &crate::Args) -> Result<()> {
    let spec = embed::spec(args.str_or("model", "e5-small"))?;
    let mut rows = Vec::new();
    for (w, restrict) in [(0.5f32, 0usize), (0.25, 0), (1.0, 20), (1.0, 50), (0.5, 20), (0.5, 50)] {
        let format = if restrict == 0 {
            format!("hybrid: Vektor + BM25 (RRF, BM25-Gewicht {w})")
        } else {
            format!("hybrid: BM25 ordnet nur die dichten Top {restrict} um (Gewicht {w})")
        };
        let sets = score_sets(args, spec, |q, c| hybrid(q, Some(c), w, restrict))?;
        eprintln!("{format}: {}", sets.iter().map(|s| format!("{} {:.3}", s.0, s.2.mrr10)).collect::<Vec<_>>().join(", "));
        rows.push(FormatRow { format, bytes_per_vector: 0, sets });
    }
    crate::write_json(&args.out().join("vecfmt").join(format!("{}-hybrid.json", spec.name)), &rows)?;
    Ok(())
}

pub fn chunkeval(args: &crate::Args) -> Result<()> {
    crate::chunk::eval(args)
}

/// Cosine between the corpus vectors of two variants of the same model
/// (e.g. int8 against fp32).
pub fn agree(args: &crate::Args) -> Result<()> {
    let a = embed::spec(args.get("a").context("--a")?)?;
    let b = embed::spec(args.get("b").context("--b")?)?;
    let mut out = serde_json::Map::new();
    for corpus in ["corpus_de", "corpus_en"] {
        let ma = Matrix::load(&emb_dir(args, a).join(format!("{corpus}.f32")))?;
        let mb = Matrix::load(&emb_dir(args, b).join(format!("{corpus}.f32")))?;
        let mut cos: Vec<f32> = (0..ma.n).map(|i| embed::dot(ma.row(i), mb.row(i))).collect();
        cos.sort_by(f32::total_cmp);
        let mean = cos.iter().sum::<f32>() / cos.len() as f32;
        eprintln!("{} vs {} {corpus}: mean cos {mean:.4}, min {:.4}, p1 {:.4}", a.name, b.name, cos[0], cos[cos.len() / 100]);
        out.insert(corpus.into(), serde_json::json!({"mean": mean, "min": cos[0], "p1": cos[cos.len() / 100]}));
    }
    crate::write_json(&args.out().join("agree").join(format!("{}-vs-{}.json", a.name, b.name)), &out)
}
