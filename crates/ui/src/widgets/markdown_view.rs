//! Renders pilotlight-markdown's block model with DirectWrite.
//!
//! Every top-level block is laid out into its own set of text layouts and
//! decorations, cached by block id and revision. While an answer streams in,
//! the Markdown document only changes its last block, so a token costs one
//! block re-layout, independent of the answer's length.

use pilotlight_markdown::{
    Alignment, Block, BlockId, CodeBlock, Inline, List, StreamingDocument, StyledText, Table,
    styled_text,
};
use windows::Win32::Graphics::Direct2D::{D2D1_DRAW_TEXT_OPTIONS_NONE, ID2D1SolidColorBrush};
use windows::Win32::Graphics::DirectWrite::*;
use windows::Win32::UI::Input::KeyboardAndMouse::VK_ESCAPE;
use windows::core::{Interface, Result};
use windows_numerics::Vector2;

use crate::clipboard;
use crate::gfx::{Gfx, Rect, RectExt, rect, v2, xywh};
use crate::metrics::now_s;
use crate::text::{self, Fonts, TextStyle, icon};
use crate::theme::Theme;
use crate::widget::{Action, Cursor, Cx, DrawCx, Input, PointerButton, Widget, WidgetId};
use crate::widgets::button::Button;
use crate::widgets::scroll_view::ScrollContent;
use crate::widgets::text_field::word_bounds;

/// Type and spacing of rendered Markdown (DIPs).
mod style {
    use super::*;
    pub const BODY: TextStyle =
        TextStyle::new(text::FONT_TEXT, 14.0, DWRITE_FONT_WEIGHT_NORMAL, 22.0);
    pub const H1: TextStyle =
        TextStyle::new(text::FONT_DISPLAY, 20.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, 28.0);
    pub const H2: TextStyle =
        TextStyle::new(text::FONT_DISPLAY, 17.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, 24.0);
    pub const H3: TextStyle =
        TextStyle::new(text::FONT_TEXT, 15.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, 22.0);
    pub const H4: TextStyle =
        TextStyle::new(text::FONT_TEXT, 14.0, DWRITE_FONT_WEIGHT_SEMI_BOLD, 22.0);
    pub const CODE_SIZE: f32 = 13.0;
    pub const CODE_LINE: f32 = 20.0;
    pub const INLINE_CODE_SIZE: f32 = 12.5;
    pub const PARA_GAP: f32 = 10.0;
    pub const TIGHT_GAP: f32 = 4.0;
    pub const MARKER_W: f32 = 20.0;
    pub const QUOTE_INDENT: f32 = 14.0;
    pub const CODE_PAD: f32 = 12.0;
    pub const CODE_HEADER: f32 = 32.0;
    pub const CELL_PAD_X: f32 = 10.0;
    pub const CELL_PAD_Y: f32 = 6.0;
}

/// Starts a paragraph that is drawn as a caption: small and dimmed, like the
/// model and cost under an answer. An invisible separator, removed before
/// layout, so it never shows or ends up in a copy.
pub const CAPTION_MARK: char = '\u{2063}';

struct MdFonts {
    body: IDWriteTextFormat,
    headings: [IDWriteTextFormat; 4],
    code: IDWriteTextFormat,
    caption: IDWriteTextFormat,
    /// Caption size, wrapping (`caption` is for single-line labels).
    note: IDWriteTextFormat,
    check: IDWriteTextFormat,
    mono: &'static str,
}

impl MdFonts {
    fn new(gfx: &Gfx) -> Result<Self> {
        let mono = text::mono_family(gfx);
        let code_style = TextStyle::new(
            mono,
            style::CODE_SIZE,
            DWRITE_FONT_WEIGHT_NORMAL,
            style::CODE_LINE,
        );
        let code = text::format_style(gfx, &code_style, true)?;
        // Long code lines break anywhere instead of overflowing the block.
        unsafe { code.SetWordWrapping(DWRITE_WORD_WRAPPING_EMERGENCY_BREAK)? };
        Ok(Self {
            body: text::format_style(gfx, &style::BODY, true)?,
            headings: [
                text::format_style(gfx, &style::H1, true)?,
                text::format_style(gfx, &style::H2, true)?,
                text::format_style(gfx, &style::H3, true)?,
                text::format_style(gfx, &style::H4, true)?,
            ],
            code,
            caption: text::format_style(gfx, &text::ramp::CAPTION, false)?,
            note: text::format_style(gfx, &text::ramp::CAPTION, true)?,
            check: text::format(gfx, text::FONT_ICONS, 10.0, DWRITE_FONT_WEIGHT_NORMAL)?,
            mono,
        })
    }
}

/// A selectable run of text.
struct TextItem {
    layout: IDWriteTextLayout,
    /// Position relative to the block's top-left corner.
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    text: Vec<u16>,
    /// (start, length, url) in UTF-16 units.
    links: Vec<(u32, u32, String)>,
    /// Inline-code ranges (start, length) and their backgrounds relative to the item.
    code_ranges: Vec<(u32, u32)>,
    code_bgs: Vec<Rect>,
    /// Separator before this item when copying a selection that spans items.
    sep: &'static str,
    /// List marker etc., copied when the selection includes the item start.
    prefix: String,
    secondary: bool,
    /// Drawn in the tertiary text colour (see [`CAPTION_MARK`]).
    caption: bool,
}

impl TextItem {
    fn rect(&self) -> Rect {
        xywh(self.x, self.y, self.w, self.h)
    }

    /// Size and inline-code boxes after the layout's width changed.
    fn remeasure(&mut self) {
        let m = text::metrics(&self.layout);
        self.w = m.layoutWidth;
        self.h = m.height;
        self.code_bgs.clear();
        for &(s, len) in &self.code_ranges {
            for hr in hit_rects(&self.layout, s, len) {
                // Inset vertically so the boxes of adjacent lines do not touch.
                self.code_bgs
                    .push(rect(hr.left, hr.top + 2.5, hr.right, hr.bottom - 2.5));
            }
        }
    }
}

enum Decor {
    CodeBox(Rect),
    QuoteBar(Rect),
    Divider(Rect),
    TableHeader(Rect),
    TableBorder(Rect),
    Marker {
        layout: IDWriteTextLayout,
        pos: Vector2,
        secondary: bool,
    },
    Check {
        r: Rect,
        glyph: Option<text::Label>,
    },
}

struct CodeHeader {
    lang: Option<IDWriteTextLayout>,
    lang_pos: Vector2,
    button: Button,
    /// Button rect relative to the block.
    button_rect: Rect,
    code: String,
    copied_at: Option<f64>,
}

#[derive(Default)]
struct BlockLayout {
    height: f32,
    before: f32,
    after: f32,
    /// `before` is the whole gap, not a minimum: a caption sits closer to
    /// its answer than paragraphs do to each other.
    snug: bool,
    texts: Vec<TextItem>,
    decor: Vec<Decor>,
    codes: Vec<CodeHeader>,
}

struct CachedBlock {
    id: BlockId,
    revision: u32,
    y: f32,
    layout: BlockLayout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct TextPos {
    block: usize,
    item: usize,
    offset: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SelMode {
    Char,
    Word,
    Item,
}

/// Re-layout cost, for streaming measurements.
#[derive(Clone, Copy, Debug, Default)]
pub struct LayoutStats {
    /// Layout passes that re-laid out at least one block.
    pub passes: u32,
    pub blocks_laid_out: u32,
    pub last_ms: f64,
    pub max_ms: f64,
    pub total_ms: f64,
}

/// Read-only Markdown with selection, links and code copy buttons.
/// Usually wrapped in a [`crate::widgets::ScrollView`].
pub struct MarkdownView {
    id: WidgetId,
    origin: Vector2,
    /// Content width (without padding).
    width: f32,
    /// left, top, right, bottom (DIPs).
    pad: [f32; 4],
    doc: StreamingDocument,
    cache: Vec<CachedBlock>,
    height: f32,
    fonts: Option<MdFonts>,
    link_brush: Option<ID2D1SolidColorBrush>,
    anchor: Option<TextPos>,
    focus_pos: Option<TextPos>,
    sel_mode: SelMode,
    /// Range selected by the double/triple click that started a word/item drag.
    sel_origin: Option<(TextPos, TextPos)>,
    selecting: bool,
    press_link: Option<(String, Vector2)>,
    active_button: Option<(usize, usize)>,
    focused: bool,
    stats: LayoutStats,
}

impl Default for MarkdownView {
    fn default() -> Self {
        Self::new()
    }
}

impl MarkdownView {
    pub fn new() -> Self {
        Self {
            id: WidgetId::next(),
            origin: v2(0.0, 0.0),
            width: 0.0,
            pad: [0.0; 4],
            doc: StreamingDocument::new(),
            cache: Vec::new(),
            height: 0.0,
            fonts: None,
            link_brush: None,
            anchor: None,
            focus_pos: None,
            sel_mode: SelMode::Char,
            sel_origin: None,
            selecting: false,
            press_link: None,
            active_button: None,
            focused: false,
            stats: LayoutStats::default(),
        }
    }

    /// Space around the content (left, top, right, bottom), e.g. to keep
    /// text clear of an overlay scrollbar.
    pub fn with_padding(mut self, left: f32, top: f32, right: f32, bottom: f32) -> Self {
        self.pad = [left, top, right, bottom];
        self
    }

    /// Appends streamed text; the view re-lays out the changed block on the next frame.
    pub fn push(&mut self, chunk: &str) {
        self.doc.push(chunk);
    }

    /// Marks the stream as complete (final, fix-up-free parse).
    pub fn finish(&mut self) {
        self.doc.finish();
    }

    /// Replaces the whole content with a complete document.
    pub fn set_markdown(&mut self, md: &str) {
        self.clear();
        self.doc.push(md);
        self.doc.finish();
    }

    pub fn clear(&mut self) {
        self.doc = StreamingDocument::new();
        self.cache.clear();
        self.clear_selection();
    }

    pub fn is_streaming(&self) -> bool {
        !self.doc.is_finished()
    }

    pub fn source(&self) -> &str {
        self.doc.source()
    }

    /// The whole answer as plain text.
    pub fn plain_text(&self) -> String {
        self.doc.to_plain_text()
    }

    /// Content height including padding.
    pub fn height(&self) -> f32 {
        self.height + self.pad[1] + self.pad[3]
    }

    pub fn stats(&self) -> LayoutStats {
        self.stats
    }

    pub fn clear_selection(&mut self) {
        self.anchor = None;
        self.focus_pos = None;
        self.sel_origin = None;
    }

    pub fn select_all(&mut self) {
        let Some(last_b) = self.cache.iter().rposition(|c| !c.layout.texts.is_empty()) else {
            return;
        };
        let first_b = self
            .cache
            .iter()
            .position(|c| !c.layout.texts.is_empty())
            .unwrap_or(0);
        let last_i = self.cache[last_b].layout.texts.len() - 1;
        let len = self.cache[last_b].layout.texts[last_i].text.len() as u32;
        self.anchor = Some(TextPos {
            block: first_b,
            item: 0,
            offset: 0,
        });
        self.focus_pos = Some(TextPos {
            block: last_b,
            item: last_i,
            offset: len,
        });
    }

    fn ordered_selection(&self) -> Option<(TextPos, TextPos)> {
        let (a, b) = (self.anchor?, self.focus_pos?);
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        (a != b).then_some((a, b))
    }

    /// Selected text with list markers, tabs between table cells and blank
    /// lines between blocks.
    pub fn selected_text(&self) -> Option<String> {
        let (a, b) = self.ordered_selection()?;
        let mut out = String::new();
        let mut first = true;
        for (bi, cb) in self
            .cache
            .iter()
            .enumerate()
            .take(b.block + 1)
            .skip(a.block)
        {
            for (ii, t) in cb.layout.texts.iter().enumerate() {
                let here = (bi, ii);
                if here < (a.block, a.item) || here > (b.block, b.item) {
                    continue;
                }
                let start = if here == (a.block, a.item) {
                    a.offset as usize
                } else {
                    0
                };
                let end = if here == (b.block, b.item) {
                    b.offset as usize
                } else {
                    t.text.len()
                };
                if !first {
                    out.push_str(if ii == 0 { "\n\n" } else { t.sep });
                }
                if start == 0 {
                    out.push_str(&t.prefix);
                }
                out.push_str(&String::from_utf16_lossy(&t.text[start.min(end)..end]));
                first = false;
            }
        }
        Some(out)
    }

    fn content_origin(&self) -> Vector2 {
        v2(self.origin.x + self.pad[0], self.origin.y + self.pad[1])
    }

    fn block_origin(&self, b: usize) -> Vector2 {
        let o = self.content_origin();
        v2(o.x, o.y + self.cache[b].y)
    }

    /// Nearest text position to a window point.
    fn hit(&self, p: Vector2) -> Option<TextPos> {
        let mut best: Option<(f32, usize, usize)> = None;
        for (bi, cb) in self.cache.iter().enumerate() {
            let o = self.block_origin(bi);
            // Blocks are sorted by y: once a block starts below the best
            // vertical distance, nothing later can win.
            if let Some((score, ..)) = best
                && o.y - p.y > score / 1000.0
            {
                break;
            }
            for (ii, t) in cb.layout.texts.iter().enumerate() {
                let r = t.rect().offset(o.x, o.y);
                let dy = if p.y < r.top {
                    r.top - p.y
                } else if p.y > r.bottom {
                    p.y - r.bottom
                } else {
                    0.0
                };
                let dx = if p.x < r.left {
                    r.left - p.x
                } else if p.x > r.right {
                    p.x - r.right
                } else {
                    0.0
                };
                let score = dy * 1000.0 + dx;
                if best.is_none_or(|(s, ..)| score < s) {
                    best = Some((score, bi, ii));
                }
            }
        }
        let (_, bi, ii) = best?;
        let o = self.block_origin(bi);
        let t = &self.cache[bi].layout.texts[ii];
        let (mut trailing, mut inside) = (Default::default(), Default::default());
        let mut m = DWRITE_HIT_TEST_METRICS::default();
        unsafe {
            t.layout
                .HitTestPoint(
                    p.x - o.x - t.x,
                    p.y - o.y - t.y,
                    &mut trailing,
                    &mut inside,
                    &mut m,
                )
                .ok()?
        };
        let off = m.textPosition + if trailing.as_bool() { m.length } else { 0 };
        Some(TextPos {
            block: bi,
            item: ii,
            offset: off.min(t.text.len() as u32),
        })
    }

    fn link_at(&self, p: Vector2) -> Option<String> {
        for (bi, cb) in self.cache.iter().enumerate() {
            let o = self.block_origin(bi);
            if p.y < o.y || p.y > o.y + cb.layout.height {
                continue;
            }
            for t in &cb.layout.texts {
                if t.links.is_empty() || !t.rect().offset(o.x, o.y).contains(p) {
                    continue;
                }
                let (mut trailing, mut inside) = (Default::default(), Default::default());
                let mut m = DWRITE_HIT_TEST_METRICS::default();
                unsafe {
                    if t.layout
                        .HitTestPoint(
                            p.x - o.x - t.x,
                            p.y - o.y - t.y,
                            &mut trailing,
                            &mut inside,
                            &mut m,
                        )
                        .is_err()
                        || !inside.as_bool()
                    {
                        continue;
                    }
                }
                let pos = m.textPosition;
                if let Some((_, _, url)) = t.links.iter().find(|(s, l, _)| pos >= *s && pos < s + l)
                {
                    return Some(url.clone());
                }
            }
        }
        None
    }

    fn over_text(&self, p: Vector2) -> bool {
        self.cache.iter().enumerate().any(|(bi, cb)| {
            let o = self.block_origin(bi);
            cb.layout
                .texts
                .iter()
                .any(|t| t.rect().offset(o.x, o.y).contains(p))
        })
    }

    fn word_range(&self, p: TextPos) -> (TextPos, TextPos) {
        let t = &self.cache[p.block].layout.texts[p.item];
        let (a, b) = word_bounds(&t.text, p.offset as usize);
        (
            TextPos {
                offset: a as u32,
                ..p
            },
            TextPos {
                offset: b as u32,
                ..p
            },
        )
    }

    fn item_range(&self, p: TextPos) -> (TextPos, TextPos) {
        let len = self.cache[p.block].layout.texts[p.item].text.len() as u32;
        (TextPos { offset: 0, ..p }, TextPos { offset: len, ..p })
    }

    fn extend_selection(&mut self, p: TextPos) {
        match (self.sel_mode, self.sel_origin) {
            (SelMode::Char, _) | (_, None) => self.focus_pos = Some(p),
            (mode, Some((oa, ob))) => {
                let (a, b) = if mode == SelMode::Word {
                    self.word_range(p)
                } else {
                    self.item_range(p)
                };
                if p < oa {
                    self.anchor = Some(ob);
                    self.focus_pos = Some(a);
                } else {
                    self.anchor = Some(oa);
                    self.focus_pos = Some(b.max(ob));
                }
            }
        }
    }

    fn copy_selection(&self, cx: &mut Cx) -> bool {
        match self.selected_text() {
            Some(t) => {
                let _ = clipboard::set_text(&t);
                cx.emit(Action::Copied(self.id));
                true
            }
            None => false,
        }
    }

    // ------------------------------------------------------------ layout

    fn relayout(&mut self, width: f32, cx: &mut Cx) -> Result<()> {
        if self.fonts.is_none() {
            self.fonts = Some(MdFonts::new(cx.gfx)?);
        }
        if self.link_brush.is_none() {
            self.link_brush = Some(cx.gfx.new_brush(cx.theme.c.accent_text)?);
        }
        if (width - self.width).abs() > 0.01 {
            self.width = width;
            self.cache.clear();
        }
        let t0 = now_s();
        let mut laid = 0u32;
        let blocks = self.doc.blocks();
        for (i, db) in blocks.iter().enumerate() {
            if let Some(c) = self.cache.get(i)
                && c.id == db.id
                && c.revision == db.revision
            {
                continue;
            }
            // Keep the copy buttons of a re-laid-out block (hover state, "Kopiert").
            let old_buttons: Vec<(Button, Option<f64>)> = match self.cache.get_mut(i) {
                Some(c) if c.id == db.id => c
                    .layout
                    .codes
                    .drain(..)
                    .map(|h| (h.button, h.copied_at))
                    .collect(),
                _ => Vec::new(),
            };
            let mut out = BlockLayout::default();
            {
                let mut lx = Lx {
                    gfx: cx.gfx,
                    fonts: cx.fonts,
                    f: self.fonts.as_ref().unwrap(),
                    link: self.link_brush.as_ref().unwrap(),
                    out: &mut out,
                    old_buttons,
                    list_depth: 0,
                };
                let (before, after) = spacing(&db.block);
                let h = lx.block(&db.block, 0.0, width, 0.0, false, "\n\n")?;
                lx.out.height = h;
                lx.out.before = before;
                lx.out.after = after;
                lx.out.snug = is_caption(&db.block);
            }
            let cb = CachedBlock {
                id: db.id,
                revision: db.revision,
                y: 0.0,
                layout: out,
            };
            if i < self.cache.len() {
                self.cache[i] = cb;
            } else {
                self.cache.push(cb);
            }
            laid += 1;
        }
        self.cache.truncate(blocks.len());
        if laid > 0 {
            let ms = (now_s() - t0) * 1000.0;
            self.stats.passes += 1;
            self.stats.blocks_laid_out += laid;
            self.stats.last_ms = ms;
            self.stats.max_ms = self.stats.max_ms.max(ms);
            self.stats.total_ms += ms;
            // A selection may point past a block that shrank.
            for p in [&mut self.anchor, &mut self.focus_pos] {
                if let Some(pos) = p
                    && (pos.block >= self.cache.len()
                        || pos.item >= self.cache[pos.block].layout.texts.len())
                {
                    *p = None;
                }
            }
        }
        // Positions: cheap, so always recomputed.
        let mut y = 0.0f32;
        let mut prev_after = 0.0f32;
        for (i, c) in self.cache.iter_mut().enumerate() {
            if i > 0 {
                y += if c.layout.snug {
                    c.layout.before
                } else {
                    prev_after.max(c.layout.before)
                };
            }
            c.y = y;
            y += c.layout.height;
            prev_after = c.layout.after;
        }
        self.height = y.ceil();
        Ok(())
    }
}

/// The text of a caption paragraph without its mark; `None` for any other.
fn caption_text(inl: &[Inline]) -> Option<StyledText> {
    let mut st = styled_text(inl);
    if !st.text.starts_with(CAPTION_MARK) {
        return None;
    }
    let n = CAPTION_MARK.len_utf8();
    st.text.drain(..n);
    for sp in &mut st.spans {
        sp.range = sp.range.start.saturating_sub(n)..sp.range.end.saturating_sub(n);
    }
    st.spans.retain(|sp| !sp.range.is_empty());
    Some(st)
}

fn is_caption(b: &Block) -> bool {
    matches!(b, Block::Paragraph(inl) if matches!(inl.first(), Some(Inline::Text(t)) if t.starts_with(CAPTION_MARK)))
}

impl MarkdownView {
    /// Markdown for a caption paragraph, one line per entry. The lines are
    /// plain text: Markdown characters in them are escaped.
    pub fn caption_markdown(lines: &[String]) -> String {
        let escaped: Vec<String> = lines
            .iter()
            .map(|l| {
                let mut out = String::with_capacity(l.len());
                for c in l.chars() {
                    if c.is_ascii_punctuation() {
                        out.push('\\');
                    }
                    out.push(c);
                }
                out
            })
            .collect();
        format!("{CAPTION_MARK}{}", escaped.join("\\\n"))
    }
}

/// Space before and after a top-level block.
fn spacing(b: &Block) -> (f32, f32) {
    if is_caption(b) {
        // Close under the answer it describes.
        return (6.0, style::PARA_GAP);
    }
    match b {
        Block::Heading { level: 1, .. } => (20.0, 8.0),
        Block::Heading { level: 2, .. } => (18.0, 6.0),
        Block::Heading { .. } => (14.0, 4.0),
        Block::CodeBlock(_) | Block::Table(_) => (12.0, 12.0),
        Block::Rule => (14.0, 14.0),
        _ => (style::PARA_GAP, style::PARA_GAP),
    }
}

/// Converts UTF-8 text to UTF-16 plus a byte -> UTF-16 offset map.
fn utf16_map(s: &str) -> (Vec<u16>, Vec<u32>) {
    let mut w = Vec::with_capacity(s.len());
    let mut map = vec![0u32; s.len() + 1];
    for (bi, c) in s.char_indices() {
        map[bi] = w.len() as u32;
        let mut buf = [0u16; 2];
        w.extend_from_slice(c.encode_utf16(&mut buf));
    }
    map[s.len()] = w.len() as u32;
    // Interior bytes of multi-byte characters never start a span, but keep the map monotonic.
    for i in 1..map.len() {
        if map[i] < map[i - 1] {
            map[i] = map[i - 1];
        }
    }
    (w, map)
}

fn range(start: u32, len: u32) -> DWRITE_TEXT_RANGE {
    DWRITE_TEXT_RANGE {
        startPosition: start,
        length: len,
    }
}

/// Where a run of text goes inside its block, and how it copies.
#[derive(Clone, Copy)]
struct Place {
    x: f32,
    y: f32,
    w: f32,
    secondary: bool,
    sep: &'static str,
}

/// Layout pass state for one top-level block.
struct Lx<'a> {
    gfx: &'a Gfx,
    fonts: &'a Fonts,
    f: &'a MdFonts,
    link: &'a ID2D1SolidColorBrush,
    out: &'a mut BlockLayout,
    old_buttons: Vec<(Button, Option<f64>)>,
    list_depth: usize,
}

impl Lx<'_> {
    fn text(&mut self, st: &StyledText, fmt: &IDWriteTextFormat, at: Place) -> Result<f32> {
        let Place {
            x,
            y,
            w,
            secondary,
            sep,
        } = at;
        let (wtext, map) = utf16_map(&st.text);
        let layout = unsafe {
            self.gfx
                .dwrite
                .CreateTextLayout(&wtext, fmt, w.max(1.0), 1.0e6)?
        };
        let l1: IDWriteTextLayout1 = layout.cast()?;
        let mut links = Vec::new();
        let mut code_ranges = Vec::new();
        let heading_weight = unsafe { fmt.GetFontWeight() };
        unsafe {
            for sp in &st.spans {
                let (s, e) = (map[sp.range.start], map[sp.range.end]);
                if e <= s {
                    continue;
                }
                let r = range(s, e - s);
                if sp.style.strong {
                    let bold = if heading_weight.0 >= DWRITE_FONT_WEIGHT_SEMI_BOLD.0 {
                        DWRITE_FONT_WEIGHT_BOLD
                    } else {
                        DWRITE_FONT_WEIGHT_SEMI_BOLD
                    };
                    layout.SetFontWeight(bold, r)?;
                }
                if sp.style.emphasis {
                    layout.SetFontStyle(DWRITE_FONT_STYLE_ITALIC, r)?;
                }
                if sp.style.strike {
                    layout.SetStrikethrough(true, r)?;
                }
                if sp.style.code {
                    layout.SetFontFamilyName(&windows::core::HSTRING::from(self.f.mono), r)?;
                    layout.SetFontSize(style::INLINE_CODE_SIZE, r)?;
                    // Room for the rounded background on both sides.
                    if e - s == 1 {
                        l1.SetCharacterSpacing(3.0, 3.0, 0.0, r)?;
                    } else {
                        l1.SetCharacterSpacing(3.0, 0.0, 0.0, range(s, 1))?;
                        l1.SetCharacterSpacing(0.0, 3.0, 0.0, range(e - 1, 1))?;
                    }
                    code_ranges.push((s, e - s));
                }
                if let Some(li) = sp.link {
                    layout.SetDrawingEffect(self.link, r)?;
                    layout.SetUnderline(true, r)?;
                    links.push((s, e - s, st.links[li].clone()));
                }
            }
        }
        let mut item = TextItem {
            layout,
            x,
            y,
            w: 0.0,
            h: 0.0,
            text: wtext,
            links,
            code_ranges,
            code_bgs: Vec::new(),
            sep,
            prefix: String::new(),
            secondary,
            caption: false,
        };
        item.remeasure();
        let h = item.h;
        self.out.texts.push(item);
        Ok(h)
    }

    fn inlines(&mut self, inl: &[Inline], fmt: &IDWriteTextFormat, at: Place) -> Result<f32> {
        let st = styled_text(inl);
        if st.text.is_empty() {
            return Ok(0.0);
        }
        self.text(&st, fmt, at)
    }

    /// Lays out `b` at (x, y) relative to the block; returns its height.
    fn block(
        &mut self,
        b: &Block,
        x: f32,
        w: f32,
        y: f32,
        secondary: bool,
        sep: &'static str,
    ) -> Result<f32> {
        match b {
            Block::Paragraph(inl) => {
                let at = Place {
                    x,
                    y,
                    w,
                    secondary,
                    sep,
                };
                if let Some(st) = caption_text(inl) {
                    let fmt = self.f.note.clone();
                    let h = self.text(&st, &fmt, at)?;
                    if let Some(item) = self.out.texts.last_mut() {
                        item.caption = true;
                    }
                    return Ok(h);
                }
                let fmt = self.f.body.clone();
                self.inlines(inl, &fmt, at)
            }
            Block::Heading { level, content } => {
                let fmt = self.f.headings[(*level as usize).clamp(1, 4) - 1].clone();
                self.inlines(
                    content,
                    &fmt,
                    Place {
                        x,
                        y,
                        w,
                        secondary,
                        sep,
                    },
                )
            }
            Block::List(list) => self.list(list, x, w, y, secondary),
            Block::CodeBlock(cb) => self.code(cb, x, w, y),
            Block::Quote(children) => {
                let start = y;
                let h = self.children(
                    children,
                    x + style::QUOTE_INDENT,
                    w - style::QUOTE_INDENT,
                    y,
                    true,
                    false,
                )?;
                self.out.decor.push(Decor::QuoteBar(rect(
                    x + 1.0,
                    start + 2.0,
                    x + 4.0,
                    start + h.max(22.0) - 2.0,
                )));
                Ok(h.max(22.0))
            }
            Block::Rule => {
                self.out
                    .decor
                    .push(Decor::Divider(rect(x, y, x + w, y + 1.0)));
                Ok(1.0)
            }
            Block::Table(t) => self.table(t, x, w, y, secondary),
        }
    }

    /// Consecutive blocks inside a container (quote, list item).
    fn children(
        &mut self,
        blocks: &[Block],
        x: f32,
        w: f32,
        y0: f32,
        secondary: bool,
        tight: bool,
    ) -> Result<f32> {
        let mut y = y0;
        let mut prev_after = 0.0f32;
        for (i, b) in blocks.iter().enumerate() {
            let (before, after) = spacing(b);
            if i > 0 {
                y += if tight {
                    style::TIGHT_GAP
                } else {
                    prev_after.max(before).min(12.0)
                };
            }
            let sep = if i == 0 { "\n" } else { "\n\n" };
            y += self.block(b, x, w, y, secondary, sep)?;
            prev_after = after;
        }
        Ok(y - y0)
    }

    fn list(&mut self, list: &List, x: f32, w: f32, y0: f32, secondary: bool) -> Result<f32> {
        let depth = self.list_depth;
        self.list_depth += 1;
        let ordered = list.start.is_some();
        let first_n = list.start.unwrap_or(1);
        let has_tasks = list.items.iter().any(|i| i.task.is_some());
        // Marker column: wide enough for the longest number ("10.").
        let mut marker_w = style::MARKER_W;
        if ordered {
            let last = first_n + list.items.len().saturating_sub(1) as u64;
            let l = text::label(self.gfx, &self.f.body, &format!("{last}."))?;
            marker_w = marker_w.max(l.width + 7.0);
        }
        if has_tasks {
            marker_w = marker_w.max(24.0);
        }
        let mut y = y0;
        for (i, item) in list.items.iter().enumerate() {
            if i > 0 {
                y += if list.tight {
                    style::TIGHT_GAP
                } else {
                    style::PARA_GAP
                };
            }
            let first_text = self.out.texts.len();
            let cx = x + marker_w;
            let h = self.children(&item.blocks, cx, w - marker_w, y, secondary, list.tight)?;
            let h = h.max(22.0);
            // Align the marker with the first line of the item's first text.
            let line_y = self.out.texts.get(first_text).map_or(y, |t| t.y);
            let prefix_indent = "  ".repeat(depth);
            match item.task {
                Some(checked) => {
                    let s = 14.0;
                    let glyph = if checked {
                        Some(text::label(self.gfx, &self.f.check, icon::CHECK)?)
                    } else {
                        None
                    };
                    self.out.decor.push(Decor::Check {
                        r: xywh(x + 2.0, line_y + (22.0 - s) / 2.0, s, s),
                        glyph,
                    });
                    if let Some(t) = self.out.texts.get_mut(first_text) {
                        t.prefix = format!("{prefix_indent}{} ", if checked { '☑' } else { '☐' });
                    }
                }
                None => {
                    let (marker, mx) = if ordered {
                        let s = format!("{}.", first_n + i as u64);
                        let l = text::label(self.gfx, &self.f.body, &s)?;
                        let mx = x + marker_w - 7.0 - l.width;
                        (s, (l, mx))
                    } else {
                        let s = ["•", "◦", "▪"][depth % 3].to_string();
                        let l = text::label(self.gfx, &self.f.body, &s)?;
                        let mx = x + 4.0 + (8.0 - l.width) / 2.0;
                        (s, (l, mx))
                    };
                    let (l, mx) = mx;
                    // Labels use the body format with its uniform line height,
                    // so the marker shares the baseline of the text line.
                    let ly = line_y;
                    self.out.decor.push(Decor::Marker {
                        layout: l.layout,
                        pos: v2(mx, ly),
                        secondary: true,
                    });
                    if let Some(t) = self.out.texts.get_mut(first_text) {
                        let m = if ordered { marker } else { "•".into() };
                        t.prefix = format!("{prefix_indent}{m} ");
                    }
                }
            }
            if let Some(t) = self.out.texts.get_mut(first_text)
                && i > 0
            {
                t.sep = "\n";
            }
            y += h;
        }
        self.list_depth -= 1;
        Ok(y - y0)
    }

    fn code(&mut self, cb: &CodeBlock, x: f32, w: f32, y0: f32) -> Result<f32> {
        let pad = style::CODE_PAD;
        let lang = match &cb.lang {
            Some(l) if !l.is_empty() => Some(text::label(self.gfx, &self.f.caption, l)?),
            _ => None,
        };
        let (mut button, copied_at) = if self.old_buttons.is_empty() {
            (
                Button::new(pilotlight_core::tr!("Kopieren", "Copy"))
                    .with_icon(icon::COPY)
                    .with_style(crate::widgets::ButtonStyle::Subtle)
                    .compact(),
                None,
            )
        } else {
            self.old_buttons.remove(0)
        };
        let (bw, bh) = button.preferred_size(self.gfx, self.fonts)?;
        let button_rect = xywh(
            x + w - 6.0 - bw,
            y0 + (style::CODE_HEADER - bh) / 2.0,
            bw,
            bh,
        );
        let text_y = y0 + style::CODE_HEADER;
        let code_text = if cb.text.is_empty() {
            " "
        } else {
            cb.text.as_str()
        };
        let st = StyledText {
            text: code_text.to_string(),
            spans: Vec::new(),
            links: Vec::new(),
        };
        let fmt = self.f.code.clone();
        let h = self.text(
            &st,
            &fmt,
            Place {
                x: x + pad,
                y: text_y,
                w: w - 2.0 * pad,
                secondary: false,
                sep: "\n\n",
            },
        )?;
        let total = style::CODE_HEADER + h + pad;
        // The box goes first so it is drawn under the text.
        self.out
            .decor
            .insert(0, Decor::CodeBox(xywh(x, y0, w, total)));
        let lang_pos = v2(x + pad, y0 + (style::CODE_HEADER - 16.0) / 2.0);
        self.out.codes.push(CodeHeader {
            lang: lang.map(|l| l.layout),
            lang_pos,
            button,
            button_rect,
            code: cb.text.clone(),
            copied_at,
        });
        Ok(total)
    }

    fn table(&mut self, t: &Table, x: f32, w: f32, y0: f32, secondary: bool) -> Result<f32> {
        let ncols = t
            .header
            .len()
            .max(t.rows.iter().map(|r| r.len()).max().unwrap_or(0))
            .max(1);
        let rows: Vec<(&[Vec<Inline>], bool)> = std::iter::once((t.header.as_slice(), true))
            .chain(t.rows.iter().map(|r| (r.as_slice(), false)))
            .collect();
        let (px, py) = (style::CELL_PAD_X, style::CELL_PAD_Y);
        // Lay every cell out unconstrained first: natural and minimum column
        // widths come from the styled text (inline code is wider than body text).
        let fmt = self.f.body.clone();
        let mut nat = vec![0.0f32; ncols];
        let mut min = vec![0.0f32; ncols];
        let mut cells: Vec<Vec<Option<usize>>> = Vec::with_capacity(rows.len());
        for (row, header) in &rows {
            let mut r = vec![None; ncols];
            for (c, slot) in r.iter_mut().enumerate() {
                let st = row.get(c).map(|cell| styled_text(cell)).unwrap_or_default();
                if st.text.is_empty() {
                    continue;
                }
                let sep = if c == 0 { "\n" } else { "\t" };
                self.text(
                    &st,
                    &fmt,
                    Place {
                        x: 0.0,
                        y: 0.0,
                        w: 1.0e5,
                        secondary,
                        sep,
                    },
                )?;
                let idx = self.out.texts.len() - 1;
                let item = &mut self.out.texts[idx];
                unsafe {
                    if *header {
                        item.layout.SetFontWeight(
                            DWRITE_FONT_WEIGHT_SEMI_BOLD,
                            range(0, item.text.len() as u32),
                        )?;
                    }
                    let m = text::metrics(&item.layout);
                    nat[c] = nat[c].max(m.widthIncludingTrailingWhitespace.ceil() + 2.0 * px);
                    min[c] = min[c].max(item.layout.DetermineMinWidth()?.ceil() + 2.0 * px);
                }
                *slot = Some(idx);
            }
            cells.push(r);
        }
        let (sum_nat, sum_min): (f32, f32) = (nat.iter().sum(), min.iter().sum());
        let widths: Vec<f32> = if sum_nat <= w {
            nat.clone()
        } else if sum_min >= w {
            min.clone()
        } else {
            // Shrink every column in proportion to how much it can give.
            let extra = w - sum_min;
            let flex: f32 = nat
                .iter()
                .zip(&min)
                .map(|(n, m)| n - m)
                .sum::<f32>()
                .max(1.0);
            nat.iter()
                .zip(&min)
                .map(|(n, m)| m + extra * (n - m) / flex)
                .collect()
        };
        let table_w: f32 = widths.iter().sum::<f32>().min(w);
        let decor_start = self.out.decor.len();
        let mut y = y0;
        for (ri, ((_, header), row)) in rows.iter().zip(&cells).enumerate() {
            let mut cx = x;
            let mut row_h = 22.0f32;
            for (c, cw) in widths.iter().enumerate() {
                if let Some(idx) = row[c] {
                    let item = &mut self.out.texts[idx];
                    let align = match t.alignments.get(c) {
                        Some(Alignment::Center) => DWRITE_TEXT_ALIGNMENT_CENTER,
                        Some(Alignment::Right) => DWRITE_TEXT_ALIGNMENT_TRAILING,
                        _ => DWRITE_TEXT_ALIGNMENT_LEADING,
                    };
                    unsafe {
                        item.layout.SetMaxWidth((cw - 2.0 * px).max(1.0))?;
                        item.layout.SetTextAlignment(align)?;
                    }
                    item.x = cx + px;
                    item.y = y + py;
                    item.remeasure();
                    row_h = row_h.max(item.h);
                }
                cx += cw;
            }
            let row_total = row_h + 2.0 * py;
            if *header {
                self.out.decor.insert(
                    decor_start,
                    Decor::TableHeader(xywh(x, y, table_w, row_total)),
                );
            } else if ri > 0 {
                self.out
                    .decor
                    .push(Decor::Divider(rect(x, y, x + table_w, y + 1.0)));
            }
            y += row_total;
        }
        self.out
            .decor
            .push(Decor::TableBorder(rect(x, y0, x + table_w, y)));
        Ok(y - y0)
    }
}

fn hit_rects(layout: &IDWriteTextLayout, start: u32, len: u32) -> Vec<Rect> {
    let mut n = 0u32;
    unsafe {
        let _ = layout.HitTestTextRange(start, len, 0.0, 0.0, None, &mut n);
        if n == 0 {
            return Vec::new();
        }
        let mut m = vec![DWRITE_HIT_TEST_METRICS::default(); n as usize];
        if layout
            .HitTestTextRange(start, len, 0.0, 0.0, Some(&mut m), &mut n)
            .is_err()
        {
            return Vec::new();
        }
        m[..n as usize]
            .iter()
            .map(|h| xywh(h.left, h.top, h.width, h.height))
            .collect()
    }
}

impl ScrollContent for MarkdownView {
    fn measure(&mut self, width: f32, cx: &mut Cx) -> f32 {
        let inner = (width - self.pad[0] - self.pad[2]).max(40.0);
        if let Err(e) = self.relayout(inner, cx) {
            eprintln!("markdown layout failed: {e:?}");
        }
        self.height()
    }

    fn set_origin(&mut self, origin: Vector2) {
        self.origin = origin;
    }
}

impl Widget for MarkdownView {
    fn id(&self) -> WidgetId {
        self.id
    }

    fn bounds(&self) -> Rect {
        xywh(
            self.origin.x,
            self.origin.y,
            self.width + self.pad[0] + self.pad[2],
            self.height(),
        )
    }

    fn focusable(&self) -> bool {
        true
    }

    fn input(&mut self, e: &Input, cx: &mut Cx) -> bool {
        match e {
            Input::PointerDown {
                pos,
                button: PointerButton::Primary,
                clicks,
                mods,
                ..
            } => {
                let co = self.content_origin();
                for (bi, cb) in self.cache.iter_mut().enumerate() {
                    let o = v2(co.x, co.y + cb.y);
                    for (hi, h) in cb.layout.codes.iter_mut().enumerate() {
                        if h.button_rect.offset(o.x, o.y).contains(*pos) {
                            h.button.input(e, cx);
                            self.active_button = Some((bi, hi));
                            return true;
                        }
                    }
                }
                self.press_link = self.link_at(*pos).map(|u| (u, *pos));
                let Some(p) = self.hit(*pos) else {
                    return false;
                };
                match clicks {
                    2 => {
                        let (a, b) = self.word_range(p);
                        self.sel_mode = SelMode::Word;
                        self.sel_origin = Some((a, b));
                        self.anchor = Some(a);
                        self.focus_pos = Some(b);
                    }
                    3 => {
                        let (a, b) = self.item_range(p);
                        self.sel_mode = SelMode::Item;
                        self.sel_origin = Some((a, b));
                        self.anchor = Some(a);
                        self.focus_pos = Some(b);
                    }
                    _ => {
                        self.sel_mode = SelMode::Char;
                        self.sel_origin = None;
                        if !(mods.shift && self.anchor.is_some()) {
                            self.anchor = Some(p);
                        }
                        self.focus_pos = Some(p);
                    }
                }
                self.selecting = true;
                cx.request_focus(self.id);
                cx.redraw();
                true
            }
            Input::PointerMove { pos, .. } => {
                // Code buttons track hover themselves.
                for cb in self.cache.iter_mut() {
                    for h in cb.layout.codes.iter_mut() {
                        h.button.input(e, cx);
                    }
                }
                if self.selecting {
                    if let Some(p) = self.hit(*pos) {
                        self.extend_selection(p);
                        cx.redraw();
                    }
                    if self
                        .press_link
                        .as_ref()
                        .is_some_and(|(_, p0)| (p0.x - pos.x).abs() + (p0.y - pos.y).abs() > 4.0)
                    {
                        self.press_link = None;
                    }
                    cx.set_cursor(Cursor::IBeam);
                } else if self.link_at(*pos).is_some() {
                    cx.set_cursor(Cursor::Hand);
                } else if self.over_text(*pos) {
                    cx.set_cursor(Cursor::IBeam);
                }
                true
            }
            Input::PointerUp { .. } => {
                if let Some((bi, hi)) = self.active_button.take() {
                    if let Some(h) = self
                        .cache
                        .get_mut(bi)
                        .and_then(|c| c.layout.codes.get_mut(hi))
                    {
                        h.button.input(e, cx);
                        let bid = h.button.id();
                        if cx.out.actions.last() == Some(&Action::Clicked(bid)) {
                            cx.out.actions.pop();
                            let _ = clipboard::set_text(&h.code);
                            h.copied_at = Some(cx.now);
                            h.button.set_text(pilotlight_core::tr!("Kopiert", "Copied"));
                            h.button.set_glyph(Some(icon::CHECK));
                            cx.emit(Action::Copied(self.id));
                        }
                    }
                    return true;
                }
                self.selecting = false;
                if let Some((url, _)) = self.press_link.take() {
                    self.clear_selection();
                    if clipboard::open_url(&url) {
                        cx.emit(Action::LinkOpened(url));
                    }
                }
                cx.redraw();
                true
            }
            Input::PointerLeave => {
                for cb in self.cache.iter_mut() {
                    for h in cb.layout.codes.iter_mut() {
                        h.button.input(e, cx);
                    }
                }
                true
            }
            Input::KeyDown { key, mods, .. } => {
                if mods.ctrl_only() && *key == 0x43 {
                    return self.copy_selection(cx);
                }
                if mods.ctrl_only() && *key == 0x41 {
                    self.select_all();
                    cx.redraw();
                    return true;
                }
                if *key == VK_ESCAPE.0 && self.ordered_selection().is_some() {
                    self.clear_selection();
                    cx.redraw();
                    return true;
                }
                false
            }
            _ => false,
        }
    }

    fn focus_changed(&mut self, focused: bool, cx: &mut Cx) {
        self.focused = focused;
        cx.redraw();
    }

    fn update(&mut self, cx: &mut Cx) {
        for cb in self.cache.iter_mut() {
            for h in cb.layout.codes.iter_mut() {
                h.button.update(cx);
                if let Some(t) = h.copied_at {
                    if cx.now - t >= 1.5 {
                        h.copied_at = None;
                        h.button.set_text(pilotlight_core::tr!("Kopieren", "Copy"));
                        h.button.set_glyph(Some(icon::COPY));
                        cx.redraw();
                    } else {
                        cx.wake_at(t + 1.5);
                    }
                }
            }
        }
    }

    fn draw(&mut self, dc: &DrawCx) -> Result<()> {
        let (gfx, th) = (dc.gfx, dc.theme);
        if let Some(b) = &self.link_brush {
            unsafe { b.SetColor(&th.c.accent_text) };
        }
        let sel = self.ordered_selection();
        let vp = dc.viewport;
        for bi in 0..self.cache.len() {
            let o = self.block_origin(bi);
            let cb = &mut self.cache[bi];
            let block_rect = xywh(o.x, o.y, self.width, cb.layout.height);
            if !block_rect.intersects(&vp) {
                continue;
            }
            for d in &cb.layout.decor {
                draw_decor(dc, th, d, o, false);
            }
            for (ii, t) in cb.layout.texts.iter().enumerate() {
                let to = v2(o.x + t.x, o.y + t.y);
                if !xywh(to.x, to.y, t.w, t.h).intersects(&vp) {
                    continue;
                }
                for r in &t.code_bgs {
                    gfx.fill_rrect(r.offset(to.x, to.y), 4.0, th.c.code_fill);
                }
                if let Some((a, b)) = sel {
                    let here = (bi, ii);
                    if here >= (a.block, a.item) && here <= (b.block, b.item) {
                        let s = if here == (a.block, a.item) {
                            a.offset
                        } else {
                            0
                        };
                        let e = if here == (b.block, b.item) {
                            b.offset
                        } else {
                            t.text.len() as u32
                        };
                        if e > s {
                            let col = if self.focused {
                                th.c.selection_highlight
                            } else {
                                crate::theme::fade(th.c.selection_highlight, 0.6)
                            };
                            for r in hit_rects(&t.layout, s, e - s) {
                                gfx.fill_rect(r.offset(to.x, to.y), col);
                            }
                        }
                    }
                }
                let col = if t.caption {
                    th.c.text_tertiary
                } else if t.secondary {
                    th.c.text_secondary
                } else {
                    th.c.text_primary
                };
                unsafe {
                    gfx.dc.DrawTextLayout(
                        to,
                        &t.layout,
                        gfx.solid(col),
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    )
                };
            }
            for d in &cb.layout.decor {
                draw_decor(dc, th, d, o, true);
            }
            for h in cb.layout.codes.iter_mut() {
                if let Some(l) = &h.lang {
                    unsafe {
                        gfx.dc.DrawTextLayout(
                            v2(o.x + h.lang_pos.x, o.y + h.lang_pos.y),
                            l,
                            gfx.solid(th.c.text_secondary),
                            D2D1_DRAW_TEXT_OPTIONS_NONE,
                        )
                    };
                }
                h.button.set_rect(h.button_rect.offset(o.x, o.y));
                h.button.draw(dc)?;
            }
        }
        Ok(())
    }
}

fn draw_decor(dc: &DrawCx, th: &Theme, d: &Decor, o: Vector2, foreground: bool) {
    let gfx = dc.gfx;
    match (d, foreground) {
        (Decor::CodeBox(r), false) => {
            let r = r.offset(o.x, o.y);
            gfx.fill_rrect(r, 6.0, th.c.code_block_fill);
            gfx.stroke_rrect(r, 6.0, th.c.code_block_stroke, 1.0);
        }
        (Decor::QuoteBar(r), false) => gfx.fill_rrect(r.offset(o.x, o.y), 1.5, th.c.accent_fill),
        (Decor::Divider(r), false) => gfx.fill_rect(r.offset(o.x, o.y), th.c.divider),
        (Decor::TableHeader(r), false) => {
            let r = r.offset(o.x, o.y);
            // Only the top corners are rounded: clip the rounded fill to the header row.
            gfx.push_clip(r);
            gfx.fill_rrect(
                rect(r.left, r.top, r.right, r.bottom + 8.0),
                6.0,
                th.c.card_fill_secondary,
            );
            gfx.pop_clip();
            gfx.fill_rect(
                rect(r.left, r.bottom - 1.0, r.right, r.bottom),
                th.c.divider,
            );
        }
        (Decor::TableBorder(r), false) => {
            gfx.stroke_rrect(r.offset(o.x, o.y), 6.0, th.c.control_stroke_secondary, 1.0)
        }
        (
            Decor::Marker {
                layout,
                pos,
                secondary,
            },
            true,
        ) => {
            let col = if *secondary {
                th.c.text_secondary
            } else {
                th.c.text_primary
            };
            unsafe {
                gfx.dc.DrawTextLayout(
                    v2(o.x + pos.x, o.y + pos.y),
                    layout,
                    gfx.solid(col),
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                )
            };
        }
        (Decor::Check { r, glyph }, true) => {
            let r = r.offset(o.x, o.y);
            if let Some(l) = glyph {
                gfx.fill_rrect(r, 3.0, th.c.accent_fill);
                let p = v2(
                    r.left + (r.width() - l.width) / 2.0,
                    r.top + (r.height() - l.height) / 2.0,
                );
                unsafe {
                    gfx.dc.DrawTextLayout(
                        p,
                        &l.layout,
                        gfx.solid(th.c.text_on_accent),
                        D2D1_DRAW_TEXT_OPTIONS_NONE,
                    )
                };
            } else {
                gfx.fill_rrect(r, 3.0, th.c.control_fill_secondary);
                gfx.stroke_rrect(r, 3.0, th.c.control_strong_stroke, 1.0);
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::text::Fonts;
    use crate::theme::{AccentPalette, Mode, Theme};
    use crate::widget::CxOut;

    fn with_cx(f: impl FnOnce(&mut Cx)) {
        // WARP: no GPU needed, and layout is identical.
        let gfx = Gfx::with_driver(true).unwrap();
        let theme = Theme::new(Mode::Dark, AccentPalette::DEFAULT);
        let fonts = Fonts::new(&gfx).unwrap();
        let mut out = CxOut::default();
        let mut cx = Cx {
            gfx: &gfx,
            theme: &theme,
            fonts: &fonts,
            now: 0.0,
            dt: 0.0,
            scale: 1.75,
            out: &mut out,
        };
        f(&mut cx);
    }

    #[test]
    fn utf16_map_handles_umlauts_and_surrogates() {
        let (w, map) = utf16_map("aä😀b");
        assert_eq!(w.len(), 5);
        assert_eq!((map[0], map[1], map[3], map[7], map[8]), (0, 1, 2, 4, 5));
    }

    #[test]
    fn streaming_relayouts_only_the_changed_block() {
        with_cx(|cx| {
            let mut v = MarkdownView::new();
            v.push("# Titel\n\nErster Absatz.\n\n");
            v.measure(400.0, cx);
            let before = v.stats().blocks_laid_out;
            v.push("Zweiter Ab");
            v.measure(400.0, cx);
            v.push("satz mit **fett**.");
            v.measure(400.0, cx);
            assert_eq!(v.stats().blocks_laid_out - before, 2);
            // Nothing changed: no layout work at all.
            v.measure(400.0, cx);
            assert_eq!(v.stats().blocks_laid_out - before, 2);
        });
    }

    #[test]
    fn select_all_copies_plain_text_with_list_markers_and_cells() {
        with_cx(|cx| {
            let mut v = MarkdownView::new();
            v.set_markdown("Größe:\n\n- eins\n- zwei\n\n| A | B |\n|---|---|\n| 1 | 2 |\n");
            v.measure(400.0, cx);
            v.select_all();
            assert_eq!(
                v.selected_text().unwrap(),
                "Größe:\n\n• eins\n• zwei\n\nA\tB\n1\t2"
            );
        });
    }

    #[test]
    fn captions_are_small_dimmed_and_copy_without_their_mark() {
        with_cx(|cx| {
            let lines = vec![
                "~vendor/model_x · ≈ 0,0012 $".to_string(),
                "Tokens: 1.312 Eingabe".to_string(),
            ];
            let mut v = MarkdownView::new();
            v.set_markdown(&format!(
                "Antwort.\n\n{}",
                MarkdownView::caption_markdown(&lines)
            ));
            v.measure(400.0, cx);
            let texts = &v.cache[1].layout.texts;
            assert_eq!(texts.len(), 1);
            assert!(texts[0].caption && !v.cache[0].layout.texts[0].caption);
            let gap = v.cache[1].y - (v.cache[0].y + v.cache[0].layout.height);
            assert_eq!(gap, 6.0);
            v.select_all();
            assert_eq!(
                v.selected_text().unwrap(),
                "Antwort.\n\n~vendor/model_x · ≈ 0,0012 $\nTokens: 1.312 Eingabe"
            );
        });
    }
}
