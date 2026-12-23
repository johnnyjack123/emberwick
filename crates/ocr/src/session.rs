//! Staged OCR of one frozen frame on a background thread.

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::cancel::CancelToken;
use crate::engine::{Frame, LineBox, LineResult, OcrEngine, Rect};
use crate::error::OcrError;
use crate::queue::WorkQueue;

/// Called after every event, from the session's threads. Use it to wake the
/// UI thread (e.g. `PostMessageW`); it must not block or call back into the
/// session.
pub type Waker = Box<dyn Fn() + Send + Sync>;

#[derive(Clone, Debug)]
pub struct SessionOptions {
    /// Read every detected line in the background once detection is done;
    /// requested regions still go first. When off, only requested regions
    /// are read until [`OcrSession::resume_background`] (e.g. while the user
    /// only wants to send the selection to Lens).
    pub background: bool,
}

impl Default for SessionOptions {
    fn default() -> Self {
        Self { background: true }
    }
}

/// Identifies a request made with [`OcrSession::recognize_region`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct RegionId(u64);

#[derive(Debug)]
pub enum OcrEvent {
    /// The engine is loaded.
    Ready { load: Duration },
    /// All text lines of the frame, in reading order, before they are read.
    /// [`LineResult::index`] refers to this list.
    Detected { boxes: Arc<[LineBox]>, elapsed: Duration },
    /// Lines whose recognition just finished, in no particular order.
    Lines(Vec<LineResult>),
    /// Every line of a requested region has been read (and delivered in an
    /// earlier `Lines` event).
    RegionDone(RegionId),
    /// Everything queued has been read. `elapsed` counts from detection.
    Finished { elapsed: Duration },
    /// Loading, detection or recognition failed; no further events follow.
    Failed(OcrError),
}

/// Staged OCR for the Circle to Search overlay.
///
/// [`start`](Self::start) loads the engine on a background thread right
/// away, so loading overlaps with screen capture. [`detect`](Self::detect)
/// hands over the frozen frame; line boxes arrive first, then recognized
/// lines as each batch completes. [`recognize_region`](Self::recognize_region)
/// moves the lines under a selection to the front, also before detection is
/// done. Nothing here blocks the calling thread: poll [`events`](Self::events)
/// or let the [`Waker`] nudge the UI loop.
///
/// Dropping the session cancels it. Running inferences are aborted, and the
/// engine is released on the background thread shortly after.
pub struct OcrSession {
    shared: Arc<Shared>,
    events: Receiver<OcrEvent>,
}

struct Shared {
    cancel: CancelToken,
    frame: Mutex<FrameSlot>,
    frame_ready: Condvar,
    state: Mutex<State>,
    tx: Sender<OcrEvent>,
    waker: Option<Waker>,
}

#[derive(Default)]
struct FrameSlot {
    frame: Option<Frame>,
    submitted: bool,
}

struct State {
    boxes: Option<Arc<[LineBox]>>,
    queue: Option<WorkQueue>,
    /// Per box: has its result been delivered?
    done: Vec<bool>,
    next_region: u64,
    /// Requests made before detection finished.
    deferred: Vec<(RegionId, Selection)>,
    /// Requested regions with lines still unread.
    open: Vec<(RegionId, Vec<usize>)>,
    background: bool,
}

enum Selection {
    Rect(Rect),
    Lines(Vec<usize>),
}

impl OcrSession {
    /// Starts loading the engine with `load` on a background thread.
    pub fn start<F>(load: F, options: SessionOptions, waker: Option<Waker>) -> Self
    where
        F: FnOnce() -> Result<Box<dyn OcrEngine>, OcrError> + Send + 'static,
    {
        let (tx, events) = mpsc::channel();
        let shared = Arc::new(Shared {
            cancel: CancelToken::new(),
            frame: Mutex::new(FrameSlot::default()),
            frame_ready: Condvar::new(),
            state: Mutex::new(State {
                boxes: None,
                queue: None,
                done: Vec::new(),
                next_region: 0,
                deferred: Vec::new(),
                open: Vec::new(),
                background: options.background,
            }),
            tx,
            waker,
        });
        let weak = Arc::downgrade(&shared);
        shared.cancel.on_cancel(move || {
            if let Some(shared) = weak.upgrade() {
                let _slot = shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
                shared.frame_ready.notify_all();
            }
        });
        let worker = Arc::clone(&shared);
        let spawned = std::thread::Builder::new().name("pilotlight-ocr".into()).spawn(move || run(&worker, load));
        if let Err(e) = spawned {
            shared.emit(OcrEvent::Failed(OcrError::Inference(format!("thread: {e}"))));
        }
        OcrSession { shared, events }
    }

    /// Hands over the frame to read. A session reads exactly one frame;
    /// later calls are ignored.
    pub fn detect(&self, frame: Frame) {
        let mut slot = self.shared.frame.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.submitted {
            return;
        }
        slot.submitted = true;
        slot.frame = Some(frame);
        self.shared.frame_ready.notify_all();
    }

    /// Reads the lines intersecting `rect` (image pixels) before anything
    /// requested earlier. A [`OcrEvent::RegionDone`] with the returned id
    /// follows once all of them are delivered, immediately if they already
    /// are.
    pub fn recognize_region(&self, rect: Rect) -> RegionId {
        self.request(Selection::Rect(rect))
    }

    /// Like [`recognize_region`](Self::recognize_region) for lines picked by
    /// index into [`OcrEvent::Detected`]'s boxes, e.g. those under a lasso
    /// path that the overlay hit-tested itself.
    pub fn recognize_lines(&self, indices: &[usize]) -> RegionId {
        self.request(Selection::Lines(indices.to_vec()))
    }

    /// Starts reading the remaining lines when the session was started with
    /// [`SessionOptions::background`] off.
    pub fn resume_background(&self) {
        let mut st = self.shared.lock();
        st.background = true;
        if let Some(q) = &st.queue {
            q.set_background(true);
        }
    }

    /// Stops all work. Returns at once; running inferences are aborted, and
    /// no further events are guaranteed.
    pub fn cancel(&self) {
        self.shared.cancel.cancel();
    }

    pub fn is_cancelled(&self) -> bool {
        self.shared.cancel.is_cancelled()
    }

    pub fn events(&self) -> &Receiver<OcrEvent> {
        &self.events
    }

    /// Next event if one is waiting; never blocks.
    pub fn try_recv(&self) -> Option<OcrEvent> {
        self.events.try_recv().ok()
    }

    fn request(&self, selection: Selection) -> RegionId {
        let mut st = self.shared.lock();
        let id = RegionId(st.next_region);
        st.next_region += 1;
        if st.boxes.is_some() {
            self.shared.open_region(&mut st, id, selection);
        } else {
            st.deferred.push((id, selection));
        }
        id
    }
}

impl Drop for OcrSession {
    fn drop(&mut self) {
        self.shared.cancel.cancel();
    }
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn emit(&self, event: OcrEvent) {
        // The receiver may be gone (session dropped); nothing left to tell.
        if self.tx.send(event).is_ok()
            && let Some(wake) = &self.waker
        {
            wake();
        }
    }

    fn wait_for_frame(&self) -> Option<Frame> {
        let mut slot = self.frame.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            if self.cancel.is_cancelled() {
                return None;
            }
            if let Some(frame) = slot.frame.take() {
                return Some(frame);
            }
            slot = self.frame_ready.wait(slot).unwrap_or_else(PoisonError::into_inner);
        }
    }

    /// Requires `st.boxes` to be set.
    fn open_region(&self, st: &mut State, id: RegionId, selection: Selection) {
        let Some(boxes) = st.boxes.clone() else { return };
        let lines: Vec<usize> = match selection {
            Selection::Rect(r) => {
                boxes.iter().enumerate().filter(|(_, b)| r.intersects_quad(&b.quad)).map(|(i, _)| i).collect()
            }
            Selection::Lines(v) => v.into_iter().filter(|&i| i < boxes.len()).collect(),
        };
        let outstanding: Vec<usize> = lines.into_iter().filter(|&i| !st.done[i]).collect();
        if let Some(q) = &st.queue {
            q.prioritize(&outstanding);
        }
        if outstanding.is_empty() {
            self.emit(OcrEvent::RegionDone(id));
        } else {
            st.open.push((id, outstanding));
        }
    }

    fn complete(&self, results: Vec<LineResult>) {
        let mut st = self.lock();
        for r in &results {
            if let Some(done) = st.done.get_mut(r.index) {
                *done = true;
            }
        }
        // Emitted under the lock: with several workers finishing at once,
        // a region's lines must still reach the UI before its RegionDone.
        self.emit(OcrEvent::Lines(results));
        let State { open, done, .. } = &mut *st;
        open.retain_mut(|(id, lines)| {
            lines.retain(|&i| !done[i]);
            if lines.is_empty() {
                self.emit(OcrEvent::RegionDone(*id));
                false
            } else {
                true
            }
        });
    }
}

fn run<F>(shared: &Shared, load: F)
where
    F: FnOnce() -> Result<Box<dyn OcrEngine>, OcrError>,
{
    let t = Instant::now();
    let mut engine = match load() {
        Ok(engine) => engine,
        Err(e) => return shared.emit(OcrEvent::Failed(e)),
    };
    if shared.cancel.is_cancelled() {
        return;
    }
    shared.emit(OcrEvent::Ready { load: t.elapsed() });

    let Some(frame) = shared.wait_for_frame() else { return };
    let view = frame.view();
    let t = Instant::now();
    let boxes: Arc<[LineBox]> = match engine.detect(&view, &shared.cancel) {
        Ok(boxes) => boxes.into(),
        Err(OcrError::Cancelled) => return,
        Err(e) => return shared.emit(OcrEvent::Failed(e)),
    };

    let queue = {
        let mut st = shared.lock();
        let queue = WorkQueue::new(&boxes, st.background, shared.cancel.clone());
        st.queue = Some(queue.clone());
        st.done = vec![false; boxes.len()];
        st.boxes = Some(Arc::clone(&boxes));
        shared.emit(OcrEvent::Detected { boxes: Arc::clone(&boxes), elapsed: t.elapsed() });
        for (id, selection) in std::mem::take(&mut st.deferred) {
            shared.open_region(&mut st, id, selection);
        }
        queue
    };

    let sink = |results: Vec<LineResult>| shared.complete(results);
    match engine.recognize(&view, &boxes, &queue, &sink) {
        Ok(()) => shared.emit(OcrEvent::Finished { elapsed: t.elapsed() }),
        Err(OcrError::Cancelled) => {}
        Err(e) => shared.emit(OcrEvent::Failed(e)),
    }
    // Free the engine (sessions and arena) now rather than when the
    // overlay closes; the user may keep selecting text for a while.
    drop(engine);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::{ImageView, PixelFormat, Point, TextLine};
    use std::sync::atomic::{AtomicUsize, Ordering};

    /// Fake engine: a column of `n` lines, each 10 px high, 20 px apart.
    /// Recognition takes one line per batch and sleeps `per_line` to make
    /// ordering observable.
    struct Fake {
        n: usize,
        per_line: Duration,
        order: Arc<Mutex<Vec<usize>>>,
        drops: Arc<AtomicUsize>,
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.drops.fetch_add(1, Ordering::SeqCst);
        }
    }

    impl OcrEngine for Fake {
        fn detect(&mut self, _: &ImageView<'_>, _: &CancelToken) -> Result<Vec<LineBox>, OcrError> {
            Ok((0..self.n)
                .map(|i| {
                    let y = i as f32 * 20.0;
                    LineBox {
                        quad: [Point::new(0.0, y), Point::new(100.0, y), Point::new(100.0, y + 10.0), Point::new(0.0, y + 10.0)],
                        score: 1.0,
                    }
                })
                .collect())
        }

        fn recognize(
            &mut self,
            _: &ImageView<'_>,
            boxes: &[LineBox],
            queue: &WorkQueue,
            sink: &(dyn Fn(Vec<LineResult>) + Sync),
        ) -> Result<(), OcrError> {
            while let Some(batch) = queue.take_batch(&mut |_, _| false) {
                std::thread::sleep(self.per_line);
                self.order.lock().unwrap().extend(&batch);
                sink(batch
                    .iter()
                    .map(|&i| LineResult {
                        index: i,
                        line: Some(TextLine {
                            text: format!("Zeile {i}"),
                            confidence: 1.0,
                            quad: boxes[i].quad,
                            words: Vec::new(),
                        }),
                    })
                    .collect());
            }
            if queue.is_cancelled() { Err(OcrError::Cancelled) } else { Ok(()) }
        }
    }

    fn frame() -> Frame {
        Frame::new(Arc::new(vec![0u8; 4 * 4 * 4]), 4, 4, 16, PixelFormat::Bgra8).unwrap()
    }

    fn start(n: usize, per_line: Duration, options: SessionOptions) -> (OcrSession, Arc<Mutex<Vec<usize>>>, Arc<AtomicUsize>) {
        let order = Arc::new(Mutex::new(Vec::new()));
        let drops = Arc::new(AtomicUsize::new(0));
        let engine = Fake { n, per_line, order: order.clone(), drops: drops.clone() };
        let session = OcrSession::start(move || Ok(Box::new(engine) as Box<dyn OcrEngine>), options, None);
        (session, order, drops)
    }

    fn next(s: &OcrSession) -> OcrEvent {
        s.events().recv_timeout(Duration::from_secs(5)).expect("event")
    }

    #[test]
    fn early_region_is_read_first_and_reported_after_its_lines() {
        let (s, order, drops) = start(6, Duration::from_millis(5), SessionOptions::default());
        // Requested before the frame is even handed over: lines 3 and 4
        // (y 60..70 and 80..90).
        let region = s.recognize_region(Rect::new(10.0, 65.0, 5.0, 20.0));
        s.detect(frame());
        assert!(matches!(next(&s), OcrEvent::Ready { .. }));
        match next(&s) {
            OcrEvent::Detected { boxes, .. } => assert_eq!(boxes.len(), 6),
            e => panic!("{e:?}"),
        }
        let mut delivered = Vec::new();
        let mut region_done_after = None;
        loop {
            match next(&s) {
                OcrEvent::Lines(lines) => delivered.extend(lines.iter().map(|l| l.index)),
                OcrEvent::RegionDone(id) => {
                    assert_eq!(id, region);
                    region_done_after = Some(delivered.clone());
                }
                OcrEvent::Finished { .. } => break,
                e => panic!("{e:?}"),
            }
        }
        let first_two = order.lock().unwrap()[..2].to_vec();
        assert!(first_two.contains(&3) && first_two.contains(&4), "region first: {:?}", order.lock().unwrap());
        let before = region_done_after.expect("RegionDone");
        assert!(before.contains(&3) && before.contains(&4));
        delivered.sort_unstable();
        assert_eq!(delivered, vec![0, 1, 2, 3, 4, 5]);
        // Engine is released as soon as everything is read.
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn region_of_finished_lines_is_done_immediately() {
        let (s, _, _) = start(2, Duration::ZERO, SessionOptions::default());
        s.detect(frame());
        while !matches!(next(&s), OcrEvent::Finished { .. }) {}
        let id = s.recognize_lines(&[0, 1, 99]);
        assert!(matches!(next(&s), OcrEvent::RegionDone(got) if got == id));
    }

    #[test]
    fn without_background_only_requested_lines_are_read() {
        let (s, order, _) = start(5, Duration::ZERO, SessionOptions { background: false });
        s.detect(frame());
        while !matches!(next(&s), OcrEvent::Detected { .. }) {}
        let id = s.recognize_lines(&[2]);
        loop {
            if let OcrEvent::RegionDone(got) = next(&s) {
                assert_eq!(got, id);
                break;
            }
        }
        std::thread::sleep(Duration::from_millis(30));
        assert_eq!(*order.lock().unwrap(), vec![2]);
        s.resume_background();
        while !matches!(next(&s), OcrEvent::Finished { .. }) {}
        assert_eq!(order.lock().unwrap().len(), 5);
    }

    #[test]
    fn cancel_stops_work_and_releases_engine() {
        let (s, order, drops) = start(50, Duration::from_millis(10), SessionOptions::default());
        s.detect(frame());
        while !matches!(next(&s), OcrEvent::Detected { .. }) {}
        s.cancel();
        std::thread::sleep(Duration::from_millis(100));
        assert!(order.lock().unwrap().len() < 10, "stopped early");
        assert_eq!(drops.load(Ordering::SeqCst), 1);
        // Drained events end without Finished or Failed.
        while let Some(e) = s.try_recv() {
            assert!(matches!(e, OcrEvent::Lines(_) | OcrEvent::RegionDone(_)), "{e:?}");
        }
    }

    #[test]
    fn cancel_while_waiting_for_frame() {
        let (s, _, drops) = start(1, Duration::ZERO, SessionOptions::default());
        assert!(matches!(next(&s), OcrEvent::Ready { .. }));
        drop(s);
        std::thread::sleep(Duration::from_millis(50));
        assert_eq!(drops.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn load_failure_is_reported() {
        let s = OcrSession::start(
            || Err(OcrError::Model { path: "x.onnx".into(), detail: "Datei nicht gefunden".into() }),
            SessionOptions::default(),
            None,
        );
        match next(&s) {
            OcrEvent::Failed(e) => assert!(e.to_string().contains("OCR-Modell")),
            e => panic!("{e:?}"),
        }
    }
}
