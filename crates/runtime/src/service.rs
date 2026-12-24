//! A model that loads on first use and is dropped again after a quiet period.
//!
//! Requests use the model one at a time (the engines are not shared between
//! threads, and each already spreads its work over several cores). Bookkeeping
//! sits in a separate lock, so `runtime.status` never waits for a running request.

use std::sync::{Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use emberwick_models::modules::Module;

use super::rpc::RpcError;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    /// Installed, model not in memory.
    Idle,
    Loading,
    Loaded,
}

impl State {
    pub fn as_str(self) -> &'static str {
        match self {
            State::Idle => "idle",
            State::Loading => "loading",
            State::Loaded => "loaded",
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Snapshot {
    pub state: State,
    /// Requests running or waiting for the model.
    pub requests: usize,
    /// How long the last load took.
    pub load_ms: Option<u64>,
    pub idle_unload: Duration,
}

#[derive(Debug)]
struct Info {
    users: usize,
    /// Working in the background after its request returned (speech output
    /// reading aloud): not idle.
    busy: bool,
    loading: bool,
    loaded: bool,
    last_used: Instant,
    idle_unload: Duration,
    load_ms: Option<u64>,
}

/// Result of [`Service::run`].
pub struct Run<R> {
    pub value: R,
    /// Set if this request had to load the model first.
    pub load_ms: Option<u64>,
    /// Time spent waiting for another request to finish with the model.
    pub queued_ms: u64,
}

pub struct Service<E> {
    pub module: &'static Module,
    engine: Mutex<Option<Loaded<E>>>,
    info: Mutex<Info>,
}

struct Loaded<E> {
    /// The settings the model was loaded with (e.g. the character set).
    key: String,
    engine: E,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Counts a request as a user of the model until it is done, whichever way it ends.
struct User<'a>(&'a Mutex<Info>);

impl Drop for User<'_> {
    fn drop(&mut self) {
        let mut info = lock(self.0);
        info.users -= 1;
        info.last_used = Instant::now();
    }
}

impl<E> Service<E> {
    pub fn new(module: &'static Module, idle_unload: Duration) -> Self {
        Self {
            module,
            engine: Mutex::new(None),
            info: Mutex::new(Info {
                users: 0,
                busy: false,
                loading: false,
                loaded: false,
                last_used: Instant::now(),
                idle_unload,
                load_ms: None,
            }),
        }
    }

    pub fn set_idle_unload(&self, idle: Duration) {
        lock(&self.info).idle_unload = idle;
    }

    /// Runs `work` on the model, loading it with `load` first if needed. `key`
    /// names the settings `load` uses; a model loaded with other settings is
    /// replaced, so changes in the app apply without restarting the runtime.
    pub fn run<R>(
        &self,
        key: &str,
        load: impl FnOnce() -> Result<E, RpcError>,
        work: impl FnOnce(&mut E) -> Result<R, RpcError>,
    ) -> Result<Run<R>, RpcError> {
        lock(&self.info).users += 1;
        let _user = User(&self.info);
        let queued = Instant::now();
        let mut slot = lock(&self.engine);
        let queued_ms = queued.elapsed().as_millis() as u64;
        if slot.as_ref().is_some_and(|l| l.key != key) {
            drop(slot.take());
            lock(&self.info).loaded = false;
        }
        let mut load_ms = None;
        if slot.is_none() {
            lock(&self.info).loading = true;
            let started = Instant::now();
            let loaded = load();
            let mut info = lock(&self.info);
            info.loading = false;
            *slot = Some(Loaded {
                key: key.to_string(),
                engine: loaded?,
            });
            let ms = started.elapsed().as_millis() as u64;
            info.loaded = true;
            info.load_ms = Some(ms);
            load_ms = Some(ms);
        }
        let Some(loaded) = slot.as_mut() else {
            return Err(RpcError::failed("Modell nicht geladen."));
        };
        let value = work(&mut loaded.engine)?;
        Ok(Run {
            value,
            load_ms,
            queued_ms,
        })
    }

    /// Marks background work after the request (reading aloud); the idle period
    /// starts when it ends.
    pub fn set_busy(&self, busy: bool) {
        let mut info = lock(&self.info);
        if info.busy && !busy {
            info.last_used = Instant::now();
        }
        info.busy = busy;
    }

    /// Drops the model if nobody used it for the idle period and returns the
    /// memory to Windows. Returns whether it did.
    pub fn unload_if_idle(&self, now: Instant) -> bool {
        self.unload(|info| now >= info.last_used + info.idle_unload)
    }

    /// Drops the model now unless a request uses it: after background work that
    /// loaded it, so an index sync does not keep it for the whole idle period.
    pub fn unload_unused(&self) -> bool {
        self.unload(|_| true)
    }

    fn unload(&self, due: impl FnOnce(&Info) -> bool) -> bool {
        let info = lock(&self.info);
        if !info.loaded || info.users > 0 || info.busy || !due(&info) {
            return false;
        }
        // A request that just took the model holds this lock; try again later.
        let mut engine = match self.engine.try_lock() {
            Ok(e) => e,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => return false,
        };
        // Status stays readable meanwhile and says `loaded` until the memory is
        // really gone; a new request waits for the engine lock and loads again.
        drop(info);
        drop(engine.take());
        emberwick_speech::diag::compact_heap();
        lock(&self.info).loaded = false;
        true
    }

    /// When the model will be unloaded if nothing happens; `None` if it is not
    /// loaded or in use.
    pub fn deadline(&self) -> Option<Instant> {
        let info = lock(&self.info);
        (info.loaded && info.users == 0 && !info.busy).then(|| info.last_used + info.idle_unload)
    }

    /// Loaded or in use: the process must not exit.
    pub fn active(&self) -> bool {
        let info = lock(&self.info);
        info.loaded || info.loading || info.users > 0 || info.busy
    }

    pub fn snapshot(&self) -> Snapshot {
        let info = lock(&self.info);
        Snapshot {
            state: if info.loading {
                State::Loading
            } else if info.loaded {
                State::Loaded
            } else {
                State::Idle
            },
            requests: info.users,
            load_ms: info.load_ms,
            idle_unload: info.idle_unload,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn module() -> &'static Module {
        Module::by_id("ocr").unwrap()
    }
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[test]
    fn loads_once_and_unloads_after_the_idle_period() {
        let loads = AtomicUsize::new(0);
        let s: Service<u32> = Service::new(module(), Duration::from_millis(50));
        let load = || {
            loads.fetch_add(1, Ordering::SeqCst);
            Ok(41)
        };
        let run = s.run("a", load, |e| Ok(*e + 1)).unwrap();
        assert_eq!((run.value, run.load_ms.is_some()), (42, true));
        let run = s.run("a", load, |e| Ok(*e)).unwrap();
        assert!(run.load_ms.is_none(), "still loaded");
        assert_eq!(loads.load(Ordering::SeqCst), 1);
        assert_eq!(s.snapshot().state, State::Loaded);
        assert!(s.active());

        let now = Instant::now();
        assert!(!s.unload_if_idle(now), "too early");
        let deadline = s.deadline().unwrap();
        assert!(s.unload_if_idle(deadline));
        assert_eq!(s.snapshot().state, State::Idle);
        assert!(!s.active());
        assert_eq!(s.deadline(), None);
        s.run("a", load, |e| Ok(*e)).unwrap();
        assert_eq!(
            loads.load(Ordering::SeqCst),
            2,
            "loads again after unloading"
        );
        let run = s.run("b", load, |e| Ok(*e)).unwrap();
        assert!(run.load_ms.is_some(), "other settings, new model");
        assert_eq!(loads.load(Ordering::SeqCst), 3);
    }

    #[test]
    fn stays_while_busy_and_idles_from_its_end() {
        let s: Service<u32> = Service::new(module(), Duration::from_millis(50));
        s.run("a", || Ok(1), |e| Ok(*e)).unwrap();
        s.set_busy(true);
        assert_eq!(s.deadline(), None);
        assert!(!s.unload_if_idle(Instant::now() + Duration::from_secs(3600)));
        s.set_busy(false);
        let deadline = s.deadline().unwrap();
        assert!(
            deadline > Instant::now() + Duration::from_millis(30),
            "counts from the end"
        );
        assert!(s.unload_if_idle(deadline));
    }

    #[test]
    fn a_failed_load_is_reported_and_retried() {
        let s: Service<u32> = Service::new(module(), Duration::from_secs(60));
        let err = s
            .run("a", || Err(RpcError::unavailable("kaputt")), |e| Ok(*e))
            .err()
            .unwrap();
        assert_eq!(err.message, "kaputt");
        assert_eq!(s.snapshot().state, State::Idle);
        assert_eq!(s.snapshot().requests, 0);
        assert!(s.run("a", || Ok(1), |e| Ok(*e)).is_ok());
    }

    #[test]
    fn never_unloads_while_a_request_waits_or_runs() {
        let s: Arc<Service<u32>> = Arc::new(Service::new(module(), Duration::ZERO));
        s.run("a", || Ok(1), |e| Ok(*e)).unwrap();
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let worker = {
            let s = s.clone();
            std::thread::spawn(move || {
                s.run(
                    "a",
                    || Ok(1),
                    |_| {
                        entered_tx.send(()).unwrap();
                        release_rx.recv().unwrap();
                        Ok(())
                    },
                )
                .unwrap();
            })
        };
        entered_rx.recv().unwrap();
        assert_eq!(
            s.snapshot().requests,
            1,
            "status does not wait for the request"
        );
        assert!(!s.unload_if_idle(Instant::now() + Duration::from_secs(3600)));
        release_tx.send(()).unwrap();
        worker.join().unwrap();
        assert!(s.unload_if_idle(Instant::now() + Duration::from_millis(1)));
    }
}
