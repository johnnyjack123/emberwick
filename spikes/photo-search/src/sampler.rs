//! Peak memory per phase (from embed-bench).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use crate::sys;

/// Samples private bytes and working set every 10 ms and keeps the maximum
/// since the last `take`, so each phase gets its own peak.
pub struct Sampler {
    stop: Arc<AtomicBool>,
    private: Arc<AtomicU64>,
    ws: Arc<AtomicU64>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Sampler {
    pub fn start() -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let private = Arc::new(AtomicU64::new(0));
        let ws = Arc::new(AtomicU64::new(0));
        let (s, p, w) = (stop.clone(), private.clone(), ws.clone());
        let handle = std::thread::spawn(move || {
            while !s.load(Ordering::Relaxed) {
                let m = sys::mem();
                p.fetch_max((m.private * 1024.0) as u64, Ordering::Relaxed);
                w.fetch_max((m.ws * 1024.0) as u64, Ordering::Relaxed);
                std::thread::sleep(Duration::from_millis(10));
            }
        });
        Self { stop, private, ws, handle: Some(handle) }
    }

    /// (peak private, peak working set) in MiB since the last call.
    pub fn take(&self) -> (f64, f64) {
        let m = sys::mem();
        let p = self.private.swap((m.private * 1024.0) as u64, Ordering::Relaxed) as f64 / 1024.0;
        let w = self.ws.swap((m.ws * 1024.0) as u64, Ordering::Relaxed) as f64 / 1024.0;
        (p.max(m.private), w.max(m.ws))
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
