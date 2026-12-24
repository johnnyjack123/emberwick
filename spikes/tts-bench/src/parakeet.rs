//! Parakeet TDT 0.6B v3 (int8), as in `crates/speech`: the listener that
//! scores intelligibility. Same pipeline as the app (nemo128 preprocessor,
//! FastConformer encoder, TDT greedy decoding).

use std::path::Path;

use anyhow::{Context, Result, anyhow};
use ort::session::Session;
use ort::value::TensorRef;

use crate::ortrt::{self, SessionOpts};

const MAX_TOKENS_PER_STEP: usize = 10;
const LAYERS: usize = 2;
const HIDDEN: usize = 640;
/// Encoder output rate: 8x subsampling of 10 ms features.
pub const FRAME_S: f64 = 0.08;

pub struct Parakeet {
    pre: Session,
    enc: Session,
    dec: Session,
    vocab: Vec<String>,
    blank: usize,
    targets_i64: bool,
}

#[derive(Debug, Clone)]
pub struct Word {
    pub text: String,
    /// Seconds from the start of the transcribed buffer.
    pub start: f64,
    pub end: f64,
}

impl Parakeet {
    pub fn load(dir: &Path, threads: usize) -> Result<Self> {
        let o = SessionOpts { intra_threads: threads, arena: false };
        let pre = ortrt::load_session(&dir.join("nemo128.onnx"), o)?;
        let enc = ortrt::load_session(&dir.join("encoder-model.int8.onnx"), o)?;
        let dec = ortrt::load_session(&dir.join("decoder_joint-model.int8.onnx"), SessionOpts::default())?;
        let text = std::fs::read_to_string(dir.join("vocab.txt"))?;
        let mut vocab: Vec<String> = Vec::new();
        for line in text.lines() {
            let (tok, id) = line.rsplit_once(' ').context("vocab line")?;
            let id: usize = id.parse()?;
            if id >= vocab.len() {
                vocab.resize(id + 1, String::new());
            }
            vocab[id] = tok.to_string();
        }
        let blank = vocab.iter().position(|t| t == "<blk>").context("no <blk>")?;
        let targets_i64 = dec
            .inputs()
            .iter()
            .find(|i| i.name() == "targets")
            .and_then(|i| i.dtype().tensor_type())
            .is_some_and(|t| t == ort::value::TensorElementType::Int64);
        Ok(Self { pre, enc, dec, vocab, blank, targets_i64 })
    }

    pub fn transcribe(&mut self, pcm: &[f32]) -> Result<Vec<Word>> {
        let len = [pcm.len() as i64];
        let pre = self.pre.run(ort::inputs![
            "waveforms" => TensorRef::from_array_view(([1usize, pcm.len()], pcm))?,
            "waveforms_lens" => TensorRef::from_array_view(([1usize], &len[..]))?,
        ])?;
        let (fshape, feats) = pre["features"].try_extract_tensor::<f32>()?;
        let fshape: Vec<usize> = fshape.iter().map(|&d| d as usize).collect();
        let (_, flen) = pre["features_lens"].try_extract_tensor::<i64>()?;
        let flen = [flen[0]];
        let feats = feats.to_vec();
        drop(pre);
        let enc = self.enc.run(ort::inputs![
            "audio_signal" => TensorRef::from_array_view((fshape, &feats[..]))?,
            "length" => TensorRef::from_array_view(([1usize], &flen[..]))?,
        ])?;
        let (eshape, out) = enc["outputs"].try_extract_tensor::<f32>()?;
        let (_, elen) = enc["encoded_lengths"].try_extract_tensor::<i64>()?;
        let hidden = eshape[1] as usize;
        let frames = eshape[2] as usize;
        let mut tm = vec![0f32; hidden * frames];
        for h in 0..hidden {
            for t in 0..frames {
                tm[t * hidden + h] = out[h * frames + t];
            }
        }
        let valid = (elen[0].max(0) as usize).min(frames);
        drop(enc);
        let toks = self.greedy(&tm, valid, hidden)?;
        Ok(self.words(&toks))
    }

    fn greedy(&mut self, enc: &[f32], frames: usize, hidden: usize) -> Result<Vec<(usize, usize)>> {
        let mut h = vec![0f32; LAYERS * HIDDEN];
        let mut c = vec![0f32; LAYERS * HIDDEN];
        let v = self.vocab.len();
        let mut toks: Vec<(usize, usize)> = Vec::new();
        let (mut t, mut emitted) = (0usize, 0usize);
        let one = [1i32];
        while t < frames {
            let frame = &enc[t * hidden..(t + 1) * hidden];
            let last = toks.last().map(|x| x.0).unwrap_or(self.blank);
            let (t32, t64) = ([last as i32], [last as i64]);
            let targets = if self.targets_i64 {
                TensorRef::from_array_view(([1usize, 1], &t64[..]))?.into_dyn()
            } else {
                TensorRef::from_array_view(([1usize, 1], &t32[..]))?.into_dyn()
            };
            let out = self
                .dec
                .run(ort::inputs![
                    "encoder_outputs" => TensorRef::from_array_view(([1usize, hidden, 1], frame))?,
                    "targets" => targets,
                    "target_length" => TensorRef::from_array_view(([1usize], &one[..]))?,
                    "input_states_1" => TensorRef::from_array_view(([LAYERS, 1, HIDDEN], &h[..]))?,
                    "input_states_2" => TensorRef::from_array_view(([LAYERS, 1, HIDDEN], &c[..]))?,
                ])
                .map_err(|e| anyhow!("decoder: {e}"))?;
            let (_, logits) = out["outputs"].try_extract_tensor::<f32>()?;
            let token = argmax(&logits[..v]);
            let step = argmax(&logits[v..]);
            if token != self.blank {
                let (_, s1) = out["output_states_1"].try_extract_tensor::<f32>()?;
                let (_, s2) = out["output_states_2"].try_extract_tensor::<f32>()?;
                h.copy_from_slice(s1);
                c.copy_from_slice(s2);
                toks.push((token, t));
                emitted += 1;
            }
            if step > 0 {
                t += step;
                emitted = 0;
            } else if token == self.blank || emitted == MAX_TOKENS_PER_STEP {
                t += 1;
                emitted = 0;
            }
        }
        Ok(toks)
    }

    fn words(&self, toks: &[(usize, usize)]) -> Vec<Word> {
        let mut words: Vec<Word> = Vec::new();
        for &(id, t) in toks {
            let piece = &self.vocab[id];
            let time = t as f64 * FRAME_S;
            if piece.starts_with('<') {
                continue;
            }
            if let Some(rest) = piece.strip_prefix('\u{2581}') {
                words.push(Word { text: rest.to_string(), start: time, end: time + FRAME_S });
            } else if let Some(w) = words.last_mut() {
                w.text.push_str(piece);
                w.end = time + FRAME_S;
            } else {
                words.push(Word { text: piece.to_string(), start: time, end: time + FRAME_S });
            }
        }
        words
    }
}

impl Parakeet {
    /// Transcribes a whole clip (16 kHz mono) into plain text.
    pub fn text(&mut self, pcm: &[f32]) -> Result<String> {
        let words = self.transcribe(pcm)?;
        Ok(words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "))
    }
}

fn argmax(x: &[f32]) -> usize {
    let mut best = 0;
    for (i, &v) in x.iter().enumerate() {
        if v > x[best] {
            best = i;
        }
    }
    best
}
