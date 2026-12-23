//! Turns pilotlight-markdown blocks into the flat block list of `ui/markdown.slint`.
//!
//! Slint's `StyledText` is built from Markdown text, but it only understands inline
//! styles and simple lists. So block structure is handled here, and only the inline
//! content of each block is re-serialised, with everything else escaped, so that no
//! user text can be read as markup.

use pilotlight_markdown::{Alignment, Block, Inline};
use slint::{ModelRc, StyledText, VecModel};

use crate::{MdBlock, MdRow};

const KIND_PARAGRAPH: i32 = 0;
const KIND_HEADING: i32 = 1;
const KIND_ITEM: i32 = 2;
const KIND_CODE: i32 = 3;
const KIND_RULE: i32 = 4;
const KIND_TABLE: i32 = 5;

/// Slint's interpolation placeholder; it would be read as a missing argument.
const SLINT_PLACEHOLDER: char = '\u{e541}';

const BULLETS: [&str; 3] = ["•", "◦", "▪"];

/// Renderable blocks of a Markdown document.
pub fn blocks(src: &str) -> Vec<MdBlock> {
    let parsed = pilotlight_markdown::parse(src);
    let mut out = Vec::new();
    flatten(&parsed, Nest::default(), &mut out);
    if let Some(first) = out.first_mut() {
        first.gap = 0.0;
    }
    out
}

#[derive(Clone, Copy, Default)]
struct Nest {
    indent: i32,
    quote: i32,
    list_depth: usize,
    tight: bool,
}

fn base(kind: i32, nest: Nest) -> MdBlock {
    MdBlock {
        kind,
        indent: nest.indent,
        quote: nest.quote,
        gap: 10.0,
        ..Default::default()
    }
}

fn flatten(blocks: &[Block], nest: Nest, out: &mut Vec<MdBlock>) {
    for block in blocks {
        match block {
            Block::Heading { level, content } => out.push(MdBlock {
                level: i32::from(*level),
                text: styled(content, true),
                gap: if *level <= 2 { 18.0 } else { 14.0 },
                ..base(KIND_HEADING, nest)
            }),
            Block::Paragraph(content) => out.push(MdBlock {
                text: styled(content, false),
                gap: if nest.tight { 4.0 } else { 10.0 },
                ..base(KIND_PARAGRAPH, nest)
            }),
            Block::List(list) => {
                let inner = Nest {
                    indent: nest.indent + 1,
                    list_depth: nest.list_depth + 1,
                    tight: list.tight,
                    ..nest
                };
                for (i, item) in list.items.iter().enumerate() {
                    let marker = match list.start {
                        Some(start) => format!("{}.", start + i as u64),
                        None => BULLETS[nest.list_depth.min(BULLETS.len() - 1)].to_string(),
                    };
                    let mut row = MdBlock {
                        marker: marker.into(),
                        task: match item.task {
                            None => 0,
                            Some(false) => 1,
                            Some(true) => 2,
                        },
                        gap: if i == 0 {
                            if nest.list_depth > 0 { 4.0 } else { 10.0 }
                        } else if list.tight {
                            4.0
                        } else {
                            8.0
                        },
                        ..base(KIND_ITEM, inner)
                    };
                    let rest = match item.blocks.split_first() {
                        Some((Block::Paragraph(content), rest)) => {
                            row.text = styled(content, false);
                            rest
                        }
                        _ => &item.blocks[..],
                    };
                    out.push(row);
                    flatten(rest, inner, out);
                }
            }
            Block::CodeBlock(code) => out.push(MdBlock {
                code: code.text.as_str().into(),
                lang: code.lang.clone().unwrap_or_default().into(),
                ..base(KIND_CODE, nest)
            }),
            Block::Quote(inner) => {
                let before = out.len();
                flatten(
                    inner,
                    Nest {
                        quote: nest.quote + 1,
                        ..nest
                    },
                    out,
                );
                if let Some(first) = out.get_mut(before) {
                    first.gap = 10.0;
                }
            }
            Block::Rule => out.push(base(KIND_RULE, nest)),
            Block::Table(table) => out.push(table_block(table, nest)),
        }
    }
}

fn table_block(table: &pilotlight_markdown::Table, nest: Nest) -> MdBlock {
    let columns = table
        .header
        .len()
        .max(table.rows.iter().map(Vec::len).max().unwrap_or(0));
    // Column widths follow the longest cell, within bounds, so a column of short
    // numbers does not get as much room as one of sentences.
    let mut widths = vec![4usize; columns];
    for row in std::iter::once(&table.header).chain(table.rows.iter()) {
        for (i, cell) in row.iter().enumerate() {
            let len = pilotlight_markdown::inlines_to_plain_text(cell)
                .chars()
                .count();
            widths[i] = widths[i].max(len.min(40));
        }
    }
    let cell = |row: &Vec<Vec<Inline>>, i: usize| -> StyledText {
        row.get(i).map(|c| styled(c, false)).unwrap_or_default()
    };
    let header: Vec<StyledText> = (0..columns)
        .map(|i| {
            table
                .header
                .get(i)
                .map(|c| styled(c, true))
                .unwrap_or_default()
        })
        .collect();
    let rows: Vec<MdRow> = table
        .rows
        .iter()
        .map(|row| MdRow {
            cells: model((0..columns).map(|i| cell(row, i)).collect()),
        })
        .collect();
    let aligns: Vec<i32> = (0..columns)
        .map(|i| match table.alignments.get(i) {
            Some(Alignment::Center) => 1,
            Some(Alignment::Right) => 2,
            _ => 0,
        })
        .collect();
    MdBlock {
        header: model(header),
        rows: model(rows),
        weights: model(widths.iter().map(|w| *w as f32).collect()),
        aligns: model(aligns),
        ..base(KIND_TABLE, nest)
    }
}

fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    ModelRc::new(VecModel::from(items))
}

/// Inline content as Slint styled text. `strong` renders everything bold (headings,
/// table headers), since `StyledText` has no font-weight property.
pub fn styled(inlines: &[Inline], strong: bool) -> StyledText {
    let mut md = String::new();
    write_inlines(inlines, strong, &mut md);
    let md = trim_line_starts(&md);
    if md.trim().is_empty() {
        return StyledText::default();
    }
    let md = if strong { format!("**{md}**") } else { md };
    StyledText::from_markdown(&md).unwrap_or_else(|e| {
        pilotlight_core::warn!("Markdown-Darstellung fiel auf reinen Text zurück: {e}");
        StyledText::from_plain_text(&pilotlight_markdown::inlines_to_plain_text(inlines))
    })
}

/// Text the user typed: taken literally, one paragraph per blank-line-separated part.
pub fn plain_blocks(text: &str) -> Vec<MdBlock> {
    let text = text.replace("\r\n", "\n");
    let mut out: Vec<MdBlock> = text
        .split("\n\n")
        .map(str::trim)
        .filter(|p| !p.is_empty())
        .map(|p| MdBlock {
            text: plain(p),
            ..base(KIND_PARAGRAPH, Nest::default())
        })
        .collect();
    if let Some(first) = out.first_mut() {
        first.gap = 0.0;
    }
    out
}

/// Plain text as styled text, with every character taken literally.
pub fn plain(text: &str) -> StyledText {
    let clean: String = text.chars().filter(|c| *c != SLINT_PLACEHOLDER).collect();
    StyledText::from_plain_text(&clean)
}

/// A search snippet whose matches are wrapped in the store's highlight marks;
/// matches become bold.
pub fn snippet(text: &str) -> StyledText {
    let mut md = String::new();
    let mut buf = String::new();
    let mut marked = false;
    let flush = |buf: &mut String, md: &mut String, marked: bool| {
        let piece = escape(&strip_markup(buf));
        if !piece.trim().is_empty() {
            if marked {
                md.push_str("**");
                md.push_str(piece.trim());
                md.push_str("**");
                // Keep the spaces the trim took off, outside the delimiters.
                if piece.ends_with(' ') {
                    md.push(' ');
                }
            } else {
                md.push_str(&piece);
            }
        }
        buf.clear();
    };
    for c in text.chars() {
        match c {
            pilotlight_store::history::MARK_START => {
                flush(&mut buf, &mut md, marked);
                marked = true;
            }
            pilotlight_store::history::MARK_END => {
                flush(&mut buf, &mut md, marked);
                marked = false;
            }
            '\n' | '\r' | '\t' => buf.push(' '),
            c => buf.push(c),
        }
    }
    flush(&mut buf, &mut md, marked);
    let md = md.trim().to_string();
    StyledText::from_markdown(&md).unwrap_or_else(|_| plain(&strip_marks(text)))
}

fn strip_marks(text: &str) -> String {
    text.chars()
        .filter(|c| {
            *c != pilotlight_store::history::MARK_START && *c != pilotlight_store::history::MARK_END
        })
        .collect()
}

/// Removes the most common Markdown syntax from raw source excerpts, so a search
/// snippet does not show `**` or backticks.
fn strip_markup(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut prev = ' ';
    for c in text.chars() {
        let syntax = matches!(c, '*' | '`' | '#') || (c == '_' && (prev == '_' || prev == ' '));
        if !syntax {
            out.push(c);
        }
        prev = c;
    }
    out
}

fn write_inlines(inlines: &[Inline], in_strong: bool, out: &mut String) {
    for inline in inlines {
        match inline {
            Inline::Text(t) => out.push_str(&escape(t)),
            Inline::Strong(children) if in_strong => write_inlines(children, true, out),
            Inline::Strong(children) => wrap("**", children, in_strong, out),
            Inline::Emphasis(children) => wrap("*", children, in_strong, out),
            Inline::Strikethrough(children) => wrap("~~", children, in_strong, out),
            Inline::Code(code) => write_code(code, out),
            Inline::Link { url, children } => {
                out.push('[');
                if children.is_empty() {
                    out.push_str(&escape(url));
                } else {
                    write_inlines(children, in_strong, out);
                }
                out.push_str("](<");
                for c in url.chars() {
                    match c {
                        '<' | '>' | '\\' => {
                            out.push('\\');
                            out.push(c);
                        }
                        c if c.is_control() || c == SLINT_PLACEHOLDER => {}
                        c => out.push(c),
                    }
                }
                out.push_str(">)");
            }
            Inline::SoftBreak => out.push(' '),
            Inline::HardBreak => out.push_str("\\\n"),
        }
    }
}

/// Emphasis delimiters only work when they touch text, so surrounding spaces are
/// moved outside of them.
fn wrap(delim: &str, children: &[Inline], in_strong: bool, out: &mut String) {
    let mut inner = String::new();
    write_inlines(children, in_strong, &mut inner);
    let trimmed = inner.trim();
    if trimmed.is_empty() {
        out.push_str(&inner);
        return;
    }
    let lead = &inner[..inner.len() - inner.trim_start().len()];
    let tail = &inner[inner.trim_end().len()..];
    out.push_str(lead);
    out.push_str(delim);
    out.push_str(trimmed);
    out.push_str(delim);
    out.push_str(tail);
}

fn write_code(code: &str, out: &mut String) {
    let code: String = code
        .chars()
        .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
        .filter(|c| *c != SLINT_PLACEHOLDER)
        .collect();
    if code.is_empty() {
        return;
    }
    let mut longest = 0;
    let mut run = 0;
    for c in code.chars() {
        run = if c == '`' { run + 1 } else { 0 };
        longest = longest.max(run);
    }
    let fence = "`".repeat(longest + 1);
    // CommonMark strips one space on each side, so a padded span keeps backticks
    // at its edges apart from the fence.
    let pad = code.starts_with('`') || code.ends_with('`') || code.starts_with(' ');
    out.push_str(&fence);
    if pad {
        out.push(' ');
    }
    out.push_str(&code);
    if pad {
        out.push(' ');
    }
    out.push_str(&fence);
}

/// Backslash-escapes all ASCII punctuation, which CommonMark allows for any of
/// them, so no text can turn into markup, HTML or an entity.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            SLINT_PLACEHOLDER | '\r' => {}
            '\n' => out.push(' '),
            c if c.is_ascii_punctuation() => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out
}

/// Leading spaces on a line would make an indented code block.
fn trim_line_starts(md: &str) -> String {
    md.split('\n')
        .map(|line| line.trim_start_matches([' ', '\t']))
        .collect::<Vec<_>>()
        .join("\n")
}

/// Plain-text form of a message for previews (no Markdown syntax), on one line.
pub fn preview(src: &str, max_chars: usize) -> String {
    let text = pilotlight_markdown::to_plain_text(&pilotlight_markdown::parse(src));
    let mut one_line = String::with_capacity(text.len().min(max_chars * 4));
    let mut last_space = true;
    for c in text.chars() {
        if c.is_whitespace() {
            if !last_space {
                one_line.push(' ');
            }
            last_space = true;
        } else {
            one_line.push(c);
            last_space = false;
        }
    }
    let one_line = one_line.trim();
    if one_line.chars().count() <= max_chars {
        return one_line.to_string();
    }
    let cut: String = one_line.chars().take(max_chars).collect();
    format!("{}…", cut.trim_end())
}

#[cfg(test)]
mod tests {
    use super::*;
    use slint::Model;

    fn md_of(src: &str) -> String {
        let blocks = pilotlight_markdown::parse(src);
        let Some(Block::Paragraph(inl)) = blocks.first() else {
            panic!("no paragraph in {src:?}");
        };
        let mut out = String::new();
        write_inlines(inl, false, &mut out);
        trim_line_starts(&out)
    }

    #[test]
    fn inline_styles_round_trip_into_slint_markup() {
        assert_eq!(md_of("Ein **fettes** Wort"), "Ein **fettes** Wort");
        assert_eq!(md_of("*kursiv* und ~~weg~~"), "*kursiv* und ~~weg~~");
        assert_eq!(md_of("Code `a*b` hier"), "Code `a*b` hier");
        assert_eq!(
            md_of("[Link](https://example.com/a_b)"),
            "[Link](<https://example.com/a_b>)"
        );
    }

    #[test]
    fn user_text_is_never_markup() {
        for src in [
            "1\\. Kein Listeneintrag",
            "Preis: 5 \\* 3 € <b>fett</b> &amp; {x} \u{e541}",
            "\\# keine Überschrift",
            "a \\[b\\](c)",
            "Zeile mit `` ` `` Backtick",
        ] {
            let blocks = pilotlight_markdown::parse(src);
            let Some(Block::Paragraph(inl)) = blocks.first() else {
                panic!("{src}");
            };
            let mut md = String::new();
            write_inlines(inl, false, &mut md);
            assert!(
                StyledText::from_markdown(&trim_line_starts(&md)).is_ok(),
                "{src} -> {md}"
            );
        }
    }

    #[test]
    fn every_block_kind_is_produced() {
        let src = "# Titel\n\nAbsatz mit **fett**.\n\n- eins\n- zwei\n  - tief\n\n1. a\n2. b\n\n\
                   - [ ] offen\n- [x] erledigt\n\n> Zitat\n\n```rust\nfn main() {}\n```\n\n---\n\n\
                   | A | B |\n|:--|--:|\n| 1 | zwei |\n";
        let b = blocks(src);
        let kinds: Vec<i32> = b.iter().map(|b| b.kind).collect();
        assert_eq!(
            kinds,
            [1, 0, 2, 2, 2, 2, 2, 2, 2, 0, 3, 4, 5],
            "{kinds:?}"
        );
        assert_eq!(b[0].gap, 0.0, "first block has no gap above");
        assert_eq!(b[0].level, 1);
        assert_eq!((b[2].marker.as_str(), b[2].indent), ("•", 1));
        assert_eq!((b[4].marker.as_str(), b[4].indent), ("◦", 2));
        assert_eq!(b[5].marker.as_str(), "1.");
        assert_eq!(b[6].marker.as_str(), "2.");
        assert_eq!((b[7].task, b[8].task), (1, 2));
        assert_eq!(b[9].quote, 1);
        assert_eq!((b[10].lang.as_str(), b[10].code.as_str()), ("rust", "fn main() {}"));
        let table = &b[12];
        assert_eq!(table.header.row_count(), 2);
        assert_eq!(table.rows.row_count(), 1);
        assert_eq!(table.aligns.iter().collect::<Vec<_>>(), [0, 2]);
    }

    #[test]
    fn snippets_highlight_matches() {
        let s = format!(
            "… die {}Datei{} wurde **gespeichert** …",
            pilotlight_store::history::MARK_START,
            pilotlight_store::history::MARK_END
        );
        let st = snippet(&s);
        assert_ne!(st, StyledText::default());
    }

    #[test]
    fn previews_are_plain_and_short() {
        assert_eq!(preview("# Hallo\n\n**Welt** und `code`", 100), "Hallo Welt und code");
        assert_eq!(preview("abcdefghij", 4), "abcd…");
    }
}
