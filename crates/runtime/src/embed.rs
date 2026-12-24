//! The `embed` module: texts to vectors with EmbeddingGemma or multilingual-e5
//! (`embed.texts`), and the embedder the semantic search uses.
//!
//! Clients say what a text is (`query` or `document`); the runtime adds the
//! prefixes the model was trained with, so a client never depends on the model.
//! One text per run (batch 1): batching saves little on this CPU, and padded batches
//! give slightly different vectors (cosine 0.998 to the same text alone).
//! Two threads by default, which leave the machine responsive while the index is
//! built in the background ([`crate::power::index_threads`]). More threads hardly help
//! a single section (Gemma: 1.6× faster with 7 threads, 10 cores spinning give 1.4×),
//! so fast indexing runs several sections at once instead, each on its own
//! single-threaded session ([`Workers`]).

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use serde_json::{Value, json};

use emberwick_core::config::{Config, EmbedModelKind};
use emberwick_core::{files, info, tr, warn};
use emberwick_ort::ort;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::Tensor;
use tokenizers::{EncodeOptions, Override, TruncationParams};

use super::rpc::{Params, RpcError};
use super::vector;

/// Texts per `embed.texts` call.
pub const MAX_TEXTS: usize = 256;
/// Longer texts are cut before tokenizing; the model sees at most `max_len` tokens anyway.
pub const MAX_TEXT_CHARS: usize = 16 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pooling {
    /// Mean over the token states of `last_hidden_state` (the first output).
    Mean,
    /// The graph already pools (and projects) into this output.
    Output(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum DocFormat {
    /// `{prefix}{title}\n{text}`
    Prefixed(&'static str),
    /// EmbeddingGemma: `title: {title} | text: {text}`
    GemmaTitle,
}

/// One embedding model as the runtime runs it.
#[derive(Debug)]
pub struct Spec {
    pub kind: EmbedModelKind,
    /// Package in `emberwick_models::PACKAGES`.
    pub package: &'static str,
    /// Short name for the index metadata and `embed.texts` results.
    pub name: &'static str,
    folder: &'static str,
    onnx: &'static str,
    /// External weights next to the graph; ONNX Runtime opens them itself.
    data: Option<&'static str>,
    pooling: Pooling,
    query_prefix: &'static str,
    doc: DocFormat,
    /// Longest input in tokens, special tokens included.
    pub max_len: usize,
    pub dim: usize,
    /// Dimensions a vector may be cut to (Matryoshka); the first is the full size.
    pub dims: &'static [usize],
    /// Private memory of one more session in [`Workers`], measured (weights after
    /// prepacking plus what a run needs).
    worker_mb: usize,
}

pub static GEMMA: Spec = Spec {
    kind: EmbedModelKind::Gemma,
    package: "embed-gemma",
    name: "embeddinggemma-300m-q4",
    folder: "embed/embeddinggemma-300m",
    onnx: "model_q4.onnx",
    data: Some("model_q4.onnx_data"),
    pooling: Pooling::Output("sentence_embedding"),
    query_prefix: "task: search result | query: ",
    doc: DocFormat::GemmaTitle,
    max_len: 512,
    dim: 768,
    dims: &[768, 512, 256, 128],
    worker_mb: 80,
};

pub static E5: Spec = Spec {
    kind: EmbedModelKind::E5,
    package: "embed-e5",
    name: "multilingual-e5-small-q",
    folder: "embed/multilingual-e5-small",
    onnx: "model_quantized.onnx",
    data: None,
    pooling: Pooling::Mean,
    query_prefix: "query: ",
    doc: DocFormat::Prefixed("passage: "),
    max_len: 512,
    dim: 384,
    dims: &[384],
    worker_mb: 130,
};

pub fn spec(kind: EmbedModelKind) -> &'static Spec {
    match kind {
        EmbedModelKind::Gemma => &GEMMA,
        EmbedModelKind::E5 => &E5,
    }
}

/// What a text is to the model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Query,
    Document,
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

    /// Name plus the start of the graph's checksum: vectors of another model or
    /// another revision of it are never compared with these.
    pub fn model_id(&self) -> String {
        let sum = emberwick_models::Package::by_id(self.package)
            .and_then(|p| p.files.iter().find(|f| f.rel.ends_with(self.onnx)))
            .map_or("", |f| &f.sha256[..12]);
        format!("{}@{sum}", self.name)
    }

    fn dir(&self, models_dir: &Path) -> PathBuf {
        models_dir.join(self.folder.replace('/', "\\"))
    }
}

/// The model's tokenizer, also used to measure chunks in model tokens.
pub struct Tokenizer {
    inner: tokenizers::Tokenizer,
    max_len: usize,
}

impl Tokenizer {
    pub fn load(path: &Path, max_len: usize) -> Result<Self, String> {
        // Read through the guard; the tokenizer itself only parses bytes.
        let bytes = files::read(path).map_err(|e| e.to_string())?;
        let inner = tokenizers::from_bytes(&bytes).map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(Self { inner, max_len })
    }

    /// Tokens of `text` without special tokens and without truncation.
    pub fn count(&self, text: &str) -> usize {
        let opts = EncodeOptions::no_specials()
            .with_padding(Override::Off)
            .with_truncation(Override::Off);
        self.inner
            .encode(text, &opts)
            .wait()
            .map(|e| e.first().map_or(0, |e| e.len()))
            .unwrap_or(0)
    }

    /// Token ids with the model's special tokens, cut to `max_len`; whether it was cut.
    fn encode(&self, text: &str) -> Result<(Vec<u32>, bool), String> {
        let full = EncodeOptions::default()
            .with_padding(Override::Off)
            .with_truncation(Override::Off);
        let enc = self
            .inner
            .encode(text, &full)
            .wait()
            .map_err(|e| e.to_string())?;
        let ids = enc.first().map(|e| e.ids().to_vec()).unwrap_or_default();
        if ids.len() <= self.max_len {
            return Ok((ids, false));
        }
        // Truncating in the tokenizer keeps the closing special token.
        let mut trunc = TruncationParams::default();
        trunc.max_length = self.max_len;
        let cut = EncodeOptions::default()
            .with_padding(Override::Off)
            .with_truncation(trunc);
        let enc = self
            .inner
            .encode(text, &cut)
            .wait()
            .map_err(|e| e.to_string())?;
        Ok((enc.first().map(|e| e.ids().to_vec()).unwrap_or_default(), true))
    }

    fn pad_id(&self) -> u32 {
        ["<pad>", "[PAD]"]
            .iter()
            .find_map(|t| self.inner.token_to_id(t))
            .unwrap_or(0)
    }
}

/// Model and tokenizer, loaded.
pub struct Embedder {
    pub spec: &'static Spec,
    pub tok: Tokenizer,
    session: Session,
    inputs: Vec<String>,
    pad: u32,
}

/// Arena allocator for the session: the one session keeps it; the worker sessions drop
/// it, which saved ~10 MB each at the same speed.
#[derive(Clone, Copy)]
enum Arena {
    On,
    Off,
}

/// A session of the model with `threads` intra-op threads and the names of its inputs.
fn session(spec: &Spec, models_dir: &Path, ort_dll: &Path, threads: usize, arena: Arena) -> Result<(Session, Vec<String>), RpcError> {
    let dir = spec.dir(models_dir);
    let model = dir.join(spec.onnx);
    // ONNX Runtime opens the graph and its external weights itself.
    for f in std::iter::once(spec.onnx).chain(spec.data) {
        emberwick_ort::check_file(&dir.join(f))
            .map_err(|e| RpcError::unavailable(format!("{}: {e}", dir.join(f).display())))?;
    }
    let env = emberwick_ort::environment(ort_dll).map_err(|e| RpcError::unavailable(e.to_string()))?;
    // Builder errors are not Send; converting inside the closure drops them.
    let build = || -> ort::Result<Session> {
        // Spinning workers would burn cores between the runs of a slow index build.
        Session::builder(&env)?
            .with_execution_providers([ort::ep::CPU::default()
                .with_arena_allocator(matches!(arena, Arena::On))
                .build()])?
            .with_optimization_level(GraphOptimizationLevel::All)?
            .with_intra_threads(threads)?
            .with_inter_threads(1)?
            .with_intra_op_spinning(false)?
            .with_memory_pattern(false)?
            .commit_from_file(&model)
    };
    let session = build().map_err(|e| RpcError::unavailable(format!("{}: {e}", model.display())))?;
    let mut inputs = Vec::new();
    for i in session.inputs() {
        match i.name() {
            "input_ids" | "attention_mask" | "token_type_ids" => inputs.push(i.name().to_string()),
            other => {
                return Err(RpcError::unavailable(format!(
                    "{}: unbekannter Modelleingang {other}",
                    model.display()
                )));
            }
        }
    }
    Ok((session, inputs))
}

/// One text (token ids with the special tokens) through a session: a unit vector of the
/// model's full dimension.
fn infer(session: &mut Session, inputs: &[String], spec: &Spec, ids: &[u32]) -> Result<Vec<f32>, String> {
    let l = ids.len();
    let mut run = || -> ort::Result<Vec<f32>> {
        let mut feed: Vec<(String, ort::session::SessionInputValue)> = Vec::new();
        for name in inputs {
            let v: Vec<i64> = match name.as_str() {
                "input_ids" => ids.iter().map(|&t| t as i64).collect(),
                "attention_mask" => vec![1; l],
                _ => vec![0; l],
            };
            feed.push((name.clone(), Tensor::from_array(([1usize, l], v))?.into()));
        }
        let out = session.run(feed)?;
        Ok(match spec.pooling {
            Pooling::Output(name) => {
                let (_, data) = out[name].try_extract_tensor::<f32>()?;
                data.to_vec()
            }
            Pooling::Mean => {
                let (shape, data) = out[0].try_extract_tensor::<f32>()?;
                let d = shape.get(2).copied().unwrap_or(0).max(0) as usize;
                let mut acc = vec![0f32; d];
                for row in data.chunks_exact(d.max(1)).take(l) {
                    acc.iter_mut().zip(row).for_each(|(a, x)| *a += x);
                }
                acc.iter_mut().for_each(|a| *a /= l.max(1) as f32);
                acc
            }
        })
    };
    let mut v = run().map_err(|e| e.to_string())?;
    if v.len() != spec.dim {
        return Err(format!("Das Modell lieferte {} statt {} Dimensionen.", v.len(), spec.dim));
    }
    vector::normalize(&mut v);
    Ok(v)
}

impl Embedder {
    pub fn load(spec: &'static Spec, models_dir: &Path, ort_dll: &Path, threads: usize) -> Result<Self, RpcError> {
        let dir = spec.dir(models_dir);
        let tok = Tokenizer::load(&dir.join("tokenizer.json"), spec.max_len).map_err(RpcError::unavailable)?;
        let (session, inputs) = session(spec, models_dir, ort_dll, threads, Arena::On)?;
        let pad = tok.pad_id();
        Ok(Self { spec, tok, session, inputs, pad })
    }

    /// A unit vector of the full dimension for a text already in the model's format;
    /// whether the text was cut to the model's length.
    pub fn embed(&mut self, text: &str) -> Result<(Vec<f32>, bool), RpcError> {
        let (mut ids, truncated) = self.tok.encode(text).map_err(RpcError::failed)?;
        if ids.is_empty() {
            ids.push(self.pad);
        }
        let v = infer(&mut self.session, &self.inputs, self.spec, &ids).map_err(RpcError::failed)?;
        Ok((v, truncated))
    }

    /// The token ids [`Embedder::embed`] would run, for [`Workers`].
    pub fn token_ids(&self, text: &str) -> Result<Vec<u32>, String> {
        let (mut ids, _) = self.tok.encode(text)?;
        if ids.is_empty() {
            ids.push(self.pad);
        }
        Ok(ids)
    }
}

/// A unit vector, or why a text got none.
pub type Embedded = Result<Vec<f32>, String>;

/// Upper bound for the memory of all [`Workers`] sessions together.
const WORKERS_MB: usize = 1024;
/// Fewer sections than this per worker do not pay for loading its session (about as
/// long as one section takes).
const SECTIONS_PER_WORKER: usize = 4;

/// Extra sessions of the model with one thread each, so a fast sync embeds as many
/// sections at once as it has workers (Gemma, 120 sections: 10 workers 33 sections/s,
/// one session with 7 threads 7 sections/s). Loaded for one sync and dropped after it,
/// since each costs [`Spec::worker_mb`] of memory.
pub struct Workers {
    spec: &'static Spec,
    sessions: Vec<Session>,
    inputs: Vec<String>,
}

impl Workers {
    /// `n` sessions, loaded in parallel (each prepacks its weights for a few hundred ms).
    pub fn load(spec: &'static Spec, models_dir: &Path, ort_dll: &Path, n: usize) -> Result<Self, RpcError> {
        let loaded: Vec<Result<(Session, Vec<String>), RpcError>> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..n.max(1))
                .map(|_| scope.spawn(|| session(spec, models_dir, ort_dll, 1, Arena::Off)))
                .collect();
            handles
                .into_iter()
                .map(|h| h.join().unwrap_or_else(|_| Err(RpcError::failed("Sitzung nicht geladen."))))
                .collect()
        });
        let mut sessions = Vec::with_capacity(loaded.len());
        let mut inputs = Vec::new();
        for l in loaded {
            let (s, i) = l?;
            sessions.push(s);
            inputs = i;
        }
        Ok(Self { spec, sessions, inputs })
    }

    pub fn len(&self) -> usize {
        self.sessions.len()
    }

    /// Unit vectors for token sequences ([`Embedder::token_ids`]), in their order; an
    /// error in `seqs` stays that error. Each worker takes the next sequence, longest
    /// first, so none is left with a long one at the end.
    pub fn embed(&mut self, seqs: &[Result<Vec<u32>, String>]) -> Vec<Embedded> {
        let mut order: Vec<usize> = (0..seqs.len()).filter(|&i| seqs[i].is_ok()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(seqs[i].as_ref().map_or(0, Vec::len)));
        let next = AtomicUsize::new(0);
        let (spec, inputs) = (self.spec, &self.inputs);
        let done: Vec<Vec<(usize, Embedded)>> = std::thread::scope(|scope| {
            let handles: Vec<_> = self
                .sessions
                .iter_mut()
                .take(order.len())
                .map(|session| {
                    let (next, order) = (&next, &order);
                    let work = move || {
                        let mut out = Vec::new();
                        while let Some(&i) = order.get(next.fetch_add(1, Ordering::Relaxed)) {
                            if let Ok(ids) = &seqs[i] {
                                out.push((i, infer(session, inputs, spec, ids)));
                            }
                        }
                        out
                    };
                    std::thread::Builder::new().name("embed-worker".into()).spawn_scoped(scope, work)
                })
                .collect();
            handles
                .into_iter()
                .map(|h| match h {
                    Ok(h) => h.join().unwrap_or_default(),
                    Err(_) => Vec::new(),
                })
                .collect()
        });
        let mut out: Vec<Embedded> = seqs
            .iter()
            .map(|s| match s {
                Ok(_) => Err("nicht eingebettet".to_string()),
                Err(e) => Err(e.clone()),
            })
            .collect();
        for (i, v) in done.into_iter().flatten() {
            out[i] = v;
        }
        out
    }
}

impl Drop for Workers {
    fn drop(&mut self) {
        self.sessions.clear();
        // Hundreds of MB were in use a moment ago; give them back to Windows now.
        emberwick_speech::diag::compact_heap();
    }
}

/// How many [`Workers`] a sync with `pending` sections gets: what the settings allow
/// ([`crate::power::index_workers`]), at least a few sections each, and no more than
/// [`WORKERS_MB`] or a quarter of the free memory. 1 or less means no workers.
pub fn workers_for(cfg: &Config, pending: usize) -> usize {
    let mb = spec(cfg.runtime.embed.model).worker_mb.max(1);
    let memory = (WORKERS_MB.min(crate::power::available_mb() / 4) / mb).max(1);
    crate::power::index_workers(cfg)
        .min(pending / SECTIONS_PER_WORKER)
        .min(memory)
}

/// The workers for the model the settings name.
pub fn load_workers(cfg: &Config, n: usize) -> Result<Workers, RpcError> {
    Workers::load(
        spec(cfg.runtime.embed.model),
        &emberwick_core::paths::models_dir(),
        &emberwick_core::paths::ort_dll(),
        n,
    )
}

/// The workers of one sync: planned for its pending sections, loaded on first use.
#[derive(Default)]
pub struct Parallel {
    want: usize,
    workers: Option<Workers>,
}

impl Parallel {
    /// Sections per batch for `pending` of them with these settings; `None`: one at a
    /// time on the model itself.
    pub fn plan(&mut self, cfg: &Config, pending: usize) -> Option<usize> {
        self.want = workers_for(cfg, pending);
        // A few sections per worker and batch, so the slowest one finishes soon after the
        // others; a stop still waits only about a second.
        (self.want > 1).then_some(self.want * SECTIONS_PER_WORKER)
    }

    /// The planned workers, loaded now if needed; `None` without (planned so, or loading
    /// failed: then the sync goes on one section at a time).
    pub fn workers(&mut self, cfg: &Config) -> Option<&mut Workers> {
        if self.want > 1 && self.workers.is_none() {
            let started = std::time::Instant::now();
            match load_workers(cfg, self.want) {
                Ok(w) => {
                    info!(
                        "Einbetten mit {} Arbeitern, geladen in {} ms",
                        w.len(),
                        started.elapsed().as_millis()
                    );
                    self.workers = Some(w);
                }
                Err(e) => {
                    warn!("Arbeiter zum Einbetten nicht geladen: {}", e.message);
                    self.want = 1;
                }
            }
        }
        self.workers.as_mut()
    }
}

/// Loads the model the settings name, for the `embed` service.
pub fn load(cfg: &Config) -> Result<Embedder, RpcError> {
    Embedder::load(
        spec(cfg.runtime.embed.model),
        &emberwick_core::paths::models_dir(),
        &emberwick_core::paths::ort_dll(),
        crate::power::index_threads(cfg),
    )
}

/// The model the settings name; vectors of another one are made again.
pub fn key(cfg: &Config) -> String {
    spec(cfg.runtime.embed.model).model_id()
}

/// Settings the loaded session depends on: another model or another number of threads
/// means loading again, the vectors stay.
pub fn service_key(cfg: &Config) -> String {
    format!("{}#{}", key(cfg), crate::power::index_threads(cfg))
}

/// `embed.texts`, validated.
pub struct Request {
    pub texts: Vec<String>,
    pub titles: Vec<String>,
    pub kind: Kind,
    pub dims: Option<usize>,
    pub f32: bool,
}

pub fn parse(p: &Params) -> Result<Request, RpcError> {
    let texts = p.str_list("texts")?.ok_or_else(|| {
        RpcError::invalid_params(tr!("„texts“ fehlt.", "\"texts\" is missing."))
    })?;
    if texts.is_empty() || texts.len() > MAX_TEXTS {
        return Err(RpcError::invalid_params(tr!(
            "„texts“ braucht 1 bis {max} Texte.",
            "\"texts\" needs 1 to {max} texts.",
            max = MAX_TEXTS
        )));
    }
    let kind = match p.str("kind")?.unwrap_or("document") {
        "query" => Kind::Query,
        "document" => Kind::Document,
        other => {
            return Err(RpcError::invalid_params(tr!(
                "„kind“ ist „query“ oder „document“, nicht „{other}“.",
                "\"kind\" is \"query\" or \"document\", not \"{other}\".",
                other = other
            )));
        }
    };
    let titles = p.str_list("titles")?.unwrap_or_default();
    if !titles.is_empty() && titles.len() != texts.len() {
        return Err(RpcError::invalid_params(tr!(
            "„titles“ braucht so viele Einträge wie „texts“.",
            "\"titles\" needs as many entries as \"texts\"."
        )));
    }
    let dims = p.u32("dims", 1..=4096)?.map(|d| d as usize);
    let f32 = match p.str("format")?.unwrap_or("int8") {
        "int8" => false,
        "f32" => true,
        other => {
            return Err(RpcError::invalid_params(tr!(
                "„format“ ist „int8“ oder „f32“, nicht „{other}“.",
                "\"format\" is \"int8\" or \"f32\", not \"{other}\".",
                other = other
            )));
        }
    };
    let cut = |s: String| s.chars().take(MAX_TEXT_CHARS).collect::<String>();
    Ok(Request {
        texts: texts.into_iter().map(cut).collect(),
        titles: titles.into_iter().map(cut).collect(),
        kind,
        dims,
        f32,
    })
}

/// Cuts a unit vector to `dims` (Matryoshka) and scales it back to unit length.
pub fn shorten(mut v: Vec<f32>, dims: usize) -> Vec<f32> {
    if dims < v.len() {
        v.truncate(dims);
        vector::normalize(&mut v);
    }
    v
}

/// Embeds the texts of a request in the model's format.
pub fn texts(e: &mut Embedder, req: &Request) -> Result<Value, RpcError> {
    let spec = e.spec;
    let dims = match req.dims {
        None => spec.dim,
        Some(d) if spec.dims.contains(&d) => d,
        Some(d) => {
            return Err(RpcError::invalid_params(tr!(
                "{model} liefert {dims} Dimensionen, nicht {d}.",
                "{model} gives {dims} dimensions, not {d}.",
                model = spec.name,
                dims = spec.dims.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", "),
                d = d
            )));
        }
    };
    let mut vectors = Vec::with_capacity(req.texts.len());
    let mut scales = Vec::with_capacity(req.texts.len());
    let mut truncated = Vec::with_capacity(req.texts.len());
    for (i, text) in req.texts.iter().enumerate() {
        let input = match req.kind {
            Kind::Query => spec.query_text(text),
            Kind::Document => spec.doc_text(req.titles.get(i).map_or("", String::as_str), text),
        };
        let (v, cut) = e.embed(&input)?;
        let v = shorten(v, dims);
        truncated.push(cut);
        if req.f32 {
            vectors.push(json!(v));
        } else {
            let (q, scale) = vector::quantize(&v);
            vectors.push(json!(q));
            scales.push(scale);
        }
    }
    let mut out = json!({
        "model": spec.name,
        "dims": dims,
        "format": if req.f32 { "f32" } else { "int8" },
        "vectors": vectors,
        "truncated": truncated,
    });
    if !req.f32 {
        out["scales"] = json!(scales);
    }
    Ok(out)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use emberwick_core::test_assets;

    /// The embedder of `spec` if its model and ONNX Runtime are there.
    pub fn embedder(spec: &'static Spec) -> Option<Embedder> {
        files::init_for_tests();
        let models = emberwick_core::paths::models_dir();
        let ort = emberwick_core::paths::ort_dll();
        let group = match spec.kind {
            EmbedModelKind::Gemma => test_assets::EMBED_GEMMA,
            EmbedModelKind::E5 => test_assets::EMBED_E5,
        };
        let dir = spec.dir(&models);
        if !test_assets::available(&[
            (test_assets::ORT, &ort),
            (group, &dir.join(spec.onnx)),
            (group, &dir.join("tokenizer.json")),
        ]) {
            return None;
        }
        let threads = crate::power::ECO_THREADS;
        Some(Embedder::load(spec, &models, &ort, threads).unwrap_or_else(|e| panic!("{}", e.message)))
    }

    #[test]
    fn prefixes_follow_the_model() {
        assert_eq!(GEMMA.query_text(" Linsen "), "task: search result | query: Linsen");
        assert_eq!(GEMMA.doc_text("", "Text"), "title: none | text: Text");
        assert_eq!(GEMMA.doc_text("Suppe", "Rezept\nText"), "title: Suppe | text: Rezept\nText");
        assert_eq!(E5.query_text("Linsen"), "query: Linsen");
        assert_eq!(E5.doc_text("Suppe", "Text"), "passage: Suppe\nText");
        assert_eq!(E5.doc_text("", "Text"), "passage: Text");
        assert!(GEMMA.model_id().starts_with("embeddinggemma-300m-q4@ad1dfee81a70"));
        assert!(E5.model_id().starts_with("multilingual-e5-small-q@f80102d3f2a1"));
    }

    #[test]
    fn parameters_are_checked_before_any_model_loads() {
        let parse_json = |v: Value| {
            let map = v.as_object().unwrap().clone();
            parse(&Params::new(&map)).map(|r| (r.texts.len(), r.kind))
        };
        assert_eq!(parse_json(json!({"texts": ["a", "b"]})).unwrap(), (2, Kind::Document));
        assert_eq!(parse_json(json!({"texts": ["a"], "kind": "query"})).unwrap().1, Kind::Query);
        assert!(parse_json(json!({})).is_err());
        assert!(parse_json(json!({"texts": []})).is_err());
        assert!(parse_json(json!({"texts": [1]})).is_err());
        assert!(parse_json(json!({"texts": ["a"], "kind": "other"})).is_err());
        assert!(parse_json(json!({"texts": ["a"], "titles": ["x", "y"]})).is_err());
        assert!(parse_json(json!({"texts": ["a"], "format": "bits"})).is_err());
    }

    #[test]
    fn shortened_vectors_stay_unit_length() {
        let mut v: Vec<f32> = (0..768).map(|i| (i % 13) as f32 - 6.0).collect();
        vector::normalize(&mut v);
        let s = shorten(v, 256);
        assert_eq!(s.len(), 256);
        let n: f32 = s.iter().map(|x| x * x).sum();
        assert!((n - 1.0).abs() < 1e-4);
    }

    fn ranks_the_matching_text_first(spec: &'static Spec) {
        let Some(mut e) = embedder(spec) else {
            return;
        };
        let docs = [
            ("Linsensuppe", "Rote Linsen mit Karotten, Kreuzkümmel und Zitrone kochen."),
            ("Steuererklärung", "Belege für das Finanzamt sammeln und die Frist im Juli beachten."),
            ("Fahrrad", "Die Kette ölen und den Reifendruck vor der Tour prüfen."),
        ];
        let vecs: Vec<Vec<f32>> = docs
            .iter()
            .map(|(t, x)| e.embed(&spec.doc_text(t, x)).unwrap().0)
            .collect();
        for (query, want) in [
            ("What should I cook with lentils?", 0),
            ("Wann muss ich meine Steuern abgeben?", 1),
            ("bike maintenance", 2),
        ] {
            let (q, _) = e.embed(&spec.query_text(query)).unwrap();
            let best = vecs
                .iter()
                .enumerate()
                .max_by(|a, b| {
                    let da: f32 = a.1.iter().zip(&q).map(|(x, y)| x * y).sum();
                    let db: f32 = b.1.iter().zip(&q).map(|(x, y)| x * y).sum();
                    da.total_cmp(&db)
                })
                .unwrap()
                .0;
            assert_eq!(best, want, "{}: {query}", spec.name);
        }
        let long = "Wort ".repeat(2000);
        let (_, cut) = e.embed(&spec.doc_text("", &long)).unwrap();
        assert!(cut, "long text is cut to the model length");
    }

    /// Workers give the vectors the model gives, in the order of the texts, also when
    /// one of them could not be tokenized.
    fn workers_embed_like_the_model(spec: &'static Spec) {
        let Some(mut e) = embedder(spec) else {
            return;
        };
        let texts = [
            spec.doc_text("Linsensuppe", "Rote Linsen mit Karotten, Kreuzkümmel und Zitrone kochen."),
            spec.doc_text("", "Kurz."),
            spec.doc_text("Fahrrad", &"Die Kette ölen und den Reifendruck vor der Tour prüfen. ".repeat(20)),
            spec.query_text("bike maintenance"),
            spec.doc_text("Steuer", "Belege sammeln."),
        ];
        let mut seqs: Vec<Result<Vec<u32>, String>> = texts.iter().map(|t| e.token_ids(t)).collect();
        seqs.insert(2, Err("kaputt".into()));
        let models = emberwick_core::paths::models_dir();
        let mut w = Workers::load(spec, &models, &emberwick_core::paths::ort_dll(), 3).unwrap_or_else(|e| panic!("{}", e.message));
        assert_eq!(w.len(), 3);
        let got = w.embed(&seqs);
        assert_eq!(got.len(), seqs.len());
        assert_eq!(got[2], Err("kaputt".to_string()));
        let got: Vec<Vec<f32>> = got.into_iter().filter_map(Result::ok).collect();
        for (text, v) in texts.iter().zip(&got) {
            let (want, _) = e.embed(text).unwrap();
            let dot: f32 = want.iter().zip(v).map(|(a, b)| a * b).sum();
            assert!(dot > 0.999, "{}: {dot} for {text}", spec.name);
        }
    }

    #[test]
    fn gemma_workers_embed_like_the_model() {
        workers_embed_like_the_model(&GEMMA);
    }

    #[test]
    fn e5_workers_embed_like_the_model() {
        workers_embed_like_the_model(&E5);
    }

    #[test]
    fn workers_only_pay_off_for_many_sections() {
        use emberwick_core::config::IndexSpeed;
        let mut cfg = Config::default();
        assert!(workers_for(&cfg, 1000) <= 1, "economical indexing has none");
        cfg.runtime.index.speed = IndexSpeed::Fast;
        assert_eq!(workers_for(&cfg, SECTIONS_PER_WORKER - 1), 0);
        let many = workers_for(&cfg, 1000);
        assert!((1..=crate::power::fast_cores()).contains(&many), "{many}");
        assert!(many * GEMMA.worker_mb <= WORKERS_MB.max(GEMMA.worker_mb));
        let mut p = Parallel::default();
        assert_eq!(p.plan(&cfg, 2), None, "two sections run on the model itself");
        assert!(p.workers(&cfg).is_none());
        if many > 1 {
            assert_eq!(p.plan(&cfg, 1000), Some(many * SECTIONS_PER_WORKER));
        }
    }

    #[test]
    fn gemma_ranks_the_matching_text_first() {
        ranks_the_matching_text_first(&GEMMA);
    }

    #[test]
    fn e5_ranks_the_matching_text_first() {
        ranks_the_matching_text_first(&E5);
    }
}
