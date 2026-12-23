//! Widget foundation: input events in DIPs, per-frame contexts, the
//! [`Widget`] trait and a [`Router`] for pointer capture, hover and Tab focus.
//!
//! There is deliberately no widget tree. A scene owns its widgets as plain
//! fields (so it can call `text_field.text()` without downcasting) and hands
//! the router a slice of them in Tab order when it dispatches input.
//!
//! The router also decides when tooltips show: a scene that wants them calls
//! [`Router::update_tooltip`] once per frame with the same slice.

use std::sync::atomic::{AtomicU32, Ordering};

use windows::Win32::UI::Input::KeyboardAndMouse::{
    VK_CONTROL, VK_LCONTROL, VK_LMENU, VK_LSHIFT, VK_LWIN, VK_MENU, VK_RCONTROL, VK_RMENU,
    VK_RSHIFT, VK_RWIN, VK_SHIFT, VK_TAB,
};
use windows::core::Result;
use windows_numerics::Vector2;

use crate::gfx::{Gfx, Rect, RectExt, inflate, v2};
use crate::text::Fonts;
use crate::theme::Theme;
use crate::tooltip::{Source, Tooltip, TooltipState};
pub use crate::window::{Cursor, Mods, PointerButton};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WidgetId(pub u32);

impl WidgetId {
    /// A process-unique id.
    pub fn next() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(1);
        Self(NEXT.fetch_add(1, Ordering::Relaxed))
    }
}

/// Input in DIPs, relative to the window's client area.
#[derive(Clone, Debug, PartialEq)]
pub enum Input {
    /// `clicks` counts rapid clicks at the same spot (2 = double click).
    PointerDown {
        pos: Vector2,
        button: PointerButton,
        clicks: u32,
        mods: Mods,
        pen: bool,
    },
    PointerMove {
        pos: Vector2,
        down: bool,
        mods: Mods,
    },
    PointerUp {
        pos: Vector2,
        mods: Mods,
    },
    PointerLeave,
    /// Scroll distance in DIPs (positive `dy` scrolls down). `precise` marks
    /// touchpad-style small steps that should be applied without smoothing.
    Wheel {
        pos: Vector2,
        dx: f32,
        dy: f32,
        precise: bool,
    },
    KeyDown {
        key: u16,
        repeat: bool,
        mods: Mods,
    },
    KeyUp {
        key: u16,
    },
    Char(char),
    ImeStart,
    ImeComposition {
        text: String,
        cursor: usize,
    },
    ImeCommit(String),
    ImeEnd,
    /// The window gained or lost keyboard focus.
    WindowFocus(bool),
}

impl Input {
    pub fn pos(&self) -> Option<Vector2> {
        match self {
            Input::PointerDown { pos, .. }
            | Input::PointerMove { pos, .. }
            | Input::PointerUp { pos, .. }
            | Input::Wheel { pos, .. } => Some(*pos),
            _ => None,
        }
    }

    /// The same event with its position shifted (for scrolled content).
    pub fn translated(&self, dx: f32, dy: f32) -> Input {
        let mut e = self.clone();
        match &mut e {
            Input::PointerDown { pos, .. }
            | Input::PointerMove { pos, .. }
            | Input::PointerUp { pos, .. }
            | Input::Wheel { pos, .. } => {
                pos.x += dx;
                pos.y += dy;
            }
            _ => {}
        }
        e
    }

    pub fn is_pointer(&self) -> bool {
        matches!(
            self,
            Input::PointerDown { .. }
                | Input::PointerMove { .. }
                | Input::PointerUp { .. }
                | Input::PointerLeave
                | Input::Wheel { .. }
        )
    }
}

/// Something a widget reports to its scene.
#[derive(Clone, Debug, PartialEq)]
pub enum Action {
    Clicked(WidgetId),
    Submitted(WidgetId, String),
    TextChanged(WidgetId),
    /// A link was opened in the browser.
    LinkOpened(String),
    /// Text went to the clipboard.
    Copied(WidgetId),
}

/// What widgets ask of the host during input handling and updates.
#[derive(Debug, Default)]
pub struct CxOut {
    pub redraw: bool,
    /// Someone needs the next frame (running animation).
    pub animating: bool,
    /// Earliest timed wake-up, e.g. the next caret blink.
    pub wake_at: Option<f64>,
    pub cursor: Cursor,
    pub actions: Vec<Action>,
    /// Caret rectangle in DIPs, for placing IME candidate windows.
    pub ime_caret: Option<Rect>,
    pub focus_request: Option<WidgetId>,
    pub close: bool,
    /// New client size in DIPs; the host keeps the window's anchor point.
    pub window_size: Option<(f32, f32)>,
    /// The tooltip to show after this frame (see [`Router::update_tooltip`]).
    pub tooltip: Option<Tooltip>,
}

/// Context for input handling and per-frame updates.
pub struct Cx<'a> {
    pub gfx: &'a Gfx,
    pub theme: &'a Theme,
    pub fonts: &'a Fonts,
    /// Seconds on the animation clock.
    pub now: f64,
    /// Seconds since the previous update.
    pub dt: f32,
    /// Physical pixels per DIP.
    pub scale: f32,
    pub out: &'a mut CxOut,
}

impl Cx<'_> {
    pub fn redraw(&mut self) {
        self.out.redraw = true;
    }

    /// Request another frame after this one.
    pub fn animate(&mut self) {
        self.out.animating = true;
    }

    pub fn wake_at(&mut self, t: f64) {
        self.out.wake_at = Some(self.out.wake_at.map_or(t, |w| w.min(t)));
    }

    pub fn set_cursor(&mut self, c: Cursor) {
        self.out.cursor = c;
    }

    pub fn emit(&mut self, a: Action) {
        self.out.actions.push(a);
        self.out.redraw = true;
    }

    pub fn set_ime_caret(&mut self, r: Rect) {
        self.out.ime_caret = Some(r);
    }

    pub fn request_focus(&mut self, id: WidgetId) {
        self.out.focus_request = Some(id);
    }

    /// Ask the host to destroy the window and end the run loop.
    pub fn close(&mut self) {
        self.out.close = true;
    }

    /// Ask the host for a new client size (DIPs), e.g. a growing pill.
    pub fn request_size(&mut self, w: f32, h: f32) {
        self.out.window_size = Some((w, h));
    }
}

/// Context for drawing.
pub struct DrawCx<'a> {
    pub gfx: &'a Gfx,
    pub theme: &'a Theme,
    pub fonts: &'a Fonts,
    pub now: f64,
    pub scale: f32,
    pub focus: Option<WidgetId>,
    /// Focus rectangles only show after keyboard navigation (Fluent rule).
    pub focus_visible: bool,
    /// Visible part of the window in the current coordinate space; widgets
    /// may skip drawing what lies outside (scrolled content).
    pub viewport: Rect,
}

impl DrawCx<'_> {
    pub fn has_focus(&self, id: WidgetId) -> bool {
        self.focus == Some(id)
    }

    pub fn show_focus_ring(&self, id: WidgetId) -> bool {
        self.focus_visible && self.has_focus(id)
    }

    /// Fluent focus visual: 2 DIP outer stroke + 1 DIP inner stroke around `r`.
    pub fn focus_ring(&self, r: Rect, radius: f32) {
        let c = &self.theme.c;
        let outer = inflate(r, 3.0);
        self.gfx
            .stroke_rrect(outer, radius + 3.0, c.focus_outer, 2.0);
        self.gfx
            .stroke_rrect(inflate(r, 1.0), radius + 1.0, c.focus_inner, 1.0);
    }
}

pub trait Widget {
    fn id(&self) -> WidgetId;
    fn bounds(&self) -> Rect;
    fn focusable(&self) -> bool {
        false
    }
    fn hit_test(&self, p: Vector2) -> bool {
        self.bounds().contains(p)
    }
    /// Returns true when the event was consumed.
    fn input(&mut self, e: &Input, cx: &mut Cx) -> bool;
    fn focus_changed(&mut self, _focused: bool, _cx: &mut Cx) {}
    /// Short help shown when the pointer rests on the widget or keyboard
    /// focus reaches it. Icon-only controls need one: it is their name.
    fn tooltip(&self) -> Option<&str> {
        None
    }
    /// Once per frame before drawing; advance animations here and call
    /// `cx.animate()` while something still moves.
    fn update(&mut self, _cx: &mut Cx) {}
    fn draw(&mut self, dc: &DrawCx) -> Result<()>;
}

/// Pointer capture, hover tracking, keyboard focus and tooltips for a set
/// of widgets.
#[derive(Debug, Default)]
pub struct Router {
    pub focus: Option<WidgetId>,
    pub focus_visible: bool,
    hover: Option<WidgetId>,
    capture: Option<WidgetId>,
    tips: TooltipState,
}

fn find(widgets: &mut [&mut dyn Widget], id: WidgetId) -> Option<usize> {
    widgets.iter().position(|w| w.id() == id)
}

fn topmost(widgets: &mut [&mut dyn Widget], p: Vector2) -> Option<usize> {
    // Later widgets are drawn on top, so they win the hit test.
    widgets.iter().rposition(|w| w.hit_test(p))
}

/// `id` if that widget has a tooltip to show.
fn with_tip(widgets: &mut [&mut dyn Widget], id: Option<WidgetId>) -> Option<WidgetId> {
    id.filter(|id| {
        find(widgets, *id).is_some_and(|i| widgets[i].tooltip().is_some_and(|t| !t.is_empty()))
    })
}

/// Shift, Ctrl, Alt and Windows on their own do not close a tooltip (they
/// start shortcuts such as Shift+Tab).
fn is_modifier(key: u16) -> bool {
    [
        VK_SHIFT,
        VK_CONTROL,
        VK_MENU,
        VK_LSHIFT,
        VK_RSHIFT,
        VK_LCONTROL,
        VK_RCONTROL,
        VK_LMENU,
        VK_RMENU,
        VK_LWIN,
        VK_RWIN,
    ]
    .iter()
    .any(|k| k.0 == key)
}

impl Router {
    /// Dispatches `e` to the right widget. Returns true if a widget consumed it.
    pub fn dispatch(&mut self, e: &Input, widgets: &mut [&mut dyn Widget], cx: &mut Cx) -> bool {
        let focus_before = self.focus;
        let consumed = match e {
            Input::PointerDown { pos, .. } => {
                self.tips.dismiss();
                self.focus_visible = false;
                let target = topmost(widgets, *pos);
                self.capture = target.map(|i| widgets[i].id());
                if let Some(i) = target {
                    if widgets[i].focusable() {
                        let id = widgets[i].id();
                        self.set_focus(Some(id), widgets, cx);
                    }
                    widgets[i].input(e, cx)
                } else {
                    false
                }
            }
            Input::PointerMove { pos, .. } => {
                let under = topmost(widgets, *pos).map(|i| widgets[i].id());
                if under != self.hover {
                    if let Some(i) = self.hover.and_then(|h| find(widgets, h)) {
                        widgets[i].input(&Input::PointerLeave, cx);
                    }
                    self.hover = under;
                    // While dragging, the pointer passes over controls without meaning them.
                    if self.capture.is_none() {
                        let tip = with_tip(widgets, under);
                        self.tips.retarget(tip, Source::Pointer, cx.now);
                    }
                }
                match self.capture.or(under).and_then(|id| find(widgets, id)) {
                    Some(i) => widgets[i].input(e, cx),
                    None => false,
                }
            }
            Input::PointerUp { pos, .. } => {
                let target = self
                    .capture
                    .take()
                    .or_else(|| topmost(widgets, *pos).map(|i| widgets[i].id()));
                let r = match target.and_then(|id| find(widgets, id)) {
                    Some(i) => widgets[i].input(e, cx),
                    None => false,
                };
                // The pointer may have been released over a different widget.
                let under = topmost(widgets, *pos).map(|i| widgets[i].id());
                if under != target
                    && let Some(i) = target.and_then(|id| find(widgets, id))
                {
                    widgets[i].input(&Input::PointerLeave, cx);
                }
                self.hover = under;
                r
            }
            Input::PointerLeave => {
                if self.capture.is_some() {
                    return false;
                }
                self.tips.leave(Source::Pointer, cx.now);
                match self.hover.take().and_then(|h| find(widgets, h)) {
                    Some(i) => widgets[i].input(e, cx),
                    None => false,
                }
            }
            Input::Wheel { pos, .. } => {
                self.tips.dismiss();
                // Bubble from the topmost widget downwards until one scrolls.
                let mut consumed = false;
                for i in (0..widgets.len()).rev() {
                    if widgets[i].hit_test(*pos) && widgets[i].input(e, cx) {
                        consumed = true;
                        break;
                    }
                }
                consumed
            }
            Input::KeyDown { key, mods, .. } => {
                let to_focus = match self.focus.and_then(|f| find(widgets, f)) {
                    Some(i) => widgets[i].input(e, cx),
                    None => false,
                };
                if !to_focus && *key == VK_TAB.0 && !mods.ctrl && !mods.alt {
                    self.focus_visible = true;
                    self.move_focus(widgets, cx, mods.shift);
                    cx.redraw();
                    true
                } else {
                    if !to_focus && self.focus.is_some() {
                        // Arrow/Enter on a focused control after a click: show focus from now on.
                        self.focus_visible |= matches!(*key, 0x25..=0x28);
                    }
                    to_focus
                }
            }
            Input::WindowFocus(f) => {
                if let Some(i) = self.focus.and_then(|id| find(widgets, id)) {
                    widgets[i].focus_changed(*f, cx);
                }
                if !*f {
                    self.tips.leave(Source::Pointer, cx.now);
                    self.tips.leave(Source::Focus, cx.now);
                }
                false
            }
            _ => match self.focus.and_then(|f| find(widgets, f)) {
                Some(i) => widgets[i].input(e, cx),
                None => false,
            },
        };
        if let Some(id) = cx.out.focus_request.take() {
            self.set_focus(Some(id), widgets, cx);
        }
        // Typing closes a tooltip; Tab already moved it to the new focus.
        match e {
            Input::KeyDown { key, .. } if self.focus == focus_before && !is_modifier(*key) => {
                self.tips.dismiss()
            }
            Input::Char(_)
            | Input::ImeStart
            | Input::ImeComposition { .. }
            | Input::ImeCommit(_) => self.tips.dismiss(),
            _ => {}
        }
        consumed
    }

    /// Publishes the tooltip to show in `cx.out.tooltip` and schedules the
    /// frame at which that changes. Call once per frame, after input and
    /// layout, with the widgets that [`Self::dispatch`] gets.
    pub fn update_tooltip(&mut self, widgets: &mut [&mut dyn Widget], cx: &mut Cx) {
        let (shown, next) = if self.capture.is_some() {
            (None, None)
        } else {
            self.tips.poll(cx.now)
        };
        if let Some(t) = next {
            cx.wake_at(t);
        }
        cx.out.tooltip = shown.and_then(|id| find(widgets, id)).and_then(|i| {
            let w = &widgets[i];
            let text = w.tooltip().filter(|t| !t.is_empty())?;
            let anchor = w.bounds();
            (!anchor.is_empty()).then(|| Tooltip {
                id: w.id(),
                text: text.to_string(),
                anchor,
            })
        });
    }

    pub fn set_focus(
        &mut self,
        id: Option<WidgetId>,
        widgets: &mut [&mut dyn Widget],
        cx: &mut Cx,
    ) {
        if id == self.focus {
            return;
        }
        if let Some(i) = self.focus.and_then(|f| find(widgets, f)) {
            widgets[i].focus_changed(false, cx);
        }
        self.focus = id;
        if let Some(i) = id.and_then(|f| find(widgets, f)) {
            widgets[i].focus_changed(true, cx);
        }
        // Keyboard users get the tooltip of what they move to, like hovering.
        if self.focus_visible {
            let tip = with_tip(widgets, id);
            self.tips.retarget(tip, Source::Focus, cx.now);
        } else {
            self.tips.leave(Source::Focus, cx.now);
        }
        cx.redraw();
    }

    /// Tab / Shift+Tab: next focusable widget in slice order, wrapping around.
    pub fn move_focus(&mut self, widgets: &mut [&mut dyn Widget], cx: &mut Cx, backwards: bool) {
        let n = widgets.len();
        if n == 0 {
            return;
        }
        let start = self.focus.and_then(|f| find(widgets, f));
        for k in 1..=n {
            let i = match (start, backwards) {
                (Some(s), false) => (s + k) % n,
                (Some(s), true) => (s + n - k) % n,
                (None, false) => k - 1,
                (None, true) => n - k,
            };
            if widgets[i].focusable() {
                let id = widgets[i].id();
                self.set_focus(Some(id), widgets, cx);
                return;
            }
        }
    }
}

/// Fluent's standard check: point inside a rounded hit area with a small
/// tolerance for touch and pen.
pub fn hit_slop(r: Rect, p: Vector2, slop: f32) -> bool {
    inflate(r, slop).contains(p)
}

/// Origin of a rect, for layout code.
pub fn origin(r: Rect) -> Vector2 {
    v2(r.left, r.top)
}
