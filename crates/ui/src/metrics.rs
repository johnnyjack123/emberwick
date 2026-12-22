//! Startup marks, frame pacing statistics and memory counters.

use std::fmt::Write as _;

use windows::Win32::Foundation::FILETIME;
use windows::Win32::Graphics::Dxgi::{
    DXGI_MEMORY_SEGMENT_GROUP_LOCAL, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL,
    DXGI_QUERY_VIDEO_MEMORY_INFO, IDXGIAdapter3,
};
use windows::Win32::System::Performance::{QueryPerformanceCounter, QueryPerformanceFrequency};
use windows::Win32::System::ProcessStatus::{
    GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
};
use windows::Win32::System::SystemInformation::GetSystemTimePreciseAsFileTime;
use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};

fn filetime_u64(ft: FILETIME) -> u64 {
    ((ft.dwHighDateTime as u64) << 32) | ft.dwLowDateTime as u64
}

/// Milliseconds since the kernel created this process. Using the process
/// creation time (not `main`) includes loader + CRT init, which is what the
/// user perceives after the resident process spawns `--circle`.
pub fn ms_since_process_start() -> f64 {
    unsafe {
        let (mut c, mut e, mut k, mut u) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        if GetProcessTimes(GetCurrentProcess(), &mut c, &mut e, &mut k, &mut u).is_err() {
            return f64::NAN;
        }
        let now = GetSystemTimePreciseAsFileTime();
        (filetime_u64(now).saturating_sub(filetime_u64(c))) as f64 / 10_000.0
    }
}

/// Monotonic seconds (QPC). All animation timestamps use this clock.
pub fn now_s() -> f64 {
    unsafe {
        let mut f = 0i64;
        let mut c = 0i64;
        let _ = QueryPerformanceFrequency(&mut f);
        let _ = QueryPerformanceCounter(&mut c);
        c as f64 / f as f64
    }
}

#[derive(Default)]
pub struct Marks {
    pub entries: Vec<(String, f64)>,
}

impl Marks {
    pub fn mark(&mut self, name: &str) {
        self.entries
            .push((name.to_string(), ms_since_process_start()));
    }

    pub fn get(&self, name: &str) -> Option<f64> {
        self.entries
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| *v)
    }

    pub fn report(&self) -> String {
        let mut s = String::new();
        let mut prev = 0.0;
        for (name, t) in &self.entries {
            let _ = writeln!(s, "  {:<28} {:>8.1} ms  (+{:>6.1})", name, t, t - prev);
            prev = *t;
        }
        s
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MemInfo {
    pub working_set: usize,
    pub peak_working_set: usize,
    pub private_bytes: usize,
    pub peak_private_bytes: usize,
}

pub fn mem_info() -> MemInfo {
    unsafe {
        let mut pmc = PROCESS_MEMORY_COUNTERS_EX {
            cb: std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32,
            ..Default::default()
        };
        let _ = GetProcessMemoryInfo(
            GetCurrentProcess(),
            &mut pmc as *mut _ as *mut PROCESS_MEMORY_COUNTERS,
            pmc.cb,
        );
        MemInfo {
            working_set: pmc.WorkingSetSize,
            peak_working_set: pmc.PeakWorkingSetSize,
            private_bytes: pmc.PrivateUsage,
            // PeakPagefileUsage is the peak commit charge, i.e. peak private bytes.
            peak_private_bytes: pmc.PeakPagefileUsage,
        }
    }
}

impl std::fmt::Display for MemInfo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mb = |v: usize| v as f64 / (1024.0 * 1024.0);
        write!(
            f,
            "WS {:.1} MB (peak {:.1}), private {:.1} MB (peak {:.1})",
            mb(self.working_set),
            mb(self.peak_working_set),
            mb(self.private_bytes),
            mb(self.peak_private_bytes)
        )
    }
}

/// Per-process GPU memory as reported by DXGI. On the Snapdragon (UMA) the
/// "non-local" segment is system RAM that is not part of the private bytes.
pub fn gpu_mem(adapter: &IDXGIAdapter3) -> (u64, u64) {
    unsafe {
        let mut local = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let mut nonlocal = DXGI_QUERY_VIDEO_MEMORY_INFO::default();
        let _ = adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_LOCAL, &mut local);
        let _ = adapter.QueryVideoMemoryInfo(0, DXGI_MEMORY_SEGMENT_GROUP_NON_LOCAL, &mut nonlocal);
        (local.CurrentUsage, nonlocal.CurrentUsage)
    }
}

/// Frame-to-frame intervals and CPU cost per frame.
#[derive(Debug, Default)]
pub struct FrameStats {
    pub intervals_ms: Vec<f32>,
    pub cpu_ms: Vec<f32>,
    last_start: Option<f64>,
}

impl FrameStats {
    /// `continuous` must be false for the first frame after an idle period,
    /// otherwise the idle gap would be counted as a dropped frame.
    pub fn frame_start(&mut self, now: f64, continuous: bool) {
        if let (Some(prev), true) = (self.last_start, continuous) {
            self.intervals_ms.push(((now - prev) * 1000.0) as f32);
        }
        self.last_start = Some(now);
    }

    pub fn frame_cpu(&mut self, ms: f32) {
        self.cpu_ms.push(ms);
    }

    pub fn report(&self, refresh_hz: f64) -> String {
        let mut s = String::new();
        if self.intervals_ms.is_empty() {
            return "  (no continuous frames)\n".into();
        }
        let period = 1000.0 / refresh_hz as f32;
        let st = stats(&self.intervals_ms);
        let missed = self
            .intervals_ms
            .iter()
            .filter(|&&v| v > period * 1.5)
            .count();
        let _ = writeln!(
            s,
            "  frames {}  interval mean {:.2} ms  p50 {:.2}  p95 {:.2}  p99 {:.2}  max {:.2}  (target {:.2} ms @ {:.1} Hz)",
            self.intervals_ms.len() + 1,
            st.0,
            st.1,
            st.2,
            st.3,
            st.4,
            period,
            refresh_hz
        );
        let _ = writeln!(
            s,
            "  intervals > 1.5x refresh period (missed vsync): {}",
            missed
        );
        if !self.cpu_ms.is_empty() {
            let c = stats(&self.cpu_ms);
            let _ = writeln!(
                s,
                "  CPU per frame (draw+present) mean {:.2} ms  p95 {:.2}  max {:.2}",
                c.0, c.2, c.4
            );
        }
        s
    }
}

/// (mean, p50, p95, p99, max)
fn stats(v: &[f32]) -> (f32, f32, f32, f32, f32) {
    let mut s = v.to_vec();
    s.sort_by(|a, b| a.partial_cmp(b).unwrap());
    let pct = |p: f32| s[((s.len() - 1) as f32 * p).round() as usize];
    let mean = s.iter().sum::<f32>() / s.len() as f32;
    (mean, pct(0.5), pct(0.95), pct(0.99), *s.last().unwrap())
}

fn dwm_timing() -> Option<windows::Win32::Graphics::Dwm::DWM_TIMING_INFO> {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::Graphics::Dwm::{DWM_TIMING_INFO, DwmGetCompositionTimingInfo};
    unsafe {
        let mut ti = DWM_TIMING_INFO {
            cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32,
            ..Default::default()
        };
        DwmGetCompositionTimingInfo(HWND::default(), &mut ti).ok()?;
        Some(ti)
    }
}

/// Current DWM composition rate. Dynamic-refresh panels switch between 60
/// and 120 Hz on their own; sample it while animating.
pub fn refresh_hz() -> f64 {
    match dwm_timing() {
        Some(ti) if ti.rateRefresh.uiDenominator != 0 => {
            ti.rateRefresh.uiNumerator as f64 / ti.rateRefresh.uiDenominator as f64
        }
        _ => 60.0,
    }
}

/// DWM's running count of display refreshes. While the display is off or
/// the session is locked it advances only a few times per second (and DWM
/// throttles presents to match), so its growth over a run tells whether the
/// frame timings measured in that run mean anything.
pub fn display_refresh_count() -> Option<u64> {
    dwm_timing().map(|ti| ti.cRefresh)
}

/// Percentile summary (mean, p50, p95, p99, max) of a sample set.
pub fn summary(v: &[f32]) -> Option<(f32, f32, f32, f32, f32)> {
    (!v.is_empty()).then(|| stats(v))
}
