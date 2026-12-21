//! Circle to Search worker (`cts.exe --circle`): capture, glowing overlay,
//! circling, OCR text selection, Google Lens. Phase 3.

use crate::worker::{self, Ipc};

pub fn run(ipc: &Ipc, _via: &str) -> i32 {
    worker::placeholder_loop(ipc, 3000)
}
