//! Time-based animation helpers.
//!
//! Every animated value in the scenes is a pure function of "now" and a start
//! timestamp. That keeps the live renderer and the offscreen snapshot renderer
//! bit-identical: a snapshot at `--at 1.25` just evaluates the same functions.

use windows::Win32::UI::WindowsAndMessaging::{
    SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS, SystemParametersInfoW,
};
use windows::core::BOOL;

/// "Animation effects" in Settings > Accessibility > Visual effects. Off
/// means things appear and disappear without fading.
pub fn animations_enabled() -> bool {
    let mut on = BOOL(1);
    let read = unsafe {
        SystemParametersInfoW(
            SPI_GETCLIENTAREAANIMATION,
            0,
            Some(&mut on as *mut BOOL as *mut _),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )
    };
    read.is_err() || on.as_bool()
}

pub fn clamp01(x: f32) -> f32 {
    x.clamp(0.0, 1.0)
}

pub fn lerp(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}

/// Normalised progress of an animation that started at `start` and lasts `dur` seconds.
pub fn progress(now: f64, start: f64, dur: f64) -> f32 {
    if dur <= 0.0 {
        return 1.0;
    }
    clamp01(((now - start) / dur) as f32)
}

pub fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = clamp01((x - e0) / (e1 - e0));
    t * t * (3.0 - 2.0 * t)
}

pub fn ease_out_cubic(t: f32) -> f32 {
    let u = 1.0 - clamp01(t);
    1.0 - u * u * u
}

pub fn ease_in_cubic(t: f32) -> f32 {
    let t = clamp01(t);
    t * t * t
}

pub fn ease_in_out_cubic(t: f32) -> f32 {
    let t = clamp01(t);
    if t < 0.5 {
        4.0 * t * t * t
    } else {
        1.0 - (-2.0 * t + 2.0).powi(3) / 2.0
    }
}

pub fn ease_out_quint(t: f32) -> f32 {
    let u = 1.0 - clamp01(t);
    1.0 - u.powi(5)
}

/// Critically-damped-ish spring step response (0 -> 1) with a small overshoot.
/// Used where a plain ease would feel too "linear" (selection frame snapping in).
pub fn spring(t: f32, omega: f32, zeta: f32) -> f32 {
    if t <= 0.0 {
        return 0.0;
    }
    if zeta >= 1.0 {
        // Critically damped: no overshoot.
        return 1.0 - (1.0 + omega * t) * (-omega * t).exp();
    }
    let wd = omega * (1.0 - zeta * zeta).sqrt();
    let env = (-zeta * omega * t).exp();
    1.0 - env * ((wd * t).cos() + (zeta * omega / wd) * (wd * t).sin())
}

/// CSS-style cubic-bezier timing function. Fluent and Material publish their
/// motion curves in this form, so we can copy the design tokens verbatim.
#[derive(Clone, Copy, Debug)]
pub struct CubicBezier {
    cx: f32,
    bx: f32,
    ax: f32,
    cy: f32,
    by: f32,
    ay: f32,
}

impl CubicBezier {
    pub const fn new(x1: f32, y1: f32, x2: f32, y2: f32) -> Self {
        let cx = 3.0 * x1;
        let bx = 3.0 * (x2 - x1) - cx;
        let ax = 1.0 - cx - bx;
        let cy = 3.0 * y1;
        let by = 3.0 * (y2 - y1) - cy;
        let ay = 1.0 - cy - by;
        Self {
            cx,
            bx,
            ax,
            cy,
            by,
            ay,
        }
    }

    fn sample_x(&self, t: f32) -> f32 {
        ((self.ax * t + self.bx) * t + self.cx) * t
    }

    fn sample_y(&self, t: f32) -> f32 {
        ((self.ay * t + self.by) * t + self.cy) * t
    }

    fn sample_dx(&self, t: f32) -> f32 {
        (3.0 * self.ax * t + 2.0 * self.bx) * t + self.cx
    }

    /// Newton-Raphson with a bisection fallback (same strategy as WebKit's UnitBezier):
    /// Newton converges in 2-3 steps for typical curves, bisection covers flat regions.
    pub fn eval(&self, x: f32) -> f32 {
        let x = clamp01(x);
        let mut t = x;
        for _ in 0..8 {
            let err = self.sample_x(t) - x;
            if err.abs() < 1e-5 {
                return self.sample_y(t);
            }
            let d = self.sample_dx(t);
            if d.abs() < 1e-6 {
                break;
            }
            t -= err / d;
        }
        let (mut lo, mut hi) = (0.0f32, 1.0f32);
        t = x;
        for _ in 0..32 {
            let v = self.sample_x(t);
            if (v - x).abs() < 1e-5 {
                break;
            }
            if x > v {
                lo = t
            } else {
                hi = t
            }
            t = (lo + hi) * 0.5;
        }
        self.sample_y(t)
    }
}

/// Fluent 2 "decelerate max": entrances (things arriving on screen).
pub const FLUENT_DECELERATE: CubicBezier = CubicBezier::new(0.1, 0.9, 0.2, 1.0);
/// Fluent 2 "accelerate mid": exits; leaves quickly without a long tail.
pub const FLUENT_ACCELERATE: CubicBezier = CubicBezier::new(0.7, 0.0, 1.0, 0.5);
/// Fluent 2 "easy ease": state changes of something already visible.
pub const FLUENT_EASY: CubicBezier = CubicBezier::new(0.33, 0.0, 0.67, 1.0);

/// Fluent 2 motion durations in seconds.
pub mod duration {
    /// Hover and press feedback.
    pub const FAST: f64 = 0.083;
    /// Small state changes (fades, focus).
    pub const NORMAL: f64 = 0.167;
    /// Surfaces entering or resizing.
    pub const SLOW: f64 = 0.25;
}

/// Exponential follower for values that react to input (hover, audio level).
/// Frame-rate independent because the step uses the real elapsed time.
#[derive(Clone, Copy, Debug, Default)]
pub struct Follower {
    pub value: f32,
}

impl Follower {
    pub fn new(value: f32) -> Self {
        Self { value }
    }

    pub fn step(&mut self, target: f32, dt: f32, tau_up: f32, tau_down: f32) -> f32 {
        let tau = if target > self.value {
            tau_up
        } else {
            tau_down
        };
        let k = if tau <= 0.0 {
            1.0
        } else {
            1.0 - (-dt / tau).exp()
        };
        self.value += (target - self.value) * k;
        // Snap the asymptotic tail so idle widgets stop requesting frames.
        if (target - self.value).abs() < 1e-3 {
            self.value = target;
        }
        self.value
    }

    /// True while the value has not reached `target`.
    pub fn moving(&self, target: f32) -> bool {
        self.value != target
    }
}

/// Critically damped spring integrated with the real frame time. Used for
/// values that get retargeted while moving (scroll offset, growing surfaces):
/// unlike a fixed-duration tween it keeps its velocity across retargets, so
/// there is no visible kink when a new wheel notch arrives mid-animation.
#[derive(Clone, Copy, Debug, Default)]
pub struct Spring {
    pub value: f32,
    pub velocity: f32,
}

impl Spring {
    pub fn new(value: f32) -> Self {
        Self {
            value,
            velocity: 0.0,
        }
    }

    /// `omega` is the natural frequency (rad/s); ~25 settles in about 0.25 s.
    pub fn step(&mut self, target: f32, dt: f32, omega: f32) -> f32 {
        // Sub-steps keep the explicit integration stable after a long frame.
        let n = ((dt / 0.004).ceil() as usize).clamp(1, 32);
        let h = dt / n as f32;
        for _ in 0..n {
            let accel = omega * omega * (target - self.value) - 2.0 * omega * self.velocity;
            self.velocity += accel * h;
            self.value += self.velocity * h;
        }
        if (target - self.value).abs() < 0.01 && self.velocity.abs() < 0.5 {
            self.value = target;
            self.velocity = 0.0;
        }
        self.value
    }

    pub fn snap(&mut self, v: f32) {
        self.value = v;
        self.velocity = 0.0;
    }

    pub fn moving(&self, target: f32) -> bool {
        self.value != target || self.velocity != 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bezier_endpoints() {
        assert!((FLUENT_DECELERATE.eval(0.0)).abs() < 1e-4);
        assert!((FLUENT_DECELERATE.eval(1.0) - 1.0).abs() < 1e-4);
        assert!(FLUENT_DECELERATE.eval(0.3) > 0.8);
    }

    #[test]
    fn spring_settles() {
        assert!((spring(3.0, 18.0, 0.7) - 1.0).abs() < 1e-3);
    }

    #[test]
    fn spring_follower_reaches_target_and_stops() {
        let mut s = Spring::new(0.0);
        for _ in 0..120 {
            s.step(100.0, 1.0 / 60.0, 25.0);
        }
        assert_eq!(s.value, 100.0);
        assert!(!s.moving(100.0));
    }

    #[test]
    fn follower_snaps_tail() {
        let mut f = Follower::new(0.0);
        for _ in 0..60 {
            f.step(1.0, 1.0 / 60.0, 0.05, 0.05);
        }
        assert_eq!(f.value, 1.0);
    }
}
