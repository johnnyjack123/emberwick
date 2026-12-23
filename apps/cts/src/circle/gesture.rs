//! Geometry of pointer gestures on the frozen screen, kept apart from drawing
//! so it can be tested.

use cts_ui::gfx::{Rect, rect, v2};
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

/// Ramer-Douglas-Peucker with a budget: the tolerance grows until at most
/// `max_points` remain.
///
/// Why a budget: on the Adreno driver, a frame whose vector geometry on the
/// full-screen target exceeds roughly 60-100 stroked segments makes the
/// driver reserve ~64 MB once and stall for a moment (measured with the
/// `adreno_probe` example of cts-ui). A smoothed lasso has hundreds of
/// segments; simplified to a few dozen it looks the same with round joins.
pub fn simplify(pts: &[Vector2], tolerance: f32, max_points: usize) -> Vec<Vector2> {
    let mut tol = tolerance;
    loop {
        let out = rdp(pts, tol);
        if out.len() <= max_points.max(2) || tol > 64.0 {
            return out;
        }
        tol *= 1.5;
    }
}

fn rdp(pts: &[Vector2], tol: f32) -> Vec<Vector2> {
    if pts.len() < 3 {
        return pts.to_vec();
    }
    let mut keep = vec![false; pts.len()];
    keep[0] = true;
    keep[pts.len() - 1] = true;
    let mut stack = vec![(0, pts.len() - 1)];
    while let Some((a, b)) = stack.pop() {
        let (mut best, mut best_d) = (0, 0.0);
        for i in a + 1..b {
            let d = seg_dist(pts[i], pts[a], pts[b]);
            if d > best_d {
                best = i;
                best_d = d;
            }
        }
        if best_d > tol {
            keep[best] = true;
            stack.push((a, best));
            stack.push((best, b));
        }
    }
    pts.iter()
        .zip(keep)
        .filter_map(|(p, k)| k.then_some(*p))
        .collect()
}

fn seg_dist(p: Vector2, a: Vector2, b: Vector2) -> f32 {
    let (dx, dy) = (b.x - a.x, b.y - a.y);
    let len2 = dx * dx + dy * dy;
    if len2 < 1e-6 {
        return dist(p, a);
    }
    let t = (((p.x - a.x) * dx + (p.y - a.y) * dy) / len2).clamp(0.0, 1.0);
    dist(p, v2(a.x + dx * t, a.y + dy * t))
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

    #[test]
    fn simplify_stays_within_budget_and_keeps_ends() {
        let c = circle(600, 200.0);
        let s = simplify(&c, 0.6, 48);
        assert!(s.len() <= 48, "{} points", s.len());
        assert!(s.len() >= 20, "a circle needs some points: {}", s.len());
        assert_eq!(s.first(), c.first());
        assert_eq!(s.last(), c.last());
        // A wild scribble still fits by raising the tolerance.
        let zig: Vec<_> = (0..800)
            .map(|i| v2(i as f32 * 2.0, if i % 2 == 0 { 0.0 } else { 40.0 }))
            .collect();
        assert!(simplify(&zig, 0.6, 48).len() <= 48);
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

    #[test]
    fn trimming_by_arc_length() {
        let line = [v2(0.0, 0.0), v2(10.0, 0.0), v2(10.0, 10.0)];
        let t = trim_polyline(&line, 0.25);
        assert_eq!(t, vec![v2(5.0, 0.0), v2(10.0, 0.0), v2(10.0, 10.0)]);
        assert_eq!(trim_polyline(&line, 1.0), vec![v2(10.0, 10.0)]);
    }
}
