//! Plain-text rendering, used for "copy answer".

use crate::model::{Block, Inline, List};

/// Plain text of a document: blocks separated by one blank line, lists with
/// "• " / "1. " / "☐ " / "☑ " markers, tables as tab-separated rows.
pub fn to_plain_text(blocks: &[Block]) -> String {
    blocks_to_plain(blocks)
}

pub(crate) fn blocks_to_plain<'a>(blocks: impl IntoIterator<Item = &'a Block>) -> String {
    let mut out = String::new();
    for (i, b) in blocks.into_iter().enumerate() {
        if i > 0 {
            out.push_str("\n\n");
        }
        write_block(b, &mut out);
    }
    out
}

/// Plain text of inline content; links become "text (url)" unless text == url.
pub fn inlines_to_plain_text(inlines: &[Inline]) -> String {
    let mut out = String::new();
    write_inlines(inlines, &mut out);
    out
}

fn write_block(b: &Block, out: &mut String) {
    match b {
        Block::Heading { content, .. } | Block::Paragraph(content) => write_inlines(content, out),
        Block::List(l) => write_list(l, 0, out),
        Block::CodeBlock(c) => out.push_str(&c.text),
        Block::Quote(inner) => {
            let text = blocks_to_plain(inner);
            for (i, line) in text.split('\n').enumerate() {
                if i > 0 {
                    out.push('\n');
                }
                if line.is_empty() {
                    out.push('>');
                } else {
                    out.push_str("> ");
                    out.push_str(line);
                }
            }
        }
        Block::Rule => out.push_str("———"),
        Block::Table(t) => {
            write_row(&t.header, out);
            for row in &t.rows {
                out.push('\n');
                write_row(row, out);
            }
        }
    }
}

fn write_row(cells: &[Vec<Inline>], out: &mut String) {
    for (i, cell) in cells.iter().enumerate() {
        if i > 0 {
            out.push('\t');
        }
        write_inlines(cell, out);
    }
}

fn write_list(list: &List, indent: usize, out: &mut String) {
    let cont_indent = indent + 2;
    for (i, item) in list.items.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        push_spaces(out, indent);
        match (item.task, list.start) {
            (Some(true), _) => out.push_str("☑ "),
            (Some(false), _) => out.push_str("☐ "),
            (None, Some(n)) => {
                out.push_str(&n.saturating_add(i as u64).to_string());
                out.push_str(". ");
            }
            (None, None) => out.push_str("• "),
        }
        for (k, b) in item.blocks.iter().enumerate() {
            if let Block::List(sub) = b {
                out.push('\n');
                write_list(sub, cont_indent, out);
                continue;
            }
            let mut text = String::new();
            write_block(b, &mut text);
            if k > 0 {
                out.push('\n');
                push_spaces(out, cont_indent);
            }
            for (j, line) in text.split('\n').enumerate() {
                if j > 0 {
                    out.push('\n');
                    if !line.is_empty() {
                        push_spaces(out, cont_indent);
                    }
                }
                out.push_str(line);
            }
        }
    }
}

fn push_spaces(out: &mut String, n: usize) {
    out.extend(std::iter::repeat_n(' ', n));
}

fn write_inlines(inlines: &[Inline], out: &mut String) {
    for inl in inlines {
        match inl {
            Inline::Text(t) | Inline::Code(t) => out.push_str(t),
            Inline::Strong(c) | Inline::Emphasis(c) | Inline::Strikethrough(c) => {
                write_inlines(c, out)
            }
            Inline::Link { url, children } => {
                let text = inlines_to_plain_text(children);
                if text.is_empty() {
                    out.push_str(url);
                } else {
                    out.push_str(&text);
                    let same = text == *url || url.strip_prefix("mailto:") == Some(text.as_str());
                    if !same && !url.is_empty() {
                        out.push_str(" (");
                        out.push_str(url);
                        out.push(')');
                    }
                }
            }
            Inline::SoftBreak => out.push(' '),
            Inline::HardBreak => out.push('\n'),
        }
    }
}
