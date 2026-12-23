//! Character dictionary for CTC decoding.
//!
//! The official PaddlePaddle ONNX exports ship the dictionary inside
//! `inference.yml` (`PostProcess.character_dict`) instead of a separate
//! `*_dict.txt`. We read that list directly so the model folder from Hugging
//! Face can be used as-is, without a YAML dependency: the list only uses plain
//! and single-quoted scalars.

use std::path::Path;

use crate::error::OcrError;

/// Which characters the recognizer is allowed to emit.
///
/// The Latin PP-OCRv5 dictionary also covers Greek, math operators, roman
/// numeral glyphs and circled digits. On German screen text those classes only
/// ever show up as confusions (`.docx` -> `.doα`), so decoding can skip them:
/// at each CTC step the best *allowed* class wins, which costs nothing at
/// inference time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Charset {
    /// Everything in the model's dictionary.
    All,
    /// Latin script incl. Latin Extended (names like Dvořák, Łódź), plus the
    /// punctuation, currency, arrow and check-mark symbols of everyday UI text.
    Latin,
    /// Like `Latin`, but letters limited to Latin-1 (German and Western
    /// European). Accented letters from other alphabets then degrade to their
    /// closest Latin-1 reading.
    German,
}

impl Charset {
    pub fn allows(self, entry: &str) -> bool {
        let Some(c) = entry.chars().next() else { return true };
        let cp = c as u32;
        match self {
            Charset::All => true,
            Charset::Latin => (cp < 0x250 && latin1_ok(c)) || (0x1E00..0x1F00).contains(&cp) || ui_symbol(c),
            Charset::German => (cp < 0x100 && latin1_ok(c)) || ui_symbol(c),
        }
    }
}

/// Spacing diacritics and rare signs in Latin-1 that only appear as
/// misreadings of ' , - | in screen text.
fn latin1_ok(c: char) -> bool {
    !matches!(c, '´' | '¨' | '¯' | '¸' | '¤' | '¦')
}

/// Non-Latin-block symbols that real German UI and documents do use.
fn ui_symbol(c: char) -> bool {
    matches!(
        c,
        '‐' | '‑' | '‒' | '–' | '—' | '―' | '‘' | '’' | '‚' | '“' | '”' | '„' | '…' | '•' | '‰' | '′' | '″'
            | '‹' | '›' | '†' | '™' | '№' | '←' | '↑' | '→' | '↓' | '↔' | '↕' | '⇐' | '⇒' | '⇔' | '−' | '≈'
            | '≠' | '≤' | '≥' | '∞' | '√' | '✓' | '✔' | '✗' | '✘' | '✕' | '●' | '▪' | '▫' | '▶' | '◀' | '□'
            | '⌀'
    ) || (0x20A0..0x20D0).contains(&(c as u32))
}

/// Class index -> string. Index 0 is the CTC blank and maps to "".
#[derive(Clone, Debug)]
pub struct CharDict {
    classes: Vec<String>,
    /// Per class: may the decoder emit it? Blank and space are always allowed.
    allowed: Vec<bool>,
}

impl CharDict {
    pub fn load(path: &Path) -> Result<Self, OcrError> {
        let fail = |detail: String| OcrError::Dictionary { path: path.to_path_buf(), detail };
        let text = emberwick_core::files::read_to_string(path).map_err(|e| fail(e.to_string()))?;
        let chars = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("yml") || e.eq_ignore_ascii_case("yaml")) {
            parse_yml_dict(&text).map_err(fail)?
        } else {
            // Classic PaddleOCR dict: one entry per line.
            text.lines().map(|l| l.trim_end_matches('\r').to_string()).filter(|l| !l.is_empty()).collect()
        };
        if chars.is_empty() {
            return Err(fail("leer".into()));
        }
        Ok(Self::from_chars(chars))
    }

    /// PaddleOCR's `CTCLabelDecode` prepends the blank and, with
    /// `use_space_char` (on for all PP-OCRv5 rec models), appends a space.
    pub fn from_chars(chars: Vec<String>) -> Self {
        let mut classes = Vec::with_capacity(chars.len() + 2);
        classes.push(String::new());
        classes.extend(chars);
        classes.push(" ".to_string());
        let allowed = vec![true; classes.len()];
        Self { classes, allowed }
    }

    /// Restricts decoding to `charset`; returns how many classes remain.
    pub fn restrict(&mut self, charset: Charset) -> usize {
        let last = self.classes.len() - 1;
        for (i, (c, ok)) in self.classes.iter().zip(self.allowed.iter_mut()).enumerate() {
            *ok = i == 0 || i == last || charset.allows(c);
        }
        self.allowed.iter().filter(|&&ok| ok).count()
    }

    pub fn allowed(&self) -> &[bool] {
        &self.allowed
    }

    pub fn num_classes(&self) -> usize {
        self.classes.len()
    }

    pub fn get(&self, class: usize) -> &str {
        self.classes.get(class).map(String::as_str).unwrap_or("")
    }

    pub fn space_class(&self) -> usize {
        self.classes.len() - 1
    }
}

fn parse_yml_dict(text: &str) -> Result<Vec<String>, String> {
    let mut lines = text.lines();
    let mut found = false;
    for l in lines.by_ref() {
        if l.trim_end() == "  character_dict:" {
            found = true;
            break;
        }
    }
    if !found {
        return Err("no `character_dict:` list in yml".into());
    }
    let mut out = Vec::new();
    for l in lines {
        let l = l.trim_end_matches('\r');
        let Some(item) = l.strip_prefix("  - ") else { break };
        out.push(unquote_yaml_scalar(item)?);
    }
    if out.is_empty() {
        return Err("empty character_dict".into());
    }
    Ok(out)
}

fn unquote_yaml_scalar(s: &str) -> Result<String, String> {
    if let Some(inner) = s.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
        return Ok(inner.replace("''", "'"));
    }
    if s.starts_with('"') {
        // Not used by the PP-OCRv5 exports; refuse rather than mis-decode.
        return Err(format!("double-quoted yaml scalar not supported: {s}"));
    }
    Ok(s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_and_plain_entries() {
        let yml = "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - '0'\n  - ''''\n  - ä\n  - ß\nFoo: 1\n";
        let d = parse_yml_dict(yml).unwrap();
        assert_eq!(d, vec!["0", "'", "ä", "ß"]);
    }

    #[test]
    fn charset_keeps_german_and_drops_lookalikes() {
        let mut d = CharDict::from_chars(["a", "ä", "ß", "€", "„", "α", "Ⅰ", "ł", "∑"].map(String::from).to_vec());
        d.restrict(Charset::German);
        let allowed: Vec<&str> = (0..d.num_classes()).filter(|&i| d.allowed()[i]).map(|i| d.get(i)).collect();
        assert_eq!(allowed, vec!["", "a", "ä", "ß", "€", "„", " "]);
        d.restrict(Charset::Latin);
        assert!(d.allowed()[8], "ł is Latin Extended-A");
        assert!(!d.allowed()[6], "α is Greek");
    }
}
