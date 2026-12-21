//! NVIDIA Parakeet TDT 0.6B v3 (int8 ONNX export by istupakov) on ONNX
//! Runtime, with TDT greedy decoding ported from istupakov/onnx-asr.
//!
//! Pipeline: waveform -> nemo128.onnx (log-mel, 128 bins, normalised)
//! -> encoder (FastConformer, 8x subsampling = one frame per 80 ms)
//! -> decoder_joint, called step by step.
//!
//! TDT ("token-and-duration transducer") differs from plain RNN-T in that
//! the joint network also predicts how many encoder frames to skip after each
//! step (0..4). Skipping silent/redundant frames is why decoding is cheap.

use std::path::Path;

use anyhow::{anyhow, bail, Context, Result};
use ort::session::Session;
use ort::value::TensorRef;

use crate::engine::{SpeechEngine, Transcript};
use crate::ortrt::{self, SessionOpts};

/// Upper bound of tokens emitted on one frame before we force progress;
/// same default as NeMo / onnx-asr, protects against runaway loops.
const MAX_TOKENS_PER_STEP: usize = 10;
const DECODER_LAYERS: usize = 2;
const DECODER_HIDDEN: usize = 640;

pub struct ParakeetEngine {
    preprocessor: Session,
    encoder: Session,
    decoder: Session,
    vocab: Vec<String>,
    blank: usize,
    /// decoder_joint takes int32 or int64 targets depending on the export.
    targets_i64: bool,
    name: String,
}

impl ParakeetEngine {
    pub fn new(dir: &Path, threads: usize) -> Result<Self> {
        let opts = SessionOpts { intra_threads: threads, arena: false };
        let preprocessor = ortrt::load_session(&dir.join("nemo128.onnx"), opts)?;
        let encoder = ortrt::load_session(&dir.join("encoder-model.int8.onnx"), opts)?;
        // The decoder runs once per output step on tiny tensors; extra
        // threads only add synchronisation overhead.
        let decoder =
            ortrt::load_session(&dir.join("decoder_joint-model.int8.onnx"), SessionOpts { intra_threads: 1, arena: false })?;

        let vocab_text = std::fs::read_to_string(dir.join("vocab.txt")).context("vocab.txt")?;
        let mut vocab: Vec<String> = Vec::new();
        for line in vocab_text.lines() {
            let (tok, id) = line.rsplit_once(' ').ok_or_else(|| anyhow!("bad vocab line {line:?}"))?;
            let id: usize = id.parse()?;
            if id >= vocab.len() {
                vocab.resize(id + 1, String::new());
            }
            // SentencePiece marks word starts with U+2581.
            vocab[id] = tok.replace('\u{2581}', " ");
        }
        let blank = vocab.iter().position(|t| t == "<blk>").ok_or_else(|| anyhow!("no <blk> in vocab"))?;
        let targets_i64 = decoder
            .inputs()
            .iter()
            .find(|i| i.name() == "targets")
            .and_then(|i| i.dtype().tensor_type())
            .map(|t| t == ort::value::TensorElementType::Int64)
            .unwrap_or(false);
        Ok(Self {
            preprocessor,
            encoder,
            decoder,
            vocab,
            blank,
            targets_i64,
            name: "parakeet/tdt-0.6b-v3-int8".into(),
        })
    }

    pub fn sessions(&self) -> [(&'static str, &Session); 3] {
        [("preprocessor", &self.preprocessor), ("encoder", &self.encoder), ("decoder_joint", &self.decoder)]
    }

    /// Returns encoder output as `[frames][hidden]` (row-major, frames first).
    fn encode(&mut self, pcm: &[f32]) -> Result<(Vec<f32>, usize, usize)> {
        let len = [pcm.len() as i64];
        let pre = self
            .preprocessor
            .run(ort::inputs![
                "waveforms" => TensorRef::from_array_view(([1usize, pcm.len()], pcm))?,
                "waveforms_lens" => TensorRef::from_array_view(([1usize], &len[..]))?,
            ])
            .map_err(|e| anyhow!("preprocessor: {e}"))?;
        let (fshape, feats) = pre["features"].try_extract_tensor::<f32>()?;
        let fshape: Vec<usize> = fshape.iter().map(|&d| d as usize).collect();
        let (_, flen) = pre["features_lens"].try_extract_tensor::<i64>()?;
        let flen = [flen[0]];
        let feats = feats.to_vec();
        drop(pre);

        let enc = self
            .encoder
            .run(ort::inputs![
                "audio_signal" => TensorRef::from_array_view((fshape.clone(), &feats[..]))?,
                "length" => TensorRef::from_array_view(([1usize], &flen[..]))?,
            ])
            .map_err(|e| anyhow!("encoder: {e}"))?;
        let (eshape, out) = enc["outputs"].try_extract_tensor::<f32>()?;
        let (_, elen) = enc["encoded_lengths"].try_extract_tensor::<i64>()?;
        // Encoder output is [1, hidden, frames]; transpose once so each
        // decoder step can take a contiguous frame.
        if eshape.len() != 3 {
            bail!("unexpected encoder output shape {eshape:?}");
        }
        let hidden = eshape[1] as usize;
        let frames = eshape[2] as usize;
        let mut t_major = vec![0f32; hidden * frames];
        for h in 0..hidden {
            let row = &out[h * frames..(h + 1) * frames];
            for (t, v) in row.iter().enumerate() {
                t_major[t * hidden + h] = *v;
            }
        }
        // int8 inference may report a length beyond the actual tensor.
        let valid = (elen[0].max(0) as usize).min(frames);
        Ok((t_major, valid, hidden))
    }

    fn greedy_tdt(&mut self, enc: &[f32], frames: usize, hidden: usize) -> Result<Vec<usize>> {
        let state_len = DECODER_LAYERS * DECODER_HIDDEN;
        let mut h = vec![0f32; state_len];
        let mut c = vec![0f32; state_len];
        let vocab_size = self.vocab.len();
        let mut tokens: Vec<usize> = Vec::new();
        let mut t = 0usize;
        let mut emitted = 0usize;
        let one = [1i32];

        while t < frames {
            let frame = &enc[t * hidden..(t + 1) * hidden];
            let last = *tokens.last().unwrap_or(&self.blank);
            let tgt32 = [last as i32];
            let tgt64 = [last as i64];
            let targets = if self.targets_i64 {
                TensorRef::from_array_view(([1usize, 1], &tgt64[..]))?.into_dyn()
            } else {
                TensorRef::from_array_view(([1usize, 1], &tgt32[..]))?.into_dyn()
            };
            let out = self
                .decoder
                .run(ort::inputs![
                    "encoder_outputs" => TensorRef::from_array_view(([1usize, hidden, 1], frame))?,
                    "targets" => targets,
                    "target_length" => TensorRef::from_array_view(([1usize], &one[..]))?,
                    "input_states_1" => TensorRef::from_array_view(([DECODER_LAYERS, 1, DECODER_HIDDEN], &h[..]))?,
                    "input_states_2" => TensorRef::from_array_view(([DECODER_LAYERS, 1, DECODER_HIDDEN], &c[..]))?,
                ])
                .map_err(|e| anyhow!("decoder_joint: {e}"))?;
            let (_, logits) = out["outputs"].try_extract_tensor::<f32>()?;
            let token = argmax(&logits[..vocab_size]);
            // Everything after the vocabulary is the duration head: index i
            // means "advance i frames" for Parakeet's durations [0,1,2,3,4].
            let step = argmax(&logits[vocab_size..]);

            if token != self.blank {
                // The prediction network only advances on real tokens; on
                // blank the old state stays valid.
                let (_, s1) = out["output_states_1"].try_extract_tensor::<f32>()?;
                let (_, s2) = out["output_states_2"].try_extract_tensor::<f32>()?;
                h.copy_from_slice(s1);
                c.copy_from_slice(s2);
                tokens.push(token);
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
        Ok(tokens)
    }

    fn detokenize(&self, ids: &[usize]) -> String {
        let mut s = String::new();
        for &i in ids {
            s.push_str(&self.vocab[i]);
        }
        // NeMo emits punctuation as separate pieces preceded by a space.
        let mut out = String::with_capacity(s.len());
        let chars: Vec<char> = s.trim_start().chars().collect();
        for (i, ch) in chars.iter().enumerate() {
            if *ch == ' ' && chars.get(i + 1).is_some_and(|n| matches!(n, '.' | ',' | '?' | '!' | ':' | ';')) {
                continue;
            }
            out.push(*ch);
        }
        out.trim().to_string()
    }
}

fn argmax(v: &[f32]) -> usize {
    let mut best = 0;
    let mut best_v = f32::NEG_INFINITY;
    for (i, &x) in v.iter().enumerate() {
        if x > best_v {
            best_v = x;
            best = i;
        }
    }
    best
}

impl SpeechEngine for ParakeetEngine {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn transcribe(&mut self, pcm: &[f32]) -> Result<Transcript> {
        if pcm.is_empty() {
            return Ok(Transcript::default());
        }
        let (enc, frames, hidden) = self.encode(pcm)?;
        let ids = self.greedy_tdt(&enc, frames, hidden)?;
        Ok(Transcript { text: self.detokenize(&ids) })
    }
}
