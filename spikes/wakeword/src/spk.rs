//! Speaker embeddings (WeSpeaker / 3D-Speaker ONNX exports from sherpa-onnx)
//! for "only my voice": enrol a few utterances, then compare each wake-word
//! hit against the enrolled centroid by cosine similarity.

use std::path::Path;

use anyhow::{Result, anyhow};
use ort::session::Session;
use ort::value::TensorRef;

use crate::fbank;
use crate::ortrt::{self, SessionOpts};

pub struct SpeakerModel {
    session: Session,
    input: String,
    normalize_samples: bool,
    global_mean: bool,
    pub dim: usize,
}

impl SpeakerModel {
    pub fn load(path: &Path, opts: SessionOpts) -> Result<Self> {
        let session = ortrt::load_session(path, opts)?;
        let input = session.inputs()[0].name().to_string();
        let normalize_samples = ortrt::meta(&session, "normalize_samples").map(|v| v.trim() != "0").unwrap_or(true);
        let global_mean = ortrt::meta(&session, "feature_normalize_type").map(|v| v == "global-mean").unwrap_or(false);
        let dim = ortrt::meta(&session, "output_dim").and_then(|v| v.trim().parse().ok()).unwrap_or(0);
        Ok(Self { session, input, normalize_samples, global_mean, dim })
    }

    /// L2-normalised embedding of one utterance (16 kHz, [-1, 1]).
    pub fn embed(&mut self, samples: &[f32]) -> Result<Vec<f32>> {
        let mut feats = fbank::compute(samples, 80, self.normalize_samples);
        let frames = feats.len() / 80;
        if frames == 0 {
            return Err(anyhow!("audio too short"));
        }
        if self.global_mean {
            for b in 0..80 {
                let mean = (0..frames).map(|t| feats[t * 80 + b]).sum::<f32>() / frames as f32;
                for t in 0..frames {
                    feats[t * 80 + b] -= mean;
                }
            }
        }
        let out = self
            .session
            .run(ort::inputs![self.input.as_str() => TensorRef::from_array_view(([1usize, frames, 80], &feats[..]))?])
            .map_err(|e| anyhow!("speaker model: {e}"))?;
        let (_, e) = out[0].try_extract_tensor::<f32>()?;
        Ok(normalize(e.to_vec()))
    }
}

pub fn normalize(mut v: Vec<f32>) -> Vec<f32> {
    let n = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-12);
    v.iter_mut().for_each(|x| *x /= n);
    v
}

pub fn cosine(a: &[f32], b: &[f32]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// Mean of normalised embeddings, normalised again.
pub fn centroid(embs: &[Vec<f32>]) -> Vec<f32> {
    let dim = embs[0].len();
    let mut c = vec![0f32; dim];
    for e in embs {
        for (ci, ei) in c.iter_mut().zip(e) {
            *ci += ei;
        }
    }
    normalize(c)
}
