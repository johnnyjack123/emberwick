//! Smoothed input level for the pill's animated ring.
//!
//! The capture thread updates it per packet; the UI reads it lock-free once
//! per frame, so the ring keeps moving even while the worker is busy decoding.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::engine::SAMPLE_RATE;

/// dBFS mapped to 0 at the least. A quiet room is around -60 to -50 dBFS
/// RMS; a laptop fan under load reaches -35 dBFS.
const FLOOR_DB: f32 = -55.0;
/// The level starts this far above the estimated background noise, so a
/// noisy room still shows an idle ring.
const NOISE_MARGIN_DB: f32 = 6.0;
/// The noise estimate follows quiet packets down at once and creeps up
/// this fast; the gaps between words keep pulling it back down.
const NOISE_RISE_DB_PER_S: f32 = 6.0;
/// dBFS mapped to 1. Close-up speech peaks around -15 to -10 dBFS RMS.
const CEIL_DB: f32 = -12.0;
/// Fast attack so syllables register immediately...
const ATTACK_S: f32 = 0.03;
/// ...slow release so the ring does not flicker between them.
const RELEASE_S: f32 = 0.25;
/// Peak hold decays by this much per second.
const PEAK_DECAY_PER_S: f32 = 1.5;

/// Shared, lock-free view of the current level. Cheap to clone.
#[derive(Debug, Clone, Default)]
pub struct LevelMeter(Arc<AtomicU64>);

#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Level {
    /// Smoothed loudness (RMS), 0..=1 on a perceptual (dB) scale.
    pub level: f32,
    /// Decaying peak hold, 0..=1 on the same scale.
    pub peak: f32,
}

impl LevelMeter {
    pub fn get(&self) -> Level {
        let bits = self.0.load(Ordering::Relaxed);
        Level {
            level: f32::from_bits(bits as u32),
            peak: f32::from_bits((bits >> 32) as u32),
        }
    }

    fn set(&self, l: Level) {
        let bits = (l.level.to_bits() as u64) | ((l.peak.to_bits() as u64) << 32);
        self.0.store(bits, Ordering::Relaxed);
    }
}

fn db(amplitude: f32) -> f32 {
    20.0 * amplitude.max(1e-9).log10()
}

fn to_unit(db: f32, floor: f32) -> f32 {
    ((db - floor) / (CEIL_DB - floor)).clamp(0.0, 1.0)
}

/// Turns 16 kHz chunks into smoothed levels and publishes them.
#[derive(Debug, Default)]
pub struct LevelTracker {
    meter: LevelMeter,
    current: Level,
    noise_db: Option<f32>,
}

impl LevelTracker {
    pub fn new(meter: LevelMeter) -> Self {
        Self {
            meter,
            current: Level::default(),
            noise_db: None,
        }
    }

    pub fn update(&mut self, chunk: &[f32]) -> Level {
        if chunk.is_empty() {
            return self.current;
        }
        let dt = chunk.len() as f32 / SAMPLE_RATE as f32;
        let mean_sq = chunk.iter().map(|&x| x * x).sum::<f32>() / chunk.len() as f32;
        let rms_db = db(mean_sq.sqrt());
        // Bounded below, so after digital silence (a muted start) the
        // estimate needs seconds, not minutes, to reach a real noise floor.
        let noise = match self.noise_db {
            Some(n) if rms_db >= n => n + NOISE_RISE_DB_PER_S * dt,
            _ => rms_db.max(FLOOR_DB - NOISE_MARGIN_DB),
        };
        self.noise_db = Some(noise);
        let floor = (noise + NOISE_MARGIN_DB).clamp(FLOOR_DB, CEIL_DB - 20.0);
        let target = to_unit(rms_db, floor);
        let peak_now = to_unit(db(chunk.iter().fold(0f32, |m, &x| m.max(x.abs()))), floor);

        let tau = if target > self.current.level {
            ATTACK_S
        } else {
            RELEASE_S
        };
        let alpha = 1.0 - (-dt / tau).exp();
        self.current.level += alpha * (target - self.current.level);
        self.current.peak = peak_now
            .max(self.current.peak - PEAK_DECAY_PER_S * dt)
            .max(0.0);
        self.meter.set(self.current);
        self.current
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rises_fast_and_falls_slowly() {
        let meter = LevelMeter::default();
        let mut t = LevelTracker::new(meter.clone());
        for _ in 0..10 {
            t.update(&[0.0; 160]);
        }
        let loud = vec![0.2f32; 160]; // -14 dBFS, 10 ms
        for _ in 0..10 {
            t.update(&loud);
        }
        let up = meter.get().level;
        assert!(up > 0.9, "after 100 ms of speech: {up}");
        let quiet = vec![0.0f32; 160];
        for _ in 0..10 {
            t.update(&quiet);
        }
        let down = meter.get().level;
        assert!(down > 0.3 && down < up, "100 ms after speech: {down}");
        assert!(meter.get().peak < 1.0);
    }

    #[test]
    fn silence_is_zero() {
        let mut t = LevelTracker::default();
        assert_eq!(t.update(&[0.0; 160]).level, 0.0);
        assert_eq!(to_unit(db(0.0), FLOOR_DB), 0.0);
        assert_eq!(to_unit(db(1.0), FLOOR_DB), 1.0);
    }

    #[test]
    fn steady_background_noise_reads_as_idle() {
        let mut t = LevelTracker::default();
        // -35 dBFS hum, like a fan under load.
        let hum: Vec<f32> = (0..160)
            .map(|i| if i % 2 == 0 { 0.0178 } else { -0.0178 })
            .collect();
        let mut last = Level::default();
        for _ in 0..300 {
            last = t.update(&hum);
        }
        assert!(last.level < 0.1, "{last:?}");
        // Speech 15 dB above the hum still moves the ring.
        let voice: Vec<f32> = hum.iter().map(|x| x * 5.6).collect();
        for _ in 0..10 {
            last = t.update(&voice);
        }
        assert!(last.level > 0.4, "{last:?}");
    }
}
