//! Spike: multilingual embedding models and a SQLite vector index for
//! semantic search over Markdown notes. See RESULTS.md.
//!
//! embed-bench info      --model M
//! embed-bench check     --model M              (model card example)
//! embed-bench tok       [--impl a,b] [--model M] [--repeat N] [--out-name NAME]
//! embed-bench tok-v2                           (write canonical tokenizer.v2.json files)
//! embed-bench chunks    --model M --file NOTE.md [--max 256] [--overlap 0]
//! embed-bench bench     --model M [--threads 2] [--batch 1,8,32] [--chunks 48] [--eco 0|1] [--arena 0|1]
//! embed-bench eval      --model M [--threads 8]
//! embed-bench vecfmt    --model M
//! embed-bench hybrid    --model M
//! embed-bench agree     --a M1 --b M2
//! embed-bench vault     [--notes 2000] [--seed 1] [--name vault]
//! embed-bench chunkeval --model M [--threads 8] [--max 128,256,384,512] [--overlap 0] [--header 1] [--out-name NAME]
//! embed-bench index     --model M [--threads 4] [--batch 1] [--format i8|f32] [--max 256] [--eco 0|1]
//! embed-bench search    [--dims 384,768] [--n 10000,100000]
//!
//! Common: --models DIR (default: ./models), --ort onnxruntime.dll, --eco 0|1

mod bench;
mod chunk;
mod data;
mod embed;
mod eval;
mod index;
mod search;
mod sys;
mod tok;
mod vault;

use std::collections::BTreeMap;
use std::path::PathBuf;

use anyhow::{Context, Result};

pub struct Args {
    pub opts: BTreeMap<String, String>,
}

impl Args {
    fn parse() -> Result<(String, Self)> {
        let mut it = std::env::args().skip(1);
        let cmd = it.next().context("missing command")?;
        let mut opts = BTreeMap::new();
        while let Some(a) = it.next() {
            let key = a.strip_prefix("--").with_context(|| format!("unexpected argument {a}"))?;
            let v = it.next().with_context(|| format!("--{key} needs a value"))?;
            opts.insert(key.to_string(), v);
        }
        Ok((cmd, Self { opts }))
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.opts.get(key).map(String::as_str)
    }

    pub fn str_or<'a>(&'a self, key: &str, default: &'a str) -> &'a str {
        self.get(key).unwrap_or(default)
    }

    pub fn num<T: std::str::FromStr>(&self, key: &str, default: T) -> Result<T>
    where
        T::Err: std::fmt::Display,
    {
        match self.get(key) {
            None => Ok(default),
            Some(v) => v.parse().map_err(|e| anyhow::anyhow!("--{key} {v}: {e}")),
        }
    }

    pub fn list<T: std::str::FromStr>(&self, key: &str, default: &str) -> Result<Vec<T>>
    where
        T::Err: std::fmt::Display,
    {
        self.str_or(key, default)
            .split(',')
            .filter(|s| !s.is_empty())
            .map(|s| s.trim().parse().map_err(|e| anyhow::anyhow!("--{key} {s}: {e}")))
            .collect()
    }

    pub fn spike_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    pub fn models(&self) -> PathBuf {
        self.get("models").map(PathBuf::from).unwrap_or_else(|| Self::spike_dir().join("models"))
    }

    pub fn testdata(&self) -> PathBuf {
        Self::spike_dir().join("testdata")
    }

    pub fn out(&self) -> PathBuf {
        let p = Self::spike_dir().join("out");
        let _ = std::fs::create_dir_all(&p);
        p
    }

    pub fn ort(&self) -> PathBuf {
        self.get("ort").map(PathBuf::from).unwrap_or_else(|| {
            // Worktrees live inside the main checkout (.claude/worktrees/...) but
            // have no third_party/, so search upwards for the first copy.
            let rel = std::path::Path::new("third_party/onnxruntime-win-arm64-1.32.0/lib/onnxruntime.dll");
            let here = std::path::Path::new(env!("CARGO_MANIFEST_DIR"));
            here.ancestors().map(|d| d.join(rel)).find(|p| p.exists()).unwrap_or_else(|| here.join("../..").join(rel))
        })
    }
}

pub fn write_json(path: &std::path::Path, v: &impl serde::Serialize) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(path, serde_json::to_string_pretty(v)?)?;
    eprintln!("wrote {}", path.display());
    Ok(())
}

fn main() -> Result<()> {
    let (cmd, args) = Args::parse()?;
    match args.get("eco") {
        Some("1") => {
            sys::set_eco_qos(true);
        }
        Some("0") | None => {
            sys::set_eco_qos(false);
        }
        Some(v) => anyhow::bail!("--eco {v}"),
    }
    match cmd.as_str() {
        "info" => {
            let env = embed::ort_env(&args.ort())?;
            let spec = embed::spec(args.str_or("model", "e5-small"))?;
            let e = embed::Embedder::load(&env, &args.models(), spec, embed::RunOpts { threads: 2, arena: true })?;
            println!("{}: dim {}, load {:.2} s, license {}\n{}", spec.name, e.dim, e.load_secs, spec.license, e.describe());
            let q = e.tok.encode(&spec.query_text("Wie funktioniert ein seilloser Aufzug?"))?;
            println!("query tokens {q:?}");
        }
        "check" => {
            // Example from the granite-embedding-97m-multilingual-r2 model card
            // (expected diagonal there: 0.8869, 0.9577, 0.9112).
            let env = embed::ort_env(&args.ort())?;
            let spec = embed::spec(args.str_or("model", "granite-97m-r2"))?;
            let mut e = embed::Embedder::load(&env, &args.models(), spec, embed::RunOpts { threads: 4, arena: true })?;
            let queries = ["What is the tallest mountain in Japan?", "Wer hat das Lied Achy Breaky Heart geschrieben?", "ドイツの首都はどこですか？"];
            let passages = [
                "富士山は、静岡県と山梨県にまたがる活火山で、標高3776.12 mで日本最高峰の独立峰である。",
                "Achy Breaky Heart is a country song written by Don Von Tress. Originally titled Don't Tell My Heart and performed by The Marcy Brothers in 1991.",
                "Berlin ist die Hauptstadt und ein Land der Bundesrepublik Deutschland. Die Stadt ist mit rund 3,7 Millionen Einwohnern die bevölkerungsreichste Kommune Deutschlands.",
            ];
            let q: Vec<String> = queries.iter().map(|t| spec.query_text(t)).collect();
            let p: Vec<String> = passages.iter().map(|t| spec.doc_text("", t)).collect();
            let qe = e.embed_texts(&q, 8)?;
            let pe = e.embed_texts(&p, 8)?;
            for a in &qe {
                let row: Vec<String> = pe.iter().map(|b| format!("{:.4}", embed::dot(a, b))).collect();
                println!("{}", row.join("  "));
            }
        }
        "chunks" => {
            // Debug view of the chunker for one file.
            let spec = embed::spec(args.str_or("model", "e5-small"))?;
            let tok = embed::Tok::load(&args.models().join(spec.dir).join("tokenizer.json"), spec.max_len)?;
            let path = std::path::PathBuf::from(args.get("file").context("--file")?);
            let md = std::fs::read_to_string(&path)?;
            let p = chunk::Params { max_tokens: args.num("max", 256)?, overlap_sentences: args.num("overlap", 0)?, header: true, min_tokens: 48 };
            let stem = path.file_stem().unwrap().to_string_lossy();
            let (meta, chunks) = chunk::chunk_note(&stem, &md, &p, &tok);
            println!("{meta:?}");
            for c in chunks {
                println!("--- line {} | {} tokens | {}\n{}", c.first_line, c.tokens, c.heading, spec.doc_text(&meta.title, &c.text));
            }
        }
        "tok-v2" => tok::write_v2(&args.models())?,
        "tok" => {
            let default = tok::implementations().join(",");
            let impls: Vec<String> = args.list("impl", &default)?;
            let impls: Vec<&str> = impls.iter().map(String::as_str).collect();
            let res = tok::run(&args.models(), &args.testdata().join("tok_ref.json"), &impls, args.get("model"), args.num("repeat", 3)?)?;
            let name = args.str_or("out-name", "tok");
            write_json(&args.out().join(format!("{name}.json")), &res)?;
        }
        "bench" => bench::run(&args)?,
        "eval" => eval::run(&args)?,
        "vecfmt" => eval::vecfmt(&args)?,
        "hybrid" => eval::hybrid_variants(&args)?,
        "agree" => eval::agree(&args)?,
        "vault" => vault::run(&args)?,
        "chunkeval" => eval::chunkeval(&args)?,
        "index" => index::run(&args)?,
        "search" => search::run(&args)?,
        other => anyhow::bail!("unknown command {other}"),
    }
    Ok(())
}
