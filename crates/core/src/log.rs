//! Minimal file logger: one file per process role under [`crate::paths::logs_dir`],
//! capped in size with one rotated predecessor.
//!
//! Lines are written unbuffered, so a crash or a killed worker loses nothing. A panic is
//! written too, before the process aborts (release builds use `panic = "abort"` and have
//! no console for the default message).
//! Never log user content (keystrokes, transcripts, prompts): logs are not private data.
//!
//! The file is opened once through the guard ([`crate::files`]) and the handle kept, so a
//! line costs one write, not a policy check; only opening and rotating go through the
//! guard. The folder must be a root of the process's role (see [`crate::files::init`]).

use std::fmt;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, Once, TryLockError};
use std::time::Duration;

use crate::time::LocalTime;

/// A log file is rotated when it grows past this size.
pub const MAX_BYTES: u64 = 512 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Routine events (every connection, every call); only with [`ENV_DEBUG`].
    Debug,
    Info,
    Warn,
    Error,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
            Level::Debug => "DEBUG",
            Level::Info => "INFO ",
            Level::Warn => "WARN ",
            Level::Error => "ERROR",
        }
    }
}

struct Sink {
    file: Option<File>,
    path: PathBuf,
    written: u64,
    max: u64,
}

static SINK: Mutex<Option<Sink>> = Mutex::new(None);

/// `1` writes [`crate::debug!`] lines too. Off by default: a client that polls would
/// otherwise fill the file within hours.
pub const ENV_DEBUG: &str = "EMBERWICK_LOG_DEBUG";

/// Whether [`crate::debug!`] lines are written; read once per process.
pub fn debug_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| std::env::var_os(ENV_DEBUG).is_some_and(|v| v == "1"))
}

/// Starts logging to `<logs dir>\<name>.log`. Failing to open the file disables
/// logging rather than the app.
pub fn init(name: &str) {
    init_at(&crate::paths::logs_dir(), name, MAX_BYTES);
}

/// Like [`init`], with an explicit folder and size cap.
pub fn init_at(dir: &Path, name: &str, max: u64) {
    let path = dir.join(format!("{name}.log"));
    let sink = open(&path).map(|(file, written)| Sink {
        file: Some(file),
        path,
        written,
        max,
    });
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) = sink;
    log_panics();
}

/// Puts every panic into the log, then hands it to the hook that was there before (the
/// default one prints it to stderr, where tests show it).
fn log_panics() {
    static HOOK: Once = Once::new();
    HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            let thread = std::thread::current();
            let message = info.payload_as_str().unwrap_or("(keine Nachricht)");
            let place = info
                .location()
                .map(|l| format!(" in {}:{}", l.file(), l.line()))
                .unwrap_or_default();
            write_waiting(
                Level::Error,
                format_args!(
                    "Panic im Thread „{}“{place}: {message}",
                    thread.name().unwrap_or("ohne Namen")
                ),
            );
            previous(info);
        }));
    });
}

fn open(path: &Path) -> Option<(File, u64)> {
    let file = crate::files::open(path, crate::files::OpenMode::Append).ok()?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    Some((file, len))
}

/// Ends logging and closes the file, for a test that logged into a folder of its own
/// and removes it.
pub fn stop() {
    *SINK.lock().unwrap_or_else(|e| e.into_inner()) = None;
}

/// Path of the current log file, if logging is active.
pub fn current_path() -> Option<PathBuf> {
    SINK.lock().ok()?.as_ref().map(|s| s.path.clone())
}

pub fn write(level: Level, args: fmt::Arguments<'_>) {
    let line = line(level, args);
    let mut guard = SINK.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(sink) = guard.as_mut() {
        append(sink, &line);
    }
}

/// Like [`write`], but gives up after a while instead of waiting for good: a panic
/// while this thread itself writes would otherwise wait for itself.
fn write_waiting(level: Level, args: fmt::Arguments<'_>) {
    let line = line(level, args);
    for _ in 0..200 {
        let mut guard = match SINK.try_lock() {
            Ok(g) => g,
            Err(TryLockError::Poisoned(e)) => e.into_inner(),
            Err(TryLockError::WouldBlock) => {
                std::thread::sleep(Duration::from_millis(1));
                continue;
            }
        };
        if let Some(sink) = guard.as_mut() {
            append(sink, &line);
        }
        return;
    }
}

fn line(level: Level, args: fmt::Arguments<'_>) -> String {
    format!(
        "{} [{}] {} {}\r\n",
        LocalTime::now().iso_millis(),
        std::process::id(),
        level.tag(),
        args
    )
}

fn append(sink: &mut Sink, line: &str) {
    if sink.written + line.len() as u64 > sink.max {
        rotate(sink);
    }
    if let Some(file) = sink.file.as_mut()
        && file.write_all(line.as_bytes()).is_ok()
    {
        sink.written += line.len() as u64;
    }
}

fn rotate(sink: &mut Sink) {
    let old = sink.path.with_extension("old.log");
    // Close first so the handle does not keep writing into the renamed file.
    sink.file = None;
    let _ = crate::files::rename(&sink.path, &old, true);
    if let Some((file, written)) = open(&sink.path) {
        sink.file = Some(file);
        sink.written = written;
    }
}

/// A routine line, written only when [`log::debug_enabled`](crate::log::debug_enabled);
/// its arguments are not evaluated otherwise.
#[macro_export]
macro_rules! debug {
    ($($arg:tt)*) => {
        if $crate::log::debug_enabled() {
            $crate::log::write($crate::log::Level::Debug, format_args!($($arg)*))
        }
    };
}

#[macro_export]
macro_rules! info {
    ($($arg:tt)*) => { $crate::log::write($crate::log::Level::Info, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! warn {
    ($($arg:tt)*) => { $crate::log::write($crate::log::Level::Warn, format_args!($($arg)*)) };
}

#[macro_export]
macro_rules! error {
    ($($arg:tt)*) => { $crate::log::write($crate::log::Level::Error, format_args!($($arg)*)) };
}

#[cfg(test)]
mod tests {
    use super::*;

    use crate::files;

    // One test only: the sink is process-global.
    #[test]
    fn writes_rotates_and_stays_cheap() {
        let dir = files::TestDir::new("log");
        init_at(dir.path(), "test", 300);
        crate::info!("hallo {}", 1);
        crate::warn!("zweite Zeile");
        let path = current_path().unwrap();
        let text = files::read_to_string(&path).unwrap();
        assert!(text.contains("INFO  hallo 1"), "{text}");
        assert!(text.contains("WARN  zweite Zeile"));
        if !debug_enabled() {
            crate::debug!("Routine {}", 3);
            let text = files::read_to_string(&path).unwrap();
            assert!(!text.contains("Routine"), "{text}");
        }

        // A panic reaches the log before it unwinds (or, in release builds, aborts).
        let panicked = std::thread::Builder::new()
            .name("protokolltest".into())
            .spawn(|| panic!("absichtlich"))
            .unwrap()
            .join();
        assert!(panicked.is_err());
        let text = files::read_to_string(&path).unwrap();
        assert!(
            text.contains("ERROR Panic im Thread „protokolltest“ in crates")
                && text.contains("log.rs:")
                && text.contains(": absichtlich\r\n"),
            "{text}"
        );

        for i in 0..20 {
            crate::error!("füllen {i}");
        }
        let old = files::read_to_string(dir.join("test.old.log")).unwrap();
        let new = files::read_to_string(&path).unwrap();
        assert!(!old.is_empty() && !new.is_empty());
        assert!(files::metadata(&path).unwrap().size <= 300);
        assert!(new.contains("füllen 19"));

        // A line is one write on the kept handle; only rotation goes through the guard.
        init_at(dir.path(), "cheap", MAX_BYTES);
        let n = 2000;
        let t = std::time::Instant::now();
        for i in 0..n {
            crate::info!("Zeile {i} mit etwas Text, wie sie im Alltag vorkommt");
        }
        let per_line = t.elapsed() / n;
        eprintln!("Protokoll: {per_line:?} pro Zeile");
        assert!(per_line < std::time::Duration::from_millis(1), "{per_line:?}");

        stop();
    }

    #[test]
    fn a_folder_outside_the_roots_disables_logging() {
        files::init_for_tests();
        let outside = std::path::Path::new(r"C:\Windows\Temp\emberwick-log-test");
        assert!(open(&outside.join("x.log")).is_none());
    }
}
