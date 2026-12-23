// Embeds the manifest (asInvoker, Common Controls 6, per-monitor DPI) and the icon
// and version resources into emberwick-setup.exe.

use std::path::{Path, PathBuf};

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let rc = dir.join("res").join("emberwick-setup.rc");
    let manifest = dir.join("res").join("setup.manifest");
    let icon = dir.join("../emberwick/res/emberwick.ico");
    for p in [&rc, &manifest, &icon] {
        println!("cargo:rerun-if-changed={}", p.display());
    }
    // Every linked target gets the manifest, test harnesses included: Windows'
    // installer detection elevates any exe without one whose name contains
    // "setup", and the tests are emberwick_setup-<hash>.exe.
    println!("cargo:rustc-link-arg=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg=/MANIFESTINPUT:{}",
        manifest_for_target(&manifest).display()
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
    // rc.exe wants forward slashes in a quoted macro.
    let icon = icon.display().to_string().replace('\\', "/");
    let macros = [
        format!("APP_VERSION_BIN={bin}"),
        format!("APP_VERSION_STR=\"{version}\""),
        format!("APP_ICON=\"{icon}\""),
    ];
    embed_resource::compile_for(&rc, ["emberwick-setup"], &macros)
        .manifest_optional()
        .expect("compiling res/emberwick-setup.rc");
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
