//! Accuracy evaluation against synthetic ground truth (spike tooling, not
//! part of the engine).
//!
//! CER is computed per ground-truth line rather than on the whole page text:
//! OCR lines are assigned to the GT line that contains their center, so
//! reading-order differences in multi-column layouts do not count as errors,
//! but missed, merged or hallucinated lines do.

use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::engine::{Point, Quad, TextLine, quad_center};
use crate::geom::point_in_convex;

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GtWord {
    pub text: String,
    pub quad: [[f32; 2]; 4],
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GtLine {
    pub text: String,
    pub quad: [[f32; 2]; 4],
    #[serde(default)]
    pub words: Vec<GtWord>,
}

#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct GroundTruth {
    pub image: String,
    pub width: u32,
    pub height: u32,
    pub lines: Vec<GtLine>,
}

impl GroundTruth {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        Ok(serde_json::from_str(std::fs::read_to_string(path)?.trim_start_matches('\u{feff}'))?)
    }
}

pub fn to_quad(q: &[[f32; 2]; 4]) -> Quad {
    q.map(|[x, y]| Point::new(x, y))
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct EvalResult {
    pub gt_lines: usize,
    pub gt_chars: usize,
    /// Edit distance summed over GT lines plus characters of OCR lines that
    /// match no GT line.
    pub edits: usize,
    pub gt_chars_nospace: usize,
    pub edits_nospace: usize,
    /// OCR lines that overlap no GT line (hallucinations, icons).
    pub false_lines: usize,
    pub gt_words: usize,
    /// GT words whose best-overlapping OCR word has exactly the same text.
    pub words_exact: usize,
    /// Sum of horizontal IoU (along the line direction) of each GT word with
    /// its best-overlapping OCR word; GT words with no overlap count as 0.
    pub word_iou_sum: f64,
    pub words_iou50: usize,
    pub words_iou70: usize,
    /// GT words containing ä ö ü ß Ä Ö Ü, and how many of them were read
    /// exactly.
    pub umlaut_words: usize,
    pub umlaut_exact: usize,
    /// Signed offsets (OCR - GT) of word left/right edges in pixels, for
    /// calibrating CTC peak alignment.
    pub left_err_sum: f64,
    pub right_err_sum: f64,
    pub edge_samples: usize,
    /// Worst lines for the report: (gt, ocr, edits).
    #[serde(skip)]
    pub worst: Vec<(String, String, usize)>,
}

impl EvalResult {
    pub fn cer(&self) -> f64 {
        self.edits as f64 / self.gt_chars.max(1) as f64
    }
    pub fn cer_nospace(&self) -> f64 {
        self.edits_nospace as f64 / self.gt_chars_nospace.max(1) as f64
    }
    pub fn word_acc(&self) -> f64 {
        self.words_exact as f64 / self.gt_words.max(1) as f64
    }
    pub fn mean_word_iou(&self) -> f64 {
        self.word_iou_sum / self.gt_words.max(1) as f64
    }

    pub fn add(&mut self, o: &EvalResult) {
        self.gt_lines += o.gt_lines;
        self.gt_chars += o.gt_chars;
        self.edits += o.edits;
        self.gt_chars_nospace += o.gt_chars_nospace;
        self.edits_nospace += o.edits_nospace;
        self.false_lines += o.false_lines;
        self.gt_words += o.gt_words;
        self.words_exact += o.words_exact;
        self.word_iou_sum += o.word_iou_sum;
        self.words_iou50 += o.words_iou50;
        self.words_iou70 += o.words_iou70;
        self.umlaut_words += o.umlaut_words;
        self.umlaut_exact += o.umlaut_exact;
        self.left_err_sum += o.left_err_sum;
        self.right_err_sum += o.right_err_sum;
        self.edge_samples += o.edge_samples;
        self.worst.extend(o.worst.iter().cloned());
    }
}

pub fn levenshtein(a: &[char], b: &[char]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

fn chars(s: &str) -> Vec<char> {
    s.chars().collect()
}

fn chars_nospace(s: &str) -> Vec<char> {
    s.chars().filter(|c| !c.is_whitespace()).collect()
}

/// Line-direction frame of a GT line: origin at its top-left corner, `u`
/// along the text, `v` across it.
struct Frame {
    origin: Point,
    u: Point,
    v: Point,
}

impl Frame {
    fn of(q: &Quad) -> Self {
        let len = q[0].dist(q[1]).max(1e-3);
        let u = Point::new((q[1].x - q[0].x) / len, (q[1].y - q[0].y) / len);
        Self { origin: q[0], u, v: Point::new(-u.y, u.x) }
    }
    fn s(&self, p: Point) -> f32 {
        (p.x - self.origin.x) * self.u.x + (p.y - self.origin.y) * self.u.y
    }
    fn t(&self, p: Point) -> f32 {
        (p.x - self.origin.x) * self.v.x + (p.y - self.origin.y) * self.v.y
    }
    /// Extent of a quad along the line, using the midpoints of its left and
    /// right edges so rotation does not inflate it.
    fn span(&self, q: &Quad) -> (f32, f32) {
        let l = self.s(q[0].lerp(q[3], 0.5));
        let r = self.s(q[1].lerp(q[2], 0.5));
        (l.min(r), l.max(r))
    }
}

pub fn evaluate(gt: &GroundTruth, ocr: &[TextLine]) -> EvalResult {
    let gt_quads: Vec<Quad> = gt.lines.iter().map(|l| to_quad(&l.quad)).collect();
    let mut assigned: Vec<Vec<usize>> = vec![Vec::new(); gt.lines.len()];
    let mut res = EvalResult::default();

    for (oi, line) in ocr.iter().enumerate() {
        let c = quad_center(&line.quad);
        let hit = gt_quads.iter().position(|q| point_in_convex(q, c)).or_else(|| {
            // Center outside every GT line (e.g. a box that merged two
            // lines): fall back to the GT line with the largest overlap.
            gt_quads
                .iter()
                .enumerate()
                .map(|(i, q)| (i, bbox_overlap(q, &line.quad)))
                .filter(|&(_, a)| a > 0.0)
                .max_by(|a, b| a.1.total_cmp(&b.1))
                .map(|(i, _)| i)
        });
        match hit {
            Some(gi) => assigned[gi].push(oi),
            None => {
                res.false_lines += 1;
                res.edits += line.text.chars().count();
                res.edits_nospace += chars_nospace(&line.text).len();
            }
        }
    }

    for (gi, gl) in gt.lines.iter().enumerate() {
        let frame = Frame::of(&gt_quads[gi]);
        let mut parts: Vec<&TextLine> = assigned[gi].iter().map(|&i| &ocr[i]).collect();
        parts.sort_by(|a, b| frame.span(&a.quad).0.total_cmp(&frame.span(&b.quad).0));
        let ocr_text = parts.iter().map(|l| l.text.as_str()).collect::<Vec<_>>().join(" ");

        let e = levenshtein(&chars(&gl.text), &chars(&ocr_text));
        res.gt_lines += 1;
        res.gt_chars += gl.text.chars().count();
        res.edits += e;
        res.gt_chars_nospace += chars_nospace(&gl.text).len();
        res.edits_nospace += levenshtein(&chars_nospace(&gl.text), &chars_nospace(&ocr_text));
        if e > 0 {
            res.worst.push((gl.text.clone(), ocr_text.clone(), e));
        }

        // Word boxes: compare along the line direction only. The GT vertical
        // extent is the font's line height, which no detector reproduces
        // exactly, so 2-D IoU would mostly measure that convention.
        let line_h = gt_quads[gi][0].dist(gt_quads[gi][3]);
        for gw in &gl.words {
            res.gt_words += 1;
            let has_umlaut = gw.text.chars().any(|c| "äöüßÄÖÜ".contains(c));
            res.umlaut_words += usize::from(has_umlaut);
            let gq = to_quad(&gw.quad);
            let (g0, g1) = frame.span(&gq);
            let best = parts
                .iter()
                .flat_map(|l| l.words.iter())
                .filter(|w| {
                    // Same row: the word center must sit within the GT line.
                    let t = frame.t(quad_center(&w.quad));
                    t > -0.5 * line_h && t < 1.5 * line_h
                })
                .map(|w| {
                    let (o0, o1) = frame.span(&w.quad);
                    let inter = (g1.min(o1) - g0.max(o0)).max(0.0);
                    let union = g1.max(o1) - g0.min(o0);
                    (w, if union > 0.0 { inter / union } else { 0.0 }, o0, o1)
                })
                .max_by(|a, b| a.1.total_cmp(&b.1));
            if let Some((w, iou, o0, o1)) = best
                && iou > 0.0
            {
                res.word_iou_sum += iou as f64;
                if iou >= 0.5 {
                    res.words_iou50 += 1;
                }
                if iou >= 0.7 {
                    res.words_iou70 += 1;
                }
                if w.text == gw.text {
                    res.words_exact += 1;
                    res.umlaut_exact += usize::from(has_umlaut);
                    res.left_err_sum += (o0 - g0) as f64;
                    res.right_err_sum += (o1 - g1) as f64;
                    res.edge_samples += 1;
                }
            }
        }
    }
    res
}

fn bbox_overlap(a: &Quad, b: &Quad) -> f32 {
    let bb = |q: &Quad| {
        (
            q.iter().map(|p| p.x).fold(f32::MAX, f32::min),
            q.iter().map(|p| p.y).fold(f32::MAX, f32::min),
            q.iter().map(|p| p.x).fold(f32::MIN, f32::max),
            q.iter().map(|p| p.y).fold(f32::MIN, f32::max),
        )
    };
    let (ax0, ay0, ax1, ay1) = bb(a);
    let (bx0, by0, bx1, by1) = bb(b);
    let w = (ax1.min(bx1) - ax0.max(bx0)).max(0.0);
    let h = (ay1.min(by1) - ay0.max(by0)).max(0.0);
    w * h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn levenshtein_basics() {
        assert_eq!(levenshtein(&chars("Größe"), &chars("Grosse")), 3);
        assert_eq!(levenshtein(&chars(""), &chars("abc")), 3);
        assert_eq!(levenshtein(&chars("straße"), &chars("straße")), 0);
    }
}
