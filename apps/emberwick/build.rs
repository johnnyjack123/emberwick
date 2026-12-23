use std::path::{Path, PathBuf};

// Embeds app.manifest (its <msix> element links the exe to the sparse package, which
// the Copilot key provider requires) and the icon/version resources.
fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=res/emberwick.rc");
    println!("cargo:rerun-if-changed=res/emberwick.ico");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
        manifest_for_target(&dir.join("app.manifest")).display()
    );

    let version = std::env::var("CARGO_PKG_VERSION").expect("CARGO_PKG_VERSION");
    let mut parts: Vec<u32> = version
        .split(['.', '-', '+'])
        .take(3)
        .map(|p| p.parse().unwrap_or(0))
        .collect();
    parts.resize(4, 0);
    let bin = parts
        .iter()
        .map(u32::to_string)
        .collect::<Vec<_>>()
        .join(",");
    let macros = [
        format!("APP_VERSION_BIN={bin}"),
        format!("APP_VERSION_STR=\"{version}\""),
    ];
    embed_resource::compile(dir.join("res").join("emberwick.rc"), &macros)
        .manifest_optional()
        .expect("compiling res/emberwick.rc");
}

/// The checked-in manifest names arm64; other targets get their own architecture,
/// since side-by-side activation may refuse a manifest that names another one.
// A build script: reads the checked-in manifest and writes into OUT_DIR, at build time.
#[allow(clippy::disallowed_methods)]
fn manifest_for_target(src: &Path) -> PathBuf {
    let arch = match std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() {
        Ok("x86_64") => "amd64",
        Ok("x86") => "x86",
        _ => "arm64",
    };
    // fsguard: allow(build script: the checked-in manifest)
    let text = std::fs::read_to_string(src).expect("reading the manifest");
    let text = text.replacen(
        "processorArchitecture=\"arm64\"",
        &format!("processorArchitecture=\"{arch}\""),
        1,
    );
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"))
        .join(src.file_name().expect("manifest file name"));
    // fsguard: allow(build script: writes into OUT_DIR)
    std::fs::write(&out, text).expect("writing the manifest");
    out
}
