//! Which Direct2D primitives trigger the Adreno driver's one-time private
//! memory jump (~64 MB, spikes/overlay-ui/RESULTS.md)? Draws one kind of
//! primitive for a few frames onto an offscreen target and prints the change
//! in private bytes. Run every kind in a fresh process: the jump happens once
//! per process.
//!
//! ```text
//! cargo run -p pilotlight-ui --release --example adreno_probe -- <kind> [--size WxH] [--dpi 168] [--warp]
//! options: --count N (rects, text, polylines), --aliased, --noclear,
//! --shot (draw a full-size opaque bitmap first, like the overlay), --target bitmap|cannot_draw|swap
//! kinds: none rect rrect_fill rrect_stroke ellipse lines path_stroke path_fill arcs layer text
//! ```

use pilotlight_ui::gfx::{Gfx, rect, rrect, v2};
use pilotlight_ui::metrics::mem_info;
use pilotlight_ui::text;
use pilotlight_ui::theme::rgba;
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::DWRITE_FONT_WEIGHT_NORMAL;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;
use windows::core::Result;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let kind = args.first().cloned().unwrap_or_else(|| "none".into());
    let opt = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
    };
    let (pw, ph) = opt("--size")
        .and_then(|s| s.split_once('x'))
        .map(|(w, h)| (w.parse().unwrap_or(2880u32), h.parse().unwrap_or(1800u32)))
        .unwrap_or((2880, 1800));
    let dpi: f32 = opt("--dpi").and_then(|d| d.parse().ok()).unwrap_or(168.0);
    let warp = args.iter().any(|a| a == "--warp");
    let count: usize = opt("--count").and_then(|c| c.parse().ok()).unwrap_or(300);
    let aliased = args.iter().any(|a| a == "--aliased");
    let noclear = args.iter().any(|a| a == "--noclear");
    let gfx = Gfx::with_driver(warp)?;
    // The real overlay renders into a composition swap chain; offscreen
    // bitmap targets behave differently on this driver, so both are probed.
    let mode = opt("--target").map(String::as_str).unwrap_or("bitmap");
    let mut swap: Option<IDXGISwapChain1> = None;
    let target = match mode {
        "bitmap" => gfx.create_target_bitmap(pw, ph, dpi)?,
        "cannot_draw" => gfx.create_bitmap(
            pw,
            ph,
            dpi,
            D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        )?,
        "swap" => unsafe {
            let desc = DXGI_SWAP_CHAIN_DESC1 {
                Width: pw,
                Height: ph,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
                BufferCount: 2,
                Scaling: DXGI_SCALING_STRETCH,
                SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
                AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED,
                ..Default::default()
            };
            let sc = gfx
                .dxgi_factory
                .CreateSwapChainForComposition(&gfx.d3d, &desc, None)?;
            let surface: IDXGISurface = sc.GetBuffer(0)?;
            let props = D2D1_BITMAP_PROPERTIES1 {
                pixelFormat: D2D1_PIXEL_FORMAT {
                    format: DXGI_FORMAT_B8G8R8A8_UNORM,
                    alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
                },
                dpiX: dpi,
                dpiY: dpi,
                bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
                ..Default::default()
            };
            let t = gfx.dc.CreateBitmapFromDxgiSurface(&surface, Some(&props))?;
            swap = Some(sc);
            t
        },
        other => {
            eprintln!("unknown target {other}");
            std::process::exit(2);
        }
    };
    let (w, h) = (pw as f32 * 96.0 / dpi, ph as f32 * 96.0 / dpi);
    let round = gfx.stroke_style_round()?;
    let fmt = text::format(&gfx, text::FONT_TEXT, 14.0, DWRITE_FONT_WEIGHT_NORMAL)?;
    let label = text::label(&gfx, &fmt, "Mit Google suchen")?;
    let circle = |i: usize, n: usize, r: f32| {
        let a = i as f32 / n as f32 * std::f32::consts::TAU;
        v2(w * 0.5 + r * a.cos(), h * 0.5 + r * a.sin())
    };
    let chip = gfx.create_target_bitmap(16, 16, 96.0)?;
    unsafe {
        gfx.dc.SetTarget(&chip);
        gfx.dc.BeginDraw();
        gfx.dc.Clear(Some(&rgba(0xFFFFFF, 1.0)));
        gfx.dc.EndDraw(None, None)?;
    }
    // Polyline kinds use --count segments too (default 200).
    let shot = if args.iter().any(|a| a == "--shot") {
        let px = vec![0x40u8; (pw * ph * 4) as usize];
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_IGNORE,
            },
            dpiX: dpi,
            dpiY: dpi,
            ..Default::default()
        };
        Some(unsafe {
            gfx.dc.CreateBitmap(
                D2D_SIZE_U {
                    width: pw,
                    height: ph,
                },
                Some(px.as_ptr() as *const _),
                pw * 4,
                &props,
            )?
        })
    } else {
        None
    };
    let n = if opt("--count").is_some() { count } else { 200 };
    let pts: Vec<_> = (0..=n).map(|i| circle(i, n, 150.0)).collect();
    let path = gfx.path(|s| unsafe {
        s.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
        s.AddLines(&pts[1..]);
        s.EndFigure(D2D1_FIGURE_END_OPEN);
    })?;
    let star = gfx.path(|s| unsafe {
        let c = v2(100.0, 100.0);
        s.BeginFigure(v2(c.x, c.y - 9.0), D2D1_FIGURE_BEGIN_FILLED);
        for (cx, cy, x, y) in [
            (1.3, -1.3, 9.0, 0.0),
            (1.3, 1.3, 0.0, 9.0),
            (-1.3, 1.3, -9.0, 0.0),
            (-1.3, -1.3, 0.0, -9.0),
        ] {
            s.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                point1: v2(c.x + cx, c.y + cy),
                point2: v2(c.x + x, c.y + y),
            });
        }
        s.EndFigure(D2D1_FIGURE_END_CLOSED);
    })?;
    let arcs = gfx.path(|s| unsafe {
        let (o, r) = (v2(300.0, 300.0), 18.0);
        s.BeginFigure(v2(o.x, o.y + 40.0), D2D1_FIGURE_BEGIN_HOLLOW);
        s.AddLine(v2(o.x, o.y + r));
        s.AddArc(&D2D1_ARC_SEGMENT {
            point: v2(o.x + r, o.y),
            size: D2D_SIZE_F {
                width: r,
                height: r,
            },
            rotationAngle: 0.0,
            sweepDirection: D2D1_SWEEP_DIRECTION_CLOCKWISE,
            arcSize: D2D1_ARC_SIZE_SMALL,
        });
        s.AddLine(v2(o.x + 40.0, o.y));
        s.EndFigure(D2D1_FIGURE_END_OPEN);
    })?;

    println!(
        "{} device, {mode} target {pw}x{ph} @ {dpi} dpi, kind {kind}",
        if warp { "WARP" } else { "hardware" }
    );
    let start = mem_info().private_bytes;
    for frame in 0..5 {
        let before = mem_info().private_bytes;
        unsafe {
            let dc = &gfx.dc;
            dc.SetTarget(&target);
            dc.SetDpi(dpi, dpi);
            dc.BeginDraw();
            if noclear {
                // An opaque full-target quad instead of Clear.
                dc.DrawBitmap(
                    &chip,
                    Some(&rect(0.0, 0.0, w, h)),
                    1.0,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                    None,
                );
            } else {
                dc.Clear(Some(&rgba(0x202020, 1.0)));
            }
            if let Some(shot) = &shot {
                // Like the overlay: the frozen screenshot covers everything first.
                dc.DrawBitmap(
                    shot,
                    Some(&rect(0.0, 0.0, w, h)),
                    1.0,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                    None,
                );
            }
            if aliased {
                dc.SetAntialiasMode(D2D1_ANTIALIAS_MODE_ALIASED);
            }
            let white = gfx.solid(rgba(0xFFFFFF, 0.9));
            match kind.as_str() {
                "none" => {}
                "rect" => {
                    for i in 0..count {
                        let (x, y) = ((i % 20) as f32 * 60.0, (i / 20) as f32 * 40.0);
                        dc.FillRectangle(&rect(x, y, x + 50.0, y + 20.0), white);
                    }
                }
                "rrect_fill" => {
                    for i in 0..count {
                        let (x, y) = ((i % 20) as f32 * 60.0, (i / 20) as f32 * 40.0);
                        dc.FillRoundedRectangle(&rrect(rect(x, y, x + 50.0, y + 20.0), 4.0), white);
                    }
                }
                "rrect_stroke" => {
                    for i in 0..10 {
                        let x = i as f32 * 90.0;
                        dc.DrawRoundedRectangle(
                            &rrect(rect(x, 100.0, x + 80.0, 300.0), 18.0),
                            white,
                            1.25,
                            None,
                        );
                    }
                }
                "ellipse" => {
                    for p in &pts {
                        dc.FillEllipse(
                            &D2D1_ELLIPSE {
                                point: *p,
                                radiusX: 2.25,
                                radiusY: 2.25,
                            },
                            white,
                        );
                    }
                }
                "lines" => {
                    for s in pts.windows(2) {
                        dc.DrawLine(s[0], s[1], white, 4.5, &round);
                    }
                }
                "path_stroke" => dc.DrawGeometry(&path, white, 4.5, &round),
                "path_fill" => {
                    for _ in 0..4 {
                        dc.FillGeometry(&star, white, None);
                    }
                }
                "arcs" => {
                    for _ in 0..4 {
                        dc.DrawGeometry(&arcs, white, 4.0, &round);
                    }
                }
                "full_rect" => dc.FillRectangle(&rect(0.0, 0.0, w, h), gfx.solid(rgba(0, 0.3))),
                "bitmap" => {
                    for i in 0..count {
                        let (x, y) = ((i % 20) as f32 * 60.0, (i / 20) as f32 * 40.0);
                        dc.DrawBitmap(
                            &chip,
                            Some(&rect(x, y, x + 50.0, y + 20.0)),
                            0.5,
                            D2D1_INTERPOLATION_MODE_LINEAR,
                            None,
                            None,
                        );
                    }
                }
                "layer_rects" => {
                    // Same rects as "rect", but rasterized inside a layer that
                    // only covers them.
                    let r = rect(0.0, 0.0, 1200.0, count.div_ceil(20) as f32 * 40.0);
                    dc.PushLayer(
                        &D2D1_LAYER_PARAMETERS1 {
                            contentBounds: r,
                            geometricMask: std::mem::ManuallyDrop::new(None),
                            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                            maskTransform: windows_numerics::Matrix3x2::identity(),
                            opacity: 1.0,
                            opacityBrush: std::mem::ManuallyDrop::new(None),
                            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
                        },
                        None,
                    );
                    for i in 0..count {
                        let (x, y) = ((i % 20) as f32 * 60.0, (i / 20) as f32 * 40.0);
                        dc.FillRectangle(&rect(x, y, x + 50.0, y + 20.0), white);
                    }
                    dc.PopLayer();
                }
                "stretch" => dc.DrawBitmap(
                    &chip,
                    Some(&rect(0.0, 0.0, w, h)),
                    0.2,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    None,
                    None,
                ),
                "many_layers" => {
                    for i in 0..count {
                        let (x, y) = ((i % 20) as f32 * 60.0, (i / 20) as f32 * 40.0);
                        let r = rect(x, y, x + 50.0, y + 20.0);
                        gfx.push_rounded_layer(r, 4.0, 1.0)?;
                        dc.FillRectangle(&r, white);
                        gfx.pop_layer();
                    }
                }
                "big_layer" => {
                    gfx.push_rounded_layer(rect(0.0, 0.0, w, h), 0.0, 1.0)?;
                    dc.FillRectangle(&rect(100.0, 100.0, 150.0, 120.0), white);
                    gfx.pop_layer();
                }
                "dim_hole" => {
                    let full = gfx.d2d_factory.CreateRectangleGeometry(&rect(0.0, 0.0, w, h))?;
                    let hole = gfx.d2d_factory.CreateRoundedRectangleGeometry(&rrect(
                        rect(300.0, 200.0, 700.0, 500.0),
                        18.0,
                    ))?;
                    let group = gfx.d2d_factory.CreateGeometryGroup(
                        D2D1_FILL_MODE_ALTERNATE,
                        &[Some(full.into()), Some(hole.into())],
                    )?;
                    dc.FillGeometry(&group, gfx.solid(rgba(0, 0.5)), None);
                }
                "layer" => {
                    gfx.push_rounded_layer(rect(100.0, 100.0, 700.0, 152.0), 26.0, 1.0)?;
                    dc.FillRectangle(&rect(100.0, 100.0, 700.0, 152.0), white);
                    gfx.pop_layer();
                }
                "text" => {
                    for i in 0..count.min(40) {
                        dc.DrawTextLayout(
                            v2(100.0, 40.0 + i as f32 * 24.0),
                            &label.layout,
                            white,
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                        );
                    }
                }
                other => {
                    eprintln!("unknown kind {other}");
                    std::process::exit(2);
                }
            }
            dc.EndDraw(None, None)?;
            if let Some(sc) = &swap {
                // Buffer 0 stays the target: with a single wrapped buffer the
                // flip only matters for driver bookkeeping, not for the image.
                let _ = sc.Present(0, DXGI_PRESENT(0));
            }
            gfx.d3d_ctx.Flush();
        }
        std::thread::sleep(std::time::Duration::from_millis(60));
        let after = mem_info().private_bytes;
        println!(
            "  frame {frame}: private {:+6.1} MB (now {:6.1} MB)",
            (after as f64 - before as f64) / 1048576.0,
            after as f64 / 1048576.0
        );
    }
    println!(
        "  total {:+.1} MB",
        (mem_info().private_bytes as f64 - start as f64) / 1048576.0
    );
    Ok(())
}
