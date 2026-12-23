//! Rust tokenizers against the Python reference (testdata/tok_ref.json).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use crate::sys;

#[derive(Deserialize)]
struct RefModel {
    ids: Vec<Vec<u32>>,
    ids_plain: Vec<Vec<u32>>,
}

#[derive(Deserialize)]
struct RefFile {
    tokenizers_version: String,
    texts: Vec<String>,
    models: BTreeMap<String, RefModel>,
}

#[derive(Serialize, Default)]
pub struct TokResult {
    pub implementation: String,
    pub model: String,
    pub texts: usize,
    pub identical: usize,
    /// Indices and a short excerpt of texts whose ids differ.
    pub mismatches: Vec<String>,
    pub load_ms: f64,
    pub private_mib: f64,
    pub ws_mib: f64,
    /// First pass over all texts (no warm caches).
    pub tokens_per_sec_cold: f64,
    pub tokens_per_sec: f64,
    pub error: Option<String>,
}

trait Impl {
    /// Ids with special tokens (true) or plain ids (false).
    fn with_specials(&self) -> bool;
    fn encode(&self, text: &str) -> Result<Vec<u32>>;
}

struct Tk1(tokenizers::Tokenizer);
impl Impl for Tk1 {
    fn with_specials(&self) -> bool {
        true
    }
    fn encode(&self, text: &str) -> Result<Vec<u32>> {
        let opts = tokenizers::EncodeOptions::default()
            .with_padding(tokenizers::Override::Off)
            .with_truncation(tokenizers::Override::Off);
        let e = self.0.encode(text, &opts).wait().map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(e[0].ids().to_vec())
    }
}

#[cfg(any(feature = "tk022-onig", feature = "tk022-fancy"))]
struct Tk022(tokenizers022::Tokenizer);
#[cfg(any(feature = "tk022-onig", feature = "tk022-fancy"))]
impl Impl for Tk022 {
    fn with_specials(&self) -> bool {
        true
    }
    fn encode(&self, text: &str) -> Result<Vec<u32>> {
        let e = self.0.encode(text, true).map_err(|e| anyhow::anyhow!("{e}"))?;
        Ok(e.get_ids().to_vec())
    }
}

#[cfg(feature = "kitoken")]
struct Kit(kitoken::Kitoken);
#[cfg(feature = "kitoken")]
impl Impl for Kit {
    fn with_specials(&self) -> bool {
        false
    }
    fn encode(&self, text: &str) -> Result<Vec<u32>> {
        self.0.encode(text, false).map_err(|e| anyhow::anyhow!("{e:?}"))
    }
}

fn load(implementation: &str, path: &Path) -> Result<Box<dyn Impl>> {
    match implementation {
        "tokenizers-1.0" => Ok(Box::new(Tk1(tokenizers::from_file(path).map_err(|e| anyhow::anyhow!("{e}"))?))),
        // Canonical 2.0 file written once by `tok-v2`: read without serde.
        "tokenizers-1.0-v2" => {
            let v2 = path.with_file_name("tokenizer.v2.json");
            Ok(Box::new(Tk1(tokenizers::from_json_file(&v2).map_err(|e| anyhow::anyhow!("{}: {e}", v2.display()))?)))
        }
        #[cfg(any(feature = "tk022-onig", feature = "tk022-fancy"))]
        "tokenizers-0.22" => {
            let mut t = tokenizers022::Tokenizer::from_file(path).map_err(|e| anyhow::anyhow!("{e}"))?;
            t.with_truncation(None).map_err(|e| anyhow::anyhow!("{e}"))?;
            t.with_padding(None);
            Ok(Box::new(Tk022(t)))
        }
        #[cfg(feature = "kitoken")]
        "kitoken" => Ok(Box::new(Kit(kitoken::Kitoken::from_tokenizers_file(path).map_err(|e| anyhow::anyhow!("{e:?}"))?))),
        other => anyhow::bail!("implementation {other} not compiled in"),
    }
}

/// Writes `tokenizer.v2.json` (canonical format) next to each tokenizer.json.
pub fn write_v2(models: &Path) -> Result<()> {
    for dir in std::fs::read_dir(models)?.flatten() {
        let src = dir.path().join("tokenizer.json");
        if src.is_file() {
            let canonical = tokenizers::canonicalize_file(&src).map_err(|e| anyhow::anyhow!("{}: {e}", src.display()))?;
            let dst = dir.path().join("tokenizer.v2.json");
            std::fs::write(&dst, canonical)?;
            eprintln!("{} -> {} bytes", dst.display(), std::fs::metadata(&dst)?.len());
        }
    }
    Ok(())
}

pub fn implementations() -> Vec<&'static str> {
    let mut v = vec!["tokenizers-1.0", "tokenizers-1.0-v2"];
    if cfg!(any(feature = "tk022-onig", feature = "tk022-fancy")) {
        v.push("tokenizers-0.22");
    }
    if cfg!(feature = "kitoken") {
        v.push("kitoken");
    }
    v
}

pub fn run(models: &Path, reference: &Path, impls: &[&str], only: Option<&str>, repeat: usize) -> Result<Vec<TokResult>> {
    let r: RefFile = serde_json::from_reader(std::io::BufReader::new(
        std::fs::File::open(reference).with_context(|| reference.display().to_string())?,
    ))?;
    eprintln!("reference: Python tokenizers {}, {} texts", r.tokenizers_version, r.texts.len());
    let mut results = Vec::new();
    for imp in impls {
        for (model, want) in &r.models {
            if only.is_some_and(|o| o != model) {
                continue;
            }
            let path = models.join(model).join("tokenizer.json");
            let mut res = TokResult { implementation: imp.to_string(), model: model.clone(), texts: r.texts.len(), ..Default::default() };
            let before = sys::mem();
            let t0 = Instant::now();
            let tok = match load(imp, &path) {
                Ok(t) => t,
                Err(e) => {
                    res.error = Some(format!("{e:#}"));
                    results.push(res);
                    continue;
                }
            };
            res.load_ms = t0.elapsed().as_secs_f64() * 1e3;
            let after = sys::mem();
            res.private_mib = after.private - before.private;
            res.ws_mib = after.ws - before.ws;
            let expected = if tok.with_specials() { &want.ids } else { &want.ids_plain };
            let t_cold = Instant::now();
            for text in &r.texts {
                let _ = tok.encode(text);
            }
            let cold = t_cold.elapsed().as_secs_f64();
            let mut tokens = 0usize;
            for (i, (text, exp)) in r.texts.iter().zip(expected).enumerate() {
                match tok.encode(text) {
                    Ok(ids) if &ids == exp => res.identical += 1,
                    Ok(ids) => {
                        let first = ids.iter().zip(exp.iter()).position(|(a, b)| a != b).unwrap_or(ids.len().min(exp.len()));
                        let excerpt: String = text.chars().take(50).collect();
                        res.mismatches.push(format!("#{i} at token {first} (got {} want {} tokens): {excerpt:?}", ids.len(), exp.len()));
                    }
                    Err(e) => res.mismatches.push(format!("#{i}: error {e}")),
                }
                tokens += exp.len();
            }
            let t1 = Instant::now();
            for _ in 0..repeat {
                for text in &r.texts {
                    let _ = tok.encode(text)?;
                }
            }
            res.tokens_per_sec = (tokens * repeat) as f64 / t1.elapsed().as_secs_f64();
            res.tokens_per_sec_cold = tokens as f64 / cold;
            eprintln!(
                "{imp:16} {model:20} {}/{} identical, load {:.0} ms, +{:.1} MiB private, +{:.1} MiB WS, cold {:.0} k tokens/s, warm {:.0} k tokens/s",
                res.identical, res.texts, res.load_ms, res.private_mib, res.ws_mib, res.tokens_per_sec_cold / 1e3, res.tokens_per_sec / 1e3
            );
            for m in res.mismatches.iter().take(5) {
                eprintln!("    {m}");
            }
            drop(tok);
            results.push(res);
        }
    }
    Ok(results)
}
