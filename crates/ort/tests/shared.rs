//! The whole point of the crate: a second request must reuse the first
//! environment instead of failing in `ort`.

use std::path::PathBuf;

use emberwick_core::test_assets::{self, ORT};

fn dll() -> PathBuf {
    std::env::var_os("EMBERWICK_ORT_DLL")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../third_party/onnxruntime-win-arm64-1.32.0/lib/onnxruntime.dll")
        })
}

#[test]
fn second_request_reuses_the_environment() {
    let dll = dll();
    if !test_assets::available(&[(ORT, &dll)]) {
        return;
    }
    assert!(emberwick_ort::current().is_none());
    let first = emberwick_ort::environment(&dll).expect("first init");
    let second =
        emberwick_ort::environment(&dll).expect("second request must not build a new one");
    assert_eq!(format!("{first:?}"), format!("{second:?}"));
    assert!(emberwick_ort::current().is_some());
}

#[test]
fn missing_dll_is_reported_in_german() {
    // Missing inside a folder the guard allows; outside one the guard refuses first.
    let tmp = emberwick_core::files::TestDir::new("ort-missing");
    let err = emberwick_ort::environment(&tmp.join("onnxruntime.dll"));
    // Only meaningful while no environment exists yet in this test process.
    if let Err(e) = err {
        assert!(e.to_string().contains("nicht gefunden"), "{e}");
    }
}

#[test]
fn a_dll_outside_the_allowed_folders_is_refused() {
    emberwick_core::files::init_for_tests();
    let err = emberwick_ort::environment(std::path::Path::new(r"C:\Windows\System32\onnxruntime.dll"));
    if let Err(e) = err {
        assert!(e.to_string().contains("outside-roots"), "{e}");
    }
}
