//! Embeds icon, version info and manifest into `emberwick-runtime.exe` only: the library
//! that `emberwick.exe` links gets none of it.

#[path = "../fluent/build/resources.rs"]
mod resources;

use std::path::PathBuf;

fn main() {
    let dir = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    // The flame of emberwick.exe, like the runtime manager: one product family.
    resources::embed(
        &dir.join("res").join("emberwick-runtime.rc"),
        &dir.join("../../apps/emberwick/res/emberwick.ico"),
        &dir.join("res").join("emberwick-runtime.manifest"),
    );
}
