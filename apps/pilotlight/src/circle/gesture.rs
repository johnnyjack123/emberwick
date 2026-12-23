//! Geometry of pointer gestures on the frozen screen, kept apart from drawing
//! so it can be tested.

use pilotlight_ui::gfx::{Rect, catmull_rom, rect, v2};
use windows_numerics::Vector2;

/// Strokes smaller than this (DIPs, both sides) count as a tap.
const TAP_SIZE: f32 = 24.0;
/// Margin around a circled region, so the frame does not cut through glyphs.
const REGION_PAD: f32 = 8.0;
const REGION_MIN: f32 = 48.0;
/// Region a tap on empty space selects, like Android's Circle to Search.
const TAP_REGION: (f32, f32) = (220.0, 160.0);
/// Distance kept between a region and the screen edges.
const EDGE_MARGIN: f32 = 6.0;
/// Spacing of the resampled stroke, in DIPs.
const SMOOTH_STEP: f32 = 3.0;
/// Half-width of the averaging window in samples (~12 DIPs each side): wide
/// enough to iron out hand tremor and pixel steps, narrow enough to keep the
/// shape of a small circle.
const SMOOTH_RADIUS: usize = 4;

pub fn dist(a: Vector2, b: Vector2) -> f32 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

pub fn path_len(pts: &[Vector2]) -> f32 {
    pts.windows(2).map(|s| dist(s[0], s[1])).sum()
}

pub fn bbox(pts: &[Vector2]) -> Rect {
    let mut r = rect(f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in pts {
        r.left = r.left.min(p.x);
        r.top = r.top.min(p.y);
        r.right = r.right.max(p.x);
        r.bottom = r.bottom.max(p.y);
    }
    r
}

/// A drag that started on text but keeps turning is a circling or
/// scribbling gesture, not a text selection. Selecting text moves along the
/// lines with little change of direction; a circle has turned by a third of
/// a revolution after a third of its way, so the switch comes early.
pub fn is_circling(pts: &[Vector2]) -> bool {
    let (Some(a), Some(b)) = (pts.first(), pts.last()) else {
        return false;
    };
    let len = path_len(pts);
    if len < 90.0 {
        return false;
    }
    let (net, total) = turning(pts);
    net.abs() > 2.1 || total > 4.0 || (len > 140.0 && len > 2.2 * dist(*a, *b))
}

/// (signed sum, absolute sum) of direction changes in radians, measured
/// over pieces of at least 12 DIPs so pointer jitter does not add up.
///
/// In the signed sum one change counts at most one radian: a circle turns
/// gradually, while a text drag has corners (along the line, then sharply
/// down and back to the start of the next lines) that would otherwise read
/// as a third of a circle at once. The absolute sum only counts real changes
/// of direction (scribbling), not the tremor of a long, slow drag.
fn turning(pts: &[Vector2]) -> (f32, f32) {
    let mut dirs = Vec::new();
    let mut last = match pts.first() {
        Some(p) => *p,
        None => return (0.0, 0.0),
    };
    for p in pts {
        if dist(last, *p) >= 12.0 {
            dirs.push((p.y - last.y).atan2(p.x - last.x));
            last = *p;
        }
    }
    let (mut net, mut total) = (0.0, 0.0);
    for w in dirs.windows(2) {
        let mut d = w[1] - w[0];
        if d > std::f32::consts::PI {
            d -= std::f32::consts::TAU;
        } else if d < -std::f32::consts::PI {
            d += std::f32::consts::TAU;
        }
        net += d.clamp(-1.0, 1.0);
        if d.abs() > 0.35 {
            total += d.abs();
        }
    }
    (net, total)
}

pub fn is_tap(pts: &[Vector2]) -> bool {
    let b = bbox(pts);
    pts.len() < 2 || (b.right - b.left < TAP_SIZE && b.bottom - b.top < TAP_SIZE)
}

/// The region a finished stroke selects in a `w` x `h` DIP screen, or `None`
/// for a tap.
pub fn region_from_stroke(pts: &[Vector2], w: f32, h: f32) -> Option<Rect> {
    if is_tap(pts) {
        return None;
    }
    let b = bbox(pts);
    let (cx, cy) = ((b.left + b.right) * 0.5, (b.top + b.bottom) * 0.5);
    let half_w = ((b.right - b.left) * 0.5 + REGION_PAD).max(REGION_MIN * 0.5);
    let half_h = ((b.bottom - b.top) * 0.5 + REGION_PAD).max(REGION_MIN * 0.5);
    Some(clamp(
        rect(cx - half_w, cy - half_h, cx + half_w, cy + half_h),
        w,
        h,
    ))
}

/// Default region around a tap on empty space.
pub fn tap_region(p: Vector2, w: f32, h: f32) -> Rect {
    let (hw, hh) = (TAP_REGION.0 * 0.5, TAP_REGION.1 * 0.5);
    // Shift instead of shrinking, so a tap near the edge still selects a
    // full-size region.
    let cx = p.x.clamp(
        hw + EDGE_MARGIN,
        (w - hw - EDGE_MARGIN).max(hw + EDGE_MARGIN),
    );
    let cy = p.y.clamp(
        hh + EDGE_MARGIN,
        (h - hh - EDGE_MARGIN).max(hh + EDGE_MARGIN),
    );
    clamp(rect(cx - hw, cy - hh, cx + hw, cy + hh), w, h)
}

fn clamp(r: Rect, w: f32, h: f32) -> Rect {
    let m = EDGE_MARGIN;
    rect(
        r.left.max(m),
        r.top.max(m),
        r.right.min(w - m),
        r.bottom.min(h - m),
    )
}

/// Drops the first `frac` of the polyline's arc length (retract animation).
pub fn trim_polyline(pts: &[Vector2], frac: f32) -> Vec<Vector2> {
    if pts.len() < 2 || frac <= 0.0 {
        return pts.to_vec();
    }
    if frac >= 1.0 {
        return vec![pts[pts.len() - 1]];
    }
    let cut = path_len(pts) * frac;
    let mut acc = 0.0;
    for (i, s) in pts.windows(2).enumerate() {
        let d = dist(s[0], s[1]);
        if acc + d >= cut {
            let f = if d > 0.0 { (cut - acc) / d } else { 0.0 };
            let mut out = vec![v2(
                s[0].x + (s[1].x - s[0].x) * f,
                s[0].y + (s[1].y - s[0].y) * f,
            )];
            out.extend_from_slice(&pts[i + 1..]);
            return out;
        }
        acc += d;
    }
    vec![pts[pts.len() - 1]]
}

/// The stroke as it is drawn: a spline through the samples (fast moves arrive
/// as sparse points), resampled at even spacing and averaged twice, which
/// takes out jitter that the spline alone would pass through. Both ends stay
/// where they are, so the line keeps up with the pointer.
pub fn smooth_stroke(pts: &[Vector2]) -> Vec<Vector2> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let mut spline = catmull_rom(pts, 2.0);
    // The spline ends at the last sample only up to rounding; pin it exactly.
    if let Some(end) = spline.last_mut() {
        *end = pts[pts.len() - 1];
    }
    let mut cur = resample(&spline, SMOOTH_STEP);
    for _ in 0..2 {
        cur = average(&cur, SMOOTH_RADIUS);
    }
    cur
}

/// Points every `step` along the polyline, plus its last point.
fn resample(pts: &[Vector2], step: f32) -> Vec<Vector2> {
    let mut out = vec![pts[0]];
    let mut need = step;
    for s in pts.windows(2) {
        let d = dist(s[0], s[1]);
        let mut at = 0.0;
        while d - at >= need {
            at += need;
            let f = at / d;
            out.push(v2(
                s[0].x + (s[1].x - s[0].x) * f,
                s[0].y + (s[1].y - s[0].y) * f,
            ));
            need = step;
        }
        need -= d - at;
    }
    let last = pts[pts.len() - 1];
    if out.last().is_none_or(|l| dist(*l, last) > 0.01) {
        out.push(last);
    }
    out
}

/// Centred moving average; the window shrinks towards the ends so they stay
/// fixed and the line does not pull away from the pointer.
fn average(pts: &[Vector2], radius: usize) -> Vec<Vector2> {
    let n = pts.len();
    (0..n)
        .map(|i| {
            let r = radius.min(i).min(n - 1 - i);
            let w = &pts[i - r..=i + r];
            let k = w.len() as f32;
            v2(
                w.iter().map(|p| p.x).sum::<f32>() / k,
                w.iter().map(|p| p.y).sum::<f32>() / k,
            )
        })
        .collect()
}

/// Thins a smooth polyline to at most `max_points`, spending the points
/// where it bends: a new vertex whenever the line has turned by `θ` (or run
/// straight for a while), with `θ` raised until the budget fits. Every
/// corner then turns by about the same small angle, which is what the eye
/// judges; a tolerance-based reduction (Ramer-Douglas-Peucker) leaves long
/// chords and sharp corners in tight curves once the budget forces it.
///
/// Why a budget: on the Adreno driver, a frame whose vector geometry on the
/// full-screen target exceeds roughly 60-100 stroked segments makes the
/// driver reserve ~64 MB once and stall for a moment (measured with the
/// `adreno_probe` example of pilotlight-ui). A smoothed lasso has hundreds of
/// segments; a few dozen look the same with round joins.
pub fn simplify(pts: &[Vector2], max_points: usize) -> Vec<Vector2> {
    let max_points = max_points.max(2);
    if pts.len() <= max_points {
        return pts.to_vec();
    }
    // `theta` may pass π: the turning adds up over several vertices, so a
    // scribble ends up with a vertex every few reversals.
    let (mut theta, mut run) = (0.05_f32, 40.0_f32);
    for _ in 0..80 {
        let out = by_turning(pts, theta, run);
        if out.len() <= max_points {
            return out;
        }
        theta *= 1.2;
        run *= 1.2;
    }
    // Unreachable for real strokes; keeps the budget a hard limit.
    let step = pts.len().div_ceil(max_points - 1);
    let mut out: Vec<_> = pts.iter().step_by(step).copied().collect();
    out.push(pts[pts.len() - 1]);
    out
}

/// Keeps the vertex at which the direction has changed by `theta` since the
/// last kept vertex, or the line has run `run` DIPs; always both ends.
fn by_turning(pts: &[Vector2], theta: f32, run: f32) -> Vec<Vector2> {
    let mut out = vec![pts[0]];
    let (mut turned, mut since) = (0.0_f32, 0.0_f32);
    let mut prev_dir: Option<f32> = None;
    for s in pts.windows(2) {
        let d = dist(s[0], s[1]);
        if d < 1e-4 {
            continue;
        }
        let dir = (s[1].y - s[0].y).atan2(s[1].x - s[0].x);
        if let Some(prev) = prev_dir {
            turned += angle_between(prev, dir);
        }
        prev_dir = Some(dir);
        if (turned >= theta || since >= run) && out.last() != Some(&s[0]) {
            out.push(s[0]);
            turned = 0.0;
            since = 0.0;
        }
        since += d;
    }
    let last = pts[pts.len() - 1];
    if out.last() != Some(&last) {
        out.push(last);
    }
    out
}

/// Absolute difference of two directions, 0..=π.
fn angle_between(a: f32, b: f32) -> f32 {
    let d = (b - a).rem_euclid(std::f32::consts::TAU);
    d.min(std::f32::consts::TAU - d)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn circle(n: usize, r: f32) -> Vec<Vector2> {
        (0..=n)
            .map(|i| {
                let a = i as f32 / n as f32 * std::f32::consts::TAU;
                v2(500.0 + r * a.cos(), 400.0 + r * a.sin())
            })
            .collect()
    }

    /// Largest direction change at a vertex, in degrees.
    fn sharpest_corner(pts: &[Vector2]) -> f32 {
        pts.windows(3)
            .map(|w| {
                let a = (w[1].y - w[0].y).atan2(w[1].x - w[0].x);
                let b = (w[2].y - w[1].y).atan2(w[2].x - w[1].x);
                angle_between(a, b).to_degrees()
            })
            .fold(0.0, f32::max)
    }

    #[test]
    fn simplify_stays_within_budget_and_keeps_ends() {
        let c = circle(600, 200.0);
        let s = simplify(&c, 48);
        assert!(s.len() <= 48, "{} points", s.len());
        assert!(s.len() >= 20, "a circle needs some points: {}", s.len());
        assert_eq!(s.first(), c.first());
        assert_eq!(s.last(), c.last());
        // A wild scribble still fits by coarsening.
        let zig: Vec<_> = (0..800)
            .map(|i| v2(i as f32 * 2.0, if i % 2 == 0 { 0.0 } else { 40.0 }))
            .collect();
        assert!(simplify(&zig, 48).len() <= 48);
    }

    #[test]
    fn a_long_flat_lasso_keeps_gentle_corners() {
        // A wide, flat ellipse: tight ends, long straight sides. Tolerance-based
        // thinning left ~30 degree corners at the ends; spending the points by
        // turning keeps every corner small.
        let ellipse: Vec<_> = (0..=900)
            .map(|i| {
                let a = i as f32 / 900.0 * std::f32::consts::TAU * 1.08;
                v2(600.0 + 350.0 * a.cos(), 450.0 + 120.0 * a.sin())
            })
            .collect();
        let s = simplify(&ellipse, 48);
        assert!(s.len() <= 48, "{} points", s.len());
        assert!(
            sharpest_corner(&s) < 12.0,
            "corner of {} degrees",
            sharpest_corner(&s)
        );
        // And it still follows the shape.
        for p in &s {
            let (x, y) = ((p.x - 600.0) / 350.0, (p.y - 450.0) / 120.0);
            assert!((x * x + y * y - 1.0).abs() < 0.03, "off the ellipse: {p:?}");
        }
    }

    #[test]
    fn circling_versus_dragging() {
        assert!(is_circling(&circle(120, 120.0)));
        // Some 140 degrees of a circle are enough.
        let third: Vec<_> = circle(120, 150.0).into_iter().take(48).collect();
        assert!(is_circling(&third));
        // Dragging down over a few lines of text, slightly wavy.
        let drag: Vec<_> = (0..60)
            .map(|i| {
                v2(
                    300.0 + i as f32 * 9.0,
                    200.0 + i as f32 * 2.0 + (i as f32 * 0.7).sin() * 2.0,
                )
            })
            .collect();
        assert!(!is_circling(&drag));
        let line: Vec<_> = (0..100).map(|i| v2(i as f32 * 5.0, 300.0)).collect();
        assert!(!is_circling(&line));
        // A tiny wiggle is not a circle yet.
        assert!(!is_circling(&circle(30, 10.0)));
    }

    #[test]
    fn regions_from_strokes() {
        let (w, h) = (1600.0, 1000.0);
        assert_eq!(
            region_from_stroke(&[v2(10.0, 10.0), v2(15.0, 12.0)], w, h),
            None
        );
        let r = region_from_stroke(&circle(60, 100.0), w, h).unwrap();
        assert!((r.left - 392.0).abs() < 0.5 && (r.right - 608.0).abs() < 0.5);
        // A flat horizontal stroke still yields a usable height.
        let flat = region_from_stroke(&[v2(100.0, 500.0), v2(400.0, 502.0)], w, h).unwrap();
        assert!(flat.bottom - flat.top >= REGION_MIN - 0.01);
        // Clamped to the screen.
        let edge = region_from_stroke(&[v2(-20.0, -20.0), v2(200.0, 200.0)], w, h).unwrap();
        assert_eq!((edge.left, edge.top), (EDGE_MARGIN, EDGE_MARGIN));
        // A tap near the corner selects a full-size region shifted inwards.
        let t = tap_region(v2(5.0, 995.0), w, h);
        assert!((t.right - t.left - TAP_REGION.0).abs() < 0.01);
        assert!((t.bottom - t.top - TAP_REGION.1).abs() < 0.01);
        assert!(t.left >= EDGE_MARGIN && t.bottom <= h - EDGE_MARGIN);
    }

    /// Sum of absolute direction changes between samples at least 2 DIPs
    /// apart: how much a line wiggles at the scale the eye sees.
    fn wiggle(pts: &[Vector2]) -> f32 {
        let mut dirs = Vec::new();
        let mut last = pts[0];
        for p in pts {
            if dist(last, *p) >= 2.0 {
                dirs.push((p.y - last.y).atan2(p.x - last.x));
                last = *p;
            }
        }
        dirs.windows(2)
            .map(|w| {
                let d = (w[1] - w[0]).rem_euclid(std::f32::consts::TAU);
                d.min(std::f32::consts::TAU - d)
            })
            .sum()
    }

    #[test]
    fn smoothing_takes_out_jitter_and_keeps_the_ends() {
        // A hand-drawn circle: radius 120 with up to 1.5 DIPs of tremor, sampled
        // every few pixels and rounded to whole pixels at 150 % scaling.
        let noisy: Vec<_> = circle(180, 120.0)
            .iter()
            .enumerate()
            .map(|(i, p)| {
                let n = ((i * 7919) % 13) as f32 / 12.0 * 3.0 - 1.5;
                let q = |v: f32| (v * 1.5).round() / 1.5;
                v2(q(p.x + n), q(p.y - n * 0.6))
            })
            .collect();
        let smooth = smooth_stroke(&noisy);
        assert_eq!(smooth.first(), noisy.first());
        assert_eq!(smooth.last(), noisy.last());
        assert!(
            wiggle(&smooth) < wiggle(&noisy) * 0.6,
            "{} vs {}",
            wiggle(&smooth),
            wiggle(&noisy)
        );
        // Still the same circle: every point stays close to radius 120.
        for p in &smooth[8..smooth.len() - 8] {
            let r = dist(*p, v2(500.0, 400.0));
            assert!((r - 120.0).abs() < 3.0, "radius {r}");
        }
        // Even spacing.
        for s in smooth.windows(2) {
            assert!(dist(s[0], s[1]) < SMOOTH_STEP + 0.5);
        }
    }

    #[test]
    fn smoothing_keeps_a_straight_line_straight() {
        let line: Vec<_> = (0..40).map(|i| v2(i as f32 * 10.0, 100.0)).collect();
        let s = smooth_stroke(&line);
        assert!(s.iter().all(|p| (p.y - 100.0).abs() < 1e-3));
        assert_eq!(s.last(), line.last());
    }

    #[test]
    fn trimming_by_arc_length() {
        let line = [v2(0.0, 0.0), v2(10.0, 0.0), v2(10.0, 10.0)];
        let t = trim_polyline(&line, 0.25);
        assert_eq!(t, vec![v2(5.0, 0.0), v2(10.0, 0.0), v2(10.0, 10.0)]);
        assert_eq!(trim_polyline(&line, 1.0), vec![v2(10.0, 10.0)]);
    }
}
