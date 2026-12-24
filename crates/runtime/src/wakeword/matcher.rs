//! Query by example: the live embeddings are compared with the user's recordings
//! of the wake word by subsequence DTW on cosine distance, the way Snips' personal
//! wake word and Rhasspy Raven work (measured in `spikes/wakeword/RESULTS.md`).

use super::features::DIM;
use super::mean::MEAN;

/// The raw embeddings all point roughly the same way, so plain cosines are high for
/// any two frames; shifting by the mean of a speech corpus spreads them out.
pub fn normalize(raw: &[f32; DIM]) -> [f32; DIM] {
    let mut v = [0f32; DIM];
    for (o, (r, m)) in v.iter_mut().zip(raw.iter().zip(MEAN.iter())) {
        *o = r - m;
    }
    let norm = v.iter().map(|x| x * x).sum::<f32>().sqrt().max(1e-6);
    v.iter_mut().for_each(|x| *x /= norm);
    v
}

fn dot(a: &[f32; DIM], b: &[f32; DIM]) -> f32 {
    a.iter().zip(b).map(|(x, y)| x * y).sum()
}

/// One recording: normalised embeddings, ~15–20 for a short phrase.
#[derive(Clone, Debug)]
pub struct Template(pub Vec<[f32; DIM]>);

#[derive(Clone, Copy)]
struct Cell {
    cost: f32,
    len: u32,
    /// Stream frame where the path started.
    start: u64,
}

const EMPTY: Cell = Cell {
    cost: f32::INFINITY,
    len: 0,
    start: 0,
};

impl Cell {
    fn mean_with(&self, c: f32) -> f32 {
        if self.len == 0 {
            f32::INFINITY
        } else {
            (self.cost + c) / (self.len + 1) as f32
        }
    }
}

/// Streaming subsequence DTW of one template: free start and end in the stream;
/// steps diagonal, stream only (template frame held) and template only; the
/// predecessor is chosen by mean cost so long and short paths compare fairly.
struct Track {
    template: Template,
    prev: Vec<Cell>,
    cur: Vec<Cell>,
}

impl Track {
    fn new(template: Template) -> Self {
        let n = template.0.len();
        Self {
            template,
            prev: vec![EMPTY; n],
            cur: vec![EMPTY; n],
        }
    }

    fn reset(&mut self) {
        self.prev.fill(EMPTY);
    }

    /// Mean cost of the best path ending at this frame, and the frame it started at.
    fn push(&mut self, frame: u64, y: &[f32; DIM]) -> Option<(f32, u64)> {
        let l = self.template.0.len();
        if l == 0 {
            return None;
        }
        for j in 0..l {
            let c = 1.0 - dot(y, &self.template.0[j]);
            self.cur[j] = if j == 0 {
                Cell {
                    cost: c,
                    len: 1,
                    start: frame,
                }
            } else {
                let options = [self.prev[j - 1], self.prev[j], self.cur[j - 1]];
                let mut best = options[0];
                for o in &options[1..] {
                    if o.mean_with(c) < best.mean_with(c) {
                        best = *o;
                    }
                }
                if best.len == 0 {
                    EMPTY
                } else {
                    Cell {
                        cost: best.cost + c,
                        len: best.len + 1,
                        start: best.start,
                    }
                }
            };
        }
        std::mem::swap(&mut self.prev, &mut self.cur);
        let end = self.prev[l - 1];
        (end.len > 0).then(|| (end.cost / end.len as f32, end.start))
    }
}

/// All recordings of one phrase.
pub struct Matcher {
    tracks: Vec<Track>,
}

/// The best match at one frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Score {
    /// 1 − mean path cost of the best recording.
    pub confidence: f32,
    /// Stream frame where that path started.
    pub start: u64,
}

impl Matcher {
    pub fn new(templates: &[Template]) -> Self {
        Self {
            tracks: templates.iter().cloned().map(Track::new).collect(),
        }
    }

    /// After a gap in the stream: no path continues across it.
    pub fn reset(&mut self) {
        self.tracks.iter_mut().for_each(Track::reset);
    }

    /// Feeds one normalised embedding (`frame` counts embeddings).
    pub fn push(&mut self, frame: u64, y: &[f32; DIM]) -> Option<Score> {
        let mut best: Option<Score> = None;
        for t in &mut self.tracks {
            if let Some((cost, start)) = t.push(frame, y) {
                let confidence = 1.0 - cost;
                if best.is_none_or(|b| confidence > b.confidence) {
                    best = Some(Score { confidence, start });
                }
            }
        }
        best
    }
}

/// How well each recording matches the others (best confidence anywhere in them):
/// a take that sounds unlike the rest was probably cut off or said differently.
pub fn agreement(templates: &[Template]) -> Vec<f32> {
    templates
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let mut scores = Vec::new();
            for (j, other) in templates.iter().enumerate() {
                if i == j {
                    continue;
                }
                let mut m = Matcher::new(std::slice::from_ref(t));
                let best = other
                    .0
                    .iter()
                    .enumerate()
                    .filter_map(|(k, y)| m.push(k as u64, y))
                    .map(|s| s.confidence)
                    .fold(f32::NEG_INFINITY, f32::max);
                scores.push(best);
            }
            if scores.is_empty() {
                1.0
            } else {
                scores.iter().sum::<f32>() / scores.len() as f32
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(i: usize) -> [f32; DIM] {
        let mut v = [0f32; DIM];
        v[i % DIM] = 1.0;
        v
    }

    #[test]
    fn a_stretched_copy_of_the_template_matches_and_reports_its_start() {
        let t = Template((0..10).map(unit).collect());
        let mut m = Matcher::new(&[t]);
        let mut best = Score {
            confidence: f32::NEG_INFINITY,
            start: 0,
        };
        // Noise, then the template at half speed (every frame twice), then noise.
        let mut stream: Vec<[f32; DIM]> = (50..60).map(unit).collect();
        for i in 0..10 {
            stream.push(unit(i));
            stream.push(unit(i));
        }
        stream.extend((60..65).map(unit));
        for (k, y) in stream.iter().enumerate() {
            if let Some(s) = m.push(k as u64, y)
                && s.confidence > best.confidence
            {
                best = s;
            }
        }
        assert!(best.confidence > 0.99, "{best:?}");
        // Template frame 0 always starts a path, so the start is its last copy.
        assert_eq!(best.start, 11);
        // Unrelated frames never come close.
        let mut m2 = Matcher::new(&[Template((0..10).map(unit).collect())]);
        let worst = (30..50)
            .filter_map(|k| m2.push(k as u64, &unit(k)))
            .map(|s| s.confidence)
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(worst < 0.2, "{worst}");
    }

    #[test]
    fn a_reset_breaks_paths() {
        let t = Template((0..4).map(unit).collect());
        let mut m = Matcher::new(&[t]);
        m.push(0, &unit(0));
        m.push(1, &unit(1));
        m.reset();
        let s = m.push(2, &unit(2)).unwrap();
        // Only the template-only path through one stream frame is left.
        assert!(s.confidence < 0.5, "{s:?}");
    }

    #[test]
    fn agreement_spots_the_odd_take() {
        let a = Template((0..8).map(unit).collect());
        let b = Template((0..8).map(unit).collect());
        let odd = Template((40..48).map(unit).collect());
        let g = agreement(&[a, b, odd]);
        assert!(g[0] > g[2] && g[1] > g[2], "{g:?}");
    }

    #[test]
    fn normalized_vectors_have_unit_length() {
        let mut raw = [0f32; DIM];
        raw.iter_mut().enumerate().for_each(|(i, v)| *v = i as f32);
        let n = normalize(&raw);
        let len: f32 = n.iter().map(|x| x * x).sum::<f32>().sqrt();
        assert!((len - 1.0).abs() < 1e-4);
    }
}
