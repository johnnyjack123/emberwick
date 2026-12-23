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

use ort::environment::Environment;
use ort::session::Session;
use ort::value::TensorRef;

use crate::engine::{SpeechEngine, Transcript};
use crate::error::SpeechError;
use crate::ort_env::{self, SessionOpts};

const PREPROCESSOR: &str = "nemo128.onnx";
const ENCODER: &str = "encoder-model.int8.onnx";
const DECODER: &str = "decoder_joint-model.int8.onnx";
const VOCAB: &str = "vocab.txt";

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
}

impl ParakeetEngine {
    pub fn check_files(dir: &Path) -> Result<(), SpeechError> {
        for file in [PREPROCESSOR, ENCODER, DECODER, VOCAB] {
            let path = dir.join(file);
            if !path.is_file() {
                return Err(SpeechError::ModelMissing(path));
            }
        }
        Ok(())
    }

    pub fn load(env: &Environment, dir: &Path, threads: usize) -> Result<Self, SpeechError> {
        Self::check_files(dir)?;
        let preprocessor =
            ort_env::load_session(env, &dir.join(PREPROCESSOR), SessionOpts::threads(threads))?;
        let encoder =
            ort_env::load_session(env, &dir.join(ENCODER), SessionOpts::threads(threads))?;
        // The decoder runs once per output step on tiny tensors; extra
        // threads only add synchronisation overhead.
        let decoder = ort_env::load_session(env, &dir.join(DECODER), SessionOpts::threads(1))?;

        let vocab_text =
            std::fs::read_to_string(dir.join(VOCAB)).map_err(|e| SpeechError::engine(VOCAB, e))?;
        let vocab = parse_vocab(&vocab_text)?;
        let blank = vocab
            .iter()
            .position(|t| t == "<blk>")
            .ok_or_else(|| SpeechError::Engine(format!("{VOCAB}: kein <blk>-Token")))?;
        let targets_i64 = decoder
            .inputs()
            .iter()
            .find(|i| i.name() == "targets")
            .and_then(|i| i.dtype().tensor_type())
            .is_some_and(|t| t == ort::value::TensorElementType::Int64);
        Ok(Self {
            preprocessor,
            encoder,
            decoder,
            vocab,
            blank,
            targets_i64,
        })
    }

    /// Returns encoder output as `[frames][hidden]` (row-major, frames first).
    fn encode(&mut self, pcm: &[f32]) -> Result<(Vec<f32>, usize, usize), SpeechError> {
        let len = [pcm.len() as i64];
        let pre = self.preprocessor.run(ort::inputs![
            "waveforms" => TensorRef::from_array_view(([1usize, pcm.len()], pcm))?,
            "waveforms_lens" => TensorRef::from_array_view(([1usize], &len[..]))?,
        ])?;
        let (fshape, feats) = pre["features"].try_extract_tensor::<f32>()?;
        let fshape: Vec<usize> = fshape.iter().map(|&d| d as usize).collect();
        let (_, flen) = pre["features_lens"].try_extract_tensor::<i64>()?;
        let flen = [flen[0]];
        let feats = feats.to_vec();
        drop(pre);

        let enc = self.encoder.run(ort::inputs![
            "audio_signal" => TensorRef::from_array_view((fshape, &feats[..]))?,
            "length" => TensorRef::from_array_view(([1usize], &flen[..]))?,
        ])?;
        let (eshape, out) = enc["outputs"].try_extract_tensor::<f32>()?;
        let (_, elen) = enc["encoded_lengths"].try_extract_tensor::<i64>()?;
        // Encoder output is [1, hidden, frames]; transpose once so each
        // decoder step can take a contiguous frame.
        if eshape.len() != 3 {
            return Err(SpeechError::Engine(format!(
                "unerwartete Encoder-Ausgabe {eshape:?}"
            )));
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

    fn greedy_tdt(
        &mut self,
        enc: &[f32],
        frames: usize,
        hidden: usize,
    ) -> Result<Vec<usize>, SpeechError> {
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
            let out = self.decoder.run(ort::inputs![
                "encoder_outputs" => TensorRef::from_array_view(([1usize, hidden, 1], frame))?,
                "targets" => targets,
                "target_length" => TensorRef::from_array_view(([1usize], &one[..]))?,
                "input_states_1" => TensorRef::from_array_view(([DECODER_LAYERS, 1, DECODER_HIDDEN], &h[..]))?,
                "input_states_2" => TensorRef::from_array_view(([DECODER_LAYERS, 1, DECODER_HIDDEN], &c[..]))?,
            ])?;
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
        join_punctuation(&s)
    }
}

fn parse_vocab(text: &str) -> Result<Vec<String>, SpeechError> {
    let mut vocab: Vec<String> = Vec::new();
    for line in text.lines() {
        let bad = || {
            SpeechError::Engine(pilotlight_core::tr!(
                "{file}: ungültige Zeile {line:?}",
                "{file}: invalid line {line:?}",
                file = VOCAB,
                line = line
            ))
        };
        let (tok, id) = line.rsplit_once(' ').ok_or_else(bad)?;
        let id: usize = id.parse().map_err(|_| bad())?;
        if id >= vocab.len() {
            vocab.resize(id + 1, String::new());
        }
        // SentencePiece marks word starts with U+2581.
        vocab[id] = tok.replace('\u{2581}', " ");
    }
    Ok(vocab)
}

/// NeMo emits punctuation as separate pieces preceded by a space.
fn join_punctuation(s: &str) -> String {
    let chars: Vec<char> = s.trim_start().chars().collect();
    let mut out = String::with_capacity(s.len());
    for (i, ch) in chars.iter().enumerate() {
        if *ch == ' '
            && chars
                .get(i + 1)
                .is_some_and(|n| matches!(n, '.' | ',' | '?' | '!' | ':' | ';'))
        {
            continue;
        }
        out.push(*ch);
    }
    out.trim().to_string()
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
        "parakeet/tdt-0.6b-v3-int8".into()
    }

    fn transcribe(&mut self, pcm: &[f32]) -> Result<Transcript, SpeechError> {
        if pcm.is_empty() {
            return Ok(Transcript::default());
        }
        let (enc, frames, hidden) = self.encode(pcm)?;
        let ids = self.greedy_tdt(&enc, frames, hidden)?;
        Ok(Transcript {
            text: self.detokenize(&ids),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocab_maps_word_marker_to_space() {
        let v = parse_vocab("<unk> 0\n\u{2581}Wie 1\nder 2\n<blk> 3").unwrap();
        assert_eq!(v, ["<unk>", " Wie", "der", "<blk>"]);
        assert!(parse_vocab("kaputt").is_err());
    }

    #[test]
    fn punctuation_attaches_to_previous_word() {
        assert_eq!(
            join_punctuation(" Wie wird das Wetter ?"),
            "Wie wird das Wetter?"
        );
        assert_eq!(join_punctuation(" Hallo , Welt ."), "Hallo, Welt.");
    }
}
