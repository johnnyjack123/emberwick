//! Shared, re-prioritizable list of lines waiting for recognition.

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};

use crate::cancel::CancelToken;
use crate::engine::LineBox;

/// Hands out detected lines to recognition workers, most urgent first.
///
/// Every line starts in the background tier. Each call to
/// [`prioritize`](Self::prioritize) moves lines into a new tier above all
/// earlier ones, so the user's latest selection always goes next, even while
/// workers are busy with the background. Lines already handed out are not
/// affected; a worker finishes its current batch before it picks up the new
/// priority.
///
/// Within a tier the widest lines go first (longest-processing-time-first),
/// so parallel workers finish a tier at about the same time.
#[derive(Clone)]
pub struct WorkQueue(Arc<Inner>);

struct Inner {
    state: Mutex<State>,
    wake: Condvar,
    cancel: CancelToken,
}

struct State {
    /// Sorted ascending by (rank, aspect): the most urgent line is last.
    pending: Vec<Item>,
    next_rank: u32,
    background: bool,
    stopped: bool,
}

#[derive(Clone, Copy, Debug)]
struct Item {
    index: usize,
    /// 0 = background; higher = requested later = more urgent.
    rank: u32,
    aspect: f32,
}

const BACKGROUND: u32 = 0;

impl WorkQueue {
    /// Queues every box in the background tier. With `background` false,
    /// background lines are held back until [`set_background`] turns it on
    /// and only prioritized lines are handed out.
    ///
    /// [`set_background`]: Self::set_background
    pub fn new(boxes: &[LineBox], background: bool, cancel: CancelToken) -> Self {
        let mut pending: Vec<Item> =
            boxes.iter().enumerate().map(|(index, b)| Item { index, rank: BACKGROUND, aspect: b.aspect() }).collect();
        sort(&mut pending);
        let inner = Arc::new(Inner {
            state: Mutex::new(State { pending, next_rank: BACKGROUND + 1, background, stopped: false }),
            wake: Condvar::new(),
            cancel: cancel.clone(),
        });
        let weak = Arc::downgrade(&inner);
        cancel.on_cancel(move || {
            if let Some(inner) = weak.upgrade() {
                // Taking the lock orders this after any waiter's flag check,
                // so the notification cannot fall between check and wait.
                let _state = inner.lock();
                inner.wake.notify_all();
            }
        });
        WorkQueue(inner)
    }

    /// Takes the next batch: the most urgent line, then further lines of the
    /// same tier for as long as `fits(batch_so_far, candidate)` accepts them.
    /// Blocks while only held-back background lines remain. Returns `None`
    /// once nothing is left or the queue was cancelled or stopped.
    pub fn take_batch(&self, fits: &mut dyn FnMut(&[usize], usize) -> bool) -> Option<Vec<usize>> {
        let mut st = self.0.lock();
        let rank = loop {
            if st.stopped || self.0.cancel.is_cancelled() {
                return None;
            }
            let top = st.pending.last()?;
            if top.rank != BACKGROUND || st.background {
                break top.rank;
            }
            st = self.0.wake.wait(st).unwrap_or_else(PoisonError::into_inner);
        };
        let first = st.pending.pop()?.index;
        let mut batch = vec![first];
        while let Some(next) = st.pending.last() {
            if next.rank != rank || !fits(&batch, next.index) {
                break;
            }
            batch.push(next.index);
            st.pending.pop();
        }
        Some(batch)
    }

    /// Moves the still-pending lines among `indices` ahead of everything
    /// queued so far.
    pub fn prioritize(&self, indices: &[usize]) {
        if indices.is_empty() {
            return;
        }
        let mut wanted = indices.to_vec();
        wanted.sort_unstable();
        let mut st = self.0.lock();
        let rank = st.next_rank;
        st.next_rank += 1;
        let mut changed = false;
        for item in &mut st.pending {
            if wanted.binary_search(&item.index).is_ok() {
                item.rank = rank;
                changed = true;
            }
        }
        if changed {
            sort(&mut st.pending);
            self.0.wake.notify_all();
        }
    }

    /// Releases or holds back the background tier.
    pub fn set_background(&self, on: bool) {
        let mut st = self.0.lock();
        st.background = on;
        self.0.wake.notify_all();
    }

    /// Stops handing out work without cancelling the caller's token, e.g.
    /// because one worker failed and the others should not continue.
    pub fn stop(&self) {
        let mut st = self.0.lock();
        st.stopped = true;
        self.0.wake.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.cancel.is_cancelled()
    }

    /// The token the queue was created with; engines hook their own abort
    /// mechanism onto it.
    pub fn cancel_token(&self) -> &CancelToken {
        &self.0.cancel
    }

    /// Lines not yet handed out.
    pub fn pending(&self) -> usize {
        self.0.lock().pending.len()
    }
}

impl Inner {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

fn sort(items: &mut [Item]) {
    items.sort_by(|a, b| a.rank.cmp(&b.rank).then(a.aspect.total_cmp(&b.aspect)));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::Point;
    use std::time::Duration;

    /// Boxes of height 10 and the given widths, so aspect = width / 10.
    fn boxes(widths: &[f32]) -> Vec<LineBox> {
        widths
            .iter()
            .enumerate()
            .map(|(i, &w)| {
                let y = i as f32 * 20.0;
                LineBox {
                    quad: [Point::new(0.0, y), Point::new(w, y), Point::new(w, y + 10.0), Point::new(0.0, y + 10.0)],
                    score: 1.0,
                }
            })
            .collect()
    }

    fn singles(q: &WorkQueue) -> Vec<usize> {
        std::iter::from_fn(|| q.take_batch(&mut |_, _| false)).flatten().collect()
    }

    #[test]
    fn widest_first_and_priority_jumps_ahead() {
        let q = WorkQueue::new(&boxes(&[100.0, 300.0, 200.0, 50.0]), true, CancelToken::new());
        assert_eq!(q.take_batch(&mut |_, _| false), Some(vec![1]));
        q.prioritize(&[3, 0]);
        q.prioritize(&[2]);
        // Latest request first, then the earlier one (widest first), then
        // the rest of the background.
        assert_eq!(singles(&q), vec![2, 0, 3]);
    }

    #[test]
    fn batches_never_mix_tiers() {
        let q = WorkQueue::new(&boxes(&[10.0, 20.0, 30.0, 40.0]), true, CancelToken::new());
        q.prioritize(&[0, 1]);
        assert_eq!(q.take_batch(&mut |_, _| true), Some(vec![1, 0]));
        assert_eq!(q.take_batch(&mut |b, _| b.is_empty()), Some(vec![3]));
        assert_eq!(q.take_batch(&mut |_, _| true), Some(vec![2]));
        assert_eq!(q.take_batch(&mut |_, _| true), None);
    }

    #[test]
    fn held_back_background_waits_for_priority_or_cancel() {
        let cancel = CancelToken::new();
        let q = WorkQueue::new(&boxes(&[10.0, 20.0, 30.0]), false, cancel.clone());
        let worker = {
            let q = q.clone();
            std::thread::spawn(move || singles(&q))
        };
        std::thread::sleep(Duration::from_millis(50));
        q.prioritize(&[0]);
        std::thread::sleep(Duration::from_millis(50));
        cancel.cancel();
        assert_eq!(worker.join().unwrap(), vec![0], "background stays held back");
        assert_eq!(q.pending(), 2);
    }

    #[test]
    fn releasing_background_drains_everything() {
        let q = WorkQueue::new(&boxes(&[10.0, 20.0]), false, CancelToken::new());
        let worker = {
            let q = q.clone();
            std::thread::spawn(move || singles(&q))
        };
        std::thread::sleep(Duration::from_millis(30));
        q.set_background(true);
        assert_eq!(worker.join().unwrap(), vec![1, 0]);
    }
}
