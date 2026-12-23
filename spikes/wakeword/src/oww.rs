//! openWakeWord in Rust: melspectrogram → Google speech_embedding → per-word
//! classifier, streamed in 80 ms chunks exactly like the Python reference
//! (`openwakeword/utils.py`, `AudioFeatures._streaming_features`).
//!
//! The two front-end models are shared by every wake word; a word is only a
//! tiny classifier on top (16 × 96 embeddings → score).

use std::path::Path;

use anyhow::{Result, anyhow};
use ort::session::Session;
use ort::value::TensorRef;

use crate::ortrt::{self, SessionOpts};

/// 80 ms at 16 kHz: one embedding per chunk.
pub const CHUNK: usize = 1280;
/// The mel model has a 512-sample window and a 160-sample hop without
/// padding; 480 samples of history give exactly 8 new frames per chunk.
const MEL_HISTORY: usize = 480;
const MEL_BINS: usize = 32;
const EMB_WINDOW: usize = 76;
pub const EMB_DIM: usize = 96;
/// Embedding history kept for classifiers and verifiers (~2.5 s).
const EMB_KEEP: usize = 32;

pub struct Frontend {
    mel: Session,
    emb: Session,
    /// Last `MEL_HISTORY` samples, int16 scale (the mel model expects that).
    history: Vec<f32>,
    pending: Vec<f32>,
    /// Row-major `[frames][32]`, at most `EMB_WINDOW` frames.
    mel_buf: Vec<f32>,
    /// Row-major `[n][96]`, at most `EMB_KEEP` embeddings.
    emb_buf: Vec<f32>,
    input: Vec<f32>,
}

impl Frontend {
    pub fn new(models: &Path, opts: SessionOpts) -> Result<Self> {
        let mel = ortrt::load_session(&models.join("melspectrogram.onnx"), opts)?;
        let emb = ortrt::load_session(&models.join("embedding_model.onnx"), opts)?;
        let mut f = Self {
            mel,
            emb,
            history: Vec::with_capacity(MEL_HISTORY),
            pending: Vec::with_capacity(CHUNK * 2),
            mel_buf: Vec::new(),
            emb_buf: Vec::new(),
            input: Vec::with_capacity(MEL_HISTORY + CHUNK),
        };
        f.reset()?;
        Ok(f)
    }

    /// Same start state as the reference: a mel buffer of ones and the
    /// embeddings of 4 s of low-level noise, so a classifier never sees an
    /// empty history.
    pub fn reset(&mut self) -> Result<()> {
        self.history.clear();
        self.pending.clear();
        self.mel_buf = vec![1.0; EMB_WINDOW * MEL_BINS];
        let mut seed = 0x1234_5678u32;
        let noise: Vec<f32> = (0..16_000 * 4)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                ((seed >> 16) % 2000) as f32 - 1000.0
            })
            .collect();
        let mel = self.run_mel(&noise)?;
        let frames = mel.len() / MEL_BINS;
        self.emb_buf.clear();
        let mut i = 0;
        while i + EMB_WINDOW <= frames {
            let e = self.run_emb(&mel[i * MEL_BINS..(i + EMB_WINDOW) * MEL_BINS])?;
            self.emb_buf.extend_from_slice(&e);
            i += 8;
        }
        self.trim_emb();
        Ok(())
    }

    fn run_mel(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        let out = self
            .mel
            .run(ort::inputs!["input" => TensorRef::from_array_view(([1usize, samples.len()], samples))?])
            .map_err(|e| anyhow!("mel: {e}"))?;
        let (_, spec) = out[0].try_extract_tensor::<f32>()?;
        // Fixed affine transform from the reference: brings the ONNX mel
        // output close to Google's TF front end.
        Ok(spec.iter().map(|v| v / 10.0 + 2.0).collect())
    }

    fn run_emb(&mut self, window: &[f32]) -> Result<[f32; EMB_DIM]> {
        let out = self
            .emb
            .run(ort::inputs!["input_1" => TensorRef::from_array_view(([1usize, EMB_WINDOW, MEL_BINS, 1], window))?])
            .map_err(|e| anyhow!("embedding: {e}"))?;
        let (_, e) = out[0].try_extract_tensor::<f32>()?;
        let mut r = [0f32; EMB_DIM];
        r.copy_from_slice(&e[..EMB_DIM]);
        Ok(r)
    }

    fn trim_emb(&mut self) {
        let n = self.emb_buf.len() / EMB_DIM;
        if n > EMB_KEEP {
            self.emb_buf.drain(..(n - EMB_KEEP) * EMB_DIM);
        }
    }

    /// Feeds samples in [-1, 1]. Returns how many 80 ms chunks completed
    /// (each produced one new embedding); call the classifiers once per chunk.
    pub fn push(&mut self, samples: &[f32], mut on_chunk: impl FnMut(&Self) -> Result<()>) -> Result<usize> {
        self.pending.extend(samples.iter().map(|s| s * 32768.0));
        let mut done = 0;
        let mut offset = 0;
        while self.pending.len() - offset >= CHUNK {
            self.input.clear();
            self.input.extend_from_slice(&self.history);
            self.input.extend_from_slice(&self.pending[offset..offset + CHUNK]);
            let input = std::mem::take(&mut self.input);
            let mel = self.run_mel(&input)?;
            self.input = input;
            // Keep the last 480 samples as history for the next chunk.
            let tail = &self.input[self.input.len() - MEL_HISTORY.min(self.input.len())..];
            self.history.clear();
            self.history.extend_from_slice(tail);

            self.mel_buf.extend_from_slice(&mel);
            let frames = self.mel_buf.len() / MEL_BINS;
            if frames > EMB_WINDOW {
                self.mel_buf.drain(..(frames - EMB_WINDOW) * MEL_BINS);
            }
            let window = std::mem::take(&mut self.mel_buf);
            let e = self.run_emb(&window);
            self.mel_buf = window;
            self.emb_buf.extend_from_slice(&e?);
            self.trim_emb();
            offset += CHUNK;
            done += 1;
            on_chunk(self)?;
        }
        self.pending.drain(..offset);
        Ok(done)
    }

    /// The last `n` embeddings, row-major `[n][96]`.
    pub fn features(&self, n: usize) -> &[f32] {
        &self.emb_buf[self.emb_buf.len() - n * EMB_DIM..]
    }
}

/// One wake word: a small classifier over the last N embeddings.
pub struct WakeWord {
    session: Session,
    pub frames: usize,
}

impl WakeWord {
    pub fn new(model: &Path, opts: SessionOpts) -> Result<Self> {
        let session = ortrt::load_session(model, opts)?;
        let frames = session.inputs()[0]
            .dtype()
            .tensor_shape()
            .and_then(|s| s.get(1).copied())
            .filter(|&d| d > 0)
            .unwrap_or(16) as usize;
        Ok(Self { session, frames })
    }

    pub fn score(&mut self, fe: &Frontend) -> Result<f32> {
        let x = fe.features(self.frames);
        let name = self.session.inputs()[0].name().to_string();
        let out = self
            .session
            .run(ort::inputs![name => TensorRef::from_array_view(([1usize, self.frames, EMB_DIM], x))?])
            .map_err(|e| anyhow!("classifier: {e}"))?;
        let (_, s) = out[0].try_extract_tensor::<f32>()?;
        Ok(s[0])
    }
}
