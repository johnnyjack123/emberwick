//! What the Slint apps (the client app and the runtime manager) share: the Fluent theme
//! tokens and widgets in `ui/` (imported as `@fluent/theme.slint` and
//! `@fluent/widgets.slint`), and the Win32 chrome Slint does not cover: window handle,
//! icon, title bar colours, single instance, process memory. Plus development aids:
//! synthetic input with snapshots, first-frame timing and a watchdog.
//!
//! Build scripts add the library path and embed resources with `build/support.rs`
//! (`#[path]`-included, since build scripts cannot depend on this crate cheaply).

pub mod bench;
pub mod instance;
pub mod rows;
pub mod script;
pub mod translations;
pub mod win;

/// The library name the build scripts map to [`UI_DIR`]: `import { Theme } from "@fluent/theme.slint";`.
pub const LIBRARY: &str = "fluent";
/// The shared `.slint` files.
pub const UI_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/ui");
