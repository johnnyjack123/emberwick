//! Minimal file logger: one file per process role under [`crate::paths::logs_dir`],
//! capped in size with one rotated predecessor.
//!
//! Lines are written unbuffered, so a crash or a killed worker loses nothing.
//! Never log user content (keystrokes, transcripts, prompts): logs are not private data.

use std::fmt;
use std::fs::{File, OpenOptions};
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
    let _ = std::fs::create_dir_all(dir);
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
    let file = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .ok()?;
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
    let _ = std::fs::remove_file(&old);
    let _ = std::fs::rename(&sink.path, &old);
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

    // One test only: the sink is process-global.
    #[test]
    fn writes_and_rotates() {
        let dir = std::env::temp_dir().join(format!("pilotlight-log-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        init_at(&dir, "test", 300);
        crate::info!("hallo {}", 1);
        crate::warn!("zweite Zeile");
        let path = current_path().unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("INFO  hallo 1"), "{text}");
        assert!(text.contains("WARN  zweite Zeile"));

        for i in 0..20 {
            crate::error!("füllen {i}");
        }
        let old = std::fs::read_to_string(dir.join("test.old.log")).unwrap();
        let new = std::fs::read_to_string(&path).unwrap();
        assert!(!old.is_empty() && !new.is_empty());
        assert!(std::fs::metadata(&path).unwrap().len() <= 300);
        assert!(new.contains("füllen 19"));

        *SINK.lock().unwrap() = None;
        let _ = std::fs::remove_dir_all(dir);
    }
}
