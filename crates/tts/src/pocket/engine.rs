//! The Pocket TTS sampling loop on ONNX Runtime: tokens and the voice state go into the
//! flow model, which yields one 80 ms latent per step (until it signals the end); the
//! Mimi decoder turns each latent into 1920 samples at 24 kHz right away, so audio
//! streams out while the sentence is still being made.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use emberwick_ort::ort;
use ort::environment::Environment;
use ort::session::builder::GraphOptimizationLevel;
use ort::session::{Session, SessionInputValue};
use ort::value::{DynValue, Tensor};
use tokenizers::{EncodeOptions, Override};

use emberwick_core::{files, info};

use super::{
    CONFIG_FILE, DEFAULT_VOICE, FLOW_FILE, MIMI_DIR, MIMI_FILE, ModelConfig, TOKENIZER_FILE,
    lang_dir, parse_voice_id, prepare, read_tensors, split_long, voice_file,
};
use crate::engine::{Audio, Engine, Prosody, TtsError, Voice};
use crate::normalize::Lang;
use crate::stretch::Stretch;

/// Two threads are as fast as four on this model, and four with spinning workers are
/// slower still (measured in the export spike).
const THREADS: usize = 2;

fn engine_err(e: impl std::fmt::Display) -> TtsError {
    TtsError::Engine(e.to_string())
}

/// The KV cache of a voice prompt, per layer key and value ([1, heads, frames, dim]).
struct VoiceState {
    frames: usize,
    layers: Vec<(Vec<f32>, Vec<f32>)>,
}

struct LangModel {
    cfg: ModelConfig,
    tok: tokenizers::Tokenizer,
    flow: Session,
    voices: HashMap<String, VoiceState>,
}

pub struct Pocket {
    models_dir: PathBuf,
    ort_dll: PathBuf,
    listed: Vec<Voice>,
    env: Option<Environment>,
    mimi: Option<Session>,
    langs: HashMap<Lang, LangModel>,
    rng: Rng,
}

impl Pocket {
    /// Lists the installed voices; models load on first use.
    pub fn new(models_dir: &Path, ort_dll: &Path) -> Self {
        Self {
            models_dir: models_dir.to_path_buf(),
            ort_dll: ort_dll.to_path_buf(),
            listed: super::voices(models_dir),
            env: None,
            mimi: None,
            langs: HashMap::new(),
            rng: Rng::from_time(),
        }
    }

    pub fn boxed(models_dir: &Path, ort_dll: &Path) -> Box<dyn Engine> {
        Box::new(Self::new(models_dir, ort_dll))
    }

    /// The sampler's noise from `seed` (reproducible output for tests).
    pub fn seed(&mut self, seed: u64) {
        self.rng = Rng::new(seed);
    }

    fn session(&mut self, path: &Path) -> Result<Session, TtsError> {
        // ONNX Runtime opens the file itself: only with the guard's consent.
        emberwick_ort::check_file(path).map_err(|e| engine_err(format!("{}: {e}", path.display())))?;
        if self.env.is_none() {
            self.env = Some(emberwick_ort::environment(&self.ort_dll).map_err(engine_err)?);
        }
        let Some(env) = self.env.as_ref() else {
            return Err(engine_err("ONNX Runtime fehlt"));
        };
        let build = || -> ort::Result<Session> {
            Session::builder(env)?
                .with_optimization_level(GraphOptimizationLevel::All)?
                .with_intra_threads(THREADS)?
                .with_inter_threads(1)?
                // Spinning workers made four threads 2.5 times slower than two here.
                .with_intra_op_spinning(false)?
                .commit_from_file(path)
        };
        build().map_err(|e| engine_err(format!("{}: {e}", path.display())))
    }

    fn load(&mut self, lang: Lang) -> Result<(), TtsError> {
        if self.langs.contains_key(&lang) {
            return Ok(());
        }
        let t = std::time::Instant::now();
        let dir = self.models_dir.join(lang_dir(lang).replace('/', "\\"));
        let cfg = ModelConfig::load(&self.models_dir, lang).map_err(engine_err)?;
        let tok_path = dir.join(TOKENIZER_FILE);
        let bytes = files::read(&tok_path).map_err(|e| engine_err(format!("{}: {e}", tok_path.display())))?;
        let tok = tokenizers::from_bytes(&bytes).map_err(|e| engine_err(format!("{}: {e}", tok_path.display())))?;
        if self.mimi.is_none() {
            let mimi = self.models_dir.join(MIMI_DIR.replace('/', "\\")).join(MIMI_FILE);
            self.mimi = Some(self.session(&mimi)?);
        }
        let flow = self.session(&dir.join(FLOW_FILE))?;
        info!(
            "Vorlesen: Pocket TTS {} geladen in {} ms ({CONFIG_FILE} {} Schichten)",
            lang.code(),
            t.elapsed().as_millis(),
            cfg.num_layers
        );
        self.langs.insert(
            lang,
            LangModel {
                cfg,
                tok,
                flow,
                voices: HashMap::new(),
            },
        );
        Ok(())
    }

    fn voice_state(&mut self, lang: Lang, voice: &str) -> Result<(), TtsError> {
        let Some(m) = self.langs.get_mut(&lang) else {
            return Err(engine_err("Sprache nicht geladen"));
        };
        if m.voices.contains_key(voice) {
            return Ok(());
        }
        let path = voice_file(&self.models_dir, lang, voice);
        let bytes = files::read(&path).map_err(|_| TtsError::NoVoice(voice.to_string()))?;
        let mut tensors = read_tensors(&bytes).map_err(engine_err)?;
        let (h, d) = (m.cfg.num_heads, m.cfg.head_dim);
        let mut layers = Vec::with_capacity(m.cfg.num_layers);
        let mut frames = None;
        for i in 0..m.cfg.num_layers {
            let mut take = |kind: &str| {
                let t = tensors
                    .remove(&format!("past_{kind}_{i}"))
                    .ok_or_else(|| engine_err(format!("{}: past_{kind}_{i} fehlt", path.display())))?;
                match t.shape[..] {
                    [1, hh, p, dd] if hh == h && dd == d && frames.is_none_or(|f| f == p) => {
                        frames = Some(p);
                        Ok(t.data)
                    }
                    _ => Err(engine_err(format!("{}: falsche Form", path.display()))),
                }
            };
            let k = take("key")?;
            let v = take("value")?;
            layers.push((k, v));
        }
        m.voices.insert(
            voice.to_string(),
            VoiceState {
                frames: frames.unwrap_or(0),
                layers,
            },
        );
        Ok(())
    }

    /// Streams `text` in `voice` of `lang` to `block` (f32 samples); `false` from `block`
    /// stops.
    fn generate(
        &mut self,
        lang: Lang,
        voice: &str,
        text: &str,
        block: &mut dyn FnMut(&[f32]) -> bool,
    ) -> Result<(), TtsError> {
        self.load(lang)?;
        self.voice_state(lang, voice)?;
        let (Some(m), Some(mimi)) = (self.langs.get_mut(&lang), self.mimi.as_mut()) else {
            return Err(engine_err("nicht geladen"));
        };
        let text = super::respell(text, lang);
        let tok = &m.tok;
        let encode = |s: &str| encode(tok, s);
        let count = |s: &str| encode(s).map(|v| v.len()).unwrap_or(usize::MAX);
        let Some((prepared, _)) = prepare(&m.cfg, &text) else {
            return Ok(());
        };
        let chunks = split_long(&prepared, m.cfg.max_tokens_per_chunk, &count);
        let state = &m.voices[voice];
        for chunk in chunks {
            let Some((chunk, frames_after_eos)) = prepare(&m.cfg, &chunk) else {
                continue;
            };
            let ids = encode(&chunk)?;
            let go = run_chunk(&m.cfg, &mut m.flow, mimi, state, &ids, frames_after_eos + 2, &mut self.rng, block)?;
            if !go {
                break;
            }
        }
        Ok(())
    }

    fn lang_of(&self, voice_id: &str) -> Result<(Lang, String), TtsError> {
        let listed = self.listed.iter().any(|v| v.id.eq_ignore_ascii_case(voice_id));
        match parse_voice_id(voice_id) {
            Some((lang, name)) if listed => Ok((lang, name.to_ascii_lowercase())),
            _ => Err(TtsError::NoVoice(voice_id.to_string())),
        }
    }
}

/// Token ids as the model was trained on them (no special tokens, no padding).
fn encode(tok: &tokenizers::Tokenizer, text: &str) -> Result<Vec<i64>, TtsError> {
    let opts = EncodeOptions::no_specials()
        .with_padding(Override::Off)
        .with_truncation(Override::Off);
    let enc = tok.encode(text, &opts).wait().map_err(engine_err)?;
    Ok(enc
        .first()
        .map(|e| e.ids().iter().map(|&i| i as i64).collect())
        .unwrap_or_default())
}

/// One chunk (at most `max_tokens_per_chunk` tokens): returns `false` if `block` asked to stop.
#[allow(clippy::too_many_arguments)]
fn run_chunk(
    cfg: &ModelConfig,
    flow: &mut Session,
    mimi: &mut Session,
    voice: &VoiceState,
    ids: &[i64],
    frames_after_eos: usize,
    rng: &mut Rng,
    block: &mut dyn FnMut(&[f32]) -> bool,
) -> Result<bool, TtsError> {
    let (h, d, ld) = (cfg.num_heads, cfg.head_dim, cfg.latent_dim);
    let max_gen = ((ids.len() as f32 / cfg.tokens_per_second_estimate + cfg.gen_seconds_padding)
        * cfg.frame_rate)
        .ceil() as usize;
    let std = cfg.temperature.sqrt();
    let mut past: Vec<DynValue> = Vec::with_capacity(2 * cfg.num_layers);
    for (k, v) in &voice.layers {
        for kv in [k, v] {
            past.push(
                Tensor::from_array(([1usize, h, voice.frames, d], kv.clone()))
                    .map_err(engine_err)?
                    .into_dyn(),
            );
        }
    }
    let mut states: Vec<DynValue> = Vec::with_capacity(cfg.mimi_states.len());
    for (_, shape) in &cfg.mimi_states {
        let n = shape.iter().product::<usize>();
        states.push(
            Tensor::from_array((shape.clone(), vec![0f32; n]))
                .map_err(engine_err)?
                .into_dyn(),
        );
    }
    // The first call reads the text and starts speaking (NaN = "begin of speech"); later
    // calls feed back the last latent with no new text.
    let mut tokens: Vec<i64> = ids.to_vec();
    let mut latent_in = vec![f32::NAN; ld];
    let mut offset: i64 = 0;
    let mut eos_step: Option<usize> = None;
    let mut fade = Some(cfg.fade_in_samples);
    for step in 0..max_gen {
        let noise: Vec<f32> = (0..ld).map(|_| rng.normal() * std).collect();
        let mut feed: Vec<(String, SessionInputValue)> = Vec::with_capacity(3 + past.len());
        feed.push((
            "token_ids".into(),
            Tensor::from_array(([1usize, tokens.len()], std::mem::take(&mut tokens)))
                .map_err(engine_err)?
                .into(),
        ));
        feed.push((
            "latent_in".into(),
            Tensor::from_array(([1usize, 1, ld], latent_in.clone()))
                .map_err(engine_err)?
                .into(),
        ));
        feed.push((
            "noise".into(),
            Tensor::from_array(([1usize, ld], noise)).map_err(engine_err)?.into(),
        ));
        for (i, kv) in std::mem::take(&mut past).into_iter().enumerate() {
            let kind = if i % 2 == 0 { "key" } else { "value" };
            feed.push((format!("past_{kind}_{}", i / 2), kv.into()));
        }
        let mut out = flow.run(feed).map_err(engine_err)?;
        let latent: Vec<f32> = out["latent"]
            .try_extract_tensor::<f32>()
            .map_err(engine_err)?
            .1
            .to_vec();
        let audio_latent: Vec<f32> = out["audio_latent"]
            .try_extract_tensor::<f32>()
            .map_err(engine_err)?
            .1
            .to_vec();
        let eos_logit = out["eos_logit"]
            .try_extract_tensor::<f32>()
            .map_err(engine_err)?
            .1
            .first()
            .copied()
            .unwrap_or(f32::MIN);
        for i in 0..cfg.num_layers {
            for kind in ["key", "value"] {
                past.push(
                    out.remove(format!("present_{kind}_{i}"))
                        .ok_or_else(|| engine_err("Ausgabe des Modells fehlt"))?,
                );
            }
        }
        drop(out);
        if eos_logit > cfg.eos_threshold && eos_step.is_none() && step >= cfg.min_frames_before_eos {
            eos_step = Some(step);
        }
        if eos_step.is_some_and(|e| step >= e + frames_after_eos) {
            break;
        }
        latent_in = latent;

        let mut feed: Vec<(String, SessionInputValue)> = Vec::with_capacity(2 + states.len());
        feed.push((
            "latent".into(),
            Tensor::from_array(([1usize, 1, ld], audio_latent))
                .map_err(engine_err)?
                .into(),
        ));
        feed.push((
            "offset".into(),
            Tensor::from_array(([1usize], vec![offset])).map_err(engine_err)?.into(),
        ));
        for ((name, _), s) in cfg.mimi_states.iter().zip(std::mem::take(&mut states)) {
            feed.push((format!("in_{name}"), s.into()));
        }
        let mut out = mimi.run(feed).map_err(engine_err)?;
        let mut audio: Vec<f32> = out["audio"]
            .try_extract_tensor::<f32>()
            .map_err(engine_err)?
            .1
            .to_vec();
        for (name, _) in &cfg.mimi_states {
            states.push(
                out.remove(format!("out_{name}"))
                    .ok_or_else(|| engine_err("Ausgabe des Decoders fehlt"))?,
            );
        }
        drop(out);
        offset += cfg.mimi_steps_per_latent;
        // Each chunk fades in over 5 ms, as Kyutai's own loop does.
        if let Some(n) = fade.take() {
            let n = n.min(audio.len());
            for (i, x) in audio[..n].iter_mut().enumerate() {
                *x *= i as f32 / n as f32;
            }
        }
        if !block(&audio) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn to_pcm(samples: &[f32], volume: f32) -> Vec<i16> {
    samples
        .iter()
        .map(|&x| (x * volume * 32767.0).clamp(-32768.0, 32767.0) as i16)
        .collect()
}

impl Engine for Pocket {
    fn voices(&self) -> Vec<Voice> {
        self.listed.clone()
    }

    fn default_voice(&self, lang: Lang) -> Option<Voice> {
        let mine = || self.listed.iter().filter(|v| v.lang() == Some(lang));
        mine()
            .find(|v| v.id.ends_with(&format!(":{DEFAULT_VOICE}")))
            .or_else(|| mine().next())
            .cloned()
    }

    fn synthesize(&mut self, text: &str, voice_id: &str, prosody: Prosody) -> Result<Audio, TtsError> {
        let mut audio = Audio::default();
        self.stream(text, voice_id, prosody, &mut |b, rate| {
            audio.rate = rate;
            audio.samples.extend_from_slice(b);
            true
        })?;
        if audio.rate == 0 {
            audio.rate = 24_000;
        }
        Ok(audio)
    }

    fn stream(
        &mut self,
        text: &str,
        voice_id: &str,
        prosody: Prosody,
        block: &mut dyn FnMut(&[i16], u32) -> bool,
    ) -> Result<(), TtsError> {
        let (lang, voice) = self.lang_of(voice_id)?;
        let p = prosody.clamped();
        let rate = 24_000;
        let mut stretch = Stretch::new(rate, p.rate);
        let mut go = true;
        self.generate(lang, &voice, text, &mut |samples| {
            let pcm = stretch.push(&to_pcm(samples, p.volume));
            go = pcm.is_empty() || block(&pcm, rate);
            go
        })?;
        if go {
            let rest = stretch.finish();
            if !rest.is_empty() {
                block(&rest, rate);
            }
        }
        Ok(())
    }
}

/// xorshift64* with Box-Muller: the sampler needs plain Gaussian noise, no crate for it.
struct Rng {
    state: u64,
    spare: Option<f32>,
}

impl Rng {
    fn new(seed: u64) -> Self {
        Self {
            state: seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1,
            spare: None,
        }
    }

    fn from_time() -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(7);
        Self::new(nanos ^ std::process::id() as u64)
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.state = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    /// Uniform in (0, 1].
    fn unit(&mut self) -> f64 {
        ((self.next_u64() >> 11) as f64 + 1.0) / (1u64 << 53) as f64
    }

    fn normal(&mut self) -> f32 {
        if let Some(s) = self.spare.take() {
            return s;
        }
        let (u, v) = (self.unit(), self.unit());
        let r = (-2.0 * u.ln()).sqrt();
        let a = std::f64::consts::TAU * v;
        self.spare = Some((r * a.sin()) as f32);
        (r * a.cos()) as f32
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::test_assets;

    #[test]
    fn noise_is_standard_normal() {
        let mut r = Rng::new(3);
        let xs: Vec<f32> = (0..100_000).map(|_| r.normal()).collect();
        let mean = xs.iter().sum::<f32>() / xs.len() as f32;
        let var = xs.iter().map(|x| (x - mean) * (x - mean)).sum::<f32>() / xs.len() as f32;
        assert!(mean.abs() < 0.02, "{mean}");
        assert!((var - 1.0).abs() < 0.03, "{var}");
    }

    /// The German tokenizer gives the ids of Kyutai's own (`tokenizers` 0.2x in Python,
    /// checked against SentencePiece in the export spike): umlauts, typographic marks,
    /// emoji through byte fallback, runs of spaces. `EMBERWICK_POCKET_TOK_GOLDEN` names a
    /// JSON file of `[text, ids]` pairs for the full check.
    #[test]
    fn tokenizer_matches_the_original() {
        let dir = emberwick_core::paths::models_dir();
        let path = dir.join(lang_dir(Lang::De).replace('/', "\\")).join(TOKENIZER_FILE);
        if !test_assets::available(&[(test_assets::POCKET_TTS, &path)]) {
            return;
        }
        let bytes = files::read(&path).unwrap();
        let tok = tokenizers::from_bytes(&bytes).unwrap();
        let mut cases: Vec<(String, Vec<i64>)> = [
            ("x", &[260, 857][..]),
            ("Erledigt.", &[329, 2839, 273, 269]),
            ("   viele   Leerzeichen  ", &[260, 260, 260, 994, 260, 260, 774, 268, 3439, 262, 260, 260]),
            (
                "Viel Erfolg bei der Prüfung, du schaffst das!",
                &[1536, 260, 2881, 360, 267, 381, 805, 352, 296, 261, 349, 260, 967, 306, 281, 324],
            ),
            (
                "Ärger über Öl & Übermaß – „Zitat“ … 😀 naïve café",
                &[
                    260, 199, 136, 304, 896, 318, 260, 199, 154, 355, 260, 42, 260, 199, 160, 590,
                    2348, 260, 230, 132, 151, 260, 230, 132, 162, 3996, 605, 661, 230, 132, 160,
                    260, 230, 132, 170, 260, 244, 163, 156, 132, 260, 649, 199, 179, 753, 263, 260,
                    2925, 352, 199, 173,
                ],
            ),
        ]
        .into_iter()
        .map(|(t, ids)| (t.to_string(), ids.to_vec()))
        .collect();
        if let Ok(golden) = std::env::var("EMBERWICK_POCKET_TOK_GOLDEN") {
            let _read = files::grant_read(&golden).unwrap();
            let pairs: Vec<(String, Vec<i64>)> =
                serde_json::from_slice(&files::read(&golden).unwrap()).unwrap();
            assert!(pairs.len() > 40);
            cases.extend(pairs);
        }
        for (text, ids) in &cases {
            assert_eq!(&encode(&tok, text).unwrap(), ids, "{text}");
        }
        eprintln!("{} Texte gleich", cases.len());
    }

    /// The installed packages (in `EMBERWICK_MODELS_DIR`, e.g. a test folder): speaks a
    /// German and an English sentence, streaming, and checks the first block comes
    /// long before the sentence is done.
    #[test]
    fn speaks_from_installed_packages() {
        let dir = emberwick_core::paths::models_dir();
        let ort = emberwick_core::paths::ort_dll();
        let file = |rel: &str, name: &str| dir.join(rel.replace('/', "\\")).join(name);
        let (mimi, de, en) = (
            file(MIMI_DIR, MIMI_FILE),
            file(lang_dir(Lang::De), FLOW_FILE),
            file(lang_dir(Lang::En), FLOW_FILE),
        );
        if !test_assets::available(&[
            (test_assets::ORT, &ort),
            (test_assets::POCKET_TTS, &mimi),
            (test_assets::POCKET_TTS, &de),
            (test_assets::POCKET_TTS, &en),
        ]) {
            return;
        }
        assert_eq!(super::super::voices(&dir).len(), 8);
        let mut p = Pocket::new(&dir, &ort);
        p.seed(7);
        for (lang, text) in [(Lang::De, "Hallo, ich lese dir das gerne vor."), (Lang::En, "Hello, I am happy to read this to you.")] {
            let voice = p.default_voice(lang).expect("voice");
            assert!(voice.id.ends_with(":george"), "{}", voice.id);
            // Loading is not part of the latency measured below.
            p.synthesize("Ja.", &voice.id, Prosody::default()).unwrap();
            let t = std::time::Instant::now();
            let mut first = None;
            let mut samples = 0;
            p.stream(text, &voice.id, Prosody::default(), &mut |b, rate| {
                assert_eq!(rate, 24_000);
                first.get_or_insert(t.elapsed());
                samples += b.len();
                true
            })
            .unwrap();
            let secs = samples as f32 / 24_000.0;
            let first = first.unwrap();
            eprintln!(
                "{}: erster Block nach {} ms, RTF {:.2}",
                lang.code(),
                first.as_millis(),
                t.elapsed().as_secs_f32() / secs
            );
            assert!((1.0..8.0).contains(&secs), "{secs} s");
            assert!(first < t.elapsed() / 3, "streams: {first:?}");
        }
    }
}
