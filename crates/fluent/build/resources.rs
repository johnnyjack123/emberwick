// Shared by the build scripts of the Slint apps (`#[path]`-included): icon, version info
// and manifest of the exe. Build scripts read the checked-in sources and write into
// OUT_DIR at build time, outside the guard.
#![allow(clippy::disallowed_methods)]

use std::path::{Path, PathBuf};

/// Compiles `rc` with the version of the package and `icon`, and embeds `manifest`.
pub fn embed(rc: &Path, icon: &Path, manifest: &Path) {
    for p in [rc, icon, manifest] {
        println!("cargo:rerun-if-changed={}", p.display());
    }
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
        manifest_for_target(manifest).display()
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
    embed_resource::compile(rc, &macros)
        .manifest_optional()
        .expect("compiling the resource script");
}

/// The checked-in manifest names arm64; other targets get their own architecture,
/// since side-by-side activation may refuse a manifest that names another one.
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
