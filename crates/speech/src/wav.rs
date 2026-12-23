//! WAV files in and out: test audio for examples and tests, and recordings
//! of the user's voice for comparing engines.

use std::path::Path;

use crate::engine::SAMPLE_RATE;
use crate::error::SpeechError;
use crate::resample::Resampler;

fn wav_err(path: &Path, e: impl std::fmt::Display) -> SpeechError {
    SpeechError::Audio(format!("{}: {e}", path.display()))
}

/// Length and layout of a WAV file, read from its header only.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WavInfo {
    pub sample_rate: u32,
    pub channels: u16,
    pub duration_ms: u64,
}

/// Opens through the guard; hound's own `open` would bypass it.
fn reader(path: &Path) -> Result<hound::WavReader<std::io::BufReader<std::fs::File>>, SpeechError> {
    let file = emberwick_core::files::open(path, emberwick_core::files::OpenMode::Read)
        .map_err(|e| wav_err(path, e))?;
    hound::WavReader::new(std::io::BufReader::new(file)).map_err(|e| wav_err(path, e))
}

pub fn probe(path: &Path) -> Result<WavInfo, SpeechError> {
    let r = reader(path)?;
    let spec = r.spec();
    Ok(WavInfo {
        sample_rate: spec.sample_rate,
        channels: spec.channels,
        duration_ms: r.duration() as u64 * 1000 / spec.sample_rate.max(1) as u64,
    })
}

/// Loads any PCM/float WAV as 16 kHz mono f32.
pub fn load_16k_mono(path: &Path) -> Result<Vec<f32>, SpeechError> {
    let r = reader(path)?;
    read_16k_mono(r).map_err(|e| wav_err(path, e))
}

/// Like [`load_16k_mono`], for a WAV file already in memory.
pub fn decode_16k_mono(bytes: &[u8]) -> Result<Vec<f32>, SpeechError> {
    let fail = |e: String| SpeechError::Audio(format!("WAV: {e}"));
    let r = hound::WavReader::new(std::io::Cursor::new(bytes)).map_err(|e| fail(e.to_string()))?;
    read_16k_mono(r).map_err(fail)
}

/// Downmixes and resamples while reading, so a long 48 kHz stereo file never
/// exists as interleaved floats in memory, only as the 16 kHz result.
fn read_16k_mono<R: std::io::Read>(mut r: hound::WavReader<R>) -> Result<Vec<f32>, String> {
    let spec = r.spec();
    let channels = spec.channels.max(1) as usize;
    let mut resampler = Resampler::new(spec.sample_rate, SAMPLE_RATE as u32)?;
    let mut out = Vec::with_capacity(
        r.duration() as usize * SAMPLE_RATE / spec.sample_rate.max(1) as usize + 64,
    );
    let mut block = Vec::with_capacity(4096);
    let mut frame = 0.0f32;
    let mut in_frame = 0;
    let mut push = |v: f32, block: &mut Vec<f32>, out: &mut Vec<f32>| {
        frame += v;
        in_frame += 1;
        if in_frame == channels {
            block.push(frame / channels as f32);
            frame = 0.0;
            in_frame = 0;
            if block.len() == block.capacity() {
                resampler.process(block, out);
                block.clear();
            }
        }
    };
    match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Float, 32) => {
            for s in r.samples::<f32>() {
                push(s.map_err(|e| e.to_string())?, &mut block, &mut out);
            }
        }
        (hound::SampleFormat::Int, bits @ 8..=32) => {
            let scale = 1.0 / (1i64 << (bits - 1)) as f32;
            for s in r.samples::<i32>() {
                push(
                    s.map_err(|e| e.to_string())? as f32 * scale,
                    &mut block,
                    &mut out,
                );
            }
        }
        (f, b) => {
            return Err(emberwick_core::tr!(
                "{f:?}/{b} bit wird nicht unterstützt",
                "{f:?}/{b} bit isn't supported",
                f = f,
                b = b
            ));
        }
    }
    resampler.process(&block, &mut out);
    resampler.flush(&mut out);
    Ok(out)
}

/// Writes 16 kHz mono as 16-bit PCM (half the size of float, plenty for speech).
pub fn save_16k_mono(path: &Path, pcm: &[f32]) -> Result<(), SpeechError> {
    let spec = hound::WavSpec {
        channels: 1,
        sample_rate: SAMPLE_RATE as u32,
        bits_per_sample: 16,
        sample_format: hound::SampleFormat::Int,
    };
    // Built in memory and written atomically through the guard; a recording is small.
    let mut bytes = std::io::Cursor::new(Vec::with_capacity(44 + pcm.len() * 2));
    let mut w = hound::WavWriter::new(&mut bytes, spec).map_err(|e| wav_err(path, e))?;
    for &s in pcm {
        w.write_sample((s.clamp(-1.0, 1.0) * 32_767.0) as i16)
            .map_err(|e| wav_err(path, e))?;
    }
    w.finalize().map_err(|e| wav_err(path, e))?;
    emberwick_core::files::write(path, bytes.into_inner()).map_err(|e| wav_err(path, e))
}

/// Deterministic low-level noise for synthetic pauses. Digital silence
/// (exact zeros) never happens with a real microphone and makes the VAD
/// look better than it is.
pub fn comfort_noise(len: usize, seed: &mut u32) -> Vec<f32> {
    (0..len)
        .map(|_| {
            *seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            ((*seed >> 8) as f32 / (1u32 << 24) as f32 - 0.5) * 0.004
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    use emberwick_core::files::{self, TestDir};

    #[test]
    fn stereo_48k_is_downmixed_and_resampled() {
        let dir = TestDir::new("speech-wav48");
        let path = dir.join("s.wav");
        let spec = hound::WavSpec {
            channels: 2,
            sample_rate: 48_000,
            bits_per_sample: 16,
            sample_format: hound::SampleFormat::Int,
        };
        let mut wav = std::io::Cursor::new(Vec::new());
        let mut w = hound::WavWriter::new(&mut wav, spec).unwrap();
        // One second: left at +0.5, right at -0.25, so mono is +0.125.
        for _ in 0..48_000 {
            w.write_sample((0.5 * 32_767.0) as i16).unwrap();
            w.write_sample((-0.25 * 32_767.0) as i16).unwrap();
        }
        w.finalize().unwrap();
        files::write(&path, wav.into_inner()).unwrap();
        let info = probe(&path).unwrap();
        assert_eq!(
            (info.sample_rate, info.channels, info.duration_ms),
            (48_000, 2, 1000)
        );
        let pcm = load_16k_mono(&path).unwrap();
        assert!((15_900..=16_100).contains(&pcm.len()), "{}", pcm.len());
        let mid = pcm[8000];
        assert!((mid - 0.125).abs() < 0.01, "{mid}");
        let bytes = files::read(&path).unwrap();
        assert_eq!(decode_16k_mono(&bytes).unwrap(), pcm);
    }

    #[test]
    fn save_and_load_round_trip() {
        let dir = TestDir::new("speech-wav");
        let path = dir.join("t.wav");
        let pcm: Vec<f32> = (0..1600).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect();
        save_16k_mono(&path, &pcm).unwrap();
        let back = load_16k_mono(&path).unwrap();
        assert_eq!(back.len(), pcm.len());
        assert!(back.iter().zip(&pcm).all(|(a, b)| (a - b).abs() < 1e-3));
    }
}
