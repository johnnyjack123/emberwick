//! Piper voices (VITS as ONNX) without the Piper program: read the
//! `.onnx.json`, map IPA phonemes to ids, run one ONNX graph. This is all a
//! Rust app needs besides the phonemiser.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, anyhow};
use ort::session::Session;
use ort::value::TensorRef;
use serde::Deserialize;
use unicode_normalization::UnicodeNormalization;

use crate::ortrt::{self, SessionOpts};

#[derive(Deserialize)]
struct Config {
    audio: AudioCfg,
    espeak: EspeakCfg,
    inference: InferenceCfg,
    num_speakers: usize,
    #[serde(default)]
    speaker_id_map: HashMap<String, i64>,
    phoneme_id_map: HashMap<String, Vec<i64>>,
}
#[derive(Deserialize)]
struct AudioCfg {
    sample_rate: u32,
}
#[derive(Deserialize)]
struct EspeakCfg {
    voice: String,
}
#[derive(Deserialize)]
struct InferenceCfg {
    noise_scale: f32,
    length_scale: f32,
    noise_w: f32,
}

pub struct Piper {
    session: Session,
    cfg: Config,
    pub speaker: Option<i64>,
    /// Phonemes the voice does not know (dropped), for the report.
    pub unknown: HashMap<char, usize>,
}

impl Piper {
    /// `onnx`: the voice file; its `.onnx.json` must sit next to it.
    pub fn load(onnx: &Path, threads: usize, speaker: Option<&str>) -> Result<Self> {
        let json = onnx.with_extension("onnx.json");
        let cfg: Config = serde_json::from_str(&std::fs::read_to_string(&json).with_context(|| format!("read {}", json.display()))?)?;
        let session = ortrt::load_session(onnx, SessionOpts { intra_threads: threads, arena: false })?;
        let speaker = match speaker {
            Some(s) => Some(match cfg.speaker_id_map.get(s) {
                Some(id) => *id,
                None => s.parse().map_err(|_| anyhow!("unknown speaker {s}"))?,
            }),
            None if cfg.num_speakers > 1 => Some(0),
            None => None,
        };
        Ok(Self { session, cfg, speaker, unknown: HashMap::new() })
    }

    pub fn sample_rate(&self) -> u32 {
        self.cfg.audio.sample_rate
    }

    pub fn espeak_voice(&self) -> &str {
        &self.cfg.espeak.voice
    }

    pub fn knows(&self, ph: char) -> bool {
        self.cfg.phoneme_id_map.contains_key(&ph.to_string())
    }

    fn ids(&mut self, phonemes: &str) -> Vec<i64> {
        let id = |m: &HashMap<String, Vec<i64>>, k: &str| m.get(k).map(|v| v[0]).unwrap_or(0);
        let (bos, eos, pad) = (id(&self.cfg.phoneme_id_map, "^"), id(&self.cfg.phoneme_id_map, "$"), id(&self.cfg.phoneme_id_map, "_"));
        let mut ids = vec![bos, pad];
        for ph in phonemes.nfd() {
            match self.cfg.phoneme_id_map.get(&ph.to_string()) {
                Some(v) => {
                    ids.extend_from_slice(v);
                    ids.push(pad);
                }
                None => *self.unknown.entry(ph).or_default() += 1,
            }
        }
        ids.push(eos);
        ids
    }

    /// IPA (with punctuation) -> audio at `sample_rate()`, peak-normalised
    /// like Piper does it.
    pub fn synth_phonemes(&mut self, phonemes: &str) -> Result<Vec<f32>> {
        let ids = self.ids(phonemes);
        let len = [ids.len() as i64];
        let inf = &self.cfg.inference;
        let scales = [inf.noise_scale, inf.length_scale, inf.noise_w];
        let sid = [self.speaker.unwrap_or(0)];
        let input = TensorRef::from_array_view(([1usize, ids.len()], &ids[..]))?;
        let lens = TensorRef::from_array_view(([1usize], &len[..]))?;
        let sc = TensorRef::from_array_view(([3usize], &scales[..]))?;
        let out = if self.speaker.is_some() {
            let s = TensorRef::from_array_view(([1usize], &sid[..]))?;
            self.session.run(ort::inputs!["input" => input, "input_lengths" => lens, "scales" => sc, "sid" => s])?
        } else {
            self.session.run(ort::inputs!["input" => input, "input_lengths" => lens, "scales" => sc])?
        };
        let (_, audio) = out[0].try_extract_tensor::<f32>()?;
        let peak = audio.iter().fold(0f32, |m, &x| m.max(x.abs())).max(0.01);
        let gain = 0.95 / peak;
        Ok(audio.iter().map(|&x| x * gain).collect())
    }
}
