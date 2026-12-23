//! What the install thread is doing, for the dialog (which polls it on a timer)
//! and the log.

use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

use pilotlight_core::info;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub text: String,
    pub done: u64,
    /// 0 = no measurable progress (marquee).
    pub total: u64,
    /// Only downloads can be cancelled; the steps before them are short and
    /// stopping halfway would leave a broken install.
    pub cancellable: bool,
}

impl Status {
    /// Position on a 0–1000 bar.
    pub fn permille(&self) -> u32 {
        if self.total == 0 {
            return 0;
        }
        (self.done.min(self.total) as u128 * 1000 / self.total as u128) as u32
    }
}

#[derive(Default)]
pub struct Progress {
    status: Mutex<Status>,
    /// Set by the dialog's cancel button; only the model downloads stop for it.
    pub cancel: AtomicBool,
}

impl Progress {
    pub fn step(&self, text: &str) {
        self.set(text, false);
    }

    /// A step the cancel button may stop.
    pub fn download(&self, text: &str) {
        self.set(text, true);
    }

    fn set(&self, text: &str, cancellable: bool) {
        info!("{text}");
        let mut s = self.status.lock().unwrap_or_else(|e| e.into_inner());
        *s = Status {
            text: text.to_string(),
            done: 0,
            total: 0,
            cancellable,
        };
    }

    pub fn progress(&self, done: u64, total: u64) {
        let mut s = self.status.lock().unwrap_or_else(|e| e.into_inner());
        s.done = done;
        s.total = total;
    }

    pub fn snapshot(&self) -> Status {
        self.status
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_reset_the_bar() {
        let p = Progress::default();
        p.step("Dateien");
        p.progress(50, 200);
        assert_eq!(p.snapshot().permille(), 250);
        p.progress(300, 200);
        assert_eq!(p.snapshot().permille(), 1000);
        p.step("Weiter");
        assert_eq!(p.snapshot().permille(), 0);
        assert!(!p.snapshot().cancellable);
        p.download("Modelle");
        assert!(p.snapshot().cancellable && p.snapshot().text == "Modelle");
    }
}
