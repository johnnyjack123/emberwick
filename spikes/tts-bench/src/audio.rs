//! WAV I/O and the resampling Parakeet needs (it takes 16 kHz mono).

use std::f64::consts::PI;
use std::path::Path;

use anyhow::{Context, Result, bail};

pub fn write_wav(path: &Path, samples: &[f32], sr: u32) -> Result<()> {
    let spec = hound::WavSpec { channels: 1, sample_rate: sr, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
    let mut w = hound::WavWriter::create(path, spec).with_context(|| format!("create {}", path.display()))?;
    for &s in samples {
        w.write_sample((s * 32767.0).clamp(-32768.0, 32767.0) as i16)?;
    }
    w.finalize()?;
    Ok(())
}

/// Reads any mono/stereo PCM WAV (file or in-memory) as mono f32.
pub fn read_wav<R: std::io::Read>(r: R) -> Result<(Vec<f32>, u32)> {
    let mut r = hound::WavReader::new(r)?;
    let spec = r.spec();
    let ch = spec.channels as usize;
    let raw: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Int, 16) => r.samples::<i16>().map(|s| s.map(|v| v as f32 / 32768.0)).collect::<Result<_, _>>()?,
        (hound::SampleFormat::Float, 32) => r.samples::<f32>().collect::<Result<_, _>>()?,
        (f, b) => bail!("unsupported sample format {f:?}/{b} bit"),
    };
    let mono = if ch == 1 { raw } else { raw.chunks(ch).map(|c| c.iter().sum::<f32>() / ch as f32).collect() };
    Ok((mono, spec.sample_rate))
}

pub fn read_wav_file(path: &Path) -> Result<(Vec<f32>, u32)> {
    let f = std::fs::File::open(path).with_context(|| format!("open {}", path.display()))?;
    read_wav(std::io::BufReader::new(f))
}

/// Windowed-sinc resampler (Blackman, 32 zero crossings). Only for feeding
/// the ASR, so plain and slow is fine: ~1 ms per second of audio.
pub fn resample(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to {
        return x.to_vec();
    }
    let ratio = to as f64 / from as f64;
    let cutoff = ratio.min(1.0) * 0.95;
    let half = 32.0 / cutoff;
    let n_out = (x.len() as f64 * ratio).round() as usize;
    let mut out = Vec::with_capacity(n_out);
    for i in 0..n_out {
        let t = i as f64 / ratio;
        let lo = (t - half).ceil().max(0.0) as usize;
        let hi = ((t + half).floor() as usize).min(x.len().saturating_sub(1));
        let mut acc = 0.0;
        for (k, &xv) in x.iter().enumerate().take(hi + 1).skip(lo) {
            let d = t - k as f64;
            let w = 0.42 + 0.5 * (PI * d / half).cos() + 0.08 * (2.0 * PI * d / half).cos();
            let s = if d.abs() < 1e-9 { cutoff } else { (PI * cutoff * d).sin() / (PI * d) };
            acc += xv as f64 * s * w;
        }
        out.push(acc as f32);
    }
    out
}

pub fn silence(sr: u32, ms: u32) -> Vec<f32> {
    vec![0.0; (sr as usize * ms as usize) / 1000]
}

pub fn duration_s(samples: usize, sr: u32) -> f64 {
    samples as f64 / sr as f64
}
