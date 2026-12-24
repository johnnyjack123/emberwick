//! openWakeWord's feature front end: an ONNX mel spectrogram and Google's
//! `speech_embedding`, one 96-value vector per 80 ms that describes the last ~0.76 s.
//! Streamed exactly like the Python reference (`AudioFeatures._streaming_features`);
//! its pretrained wake words are not used (see `spikes/wakeword/RESULTS.md`).
//!
//! The sessions ([`Models`]) are stateless and shared; the streaming state
//! ([`Stream`]) belongs to whoever feeds audio, so enrolling a recording does not
//! disturb the live detector.

use std::path::Path;

use emberwick_ort::ort;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::TensorRef;

/// 80 ms at 16 kHz: one embedding per chunk.
pub const CHUNK: usize = 1280;
/// The mel model has a 512-sample window and a 160-sample hop without padding; 480
/// samples of history give exactly 8 new frames per chunk.
const MEL_HISTORY: usize = 480;
const MEL_BINS: usize = 32;
const EMB_WINDOW: usize = 76;
pub const DIM: usize = 96;

pub const MEL_FILE: &str = "melspectrogram.onnx";
pub const EMBEDDING_FILE: &str = "embedding_model.onnx";

pub struct Features {
    mel: Session,
    emb: Session,
}

impl Features {
    pub fn load(env: &ort::environment::Environment, dir: &Path) -> Result<Self, String> {
        Ok(Self {
            mel: session(env, &dir.join(MEL_FILE))?,
            emb: session(env, &dir.join(EMBEDDING_FILE))?,
        })
    }

    fn run_mel(&mut self, samples: &[f32], out: &mut Vec<f32>) -> Result<(), String> {
        let input = TensorRef::from_array_view(([1usize, samples.len()], samples))
            .map_err(|e| e.to_string())?;
        let result = self
            .mel
            .run(ort::inputs!["input" => input])
            .map_err(|e| format!("mel: {e}"))?;
        let (_, spec) = result[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| e.to_string())?;
        // Fixed affine transform from the reference: brings the ONNX mel output close
        // to Google's TF front end the embedding model was trained on.
        out.extend(spec.iter().map(|v| v / 10.0 + 2.0));
        Ok(())
    }

    fn run_emb(&mut self, window: &[f32]) -> Result<[f32; DIM], String> {
        let input = TensorRef::from_array_view(([1usize, EMB_WINDOW, MEL_BINS, 1], window))
            .map_err(|e| e.to_string())?;
        let result = self
            .emb
            .run(ort::inputs!["input_1" => input])
            .map_err(|e| format!("embedding: {e}"))?;
        let (_, e) = result[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| e.to_string())?;
        let mut v = [0f32; DIM];
        if e.len() < DIM {
            return Err(format!("embedding: {} statt {DIM} Werte", e.len()));
        }
        v.copy_from_slice(&e[..DIM]);
        Ok(v)
    }
}

/// One thread, no spinning, no arena: the models run every 80 ms on a few
/// kilobytes, and a resident listener must not hold a high-water mark.
fn session(env: &ort::environment::Environment, model: &Path) -> Result<Session, String> {
    emberwick_ort::check_file(model).map_err(|e| format!("{}: {e}", model.display()))?;
    let build = || -> ort::Result<Session> {
        Session::builder(env)?
            .with_execution_providers([ort::ep::CPU::default()
                .with_arena_allocator(false)
                .build()])?
            .with_optimization_level(GraphOptimizationLevel::All)?
            .with_intra_threads(1)?
            .with_inter_threads(1)?
            .with_intra_op_spinning(false)?
            .with_memory_pattern(false)?
            .commit_from_file(model)
    };
    build().map_err(|e| format!("{}: {e}", model.display()))
}

/// Streaming state: audio in, one embedding per completed 80 ms chunk out.
pub struct Stream {
    /// Last `MEL_HISTORY` samples, int16 scale (the mel model expects that).
    history: Vec<f32>,
    pending: Vec<f32>,
    /// Row-major `[frames][32]`, exactly `EMB_WINDOW` frames.
    mel: Vec<f32>,
    input: Vec<f32>,
    spec: Vec<f32>,
}

impl Default for Stream {
    fn default() -> Self {
        Self::new()
    }
}

impl Stream {
    pub fn new() -> Self {
        Self {
            history: Vec::with_capacity(MEL_HISTORY),
            pending: Vec::with_capacity(CHUNK * 2),
            mel: vec![1.0; EMB_WINDOW * MEL_BINS],
            input: Vec::with_capacity(MEL_HISTORY + CHUNK),
            spec: Vec::with_capacity(8 * MEL_BINS),
        }
    }

    /// Same start state as the reference: a mel window of ones, no history. The
    /// first ~0.8 s after a reset describe that state as much as the audio.
    pub fn reset(&mut self) {
        self.history.clear();
        self.pending.clear();
        self.mel.clear();
        self.mel.resize(EMB_WINDOW * MEL_BINS, 1.0);
    }

    /// Feeds samples in [-1, 1]; `on` gets every new embedding in order.
    pub fn push(
        &mut self,
        models: &mut Features,
        samples: &[f32],
        mut on: impl FnMut(&[f32; DIM]),
    ) -> Result<(), String> {
        self.pending.extend(samples.iter().map(|s| s * 32_768.0));
        let mut offset = 0;
        while self.pending.len() - offset >= CHUNK {
            self.input.clear();
            self.input.extend_from_slice(&self.history);
            self.input
                .extend_from_slice(&self.pending[offset..offset + CHUNK]);
            self.spec.clear();
            models.run_mel(&self.input, &mut self.spec)?;
            let tail = self.input.len() - MEL_HISTORY.min(self.input.len());
            self.history.clear();
            self.history.extend_from_slice(&self.input[tail..]);
            self.mel.extend_from_slice(&self.spec);
            let frames = self.mel.len() / MEL_BINS;
            if frames > EMB_WINDOW {
                self.mel.drain(..(frames - EMB_WINDOW) * MEL_BINS);
            }
            let e = models.run_emb(&self.mel)?;
            offset += CHUNK;
            on(&e);
        }
        self.pending.drain(..offset);
        Ok(())
    }
}
