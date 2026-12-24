//! For tests that need files which are not in the repo: ONNX Runtime, models and
//! test audio.
//!
//! Locally such a test passes with a note when something is missing. CI provides
//! some of these files and must not pass silently without them:
//!
//! - `EMBERWICK_TEST_REQUIRE` lists the groups that have to be there (comma-separated,
//!   `all` for every group). A missing file of such a group fails the test.
//! - `EMBERWICK_TEST_SKIP_LOG` names a file that collects every skip, one line each,
//!   for the job summary.

use std::path::Path;

use crate::files;

pub const ENV_REQUIRE: &str = "EMBERWICK_TEST_REQUIRE";
pub const ENV_SKIP_LOG: &str = "EMBERWICK_TEST_SKIP_LOG";

/// Groups, as named in `EMBERWICK_TEST_REQUIRE`.
pub const ORT: &str = "ort";
pub const OCR_MODELS: &str = "ocr";
pub const VAD_MODEL: &str = "vad";
pub const PARAKEET_MODEL: &str = "parakeet";
/// The embedding models of the semantic search (packages `embed-gemma`, `embed-e5`).
pub const EMBED_GEMMA: &str = "gemma";
pub const EMBED_E5: &str = "e5";
/// The photo search model (package `photos`).
pub const PHOTO_MODEL: &str = "photos";
/// The photo spike's XM3600 photos (`spikes/photo-search/testdata`).
pub const PHOTO_IMAGES: &str = "photoimages";
/// The spike's synthesized German clips (`spikes/stt-bench/testdata`).
pub const TEST_AUDIO: &str = "testaudio";
/// The spike's screenshots and crops (`spikes/ocr-paddle/testdata`).
pub const TEST_IMAGES: &str = "testimages";
/// The openWakeWord feature models (package `wakeword`).
pub const WAKEWORD_MODELS: &str = "wakeword";
/// The spike's synthesized wake word clips (`spikes/wakeword/testdata/tts`).
pub const WAKEWORD_AUDIO: &str = "wakeword-audio";
/// A German Windows voice (OneCore), for read-aloud; not on the CI runners.
pub const ONECORE_DE: &str = "onecore-de";
/// The local voices (packages `tts-pocket-mimi`, `-de`, `-en`); not published yet, so not
/// on the CI runners. Point `EMBERWICK_MODELS_DIR` at a folder that has them.
pub const POCKET_TTS: &str = "pocket-tts";

/// Whether every `(group, path)` of `needs` exists. If not, the calling test
/// should return early; the skip is reported, or the test panics if a missing
/// file belongs to a required group.
#[track_caller]
pub fn available(needs: &[(&str, &Path)]) -> bool {
    files::init_for_tests();
    // Outside the test roots counts as missing: such a file could not be used anyway.
    let missing: Vec<(&str, &Path)> = needs
        .iter()
        .copied()
        .filter(|(_, p)| !files::exists(p).unwrap_or(false))
        .collect();
    if missing.is_empty() {
        return true;
    }
    let list = missing
        .iter()
        .map(|(g, p)| format!("{g}: {}", p.display()))
        .collect::<Vec<_>>()
        .join(", ");
    let groups: Vec<&str> = missing.iter().map(|(g, _)| *g).collect();
    skip(&groups, &list, std::panic::Location::caller());
    false
}

/// Like [`available`] for something that is not a file, such as an installed
/// voice: `present` says whether it is there, `what` names it in the report.
#[track_caller]
pub fn present(group: &str, what: &str, present: bool) -> bool {
    if !present {
        files::init_for_tests();
        skip(
            &[group],
            &format!("{group}: {what}"),
            std::panic::Location::caller(),
        );
    }
    present
}

fn skip(groups: &[&str], list: &str, caller: &std::panic::Location<'_>) {
    let test = test_name(caller.file());
    let require = std::env::var(ENV_REQUIRE).unwrap_or_default();
    if let Some(group) = groups.iter().find(|g| is_required(&require, g)) {
        panic!("{test}: fehlt, obwohl {ENV_REQUIRE} „{group}“ verlangt: {list}");
    }
    eprintln!("übersprungen: {test}, fehlt {list}");
    if let Some(log) = std::env::var_os(ENV_SKIP_LOG).filter(|v| !v.is_empty()) {
        let line = format!("{test}\t{list}\n");
        let _ = files::append_user_file(log, line);
    }
}

fn is_required(require: &str, group: &str) -> bool {
    require
        .split(',')
        .map(str::trim)
        .any(|g| g == group || g == "all")
}

/// libtest runs every test on a thread named after the test; the caller's file
/// tells which test binary it is.
fn test_name(file: &str) -> String {
    let file = file.replace('\\', "/");
    match std::thread::current().name() {
        Some(name) if name != "main" => format!("{file}: {name}"),
        _ => file,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn required_groups_come_from_a_list() {
        assert!(is_required("ort, ocr", "ocr"));
        assert!(is_required("all", "parakeet"));
        assert!(!is_required("ort,ocr", "vad"));
        assert!(!is_required("", "ort"));
    }

    #[test]
    fn present_files_need_no_skip() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        assert!(available(&[(ORT, here)]));
    }

    #[test]
    fn skip_names_the_test() {
        let name = test_name(r"crates\core\src\test_assets.rs");
        assert!(name.starts_with("crates/core/src/test_assets.rs"), "{name}");
    }
}
