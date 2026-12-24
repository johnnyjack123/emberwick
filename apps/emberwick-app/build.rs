//! Compiles the Slint UI, generates the settings schema from the config source and
//! embeds icon, version info and manifest.

#[path = "build/schema.rs"]
mod schema;

use std::path::{Path, PathBuf};

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));

    generate_schema(&dir, &out);

    // German is the source language of the .slint files; English comes from the
    // bundled .po file. Without a per-component context one msgid serves every file.
    // `@fluent/…`: theme and widgets shared with the runtime manager (crates/fluent).
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_library_paths(std::collections::HashMap::from([(
            "fluent".to_string(),
            dir.join("../../crates/fluent/ui"),
        )]))
        .with_bundled_translations(dir.join("translations"))
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config(dir.join("ui").join("app.slint"), config)
        .expect("compiling the Slint UI");

    embed_resources(&dir);
}

// A build script: reads the source of the settings and writes into OUT_DIR, at build time.
#[allow(clippy::disallowed_methods)]
fn generate_schema(dir: &Path, out: &Path) {
    let config_rs = dir.join("../../crates/core/src/config.rs");
    println!("cargo:rerun-if-changed={}", config_rs.display());
    println!("cargo:rerun-if-changed=build/schema.rs");
    // fsguard: allow(build script: the source of the settings)
    let src = std::fs::read_to_string(&config_rs).expect("reading crates/core/src/config.rs");
    let parsed = schema::parse(&src);
    // fsguard: allow(build script: writes into OUT_DIR)
    std::fs::write(out.join("config_schema.rs"), schema::to_rust(&parsed))
        .expect("writing config_schema.rs");
}

fn embed_resources(dir: &Path) {
    let rc = dir.join("res").join("emberwick-app.rc");
    let icon = dir.join("../emberwick/res/emberwick.ico");
    let manifest = dir.join("res").join("emberwick-app.manifest");
    for p in [&rc, &icon, &manifest] {
        println!("cargo:rerun-if-changed={}", p.display());
    }
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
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
    // The icon is shared with emberwick.exe; rc.exe wants forward slashes in a quoted macro.
    let icon = icon.display().to_string().replace('\\', "/");
    let macros = [
        format!("APP_VERSION_BIN={bin}"),
        format!("APP_VERSION_STR=\"{version}\""),
        format!("APP_ICON=\"{icon}\""),
    ];
    embed_resource::compile(&rc, &macros)
        .manifest_optional()
        .expect("compiling res/emberwick-app.rc");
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
