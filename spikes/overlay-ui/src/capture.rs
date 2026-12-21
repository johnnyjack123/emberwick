//! Screen capture via DXGI Desktop Duplication, plus a synthetic desktop for
//! offscreen snapshots (so verification images never contain the user's screen).
//!
//! Why Desktop Duplication instead of Windows.Graphics.Capture:
//! - no yellow capture border and no consent/border toggling (needs 2004+ APIs),
//! - no WinRT activation (CoreMessaging, dispatcher queue) => fewer DLLs, less RAM,
//! - delivers a GPU texture on *our* D3D device, so the frozen frame goes to
//!   D2D without a CPU round trip.
//! Limits: one output at a time, does not work on the secure desktop (UAC),
//! and the output must be on the adapter of our device (fine on Snapdragon: one GPU).

use windows::Win32::Graphics::Direct2D::Common::{D2D_RECT_F, D2D1_ALPHA_MODE_IGNORE};
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::core::{Interface, Result};

use crate::ui::gfx::{Gfx, rect, rrect, v2};
use crate::ui::metrics::now_s;
use crate::ui::text;
use crate::ui::theme::{Mode, rgba};

#[derive(Debug, Default, Clone, Copy)]
pub struct CaptureTimings {
    pub find_output_ms: f64,
    pub duplicate_ms: f64,
    pub acquire_ms: f64,
    pub copy_ms: f64,
    pub total_ms: f64,
    pub attempts: u32,
    pub last_present_time: i64,
    pub accumulated_frames: u32,
    pub rotation: i32,
}

pub struct Captured {
    pub texture: ID3D11Texture2D,
    pub width: u32,
    pub height: u32,
    pub timings: CaptureTimings,
}

pub fn capture_monitor(gfx: &Gfx, monitor: HMONITOR) -> Result<Captured> {
    unsafe {
        let mut t = CaptureTimings::default();
        let t0 = now_s();

        let mut index = 0;
        let output = loop {
            let o = gfx.adapter.EnumOutputs(index)?;
            if o.GetDesc()?.Monitor == monitor {
                break o;
            }
            index += 1;
        };
        t.rotation = output.GetDesc()?.Rotation.0;
        let t1 = now_s();

        // DuplicateOutput1 lets us ask for BGRA explicitly; on an HDR desktop
        // DXGI then converts instead of handing out FP16.
        let dup = match output.cast::<IDXGIOutput5>() {
            Ok(o5) => o5.DuplicateOutput1(&gfx.d3d, 0, &[DXGI_FORMAT_B8G8R8A8_UNORM])?,
            Err(_) => output.cast::<IDXGIOutput1>()?.DuplicateOutput(&gfx.d3d)?,
        };
        let t2 = now_s();

        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource: Option<IDXGIResource> = None;
        // The first AcquireNextFrame after DuplicateOutput normally returns the
        // current desktop image at once. A frame with LastPresentTime == 0 has
        // no image yet (seen while our own full-screen overlay is up), so it is
        // released and we wait for the next real one.
        let mut last_err = None;
        for attempt in 0..8 {
            t.attempts = attempt + 1;
            match dup.AcquireNextFrame(if attempt == 0 { 200 } else { 50 }, &mut info, &mut resource) {
                Ok(()) if info.LastPresentTime == 0 && attempt < 7 => {
                    resource = None;
                    dup.ReleaseFrame()?;
                }
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(e) => last_err = Some(e),
            }
        }
        if let Some(e) = last_err {
            return Err(e);
        }
        t.last_present_time = info.LastPresentTime;
        t.accumulated_frames = info.AccumulatedFrames;
        let t3 = now_s();

        let src: ID3D11Texture2D = resource.unwrap().cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        src.GetDesc(&mut desc);
        // Our own copy: the duplication texture must be released right away,
        // and D2D needs SHADER_RESOURCE to sample from it.
        let own_desc = D3D11_TEXTURE2D_DESC {
            MipLevels: 1,
            ArraySize: 1,
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: 0,
            ..desc
        };
        let mut own = None;
        gfx.d3d.CreateTexture2D(&own_desc, None, Some(&mut own))?;
        let own = own.unwrap();
        gfx.d3d_ctx.CopyResource(&own, &src);
        dup.ReleaseFrame()?;
        drop(dup);
        let t4 = now_s();

        t.find_output_ms = (t1 - t0) * 1000.0;
        t.duplicate_ms = (t2 - t1) * 1000.0;
        t.acquire_ms = (t3 - t2) * 1000.0;
        t.copy_ms = (t4 - t3) * 1000.0;
        t.total_ms = (t4 - t0) * 1000.0;
        Ok(Captured { texture: own, width: desc.Width, height: desc.Height, timings: t })
    }
}

/// Wraps the captured texture as a D2D bitmap at the monitor DPI so one
/// texel maps to one physical pixel.
pub fn captured_bitmap(gfx: &Gfx, c: &Captured, dpi: f32) -> Result<ID2D1Bitmap1> {
    gfx.bitmap_from_texture(&c.texture, dpi, D2D1_ALPHA_MODE_IGNORE)
}

/// Lasso target used by the demo script, relative to the screen (fractions).
pub const DEMO_TARGET: (f32, f32, f32, f32) = (0.415, 0.255, 0.6, 0.535);

/// Paints a plausible Windows 11 desktop (wallpaper, a browser window with an
/// article and a photo, a side window, taskbar) for privacy-safe snapshots.
pub fn synthetic_desktop(gfx: &Gfx, px_w: u32, px_h: u32, dpi: f32, mode: Mode) -> Result<ID2D1Bitmap1> {
    unsafe {
        let bmp = gfx.create_target_bitmap(px_w, px_h, dpi)?;
        let dc = &gfx.dc;
        let old = dc.GetTarget().ok();
        dc.SetTarget(&bmp);
        dc.SetDpi(dpi, dpi);
        dc.BeginDraw();
        let w = px_w as f32 * 96.0 / dpi;
        let h = px_h as f32 * 96.0 / dpi;
        let dark = mode == Mode::Dark;

        // Wallpaper: Windows 11 "bloom"-like gradient with soft colour blobs.
        let bg = if dark {
            gfx.linear_gradient(v2(0.0, 0.0), v2(w, h), &[(0.0, rgba(0x0A1630, 1.0)), (0.55, rgba(0x173A75, 1.0)), (1.0, rgba(0x2B1650, 1.0))])?
        } else {
            gfx.linear_gradient(v2(0.0, 0.0), v2(w, h), &[(0.0, rgba(0xD6E4F7, 1.0)), (0.55, rgba(0xE9EEF9, 1.0)), (1.0, rgba(0xF3E3EE, 1.0))])?
        };
        dc.FillRectangle(&rect(0.0, 0.0, w, h), &bg);
        let blobs = [(0.78, 0.35, 0.35, 0x3B7BFF), (0.9, 0.8, 0.3, 0x9B4DFF), (0.2, 0.9, 0.28, 0x00B4D8)];
        for (bx, by, br, col) in blobs {
            let a = if dark { 0.55 } else { 0.35 };
            let b = gfx.radial_gradient(v2(w * bx, h * by), w * br, w * br, &[(0.0, rgba(col, a)), (1.0, rgba(col, 0.0))])?;
            dc.FillRectangle(&rect(0.0, 0.0, w, h), &b);
        }

        let (win_bg, win_title, txt, txt2, line) = if dark {
            (rgba(0x202020, 1.0), rgba(0x2B2B2B, 1.0), rgba(0xFFFFFF, 0.92), rgba(0xFFFFFF, 0.66), rgba(0xFFFFFF, 0.08))
        } else {
            (rgba(0xFFFFFF, 1.0), rgba(0xF3F3F3, 1.0), rgba(0x1A1A1A, 1.0), rgba(0x000000, 0.6), rgba(0x000000, 0.08))
        };

        // Browser window.
        let win = rect(w * 0.055, h * 0.065, w * 0.64, h * 0.875);
        let (sh, off) = gfx.make_shadow(win.right - win.left, win.bottom - win.top, 8.0, 18.0, rgba(0x000000, if dark { 0.6 } else { 0.25 }), dpi)?;
        dc.DrawBitmap(&sh, Some(&rect(win.left + off, win.top + off + 8.0, win.right - off, win.bottom - off + 8.0)), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
        dc.FillRoundedRectangle(&rrect(win, 8.0), gfx.solid(win_bg));
        dc.FillRoundedRectangle(&rrect(rect(win.left, win.top, win.right, win.top + 84.0), 8.0), gfx.solid(win_title));
        dc.FillRectangle(&rect(win.left, win.top + 76.0, win.right, win.top + 84.0), gfx.solid(win_title));
        let tab_fmt = text::format(gfx, text::FONT_TEXT, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        dc.FillRoundedRectangle(&rrect(rect(win.left + 10.0, win.top + 8.0, win.left + 250.0, win.top + 40.0), 6.0), gfx.solid(win_bg));
        draw_text(gfx, "Spitzbergen – Wikipedia", &tab_fmt, win.left + 24.0, win.top + 16.0, txt);
        dc.FillRoundedRectangle(&rrect(rect(win.left + 90.0, win.top + 46.0, win.right - 90.0, win.top + 76.0), 15.0), gfx.solid(win_bg));
        draw_text(gfx, "de.wikipedia.org/wiki/Spitzbergen", &tab_fmt, win.left + 110.0, win.top + 53.0, txt2);

        let h1 = text::format(gfx, text::FONT_DISPLAY, 30.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let body = text::format(gfx, text::FONT_TEXT, 14.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        body.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
        let cx = win.left + 40.0;
        draw_text(gfx, "Spitzbergen", &h1, cx, win.top + 110.0, txt);
        dc.FillRectangle(&rect(cx, win.top + 156.0, win.right - 40.0, win.top + 157.0), gfx.solid(line));
        let para = "Spitzbergen ist die größte Insel des Svalbard-Archipels im Nordpolarmeer. \
            Rund 60 Prozent der Fläche sind von Gletschern bedeckt. Im Sommer geht die Sonne \
            mehrere Wochen lang nicht unter, im Winter herrscht die Polarnacht.\n\n\
            Hauptort ist Longyearbyen mit etwa 2500 Einwohnern. Früher prägte der Kohlebergbau \
            die Insel, heute sind es Forschung und Tourismus. Bekannt ist auch der Svalbard \
            Global Seed Vault, ein Saatgut-Tresor im Permafrost.\n\n\
            Die Tierwelt umfasst Eisbären, Polarfüchse, Rentiere und zahlreiche Seevögel. \
            Walrosse ruhen an den Stränden der Nordküste.";
        let text_right = w * DEMO_TARGET.0 - 24.0;
        let wide: Vec<u16> = para.encode_utf16().collect();
        dc.DrawText(&wide, &body, &rect(cx, win.top + 176.0, text_right, win.bottom - 20.0), gfx.solid(txt2), D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);

        // "Photo": the lasso target in the demo script.
        let p = rect(w * DEMO_TARGET.0, h * DEMO_TARGET.1, w * DEMO_TARGET.2, h * DEMO_TARGET.3);
        draw_photo(gfx, p)?;
        let cap = text::format(gfx, text::FONT_TEXT, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        draw_text(gfx, "Gletscher im Kongsfjord", &cap, p.left, p.bottom + 8.0, txt2);

        // Side window: a to-do list.
        let side = rect(w * 0.68, h * 0.12, w * 0.94, h * 0.6);
        let (sh2, off2) = gfx.make_shadow(side.right - side.left, side.bottom - side.top, 8.0, 18.0, rgba(0x000000, if dark { 0.6 } else { 0.25 }), dpi)?;
        dc.DrawBitmap(&sh2, Some(&rect(side.left + off2, side.top + off2 + 8.0, side.right - off2, side.bottom - off2 + 8.0)), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
        dc.FillRoundedRectangle(&rrect(side, 8.0), gfx.solid(win_bg));
        let h2 = text::format(gfx, text::FONT_DISPLAY, 20.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        draw_text(gfx, "Reiseplanung", &h2, side.left + 24.0, side.top + 22.0, txt);
        let items = ["Flug nach Longyearbyen buchen", "Thermounterwäsche kaufen", "Bootstour Kongsfjord", "Kamera-Akkus laden", "Polarlicht-App installieren"];
        for (i, it) in items.iter().enumerate() {
            let y = side.top + 72.0 + i as f32 * 40.0;
            dc.DrawRoundedRectangle(&rrect(rect(side.left + 24.0, y + 2.0, side.left + 40.0, y + 18.0), 4.0), gfx.solid(txt2), 1.2, None);
            draw_text(gfx, it, &body, side.left + 52.0, y, txt);
        }

        // Taskbar.
        let tb = rect(0.0, h - 48.0, w, h);
        dc.FillRectangle(&tb, gfx.solid(if dark { rgba(0x1C1C1C, 0.92) } else { rgba(0xF3F3F3, 0.92) }));
        dc.FillRectangle(&rect(0.0, h - 48.0, w, h - 47.0), gfx.solid(line));
        let icons = [0x0078D4, 0xF7B500, 0x2DB84D, 0xE8453C, 0x7A5AF8, 0x00A4EF];
        let start = w / 2.0 - icons.len() as f32 * 22.0;
        for (i, c) in icons.iter().enumerate() {
            let x = start + i as f32 * 44.0;
            dc.FillRoundedRectangle(&rrect(rect(x + 10.0, h - 38.0, x + 34.0, h - 14.0), 6.0), gfx.solid(rgba(*c, 1.0)));
        }
        let clock = text::format(gfx, text::FONT_TEXT, 12.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        draw_text(gfx, "14:32", &clock, w - 90.0, h - 42.0, txt);
        draw_text(gfx, "21.12.2026", &clock, w - 90.0, h - 24.0, txt);

        dc.EndDraw(None, None)?;
        if let Some(t) = &old {
            dc.SetTarget(t);
        }
        Ok(bmp)
    }
}

fn draw_text(gfx: &Gfx, s: &str, fmt: &IDWriteTextFormat, x: f32, y: f32, c: crate::ui::theme::Color) {
    let wide: Vec<u16> = s.encode_utf16().collect();
    unsafe {
        gfx.dc.DrawText(&wide, fmt, &rect(x, y, x + 2000.0, y + 200.0), gfx.solid(c), D2D1_DRAW_TEXT_OPTIONS_NONE, DWRITE_MEASURING_MODE_NATURAL);
    }
}

/// A stylised glacier photo built from gradients and paths.
fn draw_photo(gfx: &Gfx, p: D2D_RECT_F) -> Result<()> {
    unsafe {
        let dc = &gfx.dc;
        let (w, h) = (p.right - p.left, p.bottom - p.top);
        let geo = gfx.rounded_rect_geometry(rrect(p, 6.0))?;
        let params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: p,
            geometricMask: std::mem::ManuallyDrop::new(Some(geo.cast()?)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: windows_numerics::Matrix3x2::identity(),
            opacity: 1.0,
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        dc.PushLayer(&params, None);
        let sky = gfx.linear_gradient(v2(0.0, p.top), v2(0.0, p.top + h * 0.6), &[(0.0, rgba(0x6FA8DC, 1.0)), (1.0, rgba(0xF6C7A8, 1.0))])?;
        dc.FillRectangle(&p, &sky);
        let sun = gfx.radial_gradient(v2(p.left + w * 0.72, p.top + h * 0.38), w * 0.12, w * 0.12, &[(0.0, rgba(0xFFF4D6, 1.0)), (0.5, rgba(0xFFD28A, 0.8)), (1.0, rgba(0xFFD28A, 0.0))])?;
        dc.FillRectangle(&p, &sun);
        let far = gfx.path(|s| {
            s.BeginFigure(v2(p.left, p.top + h * 0.62), windows::Win32::Graphics::Direct2D::Common::D2D1_FIGURE_BEGIN_FILLED);
            for (fx, fy) in [(0.12, 0.42), (0.22, 0.5), (0.35, 0.3), (0.5, 0.48), (0.62, 0.4), (0.78, 0.55), (0.9, 0.36), (1.0, 0.5)] {
                s.AddLine(v2(p.left + w * fx, p.top + h * fy));
            }
            s.AddLine(v2(p.right, p.bottom));
            s.AddLine(v2(p.left, p.bottom));
            s.EndFigure(windows::Win32::Graphics::Direct2D::Common::D2D1_FIGURE_END_CLOSED);
        })?;
        let snow = gfx.linear_gradient(v2(0.0, p.top + h * 0.3), v2(0.0, p.bottom), &[(0.0, rgba(0xFFFFFF, 1.0)), (0.5, rgba(0x9DB7CF, 1.0)), (1.0, rgba(0x4F6F8F, 1.0))])?;
        dc.FillGeometry(&far, &snow, None);
        let water = gfx.linear_gradient(v2(0.0, p.top + h * 0.72), v2(0.0, p.bottom), &[(0.0, rgba(0x3E6E95, 1.0)), (1.0, rgba(0x173B5C, 1.0))])?;
        dc.FillRectangle(&rect(p.left, p.top + h * 0.72, p.right, p.bottom), &water);
        for i in 0..6 {
            let y = p.top + h * (0.76 + i as f32 * 0.035);
            dc.FillRectangle(&rect(p.left + w * (0.1 + 0.13 * (i % 3) as f32), y, p.left + w * (0.35 + 0.13 * (i % 3) as f32), y + 1.2), gfx.solid(rgba(0xFFFFFF, 0.25)));
        }
        dc.PopLayer();
        Ok(())
    }
}
