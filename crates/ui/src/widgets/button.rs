//! Fluent button and icon button.

use windows::Win32::Graphics::Direct2D::Common::D2D1_COLOR_F;
use windows::Win32::Graphics::Direct2D::{D2D1_DRAW_TEXT_OPTIONS_NONE, ID2D1LinearGradientBrush};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_RETURN, VK_SPACE};
use windows::core::Result;

use crate::anim::Follower;
use crate::gfx::{Gfx, Rect, RectExt, inflate, rect, rrect, snap, v2};
use crate::text::{self, Fonts, Label};
use crate::theme::{Color, Theme, mix, radius, size};
use crate::widget::{Action, Cx, DrawCx, Input, PointerButton, Widget, WidgetId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ButtonStyle {
    /// Neutral control fill with an elevation border.
    Standard,
    /// Filled with the accent colour: the one primary action of a surface.
    Accent,
    /// Transparent until hovered: toolbar and icon buttons.
    Subtle,
}

/// Push button with text, icon + text, or icon only ([`Button::icon`]).
pub struct Button {
    id: WidgetId,
    rect: Rect,
    text: String,
    glyph: Option<&'static str>,
    style: ButtonStyle,
    enabled: bool,
    corner: f32,
    hovered: bool,
    pressed: bool,
    space_down: bool,
    hover_anim: Follower,
    press_anim: Follower,
    label: Option<Label>,
    icon: Option<Label>,
    border: Option<ID2D1LinearGradientBrush>,
    border_theme: Option<(f32, bool)>,
    compact: bool,
    tooltip: Option<String>,
}

/// Padding and gaps from the WinUI button template.
const PAD_X: f32 = 11.0;
const ICON_GAP: f32 = 8.0;

impl Button {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            id: WidgetId::next(),
            rect: rect(0.0, 0.0, 0.0, 0.0),
            text: text.into(),
            glyph: None,
            style: ButtonStyle::Standard,
            enabled: true,
            corner: radius::CONTROL,
            hovered: false,
            pressed: false,
            space_down: false,
            hover_anim: Follower::default(),
            press_anim: Follower::default(),
            label: None,
            icon: None,
            border: None,
            border_theme: None,
            compact: false,
            tooltip: None,
        }
    }

    /// 24 DIP high with caption text: for buttons inside content (code block headers).
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self.label = None;
        self.icon = None;
        self
    }

    fn metrics(&self) -> (f32, f32, f32, f32) {
        // (height, horizontal padding, icon box, icon gap)
        if self.compact {
            (24.0, 8.0, 12.0, 6.0)
        } else {
            (size::CONTROL_HEIGHT, PAD_X, size::ICON, ICON_GAP)
        }
    }

    /// Square icon button (Segoe Fluent Icons glyph), subtle by default.
    pub fn icon(glyph: &'static str) -> Self {
        let mut b = Self::new("");
        b.glyph = Some(glyph);
        b.style = ButtonStyle::Subtle;
        b
    }

    pub fn with_icon(mut self, glyph: &'static str) -> Self {
        self.glyph = Some(glyph);
        self
    }

    pub fn with_style(mut self, style: ButtonStyle) -> Self {
        self.style = style;
        self
    }

    pub fn with_corner(mut self, r: f32) -> Self {
        self.corner = r;
        self
    }

    /// Tooltip text; icon-only buttons should always have one. Name a
    /// keyboard shortcut in parentheses, e.g. "Senden (Eingabe)".
    pub fn with_tooltip(mut self, text: impl Into<String>) -> Self {
        self.tooltip = Some(text.into());
        self
    }

    /// Changes the tooltip at runtime, e.g. with the icon (send / stop).
    pub fn set_tooltip(&mut self, text: &str) {
        if self.tooltip.as_deref() != Some(text) {
            self.tooltip = Some(text.into());
        }
    }

    pub fn set_rect(&mut self, r: Rect) {
        self.rect = r;
    }

    pub fn set_text(&mut self, text: &str) {
        if self.text != text {
            self.text = text.into();
            self.label = None;
        }
    }

    pub fn set_glyph(&mut self, glyph: Option<&'static str>) {
        if self.glyph != glyph {
            self.glyph = glyph;
            self.icon = None;
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.pressed = false;
        }
    }

    pub fn style(&self) -> ButtonStyle {
        self.style
    }

    /// Changes the style at runtime, e.g. a mic button that turns accent
    /// while it records.
    pub fn set_style(&mut self, style: ButtonStyle) {
        if self.style != style {
            self.style = style;
            self.border = None;
        }
    }

    fn ensure_layout(&mut self, gfx: &Gfx, fonts: &Fonts) -> Result<()> {
        if self.label.is_none() && !self.text.is_empty() {
            self.label = Some(text::label(
                gfx,
                if self.compact {
                    &fonts.caption
                } else {
                    &fonts.body
                },
                &self.text,
            )?);
        }
        if self.icon.is_none()
            && let Some(g) = self.glyph
        {
            self.icon = Some(text::label(
                gfx,
                if self.compact {
                    &fonts.icon_small
                } else {
                    &fonts.icon
                },
                g,
            )?);
        }
        Ok(())
    }

    /// Natural size in DIPs (32 high; icon-only buttons are square).
    pub fn preferred_size(&mut self, gfx: &Gfx, fonts: &Fonts) -> Result<(f32, f32)> {
        self.ensure_layout(gfx, fonts)?;
        let (h, pad, icon, gap) = self.metrics();
        let w = match (&self.label, self.glyph) {
            (None, Some(_)) => h,
            (Some(l), Some(_)) => pad * 2.0 + icon + gap + l.width,
            (Some(l), None) => pad * 2.0 + l.width,
            (None, None) => h,
        };
        Ok((w.ceil(), h))
    }

    fn click(&mut self, cx: &mut Cx) {
        cx.emit(Action::Clicked(self.id));
    }

    fn colors(&self, th: &Theme) -> (Color, Color) {
        let c = &th.c;
        let h = self.hover_anim.value;
        let p = self.press_anim.value;
        if !self.enabled {
            return match self.style {
                ButtonStyle::Accent => (c.accent_fill_disabled, c.text_on_accent),
                ButtonStyle::Standard => (c.control_fill_disabled, c.text_disabled),
                ButtonStyle::Subtle => (
                    crate::theme::with_alpha(c.subtle_fill_secondary, 0.0),
                    c.text_disabled,
                ),
            };
        }
        match self.style {
            ButtonStyle::Accent => (
                mix(
                    mix(c.accent_fill, c.accent_fill_secondary, h),
                    c.accent_fill_tertiary,
                    p,
                ),
                mix(c.text_on_accent, c.text_on_accent_secondary, p),
            ),
            ButtonStyle::Standard => (
                mix(
                    mix(c.control_fill, c.control_fill_secondary, h),
                    c.control_fill_tertiary,
                    p,
                ),
                mix(c.text_primary, c.text_secondary, p),
            ),
            ButtonStyle::Subtle => {
                let rest = crate::theme::with_alpha(c.subtle_fill_secondary, 0.0);
                (
                    mix(
                        mix(rest, c.subtle_fill_secondary, h),
                        c.subtle_fill_tertiary,
                        p,
                    ),
                    mix(c.text_primary, c.text_secondary, p),
                )
            }
        }
    }

    /// WinUI's elevation border: a 1 DIP stroke whose bottom edge is darker
    /// (light theme) or whose top edge is lighter (dark theme).
    fn border_brush(&mut self, dc: &DrawCx) -> Result<Option<&ID2D1LinearGradientBrush>> {
        if self.style == ButtonStyle::Subtle {
            return Ok(None);
        }
        let th = dc.theme;
        let key = (self.rect.height(), th.is_dark());
        if self.border.is_none() || self.border_theme != Some(key) {
            let (top, bottom) = match (self.style, th.is_dark()) {
                (ButtonStyle::Accent, true) => (
                    crate::theme::rgba(0xFFFFFF, 0.08),
                    crate::theme::rgba(0x000000, 0.14),
                ),
                (ButtonStyle::Accent, false) => (
                    crate::theme::rgba(0xFFFFFF, 0.08),
                    crate::theme::rgba(0x000000, 0.40),
                ),
                (_, true) => (th.c.control_stroke_secondary, th.c.control_stroke),
                (_, false) => (th.c.control_stroke, th.c.control_stroke_secondary),
            };
            let h = self.rect.height();
            // The colour change is concentrated in the last 3 DIPs, like WinUI's gradient stops.
            let k = ((h - 3.0) / h).clamp(0.0, 1.0);
            self.border = Some(dc.gfx.linear_gradient(
                v2(0.0, 0.0),
                v2(0.0, h),
                &[(0.0, top), (k, top), (1.0, bottom)],
            )?);
            self.border_theme = Some(key);
        }
        Ok(self.border.as_ref())
    }
}

impl Widget for Button {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn bounds(&self) -> Rect {
        self.rect
    }

    fn focusable(&self) -> bool {
        self.enabled
    }

    fn tooltip(&self) -> Option<&str> {
        self.tooltip.as_deref()
    }

    fn input(&mut self, e: &Input, cx: &mut Cx) -> bool {
        if !self.enabled {
            return false;
        }
        match e {
            Input::PointerDown {
                pos,
                button: PointerButton::Primary,
                ..
            } if self.rect.contains(*pos) => {
                self.pressed = true;
                cx.animate();
                true
            }
            Input::PointerMove { pos, .. } => {
                let inside = self.rect.contains(*pos);
                if inside != self.hovered {
                    self.hovered = inside;
                    cx.animate();
                }
                true
            }
            Input::PointerUp { pos, .. } => {
                let was = std::mem::take(&mut self.pressed);
                self.hovered = self.rect.contains(*pos);
                cx.animate();
                if was && self.hovered {
                    self.click(cx);
                }
                true
            }
            Input::PointerLeave => {
                self.hovered = false;
                cx.animate();
                true
            }
            Input::KeyDown {
                key, repeat: false, ..
            } if *key == VK_RETURN.0 => {
                self.click(cx);
                true
            }
            // Space activates on release, like system buttons.
            Input::KeyDown { key, .. } if *key == VK_SPACE.0 => {
                self.space_down = true;
                self.pressed = true;
                cx.animate();
                true
            }
            Input::KeyUp { key } if *key == VK_SPACE.0 && self.space_down => {
                self.space_down = false;
                self.pressed = false;
                cx.animate();
                self.click(cx);
                true
            }
            _ => false,
        }
    }

    fn focus_changed(&mut self, focused: bool, cx: &mut Cx) {
        if !focused {
            self.space_down = false;
            self.pressed = false;
        }
        cx.redraw();
    }

    fn update(&mut self, cx: &mut Cx) {
        let h = if self.hovered { 1.0 } else { 0.0 };
        let p = if self.pressed { 1.0 } else { 0.0 };
        // Fluent "fast" (83 ms) for feedback; release a little slower so a
        // quick click still shows the pressed state.
        self.hover_anim.step(h, cx.dt, 0.03, 0.06);
        self.press_anim.step(p, cx.dt, 0.02, 0.06);
        if self.hover_anim.moving(h) || self.press_anim.moving(p) {
            cx.animate();
        }
    }

    fn draw(&mut self, dc: &DrawCx) -> Result<()> {
        self.ensure_layout(dc.gfx, dc.fonts)?;
        let r = self.rect;
        if r.is_empty() {
            return Ok(());
        }
        let (fill, fg) = self.colors(dc.theme);
        let gfx = dc.gfx;
        gfx.fill_rrect(r, self.corner, fill);
        if self.enabled && self.press_anim.value < 0.99 {
            let top = r.top;
            let (press, corner) = (self.press_anim.value, self.corner);
            if let Some(b) = self.border_brush(dc)? {
                unsafe {
                    b.SetStartPoint(v2(0.0, top));
                    b.SetEndPoint(v2(0.0, top + r.height()));
                    b.SetOpacity(1.0 - press);
                    gfx.dc.DrawRoundedRectangle(
                        &rrect(inflate(r, -0.5), corner - 0.5),
                        b,
                        1.0,
                        None,
                    );
                }
            }
        } else if self.style != ButtonStyle::Subtle {
            gfx.stroke_rrect(r, self.corner, dc.theme.c.control_stroke, 1.0);
        }
        // Content centred; x snapped to device pixels so text stays crisp.
        let (_, _, icon_box, icon_gap) = self.metrics();
        let content_w = match (&self.label, &self.icon) {
            (Some(l), Some(_)) => icon_box + icon_gap + l.width,
            (Some(l), None) => l.width,
            (None, Some(_)) => icon_box,
            (None, None) => 0.0,
        };
        let mut x = snap(r.left + (r.width() - content_w) / 2.0, dc.scale);
        let cy = (r.top + r.bottom) / 2.0;
        let brush = gfx.solid(fg);
        unsafe {
            if let Some(ic) = &self.icon {
                let iy = snap(cy - ic.height / 2.0, dc.scale);
                gfx.dc.DrawTextLayout(
                    v2(x + (icon_box - ic.width) / 2.0, iy),
                    &ic.layout,
                    brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                );
                x += icon_box + icon_gap;
            }
            if let Some(l) = &self.label {
                // Centre the line box; the type ramp's uniform line height keeps the baseline optical.
                let ty = snap(cy - l.height / 2.0, dc.scale);
                gfx.dc
                    .DrawTextLayout(v2(x, ty), &l.layout, brush, D2D1_DRAW_TEXT_OPTIONS_NONE);
            }
        }
        if dc.show_focus_ring(self.id) {
            dc.focus_ring(r, self.corner);
        }
        Ok(())
    }
}

/// Neutral transparent colour (used for fades from nothing).
pub const TRANSPARENT: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};
