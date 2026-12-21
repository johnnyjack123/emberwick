//! Circle to Search overlay: frozen screenshot, glow sweep, lasso, selection
//! frame and floating action bar.

use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::core::{Interface, Result};
use windows_numerics::{Matrix3x2, Vector2};

use crate::ui::anim::{self, Follower, ease_in_out_cubic, ease_out_cubic, lerp, progress, smoothstep};
use crate::ui::gfx::{Gfx, catmull_rom, inflate, rect, rrect, v2};
use crate::ui::glow::GlowLayer;
use crate::ui::text::{self, Label};
use crate::ui::theme::{Mode, Theme, mix, rgba, with_alpha};

const BAR_PAD: f32 = 6.0;
const BTN_H: f32 = 40.0;
const BTN_PAD_X: f32 = 16.0;
const ICON_BOX: f32 = 16.0;
const ICON_GAP: f32 = 8.0;
const BTN_GAP: f32 = 4.0;
const SEL_RADIUS: f32 = 18.0;
/// The glow line runs this far inside the screen edge (half of the rim stays visible).
const EDGE_INSET: f32 = 1.0;

#[derive(Clone, Copy)]
enum Icon {
    Glyph(&'static str),
    Sparkle,
}

const BUTTONS: [(&str, Icon); 4] = [
    ("Mit Google suchen", Icon::Glyph(text::icon::SEARCH)),
    ("Text kopieren", Icon::Glyph(text::icon::COPY)),
    ("Bild kopieren", Icon::Glyph(text::icon::PICTURE)),
    ("KI fragen", Icon::Sparkle),
];

/// Input the demo script feeds into the scene (live `--demo` and snapshots).
#[derive(Clone, Debug)]
pub enum SimEvent {
    Down(Vector2),
    Move(Vector2),
    Up(Vector2),
    /// Pointer glides from wherever it is at `frac == 0` to the centre of button `index`.
    TowardsButton { index: usize, frac: f32 },
    Escape,
}

/// Timeline of the demo: open, idle, draw a loop around the target, release,
/// hover two buttons, close. Times are seconds after opening.
pub fn demo_script(w: f32, h: f32) -> Vec<(f64, SimEvent)> {
    let (l, t, r, b) = crate::capture::DEMO_TARGET;
    let c = v2(w * (l + r) / 2.0, h * (t + b) / 2.0);
    let rx = w * (r - l) / 2.0 + 34.0;
    let ry = h * (b - t) / 2.0 + 30.0;
    let mut ev = Vec::new();
    let (t0, dur) = (1.25, 0.8);
    let n = (dur * 120.0) as usize;
    let mut last = c;
    for i in 0..=n {
        let s = i as f32 / n as f32;
        let th = (-110.0f32 + 385.0 * ease_in_out_cubic(s)).to_radians();
        let wob = 1.0 + 0.035 * (5.0 * th).sin() + 0.015 * (11.0 * th + 1.0).sin();
        let p = v2(c.x + rx * wob * th.cos(), c.y + ry * wob * th.sin());
        let at = t0 + dur * s as f64;
        ev.push((at, if i == 0 { SimEvent::Down(p) } else { SimEvent::Move(p) }));
        last = p;
    }
    ev.push((t0 + dur + 0.001, SimEvent::Up(last)));
    let glide = |ev: &mut Vec<(f64, SimEvent)>, start: f64, index: usize| {
        for i in 0..=36 {
            let f = i as f32 / 36.0;
            ev.push((start + 0.3 * f as f64, SimEvent::TowardsButton { index, frac: f }));
        }
    };
    glide(&mut ev, 2.55, 1);
    glide(&mut ev, 3.45, 0);
    ev.push((4.15, SimEvent::Escape));
    ev
}

struct Selection {
    from: D2D_RECT_F,
    to: D2D_RECT_F,
    t: f64,
}

struct Deferred {
    labels: Vec<Label>,
    icons: Vec<Option<Label>>,
    hint: Label,
    noise: ID2D1BitmapBrush1,
    bar_w: f32,
    btn_w: Vec<f32>,
    bar_shadow: (ID2D1Bitmap1, f32),
    hint_shadow: (ID2D1Bitmap1, f32),
    /// Frozen screenshot, downscaled 8x and blurred once: the backdrop of all
    /// acrylic surfaces. Blurring the full 5 MP frame through the effect graph
    /// every frame cost ~100 MB of D2D intermediates and several ms per frame.
    backdrop: ID2D1Bitmap1,
}

pub struct OverlayScene {
    pub w: f32,
    pub h: f32,
    dpi: f32,
    shot: ID2D1Bitmap1,
    theme: Theme,
    glow: GlowLayer,
    round: ID2D1StrokeStyle,
    /// Indexed by (round_start, round_end) for the edge segments.
    edge_caps: [ID2D1StrokeStyle; 4],
    cycle: ID2D1LinearGradientBrush,
    wash: Vec<ID2D1RadialGradientBrush>,
    sweep: ID2D1LinearGradientBrush,
    px: (u32, u32),
    deferred: Option<Deferred>,
    pub t_open: f64,
    stroke: Vec<Vector2>,
    drawing: bool,
    t_stroke_end: f64,
    sel: Option<Selection>,
    pointer: Option<Vector2>,
    glide_from: Option<Vector2>,
    pressed: Option<usize>,
    hover: [Follower; 4],
    t_hint_hide: Option<f64>,
    pub closing: Option<f64>,
    last_update: f64,
    pub last_action: Option<&'static str>,
}

impl OverlayScene {
    pub fn new(gfx: &Gfx, shot: ID2D1Bitmap1, px_w: u32, px_h: u32, dpi: f32, theme: Theme, t_open: f64) -> Result<Self> {
        let scale = dpi / 96.0;
        // Quarter resolution is plenty for a 14 DIP blur and keeps the per-frame
        // blur at ~0.3 MP instead of 5 MP.
        let glow = GlowLayer::new(gfx, px_w, px_h, dpi, 0.25, 14.0)?;
        let wash = theme
            .glow
            .iter()
            .map(|c| gfx.radial_gradient(v2(0.0, 0.0), 1.0, 1.0, &[(0.0, *c), (0.55, with_alpha(*c, 0.45)), (1.0, with_alpha(*c, 0.0))]))
            .collect::<Result<Vec<_>>>()?;
        let sweep = gfx.linear_gradient(v2(0.0, 0.0), v2(1.0, 0.0), &[(0.0, rgba(0xFFFFFF, 0.0)), (0.5, rgba(0xFFFFFF, 1.0)), (1.0, rgba(0xFFFFFF, 0.0))])?;
        let cycle = gfx.cycle_brush(&theme.glow)?;
        Ok(Self {
            w: px_w as f32 / scale,
            h: px_h as f32 / scale,
            dpi,
            shot,
            theme,
            glow,
            round: gfx.stroke_style_round()?,
            edge_caps: [gfx.stroke_style(false, false)?, gfx.stroke_style(false, true)?, gfx.stroke_style(true, false)?, gfx.stroke_style(true, true)?],
            cycle,
            wash,
            sweep,
            px: (px_w, px_h),
            deferred: None,
            t_open,
            stroke: Vec::new(),
            drawing: false,
            t_stroke_end: 0.0,
            sel: None,
            pointer: None,
            glide_from: None,
            pressed: None,
            hover: [Follower::default(); 4],
            t_hint_hide: None,
            closing: None,
            last_update: t_open,
            last_action: None,
        })
    }

    /// Fonts, text layouts, noise and shadows. Not needed for the first frame
    /// (which only shows the frozen screenshot), so they are built after it is
    /// on screen to keep time-to-first-frame low.
    pub fn prepare_deferred(&mut self, gfx: &Gfx) -> Result<()> {
        if self.deferred.is_some() {
            return Ok(());
        }
        let label_fmt = text::format(gfx, text::FONT_TEXT, 14.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        let primary_fmt = text::format(gfx, text::FONT_TEXT, 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD)?;
        let icon_fmt = text::format(gfx, text::FONT_ICONS, ICON_BOX, DWRITE_FONT_WEIGHT_NORMAL)?;
        let hint_fmt = text::format(gfx, text::FONT_TEXT, 14.0, DWRITE_FONT_WEIGHT_NORMAL)?;
        let mut labels = Vec::new();
        let mut icons = Vec::new();
        let mut btn_w = Vec::new();
        for (i, (name, icon)) in BUTTONS.iter().enumerate() {
            let l = text::label(gfx, if i == 0 { &primary_fmt } else { &label_fmt }, name)?;
            btn_w.push(BTN_PAD_X * 2.0 + ICON_BOX + ICON_GAP + l.width);
            labels.push(l);
            icons.push(match icon {
                Icon::Glyph(g) => Some(text::label(gfx, &icon_fmt, g)?),
                Icon::Sparkle => None,
            });
        }
        let bar_w = BAR_PAD * 2.0 + btn_w.iter().sum::<f32>() + BTN_GAP * (BUTTONS.len() - 1) as f32;
        let bar_h = BTN_H + BAR_PAD * 2.0;
        let hint = text::label(gfx, &hint_fmt, "Kreise etwas ein, um es zu suchen")?;
        let hint_w = hint.width + 32.0 + 24.0;
        let noise = make_noise(gfx, self.dpi)?;
        let bar_shadow = gfx.make_shadow(bar_w, bar_h, bar_h / 2.0, 14.0, self.theme.shadow, self.dpi)?;
        let hint_shadow = gfx.make_shadow(hint_w, 40.0, 20.0, 12.0, self.theme.shadow, self.dpi)?;
        let backdrop = self.make_backdrop(gfx)?;
        self.deferred = Some(Deferred { labels, icons, hint, noise, bar_w, btn_w, bar_shadow, hint_shadow, backdrop });
        Ok(())
    }

    fn make_backdrop(&self, gfx: &Gfx) -> Result<ID2D1Bitmap1> {
        const F: f32 = 0.125;
        let (bw, bh) = ((self.px.0 as f32 * F).ceil() as u32, (self.px.1 as f32 * F).ceil() as u32);
        let small_dpi = self.dpi * F;
        let small = gfx.create_target_bitmap(bw, bh, small_dpi)?;
        let blurred = gfx.create_target_bitmap(bw, bh, small_dpi)?;
        unsafe {
            let dc = &gfx.dc;
            let old = dc.GetTarget().ok();
            let (mut ox, mut oy) = (0.0, 0.0);
            dc.GetDpi(&mut ox, &mut oy);
            let old_tf = crate::ui::gfx::get_transform(dc);
            dc.SetTransform(&Matrix3x2::identity());
            dc.SetTarget(&small);
            dc.SetDpi(small_dpi, small_dpi);
            dc.DrawBitmap(&self.shot, Some(&rect(0.0, 0.0, self.w, self.h)), 1.0, D2D1_INTERPOLATION_MODE_HIGH_QUALITY_CUBIC, None, None);
            let blur = gfx.gaussian_blur(30.0, true)?;
            blur.SetInput(0, &small, true);
            dc.SetTarget(&blurred);
            dc.Clear(Some(&rgba(0, 0.0)));
            dc.DrawImage(&blur.GetOutput()?, None, None, D2D1_INTERPOLATION_MODE_LINEAR, D2D1_COMPOSITE_MODE_SOURCE_OVER);
            if let Some(t) = &old {
                dc.SetTarget(t);
            }
            dc.SetDpi(ox, oy);
            dc.SetTransform(&old_tf);
        }
        Ok(blurred)
    }

    // ---------------------------------------------------------------- input

    pub fn pointer_down(&mut self, p: Vector2, now: f64) {
        self.pointer = Some(p);
        if let Some(i) = self.button_at(p) {
            self.pressed = Some(i);
            return;
        }
        self.stroke.clear();
        self.stroke.push(p);
        self.drawing = true;
        self.sel = None;
        self.t_hint_hide.get_or_insert(now);
    }

    pub fn pointer_move(&mut self, p: Vector2, history: &[Vector2]) {
        self.pointer = Some(p);
        if self.drawing {
            for &q in history.iter().chain(std::iter::once(&p)) {
                let last = *self.stroke.last().unwrap();
                // Sub-DIP samples add nothing visible but make the spline wobble.
                if dist(last, q) >= 1.0 {
                    self.stroke.push(q);
                }
            }
        }
    }

    pub fn pointer_up(&mut self, p: Vector2, now: f64) {
        self.pointer = Some(p);
        if let Some(i) = self.pressed.take() {
            if self.button_at(p) == Some(i) {
                self.last_action = Some(BUTTONS[i].0);
            }
            return;
        }
        if !self.drawing {
            return;
        }
        self.drawing = false;
        self.t_stroke_end = now;
        let bb = bbox(&self.stroke);
        let tiny = bb.right - bb.left < 24.0 && bb.bottom - bb.top < 24.0;
        // A tap selects a default-sized region around the tap, like Android.
        let bb = if tiny { rect(p.x - 110.0, p.y - 80.0, p.x + 110.0, p.y + 80.0) } else { bb };
        let to = clamp_rect(inflate(bb, 8.0), self.w, self.h, 6.0);
        self.sel = Some(Selection { from: inflate(to, 26.0), to, t: now });
    }

    pub fn pointer_leave(&mut self) {
        self.pointer = None;
    }

    pub fn escape(&mut self, now: f64) {
        self.closing.get_or_insert(now);
    }

    pub fn apply(&mut self, e: &SimEvent, now: f64) {
        match e {
            SimEvent::Down(p) => self.pointer_down(*p, now),
            SimEvent::Move(p) => self.pointer_move(*p, &[]),
            SimEvent::Up(p) => self.pointer_up(*p, now),
            SimEvent::TowardsButton { index, frac } => {
                if *frac == 0.0 || self.glide_from.is_none() {
                    self.glide_from = Some(self.pointer.unwrap_or(v2(self.w / 2.0, self.h / 2.0)));
                }
                let from = self.glide_from.unwrap();
                if let Some(r) = self.button_rects().get(*index) {
                    let c = v2((r.left + r.right) / 2.0, (r.top + r.bottom) / 2.0);
                    let f = ease_in_out_cubic(*frac);
                    self.pointer = Some(v2(lerp(from.x, c.x, f), lerp(from.y, c.y, f)));
                }
            }
            SimEvent::Escape => self.escape(now),
        }
    }

    /// Steps input-driven followers (hover). Separate from `draw` so snapshots
    /// can simulate the same time steps as the live loop.
    pub fn update(&mut self, now: f64) {
        let dt = (now - self.last_update).max(0.0) as f32;
        self.last_update = now;
        let hovered = self.pointer.and_then(|p| self.button_at(p));
        for i in 0..BUTTONS.len() {
            let target = if hovered == Some(i) { 1.0 } else { 0.0 };
            self.hover[i].step(target, dt, 0.06, 0.12);
        }
    }

    pub fn close_progress(&self, now: f64) -> Option<f32> {
        self.closing.map(|t| progress(now, t, 0.18))
    }

    // --------------------------------------------------------------- layout

    pub fn bar_bounds(&self) -> Option<D2D_RECT_F> {
        self.bar_rect()
    }

    pub fn theme_dim_outside(&self) -> f32 {
        self.theme.dim_outside_selection
    }

    fn bar_rect(&self) -> Option<D2D_RECT_F> {
        let d = self.deferred.as_ref()?;
        let s = self.sel.as_ref()?;
        let bar_h = BTN_H + BAR_PAD * 2.0;
        let to = s.to;
        let x = ((to.left + to.right) / 2.0 - d.bar_w / 2.0).clamp(16.0, self.w - 16.0 - d.bar_w);
        let mut y = to.bottom + 18.0;
        if y + bar_h > self.h - 16.0 {
            y = to.top - 18.0 - bar_h;
        }
        if y < 16.0 {
            y = to.bottom - bar_h - 16.0;
        }
        Some(rect(x, y, x + d.bar_w, y + bar_h))
    }

    fn button_rects(&self) -> Vec<D2D_RECT_F> {
        let (Some(bar), Some(d)) = (self.bar_rect(), self.deferred.as_ref()) else { return Vec::new() };
        let mut x = bar.left + BAR_PAD;
        d.btn_w
            .iter()
            .map(|w| {
                let r = rect(x, bar.top + BAR_PAD, x + w, bar.top + BAR_PAD + BTN_H);
                x += w + BTN_GAP;
                r
            })
            .collect()
    }

    fn button_at(&self, p: Vector2) -> Option<usize> {
        if self.drawing {
            return None;
        }
        self.button_rects().iter().position(|r| p.x >= r.left && p.x <= r.right && p.y >= r.top && p.y <= r.bottom)
    }

    // ---------------------------------------------------------------- draw

    pub fn draw(&mut self, gfx: &Gfx, now: f64) -> Result<()> {
        let dc = &gfx.dc;
        let full = rect(0.0, 0.0, self.w, self.h);
        let dt = (now - self.t_open) as f32;
        let th = &self.theme;
        let sel_rect = self.current_selection_rect(now);
        unsafe {
            dc.SetTransform(&Matrix3x2::identity());
            dc.Clear(Some(&rgba(0x000000, 1.0)));
            // 1:1 texel to pixel mapping, so nearest neighbour is exact and cheapest.
            dc.DrawBitmap(&self.shot, Some(&full), 1.0, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, None, None);

            // ---- dim (+ selection cut-out)
            let base_dim = th.dim * ease_out_cubic(progress(now, self.t_open, 0.35));
            let sel_k = self.sel.as_ref().map_or(0.0, |s| ease_out_cubic(progress(now, s.t, 0.32)));
            if let Some(sr) = sel_rect {
                let outside = lerp(base_dim, th.dim_outside_selection, sel_k);
                let inside = lerp(base_dim, 0.0, sel_k);
                let hole = gfx.rounded_rect_geometry(rrect(sr, SEL_RADIUS))?;
                let all = gfx.d2d_factory.CreateRectangleGeometry(&full)?;
                let group = gfx.d2d_factory.CreateGeometryGroup(D2D1_FILL_MODE_ALTERNATE, &[Some(all.cast()?), Some(hole.cast()?)])?;
                dc.FillGeometry(&group, gfx.solid(rgba(0x000000, outside)), None);
                if inside > 0.001 {
                    dc.FillRoundedRectangle(&rrect(sr, SEL_RADIUS), gfx.solid(rgba(0x000000, inside)));
                }
            } else if base_dim > 0.0 {
                dc.FillRectangle(&full, gfx.solid(rgba(0x000000, base_dim)));
            }

            // ---- aurora wash: one soft band of the four colours rising up the screen
            let wash_p = progress(now, self.t_open + 0.04, 0.95);
            if wash_p > 0.0 && wash_p < 1.0 {
                let env = (wash_p * std::f32::consts::PI).sin().powf(1.4);
                let yc = lerp(self.h + 260.0, -320.0, ease_in_out_cubic(wash_p));
                let a = if th.mode == Mode::Dark { 0.26 } else { 0.30 } * env;
                for i in 0..4 {
                    let fx = [0.14, 0.38, 0.62, 0.86][i] + 0.03 * ((dt * 2.0 + i as f32) * 1.7).sin();
                    let cx = self.w * fx;
                    let cy = yc + [0.0, 40.0, -30.0, 20.0][i];
                    let (rx, ry) = (self.w * 0.24, 230.0);
                    let b = &self.wash[i];
                    b.SetCenter(v2(cx, cy));
                    b.SetRadiusX(rx);
                    b.SetRadiusY(ry);
                    b.SetOpacity(a);
                    dc.FillRectangle(&rect(cx - rx, cy - ry, cx + rx, cy + ry), b);
                }
            }
        }

        // ---- glow layer: edge glow, lasso glow, selection glow
        self.glow.begin(gfx)?;
        let edge_i = self.edge_intensity(now);
        let phase = dt * 0.07;
        if edge_i > 0.001 {
            self.draw_edge_glow(gfx, now, edge_i, phase)?;
        }
        let stroke_alpha = self.stroke_alpha(now);
        if stroke_alpha > 0.001 && self.stroke.len() > 1 {
            self.draw_stroke_glow(gfx, stroke_alpha, phase)?;
        }
        if let Some(sr) = sel_rect {
            let k = self.sel.as_ref().map_or(0.0, |s| ease_out_cubic(progress(now, s.t, 0.4)));
            self.draw_bracket_glow(gfx, sr, k)?;
        }
        self.glow.end(gfx)?;
        unsafe {
            let th = &self.theme;
            // Light content would wash additive glow out to white; use normal
            // alpha blending there and additive only on dark themes.
            if th.mode == Mode::Dark {
                gfx.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_ADD);
            }
            self.glow.composite(gfx, rect(0.0, 0.0, self.w, self.h), th.glow_strength.min(1.0));
            if th.mode == Mode::Light && th.glow_strength > 1.0 {
                self.glow.composite(gfx, rect(0.0, 0.0, self.w, self.h), th.glow_strength - 1.0);
            }
            gfx.dc.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
        }

        // ---- crisp layers on top
        if edge_i > 0.001 {
            self.draw_edge_rim(gfx, now, edge_i, phase)?;
        }
        if self.stroke.len() > 1 {
            // After release the crisp stroke retracts (tail chases the head)
            // instead of fading: a translucent brush on a self-overlapping
            // stroke costs D2D extra work, an opaque one is a plain fill.
            let retract = if self.drawing { 0.0 } else { ease_in_out_cubic(progress(now, self.t_stroke_end, 0.38)) };
            if retract < 0.999 {
                let pts = trim_polyline(&self.stroke, retract);
                let flat = catmull_rom(&pts, 2.5);
                let path = gfx.path(|s| unsafe {
                    s.BeginFigure(flat[0], D2D1_FIGURE_BEGIN_HOLLOW);
                    s.AddLines(&flat[1..]);
                    s.EndFigure(D2D1_FIGURE_END_OPEN);
                })?;
                let width = 4.5 * (1.0 - 0.5 * retract);
                unsafe { gfx.dc.DrawGeometry(&path, gfx.solid(rgba(0xFFFFFF, 1.0)), width, &self.round) };
            }
        }
        if let Some(sr) = sel_rect {
            self.draw_selection_frame(gfx, sr, now)?;
        }
        self.draw_hint(gfx, now)?;
        self.draw_bar(gfx, now)?;
        Ok(())
    }

    fn current_selection_rect(&self, now: f64) -> Option<D2D_RECT_F> {
        let s = self.sel.as_ref()?;
        let k = anim::spring((now - s.t) as f32, 22.0, 0.72);
        Some(rect(lerp(s.from.left, s.to.left, k), lerp(s.from.top, s.to.top, k), lerp(s.from.right, s.to.right, k), lerp(s.from.bottom, s.to.bottom, k)))
    }

    fn edge_intensity(&self, now: f64) -> f32 {
        let dt = (now - self.t_open) as f32;
        let rise = smoothstep(0.0, 0.15, dt);
        let idle = 0.62 + 0.08 * (dt * std::f32::consts::TAU / 3.2).sin();
        let settle = ease_in_out_cubic((dt - 0.6) / 0.8);
        let mut i = rise * lerp(1.0, idle, settle);
        if self.drawing {
            i *= 0.75;
        }
        if let Some(s) = &self.sel {
            i *= lerp(1.0, 0.35, ease_out_cubic(progress(now, s.t, 0.4)));
        }
        i
    }

    fn stroke_alpha(&self, now: f64) -> f32 {
        if self.drawing { 1.0 } else if self.stroke.is_empty() { 0.0 } else { 1.0 - ease_out_cubic(progress(now, self.t_stroke_end, 0.35)) }
    }

    /// The edge path: two halves that start at the bottom centre and run up
    /// both sides to the top centre, cut at the current reveal length.
    /// Returns (segments as (from, to, u_from, u_to), front points, reveal).
    fn edge_segments(&self, now: f64) -> (Vec<(Vector2, Vector2, f32, f32, usize)>, Vec<Vector2>, f32) {
        let (w, h) = (self.w, self.h);
        let reveal = ease_in_out_cubic(progress(now, self.t_open + 0.02, 0.62));
        let per = 2.0 * (w + h);
        let e = EDGE_INSET;
        // Clockwise perimeter coordinate (from top-left) for colour lookup.
        let u_of = |p: Vector2| -> f32 {
            if p.y <= e + 0.01 {
                p.x / per
            } else if p.x >= w - e - 0.01 {
                (w + p.y) / per
            } else if p.y >= h - e - 0.01 {
                (w + h + (w - p.x)) / per
            } else {
                (2.0 * w + h + (h - p.y)) / per
            }
        };
        let left = [v2(w / 2.0, h - e), v2(e, h - e), v2(e, e), v2(w / 2.0, e)];
        let right = [v2(w / 2.0, h - e), v2(w - e, h - e), v2(w - e, e), v2(w / 2.0, e)];
        let draw_len = reveal * (w + h);
        let mut segs = Vec::new();
        let mut fronts = Vec::new();
        for path in [left, right] {
            let mut acc = 0.0;
            let mut front = path[0];
            for (i, seg) in path.windows(2).enumerate() {
                let (a, b) = (seg[0], seg[1]);
                let len = dist(a, b);
                if acc >= draw_len {
                    break;
                }
                let take = ((draw_len - acc) / len).min(1.0);
                let end = v2(lerp(a.x, b.x, take), lerp(a.y, b.y, take));
                let (ua, ub) = (u_of(a), u_of(end));
                // Wrap-around at top-left would make the gradient run backwards.
                let ub = if (ub - ua).abs() > 0.5 { if ub < ua { ub + 1.0 } else { ub - 1.0 } } else { ub };
                // Flat cap where the two halves meet (bottom/top centre).
                let round_start = i != 0;
                let round_end = !(i == 2 && take >= 1.0);
                segs.push((a, end, ua, ub, (round_start as usize) * 2 + round_end as usize));
                acc += len;
                front = end;
            }
            fronts.push(front);
        }
        (segs, fronts, reveal)
    }

    /// Points the cached WRAP gradient so that perimeter coordinate `ua` sits
    /// at `a` and the colour cycle advances one full turn per perimeter length.
    fn edge_brush(&self, a: Vector2, b: Vector2, ua: f32, ub: f32, phase: f32) -> &ID2D1LinearGradientBrush {
        let per = 2.0 * (self.w + self.h);
        let len = dist(a, b).max(1e-3);
        let sign = if ub >= ua { 1.0 } else { -1.0 };
        let d = v2((b.x - a.x) / len * sign, (b.y - a.y) / len * sign);
        let k = (ua + phase).rem_euclid(1.0) * per;
        let s = v2(a.x - d.x * k, a.y - d.y * k);
        unsafe {
            self.cycle.SetStartPoint(s);
            self.cycle.SetEndPoint(v2(s.x + d.x * per, s.y + d.y * per));
        }
        &self.cycle
    }

    /// Soft part of the edge glow (goes through the blurred layer). Three
    /// widths approximate a light falloff: wide wash, mid band, hot core.
    fn draw_edge_glow(&self, gfx: &Gfx, now: f64, intensity: f32, phase: f32) -> Result<()> {
        let (segs, fronts, reveal) = self.edge_segments(now);
        for (a, b, ua, ub, caps) in segs {
            if dist(a, b) < 0.5 {
                continue;
            }
            let brush = self.edge_brush(a, b, ua, ub, phase);
            unsafe {
                for (width, alpha) in [(110.0, 0.32), (34.0, 0.7), (8.0, 1.0)] {
                    brush.SetOpacity(alpha * intensity);
                    gfx.dc.DrawLine(a, b, brush, width, &self.edge_caps[caps]);
                }
            }
        }
        if reveal < 1.0 {
            // Bright "comet head" at the front while the glow is travelling.
            let head = (1.0 - reveal).powf(0.6) * intensity;
            for f in fronts {
                let c = self.theme.glow_at(self.perimeter_u(f) + phase);
                unsafe {
                    gfx.dc.FillEllipse(&D2D1_ELLIPSE { point: f, radiusX: 44.0, radiusY: 44.0 }, gfx.solid(with_alpha(mix(c, rgba(0xFFFFFF, 1.0), 0.4), head)));
                }
            }
        }
        Ok(())
    }

    /// Crisp rim drawn at full resolution on top of the soft glow; gives the
    /// glow a defined light source at the bezel instead of a muddy haze.
    fn draw_edge_rim(&self, gfx: &Gfx, now: f64, intensity: f32, phase: f32) -> Result<()> {
        let (segs, _, _) = self.edge_segments(now);
        for (a, b, ua, ub, caps) in segs {
            if dist(a, b) < 0.5 {
                continue;
            }
            let brush = self.edge_brush(a, b, ua, ub, phase);
            unsafe {
                brush.SetOpacity(0.9 * intensity);
                gfx.dc.DrawLine(a, b, brush, 5.0, &self.edge_caps[caps]);
            }
        }
        Ok(())
    }

    fn perimeter_u(&self, p: Vector2) -> f32 {
        let (w, h) = (self.w, self.h);
        let per = 2.0 * (w + h);
        let e = EDGE_INSET + 0.01;
        if p.y <= e {
            p.x / per
        } else if p.x >= w - e {
            (w + p.y) / per
        } else if p.y >= h - e {
            (w + h + (w - p.x)) / per
        } else {
            (2.0 * w + h + (h - p.y)) / per
        }
    }

    fn draw_stroke_glow(&self, gfx: &Gfx, alpha: f32, phase: f32) -> Result<()> {
        let total: f32 = self.stroke.windows(2).map(|s| dist(s[0], s[1])).sum::<f32>().max(1.0);
        let mut acc = 0.0;
        let mut seg_start = self.stroke[0];
        let mut seg_len = 0.0;
        for s in self.stroke.windows(2) {
            let d = dist(s[0], s[1]);
            acc += d;
            seg_len += d;
            // Merge samples into ~8 DIP pieces: the layer is quarter resolution.
            if seg_len >= 8.0 || std::ptr::eq(s, self.stroke.windows(2).last().unwrap()) {
                let c = self.theme.glow_at(acc / total * 0.75 + phase * 2.0);
                unsafe {
                    gfx.dc.DrawLine(seg_start, s[1], gfx.solid(with_alpha(c, 0.95 * alpha)), 18.0, &self.round);
                }
                seg_start = s[1];
                seg_len = 0.0;
            }
        }
        Ok(())
    }

    fn bracket_path(&self, gfx: &Gfx, r: D2D_RECT_F, corner: usize) -> Result<ID2D1PathGeometry1> {
        let w = r.right - r.left;
        let h = r.bottom - r.top;
        let rad = SEL_RADIUS.min(w / 2.0).min(h / 2.0);
        let len = (rad + 18.0).min(w * 0.4).min(h * 0.4).max(rad);
        // Corner origin and the two directions pointing along the edges.
        let (o, dx, dy) = match corner {
            0 => (v2(r.left, r.top), 1.0, 1.0),
            1 => (v2(r.right, r.top), -1.0, 1.0),
            2 => (v2(r.right, r.bottom), -1.0, -1.0),
            _ => (v2(r.left, r.bottom), 1.0, -1.0),
        };
        let sweep = if dx * dy > 0.0 { D2D1_SWEEP_DIRECTION_CLOCKWISE } else { D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE };
        gfx.path(|s| unsafe {
            s.BeginFigure(v2(o.x, o.y + dy * len), D2D1_FIGURE_BEGIN_HOLLOW);
            s.AddLine(v2(o.x, o.y + dy * rad));
            s.AddArc(&D2D1_ARC_SEGMENT {
                point: v2(o.x + dx * rad, o.y),
                size: D2D_SIZE_F { width: rad, height: rad },
                rotationAngle: 0.0,
                sweepDirection: sweep,
                arcSize: D2D1_ARC_SIZE_SMALL,
            });
            s.AddLine(v2(o.x + dx * len, o.y));
            s.EndFigure(D2D1_FIGURE_END_OPEN);
        })
    }

    fn draw_bracket_glow(&self, gfx: &Gfx, r: D2D_RECT_F, k: f32) -> Result<()> {
        for c in 0..4 {
            let p = self.bracket_path(gfx, r, c)?;
            unsafe {
                gfx.dc.DrawGeometry(&p, gfx.solid(with_alpha(self.theme.glow[c], 0.9 * k)), 16.0, &self.round);
            }
        }
        Ok(())
    }

    fn draw_selection_frame(&self, gfx: &Gfx, r: D2D_RECT_F, now: f64) -> Result<()> {
        let Some(s) = &self.sel else { return Ok(()) };
        let k = ease_out_cubic(progress(now, s.t, 0.25));
        unsafe {
            let dc = &gfx.dc;
            // One-shot light sweep across the selection: "I'm looking at this".
            let sp = progress(now, s.t + 0.12, 0.75);
            if sp > 0.0 && sp < 1.0 {
                let w = r.right - r.left;
                let x = lerp(r.left - w * 0.4, r.right + w * 0.4, ease_in_out_cubic(sp));
                let band = (w * 0.35).max(60.0);
                let a = 0.22 * (sp * std::f32::consts::PI).sin();
                self.sweep.SetStartPoint(v2(x - band, r.top));
                self.sweep.SetEndPoint(v2(x + band, r.bottom));
                self.sweep.SetOpacity(a);
                dc.FillRoundedRectangle(&rrect(r, SEL_RADIUS), &self.sweep);
            }
            dc.DrawRoundedRectangle(&rrect(r, SEL_RADIUS), gfx.solid(rgba(0xFFFFFF, 0.38 * k)), 1.25, None);
            for c in 0..4 {
                let p = self.bracket_path(gfx, r, c)?;
                // Dark under-stroke keeps the white bracket readable on white content.
                let under = if self.theme.mode == Mode::Light { 0.32 } else { 0.18 };
                dc.DrawGeometry(&p, gfx.solid(rgba(0x000000, under * k)), 7.5, &self.round);
                dc.DrawGeometry(&p, gfx.solid(with_alpha(self.theme.selection_frame, k)), 4.0, &self.round);
            }
        }
        Ok(())
    }

    /// Acrylic-like surface: blurred frozen screenshot + tint + noise + hairline.
    /// The backdrop is static, so this is exact (real acrylic samples the same pixels).
    fn draw_surface(&self, gfx: &Gfx, d: &Deferred, r: D2D_RECT_F, radius: f32, opacity: f32) -> Result<()> {
        unsafe {
            let dc = &gfx.dc;
            let geo = gfx.rounded_rect_geometry(rrect(r, radius))?;
            let params = D2D1_LAYER_PARAMETERS1 {
                contentBounds: r,
                geometricMask: std::mem::ManuallyDrop::new(Some(geo.cast()?)),
                maskAntialiasMode: D2D1_ANTIALIAS_MODE_PER_PRIMITIVE,
                maskTransform: Matrix3x2::identity(),
                opacity,
                opacityBrush: std::mem::ManuallyDrop::new(None),
                layerOptions: D2D1_LAYER_OPTIONS1_NONE,
            };
            dc.PushLayer(&params, None);
            dc.DrawBitmap(&d.backdrop, Some(&r), 1.0, D2D1_INTERPOLATION_MODE_LINEAR, Some(&r), None);
            dc.FillRectangle(&r, gfx.solid(with_alpha(self.theme.acrylic_tint, self.theme.acrylic_tint_opacity)));
            d.noise.SetOpacity(if self.theme.mode == Mode::Dark { 0.035 } else { 0.025 });
            dc.FillRectangle(&r, &d.noise);
            Ok(())
        }
    }

    fn end_surface(&self, gfx: &Gfx, r: D2D_RECT_F, radius: f32, opacity: f32) {
        unsafe {
            gfx.dc.PopLayer();
            let inner = inflate(r, -0.5);
            gfx.dc.DrawRoundedRectangle(&rrect(inner, radius - 0.5), gfx.solid(with_alpha(self.theme.surface_stroke, self.theme.surface_stroke.a * opacity)), 1.0, None);
        }
    }

    fn draw_hint(&self, gfx: &Gfx, now: f64) -> Result<()> {
        let Some(d) = &self.deferred else { return Ok(()) };
        let show = FLUENT_IN(progress(now, self.t_open + 0.35, 0.45));
        let hide = self.t_hint_hide.map_or(0.0, |t| ease_out_cubic(progress(now, t, 0.2)));
        let a = show * (1.0 - hide);
        if a <= 0.001 {
            return Ok(());
        }
        let w = d.hint.width + 32.0 + 24.0;
        let hh = 40.0;
        let x = (self.w - w) / 2.0;
        let y = 22.0 + (1.0 - show) * -10.0;
        let r = rect(x, y, x + w, y + hh);
        unsafe {
            let (sh, off) = &d.hint_shadow;
            gfx.dc.DrawBitmap(sh, Some(&rect(r.left + off, r.top + off + 4.0, r.right - off, r.bottom - off + 4.0)), a, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
        }
        self.draw_surface(gfx, d, r, hh / 2.0, a)?;
        draw_sparkle(gfx, v2(r.left + 16.0 + 8.0, r.top + hh / 2.0), 8.0, &self.theme)?;
        unsafe {
            gfx.dc.DrawTextLayout(v2(r.left + 40.0, r.top + (hh - d.hint.height) / 2.0), &d.hint.layout, gfx.solid(self.theme.text_primary), D2D1_DRAW_TEXT_OPTIONS_NONE);
        }
        self.end_surface(gfx, r, hh / 2.0, a);
        Ok(())
    }

    fn draw_bar(&self, gfx: &Gfx, now: f64) -> Result<()> {
        let (Some(d), Some(s), Some(bar)) = (&self.deferred, &self.sel, self.bar_rect()) else { return Ok(()) };
        let a = FLUENT_IN(progress(now, s.t + 0.12, 0.42));
        if a <= 0.001 {
            return Ok(());
        }
        let th = &self.theme;
        let dy = (1.0 - a) * 14.0;
        let sc = 0.94 + 0.06 * a;
        let center = v2((bar.left + bar.right) / 2.0, (bar.top + bar.bottom) / 2.0);
        let tf = Matrix3x2::scale_around(sc, sc, center) * Matrix3x2::translation(0.0, dy);
        let radius = (bar.bottom - bar.top) / 2.0;
        unsafe {
            gfx.dc.SetTransform(&tf);
            let (sh, off) = &d.bar_shadow;
            gfx.dc.DrawBitmap(sh, Some(&rect(bar.left + off, bar.top + off + 6.0, bar.right - off, bar.bottom - off + 6.0)), a, D2D1_INTERPOLATION_MODE_LINEAR, None, None);
        }
        self.draw_surface(gfx, d, bar, radius, a)?;
        let rects = self.button_rects();
        for (i, r) in rects.iter().enumerate() {
            // Staggered entrance: each button trails the previous by 35 ms.
            let bi = FLUENT_IN(progress(now, s.t + 0.16 + 0.035 * i as f64, 0.36));
            let hv = self.hover[i].value;
            let pressed = self.pressed == Some(i);
            let fg = if i == 0 { th.on_accent } else { th.text_primary };
            unsafe {
                let dc = &gfx.dc;
                let btn_tf = Matrix3x2::translation(0.0, (1.0 - bi) * 6.0) * tf;
                dc.SetTransform(&btn_tf);
                let rr = rrect(*r, BTN_H / 2.0);
                if i == 0 {
                    let fill = mix(th.accent, th.accent_hover, hv);
                    dc.FillRoundedRectangle(&rr, gfx.solid(with_alpha(fill, bi * if pressed { 0.85 } else { 1.0 })));
                } else if hv > 0.001 || pressed {
                    let c = if pressed { th.pressed_fill } else { th.hover_fill };
                    dc.FillRoundedRectangle(&rr, gfx.solid(with_alpha(c, c.a * hv.max(if pressed { 1.0 } else { 0.0 }) * bi)));
                }
                let lbl = &d.labels[i];
                let ix = r.left + BTN_PAD_X;
                let cy = (r.top + r.bottom) / 2.0;
                match &d.icons[i] {
                    Some(ic) => dc.DrawTextLayout(v2(ix + (ICON_BOX - ic.width) / 2.0, cy - ic.height / 2.0), &ic.layout, gfx.solid(with_alpha(fg, bi)), D2D1_DRAW_TEXT_OPTIONS_NONE),
                    None => draw_sparkle(gfx, v2(ix + ICON_BOX / 2.0, cy), 8.5, th)?,
                }
                dc.DrawTextLayout(v2(ix + ICON_BOX + ICON_GAP, cy - lbl.height / 2.0), &lbl.layout, gfx.solid(with_alpha(fg, bi)), D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
        }
        unsafe { gfx.dc.SetTransform(&tf) };
        self.end_surface(gfx, bar, radius, a);
        unsafe { gfx.dc.SetTransform(&Matrix3x2::identity()) };
        Ok(())
    }
}

#[allow(non_snake_case)]
fn FLUENT_IN(t: f32) -> f32 {
    anim::FLUENT_DECELERATE.eval(t)
}

/// Gemini-style four-point sparkle with a blue-violet-pink gradient: there is
/// no AI glyph in Segoe Fluent Icons, and this reads as "AI" to most users.
pub fn draw_sparkle(gfx: &Gfx, c: Vector2, r: f32, _theme: &Theme) -> Result<()> {
    let k = r * 0.2;
    let path = gfx.path(|s| unsafe {
        s.BeginFigure(v2(c.x, c.y - r), D2D1_FIGURE_BEGIN_FILLED);
        let pts = [v2(c.x + r, c.y), v2(c.x, c.y + r), v2(c.x - r, c.y), v2(c.x, c.y - r)];
        let ctrl = [v2(c.x + k, c.y - k), v2(c.x + k, c.y + k), v2(c.x - k, c.y + k), v2(c.x - k, c.y - k)];
        for i in 0..4 {
            s.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT { point1: ctrl[i], point2: pts[i] });
        }
        s.EndFigure(D2D1_FIGURE_END_CLOSED);
    })?;
    let b = gfx.linear_gradient(v2(c.x - r, c.y + r), v2(c.x + r, c.y - r), &[(0.0, rgba(0x4796E3, 1.0)), (0.55, rgba(0x9177C7, 1.0)), (1.0, rgba(0xCA6673, 1.0))])?;
    unsafe { gfx.dc.FillGeometry(&path, &b, None) };
    Ok(())
}

/// Tileable grain like Fluent acrylic's noise layer; generated, not shipped.
fn make_noise(gfx: &Gfx, dpi: f32) -> Result<ID2D1BitmapBrush1> {
    let n = 128u32;
    let mut px = vec![0u8; (n * n * 4) as usize];
    let mut s: u32 = 0x9E37_79B9;
    for p in px.chunks_mut(4) {
        s ^= s << 13;
        s ^= s >> 17;
        s ^= s << 5;
        let v = (s & 0xff) as u8;
        p.copy_from_slice(&[v, v, v, 255]);
    }
    unsafe {
        let props = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: D2D1_PIXEL_FORMAT { format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM, alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED },
            dpiX: dpi,
            dpiY: dpi,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            ..Default::default()
        };
        let bmp = gfx.dc.CreateBitmap(D2D_SIZE_U { width: n, height: n }, Some(px.as_ptr() as *const _), n * 4, &props)?;
        gfx.dc.CreateBitmapBrush(
            &bmp,
            Some(&D2D1_BITMAP_BRUSH_PROPERTIES1 { extendModeX: D2D1_EXTEND_MODE_WRAP, extendModeY: D2D1_EXTEND_MODE_WRAP, interpolationMode: D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR }),
            None,
        )
    }
}

/// Drops the first `frac` of the polyline's arc length (interpolating the new start point).
fn trim_polyline(pts: &[Vector2], frac: f32) -> Vec<Vector2> {
    let total: f32 = pts.windows(2).map(|s| dist(s[0], s[1])).sum();
    let cut = total * frac;
    let mut acc = 0.0;
    for (i, s) in pts.windows(2).enumerate() {
        let d = dist(s[0], s[1]);
        if acc + d >= cut {
            let f = if d > 0.0 { (cut - acc) / d } else { 0.0 };
            let mut out = vec![v2(lerp(s[0].x, s[1].x, f), lerp(s[0].y, s[1].y, f))];
            out.extend_from_slice(&pts[i + 1..]);
            return out;
        }
        acc += d;
    }
    vec![*pts.last().unwrap()]
}

fn dist(a: Vector2, b: Vector2) -> f32 {
    ((a.x - b.x).powi(2) + (a.y - b.y).powi(2)).sqrt()
}

fn bbox(pts: &[Vector2]) -> D2D_RECT_F {
    let mut r = rect(f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in pts {
        r.left = r.left.min(p.x);
        r.top = r.top.min(p.y);
        r.right = r.right.max(p.x);
        r.bottom = r.bottom.max(p.y);
    }
    r
}

fn clamp_rect(r: D2D_RECT_F, w: f32, h: f32, m: f32) -> D2D_RECT_F {
    rect(r.left.max(m), r.top.max(m), r.right.min(w - m), r.bottom.min(h - m))
}
