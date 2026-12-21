//! Text detection: input sizing and DB (Differentiable Binarization)
//! post-processing, following PaddleOCR's `DBPostProcess`.
//!
//! Instead of OpenCV's `findContours` we label connected components on a
//! run-length encoding of the binary map. The convex hull of a component's
//! row-wise extreme pixels equals the hull of its contour, which is all the
//! minimum-area rectangle needs, and it is cheap and allocation-light.

use crate::engine::{Point, Quad};
use crate::geom::{RotatedRect, convex_hull, min_area_rect, point_in_convex};

#[derive(Clone, Debug)]
pub struct DetParams {
    /// Upper bound for the longest side of the detector input.
    pub max_side: u32,
    /// Detector scale for content rendered at 100 % display scaling; the
    /// effective scale is this divided by the image's DPI scale (at most
    /// one). Measured on 2560x1600 screens: 0.75 at 100 % kept the full
    /// accuracy, 0.5 lost 11-14 px UI text (CER 0.2 % -> 9.9 %). Text at
    /// 150 % is 1.5x larger, so 0.5 keeps it at the same detector size.
    pub scale_at_100: f32,
    /// Probability threshold for the binary text map.
    pub thresh: f32,
    /// Minimum mean probability inside a box to keep it. PaddleOCR uses 0.6;
    /// on screens some real lines (colored terminal text) score 0.58-0.62,
    /// and recognition confidence already filters non-text, so 0.5 is safer.
    pub box_thresh: f32,
    /// How far the shrunk text kernel is grown back (DB's "unclip").
    pub unclip_ratio: f32,
    /// Boxes with a shorter side (in detector-map pixels) are noise.
    pub min_size: f32,
    pub max_candidates: usize,
    /// Run the detector on horizontal strips of this many rows (rounded down
    /// to a multiple of 32; 0 = whole image at once). Detector activations
    /// scale with input area, so strips cap peak RAM at the cost of
    /// re-computing the overlaps.
    pub strip_height: usize,
    /// Rows shared by neighbouring strips. Text lines up to this height (in
    /// detector pixels) are seen uncut by at least one strip; copies found by
    /// both neighbours are merged.
    pub strip_overlap: usize,
}

impl Default for DetParams {
    fn default() -> Self {
        Self {
            max_side: 2560,
            scale_at_100: 0.75,
            thresh: 0.3,
            box_thresh: 0.5,
            unclip_ratio: 1.5,
            min_size: 3.0,
            max_candidates: 3000,
            strip_height: 384,
            strip_overlap: 128,
        }
    }
}

impl DetParams {
    /// Longest detector side for an image whose content was rendered at
    /// `dpi_scale` (1.0 = 100 %).
    pub fn max_side_for(&self, width: u32, height: u32, dpi_scale: f32) -> u32 {
        let dpi = if dpi_scale.is_finite() && dpi_scale > 0.0 { dpi_scale } else { 1.0 };
        let scale = (self.scale_at_100 / dpi).clamp(0.0, 1.0);
        let long = width.max(height) as f32;
        ((long * scale).ceil() as u32).clamp(32, self.max_side.max(32))
    }
}

/// Detector input size: scale so the longest side fits `max_side`, then round
/// each side to a multiple of 32 because the backbone downsamples 32x.
pub fn input_size(width: u32, height: u32, max_side: u32) -> (usize, usize) {
    let long = width.max(height) as f32;
    let ratio = if long > max_side as f32 { max_side as f32 / long } else { 1.0 };
    let round32 = |v: f32| (((v * ratio) / 32.0).round() as usize * 32).max(32);
    (round32(width as f32), round32(height as f32))
}

/// A detected text region in image coordinates.
#[derive(Clone, Debug)]
pub struct DetBox {
    pub quad: Quad,
    pub score: f32,
    /// Distance (detector rows) between the component and the nearest cut
    /// edge of the strip it came from; larger means less likely truncated.
    /// Used to pick the better copy when neighbouring strips both report it.
    pub strip_margin: f32,
}

/// A horizontal slice of the detector input.
#[derive(Clone, Debug, PartialEq)]
pub struct Strip {
    /// First row in detector-input coordinates.
    pub y0: usize,
    pub height: usize,
    /// Rows (detector-input coordinates) whose components this strip owns:
    /// a component is kept by the strip whose range contains its center.
    /// Boundaries sit in the middle of each overlap, so any component no
    /// taller than the overlap is owned by a strip that sees it uncut.
    pub own: (f32, f32),
    /// Slack around `own`. Each strip sees slightly different context, so a
    /// line right on a boundary can land on either side in both strips and be
    /// dropped twice; with slack it is kept twice and deduplicated instead.
    pub slack: f32,
    pub cut_top: bool,
    pub cut_bottom: bool,
}

/// Splits `h` detector rows into overlapping strips. The last strip is
/// aligned to the bottom so every strip has the same height (fewer distinct
/// shapes for ORT to plan for).
pub fn plan_strips(h: usize, strip_height: usize, overlap: usize) -> Vec<Strip> {
    // The backbone needs multiples of 32 in both dimensions.
    let strip_height = strip_height / 32 * 32;
    let overlap = overlap.div_ceil(32) * 32;
    if strip_height == 0 || h <= strip_height || overlap >= strip_height {
        return vec![Strip { y0: 0, height: h, own: (f32::MIN, f32::MAX), slack: 0.0, cut_top: false, cut_bottom: false }];
    }
    let step = strip_height - overlap;
    let mut starts = Vec::new();
    let mut y = 0;
    while y + strip_height < h {
        starts.push(y);
        y += step;
    }
    starts.push(h - strip_height);
    starts.dedup();
    let n = starts.len();
    (0..n)
        .map(|k| {
            let lo = if k == 0 { f32::MIN } else { (starts[k] + starts[k - 1] + strip_height) as f32 / 2.0 };
            let hi = if k + 1 == n { f32::MAX } else { (starts[k + 1] + starts[k] + strip_height) as f32 / 2.0 };
            Strip {
                y0: starts[k],
                height: strip_height,
                own: (lo, hi),
                slack: overlap as f32 / 4.0,
                cut_top: k > 0,
                cut_bottom: k + 1 < n,
            }
        })
        .collect()
}

/// Converts one strip of the detector's probability map (`map_w` x
/// `strip.height`, part of a `map_w` x `map_h` input) into text quads in
/// image coordinates.
pub fn boxes_from_prob_map(
    prob: &[f32],
    map_w: usize,
    map_h: usize,
    strip: &Strip,
    img_w: u32,
    img_h: u32,
    p: &DetParams,
) -> Vec<DetBox> {
    let components = label_components(prob, map_w, strip.height, p.thresh);
    let sx = img_w as f32 / map_w as f32;
    let sy = img_h as f32 / map_h as f32;
    let y0 = strip.y0 as f32;
    let mut out = Vec::new();
    let mut pts = Vec::new();
    for comp in components.iter().take(p.max_candidates) {
        // Pixel (x, y) covers [x, x+1) x [y, y+1); using the pixel corners
        // makes the hull cover the whole component area.
        pts.clear();
        for r in &comp.runs {
            let y = r.y as f32;
            pts.push(Point::new(r.x0 as f32, y));
            pts.push(Point::new(r.x1 as f32 + 1.0, y));
            pts.push(Point::new(r.x0 as f32, y + 1.0));
            pts.push(Point::new(r.x1 as f32 + 1.0, y + 1.0));
        }
        let hull = convex_hull(&mut pts);
        let Some(rect) = min_area_rect(&hull) else { continue };
        let center_y = rect.center.y + y0;
        if center_y < strip.own.0 - strip.slack || center_y >= strip.own.1 + strip.slack {
            continue;
        }
        if rect.width.min(rect.height) < p.min_size {
            continue;
        }
        let score = mean_prob_in_quad(prob, map_w, strip.height, &rect.corners());
        if score < p.box_thresh {
            continue;
        }
        let grown = unclip(&rect, p.unclip_ratio);
        if grown.width.min(grown.height) < p.min_size + 2.0 {
            continue;
        }
        let quad = grown.corners().map(|c| {
            Point::new((c.x * sx).clamp(0.0, img_w as f32), ((c.y + y0) * sy).clamp(0.0, img_h as f32))
        });
        let first_row = comp.runs.first().map_or(0, |r| r.y) as f32;
        let last_row = comp.runs.last().map_or(0, |r| r.y) as f32;
        let top_margin = if strip.cut_top { first_row } else { f32::MAX };
        let bottom_margin = if strip.cut_bottom { strip.height as f32 - 1.0 - last_row } else { f32::MAX };
        out.push(DetBox { quad, score, strip_margin: top_margin.min(bottom_margin) });
    }
    out
}

/// Joins per-strip results. Only neighbouring strips can report the same
/// line (see `Strip::slack`); of such a pair the copy farther away from a cut
/// edge wins.
pub fn merge_strips(per_strip: Vec<Vec<DetBox>>) -> Vec<DetBox> {
    let mut keep: Vec<Vec<bool>> = per_strip.iter().map(|b| vec![true; b.len()]).collect();
    for k in 1..per_strip.len() {
        for (i, a) in per_strip[k - 1].iter().enumerate() {
            for (j, b) in per_strip[k].iter().enumerate() {
                if keep[k - 1][i] && keep[k][j] && same_line(&a.quad, &b.quad) {
                    if a.strip_margin >= b.strip_margin {
                        keep[k][j] = false;
                    } else {
                        keep[k - 1][i] = false;
                    }
                }
            }
        }
    }
    per_strip
        .into_iter()
        .zip(keep)
        .flat_map(|(boxes, keep)| boxes.into_iter().zip(keep).filter_map(|(b, k)| k.then_some(b)))
        .collect()
}

/// Two quads describe the same text line if they sit on the same baseline
/// and overlap along it by more than half of the shorter one. Measured in
/// the first quad's own frame: axis-aligned bounds would make neighbouring
/// lines of a rotated scan look overlapping.
fn same_line(a: &Quad, b: &Quad) -> bool {
    let len = a[0].dist(a[1]).max(1e-3);
    let (ux, uy) = ((a[1].x - a[0].x) / len, (a[1].y - a[0].y) / len);
    let along = |p: Point| p.x * ux + p.y * uy;
    let across = |p: Point| -p.x * uy + p.y * ux;
    let height = |q: &Quad| q[0].dist(q[3]).min(q[1].dist(q[2]));
    let (ca, cb) = (crate::engine::quad_center(a), crate::engine::quad_center(b));
    if (across(ca) - across(cb)).abs() > 0.5 * height(a).min(height(b)) {
        return false;
    }
    let span = |q: &Quad| {
        let (l, r) = (along(q[0].lerp(q[3], 0.5)), along(q[1].lerp(q[2], 0.5)));
        (l.min(r), l.max(r))
    };
    let ((a0, a1), (b0, b1)) = (span(a), span(b));
    let overlap = a1.min(b1) - a0.max(b0);
    overlap > 0.5 * (a1 - a0).min(b1 - b0)
}

/// DB predicts a shrunk text kernel; the true text box is the kernel grown by
/// `area * ratio / perimeter`. PaddleOCR does this with a polygon offset
/// (pyclipper); for a rectangle the min-area rect of that offset polygon is
/// simply the rectangle grown by the same distance on every side.
fn unclip(r: &RotatedRect, ratio: f32) -> RotatedRect {
    let area = r.width * r.height;
    let perimeter = 2.0 * (r.width + r.height);
    if perimeter <= 0.0 {
        return *r;
    }
    r.grow(area * ratio / perimeter)
}

/// Mean probability over the pixels whose centers fall inside the quad
/// (PaddleOCR's `box_score_fast`).
fn mean_prob_in_quad(prob: &[f32], w: usize, h: usize, q: &Quad) -> f32 {
    let min_x = q.iter().map(|p| p.x).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
    let max_x = (q.iter().map(|p| p.x).fold(f32::MIN, f32::max).ceil() as usize).min(w);
    let min_y = q.iter().map(|p| p.y).fold(f32::MAX, f32::min).floor().max(0.0) as usize;
    let max_y = (q.iter().map(|p| p.y).fold(f32::MIN, f32::max).ceil() as usize).min(h);
    let (mut sum, mut n) = (0.0f64, 0usize);
    for y in min_y..max_y {
        for x in min_x..max_x {
            if point_in_convex(q, Point::new(x as f32 + 0.5, y as f32 + 0.5)) {
                sum += prob[y * w + x] as f64;
                n += 1;
            }
        }
    }
    if n == 0 { 0.0 } else { (sum / n as f64) as f32 }
}

#[derive(Clone, Copy, Debug)]
struct Run {
    y: u32,
    x0: u32,
    /// Inclusive.
    x1: u32,
}

#[derive(Debug, Default)]
struct Component {
    runs: Vec<Run>,
}

/// 8-connected component labeling over horizontal runs with union-find.
fn label_components(prob: &[f32], w: usize, h: usize, thresh: f32) -> Vec<Component> {
    let mut runs: Vec<Run> = Vec::new();
    // Index range of the runs belonging to each row, to find overlaps with
    // the previous row without scanning everything.
    let mut row_start: Vec<usize> = Vec::with_capacity(h + 1);
    for y in 0..h {
        row_start.push(runs.len());
        let row = &prob[y * w..(y + 1) * w];
        let mut x = 0;
        while x < w {
            if row[x] > thresh {
                let x0 = x;
                while x < w && row[x] > thresh {
                    x += 1;
                }
                runs.push(Run { y: y as u32, x0: x0 as u32, x1: (x - 1) as u32 });
            } else {
                x += 1;
            }
        }
    }
    row_start.push(runs.len());

    let mut parent: Vec<u32> = (0..runs.len() as u32).collect();
    fn find(parent: &mut [u32], mut i: u32) -> u32 {
        while parent[i as usize] != i {
            parent[i as usize] = parent[parent[i as usize] as usize];
            i = parent[i as usize];
        }
        i
    }
    for y in 1..h {
        let (prev_a, prev_b) = (row_start[y - 1], row_start[y]);
        let (cur_a, cur_b) = (row_start[y], row_start[y + 1]);
        let mut j = prev_a;
        for i in cur_a..cur_b {
            let r = runs[i];
            // Skip previous-row runs that end before this run can touch them
            // (diagonal neighbours count, hence the +1).
            while j < prev_b && runs[j].x1 + 1 < r.x0 {
                j += 1;
            }
            let mut k = j;
            while k < prev_b && runs[k].x0 <= r.x1 + 1 {
                let (a, b) = (find(&mut parent, i as u32), find(&mut parent, k as u32));
                if a != b {
                    parent[a.max(b) as usize] = a.min(b);
                }
                k += 1;
            }
        }
    }

    let mut index_of_root: Vec<u32> = vec![u32::MAX; runs.len()];
    let mut comps: Vec<Component> = Vec::new();
    for (i, &run) in runs.iter().enumerate() {
        let root = find(&mut parent, i as u32) as usize;
        if index_of_root[root] == u32::MAX {
            index_of_root[root] = comps.len() as u32;
            comps.push(Component::default());
        }
        comps[index_of_root[root] as usize].runs.push(run);
    }
    comps
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn two_separate_blobs_give_two_boxes() {
        let (w, h) = (40, 20);
        let mut prob = vec![0.0f32; w * h];
        for y in 4..9 {
            for x in 2..30 {
                prob[y * w + x] = 0.9;
            }
        }
        for y in 13..17 {
            for x in 5..12 {
                prob[y * w + x] = 0.9;
            }
        }
        let p = DetParams { min_size: 1.0, ..Default::default() };
        let strip = &plan_strips(h, 0, 0)[0];
        let boxes = boxes_from_prob_map(&prob, w, h, strip, w as u32, h as u32, &p);
        assert_eq!(boxes.len(), 2);
    }

    #[test]
    fn strips_cover_everything_once() {
        let strips = plan_strips(1600, 512, 128);
        assert_eq!(strips.first().unwrap().y0, 0);
        assert_eq!(strips.last().unwrap().y0 + 512, 1600);
        for pair in strips.windows(2) {
            // Ownership boundaries are shared and lie inside both strips,
            // at least half an overlap away from either strip's cut edge.
            assert_eq!(pair[0].own.1, pair[1].own.0);
            assert!(pair[0].own.1 <= (pair[0].y0 + 512 - 64) as f32);
            assert!(pair[1].own.0 >= (pair[1].y0 + 64) as f32);
        }
    }

    #[test]
    fn detector_size_follows_dpi_scale() {
        let p = DetParams::default();
        assert_eq!(p.max_side_for(2560, 1600, 1.0), 1920);
        assert_eq!(p.max_side_for(2880, 1800, 1.5), 1440);
        assert_eq!(p.max_side_for(2880, 1800, 2.0), 1080);
        assert_eq!(p.max_side_for(800, 600, 0.5), 800, "never upscale");
        assert_eq!(p.max_side_for(3840, 2160, 1.0), 2560, "capped by max_side");
        assert_eq!(p.max_side_for(2560, 1600, f32::NAN), 1920, "bogus scale counts as 100 %");
    }

    #[test]
    fn diagonal_pixels_are_connected() {
        let (w, h) = (4, 4);
        let mut prob = vec![0.0f32; w * h];
        prob[0] = 1.0;
        prob[w + 1] = 1.0;
        assert_eq!(label_components(&prob, w, h, 0.5).len(), 1);
    }
}
