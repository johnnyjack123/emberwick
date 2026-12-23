//! Spike: local photo search and tagging (German and English queries).
//! See RESULTS.md.
//!
//! photo-search info          --model M
//! photo-search embed         --model M [--threads 8] [--batch 8] [--limit N] [--interp hqcubic|linear|fant]
//! photo-search eval          --model M [--threads 8] [--lower 0|1] [--interp I]
//! photo-search bench         --model M [--threads 2] [--n 32] [--eco 0|1]
//! photo-search caption       [--task caption|detailed|more] [--name NAME] [--threads 8] [--limit N]
//!                            [--vision FILE] [--decoder FILE] [--max 128]
//! photo-search eval-captions --name NAME [--threads 8]
//! photo-search bench-caption [--task detailed] [--threads 2] [--n 12] [--eco 0|1]
//! photo-search fuse          --a NAME --b NAME
//! photo-search wic                                   (codecs, decode cost of testdata/large/*)
//! photo-search parity        --model M [--n 16] [--interp I]
//! photo-search demo          --model M [--q "Hund am Strand;Katze"] [--k 5]
//!
//! Common: --data DIR (spikes/photo-search of the main checkout: models/, testdata/, out/),
//!         --ort onnxruntime.dll (or EMBERWICK_ORT_DLL), --eco 0|1

mod clip;
mod data;
mod florence;
mod metrics;
mod onnx;
mod run;
mod sampler;
mod sys;
mod textemb;
mod wic;

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

pub struct Args {
    pub opts: BTreeMap<String, String>,
}

const REL: &str = "spikes/photo-search";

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

    pub fn spike_dir() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
    }

    /// Data, models and outputs live in the main checkout, so they survive the
    /// removal of a worktree (which sits inside it under .claude/worktrees/).
    pub fn data(&self) -> PathBuf {
        if let Some(d) = self.get("data") {
            return PathBuf::from(d);
        }
        let here = Self::spike_dir();
        here.ancestors().map(|a| a.join(REL)).find(|d| d.join("testdata").is_dir()).unwrap_or(here)
    }

    pub fn models(&self) -> PathBuf {
        self.data().join("models")
    }

    pub fn testdata(&self) -> PathBuf {
        self.data().join("testdata")
    }

    pub fn out(&self) -> PathBuf {
        let p = self.data().join("out");
        let _ = std::fs::create_dir_all(&p);
        p
    }

    pub fn ort(&self) -> PathBuf {
        let env = std::env::var_os("EMBERWICK_ORT_DLL").map(PathBuf::from);
        self.get("ort").map(PathBuf::from).or(env).unwrap_or_else(|| {
            let rel = Path::new("third_party/onnxruntime-win-arm64-1.32.0/lib/onnxruntime.dll");
            let here = Self::spike_dir();
            here.ancestors().map(|d| d.join(rel)).find(|p| p.exists()).unwrap_or_else(|| here.join("../..").join(rel))
        })
    }
}

pub fn write_json(path: &Path, v: &impl serde::Serialize) -> Result<()> {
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
        "info" => run::info(&args),
        "embed" => run::embed(&args),
        "eval" => run::eval(&args),
        "bench" => run::bench(&args),
        "caption" => run::caption(&args),
        "eval-captions" => run::eval_captions(&args),
        "bench-caption" => run::bench_caption(&args),
        "fuse" => run::fuse(&args),
        "wic" => run::wic_cmd(&args),
        "parity" => run::parity(&args),
        "demo" => run::demo(&args),
        other => anyhow::bail!("unknown command {other}"),
    }
}
