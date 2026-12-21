//! Assistant pill: small acrylic window above the taskbar with an audio-reactive
//! gradient ring, a "listening" text line and an edge glow.

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::core::Result;
use windows_numerics::Matrix3x2;

use crate::ui::anim::{FLUENT_ACCELERATE, FLUENT_DECELERATE, Follower, progress};
use crate::ui::gfx::{Gfx, rect, rrect, v2};
use crate::ui::glow::GlowLayer;
use crate::ui::text::{self, Label};
use crate::ui::theme::{Mode, Theme, rgba, with_alpha};

pub const PILL_W: f32 = 400.0;
pub const PILL_H: f32 = 56.0;
/// DWM's DWMWCP_ROUND radius. Our border glow must follow the same curve
/// because DWM clips the window to it.
pub const DWM_RADIUS: f32 = 8.0;
pub const SHOW_DUR: f64 = 0.32;
pub const HIDE_DUR: f64 = 0.18;

/// Deterministic speech-like level in 0..1: phrases of ~1.4 s with pauses,
/// syllable-rate modulation and a little noise.
pub fn raw_level(t: f64) -> f32 {
    let phrase = t.rem_euclid(1.9);
    if phrase > 1.4 {
        return 0.02;
    }
    let tau = std::f64::consts::TAU;
    let syll = (0.5 + 0.5 * (t * tau * 3.1).sin()).powf(2.0) as f32;
    let modu = (0.6 + 0.4 * (t * tau * 0.7 + 1.3).sin()) as f32;
    let n = ((t * 30.0).floor() as u32).wrapping_mul(2_654_435_761);
    let noise = ((n >> 16) & 0xff) as f32 / 255.0 * 0.25;
    (syll * modu + noise).min(1.0)
}

pub struct PillScene {
    pub w: f32,
    pub h: f32,
    theme: Theme,
    glow: GlowLayer,
    /// Gradients are created once; per frame only their end points move.
    /// Creating gradient stop collections every frame shows up in CPU time
    /// and churns small GPU textures.
    spin: ID2D1LinearGradientBrush,
    shimmer: ID2D1LinearGradientBrush,
    text: Label,
    mic: Label,
    screen: Label,
    pub t_show: f64,
    pub t_hide: Option<f64>,
    level: Follower,
    last_update: f64,
}

impl PillScene {
    pub fn new(gfx: &Gfx, px_w: u32, px_h: u32, dpi: f32, theme: Theme, t_show: f64) -> Result<Self> {
        let scale = dpi / 96.0;
        // Half resolution: the pill is tiny, and the edge glow is thin enough
        // that quarter resolution would look blocky.
        let glow = GlowLayer::new(gfx, px_w, px_h, dpi, 0.5, 5.0)?;
        let body = text::format(gfx, text::FONT_TEXT, 15.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        let icons = text::format(gfx, text::FONT_ICONS, 16.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        let icons_small = text::format(gfx, text::FONT_ICONS, 13.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        let g = theme.glow;
        let spin = gfx.linear_gradient(v2(0.0, 0.0), v2(1.0, 0.0), &[(0.0, g[0]), (0.33, g[1]), (0.66, g[2]), (1.0, g[3])])?;
        let (base, hi) = (theme.text_secondary, theme.text_primary);
        let shimmer = gfx.linear_gradient(v2(0.0, 0.0), v2(1.0, 0.0), &[(0.0, base), (0.5, hi), (1.0, base)])?;
        Ok(Self {
            w: px_w as f32 / scale,
            h: px_h as f32 / scale,
            theme,
            glow,
            spin,
            shimmer,
            text: text::label(gfx, &body, "Sprich jetzt \u{2026}")?,
            mic: text::label(gfx, &icons_small, text::icon::MICROPHONE)?,
            screen: text::label(gfx, &icons, text::icon::SCREEN)?,
            t_show,
            t_hide: None,
            level: Follower::default(),
            last_update: t_show,
        })
    }

    pub fn update(&mut self, now: f64) {
        let dt = (now - self.last_update).max(0.0) as f32;
        self.last_update = now;
        // Fast attack, slower release: reads as "reacting to my voice"
        // without flickering on every syllable.
        self.level.step(raw_level(now - self.t_show), dt, 0.03, 0.18);
    }

    /// (opacity, scale) of the whole pill for show/hide.
    pub fn presence(&self, now: f64) -> (f32, f32) {
        if let Some(th) = self.t_hide {
            let p = FLUENT_ACCELERATE.eval(progress(now, th, HIDE_DUR));
            return (1.0 - p, 1.0 - 0.06 * p);
        }
        let p = FLUENT_DECELERATE.eval(progress(now, self.t_show, SHOW_DUR));
        (progress(now, self.t_show, SHOW_DUR * 0.6), 0.88 + 0.12 * p)
    }

    pub fn hidden(&self, now: f64) -> bool {
        self.t_hide.is_some_and(|t| now - t >= HIDE_DUR)
    }

    pub fn draw(&mut self, gfx: &Gfx, now: f64) -> Result<()> {
        let dc = &gfx.dc;
        let (w, h) = (self.w, self.h);
        let t = (now - self.t_show) as f32;
        let lv = self.level.value;
        let th = &self.theme;
        let dark = th.mode == Mode::Dark;
        let spin = t * 0.35;
        let orb = v2(30.0, h / 2.0);

        // ---- glow: edge ring that brightens with the voice + halo behind the orb
        self.glow.begin(gfx)?;
        unsafe {
            let ang = spin * std::f32::consts::TAU;
            let (s, c) = ang.sin_cos();
            let (cx, cy) = (w / 2.0, h / 2.0);
            let g = &self.spin;
            g.SetStartPoint(v2(cx - c * w * 0.5, cy - s * w * 0.5));
            g.SetEndPoint(v2(cx + c * w * 0.5, cy + s * w * 0.5));
            g.SetOpacity(0.35 + 0.65 * lv);
            gfx.dc.DrawRoundedRectangle(&rrect(rect(1.5, 1.5, w - 1.5, h - 1.5), DWM_RADIUS - 1.0), g, 3.0 + 3.0 * lv, None);
            let halo = 15.0 + 8.0 * lv;
            g.SetOpacity(0.5 + 0.5 * lv);
            gfx.dc.FillEllipse(&D2D1_ELLIPSE { point: orb, radiusX: halo, radiusY: halo }, g);
        }
        self.glow.end(gfx)?;
        unsafe {
            if dark {
                dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_ADD);
            }
            self.glow.composite(gfx, rect(0.0, 0.0, w, h), if dark { 0.75 } else { 0.9 });
            dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);

            // ---- crisp hairline in the rotating gradient, follows DWM's corner radius
            let ang = spin * std::f32::consts::TAU;
            let (s, c) = ang.sin_cos();
            let spin_b = &self.spin;
            spin_b.SetStartPoint(v2(w / 2.0 - c * w * 0.5, h / 2.0 - s * w * 0.5));
            spin_b.SetEndPoint(v2(w / 2.0 + c * w * 0.5, h / 2.0 + s * w * 0.5));
            spin_b.SetOpacity(0.25 + 0.6 * lv);
            dc.DrawRoundedRectangle(&rrect(rect(0.75, 0.75, w - 0.75, h - 0.75), DWM_RADIUS - 0.5), spin_b, 1.5, None);

            // ---- orb: rotating gradient ring around a mic glyph
            let r = 11.0 + 2.5 * lv;
            let ring = &self.spin;
            ring.SetStartPoint(v2(orb.x - c * r, orb.y - s * r));
            ring.SetEndPoint(v2(orb.x + c * r, orb.y + s * r));
            ring.SetOpacity(1.0);
            let fill = if dark { rgba(0xFFFFFF, 0.06 + 0.06 * lv) } else { rgba(0x000000, 0.04 + 0.04 * lv) };
            dc.FillEllipse(&D2D1_ELLIPSE { point: orb, radiusX: r, radiusY: r }, gfx.solid(fill));
            dc.DrawEllipse(&D2D1_ELLIPSE { point: orb, radiusX: r, radiusY: r }, ring, 2.25 + 0.75 * lv, None);
            dc.DrawTextLayout(v2(orb.x - self.mic.width / 2.0, orb.y - self.mic.height / 2.0), &self.mic.layout, gfx.solid(th.text_primary), D2D1_DRAW_TEXT_OPTIONS_NONE);

            // ---- "Sprich jetzt …" with a soft highlight sweeping through it
            let tx = 54.0;
            let ty = (h - self.text.height) / 2.0;
            let sweep = ((t * 0.55).rem_euclid(1.0) * 1.6 - 0.3) * self.text.width;
            self.shimmer.SetStartPoint(v2(tx + sweep - 60.0, 0.0));
            self.shimmer.SetEndPoint(v2(tx + sweep + 60.0, 0.0));
            dc.DrawTextLayout(v2(tx, ty), &self.text.layout, &self.shimmer, D2D1_DRAW_TEXT_OPTIONS_NONE);

            // ---- level meter dots: tiny visual confirmation the mic hears something
            for i in 0..4 {
                let x = tx + self.text.width + 14.0 + i as f32 * 7.0;
                let phase = raw_level(now - self.t_show - 0.06 * i as f64);
                let bh = 3.0 + 12.0 * phase * lv.max(0.15);
                dc.FillRoundedRectangle(&rrect(rect(x, h / 2.0 - bh / 2.0, x + 3.0, h / 2.0 + bh / 2.0), 1.5), gfx.solid(with_alpha(th.text_secondary, 0.75)));
            }

            // ---- screen-share button (inactive state)
            let bx = w - 44.0;
            dc.FillRoundedRectangle(&rrect(rect(bx, h / 2.0 - 16.0, bx + 32.0, h / 2.0 + 16.0), 6.0), gfx.solid(th.hover_fill));
            dc.DrawTextLayout(v2(bx + 16.0 - self.screen.width / 2.0, h / 2.0 - self.screen.height / 2.0), &self.screen.layout, gfx.solid(th.text_secondary), D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        Ok(())
    }
}

/// Offscreen preview: the pill composed over a fake acrylic backdrop on a
/// patch of the synthetic desktop, so light/dark can be checked without
/// putting anything on screen. DWM's real acrylic is approximated by
/// blur + tint + luminosity-ish wash.
pub fn render_snapshot(gfx: &Gfx, theme: Theme, dpi: f32, at: f64, path: &str) -> Result<()> {
    let scale = dpi / 96.0;
    let margin = 48.0;
    let (cw, ch) = (PILL_W + 2.0 * margin, PILL_H + 2.0 * margin + 40.0);
    let (pw, ph) = ((PILL_W * scale).round() as u32, (PILL_H * scale).round() as u32);
    let (cpw, cph) = ((cw * scale).round() as u32, (ch * scale).round() as u32);
    let desk_w = 2880u32.max(cpw);
    let desk_h = 1800u32.max(cph);
    let desktop = crate::capture::synthetic_desktop(gfx, desk_w, desk_h, dpi, theme.mode)?;
    let canvas = gfx.create_target_bitmap(cpw, cph, dpi)?;
    let content = gfx.create_target_bitmap(pw, ph, dpi)?;
    let mut scene = PillScene::new(gfx, pw, ph, dpi, theme.clone(), 0.0)?;
    let mut t = 0.0;
    while t < at {
        scene.update(t);
        t += 1.0 / 120.0;
    }
    scene.update(at);
    let (opacity, sc) = scene.presence(at);
    unsafe {
        let dc = &gfx.dc;
        // Pill content (what our swap chain would contain).
        dc.SetTarget(&content);
        dc.SetDpi(dpi, dpi);
        dc.BeginDraw();
        dc.Clear(Some(&rgba(0, 0.0)));
        scene.draw(gfx, at)?;
        dc.EndDraw(None, None)?;

        // Canvas: desktop patch where the pill sits (bottom centre, above taskbar).
        dc.SetTarget(&canvas);
        dc.BeginDraw();
        let desk_dip_w = desk_w as f32 / scale;
        let desk_dip_h = desk_h as f32 / scale;
        let src_x = desk_dip_w / 2.0 - cw / 2.0;
        let src_y = desk_dip_h - ch;
        dc.DrawBitmap(&desktop, Some(&rect(0.0, 0.0, cw, ch)), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, Some(&rect(src_x, src_y, src_x + cw, src_y + ch)), None);
        let pill = rect(margin, margin, margin + PILL_W, margin + PILL_H);
        let center = v2((pill.left + pill.right) / 2.0, (pill.top + pill.bottom) / 2.0);
        dc.SetTransform(&Matrix3x2::scale_around(sc, sc, center));
        let geo = gfx.rounded_rect_geometry(rrect(pill, DWM_RADIUS))?;
        let (shadow, off) = gfx.make_shadow(PILL_W, PILL_H, DWM_RADIUS, 16.0, rgba(0, if theme.mode == Mode::Dark { 0.5 } else { 0.22 }), dpi)?;
        dc.DrawBitmap(&shadow, Some(&rect(pill.left + off, pill.top + off + 6.0, pill.right - off, pill.bottom - off + 6.0)), opacity, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
        let params = D2D1_LAYER_PARAMETERS1 {
            contentBounds: pill,
            geometricMask: std::mem::ManuallyDrop::new(Some(windows::core::Interface::cast(&geo)?)),
            maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
            maskTransform: Matrix3x2::identity(),
            opacity,
            opacityBrush: std::mem::ManuallyDrop::new(None),
            layerOptions: D2D1_LAYER_OPTIONS1_NONE,
        };
        dc.PushLayer(&params, None);
        let blur = gfx.gaussian_blur(30.0, true)?;
        blur.SetInput(0, &desktop, true);
        let img = blur.GetOutput()?;
        let src = rect(src_x + pill.left, src_y + pill.top, src_x + pill.right, src_y + pill.bottom);
        dc.DrawImage(&img, Some(&v2(pill.left, pill.top)), Some(&src), D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
        let tint = if theme.mode == Mode::Dark { rgba(0x2C2C2C, 0.80) } else { rgba(0xFCFCFC, 0.80) };
        dc.FillRectangle(&pill, gfx.solid(tint));
        dc.DrawBitmap(&content, Some(&pill), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
        dc.PopLayer();
        // DWM draws a 1px system border on rounded windows.
        let border = if theme.mode == Mode::Dark { rgba(0xFFFFFF, 0.10 * opacity) } else { rgba(0x000000, 0.10 * opacity) };
        dc.DrawRoundedRectangle(&rrect(crate::ui::gfx::inflate(pill, 0.5), DWM_RADIUS + 0.5), gfx.solid(border), 1.0, None);
        dc.SetTransform(&Matrix3x2::identity());
        dc.EndDraw(None, None)?;
    }
    gfx.save_png(&canvas, path, None)
}
