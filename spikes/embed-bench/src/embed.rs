//! Candidate models and one embedder that runs any of them with ONNX Runtime.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, bail};
use ort::environment::Environment;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::Tensor;
use tokenizers::{EncodeOptions, Override, TruncationParams};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Pooling {
    Mean,
    Cls,
    /// The graph already pools (and projects) into this output.
    Output(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DocFormat {
    /// "{prefix}{title}\n{text}"
    Prefixed(&'static str),
    /// EmbeddingGemma: "title: {title} | text: {text}"
    GemmaTitle,
}

#[derive(Debug)]
pub struct Spec {
    pub name: &'static str,
    pub dir: &'static str,
    pub onnx: &'static str,
    /// Extra files that belong to the model on disk (external weights).
    pub extra: &'static [&'static str],
    pub pooling: Pooling,
    pub query_prefix: &'static str,
    pub doc: DocFormat,
    /// Longest input the model is used with here (tokens incl. specials).
    pub max_len: usize,
    pub license: &'static str,
}

const EG_QUERY: &str = "task: search result | query: ";

pub static SPECS: &[Spec] = &[
    Spec { name: "e5-small", dir: "e5-small", onnx: "model_int8.onnx", extra: &[], pooling: Pooling::Mean,
        query_prefix: "query: ", doc: DocFormat::Prefixed("passage: "), max_len: 512, license: "MIT" },
    Spec { name: "e5-small-q", dir: "e5-small", onnx: "model_quantized.onnx", extra: &[], pooling: Pooling::Mean,
        query_prefix: "query: ", doc: DocFormat::Prefixed("passage: "), max_len: 512, license: "MIT" },
    Spec { name: "e5-small-fp32", dir: "e5-small", onnx: "model_fp32.onnx", extra: &[], pooling: Pooling::Mean,
        query_prefix: "query: ", doc: DocFormat::Prefixed("passage: "), max_len: 512, license: "MIT" },
    Spec { name: "minilm-l12", dir: "minilm-l12", onnx: "model_qint8_arm64.onnx", extra: &[], pooling: Pooling::Mean,
        query_prefix: "", doc: DocFormat::Prefixed(""), max_len: 128, license: "Apache-2.0" },
    Spec { name: "granite-97m-r2", dir: "granite-97m-r2", onnx: "model_int8.onnx", extra: &[], pooling: Pooling::Cls,
        query_prefix: "", doc: DocFormat::Prefixed(""), max_len: 512, license: "Apache-2.0" },
    Spec { name: "granite-97m-r2-fp32", dir: "granite-97m-r2", onnx: "model_fp32.onnx", extra: &[], pooling: Pooling::Cls,
        query_prefix: "", doc: DocFormat::Prefixed(""), max_len: 512, license: "Apache-2.0" },
    Spec { name: "granite-97m-r2-avx2", dir: "granite-97m-r2", onnx: "model_quint8_avx2.onnx", extra: &[], pooling: Pooling::Cls,
        query_prefix: "", doc: DocFormat::Prefixed(""), max_len: 512, license: "Apache-2.0" },
    Spec { name: "embeddinggemma-300m", dir: "embeddinggemma-300m", onnx: "model_quantized.onnx",
        extra: &["model_quantized.onnx_data"], pooling: Pooling::Output("sentence_embedding"),
        query_prefix: EG_QUERY, doc: DocFormat::GemmaTitle, max_len: 512, license: "Gemma Terms of Use" },
    Spec { name: "embeddinggemma-300m-q4", dir: "embeddinggemma-300m", onnx: "model_q4.onnx",
        extra: &["model_q4.onnx_data"], pooling: Pooling::Output("sentence_embedding"),
        query_prefix: EG_QUERY, doc: DocFormat::GemmaTitle, max_len: 512, license: "Gemma Terms of Use" },
    Spec { name: "embeddinggemma-2", dir: "embeddinggemma-2", onnx: "model_quantized.onnx",
        extra: &["model_quantized.onnx_data"], pooling: Pooling::Output("sentence_embedding"),
        query_prefix: EG_QUERY, doc: DocFormat::GemmaTitle, max_len: 512, license: "Apache-2.0" },
    Spec { name: "embeddinggemma-2-q4", dir: "embeddinggemma-2", onnx: "model_q4.onnx",
        extra: &["model_q4.onnx_data"], pooling: Pooling::Output("sentence_embedding"),
        query_prefix: EG_QUERY, doc: DocFormat::GemmaTitle, max_len: 512, license: "Apache-2.0" },
    Spec { name: "gte-ml-base", dir: "gte-ml-base", onnx: "model_int8.onnx", extra: &[], pooling: Pooling::Cls,
        query_prefix: "", doc: DocFormat::Prefixed(""), max_len: 512, license: "Apache-2.0" },
    Spec { name: "gte-ml-base-se", dir: "gte-ml-base", onnx: "model_int8.onnx", extra: &[], pooling: Pooling::Output("sentence_embedding"),
        query_prefix: "", doc: DocFormat::Prefixed(""), max_len: 512, license: "Apache-2.0" },
    Spec { name: "bge-m3", dir: "bge-m3", onnx: "model_int8.onnx", extra: &[], pooling: Pooling::Cls,
        query_prefix: "", doc: DocFormat::Prefixed(""), max_len: 512, license: "MIT" },
];

pub fn spec(name: &str) -> Result<&'static Spec> {
    SPECS.iter().find(|s| s.name == name).with_context(|| {
        let names: Vec<_> = SPECS.iter().map(|s| s.name).collect();
        format!("unknown model {name}; known: {names:?}")
    })
}

impl Spec {
    pub fn query_text(&self, q: &str) -> String {
        format!("{}{}", self.query_prefix, q.trim())
    }

    pub fn doc_text(&self, title: &str, text: &str) -> String {
        let (title, text) = (title.trim(), text.trim());
        match self.doc {
            DocFormat::Prefixed(p) if title.is_empty() => format!("{p}{text}"),
            DocFormat::Prefixed(p) => format!("{p}{title}\n{text}"),
            DocFormat::GemmaTitle => {
                let t = if title.is_empty() { "none" } else { title };
                format!("title: {t} | text: {text}")
            }
        }
    }

    pub fn files(&self, models: &Path) -> Vec<PathBuf> {
        let dir = models.join(self.dir);
        let mut v = vec![dir.join(self.onnx), dir.join("tokenizer.json")];
        v.extend(self.extra.iter().map(|e| dir.join(e)));
        v
    }

    pub fn disk_bytes(&self, models: &Path) -> u64 {
        self.files(models).iter().filter_map(|p| std::fs::metadata(p).ok()).map(|m| m.len()).sum()
    }
}

pub struct Tok {
    inner: tokenizers::Tokenizer,
    opts: EncodeOptions,
}

impl Tok {
    pub fn load(path: &Path, max_len: usize) -> Result<Self> {
        let inner = tokenizers::from_file(path).map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
        let mut trunc = TruncationParams::default();
        trunc.max_length = max_len;
        let opts = EncodeOptions::default().with_padding(Override::Off).with_truncation(trunc);
        Ok(Self { inner, opts })
    }

    /// Token ids including the model's special tokens, truncated to `max_len`.
    pub fn encode(&self, text: &str) -> Result<Vec<u32>> {
        let enc = self.inner.encode(text, &self.opts).wait().map_err(|e| anyhow::anyhow!("encode: {e}"))?;
        Ok(enc[0].ids().to_vec())
    }

    pub fn encode_batch(&self, texts: &[String]) -> Result<Vec<Vec<u32>>> {
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let enc = self.inner.encode(refs, &self.opts).wait().map_err(|e| anyhow::anyhow!("encode: {e}"))?;
        Ok(enc.iter().map(|e| e.ids().to_vec()).collect())
    }

    /// Number of tokens without truncation (for chunking).
    pub fn count(&self, text: &str) -> usize {
        let opts = EncodeOptions::no_specials().with_padding(Override::Off).with_truncation(Override::Off);
        self.inner.encode(text, &opts).wait().map(|e| e[0].len()).unwrap_or(0)
    }

    pub fn pad_id(&self) -> u32 {
        ["<pad>", "[PAD]", "<|endoftext|>"].iter().find_map(|t| self.inner.token_to_id(t)).unwrap_or(0)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RunOpts {
    pub threads: usize,
    pub arena: bool,
}

enum Input {
    Text(String),
    /// Float media features `[tokens, dim]`.
    NoMedia(String, usize),
}

pub struct Embedder {
    pub spec: &'static Spec,
    pub tok: Tok,
    session: Session,
    inputs: Vec<Input>,
    pad: u32,
    pub dim: usize,
    pub load_secs: f64,
    pub tok_load_secs: f64,
}

fn build_session(env: &Environment, model: &Path, run: RunOpts) -> ort::Result<Session> {
    let cpu = ort::ep::CPU::default().with_arena_allocator(run.arena).build();
    // Spinning workers burn cores between runs; the service mostly waits.
    Session::builder(env)?
        .with_execution_providers([cpu])?
        .with_optimization_level(GraphOptimizationLevel::All)?
        .with_intra_threads(run.threads)?
        .with_inter_threads(1)?
        .with_intra_op_spinning(false)?
        .with_memory_pattern(false)?
        .commit_from_file(model)
}

pub fn ort_env(dll: &Path) -> Result<Environment> {
    let env = ort::init_from(dll)
        .map_err(|e| anyhow::anyhow!("{}: {e}", dll.display()))?
        .with_name("embed-bench")
        .with_telemetry(false)
        .build()?;
    Ok(env)
}

impl Embedder {
    pub fn load(env: &Environment, models: &Path, spec: &'static Spec, run: RunOpts) -> Result<Self> {
        let dir = models.join(spec.dir);
        let t0 = Instant::now();
        let tok = Tok::load(&dir.join("tokenizer.json"), spec.max_len)?;
        let tok_load_secs = t0.elapsed().as_secs_f64();
        let t1 = Instant::now();
        let session = build_session(env, &dir.join(spec.onnx), run)
            .map_err(|e| anyhow::anyhow!("loading {}: {e}", dir.join(spec.onnx).display()))?;
        let load_secs = t1.elapsed().as_secs_f64();
        let mut inputs = Vec::new();
        for i in session.inputs() {
            let kind = match i.name() {
                "input_ids" | "attention_mask" | "token_type_ids" | "position_ids" => Input::Text(i.name().to_string()),
                // Multimodal models (EmbeddingGemma 2) take media features
                // next to the text; text-only runs pass zero media tokens.
                _ => match i.dtype() {
                    ort::value::ValueType::Tensor { ty: ort::value::TensorElementType::Float32, shape, .. }
                        if shape.len() == 2 && shape[0] < 0 && shape[1] > 0 =>
                    {
                        Input::NoMedia(i.name().to_string(), shape[1] as usize)
                    }
                    _ => bail!("{}: unsupported model input {}: {:?}", spec.name, i.name(), i.dtype()),
                },
            };
            inputs.push(kind);
        }
        let pad = tok.pad_id();
        let mut e = Self { spec, tok, session, inputs, pad, dim: 0, load_secs, tok_load_secs };
        e.dim = e.embed_ids(&[vec![e.pad, e.pad]])?[0].len();
        Ok(e)
    }

    pub fn describe(&self) -> String {
        let ins: Vec<String> = self.session.inputs().iter().map(|i| format!("{}: {:?}", i.name(), i.dtype())).collect();
        let outs: Vec<String> = self.session.outputs().iter().map(|o| format!("{}: {:?}", o.name(), o.dtype())).collect();
        format!("inputs {ins:?}\noutputs {outs:?}")
    }

    /// Runs one padded batch; returns L2-normalised embeddings in input order.
    pub fn embed_ids(&mut self, seqs: &[Vec<u32>]) -> Result<Vec<Vec<f32>>> {
        let b = seqs.len();
        let l = seqs.iter().map(Vec::len).max().unwrap_or(1).max(1);
        let mut ids = vec![self.pad as i64; b * l];
        let mut mask = vec![0i64; b * l];
        for (r, s) in seqs.iter().enumerate() {
            for (c, &t) in s.iter().enumerate() {
                ids[r * l + c] = t as i64;
                mask[r * l + c] = 1;
            }
        }
        let mut feed: Vec<(String, ort::session::SessionInputValue)> = Vec::new();
        for input in &self.inputs {
            match input {
                Input::Text(name) => {
                    let v: Vec<i64> = match name.as_str() {
                        "input_ids" => ids.clone(),
                        "attention_mask" => mask.clone(),
                        "token_type_ids" => vec![0; b * l],
                        _ => (0..b).flat_map(|_| 0..l as i64).collect(),
                    };
                    feed.push((name.clone(), Tensor::from_array(([b, l], v))?.into()));
                }
                Input::NoMedia(name, d) => {
                    feed.push((name.clone(), Tensor::from_array(([0usize, *d], Vec::<f32>::new()))?.into()));
                }
            }
        }
        let out = self.session.run(feed)?;
        let mut res = Vec::with_capacity(b);
        match self.spec.pooling {
            Pooling::Output(name) => {
                let (shape, data) = out[name].try_extract_tensor::<f32>()?;
                let d = shape[1] as usize;
                for r in 0..b {
                    res.push(data[r * d..(r + 1) * d].to_vec());
                }
            }
            Pooling::Cls | Pooling::Mean => {
                let (shape, data) = out[0].try_extract_tensor::<f32>()?;
                let (sl, d) = (shape[1] as usize, shape[2] as usize);
                for (r, s) in seqs.iter().enumerate() {
                    let row = |c: usize| &data[(r * sl + c) * d..(r * sl + c + 1) * d];
                    if self.spec.pooling == Pooling::Cls {
                        res.push(row(0).to_vec());
                    } else {
                        let mut acc = vec![0f32; d];
                        for c in 0..s.len() {
                            for (a, v) in acc.iter_mut().zip(row(c)) {
                                *a += v;
                            }
                        }
                        let n = s.len().max(1) as f32;
                        acc.iter_mut().for_each(|a| *a /= n);
                        res.push(acc);
                    }
                }
            }
        }
        for v in &mut res {
            normalize(v);
        }
        Ok(res)
    }

    /// Embeds many token sequences: sorted by length so batches pad little,
    /// at most `batch` sequences and `max_tokens` padded tokens per run.
    pub fn embed_many(&mut self, seqs: &[Vec<u32>], batch: usize, max_tokens: usize, mut progress: impl FnMut(usize)) -> Result<Vec<Vec<f32>>> {
        let mut order: Vec<usize> = (0..seqs.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(seqs[i].len()));
        let mut out: Vec<Vec<f32>> = vec![Vec::new(); seqs.len()];
        let mut i = 0;
        while i < order.len() {
            let longest = seqs[order[i]].len().max(1);
            let n = batch.min((max_tokens / longest).max(1)).min(order.len() - i);
            let group: Vec<Vec<u32>> = order[i..i + n].iter().map(|&k| seqs[k].clone()).collect();
            let embs = self.embed_ids(&group)?;
            for (k, e) in order[i..i + n].iter().zip(embs) {
                out[*k] = e;
            }
            i += n;
            progress(i);
        }
        Ok(out)
    }

    pub fn embed_texts(&mut self, texts: &[String], batch: usize) -> Result<Vec<Vec<f32>>> {
        let seqs = self.tok.encode_batch(texts)?;
        self.embed_many(&seqs, batch, 16384, |_| {})
    }
}

pub fn normalize(v: &mut [f32]) {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt();
    if n > 0.0 {
        v.iter_mut().for_each(|x| *x /= n);
    }
}

pub fn dot(a: &[f32], b: &[f32]) -> f32 {
    // Independent lanes let LLVM vectorise without reassociating a single sum.
    let mut acc = [0f32; 16];
    let chunks = a.len() / 16;
    for c in 0..chunks {
        let (x, y) = (&a[c * 16..c * 16 + 16], &b[c * 16..c * 16 + 16]);
        for k in 0..16 {
            acc[k] += x[k] * y[k];
        }
    }
    let mut s: f32 = acc.iter().sum();
    for k in chunks * 16..a.len() {
        s += a[k] * b[k];
    }
    s
}
