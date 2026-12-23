//! Open-vocabulary keyword spotting with a streaming zipformer transducer
//! (sherpa-onnx KWS models), on plain ONNX Runtime.
//!
//! Re-implements what sherpa-onnx does in C++ (`keyword-spotter-transducer-impl.h`,
//! `transducer-keyword-decoder.cc`, `context-graph.cc`): Kaldi fbank →
//! encoder chunk with cached states → modified beam search whose hypotheses
//! walk an Aho-Corasick graph of the keyword token sequences. A keyword fires
//! when the best hypothesis completes one, the mean token probability reaches
//! the keyword's threshold, and at least one blank followed it.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use ort::session::Session;
use ort::value::{DynValue, Tensor, TensorRef};

use crate::fbank::Fbank;
use crate::ortrt::{self, SessionOpts};

// ------------------------------------------------------------ context graph

#[derive(Debug, Clone)]
struct Node {
    token: i32,
    token_score: f32,
    node_score: f32,
    output_score: f32,
    level: usize,
    ac_threshold: f32,
    is_end: bool,
    phrase: String,
    next: HashMap<i32, usize>,
    fail: usize,
    output: Option<usize>,
}

const ROOT: usize = 0;

pub struct ContextGraph {
    nodes: Vec<Node>,
}

#[derive(Debug, Clone)]
pub struct Keyword {
    pub phrase: String,
    pub tokens: Vec<i32>,
    /// Boost per token while the hypothesis follows the keyword.
    pub boost: f32,
    /// Minimum mean token probability to fire.
    pub threshold: f32,
}

impl ContextGraph {
    pub fn new(keywords: &[Keyword]) -> Self {
        let root = Node {
            token: -1,
            token_score: 0.0,
            node_score: 0.0,
            output_score: 0.0,
            level: 0,
            ac_threshold: 0.0,
            is_end: false,
            phrase: String::new(),
            next: HashMap::new(),
            fail: ROOT,
            output: None,
        };
        let mut g = Self { nodes: vec![root] };
        for kw in keywords {
            let mut node = ROOT;
            let n = kw.tokens.len();
            for (j, &tok) in kw.tokens.iter().enumerate() {
                let last = j + 1 == n;
                if let Some(&child) = g.nodes[node].next.get(&tok) {
                    let ts = kw.boost.max(g.nodes[child].token_score);
                    let ns = g.nodes[node].node_score + ts;
                    let c = &mut g.nodes[child];
                    c.token_score = ts;
                    c.node_score = ns;
                    c.is_end = last || c.is_end;
                    c.output_score = if c.is_end { ns } else { 0.0 };
                    if last {
                        c.phrase = kw.phrase.clone();
                        c.ac_threshold = kw.threshold;
                    }
                    node = child;
                } else {
                    let ns = g.nodes[node].node_score + kw.boost;
                    let child = g.nodes.len();
                    g.nodes.push(Node {
                        token: tok,
                        token_score: kw.boost,
                        node_score: ns,
                        output_score: if last { ns } else { 0.0 },
                        level: j + 1,
                        ac_threshold: if last { kw.threshold } else { 0.0 },
                        is_end: last,
                        phrase: if last { kw.phrase.clone() } else { String::new() },
                        next: HashMap::new(),
                        fail: ROOT,
                        output: None,
                    });
                    g.nodes[node].next.insert(tok, child);
                    node = child;
                }
            }
        }
        g.fill_fail_output();
        g
    }

    fn fill_fail_output(&mut self) {
        let mut queue = std::collections::VecDeque::new();
        let first: Vec<usize> = self.nodes[ROOT].next.values().copied().collect();
        for c in first {
            self.nodes[c].fail = ROOT;
            queue.push_back(c);
        }
        while let Some(cur) = queue.pop_front() {
            let children: Vec<(i32, usize)> = self.nodes[cur].next.iter().map(|(&t, &c)| (t, c)).collect();
            for (tok, child) in children {
                let mut fail = self.nodes[cur].fail;
                if let Some(&f) = self.nodes[fail].next.get(&tok) {
                    fail = f;
                } else {
                    fail = self.nodes[fail].fail;
                    while !self.nodes[fail].next.contains_key(&tok) {
                        fail = self.nodes[fail].fail;
                        if self.nodes[fail].token == -1 {
                            break;
                        }
                    }
                    if let Some(&f) = self.nodes[fail].next.get(&tok) {
                        fail = f;
                    }
                }
                self.nodes[child].fail = fail;
                let mut output = Some(fail);
                while let Some(o) = output {
                    if self.nodes[o].is_end {
                        break;
                    }
                    let f = self.nodes[o].fail;
                    output = if self.nodes[f].token == -1 && !self.nodes[f].is_end { None } else { Some(f) };
                    if output.is_none() {
                        break;
                    }
                }
                let add = output.map(|o| self.nodes[o].output_score).unwrap_or(0.0);
                self.nodes[child].output = output;
                self.nodes[child].output_score += add;
                queue.push_back(child);
            }
        }
    }

    /// Strict-mode step: (score delta, new state).
    fn forward(&self, state: usize, token: i32) -> (f32, usize) {
        let (node, score) = if let Some(&n) = self.nodes[state].next.get(&token) {
            (n, self.nodes[n].token_score)
        } else {
            let mut n = self.nodes[state].fail;
            while !self.nodes[n].next.contains_key(&token) {
                n = self.nodes[n].fail;
                if self.nodes[n].token == -1 {
                    break;
                }
            }
            if let Some(&c) = self.nodes[n].next.get(&token) {
                n = c;
            }
            (n, self.nodes[n].node_score - self.nodes[state].node_score)
        };
        (score + self.nodes[node].output_score, node)
    }

    fn matched(&self, state: usize) -> Option<usize> {
        if self.nodes[state].is_end { Some(state) } else { self.nodes[state].output }
    }
}

// ------------------------------------------------------------ model

pub struct KwsModel {
    encoder: Session,
    decoder: Session,
    joiner: Session,
    /// Feature frames per encoder call (incl. right context) and the shift.
    chunk: usize,
    shift: usize,
    context: usize,
    vocab: usize,
    unk: i32,
    state_inputs: Vec<String>,
    enc_outputs: Vec<String>,
    state_init: Vec<(Vec<i64>, bool)>,
    pub tokens: HashMap<String, i32>,
    pub id2tok: Vec<String>,
}

fn meta_usize(s: &Session, key: &str) -> Result<usize> {
    ortrt::meta(s, key).with_context(|| format!("metadata {key} missing"))?.trim().parse().map_err(|e| anyhow!("{key}: {e}"))
}

impl KwsModel {
    pub fn load(dir: &Path, int8: bool, opts: SessionOpts) -> Result<Self> {
        let suffix = if int8 { ".int8.onnx" } else { ".onnx" };
        let find = |prefix: &str| -> Result<std::path::PathBuf> {
            for e in std::fs::read_dir(dir)? {
                let p = e?.path();
                let name = p.file_name().unwrap().to_string_lossy().to_string();
                let is_int8 = name.ends_with(".int8.onnx");
                if name.starts_with(prefix) && name.ends_with(suffix) && is_int8 == int8 {
                    return Ok(p);
                }
            }
            bail!("no {prefix}*{suffix} in {}", dir.display())
        };
        let encoder = ortrt::load_session(&find("encoder")?, opts)?;
        let decoder = ortrt::load_session(&find("decoder")?, opts)?;
        let joiner = ortrt::load_session(&find("joiner")?, opts)?;
        let chunk = meta_usize(&encoder, "T")?;
        let shift = meta_usize(&encoder, "decode_chunk_len")?;
        let context = meta_usize(&decoder, "context_size")?;
        let vocab = meta_usize(&decoder, "vocab_size")?;

        let mut state_inputs = Vec::new();
        let mut state_init = Vec::new();
        for i in encoder.inputs().iter().skip(1) {
            let shape: Vec<i64> = i.dtype().tensor_shape().map(|s| s.iter().map(|&d| if d < 0 { 1 } else { d }).collect()).unwrap_or_default();
            let is_i64 = matches!(i.dtype().tensor_type(), Some(ort::value::TensorElementType::Int64));
            state_inputs.push(i.name().to_string());
            state_init.push((shape, is_i64));
        }

        let text = std::fs::read_to_string(dir.join("tokens.txt"))?;
        let mut tokens = HashMap::new();
        let mut id2tok = vec![String::new(); vocab];
        for line in text.lines() {
            let mut it = line.rsplitn(2, ' ');
            let (Some(id), Some(tok)) = (it.next(), it.next()) else { continue };
            let id: i32 = id.parse()?;
            if (id as usize) < vocab {
                id2tok[id as usize] = tok.to_string();
            }
            tokens.insert(tok.to_string(), id);
        }
        let unk = tokens.get("<unk>").copied().unwrap_or(-1);
        let enc_outputs = encoder.outputs().iter().map(|o| o.name().to_string()).collect();
        Ok(Self { encoder, decoder, joiner, chunk, shift, context, vocab, unk, state_inputs, enc_outputs, state_init, tokens, id2tok })
    }

    fn init_states(&self) -> Result<Vec<DynValue>> {
        let mut v = Vec::with_capacity(self.state_init.len());
        for (shape, is_i64) in &self.state_init {
            let n: usize = shape.iter().product::<i64>() as usize;
            let dims: Vec<usize> = shape.iter().map(|&d| d as usize).collect();
            if *is_i64 {
                v.push(Tensor::from_array((dims, vec![0i64; n]))?.into_dyn());
            } else {
                v.push(Tensor::from_array((dims, vec![0f32; n]))?.into_dyn());
            }
        }
        Ok(v)
    }

    /// Parses lines like `▁HE Y ▁J AR VI S :1.5 #0.25 @hey_jarvis`
    /// (sherpa-onnx keyword file format, tokens already BPE-encoded).
    pub fn parse_keywords(&self, text: &str, default_boost: f32, default_threshold: f32) -> Result<Vec<Keyword>> {
        let mut out = Vec::new();
        for line in text.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with("//")) {
            let mut kw = Keyword { phrase: String::new(), tokens: Vec::new(), boost: default_boost, threshold: default_threshold };
            for part in line.split_whitespace() {
                if let Some(v) = part.strip_prefix(':') {
                    kw.boost = v.parse()?;
                } else if let Some(v) = part.strip_prefix('#') {
                    kw.threshold = v.parse()?;
                } else if let Some(v) = part.strip_prefix('@') {
                    kw.phrase = v.to_string();
                } else {
                    let id = *self.tokens.get(part).with_context(|| format!("unknown token {part:?}"))?;
                    kw.tokens.push(id);
                }
            }
            if kw.phrase.is_empty() {
                kw.phrase = line.split_whitespace().filter(|p| !p.starts_with([':', '#', '@'])).collect::<Vec<_>>().join("");
            }
            out.push(kw);
        }
        Ok(out)
    }
}

// ------------------------------------------------------------ stream

#[derive(Clone)]
struct Hyp {
    ys: Vec<i64>,
    probs: Vec<f32>,
    log_prob: f64,
    state: usize,
    trailing_blanks: usize,
}

#[derive(Debug, Clone)]
pub struct Detection {
    pub phrase: String,
    /// Feature frame (10 ms) at which the keyword fired.
    pub frame: usize,
}

pub struct KwsStream {
    pub model: KwsModel,
    graph: ContextGraph,
    fbank: Fbank,
    feats: Vec<f32>,
    /// Absolute index of `feats[0]` in feature frames.
    feats_offset: usize,
    states: Vec<DynValue>,
    hyps: Vec<Hyp>,
    /// Feature frames consumed by the encoder so far (start of next chunk).
    processed: usize,
    pub num_trailing_blanks: usize,
    pub beam: usize,
}

impl KwsStream {
    pub fn new(model: KwsModel, keywords: &[Keyword]) -> Result<Self> {
        let states = model.init_states()?;
        let mut s = Self {
            graph: ContextGraph::new(keywords),
            fbank: Fbank::new(80, true),
            feats: Vec::new(),
            feats_offset: 0,
            states,
            hyps: Vec::new(),
            processed: 0,
            num_trailing_blanks: 1,
            beam: 4,
            model,
        };
        s.reset_hyps();
        Ok(s)
    }

    fn blank_hyp(&self) -> Hyp {
        let mut ys = vec![-1i64; self.model.context];
        *ys.last_mut().unwrap() = 0;
        Hyp { ys, probs: Vec::new(), log_prob: 0.0, state: ROOT, trailing_blanks: 0 }
    }

    fn reset_hyps(&mut self) {
        self.hyps = vec![self.blank_hyp()];
    }

    /// What sherpa's `reset_stream` does: new decoder and encoder state, same
    /// position in the audio.
    pub fn reset(&mut self) -> Result<()> {
        self.reset_hyps();
        self.states = self.model.init_states()?;
        Ok(())
    }

    /// Feeds samples in [-1, 1]; returns detections.
    pub fn accept(&mut self, samples: &[f32]) -> Result<Vec<Detection>> {
        self.fbank.accept(samples, &mut self.feats);
        let dim = self.fbank.dim();
        let mut out = Vec::new();
        loop {
            let avail = self.feats_offset + self.feats.len() / dim;
            // Same readiness rule as sherpa's IsReady().
            if self.processed + self.model.chunk >= avail {
                break;
            }
            // Sherpa resets after ~1.5 s without any token on the best path.
            let best_blanks = self.hyps.iter().max_by(|a, b| a.log_prob.total_cmp(&b.log_prob)).map(|h| h.trailing_blanks).unwrap_or(0);
            if best_blanks as f32 * 0.04 > 1.5 {
                self.reset()?;
            }
            let start = (self.processed - self.feats_offset) * dim;
            let x = self.feats[start..start + self.model.chunk * dim].to_vec();
            let chunk_start = self.processed;
            self.processed += self.model.shift;
            self.decode_chunk(&x, chunk_start, &mut out)?;
            let drop = self.processed - self.feats_offset;
            self.feats.drain(..drop * dim);
            self.feats_offset = self.processed;
        }
        Ok(out)
    }

    fn decode_chunk(&mut self, x: &[f32], chunk_start: usize, out: &mut Vec<Detection>) -> Result<()> {
        let m = &mut self.model;
        let mut inputs: Vec<(String, ort::session::SessionInputValue)> = Vec::with_capacity(1 + self.states.len());
        inputs.push(("x".into(), TensorRef::from_array_view(([1usize, m.chunk, 80], x))?.into_dyn().into()));
        let states = std::mem::take(&mut self.states);
        for (name, v) in m.state_inputs.iter().zip(states) {
            inputs.push((name.clone(), v.into()));
        }
        let mut res = m.encoder.run(inputs).map_err(|e| anyhow!("encoder: {e}"))?;
        let out_names = &m.enc_outputs;
        let enc = res.remove(&out_names[0]).unwrap();
        for name in &out_names[1..] {
            self.states.push(res.remove(name).with_context(|| format!("missing {name}"))?);
        }
        drop(res);
        let (eshape, enc_data) = enc.try_extract_tensor::<f32>()?;
        let (t_out, dim) = (eshape[1] as usize, eshape[2] as usize);
        let enc_data = enc_data.to_vec();
        for t in 0..t_out {
            // Output frames are 4 feature frames (40 ms) apart.
            self.decode_frame(&enc_data[t * dim..(t + 1) * dim], chunk_start + (t + 1) * 4, out)?;
        }
        Ok(())
    }

    fn decode_frame(&mut self, enc: &[f32], frame: usize, out: &mut Vec<Detection>) -> Result<()> {
        let m = &mut self.model;
        let n = self.hyps.len();
        let ctx = m.context;
        let mut y = Vec::with_capacity(n * ctx);
        for h in &self.hyps {
            y.extend_from_slice(&h.ys[h.ys.len() - ctx..]);
        }
        let dec = m
            .decoder
            .run(ort::inputs!["y" => TensorRef::from_array_view(([n, ctx], &y[..]))?])
            .map_err(|e| anyhow!("decoder: {e}"))?;
        let (dshape, dec_out) = dec[0].try_extract_tensor::<f32>()?;
        let ddim = dshape[1] as usize;
        let dec_out = dec_out.to_vec();
        drop(dec);
        let mut enc_rep = Vec::with_capacity(n * enc.len());
        for _ in 0..n {
            enc_rep.extend_from_slice(enc);
        }
        let jo = m
            .joiner
            .run(ort::inputs![
                "encoder_out" => TensorRef::from_array_view(([n, enc.len()], &enc_rep[..]))?,
                "decoder_out" => TensorRef::from_array_view(([n, ddim], &dec_out[..]))?,
            ])
            .map_err(|e| anyhow!("joiner: {e}"))?;
        let logits = jo[0].try_extract_tensor::<f32>()?.1.to_vec();
        drop(jo);
        let (v, unk) = (m.vocab, m.unk);
        // log_softmax per hypothesis.
        let mut logp = vec![0f32; n * v];
        for i in 0..n {
            let row = &logits[i * v..(i + 1) * v];
            let mx = row.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let lse = row.iter().map(|x| (x - mx).exp()).sum::<f32>().ln() + mx;
            for k in 0..v {
                logp[i * v + k] = row[k] - lse;
            }
        }
        // Top-k over (hyp, token) by accumulated log prob.
        let mut cand: Vec<(f64, usize)> = (0..n * v).map(|k| (self.hyps[k / v].log_prob + logp[k] as f64, k)).collect();
        let k = self.beam.min(cand.len());
        cand.select_nth_unstable_by(k - 1, |a, b| b.0.total_cmp(&a.0));
        cand.truncate(k);
        cand.sort_by(|a, b| b.0.total_cmp(&a.0));

        let mut next: Vec<Hyp> = Vec::with_capacity(k);
        for (score, idx) in cand {
            let (hi, tok) = (idx / v, (idx % v) as i32);
            let mut h = self.hyps[hi].clone();
            let mut ctx_score = 0f32;
            if tok != 0 && tok != unk {
                h.ys.push(tok as i64);
                h.probs.push(logp[idx].exp());
                h.trailing_blanks = 0;
                let (s, st) = self.graph.forward(h.state, tok);
                ctx_score = s;
                h.state = st;
                if self.graph.nodes[st].token == -1 {
                    // Back at the root: forget the decoder history.
                    let mut ys = vec![-1i64; ctx];
                    *ys.last_mut().unwrap() = 0;
                    h.ys = ys;
                    h.probs.clear();
                }
            } else {
                h.trailing_blanks += 1;
            }
            h.log_prob = score + ctx_score as f64;
            // Merge hypotheses with the same token sequence (log-sum-exp).
            if let Some(e) = next.iter_mut().find(|e| e.ys == h.ys) {
                let (a, b) = (e.log_prob, h.log_prob);
                let mx = a.max(b);
                e.log_prob = mx + ((a - mx).exp() + (b - mx).exp()).ln();
            } else {
                next.push(h);
            }
        }

        let best = next.iter().max_by(|a, b| a.log_prob.total_cmp(&b.log_prob)).unwrap().clone();
        let mut fired = false;
        if let Some(ms) = self.graph.matched(best.state) {
            let node = &self.graph.nodes[ms];
            let level = node.level;
            if best.probs.len() >= level && level > 0 {
                let p: f32 = best.probs[best.probs.len() - level..].iter().sum::<f32>() / level as f32;
                if best.trailing_blanks > self.num_trailing_blanks && p >= node.ac_threshold {
                    out.push(Detection { phrase: node.phrase.clone(), frame });
                    fired = true;
                }
            }
        }
        if fired {
            self.reset()?;
        } else {
            self.hyps = next;
        }
        Ok(())
    }
}
