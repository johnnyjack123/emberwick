//! Physical state of the Copilot key while the shell reports a hold.
//!
//! On the Snapdragon laptop this was built on, the shell sent "hold stop" about
//! 70 ms after "hold start" although the key was still down, which ended every
//! push-to-talk before the microphone was open. So the daemon does not take the
//! shell's word for the end of a hold: it polls the keys of the chord the
//! firmware sends (LWin + LShift + F23) and ends the hold once they are up.
//!
//! Only these three keys are read, and only during a hold.

use std::time::Instant;

use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_F23, VK_LSHIFT, VK_LWIN};

/// Bits of [`Keys`].
const F23: u8 = 1;
const LWIN: u8 = 2;
const LSHIFT: u8 = 4;

/// A hold that never ends (a stuck key, a lost key-up) stops after this long.
const MAX_HOLD_MS: u128 = 120_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Keys(u8);

impl Keys {
    pub fn now() -> Keys {
        let down = |vk: u16| {
            // SAFETY: plain query; the high bit is the current state.
            unsafe { GetAsyncKeyState(vk as i32) as u16 & 0x8000 != 0 }
        };
        let mut bits = 0;
        if down(VK_F23.0) {
            bits |= F23;
        }
        if down(VK_LWIN.0) {
            bits |= LWIN;
        }
        if down(VK_LSHIFT.0) {
            bits |= LSHIFT;
        }
        Keys(bits)
    }

    /// The firmware may release F23 early and keep the modifiers down, or the
    /// other way round; either half of the chord still down means "held".
    pub fn held(self) -> bool {
        self.0 & F23 != 0 || self.0 & (LWIN | LSHIFT) == LWIN | LSHIFT
    }
}

impl std::fmt::Display for Keys {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut parts = Vec::new();
        for (bit, name) in [(LWIN, "Win"), (LSHIFT, "Umschalt"), (F23, "F23")] {
            if self.0 & bit != 0 {
                parts.push(name);
            }
        }
        if parts.is_empty() {
            f.write_str("keine Taste")
        } else {
            f.write_str(&parts.join("+"))
        }
    }
}

/// What the daemon should do after an observation.
#[derive(Debug, PartialEq, Eq)]
pub enum Verdict {
    /// The hold goes on; keep polling.
    Holding,
    /// The hold is over; forward the stop.
    Ended(&'static str),
}

pub struct Watch {
    started: Instant,
    last: Keys,
    /// The keys were seen down at least once. Without that (for example when
    /// the hook fallback swallows the chord) only the shell's stop counts.
    seen_held: bool,
    shell_stopped: bool,
}

impl Watch {
    pub fn start(keys: Keys) -> Watch {
        Watch {
            started: Instant::now(),
            last: keys,
            seen_held: keys.held(),
            shell_stopped: false,
        }
    }

    pub fn elapsed_ms(&self) -> u128 {
        self.started.elapsed().as_millis()
    }

    /// The shell reported the end of the hold.
    pub fn on_shell_stop(&mut self, keys: Keys) -> Verdict {
        self.shell_stopped = true;
        self.observe(keys)
    }

    /// A poll tick. Returns the keys that changed since the last observation
    /// for the log, and the verdict.
    pub fn on_poll(&mut self, keys: Keys) -> (Option<Keys>, Verdict) {
        let changed = (keys != self.last).then_some(keys);
        (changed, self.observe(keys))
    }

    fn observe(&mut self, keys: Keys) -> Verdict {
        self.last = keys;
        self.seen_held |= keys.held();
        if self.elapsed_ms() > MAX_HOLD_MS {
            return Verdict::Ended("Zeitlimit");
        }
        match (self.seen_held, keys.held()) {
            (true, false) => Verdict::Ended("Taste losgelassen"),
            (false, _) if self.shell_stopped => Verdict::Ended("Windows meldet Ende"),
            _ => Verdict::Holding,
        }
    }

    pub fn shell_stopped(&self) -> bool {
        self.shell_stopped
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const CHORD: Keys = Keys(F23 | LWIN | LSHIFT);
    const NONE: Keys = Keys(0);

    #[test]
    fn early_shell_stop_waits_for_the_key() {
        let mut w = Watch::start(CHORD);
        assert_eq!(w.on_shell_stop(CHORD), Verdict::Holding);
        assert_eq!(w.on_poll(CHORD), (None, Verdict::Holding));
        assert_eq!(
            w.on_poll(NONE),
            (Some(NONE), Verdict::Ended("Taste losgelassen"))
        );
    }

    #[test]
    fn release_before_the_shell_stop_ends_at_once() {
        let mut w = Watch::start(CHORD);
        assert_eq!(w.on_poll(NONE).1, Verdict::Ended("Taste losgelassen"));
    }

    #[test]
    fn modifiers_alone_still_count_as_held() {
        let mut w = Watch::start(Keys(LWIN | LSHIFT));
        assert_eq!(w.on_shell_stop(Keys(LWIN | LSHIFT)), Verdict::Holding);
        assert_eq!(w.on_poll(Keys(LWIN)).1, Verdict::Ended("Taste losgelassen"));
    }

    #[test]
    fn invisible_keys_leave_the_decision_to_the_shell() {
        // The hook fallback swallows the chord, so the keys never show as down.
        let mut w = Watch::start(NONE);
        assert_eq!(w.on_poll(NONE).1, Verdict::Holding);
        assert_eq!(w.on_shell_stop(NONE), Verdict::Ended("Windows meldet Ende"));
    }

    #[test]
    fn keys_print_in_german() {
        assert_eq!(CHORD.to_string(), "Win+Umschalt+F23");
        assert_eq!(NONE.to_string(), "keine Taste");
    }
}
