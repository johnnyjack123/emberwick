//! Small geometry toolbox: convex hull, minimum-area rectangle and the
//! unit-square-to-quad homography used for cropping text lines.
//!
//! Hand-rolled instead of pulling in OpenCV/imageproc: the pipeline only needs
//! these few primitives and they work in f32 without integer rounding.

use crate::engine::{Point, Quad};

/// Andrew's monotone chain. Returns the hull counter-clockwise (in y-down
/// image coordinates: clockwise on screen) without repeating the first point.
pub fn convex_hull(points: &mut [Point]) -> Vec<Point> {
    if points.len() < 3 {
        return points.to_vec();
    }
    points.sort_by(|a, b| a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    let cross = |o: Point, a: Point, b: Point| (a.x - o.x) * (b.y - o.y) - (a.y - o.y) * (b.x - o.x);
    let mut hull: Vec<Point> = Vec::with_capacity(points.len() + 1);
    for &p in points.iter() {
        while hull.len() >= 2 && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    }
    let lower_len = hull.len() + 1;
    for &p in points.iter().rev().skip(1) {
        while hull.len() >= lower_len && cross(hull[hull.len() - 2], hull[hull.len() - 1], p) <= 0.0 {
            hull.pop();
        }
        hull.push(p);
    }
    hull.pop();
    hull
}

/// Rotated rectangle described by its center, a unit axis and the extents
/// along that axis (`width`) and its perpendicular (`height`).
#[derive(Clone, Copy, Debug)]
pub struct RotatedRect {
    pub center: Point,
    /// Unit vector along `width`. Normalized so that it points right-ish
    /// (|angle| <= 45 degrees), which makes `width` the extent along the text
    /// direction for anything that is not rotated more than 45 degrees.
    pub axis: Point,
    pub width: f32,
    pub height: f32,
}

impl RotatedRect {
    /// Corners in tl, tr, br, bl order relative to `axis`.
    pub fn corners(&self) -> Quad {
        let (ux, uy) = (self.axis.x * self.width / 2.0, self.axis.y * self.width / 2.0);
        // Perpendicular pointing "down" in image coordinates.
        let (vx, vy) = (-self.axis.y * self.height / 2.0, self.axis.x * self.height / 2.0);
        let c = self.center;
        [
            Point::new(c.x - ux - vx, c.y - uy - vy),
            Point::new(c.x + ux - vx, c.y + uy - vy),
            Point::new(c.x + ux + vx, c.y + uy + vy),
            Point::new(c.x - ux + vx, c.y - uy + vy),
        ]
    }

    pub fn grow(&self, d: f32) -> RotatedRect {
        RotatedRect { width: self.width + 2.0 * d, height: self.height + 2.0 * d, ..*self }
    }
}

/// Rotating calipers over the hull edges. The minimum-area enclosing rectangle
/// always has one side collinear with a hull edge, so testing every edge
/// direction is exact. O(h^2) is fine: text hulls have a few dozen points.
pub fn min_area_rect(hull: &[Point]) -> Option<RotatedRect> {
    if hull.is_empty() {
        return None;
    }
    if hull.len() == 1 {
        return Some(RotatedRect { center: hull[0], axis: Point::new(1.0, 0.0), width: 0.0, height: 0.0 });
    }
    let mut best: Option<(f32, RotatedRect)> = None;
    for i in 0..hull.len() {
        let a = hull[i];
        let b = hull[(i + 1) % hull.len()];
        let len = a.dist(b);
        if len < 1e-6 {
            continue;
        }
        let (ux, uy) = ((b.x - a.x) / len, (b.y - a.y) / len);
        let (mut min_u, mut max_u, mut min_v, mut max_v) = (f32::MAX, f32::MIN, f32::MAX, f32::MIN);
        for p in hull {
            let pu = p.x * ux + p.y * uy;
            let pv = -p.x * uy + p.y * ux;
            min_u = min_u.min(pu);
            max_u = max_u.max(pu);
            min_v = min_v.min(pv);
            max_v = max_v.max(pv);
        }
        let area = (max_u - min_u) * (max_v - min_v);
        if best.as_ref().is_none_or(|(a, _)| area < *a) {
            let cu = (min_u + max_u) / 2.0;
            let cv = (min_v + max_v) / 2.0;
            let center = Point::new(cu * ux - cv * uy, cu * uy + cv * ux);
            let rect = RotatedRect { center, axis: Point::new(ux, uy), width: max_u - min_u, height: max_v - min_v };
            best = Some((area, normalize_axis(rect)));
        }
    }
    best.map(|(_, r)| r)
}

/// Rotates the axis by multiples of 90 degrees until it points right-ish, so
/// corner order is stable regardless of which hull edge won.
fn normalize_axis(mut r: RotatedRect) -> RotatedRect {
    for _ in 0..4 {
        if r.axis.x >= r.axis.y.abs() - 1e-6 && r.axis.x > 0.0 {
            return r;
        }
        // Rotate axis by +90 degrees (y-down): (x, y) -> (-y, x); swap extents.
        r.axis = Point::new(-r.axis.y, r.axis.x);
        std::mem::swap(&mut r.width, &mut r.height);
    }
    r
}

pub fn polygon_area(q: &[Point]) -> f32 {
    let mut s = 0.0;
    for i in 0..q.len() {
        let (a, b) = (q[i], q[(i + 1) % q.len()]);
        s += a.x * b.y - b.x * a.y;
    }
    s.abs() / 2.0
}

/// Point-in-convex-polygon test that does not care about winding direction.
pub fn point_in_convex(q: &[Point], p: Point) -> bool {
    let mut sign = 0.0f32;
    for i in 0..q.len() {
        let (a, b) = (q[i], q[(i + 1) % q.len()]);
        let c = (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x);
        if c != 0.0 {
            if sign == 0.0 {
                sign = c.signum();
            } else if c.signum() != sign {
                return false;
            }
        }
    }
    true
}

/// Projective map from the unit square onto a quad, with (0,0)->tl,
/// (1,0)->tr, (1,1)->br, (0,1)->bl (Heckbert's closed form). Used both to
/// sample a text-line crop and to map positions inside the crop (e.g. word
/// boundaries) back to image coordinates with the very same transform.
#[derive(Clone, Copy, Debug)]
pub struct SquareToQuad {
    a: f64,
    b: f64,
    c: f64,
    d: f64,
    e: f64,
    f: f64,
    g: f64,
    h: f64,
}

impl SquareToQuad {
    pub fn new(q: &Quad) -> Self {
        let (x0, y0) = (q[0].x as f64, q[0].y as f64);
        let (x1, y1) = (q[1].x as f64, q[1].y as f64);
        let (x2, y2) = (q[2].x as f64, q[2].y as f64);
        let (x3, y3) = (q[3].x as f64, q[3].y as f64);
        let (dx1, dy1) = (x1 - x2, y1 - y2);
        let (dx2, dy2) = (x3 - x2, y3 - y2);
        let (dx3, dy3) = (x0 - x1 + x2 - x3, y0 - y1 + y2 - y3);
        let den = dx1 * dy2 - dx2 * dy1;
        // Parallelograms (the common case) have dx3 = dy3 = 0 and degrade to
        // an affine map; a degenerate quad falls back to affine too.
        let (g, h) = if den.abs() < 1e-12 {
            (0.0, 0.0)
        } else {
            ((dx3 * dy2 - dx2 * dy3) / den, (dx1 * dy3 - dx3 * dy1) / den)
        };
        Self {
            a: x1 - x0 + g * x1,
            b: x3 - x0 + h * x3,
            c: x0,
            d: y1 - y0 + g * y1,
            e: y3 - y0 + h * y3,
            f: y0,
            g,
            h,
        }
    }

    #[inline]
    pub fn map(&self, u: f64, v: f64) -> (f64, f64) {
        let w = self.g * u + self.h * v + 1.0;
        ((self.a * u + self.b * v + self.c) / w, (self.d * u + self.e * v + self.f) / w)
    }

    pub fn map_point(&self, u: f32, v: f32) -> Point {
        let (x, y) = self.map(u as f64, v as f64);
        Point::new(x as f32, y as f32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn min_area_rect_of_axis_aligned_box() {
        let mut pts = vec![
            Point::new(10.0, 5.0),
            Point::new(50.0, 5.0),
            Point::new(50.0, 15.0),
            Point::new(10.0, 15.0),
            Point::new(30.0, 10.0),
        ];
        let hull = convex_hull(&mut pts);
        let r = min_area_rect(&hull).unwrap();
        assert!((r.width - 40.0).abs() < 1e-3 && (r.height - 10.0).abs() < 1e-3);
        let c = r.corners();
        assert!((c[0].x - 10.0).abs() < 1e-3 && (c[0].y - 5.0).abs() < 1e-3);
        assert!((c[2].x - 50.0).abs() < 1e-3 && (c[2].y - 15.0).abs() < 1e-3);
    }

    #[test]
    fn rotated_rect_keeps_text_direction() {
        let a = 0.05f32; // ~3 degrees
        let (ca, sa) = (a.cos(), a.sin());
        let mut pts: Vec<Point> = [(-50.0, -8.0), (50.0, -8.0), (50.0, 8.0), (-50.0, 8.0)]
            .iter()
            .map(|&(x, y)| Point::new(100.0 + x * ca - y * sa, 100.0 + x * sa + y * ca))
            .collect();
        let r = min_area_rect(&convex_hull(&mut pts)).unwrap();
        assert!((r.width - 100.0).abs() < 1e-2, "{r:?}");
        assert!((r.axis.y - sa).abs() < 1e-3);
    }

    #[test]
    fn square_to_quad_hits_corners() {
        let q = [Point::new(1.0, 2.0), Point::new(11.0, 3.0), Point::new(12.0, 9.0), Point::new(0.0, 8.0)];
        let m = SquareToQuad::new(&q);
        for (i, (u, v)) in [(0.0, 0.0), (1.0, 0.0), (1.0, 1.0), (0.0, 1.0)].iter().enumerate() {
            let p = m.map_point(*u, *v);
            assert!(p.dist(q[i]) < 1e-3, "{i}: {p:?}");
        }
    }
}
