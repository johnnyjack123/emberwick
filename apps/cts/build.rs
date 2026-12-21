// Embeds app.manifest (its <msix> element links the exe to the sparse package, which
// the Copilot key provider requires) and the icon/version resources.
fn main() {
    let dir =
        std::path::PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    println!("cargo:rerun-if-changed=app.manifest");
    println!("cargo:rerun-if-changed=res/cts.rc");
    println!("cargo:rerun-if-changed=res/cts.ico");
    println!("cargo:rustc-link-arg-bins=/MANIFEST:EMBED");
    println!(
        "cargo:rustc-link-arg-bins=/MANIFESTINPUT:{}",
        dir.join("app.manifest").display()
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
        format!("CTS_VERSION_BIN={bin}"),
        format!("CTS_VERSION_STR=\"{version}\""),
    ];
    embed_resource::compile(dir.join("res").join("cts.rc"), &macros)
        .manifest_optional()
        .expect("compiling res/cts.rc");
}
