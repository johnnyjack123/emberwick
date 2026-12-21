//! Vertical scroll container with Fluent's overlay scrollbar.

use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::core::Result;
use windows_numerics::Vector2;

use crate::anim::{Follower, Spring};
use crate::gfx::{Rect, RectExt, rect, snap, v2};
use crate::theme::{fade, mix, with_alpha};
use crate::widget::{Cx, DrawCx, Input, PointerButton, Widget, WidgetId};

/// Content that can live inside a [`ScrollView`].
pub trait ScrollContent: Widget {
    /// Lays out for `width` (DIPs) and returns the content height.
    fn measure(&mut self, width: f32, cx: &mut Cx) -> f32;
    /// Window position of the content's top-left corner; moves while scrolling.
    fn set_origin(&mut self, origin: Vector2);
}

/// Width of the zone at the right edge where the scrollbar expands.
const BAR_ZONE: f32 = 14.0;
const BAR_PAD: f32 = 3.0;
/// Wheel notches animate with this spring frequency (rad/s): ~200 ms to settle.
const OMEGA: f32 = 26.0;

pub struct ScrollView<T: ScrollContent> {
    id: WidgetId,
    rect: Rect,
    pub content: T,
    content_h: f32,
    offset: Spring,
    target: f32,
    follow_tail: bool,
    stuck: bool,
    hovered: bool,
    near_bar: bool,
    bar_vis: Follower,
    bar_expand: Follower,
    last_scroll: f64,
    drag: Option<(f32, f32)>,
    content_captured: bool,
    last_pointer: Option<Vector2>,
    scale: f32,
}

impl<T: ScrollContent> ScrollView<T> {
    pub fn new(content: T) -> Self {
        Self {
            id: WidgetId::next(),
            rect: rect(0.0, 0.0, 0.0, 0.0),
            content,
            content_h: 0.0,
            offset: Spring::default(),
            target: 0.0,
            follow_tail: false,
            stuck: false,
            hovered: false,
            near_bar: false,
            bar_vis: Follower::default(),
            bar_expand: Follower::default(),
            last_scroll: f64::NEG_INFINITY,
            drag: None,
            content_captured: false,
            last_pointer: None,
            scale: 1.0,
        }
    }

    /// Keep the end in view while content grows (streamed answers), until
    /// the user scrolls up; scrolling back to the end re-engages it.
    pub fn with_follow_tail(mut self, on: bool) -> Self {
        self.follow_tail = on;
        self.stuck = on;
        self
    }

    pub fn set_rect(&mut self, r: Rect) {
        self.rect = r;
    }

    pub fn offset(&self) -> f32 {
        self.offset.value
    }

    pub fn content_height(&self) -> f32 {
        self.content_h
    }

    fn max_offset(&self) -> f32 {
        (self.content_h - self.rect.height()).max(0.0)
    }

    pub fn is_at_end(&self) -> bool {
        self.target >= self.max_offset() - 0.5
    }

    pub fn scroll_to_end(&mut self) {
        self.target = self.max_offset();
        self.stuck = self.follow_tail;
    }

    pub fn scroll_to(&mut self, y: f32, animate: bool) {
        self.target = y.clamp(0.0, self.max_offset());
        if !animate {
            self.offset.snap(self.target);
        }
        self.stuck = self.follow_tail && self.is_at_end();
    }

    fn scroll_by(&mut self, dy: f32, now: f64, precise: bool) {
        let max = self.max_offset();
        self.target = (self.target + dy).clamp(0.0, max);
        if precise {
            // Touchpads already deliver smooth, small steps.
            self.offset.snap(self.target);
        }
        self.last_scroll = now;
        if dy < 0.0 {
            self.stuck = false;
        } else if self.follow_tail && self.is_at_end() {
            self.stuck = true;
        }
    }

    /// (track rect, thumb rect) in window DIPs.
    fn bar_geometry(&self) -> (Rect, Rect) {
        let r = self.rect;
        let track = rect(
            r.right - BAR_ZONE,
            r.top + BAR_PAD,
            r.right,
            r.bottom - BAR_PAD,
        );
        let th = track.height();
        let thumb_h = (th * r.height() / self.content_h.max(1.0)).clamp(24.0_f32.min(th), th);
        let max = self.max_offset();
        let t = if max > 0.0 {
            self.offset.value / max
        } else {
            0.0
        };
        let y = track.top + (th - thumb_h) * t.clamp(0.0, 1.0);
        (track, rect(track.left, y, track.right, y + thumb_h))
    }

    fn update_origin(&mut self) {
        let y = snap(self.rect.top - self.offset.value, self.scale);
        self.content.set_origin(v2(self.rect.left, y));
    }

    fn sub_dc<'a>(&self, dc: &DrawCx<'a>) -> DrawCx<'a> {
        DrawCx {
            gfx: dc.gfx,
            theme: dc.theme,
            fonts: dc.fonts,
            now: dc.now,
            scale: dc.scale,
            focus: dc.focus,
            focus_visible: dc.focus_visible,
            viewport: self.rect,
        }
    }
}

impl<T: ScrollContent> Widget for ScrollView<T> {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn bounds(&self) -> Rect {
        self.rect
    }

    fn focusable(&self) -> bool {
        self.content.focusable()
    }

    fn input(&mut self, e: &Input, cx: &mut Cx) -> bool {
        let overflow = self.max_offset() > 0.0;
        match e {
            Input::PointerDown {
                pos,
                button: PointerButton::Primary,
                ..
            } if overflow && pos.x >= self.rect.right - BAR_ZONE && self.rect.contains(*pos) => {
                let (_, thumb) = self.bar_geometry();
                if pos.y >= thumb.top && pos.y < thumb.bottom {
                    self.drag = Some((pos.y, self.offset.value));
                } else {
                    let page = self.rect.height() * 0.9;
                    self.scroll_by(if pos.y < thumb.top { -page } else { page }, cx.now, false);
                }
                cx.animate();
                true
            }
            Input::PointerDown { pos, .. } => {
                self.last_pointer = Some(*pos);
                self.content_captured = self.content.input(e, cx);
                if self.content_captured {
                    cx.request_focus(self.id);
                }
                self.content_captured
            }
            Input::PointerMove { pos, .. } => {
                self.last_pointer = Some(*pos);
                let inside = self.rect.contains(*pos);
                let near = inside && pos.x >= self.rect.right - BAR_ZONE;
                if inside != self.hovered || near != self.near_bar {
                    self.hovered = inside;
                    self.near_bar = near;
                    cx.animate();
                }
                if let Some((y0, off0)) = self.drag {
                    let (track, thumb) = self.bar_geometry();
                    let free = (track.height() - thumb.height()).max(1.0);
                    let y = off0 + (pos.y - y0) * self.max_offset() / free;
                    self.scroll_to(y, false);
                    self.last_scroll = cx.now;
                    cx.animate();
                    return true;
                }
                if near && !self.content_captured {
                    return true;
                }
                if inside || self.content_captured {
                    self.content.input(e, cx)
                } else {
                    false
                }
            }
            Input::PointerUp { .. } => {
                if self.drag.take().is_some() {
                    cx.animate();
                    return true;
                }
                let r = if self.content_captured {
                    self.content.input(e, cx)
                } else {
                    false
                };
                self.content_captured = false;
                r
            }
            Input::PointerLeave => {
                self.hovered = false;
                self.near_bar = false;
                cx.animate();
                self.content.input(e, cx)
            }
            Input::Wheel { dy, precise, .. } => {
                if !overflow || *dy == 0.0 {
                    return false;
                }
                self.scroll_by(*dy, cx.now, *precise);
                cx.animate();
                true
            }
            Input::KeyDown { key, mods, .. } => {
                if self.content.input(e, cx) {
                    return true;
                }
                let page = self.rect.height() * 0.9;
                let dy = match VIRTUAL_KEY(*key) {
                    VK_UP => -40.0,
                    VK_DOWN => 40.0,
                    VK_PRIOR => -page,
                    VK_NEXT => page,
                    VK_HOME => -self.content_h,
                    VK_END => self.content_h,
                    VK_SPACE if !mods.ctrl => {
                        if mods.shift {
                            -page
                        } else {
                            page
                        }
                    }
                    _ => return false,
                };
                self.scroll_by(dy, cx.now, false);
                cx.animate();
                true
            }
            _ => self.content.input(e, cx),
        }
    }

    fn focus_changed(&mut self, focused: bool, cx: &mut Cx) {
        self.content.focus_changed(focused, cx);
    }

    fn update(&mut self, cx: &mut Cx) {
        self.scale = cx.scale;
        let old_h = self.content_h;
        self.content_h = self.content.measure(self.rect.width(), cx);
        let max = self.max_offset();
        if self.stuck {
            self.target = max;
        }
        self.target = self.target.clamp(0.0, max);
        if self.content_h != old_h {
            cx.redraw();
        }

        // Selecting text past the top/bottom edge scrolls towards the pointer.
        if self.content_captured
            && let Some(p) = self.last_pointer
        {
            let d = if p.y < self.rect.top {
                p.y - self.rect.top
            } else if p.y > self.rect.bottom {
                p.y - self.rect.bottom
            } else {
                0.0
            };
            if d != 0.0 && max > 0.0 {
                let speed = (d * 12.0).clamp(-2000.0, 2000.0);
                self.scroll_by(speed * cx.dt, cx.now, true);
                self.update_origin();
                let mods = crate::window::Mods::current();
                self.content.input(
                    &Input::PointerMove {
                        pos: p,
                        down: true,
                        mods,
                    },
                    cx,
                );
                cx.animate();
            }
        }

        self.offset.step(self.target, cx.dt, OMEGA);
        if self.offset.moving(self.target) {
            cx.animate();
        }
        self.update_origin();

        let recent = cx.now - self.last_scroll < 0.9;
        let vis = if max > 0.0 && (self.hovered || self.drag.is_some() || recent) {
            1.0
        } else {
            0.0
        };
        let exp = if self.near_bar || self.drag.is_some() {
            1.0
        } else {
            0.0
        };
        self.bar_vis.step(vis, cx.dt, 0.06, 0.25);
        self.bar_expand.step(exp, cx.dt, 0.06, 0.12);
        if self.bar_vis.moving(vis) || self.bar_expand.moving(exp) {
            cx.animate();
        }
        if recent && max > 0.0 {
            cx.wake_at(self.last_scroll + 0.9);
        }
        self.content.update(cx);
    }

    fn draw(&mut self, dc: &DrawCx) -> Result<()> {
        let gfx = dc.gfx;
        gfx.push_clip(self.rect);
        let sub = self.sub_dc(dc);
        let r = self.content.draw(&sub);
        gfx.pop_clip();
        r?;

        let v = self.bar_vis.value;
        if v > 0.001 && self.max_offset() > 0.0 {
            let c = &dc.theme.c;
            let e = self.bar_expand.value;
            let (track, thumb) = self.bar_geometry();
            if e > 0.001 {
                let bg = with_alpha(c.solid_tertiary, 0.9 * e * v);
                gfx.fill_rrect(
                    rect(track.left + 2.0, track.top, track.right - 2.0, track.bottom),
                    5.0,
                    bg,
                );
            }
            // Collapsed: 2 DIP line near the edge; expanded: 6 DIP thumb centred in the zone.
            let w = 2.0 + 4.0 * e;
            let cxm = mix_f(
                self.rect.right - BAR_PAD - 1.0,
                (track.left + track.right) / 2.0,
                e,
            );
            let tr = rect(
                cxm - w / 2.0,
                thumb.top + 1.0,
                cxm + w / 2.0,
                thumb.bottom - 1.0,
            );
            let col = mix(
                fade(c.control_strong_stroke, 0.8),
                c.control_strong_stroke,
                e,
            );
            gfx.fill_rrect(tr, w / 2.0, fade(col, v));
        }
        Ok(())
    }
}

fn mix_f(a: f32, b: f32, t: f32) -> f32 {
    a + (b - a) * t
}
