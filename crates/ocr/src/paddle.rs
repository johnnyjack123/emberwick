//! PaddleOCR PP-OCRv5 (detection + recognition) on ONNX Runtime's CPU
//! execution provider.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use ort::environment::Environment;
use ort::ep;
use ort::memory::MemoryInfo;
use ort::session::builder::{GraphOptimizationLevel, PrepackedWeights};
use ort::session::{RunOptions, Session};
use ort::value::TensorRef;

use crate::cancel::CancelToken;
use crate::det::{self, DetParams};
use crate::dict::CharDict;
use crate::engine::{ImageView, LineBox, LineResult, OcrEngine};
use crate::error::OcrError;
use crate::imgops::{self, Normalize};
use crate::queue::WorkQueue;
use crate::rec::{self, Crop, RecParams};

/// Folder names of the official ONNX exports on Hugging Face
/// (`PaddlePaddle/<name>`), each holding `inference.onnx` and `inference.yml`.
pub const DET_MODEL_DIR: &str = "PP-OCRv5_mobile_det_onnx";
pub const REC_MODEL_DIR: &str = "latin_PP-OCRv5_mobile_rec_onnx";

#[derive(Clone, Debug)]
pub struct RuntimeOptions {
    /// Intra-op threads of the detector session. 8 was fastest on an idle
    /// X Elite; 12 only helps when other load shares the cores.
    pub det_threads: usize,
    /// Intra-op threads per recognizer session.
    pub rec_threads: usize,
    /// Number of recognizer sessions running batches concurrently. The rec
    /// model's small tensors stop scaling at ~4 threads per run, so several
    /// independent runs use the 12 cores far better than one run with 12
    /// threads. 3 x 4 was the most robust under load; 2 x 4 saves 15-30 MiB
    /// at equal speed on an idle machine.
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
    /// high-water mark (peak 440 instead of 249 MiB).
    PerSession,
    /// One arena registered on the environment and used by all sessions,
    /// growing by exactly what is requested. Det and rec run one after the
    /// other, so rec reuses the blocks det freed and the peak is roughly the
    /// larger of the two instead of their sum.
    Shared,
}

#[derive(Clone, Debug)]
pub struct PaddleConfig {
    /// `onnxruntime.dll` (1.32, win-arm64). Loaded from this exact path so
    /// no other copy on the DLL search path is picked up.
    pub ort_dylib: PathBuf,
    pub det_model: PathBuf,
    pub rec_model: PathBuf,
    /// `inference.yml` of the rec export, or a one-char-per-line dict file.
    pub rec_dict: PathBuf,
    pub det: DetParams,
    pub rec: RecParams,
    pub runtime: RuntimeOptions,
}

impl PaddleConfig {
    /// Recommended models and settings, with the model folders laid out as
    /// downloaded: `<models_dir>/ocr/PP-OCRv5_mobile_det_onnx/...` and
    /// `<models_dir>/ocr/latin_PP-OCRv5_mobile_rec_onnx/...`.
    pub fn from_models_dir(ort_dylib: impl Into<PathBuf>, models_dir: impl AsRef<Path>) -> Self {
        let ocr = models_dir.as_ref().join("ocr");
        let rec_dir = ocr.join(REC_MODEL_DIR);
        Self {
            ort_dylib: ort_dylib.into(),
            det_model: ocr.join(DET_MODEL_DIR).join("inference.onnx"),
            rec_model: rec_dir.join("inference.onnx"),
            rec_dict: rec_dir.join("inference.yml"),
            det: DetParams::default(),
            rec: RecParams::default(),
            runtime: RuntimeOptions::default(),
        }
    }
}

/// ORT allows exactly one environment per process lifetime, even after the
/// first one is dropped, so it is created once and kept.
static ENVIRONMENT: Mutex<Option<Environment>> = Mutex::new(None);

fn environment(dylib: &Path) -> Result<Environment, OcrError> {
    let mut slot = ENVIRONMENT.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(env) = slot.as_ref() {
        return Ok(env.clone());
    }
    let fail = |detail: String| OcrError::Runtime { path: dylib.to_path_buf(), detail };
    if !dylib.is_file() {
        return Err(fail("Datei nicht gefunden".into()));
    }
    let env = ort::init_from(dylib)
        .map_err(|e| fail(e.to_string()))?
        .with_name("cts-ocr")
        .with_telemetry(false)
        .build()
        .map_err(|e| fail(e.to_string()))?;
    *slot = Some(env.clone());
    Ok(env)
}

pub struct PaddleOcr {
    det: Session,
    rec: Vec<Session>,
    dict: CharDict,
    det_params: DetParams,
    rec_params: RecParams,
    // Fields drop in declaration order: sessions first, then the arena
    // registration, then the environment.
    arena: Option<SharedArena>,
    _env: Environment,
}

impl PaddleOcr {
    /// Loads ONNX Runtime and both models (~110-180 ms with a warm file
    /// cache). The ORT environment is created on first use and shared by
    /// every engine in the process.
    pub fn new(cfg: &PaddleConfig) -> Result<Self, OcrError> {
        Self::with_environment(environment(&cfg.ort_dylib)?, cfg)
    }

    /// Like [`new`](Self::new), but with an environment the caller already
    /// created, e.g. because another component in the same process uses ONNX
    /// Runtime too (ORT allows only one environment per process).
    pub fn with_environment(env: Environment, cfg: &PaddleConfig) -> Result<Self, OcrError> {
        let rt = &cfg.runtime;
        let mut dict = CharDict::load(&cfg.rec_dict)?;
        dict.restrict(cfg.rec.charset);
        for model in [&cfg.det_model, &cfg.rec_model] {
            if !model.is_file() {
                return Err(OcrError::Model { path: model.clone(), detail: "Datei nicht gefunden".into() });
            }
        }

        // Without the registration (another engine in this process holds it,
        // or ORT refused) sessions fall back to their own arenas: more peak
        // RAM, same results.
        let arena = if rt.arena == Arena::Shared { SharedArena::register(&env) } else { None };
        let shared_arena = arena.is_some();

        // Building a session is mostly single-threaded graph optimization and
        // weight prepacking, so sessions are built in parallel. Rec sessions
        // share MLAS's prepacked weights through one container, but only if
        // the first one has filled it: built all at once, each would prepack
        // its own copy (+20 MB). So: det in parallel with the first rec
        // session, then the remaining rec workers in parallel.
        let prepacked = PrepackedWeights::new();
        let build = |model: &Path, threads: usize, shared: Option<&PrepackedWeights>| {
            build_session(&env, rt, shared_arena, threads, model, shared)
        };
        let (det, rec) = std::thread::scope(|s| {
            let det = s.spawn(|| build(&cfg.det_model, rt.det_threads, None));
            let first = build(&cfg.rec_model, rt.rec_threads, Some(&prepacked));
            let rest: Vec<_> = (1..rt.rec_workers.max(1))
                .map(|_| s.spawn(|| build(&cfg.rec_model, rt.rec_threads, Some(&prepacked))))
                .collect();
            let join = |h: std::thread::ScopedJoinHandle<'_, Result<Session, OcrError>>| {
                h.join().unwrap_or_else(|_| {
                    Err(OcrError::Model { path: cfg.rec_model.clone(), detail: "session build panicked".into() })
                })
            };
            let mut rec = vec![first];
            rec.extend(rest.into_iter().map(join));
            (join(det), rec)
        });
        let det = det?;
        let rec = rec.into_iter().collect::<Result<Vec<_>, _>>()?;

        Ok(Self {
            det,
            rec,
            dict,
            det_params: cfg.det.clone(),
            rec_params: cfg.rec.clone(),
            arena,
            _env: env,
        })
    }

    /// Whether the sessions share one environment arena (see [`Arena`]).
    pub fn uses_shared_arena(&self) -> bool {
        self.arena.is_some()
    }
}

impl OcrEngine for PaddleOcr {
    fn detect(&mut self, img: &ImageView<'_>, cancel: &CancelToken) -> Result<Vec<LineBox>, OcrError> {
        let p = &self.det_params;
        let max_side = p.max_side_for(img.width, img.height, img.dpi_scale);
        let (w, h) = det::input_size(img.width, img.height, max_side);
        let strips = det::plan_strips(h, p.strip_height, p.strip_overlap);
        let run = abortable_run(cancel)?;
        let mut input: Vec<f32> = Vec::new();
        let mut per_strip = Vec::with_capacity(strips.len());
        for strip in &strips {
            if cancel.is_cancelled() {
                return Err(OcrError::Cancelled);
            }
            input.clear();
            input.resize(3 * w * strip.height, 0.0);
            imgops::resize_to_chw(img, w, h, strip.y0..strip.y0 + strip.height, Normalize::DET, &mut input);
            let tensor = TensorRef::from_array_view(([1usize, 3, strip.height, w], &input[..]))?;
            let outputs =
                self.det.run_with_options(ort::inputs![tensor], &*run).map_err(|e| run_error(e, cancel))?;
            let (shape, prob) = outputs[0].try_extract_tensor::<f32>()?;
            // Output is 1x1xHxW, same size as the input.
            if shape.len() != 4 || shape[2] as usize != strip.height || shape[3] as usize != w {
                return Err(OcrError::Inference(format!("unexpected det output shape {shape:?}")));
            }
            per_strip.push(det::boxes_from_prob_map(prob, w, h, strip, img.width, img.height, p));
        }
        let mut boxes: Vec<LineBox> =
            det::merge_strips(per_strip).into_iter().map(|b| LineBox { quad: b.quad, score: b.score }).collect();
        rec::sort_reading_order(&mut boxes, |b| &b.quad);
        Ok(boxes)
    }

    fn recognize(
        &mut self,
        img: &ImageView<'_>,
        boxes: &[LineBox],
        queue: &WorkQueue,
        sink: &(dyn Fn(Vec<LineResult>) + Sync),
    ) -> Result<(), OcrError> {
        let crops: Vec<Crop> = boxes.iter().map(|b| Crop::new(b.quad, &self.rec_params)).collect();
        let run = abortable_run(queue.cancel_token())?;
        let job = RecJob { img, crops: &crops, queue, dict: &self.dict, p: &self.rec_params, run_options: &run, sink };
        let results: Vec<Result<(), OcrError>> = if self.rec.len() == 1 {
            vec![job.run(&mut self.rec[0])]
        } else {
            let job = &job;
            std::thread::scope(|s| {
                let handles: Vec<_> = self.rec.iter_mut().map(|session| s.spawn(move || job.run(session))).collect();
                handles
                    .into_iter()
                    .map(|h| h.join().unwrap_or_else(|_| Err(OcrError::Inference("rec worker panicked".into()))))
                    .collect()
            })
        };
        // A real failure in any worker beats the cancellation it triggered
        // in the others.
        let mut cancelled = false;
        for r in results {
            match r {
                Ok(()) => {}
                Err(OcrError::Cancelled) => cancelled = true,
                Err(e) => return Err(e),
            }
        }
        if cancelled || queue.is_cancelled() { Err(OcrError::Cancelled) } else { Ok(()) }
    }
}

/// Shared, read-only description of the recognition work; every worker pulls
/// batches from `queue` until none are left.
struct RecJob<'a> {
    img: &'a ImageView<'a>,
    /// Indexed like the detected boxes.
    crops: &'a [Crop],
    queue: &'a WorkQueue,
    dict: &'a CharDict,
    p: &'a RecParams,
    run_options: &'a RunOptions,
    sink: &'a (dyn Fn(Vec<LineResult>) + Sync),
}

impl RecJob<'_> {
    fn run(&self, session: &mut Session) -> Result<(), OcrError> {
        let r = self.run_batches(session);
        if r.is_err() {
            // Do not let the other workers drain the queue for nothing.
            self.queue.stop();
        }
        r
    }

    fn run_batches(&self, session: &mut Session) -> Result<(), OcrError> {
        let p = self.p;
        let slot_width = |i: usize| rec::batch_width(self.crops[i].dst_w, p);
        // Batch tensors are padded to their widest crop; the width budget
        // bounds activation memory independent of line length.
        let mut fits = |batch: &[usize], candidate: usize| {
            let width = batch.iter().map(|&i| slot_width(i)).max().unwrap_or(0).max(slot_width(candidate));
            batch.len() < p.max_batch && (batch.len() + 1) * width <= p.batch_width_budget
        };
        let mut input: Vec<f32> = Vec::new();
        while let Some(batch) = self.queue.take_batch(&mut fits) {
            let n = batch.len();
            let width = batch.iter().map(|&i| slot_width(i)).max().unwrap_or(p.min_width);
            let item = 3 * p.height * width;
            input.clear();
            // Zero after normalization is mid-gray, which is what PaddleOCR
            // pads with.
            input.resize(n * item, 0.0);
            for (k, &i) in batch.iter().enumerate() {
                let crop = &self.crops[i];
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

            let cancel = self.queue.cancel_token();
            let tensor = TensorRef::from_array_view(([n, 3, p.height, width], &input[..]))?;
            let outputs = session.run_with_options(ort::inputs![tensor], self.run_options).map_err(|e| run_error(e, cancel))?;
            let (shape, probs) = outputs[0].try_extract_tensor::<f32>()?;
            if shape.len() != 3 || shape[0] as usize != n {
                return Err(OcrError::Inference(format!("unexpected rec output shape {shape:?}")));
            }
            let (steps, classes) = (shape[1] as usize, shape[2] as usize);
            if classes != self.dict.num_classes() {
                return Err(OcrError::Inference(format!(
                    "rec model has {classes} classes but the dictionary yields {}",
                    self.dict.num_classes()
                )));
            }
            let results = batch
                .iter()
                .enumerate()
                .map(|(k, &i)| {
                    let item_probs = &probs[k * steps * classes..(k + 1) * steps * classes];
                    let line = rec::decode_line(item_probs, steps, classes, width, &self.crops[i], self.dict, p);
                    let is_text = !line.text.is_empty() && line.confidence >= p.min_confidence;
                    LineResult { index: i, line: is_text.then_some(line) }
                })
                .collect();
            (self.sink)(results);
        }
        if self.queue.is_cancelled() { Err(OcrError::Cancelled) } else { Ok(()) }
    }
}

/// Run options whose terminate flag follows `cancel`, so a cancel aborts an
/// inference that is already running instead of waiting for it.
fn abortable_run(cancel: &CancelToken) -> Result<Arc<RunOptions>, OcrError> {
    let run = Arc::new(RunOptions::new()?);
    let hook = Arc::clone(&run);
    cancel.on_cancel(move || {
        let _ = hook.terminate();
    });
    Ok(run)
}

fn run_error(e: ort::Error, cancel: &CancelToken) -> OcrError {
    if cancel.is_cancelled() { OcrError::Cancelled } else { OcrError::Inference(e.to_string()) }
}

fn build_session(
    env: &Environment,
    rt: &RuntimeOptions,
    shared_arena: bool,
    threads: usize,
    model: &Path,
    prepacked: Option<&PrepackedWeights>,
) -> Result<Session, OcrError> {
    // Builder errors carry the (non-Send) builder for recovery; converting to
    // a plain `ort::Error` inside this closure drops it.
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
        if shared_arena {
            b = b.with_env_allocators()?;
        }
        b.commit_from_file(model)
    };
    build().map_err(|e| OcrError::Model { path: model.to_path_buf(), detail: e.to_string() })
}

/// Set while an engine holds the environment's shared arena; ORT accepts
/// only one registered CPU allocator per environment.
static ARENA_OWNED: AtomicBool = AtomicBool::new(false);

/// Registration of a CPU arena on the environment, used by every session
/// that opts in with `session.use_env_allocators`.
///
/// Unregistering on drop lets ORT free the arena once the last session using
/// it is gone. The environment lives until process exit and a BFC arena
/// never shrinks, so without this the OCR peak (~250 MiB) would stay
/// committed while the overlay is still open after recognition.
struct SharedArena {
    env: Environment,
    mem: MemoryInfo<'static>,
}

impl SharedArena {
    fn register(env: &Environment) -> Option<Self> {
        if ARENA_OWNED.swap(true, Ordering::SeqCst) {
            return None;
        }
        match register_arena(env) {
            Ok(mem) => Some(SharedArena { env: env.clone(), mem }),
            Err(_) => {
                ARENA_OWNED.store(false, Ordering::SeqCst);
                None
            }
        }
    }
}

impl Drop for SharedArena {
    fn drop(&mut self) {
        use ort::AsPointer;
        let api = ort::api();
        // SAFETY: env and memory info are alive; a returned status is ours
        // to release. Sessions keep their own reference to the allocator, so
        // this cannot pull memory out from under a running inference.
        unsafe {
            let status = (api.UnregisterAllocator)(self.env.ptr().cast_mut(), self.mem.ptr());
            if !status.0.is_null() {
                (api.ReleaseStatus)(status.0);
            }
        }
        ARENA_OWNED.store(false, Ordering::SeqCst);
    }
}

/// The `ort` crate has no wrapper for arena configuration on the CPU
/// provider, hence the raw C API.
fn register_arena(env: &Environment) -> Result<MemoryInfo<'static>, OcrError> {
    use ort::AsPointer;
    use ort::memory::{AllocationDevice, AllocatorType, MemoryType};

    let api = ort::api();
    // kSameAsRequested: grow by the size of the request instead of doubling.
    let keys = [c"arena_extend_strategy".as_ptr()];
    let values = [1usize];
    let mem = MemoryInfo::new(AllocationDevice::CPU, 0, AllocatorType::Arena, MemoryType::Default)?;
    let check = |status: ort::sys::OrtStatusPtr| -> Result<(), OcrError> {
        if status.0.is_null() {
            return Ok(());
        }
        // SAFETY: a non-null status is a valid OrtStatus owned by us.
        let msg = unsafe { std::ffi::CStr::from_ptr((api.GetErrorMessage)(status.0)) }.to_string_lossy().into_owned();
        unsafe { (api.ReleaseStatus)(status.0) };
        Err(OcrError::Inference(format!("shared arena: {msg}")))
    };
    let mut cfg: *mut ort::sys::OrtArenaCfg = std::ptr::null_mut();
    // SAFETY: keys/values outlive the call; `cfg` is released below and the
    // environment copies what it needs when registering the allocator.
    unsafe {
        check((api.CreateArenaCfgV2)(keys.as_ptr(), values.as_ptr(), keys.len(), &mut cfg))?;
        let registered = check((api.CreateAndRegisterAllocator)(env.ptr().cast_mut(), mem.ptr(), cfg));
        (api.ReleaseArenaCfg)(cfg);
        registered?;
    }
    Ok(mem)
}
