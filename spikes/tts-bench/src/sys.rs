//! Process memory (private bytes, working set) and CPU time counters.

use serde::{Deserialize, Serialize};
use windows_sys::Win32::Foundation::FILETIME;
use windows_sys::Win32::System::ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX};
use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes, GetSystemTimes};

const MB: f64 = 1024.0 * 1024.0;

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Mem {
    pub private_mb: f64,
    pub working_set_mb: f64,
    pub peak_private_mb: f64,
    pub peak_working_set_mb: f64,
}

pub fn mem() -> Mem {
    let mut c: PROCESS_MEMORY_COUNTERS_EX = unsafe { std::mem::zeroed() };
    c.cb = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: the EX struct starts with the plain struct; psapi checks `cb`.
    let ok = unsafe {
        GetProcessMemoryInfo(GetCurrentProcess(), &mut c as *mut _ as *mut PROCESS_MEMORY_COUNTERS, c.cb)
    };
    if ok == 0 {
        return Mem::default();
    }
    Mem {
        private_mb: c.PrivateUsage as f64 / MB,
        working_set_mb: c.WorkingSetSize as f64 / MB,
        peak_private_mb: c.PeakPagefileUsage as f64 / MB,
        peak_working_set_mb: c.PeakWorkingSetSize as f64 / MB,
    }
}

fn ft(f: &FILETIME) -> u64 {
    ((f.dwHighDateTime as u64) << 32) | f.dwLowDateTime as u64
}

/// CPU time of this process and of the whole machine, in 100 ns units.
#[derive(Clone, Copy)]
pub struct CpuStamp {
    pub own: u64,
    sys_total: u64,
    sys_idle: u64,
    wall: std::time::Instant,
}

pub fn cpu_stamp() -> CpuStamp {
    let z = FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 };
    let (mut idle, mut kernel, mut user) = (z, z, z);
    let (mut c, mut e, mut pk, mut pu) = (z, z, z, z);
    unsafe {
        GetSystemTimes(&mut idle, &mut kernel, &mut user);
        GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut pk, &mut pu);
    }
    // System kernel time includes idle time.
    CpuStamp { own: ft(&pk) + ft(&pu), sys_total: ft(&kernel) + ft(&user), sys_idle: ft(&idle), wall: std::time::Instant::now() }
}

#[derive(Debug, Clone, Copy, Serialize)]
pub struct CpuUsage {
    pub wall_s: f64,
    pub own_cpu_s: f64,
    /// Own CPU time / wall time: 100 % = one core fully busy.
    pub own_pct_of_core: f64,
    /// Own CPU time / (wall time × logical cores).
    pub own_pct_of_machine: f64,
    /// Busy share of the whole machine, including other processes.
    pub machine_busy_pct: f64,
}

pub fn cpu_since(a: CpuStamp) -> CpuUsage {
    let b = cpu_stamp();
    let wall = b.wall.duration_since(a.wall).as_secs_f64().max(1e-9);
    let own = (b.own - a.own) as f64 / 1e7;
    let total = (b.sys_total - a.sys_total).max(1) as f64;
    let busy = total - (b.sys_idle - a.sys_idle) as f64;
    let cores = logical_cores() as f64;
    CpuUsage {
        wall_s: wall,
        own_cpu_s: own,
        own_pct_of_core: 100.0 * own / wall,
        own_pct_of_machine: 100.0 * own / (wall * cores),
        machine_busy_pct: 100.0 * busy / total,
    }
}

pub fn logical_cores() -> usize {
    std::thread::available_parallelism().map(|n| n.get()).unwrap_or(1)
}
