//! Where the listener's audio comes from: the default microphone, or for tests and
//! measurements a WAV file played in real time (or faster), so nothing ever opens
//! the real microphone outside of use.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime};

use emberwick_speech::SpeechError;
use emberwick_speech::capture::{CaptureConfig, CaptureMsg, MicCapture, MicProcessing};

/// From a source to the listener.
pub enum Msg {
    /// 16 kHz mono, with the time its last sample was captured.
    Audio(Vec<f32>, SystemTime),
    Error(Failure),
    /// A file source played to its end.
    Ended,
}

/// Why a source did not start or stopped.
#[derive(Debug)]
pub struct Failure {
    pub message: String,
    /// Windows' privacy settings keep the microphone closed.
    pub denied: bool,
}

impl From<String> for Failure {
    fn from(message: String) -> Self {
        Failure {
            message,
            denied: false,
        }
    }
}

impl From<SpeechError> for Failure {
    fn from(e: SpeechError) -> Self {
        Failure {
            denied: e == SpeechError::MicrophoneAccessDenied,
            message: e.to_string(),
        }
    }
}

/// Starts delivering audio; dropping the returned guard stops it.
pub type Factory = Arc<dyn Fn(Sender<Msg>) -> Result<Box<dyn Send>, Failure> + Send + Sync>;

/// Development and test override: a WAV file (or `silence`) instead of the microphone. An installed
/// runtime removes every `EMBERWICK_*` variable at start, so it always records.
pub const ENV_SOURCE: &str = "EMBERWICK_WAKEWORD_SOURCE";
/// Playback speed of the file: 1 = real time (default), 0 = as fast as possible.
pub const ENV_SPEED: &str = "EMBERWICK_WAKEWORD_SPEED";

/// Whether audio comes from the microphone (the listening conditions apply).
pub fn is_microphone() -> bool {
    std::env::var_os(ENV_SOURCE).is_none_or(|v| v.is_empty())
}

pub fn from_env() -> Factory {
    match std::env::var_os(ENV_SOURCE).filter(|v| !v.is_empty()) {
        // Quiet room noise in real time: tests that must never record.
        Some(v) if v == "silence" => noise(),
        Some(path) => {
            let speed = std::env::var(ENV_SPEED)
                .ok()
                .and_then(|v| v.parse::<f32>().ok())
                .unwrap_or(1.0);
            file(PathBuf::from(path), speed)
        }
        None => microphone(),
    }
}

pub fn microphone() -> Factory {
    Arc::new(|tx: Sender<Msg>| {
        let cfg = CaptureConfig {
            // The device's own effects (beamforming of a microphone array), not the
            // speech chain: it takes ~250 ms longer to open and levels the voice.
            processing: MicProcessing::Default,
            ..CaptureConfig::default()
        };
        let capture = MicCapture::start(cfg, move |msg| {
            let _ = match msg {
                CaptureMsg::Audio(a) => tx.send(Msg::Audio(a, SystemTime::now())),
                CaptureMsg::Error(e) => tx.send(Msg::Error(e.into())),
                CaptureMsg::Opened { device } => {
                    emberwick_core::info!("Weckwort: Mikrofon offen ({device})");
                    Ok(())
                }
                CaptureMsg::Warning(w) => {
                    emberwick_core::warn!("Weckwort: Mikrofon: {w}");
                    Ok(())
                }
                CaptureMsg::Ended => Ok(()),
            };
        })?;
        Ok(Box::new(capture) as Box<dyn Send>)
    })
}

/// Stops a file source's thread when dropped.
struct Player {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Player {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Plays `path` in 10 ms packets, like the microphone, `speed` times real time.
pub fn file(path: PathBuf, speed: f32) -> Factory {
    Arc::new(move |tx: Sender<Msg>| {
        let pcm = {
            let _grant = emberwick_core::files::grant_read(&path).map_err(|e| e.to_string())?;
            emberwick_speech::wav::load_16k_mono(&path).map_err(|e| e.to_string())?
        };
        Ok(Box::new(play(packets(Arc::new(pcm)), speed, tx)) as Box<dyn Send>)
    })
}

/// Quiet room noise in real time, without end: one second over and over.
fn noise() -> Factory {
    let mut seed = 1;
    let second = Arc::new(emberwick_speech::wav::comfort_noise(16_000, &mut seed));
    Arc::new(move |tx: Sender<Msg>| {
        let second = second.clone();
        let mut pos = 0;
        let next = move || {
            let p = second[pos..pos + PACKET].to_vec();
            pos = (pos + PACKET) % second.len();
            Some(p)
        };
        Ok(Box::new(play(next, 1.0, tx)) as Box<dyn Send>)
    })
}

const PACKET: usize = 160;

/// The packets of `pcm`, one after another.
fn packets(pcm: Arc<Vec<f32>>) -> impl FnMut() -> Option<Vec<f32>> + Send + 'static {
    let mut pos = 0;
    move || {
        let end = (pos + PACKET).min(pcm.len());
        let p = (pos < end).then(|| pcm[pos..end].to_vec());
        pos = end;
        p
    }
}

fn play(
    mut next: impl FnMut() -> Option<Vec<f32>> + Send + 'static,
    speed: f32,
    tx: Sender<Msg>,
) -> Player {
    let stop = Arc::new(AtomicBool::new(false));
    let flag = stop.clone();
    let thread = std::thread::Builder::new()
        .name("wakeword-file".into())
        .spawn(move || {
            let t0 = Instant::now();
            let mut i = 0;
            while let Some(p) = next() {
                if flag.load(Ordering::Acquire) {
                    return;
                }
                if speed > 0.0 {
                    let due = Duration::from_secs_f64(
                        (i + 1) as f64 * PACKET as f64 / 16_000.0 / speed as f64,
                    );
                    if let Some(wait) = due.checked_sub(t0.elapsed()) {
                        std::thread::sleep(wait);
                    }
                }
                if tx.send(Msg::Audio(p, SystemTime::now())).is_err() {
                    return;
                }
                i += 1;
            }
            let _ = tx.send(Msg::Ended);
        })
        .ok();
    Player { stop, thread }
}
