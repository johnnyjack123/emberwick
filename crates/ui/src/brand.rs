//! Pilotlight's brand glyph: the line flame of the app icon, drawn with Direct2D.
//!
//! Paths and colours are those of `packaging/icon/pilotlight.small.svg`, the icon's
//! drawing for 16–32 px, which is also the size range of the glyph in the app. Change
//! both together. Callers build one [`Flame`] per device and draw it every frame.

use std::f32::consts::TAU;

use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Brush, ID2D1LinearGradientBrush, ID2D1PathGeometry1, ID2D1StrokeStyle,
};
use windows::core::Result;
use windows_numerics::{Matrix3x2, Vector2};

use crate::gfx::{Gfx, get_transform, v2};
use crate::theme::{Color, rgba, with_alpha};

/// The flame's line, deep blue at the base to sky blue at the tip: the deep end holds
/// the outline on light surfaces, the bright end on dark ones.
pub const FLAME_BASE: Color = rgba(0x1F5FE6, 1.0);
pub const FLAME_TIP: Color = rgba(0x33A6FF, 1.0);
/// The pilot inside, orange at its base to amber at its tip. The warm pilot is what
/// keeps a blue outline from reading as a water drop.
pub const PILOT_BASE: Color = rgba(0xFF8A1F, 1.0);
pub const PILOT_TIP: Color = rgba(0xFFB938, 1.0);
/// The glow that rises along the line while the flame is busy, as if the pilot's heat
/// climbed the flame. It lies under the line: a light drawn over it would blend with
/// the blue into grey, and a white one would vanish on light surfaces.
pub const SHIMMER: Color = rgba(0xFFB938, 1.0);

type Pt = (f32, f32);

/// A closed outline in the SVG's 32-unit grid: a start point, then cubic segments
/// (control, control, end) back to it.
struct Outline {
    start: Pt,
    segs: &'static [[Pt; 3]],
}

/// Starts and ends at the tip, so the round join of the closed figure rounds the point.
const FLAME: Outline = Outline {
    start: (20.4, 2.4),
    segs: &[
        [(19.0, 5.6), (19.8, 8.0), (21.8, 10.8)],
        [(24.0, 13.8), (25.4, 16.6), (25.4, 20.0)],
        [(25.4, 24.9), (21.4, 28.4), (16.0, 28.4)],
        [(10.6, 28.4), (6.6, 24.9), (6.6, 20.2)],
        [(6.6, 15.4), (9.6, 12.6), (12.6, 10.2)],
        [(16.0, 7.6), (19.0, 6.0), (20.4, 2.4)],
    ],
};

const PILOT: Outline = Outline {
    start: (17.4, 13.8),
    segs: &[
        [(17.1, 16.4), (19.8, 18.0), (19.8, 21.0)],
        [(19.8, 22.9), (18.2, 24.0), (16.1, 24.0)],
        [(14.0, 24.0), (12.4, 22.9), (12.4, 21.0)],
        [(12.4, 18.0), (16.0, 16.6), (17.4, 13.8)],
    ],
};

/// One grid unit in glyph space, where the 32-unit square is [-1, 1]². The small drawing
/// scales the paths by 1.06 about (16, 15.4), which then becomes the centre.
const UNIT: f32 = 1.06 / 16.0;
const CENTRE: Pt = (16.0, 15.4);
/// Line widths of the small drawing, in grid units. The pilot is filled and outlined
/// thinly, which rounds its tip like the stroke rounds the flame's.
const FLAME_W: f32 = 3.2;
const PILOT_W: f32 = 1.2;

fn unit((x, y): Pt) -> Vector2 {
    v2((x - CENTRE.0) * UNIT, (y - CENTRE.1) * UNIT)
}

impl Outline {
    /// Lowest point in glyph space: the anchor about which the part moves.
    fn base_y(&self) -> f32 {
        self.segs
            .iter()
            .map(|s| unit(s[2]).y)
            .fold(f32::MIN, f32::max)
    }

    fn geometry(&self, gfx: &Gfx) -> Result<ID2D1PathGeometry1> {
        // SAFETY: the sink is open for the duration of the closure.
        gfx.path(|s| unsafe {
            s.BeginFigure(unit(self.start), D2D1_FIGURE_BEGIN_FILLED);
            for &[c1, c2, end] in self.segs {
                s.AddBezier(&D2D1_BEZIER_SEGMENT {
                    point1: unit(c1),
                    point2: unit(c2),
                    point3: unit(end),
                });
            }
            s.EndFigure(D2D1_FIGURE_END_CLOSED);
        })
    }
}

/// The flame glyph: geometry, stroke style and brushes, built once per device.
/// Theme independent: the deep blue holds on light surfaces, the bright blue on dark.
pub struct Flame {
    flame: ID2D1PathGeometry1,
    pilot: ID2D1PathGeometry1,
    round: ID2D1StrokeStyle,
    flame_brush: ID2D1LinearGradientBrush,
    pilot_brush: ID2D1LinearGradientBrush,
    shimmer_brush: ID2D1LinearGradientBrush,
}

impl Flame {
    pub fn new(gfx: &Gfx) -> Result<Self> {
        let clear = with_alpha(SHIMMER, 0.0);
        Ok(Self {
            flame: FLAME.geometry(gfx)?,
            pilot: PILOT.geometry(gfx)?,
            round: gfx.stroke_style_round()?,
            flame_brush: gfx.linear_gradient(
                unit((16.0, 29.0)),
                unit((16.0, 3.0)),
                &[(0.0, FLAME_BASE), (1.0, FLAME_TIP)],
            )?,
            pilot_brush: gfx.linear_gradient(
                unit((16.0, 24.5)),
                unit((16.0, 13.0)),
                &[(0.0, PILOT_BASE), (1.0, PILOT_TIP)],
            )?,
            // End points move every frame; clamping keeps the line clear outside the band.
            shimmer_brush: gfx.linear_gradient(
                v2(0.0, 0.0),
                v2(0.0, -1.0),
                &[(0.0, clear), (0.5, SHIMMER), (1.0, clear)],
            )?,
        })
    }

    /// Draws the flame centred at `c` in a square reaching `r` DIPs from the centre to
    /// each edge, like the icon in its canvas (the sparkle's radius fits as is).
    /// `busy` (0..1, eased by the caller) brings it to life, driven by `t` in seconds:
    /// a warm glow rises along the line, the pilot burns taller and flickers and the
    /// flame sways a little. At 0 the glyph is still and `t` is ignored, so an idle
    /// caller needs no animation frames.
    pub fn draw(&self, gfx: &Gfx, c: Vector2, r: f32, opacity: f32, busy: f32, t: f32) {
        let busy = busy.clamp(0.0, 1.0);
        let m = motion(busy, t);
        let (flame_w, pilot_w) = (FLAME_W * UNIT, PILOT_W * UNIT);
        // SAFETY: drawing between BeginDraw/EndDraw of the caller; the transform is restored.
        unsafe {
            let old = get_transform(&gfx.dc);
            let place = Matrix3x2::scale(r, r) * Matrix3x2::translation(c.x, c.y) * old;
            gfx.dc.SetTransform(&(m.flame * place));
            if let Some(y) = m.shimmer {
                self.shimmer_brush.SetStartPoint(v2(0.0, y + SHIMMER_HALF));
                self.shimmer_brush.SetEndPoint(v2(0.0, y - SHIMMER_HALF));
                // A wide faint pass and a narrower stronger one stand in for a blur.
                for (width, alpha) in SHIMMER_PASSES {
                    self.shimmer_brush.SetOpacity(opacity * busy * alpha);
                    gfx.dc.DrawGeometry(
                        &self.flame,
                        &self.shimmer_brush,
                        flame_w * width,
                        &self.round,
                    );
                }
            }
            self.flame_brush.SetOpacity(opacity);
            self.pilot_brush.SetOpacity(opacity);
            gfx.dc
                .DrawGeometry(&self.flame, &self.flame_brush, flame_w, &self.round);
            gfx.dc.SetTransform(&(m.pilot * m.flame * place));
            gfx.dc
                .FillGeometry(&self.pilot, &self.pilot_brush, None::<&ID2D1Brush>);
            gfx.dc
                .DrawGeometry(&self.pilot, &self.pilot_brush, pilot_w, &self.round);
            gfx.dc.SetTransform(&old);
        }
    }
}

/// The glow rises from the base to past the tip in `SHIMMER_RISE` seconds, then rests
/// out of sight until the period is over: a calm rhythm instead of a busy loop.
const SHIMMER_RISE: f32 = 1.2;
const SHIMMER_PERIOD: f32 = 1.8;
/// Half the height of the glow band in glyph units, about a quarter of the flame.
const SHIMMER_HALF: f32 = 0.42;
/// Glow passes under the line: width as a multiple of the line's, and opacity.
const SHIMMER_PASSES: [(f32, f32); 2] = [(2.8, 0.35), (1.8, 0.7)];

/// Motion of one frame in glyph space: the flame's transform, the pilot's (applied
/// before the flame's), and the centre of the rising glow while it is in sight.
struct Motion {
    flame: Matrix3x2,
    pilot: Matrix3x2,
    shimmer: Option<f32>,
}

/// Each part stretches about its own base, so the flame stays seated and the pilot
/// stays on its burner. Two unrelated frequencies per part keep the motion from
/// visibly repeating; amplitudes stay small because a pilot light is calm. The pilot
/// burns a little taller while busy, so the flame looks lit up even in a still frame.
fn motion(busy: f32, t: f32) -> Motion {
    if busy <= 0.0 {
        return Motion {
            flame: Matrix3x2::identity(),
            pilot: Matrix3x2::identity(),
            shimmer: None,
        };
    }
    let wave = |hz: f32, phase: f32| (TAU * hz * t + phase).sin();
    let flame_h = 1.0 + busy * (0.02 + 0.015 * wave(1.3, 0.0));
    let flame_lean = busy * 0.035 * wave(0.7, 1.1);
    let pilot = wave(1.9, 0.4);
    let pilot_h = 1.0 + busy * (0.12 + 0.08 * pilot + 0.04 * wave(3.7, 0.0));
    let pilot_w = 1.0 - busy * 0.05 * pilot;
    let pilot_lean = busy * 0.08 * wave(0.9, 0.3);
    // From just below the widest glow pass at the base to just past it at the tip.
    let reach = FLAME_W * UNIT * SHIMMER_PASSES[0].0 / 2.0 + SHIMMER_HALF;
    let (from, to) = (FLAME.base_y() + reach, unit(FLAME.start).y - reach);
    let p = t.rem_euclid(SHIMMER_PERIOD) / SHIMMER_RISE;
    let shimmer = (p < 1.0).then_some(from + (to - from) * p * p * (3.0 - 2.0 * p));
    Motion {
        flame: anchored(FLAME.base_y(), 1.0, flame_h, flame_lean),
        pilot: anchored(PILOT.base_y(), pilot_w, pilot_h, pilot_lean),
        shimmer,
    }
}

/// Scales by (`sx`, `sy`) about the point (0, `base`), then shifts every point
/// sideways by `lean` per unit of height above the base.
fn anchored(base: f32, sx: f32, sy: f32, lean: f32) -> Matrix3x2 {
    Matrix3x2 {
        m11: sx,
        m12: 0.0,
        m21: -lean * sy,
        m22: sy,
        m31: lean * sy * base,
        m32: base * (1.0 - sy),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn apply(m: &Matrix3x2, p: Vector2) -> Vector2 {
        v2(
            p.x * m.m11 + p.y * m.m21 + m.m31,
            p.x * m.m12 + p.y * m.m22 + m.m32,
        )
    }

    #[test]
    fn drawing_fits_the_square_with_its_line() {
        let half_line = FLAME_W * UNIT / 2.0;
        for &[_, _, p] in FLAME.segs {
            let p = unit(p);
            assert!(p.x.abs() + half_line < 1.0 && p.y.abs() + half_line < 1.0);
        }
        // Tip and base sit symmetrically about the centre.
        assert!((unit(FLAME.start).y + FLAME.base_y()).abs() < 1e-6);
    }

    #[test]
    fn outlines_are_closed() {
        for o in [&FLAME, &PILOT] {
            assert_eq!(o.segs[o.segs.len() - 1][2], o.start);
        }
    }

    #[test]
    fn motion_keeps_the_bases_in_place() {
        for t in [0.0, 0.13, 0.5, 1.7, 9.3] {
            let m = motion(1.0, t);
            for (tf, base) in [(m.flame, FLAME.base_y()), (m.pilot, PILOT.base_y())] {
                // The base stays level; the pilot narrows about the axis, which stays put.
                for x in [-0.3, 0.0, 0.3] {
                    assert!((apply(&tf, v2(x, base)).y - base).abs() < 1e-6);
                }
                let axis = apply(&tf, v2(0.0, base));
                assert!(axis.x.abs() < 1e-6);
            }
            let side = apply(&m.flame, v2(0.3, FLAME.base_y()));
            assert!((side.x - 0.3).abs() < 1e-6);
        }
    }

    #[test]
    fn glow_climbs_from_below_the_base_to_past_the_tip_then_rests() {
        let at = |t: f32| motion(1.0, t).shimmer;
        let start = at(0.0).unwrap_or(f32::NAN);
        let end = at(SHIMMER_RISE * 0.999).unwrap_or(f32::NAN);
        assert!(start > FLAME.base_y() + SHIMMER_HALF);
        assert!(end < unit(FLAME.start).y - SHIMMER_HALF);
        let (a, b) = (at(0.3), at(0.9));
        assert!(a.zip(b).is_some_and(|(a, b)| a > b));
        assert!(at(SHIMMER_RISE + 0.01).is_none());
        let again = at(SHIMMER_PERIOD + 0.3);
        assert!(a.zip(again).is_some_and(|(a, b)| (a - b).abs() < 1e-4));
    }

    #[test]
    fn idle_is_still() {
        let m = motion(0.0, 1.234);
        assert_eq!(m.flame, Matrix3x2::identity());
        assert_eq!(m.pilot, Matrix3x2::identity());
        assert!(m.shimmer.is_none());
    }
}
