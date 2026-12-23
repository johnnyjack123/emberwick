//! Tap or hold on the extra hotkey.
//!
//! `RegisterHotKey` only reports the key going down. To give the hotkey the
//! Copilot key's tap and hold (push-to-talk while held), the daemon polls the
//! physical state of the chord's main key after `WM_HOTKEY`, as it does for the
//! Copilot key during a hold (see `held`). Only that one key is read, and only
//! while a press is being watched.

use std::time::Instant;

use windows::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState;

/// Held at least this long counts as a hold; the shell uses the same threshold
/// for the Copilot key, so both feel alike.
pub const HOLD_MS: u128 = 300;

/// A hold that never ends (a stuck key, a lost key-up) stops after this long.
const MAX_HOLD_MS: u128 = 120_000;

/// What the daemon should do after a poll.
#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    /// Undecided or still held; keep polling.
    Wait,
    /// Released before the hold threshold.
    Tap,
    /// Held past the threshold: start the hold action, keep polling.
    HoldStart,
    /// Released after a hold, or given up: stop polling.
    HoldEnd(&'static str),
}

pub struct Press {
    started: Instant,
    holding: bool,
}

impl Press {
    pub fn start() -> Press {
        Press {
            started: Instant::now(),
            holding: false,
        }
    }

    pub fn elapsed_ms(&self) -> u128 {
        self.started.elapsed().as_millis()
    }

    pub fn on_poll(&mut self, down: bool) -> Step {
        let elapsed = self.elapsed_ms();
        self.step(down, elapsed)
    }

    fn step(&mut self, down: bool, elapsed_ms: u128) -> Step {
        match (self.holding, down) {
            (false, false) => Step::Tap,
            (false, true) if elapsed_ms >= HOLD_MS => {
                self.holding = true;
                Step::HoldStart
            }
            (false, true) => Step::Wait,
            (true, false) => Step::HoldEnd("Taste losgelassen"),
            (true, true) if elapsed_ms > MAX_HOLD_MS => Step::HoldEnd("Zeitlimit"),
            (true, true) => Step::Wait,
        }
    }
}

/// Physical state of a virtual key.
pub fn key_down(vk: u32) -> bool {
    // SAFETY: plain query; the high bit is the current state.
    unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quick_release_is_a_tap() {
        let mut p = Press::start();
        assert_eq!(p.step(true, 10), Step::Wait);
        assert_eq!(p.step(true, HOLD_MS - 1), Step::Wait);
        assert_eq!(p.step(false, HOLD_MS - 1), Step::Tap);
    }

    #[test]
    fn release_before_the_first_poll_is_a_tap() {
        let mut p = Press::start();
        assert_eq!(p.step(false, 0), Step::Tap);
    }

    #[test]
    fn holding_starts_once_and_ends_on_release() {
        let mut p = Press::start();
        assert_eq!(p.step(true, HOLD_MS), Step::HoldStart);
        assert_eq!(p.step(true, HOLD_MS + 15), Step::Wait);
        assert_eq!(p.step(true, 5_000), Step::Wait);
        assert_eq!(p.step(false, 5_015), Step::HoldEnd("Taste losgelassen"));
    }

    #[test]
    fn a_stuck_key_ends_the_hold() {
        let mut p = Press::start();
        assert_eq!(p.step(true, HOLD_MS), Step::HoldStart);
        assert_eq!(p.step(true, MAX_HOLD_MS + 1), Step::HoldEnd("Zeitlimit"));
    }
}
