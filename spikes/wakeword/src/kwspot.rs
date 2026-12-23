//! Keyword spotting on a stream of CTC log-posteriors: the typed phrase is
//! turned into a sequence of slots (each a set of acceptable tokens), and a
//! Viterbi pass finds, at every frame, the best alignment of the phrase that
//! ends there, with a free start. Instead of greedy decoding (which loses
//! everything below the top token), each frame contributes
//! `log P(slot) - log P(best token)`, so a perfect match scores 0 and every
//! frame where the model preferred something else costs its log-ratio. The
//! confidence is `exp(score / slots)`, i.e. the geometric mean of those
//! ratios per slot, in (0, 1].
//!
//! A tail of `tail` frames of blank (or a word separator) must follow the
//! phrase, so "Pilot" does not fire for "Pilo"; this costs `tail` frames of
//! latency.

#[derive(Clone, Debug)]
pub struct Slot {
    pub tokens: Vec<usize>,
    /// Weight per token (1 = the phone itself, less for similar phones).
    pub weights: Vec<f32>,
    /// May be skipped without cost (e.g. post-vocalic r, second half of a diphthong).
    pub optional: bool,
    /// Index of the word this slot belongs to (for the per-word score).
    pub word: u16,
}

#[derive(Clone, Debug)]
pub struct Variant {
    pub label: String,
    pub slots: Vec<Slot>,
}

#[derive(Clone, Debug)]
pub struct Phrase {
    pub text: String,
    pub variants: Vec<Variant>,
}

#[derive(Clone, Copy, Debug)]
pub struct SpotConfig {
    /// Frames of blank required after the phrase.
    pub tail: usize,
    /// Slot frames: 1 = relative to the best token of the frame, 0 =
    /// absolute log-probability. Relative scores are kind to flat posteriors
    /// (noise); absolute ones demand that each phone is clearly there. Blank
    /// frames are always relative, so pauses and slow speech cost nothing.
    pub alpha: f32,
    /// Most a frame between two slots may cost (an inserted phone), in nats.
    pub ins: f32,
    /// Cost of leaving out one required slot, in nats (0 = not allowed).
    pub del: f32,
    /// Every required slot must reach this posterior on at least one frame.
    pub peak_floor: f32,
    /// Confidence is the weakest word's mean instead of the phrase mean, so
    /// a missing or wrong word ("Lumo" for "Okay Lumo") is not averaged away
    /// by a perfect rest.
    pub word_min: bool,
}

/// Per-token roles for the emission terms.
pub struct Emissions {
    pub blank: usize,
    /// Tokens treated like blank (length marks, diacritics, glottal stop).
    pub ignorable: Vec<usize>,
    /// Word separator: ends the tail early.
    pub sep: Option<usize>,
}

const NEG: f32 = -1e30;

/// Viterbi cell. Besides the score, the best path carries the weakest
/// peak of its finished required slots (`pmin`) and the peak of the slot it
/// is in (`pcur`), as absolute log-probabilities: a match whose slots never
/// rise above the noise floor is a guess, however good its relative score.
#[derive(Clone, Copy)]
struct Cell {
    score: f32,
    start: u32,
    pmin: f32,
    pcur: f32,
    /// Score when the current word began, and the weakest per-slot mean of
    /// the finished words.
    wstart: f32,
    wmin: f32,
}

impl Cell {
    const NONE: Cell = Cell { score: NEG, start: 0, pmin: 0.0, pcur: NEG, wstart: 0.0, wmin: 0.0 };
    fn begin(score: f32, start: u32, peak: f32) -> Cell {
        Cell { score, start, pmin: 0.0, pcur: peak, wstart: 0.0, wmin: 0.0 }
    }
    fn add(self, e: f32) -> Cell {
        Cell { score: self.score + e, ..self }
    }
    /// Closes the current word (`word_len` required slots) at this score.
    fn close_word(self, word_len: Option<f32>) -> Cell {
        match word_len {
            Some(n) => Cell { wmin: self.wmin.min((self.score - self.wstart) / n), wstart: self.score, ..self },
            None => self,
        }
    }
    /// Leaves the current slot (required or not) and enters a new one;
    /// `word_len` is set when this also leaves a word.
    fn enter(self, leaving_required: bool, word_len: Option<f32>, e: f32, peak: f32) -> Cell {
        let pmin = if leaving_required { self.pmin.min(self.pcur) } else { self.pmin };
        let c = self.close_word(word_len);
        Cell { score: c.score + e, pmin, pcur: peak, ..c }
    }
    fn finish(self, leaving_required: bool, word_len: f32) -> Cell {
        let pmin = if leaving_required { self.pmin.min(self.pcur) } else { self.pmin };
        Cell { pmin, pcur: 0.0, ..self.close_word(Some(word_len)) }
    }
}

fn best(a: Cell, b: Cell) -> Cell {
    if b.score > a.score { b } else { a }
}

struct VarState {
    /// Emitting state per slot.
    e: Vec<Cell>,
    /// Blank after slot i (between slot i and i+1).
    b: Vec<Cell>,
    tail: Vec<Cell>,
    norm: f32,
    /// Required slots of each slot's word.
    word_len: Vec<f32>,
}

#[derive(Clone, Copy, Debug)]
pub struct Detection {
    pub conf: f32,
    /// Weakest peak posterior of the required slots.
    pub peak: f32,
    /// Frame index (in the spotter's count) where the phrase started.
    pub start: u32,
    pub variant: usize,
}

pub struct Spotter {
    pub phrase: Phrase,
    cfg: SpotConfig,
    states: Vec<VarState>,
    frame: u32,
    slot_em: Vec<Vec<f32>>,
    slot_abs: Vec<Vec<f32>>,
}

fn logsumexp(xs: impl Iterator<Item = f32>) -> f32 {
    let v: Vec<f32> = xs.collect();
    let m = v.iter().copied().fold(NEG, f32::max);
    if m <= NEG {
        return NEG;
    }
    m + v.iter().map(|x| (x - m).exp()).sum::<f32>().ln()
}

impl Spotter {
    pub fn new(phrase: Phrase, cfg: SpotConfig) -> Self {
        let states = phrase
            .variants
            .iter()
            .map(|v| {
                let n = v.slots.len();
                let required = v.slots.iter().filter(|s| !s.optional).count().max(1);
                let word_len = v.slots.iter().map(|s| v.slots.iter().filter(|x| x.word == s.word && !x.optional).count().max(1) as f32).collect();
                VarState { e: vec![Cell::NONE; n], b: vec![Cell::NONE; n], tail: vec![Cell::NONE; cfg.tail], norm: required as f32, word_len }
            })
            .collect();
        let slot_em = phrase.variants.iter().map(|v| vec![0.0; v.slots.len()]).collect();
        let slot_abs = phrase.variants.iter().map(|v| vec![0.0; v.slots.len()]).collect();
        Self { phrase, cfg, states, frame: 0, slot_em, slot_abs }
    }

    pub fn reset(&mut self) {
        for s in &mut self.states {
            s.e.iter_mut().for_each(|c| *c = Cell::NONE);
            s.b.iter_mut().for_each(|c| *c = Cell::NONE);
            s.tail.iter_mut().for_each(|c| *c = Cell::NONE);
        }
    }

    /// One frame of log-posteriors. Returns the best completed match ending
    /// at this frame, if any variant completed.
    pub fn step(&mut self, logp: &[f32], em: &Emissions) -> Option<Detection> {
        let lmax = logp.iter().copied().fold(NEG, f32::max);
        let lslot = lmax * self.cfg.alpha;
        let blank = logsumexp(std::iter::once(logp[em.blank]).chain(em.ignorable.iter().map(|&t| logp[t])));
        let sep = em.sep.map(|s| logp[s]);
        // Blank-like frames: blank, ignorable tokens or the separator.
        let eb_raw = (match sep {
            Some(s) => logsumexp([blank, s].into_iter()),
            None => blank,
        } - lmax)
            .min(0.0);
        // Between slots an inserted phone costs at most `ins`; the tail must
        // stay strict, or "Pilot" would pass for "Pilo".
        let eb = if self.cfg.ins > 0.0 { eb_raw.max(-self.cfg.ins) } else { eb_raw };
        let t = self.frame;
        self.frame += 1;
        let mut out: Option<Detection> = None;
        for (vi, (var, st)) in self.phrase.variants.iter().zip(self.states.iter_mut()).enumerate() {
            let n = var.slots.len();
            let ems = &mut self.slot_em[vi];
            let abs = &mut self.slot_abs[vi];
            for (i, slot) in var.slots.iter().enumerate() {
                abs[i] = logsumexp(slot.tokens.iter().zip(&slot.weights).map(|(&k, &w)| logp[k] + w.ln()));
                ems[i] = (abs[i] - lslot).min(0.0);
            }
            let prev_e = st.e.clone();
            let prev_b = st.b.clone();
            for i in 0..n {
                // Entry into slot i: free start, or from an earlier slot
                // (directly or via its blank), skipping optional slots. CTC
                // needs a blank between two equal tokens.
                let stay = prev_e[i];
                let mut c = Cell { pcur: stay.pcur.max(abs[i]), ..stay }.add(ems[i]);
                let mut j = i;
                let mut skipped = 0.0f32;
                let mut deleted = false;
                loop {
                    if j == 0 {
                        // The first required slot may not be deleted: a match
                        // must start with the phrase.
                        if !deleted {
                            c = best(c, Cell::begin(ems[i], t, abs[i]));
                        }
                        break;
                    }
                    let p = j - 1;
                    let req = !var.slots[p].optional;
                    let wl = (var.slots[p].word != var.slots[i].word).then_some(st.word_len[p]);
                    c = best(c, prev_b[p].enter(req, wl, ems[i] + skipped, abs[i]));
                    // Only the phone itself counts as "equal" (weight 1).
                    let same = var.slots[p].tokens.iter().zip(&var.slots[p].weights).any(|(k, &w)| w >= 1.0 && var.slots[i].tokens.iter().zip(&var.slots[i].weights).any(|(k2, &w2)| w2 >= 1.0 && k2 == k));
                    if !same || j != i {
                        c = best(c, prev_e[p].enter(req, wl, ems[i] + skipped, abs[i]));
                    }
                    if req {
                        // One required slot may be left out, at a price.
                        if self.cfg.del > 0.0 && !deleted && p > 0 {
                            deleted = true;
                            skipped -= self.cfg.del;
                            j = p;
                            continue;
                        }
                        break;
                    }
                    j = p;
                }
                st.e[i] = c;
                st.b[i] = best(prev_b[i], prev_e[i]).add(eb);
            }
            // Completion: the last required slot (and any optional ones after it).
            let mut last = Cell::NONE;
            for i in (0..n).rev() {
                let req = !var.slots[i].optional;
                last = best(last, prev_e[i].finish(req, st.word_len[i]));
                last = best(last, prev_b[i].finish(req, st.word_len[i]));
                if req {
                    break;
                }
            }
            let done = if self.cfg.tail == 0 {
                let mut c = Cell::NONE;
                for i in (0..n).rev() {
                    let req = !var.slots[i].optional;
                    c = best(c, st.e[i].finish(req, st.word_len[i]));
                    if req {
                        break;
                    }
                }
                c
            } else {
                for k in (1..self.cfg.tail).rev() {
                    st.tail[k] = st.tail[k - 1].add(eb_raw);
                }
                st.tail[0] = last.add(eb_raw);
                let mut c = st.tail[self.cfg.tail - 1];
                // A strong word separator ends the tail early.
                if let Some(s) = sep {
                    let es = (s - lmax).min(0.0);
                    if es > -0.7 {
                        for &t in &st.tail {
                            c = best(c, t);
                        }
                    }
                }
                c
            };
            if done.score > NEG / 2.0 && done.pmin.exp() >= self.cfg.peak_floor {
                let mean = done.score / st.norm;
                let conf = if self.cfg.word_min { mean.min(done.wmin) } else { mean }.exp();
                if out.is_none_or(|o| conf > o.conf) {
                    out = Some(Detection { conf, peak: done.pmin.exp(), start: done.start, variant: vi });
                }
            }
        }
        out
    }
}
