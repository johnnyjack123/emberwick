//! One interface over the engines measured in Rust. Spec strings:
//!
//! - `winrt:<voice>` – Windows OneCore voice by display name ("Katja")
//! - `piper:<voice>[:<speaker>]` – Piper voice under `models/piper/<voice>/`, espeak-ng phonemes
//! - `piper-lex:<voice>` – same voice, lexicon phonemes instead of espeak-ng (German only)
//! - `kitten:<voice>` / `kitten-lex:<voice>` – Kitten TTS 2 nano, German voices (Anna, Mia,
//!   Lukas, Paul), espeak-ng or lexicon phonemes

use std::time::Instant;

use anyhow::{Result, bail};

use crate::espeak::{self, Espeak};
use crate::kitten::{self, Kitten};
use crate::lexicon::Lexicon;
use crate::normalize::Lang;
use crate::piper::Piper;
use crate::winrt::WinVoice;

pub enum Kind {
    Win(WinVoice),
    Piper { piper: Piper, g2p: G2p },
    Kitten { kitten: Kitten, g2p: G2p },
}

pub enum G2p {
    Espeak(Espeak),
    Lexicon(Box<Lexicon>),
}

pub struct Engine {
    pub spec: String,
    pub kind: Kind,
    pub lang: Lang,
    /// Phonemiser time of the last `synth` call.
    pub last_g2p_ms: f64,
    pub last_phonemes: String,
    pub load_ms: f64,
}

impl Engine {
    pub fn load(spec: &str, threads: usize) -> Result<Self> {
        let t = Instant::now();
        let parts: Vec<&str> = spec.split(':').collect();
        let (kind, lang) = match parts[0] {
            "winrt" => {
                let v = WinVoice::new(parts.get(1).copied().unwrap_or("Katja"))?;
                let lang = if v.language.starts_with("de") { Lang::De } else { Lang::En };
                (Kind::Win(v), lang)
            }
            "piper" | "piper-lex" => {
                let name = parts.get(1).copied().unwrap_or("de_DE-thorsten-medium");
                let onnx = crate::models_dir().join("piper").join(name).join(format!("{name}.onnx"));
                let piper = Piper::load(&onnx, threads, parts.get(2).copied())?;
                let lang = if name.starts_with("de") { Lang::De } else { Lang::En };
                let g2p = if parts[0] == "piper" {
                    G2p::Espeak(Espeak::load(&espeak::default_dir())?)
                } else {
                    if lang != Lang::De {
                        bail!("piper-lex only has a German lexicon");
                    }
                    G2p::Lexicon(Box::new(Lexicon::load(&crate::models_dir().join("lexicon").join("lexicon.txt"))?))
                };
                (Kind::Piper { piper, g2p }, lang)
            }
            "kitten" | "kitten-lex" => {
                let voice = parts.get(1).copied().unwrap_or("Anna");
                let kitten = Kitten::load(&crate::models_dir().join("kitten-nano"), "de", voice, threads)?;
                let g2p = if parts[0] == "kitten" {
                    G2p::Espeak(Espeak::load(&espeak::default_dir())?)
                } else {
                    G2p::Lexicon(Box::new(Lexicon::load(&crate::models_dir().join("lexicon").join("lexicon.txt"))?))
                };
                (Kind::Kitten { kitten, g2p }, Lang::De)
            }
            other => bail!("unknown engine {other}"),
        };
        Ok(Self { spec: spec.to_string(), kind, lang, last_g2p_ms: 0.0, last_phonemes: String::new(), load_ms: t.elapsed().as_secs_f64() * 1e3 })
    }

    pub fn sample_rate(&self) -> u32 {
        match &self.kind {
            Kind::Win(_) => 0, // known per call
            Kind::Piper { piper, .. } => piper.sample_rate(),
            Kind::Kitten { .. } => kitten::SAMPLE_RATE,
        }
    }

    /// One segment -> (audio, sample rate).
    pub fn synth(&mut self, text: &str) -> Result<(Vec<f32>, u32)> {
        match &mut self.kind {
            Kind::Win(v) => {
                self.last_g2p_ms = 0.0;
                v.synth(text)
            }
            Kind::Piper { piper, g2p } => {
                let t = Instant::now();
                let ph = match g2p {
                    G2p::Espeak(e) => {
                        let voice = piper.espeak_voice().to_string();
                        e.phonemize(text, &voice)?
                    }
                    G2p::Lexicon(l) => l.phonemize(text),
                };
                self.last_g2p_ms = t.elapsed().as_secs_f64() * 1e3;
                let audio = piper.synth_phonemes(&ph)?;
                self.last_phonemes = ph;
                Ok((audio, piper.sample_rate()))
            }
            Kind::Kitten { kitten, g2p } => {
                let t = Instant::now();
                let ph = Kitten::fold(&match g2p {
                    G2p::Espeak(e) => e.phonemize(text, "de")?,
                    G2p::Lexicon(l) => l.phonemize(text),
                });
                self.last_g2p_ms = t.elapsed().as_secs_f64() * 1e3;
                let audio = kitten.synth_phonemes(&ph)?;
                self.last_phonemes = ph;
                Ok((audio, kitten::SAMPLE_RATE))
            }
        }
    }
}
