//! Silero VAD (v5/v6 ONNX), same model and framing as the app's dictation.

use std::path::Path;

use anyhow::{Result, anyhow};
use ort::session::Session;
use ort::value::TensorRef;

use crate::ortrt::{self, SessionOpts};

/// Silero is trained on exactly 512-sample windows at 16 kHz.
pub const FRAME: usize = 512;
/// v5+ expects the last 64 samples of the previous window prepended.
const CONTEXT: usize = 64;
const STATE_LEN: usize = 2 * 128;

pub struct SileroVad {
    session: Session,
    state: Vec<f32>,
    context: [f32; CONTEXT],
    pending: Vec<f32>,
    sr_is_scalar: bool,
    input: Vec<f32>,
}

impl SileroVad {
    pub fn new(model: &Path) -> Result<Self> {
        let session = ortrt::load_session(model, SessionOpts::default())?;
        let sr_is_scalar = session
            .inputs()
            .iter()
            .find(|i| i.name() == "sr")
            .and_then(|i| i.dtype().tensor_shape().map(|s| s.is_empty()))
            .unwrap_or(true);
        Ok(Self {
            session,
            state: vec![0.0; STATE_LEN],
            context: [0.0; CONTEXT],
            pending: Vec::with_capacity(FRAME * 2),
            sr_is_scalar,
            input: vec![0.0; CONTEXT + FRAME],
        })
    }

    pub fn reset(&mut self) {
        self.state.iter_mut().for_each(|x| *x = 0.0);
        self.context = [0.0; CONTEXT];
        self.pending.clear();
    }

    /// Feeds any number of samples; returns one speech probability per
    /// completed 512-sample frame.
    pub fn push(&mut self, samples: &[f32], out: &mut Vec<f32>) -> Result<()> {
        self.pending.extend_from_slice(samples);
        let mut offset = 0;
        while self.pending.len() - offset >= FRAME {
            self.input[..CONTEXT].copy_from_slice(&self.context);
            self.input[CONTEXT..].copy_from_slice(&self.pending[offset..offset + FRAME]);
            out.push(self.infer()?);
            offset += FRAME;
        }
        self.pending.drain(..offset);
        Ok(())
    }

    fn infer(&mut self) -> Result<f32> {
        let sr = [16_000i64];
        let sr_shape: Vec<i64> = if self.sr_is_scalar { vec![] } else { vec![1] };
        let outputs = self
            .session
            .run(ort::inputs![
                "input" => TensorRef::from_array_view(([1usize, CONTEXT + FRAME], &self.input[..]))?,
                "state" => TensorRef::from_array_view(([2usize, 1, 128], &self.state[..]))?,
                "sr" => TensorRef::from_array_view((sr_shape, &sr[..]))?,
            ])
            .map_err(|e| anyhow!("silero run: {e}"))?;
        let (_, prob) = outputs["output"].try_extract_tensor::<f32>()?;
        let prob = prob[0];
        let (_, state) = outputs["stateN"].try_extract_tensor::<f32>()?;
        self.state.copy_from_slice(state);
        self.context.copy_from_slice(&self.input[FRAME..]);
        Ok(prob)
    }
}
