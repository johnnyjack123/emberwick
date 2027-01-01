//! What the overlay knows about the text on the frozen screen: detected lines
//! in reading order, the words recognized so far, and the user's selection.
//!
//! Everything here is in shot pixels (the captured image). The scene converts
//! to DIPs for drawing and hit testing.
//!
//! Text can sit at an angle (a photo, a scan): words and lines keep the
//! rotated boxes the recognizer found, so highlights and hit tests follow the
//! slant. Copied text flows like the paragraphs on screen: wrapped lines join
//! with a space, and only a paragraph's end becomes a line break.

use std::sync::Arc;

use emberwick_ocr::{LineBox, LineResult, Quad, TextLine};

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
}

/// Below this sine of the angle (about 0.3 degrees) text counts as straight,
/// so its highlight keeps whole pixels instead of soft edges.
const STRAIGHT: f32 = 0.005;

/// A box along its text: centre, unit axis in reading direction and half
/// extents along (`hw`) and across (`hh`) it, in shot pixels. Straight text
/// has the axis (1, 0) and covers the same pixels as its [`Bounds`].
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Oriented {
    pub cx: f32,
    pub cy: f32,
    pub ux: f32,
    pub uy: f32,
    pub hw: f32,
    pub hh: f32,
}

impl Oriented {
    /// The box around a quad (tl, tr, br, bl), along its top and bottom edges.
    pub fn of_quad(q: &Quad) -> Self {
        let dx = q[1].x - q[0].x + q[2].x - q[3].x;
        let dy = q[1].y - q[0].y + q[2].y - q[3].y;
        let len = (dx * dx + dy * dy).sqrt();
        let (ux, uy) = if len > 1e-3 && (dy / len).abs() >= STRAIGHT {
            (dx / len, dy / len)
        } else {
            (1.0, 0.0)
        };
        let cx = q.iter().map(|p| p.x).sum::<f32>() / 4.0;
        let cy = q.iter().map(|p| p.y).sum::<f32>() / 4.0;
        let axis = Oriented { cx, cy, ux, uy, hw: 0.0, hh: 0.0 };
        axis.spanning(axis.extents(q.iter().map(|p| (p.x, p.y))))
    }

    pub fn is_straight(&self) -> bool {
        self.uy == 0.0
    }

    /// A point relative to the centre: along the text, and across it (down).
    fn local(&self, x: f32, y: f32) -> (f32, f32) {
        let (dx, dy) = (x - self.cx, y - self.cy);
        (dx * self.ux + dy * self.uy, -dx * self.uy + dy * self.ux)
    }

    /// Extents of points in this box's frame: min and max along, min and max
    /// across.
    fn extents(&self, points: impl IntoIterator<Item = (f32, f32)>) -> [f32; 4] {
        let mut e = [f32::MAX, f32::MIN, f32::MAX, f32::MIN];
        for (x, y) in points {
            let (u, v) = self.local(x, y);
            e = [e[0].min(u), e[1].max(u), e[2].min(v), e[3].max(v)];
        }
        e
    }

    /// The box with this axis that spans `e` (as from [`Self::extents`]).
    fn spanning(&self, e: [f32; 4]) -> Self {
        let (mu, mv) = ((e[0] + e[1]) * 0.5, (e[2] + e[3]) * 0.5);
        Oriented {
            cx: self.cx + mu * self.ux - mv * self.uy,
            cy: self.cy + mu * self.uy + mv * self.ux,
            hw: (e[1] - e[0]) * 0.5,
            hh: (e[3] - e[2]) * 0.5,
            ..*self
        }
    }

    /// Corners: tl, tr, br, bl relative to the text direction.
    pub fn corners(&self) -> [(f32, f32); 4] {
        let (ax, ay) = (self.ux * self.hw, self.uy * self.hw);
        let (bx, by) = (-self.uy * self.hh, self.ux * self.hh);
        let (x, y) = (self.cx, self.cy);
        [
            (x - ax - bx, y - ay - by),
            (x + ax - bx, y + ay - by),
            (x + ax + bx, y + ay + by),
            (x - ax + bx, y - ay + by),
        ]
    }

    pub fn bounds(&self) -> Bounds {
        let mut b = Bounds::new(f32::MAX, f32::MAX, f32::MIN, f32::MIN);
        for (x, y) in self.corners() {
            b = Bounds::new(b.l.min(x), b.t.min(y), b.r.max(x), b.b.max(y));
        }
        b
    }

    /// This box grown along its own axis to cover `o` as well.
    pub fn join(&self, o: &Oriented) -> Oriented {
        let e = self.extents(o.corners());
        self.spanning([
            e[0].min(-self.hw),
            e[1].max(self.hw),
            e[2].min(-self.hh),
            e[3].max(self.hh),
        ])
    }

    /// Distance from a point to the box along and across the text (0 inside).
    fn gap_to(&self, x: f32, y: f32) -> (f32, f32) {
        let (u, v) = self.local(x, y);
        ((u.abs() - self.hw).max(0.0), (v.abs() - self.hh).max(0.0))
    }

    /// Whether two boxes run in nearly the same direction (within 3 degrees).
    fn parallel(&self, o: &Oriented) -> bool {
        (self.ux * o.uy - self.uy * o.ux).abs() < 0.05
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
    /// Along the text, for slanted text smaller than `bounds`.
    pub shape: Oriented,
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
    /// The detected line along its text, per reading rank.
    shapes: Vec<Oriented>,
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
        let shapes: Vec<Oriented> = boxes.iter().map(|b| Oriented::of_quad(&b.quad)).collect();
        let upright = upright(&shapes);
        let order = reading_order(&upright);
        let mut rank_of_box = vec![0; raw.len()];
        for (rank, &i) in order.iter().enumerate() {
            rank_of_box[i] = rank;
        }
        let mut heights: Vec<f32> = upright.iter().map(Bounds::height).collect();
        heights.sort_by(f32::total_cmp);
        let line_height = heights
            .get(heights.len() / 2)
            .copied()
            .unwrap_or(20.0)
            .max(4.0);
        Self {
            bounds: order.iter().map(|&i| raw[i]).collect(),
            shapes: order.iter().map(|&i| shapes[i]).collect(),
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

    pub fn line_shape(&self, rank: usize) -> Oriented {
        self.shapes[rank]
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
            .filter(|(_, w)| {
                let (gu, gv) = w.shape.gap_to(x, y);
                gu <= sx && gv <= sy
            })
            .min_by(|a, b| {
                let da = a.1.shape.gap_to(x, y);
                let db = b.1.shape.gap_to(x, y);
                (da.0 + da.1).total_cmp(&(db.0 + db.1))
            })
            .map(|(p, _)| p)
    }

    /// The word a drag at this point should extend to. Vertical distance
    /// weighs more, so the pointer right of a line's end still means that line.
    pub fn nearest(&self, x: f32, y: f32) -> Option<Pos> {
        self.all_words()
            .min_by(|a, b| {
                let da = a.1.shape.gap_to(x, y);
                let db = b.1.shape.gap_to(x, y);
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
    /// selection does. Each run lies along its line.
    pub fn selected_runs(&self, sel: &Selection) -> Vec<Oriented> {
        let mut runs: Vec<Oriented> = Vec::new();
        let mut last: Option<Pos> = None;
        for (p, w) in self.selected_words(sel) {
            match (last, runs.last_mut()) {
                (Some(l), Some(run)) if l.line == p.line && l.word + 1 == p.word => {
                    *run = run.join(&w.shape);
                }
                _ => runs.push(w.shape),
            }
            last = Some(p);
        }
        runs
    }

    /// The selected text: words joined by spaces; lines of one paragraph by a
    /// space as well (a word split at the line's end is joined again), all
    /// other lines by a line break.
    pub fn selected_text(&self, sel: &Selection) -> String {
        let wraps = self.wraps();
        let mut out = String::new();
        let mut line = None;
        for (p, w) in self.selected_words(sel) {
            match line {
                Some(l) if l == p.line => out.push(' '),
                Some(l) if l + 1 == p.line && wraps[l] => join_wrapped(&mut out, &w.text),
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
            shape: Oriented::of_quad(&w.quad),
        })
        .collect();
    if words.is_empty() && !line.text.trim().is_empty() {
        // An engine without word boxes: the line is one selectable unit.
        return vec![WordBox {
            text: line.text.clone(),
            bounds: Bounds::of_quad(&line.quad),
            shape: Oriented::of_quad(&line.quad),
        }];
    }
    words
}

// ---------------------------------------------------------------------------
// Paragraphs
// ---------------------------------------------------------------------------

/// Lines further apart than this many line heights are never one block.
const BLOCK_GAP: f32 = 1.5;

/// Words a line needs to count as a line of prose.
const PROSE_WORDS: usize = 5;

/// Words a full line needs to wrap into the next when no line next to it is
/// full: a paragraph of two lines, or a heading over a subheading.
const PAIR_WORDS: usize = 8;

impl TextModel {
    /// Per reading rank: whether the line wraps into the next one, so both
    /// belong to one paragraph and copy as one line of text.
    fn wraps(&self) -> Vec<bool> {
        let n = self.lines.len();
        let mut wraps = vec![false; n];
        let gaps: Vec<Option<f32>> = (0..n.saturating_sub(1)).map(|r| self.stacked(r)).collect();
        let mut r = 0;
        while r < gaps.len() {
            if gaps[r].is_none() {
                r += 1;
                continue;
            }
            let mut last = r + 1;
            while last < gaps.len() && gaps[last].is_some() {
                last += 1;
            }
            self.wrap_block(r, last, &gaps, &mut wraps);
            r = last;
        }
        wraps
    }

    /// The gap from line `r` down to line `r + 1` if the second sits right
    /// below the first, as lines of one column do: same direction, similar
    /// size, overlapping along the text.
    fn stacked(&self, r: usize) -> Option<f32> {
        let (a, b) = (&self.shapes[r], &self.shapes[r + 1]);
        if self.words(r).is_empty() || self.words(r + 1).is_empty() || !a.parallel(b) {
            return None;
        }
        let (ha, hb) = (2.0 * a.hh, 2.0 * b.hh);
        let h = ha.min(hb);
        if ha.max(hb) > 1.4 * h {
            return None;
        }
        let e = a.extents(b.corners());
        let gap = e[2] - a.hh;
        let overlap = e[1].min(a.hw) - e[0].max(-a.hw);
        (gap > -0.5 * h && gap < BLOCK_GAP * h && overlap > 0.0).then_some(gap)
    }

    /// Decides the wraps of the column block from line `first` to `last`.
    fn wrap_block(&self, first: usize, last: usize, gaps: &[Option<f32>], wraps: &mut [bool]) {
        // Every line in the frame of the block's first line, so a slanted
        // block has one left and one right edge.
        let frame = self.shapes[first];
        let span: Vec<[f32; 4]> = (first..=last)
            .map(|r| frame.extents(self.shapes[r].corners()))
            .collect();
        let margin = span.iter().map(|e| e[1]).fold(f32::MIN, f32::max);
        let mut sorted: Vec<f32> = gaps[first..last].iter().flatten().copied().collect();
        sorted.sort_by(f32::total_cmp);
        // The gap between lines here; one or two gaps say little, so those
        // count as no more than a tight paragraph's.
        let median = sorted[sorted.len() / 2];
        let few = sorted.len() < 3;
        let links: Vec<Link> = (first..last)
            .map(|r| {
                let (a, b) = (span[r - first], span[r + 1 - first]);
                let h = 2.0 * self.shapes[r].hh.min(self.shapes[r + 1].hh);
                let next = &self.words(r + 1)[0];
                // More space than between the other lines: a paragraph ends.
                // Documents add as little as a third of a line; the gaps
                // between the lines of a paragraph vary by less than a fifth.
                let usual = if few { median.min(0.3 * h) } else { median };
                if gaps[r].is_some_and(|g| g > usual + 0.25 * h) {
                    return Link::Spaced;
                }
                // Headings, menu items, file names and dates are shorter than
                // a line of prose; they neither wrap nor count.
                if self.words(r).len() < PROSE_WORDS {
                    return Link::Short;
                }
                // Unless the next line's first word would still have fit, the
                // line ended because it was full. The slack covers the space
                // and how loosely the recognizer measures words (up to half a
                // line height on a scanned page).
                let full = margin - a[1] <= 2.0 * next.shape.hw + 0.8 * h;
                let open = full
                    && b[0] <= a[0] + 0.6 * h
                    && !looks_like_code(self.words(r))
                    && !looks_like_code(self.words(r + 1))
                    && !starts_item(&next.text)
                    && !lone_link(self.words(r + 1));
                // The longest heading or command sets the right edge alone.
                let shared = span
                    .iter()
                    .enumerate()
                    .any(|(k, e)| k != r - first && e[1] >= a[1] - 0.8 * h);
                Link::Prose { full, open, shared }
            })
            .collect();
        // Each stretch between paragraph spaces is judged on its own, so a
        // paragraph next to a code box or a table keeps flowing.
        let mut r = first;
        for run in links.split(|l| *l == Link::Spaced) {
            self.settle(r, run, wraps);
            r += run.len() + 1;
        }
    }

    /// Decides the wraps of the lines from `first` on, linked without a
    /// paragraph space between them.
    fn settle(&self, first: usize, run: &[Link], wraps: &mut [bool]) {
        let full = |i: usize| matches!(run.get(i), Some(Link::Prose { full: true, .. }));
        let counted = run.iter().filter(|l| matches!(l, Link::Prose { .. })).count();
        let filled = (0..run.len()).filter(|&i| full(i)).count();
        // Prose reaches the right edge on most of its lines; code and lists
        // rarely do, and there a long line must not swallow the next.
        if 2 * filled <= counted {
            return;
        }
        for (i, link) in run.iter().enumerate() {
            let Link::Prose { open: true, shared, .. } = *link else {
                continue;
            };
            // A full line next to another full one is prose; a lone one only
            // if it is long and ends where other lines end too. In doubt the
            // line break stays.
            let streak = i.checked_sub(1).is_some_and(full) || full(i + 1);
            let lone = shared && self.words(first + i).len() >= PAIR_WORDS;
            if streak || lone {
                wraps[first + i] = true;
            }
        }
    }
}

/// How one line of a column block leads to the next.
#[derive(Clone, Copy, PartialEq)]
enum Link {
    /// More space between them than between the other lines.
    Spaced,
    /// The first has too few words to tell.
    Short,
    Prose {
        /// The first reaches the right edge.
        full: bool,
        /// Full, and nothing says the next line starts anew.
        open: bool,
        /// Another line ends as far right as the first.
        shared: bool,
    },
}

/// Words after "Mess-" that show the hyphen stands for a left-out part
/// ("Mess- und Regeltechnik") rather than a word split at the line's end.
const LINKING: &[&str] = &[
    "und", "oder", "bzw", "sowie", "bis", "als", "and", "or", "nor", "to",
];

/// Appends what goes between the end of one line of a paragraph and the
/// first word of the next: a space, or nothing where the word was split at the
/// line's end ("Zei-" "len" becomes "Zeilen"; "E-" "Mail" keeps its hyphen).
fn join_wrapped(out: &mut String, next: &str) {
    let mut tail = out.chars().rev();
    let split = matches!(tail.next(), Some('-' | '\u{2010}' | '\u{00AD}'))
        && tail.next().is_some_and(char::is_alphabetic);
    if !split {
        out.push(' ');
        return;
    }
    if next.chars().next().is_some_and(char::is_lowercase) {
        let word: String = next.chars().take_while(|c| c.is_alphabetic()).collect();
        if LINKING.contains(&word.as_str()) {
            out.push(' ');
        } else {
            out.pop();
        }
    }
}

/// Whether a line reads like source code or a shell command, which keeps
/// its line breaks even where a short block cannot tell it from prose.
fn looks_like_code(words: &[WordBox]) -> bool {
    const STARTS: &[&str] = &["//", "/*", "#", "$", ">>>"];
    const ENDS: &[char] = &[';', '{', '}'];
    const INSIDE: &[&str] = &["()", "::", "=>", "->", "==", "!=", "&&", "||"];
    let (Some(first), Some(last)) = (words.first(), words.last()) else {
        return false;
    };
    STARTS.iter().any(|s| first.text.starts_with(s))
        || last.text.ends_with(ENDS)
        || words.iter().any(|w| INSIDE.iter().any(|s| w.text.contains(s)))
}

/// Whether a line is nothing but a web or mail address: a link set below a
/// paragraph, not its continuation.
fn lone_link(words: &[WordBox]) -> bool {
    matches!(words, [w] if w.text.contains("://") || w.text.contains('@') || w.text.starts_with("www."))
}

/// Whether a line starts like a list item: a bullet, or "1.", "2)", "a)", "(3)".
fn starts_item(first: &str) -> bool {
    const MARKS: &[char] = &[
        '•', '◦', '▪', '▫', '‣', '●', '○', '■', '□', '►', '▶', '✓', '✔', '☐', '☑', '☒',
    ];
    const DASHES: &[&str] = &["-", "–", "—", "*", "·", "→"];
    if first.starts_with(MARKS) || DASHES.contains(&first) {
        return true;
    }
    let inner = first.strip_prefix('(').unwrap_or(first);
    let Some(head) = inner.strip_suffix(')').or_else(|| inner.strip_suffix('.')) else {
        return false;
    };
    let digits = !head.is_empty() && head.len() <= 3 && head.chars().all(|c| c.is_ascii_digit());
    let letter = inner.ends_with(')') && head.len() == 1 && head.chars().all(|c| c.is_ascii_lowercase());
    digits || letter
}

// ---------------------------------------------------------------------------
// Reading order
// ---------------------------------------------------------------------------

/// Lines whose angles differ by less than this (about 1 degree) lie on the
/// same page, as the lines of a photographed document do.
const SAME_ANGLE: f32 = 0.018;

/// The lines as if their text were straight, for the reading order: lines of
/// one angle turn together about their common centre, like the page they are
/// printed on. Straight text stays where it is; a slanted photo on a straight
/// screen turns on its own. Without this the rows of a slanted paragraph
/// overlap, and a short heading can read after the longer line below it.
fn upright(shapes: &[Oriented]) -> Vec<Bounds> {
    let angle = |o: &Oriented| o.uy.atan2(o.ux);
    let mut by_angle: Vec<usize> = (0..shapes.len()).collect();
    by_angle.sort_by(|&a, &b| angle(&shapes[a]).total_cmp(&angle(&shapes[b])));
    let mut out = vec![Bounds::default(); shapes.len()];
    let mut rest = by_angle.as_slice();
    while !rest.is_empty() {
        let mut n = 1;
        while n < rest.len()
            && angle(&shapes[rest[n]]) - angle(&shapes[rest[n - 1]]) < SAME_ANGLE
        {
            n += 1;
        }
        let (group, tail) = rest.split_at(n);
        rest = tail;
        let turn = &shapes[group[n / 2]];
        let k = 1.0 / n as f32;
        let (mx, my) = group.iter().fold((0.0, 0.0), |(x, y), &i| {
            (x + shapes[i].cx * k, y + shapes[i].cy * k)
        });
        for &i in group {
            let o = &shapes[i];
            // The centre turned back by the group's angle about the group's centre.
            let (dx, dy) = (o.cx - mx, o.cy - my);
            let (x, y) = (
                mx + dx * turn.ux + dy * turn.uy,
                my - dx * turn.uy + dy * turn.ux,
            );
            out[i] = Bounds::new(x - o.hw, y - o.hh, x + o.hw, y + o.hh);
        }
    }
    out
}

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
    use emberwick_ocr::{Point, Word};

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
        // Two short lines are too little to call them one paragraph.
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
        let runs: Vec<Bounds> = m.selected_runs(&sel).iter().map(Oriented::bounds).collect();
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

    /// A model of `rows`: (x, y, words), one line each, in this order.
    fn page(rows: &[(f32, f32, &[&str])]) -> TextModel {
        let lines: Vec<LineResult> = rows
            .iter()
            .enumerate()
            .map(|(i, (x, y, w))| line(i, *x, *y, w))
            .collect();
        let mut m = TextModel::new(&boxes(&lines));
        m.apply(&lines);
        m
    }

    #[test]
    fn wrapped_lines_flow_and_paragraphs_break() {
        // Full lines are 240 px wide; a line that ends early closes its
        // paragraph, and hyphenated words are joined again.
        let m = page(&[
            (0.0, 0.0, &["Das", "ist", "ein", "langer", "Satz"]),
            (0.0, 30.0, &["der", "weiter", "geht", "und", "noch"]),
            (0.0, 60.0, &["endet", "hier."]),
            (0.0, 90.0, &["Neuer", "Absatz", "ohne", "viel", "Zei-"]),
            (0.0, 120.0, &["len", "und", "noch", "ein", "E-"]),
            (0.0, 150.0, &["Mail", "am", "Ende."]),
        ]);
        assert_eq!(
            m.selected_text(&Selection::All),
            "Das ist ein langer Satz der weiter geht und noch endet hier.\n\
             Neuer Absatz ohne viel Zeilen und noch ein E-Mail am Ende."
        );
    }

    #[test]
    fn space_indent_and_bullets_start_paragraphs() {
        let m = page(&[
            (0.0, 0.0, &["Erster", "Absatz", "geht", "bis", "zum"]),
            (0.0, 30.0, &["Rand", "und", "weiter", "bis", "hier"]),
            (0.0, 60.0, &["und", "endet."]),
            // More space above than between the other lines.
            (0.0, 110.0, &["Zweiter", "Absatz", "auch", "bis", "zum"]),
            (0.0, 140.0, &["Rand", "und", "noch", "ein", "Stück"]),
            // Indented first line.
            (30.0, 170.0, &["Eingerückt", "beginnt", "hier", "ein", "Satz"]),
            (0.0, 200.0, &["der", "weiter", "läuft", "bis", "hier"]),
            (0.0, 230.0, &["•", "Punkt", "eins", "geht", "bis"]),
            (0.0, 260.0, &["-", "Punkt", "zwei"]),
        ]);
        assert_eq!(
            m.selected_text(&Selection::All),
            "Erster Absatz geht bis zum Rand und weiter bis hier und endet.\n\
             Zweiter Absatz auch bis zum Rand und noch ein Stück\n\
             Eingerückt beginnt hier ein Satz der weiter läuft bis hier\n\
             • Punkt eins geht bis\n\
             - Punkt zwei"
        );
    }

    #[test]
    fn code_and_menus_keep_their_lines() {
        // Only one of five lines reaches the right edge: not prose.
        let code = page(&[
            (0.0, 0.0, &["fn", "main()", "{"]),
            (40.0, 24.0, &["let", "x", "=", "compute(a,", "b);"]),
            (40.0, 48.0, &["print(x);"]),
            (40.0, 72.0, &["x", "+", "1"]),
            (0.0, 96.0, &["}"]),
        ]);
        assert_eq!(
            code.selected_text(&Selection::All),
            "fn main() {\nlet x = compute(a, b);\nprint(x);\nx + 1\n}"
        );
        let menu = page(&[(0.0, 0.0, &["Datei"]), (0.0, 26.0, &["Bearbeiten", "Ansicht"])]);
        assert_eq!(menu.selected_text(&Selection::All), "Datei\nBearbeiten Ansicht");
        // Loosely spaced items with one slightly tighter gap stay items too.
        let nav = page(&[
            (0.0, 0.0, &["Netzwerk", "und", "Internet"]),
            (0.0, 30.0, &["Personalisierung"]),
            (0.0, 64.0, &["Apps"]),
            (0.0, 98.0, &["Konten"]),
            (0.0, 132.0, &["Zeit", "und", "Sprache"]),
            (0.0, 166.0, &["Spielen"]),
        ]);
        assert_eq!(
            nav.selected_text(&Selection::All),
            "Netzwerk und Internet\nPersonalisierung\nApps\nKonten\nZeit und Sprache\nSpielen"
        );
        // A paragraph right above a code box: judged apart from the code.
        let mixed = page(&[
            (0.0, 0.0, &["Der", "Absatz", "geht", "bis", "zum"]),
            (0.0, 24.0, &["Rand", "und", "weiter", "bis", "hier"]),
            (0.0, 48.0, &["und", "endet."]),
            (20.0, 82.0, &["let", "a;"]),
            (20.0, 106.0, &["let", "b;"]),
            (20.0, 130.0, &["x();"]),
            (20.0, 154.0, &["y();"]),
            (20.0, 178.0, &["z();"]),
        ]);
        assert_eq!(
            mixed.selected_text(&Selection::All),
            "Der Absatz geht bis zum Rand und weiter bis hier und endet.\nlet a;\nlet b;\nx();\ny();\nz();"
        );
        // A heading over a subheading is no paragraph, long as it may be.
        let heads = page(&[
            (0.0, 0.0, &["Tipps", "für", "den", "Umzug", "in", "eine", "Wohnung"]),
            (0.0, 24.0, &["Übersicht", "der", "Änderungen"]),
        ]);
        assert_eq!(
            heads.selected_text(&Selection::All),
            "Tipps für den Umzug in eine Wohnung\nÜbersicht der Änderungen"
        );
        // A link set below a paragraph stays on its own line.
        let link = page(&[
            (0.0, 0.0, &["Alles", "Weitere", "steht", "im", "Netz"]),
            (0.0, 24.0, &["unter", "dieser", "Adresse", "zum", "Lesen:"]),
            (0.0, 48.0, &["https://beispiel.de/seite"]),
        ]);
        assert_eq!(
            link.selected_text(&Selection::All),
            "Alles Weitere steht im Netz unter dieser Adresse zum Lesen:\nhttps://beispiel.de/seite"
        );
        // Two lines alone are too few to count; the comment gives the code away.
        let comment = page(&[(0.0, 0.0, &["//", "Ergebnis", "zurückgeben"]), (0.0, 24.0, &["Ok(())"])]);
        assert_eq!(comment.selected_text(&Selection::All), "// Ergebnis zurückgeben\nOk(())");
    }

    #[test]
    fn hyphens_join_only_split_words() {
        let joined = |a: &str, b: &str| {
            let mut s = a.to_string();
            join_wrapped(&mut s, b);
            s + b
        };
        assert_eq!(joined("Zei-", "len"), "Zeilen");
        assert_eq!(joined("E-", "Mail"), "E-Mail");
        assert_eq!(joined("Covid-", "19"), "Covid-19");
        assert_eq!(joined("Mess-", "und"), "Mess- und");
        assert_eq!(joined("Ende", "neu"), "Ende neu");
        assert_eq!(joined("5 -", "3"), "5 - 3");
        assert!(starts_item("1.") && starts_item("(2)") && starts_item("a)") && starts_item("•"));
        assert!(!starts_item("z.") && !starts_item("2026.") && !starts_item("Punkt"));
    }

    fn rotate(q: Quad, angle: f32) -> Quad {
        let (c, s) = (angle.cos(), angle.sin());
        q.map(|p| Point::new(p.x * c - p.y * s, p.x * s + p.y * c))
    }

    #[test]
    fn slanted_text_is_read_and_highlighted_along_its_lines() {
        // A paragraph turned by 5 degrees: the upright boxes of neighbouring
        // lines overlap, so a reading order on them would scramble the lines.
        let a = 5f32.to_radians();
        let mut lines: Vec<LineResult> = [
            (0.0, &["Schiefer", "Text", "geht", "bis", "zum"][..]),
            (30.0, &["Rand", "und", "weiter", "bis", "hier"][..]),
            (60.0, &["fertig."][..]),
        ]
        .iter()
        .enumerate()
        .map(|(i, (y, w))| line(i, 100.0, 100.0 + y, w))
        .collect();
        for l in &mut lines {
            let t = l.line.as_mut().unwrap();
            t.quad = rotate(t.quad, a);
            for w in &mut t.words {
                w.quad = rotate(w.quad, a);
            }
        }
        let mut m = TextModel::new(&boxes(&lines));
        m.apply(&lines);
        assert_eq!(
            m.selected_text(&Selection::All),
            "Schiefer Text geht bis zum Rand und weiter bis hier fertig."
        );
        // The middle of the second line's first word hits that word.
        let w = m.word(Pos::new(1, 0)).unwrap().shape;
        assert_eq!(m.word_at(w.cx, w.cy), Some(Pos::new(1, 0)));
        // One highlight per line, along the text.
        let runs = m.selected_runs(&Selection::All);
        assert_eq!(runs.len(), 3);
        assert!(!runs[0].is_straight());
        assert!((runs[0].uy - a.sin()).abs() < 1e-3, "{:?}", runs[0]);
        assert!((runs[0].hw - 120.0).abs() < 0.5 && (runs[0].hh - 10.0).abs() < 0.5);
    }

    #[test]
    fn a_short_heading_reads_before_the_slanted_line_below_it() {
        // Turned by -3 degrees (rising to the right), as on a scanned page:
        // the long line's centre, 1200 px to the right, lies as high as the
        // heading's, and the heading starts a little further right.
        let a = (-3f32).to_radians();
        let mut long = vec!["Eine"];
        long.extend(std::iter::repeat_n("Wort", 23));
        let mut lines = vec![
            line(0, 20.0, 0.0, &["Kurze", "Zeile"]),
            line(1, 0.0, 28.0, &long),
            line(2, 0.0, 56.0, &["Noch", "eine", "Zeile"]),
        ];
        for l in &mut lines {
            let t = l.line.as_mut().unwrap();
            t.quad = rotate(t.quad, a);
            for w in &mut t.words {
                w.quad = rotate(w.quad, a);
            }
        }
        let mut m = TextModel::new(&boxes(&lines));
        m.apply(&lines);
        assert_eq!(m.words(0)[0].text, "Kurze");
        assert_eq!(m.words(1)[0].text, "Eine");
        assert_eq!(m.words(2)[0].text, "Noch");
    }

    #[test]
    fn oriented_boxes_of_straight_quads_are_their_bounds() {
        let o = Oriented::of_quad(&quad(10.0, 5.0, 50.0, 15.0));
        assert!(o.is_straight());
        assert_eq!(o.bounds(), Bounds::new(10.0, 5.0, 50.0, 15.0));
        assert_eq!(upright(&[o]), vec![o.bounds()]);
        let joined = o.join(&Oriented::of_quad(&quad(60.0, 5.0, 90.0, 15.0)));
        assert_eq!(joined.bounds(), Bounds::new(10.0, 5.0, 90.0, 15.0));
        // A hair off straight (0.1 degrees) still counts as straight.
        assert!(Oriented::of_quad(&rotate(quad(10.0, 5.0, 50.0, 15.0), 0.0017)).is_straight());
    }
}
