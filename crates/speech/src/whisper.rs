//! Whisper via whisper.cpp (`whisper-rs`, statically linked, CPU only).
//!
//! Lessons from the stt-bench spike that shape this module:
//! - Whisper always encodes a 30 s window, so finals cost the same for 3 s
//!   and 25 s. Partials shrink the window with `audio_ctx`; finals never do
//!   (WER 7.9 % instead of 2.2 % on the Hedda set).
//! - Greedy decoding without temperature fallback can loop ("y y y ..."),
//!   mostly on very short or truncated windows. The token cap below and the
//!   controller's first partial after 1 s keep that bounded. Segments over
//!   ~25 s are split by the controller at a VAD pause for the same reason.

use std::path::Path;

use whisper_rs::{
    FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState,
};

use crate::engine::{SAMPLE_RATE, SpeechEngine, Transcript};
use crate::error::SpeechError;

pub struct WhisperEngine {
    // Field order matters: the state must be dropped before the context.
    state: WhisperState,
    _ctx: WhisperContext,
    threads: i32,
    name: String,
    /// Shrink the encoder window for partial results (see `audio_ctx_for`).
    pub fast_partials: bool,
    /// ISO code of the spoken language; `None` lets Whisper detect it per utterance.
    language: Option<String>,
}

impl WhisperEngine {
    pub fn load(model: &Path, threads: usize) -> Result<Self, SpeechError> {
        // whisper.cpp opens the model itself.
        crate::ort_env::check_model(model)?;
        // Route whisper.cpp/ggml logging into the `log` facade (no subscriber
        // installed = silent) instead of spamming stderr. EMBERWICK_WHISPER_LOG=1
        // keeps the native log, which lists every buffer whisper.cpp allocates.
        if std::env::var_os("EMBERWICK_WHISPER_LOG").is_none() {
            whisper_rs::install_logging_hooks();
        }
        let mut params = WhisperContextParameters::default();
        params.use_gpu(false);
        // Flash attention avoids materialising the full attention matrix
        // (1500x1500 per head in the encoder), which keeps compute buffers small.
        params.flash_attn(true);
        let path = model
            .to_str()
            .ok_or_else(|| SpeechError::Engine("Modellpfad ist kein UTF-8".into()))?;
        let ctx = WhisperContext::new_with_params(path, params)
            .map_err(|e| SpeechError::engine("Whisper laden", format!("{e:?}")))?;
        let state = ctx
            .create_state()
            .map_err(|e| SpeechError::engine("Whisper-Zustand", format!("{e:?}")))?;
        let name = model
            .file_stem()
            .map(|s| s.to_string_lossy().trim_start_matches("ggml-").to_string())
            .unwrap_or_default();
        Ok(Self {
            state,
            _ctx: ctx,
            threads: threads as i32,
            name: format!("whisper/{name}"),
            fast_partials: true,
            language: None,
        })
    }

    /// The spoken language (`speech.language`); empty or `None` = detect it.
    pub fn set_language(&mut self, code: Option<&str>) {
        self.language = code
            .map(str::trim)
            .filter(|c| !c.is_empty())
            .map(str::to_ascii_lowercase);
    }

    fn run(&mut self, pcm: &[f32], audio_ctx: i32) -> Result<Transcript, SpeechError> {
        let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        // "auto" makes whisper.cpp detect the language of each utterance.
        p.set_language(Some(self.language.as_deref().unwrap_or("auto")));
        p.set_n_threads(self.threads);
        p.set_translate(false);
        // Every utterance is independent; carrying context between calls
        // would leak the previous partial into the next decode.
        p.set_no_context(true);
        p.set_no_timestamps(true);
        p.set_suppress_blank(true);
        p.set_suppress_nst(true);
        // Pure greedy, no temperature fallback: the fallback re-decodes up to
        // 5 times on "uncertain" audio, which makes latency unpredictable.
        p.set_temperature(0.0);
        p.set_temperature_inc(0.0);
        p.set_print_progress(false);
        p.set_print_realtime(false);
        p.set_print_special(false);
        p.set_print_timestamps(false);
        p.set_audio_ctx(audio_ctx);
        // German speech needs ~4-6 tokens per second; capping at 12/s plus
        // slack bounds a repetition loop to a few hundred ms instead of 448
        // tokens.
        let max_tokens = (pcm.len() as f32 / SAMPLE_RATE as f32 * 12.0) as i32 + 16;
        p.set_max_tokens(max_tokens);

        // whisper.cpp rejects inputs shorter than ~1 s with "input is too
        // short"; pad tiny partials with silence instead.
        let min = SAMPLE_RATE + SAMPLE_RATE / 10;
        let padded;
        let audio = if pcm.len() < min {
            let mut v = pcm.to_vec();
            v.resize(min, 0.0);
            padded = v;
            &padded[..]
        } else {
            pcm
        };

        self.state
            .full(p, audio)
            .map_err(|e| SpeechError::engine("Whisper", format!("{e:?}")))?;
        let mut text = String::new();
        for seg in self.state.as_iter() {
            let piece = seg
                .to_str_lossy()
                .map_err(|e| SpeechError::engine("Whisper-Text", format!("{e:?}")))?;
            text.push_str(&piece);
        }
        Ok(Transcript {
            text: text.trim().to_string(),
        })
    }

    /// Whisper encodes 1500 frames (20 ms each) no matter how short the audio
    /// is. `audio_ctx` encodes only the frames that contain audio; quality
    /// degrades slightly (the model was trained on full windows), which is
    /// acceptable for a preview that the full-window final replaces.
    fn audio_ctx_for(samples: usize) -> i32 {
        let frames = samples.div_ceil(SAMPLE_RATE / 50);
        // ~1.3 s of headroom avoids cutting off the last word; rounding to
        // 32 keeps the matrix shapes friendly for ggml's tiled kernels.
        let with_margin = (frames + 64).div_ceil(32) * 32;
        with_margin.min(1500) as i32
    }
}

impl SpeechEngine for WhisperEngine {
    fn name(&self) -> String {
        self.name.clone()
    }

    fn transcribe(&mut self, pcm: &[f32]) -> Result<Transcript, SpeechError> {
        self.run(pcm, 0)
    }

    fn transcribe_partial(&mut self, pcm: &[f32]) -> Result<Transcript, SpeechError> {
        if self.fast_partials && pcm.len() < 30 * SAMPLE_RATE {
            self.run(pcm, Self::audio_ctx_for(pcm.len()))
        } else {
            self.run(pcm, 0)
        }
    }
}
