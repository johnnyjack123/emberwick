//! WAV loading for the benchmark. The app itself will get 16 kHz mono f32
//! straight from WASAPI, so this only has to handle the test files.

use std::path::Path;

use anyhow::{bail, Context, Result};

use crate::engine::SAMPLE_RATE;

pub fn load_wav_16k_mono(path: &Path) -> Result<Vec<f32>> {
    let mut r = hound::WavReader::open(path).with_context(|| format!("open {}", path.display()))?;
    let spec = r.spec();
    if spec.sample_rate as usize != SAMPLE_RATE || spec.channels != 1 {
        bail!("{}: expected 16 kHz mono, got {} Hz / {} ch", path.display(), spec.sample_rate, spec.channels);
    }
    let samples = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Int, 16) => r.samples::<i16>().map(|s| s.map(|v| v as f32 / 32768.0)).collect::<Result<Vec<_>, _>>()?,
        (hound::SampleFormat::Float, 32) => r.samples::<f32>().collect::<Result<Vec<_>, _>>()?,
        (f, b) => bail!("{}: unsupported sample format {f:?}/{b} bit", path.display()),
    };
    Ok(samples)
}

/// Deterministic low-level noise for synthetic pauses. Digital silence
/// (exact zeros) never happens with a real microphone and makes VAD look
/// better than it is.
pub fn comfort_noise(len: usize, seed: &mut u32) -> Vec<f32> {
    (0..len)
        .map(|_| {
            *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((*seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.004
        })
        .collect()
}
