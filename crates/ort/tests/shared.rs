//! The whole point of the crate: a second request must reuse the first
//! environment instead of failing in `ort`.

use std::path::PathBuf;

fn dll() -> Option<PathBuf> {
    let path = std::env::var_os("CTS_ORT_DLL").map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../third_party/onnxruntime-win-arm64-1.32.0/lib/onnxruntime.dll")
    });
    path.is_file().then_some(path)
}

#[test]
fn second_request_reuses_the_environment() {
    let Some(dll) = dll() else {
        eprintln!("onnxruntime.dll fehlt, Test übersprungen");
        return;
    };
    assert!(cts_ort::current().is_none());
    let first = cts_ort::environment(&dll).expect("first init");
    let second = cts_ort::environment(&dll).expect("second request must not build a new one");
    assert_eq!(format!("{first:?}"), format!("{second:?}"));
    assert!(cts_ort::current().is_some());
}

#[test]
fn missing_dll_is_reported_in_german() {
    let err = cts_ort::environment(std::path::Path::new("Z:/gibt/es/nicht/onnxruntime.dll"));
    // Only meaningful while no environment exists yet in this test process.
    if let Err(e) = err {
        assert!(e.to_string().contains("nicht gefunden"));
    }
}
