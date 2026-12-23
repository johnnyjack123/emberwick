//! The assistant pill: a text field and a streamed Markdown answer.
//!
//! ```text
//! cargo run -p pilotlight-ui --release --example pill_demo                    live, closes itself after 5 s
//! cargo run -p pilotlight-ui --release --example pill_demo -- --snapshot out/pill.png --at 3 --theme dark
//! cargo run -p pilotlight-ui --release --example pill_demo -- --bench         re-layout cost per token
//! ```
//!
//! The live run is scripted (typing, submit, streaming) and never takes
//! keyboard focus, so it does not interfere with whatever the user is doing.

mod common;

use common::*;
use pilotlight_ui::anim::{FLUENT_DECELERATE, Follower, Spring, clamp01, lerp, progress};
use pilotlight_ui::clipboard;
use pilotlight_ui::gfx::{Gfx, rect, v2, xywh};
use pilotlight_ui::host::{
    Anchor, Host, Presence, RunOptions, Scene, WindowSpec, render_offscreen,
};
use pilotlight_ui::metrics::{gpu_mem, mem_info, now_s};
use pilotlight_ui::text::{self, icon};
use pilotlight_ui::theme::{Theme, with_alpha};
use pilotlight_ui::widget::{Action, Cx, DrawCx, Input, Router, Widget, WidgetId};
use pilotlight_ui::widgets::{
    Button, ButtonStyle, MarkdownView, ScrollContent, ScrollView, TextField, TextFieldStyle,
};
use pilotlight_ui::window;
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Direct2D::Common::D2D1_FIGURE_BEGIN_FILLED;
use windows::Win32::Graphics::Direct2D::Common::D2D1_FIGURE_END_CLOSED;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::core::Result;
use windows_numerics::Matrix3x2;

const QUESTION: &str = "Wie richte ich Rust auf meinem Snapdragon-Laptop ein?";
const ANSWER: &str = include_str!("common/answer_de.md");

const WIDTH: f32 = 600.0;
const INPUT_H: f32 = 56.0;
const HEADER_H: f32 = 44.0;
const MAX_H: f32 = 520.0;
/// Room for the "thinking" line before the first token arrives.
const MIN_ANSWER: f32 = 40.0;
/// Snapshot DPI: the target device (2880x1800 at 175 %).
const DPI: f32 = 168.0;

/// Splits text into token-sized pieces (a few characters, cut before
/// spaces when possible), so streaming hits the same awkward chunk
/// boundaries a real model produces.
fn tokenize(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let (mut start, mut n) = (0, 0);
    for (i, c) in s.char_indices() {
        if i > start && (n >= 6 || (n >= 2 && (c == ' ' || c == '\n'))) {
            out.push((start, i));
            start = i;
            n = 0;
        }
        n += 1;
    }
    if start < s.len() {
        out.push((start, s.len()));
    }
    out
}

#[derive(Clone, Copy)]
struct Script {
    type_from: f64,
    chars_per_s: f64,
    submit_at: f64,
    stream_from: f64,
    tokens_per_s: f64,
}

impl Script {
    fn live() -> Self {
        let type_from = 0.35;
        let chars_per_s = 48.0;
        let submit_at = type_from + QUESTION.chars().count() as f64 / chars_per_s + 0.2;
        Self {
            type_from,
            chars_per_s,
            submit_at,
            stream_from: submit_at + 0.35,
            tokens_per_s: 160.0,
        }
    }

    /// One token per frame, right from the start.
    fn bench(fps: f64) -> Self {
        Self {
            type_from: 0.0,
            chars_per_s: 1e9,
            submit_at: 0.0,
            stream_from: 0.0,
            tokens_per_s: fps,
        }
    }
}

#[derive(Default)]
struct Measurements {
    layout_ms: Vec<f32>,
    tokens_per_pass: Vec<f32>,
    update_ms: Vec<f32>,
    draw_ms: Vec<f32>,
    last_passes: u32,
    pushed_at_last_pass: usize,
}

struct Pill {
    script: Script,
    answer: String,
    tokens: Vec<(usize, usize)>,
    pushed: usize,
    t0: Option<f64>,
    t: f64,
    started: bool,
    submitted: bool,
    question: String,
    question_layout: Option<IDWriteTextLayout>,
    router: Router,
    field: TextField,
    screen: Button,
    mic: Button,
    send: Button,
    copy: Button,
    close: Button,
    scroll: ScrollView<MarkdownView>,
    w: f32,
    h: f32,
    height: Spring,
    copied_at: Option<f64>,
    /// 0..1: something is in flight (thinking or streaming).
    busy: Follower,
    sparkle_angle: f32,
    sparkle: Option<(ID2D1PathGeometry1, ID2D1LinearGradientBrush)>,
    ring: Option<ID2D1LinearGradientBrush>,
    thinking: Option<text::Label>,
    m: Measurements,
}

impl Pill {
    fn new(script: Script, answer: String) -> Self {
        let tokens = tokenize(&answer);
        Self {
            script,
            answer,
            tokens,
            pushed: 0,
            t0: None,
            t: 0.0,
            started: false,
            submitted: false,
            question: String::new(),
            question_layout: None,
            router: Router::default(),
            field: TextField::new("Frag mich etwas …").with_style(TextFieldStyle::Embedded),
            screen: Button::icon(icon::SCREEN),
            mic: Button::icon(icon::MICROPHONE),
            send: Button::icon(icon::SEND)
                .with_style(ButtonStyle::Accent)
                .with_corner(16.0),
            copy: Button::icon(icon::COPY),
            close: Button::icon(icon::CANCEL),
            scroll: ScrollView::new(MarkdownView::new().with_padding(16.0, 0.0, 22.0, 14.0))
                .with_follow_tail(true),
            w: WIDTH,
            h: INPUT_H,
            height: Spring::new(INPUT_H),
            copied_at: None,
            busy: Follower::default(),
            sparkle_angle: 0.0,
            sparkle: None,
            ring: None,
            thinking: None,
            m: Measurements::default(),
        }
    }

    fn stream_done(&self) -> bool {
        !self.scroll.content.is_streaming()
    }

    fn submit(&mut self, text: String) {
        let text = text.trim().to_string();
        if text.is_empty() {
            return;
        }
        self.question = text;
        self.question_layout = None;
        self.field.clear();
        self.field.set_placeholder("Rückfrage stellen …");
        self.scroll.content.clear();
        self.pushed = 0;
        self.submitted = true;
    }

    fn run_script(&mut self, t: f64) {
        let s = self.script;
        if !self.submitted && t >= s.type_from {
            let n = ((t - s.type_from) * s.chars_per_s) as usize;
            let end = QUESTION
                .char_indices()
                .nth(n)
                .map_or(QUESTION.len(), |(i, _)| i);
            if self.field.text().len() != end {
                self.field.set_text(&QUESTION[..end]);
            }
            if t >= s.submit_at {
                self.submit(QUESTION.into());
            }
        }
        if self.submitted && t >= s.stream_from && self.scroll.content.is_streaming() {
            let due = (((t - s.stream_from) * s.tokens_per_s) as usize + 1).min(self.tokens.len());
            while self.pushed < due {
                let (a, b) = self.tokens[self.pushed];
                self.scroll.content.push(&self.answer[a..b]);
                self.pushed += 1;
            }
            if self.pushed == self.tokens.len() {
                self.scroll.content.finish();
            }
        }
    }

    fn layout(&mut self) {
        let (w, h) = (self.w, self.h);
        let row = h - INPUT_H;
        let cy = row + INPUT_H / 2.0;
        let b = 32.0;
        let right = w - 12.0;
        self.send.set_rect(xywh(right - b, cy - b / 2.0, b, b));
        self.mic
            .set_rect(xywh(right - 2.0 * b - 6.0, cy - b / 2.0, b, b));
        self.screen
            .set_rect(xywh(right - 3.0 * b - 8.0, cy - b / 2.0, b, b));
        self.field
            .set_rect(rect(48.0, cy - 16.0, right - 3.0 * b - 16.0, cy + 16.0));
        self.close
            .set_rect(xywh(w - 8.0 - b, (HEADER_H - b) / 2.0 + 2.0, b, b));
        self.copy.set_rect(xywh(
            w - 8.0 - 2.0 * b - 2.0,
            (HEADER_H - b) / 2.0 + 2.0,
            b,
            b,
        ));
        self.scroll
            .set_rect(rect(0.0, HEADER_H, w, (row - 1.0).max(HEADER_H)));
    }

    fn handle_actions(&mut self, cx: &mut Cx) {
        let actions = std::mem::take(&mut cx.out.actions);
        for a in actions {
            match a {
                Action::Submitted(id, text) if id == self.field.id() => self.submit(text),
                Action::Clicked(id) if id == self.send.id() => {
                    let text = self.field.text();
                    self.submit(text);
                }
                Action::Clicked(id) if id == self.close.id() => cx.close(),
                Action::Clicked(id)
                    if id == self.copy.id()
                        && clipboard::set_text(&self.scroll.content.plain_text()).is_ok() =>
                {
                    self.copy.set_glyph(Some(icon::CHECK));
                    self.copied_at = Some(cx.now);
                    cx.wake_at(cx.now + 1.5);
                }
                _ => {}
            }
        }
    }

    fn widgets(&mut self) -> (&mut Router, [&mut dyn Widget; 7], usize) {
        let n = if self.submitted { 7 } else { 4 };
        let Pill {
            router,
            field,
            screen,
            mic,
            send,
            scroll,
            copy,
            close,
            ..
        } = self;
        (router, [field, screen, mic, send, scroll, copy, close], n)
    }

    fn draw_sparkle(&mut self, dc: &DrawCx) -> Result<()> {
        let gfx = dc.gfx;
        let r = 9.0;
        if self.sparkle.is_none() {
            // Four-pointed star with concave sides.
            let k = r * 0.14;
            let geo = gfx.path(|s| unsafe {
                s.BeginFigure(v2(0.0, -r), D2D1_FIGURE_BEGIN_FILLED);
                for (ctrl, end) in [
                    ((k, -k), (r, 0.0)),
                    ((k, k), (0.0, r)),
                    ((-k, k), (-r, 0.0)),
                    ((-k, -k), (0.0, -r)),
                ] {
                    s.AddQuadraticBezier(&D2D1_QUADRATIC_BEZIER_SEGMENT {
                        point1: v2(ctrl.0, ctrl.1),
                        point2: v2(end.0, end.1),
                    });
                }
                s.EndFigure(D2D1_FIGURE_END_CLOSED);
            })?;
            let g = dc.theme.glow;
            let brush = gfx.linear_gradient(
                v2(-r, -r),
                v2(r, r),
                &[(0.0, g[0]), (0.4, g[1]), (0.75, g[2]), (1.0, g[3])],
            )?;
            self.sparkle = Some((geo, brush));
        }
        let (geo, brush) = self.sparkle.as_ref().unwrap();
        let busy = self.busy.value;
        let pulse = 1.0 + 0.08 * busy * (self.t as f32 * 5.0).sin();
        unsafe {
            let old = pilotlight_ui::gfx::get_transform(&gfx.dc);
            let m = Matrix3x2::scale(pulse, pulse)
                * Matrix3x2::rotation(self.sparkle_angle)
                * Matrix3x2::translation(28.0, self.h - INPUT_H / 2.0)
                * old;
            gfx.dc.SetTransform(&m);
            gfx.dc.FillGeometry(geo, brush, None::<&ID2D1Brush>);
            gfx.dc.SetTransform(&old);
        }
        Ok(())
    }

    /// Gradient edge while an answer is in flight.
    fn draw_ring(&mut self, dc: &DrawCx) -> Result<()> {
        let v = self.busy.value;
        if v < 0.01 {
            return Ok(());
        }
        let gfx = dc.gfx;
        if self.ring.is_none() {
            self.ring = Some(gfx.cycle_brush(&dc.theme.glow)?);
        }
        let brush = self.ring.as_ref().unwrap();
        let (w, h) = (self.w, self.h);
        let phase = (self.t as f32 * 160.0) % (w * 1.5);
        unsafe {
            brush.SetStartPoint(v2(-phase, 0.0));
            brush.SetEndPoint(v2(-phase + w * 1.5, h * 0.35));
            brush.SetOpacity(v * if dc.theme.is_dark() { 0.9 } else { 0.8 });
            let r = rect(0.75, 0.75, w - 0.75, h - 0.75);
            gfx.dc
                .DrawRoundedRectangle(&pilotlight_ui::gfx::rrect(r, 7.25), brush, 1.5, None);
        }
        Ok(())
    }
}

impl Scene for Pill {
    fn input(&mut self, e: &Input, cx: &mut Cx) {
        let (router, mut ws, n) = self.widgets();
        let consumed = router.dispatch(e, &mut ws[..n], cx);
        if !consumed
            && let Input::KeyDown { key, .. } = e
            && *key == VK_ESCAPE.0
        {
            cx.close();
        }
        self.handle_actions(cx);
    }

    fn update(&mut self, cx: &mut Cx) {
        let t_cpu = now_s();
        let t0 = *self.t0.get_or_insert(cx.now);
        self.t = cx.now - t0;
        if !self.started {
            self.started = true;
            let id = self.field.id();
            let (router, mut ws, n) = self.widgets();
            router.set_focus(Some(id), &mut ws[..n], cx);
        }
        self.run_script(self.t);
        self.handle_actions(cx);

        // Size first, so the scroll view updates against its final rect.
        let content = if self.submitted {
            HEADER_H + 1.0 + self.scroll.content.measure(self.w, cx).max(MIN_ANSWER)
        } else {
            0.0
        };
        let target = (INPUT_H + content).clamp(INPUT_H, MAX_H);
        self.height.step(target, cx.dt, 20.0);
        if self.height.moving(target) {
            cx.animate();
        }
        let h = (self.height.value * cx.scale).round() / cx.scale;
        if (h - self.h).abs() > 0.01 {
            self.h = h;
            cx.request_size(self.w, h);
        }
        self.layout();

        for w in [
            &mut self.field as &mut dyn Widget,
            &mut self.screen,
            &mut self.mic,
            &mut self.send,
            &mut self.copy,
            &mut self.close,
        ] {
            w.update(cx);
        }
        if self.submitted {
            self.scroll.update(cx);
            let st = self.scroll.content.stats();
            if st.passes > self.m.last_passes {
                self.m.last_passes = st.passes;
                self.m.layout_ms.push(st.last_ms as f32);
                self.m
                    .tokens_per_pass
                    .push((self.pushed - self.m.pushed_at_last_pass) as f32);
                self.m.pushed_at_last_pass = self.pushed;
            }
        }
        if let Some(t) = self.copied_at
            && cx.now - t >= 1.5
        {
            self.copied_at = None;
            self.copy.set_glyph(Some(icon::COPY));
            cx.redraw();
        }

        let busy = self.submitted && !self.stream_done();
        let dt = cx.dt;
        self.busy.step(if busy { 1.0 } else { 0.0 }, dt, 0.12, 0.15);
        if busy {
            self.sparkle_angle = (self.sparkle_angle + 220.0 * dt) % 360.0;
        } else {
            // Come to rest on the next symmetric orientation (every 90°).
            let target = (self.sparkle_angle / 90.0).ceil() * 90.0;
            self.sparkle_angle += (target - self.sparkle_angle) * (1.0 - (-dt / 0.12).exp());
            if (target - self.sparkle_angle).abs() < 0.05 {
                self.sparkle_angle = target % 360.0;
            }
        }
        let resting = self.sparkle_angle % 90.0 == 0.0;
        if busy || self.busy.value > 0.001 || !resting {
            cx.animate();
        }
        // Scripted phases need frames even while nothing else moves.
        if !self.submitted || !self.stream_done() {
            cx.animate();
        }
        self.m.update_ms.push(((now_s() - t_cpu) * 1000.0) as f32);
    }

    fn draw(&mut self, dc: &mut DrawCx) -> Result<()> {
        let t_draw = now_s();
        let (gfx, th) = (dc.gfx, dc.theme);
        let (w, h) = (self.w, self.h);
        if self.submitted && h > INPUT_H + 8.0 {
            if self.question_layout.is_none() {
                let wide = text::wide(&self.question);
                let max_w = w - 16.0 - (w - self.copy.bounds().left) - 8.0;
                unsafe {
                    let l =
                        gfx.dwrite
                            .CreateTextLayout(&wide, &dc.fonts.body_strong, max_w, 40.0)?;
                    let sign = gfx
                        .dwrite
                        .CreateEllipsisTrimmingSign(&dc.fonts.body_strong)?;
                    let trim = DWRITE_TRIMMING {
                        granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                        delimiter: 0,
                        delimiterCount: 0,
                    };
                    l.SetTrimming(&trim, &sign)?;
                    self.question_layout = Some(l);
                }
            }
            if let Some(l) = &self.question_layout {
                unsafe {
                    gfx.dc.DrawTextLayout(
                        v2(16.0, (HEADER_H - 20.0) / 2.0 + 2.0),
                        l,
                        gfx.solid(th.c.text_primary),
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    )
                };
            }
            self.copy.draw(dc)?;
            self.close.draw(dc)?;
            if self.scroll.offset() > 0.5 {
                gfx.fill_rect(rect(0.0, HEADER_H - 1.0, w, HEADER_H), th.c.divider);
            }
            gfx.fill_rect(rect(0.0, h - INPUT_H - 1.0, w, h - INPUT_H), th.c.divider);
            if self.scroll.content.source().is_empty() {
                if self.thinking.is_none() {
                    self.thinking = Some(text::label(gfx, &dc.fonts.body, "Denkt nach …")?);
                }
                let a = 0.55 + 0.45 * (self.t as f32 * 4.0).sin().abs();
                let l = self.thinking.as_ref().unwrap();
                unsafe {
                    gfx.dc.DrawTextLayout(
                        v2(16.0, HEADER_H + 2.0),
                        &l.layout,
                        gfx.solid(with_alpha(th.c.text_secondary, th.c.text_secondary.a * a)),
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    )
                };
            }
            self.scroll.draw(dc)?;
        }
        self.draw_sparkle(dc)?;
        self.field.draw(dc)?;
        self.screen.draw(dc)?;
        self.mic.draw(dc)?;
        self.send.draw(dc)?;
        self.draw_ring(dc)?;
        self.m.draw_ms.push(((now_s() - t_draw) * 1000.0) as f32);
        Ok(())
    }

    fn resized(&mut self, w: f32, h: f32, _cx: &mut Cx) {
        self.w = w;
        self.h = h;
        self.layout();
    }

    fn presence(&self, now: f64) -> Presence {
        let Some(t0) = self.t0 else {
            return Presence::VISIBLE;
        };
        let t = now - t0;
        if t >= 0.3 {
            return Presence::VISIBLE;
        }
        let e = FLUENT_DECELERATE.eval(progress(t, 0.0, 0.3));
        Presence {
            opacity: clamp01((t / 0.12) as f32),
            scale: lerp(0.96, 1.0, e),
            origin: v2(self.w / 2.0, self.h),
            offset_y: lerp(10.0, 0.0, e),
        }
    }

    fn focus_state(&self) -> (Option<WidgetId>, bool) {
        (self.router.focus, self.router.focus_visible)
    }
}

fn snapshot(theme: &Theme, path: &str, at: f64) -> Result<()> {
    let gfx = Gfx::new()?;
    let mut pill = Pill::new(Script::live(), ANSWER.to_string());
    let off = render_offscreen(&gfx, &mut pill, theme, (WIDTH, MAX_H), DPI, at, 120.0)?;
    let (dw, dh) = (2880u32, 1800u32);
    let desk = synthetic_desktop(&gfx, dw, dh, DPI, theme.mode)?;
    let (sw, sh) = (dw as f32 * 96.0 / DPI, dh as f32 * 96.0 / DPI);
    let place = xywh(
        ((sw - off.client.0) / 2.0).round(),
        (sh - 48.0 - 12.0 - off.client.1).round(),
        off.client.0,
        off.client.1,
    );
    compose_popup(
        &gfx,
        theme,
        &desk,
        &off.bitmap,
        off.client,
        place,
        48.0,
        DPI,
        path,
    )?;
    println!(
        "snapshot {path}: t = {at:.2} s, pill {:.0}x{:.0} DIP, {} of {} tokens",
        off.client.0,
        off.client.1,
        pill.pushed,
        pill.tokens.len()
    );
    Ok(())
}

fn live(theme: &Theme, max_s: f64) -> Result<()> {
    arm_watchdog(max_s + 2.0);
    let m0 = mem_info();
    let gfx = Gfx::new()?;
    let mon = window::primary_monitor();
    let s = mon.scale();
    let (pw, ph) = ((WIDTH * s).round() as i32, (INPUT_H * s).round() as i32);
    let work = mon.work;
    let left = work.left + (work.right - work.left - pw) / 2;
    let bottom = work.bottom - (12.0 * s).round() as i32;
    let mut spec = WindowSpec::popup(
        "CtsPillDemo",
        "Assistent",
        RECT {
            left,
            top: bottom - ph,
            right: left + pw,
            bottom,
        },
    );
    spec.no_activate = true;
    spec.anchor = Anchor::BottomCenter;
    let mut host = Host::new(&gfx, &spec, theme.clone())?;
    let mut pill = Pill::new(Script::live(), ANSWER.to_string());
    let report = host.run(
        &mut pill,
        RunOptions {
            max_seconds: Some(max_s),
            no_activate: true,
            continuous: false,
        },
    )?;
    let (gpu_local, gpu_shared) = gfx.adapter3().map(|a| gpu_mem(&a)).unwrap_or_default();

    println!(
        "pill_demo live ({} answer bytes, {} tokens, {} pushed)",
        pill.answer.len(),
        pill.tokens.len(),
        pill.pushed
    );
    println!(
        "  first frame on screen {:.0} ms after process start, {} frames, DWM {:.0} Hz",
        report.first_frame_ms, report.frame_count, report.refresh_hz
    );
    print_frames(&report.frames, report.refresh_hz);
    print_series("scene update (CPU)", &pill.m.update_ms, "ms");
    print_series("scene draw (CPU)", &pill.m.draw_ms, "ms");
    print_series("markdown re-layout per pass", &pill.m.layout_ms, "ms");
    print_series("tokens per layout pass", &pill.m.tokens_per_pass, "");
    let st = pill.scroll.content.stats();
    println!(
        "  markdown: {} passes, {} block layouts, {:.1} ms total, max {:.3} ms",
        st.passes, st.blocks_laid_out, st.total_ms, st.max_ms
    );
    print_mem("before window", m0);
    print_mem("first frame", report.mem_first_frame);
    print_mem("peak", report.mem_peak);
    print_mem("end", report.mem_end);
    println!(
        "  GPU memory (DXGI budget usage): local {:.1} MB, non-local {:.1} MB",
        mb(gpu_local as usize),
        mb(gpu_shared as usize)
    );
    Ok(())
}

fn bench(theme: &Theme) -> Result<()> {
    let gfx = Gfx::new()?;
    let long: Vec<String> = (1..=6)
        .map(|i| {
            ANSWER.replace(
                "## Rust auf Windows on ARM einrichten",
                &format!("## Teil {i}: Rust auf Windows on ARM"),
            )
        })
        .collect();
    let long = long.join("\n");
    let fps = 120.0;
    let mut pill = Pill::new(Script::bench(fps), long);
    let n = pill.tokens.len();
    let at = n as f64 / fps + 0.5;
    let t = now_s();
    render_offscreen(&gfx, &mut pill, theme, (WIDTH, MAX_H), DPI, at, fps)?;
    let wall = now_s() - t;
    let st = pill.scroll.content.stats();
    println!(
        "pill_demo bench: {} bytes, {} tokens, one token per frame, {:.0} frames in {:.1} s",
        pill.answer.len(),
        n,
        at * fps,
        wall
    );
    print_series("markdown re-layout per token", &pill.m.layout_ms, "ms");
    print_series("scene update per frame (CPU)", &pill.m.update_ms, "ms");
    print_series("scene draw per frame (CPU)", &pill.m.draw_ms, "ms");
    println!(
        "  markdown: {} passes, {} block layouts ({:.2} per pass), {:.1} ms total",
        st.passes,
        st.blocks_laid_out,
        st.blocks_laid_out as f64 / st.passes.max(1) as f64,
        st.total_ms
    );
    // Late tokens must not cost more than early ones.
    let k = pill.m.layout_ms.len() / 4;
    if k > 0 {
        let first: f32 = pill.m.layout_ms[..k].iter().sum::<f32>() / k as f32;
        let last: f32 = pill.m.layout_ms[pill.m.layout_ms.len() - k..]
            .iter()
            .sum::<f32>()
            / k as f32;
        println!("  mean re-layout first quarter {first:.3} ms, last quarter {last:.3} ms");
    }
    print_mem("end", mem_info());
    Ok(())
}

fn main() -> Result<()> {
    let args = Args::parse();
    window::init_process();
    let theme = args.theme();
    if args.bench {
        return bench(&theme);
    }
    if let Some(path) = &args.snapshot {
        return snapshot(&theme, path, args.at);
    }
    live(&theme, args.max_seconds)
}
