//! Power source and the efficiency mode for background work.
//!
//! Building an index costs minutes of CPU; it only runs on mains power. By default
//! (`runtime.index.speed = "eco"`) it runs in EcoQoS (Windows schedules the process on
//! efficiency cores at low clocks) on [`ECO_THREADS`] threads; `"fast"` drops EcoQoS and
//! uses every performance core. EcoQoS is a process setting, because ONNX Runtime
//! creates its worker threads itself, so a request somebody waits for (OCR, dictation,
//! a search) lifts it while it runs.

use std::sync::{Mutex, OnceLock, PoisonError};

use emberwick_core::config::{Config, IndexSpeed};

use windows::Win32::System::Power::{GetSystemPowerStatus, SYSTEM_POWER_STATUS};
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

/// Intra-op threads of the models that index notes and photos (and, since the same
/// session answers them, of the queries) with these settings.
pub fn index_threads(cfg: &Config) -> usize {
    match cfg.runtime.index.speed {
        IndexSpeed::Eco => ECO_THREADS,
        IndexSpeed::Fast => performance_cores(),
    }
}

/// Whether indexing runs in EcoQoS with these settings.
pub fn index_eco(cfg: &Config) -> bool {
    cfg.runtime.index.speed == IndexSpeed::Eco
}

/// Physical cores of the fastest class: the performance cores of a hybrid processor,
/// every core of one that has no efficiency cores (a Snapdragon X Elite has 12).
pub fn performance_cores() -> usize {
    static CORES: OnceLock<usize> = OnceLock::new();
    *CORES.get_or_init(|| {
        let classes = core_classes();
        let fastest = classes.iter().max().copied();
        let n = classes.iter().filter(|c| Some(**c) == fastest).count();
        if n > 0 {
            n
        } else {
            std::thread::available_parallelism().map_or(ECO_THREADS, |n| n.get())
        }
    })
}

/// The efficiency class of every physical core; higher is faster.
fn core_classes() -> Vec<u8> {
    use windows::Win32::System::SystemInformation::{
        GetLogicalProcessorInformationEx, RelationProcessorCore,
        SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX,
    };
    let mut len = 0u32;
    // SAFETY: size query without a buffer.
    let _ = unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, None, &mut len) };
    if len == 0 {
        return Vec::new();
    }
    // u64s keep the records aligned for the struct.
    let mut buf = vec![0u64; (len as usize).div_ceil(8)];
    let first = buf.as_mut_ptr().cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>();
    // SAFETY: the buffer holds `len` bytes, as the size query asked for.
    if unsafe { GetLogicalProcessorInformationEx(RelationProcessorCore, Some(first), &mut len) }.is_err() {
        return Vec::new();
    }
    let mut classes = Vec::new();
    let mut offset = 0usize;
    let header = size_of::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>().min(len as usize);
    while offset + header <= len as usize {
        // SAFETY: Windows wrote `len` bytes of variable-sized records, each starting at
        // the previous one's `Size`, inside the buffer.
        let info = unsafe { &*buf.as_ptr().cast::<u8>().add(offset).cast::<SYSTEM_LOGICAL_PROCESSOR_INFORMATION_EX>() };
        if info.Size == 0 {
            break;
        }
        if info.Relationship == RelationProcessorCore {
            // SAFETY: the union holds a PROCESSOR_RELATIONSHIP for this relationship.
            classes.push(unsafe { info.Anonymous.Processor.EfficiencyClass });
        }
        offset += info.Size as usize;
    }
    classes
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

/// Process-wide EcoQoS while background work runs and nothing interactive does.
#[derive(Default)]
pub struct Eco {
    state: Mutex<EcoState>,
}

#[derive(Default)]
struct EcoState {
    background: usize,
    interactive: usize,
    applied: bool,
}

/// Holds its kind of work as running; dropping it ends it.
pub struct EcoGuard<'a> {
    eco: &'a Eco,
    background: bool,
}

impl Eco {
    pub fn background(&self) -> EcoGuard<'_> {
        self.change(|s| s.background += 1);
        EcoGuard {
            eco: self,
            background: true,
        }
    }

    pub fn interactive(&self) -> EcoGuard<'_> {
        self.change(|s| s.interactive += 1);
        EcoGuard {
            eco: self,
            background: false,
        }
    }

    pub fn is_on(&self) -> bool {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .applied
    }

    fn change(&self, f: impl FnOnce(&mut EcoState)) {
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        f(&mut s);
        let want = s.background > 0 && s.interactive == 0;
        if want != s.applied {
            set_eco_qos(want);
            s.applied = want;
        }
    }
}

impl Drop for EcoGuard<'_> {
    fn drop(&mut self) {
        let background = self.background;
        self.eco.change(|s| {
            if background {
                s.background -= 1;
            } else {
                s.interactive -= 1;
            }
        });
    }
}

fn set_eco_qos(on: bool) {
    let state = PROCESS_POWER_THROTTLING_STATE {
        Version: PROCESS_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: PROCESS_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: if on {
            PROCESS_POWER_THROTTLING_EXECUTION_SPEED
        } else {
            0
        },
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
        warn!("EcoQoS {}: {e}", if on { "an" } else { "aus" });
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
    fn interactive_work_lifts_eco_qos() {
        let eco = Eco::default();
        assert!(!eco.is_on());
        let bg = eco.background();
        assert!(eco.is_on());
        {
            let _search = eco.interactive();
            assert!(!eco.is_on(), "a search runs at full speed");
        }
        assert!(eco.is_on(), "back to efficiency after it");
        drop(bg);
        assert!(!eco.is_on());
        let _t = BackgroundThread::begin();
        let _f = ForegroundThread::begin();
        // Either answer is fine; the call must not fail on this machine.
        let _ = SystemPower.on_ac();
    }

    #[test]
    fn fast_indexing_uses_the_performance_cores() {
        let cores = performance_cores();
        let logical = std::thread::available_parallelism().map_or(1, |n| n.get());
        assert!((1..=logical).contains(&cores), "{cores} of {logical}");
        let mut cfg = Config::default();
        assert_eq!((index_threads(&cfg), index_eco(&cfg)), (ECO_THREADS, true));
        cfg.runtime.index.speed = IndexSpeed::Fast;
        assert_eq!((index_threads(&cfg), index_eco(&cfg)), (cores, false));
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

    /// Runs `work` the way the index worker does at `speed` (thread priority, EcoQoS) and
    /// returns wall time and how many cores it kept busy on average.
    fn measured(speed: IndexSpeed, work: impl FnOnce()) -> (std::time::Duration, f64) {
        let mut cfg = Config::default();
        cfg.runtime.index.speed = speed;
        let eco = Eco::default();
        let _background = BackgroundThread::begin();
        let _eco = index_eco(&cfg).then(|| eco.background());
        let _foreground = (!index_eco(&cfg)).then(ForegroundThread::begin);
        let (wall, cpu) = (std::time::Instant::now(), process_cpu());
        work();
        let (wall, cpu) = (wall.elapsed(), process_cpu() - cpu);
        (wall, cpu.as_secs_f64() / wall.as_secs_f64())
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

        struct Notes(Embedder);
        impl notes::Model for Notes {
            fn id(&self) -> String {
                embed::GEMMA.model_id()
            }
            fn chunk(&mut self, title: &str, text: &str, md: bool) -> Result<(chunk::NoteMeta, Vec<chunk::Chunk>), String> {
                Ok(chunk::chunk_note(title, text, md, &chunk::PARAMS, &self.0.tok))
            }
            fn doc_text(&self, title: &str, text: &str) -> String {
                embed::GEMMA.doc_text(title, text)
            }
            fn embed(&mut self, text: &str) -> Result<Vec<f32>, String> {
                self.0.embed(text).map(|(v, _)| v).map_err(|e| e.message)
            }
        }
        struct Photos(clip::Vision);
        impl photo_sync::Model for Photos {
            fn id(&self) -> String {
                clip::model_id()
            }
            fn embed(&mut self, chw: Vec<f32>) -> Result<Vec<f32>, String> {
                self.0.embed(chw)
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
            let mut model = Notes(Embedder::load(&embed::GEMMA, &models, &ort, threads).unwrap_or_else(|e| panic!("{}", e.message)));
            let mut report = None;
            let (wall, cores) = measured(speed, || {
                report = Some(notes::tests::sync(&mut db, vault.path(), Some(&mut model), &ac));
            });
            let chunks = report.map_or(0, |r| r.chunks_embedded);
            eprintln!(
                "Notizen {speed:?}: {threads} Threads, 60 Notizen, {chunks} Abschnitte in {:.1} s = {:.1} Abschnitte/s, \
                 im Mittel {cores:.1} Kerne ausgelastet",
                wall.as_secs_f64(),
                chunks as f64 / wall.as_secs_f64()
            );
            drop(model);

            let mut db = db::Db::open(&db::db_path(data.path(), "photos")).unwrap();
            let mut model = Photos(clip::Vision::load(&models, &ort, threads).unwrap_or_else(|e| panic!("{}", e.message)));
            let mut report = None;
            let (wall, cores) = measured(speed, || {
                report = Some(photo_sync::tests::sync(&mut db, album.path(), Some(&mut model), None, &ac));
            });
            let photos = report.map_or(0, |r| r.embedded);
            eprintln!(
                "Fotos {speed:?}: {threads} Threads, {photos} Fotos in {:.1} s = {:.2} Fotos/s, im Mittel {cores:.1} Kerne ausgelastet",
                wall.as_secs_f64(),
                photos as f64 / wall.as_secs_f64()
            );
        }
        eprintln!(
            "Leistungskerne: {}, logische Prozessoren: {}",
            performance_cores(),
            std::thread::available_parallelism().map_or(0, |n| n.get())
        );
    }
}
