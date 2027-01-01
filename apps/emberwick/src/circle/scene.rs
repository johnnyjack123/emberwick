//! The overlay scene: frozen screen, glow, circling, text selection and the
//! action bar.
//!
//! Drawing budget on Adreno: the full-screen target only gets the
//! screenshot, full-screen fills, a few dozen simple shapes, text inside
//! small layers and two stretched low-resolution layers (glow and "ink").
//! Anything with many segments goes into those layers or is simplified first;
//! see `gesture::simplify` for the measurement behind this.

use std::sync::Arc;

use emberwick_core::warn;
use emberwick_models::modules::OffHint;
use emberwick_ocr::{LineBox, LineResult, OcrEvent, OcrSession, RegionId};
use emberwick_ui::acrylic::AcrylicSurface;
use emberwick_ui::anim::{
    self, FLUENT_DECELERATE, ease_in_out_cubic, ease_out_cubic, lerp, progress, smoothstep,
};
use emberwick_ui::clipboard;
use emberwick_ui::gfx::{
    Gfx, Rect, RectExt, Shadow, get_transform, inflate, rect, rrect, snap, v2,
};
use emberwick_ui::glow::GlowLayer;
use emberwick_ui::host::{Presence, Scene};
use emberwick_ui::metrics::ms_since_process_start;
use emberwick_ui::text::{self, Label, icon};
use emberwick_ui::theme::{Color, Mode, Theme, mix, rgba, with_alpha};
use emberwick_ui::widget::{
    Action, Cursor, Cx, DrawCx, Input, Mods, PointerButton, Router, Widget, WidgetId,
};
use emberwick_ui::widgets::{Button, ButtonStyle};
use windows::Win32::Graphics::Direct2D::Common::*;
use windows::Win32::Graphics::Direct2D::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_ESCAPE, VK_RETURN};
use windows::core::{Interface, Result};
use windows_numerics::{Matrix3x2, Vector2};

use super::gesture::{self, dist};
use super::shot::{PxRect, Shot};
use super::text::{Bounds, LineState, Oriented, Pos, Selection, TextModel};

/// Corner radius of the circled region.
const SEL_RADIUS: f32 = 18.0;
const EDGE_INSET: f32 = 1.0;
const BAR_PAD: f32 = 6.0;
const BTN_GAP: f32 = 4.0;
const BTN_RADIUS: f32 = 16.0;
const BAR_GAP: f32 = 18.0;
/// Most lasso points drawn at full resolution (see module docs).
const LASSO_MAX_POINTS: usize = 48;
/// More highlight runs than this go to the low-resolution ink layer.
const MAX_CRISP_RUNS: usize = 80;
/// The ink layer stays below this many pixels: on the Adreno driver, targets
/// up to about 0.65 MP never triggered the one-time 64 MB reservation.
const INK_MAX_PIXELS: f32 = 600_000.0;
const TOAST_SECONDS: f64 = 1.6;
/// A drag that starts on text may still turn into circling for this long.
/// After that it is a text selection for good, however it moves: dragging
/// far down selects line by line instead of falling into the lasso. Circling
/// shows within the first third of a turn, which takes less than this.
const TEXT_LOCK_SECONDS: f64 = 0.4;
/// How far a drag that starts on text moves before its first direction
/// decides: along the line selects text, up or down circles (DIPs).
const DECIDE_DIST: f32 = 10.0;
const CLOSE_SECONDS: f64 = 0.16;
const HINT_H: f32 = 40.0;
/// The hint with a button: room for a 32 DIP button, as in the bar.
const OFF_HINT_H: f32 = 32.0 + BAR_PAD * 2.0;
/// Between the hint's text and its button.
const HINT_GAP: f32 = 16.0;
/// The close buttons are icon-only; Esc closes the overlay anywhere.
const TIP_CLOSE: emberwick_core::i18n::Text =
    emberwick_core::i18n::Text::new("Schließen (Esc)", "Close (Esc)");

/// What the user chose; carried out after the window is gone.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome {
    Lens(PxRect),
    TextSearch(String),
    Ask {
        crop: Option<PxRect>,
        text: Option<String>,
    },
    /// The runtime manager at the page of the module that is turned off.
    OpenRuntime(OffHint),
}

/// Timings of one session, in ms since process start (UI thread view).
#[derive(Clone, Debug, Default)]
pub struct Stats {
    /// When the UI saw the engine ready; `ocr_load_ms` is how long loading
    /// itself took on the OCR thread.
    pub ocr_ready_ms: Option<f64>,
    pub ocr_load_ms: Option<f64>,
    pub boxes_ms: Option<f64>,
    pub boxes: usize,
    pub all_read_ms: Option<f64>,
    pub region_request_ms: Option<f64>,
    pub region_done_ms: Option<f64>,
    pub detect_submitted_ms: Option<f64>,
    pub readback_ms: Option<f64>,
}

/// Where OCR results come from.
pub enum OcrFeed {
    Live(OcrSession),
    /// Recorded results replayed at fixed times (snapshots).
    Scripted(Vec<(f64, Feed)>),
    Off,
}

#[derive(Clone)]
pub enum Feed {
    Boxes(Arc<[LineBox]>),
    Lines(Vec<LineResult>),
}

/// A point for scripted input: absolute, or a word looked up when the step runs.
#[derive(Clone, Copy, Debug)]
pub enum At {
    Abs(Vector2),
    /// Word `word` (`usize::MAX` = last) of the first line with text at or
    /// after `frac` of the reading order.
    Word {
        frac: f32,
        word: usize,
    },
}

#[derive(Clone, Debug)]
pub enum Step {
    Down(At, u32),
    Move(At),
    Up(At),
    Key { vk: u16, ctrl: bool },
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Act {
    Search,
    Copy,
    Ask,
    Close,
    OpenRuntime,
}

/// An edge segment: from, to, perimeter coordinates of both ends, cap style index.
type EdgeSeg = (Vector2, Vector2, f32, f32, usize);

enum Gesture {
    None,
    Lasso(Vec<Vector2>),
    Text {
        anchor: Pos,
        pts: Vec<Vector2>,
        /// Until then the drag may still become a lasso.
        circle_until: f64,
        /// The first move has shown which way the drag goes.
        decided: bool,
    },
}

struct Region {
    from: Rect,
    to: Rect,
    t: f64,
}

/// Resources not needed for the first frame (which shows only the shot).
/// Built one stage per frame in the order they are first seen (see
/// [`Overlay::prepare_step`]); what a frame lacks is skipped in it.
struct Deferred {
    glow: GlowLayer,
    ink: InkLayer,
    cycle: ID2D1LinearGradientBrush,
    round: ID2D1StrokeStyle,
    edge_caps: [ID2D1StrokeStyle; 4],
    /// Empty until built; the aurora starts invisibly faint.
    wash: Vec<ID2D1RadialGradientBrush>,
    sweep: Option<ID2D1LinearGradientBrush>,
    flame: Option<emberwick_ui::brand::Flame>,
    /// Needed by everything on an acrylic surface: hint, buttons, bar, toast.
    acrylic: Option<AcrylicSurface>,
    hint: Option<(Label, Shadow)>,
    brackets: Option<BracketSprite>,
    bar_shadow: Option<(f32, f32, Shadow)>,
    toast: Option<(String, Label, Label, Shadow)>,
}

impl Deferred {
    fn complete(&self) -> bool {
        self.hint.is_some()
    }
}

pub struct Overlay<'a> {
    w: f32,
    h: f32,
    dpi: f32,
    /// Shot pixels per DIP on each axis.
    kx: f32,
    ky: f32,
    shot: Shot,
    ocr: OcrFeed,
    ocr_scale: f32,
    text: Option<TextModel>,
    t_boxes: Option<f64>,
    pending_region: Option<RegionId>,
    sel: Selection,
    region: Option<Region>,
    t_sel: f64,
    gesture: Gesture,
    stroke: Vec<Vector2>,
    t_stroke_end: f64,
    router: Router,
    btn_search: Button,
    btn_copy: Button,
    btn_ask: Button,
    btn_close: Button,
    btn_close_top: Button,
    /// Text recognition is turned off in the runtime: the hint says so instead of
    /// the usual one, with a button to the module's page there.
    off_hint: Option<OffHint>,
    btn_runtime: Button,
    toast: Option<(String, f64)>,
    d: Option<Deferred>,
    t_open: Option<f64>,
    t_hint_hide: Option<f64>,
    closing: Option<f64>,
    outcome: Option<Outcome>,
    script: Vec<(f64, Step)>,
    script_pos: usize,
    feed_pos: usize,
    frames_drawn: u64,
    /// Commands from the daemon (None in snapshots).
    ipc: Option<&'a crate::worker::Ipc>,
    seen_open_command: bool,
    use_clipboard: bool,
    /// "Assistent fragen" only while the assistant is switched on.
    can_ask: bool,
    pub stats: Stats,
    bar_rect: Option<Rect>,
}

impl<'a> Overlay<'a> {
    pub fn new(shot: Shot, ocr: OcrFeed, w: f32, h: f32, dpi: f32) -> Self {
        let (kx, ky) = (shot.width as f32 / w, shot.height as f32 / h);
        let ocr_scale = shot.px_per_dip;
        Self {
            w,
            h,
            dpi,
            kx,
            ky,
            shot,
            ocr,
            ocr_scale,
            text: None,
            t_boxes: None,
            pending_region: None,
            sel: Selection::None,
            region: None,
            t_sel: 0.0,
            gesture: Gesture::None,
            stroke: Vec::new(),
            t_stroke_end: 0.0,
            router: Router::default(),
            btn_search: Button::new(emberwick_core::tr!(
                "Mit Google suchen",
                "Search with Google"
            ))
            .with_icon(icon::SEARCH)
            .with_style(ButtonStyle::Accent)
            .with_corner(BTN_RADIUS),
            btn_copy: Button::new(emberwick_core::tr!("Text kopieren", "Copy text"))
                .with_icon(icon::COPY)
                .with_style(ButtonStyle::Subtle)
                .with_corner(BTN_RADIUS),
            // The icon slot is reserved with a blank glyph; the flame is
            // painted over it (there is no AI glyph in Segoe Fluent Icons).
            btn_ask: Button::new(emberwick_core::tr!("Assistent fragen", "Ask assistant"))
                .with_icon(" ")
                .with_style(ButtonStyle::Subtle)
                .with_corner(BTN_RADIUS),
            btn_close: Button::icon(icon::CANCEL)
                .with_corner(BTN_RADIUS)
                .with_tooltip(TIP_CLOSE.get()),
            btn_close_top: Button::icon(icon::CANCEL)
                .with_corner(20.0)
                .with_tooltip(TIP_CLOSE.get()),
            off_hint: None,
            btn_runtime: Button::new(OffHint::action())
                .with_icon(icon::OPEN_IN_NEW)
                .with_corner(BTN_RADIUS),
            toast: None,
            d: None,
            t_open: None,
            t_hint_hide: None,
            closing: None,
            outcome: None,
            script: Vec::new(),
            script_pos: 0,
            feed_pos: 0,
            frames_drawn: 0,
            ipc: None,
            seen_open_command: false,
            use_clipboard: true,
            can_ask: true,
            stats: Stats::default(),
            bar_rect: None,
        }
    }

    /// Without the assistant (switched off), the bar has no "Assistent fragen".
    pub fn with_ask(mut self, on: bool) -> Self {
        self.can_ask = on;
        self
    }

    pub fn with_ipc(mut self, ipc: &'a crate::worker::Ipc) -> Self {
        self.ipc = Some(ipc);
        self
    }

    /// Shown while text recognition is turned off in the runtime.
    pub fn with_off_hint(mut self, hint: Option<OffHint>) -> Self {
        self.off_hint = hint;
        self
    }

    pub fn with_script(mut self, script: Vec<(f64, Step)>) -> Self {
        self.script = script;
        self
    }

    pub fn with_ocr_scale(mut self, s: f32) -> Self {
        self.ocr_scale = s;
        self
    }

    /// Snapshots must not touch the user's clipboard.
    pub fn without_clipboard(mut self) -> Self {
        self.use_clipboard = false;
        self
    }

    pub fn into_parts(self) -> (Shot, Option<Outcome>, Stats) {
        (self.shot, self.outcome, self.stats)
    }

    // ------------------------------------------------------------ mapping

    fn px_of(&self, p: Vector2) -> (f32, f32) {
        (p.x * self.kx, p.y * self.ky)
    }

    fn dip_rect(&self, b: &Bounds) -> Rect {
        rect(b.l / self.kx, b.t / self.ky, b.r / self.kx, b.b / self.ky)
    }

    fn px_bounds(&self, r: Rect) -> Bounds {
        Bounds::new(
            r.left * self.kx,
            r.top * self.ky,
            r.right * self.kx,
            r.bottom * self.ky,
        )
    }

    fn px_rect(&self, r: Rect) -> Option<PxRect> {
        let b = self.px_bounds(r);
        PxRect::clamped(b.l, b.t, b.r, b.b, self.shot.width, self.shot.height)
    }

    fn resolve(&self, at: At) -> Option<Vector2> {
        match at {
            At::Abs(p) => Some(p),
            At::Word { frac, word } => {
                let m = self.text.as_ref()?;
                let start = ((m.len() as f32 * frac) as usize).min(m.len().saturating_sub(1));
                let rank = (start..m.len()).find(|&r| !m.words(r).is_empty())?;
                let words = m.words(rank);
                let w = &words[word.min(words.len() - 1)];
                let c = w.bounds.center();
                Some(v2(c.0 / self.kx, c.1 / self.ky))
            }
        }
    }

    // ------------------------------------------------------------- state

    fn bar_visible(&self) -> bool {
        matches!(self.gesture, Gesture::None) && self.closing.is_none() && !self.sel.is_none()
    }

    fn has_text(&self) -> bool {
        self.text
            .as_ref()
            .is_some_and(|m| m.has_selected_text(&self.sel))
    }

    fn selected_text(&self) -> String {
        self.text
            .as_ref()
            .map(|m| m.selected_text(&self.sel))
            .unwrap_or_default()
    }

    /// The selection on screen (DIPs): the circled region, or the bounds of
    /// the selected words.
    fn selection_rect(&self) -> Option<Rect> {
        if let Some(r) = &self.region {
            return Some(r.to);
        }
        let b = self.text.as_ref()?.selection_bounds(&self.sel)?;
        Some(self.dip_rect(&b))
    }

    fn clear_selection(&mut self) {
        self.sel = Selection::None;
        self.region = None;
        self.pending_region = None;
    }

    fn set_region(&mut self, r: Rect, now: f64) {
        self.region = Some(Region {
            from: inflate(r, 26.0),
            to: r,
            t: now,
        });
        let b = self.px_bounds(r);
        self.sel = Selection::Region(b);
        self.t_sel = now;
        if let OcrFeed::Live(s) = &self.ocr {
            self.pending_region = Some(s.recognize_region(emberwick_ocr::Rect::new(
                b.l,
                b.t,
                b.width(),
                b.height(),
            )));
            self.stats.region_request_ms = Some(ms_since_process_start());
            self.stats.region_done_ms = None;
        }
    }

    fn set_text_selection(&mut self, anchor: Pos, focus: Pos, now: f64) {
        let fresh = !matches!(self.sel, Selection::Range { .. });
        self.region = None;
        self.pending_region = None;
        self.sel = Selection::Range { anchor, focus };
        if fresh {
            self.t_sel = now;
        }
    }

    fn start_close(&mut self, now: f64, outcome: Option<Outcome>) {
        if self.closing.is_none() {
            self.closing = Some(now);
            self.outcome = outcome;
            if let OcrFeed::Live(s) = &self.ocr {
                s.cancel();
            }
        }
    }

    fn show_toast(&mut self, msg: &str, now: f64) {
        self.toast = Some((msg.to_string(), now));
    }

    fn act(&mut self, a: Act, now: f64) {
        match a {
            Act::Close => self.start_close(now, None),
            Act::OpenRuntime => {
                let hint = self.off_hint.clone();
                if let Some(h) = hint {
                    self.start_close(now, Some(Outcome::OpenRuntime(h)));
                }
            }
            Act::Copy => {
                let t = self.selected_text();
                if t.is_empty() {
                    let pending = self.text.as_ref().is_none_or(|m| match &self.sel {
                        Selection::Region(b) => m.region_pending(b),
                        _ => m.pending() > 0,
                    });
                    let msg = if pending {
                        emberwick_core::tr!("Text wird noch erkannt …", "Still recognizing text…")
                    } else {
                        emberwick_core::tr!("Kein Text ausgewählt", "No text selected")
                    };
                    self.show_toast(msg, now);
                } else if !self.use_clipboard || clipboard::set_text(&t).is_ok() {
                    self.show_toast(emberwick_core::tr!("Kopiert", "Copied"), now);
                } else {
                    self.show_toast(
                        emberwick_core::tr!("Kopieren fehlgeschlagen", "Couldn't copy"),
                        now,
                    );
                }
            }
            Act::Search => {
                let full = PxRect {
                    left: 0,
                    top: 0,
                    right: self.shot.width,
                    bottom: self.shot.height,
                };
                let outcome = match (&self.region, &self.sel) {
                    (Some(r), _) => self.px_rect(r.to).map(Outcome::Lens),
                    (None, Selection::Range { .. }) => {
                        let t = self.selected_text();
                        (!t.is_empty()).then_some(Outcome::TextSearch(t))
                    }
                    _ => Some(Outcome::Lens(full)),
                };
                if let Some(o) = outcome {
                    self.start_close(now, Some(o));
                }
            }
            Act::Ask => {
                let crop = match &self.region {
                    Some(r) => self.px_rect(r.to),
                    None if matches!(self.sel, Selection::Range { .. }) => self
                        .selection_rect()
                        .and_then(|r| self.px_rect(inflate(r, 10.0))),
                    None => None,
                };
                let text = Some(self.selected_text()).filter(|t| !t.is_empty());
                self.start_close(now, Some(Outcome::Ask { crop, text }));
            }
        }
    }

    // ------------------------------------------------------------- input

    fn pointer_down(&mut self, pos: Vector2, clicks: u32, mods: Mods, now: f64) {
        self.t_hint_hide.get_or_insert(now);
        let px = self.px_of(pos);
        let word = self.text.as_ref().and_then(|m| m.word_at(px.0, px.1));
        if let Some(p) = word {
            let m = self.text.as_ref().expect("word implies a model");
            // Shift-click and double-click are text operations from the start.
            let mut circle_until = now;
            let mut decided = true;
            match (clicks, self.sel) {
                (_, Selection::Range { anchor, .. }) if mods.shift => {
                    self.set_text_selection(anchor, p, now);
                }
                (2.., _) => {
                    if let Some((a, b)) = m.line_span(p.line) {
                        self.set_text_selection(a, b, now);
                    }
                }
                _ => {
                    self.set_text_selection(p, p, now);
                    self.t_sel = now;
                    circle_until = now + TEXT_LOCK_SECONDS;
                    decided = false;
                }
            }
            let anchor = match self.sel {
                Selection::Range { anchor, .. } => anchor,
                _ => p,
            };
            self.gesture = Gesture::Text {
                anchor,
                pts: vec![pos],
                circle_until,
                decided,
            };
        } else {
            self.clear_selection();
            self.gesture = Gesture::Lasso(vec![pos]);
            self.stroke.clear();
        }
    }

    fn pointer_move(&mut self, pos: Vector2, now: f64) {
        match &mut self.gesture {
            Gesture::None => {}
            Gesture::Lasso(pts) => {
                // Sub-DIP samples add nothing visible but make the spline wobble.
                if pts.last().is_none_or(|l| dist(*l, pos) >= 1.0) {
                    pts.push(pos);
                }
            }
            Gesture::Text {
                anchor,
                pts,
                circle_until,
                decided,
            } => {
                if !*decided {
                    pts.push(pos);
                    let start = pts[0];
                    let (dx, dy) = (pos.x - start.x, pos.y - start.y);
                    if dx.hypot(dy) < DECIDE_DIST {
                        return;
                    }
                    *decided = true;
                    // Text runs sideways; a first move up or down means the
                    // user is drawing around something, text or not.
                    if dy.abs() > dx.abs() {
                        let pts = std::mem::take(pts);
                        self.clear_selection();
                        self.gesture = Gesture::Lasso(pts);
                        return;
                    }
                } else if now < *circle_until {
                    pts.push(pos);
                }
                if now < *circle_until && gesture::is_circling(pts) {
                    let pts = std::mem::take(pts);
                    self.clear_selection();
                    self.gesture = Gesture::Lasso(pts);
                    return;
                }
                let anchor = *anchor;
                let px = self.px_of(pos);
                if let Some(focus) = self.text.as_ref().and_then(|m| m.nearest(px.0, px.1)) {
                    self.set_text_selection(anchor, focus, now);
                }
            }
        }
    }

    fn pointer_up(&mut self, pos: Vector2, now: f64) {
        match std::mem::replace(&mut self.gesture, Gesture::None) {
            Gesture::None | Gesture::Text { .. } => {}
            Gesture::Lasso(mut pts) => {
                pts.push(pos);
                self.t_stroke_end = now;
                match gesture::region_from_stroke(&pts, self.w, self.h) {
                    Some(r) => self.set_region(r, now),
                    None if !self.sel.is_none() => self.clear_selection(),
                    None => self.set_region(gesture::tap_region(pos, self.w, self.h), now),
                }
                if pts.len() > 2 {
                    self.stroke = pts;
                }
            }
        }
    }

    fn hover(&mut self, pos: Vector2, cx: &mut Cx) {
        let px = self.px_of(pos);
        let on_text = self
            .text
            .as_ref()
            .and_then(|m| m.word_at(px.0, px.1))
            .is_some();
        cx.set_cursor(if on_text {
            Cursor::IBeam
        } else {
            Cursor::Cross
        });
    }

    /// The buttons that are on screen, in Tab order.
    fn widgets(&mut self) -> (&mut Router, Vec<&mut dyn Widget>) {
        let bar = self.bar_visible();
        let copy = self.has_text();
        let runtime = self.off_hint.is_some();
        let ask = self.can_ask;
        let Overlay {
            router,
            btn_search,
            btn_copy,
            btn_ask,
            btn_close,
            btn_close_top,
            btn_runtime,
            ..
        } = self;
        let mut ws: Vec<&mut dyn Widget> = Vec::with_capacity(6);
        if bar {
            ws.push(btn_search);
            if copy {
                ws.push(btn_copy);
            }
            if ask {
                ws.push(btn_ask);
            }
            ws.push(btn_close);
        }
        if runtime {
            ws.push(btn_runtime);
        }
        ws.push(btn_close_top);
        (router, ws)
    }

    fn handle(&mut self, e: &Input, cx: &mut Cx) {
        if self.closing.is_some() {
            return;
        }
        let now = cx.now;
        if !(e.is_pointer() && !matches!(self.gesture, Gesture::None)) {
            let (router, mut ws) = self.widgets();
            if router.dispatch(e, &mut ws, cx) {
                return;
            }
        }
        match e {
            Input::PointerDown {
                pos,
                button: PointerButton::Primary,
                clicks,
                mods,
                ..
            } => self.pointer_down(*pos, *clicks, *mods, now),
            Input::PointerDown {
                button: PointerButton::Secondary,
                ..
            } => {
                // Right click aborts a stroke in progress.
                self.gesture = Gesture::None;
            }
            Input::PointerMove { pos, down, .. } => {
                if *down {
                    self.pointer_move(*pos, now);
                } else {
                    self.hover(*pos, cx);
                }
            }
            Input::PointerUp { pos, .. } => self.pointer_up(*pos, now),
            Input::KeyDown { key, mods, .. } => {
                let k = *key;
                if k == VK_ESCAPE.0 {
                    self.start_close(now, None);
                } else if mods.ctrl_only() && k == u16::from(b'A') {
                    self.region = None;
                    self.pending_region = None;
                    self.sel = Selection::All;
                    self.t_sel = now;
                    self.t_hint_hide.get_or_insert(now);
                } else if mods.ctrl_only() && k == u16::from(b'C') {
                    self.act(Act::Copy, now);
                } else if k == VK_RETURN.0 && !self.sel.is_none() {
                    self.act(Act::Search, now);
                }
            }
            _ => {}
        }
        cx.redraw();
    }

    // ------------------------------------------------------------ update

    fn take_ipc(&mut self, now: f64) {
        let Some(ipc) = self.ipc else { return };
        for cmd in ipc.take_commands() {
            use emberwick_core::ipc::Command;
            match cmd {
                Command::Quit => self.start_close(now, None),
                // The command that started us arrives first; the same shortcut
                // again while the overlay is open closes it.
                Command::OpenCircle | Command::CopilotTap | Command::CopilotHoldStart
                    if std::mem::replace(&mut self.seen_open_command, true) =>
                {
                    self.start_close(now, None);
                }
                _ => {}
            }
        }
    }

    fn feed_ocr(&mut self, now: f64) {
        let mut events = Vec::new();
        match &self.ocr {
            OcrFeed::Live(s) => {
                while let Some(e) = s.try_recv() {
                    events.push(e);
                }
            }
            OcrFeed::Scripted(feed) => {
                let t = now - self.t_open.unwrap_or(now);
                while let Some((at, f)) = feed.get(self.feed_pos) {
                    if *at > t {
                        break;
                    }
                    events.push(match f {
                        Feed::Boxes(b) => OcrEvent::Detected {
                            boxes: b.clone(),
                            elapsed: Default::default(),
                        },
                        Feed::Lines(l) => OcrEvent::Lines(l.clone()),
                    });
                    self.feed_pos += 1;
                }
            }
            OcrFeed::Off => {}
        }
        for e in events {
            self.on_ocr(e, now);
        }
    }

    fn on_ocr(&mut self, e: OcrEvent, now: f64) {
        let ms = ms_since_process_start();
        match e {
            OcrEvent::Ready { load } => {
                self.stats.ocr_ready_ms = Some(ms);
                self.stats.ocr_load_ms = Some(load.as_secs_f64() * 1000.0);
            }
            OcrEvent::Detected { boxes, .. } => {
                self.stats.boxes_ms = Some(ms);
                self.stats.boxes = boxes.len();
                self.text = Some(TextModel::new(&boxes));
                self.t_boxes = Some(now);
            }
            OcrEvent::Lines(lines) => {
                if let Some(m) = &mut self.text {
                    m.apply(&lines);
                }
            }
            OcrEvent::RegionDone(id) => {
                if self.pending_region == Some(id) {
                    self.pending_region = None;
                    self.stats.region_done_ms = Some(ms);
                }
            }
            OcrEvent::Finished { .. } => self.stats.all_read_ms = Some(ms),
            OcrEvent::Failed(e) => {
                warn!("Texterkennung fehlgeschlagen: {e}");
                self.ocr = OcrFeed::Off;
            }
        }
    }

    fn submit_frame(&mut self, gfx: &Gfx) {
        let OcrFeed::Live(session) = &self.ocr else {
            return;
        };
        if self.stats.detect_submitted_ms.is_some() {
            return;
        }
        let px = match self.shot.pixels() {
            Some(p) => p.clone(),
            None => {
                if let Err(e) = self.shot.start_readback(gfx) {
                    warn!("Bildschirminhalt nicht lesbar: {e}");
                    return;
                }
                match self.shot.poll_readback(gfx) {
                    Ok(Some(p)) => {
                        self.stats.readback_ms = Some(ms_since_process_start());
                        p
                    }
                    Ok(None) => return,
                    Err(e) => {
                        warn!("Bildschirminhalt nicht lesbar: {e}");
                        return;
                    }
                }
            }
        };
        match emberwick_ocr::Frame::new(
            px.data.clone(),
            px.width,
            px.height,
            px.stride as usize,
            emberwick_ocr::PixelFormat::Bgra8,
        ) {
            Ok(f) => {
                session.detect(f.with_dpi_scale(self.ocr_scale));
                self.stats.detect_submitted_ms = Some(ms_since_process_start());
            }
            Err(e) => warn!("Bild für die Texterkennung ungültig: {e}"),
        }
    }

    fn replay_script(&mut self, cx: &mut Cx) {
        let Some(t0) = self.t_open else { return };
        let t = cx.now - t0;
        while let Some((at, step)) = self.script.get(self.script_pos).cloned() {
            if at > t {
                cx.wake_at(t0 + at);
                cx.animate();
                break;
            }
            self.script_pos += 1;
            let mods = Mods::default();
            let input = match step {
                Step::Down(a, clicks) => self.resolve(a).map(|pos| Input::PointerDown {
                    pos,
                    button: PointerButton::Primary,
                    clicks,
                    mods,
                    pen: false,
                }),
                Step::Move(a) => self.resolve(a).map(|pos| Input::PointerMove {
                    pos,
                    down: true,
                    mods,
                }),
                Step::Up(a) => self.resolve(a).map(|pos| Input::PointerUp { pos, mods }),
                Step::Key { vk, ctrl } => Some(Input::KeyDown {
                    key: vk,
                    repeat: false,
                    mods: Mods {
                        ctrl,
                        ..Default::default()
                    },
                }),
            };
            if let Some(i) = input {
                self.handle(&i, cx);
            }
        }
    }

    /// Builds the next stage of [`Deferred`]; one stage per frame. Built all
    /// at once, first-time effect and gradient setup made the second frame
    /// cost 23 ms (34 ms while detection ran): a missed vsync just as the
    /// opening animation starts. Stages follow first use: the edge glow runs
    /// from the start, the aurora is still faint, the hint appears at 0.35 s.
    ///
    /// Renders through the device context, so it runs inside a frame
    /// (between BeginDraw and EndDraw), like `Gfx::make_shadow`.
    fn prepare_step(&mut self, dc: &DrawCx) -> Result<()> {
        let gfx = dc.gfx;
        let th = dc.theme;
        let Some(d) = &mut self.d else {
            let (pw, ph) = (
                (self.w * dc.scale).round() as u32,
                (self.h * dc.scale).round() as u32,
            );
            // Quarter resolution is plenty for a 14 DIP blur and keeps the
            // per-frame blur at ~0.3 MP instead of 5 MP.
            let glow = GlowLayer::new(gfx, pw, ph, self.dpi, 0.25, 14.0)?;
            let f = (INK_MAX_PIXELS / (pw as f32 * ph as f32)).sqrt().min(0.5);
            let ink = InkLayer::new(gfx, pw, ph, self.dpi, f)?;
            self.d = Some(Deferred {
                glow,
                ink,
                cycle: gfx.cycle_brush(&th.glow)?,
                round: gfx.stroke_style_round()?,
                edge_caps: [
                    gfx.stroke_style(false, false)?,
                    gfx.stroke_style(false, true)?,
                    gfx.stroke_style(true, false)?,
                    gfx.stroke_style(true, true)?,
                ],
                wash: Vec::new(),
                sweep: None,
                flame: None,
                acrylic: None,
                hint: None,
                brackets: None,
                bar_shadow: None,
                toast: None,
            });
            return Ok(());
        };
        if d.wash.is_empty() {
            d.wash = th
                .glow
                .iter()
                .map(|c| {
                    gfx.radial_gradient(
                        v2(0.0, 0.0),
                        1.0,
                        1.0,
                        &[
                            (0.0, *c),
                            (0.55, with_alpha(*c, 0.45)),
                            (1.0, with_alpha(*c, 0.0)),
                        ],
                    )
                })
                .collect::<Result<Vec<_>>>()?;
        } else if d.sweep.is_none() {
            d.sweep = Some(gfx.linear_gradient(
                v2(0.0, 0.0),
                v2(1.0, 0.0),
                &[
                    (0.0, rgba(0xFFFFFF, 0.0)),
                    (0.5, rgba(0xFFFFFF, 1.0)),
                    (1.0, rgba(0xFFFFFF, 0.0)),
                ],
            )?);
            d.flame = Some(emberwick_ui::brand::Flame::new(gfx)?);
        } else if d.acrylic.is_none() {
            d.acrylic = Some(AcrylicSurface::new(
                gfx,
                &self.shot.bitmap,
                rect(0.0, 0.0, self.w, self.h),
                self.dpi,
                30.0,
            )?);
        } else if d.hint.is_none() {
            let hint = text::label(
                gfx,
                &dc.fonts.body,
                match &self.off_hint {
                    Some(h) => &h.text,
                    None => emberwick_core::tr!(
                        "Kreise etwas ein oder markiere Text",
                        "Circle something or select text"
                    ),
                },
            )?;
            for b in [
                &mut self.btn_search,
                &mut self.btn_copy,
                &mut self.btn_ask,
                &mut self.btn_close,
                &mut self.btn_close_top,
            ] {
                b.preferred_size(gfx, dc.fonts)?;
            }
            let button_w = match self.off_hint {
                Some(_) => Some(self.btn_runtime.preferred_size(gfx, dc.fonts)?.0),
                None => None,
            };
            let r = hint_rect(self.w, hint.width, button_w, 1.0);
            let shadow = gfx.make_shadow(
                r.width(),
                r.height(),
                r.height() / 2.0,
                12.0,
                th.shadow,
                self.dpi,
            )?;
            d.hint = Some((hint, shadow));
        }
        Ok(())
    }

    /// Bar layout for the current selection: (bar rect, button rects).
    fn layout_bar(&mut self, cx: &Cx) -> Option<(Rect, Vec<(Act, Rect)>)> {
        let sel = self.selection_rect().unwrap_or(rect(
            self.w * 0.5 - 1.0,
            self.h - 120.0,
            self.w * 0.5 + 1.0,
            self.h - 120.0,
        ));
        let copy = self.has_text();
        let mut items: Vec<(Act, f32)> = Vec::new();
        for (a, b) in [
            (Act::Search, &mut self.btn_search),
            (Act::Copy, &mut self.btn_copy),
            (Act::Ask, &mut self.btn_ask),
            (Act::Close, &mut self.btn_close),
        ] {
            if (a == Act::Copy && !copy) || (a == Act::Ask && !self.can_ask) {
                continue;
            }
            let (bw, _) = b.preferred_size(cx.gfx, cx.fonts).ok()?;
            items.push((a, bw));
        }
        let btn_h = 32.0;
        let bar_w = BAR_PAD * 2.0
            + items.iter().map(|i| i.1).sum::<f32>()
            + BTN_GAP * (items.len() - 1) as f32;
        let bar_h = btn_h + BAR_PAD * 2.0;
        let x = ((sel.left + sel.right) * 0.5 - bar_w * 0.5)
            .clamp(16.0, (self.w - 16.0 - bar_w).max(16.0));
        let mut y = sel.bottom + BAR_GAP;
        if y + bar_h > self.h - 16.0 {
            y = sel.top - BAR_GAP - bar_h;
        }
        if y < 16.0 {
            y = (sel.bottom - bar_h - 16.0).clamp(16.0, self.h - 16.0 - bar_h);
        }
        let bar = rect(x, y, x + bar_w, y + bar_h);
        let mut bx = x + BAR_PAD;
        let btns = items
            .into_iter()
            .map(|(a, bw)| {
                let r = rect(bx, y + BAR_PAD, bx + bw, y + BAR_PAD + btn_h);
                bx += bw + BTN_GAP;
                (a, r)
            })
            .collect();
        Some((bar, btns))
    }

    fn close_top_rect(&self) -> Rect {
        rect(self.w - 60.0, 20.0, self.w - 20.0, 60.0)
    }

    // -------------------------------------------------------------- draw

    fn region_rect(&self, now: f64) -> Option<Rect> {
        let r = self.region.as_ref()?;
        let k = anim::spring((now - r.t) as f32, 22.0, 0.72);
        Some(rect(
            lerp(r.from.left, r.to.left, k),
            lerp(r.from.top, r.to.top, k),
            lerp(r.from.right, r.to.right, k),
            lerp(r.from.bottom, r.to.bottom, k),
        ))
    }

    fn edge_intensity(&self, now: f64) -> f32 {
        let t0 = self.t_open.unwrap_or(now);
        let dt = (now - t0) as f32;
        // Rises fast, then settles to a steady glow; no idle pulsing, so an
        // untouched overlay renders no frames at all.
        let rise = smoothstep(0.0, 0.15, dt);
        let settle = ease_in_out_cubic((dt - 0.6) / 0.8);
        let mut i = rise * lerp(1.0, 0.62, settle);
        if matches!(self.gesture, Gesture::Lasso(_)) {
            i *= 0.75;
        }
        if !self.sel.is_none() {
            i *= lerp(1.0, 0.35, ease_out_cubic(progress(now, self.t_sel, 0.4)));
        }
        i
    }

    fn draw_scene(&mut self, dc: &DrawCx) -> Result<()> {
        let gfx = dc.gfx;
        let now = dc.now;
        let t0 = self.t_open.unwrap_or(now);
        let full = rect(0.0, 0.0, self.w, self.h);
        let ctx = &gfx.dc;
        unsafe {
            ctx.SetTransform(&Matrix3x2::identity());
            let one_to_one = (self.kx - dc.scale).abs() < 1e-3 && (self.ky - dc.scale).abs() < 1e-3;
            ctx.DrawBitmap(
                &self.shot.bitmap,
                Some(&full),
                1.0,
                if one_to_one {
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR
                } else {
                    D2D1_INTERPOLATION_MODE_LINEAR
                },
                None,
                None,
            );
        }
        // The first frame shows only the shot; everything else is built over
        // the following frames, so it does not delay the first.
        if self.frames_drawn > 0
            && !self.d.as_ref().is_some_and(Deferred::complete)
            && let Err(e) = self.prepare_step(dc)
        {
            warn!("Overlay-Ressourcen fehlgeschlagen: {e}");
        }
        let Some(mut d) = self.d.take() else {
            return Ok(());
        };
        let r = self.draw_layers(dc, &mut d, now, t0, full);
        self.d = Some(d);
        r
    }

    fn draw_layers(
        &mut self,
        dc: &DrawCx,
        d: &mut Deferred,
        now: f64,
        t0: f64,
        full: Rect,
    ) -> Result<()> {
        let gfx = dc.gfx;
        let th = dc.theme;
        let ctx = &gfx.dc;
        let dt = (now - t0) as f32;
        // On device pixels, so the bracket sprites map 1:1 and the dim
        // cut-out lines up with them.
        let region = self.region_rect(now).map(|r| {
            let s = dc.scale;
            rect(
                snap(r.left, s),
                snap(r.top, s),
                snap(r.right, s),
                snap(r.bottom, s),
            )
        });
        let sel_k = ease_out_cubic(progress(now, self.t_sel, 0.32));

        // ---- dim, with the circled region cut out
        let base_dim = th.overlay.dim * ease_out_cubic(progress(now, t0, 0.35));
        unsafe {
            if let Some(sr) = region {
                let outside = lerp(base_dim, th.overlay.dim_outside_selection, sel_k);
                let inside = lerp(base_dim, 0.0, sel_k);
                let hole = gfx.rounded_rect_geometry(rrect(sr, SEL_RADIUS))?;
                let all = gfx.d2d_factory.CreateRectangleGeometry(&full)?;
                let group = gfx.d2d_factory.CreateGeometryGroup(
                    D2D1_FILL_MODE_ALTERNATE,
                    &[Some(all.cast()?), Some(hole.cast()?)],
                )?;
                ctx.FillGeometry(&group, gfx.solid(rgba(0x000000, outside)), None);
                if inside > 0.001 {
                    ctx.FillRoundedRectangle(
                        &rrect(sr, SEL_RADIUS),
                        gfx.solid(rgba(0x000000, inside)),
                    );
                }
            } else if base_dim > 0.0 {
                ctx.FillRectangle(&full, gfx.solid(rgba(0x000000, base_dim)));
            }

            // ---- aurora wash: one soft band of the four colours rising up the screen
            let wash_p = progress(now, t0 + 0.04, 0.95);
            if wash_p > 0.0 && wash_p < 1.0 {
                let env = (wash_p * std::f32::consts::PI).sin().powf(1.4);
                let yc = lerp(self.h + 260.0, -320.0, ease_in_out_cubic(wash_p));
                let a = if th.mode == Mode::Dark { 0.26 } else { 0.30 } * env;
                for (i, b) in d.wash.iter().enumerate() {
                    let fx =
                        [0.14, 0.38, 0.62, 0.86][i] + 0.03 * ((dt * 2.0 + i as f32) * 1.7).sin();
                    let (cx, cy) = (self.w * fx, yc + [0.0, 40.0, -30.0, 20.0][i]);
                    let (rx, ry) = (self.w * 0.24, 230.0);
                    b.SetCenter(v2(cx, cy));
                    b.SetRadiusX(rx);
                    b.SetRadiusY(ry);
                    b.SetOpacity(a);
                    ctx.FillRectangle(&rect(cx - rx, cy - ry, cx + rx, cy + ry), b);
                }
            }
        }

        // ---- ink layer: detected text, overflow highlights
        let runs = self
            .text
            .as_ref()
            .map(|m| m.selected_runs(&self.sel))
            .unwrap_or_default();
        let crisp_runs = runs.len() <= MAX_CRISP_RUNS;
        let hints = self.hint_alpha(now);
        if hints > 0.001 || !crisp_runs {
            d.ink.begin(gfx)?;
            if hints > 0.001 {
                self.draw_text_hints(gfx, th, now, hints);
            }
            if !crisp_runs {
                self.draw_runs(gfx, th, &runs);
            }
            d.ink.end(gfx);
            d.ink.composite(gfx, full);
        }

        // ---- glow layer: edge glow, lasso glow, selection glow
        let edge_i = self.edge_intensity(now);
        let phase = dt * 0.07;
        let stroke_alpha = self.stroke_alpha(now);
        d.glow.begin(gfx)?;
        if edge_i > 0.001 {
            self.draw_edge_glow(gfx, th, d, now, edge_i, phase);
        }
        if stroke_alpha > 0.001 {
            self.draw_stroke_glow(gfx, th, d, stroke_alpha, phase);
        }
        if let Some(sr) = region {
            let k = ease_out_cubic(progress(now, self.t_sel, 0.4));
            for (c, color) in th.glow.iter().enumerate() {
                let p = bracket_path(gfx, sr, c)?;
                unsafe {
                    ctx.DrawGeometry(&p, gfx.solid(with_alpha(*color, 0.9 * k)), 16.0, &d.round);
                }
            }
        }
        d.glow.end(gfx)?;
        unsafe {
            // Light content would wash additive glow out to white; use normal
            // alpha blending there and additive only on dark themes.
            if th.mode == Mode::Dark {
                ctx.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_ADD);
            }
            d.glow
                .composite(gfx, full, th.overlay.glow_strength.min(1.0));
            if th.mode == Mode::Light && th.overlay.glow_strength > 1.0 {
                d.glow.composite(gfx, full, th.overlay.glow_strength - 1.0);
            }
            ctx.SetPrimitiveBlend(D2D1_PRIMITIVE_BLEND_SOURCE_OVER);
        }

        // ---- crisp content
        if edge_i > 0.001 {
            self.draw_edge_rim(gfx, d, now, edge_i, phase);
        }
        if crisp_runs && !runs.is_empty() {
            self.draw_runs(gfx, th, &runs);
        }
        self.draw_lasso(gfx, d, now)?;
        if let Some(sr) = region {
            self.draw_selection_frame(dc, d, sr, now)?;
        }
        self.draw_hint(dc, d, now)?;
        self.draw_close_top(dc, d, now)?;
        self.draw_bar(dc, d, now)?;
        self.draw_toast(dc, d, now)?;
        Ok(())
    }

    fn hint_alpha(&self, now: f64) -> f32 {
        let Some(t) = self.t_boxes else { return 0.0 };
        let show = ease_out_cubic(progress(now, t, 0.5));
        // Hints fade back once the user works with a selection.
        let busy = if self.sel.is_none() {
            0.0
        } else {
            ease_out_cubic(progress(now, self.t_sel, 0.3))
        };
        show * (1.0 - 0.75 * busy)
    }

    /// Soft marks under every detected line, revealed by a sweep from the
    /// top: "this text is selectable".
    fn draw_text_hints(&self, gfx: &Gfx, th: &Theme, now: f64, alpha: f32) {
        let Some(m) = &self.text else { return };
        let t = self.t_boxes.unwrap_or(now);
        let sweep_y = lerp(
            -80.0,
            self.h + 80.0,
            ease_in_out_cubic(progress(now, t, 0.9)),
        );
        let base = if th.mode == Mode::Dark { 0.07 } else { 0.06 };
        let tint = if th.mode == Mode::Dark {
            rgba(0xFFFFFF, 1.0)
        } else {
            th.accent.dark1
        };
        for rank in 0..m.len() {
            if matches!(m.line(rank), LineState::NoText) {
                continue;
            }
            let line = m.line_shape(rank);
            let near = 1.0 - ((line.cy / self.ky - sweep_y).abs() / 120.0).min(1.0);
            let a = (base + 0.18 * near * near) * alpha;
            self.fill_oriented(gfx, &line, 2.0, 4.0, with_alpha(tint, a));
        }
    }

    fn draw_runs(&self, gfx: &Gfx, th: &Theme, runs: &[Oriented]) {
        let c = th.c.selection_highlight;
        for run in runs {
            self.fill_oriented(gfx, run, 1.5, 0.0, c);
        }
    }

    /// Fills a box along its text, grown by `pad` DIPs on every side. Straight
    /// text takes plain rectangles, the cheapest geometry for the full-screen
    /// target; slanted text turns the rectangle with it.
    fn fill_oriented(&self, gfx: &Gfx, o: &Oriented, pad: f32, radius: f32, c: Color) {
        let fill = |r: Rect| {
            if radius > 0.0 {
                gfx.fill_rrect(r, radius, c);
            } else {
                gfx.fill_rect(r, c);
            }
        };
        if o.is_straight() {
            fill(inflate(self.dip_rect(&o.bounds()), pad));
            return;
        }
        // The axes in DIPs (the shot may be scaled differently per axis).
        let (ax, ay) = (o.ux / self.kx, o.uy / self.ky);
        let (bx, by) = (-o.uy / self.kx, o.ux / self.ky);
        let (la, lb) = ((ax * ax + ay * ay).sqrt(), (bx * bx + by * by).sqrt());
        let (ux, uy) = (ax / la, ay / la);
        let (hw, hh) = (o.hw * la + pad, o.hh * lb + pad);
        let turn = Matrix3x2 {
            m11: ux,
            m12: uy,
            m21: -uy,
            m22: ux,
            m31: o.cx / self.kx,
            m32: o.cy / self.ky,
        };
        let old = get_transform(&gfx.dc);
        unsafe { gfx.dc.SetTransform(&(turn * old)) };
        fill(rect(-hw, -hh, hw, hh));
        unsafe { gfx.dc.SetTransform(&old) };
    }

    fn stroke_alpha(&self, now: f64) -> f32 {
        match &self.gesture {
            Gesture::Lasso(p) if p.len() > 1 => 1.0,
            _ if self.stroke.len() > 1 => {
                1.0 - ease_out_cubic(progress(now, self.t_stroke_end, 0.35))
            }
            _ => 0.0,
        }
    }

    fn current_stroke(&self) -> Option<&[Vector2]> {
        match &self.gesture {
            Gesture::Lasso(p) if p.len() > 1 => Some(p),
            Gesture::Lasso(_) => None,
            _ if self.stroke.len() > 1 => Some(&self.stroke),
            _ => None,
        }
    }

    /// The stroke as drawn (glow and line share it); a few hundred points
    /// at most, cheap to redo per frame.
    fn smoothed_stroke(&self) -> Option<Vec<Vector2>> {
        self.current_stroke().map(gesture::smooth_stroke)
    }

    fn draw_stroke_glow(&self, gfx: &Gfx, th: &Theme, d: &Deferred, alpha: f32, phase: f32) {
        let Some(stroke) = self.smoothed_stroke() else {
            return;
        };
        let total = gesture::path_len(&stroke).max(1.0);
        let (mut acc, mut seg_len) = (0.0, 0.0);
        let mut seg_start = stroke[0];
        let n = stroke.len() - 1;
        for (i, s) in stroke.windows(2).enumerate() {
            let dd = dist(s[0], s[1]);
            acc += dd;
            seg_len += dd;
            // Merge samples into ~8 DIP pieces: the layer is quarter resolution.
            if seg_len >= 8.0 || i + 1 == n {
                let c = th.glow_at(acc / total * 0.75 + phase * 2.0);
                unsafe {
                    gfx.dc.DrawLine(
                        seg_start,
                        s[1],
                        gfx.solid(with_alpha(c, 0.95 * alpha)),
                        18.0,
                        &d.round,
                    );
                }
                seg_start = s[1];
                seg_len = 0.0;
            }
        }
    }

    fn draw_lasso(&self, gfx: &Gfx, d: &Deferred, now: f64) -> Result<()> {
        let Some(stroke) = self.smoothed_stroke() else {
            return Ok(());
        };
        let drawing = matches!(self.gesture, Gesture::Lasso(_));
        // After release the stroke retracts (tail chases the head) instead
        // of fading: an opaque brush on a self-overlapping stroke is cheap.
        let retract = if drawing {
            0.0
        } else {
            ease_in_out_cubic(progress(now, self.t_stroke_end, 0.38))
        };
        if retract >= 0.999 {
            return Ok(());
        }
        let trimmed = gesture::trim_polyline(&stroke, retract);
        if trimmed.len() < 2 {
            return Ok(());
        }
        let pts = gesture::simplify(&trimmed, LASSO_MAX_POINTS);
        let path = gfx.path(|s| unsafe {
            s.BeginFigure(pts[0], D2D1_FIGURE_BEGIN_HOLLOW);
            s.AddLines(&pts[1..]);
            s.EndFigure(D2D1_FIGURE_END_OPEN);
        })?;
        let width = 4.5 * (1.0 - 0.5 * retract);
        unsafe {
            gfx.dc
                .DrawGeometry(&path, gfx.solid(rgba(0xFFFFFF, 1.0)), width, &d.round);
        }
        Ok(())
    }

    /// The edge path: two halves from the bottom centre up both sides to
    /// the top centre, cut at the current reveal length.
    /// Returns (segments as (from, to, u_from, u_to, caps), fronts, reveal).
    fn edge_segments(&self, now: f64) -> (Vec<EdgeSeg>, Vec<Vector2>, f32) {
        let (w, h) = (self.w, self.h);
        let t0 = self.t_open.unwrap_or(now);
        let reveal = ease_in_out_cubic(progress(now, t0 + 0.02, 0.62));
        let e = EDGE_INSET;
        let left = [v2(w / 2.0, h - e), v2(e, h - e), v2(e, e), v2(w / 2.0, e)];
        let right = [
            v2(w / 2.0, h - e),
            v2(w - e, h - e),
            v2(w - e, e),
            v2(w / 2.0, e),
        ];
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
                let (ua, ub) = (self.perimeter_u(a), self.perimeter_u(end));
                // Wrap-around at top-left would make the gradient run backwards.
                let ub = if (ub - ua).abs() > 0.5 {
                    if ub < ua { ub + 1.0 } else { ub - 1.0 }
                } else {
                    ub
                };
                // Flat caps where the two halves meet (bottom and top centre).
                let round_start = i != 0;
                let round_end = !(i == 2 && take >= 1.0);
                segs.push((
                    a,
                    end,
                    ua,
                    ub,
                    (round_start as usize) * 2 + round_end as usize,
                ));
                acc += len;
                front = end;
            }
            fronts.push(front);
        }
        (segs, fronts, reveal)
    }

    /// Clockwise perimeter coordinate (0..1 from the top-left corner).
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

    /// Points the cached WRAP gradient so that perimeter coordinate `ua`
    /// sits at `a` and the colours advance one turn per perimeter length.
    fn edge_brush<'b>(
        &self,
        d: &'b Deferred,
        a: Vector2,
        b: Vector2,
        ua: f32,
        ub: f32,
        phase: f32,
    ) -> &'b ID2D1LinearGradientBrush {
        let per = 2.0 * (self.w + self.h);
        let len = dist(a, b).max(1e-3);
        let sign = if ub >= ua { 1.0 } else { -1.0 };
        let dir = v2((b.x - a.x) / len * sign, (b.y - a.y) / len * sign);
        let k = (ua + phase).rem_euclid(1.0) * per;
        let s = v2(a.x - dir.x * k, a.y - dir.y * k);
        unsafe {
            d.cycle.SetStartPoint(s);
            d.cycle
                .SetEndPoint(v2(s.x + dir.x * per, s.y + dir.y * per));
        }
        &d.cycle
    }

    /// Soft part of the edge glow (in the blurred layer). Three widths
    /// approximate a light falloff: wide wash, mid band, hot core.
    fn draw_edge_glow(
        &self,
        gfx: &Gfx,
        th: &Theme,
        d: &Deferred,
        now: f64,
        intensity: f32,
        phase: f32,
    ) {
        let (segs, fronts, reveal) = self.edge_segments(now);
        for (a, b, ua, ub, caps) in segs {
            if dist(a, b) < 0.5 {
                continue;
            }
            let brush = self.edge_brush(d, a, b, ua, ub, phase);
            unsafe {
                for (width, alpha) in [(110.0, 0.32), (34.0, 0.7), (8.0, 1.0)] {
                    brush.SetOpacity(alpha * intensity);
                    gfx.dc.DrawLine(a, b, brush, width, &d.edge_caps[caps]);
                }
            }
        }
        if reveal < 1.0 {
            // Bright "comet head" at the front while the glow travels.
            let head = (1.0 - reveal).powf(0.6) * intensity;
            for f in fronts {
                let c = th.glow_at(self.perimeter_u(f) + phase);
                unsafe {
                    gfx.dc.FillEllipse(
                        &D2D1_ELLIPSE {
                            point: f,
                            radiusX: 44.0,
                            radiusY: 44.0,
                        },
                        gfx.solid(with_alpha(mix(c, rgba(0xFFFFFF, 1.0), 0.4), head)),
                    );
                }
            }
        }
    }

    /// Crisp rim on top of the soft glow: a defined light source at the bezel.
    fn draw_edge_rim(&self, gfx: &Gfx, d: &Deferred, now: f64, intensity: f32, phase: f32) {
        let (segs, _, _) = self.edge_segments(now);
        for (a, b, ua, ub, caps) in segs {
            if dist(a, b) < 0.5 {
                continue;
            }
            let brush = self.edge_brush(d, a, b, ua, ub, phase);
            unsafe {
                brush.SetOpacity(0.9 * intensity);
                gfx.dc.DrawLine(a, b, brush, 5.0, &d.edge_caps[caps]);
            }
        }
    }

    fn draw_selection_frame(&self, dc: &DrawCx, d: &mut Deferred, r: Rect, now: f64) -> Result<()> {
        let (gfx, th, s) = (dc.gfx, dc.theme, dc.scale);
        let k = ease_out_cubic(progress(now, self.t_sel, 0.25));
        let ctx = &gfx.dc;
        let (rad, len) = bracket_dims(r);
        let key = ((rad * s).round() as i32, (len * s).round() as i32);
        if d.brackets.as_ref().is_none_or(|b| b.key != key) {
            d.brackets = Some(BracketSprite::new(gfx, th, &d.round, s * 96.0, key)?);
        }
        unsafe {
            // One-shot light sweep across the selection: "I'm looking at this".
            let sp = progress(now, self.t_sel + 0.12, 0.75);
            if sp > 0.0
                && sp < 1.0
                && let Some(sweep) = &d.sweep
            {
                let w = r.width();
                let x = lerp(r.left - w * 0.4, r.right + w * 0.4, ease_in_out_cubic(sp));
                let band = (w * 0.35).max(60.0);
                sweep.SetStartPoint(v2(x - band, r.top));
                sweep.SetEndPoint(v2(x + band, r.bottom));
                sweep.SetOpacity(0.22 * (sp * std::f32::consts::PI).sin());
                ctx.FillRoundedRectangle(&rrect(r, SEL_RADIUS), sweep);
            }
            ctx.DrawRoundedRectangle(
                &rrect(r, SEL_RADIUS),
                gfx.solid(rgba(0xFFFFFF, 0.38 * k)),
                1.25,
                None,
            );
        }
        if let Some(b) = &d.brackets {
            b.draw(gfx, r, s, k);
        }
        Ok(())
    }

    fn draw_flame(&self, gfx: &Gfx, d: &Deferred, c: Vector2, r: f32, opacity: f32) {
        if let Some(f) = &d.flame {
            f.draw(gfx, c, r, opacity, 0.0, 0.0);
        }
    }

    fn hint_show(&self, now: f64) -> f32 {
        let t0 = self.t_open.unwrap_or(now);
        FLUENT_DECELERATE.eval(progress(now, t0 + 0.35, 0.45))
    }

    /// Where the button of the hint goes this frame; empty without one.
    fn layout_hint_button(&mut self, cx: &Cx) {
        let label_w = self
            .d
            .as_ref()
            .and_then(|d| d.hint.as_ref())
            .map(|(l, _)| l.width);
        let r = match (label_w, self.off_hint.is_some()) {
            (Some(label_w), true) => {
                let bw = self
                    .btn_runtime
                    .preferred_size(cx.gfx, cx.fonts)
                    .map_or(0.0, |s| s.0);
                let r = hint_rect(self.w, label_w, Some(bw), self.hint_show(cx.now));
                rect(
                    r.right - BAR_PAD - bw,
                    r.top + BAR_PAD,
                    r.right - BAR_PAD,
                    r.bottom - BAR_PAD,
                )
            }
            _ => rect(0.0, 0.0, 0.0, 0.0),
        };
        self.btn_runtime.set_rect(r);
    }

    fn draw_hint(&mut self, dc: &DrawCx, d: &Deferred, now: f64) -> Result<()> {
        let show = self.hint_show(now);
        // A module that is off stays said, and its button within reach.
        let hide = match (&self.off_hint, self.t_hint_hide) {
            (None, Some(t)) => ease_out_cubic(progress(now, t, 0.2)),
            _ => 0.0,
        };
        let a = show * (1.0 - hide);
        let (Some(acrylic), Some((hint, hint_shadow))) = (&d.acrylic, &d.hint) else {
            return Ok(());
        };
        if a <= 0.001 {
            return Ok(());
        }
        let gfx = dc.gfx;
        let button_w = self
            .off_hint
            .as_ref()
            .map(|_| self.btn_runtime.bounds().width());
        let r = hint_rect(self.w, hint.width, button_w, show);
        let hh = r.height();
        hint_shadow.draw(gfx, r, 4.0, a);
        acrylic.begin(gfx, dc.theme, r, hh / 2.0, a)?;
        self.draw_flame(gfx, d, v2(r.left + 24.0, r.top + hh / 2.0), 8.0, 1.0);
        unsafe {
            gfx.dc.DrawTextLayout(
                v2(r.left + 40.0, r.top + (hh - hint.height) / 2.0),
                &hint.layout,
                gfx.solid(dc.theme.c.text_primary),
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
        if self.off_hint.is_some() {
            self.btn_runtime.draw(dc)?;
        }
        acrylic.end(gfx, dc.theme, r, hh / 2.0, a);
        Ok(())
    }

    fn draw_close_top(&mut self, dc: &DrawCx, d: &Deferred, now: f64) -> Result<()> {
        let t0 = self.t_open.unwrap_or(now);
        let a = FLUENT_DECELERATE.eval(progress(now, t0 + 0.45, 0.4));
        let Some(acrylic) = &d.acrylic else {
            return Ok(());
        };
        if a <= 0.001 {
            return Ok(());
        }
        let r = self.close_top_rect();
        let gfx = dc.gfx;
        acrylic.begin(gfx, dc.theme, r, 20.0, a)?;
        self.btn_close_top.draw(dc)?;
        acrylic.end(gfx, dc.theme, r, 20.0, a);
        Ok(())
    }

    fn draw_bar(&mut self, dc: &DrawCx, d: &mut Deferred, now: f64) -> Result<()> {
        if !self.bar_visible() || d.acrylic.is_none() {
            return Ok(());
        }
        let a = FLUENT_DECELERATE.eval(progress(now, self.t_sel + 0.12, 0.42));
        if a <= 0.001 {
            return Ok(());
        }
        let Some(bar) = self.bar_rect else {
            return Ok(());
        };
        let gfx = dc.gfx;
        let (bw, bh) = (bar.width(), bar.height());
        if d.bar_shadow
            .as_ref()
            .is_none_or(|(w, h, _)| (*w - bw).abs() > 0.5 || (*h - bh).abs() > 0.5)
        {
            d.bar_shadow = Some((
                bw,
                bh,
                gfx.make_shadow(bw, bh, bh / 2.0, 14.0, dc.theme.shadow, self.dpi)?,
            ));
        }
        let center = bar.center();
        let sc = 0.94 + 0.06 * a;
        let tf =
            Matrix3x2::scale_around(sc, sc, center) * Matrix3x2::translation(0.0, (1.0 - a) * 14.0);
        unsafe { gfx.dc.SetTransform(&tf) };
        if let Some((_, _, s)) = &d.bar_shadow {
            s.draw(gfx, bar, 6.0, a);
        }
        let Some(acrylic) = &d.acrylic else {
            return Ok(());
        };
        acrylic.begin(gfx, dc.theme, bar, bh / 2.0, a)?;
        let has_text = self.has_text();
        self.btn_search.draw(dc)?;
        if has_text {
            self.btn_copy.draw(dc)?;
        }
        self.btn_ask.draw(dc)?;
        self.btn_close.draw(dc)?;
        let ask = self.btn_ask.bounds();
        // Icon slot of the button: left padding (11) + half the 16 DIP icon box.
        self.draw_flame(gfx, d, v2(ask.left + 19.0, ask.center().y), 8.0, 1.0);
        acrylic.end(gfx, dc.theme, bar, bh / 2.0, a);
        unsafe { gfx.dc.SetTransform(&Matrix3x2::identity()) };
        Ok(())
    }

    fn draw_toast(&self, dc: &DrawCx, d: &mut Deferred, now: f64) -> Result<()> {
        let Some((msg, t)) = &self.toast else {
            return Ok(());
        };
        let age = now - t;
        if age > TOAST_SECONDS {
            return Ok(());
        }
        let gfx = dc.gfx;
        if d.toast.as_ref().is_none_or(|(m, ..)| m != msg) {
            let l = text::label(gfx, &dc.fonts.body, msg)?;
            let check = text::label(gfx, &dc.fonts.icon_small, icon::CHECK)?;
            let s = gfx.make_shadow(l.width + 56.0, 36.0, 18.0, 12.0, dc.theme.shadow, self.dpi)?;
            d.toast = Some((msg.clone(), l, check, s));
        }
        let Some((_, l, check, s)) = &d.toast else {
            return Ok(());
        };
        let a = FLUENT_DECELERATE.eval(progress(now, *t, 0.2))
            * (1.0 - smoothstep(TOAST_SECONDS as f32 - 0.3, TOAST_SECONDS as f32, age as f32));
        let (w, h) = (l.width + 56.0, 36.0);
        // Above the bar when there is one, otherwise near the bottom.
        let anchor_y = match (self.bar_visible(), self.bar_rect) {
            (true, Some(b)) if b.top > 60.0 => b.top - 12.0 - h,
            (true, Some(b)) => b.bottom + 12.0,
            _ => self.h - 96.0,
        };
        let x = (self
            .bar_rect
            .filter(|_| self.bar_visible())
            .map_or(self.w * 0.5, |b| b.center().x)
            - w * 0.5)
            .clamp(16.0, self.w - 16.0 - w);
        let y = anchor_y + (1.0 - a) * 8.0;
        let r = rect(x, y, x + w, y + h);
        let Some(acrylic) = &d.acrylic else {
            return Ok(());
        };
        s.draw(gfx, r, 4.0, a);
        acrylic.begin(gfx, dc.theme, r, h / 2.0, a)?;
        unsafe {
            gfx.dc.DrawTextLayout(
                v2(r.left + 18.0, r.top + (h - check.height) / 2.0),
                &check.layout,
                gfx.solid(dc.theme.c.accent_text),
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
            gfx.dc.DrawTextLayout(
                v2(r.left + 38.0, r.top + (h - l.height) / 2.0),
                &l.layout,
                gfx.solid(dc.theme.c.text_primary),
                D2D1_DRAW_TEXT_OPTIONS_NONE,
            );
        }
        acrylic.end(gfx, dc.theme, r, h / 2.0, a);
        Ok(())
    }
}

/// The hint at the top at `show` (0 to 1 of its entrance), for a text `label_w` wide and
/// the button after it, if there is one.
fn hint_rect(screen_w: f32, label_w: f32, button_w: Option<f32>, show: f32) -> Rect {
    let (w, h) = match button_w {
        Some(bw) => (40.0 + label_w + HINT_GAP + bw + BAR_PAD, OFF_HINT_H),
        None => (label_w + 56.0, HINT_H),
    };
    let x = (screen_w - w) / 2.0;
    let y = 22.0 - (1.0 - show) * 10.0;
    rect(x, y, x + w, y + h)
}

/// Corner radius and arm length of the selection brackets for `r`.
fn bracket_dims(r: Rect) -> (f32, f32) {
    let (w, h) = (r.width(), r.height());
    let rad = SEL_RADIUS.min(w / 2.0).min(h / 2.0);
    let len = (rad + 18.0).min(w * 0.4).min(h * 0.4).max(rad);
    (rad, len)
}

/// Corner point of `r` and the directions pointing along its two edges.
fn bracket_corner(r: Rect, corner: usize) -> (Vector2, f32, f32) {
    match corner {
        0 => (v2(r.left, r.top), 1.0, 1.0),
        1 => (v2(r.right, r.top), -1.0, 1.0),
        2 => (v2(r.right, r.bottom), -1.0, -1.0),
        _ => (v2(r.left, r.bottom), 1.0, -1.0),
    }
}

fn bracket_path(gfx: &Gfx, r: Rect, corner: usize) -> Result<ID2D1PathGeometry1> {
    let (rad, len) = bracket_dims(r);
    let (o, dx, dy) = bracket_corner(r, corner);
    bracket_geometry(gfx, o, dx, dy, rad, len)
}

fn bracket_geometry(
    gfx: &Gfx,
    o: Vector2,
    dx: f32,
    dy: f32,
    rad: f32,
    len: f32,
) -> Result<ID2D1PathGeometry1> {
    let sweep = if dx * dy > 0.0 {
        D2D1_SWEEP_DIRECTION_CLOCKWISE
    } else {
        D2D1_SWEEP_DIRECTION_COUNTER_CLOCKWISE
    };
    gfx.path(|s| unsafe {
        s.BeginFigure(v2(o.x, o.y + dy * len), D2D1_FIGURE_BEGIN_HOLLOW);
        s.AddLine(v2(o.x, o.y + dy * rad));
        s.AddArc(&D2D1_ARC_SEGMENT {
            point: v2(o.x + dx * rad, o.y),
            size: D2D_SIZE_F {
                width: rad,
                height: rad,
            },
            rotationAngle: 0.0,
            sweepDirection: sweep,
            arcSize: D2D1_ARC_SIZE_SMALL,
        });
        s.AddLine(v2(o.x + dx * len, o.y));
        s.EndFigure(D2D1_FIGURE_END_OPEN);
    })
}

impl Scene for Overlay<'_> {
    fn input(&mut self, e: &Input, cx: &mut Cx) {
        // Scripted runs ignore the real pointer, so a user's stray click
        // during a measurement cannot change it.
        if !self.script.is_empty() && e.is_pointer() {
            return;
        }
        self.handle(e, cx);
    }

    fn update(&mut self, cx: &mut Cx) {
        let now = cx.now;
        let t0 = *self.t_open.get_or_insert(now);
        self.take_ipc(now);
        if self.frames_drawn > 0 {
            self.submit_frame(cx.gfx);
            if self.shot.readback_pending() {
                cx.animate();
            }
        }
        self.feed_ocr(now);
        if !self.script.is_empty() {
            self.replay_script(cx);
        }
        for a in std::mem::take(&mut cx.out.actions) {
            if let Action::Clicked(id) = a {
                let act = [
                    (self.btn_search.id(), Act::Search),
                    (self.btn_copy.id(), Act::Copy),
                    (self.btn_ask.id(), Act::Ask),
                    (self.btn_close.id(), Act::Close),
                    (self.btn_close_top.id(), Act::Close),
                    (self.btn_runtime.id(), Act::OpenRuntime),
                ]
                .into_iter()
                .find(|(i, _)| *i == id)
                .map(|(_, a)| a);
                if let Some(act) = act {
                    self.act(act, now);
                }
            }
        }

        // Layout follows the selection (and the copy button appearing).
        self.bar_rect = None;
        // Needs the buttons measured, the last stage of `prepare_step`.
        if self.d.as_ref().is_some_and(Deferred::complete)
            && self.bar_visible()
            && let Some((bar, btns)) = self.layout_bar(cx)
        {
            self.bar_rect = Some(bar);
            for (act, r) in btns {
                match act {
                    Act::Search => self.btn_search.set_rect(r),
                    Act::Copy => self.btn_copy.set_rect(r),
                    Act::Ask => self.btn_ask.set_rect(r),
                    Act::Close => self.btn_close.set_rect(r),
                    Act::OpenRuntime => {}
                }
            }
        }
        if !self.bar_visible() || !self.has_text() {
            self.btn_copy.set_rect(rect(0.0, 0.0, 0.0, 0.0));
        }
        if !self.can_ask {
            self.btn_ask.set_rect(rect(0.0, 0.0, 0.0, 0.0));
        }
        if !self.bar_visible() {
            for b in [&mut self.btn_search, &mut self.btn_ask, &mut self.btn_close] {
                b.set_rect(rect(0.0, 0.0, 0.0, 0.0));
            }
        }
        let close_top = self.close_top_rect();
        self.btn_close_top.set_rect(close_top);
        self.layout_hint_button(cx);
        for b in [
            &mut self.btn_search,
            &mut self.btn_copy,
            &mut self.btn_ask,
            &mut self.btn_close,
            &mut self.btn_close_top,
            &mut self.btn_runtime,
        ] {
            b.update(cx);
        }
        if self.closing.is_none() {
            let (router, mut ws) = self.widgets();
            router.update_tooltip(&mut ws, cx);
        }

        // Keep frames coming only while something moves.
        let moving = now - t0 < 1.5
            || !matches!(self.gesture, Gesture::None)
            || now - self.t_stroke_end < 0.45
            || now - self.t_sel < 0.9
            || self.t_boxes.is_some_and(|t| now - t < 1.0)
            || self.closing.is_some()
            || !self.d.as_ref().is_some_and(Deferred::complete);
        if moving {
            cx.animate();
        }
        if let Some((_, t)) = &self.toast
            && now - t < TOAST_SECONDS
        {
            cx.animate();
        }
        if let Some(t) = self.closing
            && now - t >= CLOSE_SECONDS
        {
            cx.close();
        }
    }

    fn draw(&mut self, dc: &mut DrawCx) -> Result<()> {
        let r = self.draw_scene(dc);
        self.frames_drawn += 1;
        r
    }

    fn resized(&mut self, w: f32, h: f32, _cx: &mut Cx) {
        if w > 0.0 && h > 0.0 && ((w - self.w).abs() > 0.5 || (h - self.h).abs() > 0.5) {
            self.w = w;
            self.h = h;
            self.kx = self.shot.width as f32 / w;
            self.ky = self.shot.height as f32 / h;
            // Layers are sized for the old window.
            self.d = None;
        }
    }

    fn presence(&self, now: f64) -> Presence {
        match self.closing {
            Some(t) => Presence {
                opacity: 1.0 - ease_out_cubic(progress(now, t, CLOSE_SECONDS)),
                ..Presence::VISIBLE
            },
            None => Presence::VISIBLE,
        }
    }

    fn close_requested(&mut self, cx: &mut Cx) {
        self.start_close(cx.now, None);
    }

    fn focus_state(&self) -> (Option<WidgetId>, bool) {
        (self.router.focus, self.router.focus_visible)
    }
}

/// Stroke widths of a selection bracket: dark under-stroke and the bracket.
const BRACKET_UNDER_W: f32 = 7.5;
const BRACKET_W: f32 = 4.0;

/// One selection bracket (top-left orientation), rendered once and drawn
/// mirrored into all four corners. As geometry the brackets were eight arc
/// strokes per frame on the full-screen target; together with the lasso
/// retracting at the same moment that crossed the Adreno budget (see module
/// docs) whenever a region appeared.
struct BracketSprite {
    /// Corner radius and arm length in device pixels.
    key: (i32, i32),
    bmp: ID2D1Bitmap1,
    /// Distance of the corner point from the bitmap's top-left edge (px).
    origin_px: f32,
    size_px: u32,
}

impl BracketSprite {
    /// Renders through the device context, so it runs inside a frame.
    fn new(
        gfx: &Gfx,
        th: &Theme,
        round: &ID2D1StrokeStyle,
        dpi: f32,
        key: (i32, i32),
    ) -> Result<Self> {
        let s = dpi / 96.0;
        let (rad, len) = (key.0 as f32 / s, key.1 as f32 / s);
        let origin_px = (BRACKET_UNDER_W / 2.0 * s).ceil() + 1.0;
        let size_px = (origin_px * 2.0 + key.1 as f32).ceil() as u32;
        let bmp = gfx.create_target_bitmap(size_px, size_px, dpi)?;
        let under = if th.mode == Mode::Light { 0.32 } else { 0.18 };
        let o = origin_px / s;
        let path = bracket_geometry(gfx, v2(o, o), 1.0, 1.0, rad, len)?;
        unsafe {
            let dc = &gfx.dc;
            let old_target = dc.GetTarget().ok();
            let (mut ox, mut oy) = (0.0, 0.0);
            dc.GetDpi(&mut ox, &mut oy);
            let old_tf = get_transform(dc);
            dc.SetTarget(&bmp);
            dc.SetDpi(dpi, dpi);
            dc.SetTransform(&Matrix3x2::identity());
            dc.Clear(Some(&rgba(0, 0.0)));
            // Dark under-stroke keeps the white brackets readable on white content.
            dc.DrawGeometry(
                &path,
                gfx.solid(rgba(0x000000, under)),
                BRACKET_UNDER_W,
                round,
            );
            dc.DrawGeometry(
                &path,
                gfx.solid(th.overlay.selection_frame),
                BRACKET_W,
                round,
            );
            if let Some(t) = &old_target {
                dc.SetTarget(t);
            }
            dc.SetDpi(ox, oy);
            dc.SetTransform(&old_tf);
        }
        Ok(Self {
            key,
            bmp,
            origin_px,
            size_px,
        })
    }

    /// Draws the four brackets of `r`, whose corners must lie on device
    /// pixels: then the mirrored copies map pixel to pixel and stay as crisp
    /// as the strokes they replace.
    fn draw(&self, gfx: &Gfx, r: Rect, scale: f32, opacity: f32) {
        let (a, b) = (
            -self.origin_px / scale,
            (self.size_px as f32 - self.origin_px) / scale,
        );
        unsafe {
            let old = get_transform(&gfx.dc);
            for c in 0..4 {
                let (o, dx, dy) = bracket_corner(r, c);
                gfx.dc.SetTransform(
                    &(Matrix3x2::scale(dx, dy) * Matrix3x2::translation(o.x, o.y) * old),
                );
                gfx.dc.DrawBitmap(
                    &self.bmp,
                    Some(&rect(a, a, b, b)),
                    opacity,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    None,
                    None,
                );
            }
            gfx.dc.SetTransform(&old);
        }
    }
}

/// Unblurred low-resolution layer for things that are many shapes but need
/// no crisp edges (text hints, very large highlights). Sized below the
/// Adreno threshold, see [`INK_MAX_PIXELS`].
struct InkLayer {
    bmp: ID2D1Bitmap1,
    dpi: f32,
    saved: Option<(Option<ID2D1Image>, (f32, f32), Matrix3x2)>,
}

impl InkLayer {
    fn new(gfx: &Gfx, px_w: u32, px_h: u32, dpi: f32, factor: f32) -> Result<Self> {
        let w = (px_w as f32 * factor).ceil() as u32;
        let h = (px_h as f32 * factor).ceil() as u32;
        let dpi = dpi * factor;
        Ok(Self {
            bmp: gfx.create_target_bitmap(w, h, dpi)?,
            dpi,
            saved: None,
        })
    }

    fn begin(&mut self, gfx: &Gfx) -> Result<()> {
        unsafe {
            let dc = &gfx.dc;
            let (mut x, mut y) = (0.0, 0.0);
            dc.GetDpi(&mut x, &mut y);
            self.saved = Some((dc.GetTarget().ok(), (x, y), get_transform(dc)));
            dc.SetTarget(&self.bmp);
            dc.SetDpi(self.dpi, self.dpi);
            dc.SetTransform(&Matrix3x2::identity());
            dc.Clear(Some(&rgba(0, 0.0)));
        }
        Ok(())
    }

    fn end(&mut self, gfx: &Gfx) {
        if let Some((target, (x, y), tf)) = self.saved.take() {
            unsafe {
                if let Some(t) = target {
                    gfx.dc.SetTarget(&t);
                }
                gfx.dc.SetDpi(x, y);
                gfx.dc.SetTransform(&tf);
            }
        }
    }

    fn composite(&self, gfx: &Gfx, dest: Rect) {
        unsafe {
            gfx.dc.DrawBitmap(
                &self.bmp,
                Some(&dest),
                1.0,
                D2D1_INTERPOLATION_MODE_LINEAR,
                None,
                None,
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_hint_makes_room_for_its_button() {
        let plain = hint_rect(1280.0, 200.0, None, 1.0);
        let with = hint_rect(1280.0, 200.0, Some(90.0), 1.0);
        assert_eq!((plain.height(), with.height()), (HINT_H, OFF_HINT_H));
        // Centred, and the 32 DIP button fits inside with the bar's padding.
        assert_eq!(with.left + with.right, 1280.0);
        assert_eq!(with.height() - 2.0 * BAR_PAD, 32.0);
        assert!(with.width() >= 40.0 + 200.0 + HINT_GAP + 90.0 + BAR_PAD);
        // It slides in from above.
        assert!(hint_rect(1280.0, 200.0, Some(90.0), 0.0).top < with.top);
    }
}
