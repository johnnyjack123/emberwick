//! Whisper via whisper.cpp (`whisper-rs`, statically linked, CPU only).

use std::path::Path;

use anyhow::{anyhow, Result};
use whisper_rs::{FullParams, SamplingStrategy, WhisperContext, WhisperContextParameters, WhisperState};

use crate::engine::{SpeechEngine, Transcript, SAMPLE_RATE};

pub struct WhisperEngine {
    // The state borrows nothing from the context at the type level, but it
    // must not outlive it; keeping both in one struct guarantees that.
    state: WhisperState,
    _ctx: WhisperContext,
    threads: i32,
    name: String,
    /// Shrink the encoder window for partial results (see `audio_ctx_for`).
    pub fast_partials: bool,
}

impl WhisperEngine {
    pub fn new(model: &Path, threads: usize) -> Result<Self> {
        // Route whisper.cpp/ggml logging into the `log` facade (no subscriber
        // installed = silent) instead of spamming stderr. STT_WHISPER_LOG=1
        // keeps the native log, which lists every buffer whisper.cpp allocates.
        if std::env::var_os("STT_WHISPER_LOG").is_none() {
            whisper_rs::install_logging_hooks();
        }
        let mut params = WhisperContextParameters::default();
        params.use_gpu(false);
        // Flash attention avoids materialising the full attention matrix
        // (1500x1500 per head in the encoder), which keeps compute buffers small.
        params.flash_attn(true);
        let path = model.to_str().ok_or_else(|| anyhow!("non-UTF-8 model path"))?;
        let ctx = WhisperContext::new_with_params(path, params).map_err(|e| anyhow!("whisper load: {e:?}"))?;
        let after_ctx = crate::mem::snapshot();
        let state = ctx.create_state().map_err(|e| anyhow!("whisper state: {e:?}"))?;
        if std::env::var_os("STT_WHISPER_LOG").is_some() {
            let s = crate::mem::snapshot();
            eprintln!("[mem] after ctx: private {:.0} MB / ws {:.0} MB; after state: private {:.0} MB / ws {:.0} MB",
                after_ctx.private_mb, after_ctx.working_set_mb, s.private_mb, s.working_set_mb);
        }
        let name = model.file_stem().map(|s| s.to_string_lossy().trim_start_matches("ggml-").to_string()).unwrap_or_default();
        Ok(Self { state, _ctx: ctx, threads: threads as i32, name: format!("whisper/{name}"), fast_partials: true })
    }

    fn run(&mut self, pcm: &[f32], audio_ctx: i32) -> Result<Transcript> {
        let mut p = FullParams::new(SamplingStrategy::Greedy { best_of: 1 });
        p.set_language(Some("de"));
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
        // Greedy decoding without fallback can get stuck repeating a token
        // ("y y y y ..."), mostly on very short or truncated windows. German
        // speech needs ~4-6 tokens per second; capping at 12/s + slack bounds
        // the damage of a loop to a few hundred ms instead of 448 tokens.
        let max_tokens = (pcm.len() as f32 / SAMPLE_RATE as f32 * 12.0) as i32 + 16;
        p.set_max_tokens(max_tokens);

        // whisper.cpp rejects inputs shorter than ~1 s with "input is too
        // short"; pad tiny partials with silence instead.
        let min = SAMPLE_RATE + SAMPLE_RATE / 10;
        let padded;
        let audio = if pcm.len() < min {
            padded = { let mut v = pcm.to_vec(); v.resize(min, 0.0); v };
            &padded[..]
        } else {
            pcm
        };

        self.state.full(p, audio).map_err(|e| anyhow!("whisper full: {e:?}"))?;
        let mut text = String::new();
        for seg in self.state.as_iter() {
            text.push_str(&seg.to_str_lossy().map_err(|e| anyhow!("{e:?}"))?);
        }
        Ok(Transcript { text: text.trim().to_string() })
    }

    /// Whisper always encodes a 30 s window (1500 encoder frames, 20 ms
    /// each) no matter how short the audio is, so a 3 s partial costs as much
    /// as a 30 s one. `audio_ctx` lets us encode only the frames that contain
    /// audio. Quality degrades slightly (the model was trained on full
    /// windows), which is acceptable for a preview that gets replaced by the
    /// full-context final pass.
    fn audio_ctx_for(samples: usize) -> i32 {
        let frames = samples.div_ceil(320); // 16 kHz / 50 frames per second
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

    fn transcribe(&mut self, pcm: &[f32]) -> Result<Transcript> {
        self.run(pcm, 0)
    }

    fn transcribe_partial(&mut self, pcm: &[f32]) -> Result<Transcript> {
        if self.fast_partials && pcm.len() < 30 * SAMPLE_RATE {
            let ctx = Self::audio_ctx_for(pcm.len());
            self.run(pcm, ctx)
        } else {
            self.run(pcm, 0)
        }
    }
}
