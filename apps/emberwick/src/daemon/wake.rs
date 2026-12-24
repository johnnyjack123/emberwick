//! The wake word subscription of the resident process: one small thread with one
//! pipe connection to the runtime, blocked in a read until `wakeword.detected`
//! arrives, which it posts to the daemon's window. The listening itself (microphone,
//! models) happens in the runtime, which runs exactly as long as this subscription.
//!
//! The assistant subscribes to the user's phrase like any other program: by its id,
//! with the consents the app's settings page asked for (`wakeword.request`, both being
//! told and the audio after it). The daemon never asks itself (`ask: false`): a dialog
//! nobody started would pop up at login. Without consent it waits for the next change.

use std::os::windows::io::AsRawHandle;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::json;
use windows::Win32::Foundation::{HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::IO::CancelSynchronousIo;
use windows::Win32::UI::WindowsAndMessaging::PostMessageW;

use emberwick_core::config::WakeWord;
use emberwick_core::{info, warn};
use emberwick_runtime_client::Client;
use emberwick_runtime_client::protocol::{code, method};

/// What the subscription is for; a change restarts it.
#[derive(Clone, PartialEq)]
struct Key {
    id: String,
    phrase: String,
    only_on_ac: bool,
}

impl Key {
    fn of(cfg: &WakeWord) -> Key {
        Key {
            id: cfg.phrase_id.trim().to_string(),
            phrase: cfg.phrase.trim().to_string(),
            only_on_ac: cfg.only_on_ac,
        }
    }
}

pub struct Listener {
    key: Key,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

/// Small: it only parses a few JSON lines.
const STACK: usize = 128 * 1024;

impl Listener {
    /// `None` if the wake word is off or no phrase is picked.
    pub fn start(cfg: &WakeWord, hwnd: HWND, message: u32) -> Option<Listener> {
        if !cfg.enabled || cfg.phrase_id.trim().is_empty() {
            return None;
        }
        let key = Key::of(cfg);
        let stop = Arc::new(AtomicBool::new(false));
        let (k, s, target) = (key.clone(), stop.clone(), hwnd.0 as isize);
        let thread = std::thread::Builder::new()
            .name("wakeword".into())
            .stack_size(STACK)
            .spawn(move || run(&k, &s, target, message))
            .map_err(|e| warn!("Weckwort-Thread startet nicht: {e}"))
            .ok()?;
        Some(Listener {
            key,
            stop,
            thread: Some(thread),
        })
    }

    /// Whether `cfg` asks for the same subscription.
    pub fn matches(&self, cfg: &WakeWord) -> bool {
        // A thread that gave up (no consent, phrase deleted) starts again with the next
        // change.
        self.thread.as_ref().is_some_and(|t| !t.is_finished())
            && cfg.enabled
            && self.key == Key::of(cfg)
    }
}

impl Drop for Listener {
    /// Ends the subscription without waiting: the thread notices the flag, and a
    /// read it is blocked in is cancelled. Closing its connection lets the runtime
    /// stop listening (and exit when idle).
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            // The thread may be just about to block in a read: try a few times.
            for _ in 0..5 {
                if t.is_finished() {
                    break;
                }
                // SAFETY: the thread handle stays valid while the JoinHandle lives.
                let _ = unsafe { CancelSynchronousIo(HANDLE(t.as_raw_handle())) };
                std::thread::sleep(Duration::from_millis(20));
            }
        }
    }
}

/// Sleeps up to `d`, waking early when stopped. Returns whether to go on.
fn pause(stop: &AtomicBool, d: Duration) -> bool {
    let until = Instant::now() + d;
    while Instant::now() < until {
        if stop.load(Ordering::Acquire) {
            return false;
        }
        std::thread::sleep(Duration::from_millis(200));
    }
    !stop.load(Ordering::Acquire)
}

fn run(key: &Key, stop: &AtomicBool, hwnd: isize, message: u32) {
    let mut backoff = Duration::from_secs(5);
    loop {
        if stop.load(Ordering::Acquire) {
            return;
        }
        match subscribe(key, stop, hwnd, message) {
            // Stopped, or a problem only the user can fix (no consent, phrase deleted,
            // module off, models missing): wait for the next settings change.
            Ok(()) => return,
            Err((e, retry)) if !retry => {
                warn!("Weckwort: {e}");
                return;
            }
            Err((e, _)) => {
                if stop.load(Ordering::Acquire) {
                    return;
                }
                warn!("Weckwort: {e}; neuer Versuch in {} s", backoff.as_secs());
                if !pause(stop, backoff) {
                    return;
                }
                backoff = (backoff * 2).min(Duration::from_secs(300));
            }
        }
    }
}

/// One connection: subscribe, then wait for detections until it breaks.
fn subscribe(
    key: &Key,
    stop: &AtomicBool,
    hwnd: isize,
    message: u32,
) -> Result<(), (String, bool)> {
    let io = |e: emberwick_runtime_client::Error| (e.to_string(), true);
    // Starts the runtime if it is not running: it listens on our behalf.
    let mut client = Client::connect().map_err(io)?;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    client
        .hello(emberwick_core::app::RUNTIME_CLIENT_NAME)
        .map_err(io)?;
    let r = client.call(
        method::WAKEWORD_SUBSCRIBE,
        json!({
            "id": key.id,
            "audio": true,
            "ask": false,
            "only_on_ac": key.only_on_ac,
        }),
    );
    match r {
        Ok(r) => info!(
            "Weckwort „{}“ abonniert (Ton nach dem Weckwort: {})",
            r["phrase"].as_str().unwrap_or(&key.phrase),
            if r["consents"]["audio"] == true { "freigegeben" } else { "nicht freigegeben" }
        ),
        Err(emberwick_runtime_client::Error::Rpc {
            code:
                code::NOT_FOUND | code::NOT_APPROVED | code::MODULE_DISABLED | code::MODEL_MISSING,
            message,
            ..
        }) => return Err((message, false)),
        Err(e) => return Err(io(e)),
    }
    loop {
        let n = match client.wait_notification() {
            Ok(n) => n,
            Err(_) if stop.load(Ordering::Acquire) => return Ok(()),
            Err(e) => return Err(io(e)),
        };
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        match n.method.as_str() {
            method::WAKEWORD_DETECTED => {
                info!(
                    "Weckwort erkannt (Sicherheit {}, {} ms nach dem Ende der Phrase)",
                    n.params["confidence"], n.params["latency_ms"]
                );
                // SAFETY: posting to the daemon's own window.
                let _ =
                    unsafe { PostMessageW(Some(HWND(hwnd as _)), message, WPARAM(0), LPARAM(0)) };
            }
            method::WAKEWORD_STATE => {
                let reason = n.params["reason"].as_str().unwrap_or("");
                info!(
                    "Weckwort: {} {reason}",
                    n.params["state"].as_str().unwrap_or("")
                );
                // The user took the consent back or deleted the phrase: that holds until
                // the settings change.
                if n.params["state"] == "stopped" && matches!(reason, "revoked" | "deleted") {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
}
