//! WAV files in and out: test audio for examples and tests, and recordings
//! of the user's voice for comparing engines.

use std::path::Path;

use crate::engine::SAMPLE_RATE;
use crate::error::SpeechError;
use crate::resample::Resampler;

fn wav_err(path: &Path, e: impl std::fmt::Display) -> SpeechError {
    SpeechError::Audio(format!("{}: {e}", path.display()))
}

/// Loads any PCM/float WAV as 16 kHz mono f32.
pub fn load_16k_mono(path: &Path) -> Result<Vec<f32>, SpeechError> {
    let mut r = hound::WavReader::open(path).map_err(|e| wav_err(path, e))?;
    let spec = r.spec();
    let channels = spec.channels.max(1) as usize;
    let interleaved: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Float, 32) => r.samples::<f32>().collect::<Result<_, _>>(),
        (hound::SampleFormat::Int, bits @ 8..=32) => {
            let scale = 1.0 / (1i64 << (bits - 1)) as f32;
            r.samples::<i32>()
                .map(|s| s.map(|v| v as f32 * scale))
                .collect::<Result<_, _>>()
        }
        (f, b) => {
            return Err(wav_err(
                path,
                format!("{f:?}/{b} bit wird nicht unterstützt"),
            ));
        }
    }
    .map_err(|e| wav_err(path, e))?;
    let mono: Vec<f32> = interleaved
        .chunks_exact(channels)
        .map(|f| f.iter().sum::<f32>() / channels as f32)
        .collect();
    let mut resampler =
        Resampler::new(spec.sample_rate, SAMPLE_RATE as u32).map_err(|e| wav_err(path, e))?;
    let mut out =
        Vec::with_capacity(mono.len() * SAMPLE_RATE / spec.sample_rate.max(1) as usize + 64);
    resampler.process(&mono, &mut out);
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
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| wav_err(path, e))?;
    for &s in pcm {
        w.write_sample((s.clamp(-1.0, 1.0) * 32_767.0) as i16)
            .map_err(|e| wav_err(path, e))?;
    }
    w.finalize().map_err(|e| wav_err(path, e))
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

    #[test]
    fn save_and_load_round_trip() {
        let dir = std::env::temp_dir().join(format!("cts-speech-wav-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.wav");
        let pcm: Vec<f32> = (0..1600).map(|i| ((i as f32) * 0.05).sin() * 0.5).collect();
        save_16k_mono(&path, &pcm).unwrap();
        let back = load_16k_mono(&path).unwrap();
        assert_eq!(back.len(), pcm.len());
        assert!(back.iter().zip(&pcm).all(|(a, b)| (a - b).abs() < 1e-3));
        let _ = std::fs::remove_dir_all(dir);
    }
}
