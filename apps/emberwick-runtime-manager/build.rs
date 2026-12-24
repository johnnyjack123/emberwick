//! Compiles the Slint UI (with the theme and widgets of `crates/fluent`) and embeds icon,
//! version info and manifest.

#[path = "../../crates/fluent/build/resources.rs"]
mod resources;

use std::path::PathBuf;

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    // German is the source language of the .slint files; English comes from the
    // bundled .po file. Without a per-component context one msgid serves every file.
    let config = slint_build::CompilerConfiguration::new()
        .with_style("fluent".into())
        .with_library_paths(std::collections::HashMap::from([(
            "fluent".to_string(),
            dir.join("../../crates/fluent/ui"),
        )]))
        .with_bundled_translations(dir.join("translations"))
        .with_default_translation_context(slint_build::DefaultTranslationContext::None);
    slint_build::compile_with_config(dir.join("ui").join("main.slint"), config)
        .expect("compiling the Slint UI");

    // The flame of emberwick.exe: the runtime belongs to the same product.
    resources::embed(
        &dir.join("res").join("emberwick-runtime-manager.rc"),
        &dir.join("../emberwick/res/emberwick.ico"),
        &dir.join("res").join("emberwick-runtime-manager.manifest"),
    );
}
