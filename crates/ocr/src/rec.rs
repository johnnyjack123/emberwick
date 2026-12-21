//! Text recognition: crop planning, width-aware batching, CTC greedy decoding
//! and word boxes derived from CTC time steps.

use crate::dict::{CharDict, Charset};
use crate::engine::{Quad, TextLine, Word};
use crate::geom::SquareToQuad;
use crate::imgops::quad_size;

#[derive(Clone, Debug)]
pub struct RecParams {
    /// Model input height; fixed at 48 for PP-OCRv5.
    pub height: usize,
    /// PaddleOCR pads every crop to at least 320 px (ratio 320/48). Rec cost
    /// is linear in width, and on our test sets padding short words to 320
    /// bought no accuracy, so we only pad to a few time steps.
    pub min_width: usize,
    /// Upper bound per crop; longer lines get squeezed horizontally.
    pub max_width: usize,
    /// Upper bound on `batch_size * batch_width`. Activation memory scales
    /// with that product, so bounding it bounds peak RAM independent of how
    /// long the lines are, while short crops still batch well.
    pub batch_width_budget: usize,
    pub max_batch: usize,
    /// Lines below this mean character probability are dropped (mostly icons
    /// and other non-text the detector picked up).
    pub min_confidence: f32,
    /// Shift of CTC emission peaks relative to the glyph centers, in time
    /// steps. Against synthetic ground truth the word edges came out 0.5-3 px
    /// inside on both sides (no one-sided shift), so 0 is right for PP-OCRv5;
    /// kept as a knob for other rec models.
    pub ctc_peak_offset: f32,
    /// Characters the decoder may emit, see `Charset`.
    pub charset: Charset,
}

impl Default for RecParams {
    fn default() -> Self {
        Self {
            height: 48,
            min_width: 32,
            max_width: 8192,
            // Batching does not raise throughput on this CPU (8x320 costs the
            // same as 8 single runs), so batches only need to be big enough
            // to amortize per-run overhead; small ones keep RAM low.
            batch_width_budget: 2048,
            max_batch: 8,
            min_confidence: 0.5,
            ctc_peak_offset: 0.0,
            // Identical CER to `All` on every test set (it only fired on 2 of
            // 1476 lines), but keeps Greek/math/roman-numeral confusions out
            // of copied text for free. `German` would also mangle Polish or
            // Czech names, so the default stops at Latin.
            charset: Charset::Latin,
        }
    }
}

/// One detected line prepared for recognition.
#[derive(Clone, Debug)]
pub struct Crop {
    pub quad: Quad,
    pub map: SquareToQuad,
    pub src_w: f32,
    pub src_h: f32,
    /// Width of the resampled content (height is `RecParams::height`).
    pub dst_w: usize,
}

impl Crop {
    pub fn new(quad: Quad, p: &RecParams) -> Self {
        let (src_w, src_h) = quad_size(&quad);
        let dst_w = ((p.height as f32 * src_w / src_h.max(1.0)).ceil() as usize).clamp(1, p.max_width);
        Self { quad, map: SquareToQuad::new(&quad), src_w, src_h, dst_w }
    }
}

/// Batch tensors are padded to a multiple of 8 because the recognizer
/// downsamples width by 8; that keeps the time-step-to-pixel mapping exact.
pub fn batch_width(dst_w: usize, p: &RecParams) -> usize {
    dst_w.max(p.min_width).div_ceil(8) * 8
}

#[derive(Clone, Copy, Debug)]
struct Emission {
    class: usize,
    prob: f32,
    /// Time step at which the character was emitted (first step of its run).
    t: usize,
}

/// Greedy CTC: argmax per step, collapse repeats, drop blanks. Keeps the
/// time step of every emitted character for word positioning.
fn ctc_greedy(probs: &[f32], steps: usize, classes: usize, allowed: &[bool]) -> Vec<Emission> {
    let mut out = Vec::new();
    let mut prev = 0usize;
    for t in 0..steps {
        let row = &probs[t * classes..(t + 1) * classes];
        let (mut best, mut best_p) = (0usize, f32::MIN);
        for ((c, &v), &ok) in row.iter().enumerate().zip(allowed) {
            if ok && v > best_p {
                best = c;
                best_p = v;
            }
        }
        if best != 0 && best != prev {
            out.push(Emission { class: best, prob: best_p, t });
        }
        prev = best;
    }
    out
}

/// Decodes one batch item into a `TextLine`. `probs` is that item's
/// `steps x classes` slice of the softmax output; `slot_w` is the padded
/// tensor width.
pub fn decode_line(
    probs: &[f32],
    steps: usize,
    classes: usize,
    slot_w: usize,
    crop: &Crop,
    dict: &CharDict,
    p: &RecParams,
) -> TextLine {
    let stride = slot_w as f32 / steps as f32;
    // Steps beyond the content only see zero padding; stop shortly after it so
    // a stray emission there cannot add garbage characters.
    let valid_steps = ((crop.dst_w as f32 / stride).ceil() as usize + 1).min(steps);
    let emissions = ctc_greedy(probs, valid_steps, classes, dict.allowed());

    // Character centers in crop-normalized coordinates (0 = left edge of the
    // quad, 1 = right edge).
    let to_u = |t: f32| ((t + 0.5 + p.ctc_peak_offset) * stride / crop.dst_w as f32).clamp(0.0, 1.0);
    let space = dict.space_class();

    let mut text = String::new();
    let mut conf_sum = 0.0;
    for e in &emissions {
        text.push_str(dict.get(e.class));
        conf_sum += e.prob;
    }
    let confidence = if emissions.is_empty() { 0.0 } else { conf_sum / emissions.len() as f32 };

    // Words are maximal runs of non-space emissions.
    let mut groups: Vec<&[Emission]> = Vec::new();
    let mut start = None;
    for (i, e) in emissions.iter().enumerate() {
        match (e.class == space, start) {
            (false, None) => start = Some(i),
            (true, Some(s)) => {
                groups.push(&emissions[s..i]);
                start = None;
            }
            _ => {}
        }
    }
    if let Some(s) = start {
        groups.push(&emissions[s..]);
    }

    // Character pitch from consecutive emissions inside words. The CTC peak
    // marks roughly the glyph center, so a word spans half a pitch beyond its
    // first and last peak.
    let mut gaps: Vec<f32> = groups
        .iter()
        .flat_map(|g| g.windows(2).map(|w| (w[1].t - w[0].t) as f32))
        .collect();
    let pitch_steps = if gaps.is_empty() {
        // Single-character words only: assume a typical glyph aspect ratio.
        0.55 * p.height as f32 / stride
    } else {
        gaps.sort_by(f32::total_cmp);
        gaps[gaps.len() / 2]
    };

    let words = groups
        .iter()
        .map(|g| {
            let first = g[0].t as f32;
            let last = g[g.len() - 1].t as f32;
            let u0 = to_u(first - pitch_steps / 2.0);
            let u1 = to_u(last + pitch_steps / 2.0);
            let quad = [
                crop.map.map_point(u0, 0.0),
                crop.map.map_point(u1, 0.0),
                crop.map.map_point(u1, 1.0),
                crop.map.map_point(u0, 1.0),
            ];
            let text: String = g.iter().map(|e| dict.get(e.class)).collect();
            let confidence = g.iter().map(|e| e.prob).sum::<f32>() / g.len() as f32;
            Word { text, quad, confidence }
        })
        .collect();

    TextLine { text: normalize_spaces(&text), confidence, quad: crop.quad, words }
}

fn normalize_spaces(s: &str) -> String {
    s.split(' ').filter(|w| !w.is_empty()).collect::<Vec<_>>().join(" ")
}

/// Reading order for screen content: group items into visual rows (vertical
/// overlap of at least half the smaller height), rows top to bottom, items
/// within a row left to right. PaddleOCR's own `sorted_boxes` uses a fixed
/// 10 px tolerance, which breaks at 150 % scaling and on 300 dpi scans.
pub fn sort_reading_order<T>(items: &mut Vec<T>, quad: impl Fn(&T) -> &Quad) {
    let span = |q: &Quad| {
        let top = (q[0].y + q[1].y) / 2.0;
        let bottom = (q[2].y + q[3].y) / 2.0;
        (top, bottom)
    };
    items.sort_by(|a, b| span(quad(a)).0.total_cmp(&span(quad(b)).0));
    let mut rows: Vec<Vec<T>> = Vec::new();
    for item in items.drain(..) {
        let (t, b) = span(quad(&item));
        let joins = rows.last().is_some_and(|row| {
            let (rt, rb) = span(quad(&row[0]));
            let overlap = b.min(rb) - t.max(rt);
            overlap > 0.5 * (b - t).min(rb - rt)
        });
        match rows.last_mut() {
            Some(row) if joins => row.push(item),
            _ => rows.push(vec![item]),
        }
    }
    for mut row in rows {
        row.sort_by(|a, b| quad(a)[0].x.total_cmp(&quad(b)[0].x));
        items.extend(row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Point;

    fn rect(x0: f32, y0: f32, x1: f32, y1: f32) -> Quad {
        [Point::new(x0, y0), Point::new(x1, y0), Point::new(x1, y1), Point::new(x0, y1)]
    }

    #[test]
    fn ctc_decoding_yields_text_and_word_boxes() {
        // Dictionary: blank, a, b, space. Steps: a a _ b ␣ ␣ a _ (a word
        // break between "ab" and "a").
        let dict = CharDict::from_chars(vec!["a".into(), "b".into()]);
        let classes = dict.num_classes();
        let path = [1usize, 1, 0, 2, 3, 3, 1, 0];
        let mut probs = vec![0.0f32; path.len() * classes];
        for (t, &c) in path.iter().enumerate() {
            probs[t * classes + c] = 0.9;
        }
        let p = RecParams::default();
        // 8 steps over a 64 px slot: 8 px per step, the content fills it.
        let crop = Crop::new(rect(0.0, 0.0, 64.0 * 2.0, 96.0), &p);
        assert_eq!(crop.dst_w, 64);
        let line = decode_line(&probs, path.len(), classes, 64, &crop, &dict, &p);
        assert_eq!(line.text, "ab a");
        assert_eq!(line.words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>(), ["ab", "a"]);
        let (first, second) = (&line.words[0].quad, &line.words[1].quad);
        assert!(first[1].x <= second[0].x, "words do not overlap: {first:?} {second:?}");
        assert!(first[0].x >= 0.0 && second[1].x <= 128.0);
    }

    #[test]
    fn reading_order_groups_rows() {
        let mut quads = vec![rect(300.0, 52.0, 400.0, 70.0), rect(0.0, 100.0, 90.0, 118.0), rect(0.0, 50.0, 200.0, 68.0)];
        sort_reading_order(&mut quads, |q| q);
        let xs: Vec<f32> = quads.iter().map(|q| q[0].x + q[0].y).collect();
        assert_eq!(xs, vec![50.0, 352.0, 100.0]);
    }
}
