//! Power source and the quality of service for background work.
//!
//! Building an index costs minutes of CPU; it only runs on mains power. By default
//! (`runtime.index.speed = "eco"`) it runs in EcoQoS (Windows schedules the process on
//! efficiency cores at low clocks) on [`ECO_THREADS`] threads. `"fast"` asks for high QoS
//! instead and uses every core but [`FREE_CORES`]: without that request Windows treats the
//! runtime, a process without a window, as background work and keeps it on the four
//! efficiency cores of a Snapdragon X Elite (measured: 10 busy threads got 3.9 cores, with
//! high QoS 9.7). The QoS is a process setting, because ONNX Runtime creates its worker
//! threads itself, so a request somebody waits for (a search) asks for high QoS while it
//! runs.

use std::sync::{Mutex, PoisonError};

use emberwick_core::config::{Config, IndexSpeed};

use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
use windows::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
use windows::Win32::System::Threading::{
    GetCurrentProcess, GetCurrentThread, PROCESS_POWER_THROTTLING_CURRENT_VERSION,
    PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_STATE,
    ProcessPowerThrottling, SetProcessInformation, SetThreadPriority, THREAD_MODE_BACKGROUND_BEGIN,
    THREAD_MODE_BACKGROUND_END,
};

use emberwick_core::warn;

/// Intra-op threads of the indexing models when saving energy: they leave the machine
/// responsive and quiet.
pub const ECO_THREADS: usize = 2;
/// Cores fast indexing leaves to the user and the system.
pub const FREE_CORES: usize = 2;

/// Intra-op threads of the models that index notes and photos (and, since the same
/// session answers them, of the queries) with these settings.
pub fn index_threads(cfg: &Config) -> usize {
    match cfg.runtime.index.speed {
        IndexSpeed::Eco => ECO_THREADS,
        IndexSpeed::Fast => fast_cores(),
    }
}

/// Work indexing runs side by side with these settings: notes embedded at once, each
/// on its own core (the memory each needs may allow fewer, [`crate::embed::workers_for`]),
/// and photos decoded at once ([`crate::photos::decoders`]).
pub fn index_workers(cfg: &Config) -> usize {
    match cfg.runtime.index.speed {
        IndexSpeed::Eco => 1,
        IndexSpeed::Fast => fast_cores(),
    }
}

/// Whether indexing runs in EcoQoS with these settings.
pub fn index_eco(cfg: &Config) -> bool {
    cfg.runtime.index.speed == IndexSpeed::Eco
}

/// Logical processors minus [`FREE_CORES`], at least one.
pub fn fast_cores() -> usize {
    std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .saturating_sub(FREE_CORES)
        .max(1)
}

/// Physical memory not in use, in MB.
pub fn available_mb() -> usize {
    let mut status = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: plain query into a local struct whose size is set.
    if unsafe { GlobalMemoryStatusEx(&mut status) }.is_err() {
        return 0;
    }
    (status.ullAvailPhys / (1024 * 1024)) as usize
}

/// Whether the machine runs on mains power. A trait so tests can unplug it.
pub trait Power: Send + Sync {
    fn on_ac(&self) -> bool;
}

/// What Windows reports.
pub struct SystemPower;

impl Power for SystemPower {
    fn on_ac(&self) -> bool {
        let mut status = SYSTEM_POWER_STATUS::default();
        // SAFETY: plain query into a local struct.
        if unsafe { GetSystemPowerStatus(&mut status) }.is_err() {
            return true;
        }
        // 0 = battery, 1 = mains, 255 = unknown (desktops without a battery).
        status.ACLineStatus != 0
    }
}

/// `ac` or `battery`: act as if, whatever the machine says. For tests, which
/// cannot choose how the machine they run on is powered.
pub const ENV_POWER: &str = "EMBERWICK_POWER";

struct Fixed(bool);

impl Power for Fixed {
    fn on_ac(&self) -> bool {
        self.0
    }
}

/// What Windows reports, unless [`ENV_POWER`] says otherwise.
pub fn from_env() -> Box<dyn Power> {
    match std::env::var(ENV_POWER).as_deref() {
        Ok("ac") => Box::new(Fixed(true)),
        Ok("battery") => Box::new(Fixed(false)),
        _ => Box::new(SystemPower),
    }
}

/// What the process asks Windows for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Qos {
    /// Nothing: Windows decides (background work for a process without a window).
    System,
    /// EcoQoS: efficiency cores, low clocks.
    Eco,
    /// High QoS: every core, full clocks.
    High,
}

/// The process-wide QoS: high while fast indexing or a request somebody waits for runs,
/// EcoQoS while only economical indexing does, otherwise Windows decides.
#[derive(Default)]
pub struct Eco {
    state: Mutex<EcoState>,
}

#[derive(Default)]
struct EcoState {
    background: usize,
    fast: usize,
    interactive: usize,
    applied: Option<Qos>,
}

#[derive(Clone, Copy)]
enum Work {
    Background,
    Fast,
    Interactive,
}

/// Holds its kind of work as running; dropping it ends it.
pub struct EcoGuard<'a> {
    eco: &'a Eco,
    work: Work,
}

impl Eco {
    /// Economical indexing.
    pub fn background(&self) -> EcoGuard<'_> {
        self.begin(Work::Background)
    }

    /// Fast indexing.
    pub fn fast(&self) -> EcoGuard<'_> {
        self.begin(Work::Fast)
    }

    /// A request somebody waits for.
    pub fn interactive(&self) -> EcoGuard<'_> {
        self.begin(Work::Interactive)
    }

    /// What the process asks for now.
    pub fn qos(&self) -> Qos {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .applied
            .unwrap_or(Qos::System)
    }

    pub fn is_on(&self) -> bool {
        self.qos() == Qos::Eco
    }

    fn begin(&self, work: Work) -> EcoGuard<'_> {
        self.change(|s| *s.count(work) += 1);
        EcoGuard { eco: self, work }
    }

    fn change(&self, f: impl FnOnce(&mut EcoState)) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut s);
        let want = if s.fast > 0 || s.interactive > 0 {
            Qos::High
        } else if s.background > 0 {
            Qos::Eco
        } else {
            Qos::System
        };
        // Nothing asked yet is the same as leaving it to Windows.
        if want != s.applied.unwrap_or(Qos::System) {
            set_qos(want);
            s.applied = Some(want);
        }
    }
}

impl EcoState {
    fn count(&mut self, work: Work) -> &mut usize {
        match work {
            Work::Background => &mut self.background,
            Work::Fast => &mut self.fast,
            Work::Interactive => &mut self.interactive,
        }
    }
}

impl Drop for EcoGuard<'_> {
    fn drop(&mut self) {
        let work = self.work;
        self.eco.change(|s| *s.count(work) -= 1);
    }
}

fn set_qos(qos: Qos) {
    let (control, state) = match qos {
        Qos::System => (0, 0),
        Qos::Eco => (PROCESS_POWER_THROTTLING_EXECUTION_SPEED, PROCESS_POWER_THROTTLING_EXECUTION_SPEED),
        Qos::High => (PROCESS_POWER_THROTTLING_EXECUTION_SPEED, 0),
    };
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: control,
        StateMask: state,
    };
    // SAFETY: the struct lives for the call and its size is passed along.
    let result = unsafe {
        SetProcessInformation(
            GetCurrentProcess(),
            ProcessPowerThrottling,
            (&state as *const PROCESS_POWER_THROTTLING_STATE).cast(),
            size_of::<PROCESS_POWER_THROTTLING_STATE>() as u32,
        )
    };
    if let Err(e) = result {
        warn!("QoS {qos:?}: {e}");
    }
}

/// Low CPU and I/O priority for the calling thread until dropped (reading notes,
/// the thread's share of the model runs).
pub struct BackgroundThread;

/// Normal priority for a thread in [`BackgroundThread`] until dropped: with fast
/// indexing, ONNX Runtime's other threads would otherwise wait for this one.
pub struct ForegroundThread;

impl ForegroundThread {
    pub fn begin() -> Self {
        // SAFETY: pseudo handle of the calling thread; fails harmlessly if it is not in
        // background mode.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
        ForegroundThread
    }
}

impl Drop for ForegroundThread {
    fn drop(&mut self) {
        // SAFETY: as in `begin`, on the same thread (the guard is not Send).
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
    }
}

impl BackgroundThread {
    pub fn begin() -> Self {
        // SAFETY: pseudo handle of the calling thread.
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_BEGIN) };
        BackgroundThread
    }
}

impl Drop for BackgroundThread {
    fn drop(&mut self) {
        // SAFETY: as in `begin`, on the same thread (the guard is not Send).
        let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_MODE_BACKGROUND_END) };
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    /// A power source the test plugs in and out.
    pub struct FakePower(pub AtomicBool);

    impl FakePower {
        pub fn new(on_ac: bool) -> Self {
            Self(AtomicBool::new(on_ac))
        }
        pub fn set(&self, on_ac: bool) {
            self.0.store(on_ac, Ordering::SeqCst);
        }
    }

    impl Power for FakePower {
        fn on_ac(&self) -> bool {
            self.0.load(Ordering::SeqCst)
        }
    }

    #[test]
    fn qos_follows_the_work() {
        let eco = Eco::default();
        assert_eq!(eco.qos(), Qos::System);
        let bg = eco.background();
        assert!(eco.is_on());
        {
            let _search = eco.interactive();
            assert_eq!(eco.qos(), Qos::High, "a search runs at full speed");
        }
        assert!(eco.is_on(), "back to efficiency after it");
        drop(bg);
        assert_eq!(eco.qos(), Qos::System, "Windows decides again");
        {
            let _fast = eco.fast();
            assert_eq!(eco.qos(), Qos::High, "fast indexing may use every core");
            let _search = eco.interactive();
            assert_eq!(eco.qos(), Qos::High);
        }
        assert_eq!(eco.qos(), Qos::System);
        let _t = BackgroundThread::begin();
        let _f = ForegroundThread::begin();
        // Either answer is fine; the calls must not fail on this machine.
        let _ = SystemPower.on_ac();
        assert!(available_mb() > 0);
    }

    #[test]
    fn fast_indexing_leaves_two_cores() {
        let logical = std::thread::available_parallelism().map_or(1, |n| n.get());
        assert_eq!(fast_cores(), logical.saturating_sub(FREE_CORES).max(1));
        let mut cfg = Config::default();
        assert_eq!((index_threads(&cfg), index_workers(&cfg), index_eco(&cfg)), (ECO_THREADS, 1, true));
        cfg.runtime.index.speed = IndexSpeed::Fast;
        assert_eq!(
            (index_threads(&cfg), index_workers(&cfg), index_eco(&cfg)),
            (fast_cores(), fast_cores(), false)
        );
    }

    /// CPU time of this process so far (all threads, user and kernel).
    fn process_cpu() -> std::time::Duration {
        use windows::Win32::Foundation::FILETIME;
        use windows::Win32::System::Threading::GetProcessTimes;
        let (mut a, mut b, mut kernel, mut user) = Default::default();
        // SAFETY: own process, four out-structs that live for the call.
        let _ = unsafe { GetProcessTimes(GetCurrentProcess(), &mut a, &mut b, &mut kernel, &mut user) };
        let ticks = |t: FILETIME| (u64::from(t.dwHighDateTime) << 32) | u64::from(t.dwLowDateTime);
        std::time::Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
    }

    fn private_mb() -> f64 {
        crate::memory::current().map_or(0.0, |m| m.private_bytes as f64 / (1024.0 * 1024.0))
    }

    /// Wall time, cores kept busy on average and the peak of private bytes in MB.
    struct Measured {
        wall: std::time::Duration,
        cores: f64,
        peak_mb: f64,
    }

    /// Runs `work` the way the index worker does at `speed` (thread priority, QoS), after a
    /// few seconds of rest: under load on all cores a laptop lowers its clocks within
    /// seconds, which would slow down whatever is measured next (12 MP photos: 1.7 s
    /// rested, 2.6–3.8 s right after another run).
    fn measured(speed: IndexSpeed, work: impl FnOnce()) -> Measured {
        use std::sync::atomic::AtomicU64;
        std::thread::sleep(std::time::Duration::from_secs(5));
        let mut cfg = Config::default();
        cfg.runtime.index.speed = speed;
        let eco = Eco::default();
        let _background = BackgroundThread::begin();
        let _qos = if index_eco(&cfg) { eco.background() } else { eco.fast() };
        let _foreground = (!index_eco(&cfg)).then(ForegroundThread::begin);
        let (stop, peak) = (AtomicBool::new(false), AtomicU64::new(private_mb().to_bits()));
        let (wall, cpu) = std::thread::scope(|scope| {
            scope.spawn(|| {
                while !stop.load(Ordering::Relaxed) {
                    let now = private_mb();
                    if now > f64::from_bits(peak.load(Ordering::Relaxed)) {
                        peak.store(now.to_bits(), Ordering::Relaxed);
                    }
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            });
            let (wall, cpu) = (std::time::Instant::now(), process_cpu());
            work();
            let measured = (wall.elapsed(), process_cpu() - cpu);
            stop.store(true, Ordering::Relaxed);
            measured
        });
        Measured {
            wall,
            cores: cpu.as_secs_f64() / wall.as_secs_f64(),
            peak_mb: f64::from_bits(peak.load(Ordering::Relaxed)).max(private_mb()),
        }
    }

    /// Both speeds on a synthetic folder of notes and one of photos, with the real
    /// models (EmbeddingGemma, the SigLIP 2 vision tower):
    /// `cargo test --profile ci -p emberwick-runtime index_speed -- --ignored --nocapture`
    #[test]
    #[ignore = "needs the models and takes about a minute of full CPU"]
    fn index_speed() {
        use crate::embed::{self, Embedder};
        use crate::index::{chunk, db, sync as notes};
        use crate::photos::{clip, decode, sync as photo_sync};
        use emberwick_core::files::{self, TestDir};

        /// The notes model as the index worker runs it, with its workers.
        struct Notes {
            e: Embedder,
            cfg: Config,
            parallel: embed::Parallel,
        }
        impl notes::Model for Notes {
            fn id(&self) -> String {
                embed::GEMMA.model_id()
            }
            fn chunk(&mut self, title: &str, text: &str, md: bool) -> Result<(chunk::NoteMeta, Vec<chunk::Chunk>), String> {
                Ok(chunk::chunk_note(title, text, md, &chunk::PARAMS, &self.e.tok))
            }
            fn doc_text(&self, title: &str, text: &str) -> String {
                embed::GEMMA.doc_text(title, text)
            }
            fn embed(&mut self, text: &str) -> Result<Vec<f32>, String> {
                self.e.embed(text).map(|(v, _)| v).map_err(|e| e.message)
            }
            fn plan(&mut self, pending: usize) -> Option<usize> {
                self.parallel.plan(&self.cfg, pending)
            }
            fn embed_many(&mut self, texts: &[String]) -> Vec<Result<Vec<f32>, String>> {
                let Some(workers) = self.parallel.workers(&self.cfg) else {
                    return notes::embed_each(self, texts);
                };
                let seqs: Vec<_> = texts.iter().map(|t| self.e.token_ids(t)).collect();
                workers.embed(&seqs)
            }
        }
        struct Photos(clip::Vision, usize);
        impl photo_sync::Model for Photos {
            fn id(&self) -> String {
                clip::model_id()
            }
            fn embed(&mut self, chw: Vec<f32>) -> Result<Vec<f32>, String> {
                self.0.embed(chw)
            }
            fn decoders(&self) -> usize {
                self.1
            }
        }

        if embed::tests::embedder(&embed::GEMMA).is_none() || !clip::tests::available() {
            eprintln!("übersprungen: EmbeddingGemma, das Fotomodell oder ONNX Runtime fehlen");
            return;
        }
        let (models, ort) = (emberwick_core::paths::models_dir(), emberwick_core::paths::ort_dll());

        // 60 notes of about 1,500 characters from a fixed word list.
        const WORDS: &[&str] = &[
            "Sauerteig", "Fjord", "Rechnung", "Termin", "Garten", "Projekt", "Reise", "Brot", "Zug",
            "Kamera", "Notiz", "Idee", "Bericht", "Wetter", "Konzert", "Bibliothek", "Fahrrad",
            "Steuer", "Rezept", "Berge", "Meeting", "Entwurf", "Lampe", "Fenster", "Sommer",
        ];
        let vault = TestDir::new("speed-notes");
        let mut seed = 7u64;
        let mut next = || {
            seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (seed >> 33) as usize
        };
        for i in 0..60 {
            let mut text = format!("# Notiz {i}\n\n");
            while text.len() < 1500 {
                let n = 6 + next() % 10;
                let sentence: Vec<&str> = (0..n).map(|_| WORDS[next() % WORDS.len()]).collect();
                text.push_str(&sentence.join(" "));
                text.push_str(if next() % 4 == 0 { ".\n\n" } else { ". " });
            }
            files::write(vault.join(format!("Notiz {i}.md")), text).unwrap();
        }
        // 24 photos of 800 × 600 pixels of noise; the model's work does not depend on what
        // they show.
        let album = TestDir::new("speed-photos");
        for i in 0..24 {
            let (w, h) = (800u32, 600u32);
            let bgr: Vec<u8> = (0..w * h * 3).map(|_| next() as u8).collect();
            decode::tests::write_bgr(&album.join(format!("Foto {i}.jpg")), w, h, &bgr, None, false);
        }

        let ac = FakePower::new(true);
        for speed in [IndexSpeed::Eco, IndexSpeed::Fast] {
            let mut cfg = Config::default();
            cfg.runtime.index.speed = speed;
            let threads = index_threads(&cfg);

            let data = TestDir::new("speed-db");
            let mut db = db::Db::open(&db::db_path(data.path(), "notes")).unwrap();
            let before = private_mb();
            let e = Embedder::load(&embed::GEMMA, &models, &ort, threads).unwrap_or_else(|e| panic!("{}", e.message));
            let mut model = Notes { e, cfg: cfg.clone(), parallel: embed::Parallel::default() };
            let mut report = None;
            let mut reading = None;
            let m = measured(speed, || {
                let started = std::time::Instant::now();
                let cancel = || false;
                let mut progress = |phase: notes::Phase, done: usize, total: usize| {
                    if phase == notes::Phase::Read && done == total {
                        reading = Some(started.elapsed());
                    }
                };
                let mut changed = || {};
                let hooks = notes::Hooks { power: &ac, cancel: &cancel, progress: &mut progress, changed: &mut changed };
                report = Some(notes::run(&mut db, vault.path(), Some(&mut model), hooks).unwrap());
            });
            let chunks = report.map_or(0, |r| r.chunks_embedded);
            eprintln!(
                "Notizen {speed:?}: {threads} Threads, bis zu {} Arbeiter, 60 Notizen, {chunks} Abschnitte in {:.1} s \
                 (davon Lesen und Schneiden {:.1} s) = {:.1} Abschnitte/s, im Mittel {:.1} Kerne \
                 ausgelastet, privat vor dem Laden {before:.0} MB, Spitze {:.0} MB",
                embed::workers_for(&cfg, chunks),
                m.wall.as_secs_f64(),
                reading.map_or(0.0, |d| d.as_secs_f64()),
                chunks as f64 / m.wall.as_secs_f64(),
                m.cores,
                m.peak_mb
            );
            drop(model);
            emberwick_speech::diag::compact_heap();

            let mut db = db::Db::open(&db::db_path(data.path(), "photos")).unwrap();
            let before = private_mb();
            let vision = clip::Vision::load(&models, &ort, threads).unwrap_or_else(|e| panic!("{}", e.message));
            let mut model = Photos(vision, crate::photos::decoders(&cfg));
            let mut report = None;
            let m = measured(speed, || {
                report = Some(photo_sync::tests::sync(&mut db, album.path(), Some(&mut model), None, &ac));
            });
            let photos = report.map_or(0, |r| r.embedded);
            eprintln!(
                "Fotos {speed:?}: {threads} Threads, {} Decoder, {photos} Fotos in {:.1} s = {:.2} Fotos/s, im Mittel \
                 {:.1} Kerne ausgelastet, privat vor dem Laden {before:.0} MB, Spitze {:.0} MB",
                model.1,
                m.wall.as_secs_f64(),
                photos as f64 / m.wall.as_secs_f64(),
                m.cores,
                m.peak_mb
            );
            drop(model);
            emberwick_speech::diag::compact_heap();
        }
        eprintln!(
            "Logische Prozessoren: {}, frei {} MB",
            std::thread::available_parallelism().map_or(0, |n| n.get()),
            available_mb()
        );
    }
}
