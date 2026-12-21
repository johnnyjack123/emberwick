//! Assistant worker (`cts.exe --assist`): the pill above the taskbar with
//! dictation, optional screen context and streamed answers. Phase 4.

use crate::worker::{self, Ipc};

pub fn run(ipc: &Ipc, _via: &str) -> i32 {
    worker::placeholder_loop(ipc, 3000)
}
