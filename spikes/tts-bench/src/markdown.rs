//! Markdown answer -> blocks of plain text to speak.
//!
//! - Paragraphs, headings and list items each become one block; a missing
//!   final punctuation mark is added so the voice drops its pitch.
//! - Emphasis and links keep only their text; inline code is read as written.
//! - Code blocks are not read; a short note says where the code is.
//! - Tables are read row by row: "<first cell>: <header> <cell>, ...".

use pulldown_cmark::{Event, Options, Parser, Tag, TagEnd};

use crate::normalize::Lang;

fn close(block: &mut String, out: &mut Vec<String>) {
    let t = block.split_whitespace().collect::<Vec<_>>().join(" ");
    block.clear();
    if t.is_empty() {
        return;
    }
    let t = if t.ends_with(['.', '!', '?', ':', ';']) { t } else { format!("{t}.") };
    out.push(t);
}

pub fn to_speech_blocks(md: &str, lang: Lang) -> Vec<String> {
    let mut out = Vec::new();
    let mut block = String::new();
    let mut in_code = false;
    // Table state.
    let mut in_table = false;
    let mut header: Vec<String> = Vec::new();
    let mut row: Vec<String> = Vec::new();
    let mut cell = String::new();

    for ev in Parser::new_ext(md, Options::ENABLE_TABLES | Options::ENABLE_STRIKETHROUGH) {
        match ev {
            Event::Start(Tag::CodeBlock(_)) => {
                close(&mut block, &mut out);
                in_code = true;
            }
            Event::End(TagEnd::CodeBlock) => {
                in_code = false;
                out.push(
                    match lang {
                        Lang::De => "Das Codebeispiel steht im Text.",
                        Lang::En => "The code example is in the text.",
                    }
                    .to_string(),
                );
            }
            Event::Start(Tag::Table(_)) => {
                close(&mut block, &mut out);
                in_table = true;
                header.clear();
            }
            Event::End(TagEnd::Table) => in_table = false,
            Event::Start(Tag::TableHead) => row.clear(),
            Event::End(TagEnd::TableHead) => header = std::mem::take(&mut row),
            Event::Start(Tag::TableRow) => row.clear(),
            Event::End(TagEnd::TableRow) => {
                let mut parts = Vec::new();
                for (k, v) in row.iter().enumerate() {
                    if k == 0 {
                        continue;
                    }
                    match header.get(k) {
                        Some(h) if !h.is_empty() => parts.push(format!("{h} {v}")),
                        _ => parts.push(v.clone()),
                    }
                }
                let label = row.first().cloned().unwrap_or_default();
                out.push(format!("{label}: {}.", parts.join(", ")));
                row.clear();
            }
            Event::Start(Tag::TableCell) => cell.clear(),
            Event::End(TagEnd::TableCell) => row.push(cell.trim().to_string()),
            Event::Start(Tag::Item) => close(&mut block, &mut out),
            Event::End(TagEnd::Paragraph | TagEnd::Heading(_) | TagEnd::Item | TagEnd::BlockQuote(_)) => close(&mut block, &mut out),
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
        assert_eq!(b, vec!["Hier:", "Akku: zehn Stunden.", "Preis.", "A: Preis 5 €.", "Das Codebeispiel steht im Text.", "Fertig."]);
    }
}
