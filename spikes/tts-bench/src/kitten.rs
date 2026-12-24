//! Kitten TTS 2 nano (17M parameters per language, int8 ONNX) without
//! `kittenml`: phoneme symbols -> ids from `vocab.json`, one style vector per
//! voice and input length, one ONNX graph. The phonemes come from espeak-ng or
//! the lexicon, folded onto the symbols Kitten's front end produces.
//!
//! Voices are the rows of `voices_<lang>.npz`, stored as raw little-endian f32
//! (510 x 256) under `voices_raw/<lang>_<voice>.f32` (converted once with numpy).

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use ort::session::Session;
use ort::value::TensorRef;

use crate::ortrt::{self, SessionOpts};

const STYLE_DIM: usize = 256;
const END_TOKEN: i64 = 10;
pub const SAMPLE_RATE: u32 = 24_000;

pub struct Kitten {
    session: Session,
    vocab: HashMap<char, i64>,
    style: Vec<f32>,
    pub unknown: HashMap<char, usize>,
}

impl Kitten {
    pub fn load(dir: &Path, lang: &str, voice: &str, threads: usize) -> Result<Self> {
        let session = ortrt::load_session(&dir.join(format!("kitten_tts_2_nano_{lang}.onnx")), SessionOpts { intra_threads: threads, arena: std::env::var("TTS_ARENA").as_deref() == Ok("1") })?;
        let vocab: HashMap<String, i64> = serde_json::from_str(&std::fs::read_to_string(dir.join("vocab.json"))?)?;
        let vocab = vocab.into_iter().filter_map(|(k, v)| k.chars().next().map(|c| (c, v))).collect();
        let path = dir.join("voices_raw").join(format!("{lang}_{}.f32", voice.to_lowercase()));
        let bytes = std::fs::read(&path).with_context(|| format!("read {}", path.display()))?;
        if bytes.len() % (STYLE_DIM * 4) != 0 {
            bail!("{}: not a multiple of {STYLE_DIM} floats", path.display());
        }
        let style = bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]])).collect();
        Ok(Self { session, vocab, style, unknown: HashMap::new() })
    }

    /// espeak-style IPA -> the symbols the model was trained on.
    pub fn fold(ipa: &str) -> String {
        ipa.replace("aɪ", "I").replace("aʊ", "W").replace("ts", "ʦ").replace("dʒ", "ʤ")
    }

    pub fn synth_phonemes(&mut self, phonemes: &str) -> Result<Vec<f32>> {
        let mut ids = vec![0i64];
        for ch in phonemes.chars() {
            match self.vocab.get(&ch) {
                Some(&id) => ids.push(id),
                None if ch == '(' || ch == ')' => ids.push(self.vocab[&',']),
                None => *self.unknown.entry(ch).or_default() += 1,
            }
        }
        ids.extend([END_TOKEN, 0]);
        // The style vector depends on the input length (one row per token count).
        let rows = self.style.len() / STYLE_DIM;
        let row = (ids.len() - 1).min(rows - 1);
        let style = &self.style[row * STYLE_DIM..(row + 1) * STYLE_DIM];
        let speed = [1.0f32];
        let out = self.session.run(ort::inputs![
            "input_ids" => TensorRef::from_array_view(([1usize, ids.len()], &ids[..]))?,
            "style" => TensorRef::from_array_view(([1usize, STYLE_DIM], style))?,
            "speed" => TensorRef::from_array_view(([1usize], &speed[..]))?,
        ])?;
        let (_, wav) = out["waveform"].try_extract_tensor::<f32>()?;
        let (_, dur) = out["durations"].try_extract_tensor::<i64>()?;
        let mut w: Vec<f32> = wav.iter().map(|x| x.clamp(-1.0, 1.0)).collect();
        // Drop the trailing pad token's frames, as the reference front end does.
        let total: i64 = dur.iter().sum();
        let spf = ((w.len() as f64 / total.max(1) as f64).round() as usize).max(1);
        let trail = (dur.last().copied().unwrap_or(0) - 1).max(0) as usize * spf;
        if trail + spf < w.len() {
            w.truncate(w.len() - trail);
        }
        // ~5 ms fades against clicks between segments.
        let f = 120.min(w.len() / 8);
        for i in 0..f {
            let g = i as f32 / f as f32;
            w[i] *= g;
            let n = w.len();
            w[n - 1 - i] *= g;
        }
        Ok(w)
    }
}
