//! Markdown -> blocks of plain text to speak.
//!
//! - Paragraphs, headings and list items each become one block; a missing
//!   final punctuation mark is added so the voice drops its pitch.
//! - Emphasis and links keep only their text; inline code is read as written.
//! - Code blocks are not read; a short note says where the code is.
//! - Tables are read row by row: "<first cell>: <header> <cell>, ...", and
//!   only their first [`MAX_TABLE_ROWS`] rows.

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::normalize::Lang;

/// Rows of a table that are read; the rest is summarised in one sentence.
pub const MAX_TABLE_ROWS: usize = 5;

/// What is said instead of a code block.
pub fn code_note(lang: Lang) -> &'static str {
    match lang {
        Lang::De => "Das Codebeispiel steht im Text.",
        Lang::En => "The code example is in the text.",
    }
}

/// What is said after the rows of a long table that were left out.
pub fn more_rows_note(rows: usize, lang: Lang) -> String {
    match (lang, rows) {
        (Lang::De, 1) => "Und eine weitere Zeile, siehe Text.".into(),
        (Lang::De, n) => format!("Und {n} weitere Zeilen, siehe Text."),
        (Lang::En, 1) => "And one more row, see the text.".into(),
        (Lang::En, n) => format!("And {n} more rows, see the text."),
    }
}

fn close(block: &mut String, out: &mut Vec<String>) {
    let t = block.split_whitespace().collect::<Vec<_>>().join(" ");
    block.clear();
    if t.is_empty() {
        return;
    }
    let t = if t.ends_with(['.', '!', '?', ':', ';']) {
        t
    } else {
        format!("{t}.")
    };
    out.push(t);
}

/// One table row as a sentence: "<first cell>: <header> <cell>, ...".
pub fn table_row(header: &[String], row: &[String]) -> String {
    let parts: Vec<String> = row
        .iter()
        .enumerate()
        .skip(1)
        .map(|(k, v)| match header.get(k) {
            Some(h) if !h.is_empty() => format!("{h} {v}"),
            _ => v.clone(),
        })
        .collect();
    let label = row.first().map(String::as_str).unwrap_or_default();
    if parts.is_empty() {
        format!("{label}.")
    } else {
        format!("{label}: {}.", parts.join(", "))
    }
}

pub fn to_speech_blocks(md: &str, lang: Lang) -> Vec<String> {
    let mut out = Vec::new();
    let mut block = String::new();
    let mut in_code = false;
    let mut in_table = false;
    let mut header: Vec<String> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();
    let mut rows = 0;

    for ev in Parser::new_ext(md, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH) {
        match ev {
            Event::Start(Tag::CodeBlock(_)) => {
                close(&mut block, &mut out);
                in_code = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code = false;
                out.push(code_note(lang).to_string());
            }
            Event::Start(Tag::Table(_)) => {
                close(&mut block, &mut out);
                in_table = true;
                header.clear();
                rows = 0;
            }
            Event::End(TagEnd::Table) => {
                in_table = false;
                if rows > MAX_TABLE_ROWS {
                    out.push(more_rows_note(rows - MAX_TABLE_ROWS, lang));
                }
            }
            Event::Start(Tag::TableHead | Tag::TableRow) => row.clear(),
            Event::End(TagEnd::TableHead) => header = std::mem::take(&mut row),
            Event::End(TagEnd::TableRow) => {
                rows += 1;
                if rows <= MAX_TABLE_ROWS {
                    out.push(table_row(&header, &row));
                }
                row.clear();
            }
            Event::Start(Tag::TableCell) => cell.clear(),
            Event::End(TagEnd::TableCell) => row.push(cell.trim().to_string()),
            Event::Start(Tag::Item) => close(&mut block, &mut out),
            Event::End(
                TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::BlockQuote(_),
            ) => close(&mut block, &mut out),
            Event::Text(t) | Event::Code(t) if !in_code => {
                if in_table {
                    cell.push_str(&t);
                } else {
                    block.push_str(&t);
                }
            }
            Event::SoftBreak | Event::HardBreak => block.push(' '),
            _ => {}
        }
    }
    close(&mut block, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks() {
        let md = "Hier:\n\n- **Akku:** zehn Stunden\n- Preis\n\n| Modell | Preis |\n|---|---|\n| A | 5 € |\n\n```sh\nls\n```\n\nFertig";
        let b = to_speech_blocks(md, Lang::De);
        assert_eq!(
            b,
            vec![
                "Hier:",
                "Akku: zehn Stunden.",
                "Preis.",
                "A: Preis 5 €.",
                "Das Codebeispiel steht im Text.",
                "Fertig."
            ]
        );
    }

    #[test]
    fn long_tables_are_shortened() {
        let mut md = String::from("| Tag | Grad |\n|---|---|\n");
        for d in 1..=8 {
            md.push_str(&format!("| {d} | {} |\n", d + 10));
        }
        let b = to_speech_blocks(&md, Lang::En);
        assert_eq!(b.len(), MAX_TABLE_ROWS + 1, "{b:?}");
        assert_eq!(b[0], "1: Grad 11.");
        assert_eq!(b[MAX_TABLE_ROWS], "And 3 more rows, see the text.");
    }
}
