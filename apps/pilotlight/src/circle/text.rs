//! What the overlay knows about the text on the frozen screen: detected lines
//! in reading order, the words recognized so far, and the user's selection.
//!
//! Everything here is in shot pixels (the captured image). The scene converts
//! to DIPs for drawing and hit testing.

use std::sync::Arc;

use pilotlight_ocr::{LineBox, LineResult, Quad, TextLine};

/// Axis-aligned box in shot pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Bounds {
    pub l: f32,
    pub t: f32,
    pub r: f32,
    pub b: f32,
}

impl Bounds {
    pub const fn new(l: f32, t: f32, r: f32, b: f32) -> Self {
        Self { l, t, r, b }
    }

    pub fn of_quad(q: &Quad) -> Self {
        let mut b = Bounds::new(f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for p in q {
            b.l = b.l.min(p.x);
            b.t = b.t.min(p.y);
            b.r = b.r.max(p.x);
            b.b = b.b.max(p.y);
        }
        b
    }

    pub fn width(&self) -> f32 {
        self.r - self.l
    }

    pub fn height(&self) -> f32 {
        self.b - self.t
    }

    pub fn center(&self) -> (f32, f32) {
        ((self.l + self.r) * 0.5, (self.t + self.b) * 0.5)
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.l && x <= self.r && y >= self.t && y <= self.b
    }

    pub fn intersects(&self, o: &Bounds) -> bool {
        self.l < o.r && o.l < self.r && self.t < o.b && o.t < self.b
    }

    pub fn union(&self, o: &Bounds) -> Bounds {
        Bounds::new(
            self.l.min(o.l),
            self.t.min(o.t),
            self.r.max(o.r),
            self.b.max(o.b),
        )
    }

    pub fn inflate(&self, dx: f32, dy: f32) -> Bounds {
        Bounds::new(self.l - dx, self.t - dy, self.r + dx, self.b + dy)
    }

    /// Distance from a point to the box on each axis (0 inside).
    fn gap_to(&self, x: f32, y: f32) -> (f32, f32) {
        let dx = (self.l - x).max(x - self.r).max(0.0);
        let dy = (self.t - y).max(y - self.b).max(0.0);
        (dx, dy)
    }
}

/// A word in reading order: line rank, then index within the line.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Pos {
    pub line: usize,
    pub word: usize,
}

impl Pos {
    pub const fn new(line: usize, word: usize) -> Self {
        Self { line, word }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Selection {
    #[default]
    None,
    /// Everything between two words in reading order, like dragging over a
    /// document.
    Range { anchor: Pos, focus: Pos },
    /// Words whose centre lies inside a region: text the user circled. Lines
    /// recognized later join the selection on their own.
    Region(Bounds),
    /// Ctrl+A.
    All,
}

impl Selection {
    pub fn is_none(&self) -> bool {
        matches!(self, Selection::None)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct WordBox {
    pub text: String,
    pub bounds: Bounds,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LineState {
    Pending,
    /// The detector saw something, the recognizer found no text (icon, border).
    NoText,
    Text(Vec<WordBox>),
}

/// Detected lines in reading order and what has been read of them.
pub struct TextModel {
    /// Detection bounds per reading rank.
    bounds: Vec<Bounds>,
    /// Box index (as in `OcrEvent::Detected`) -> reading rank.
    rank_of_box: Vec<usize>,
    lines: Vec<LineState>,
    pending: usize,
    /// Median line height, the yardstick for hit-test tolerances.
    line_height: f32,
}

impl TextModel {
    pub fn new(boxes: &Arc<[LineBox]>) -> Self {
        let raw: Vec<Bounds> = boxes.iter().map(|b| Bounds::of_quad(&b.quad)).collect();
        let order = reading_order(&raw);
        let mut rank_of_box = vec![0; raw.len()];
        for (rank, &i) in order.iter().enumerate() {
            rank_of_box[i] = rank;
        }
        let mut heights: Vec<f32> = raw.iter().map(Bounds::height).collect();
        heights.sort_by(f32::total_cmp);
        let line_height = heights
            .get(heights.len() / 2)
            .copied()
            .unwrap_or(20.0)
            .max(4.0);
        Self {
            bounds: order.iter().map(|&i| raw[i]).collect(),
            rank_of_box,
            lines: vec![LineState::Pending; raw.len()],
            pending: raw.len(),
            line_height,
        }
    }

    /// Takes recognized lines. Returns how many were new.
    pub fn apply(&mut self, results: &[LineResult]) -> usize {
        let mut n = 0;
        for r in results {
            let Some(&rank) = self.rank_of_box.get(r.index) else {
                continue;
            };
            if self.lines[rank] != LineState::Pending {
                continue;
            }
            self.lines[rank] = match &r.line {
                Some(line) => LineState::Text(words_of(line)),
                None => LineState::NoText,
            };
            self.pending -= 1;
            n += 1;
        }
        n
    }

    pub fn len(&self) -> usize {
        self.bounds.len()
    }

    pub fn pending(&self) -> usize {
        self.pending
    }

    pub fn line_bounds(&self, rank: usize) -> Bounds {
        self.bounds[rank]
    }

    pub fn line(&self, rank: usize) -> &LineState {
        &self.lines[rank]
    }

    pub fn words(&self, rank: usize) -> &[WordBox] {
        match &self.lines[rank] {
            LineState::Text(w) => w,
            _ => &[],
        }
    }

    fn all_words(&self) -> impl Iterator<Item = (Pos, &WordBox)> {
        self.lines.iter().enumerate().flat_map(|(rank, l)| {
            let words: &[WordBox] = match l {
                LineState::Text(w) => w,
                _ => &[],
            };
            words
                .iter()
                .enumerate()
                .map(move |(i, w)| (Pos::new(rank, i), w))
        })
    }

    pub fn word(&self, p: Pos) -> Option<&WordBox> {
        self.words(p.line).get(p.word)
    }

    /// The word under a point, with a little tolerance around each word so
    /// the gaps between words and lines still count as text.
    pub fn word_at(&self, x: f32, y: f32) -> Option<Pos> {
        let (sx, sy) = (self.line_height * 0.35, self.line_height * 0.15);
        self.all_words()
            .filter(|(_, w)| w.bounds.inflate(sx, sy).contains(x, y))
            .min_by(|a, b| {
                let da = a.1.bounds.gap_to(x, y);
                let db = b.1.bounds.gap_to(x, y);
                (da.0 + da.1).total_cmp(&(db.0 + db.1))
            })
            .map(|(p, _)| p)
    }

    /// The word a drag at this point should extend to. Vertical distance
    /// weighs more, so the pointer right of a line's end still means that line.
    pub fn nearest(&self, x: f32, y: f32) -> Option<Pos> {
        self.all_words()
            .min_by(|a, b| {
                let da = a.1.bounds.gap_to(x, y);
                let db = b.1.bounds.gap_to(x, y);
                (da.0 + 4.0 * da.1).total_cmp(&(db.0 + 4.0 * db.1))
            })
            .map(|(p, _)| p)
    }

    /// First and last word of a line (double click).
    pub fn line_span(&self, rank: usize) -> Option<(Pos, Pos)> {
        let n = self.words(rank).len();
        (n > 0).then(|| (Pos::new(rank, 0), Pos::new(rank, n - 1)))
    }

    pub fn is_selected(&self, sel: &Selection, p: Pos) -> bool {
        match sel {
            Selection::None => false,
            Selection::All => true,
            Selection::Range { anchor, focus } => {
                let (a, b) = order(*anchor, *focus);
                p >= a && p <= b
            }
            Selection::Region(r) => self.word(p).is_some_and(|w| {
                let (cx, cy) = w.bounds.center();
                r.contains(cx, cy)
            }),
        }
    }

    fn selected_words<'a>(
        &'a self,
        sel: &'a Selection,
    ) -> impl Iterator<Item = (Pos, &'a WordBox)> + 'a {
        self.all_words()
            .filter(move |(p, _)| self.is_selected(sel, *p))
    }

    /// Selected words merged into one box per run of neighbouring words in a
    /// line, so the highlight covers the spaces between them like a document
    /// selection does.
    pub fn selected_runs(&self, sel: &Selection) -> Vec<Bounds> {
        let mut runs: Vec<Bounds> = Vec::new();
        let mut last: Option<Pos> = None;
        for (p, w) in self.selected_words(sel) {
            match (last, runs.last_mut()) {
                (Some(l), Some(run)) if l.line == p.line && l.word + 1 == p.word => {
                    *run = run.union(&w.bounds);
                }
                _ => runs.push(w.bounds),
            }
            last = Some(p);
        }
        runs
    }

    /// The selected text: words joined by spaces, lines by line breaks.
    pub fn selected_text(&self, sel: &Selection) -> String {
        let mut out = String::new();
        let mut line = None;
        for (p, w) in self.selected_words(sel) {
            match line {
                Some(l) if l == p.line => out.push(' '),
                Some(_) => out.push('\n'),
                None => {}
            }
            out.push_str(&w.text);
            line = Some(p.line);
        }
        out
    }

    pub fn has_selected_text(&self, sel: &Selection) -> bool {
        self.selected_words(sel).next().is_some()
    }

    pub fn selection_bounds(&self, sel: &Selection) -> Option<Bounds> {
        self.selected_words(sel)
            .map(|(_, w)| w.bounds)
            .reduce(|a, b| a.union(&b))
    }

    /// Whether lines touching `r` are still waiting for recognition.
    pub fn region_pending(&self, r: &Bounds) -> bool {
        self.bounds
            .iter()
            .zip(&self.lines)
            .any(|(b, l)| *l == LineState::Pending && b.intersects(r))
    }
}

fn order(a: Pos, b: Pos) -> (Pos, Pos) {
    if a <= b { (a, b) } else { (b, a) }
}

fn words_of(line: &TextLine) -> Vec<WordBox> {
    let words: Vec<WordBox> = line
        .words
        .iter()
        .filter(|w| !w.text.trim().is_empty())
        .map(|w| WordBox {
            text: w.text.clone(),
            bounds: Bounds::of_quad(&w.quad),
        })
        .collect();
    if words.is_empty() && !line.text.trim().is_empty() {
        // An engine without word boxes: the line is one selectable unit.
        return vec![WordBox {
            text: line.text.clone(),
            bounds: Bounds::of_quad(&line.quad),
        }];
    }
    words
}

// ---------------------------------------------------------------------------
// Reading order
// ---------------------------------------------------------------------------

/// Reading order of line boxes by recursive XY-cut: split the set at the
/// widest empty band, horizontal or vertical, and order the parts top to
/// bottom and left to right. Unlike a plain row sort this keeps columns
/// (sidebar, two-column articles) together, so dragging down one column
/// does not pick up lines of the neighbouring one. Tables come out column by
/// column, which is the price for that.
pub fn reading_order(b: &[Bounds]) -> Vec<usize> {
    let mut out = Vec::with_capacity(b.len());
    cut(b, (0..b.len()).collect(), &mut out);
    out
}

fn cut(b: &[Bounds], mut items: Vec<usize>, out: &mut Vec<usize>) {
    if items.len() <= 1 {
        out.extend(items);
        return;
    }
    let gy = widest_gap(&items, |i| (b[i].t, b[i].b));
    let gx = widest_gap(&items, |i| (b[i].l, b[i].r));
    let split = match (gy, gx) {
        (Some(y), Some(x)) if x.0 > y.0 => Some((false, x.1)),
        (Some(y), _) => Some((true, y.1)),
        (None, Some(x)) => Some((false, x.1)),
        (None, None) => None,
    };
    match split {
        Some((horizontal, at)) => {
            let (first, second): (Vec<usize>, Vec<usize>) = items.into_iter().partition(|&i| {
                if horizontal {
                    b[i].b <= at
                } else {
                    b[i].r <= at
                }
            });
            cut(b, first, out);
            cut(b, second, out);
        }
        None => {
            rows_then_columns(b, &mut items);
            out.extend(items);
        }
    }
}

/// Widest empty band between the projections of the items on one axis, as
/// (width, position of its middle).
fn widest_gap(items: &[usize], span: impl Fn(usize) -> (f32, f32)) -> Option<(f32, f32)> {
    let mut spans: Vec<(f32, f32)> = items.iter().map(|&i| span(i)).collect();
    spans.sort_by(|a, b| a.0.total_cmp(&b.0));
    let mut reach = spans[0].1;
    let mut best: Option<(f32, f32)> = None;
    for &(start, end) in &spans[1..] {
        if start > reach {
            let gap = start - reach;
            if best.is_none_or(|(g, _)| gap > g) {
                best = Some((gap, (start + reach) * 0.5));
            }
        }
        reach = reach.max(end);
    }
    best
}

/// Fallback for boxes that overlap on both axes: rows (at least half the
/// smaller height overlapping) top to bottom, left to right within a row.
fn rows_then_columns(b: &[Bounds], items: &mut Vec<usize>) {
    items.sort_by(|&x, &y| b[x].t.total_cmp(&b[y].t));
    let mut rows: Vec<Vec<usize>> = Vec::new();
    for &i in items.iter() {
        let joins = rows.last().is_some_and(|row| {
            let r = b[row[0]];
            let overlap = b[i].b.min(r.b) - b[i].t.max(r.t);
            overlap > 0.5 * b[i].height().min(r.height())
        });
        match rows.last_mut() {
            Some(row) if joins => row.push(i),
            _ => rows.push(vec![i]),
        }
    }
    items.clear();
    for mut row in rows {
        row.sort_by(|&x, &y| b[x].l.total_cmp(&b[y].l));
        items.extend(row);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pilotlight_ocr::{Point, Word};

    fn quad(l: f32, t: f32, r: f32, b: f32) -> Quad {
        [
            Point::new(l, t),
            Point::new(r, t),
            Point::new(r, b),
            Point::new(l, b),
        ]
    }

    /// A line of words starting at `x`, each word 40 px wide plus a 10 px gap.
    fn line(index: usize, x: f32, y: f32, words: &[&str]) -> LineResult {
        let ws: Vec<Word> = words
            .iter()
            .enumerate()
            .map(|(i, t)| Word {
                text: t.to_string(),
                quad: quad(x + i as f32 * 50.0, y, x + i as f32 * 50.0 + 40.0, y + 20.0),
                confidence: 1.0,
            })
            .collect();
        let r = x + words.len() as f32 * 50.0 - 10.0;
        LineResult {
            index,
            line: Some(TextLine {
                text: words.join(" "),
                confidence: 1.0,
                quad: quad(x, y, r, y + 20.0),
                words: ws,
            }),
        }
    }

    fn boxes(lines: &[LineResult]) -> Arc<[LineBox]> {
        lines
            .iter()
            .map(|l| LineBox {
                quad: l.line.as_ref().unwrap().quad,
                score: 1.0,
            })
            .collect()
    }

    #[test]
    fn columns_are_read_one_after_the_other() {
        // Two columns whose lines sit at the same heights, plus a header
        // spanning both. A row sort would interleave the columns.
        let b = [
            Bounds::new(0.0, 0.0, 900.0, 20.0),    // 0 header
            Bounds::new(0.0, 40.0, 400.0, 60.0),   // 1 left
            Bounds::new(500.0, 40.0, 900.0, 60.0), // 2 right
            Bounds::new(0.0, 66.0, 380.0, 86.0),   // 3 left
            Bounds::new(500.0, 66.0, 880.0, 86.0), // 4 right
            Bounds::new(0.0, 120.0, 900.0, 140.0), // 5 footer
        ];
        assert_eq!(reading_order(&b), vec![0, 1, 3, 2, 4, 5]);
    }

    #[test]
    fn a_row_of_items_reads_left_to_right() {
        let b = [
            Bounds::new(300.0, 0.0, 380.0, 20.0),
            Bounds::new(0.0, 2.0, 80.0, 22.0),
            Bounds::new(150.0, 1.0, 230.0, 21.0),
        ];
        assert_eq!(reading_order(&b), vec![1, 2, 0]);
    }

    #[test]
    fn overlapping_boxes_fall_back_to_rows() {
        let b = [
            Bounds::new(0.0, 18.0, 300.0, 40.0),
            Bounds::new(0.0, 0.0, 300.0, 22.0),
            Bounds::new(250.0, 1.0, 400.0, 21.0),
        ];
        assert_eq!(reading_order(&b), vec![1, 2, 0]);
    }

    fn model() -> TextModel {
        let lines = [
            line(0, 0.0, 0.0, &["Hallo", "Welt", "heute"]),
            line(1, 0.0, 30.0, &["zweite", "Zeile"]),
            line(2, 600.0, 0.0, &["rechts"]),
        ];
        let mut m = TextModel::new(&boxes(&lines));
        assert_eq!(m.pending(), 3);
        assert_eq!(m.apply(&lines), 3);
        assert_eq!(m.apply(&lines), 0, "duplicates are ignored");
        m
    }

    #[test]
    fn range_selection_follows_reading_order() {
        let m = model();
        let a = m.word_at(55.0, 10.0).unwrap();
        let b = m.word_at(10.0, 40.0).unwrap();
        assert_eq!((a, b), (Pos::new(0, 1), Pos::new(1, 0)));
        // Dragging backwards selects the same words.
        let sel = Selection::Range {
            anchor: b,
            focus: a,
        };
        assert_eq!(m.selected_text(&sel), "Welt heute\nzweite");
        // The left column is read before the right one.
        assert_eq!(
            m.selected_text(&Selection::All),
            "Hallo Welt heute\nzweite Zeile\nrechts"
        );
    }

    #[test]
    fn runs_merge_neighbouring_words() {
        let m = model();
        let sel = Selection::Range {
            anchor: Pos::new(0, 0),
            focus: Pos::new(1, 0),
        };
        let runs = m.selected_runs(&sel);
        assert_eq!(runs.len(), 2);
        assert_eq!((runs[0].l, runs[0].r), (0.0, 140.0));
        assert_eq!((runs[1].l, runs[1].r), (0.0, 40.0));
    }

    #[test]
    fn region_selects_words_by_centre() {
        let m = model();
        let sel = Selection::Region(Bounds::new(40.0, -5.0, 200.0, 60.0));
        // "Hallo" (centre x 20) is outside, "Welt" and "heute" inside;
        // "Zeile" (centre x 70) inside, "zweite" (centre 20) outside.
        assert_eq!(m.selected_text(&sel), "Welt heute\nZeile");
        assert!(!m.region_pending(&Bounds::new(0.0, 0.0, 10.0, 10.0)));
    }

    #[test]
    fn pending_lines_are_reported_per_region() {
        let lines = [line(0, 0.0, 0.0, &["a"]), line(1, 0.0, 100.0, &["b"])];
        let mut m = TextModel::new(&boxes(&lines));
        m.apply(&lines[..1]);
        assert!(!m.region_pending(&Bounds::new(0.0, 0.0, 50.0, 50.0)));
        assert!(m.region_pending(&Bounds::new(0.0, 90.0, 50.0, 150.0)));
        m.apply(&[LineResult {
            index: 1,
            line: None,
        }]);
        assert!(!m.region_pending(&Bounds::new(0.0, 90.0, 50.0, 150.0)));
        assert_eq!(m.line(1), &LineState::NoText);
    }

    #[test]
    fn nearest_prefers_the_same_row() {
        let m = model();
        // Right of "heute" (ends at 140) on the first row, closer to
        // "rechts" horizontally than to nothing, but still the first row.
        assert_eq!(m.nearest(300.0, 10.0), Some(Pos::new(0, 2)));
        // Below everything: the last line of the left column.
        assert_eq!(m.nearest(20.0, 200.0), Some(Pos::new(1, 0)));
        assert_eq!(m.line_span(0), Some((Pos::new(0, 0), Pos::new(0, 2))));
    }
}
