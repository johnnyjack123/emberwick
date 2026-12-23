//! Pilotlight's brand glyph: the pilot flame of the app icon, drawn with Direct2D.
//!
//! Outline and colours are those of `packaging/icon/pilotlight.svg` (32-unit grid,
//! mapped here to [-1, 1]); change both together. Callers build one [`Flame`] per
//! device and draw it every frame.

use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_BEZIER_SEGMENT, D2D1_FIGURE_BEGIN_FILLED, D2D1_FIGURE_END_CLOSED,
};
use windows::Win32::Graphics::Direct2D::{
    ID2D1Brush, ID2D1LinearGradientBrush, ID2D1PathGeometry1, ID2D1RadialGradientBrush,
};
use windows::core::Result;
use windows_numerics::{Matrix3x2, Vector2};

use crate::gfx::{Gfx, get_transform, v2};
use crate::theme::{Color, rgba};

/// Outer flame, a radial glow around the core: bright near it, deep blue at the
/// edges so the outline holds on light surfaces too.
pub const FLAME_GLOW: Color = rgba(0x46BEFF, 1.0);
pub const FLAME_MID: Color = rgba(0x2F8CF5, 1.0);
pub const FLAME_EDGE: Color = rgba(0x1D4FD6, 1.0);
/// Warm core, amber at its tip and nearly white at the base. The warm core is what
/// keeps a blue flame from reading as a water drop.
pub const CORE_TIP: Color = rgba(0xFFC24D, 1.0);
pub const CORE_BASE: Color = rgba(0xFFF3D1, 1.0);

type Pt = (f32, f32);

/// Right half of a symmetric outline in the SVG's grid: the top point, then cubic
/// segments down to the flat base. The left half is its mirror image.
struct Half {
    top: Pt,
    segs: [[Pt; 3]; 3],
}

const FLAME: Half = Half {
    top: (16.0, 2.5),
    segs: [
        [(16.8, 6.6), (19.6, 9.8), (22.4, 13.4)],
        [(25.4, 17.2), (27.5, 20.6), (27.5, 24.2)],
        [(27.5, 27.8), (25.2, 30.0), (21.6, 30.0)],
    ],
};

const CORE: Half = Half {
    top: (16.0, 14.0),
    segs: [
        [(16.5, 16.6), (18.2, 18.6), (19.5, 20.6)],
        [(20.5, 22.2), (21.0, 23.4), (21.0, 24.6)],
        [(21.0, 26.6), (19.6, 27.6), (17.6, 27.6)],
    ],
};

/// Glyph space: the icon's 32-unit square becomes [-1, 1]², so drawing scales by the radius.
fn unit((x, y): Pt) -> Vector2 {
    v2((x - 16.0) / 16.0, (y - 16.0) / 16.0)
}

fn mirrored((x, y): Pt) -> Vector2 {
    unit((32.0 - x, y))
}

impl Half {
    fn base_y(&self) -> f32 {
        unit(self.segs[self.segs.len() - 1][2]).y
    }

    fn geometry(&self, gfx: &Gfx) -> Result<ID2D1PathGeometry1> {
        let bezier = |c1, c2, end| D2D1_BEZIER_SEGMENT {
            point1: c1,
            point2: c2,
            point3: end,
        };
        // SAFETY: the sink is open for the duration of the closure.
        gfx.path(|s| unsafe {
            s.BeginFigure(unit(self.top), D2D1_FIGURE_BEGIN_FILLED);
            for [c1, c2, end] in self.segs {
                s.AddBezier(&bezier(unit(c1), unit(c2), unit(end)));
            }
            s.AddLine(mirrored(self.segs[self.segs.len() - 1][2]));
            // Back up the left side: the same segments, mirrored and reversed.
            for (i, [c1, c2, _]) in self.segs.iter().enumerate().rev() {
                let start = if i == 0 {
                    self.top
                } else {
                    self.segs[i - 1][2]
                };
                s.AddBezier(&bezier(mirrored(*c2), mirrored(*c1), mirrored(start)));
            }
            s.EndFigure(D2D1_FIGURE_END_CLOSED);
        })
    }
}

/// The flame glyph: two cached geometries and their gradient brushes, built once per
/// device. Theme independent: the deep edge holds on light surfaces, the glow on dark.
pub struct Flame {
    outer: ID2D1PathGeometry1,
    core: ID2D1PathGeometry1,
    outer_brush: ID2D1RadialGradientBrush,
    core_brush: ID2D1LinearGradientBrush,
}

impl Flame {
    pub fn new(gfx: &Gfx) -> Result<Self> {
        let glow_r = 17.0 / 16.0;
        Ok(Self {
            outer: FLAME.geometry(gfx)?,
            core: CORE.geometry(gfx)?,
            outer_brush: gfx.radial_gradient(
                unit((16.0, 24.0)),
                glow_r,
                glow_r,
                &[(0.0, FLAME_GLOW), (0.45, FLAME_MID), (1.0, FLAME_EDGE)],
            )?,
            core_brush: gfx.linear_gradient(
                unit((16.0, 14.0)),
                unit((16.0, 27.6)),
                &[(0.0, CORE_TIP), (1.0, CORE_BASE)],
            )?,
        })
    }

    /// Draws the flame centred at `c` in a square reaching `r` DIPs from the centre to
    /// each edge, like the icon in its canvas (the sparkle's radius fits as is).
    /// `flicker` (0..1) blends in a gentle flicker of the flame and its core driven
    /// by `t` in seconds; at 0 the glyph is still and `t` is ignored, so an idle
    /// caller needs no animation frames.
    pub fn draw(&self, gfx: &Gfx, c: Vector2, r: f32, opacity: f32, flicker: f32, t: f32) {
        let (outer, core) = flicker_transforms(flicker.clamp(0.0, 1.0), t);
        // SAFETY: drawing between BeginDraw/EndDraw of the caller; the transform is restored.
        unsafe {
            let old = get_transform(&gfx.dc);
            let place = Matrix3x2::scale(r, r) * Matrix3x2::translation(c.x, c.y) * old;
            self.outer_brush.SetOpacity(opacity);
            self.core_brush.SetOpacity(opacity);
            gfx.dc.SetTransform(&(outer * place));
            gfx.dc
                .FillGeometry(&self.outer, &self.outer_brush, None::<&ID2D1Brush>);
            gfx.dc.SetTransform(&(core * outer * place));
            gfx.dc
                .FillGeometry(&self.core, &self.core_brush, None::<&ID2D1Brush>);
            gfx.dc.SetTransform(&old);
        }
    }
}

/// Glyph-space transforms of the flame and of its core (applied before the flame's).
/// Each part stretches about its own base, so the flame stays seated on its burner,
/// and the flame leans a little. Two unrelated frequencies per part keep the motion
/// from visibly repeating; the amplitudes stay small because a pilot light is calm.
fn flicker_transforms(a: f32, t: f32) -> (Matrix3x2, Matrix3x2) {
    if a <= 0.0 {
        return (Matrix3x2::identity(), Matrix3x2::identity());
    }
    let wave = |hz: f32, phase: f32| (std::f32::consts::TAU * hz * t + phase).sin();
    let flame_h = 1.0 + a * (0.045 * wave(1.3, 0.0) + 0.025 * wave(2.9, 0.7));
    let lean = a * 0.05 * wave(0.8, 1.1);
    let core = wave(1.9, 0.4);
    let core_h = 1.0 + a * (0.12 * core + 0.06 * wave(3.7, 0.0));
    let core_w = 1.0 - a * 0.04 * core;
    (
        anchored(FLAME.base_y(), 1.0, flame_h, lean),
        anchored(CORE.base_y(), core_w, core_h, 0.0),
    )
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
    fn outline_spans_the_icon_grid() {
        assert_eq!(unit(FLAME.top), v2(0.0, -0.84375));
        assert_eq!(FLAME.base_y(), 0.875);
        assert_eq!(mirrored((21.6, 30.0)).x, -unit((21.6, 30.0)).x);
    }

    #[test]
    fn flicker_keeps_the_base_in_place() {
        let base = v2(0.3, FLAME.base_y());
        for t in [0.0, 0.13, 0.5, 1.7] {
            let (outer, _) = flicker_transforms(1.0, t);
            let p = apply(&outer, base);
            assert!((p.x - base.x).abs() < 1e-6 && (p.y - base.y).abs() < 1e-6);
        }
    }

    #[test]
    fn no_flicker_is_identity() {
        let (outer, core) = flicker_transforms(0.0, 1.234);
        assert_eq!(outer, Matrix3x2::identity());
        assert_eq!(core, Matrix3x2::identity());
    }
}
