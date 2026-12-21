//! PaddleOCR PP-OCRv5 (detection + recognition) on ONNX Runtime's CPU
//! execution provider.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use anyhow::{Context, bail};
use ort::environment::Environment;
use ort::ep;
use ort::session::Session;
use ort::session::builder::{GraphOptimizationLevel, PrepackedWeights};
use ort::value::TensorRef;

use crate::det::{self, DetBox, DetParams};
use crate::dict::CharDict;
use crate::engine::{ImageView, OcrEngine, TextLine};
use crate::imgops::{self, Normalize};
use crate::rec::{self, Crop, RecParams};

#[derive(Clone, Debug)]
pub struct RuntimeOptions {
    /// Intra-op threads of the detector session.
    pub det_threads: usize,
    /// Intra-op threads per recognizer session.
    pub rec_threads: usize,
    /// Number of recognizer sessions running batches concurrently. The rec
    /// model's small tensors stop scaling at ~4 threads per run, so on a
    /// 12-core Snapdragon several independent runs use the cores far better
    /// than one run with 12 threads.
    pub rec_workers: usize,
    /// Let idle pool threads busy-wait for work. Saves a little latency
    /// between operators but burns CPU for nothing in a one-shot OCR.
    pub spinning: bool,
    pub arena: Arena,
    /// Pre-plans buffer offsets from the first run's shapes. Only pays off for
    /// repeated runs with identical shapes, which OCR never has.
    pub mem_pattern: bool,
    pub opt_level: GraphOptimizationLevel,
}

impl Default for RuntimeOptions {
    fn default() -> Self {
        Self {
            det_threads: 8,
            rec_threads: 4,
            rec_workers: 3,
            spinning: false,
            arena: Arena::Shared,
            mem_pattern: false,
            opt_level: GraphOptimizationLevel::All,
        }
    }
}

/// Where ORT's CPU tensors come from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arena {
    /// System heap only. Lowest peak, but the recognizer's many mid-sized
    /// allocations then hit VirtualAlloc/page faults on every run, which made
    /// recognition 2-2.5x slower in our measurements.
    Off,
    /// ORT's default: one BFC arena per session that grows in powers of two
    /// and never shrinks, so det and every rec worker each keep their own
    /// high-water mark.
    PerSession,
    /// One arena registered on the environment and used by all sessions,
    /// growing by exactly what is requested. Det and rec run one after the
    /// other, so rec reuses the blocks det freed and the peak is roughly the
    /// larger of the two instead of their sum.
    Shared,
}

#[derive(Clone, Debug)]
pub struct PaddleConfig {
    pub ort_dylib: PathBuf,
    pub det_model: PathBuf,
    pub rec_model: PathBuf,
    /// `inference.yml` of the rec export, or a one-char-per-line dict file.
    pub rec_dict: PathBuf,
    pub det: DetParams,
    pub rec: RecParams,
    pub runtime: RuntimeOptions,
}

/// Breakdown of the last call, in milliseconds. Detection fields are wall
/// time; the `rec_*_sum_ms` fields are summed over all rec workers (so they
/// exceed wall time when workers run in parallel), `rec_wall_ms` is wall time.
#[derive(Clone, Debug, Default, serde::Serialize)]
pub struct Timings {
    pub det_input: (usize, usize),
    pub det_strips: usize,
    pub det_pre_ms: f64,
    pub det_infer_ms: f64,
    pub det_post_ms: f64,
    pub rec_wall_ms: f64,
    pub rec_pre_sum_ms: f64,
    pub rec_infer_sum_ms: f64,
    pub rec_post_sum_ms: f64,
    pub boxes: usize,
    pub rec_batches: usize,
    pub lines: usize,
}

impl Timings {
    pub fn det_ms(&self) -> f64 {
        self.det_pre_ms + self.det_infer_ms + self.det_post_ms
    }
    pub fn total_ms(&self) -> f64 {
        self.det_ms() + self.rec_wall_ms
    }
}

pub struct PaddleOcr {
    det: Session,
    rec: Vec<Session>,
    dict: CharDict,
    det_params: DetParams,
    rec_params: RecParams,
    pub last: Timings,
    pub load_det_ms: f64,
    pub load_rec_ms: f64,
    // Declared last so it is dropped after the sessions that use it.
    _env: Environment,
}

impl PaddleOcr {
    /// Loads ONNX Runtime and both models. ORT allows one environment per
    /// process, so create at most one engine per process (the app's OCR
    /// worker is a short-lived process anyway).
    pub fn new(cfg: &PaddleConfig) -> anyhow::Result<Self> {
        let rt = &cfg.runtime;
        let env = ort::init_from(&cfg.ort_dylib)
            .with_context(|| format!("loading {}", cfg.ort_dylib.display()))?
            .with_name("ocr")
            .with_telemetry(false)
            .build()?;
        if rt.arena == Arena::Shared {
            register_shared_arena(&env)?;
        }

        let mut dict = CharDict::load(&cfg.rec_dict)?;
        dict.restrict(cfg.rec.charset);

        // Building a session is mostly single-threaded graph optimization and
        // weight prepacking, so sessions are built in parallel. Rec sessions
        // share MLAS's prepacked weights through one container, but only if
        // the first one has filled it: built all at once, each would prepack
        // its own copy (+20 MB). So: det in parallel with the first rec
        // session, then the remaining rec workers in parallel.
        let prepacked = PrepackedWeights::new();
        let timed = |model: &Path, threads: usize, shared: Option<&PrepackedWeights>| {
            let t = Instant::now();
            build_session(&env, rt, threads, model, shared).map(|s| (s, ms_since(t)))
        };
        let (det, rec) = std::thread::scope(|s| {
            let det = s.spawn(|| timed(&cfg.det_model, rt.det_threads, None));
            let first = timed(&cfg.rec_model, rt.rec_threads, Some(&prepacked));
            let rest: Vec<_> = (1..rt.rec_workers.max(1))
                .map(|_| s.spawn(|| timed(&cfg.rec_model, rt.rec_threads, Some(&prepacked))))
                .collect();
            let join = |h: std::thread::ScopedJoinHandle<'_, _>| h.join().expect("session build panicked");
            let mut rec = vec![first];
            rec.extend(rest.into_iter().map(join));
            (join(det), rec)
        });
        let (det, load_det_ms) = det?;
        // First rec session plus the slowest of the parallel rest.
        let mut load_rec_ms = 0.0f64;
        let mut rest_ms = 0.0f64;
        let mut rec_sessions = Vec::with_capacity(rec.len());
        for (i, r) in rec.into_iter().enumerate() {
            let (session, ms) = r?;
            if i == 0 {
                load_rec_ms = ms;
            } else {
                rest_ms = rest_ms.max(ms);
            }
            rec_sessions.push(session);
        }
        load_rec_ms += rest_ms;

        Ok(Self {
            det,
            rec: rec_sessions,
            dict,
            det_params: cfg.det.clone(),
            rec_params: cfg.rec.clone(),
            last: Timings::default(),
            load_det_ms,
            load_rec_ms,
            _env: env,
        })
    }

    pub fn dict(&self) -> &CharDict {
        &self.dict
    }

    /// Detection only. Exposed separately because it is several times faster
    /// than recognition: the overlay can highlight text regions before the
    /// text itself is known.
    pub fn detect(&mut self, img: &ImageView<'_>) -> anyhow::Result<Vec<DetBox>> {
        let mut t = Timings::default();
        let boxes = self.detect_timed(img, &mut t)?;
        self.last = t;
        Ok(boxes)
    }

    fn detect_timed(&mut self, img: &ImageView<'_>, t: &mut Timings) -> anyhow::Result<Vec<DetBox>> {
        let p = &self.det_params;
        let (w, h) = det::input_size(img.width, img.height, p.max_side);
        let strips = det::plan_strips(h, p.strip_height, p.strip_overlap);
        t.det_input = (w, h);
        t.det_strips = strips.len();
        let mut input: Vec<f32> = Vec::new();
        let mut per_strip = Vec::with_capacity(strips.len());
        for strip in &strips {
            let start = Instant::now();
            input.clear();
            input.resize(3 * w * strip.height, 0.0);
            imgops::resize_to_chw(img, w, h, strip.y0..strip.y0 + strip.height, Normalize::DET, &mut input);
            t.det_pre_ms += ms_since(start);

            let start = Instant::now();
            let outputs =
                self.det.run(ort::inputs![TensorRef::from_array_view(([1usize, 3, strip.height, w], &input[..]))?])?;
            let (shape, prob) = outputs[0].try_extract_tensor::<f32>()?;
            t.det_infer_ms += ms_since(start);
            // Output is 1x1xHxW, same size as the input.
            if shape.len() != 4 || shape[2] as usize != strip.height || shape[3] as usize != w {
                bail!("unexpected det output shape {shape:?}");
            }

            let start = Instant::now();
            per_strip.push(det::boxes_from_prob_map(prob, w, h, strip, img.width, img.height, p));
            t.det_post_ms += ms_since(start);
        }
        let boxes = det::merge_strips(per_strip);
        t.boxes = boxes.len();
        Ok(boxes)
    }

    /// Recognition for boxes from [`Self::detect`]. Lets the caller go in
    /// priority order, e.g. the lines under the user's selection first and
    /// the rest of the screen afterwards. Lines come back in reading order.
    pub fn recognize_boxes(&mut self, img: &ImageView<'_>, boxes: &[DetBox]) -> anyhow::Result<Vec<TextLine>> {
        let mut t = Timings::default();
        let lines = self.recognize_boxes_timed(img, boxes, &mut t)?;
        self.last = t;
        Ok(lines)
    }

    fn recognize_boxes_timed(
        &mut self,
        img: &ImageView<'_>,
        boxes: &[DetBox],
        t: &mut Timings,
    ) -> anyhow::Result<Vec<TextLine>> {
        let mut crops: Vec<Crop> = boxes.iter().map(|b| Crop::new(b.quad, &self.rec_params)).collect();
        crops.sort_by_key(|c| c.dst_w);
        let mut lines = self.recognize_crops(img, &crops, t)?;
        let min_conf = self.rec_params.min_confidence;
        lines.retain(|l| !l.text.is_empty() && l.confidence >= min_conf);
        rec::sort_reading_order(&mut lines);
        t.lines = lines.len();
        Ok(lines)
    }

    fn recognize_crops(&mut self, img: &ImageView<'_>, crops: &[Crop], t: &mut Timings) -> anyhow::Result<Vec<TextLine>> {
        let start = Instant::now();
        let mut batches = rec::plan_batches(crops, &self.rec_params);
        // Most expensive batches first, so parallel workers finish together
        // (longest-processing-time-first scheduling).
        batches.sort_by_key(|(r, w)| std::cmp::Reverse(r.len() * w));
        t.rec_batches = batches.len();

        let next = AtomicUsize::new(0);
        let job = RecJob { img, crops, batches: &batches, next: &next, dict: &self.dict, p: &self.rec_params };
        let results: Vec<anyhow::Result<WorkerOutput>> = if self.rec.len() == 1 {
            vec![job.run(&mut self.rec[0])]
        } else {
            let job = &job;
            std::thread::scope(|s| {
                let handles: Vec<_> = self.rec.iter_mut().map(|session| s.spawn(move || job.run(session))).collect();
                handles.into_iter().map(|h| h.join().expect("rec worker panicked")).collect()
            })
        };

        let mut lines = Vec::with_capacity(crops.len());
        for r in results {
            let r = r?;
            t.rec_pre_sum_ms += r.pre_ms;
            t.rec_infer_sum_ms += r.infer_ms;
            t.rec_post_sum_ms += r.post_ms;
            lines.extend(r.lines);
        }
        t.rec_wall_ms = ms_since(start);
        Ok(lines)
    }
}

impl OcrEngine for PaddleOcr {
    fn recognize(&mut self, image: &ImageView<'_>) -> anyhow::Result<Vec<TextLine>> {
        let mut t = Timings::default();
        let boxes = self.detect_timed(image, &mut t)?;
        let lines = self.recognize_boxes_timed(image, &boxes, &mut t)?;
        self.last = t;
        Ok(lines)
    }
}

/// Shared, read-only description of the recognition work; every worker pulls
/// batch indices from `next` until none are left.
struct RecJob<'a> {
    img: &'a ImageView<'a>,
    crops: &'a [Crop],
    batches: &'a [(std::ops::Range<usize>, usize)],
    next: &'a AtomicUsize,
    dict: &'a CharDict,
    p: &'a RecParams,
}

#[derive(Default)]
struct WorkerOutput {
    lines: Vec<TextLine>,
    pre_ms: f64,
    infer_ms: f64,
    post_ms: f64,
}

impl RecJob<'_> {
    fn run(&self, session: &mut Session) -> anyhow::Result<WorkerOutput> {
        let p = self.p;
        let mut out = WorkerOutput::default();
        let mut input: Vec<f32> = Vec::new();
        loop {
            let i = self.next.fetch_add(1, Ordering::Relaxed);
            let Some((range, width)) = self.batches.get(i) else { break };
            let (n, width) = (range.len(), *width);
            let batch = &self.crops[range.clone()];

            let start = Instant::now();
            let item = 3 * p.height * width;
            input.clear();
            // Zero after normalization is mid-gray, which is what PaddleOCR
            // pads with.
            input.resize(n * item, 0.0);
            for (k, crop) in batch.iter().enumerate() {
                imgops::sample_quad_to_chw(
                    self.img,
                    &crop.map,
                    (crop.src_w, crop.src_h),
                    (crop.dst_w.min(width), p.height),
                    width,
                    Normalize::REC,
                    &mut input[k * item..(k + 1) * item],
                );
            }
            out.pre_ms += ms_since(start);

            let start = Instant::now();
            let outputs = session.run(ort::inputs![TensorRef::from_array_view(([n, 3, p.height, width], &input[..]))?])?;
            let (shape, probs) = outputs[0].try_extract_tensor::<f32>()?;
            out.infer_ms += ms_since(start);

            let start = Instant::now();
            let (steps, classes) = (shape[1] as usize, shape[2] as usize);
            if classes != self.dict.num_classes() {
                bail!("rec model has {classes} classes but the dictionary yields {}", self.dict.num_classes());
            }
            for (k, crop) in batch.iter().enumerate() {
                let item_probs = &probs[k * steps * classes..(k + 1) * steps * classes];
                out.lines.push(rec::decode_line(item_probs, steps, classes, width, crop, self.dict, p));
            }
            out.post_ms += ms_since(start);
        }
        Ok(out)
    }
}

fn build_session(
    env: &Environment,
    rt: &RuntimeOptions,
    threads: usize,
    model: &Path,
    prepacked: Option<&PrepackedWeights>,
) -> anyhow::Result<Session> {
    // Builder errors carry the (non-Send) builder for recovery; converting to
    // a plain `ort::Error` inside this closure drops it so anyhow can wrap it.
    let build = || -> ort::Result<Session> {
        let mut b = Session::builder(env)?
            .with_execution_providers([ep::CPU::default().with_arena_allocator(rt.arena != Arena::Off).build()])?
            .with_optimization_level(rt.opt_level)?
            .with_memory_pattern(rt.mem_pattern)?
            .with_intra_threads(threads)?
            .with_inter_threads(1)?
            .with_intra_op_spinning(rt.spinning)?;
        if let Some(w) = prepacked {
            b = b.with_prepacked_weights(w)?;
        }
        if rt.arena == Arena::Shared {
            b = b.with_env_allocators()?;
        }
        b.commit_from_file(model)
    };
    build().with_context(|| format!("loading {}", model.display()))
}

/// Registers a CPU arena on the environment for sessions that opt in with
/// `session.use_env_allocators`. The `ort` crate has no wrapper for arena
/// configuration on the CPU provider, hence the raw C API.
fn register_shared_arena(env: &Environment) -> anyhow::Result<()> {
    use ort::AsPointer;
    use ort::memory::{AllocationDevice, AllocatorType, MemoryInfo, MemoryType};

    let api = ort::api();
    // kSameAsRequested: grow by the size of the request instead of doubling.
    let keys = [c"arena_extend_strategy".as_ptr()];
    let values = [1usize];
    let mem = MemoryInfo::new(AllocationDevice::CPU, 0, AllocatorType::Arena, MemoryType::Default)?;
    let check = |status: ort::sys::OrtStatusPtr| -> anyhow::Result<()> {
        if status.0.is_null() {
            return Ok(());
        }
        // SAFETY: a non-null status is a valid OrtStatus owned by us.
        let msg = unsafe { std::ffi::CStr::from_ptr((api.GetErrorMessage)(status.0)) }.to_string_lossy().into_owned();
        unsafe { (api.ReleaseStatus)(status.0) };
        bail!("ORT: {msg}")
    };
    let mut cfg: *mut ort::sys::OrtArenaCfg = std::ptr::null_mut();
    // SAFETY: keys/values outlive the call; `cfg` is released below and the
    // environment copies what it needs when registering the allocator.
    unsafe {
        check((api.CreateArenaCfgV2)(keys.as_ptr(), values.as_ptr(), keys.len(), &mut cfg))?;
        let registered = check((api.CreateAndRegisterAllocator)(env.ptr().cast_mut(), mem.ptr(), cfg));
        (api.ReleaseArenaCfg)(cfg);
        registered
    }
}

fn ms_since(t: Instant) -> f64 {
    t.elapsed().as_secs_f64() * 1e3
}
