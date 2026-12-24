//! UTMOS22 strong (ONNX export, MIT): predicted naturalness on the 1–5 MOS
//! scale. Trained on English listening tests (VoiceMOS 2022), so for German it
//! is a rough proxy that ranks systems, not an absolute score.

use std::path::Path;

use anyhow::Result;
use ort::session::Session;
use ort::value::TensorRef;

use crate::ortrt::{self, SessionOpts};

pub struct Utmos {
    session: Session,
}

impl Utmos {
    pub fn load(model: &Path, threads: usize) -> Result<Self> {
        Ok(Self { session: ortrt::load_session(model, SessionOpts { intra_threads: threads, arena: false })? })
    }

    /// `pcm` at 16 kHz. One clip per call: the graph has no padding mask.
    pub fn score(&mut self, pcm: &[f32]) -> Result<f32> {
        let out = self.session.run(ort::inputs!["wave" => TensorRef::from_array_view(([1usize, pcm.len()], pcm))?])?;
        let (_, mos) = out["mos"].try_extract_tensor::<f32>()?;
        Ok(mos[0])
    }
}
