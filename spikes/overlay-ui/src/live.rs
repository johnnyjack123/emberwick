//! Process-level runners: live windows (with measurements) and offscreen snapshots.

use std::fmt::Write as _;
use std::time::Duration;

use windows::Win32::Foundation::{COLORREF, HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::D2D1_ALPHA_MODE_IGNORE;
use windows::Win32::Graphics::Dwm::*;
use windows::Win32::UI::Controls::MARGINS;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::Win32::UI::Input::Pointer::EnableMouseInPointer;
use windows::Win32::UI::WindowsAndMessaging::*;
use windows::core::{BOOL, Result, w};
use windows_numerics::Vector2;

use crate::Args;
use crate::capture::{self, Captured};
use crate::overlay::{OverlayScene, SimEvent, demo_script};
use crate::pill::{self, PillScene};
use crate::ui::gfx::{Gfx, v2, write_png};
use crate::ui::metrics::{FrameStats, Marks, MemInfo, gpu_mem, mem_info, now_s};
use crate::ui::surface::WindowSurface;
use crate::ui::theme::Mode;
use crate::ui::window::{self, Event, WinFlags};
use crate::ui::{self, Wake};

/// Hard stop for demo runs: even if the UI thread hangs, the process (and its
/// topmost window) disappears after this many seconds.
fn arm_watchdog(secs: f64) {
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_secs_f64(secs));
        eprintln!("watchdog: forced exit after {secs} s");
        std::process::exit(3);
    });
}

fn refresh_hz() -> f64 {
    unsafe {
        let mut ti = DWM_TIMING_INFO { cbSize: std::mem::size_of::<DWM_TIMING_INFO>() as u32, ..Default::default() };
        if DwmGetCompositionTimingInfo(HWND::default(), &mut ti).is_ok() && ti.rateRefresh.uiDenominator != 0 {
            ti.rateRefresh.uiNumerator as f64 / ti.rateRefresh.uiDenominator as f64
        } else {
            60.0
        }
    }
}

fn set_dwm<T>(hwnd: HWND, attr: DWMWINDOWATTRIBUTE, v: T) -> Result<()> {
    unsafe { DwmSetWindowAttribute(hwnd, attr, &v as *const T as *const _, std::mem::size_of::<T>() as u32) }
}

fn mb(v: u64) -> f64 {
    v as f64 / (1024.0 * 1024.0)
}

fn px_rect(r: windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F, scale: f32, maxw: u32, maxh: u32) -> RECT {
    RECT {
        left: ((r.left * scale).floor() as i32).clamp(0, maxw as i32),
        top: ((r.top * scale).floor() as i32).clamp(0, maxh as i32),
        right: ((r.right * scale).ceil() as i32).clamp(0, maxw as i32),
        bottom: ((r.bottom * scale).ceil() as i32).clamp(0, maxh as i32),
    }
}

fn mean_luma(px: &(u32, u32, u32, Vec<u8>)) -> f64 {
    let (w, h, pitch, data) = px;
    let mut sum = 0.0;
    for y in 0..*h as usize {
        for x in 0..*w as usize {
            let i = y * *pitch as usize + x * 4;
            sum += 0.0722 * data[i] as f64 + 0.7152 * data[i + 1] as f64 + 0.2126 * data[i + 2] as f64;
        }
    }
    sum / (*w as f64 * *h as f64)
}

// =====================================================================
// Circle to Search overlay
// =====================================================================

pub fn overlay_snapshot(args: &Args) -> Result<()> {
    let mon = window::primary_monitor();
    let gfx = Gfx::new()?;
    let (pw, ph) = ((mon.rect.right - mon.rect.left) as u32, (mon.rect.bottom - mon.rect.top) as u32);
    let dpi = mon.dpi as f32;
    let theme = args.theme();
    let bg = if args.plain_bg {
        // Background without text/vector content, so --mem-trace sees the
        // overlay's own allocations and not ones the desktop mock-up triggered.
        let b = gfx.create_target_bitmap(pw, ph, dpi)?;
        unsafe {
            gfx.dc.SetTarget(&b);
            gfx.dc.BeginDraw();
            gfx.dc.Clear(Some(&crate::ui::theme::rgba(0x203040, 1.0)));
            gfx.dc.EndDraw(None, None)?;
        }
        b
    } else if args.real_screen {
        let cap = capture::capture_monitor(&gfx, mon.handle)?;
        capture::captured_bitmap(&gfx, &cap, dpi)?
    } else {
        capture::synthetic_desktop(&gfx, pw, ph, dpi, theme.mode)?
    };
    let target = gfx.create_target_bitmap(pw, ph, dpi)?;
    let mut scene = OverlayScene::new(&gfx, bg, pw, ph, dpi, theme, 0.0)?;
    let script = demo_script(scene.w, scene.h);
    unsafe {
        gfx.dc.SetTarget(&target);
        gfx.dc.SetDpi(dpi, dpi);
        gfx.dc.BeginDraw();
        scene.prepare_deferred(&gfx)?;
        gfx.dc.EndDraw(None, None)?;
    }
    // Same fixed-step simulation the live loop does, so hover followers match.
    let mut si = 0;
    let mut t: f64 = 0.0;
    loop {
        let step_t = t.min(args.at);
        while si < script.len() && script[si].0 <= step_t {
            if !matches!(script[si].1, SimEvent::Escape) {
                scene.apply(&script[si].1, script[si].0);
            }
            si += 1;
        }
        scene.update(step_t);
        if t >= args.at {
            break;
        }
        t += 1.0 / 120.0;
    }
    if args.mem_trace {
        return mem_trace(&gfx, &mut scene, &script, &target);
    }
    let t0 = now_s();
    unsafe {
        gfx.dc.BeginDraw();
        scene.draw(&gfx, args.at)?;
        gfx.dc.EndDraw(None, None)?;
    }
    let draw_ms = (now_s() - t0) * 1000.0;
    let crop = args.crop.map(|(x, y, w, h)| RECT { left: x, top: y, right: x + w, bottom: y + h });
    let path = args.snapshot.as_deref().unwrap();
    gfx.save_png(&target, path, crop)?;
    println!("snapshot {} at t={:.2}s ({}x{} @ {} dpi, theme {:?}, first-draw {:.1} ms)", path, args.at, pw, ph, mon.dpi, args.theme().mode, draw_ms);
    Ok(())
}

/// Renders the whole demo offscreen at 60 fps and prints where private bytes
/// jump. Lets us bisect memory growth without putting windows on screen.
fn mem_trace(gfx: &Gfx, scene: &mut OverlayScene, script: &[(f64, SimEvent)], target: &windows::Win32::Graphics::Direct2D::ID2D1Bitmap1) -> Result<()> {
    let mut si = 0;
    let mut prev_regions = regions();
    let mut last = mem_info().private_bytes;
    println!("t=0.000 private {:.1} MB", last as f64 / 1048576.0);
    for f in 0..=270 {
        let t = f as f64 / 60.0;
        while si < script.len() && script[si].0 <= t {
            if !matches!(script[si].1, SimEvent::Escape) {
                scene.apply(&script[si].1, script[si].0);
            }
            si += 1;
        }
        scene.update(t);
        unsafe {
            gfx.dc.SetTarget(target);
            gfx.dc.BeginDraw();
            scene.draw(gfx, t)?;
            gfx.dc.EndDraw(None, None)?;
        }
        let m = mem_info().private_bytes;
        if m.abs_diff(last) > 32 * 1024 * 1024 {
            let now_regions = regions();
            for r in &now_regions {
                if r.2 >= 4 << 20 && !prev_regions.iter().any(|p| p.0 == r.0 && p.2 == r.2) {
                    println!("  new committed region {:#x} size {:.1} MB type {:#x} protect {:#x} alloc_base {:#x}", r.0, r.2 as f64 / 1048576.0, r.3, r.4, r.1);
                }
            }
        }
        prev_regions = regions();
        if m.abs_diff(last) > 512 * 1024 {
            println!("t={t:.3} private {:.1} MB ({:+.1})", m as f64 / 1048576.0, (m as f64 - last as f64) / 1048576.0);
            last = m;
        }
    }
    println!("end private {:.1} MB, {}", last as f64 / 1048576.0, mem_info());
    Ok(())
}

/// (base, allocation base, size, type, protect) of committed regions, merged per allocation.
fn regions() -> Vec<(usize, usize, usize, u32, u32)> {
    use windows::Win32::System::Memory::{MEMORY_BASIC_INFORMATION, MEM_COMMIT, VirtualQuery};
    let mut out: Vec<(usize, usize, usize, u32, u32)> = Vec::new();
    let mut addr = 0usize;
    loop {
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        let n = unsafe { VirtualQuery(Some(addr as *const _), &mut mbi, size_of::<MEMORY_BASIC_INFORMATION>()) };
        if n == 0 {
            break;
        }
        if mbi.State == MEM_COMMIT {
            let ab = mbi.AllocationBase as usize;
            if let Some(last) = out.last_mut().filter(|l| l.1 == ab) {
                last.2 += mbi.RegionSize;
            } else {
                out.push((mbi.BaseAddress as usize, ab, mbi.RegionSize, mbi.Type.0, mbi.Protect.0));
            }
        }
        addr = mbi.BaseAddress as usize + mbi.RegionSize;
        if addr >= 0x7FFF_FFFF_0000 {
            break;
        }
    }
    out
}

/// Minimal reproducer for the one-time ~64 MB jump in private bytes seen on
/// the Adreno X1 D3D11 driver: a 200-segment round-capped circle drawn three
/// times onto a screen-sized target. With `warp` the same draws run on the
/// software rasteriser, which does not show the jump, so it is driver memory.
pub fn mem_probe(args: &Args) -> Result<()> {
    let mon = window::primary_monitor();
    let gfx = Gfx::with_driver(args.warp)?;
    let (pw, ph) = ((mon.rect.right - mon.rect.left) as u32, (mon.rect.bottom - mon.rect.top) as u32);
    let dpi = mon.dpi as f32;
    let target = gfx.create_target_bitmap(pw, ph, dpi)?;
    let round = gfx.stroke_style(true, true)?;
    let flat = gfx.stroke_style(false, false)?;
    let n = 200;
    let p = |i: usize| {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        crate::ui::gfx::v2(800.0 + 150.0 * a.cos(), 500.0 + 150.0 * a.sin())
    };
    println!("{} device, {pw}x{ph} @ {dpi} dpi, {n} line segments per frame", if args.warp { "WARP" } else { "hardware" });
    for (name, style) in [("flat caps", &flat), ("round caps", &round)] {
        for frame in 0..3 {
            let before = mem_info().private_bytes;
            unsafe {
                gfx.dc.SetTarget(&target);
                gfx.dc.BeginDraw();
                gfx.dc.Clear(Some(&crate::ui::theme::rgba(0x000000, 1.0)));
                for i in 0..n {
                    gfx.dc.DrawLine(p(i), p(i + 1), gfx.solid(crate::ui::theme::rgba(0xFFFFFF, 1.0)), 4.5, style);
                }
                gfx.dc.EndDraw(None, None)?;
                gfx.d3d_ctx.Flush();
            }
            std::thread::sleep(std::time::Duration::from_millis(50));
            let after = mem_info().private_bytes;
            println!("  {name:10} frame {frame}: private {:+.1} MB (now {:.1} MB)", (after as f64 - before as f64) / 1048576.0, after as f64 / 1048576.0);
        }
    }
    Ok(())
}

pub fn run_overlay(args: &Args, mut marks: Marks) -> Result<()> {
    if args.demo {
        arm_watchdog(6.5);
    }
    let mon = window::primary_monitor();
    let scale = mon.scale();
    let dpi = mon.dpi as f32;
    marks.mark("dpi + monitor query");
    let mem_start = mem_info();

    let gfx = Gfx::new()?;
    marks.mark("D3D11 + D2D + DWrite + DComp");
    let mem_gfx = mem_info();

    let cap: Captured = capture::capture_monitor(&gfx, mon.handle)?;
    marks.mark("screen captured");
    let mem_cap = mem_info();
    let (pw, ph) = (cap.width, cap.height);

    let mut ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOREDIRECTIONBITMAP;
    if args.demo {
        ex |= WS_EX_NOACTIVATE;
    }
    window::set_flags(WinFlags { no_activate: args.demo, ..Default::default() });
    let hwnd = window::create_window(w!("CtsOverlay"), ex, WS_POPUP, mon.rect, IDC_CROSS)?;
    // DWM's default open animation would break the "screen froze" illusion.
    set_dwm(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, BOOL(1))?;
    unsafe { EnableMouseInPointer(true)? };
    marks.mark("window created");

    let surface = WindowSurface::new(&gfx, hwnd, pw, ph, dpi, true)?;
    let shot = capture::captured_bitmap(&gfx, &cap, dpi)?;
    marks.mark("swap chain + DComp visual");

    let theme = args.theme();
    let mut scene = OverlayScene::new(&gfx, shot, pw, ph, dpi, theme.clone(), 0.0)?;
    let script = if args.demo { demo_script(scene.w, scene.h) } else { Vec::new() };
    let mut si = 0;
    let hz = refresh_hz();

    let mut stats = FrameStats::default();
    let mut frame = 0u64;
    let mut peak = MemInfo::default();
    let mut mem_first = MemInfo::default();
    let mut mem_sel = MemInfo::default();
    let mut gpu_first = (0, 0);
    let mut verified = false;
    let mut skip_interval = false;
    let mut destroyed = false;
    let mut verify_report = String::new();
    let mut deferred_ms = 0.0;
    let mut trace = String::new();
    let mut hz_mid = 0.0;
    let mut trace_last = 0usize;

    loop {
        let wake = ui::wait(surface.waitable, !destroyed, 200);
        if !window::pump() {
            break;
        }
        let now = now_s();
        for e in window::take_events() {
            if args.demo {
                continue; // demo runs are driven by the script only
            }
            let to_dip = |x: f32, y: f32| v2(x / scale, y / scale);
            match e {
                Event::PointerDown { x, y, .. } => scene.pointer_down(to_dip(x, y), now),
                Event::PointerMove { x, y, history, .. } => {
                    let h: Vec<Vector2> = history.iter().map(|(x, y)| to_dip(*x, *y)).collect();
                    scene.pointer_move(to_dip(x, y), &h)
                }
                Event::PointerUp { x, y } => scene.pointer_up(to_dip(x, y), now),
                Event::PointerLeave => scene.pointer_leave(),
                Event::Key(k) if k == VK_ESCAPE.0 as u32 => scene.escape(now),
                Event::Close => scene.escape(now),
                _ => {}
            }
        }
        if !matches!(wake, Wake::Frame) || destroyed {
            continue;
        }

        if frame == 0 {
            // The opening animation starts when the first (undimmed) frame is shown.
            scene.t_open = now;
        }
        while si < script.len() && script[si].0 <= now - scene.t_open {
            scene.apply(&script[si].1, scene.t_open + script[si].0);
            si += 1;
        }
        scene.update(now);
        stats.frame_start(now, frame > 1 && !skip_interval);
        skip_interval = false;

        let t_cpu = now_s();
        surface.bind(&gfx);
        unsafe { gfx.dc.BeginDraw() };
        if frame == 1 {
            let t = now_s();
            scene.prepare_deferred(&gfx)?;
            deferred_ms = (now_s() - t) * 1000.0;
        }
        scene.draw(&gfx, now)?;
        unsafe { gfx.dc.EndDraw(None, None)? };
        surface.present()?;
        if frame > 1 {
            stats.frame_cpu(((now_s() - t_cpu) * 1000.0) as f32);
        }

        if frame == 0 {
            unsafe {
                gfx.dcomp.Commit()?;
                let _ = ShowWindow(hwnd, if args.demo { SW_SHOWNOACTIVATE } else { SW_SHOW });
                if !args.demo {
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            if args.force_active {
                // Without activation WM_NCACTIVATE never arrives; tell DWM
                // directly that the frame is active.
                unsafe { SendMessageW(hwnd, WM_NCACTIVATE, Some(windows::Win32::Foundation::WPARAM(1)), Some(windows::Win32::Foundation::LPARAM(0))) };
            }
            marks.mark("first frame presented");
            unsafe { DwmFlush()? };
            marks.mark("first frame composed (DwmFlush)");
            mem_first = mem_info();
            if let Some(a3) = gfx.adapter3() {
                gpu_first = gpu_mem(&a3);
            }
        }

        if let Some(p) = scene.close_progress(now) {
            let o = 1.0 - crate::ui::anim::ease_in_cubic(p);
            surface.set_opacity(o)?;
            unsafe { gfx.dcomp.Commit()? };
            if p >= 1.0 {
                unsafe { DestroyWindow(hwnd)? };
                destroyed = true;
            }
        }

        let m = mem_info();
        if m.private_bytes > peak.private_bytes {
            peak = m;
        }
        let since = now - scene.t_open;
        if args.mem_trace && m.private_bytes.abs_diff(trace_last) > 512 * 1024 {
            let _ = writeln!(trace, "  t={since:.3} frame {frame} private {:.1} MB ({:+.1})", m.private_bytes as f64 / 1048576.0, (m.private_bytes as f64 - trace_last as f64) / 1048576.0);
            trace_last = m.private_bytes;
        }
        if since > 2.9 && mem_sel.private_bytes == 0 {
            // Dynamic refresh rate panels switch between 60 and 120 Hz on
            // their own; what counts is the rate while we animate.
            hz_mid = refresh_hz();
            mem_sel = m;
        }
        if args.verify && !verified && since >= 3.0 {
            verified = true;
            skip_interval = true;
            verify_report = verify_overlay(&gfx, &mon, &scene, &cap, scale, args.verify_crop.as_deref()).unwrap_or_else(|e| format!("verify failed: {e:?}"));
        }
        if let Some(a) = scene.last_action.take() {
            println!("action: {a}");
        }
        frame += 1;
    }

    let final_mem = mem_info();
    let mut r = String::new();
    let _ = writeln!(r, "== overlay ==");
    let _ = writeln!(r, "monitor {}x{} px, {} dpi (scale {:.2}), DWM refresh {:.2} Hz, theme {:?}", pw, ph, mon.dpi, scale, hz, theme.mode);
    let c = cap.timings;
    let _ = writeln!(
        r,
        "capture (Desktop Duplication): total {:.1} ms = find output {:.1} + DuplicateOutput1 {:.1} + AcquireNextFrame {:.1} + copy {:.1}; attempts {}, LastPresentTime {}, AccumulatedFrames {}, rotation {}",
        c.total_ms, c.find_output_ms, c.duplicate_ms, c.acquire_ms, c.copy_ms, c.attempts, c.last_present_time, c.accumulated_frames, c.rotation
    );
    let _ = writeln!(r, "startup (ms since process creation):\n{}", marks.report());
    let _ = writeln!(r, "deferred resources (fonts, layouts, noise, shadows) built in frame 1: {:.1} ms", deferred_ms);
    let _ = writeln!(r, "frame pacing over {:.1} s of animation (DWM refresh at start {hz:.0} Hz, mid-animation {hz_mid:.0} Hz):\n{}", stats.intervals_ms.iter().sum::<f32>() / 1000.0, stats.report(if hz_mid > 0.0 { hz_mid } else { hz }));
    let _ = writeln!(r, "memory:");
    let _ = writeln!(r, "  process start       {mem_start}");
    let _ = writeln!(r, "  after device init   {mem_gfx}");
    let _ = writeln!(r, "  after capture       {mem_cap}");
    let _ = writeln!(r, "  after first frame   {mem_first}");
    let _ = writeln!(r, "  selection + bar     {mem_sel}");
    let _ = writeln!(r, "  peak sample         {peak}");
    let _ = writeln!(r, "  at exit             {final_mem}");
    let _ = writeln!(r, "  GPU (DXGI QueryVideoMemoryInfo) after first frame: local {:.1} MB, non-local {:.1} MB", mb(gpu_first.0), mb(gpu_first.1));
    if !verify_report.is_empty() {
        let _ = writeln!(r, "live verification:\n{verify_report}");
    }
    if !trace.is_empty() {
        let _ = writeln!(r, "private bytes trace:\n{trace}");
    }
    let _ = writeln!(r, "DWM refresh at exit {:.2} Hz", refresh_hz());
    print!("{r}");
    Ok(())
}

/// Grabs the real screen while the overlay is up and compares brightness
/// against the frozen frame to prove the dimmed overlay is really on screen.
/// Only numbers by default; with --verify-crop FILE the action-bar region
/// (our UI over a blurred copy of the user's screen) is also written locally.
fn verify_overlay(gfx: &Gfx, mon: &window::MonitorInfo, scene: &OverlayScene, cap: &Captured, scale: f32, crop: Option<&str>) -> Result<String> {
    let live = capture::capture_monitor(gfx, mon.handle)?;
    let mut s = String::new();
    let probe = crate::ui::gfx::rect(120.0, 160.0, 420.0, 360.0);
    let pr = px_rect(probe, scale, cap.width, cap.height);
    let before = mean_luma(&gfx.texture_region_bgra(&cap.texture, pr)?);
    let after = mean_luma(&gfx.texture_region_bgra(&live.texture, pr)?);
    let _ = writeln!(s, "  probe outside selection: luma frozen {:.1} -> on screen {:.1} (ratio {:.2}; dim alone would give ~{:.2})", before, after, after / before.max(1.0), 1.0 - scene_dim_outside(scene));
    if let (Some(bar), Some(path)) = (scene.bar_bounds(), crop) {
        let br = px_rect(crate::ui::gfx::inflate(bar, 4.0), scale, cap.width, cap.height);
        let px = gfx.texture_region_bgra(&live.texture, br)?;
        write_png(path, px.0, px.1, px.2, &px.3)?;
        let _ = writeln!(s, "  saved live crop of the action bar: {path} ({}x{} px)", px.0, px.1);
    }
    let _ = writeln!(
        s,
        "  (verification capture took {:.1} ms, {} acquire attempts, LastPresentTime {}; that frame is excluded from pacing stats)",
        live.timings.total_ms, live.timings.attempts, live.timings.last_present_time
    );
    Ok(s)
}

fn scene_dim_outside(scene: &OverlayScene) -> f32 {
    scene.theme_dim_outside()
}

// =====================================================================
// Assistant pill
// =====================================================================

pub fn pill_snapshot(args: &Args) -> Result<()> {
    let mon = window::primary_monitor();
    let gfx = Gfx::new()?;
    let path = args.snapshot.as_deref().unwrap();
    pill::render_snapshot(&gfx, args.theme(), mon.dpi as f32, args.at, path)?;
    println!("snapshot {} at t={:.2}s (theme {:?})", path, args.at, args.theme().mode);
    Ok(())
}

pub fn run_pill(args: &Args, mut marks: Marks) -> Result<()> {
    if args.demo {
        arm_watchdog(6.0);
    }
    let mon = window::primary_monitor();
    let scale = mon.scale();
    let dpi = mon.dpi as f32;
    let mem_start = mem_info();
    let gfx = Gfx::new()?;
    marks.mark("D3D11 + D2D + DWrite + DComp");
    let mem_gfx = mem_info();

    let pw = (pill::PILL_W * scale).round() as i32;
    let ph = (pill::PILL_H * scale).round() as i32;
    let x = (mon.work.left + mon.work.right) / 2 - pw / 2;
    let y = mon.work.bottom - (12.0 * scale).round() as i32 - ph;
    let wr = RECT { left: x, top: y, right: x + pw, bottom: y + ph };

    // For --verify a striped test window of our own goes behind the pill.
    // The checked capture region then holds only our pixels (nothing from
    // the user's screen), and the stripes show whether DWM blurs them
    // (acrylic) or paints a flat fallback colour.
    let verifying = args.verify_crop.is_some() || args.verify;
    let mut pattern = None;
    if verifying {
        let pad = (40.0 * scale) as i32;
        let pr = RECT { left: wr.left - pad, top: wr.top - pad, right: wr.right + pad, bottom: wr.bottom + pad };
        window::set_flags(WinFlags { no_activate: true, ..Default::default() });
        let phwnd = window::create_window(w!("CtsPattern"), WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_NOREDIRECTIONBITMAP, WS_POPUP, pr, IDC_ARROW)?;
        set_dwm(phwnd, DWMWA_TRANSITIONS_FORCEDISABLED, BOOL(1))?;
        let (ppw, pph) = ((pr.right - pr.left) as u32, (pr.bottom - pr.top) as u32);
        let ps = WindowSurface::new(&gfx, phwnd, ppw, pph, dpi, true)?;
        ps.bind(&gfx);
        unsafe {
            let dc = &gfx.dc;
            dc.BeginDraw();
            dc.Clear(Some(&crate::ui::theme::rgba(0x2A2A2A, 1.0)));
            let (dw, dh) = (ppw as f32 / scale, pph as f32 / scale);
            let mut x = 0.0;
            let mut i = 0;
            while x < dw {
                if i % 2 == 0 {
                    dc.FillRectangle(&crate::ui::gfx::rect(x, 0.0, x + 6.0, dh), gfx.solid(crate::ui::theme::rgba(0xD8D8D8, 1.0)));
                }
                x += 6.0;
                i += 1;
            }
            for (k, c) in crate::ui::theme::GOOGLE_COLORS.iter().enumerate() {
                let bx = 30.0 + k as f32 * (dw - 60.0) / 4.0;
                dc.FillRectangle(&crate::ui::gfx::rect(bx, dh * 0.3, bx + 40.0, dh * 0.7), gfx.solid(*c));
            }
            dc.EndDraw(None, None)?;
        }
        ps.present()?;
        unsafe {
            gfx.dcomp.Commit()?;
            let _ = ShowWindow(phwnd, SW_SHOWNOACTIVATE);
            DwmFlush()?;
            DwmFlush()?;
        }
        pattern = Some((phwnd, ps));
    }
    let baseline = if verifying {
        let c = capture::capture_monitor(&gfx, mon.handle)?;
        let r = RECT { left: wr.left - mon.rect.left, top: wr.top - mon.rect.top, right: wr.right - mon.rect.left, bottom: wr.bottom - mon.rect.top };
        Some(gfx.texture_region_bgra(&c.texture, r)?)
    } else {
        None
    };

    let mut ex = WS_EX_TOPMOST | WS_EX_TOOLWINDOW;
    let mut style = WS_POPUP;
    let mut flags = WinFlags { no_activate: args.demo, force_active: args.force_active, ..Default::default() };
    match args.style.as_str() {
        "nrb" => ex |= WS_EX_NOREDIRECTIONBITMAP,
        "redir" => {}
        "frame" => {
            ex |= WS_EX_NOREDIRECTIONBITMAP;
            style |= WS_THICKFRAME;
            flags.custom_frame = true;
        }
        _ => crate::usage(),
    }
    if args.demo {
        ex |= WS_EX_NOACTIVATE;
    }
    let layered = args.anim == "layered";
    if layered {
        ex |= WS_EX_LAYERED;
    }
    window::set_flags(flags);
    let hwnd = window::create_window(w!("CtsPill"), ex, style, wr, IDC_ARROW)?;
    let theme = args.theme();
    unsafe {
        set_dwm(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE, BOOL((theme.mode == Mode::Dark) as i32))?;
        set_dwm(hwnd, DWMWA_WINDOW_CORNER_PREFERENCE, DWMWCP_ROUND)?;
        let backdrop = match args.backdrop.as_str() {
            "none" | "accent" => DWMSBT_NONE,
            "mica" => DWMSBT_MAINWINDOW,
            _ => DWMSBT_TRANSIENTWINDOW,
        };
        set_dwm(hwnd, DWMWA_SYSTEMBACKDROP_TYPE, backdrop)?;
        if args.backdrop == "accent" {
            let tint = if theme.mode == Mode::Dark { 0x2C2C2C } else { 0xF3F3F3 };
            accent_acrylic(hwnd, tint, 0x99)?;
        }
        set_dwm(hwnd, DWMWA_TRANSITIONS_FORCEDISABLED, BOOL(1))?;
        // The backdrop is only drawn behind the "frame"; -1 margins turn the
        // whole client area into frame (sheet of glass).
        DwmExtendFrameIntoClientArea(hwnd, &MARGINS { cxLeftWidth: -1, cxRightWidth: -1, cyTopHeight: -1, cyBottomHeight: -1 })?;
        if args.exclude {
            SetWindowDisplayAffinity(hwnd, WDA_EXCLUDEFROMCAPTURE)?;
        }
        if layered {
            SetLayeredWindowAttributes(hwnd, COLORREF(0), 1, LWA_ALPHA)?;
        }
        if flags.custom_frame {
            // Re-run WM_NCCALCSIZE so the thick frame disappears.
            SetWindowPos(hwnd, None, 0, 0, 0, 0, SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE)?;
        }
    }
    marks.mark("window + DWM attributes");

    let surface = WindowSurface::new(&gfx, hwnd, pw as u32, ph as u32, dpi, true)?;
    let mut scene = PillScene::new(&gfx, pw as u32, ph as u32, dpi, theme.clone(), 0.0)?;
    marks.mark("swap chain + scene resources");
    let hz = refresh_hz();

    let mut stats = FrameStats::default();
    let mut frame = 0u64;
    let mut destroyed = false;
    let mut peak = MemInfo::default();
    let mut mem_first = MemInfo::default();
    let mut mem_1s = MemInfo::default();
    let mut verified = false;
    let mut verify_report = String::new();
    let mut last_presence = (-1.0f32, -1.0f32);

    // Show/hide: DComp visual opacity + scale (applied by DWM, no re-render),
    // optionally mirrored to the layered-window alpha so the backdrop fades too.
    // Runs on every wake-up, not only on frame wake-ups: a layered window at
    // alpha 0 is not composed, so its swap chain never retires a present and
    // the frame-latency waitable would never fire again (deadlock).
    let apply_presence = |scene: &PillScene, now: f64, last: &mut (f32, f32)| -> Result<()> {
        let mut pres = scene.presence(now);
        if let (Some(h), None) = (args.hold, scene.t_hide) {
            pres = scene.presence(scene.t_show + h as f64 * pill::SHOW_DUR);
        }
        if pres != *last {
            surface.set_opacity(pres.0)?;
            surface.set_scale_around(pres.1, pw as f32 / 2.0, ph as f32 / 2.0)?;
            if layered {
                let a = ((pres.0 * 255.0).round() as u8).max(1);
                unsafe { SetLayeredWindowAttributes(hwnd, COLORREF(0), a, LWA_ALPHA)? };
            }
            unsafe { gfx.dcomp.Commit()? };
            *last = pres;
        }
        Ok(())
    };

    loop {
        let wake = ui::wait(surface.waitable, !destroyed, if layered { 16 } else { 200 });
        if !window::pump() {
            break;
        }
        let now = now_s();
        for e in window::take_events() {
            match e {
                Event::Key(k) if k == VK_ESCAPE.0 as u32 && !args.demo => {
                    scene.t_hide.get_or_insert(now);
                }
                Event::Close => {
                    scene.t_hide.get_or_insert(now);
                }
                _ => {}
            }
        }
        if frame > 0 && !destroyed {
            apply_presence(&scene, now, &mut last_presence)?;
        }
        if !matches!(wake, Wake::Frame) || destroyed {
            continue;
        }
        if frame == 0 {
            scene.t_show = now;
        }
        let since = now - scene.t_show;
        if args.demo && since >= 3.3 && scene.t_hide.is_none() && args.hold.is_none() {
            scene.t_hide = Some(now);
        }
        if args.hold.is_some() && since >= 3.3 && scene.t_hide.is_none() {
            scene.t_hide = Some(now);
        }
        scene.update(now);
        stats.frame_start(now, frame > 1);
        let t_cpu = now_s();
        surface.bind(&gfx);
        unsafe {
            gfx.dc.BeginDraw();
            gfx.dc.Clear(Some(&crate::ui::theme::rgba(0, 0.0)));
        }
        scene.draw(&gfx, now)?;
        unsafe { gfx.dc.EndDraw(None, None)? };
        surface.present()?;

        apply_presence(&scene, now, &mut last_presence)?;
        if frame > 1 {
            stats.frame_cpu(((now_s() - t_cpu) * 1000.0) as f32);
        }
        if frame == 0 {
            unsafe {
                let _ = ShowWindow(hwnd, if args.demo { SW_SHOWNOACTIVATE } else { SW_SHOW });
                if !args.demo {
                    let _ = SetForegroundWindow(hwnd);
                }
            }
            if args.force_active {
                // Without activation WM_NCACTIVATE never arrives; tell DWM
                // directly that the frame is active.
                unsafe { SendMessageW(hwnd, WM_NCACTIVATE, Some(windows::Win32::Foundation::WPARAM(1)), Some(windows::Win32::Foundation::LPARAM(0))) };
            }
            marks.mark("first frame presented");
            unsafe { DwmFlush()? };
            marks.mark("first frame composed (DwmFlush)");
            mem_first = mem_info();
        }
        if scene.hidden(now) {
            unsafe { DestroyWindow(hwnd)? };
            destroyed = true;
        }
        let m = mem_info();
        if m.private_bytes > peak.private_bytes {
            peak = m;
        }
        if since >= 1.0 && mem_1s.private_bytes == 0 {
            mem_1s = m;
        }
        if !verified && (args.verify_crop.is_some() || args.verify) && since >= args.verify_at {
            verified = true;
            verify_report = verify_pill(&gfx, &mon, wr, args, baseline.as_ref()).unwrap_or_else(|e| format!("verify failed: {e:?}"));
        }
        frame += 1;
    }

    drop(pattern);
    let mut r = String::new();
    let _ = writeln!(r, "== pill (style {}, anim {}, backdrop {}, exclude {}, force_active {}) ==", args.style, args.anim, args.backdrop, args.exclude, args.force_active);
    let _ = writeln!(r, "window {}x{} px at ({}, {}), {} dpi, DWM refresh {:.2} Hz, theme {:?}", pw, ph, x, y, mon.dpi, hz, theme.mode);
    let _ = writeln!(r, "startup (ms since process creation):\n{}", marks.report());
    let _ = writeln!(r, "frame pacing:\n{}", stats.report(hz));
    let _ = writeln!(r, "memory:");
    let _ = writeln!(r, "  process start       {mem_start}");
    let _ = writeln!(r, "  after device init   {mem_gfx}");
    let _ = writeln!(r, "  after first frame   {mem_first}");
    let _ = writeln!(r, "  after 1 s           {mem_1s}");
    let _ = writeln!(r, "  peak sample         {peak}");
    if let Some(a3) = gfx.adapter3() {
        let g = gpu_mem(&a3);
        let _ = writeln!(r, "  GPU (DXGI) at exit: local {:.1} MB, non-local {:.1} MB", mb(g.0), mb(g.1));
    }
    if !verify_report.is_empty() {
        let _ = writeln!(r, "live verification:\n{verify_report}");
    }
    print!("{r}");
    Ok(())
}

/// Undocumented `SetWindowCompositionAttribute(WCA_ACCENT_POLICY)` with
/// ACCENT_ENABLE_ACRYLICBLURBEHIND. Unlike DWMWA_SYSTEMBACKDROP_TYPE it does
/// not fall back to a flat colour while the window is inactive, which is
/// the normal state of a no-activate pill. Used by many shell tools since
/// Windows 10 1803; resolved at runtime so a missing export is just an error.
fn accent_acrylic(hwnd: HWND, tint_rgb: u32, alpha: u8) -> Result<()> {
    #[repr(C)]
    struct AccentPolicy {
        state: u32,
        flags: u32,
        gradient_abgr: u32,
        animation_id: u32,
    }
    #[repr(C)]
    struct WinCompAttrData {
        attrib: u32,
        data: *mut core::ffi::c_void,
        size: usize,
    }
    type SetWca = unsafe extern "system" fn(HWND, *mut WinCompAttrData) -> BOOL;
    const WCA_ACCENT_POLICY: u32 = 19;
    const ACCENT_ENABLE_ACRYLICBLURBEHIND: u32 = 4;
    unsafe {
        use windows::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
        let user32 = GetModuleHandleW(w!("user32.dll"))?;
        let Some(f) = GetProcAddress(user32, windows::core::s!("SetWindowCompositionAttribute")) else {
            return Err(windows::core::Error::from_thread());
        };
        let f: SetWca = std::mem::transmute(f);
        let (r, g, b) = ((tint_rgb >> 16) & 0xFF, (tint_rgb >> 8) & 0xFF, tint_rgb & 0xFF);
        let mut policy = AccentPolicy { state: ACCENT_ENABLE_ACRYLICBLURBEHIND, flags: 0, gradient_abgr: (alpha as u32) << 24 | b << 16 | g << 8 | r, animation_id: 0 };
        let mut data = WinCompAttrData { attrib: WCA_ACCENT_POLICY, data: &mut policy as *mut _ as *mut _, size: size_of::<AccentPolicy>() };
        f(hwnd, &mut data).ok()
    }
}

/// Mean RGB and mean absolute horizontal+vertical gradient of a BGRA patch.
fn patch_stats(img: &(u32, u32, u32, Vec<u8>), (x0, y0, x1, y1): (u32, u32, u32, u32)) -> ([f64; 3], f64) {
    let (w, h, pitch, data) = (img.0, img.1, img.2 as usize, &img.3);
    let (x1, y1) = (x1.min(w - 1), y1.min(h - 1));
    let px = |x: u32, y: u32, c: usize| data[y as usize * pitch + x as usize * 4 + c] as f64;
    let mut mean = [0.0; 3];
    let mut hf = 0.0;
    let mut n: f64 = 0.0;
    for y in y0..y1 {
        for x in x0..x1 {
            for c in 0..3 {
                mean[2 - c] += px(x, y, c);
                hf += (px(x + 1, y, c) - px(x, y, c)).abs() + (px(x, y + 1, c) - px(x, y, c)).abs();
            }
            n += 1.0;
        }
    }
    (mean.map(|v| v / n.max(1.0)), hf / (n.max(1.0) * 3.0))
}

fn verify_pill(gfx: &Gfx, mon: &window::MonitorInfo, wr: RECT, args: &Args, baseline: Option<&(u32, u32, u32, Vec<u8>)>) -> Result<String> {
    let live = capture::capture_monitor(gfx, mon.handle)?;
    let r = RECT { left: wr.left - mon.rect.left, top: wr.top - mon.rect.top, right: wr.right - mon.rect.left, bottom: wr.bottom - mon.rect.top };
    let px = gfx.texture_region_bgra(&live.texture, r)?;
    let mut s = String::new();
    if let Some(b) = baseline {
        let mut diff = 0u64;
        for (a, c) in px.3.iter().zip(b.3.iter()) {
            diff += (*a as i32 - *c as i32).unsigned_abs() as u64;
        }
        let mad = diff as f64 / px.3.len() as f64;
        let _ = writeln!(
            s,
            "  mean abs difference of the pill region vs. before showing: {:.2} / 255 ({})",
            mad,
            if mad < 3.0 { "pill NOT in capture" } else { "pill visible in capture" }
        );
        // Acrylic check without looking at the user's screen: a content-free
        // patch inside the pill (between the level dots and the share button).
        // Acrylic = blurred (less high-frequency energy than before) and tinted.
        let scale = mon.dpi as f32 / 96.0;
        let patch = ((200.0 * scale) as u32, (12.0 * scale) as u32, (340.0 * scale) as u32, (44.0 * scale) as u32);
        let (m0, hf0) = patch_stats(b, patch);
        let (m1, hf1) = patch_stats(&px, patch);
        let _ = writeln!(s, "  content-free patch before: mean RGB ({:.0}, {:.0}, {:.0}), high-freq energy {:.2}", m0[0], m0[1], m0[2], hf0);
        let _ = writeln!(s, "  content-free patch with pill: mean RGB ({:.0}, {:.0}, {:.0}), high-freq energy {:.2}", m1[0], m1[1], m1[2], hf1);
        let black = m1.iter().all(|&v| v < 6.0) && hf1 < 0.5;
        // The test pattern has strong 6-DIP stripes: acrylic blurs them away
        // but keeps the average colour (tinted); a flat fallback also removes
        // them but lands on a fixed colour regardless of what is behind.
        let verdict = if mad < 3.0 {
            "excluded from capture, cannot judge backdrop"
        } else if black {
            "black: no backdrop behind the DComp content"
        } else if hf1 > hf0 * 0.9 {
            "stripes fully visible: no backdrop"
        } else if hf1 > hf0 * 0.4 {
            "stripes partly visible: backdrop faded (layered alpha) or weak"
        } else {
            "stripes removed: blurred backdrop or flat fallback (compare mean colour with the pattern average)"
        };
        let _ = writeln!(s, "  backdrop verdict: {verdict}");
    }
    if let Some(path) = &args.verify_crop {
        // Only the pill rectangle is saved; its backdrop is DWM's blurred acrylic.
        write_png(path, px.0, px.1, px.2, &px.3)?;
        let _ = writeln!(s, "  saved live crop: {path} ({}x{} px)", px.0, px.1);
    }
    let _ = D2D1_ALPHA_MODE_IGNORE;
    Ok(s)
}
