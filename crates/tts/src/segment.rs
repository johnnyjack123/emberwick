//! Streaming segmentation: the AI service streams Markdown token by token, and
//! the voice should start as soon as the first sentence is complete. This turns
//! the growing text into speakable pieces (sentences, list items, table rows)
//! without waiting for the whole answer.
//!
//! Line-based, like the answer arrives: a sentence inside a paragraph is
//! complete once the character after its end is known (so "z. B." and
//! "3. Oktober" can be told apart from a sentence end); list items, headings
//! and table rows are complete with their line; code blocks are skipped as a
//! whole. Boundaries do not depend on the language, so the language can be
//! decided once the first piece is there ([`crate::lang::detect`]).

use crate::markdown::{MAX_TABLE_ROWS, code_note, more_rows_note, table_row, to_speech_blocks};
use crate::normalize::{Lang, for_speech, is_emoji};

/// Abbreviations whose period never ends a sentence.
const NO_END: &[&str] = &[
    "z. B.", "z.B.", "d. h.", "d.h.", "u. a.", "u.a.", "u. U.", "o. Ä.", "z. T.", "s. o.", "s. u.",
    "ca.", "Dr.", "Prof.", "Nr.", "inkl.", "exkl.", "ggf.", "evtl.", "vgl.", "bspw.", "Mio.",
    "Mrd.", "Tel.", "max.", "min.", "e.g.", "i.e.", "approx.", "Mr.", "Mrs.", "vs.",
];
/// Abbreviations that may also end a sentence (then the next word is capitalised).
const MAY_END: &[&str] = &["usw.", "etc.", "bzw.", "Min.", "Std.", "Sek."];
const MONTHS: &[&str] = &[
    "Januar",
    "Februar",
    "März",
    "April",
    "Mai",
    "Juni",
    "Juli",
    "August",
    "September",
    "Oktober",
    "November",
    "Dezember",
];
/// German words before an ordinal ("am 3. Platz"); none of them is common in
/// English right before "<number>. <Word>".
const ORDINAL_BEFORE: &[&str] = &[
    "am", "vom", "zum", "beim", "im", "dem", "der", "die", "das", "den", "seit", "ab", "bis",
];

/// A complete part of the answer, still in Markdown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Piece {
    /// A sentence, list item, heading or table row.
    Text(String),
    /// A code block, which is not read.
    Code,
    /// The rows of a long table that are not read.
    MoreRows(usize),
    /// A sentence of plain text (not Markdown).
    Plain(String),
}

impl Piece {
    /// What the voice says for this piece in `lang`; `None` if there is nothing
    /// to say (a horizontal rule, only emoji).
    pub fn speakable(&self, lang: Lang) -> Option<String> {
        let text = match self {
            Piece::Text(md) => {
                let plain = to_speech_blocks(md, lang).join(" ");
                for_speech(&plain, lang)
            }
            Piece::Code => code_note(lang).to_string(),
            Piece::MoreRows(n) => for_speech(&more_rows_note(*n, lang), lang),
            Piece::Plain(text) => {
                let t = for_speech(text, lang);
                if t.ends_with(['.', '!', '?', ':', ';']) {
                    t
                } else {
                    format!("{t}.")
                }
            }
        };
        text.chars().any(char::is_alphanumeric).then_some(text)
    }

    /// The written text, for language detection.
    pub fn source(&self) -> &str {
        match self {
            Piece::Text(t) | Piece::Plain(t) => t,
            Piece::Code | Piece::MoreRows(_) => "",
        }
    }
}

#[derive(Default)]
pub struct Segmenter {
    /// Complete lines of the current paragraph.
    para: String,
    /// Characters of the paragraph text already emitted.
    consumed: usize,
    /// The incomplete last line.
    line: String,
    in_code: bool,
    header: Option<Vec<String>>,
    table_rows: usize,
    /// Split the first piece at a comma once it is longer than this, so a slow
    /// voice can start earlier.
    pub first_split_chars: Option<usize>,
    /// Plain text: only paragraphs and sentences, no Markdown.
    plain: bool,
    emitted: usize,
}

fn cells(line: &str) -> Vec<String> {
    let t = line.trim().trim_start_matches('|').trim_end_matches('|');
    t.split('|').map(|c| c.trim().to_string()).collect()
}

fn is_list_item(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ") || {
        let digits = t.chars().take_while(char::is_ascii_digit).count();
        digits > 0 && t[digits..].starts_with(". ")
    }
}

impl Segmenter {
    pub fn new() -> Self {
        Self::default()
    }

    /// For plain text: blank lines separate paragraphs, nothing else is markup.
    pub fn plain() -> Self {
        Self {
            plain: true,
            ..Self::default()
        }
    }

    fn emit(&mut self, out: &mut Vec<Piece>, piece: Piece) {
        if let Piece::Text(t) | Piece::Plain(t) = &piece
            && !t.chars().any(char::is_alphanumeric)
        {
            return;
        }
        self.emitted += 1;
        out.push(piece);
    }

    fn emit_text(&mut self, out: &mut Vec<Piece>, md: &str) {
        let t = md.trim().to_string();
        let piece = if self.plain {
            Piece::Plain(t)
        } else {
            Piece::Text(t)
        };
        self.emit(out, piece);
    }

    /// Feeds a streamed chunk; returns the pieces that became complete.
    pub fn push(&mut self, chunk: &str) -> Vec<Piece> {
        let mut out = Vec::new();
        for ch in chunk.chars() {
            if ch == '\n' {
                let line = std::mem::take(&mut self.line);
                self.complete_line(&line, &mut out);
            } else if ch != '\r' {
                self.line.push(ch);
            }
        }
        // Sentences of the open paragraph line that are already complete.
        let l = self.line.trim_start();
        let markup = l.starts_with('|')
            || l.starts_with('#')
            || l.starts_with("``")
            || l.starts_with("~~~")
            || is_list_item(l);
        if !l.is_empty() && (self.plain || (!self.in_code && !markup)) {
            let text = self.paragraph_text();
            self.sentences(&text, &mut out);
        }
        out
    }

    /// The answer is complete: returns what is left.
    pub fn finish(&mut self) -> Vec<Piece> {
        let mut out = Vec::new();
        let line = std::mem::take(&mut self.line);
        if !line.is_empty() {
            self.complete_line(&line, &mut out);
        }
        self.flush_paragraph(&mut out);
        self.end_table(&mut out);
        if std::mem::take(&mut self.in_code) {
            self.emit(&mut out, Piece::Code);
        }
        out
    }

    fn paragraph_text(&self) -> String {
        let l = self.line.trim();
        if self.para.is_empty() {
            l.to_string()
        } else if l.is_empty() {
            self.para.clone()
        } else {
            format!("{} {l}", self.para)
        }
    }

    fn flush_paragraph(&mut self, out: &mut Vec<Piece>) {
        let text = std::mem::take(&mut self.para);
        let rest: String = text.chars().skip(self.consumed).collect();
        self.consumed = 0;
        if !rest.trim().is_empty() {
            self.emit_text(out, &rest);
        }
    }

    fn end_table(&mut self, out: &mut Vec<Piece>) {
        self.header = None;
        let rows = std::mem::take(&mut self.table_rows);
        if rows > MAX_TABLE_ROWS {
            self.emit(out, Piece::MoreRows(rows - MAX_TABLE_ROWS));
        }
    }

    fn complete_line(&mut self, line: &str, out: &mut Vec<Piece>) {
        let t = line.trim();
        if self.plain {
            if t.is_empty() {
                self.flush_paragraph(out);
            } else {
                self.paragraph_line(t, out);
            }
            return;
        }
        let fence = t.starts_with("```") || t.starts_with("~~~");
        if self.in_code {
            if fence {
                self.in_code = false;
                self.emit(out, Piece::Code);
            }
            return;
        }
        if fence {
            self.flush_paragraph(out);
            self.end_table(out);
            self.in_code = true;
            return;
        }
        if t.is_empty() {
            self.flush_paragraph(out);
            self.end_table(out);
            return;
        }
        if t.starts_with('|') {
            self.flush_paragraph(out);
            let row = cells(t);
            let separator = row
                .iter()
                .all(|c| !c.is_empty() && c.chars().all(|x| matches!(x, '-' | ':' | ' ')));
            if separator {
                return;
            }
            match &self.header {
                None => self.header = Some(row),
                Some(h) => {
                    self.table_rows += 1;
                    if self.table_rows <= MAX_TABLE_ROWS {
                        let md = table_row(h, &row);
                        self.emit_text(out, &md);
                    }
                }
            }
            return;
        }
        self.end_table(out);
        if is_list_item(t) || t.starts_with('#') {
            self.flush_paragraph(out);
            self.emit_text(out, t);
            return;
        }
        self.paragraph_line(t, out);
    }

    /// Keeps a line of a paragraph and emits its complete sentences.
    fn paragraph_line(&mut self, t: &str, out: &mut Vec<Piece>) {
        if self.para.is_empty() {
            self.para = t.to_string();
        } else {
            self.para.push(' ');
            self.para.push_str(t);
        }
        let text = self.para.clone();
        self.sentences(&text, out);
    }

    /// Emits the complete sentences of `text` beyond `consumed`.
    fn sentences(&mut self, text: &str, out: &mut Vec<Piece>) {
        let c: Vec<char> = text.chars().collect();
        let mut i = self.consumed;
        while i < c.len() {
            if matches!(c[i], '.' | '!' | '?' | '…') {
                // The end may be followed by closing quotes, brackets or emphasis.
                let mut e = i + 1;
                while e < c.len() && matches!(c[e], '“' | '"' | '”' | '«' | '»' | ')' | '*' | '_')
                {
                    e += 1;
                }
                if e + 1 < c.len() && c[e] == ' ' {
                    // Emoji after the end ("Geschafft! 🎉 Jetzt …") belong to the
                    // finished sentence; the next real character decides.
                    let mut n = e + 1;
                    while n < c.len() && (c[n] == ' ' || is_emoji(c[n])) {
                        n += 1;
                    }
                    if n < c.len() && is_end(&c, i, c[n]) {
                        let s: String = c[self.consumed..n].iter().collect();
                        self.consumed = n;
                        self.emit_text(out, &s);
                        i = n;
                        continue;
                    }
                }
            }
            i += 1;
        }
        // Long first piece: split at a comma so the voice can start earlier.
        if let (Some(max), 0) = (self.first_split_chars, self.emitted) {
            let rest: Vec<char> = c[self.consumed.min(c.len())..].to_vec();
            if rest.len() > max
                && let Some(k) = (24..rest.len().saturating_sub(1))
                    .rev()
                    .find(|&k| rest[k] == ',' && rest[k + 1] == ' ')
            {
                let s: String = rest[..=k].iter().collect();
                self.consumed += k + 2;
                self.emit_text(out, &s);
            }
        }
    }
}

/// Does the punctuation mark at `i`, followed by `next`, end a sentence?
fn is_end(c: &[char], i: usize, next: char) -> bool {
    if c[i] != '.' {
        return true;
    }
    // Is this period part of an abbreviation (possibly in its middle)?
    for abbr in NO_END.iter().chain(MAY_END) {
        let a: Vec<char> = abbr.chars().collect();
        for (d, &ac) in a.iter().enumerate() {
            if ac != '.' || d > i {
                continue;
            }
            let start = i - d;
            let word_start = start == 0 || !c[start - 1].is_alphanumeric();
            // While streaming, "z. B" may arrive before its final period: if the
            // text so far could still become the abbreviation, wait for more.
            let avail = (c.len() - start).min(a.len());
            if avail < a.len() {
                if word_start && c[start..] == a[..avail] {
                    return false;
                }
                continue;
            }
            if word_start && c[start..start + a.len()] == a[..] {
                let last = d + 1 == a.len();
                return last && MAY_END.contains(abbr) && next.is_uppercase();
            }
        }
    }
    // "3. Oktober", "am 3. Platz": ordinals, not sentence ends.
    if i > 0 && c[i - 1].is_ascii_digit() {
        let mut s = i;
        while s > 0 && c[s - 1].is_ascii_digit() {
            s -= 1;
        }
        let next_word: String = c[(i + 2).min(c.len())..]
            .iter()
            .take_while(|x| x.is_alphabetic())
            .collect();
        if MONTHS.contains(&next_word.as_str()) {
            return false;
        }
        let head: String = c[..s].iter().collect();
        let prev_word = head
            .trim_end()
            .rsplit(' ')
            .next()
            .unwrap_or("")
            .to_lowercase();
        if ORDINAL_BEFORE.contains(&prev_word.as_str()) && i - s <= 2 {
            return false;
        }
    }
    next.is_uppercase() || next.is_ascii_digit() || matches!(next, '„' | '"' | '*' | '(')
}

/// The whole text at once, spoken in `lang`.
pub fn sentences(md: &str, lang: Lang) -> Vec<String> {
    let mut s = Segmenter::new();
    let mut pieces = s.push(md);
    pieces.extend(s.finish());
    pieces.iter().filter_map(|p| p.speakable(lang)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn speak(pieces: Vec<Piece>) -> Vec<String> {
        pieces
            .iter()
            .filter_map(|p| p.speakable(Lang::De))
            .collect()
    }

    #[test]
    fn sentences_and_abbreviations() {
        let segs = sentences(
            "Am 3. Oktober war es warm. Dr. Weber sagt z. B. Folgendes: alles gut usw. Danach regnet es.",
            Lang::De,
        );
        assert_eq!(
            segs,
            vec![
                "Am dritten Oktober war es warm.",
                "Doktor Weber sagt zum Beispiel Folgendes: alles gut und so weiter.",
                "Danach regnet es."
            ]
        );
    }

    #[test]
    fn streaming_emits_early() {
        let mut s = Segmenter::new();
        assert!(s.push("Das ist der erste Satz.").is_empty());
        assert_eq!(speak(s.push(" D")), vec!["Das ist der erste Satz."]);
        assert!(s.push("er zweite").is_empty());
        assert_eq!(speak(s.finish()), vec!["Der zweite."]);
    }

    #[test]
    fn markdown_answer_streams_block_by_block() {
        let answer = "## Wetter in München\n\nFür **morgen** sieht es in München so aus:\n\n\
                      - Vormittags *bewölkt*, um die 4 °C\n- Nachmittags Sonne, bis 9 °C\n\n\
                      | Zeit | Temperatur |\n|---|---|\n| 9 Uhr | 4 °C |\n\nEin Schirm ist kaum nötig.\n";
        let mut seg = Segmenter::new();
        let mut first_at = None;
        let mut out = Vec::new();
        let mut pos = 0;
        for word in answer.split_inclusive(' ') {
            pos += word.len();
            let pieces = seg.push(word);
            if first_at.is_none() && !pieces.is_empty() {
                first_at = Some(pos);
            }
            out.extend(pieces);
        }
        out.extend(seg.finish());
        let first_at = first_at.expect("nothing while streaming");
        assert!(first_at < 40, "first piece only after {first_at} bytes");
        assert_eq!(
            speak(out),
            [
                "Wetter in München.",
                "Für morgen sieht es in München so aus:",
                "Vormittags bewölkt, um die vier Grad Celsius.",
                "Nachmittags Sonne, bis neun Grad Celsius.",
                "neun Uhr: Temperatur vier Grad Celsius.",
                "Ein Schirm ist kaum nötig."
            ]
        );
    }

    #[test]
    fn abbreviation_split_across_chunks() {
        let mut seg = Segmenter::new();
        let mut out = Vec::new();
        let text = "Das sind z. B. drei Grad mehr. Sagt Dr. Weber vom Wetterdienst. ";
        for c in text.chars().collect::<Vec<_>>().chunks(4) {
            out.extend(seg.push(&c.iter().collect::<String>()));
        }
        out.extend(seg.finish());
        assert_eq!(
            speak(out),
            [
                "Das sind zum Beispiel drei Grad mehr.",
                "Sagt Doktor Weber vom Wetterdienst."
            ]
        );
    }

    #[test]
    fn emoji_after_sentence_end() {
        let segs = sentences(
            "Klick auf „Copy Link“. 🙂 Die Anleitung steht dort. 🎉",
            Lang::De,
        );
        assert_eq!(
            segs,
            vec!["Klick auf Copy Link.", "Die Anleitung steht dort."]
        );
    }

    #[test]
    fn markdown_blocks() {
        let md = "Vergleich:\n\n- **Akku:** zehn Stunden\n- Preis\n\n| Modell | Preis |\n|---|---|\n| A | 5 € |\n\n```sh\nls\n```\n\nFertig";
        assert_eq!(
            sentences(md, Lang::De),
            vec![
                "Vergleich:",
                "Akku: zehn Stunden.",
                "Preis.",
                "A: Preis fünf Euro.",
                "Das Codebeispiel steht im Text.",
                "Fertig."
            ]
        );
    }

    #[test]
    fn english_answer() {
        let md = "## Weather\n\nIt will be 9 °C at 3:00 pm. Take e.g. a jacket.\n\n```powershell\nGet-Weather\n```";
        assert_eq!(
            sentences(md, Lang::En),
            vec![
                "Weather.",
                "It will be nine degrees Celsius at three p m.",
                "Take for example a jacket.",
                "The code example is in the text."
            ]
        );
    }

    #[test]
    fn long_table_while_streaming() {
        let mut md = String::from("Werte:\n\n| Tag | Grad |\n|---|---|\n");
        for d in 1..=9 {
            md.push_str(&format!("| Tag {d} | {} |\n", d + 10));
        }
        md.push_str("Danach wird es kälter.");
        let mut s = Segmenter::new();
        let mut pieces = Vec::new();
        for chunk in md.as_bytes().chunks(7) {
            pieces.extend(s.push(std::str::from_utf8(chunk).unwrap()));
        }
        pieces.extend(s.finish());
        let spoken = speak(pieces);
        assert_eq!(spoken.len(), 1 + MAX_TABLE_ROWS + 2, "{spoken:?}");
        assert_eq!(spoken[1], "Tag eins: Grad elf.");
        assert_eq!(spoken[6], "Und vier weitere Zeilen, siehe Text.");
        assert_eq!(spoken[7], "Danach wird es kälter.");
    }

    #[test]
    fn unfinished_code_block_is_announced() {
        let mut s = Segmenter::new();
        let mut pieces = s.push("Hier:\n\n```rust\nfn main() {}\n");
        pieces.extend(s.finish());
        assert_eq!(pieces, [Piece::Text("Hier:".into()), Piece::Code]);
    }

    #[test]
    fn plain_text_is_not_markdown() {
        let mut s = Segmenter::plain();
        let mut pieces =
            s.push("Das ist *nicht* fett. # Kein Titel\n| keine | Tabelle\n\nZweiter Absatz");
        pieces.extend(s.finish());
        let spoken: Vec<String> = pieces
            .iter()
            .filter_map(|p| p.speakable(Lang::De))
            .collect();
        assert_eq!(
            spoken,
            [
                "Das ist nicht fett. Kein Titel, keine, Tabelle.",
                "Zweiter Absatz."
            ]
        );
    }

    #[test]
    fn first_piece_can_be_split_at_a_comma() {
        let mut s = Segmenter::new();
        s.first_split_chars = Some(40);
        let pieces = s.push("Wenn du morgen früh nach München fährst, solltest du einen Schirm");
        assert_eq!(
            pieces,
            [Piece::Text(
                "Wenn du morgen früh nach München fährst,".into()
            )]
        );
    }
}
