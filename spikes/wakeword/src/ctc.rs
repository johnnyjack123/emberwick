//! Small CTC speech recognisers (icefall zipformer2 CTC exports such as
//! zipfa and ZIPA) on ONNX Runtime, and a chunker that turns a gated audio
//! stream into one continuous stream of CTC log-posteriors.
//!
//! The models are non-streaming (full attention), so the stream is cut into
//! overlapping windows: each window keeps only the frames that have at least
//! `left` seconds of past and `right` seconds of future context. That costs
//! `window / hop` times the model's real-time factor but needs no streaming
//! export and keeps one posterior per frame, which the keyword spotter needs.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use ort::session::Session;
use ort::value::TensorRef;

use crate::fbank;
use crate::ortrt::{self, SessionOpts};

pub struct CtcModel {
    session: Session,
    pub tokens: Vec<String>,
    pub blank: usize,
    /// Token that marks a word start (SentencePiece "▁"), if the model has one.
    pub sep: Option<usize>,
    /// Seconds per output frame, measured on the first run.
    pub frame_shift: f64,
}

impl CtcModel {
    pub fn load(dir: &Path, opts: SessionOpts) -> Result<Self> {
        let model = ["model.int8.onnx", "model.onnx"].iter().map(|f| dir.join(f)).find(|p| p.is_file());
        let model = model.with_context(|| format!("no model.onnx in {}", dir.display()))?;
        let session = ortrt::load_session(&model, opts)?;
        let tokens = read_tokens(&dir.join("tokens.txt"))?;
        let blank = tokens.iter().position(|t| t == "<blk>" || t == "<blank>").unwrap_or(0);
        let sep = tokens.iter().position(|t| t == "\u{2581}");
        let mut m = Self { session, tokens, blank, sep, frame_shift: 0.0 };
        // Output rate differs between exports (zipfa 50 Hz, ZIPA 25 Hz).
        let probe = vec![0f32; 16_000 * 10];
        let (_, frames, _) = m.logprobs(&probe)?;
        // Edge frames make the ratio slightly off; true shifts are 10 ms multiples.
        m.frame_shift = (10.0 / frames as f64 * 100.0).round() / 100.0;
        Ok(m)
    }

    pub fn vocab(&self) -> usize {
        self.tokens.len()
    }

    /// Log-posteriors `[frames][vocab]` for a whole buffer.
    pub fn logprobs(&mut self, samples: &[f32]) -> Result<(Vec<f32>, usize, usize)> {
        let feats = fbank::compute(samples, 80, true);
        let t = feats.len() / 80;
        if t < 10 {
            bail!("too short");
        }
        let lens = [t as i64];
        let out = self
            .session
            .run(ort::inputs![
                "x" => TensorRef::from_array_view(([1usize, t, 80], &feats[..]))?,
                "x_lens" => TensorRef::from_array_view(([1usize], &lens[..]))?,
            ])
            .map_err(|e| anyhow!("ctc run: {e}"))?;
        let (shape, lp) = out["log_probs"].try_extract_tensor::<f32>()?;
        let (_, len) = out["log_probs_len"].try_extract_tensor::<i64>()?;
        let v = shape[2] as usize;
        let frames = (len[0].max(0) as usize).min(shape[1] as usize);
        Ok((lp[..frames * v].to_vec(), frames, v))
    }

    /// Greedy CTC decoding, for checks and for logging what was heard.
    pub fn greedy(&self, lp: &[f32], frames: usize) -> String {
        let v = self.vocab();
        let mut out = String::new();
        let mut prev = usize::MAX;
        for t in 0..frames {
            let row = &lp[t * v..(t + 1) * v];
            let best = argmax(row);
            if best != prev && best != self.blank {
                let tok = &self.tokens[best];
                out.push_str(&tok.replace('\u{2581}', " "));
                if self.sep.is_none() {
                    out.push(' ');
                }
            }
            prev = best;
        }
        out.trim().to_string()
    }
}

pub fn argmax(v: &[f32]) -> usize {
    let mut best = 0;
    for (i, &x) in v.iter().enumerate() {
        if x > v[best] {
            best = i;
        }
    }
    best
}

fn read_tokens(path: &Path) -> Result<Vec<String>> {
    let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
    let mut tokens = Vec::new();
    for line in text.lines().filter(|l| !l.trim().is_empty()) {
        let (tok, id) = line.rsplit_once(' ').with_context(|| format!("bad token line {line:?}"))?;
        let id: usize = id.trim().parse()?;
        if id >= tokens.len() {
            tokens.resize(id + 1, String::new());
        }
        tokens[id] = tok.to_string();
    }
    Ok(tokens)
}

/// One CTC output frame of the continuous stream.
#[derive(Clone)]
pub struct Frame {
    pub logp: Vec<f32>,
    /// Absolute sample position of the frame centre.
    pub center: usize,
    /// Absolute sample position at which the frame became available (end
    /// of the window it was computed from); compute time comes on top.
    pub avail: usize,
    /// First frame after a gap in the gated audio: decoders reset here.
    pub region_start: bool,
}

pub struct ChunkConfig {
    pub hop: usize,
    pub left: usize,
    pub right: usize,
}

impl ChunkConfig {
    pub fn from_secs(hop: f64, left: f64, right: f64) -> Self {
        let s = |x: f64| (x * 16_000.0).round() as usize;
        Self { hop: s(hop), left: s(left), right: s(right) }
    }
    pub fn window(&self) -> usize {
        self.left + self.hop + self.right
    }
}

pub struct ChunkedCtc {
    pub model: CtcModel,
    cfg: ChunkConfig,
    /// Audio of the current region, starting at absolute `buf_pos`.
    buf: Vec<f32>,
    buf_pos: usize,
    /// Absolute position up to which frames have been emitted.
    emitted_to: usize,
    region_new: bool,
    pub windows: usize,
    pub audio_in_windows: usize,
}

impl ChunkedCtc {
    pub fn new(model: CtcModel, cfg: ChunkConfig) -> Self {
        Self { model, cfg, buf: Vec::new(), buf_pos: 0, emitted_to: 0, region_new: true, windows: 0, audio_in_windows: 0 }
    }

    /// `pos` is the absolute sample index of `samples[0]`. A jump in `pos`
    /// (the VAD gate closed and reopened) starts a new region.
    pub fn push(&mut self, samples: &[f32], pos: usize, out: &mut Vec<Frame>) -> Result<()> {
        if self.buf.is_empty() || pos != self.buf_pos + self.buf.len() {
            self.buf.clear();
            self.buf_pos = pos;
            self.emitted_to = pos;
            self.region_new = true;
        }
        self.buf.extend_from_slice(samples);
        loop {
            let end = self.buf_pos + self.buf.len();
            // Next block of new frames: [emitted_to, emitted_to + hop), needs
            // `right` samples of lookahead.
            let target = self.emitted_to + self.cfg.hop;
            if end < target + self.cfg.right {
                break;
            }
            let win_end = target + self.cfg.right;
            let win_start = self.emitted_to.saturating_sub(self.cfg.left).max(self.buf_pos);
            self.run_window(win_start, win_end, self.emitted_to, target, out)?;
            self.emitted_to = target;
            // Keep only what the next window's left context needs.
            let keep_from = self.emitted_to.saturating_sub(self.cfg.left).max(self.buf_pos);
            let drop = keep_from - self.buf_pos;
            if drop > 0 {
                self.buf.drain(..drop);
                self.buf_pos += drop;
            }
        }
        Ok(())
    }

    fn run_window(&mut self, a: usize, b: usize, keep_a: usize, keep_b: usize, out: &mut Vec<Frame>) -> Result<()> {
        let audio = &self.buf[a - self.buf_pos..b - self.buf_pos];
        self.windows += 1;
        self.audio_in_windows += audio.len();
        let (lp, frames, v) = self.model.logprobs(audio)?;
        let shift = self.model.frame_shift * 16_000.0;
        for t in 0..frames {
            let center = a + ((t as f64 + 0.5) * shift) as usize;
            if center < keep_a || center >= keep_b {
                continue;
            }
            out.push(Frame { logp: lp[t * v..(t + 1) * v].to_vec(), center, avail: b, region_start: self.region_new });
            self.region_new = false;
        }
        Ok(())
    }
}
