//! WAV I/O for the test files. The app gets 16 kHz mono f32 from WASAPI.

use std::path::Path;

use anyhow::{Context, Result, bail};

pub const SR: usize = 16_000;

/// Samples as f32 in [-1, 1].
pub fn load_wav(path: &Path) -> Result<Vec<f32>> {
    let mut r = hound::WavReader::open(path).with_context(|| format!("open {}", path.display()))?;
    let spec = r.spec();
    if spec.sample_rate as usize != SR || spec.channels != 1 {
        bail!("{}: expected 16 kHz mono, got {} Hz / {} ch", path.display(), spec.sample_rate, spec.channels);
    }
    let samples = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Int, 16) => {
            r.samples::<i16>().map(|s| s.map(|v| v as f32 / 32768.0)).collect::<Result<Vec<_>, _>>()?
        }
        (hound::SampleFormat::Float, 32) => r.samples::<f32>().collect::<Result<Vec<_>, _>>()?,
        (f, b) => bail!("{}: unsupported sample format {f:?}/{b} bit", path.display()),
    };
    Ok(samples)
}

pub fn write_wav(path: &Path, samples: &[f32]) -> Result<()> {
    let spec = hound::WavSpec { channels: 1, sample_rate: SR as u32, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(path, spec)?;
    for &s in samples {
        w.write_sample((s * 32767.0).clamp(-32768.0, 32767.0) as i16)?;
    }
    w.finalize()?;
    Ok(())
}
