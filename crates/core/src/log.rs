//! Minimal file logger: one file per process role under [`crate::paths::logs_dir`],
//! capped in size with one rotated predecessor.
//!
//! Lines are written unbuffered, so a crash or a killed worker loses nothing.
//! Never log user content (keystrokes, transcripts, prompts): logs are not private data.
//!
//! The file is opened once through the guard ([`crate::files`]) and the handle kept, so a
//! line costs one write, not a policy check; only opening and rotating go through the
//! guard. The folder must be a root of the process's role (see [`crate::files::init`]).

use std::fmt;
use std::fs::File;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::time::LocalTime;

/// A log file is rotated when it grows past this size.
pub const MAX_BYTES: u64 = 512 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    Info,
    Warn,
    Error,
}

impl Level {
    fn tag(self) -> &'static str {
        match self {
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
}

fn open(path: &Path) -> Option<(File, u64)> {
    let file = crate::files::open(path, crate::files::OpenMode::Append).ok()?;
    let len = file.metadata().map(|m| m.len()).unwrap_or(0);
    Some((file, len))
}

/// Path of the current log file, if logging is active.
pub fn current_path() -> Option<PathBuf> {
    SINK.lock().ok()?.as_ref().map(|s| s.path.clone())
}

pub fn write(level: Level, args: fmt::Arguments<'_>) {
    let line = format!(
        "{} [{}] {} {}\r\n",
        LocalTime::now().iso_millis(),
        std::process::id(),
        level.tag(),
        args
    );
    let mut guard = SINK.lock().unwrap_or_else(|e| e.into_inner());
    let Some(sink) = guard.as_mut() else {
        return;
    };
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

        *SINK.lock().unwrap() = None;
    }

    #[test]
    fn a_folder_outside_the_roots_disables_logging() {
        files::init_for_tests();
        let outside = std::path::Path::new(r"C:\Windows\Temp\emberwick-log-test");
        assert!(open(&outside.join("x.log")).is_none());
    }
}
