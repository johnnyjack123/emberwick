//! pulldown-cmark events -> block model.

use std::ops::Range;

use pulldown_cmark::{CodeBlockKind, CowStr, Event, HeadingLevel, LinkType, Options, Parser, Tag};

use crate::model::{Alignment, Block, CodeBlock, Inline, List, ListItem, Table};

fn options() -> Options {
    Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH | Options::ENABLE_TASKLISTS
}

/// Parses a complete document, without any streaming fixups.
pub fn parse(src: &str) -> Vec<Block> {
    parse_tracked(src).blocks
}

/// The last leaf block of a parse, which the streaming fixups need to know
/// where the still-growing inline content starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LastLeaf {
    None,
    /// Paragraph, ATX heading, table cell or bare text of a tight list item.
    /// `start` is the leaf's source start, `content_end` the end of its last
    /// inline event (`None` if it has no inline content yet).
    Inline {
        start: usize,
        content_end: Option<usize>,
    },
    /// A fenced code block without closing fence that runs to the end.
    OpenCode,
    /// Something whose content cannot be "unfinished" inline markup.
    Closed,
}

pub(crate) struct Parsed {
    pub blocks: Vec<Block>,
    /// Source offset of each top-level block's first event.
    pub starts: Vec<usize>,
    pub last_leaf: LastLeaf,
}

pub(crate) fn parse_tracked(text: &str) -> Parsed {
    let mut b = Builder {
        text,
        events: Parser::new_ext(text, options()).into_offset_iter(),
        link_depth: 0,
        last_leaf: LastLeaf::None,
    };
    let mut starts = Vec::new();
    let c = b.container(Some(&mut starts));
    Parsed {
        blocks: c.blocks,
        starts,
        last_leaf: b.last_leaf,
    }
}

struct ContainerOut {
    blocks: Vec<Block>,
    saw_paragraph: bool,
    task: Option<bool>,
}

struct Builder<'a, I> {
    text: &'a str,
    events: I,
    link_depth: u32,
    last_leaf: LastLeaf,
}

impl<'a, I> Builder<'a, I>
where
    I: Iterator<Item = (Event<'a>, Range<usize>)>,
{
    fn begin_inline_leaf(&mut self, start: usize) {
        self.last_leaf = LastLeaf::Inline {
            start,
            content_end: None,
        };
    }

    fn touch_leaf(&mut self, end: usize) {
        if let LastLeaf::Inline { content_end, .. } = &mut self.last_leaf {
            *content_end = Some(content_end.map_or(end, |e| e.max(end)));
        }
    }

    /// Reads blocks until the `End` closing the enclosing container (or EOF).
    /// Inline events directly inside the container (tight list items) are
    /// gathered into implicit paragraphs.
    fn container(&mut self, mut starts: Option<&mut Vec<usize>>) -> ContainerOut {
        let mut out = ContainerOut {
            blocks: Vec::new(),
            saw_paragraph: false,
            task: None,
        };
        let mut implicit: Option<Vec<Inline>> = None;
        while let Some((ev, r)) = self.events.next() {
            match ev {
                Event::End(_) => break,
                Event::TaskListMarker(checked) => out.task = Some(checked),
                ev if is_inline_event(&ev) => {
                    let inl = match &mut implicit {
                        Some(v) => v,
                        None => {
                            if let Some(s) = starts.as_deref_mut() {
                                s.push(r.start);
                            }
                            self.begin_inline_leaf(r.start);
                            implicit.insert(Vec::new())
                        }
                    };
                    self.inline_event(ev, r, inl);
                }
                ev => {
                    if let Some(inl) = implicit.take() {
                        out.blocks.push(Block::Paragraph(self.finish_inlines(inl)));
                    }
                    if matches!(ev, Event::Start(Tag::Paragraph)) {
                        out.saw_paragraph = true;
                    }
                    let before = out.blocks.len();
                    self.block(ev, r.clone(), &mut out.blocks);
                    if let Some(s) = starts.as_deref_mut() {
                        for _ in before..out.blocks.len() {
                            s.push(r.start);
                        }
                    }
                }
            }
        }
        if let Some(inl) = implicit.take() {
            out.blocks.push(Block::Paragraph(self.finish_inlines(inl)));
        }
        out
    }

    fn block(&mut self, ev: Event<'a>, r: Range<usize>, out: &mut Vec<Block>) {
        match ev {
            Event::Start(Tag::Paragraph) => {
                self.begin_inline_leaf(r.start);
                let content = self.inlines();
                out.push(Block::Paragraph(content));
            }
            Event::Start(Tag::Heading { level, .. }) => {
                // A setext heading is complete once its underline exists, so
                // its content must never be "repaired".
                if self.text[r.clone()].trim_start().starts_with('#') {
                    self.begin_inline_leaf(r.start);
                } else {
                    self.last_leaf = LastLeaf::Closed;
                }
                let content = self.inlines();
                out.push(Block::Heading {
                    level: heading_level(level),
                    content,
                });
            }
            Event::Start(Tag::BlockQuote(_)) => {
                let c = self.container(None);
                out.push(Block::Quote(c.blocks));
            }
            Event::Start(Tag::CodeBlock(kind)) => {
                let mut text = String::new();
                for (ev, _) in self.events.by_ref() {
                    match ev {
                        Event::Text(t) | Event::Html(t) => text.push_str(&t),
                        Event::End(_) => break,
                        _ => {}
                    }
                }
                if text.ends_with('\n') {
                    text.pop();
                    if text.ends_with('\r') {
                        text.pop();
                    }
                }
                let (lang, closed) = match kind {
                    CodeBlockKind::Indented => (None, true),
                    CodeBlockKind::Fenced(info) => (
                        info.split_whitespace().next().map(str::to_owned),
                        fence_closed(self.text, r),
                    ),
                };
                self.last_leaf = if closed {
                    LastLeaf::Closed
                } else {
                    LastLeaf::OpenCode
                };
                out.push(Block::CodeBlock(CodeBlock { lang, text, closed }));
            }
            Event::Start(Tag::HtmlBlock) => {
                let mut raw = String::new();
                for (ev, _) in self.events.by_ref() {
                    match ev {
                        Event::Html(t) | Event::Text(t) => raw.push_str(&t),
                        Event::End(_) => break,
                        _ => {}
                    }
                }
                self.last_leaf = LastLeaf::Closed;
                let mut content = Vec::new();
                for (i, line) in raw.trim_end().lines().enumerate() {
                    if i > 0 {
                        content.push(Inline::HardBreak);
                    }
                    push_text(&mut content, line);
                }
                out.push(Block::Paragraph(content));
            }
            Event::Start(Tag::List(start)) => {
                let mut items = Vec::new();
                let mut tight = true;
                while let Some((ev, _)) = self.events.next() {
                    match ev {
                        Event::Start(Tag::Item) => {
                            let c = self.container(None);
                            tight &= !c.saw_paragraph;
                            items.push(ListItem {
                                task: c.task,
                                blocks: c.blocks,
                            });
                        }
                        Event::End(_) => break,
                        _ => {}
                    }
                }
                out.push(Block::List(List {
                    start,
                    tight,
                    items,
                }));
            }
            Event::Start(Tag::Table(aligns)) => {
                let mut table = Table {
                    alignments: aligns.into_iter().map(alignment).collect(),
                    header: Vec::new(),
                    rows: Vec::new(),
                };
                while let Some((ev, _)) = self.events.next() {
                    match ev {
                        Event::Start(Tag::TableHead) => table.header = self.cells(),
                        Event::Start(Tag::TableRow) => {
                            let row = self.cells();
                            table.rows.push(row);
                        }
                        Event::End(_) => break,
                        _ => {}
                    }
                }
                out.push(Block::Table(table));
            }
            Event::Rule => {
                self.last_leaf = LastLeaf::Closed;
                out.push(Block::Rule);
            }
            Event::Html(h) => {
                self.last_leaf = LastLeaf::Closed;
                let mut content = Vec::new();
                push_text(&mut content, h.trim_end());
                out.push(Block::Paragraph(content));
            }
            // Containers of disabled extensions (footnotes, definition lists, ...):
            // keep their content rather than dropping it.
            Event::Start(_) => {
                let c = self.container(None);
                out.extend(c.blocks);
            }
            _ => {}
        }
    }

    fn cells(&mut self) -> Vec<Vec<Inline>> {
        let mut cells = Vec::new();
        while let Some((ev, r)) = self.events.next() {
            match ev {
                Event::Start(Tag::TableCell) => {
                    self.begin_inline_leaf(r.start);
                    cells.push(self.inlines());
                }
                Event::End(_) => break,
                _ => {}
            }
        }
        cells
    }

    /// Reads inline events until the `End` of the enclosing element.
    fn inlines(&mut self) -> Vec<Inline> {
        let mut out = Vec::new();
        while let Some((ev, r)) = self.events.next() {
            if matches!(ev, Event::End(_)) {
                break;
            }
            self.inline_event(ev, r, &mut out);
        }
        self.finish_inlines(out)
    }

    fn finish_inlines(&self, inlines: Vec<Inline>) -> Vec<Inline> {
        if self.link_depth == 0 {
            linkify(inlines)
        } else {
            inlines
        }
    }

    fn inline_event(&mut self, ev: Event<'a>, r: Range<usize>, out: &mut Vec<Inline>) {
        self.touch_leaf(r.end);
        match ev {
            Event::Text(t) => push_text(out, &t),
            Event::Code(c) => out.push(Inline::Code(c.into_string())),
            Event::SoftBreak => out.push(Inline::SoftBreak),
            Event::HardBreak => out.push(Inline::HardBreak),
            Event::InlineHtml(h) | Event::Html(h) => {
                if is_br(&h) {
                    out.push(Inline::HardBreak);
                } else {
                    push_text(out, &h);
                }
            }
            Event::InlineMath(m) => out.push(Inline::Code(m.into_string())),
            Event::DisplayMath(m) => out.push(Inline::Code(m.into_string())),
            Event::FootnoteReference(f) => push_text(out, &format!("[^{f}]")),
            Event::Start(Tag::Strong) => {
                let c = self.inlines();
                out.push(Inline::Strong(c));
            }
            Event::Start(Tag::Emphasis) => {
                let c = self.inlines();
                out.push(Inline::Emphasis(c));
            }
            Event::Start(Tag::Strikethrough) => {
                let c = self.inlines();
                out.push(Inline::Strikethrough(c));
            }
            Event::Start(
                Tag::Link {
                    link_type,
                    dest_url,
                    ..
                }
                | Tag::Image {
                    link_type,
                    dest_url,
                    ..
                },
            ) => {
                self.link_depth += 1;
                let children = self.inlines();
                self.link_depth -= 1;
                // Renderers hand the url to the shell, which needs the scheme.
                let url = if link_type == LinkType::Email && !dest_url.starts_with("mailto:") {
                    format!("mailto:{dest_url}")
                } else {
                    dest_url.into_string()
                };
                out.push(Inline::Link { url, children });
            }
            Event::Start(_) => {
                for inl in self.inlines() {
                    match inl {
                        Inline::Text(t) => push_text(out, &t),
                        other => out.push(other),
                    }
                }
            }
            _ => {}
        }
    }
}

fn is_inline_event(ev: &Event<'_>) -> bool {
    match ev {
        Event::Text(_)
        | Event::Code(_)
        | Event::InlineHtml(_)
        | Event::InlineMath(_)
        | Event::FootnoteReference(_)
        | Event::SoftBreak
        | Event::HardBreak => true,
        Event::Start(tag) => matches!(
            tag,
            Tag::Emphasis
                | Tag::Strong
                | Tag::Strikethrough
                | Tag::Superscript
                | Tag::Subscript
                | Tag::Link { .. }
                | Tag::Image { .. }
        ),
        _ => false,
    }
}

fn heading_level(l: HeadingLevel) -> u8 {
    match l {
        HeadingLevel::H1 => 1,
        HeadingLevel::H2 => 2,
        HeadingLevel::H3 => 3,
        HeadingLevel::H4 => 4,
        HeadingLevel::H5 => 5,
        HeadingLevel::H6 => 6,
    }
}

fn alignment(a: pulldown_cmark::Alignment) -> Alignment {
    match a {
        pulldown_cmark::Alignment::None => Alignment::None,
        pulldown_cmark::Alignment::Left => Alignment::Left,
        pulldown_cmark::Alignment::Center => Alignment::Center,
        pulldown_cmark::Alignment::Right => Alignment::Right,
    }
}

fn is_br(html: &CowStr<'_>) -> bool {
    let h = html.trim();
    h.eq_ignore_ascii_case("<br>")
        || h.eq_ignore_ascii_case("<br/>")
        || h.eq_ignore_ascii_case("<br />")
}

/// Whether the fenced code block in `range` has its closing fence. pulldown
/// does not report this, so it is read back from the source.
fn fence_closed(text: &str, range: Range<usize>) -> bool {
    // A block that ends before other content was closed, possibly implicitly
    // by its container ending.
    if !text[range.end..].trim().is_empty() {
        return true;
    }
    let src = text[range].trim_end_matches(['\n', '\r']);
    let Some((first, rest)) = src.split_once('\n') else {
        return false;
    };
    let first = first.trim_start();
    let Some(fc) = first.chars().next().filter(|c| *c == '`' || *c == '~') else {
        return false;
    };
    let open_len = first.chars().take_while(|c| *c == fc).count();
    let last = rest.rsplit('\n').next().unwrap_or(rest);
    let last = last.trim_start_matches([' ', '\t', '>']).trim_end();
    last.len() >= open_len && last.chars().all(|c| c == fc)
}

pub(crate) fn push_text(out: &mut Vec<Inline>, s: &str) {
    if s.is_empty() {
        return;
    }
    if let Some(Inline::Text(t)) = out.last_mut() {
        t.push_str(s);
    } else {
        out.push(Inline::Text(s.to_owned()));
    }
}

/// Turns bare `http(s)://` URLs inside direct `Text` children into links.
fn linkify(inlines: Vec<Inline>) -> Vec<Inline> {
    if !inlines
        .iter()
        .any(|i| matches!(i, Inline::Text(t) if t.contains("://")))
    {
        return inlines;
    }
    let mut out = Vec::with_capacity(inlines.len());
    for inl in inlines {
        match inl {
            Inline::Text(t) if t.contains("://") => linkify_text(&t, &mut out),
            other => out.push(other),
        }
    }
    out
}

fn linkify_text(t: &str, out: &mut Vec<Inline>) {
    let mut rest_start = 0;
    let mut search = 0;
    while let Some(url) = find_bare_url(t, search) {
        push_text(out, &t[rest_start..url.start]);
        let u = &t[url.clone()];
        out.push(Inline::Link {
            url: u.to_owned(),
            children: vec![Inline::Text(u.to_owned())],
        });
        rest_start = url.end;
        search = url.end;
    }
    push_text(out, &t[rest_start..]);
}

/// Finds the next bare URL at or after `from`.
pub(crate) fn find_bare_url(t: &str, from: usize) -> Option<Range<usize>> {
    let mut pos = from;
    while let Some(rel) = t[pos..].find("http") {
        let start = pos + rel;
        pos = start + 4;
        let after = &t[start..];
        let scheme_len = if after.starts_with("https://") {
            8
        } else if after.starts_with("http://") {
            7
        } else {
            continue;
        };
        if t[..start]
            .chars()
            .next_back()
            .is_some_and(|c| c.is_alphanumeric())
        {
            continue;
        }
        let end = url_end(t, start, scheme_len);
        if end > start + scheme_len {
            return Some(start..end);
        }
    }
    None
}

fn url_end(t: &str, start: usize, scheme_len: usize) -> usize {
    let body = &t[start + scheme_len..];
    let raw_len = body
        .find(|c: char| c.is_whitespace() || is_url_stop(c))
        .unwrap_or(body.len());
    let mut u = &body[..raw_len];
    while let Some(last) = u.chars().next_back() {
        let trailing_punct = matches!(
            last,
            '.' | ',' | ';' | ':' | '!' | '?' | '*' | '_' | '~' | '\'' | '"'
        );
        // A ")" belongs to the URL only if it closes a "(" inside it, as in
        // Wikipedia links; otherwise it closes the surrounding sentence.
        let unbalanced_paren = last == ')' && u.matches('(').count() < u.matches(')').count();
        if !trailing_punct && !unbalanced_paren {
            break;
        }
        u = &u[..u.len() - 1];
    }
    start + scheme_len + u.len()
}

fn is_url_stop(c: char) -> bool {
    matches!(
        c,
        '<' | '>' | '`' | '"' | '„' | '“' | '”' | '‚' | '‘' | '’' | '«' | '»'
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fence_closed_detection() {
        assert!(!fence_closed("```rust\nfn main() {\n", 0..20));
        assert!(fence_closed("```rust\nx\n```", 0..13));
        assert!(!fence_closed("```", 0..3));
        assert!(!fence_closed("````\nx\n```", 0..10));
    }

    #[test]
    fn bare_url_trimming() {
        let t = "Siehe https://example.com/a_(b)). Und (https://x.de/Größe).";
        let a = find_bare_url(t, 0).unwrap();
        assert_eq!(&t[a.clone()], "https://example.com/a_(b)");
        let b = find_bare_url(t, a.end).unwrap();
        assert_eq!(&t[b], "https://x.de/Größe");
        assert!(find_bare_url("xhttps://a.de", 0).is_none());
        assert!(find_bare_url("https:// x", 0).is_none());
    }
}
