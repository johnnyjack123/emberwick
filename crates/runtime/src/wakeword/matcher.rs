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
pub struct Template {
    pub frames: Vec<[f32; DIM]>,
    /// The frame whose chunk ends where the speech of the recording ends; the frames
    /// after it describe the moment after the phrase (see `enroll`).
    pub end: usize,
}

/// Frames after the end of speech in a template whose end is not known: enrollment
/// keeps 0.3 s after it, and the frame three chunks before the last ends 0–60 ms after
/// the speech.
const TAIL_FRAMES: usize = 3;

impl Template {
    pub fn new(frames: Vec<[f32; DIM]>, end: Option<usize>) -> Self {
        let last = frames.len().saturating_sub(1);
        let end = end
            .unwrap_or_else(|| frames.len().saturating_sub(TAIL_FRAMES + 1))
            .min(last);
        Self { frames, end }
    }
}

#[derive(Clone, Copy)]
struct Cell {
    cost: f32,
    len: u32,
    /// Stream frame where the path started.
    start: u64,
    /// Stream frame the path matched with the template's end of speech.
    end: u64,
}

const EMPTY: Cell = Cell {
    cost: f32::INFINITY,
    len: 0,
    start: 0,
    end: 0,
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
        let n = template.frames.len();
        Self {
            template,
            prev: vec![EMPTY; n],
            cur: vec![EMPTY; n],
        }
    }

    fn reset(&mut self) {
        self.prev.fill(EMPTY);
    }

    /// The best path ending at this frame: its mean cost, the frame it started at and
    /// the frame it matched with the template's end of speech.
    fn push(&mut self, frame: u64, y: &[f32; DIM]) -> Option<(f32, u64, u64)> {
        let l = self.template.frames.len();
        if l == 0 {
            return None;
        }
        let mark = self.template.end;
        for j in 0..l {
            let c = 1.0 - dot(y, &self.template.frames[j]);
            let mut cell = if j == 0 {
                Cell {
                    cost: c,
                    len: 1,
                    start: frame,
                    end: 0,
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
                        end: best.end,
                    }
                }
            };
            // A path that stays on the end frame keeps moving its mark to the latest
            // stream frame: the speech ends with the last frame that still matches it.
            if j == mark && cell.len > 0 {
                cell.end = frame;
            }
            self.cur[j] = cell;
        }
        std::mem::swap(&mut self.prev, &mut self.cur);
        let last = self.prev[l - 1];
        (last.len > 0).then(|| (last.cost / last.len as f32, last.start, last.end))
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
    /// Stream frame where that path says the phrase was over.
    pub end: u64,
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
            if let Some((cost, start, end)) = t.push(frame, y) {
                let confidence = 1.0 - cost;
                if best.is_none_or(|b| confidence > b.confidence) {
                    best = Some(Score {
                        confidence,
                        start,
                        end,
                    });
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
                scores.push(best_in(std::slice::from_ref(t), other));
            }
            if scores.is_empty() {
                1.0
            } else {
                scores.iter().sum::<f32>() / scores.len() as f32
            }
        })
        .collect()
}

/// The best confidence the detector of `templates` reaches anywhere in `take`.
fn best_in(templates: &[Template], take: &Template) -> f32 {
    let mut m = Matcher::new(templates);
    take.frames
        .iter()
        .enumerate()
        .filter_map(|(k, y)| m.push(k as u64, y))
        .map(|s| s.confidence)
        .fold(f32::NEG_INFINITY, f32::max)
}

/// How much two phrases sound alike, on the scale of a detection's confidence: how
/// well the detector of one matches the recordings of the other, averaged over the
/// recordings, in the direction where that is higher. Each phrase is listened for on
/// its own, so a phrase close to another may wake the programs of both.
pub fn similarity(a: &[Template], b: &[Template]) -> f32 {
    let one_way = |from: &[Template], to: &[Template]| {
        if from.is_empty() || to.is_empty() {
            return 0.0;
        }
        from.iter().map(|t| best_in(to, t).max(0.0)).sum::<f32>() / from.len() as f32
    };
    one_way(a, b).max(one_way(b, a))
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
        let t = Template::new((0..10).map(unit).collect(), None);
        let mut m = Matcher::new(&[t]);
        let mut best = Score {
            confidence: f32::NEG_INFINITY,
            start: 0,
            end: 0,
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
        let mut m2 = Matcher::new(&[Template::new((0..10).map(unit).collect(), None)]);
        let worst = (30..50)
            .filter_map(|k| m2.push(k as u64, &unit(k)))
            .map(|s| s.confidence)
            .fold(f32::NEG_INFINITY, f32::max);
        assert!(worst < 0.2, "{worst}");
    }

    #[test]
    fn a_reset_breaks_paths() {
        let t = Template::new((0..4).map(unit).collect(), None);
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
        let a = Template::new((0..8).map(unit).collect(), None);
        let b = Template::new((0..8).map(unit).collect(), None);
        let odd = Template::new((40..48).map(unit).collect(), None);
        let g = agreement(&[a, b, odd]);
        assert!(g[0] > g[2] && g[1] > g[2], "{g:?}");
    }

    #[test]
    fn the_path_marks_where_the_phrase_ends_in_the_stream() {
        // Twelve frames, speech ends at frame 8; three frames of what came after.
        let t = Template::new((0..12).map(unit).collect(), Some(8));
        let mut m = Matcher::new(&[t]);
        // Noise, the phrase a little slower (frames 7 and 8 twice), then straight on
        // into other words.
        let mut stream: Vec<[f32; DIM]> = (50..55).map(unit).collect();
        for i in 0..12 {
            stream.push(unit(i));
            if i == 7 || i == 8 {
                stream.push(unit(i));
            }
        }
        stream.extend((60..66).map(unit));
        let mut best: Option<Score> = None;
        for (k, y) in stream.iter().enumerate() {
            if let Some(s) = m.push(k as u64, y)
                && best.is_none_or(|b| s.confidence > b.confidence)
            {
                best = Some(s);
            }
        }
        let best = best.unwrap();
        assert!(best.confidence > 0.99, "{best:?}");
        // Template frame 8 is the 9th and 10th frame of the phrase in the stream.
        assert_eq!(best.end, 5 + 10, "{best:?}");
        // Without a known end, the frame three before the last one.
        assert_eq!(Template::new((0..12).map(unit).collect(), None).end, 8);
        assert_eq!(Template::new((0..2).map(unit).collect(), None).end, 0);
        assert_eq!(Template::new((0..5).map(unit).collect(), Some(9)).end, 4);
    }

    #[test]
    fn phrases_that_share_most_frames_are_similar() {
        let phrase = |frames: &[usize]| {
            (0..3)
                .map(|_| Template::new(frames.iter().copied().map(unit).collect(), None))
                .collect::<Vec<_>>()
        };
        let a = phrase(&[0, 1, 2, 3, 4, 5, 6, 7, 8, 9]);
        // The same start, a different end ("Hey Jarvis" and "Hey Travis").
        let close = phrase(&[0, 1, 2, 3, 4, 5, 6, 7, 30, 31]);
        let other = phrase(&[40, 41, 42, 43, 44, 45, 46, 47, 48, 49]);
        let (s_same, s_close, s_other) =
            (similarity(&a, &a), similarity(&a, &close), similarity(&a, &other));
        assert!(s_same > 0.99, "{s_same}");
        assert!(s_close > 0.6 && s_close < s_same, "{s_close}");
        assert!(s_other < 0.1, "{s_other}");
        // Symmetric, and nothing to compare with is nothing alike.
        assert!((similarity(&close, &a) - s_close).abs() < 1e-6);
        assert_eq!(similarity(&a, &[]), 0.0);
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
