//! Streaming segmentation: the LLM streams Markdown token by token, the
//! voice should start as soon as the first sentence is complete. This turns
//! the growing text into speakable segments (sentences, list items, table
//! rows) without waiting for the whole answer.
//!
//! Line-based, like the answer arrives: a sentence inside a paragraph is
//! complete once the character after its end is known (so "z. B." and
//! "3. Oktober" can be told apart from a sentence end); list items, headings
//! and table rows are complete with their line; code blocks are skipped as
//! a whole.

use crate::markdown::to_speech_blocks;
use crate::normalize::{Lang, for_speech};

/// Abbreviations whose period never ends a sentence.
const NO_END: &[&str] = &[
    "z. B.", "z.B.", "d. h.", "d.h.", "u. a.", "u.a.", "u. U.", "o. Ä.", "z. T.", "s. o.", "s. u.", "ca.", "Dr.", "Prof.",
    "Nr.", "inkl.", "exkl.", "ggf.", "evtl.", "vgl.", "bspw.", "Mio.", "Mrd.", "Tel.", "max.", "min.", "e.g.", "i.e.",
    "approx.", "Mr.", "Mrs.", "vs.",
];
/// Abbreviations that may also end a sentence (then the next word is capitalised).
const MAY_END: &[&str] = &["usw.", "etc.", "bzw.", "Min.", "Std.", "Sek."];
const MONTHS: &[&str] = &[
    "Januar", "Februar", "März", "April", "Mai", "Juni", "Juli", "August", "September", "Oktober", "November", "Dezember",
];
const ORDINAL_BEFORE: &[&str] = &["am", "vom", "zum", "beim", "im", "dem", "der", "die", "das", "den", "seit", "ab", "bis"];

pub struct Segmenter {
    lang: Lang,
    /// Complete lines of the current paragraph.
    para: String,
    /// Characters of the paragraph text already emitted.
    consumed: usize,
    /// The incomplete last line.
    line: String,
    in_code: bool,
    header: Option<Vec<String>>,
    /// Split the first segment at a comma once it is longer than this.
    pub first_split_chars: Option<usize>,
    emitted: usize,
}

fn cells(line: &str) -> Vec<String> {
    let t = line.trim().trim_start_matches('|').trim_end_matches('|');
    t.split('|').map(|c| c.trim().to_string()).collect()
}

fn is_list_item(line: &str) -> bool {
    let t = line.trim_start();
    t.starts_with("- ") || t.starts_with("* ") || t.starts_with("+ ") || {
        let digits = t.chars().take_while(|c| c.is_ascii_digit()).count();
        digits > 0 && t[digits..].starts_with(". ")
    }
}

impl Segmenter {
    pub fn new(lang: Lang) -> Self {
        Self { lang, para: String::new(), consumed: 0, line: String::new(), in_code: false, header: None, first_split_chars: None, emitted: 0 }
    }

    /// Markdown fragment -> plain speakable text (inline markup removed, normalised).
    fn speak(&self, md: &str) -> Option<String> {
        let plain = to_speech_blocks(md, self.lang).join(" ");
        let t = for_speech(&plain, self.lang);
        if t.chars().any(|c| c.is_alphanumeric()) { Some(t) } else { None }
    }

    fn emit(&mut self, out: &mut Vec<String>, md: &str) {
        if let Some(t) = self.speak(md) {
            self.emitted += 1;
            out.push(t);
        }
    }

    /// Feeds a streamed chunk; returns segments that became complete.
    pub fn push(&mut self, chunk: &str) -> Vec<String> {
        let mut out = Vec::new();
        for ch in chunk.chars() {
            if ch == '\n' {
                let line = std::mem::take(&mut self.line);
                self.complete_line(&line, &mut out);
            } else {
                self.line.push(ch);
            }
        }
        // Sentences of the open paragraph line that are already complete.
        let l = self.line.trim_start();
        if !self.in_code && !l.is_empty() && !l.starts_with('|') && !l.starts_with('#') && !l.starts_with("``") && !is_list_item(l) {
            let text = self.paragraph_text();
            self.sentences(&text, &mut out);
        }
        out
    }

    pub fn finish(&mut self) -> Vec<String> {
        let mut out = Vec::new();
        let line = std::mem::take(&mut self.line);
        if !line.is_empty() {
            self.complete_line(&line, &mut out);
        }
        self.flush_paragraph(&mut out);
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

    fn flush_paragraph(&mut self, out: &mut Vec<String>) {
        let text = std::mem::take(&mut self.para);
        let rest: String = text.chars().skip(self.consumed).collect();
        self.consumed = 0;
        if !rest.trim().is_empty() {
            self.emit(out, rest.trim());
        }
    }

    fn complete_line(&mut self, line: &str, out: &mut Vec<String>) {
        let t = line.trim();
        if self.in_code {
            if t.starts_with("```") {
                self.in_code = false;
                let note = to_speech_blocks("```\nx\n```", self.lang).join(" ");
                self.emitted += 1;
                out.push(note);
            }
            return;
        }
        if t.starts_with("```") {
            self.flush_paragraph(out);
            self.in_code = true;
            return;
        }
        if t.is_empty() {
            self.flush_paragraph(out);
            self.header = None;
            return;
        }
        if t.starts_with('|') {
            self.flush_paragraph(out);
            let row = cells(t);
            if row.iter().all(|c| !c.is_empty() && c.chars().all(|x| matches!(x, '-' | ':' | ' '))) {
                return;
            }
            match &self.header {
                None => self.header = Some(row),
                Some(h) => {
                    let mut parts = Vec::new();
                    for (k, v) in row.iter().enumerate().skip(1) {
                        match h.get(k) {
                            Some(hk) if !hk.is_empty() => parts.push(format!("{hk} {v}")),
                            _ => parts.push(v.clone()),
                        }
                    }
                    let md = format!("{}: {}.", row.first().cloned().unwrap_or_default(), parts.join(", "));
                    self.emit(out, &md);
                }
            }
            return;
        }
        if is_list_item(t) || t.starts_with('#') {
            self.flush_paragraph(out);
            self.emit(out, t);
            return;
        }
        // Paragraph line: keep it and split complete sentences.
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
    fn sentences(&mut self, text: &str, out: &mut Vec<String>) {
        let c: Vec<char> = text.chars().collect();
        let mut i = self.consumed;
        while i < c.len() {
            if matches!(c[i], '.' | '!' | '?' | '…') {
                // The end may be followed by closing quotes, brackets or emphasis.
                let mut e = i + 1;
                while e < c.len() && matches!(c[e], '“' | '"' | '”' | '«' | '»' | ')' | '*' | '_') {
                    e += 1;
                }
                if e + 1 < c.len() && c[e] == ' ' {
                    // Emoji after the end ("Geschafft! 🎉 Jetzt …") belong to the
                    // finished sentence; the next real character decides.
                    let mut n = e + 1;
                    while n < c.len() && (c[n] == ' ' || crate::normalize::is_emoji(c[n])) {
                        n += 1;
                    }
                    if n < c.len() && self.is_end(&c, i, c[n]) {
                        let s: String = c[self.consumed..n].iter().collect();
                        self.consumed = n;
                        self.emit(out, s.trim());
                        i = n;
                        continue;
                    }
                }
            }
            i += 1;
        }
        // Long first segment: split at a comma so the voice can start earlier.
        if let (Some(max), 0) = (self.first_split_chars, self.emitted) {
            let rest: Vec<char> = c[self.consumed.min(c.len())..].to_vec();
            if rest.len() > max {
                if let Some(k) = (24..rest.len().saturating_sub(1)).rev().find(|&k| rest[k] == ',' && rest[k + 1] == ' ') {
                    let s: String = rest[..=k].iter().collect();
                    self.consumed += k + 2;
                    self.emit(out, s.trim());
                }
            }
        }
    }

    fn is_end(&self, c: &[char], i: usize, next: char) -> bool {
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
            let next_word: String = c[(i + 2).min(c.len())..].iter().take_while(|x| x.is_alphabetic()).collect();
            if MONTHS.contains(&next_word.as_str()) {
                return false;
            }
            let head: String = c[..s].iter().collect();
            let prev_word = head.trim_end().rsplit(' ').next().unwrap_or("").to_lowercase();
            if self.lang == Lang::De && ORDINAL_BEFORE.contains(&prev_word.as_str()) && i - s <= 2 {
                return false;
            }
        }
        next.is_uppercase() || next.is_ascii_digit() || matches!(next, '„' | '"' | '*' | '(')
    }
}

/// Does the period at `i` end a sentence? (abbreviations, ordinals)
pub fn period_ends_sentence(c: &[char], i: usize) -> bool {
    let mut k = i + 1;
    while k < c.len() && c[k].is_whitespace() {
        k += 1;
    }
    match c.get(k) {
        Some(&next) => Segmenter::new(Lang::De).is_end(c, i, next),
        None => true,
    }
}

/// Whole text at once (for the non-streaming runs).
pub fn segments(md: &str, lang: Lang) -> Vec<String> {
    let mut s = Segmenter::new(lang);
    let mut out = s.push(md);
    out.extend(s.finish());
    out
}

/// Plain sentences without normalisation (raw runs: what the engine does by itself).
pub fn raw_sentences(text: &str) -> Vec<String> {
    let mut s = Segmenter::new(Lang::De);
    let c: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut start = 0;
    let mut i = 0;
    while i < c.len() {
        if matches!(c[i], '.' | '!' | '?') && i + 2 < c.len() && c[i + 1] == ' ' && s.is_end(&c, i, c[i + 2]) {
            out.push(c[start..=i].iter().collect::<String>().trim().to_string());
            start = i + 2;
            i += 2;
            continue;
        }
        i += 1;
    }
    let rest: String = c[start..].iter().collect();
    if !rest.trim().is_empty() {
        out.push(rest.trim().to_string());
    }
    s.emitted = out.len();
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_and_abbreviations() {
        let segs = segments("Am 3. Oktober war es warm. Dr. Weber sagt z. B. Folgendes: alles gut usw. Danach regnet es.", Lang::De);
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
        let mut s = Segmenter::new(Lang::De);
        assert!(s.push("Das ist der erste Satz.").is_empty());
        assert_eq!(s.push(" D"), vec!["Das ist der erste Satz."]);
        assert!(s.push("er zweite").is_empty());
        assert_eq!(s.finish(), vec!["Der zweite."]);
    }

    #[test]
    fn abbreviation_split_across_chunks() {
        let mut seg = Segmenter::new(Lang::De);
        let mut out = Vec::new();
        let text = "Das sind z. B. drei Grad mehr. Sagt Dr. Weber vom Wetterdienst. ";
        for c in text.chars().collect::<Vec<_>>().chunks(4) {
            out.extend(seg.push(&c.iter().collect::<String>()));
        }
        out.extend(seg.finish());
        assert_eq!(out, ["Das sind zum Beispiel drei Grad mehr.", "Sagt Doktor Weber vom Wetterdienst."]);
    }

    #[test]
    fn emoji_after_sentence_end() {
        let segs = segments("Klick auf „Copy Link“. 🙂 Die Anleitung steht dort. 🎉", Lang::De);
        assert_eq!(segs, vec!["Klick auf Copy Link.", "Die Anleitung steht dort."]);
    }

    #[test]
    fn markdown_blocks() {
        let md = "Vergleich:\n\n- **Akku:** zehn Stunden\n- Preis\n\n| Modell | Preis |\n|---|---|\n| A | 5 € |\n\n```sh\nls\n```\n\nFertig";
        assert_eq!(
            segments(md, Lang::De),
            vec!["Vergleich:", "Akku: zehn Stunden.", "Preis.", "A: Preis fünf Euro.", "Das Codebeispiel steht im Text.", "Fertig."]
        );
    }
}
