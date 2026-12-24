//! Single-line text input.
//!
//! Text is stored as UTF-16 because every DirectWrite position (hit tests,
//! cluster metrics, formatting ranges) is a UTF-16 offset; keeping the same
//! unit avoids conversions on every keystroke.

use windows::Win32::Graphics::Direct2D::D2D1_DRAW_TEXT_OPTIONS_NONE;
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::UI::Input::KeyboardAndMouse::*;
use windows::Win32::UI::WindowsAndMessaging::GetCaretBlinkTime;
use windows::core::Result;
use windows_numerics::Vector2;

use crate::anim::Follower;
use crate::clipboard;
use crate::gfx::{Gfx, Rect, RectExt, rect, snap, v2};
use crate::text::Fonts;
use crate::theme::{mix, radius, size};
use crate::widget::{Action, Cursor, Cx, DrawCx, Input, Mods, PointerButton, Widget, WidgetId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextFieldStyle {
    /// WinUI TextBox: control fill, border, accent underline when focused.
    Standard,
    /// No background or border; for inputs embedded in another surface (the pill).
    Embedded,
}

struct Undo {
    text: Vec<u16>,
    caret: usize,
    anchor: usize,
}

type SubmitFn = Box<dyn FnMut(&str)>;

/// Single-line text input with selection, clipboard, undo and IME composition.
pub struct TextField {
    id: WidgetId,
    rect: Rect,
    style: TextFieldStyle,
    text: Vec<u16>,
    caret: usize,
    anchor: usize,
    placeholder: String,
    enabled: bool,
    focused: bool,
    hovered: bool,
    hover_anim: Follower,
    focus_anim: Follower,
    scroll_x: f32,
    layout: Option<IDWriteTextLayout>,
    layout_text_len: usize,
    placeholder_layout: Option<IDWriteTextLayout>,
    /// IME composition in progress: (text, cursor) shown at the caret.
    composition: Option<(Vec<u16>, usize)>,
    /// Provisional text after the real text (a live dictation partial):
    /// shown dimmed, not editable, not part of [`TextField::text`].
    preview: Vec<u16>,
    blink_epoch: f64,
    /// Text was replaced from code: restart the blink cycle on the next update.
    restart_blink: bool,
    dragging: bool,
    /// Word-wise drag after a double click: the originally selected word.
    drag_word: Option<(usize, usize)>,
    undo: Vec<Undo>,
    redo: Vec<Undo>,
    /// Coalesces typed characters into one undo step.
    typing_run: bool,
    max_len: usize,
    on_submit: Option<SubmitFn>,
    now: f64,
    /// Replaces the body font (the launcher's large search box).
    format: Option<IDWriteTextFormat>,
}

const PAD_X: f32 = 11.0;
const CARET_W: f32 = 1.0;

impl TextField {
    pub fn new(placeholder: impl Into<String>) -> Self {
        Self {
            id: WidgetId::next(),
            rect: rect(0.0, 0.0, 0.0, 0.0),
            style: TextFieldStyle::Standard,
            text: Vec::new(),
            caret: 0,
            anchor: 0,
            placeholder: placeholder.into(),
            enabled: true,
            focused: false,
            hovered: false,
            hover_anim: Follower::default(),
            focus_anim: Follower::default(),
            scroll_x: 0.0,
            layout: None,
            layout_text_len: usize::MAX,
            placeholder_layout: None,
            composition: None,
            preview: Vec::new(),
            blink_epoch: 0.0,
            restart_blink: false,
            dragging: false,
            drag_word: None,
            undo: Vec::new(),
            redo: Vec::new(),
            typing_run: false,
            max_len: 4000,
            on_submit: None,
            now: 0.0,
            format: None,
        }
    }

    /// Lays the text out in `format` instead of the body font.
    pub fn with_format(mut self, format: IDWriteTextFormat) -> Self {
        self.format = Some(format);
        self
    }

    pub fn with_style(mut self, style: TextFieldStyle) -> Self {
        self.style = style;
        self
    }

    /// Called with the text when the user presses Enter (an
    /// [`Action::Submitted`] is emitted as well).
    pub fn on_submit(mut self, f: impl FnMut(&str) + 'static) -> Self {
        self.on_submit = Some(Box::new(f));
        self
    }

    pub fn set_rect(&mut self, r: Rect) {
        self.rect = r;
    }

    pub fn text(&self) -> String {
        String::from_utf16_lossy(&self.text)
    }

    pub fn set_text(&mut self, s: &str) {
        self.text = sanitize(s);
        self.text.truncate(self.max_len);
        self.caret = self.text.len();
        self.anchor = self.caret;
        self.layout = None;
        self.undo.clear();
        self.redo.clear();
        self.restart_blink = true;
    }

    pub fn clear(&mut self) {
        self.set_text("");
    }

    /// Shows `s` dimmed after the text, e.g. the words a dictation has heard
    /// but not finalised yet. Empty removes it. The caret is hidden while a
    /// preview shows, because typing would not go where it appears to.
    pub fn set_preview(&mut self, s: &str) {
        let w = sanitize(s);
        if w != self.preview {
            self.preview = w;
            self.layout = None;
        }
    }

    pub fn preview(&self) -> String {
        String::from_utf16_lossy(&self.preview)
    }

    pub fn set_placeholder(&mut self, s: &str) {
        self.placeholder = s.into();
        self.placeholder_layout = None;
    }

    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
    }

    pub fn is_focused(&self) -> bool {
        self.focused
    }

    /// Selection as an ordered UTF-16 range.
    pub fn selection(&self) -> (usize, usize) {
        (self.anchor.min(self.caret), self.anchor.max(self.caret))
    }

    pub fn select_all(&mut self) {
        self.anchor = 0;
        self.caret = self.text.len();
    }

    fn selected_text(&self) -> String {
        let (a, b) = self.selection();
        String::from_utf16_lossy(&self.text[a..b])
    }

    // ------------------------------------------------------------ editing

    fn snapshot(&mut self) {
        self.undo.push(Undo {
            text: self.text.clone(),
            caret: self.caret,
            anchor: self.anchor,
        });
        if self.undo.len() > 100 {
            self.undo.remove(0);
        }
        self.redo.clear();
    }

    fn replace_selection(&mut self, ins: &[u16]) {
        let (a, b) = self.selection();
        let room = self.max_len.saturating_sub(self.text.len() - (b - a));
        let ins = &ins[..ins.len().min(room)];
        self.text.splice(a..b, ins.iter().copied());
        self.caret = a + ins.len();
        self.anchor = self.caret;
        self.layout = None;
    }

    fn insert_str(&mut self, s: &str, cx: &mut Cx) {
        let w = sanitize(s);
        if w.is_empty() && self.selection().0 == self.selection().1 {
            return;
        }
        self.snapshot();
        self.typing_run = false;
        self.replace_selection(&w);
        cx.emit(Action::TextChanged(self.id));
    }

    fn type_char(&mut self, c: char, cx: &mut Cx) {
        let (a, b) = self.selection();
        // Consecutive typing is one undo step; a selection replacement starts a new one.
        if !self.typing_run || a != b {
            self.snapshot();
            self.typing_run = true;
        }
        let mut buf = [0u16; 2];
        self.replace_selection(c.encode_utf16(&mut buf));
        cx.emit(Action::TextChanged(self.id));
    }

    fn delete_range(&mut self, a: usize, b: usize, cx: &mut Cx) {
        if a == b {
            return;
        }
        self.snapshot();
        self.typing_run = false;
        self.text.drain(a..b);
        self.caret = a;
        self.anchor = a;
        self.layout = None;
        cx.emit(Action::TextChanged(self.id));
    }

    fn undo_step(&mut self, redo: bool, cx: &mut Cx) {
        let (from, to) = if redo {
            (&mut self.redo, &mut self.undo)
        } else {
            (&mut self.undo, &mut self.redo)
        };
        if let Some(u) = from.pop() {
            to.push(Undo {
                text: std::mem::replace(&mut self.text, u.text),
                caret: self.caret,
                anchor: self.anchor,
            });
            self.caret = u.caret.min(self.text.len());
            self.anchor = u.anchor.min(self.text.len());
            self.layout = None;
            self.typing_run = false;
            cx.emit(Action::TextChanged(self.id));
        }
    }

    // --------------------------------------------------------- navigation

    /// Cluster boundaries, so the caret never lands inside a surrogate pair
    /// or between a base letter and a combining mark.
    fn cluster_stops(&self) -> Vec<usize> {
        let mut stops = vec![0];
        if let Some(l) = &self.layout
            && self.composition.is_none()
            && self.layout_text_len == self.text.len()
        {
            unsafe {
                let mut n = 0u32;
                let _ = l.GetClusterMetrics(None, &mut n);
                let mut m = vec![DWRITE_CLUSTER_METRICS::default(); n as usize];
                if l.GetClusterMetrics(Some(&mut m), &mut n).is_ok() {
                    let mut p = 0usize;
                    for c in &m[..n as usize] {
                        p += c.length as usize;
                        stops.push(p);
                    }
                    return stops;
                }
            }
        }
        // Layout not built yet: at least respect surrogate pairs.
        for i in 1..=self.text.len() {
            if i == self.text.len() || !(0xDC00..0xE000).contains(&self.text[i]) {
                stops.push(i);
            }
        }
        stops
    }

    fn next_stop(&self, p: usize) -> usize {
        self.cluster_stops()
            .into_iter()
            .find(|&s| s > p)
            .unwrap_or(self.text.len())
    }

    fn prev_stop(&self, p: usize) -> usize {
        self.cluster_stops()
            .into_iter()
            .rev()
            .find(|&s| s < p)
            .unwrap_or(0)
    }

    fn move_caret(&mut self, to: usize, extend: bool) {
        self.caret = to.min(self.text.len());
        if !extend {
            self.anchor = self.caret;
        }
        self.typing_run = false;
    }

    // ------------------------------------------------------------ layout

    fn display_text(&self) -> (Vec<u16>, Option<(usize, usize)>) {
        let (mut t, comp) = match &self.composition {
            Some((comp, _)) if !comp.is_empty() => {
                let mut t = self.text.clone();
                t.splice(self.caret..self.caret, comp.iter().copied());
                (t, Some((self.caret, comp.len())))
            }
            _ => (self.text.clone(), None),
        };
        t.extend_from_slice(&self.preview);
        (t, comp)
    }

    /// Display position where the preview starts.
    fn preview_start(&self) -> usize {
        let comp = self.composition.as_ref().map_or(0, |(c, _)| c.len());
        self.text.len() + comp
    }

    fn ensure_layout(&mut self, gfx: &Gfx, fonts: &Fonts) -> Result<()> {
        if self.layout.is_none() {
            let (t, comp) = self.display_text();
            unsafe {
                let l = gfx.dwrite.CreateTextLayout(
                    &t,
                    self.format.as_ref().unwrap_or(&fonts.body),
                    100_000.0,
                    1_000.0,
                )?;
                if let Some((start, len)) = comp {
                    l.SetUnderline(
                        true,
                        DWRITE_TEXT_RANGE {
                            startPosition: start as u32,
                            length: len as u32,
                        },
                    )?;
                }
                self.layout = Some(l);
            }
            self.layout_text_len = if comp.is_some() || !self.preview.is_empty() {
                usize::MAX
            } else {
                self.text.len()
            };
        }
        if self.placeholder_layout.is_none() {
            let w = crate::text::wide(&self.placeholder);
            self.placeholder_layout = Some(unsafe {
                gfx.dwrite.CreateTextLayout(
                    &w,
                    self.format.as_ref().unwrap_or(&fonts.body),
                    100_000.0,
                    1_000.0,
                )?
            });
        }
        Ok(())
    }

    fn inner(&self) -> Rect {
        let pad = if self.style == TextFieldStyle::Embedded {
            0.0
        } else {
            PAD_X
        };
        rect(
            self.rect.left + pad,
            self.rect.top,
            self.rect.right - pad,
            self.rect.bottom,
        )
    }

    /// x of a text position relative to the text origin.
    fn x_of(&self, pos: usize) -> f32 {
        let Some(l) = &self.layout else { return 0.0 };
        let (mut x, mut y) = (0.0, 0.0);
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            let _ = l.HitTestTextPosition(pos as u32, false, &mut x, &mut y, &mut m);
        }
        x
    }

    fn caret_display_pos(&self) -> usize {
        if !self.preview.is_empty() {
            // Keeps the newest heard words in view.
            return self.preview_start() + self.preview.len();
        }
        match &self.composition {
            Some((comp, cur)) if !comp.is_empty() => self.caret + (*cur).min(comp.len()),
            _ => self.caret,
        }
    }

    fn line_height(&self) -> f32 {
        self.layout
            .as_ref()
            .map_or(20.0, |l| crate::text::metrics(l).height.max(20.0))
    }

    fn text_origin(&self) -> Vector2 {
        let inner = self.inner();
        v2(
            inner.left - self.scroll_x,
            (inner.top + inner.bottom - self.line_height()) / 2.0,
        )
    }

    /// Text position under a point (DIPs, window space).
    fn pos_at(&self, p: Vector2) -> usize {
        let Some(l) = &self.layout else { return 0 };
        let o = self.text_origin();
        let (mut trailing, mut inside) = (Default::default(), Default::default());
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            if l.HitTestPoint(p.x - o.x, 1.0, &mut trailing, &mut inside, &mut m)
                .is_err()
            {
                return self.caret;
            }
        }
        let pos = m.textPosition as usize
            + if trailing.as_bool() {
                m.length as usize
            } else {
                0
            };
        pos.min(self.text.len())
    }

    fn word_at(&self, p: usize) -> (usize, usize) {
        word_bounds(&self.text, p)
    }

    fn keep_caret_visible(&mut self) {
        let inner_w = self.inner().width();
        let text_w = self.layout.as_ref().map_or(0.0, |l| {
            crate::text::metrics(l).widthIncludingTrailingWhitespace
        });
        let cx = self.x_of(self.caret_display_pos());
        if cx - self.scroll_x > inner_w - CARET_W {
            self.scroll_x = cx - inner_w + CARET_W;
        }
        if cx - self.scroll_x < 0.0 {
            self.scroll_x = cx;
        }
        let max = (text_w + CARET_W - inner_w).max(0.0);
        self.scroll_x = self.scroll_x.clamp(0.0, max);
    }

    fn submit(&mut self, cx: &mut Cx) {
        let t = self.text();
        if let Some(f) = self.on_submit.as_mut() {
            f(&t);
        }
        cx.emit(Action::Submitted(self.id, t));
    }

    fn handle_key(&mut self, key: u16, mods: Mods, cx: &mut Cx) -> bool {
        let shift = mods.shift;
        let ctrl = mods.ctrl_only();
        let vk = VIRTUAL_KEY(key);
        match vk {
            VK_LEFT => {
                let (a, b) = self.selection();
                let to = if ctrl {
                    word_left(&self.text, self.caret)
                } else if !shift && a != b {
                    a
                } else {
                    self.prev_stop(self.caret)
                };
                self.move_caret(to, shift);
            }
            VK_RIGHT => {
                let (a, b) = self.selection();
                let to = if ctrl {
                    word_right(&self.text, self.caret)
                } else if !shift && a != b {
                    b
                } else {
                    self.next_stop(self.caret)
                };
                self.move_caret(to, shift);
            }
            VK_HOME => self.move_caret(0, shift),
            VK_END => self.move_caret(self.text.len(), shift),
            VK_BACK => {
                let (a, b) = self.selection();
                if a != b {
                    self.delete_range(a, b, cx);
                } else if ctrl {
                    self.delete_range(word_left(&self.text, self.caret), self.caret, cx);
                } else {
                    let p = self.prev_stop(self.caret);
                    self.delete_range(p, self.caret, cx);
                }
            }
            VK_DELETE => {
                let (a, b) = self.selection();
                if shift && a != b {
                    let _ = clipboard::set_text(&self.selected_text());
                    self.delete_range(a, b, cx);
                } else if a != b {
                    self.delete_range(a, b, cx);
                } else if ctrl {
                    self.delete_range(self.caret, word_right(&self.text, self.caret), cx);
                } else {
                    let p = self.next_stop(self.caret);
                    self.delete_range(self.caret, p, cx);
                }
            }
            VK_INSERT if ctrl => {
                let _ = clipboard::set_text(&self.selected_text());
            }
            VK_INSERT if shift => {
                if let Some(s) = clipboard::get_text() {
                    self.insert_str(&s, cx);
                }
            }
            VK_RETURN => self.submit(cx),
            _ if ctrl => match key {
                0x41 => self.select_all(), // A
                0x43 => {
                    // C
                    let (a, b) = self.selection();
                    if a != b {
                        let _ = clipboard::set_text(&self.selected_text());
                        cx.emit(Action::Copied(self.id));
                    }
                }
                0x58 => {
                    // X
                    let (a, b) = self.selection();
                    if a != b {
                        let _ = clipboard::set_text(&self.selected_text());
                        self.delete_range(a, b, cx);
                    }
                }
                0x56 => {
                    // V
                    if let Some(s) = clipboard::get_text() {
                        self.insert_str(&s, cx);
                    }
                }
                0x5A if shift => self.undo_step(true, cx), // Ctrl+Shift+Z
                0x5A => self.undo_step(false, cx),         // Z
                0x59 => self.undo_step(true, cx),          // Y
                _ => return false,
            },
            _ => return false,
        }
        true
    }

    fn reset_blink(&mut self, cx: &mut Cx) {
        self.blink_epoch = cx.now;
        cx.redraw();
    }
}

/// Strips control characters and turns line breaks into spaces (single line).
fn sanitize(s: &str) -> Vec<u16> {
    let flat: String = s
        .chars()
        .map(|c| {
            if c == '\n' || c == '\r' || c == '\t' {
                ' '
            } else {
                c
            }
        })
        .filter(|c| !c.is_control())
        .collect();
    flat.encode_utf16().collect()
}

#[derive(PartialEq, Eq, Clone, Copy)]
enum Class {
    Space,
    Word,
    Punct,
}

fn class_at(t: &[u16], i: usize) -> Class {
    let c = char::decode_utf16(t[i..].iter().copied())
        .next()
        .and_then(|r| r.ok())
        .unwrap_or(' ');
    if c.is_whitespace() {
        Class::Space
    } else if c.is_alphanumeric() || c == '_' {
        Class::Word
    } else {
        Class::Punct
    }
}

/// Ctrl+Right: to the start of the next word (Windows convention).
pub(crate) fn word_right(t: &[u16], mut p: usize) -> usize {
    if p >= t.len() {
        return t.len();
    }
    let c = class_at(t, p);
    while p < t.len() && class_at(t, p) == c && c != Class::Space {
        p += 1;
    }
    while p < t.len() && class_at(t, p) == Class::Space {
        p += 1;
    }
    p
}

/// Ctrl+Left: to the start of the current or previous word.
pub(crate) fn word_left(t: &[u16], mut p: usize) -> usize {
    while p > 0 && class_at(t, p - 1) == Class::Space {
        p -= 1;
    }
    if p == 0 {
        return 0;
    }
    let c = class_at(t, p - 1);
    while p > 0 && class_at(t, p - 1) == c {
        p -= 1;
    }
    p
}

/// The word (or whitespace/punctuation run) around `p`, for double clicks.
pub(crate) fn word_bounds(t: &[u16], p: usize) -> (usize, usize) {
    if t.is_empty() {
        return (0, 0);
    }
    let i = p.min(t.len() - 1);
    let c = class_at(t, i);
    let (mut a, mut b) = (i, i + 1);
    while a > 0 && class_at(t, a - 1) == c {
        a -= 1;
    }
    while b < t.len() && class_at(t, b) == c {
        b += 1;
    }
    (a, b)
}

impl Widget for TextField {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn bounds(&self) -> Rect {
        self.rect
    }

    fn focusable(&self) -> bool {
        self.enabled
    }

    fn input(&mut self, e: &Input, cx: &mut Cx) -> bool {
        if !self.enabled {
            return false;
        }
        self.now = cx.now;
        let handled = match e {
            Input::PointerDown {
                pos,
                button: PointerButton::Primary,
                clicks,
                mods,
                ..
            } => {
                let _ = self.ensure_layout(cx.gfx, cx.fonts);
                let p = self.pos_at(*pos);
                match clicks {
                    2 => {
                        let (a, b) = self.word_at(p);
                        self.anchor = a;
                        self.caret = b;
                        self.drag_word = Some((a, b));
                    }
                    3 => {
                        self.select_all();
                        self.drag_word = None;
                    }
                    _ => {
                        self.move_caret(p, mods.shift);
                        self.drag_word = None;
                    }
                }
                self.dragging = true;
                self.typing_run = false;
                cx.request_focus(self.id);
                self.reset_blink(cx);
                true
            }
            Input::PointerMove { pos, .. } => {
                let inside = self.rect.contains(*pos);
                if inside != self.hovered {
                    self.hovered = inside;
                    cx.animate();
                }
                if inside || self.dragging {
                    cx.set_cursor(Cursor::IBeam);
                }
                if self.dragging {
                    let p = self.pos_at(*pos);
                    match self.drag_word {
                        Some((wa, wb)) => {
                            let (a, b) = self.word_at(p);
                            if p < wa {
                                self.anchor = wb;
                                self.caret = a;
                            } else {
                                self.anchor = wa;
                                self.caret = b.max(wb);
                            }
                        }
                        None => self.caret = p,
                    }
                    self.reset_blink(cx);
                }
                true
            }
            Input::PointerUp { .. } => {
                self.dragging = false;
                true
            }
            Input::PointerLeave => {
                self.hovered = false;
                cx.animate();
                true
            }
            Input::KeyDown { key, mods, .. } => {
                if *key == VK_PROCESSKEY.0 {
                    return true; // the IME owns this keystroke
                }
                let handled = self.handle_key(*key, *mods, cx);
                if handled {
                    self.reset_blink(cx);
                }
                handled
            }
            Input::Char(c) => {
                self.type_char(*c, cx);
                self.reset_blink(cx);
                true
            }
            Input::ImeStart => {
                self.composition = Some((Vec::new(), 0));
                true
            }
            Input::ImeComposition { text, cursor } => {
                if self.selection().0 != self.selection().1 {
                    let (a, b) = self.selection();
                    self.delete_range(a, b, cx);
                }
                self.composition = Some((text.encode_utf16().collect(), *cursor));
                self.layout = None;
                self.reset_blink(cx);
                true
            }
            Input::ImeCommit(s) => {
                self.composition = None;
                self.layout = None;
                self.insert_str(s, cx);
                self.reset_blink(cx);
                true
            }
            Input::ImeEnd => {
                self.composition = None;
                self.layout = None;
                cx.redraw();
                true
            }
            _ => false,
        };
        if handled {
            cx.redraw();
        }
        handled
    }

    fn focus_changed(&mut self, focused: bool, cx: &mut Cx) {
        self.focused = focused;
        if !focused {
            self.composition = None;
            self.layout = None;
            self.dragging = false;
        }
        self.reset_blink(cx);
        cx.animate();
    }

    fn update(&mut self, cx: &mut Cx) {
        self.now = cx.now;
        if std::mem::take(&mut self.restart_blink) {
            self.blink_epoch = cx.now;
            cx.redraw();
        }
        let h = if self.hovered { 1.0 } else { 0.0 };
        let f = if self.focused { 1.0 } else { 0.0 };
        self.hover_anim.step(h, cx.dt, 0.03, 0.06);
        self.focus_anim.step(f, cx.dt, 0.04, 0.06);
        if self.hover_anim.moving(h) || self.focus_anim.moving(f) {
            cx.animate();
        }
        if self.ensure_layout(cx.gfx, cx.fonts).is_ok() {
            self.keep_caret_visible();
        }
        if self.focused {
            let caret_x = self.x_of(self.caret_display_pos()) - self.scroll_x + self.inner().left;
            let o = self.text_origin();
            cx.set_ime_caret(rect(
                caret_x,
                o.y,
                caret_x + CARET_W,
                o.y + self.line_height(),
            ));
            // Caret blink: wake exactly at the next on/off toggle. Blinking
            // stops after 15 s idle so an open pill does not wake the CPU forever.
            let blink = unsafe { GetCaretBlinkTime() };
            let idle = cx.now - self.blink_epoch;
            if blink != u32::MAX && blink > 0 && idle < 15.0 {
                let half = blink as f64 / 1000.0;
                let next = self.blink_epoch + ((idle / half).floor() + 1.0) * half;
                cx.wake_at(next);
            }
        }
    }

    fn draw(&mut self, dc: &DrawCx) -> Result<()> {
        self.ensure_layout(dc.gfx, dc.fonts)?;
        self.keep_caret_visible();
        let (gfx, th) = (dc.gfx, dc.theme);
        let c = &th.c;
        let r = self.rect;
        let rad = radius::CONTROL;
        let (hv, fo) = (self.hover_anim.value, self.focus_anim.value);
        if self.style == TextFieldStyle::Standard {
            let fill = if !self.enabled {
                c.control_fill_disabled
            } else {
                mix(
                    mix(c.control_fill, c.control_fill_secondary, hv),
                    c.control_fill_input_active,
                    fo,
                )
            };
            gfx.fill_rrect(r, rad, fill);
            gfx.stroke_rrect(r, rad, c.control_stroke, 1.0);
            // Bottom line: strong stroke at rest, 2 DIP accent when focused.
            let line_h = 1.0 + fo;
            gfx.push_clip(rect(r.left, r.bottom - line_h, r.right, r.bottom));
            gfx.fill_rrect(r, rad, mix(c.control_strong_stroke, c.accent_fill, fo));
            gfx.pop_clip();
        }
        let inner = self.inner();
        let o = self.text_origin();
        let o = v2(snap(o.x, dc.scale), snap(o.y, dc.scale));
        let lh = self.line_height();
        gfx.push_clip(rect(inner.left - 1.0, r.top, inner.right + 1.0, r.bottom));
        unsafe {
            if self.text.is_empty()
                && self.preview.is_empty()
                && self.composition.as_ref().is_none_or(|c| c.0.is_empty())
            {
                if let Some(pl) = &self.placeholder_layout {
                    let col = if self.enabled {
                        c.text_secondary
                    } else {
                        c.text_disabled
                    };
                    gfx.dc
                        .DrawTextLayout(o, pl, gfx.solid(col), D2D1_DRAW_TEXT_OPTIONS_NONE);
                }
            } else if let Some(l) = &self.layout {
                let fg = if self.enabled {
                    c.text_primary
                } else {
                    c.text_disabled
                };
                let (a, b) = self.selection();
                let sel = (a != b && self.composition.is_none())
                    .then(|| rect(o.x + self.x_of(a), o.y, o.x + self.x_of(b), o.y + lh));
                if let Some(sel) = sel {
                    gfx.fill_rect(
                        sel,
                        if self.focused {
                            c.selection_fill
                        } else {
                            c.selection_highlight
                        },
                    );
                }
                // With a preview the layout is drawn twice, clipped on each
                // side of where the preview starts, so text and preview
                // share one shaping pass but get their own colour.
                let split = (!self.preview.is_empty())
                    .then(|| o.x + self.x_of(self.preview_start()));
                if let Some(x) = split {
                    gfx.push_clip(rect(inner.left - 1.0, r.top, x, r.bottom));
                }
                gfx.dc
                    .DrawTextLayout(o, l, gfx.solid(fg), D2D1_DRAW_TEXT_OPTIONS_NONE);
                if let Some(x) = split {
                    gfx.pop_clip();
                    gfx.push_clip(rect(x, r.top, inner.right + 1.0, r.bottom));
                    gfx.dc.DrawTextLayout(
                        o,
                        l,
                        gfx.solid(c.text_tertiary),
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                    gfx.pop_clip();
                }
                // Selected text in white on the accent fill, drawn through a clip.
                if let (Some(sel), true) = (sel, self.focused) {
                    gfx.push_clip(sel);
                    gfx.dc.DrawTextLayout(
                        o,
                        l,
                        gfx.solid(crate::theme::rgba(0xFFFFFF, 1.0)),
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    );
                    gfx.pop_clip();
                }
            }
        }
        if self.focused && self.preview.is_empty() {
            let idle = dc.now - self.blink_epoch;
            let blink = unsafe { GetCaretBlinkTime() };
            let on = blink == u32::MAX
                || blink == 0
                || idle >= 15.0
                || ((idle / (blink as f64 / 1000.0)).floor() as i64) % 2 == 0;
            if on {
                let x = snap(o.x + self.x_of(self.caret_display_pos()), dc.scale);
                gfx.fill_rect(
                    rect(
                        x,
                        o.y + 1.0,
                        x + CARET_W.max(1.0 / dc.scale),
                        o.y + lh - 1.0,
                    ),
                    c.text_primary,
                );
            }
        }
        gfx.pop_clip();
        if dc.show_focus_ring(self.id) && self.style == TextFieldStyle::Embedded {
            dc.focus_ring(r, rad);
        }
        let _ = size::CONTROL_HEIGHT;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn w(s: &str) -> Vec<u16> {
        s.encode_utf16().collect()
    }

    #[test]
    fn word_navigation_handles_umlauts() {
        let t = w("Größe der Übersicht");
        assert_eq!(word_right(&t, 0), 6);
        assert_eq!(word_right(&t, 6), 10);
        assert_eq!(word_left(&t, t.len()), 10);
        assert_eq!(word_left(&t, 10), 6);
        assert_eq!(word_bounds(&t, 2), (0, 5));
    }

    #[test]
    fn preview_follows_the_text_and_stays_out_of_it() {
        let mut f = TextField::new("");
        f.set_text("Wie wird");
        f.set_preview(" das Wetter");
        let (shown, comp) = f.display_text();
        assert_eq!(String::from_utf16_lossy(&shown), "Wie wird das Wetter");
        assert_eq!(comp, None);
        assert_eq!(f.text(), "Wie wird");
        assert_eq!(f.preview_start(), 8);
        assert_eq!(f.caret_display_pos(), shown.len());
        f.set_preview("");
        assert_eq!(f.caret_display_pos(), 8);
    }

    #[test]
    fn sanitize_flattens_newlines() {
        assert_eq!(
            String::from_utf16_lossy(&sanitize("a\r\nb\tc\u{7}")),
            "a  b c"
        );
    }
}
