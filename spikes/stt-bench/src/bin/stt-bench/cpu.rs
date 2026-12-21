//! Machine-wide CPU usage during a measurement window.
//!
//! Other builds/benchmarks may run on the same machine; recording how busy
//! the *other* processes were lets us judge whether a timing is trustworthy.

use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, GetProcessTimes, GetSystemTimes, SetPriorityClass, ABOVE_NORMAL_PRIORITY_CLASS,
};

fn ft(f: &FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

#[derive(Clone, Copy)]
pub struct CpuStamp {
    idle: u64,
    total: u64,
    own: u64,
}

pub fn stamp() -> CpuStamp {
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut idle, mut kernel, mut user) = (z, z, z);
    let (mut c, mut e, mut pk, mut pu) = (z, z, z, z);
    unsafe {
        GetSystemTimes(&mut idle, &mut kernel, &mut user);
        GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut pk, &mut pu);
    }
    // System kernel time includes idle time.
    CpuStamp { idle: ft(&idle), total: ft(&kernel) + ft(&user), own: ft(&pk) + ft(&pu) }
}

/// Returns (busy % of all cores, % used by other processes).
pub fn usage_since(a: CpuStamp) -> (f64, f64) {
    let b = stamp();
    let total = (b.total - a.total).max(1) as f64;
    let busy = total - (b.idle - a.idle) as f64;
    let own = (b.own - a.own) as f64;
    (100.0 * busy / total, 100.0 * (busy - own).max(0.0) / total)
}

/// ggml's worker threads spin on barriers between operations; if another
/// process takes cores away, one descheduled worker stalls all others and a
/// decode can take several times longer (3-6x measured). Above-normal priority keeps our threads on
/// the cores. The real assistant is interactive, so it may do the same.
pub fn raise_priority() {
    unsafe {
        SetPriorityClass(GetCurrentProcess(), ABOVE_NORMAL_PRIORITY_CLASS);
    }
}
