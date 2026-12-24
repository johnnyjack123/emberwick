//! Non-GPL phonemiser experiment for the German Piper voices: a pronunciation
//! lexicon (voicegarden-lexicons `de`, from gruut-lang-de, i.e. Wiktionary
//! data under CC BY-SA 4.0) plus compound splitting, mapped to the symbol
//! conventions espeak-ng used when the voices were trained.
//!
//! Words that are neither in the lexicon nor splittable count as OOV and fall
//! back to a crude letter reading, so the WER shows what a lexicon-only
//! product would sound like.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};

const FUNCTION_WORDS: &[&str] = &[
    "der", "die", "das", "den", "dem", "des", "ein", "eine", "einen", "einem", "einer", "es", "in", "im", "am", "an",
    "auf", "aus", "bei", "mit", "von", "vom", "zu", "zum", "zur", "für", "und", "oder", "ist", "sind", "wird", "hat",
    "ich", "du", "er", "sie", "wir", "ihr", "sich", "mich", "dich", "dir", "mir", "nicht", "als", "wie", "dass", "ob",
];

pub struct Lexicon {
    map: HashMap<String, Vec<String>>,
    pub oov: Vec<String>,
}

/// gruut symbols -> espeak-ng symbols as the thorsten voices know them.
fn to_espeak(sym: &str) -> &str {
    match sym {
        "g" => "ɡ",
        "t͡s" => "ts",
        "p͡f" => "pf",
        "t͡ʃ" => "tʃ",
        "d͡ʒ" => "dʒ",
        "aɪ̯" => "aɪ",
        "aʊ̯" => "aʊ",
        "ɔʏ̯" => "ɔø",
        // espeak writes consonantal r as a tap and vocalic r as ɜ.
        "ʁ" => "ɾ",
        "ɐ" => "ɜ",
        "ʔ" => "",
        "χ" => "x",
        "ãː" => "ɑ̃ː",
        s => s,
    }
}

/// Many entries of this lexicon are letter-by-letter transcriptions: "ei" as
/// `a eː` (33k of 42k words with ei/ai), "au" as `a oː`, "eu" as `ɔ ɔʏ̯`, and
/// doubled consonants (`l l`). German has no geminates, so these repairs are safe.
fn repair<'a>(word: &str, syms: Vec<&'a str>) -> Vec<&'a str> {
    let ei = ["ei", "ai", "ey", "ay"].iter().any(|d| word.contains(d));
    let au = word.contains("au");
    let eu = word.contains("eu") || word.contains("äu");
    let mut out: Vec<&str> = Vec::with_capacity(syms.len());
    for s in syms {
        let prev = out.last().copied();
        match (prev, s) {
            (Some("a"), "eː") if ei => *out.last_mut().unwrap() = "aɪ̯",
            (Some("a"), "oː" | "uː") if au => *out.last_mut().unwrap() = "aʊ̯",
            (Some("ɔ"), "ɔʏ̯") => *out.last_mut().unwrap() = "ɔʏ̯",
            (Some("ə" | "ɛ"), "uː") if eu => *out.last_mut().unwrap() = "ɔʏ̯",
            (Some(p), s) if p == s && !is_vowel(s) => {}
            _ => out.push(s),
        }
    }
    out
}

fn is_vowel(sym: &str) -> bool {
    sym.chars().next().is_some_and(|c| "aeiouyɛɪʊɔœøʏəɐɑæɒ".contains(c))
}

impl Lexicon {
    pub fn load(path: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("read {}", path.display()))?;
        let mut map = HashMap::with_capacity(300_000);
        for line in text.lines() {
            if let Some((w, p)) = line.split_once('\t') {
                map.entry(w.to_string()).or_insert_with(|| repair(w, p.split_whitespace().collect()).into_iter().map(|s| to_espeak(s).to_string()).collect());
            }
        }
        Ok(Self { map, oov: Vec::new() })
    }

    pub fn len(&self) -> usize {
        self.map.len()
    }

    pub fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    /// Longest-prefix compound split ("Netzwerkkabel" -> netzwerk + kabel),
    /// with the linking "s" ("Bundes|regierung").
    fn split(&self, w: &str, depth: usize) -> Option<Vec<String>> {
        if let Some(p) = self.map.get(w) {
            return Some(p.clone());
        }
        if depth > 3 {
            return None;
        }
        let chars: Vec<char> = w.chars().collect();
        for cut in (3..chars.len().saturating_sub(2)).rev() {
            let head: String = chars[..cut].iter().collect();
            let tail: String = chars[cut..].iter().collect();
            let head_ph = self.map.get(&head).cloned().or_else(|| {
                head.strip_suffix('s').and_then(|h| self.map.get(h)).map(|p| {
                    let mut p = p.clone();
                    p.push("s".into());
                    p
                })
            });
            if let Some(mut hp) = head_ph {
                if let Some(tp) = self.split(&tail, depth + 1) {
                    hp.extend(tp);
                    return Some(hp);
                }
            }
        }
        None
    }

    fn letters(w: &str) -> Vec<String> {
        // Crude fallback: one sound per letter. Only to keep the sentence going.
        let mut out = Vec::new();
        let c: Vec<char> = w.chars().collect();
        let mut i = 0;
        while i < c.len() {
            let two: String = c[i..(i + 2).min(c.len())].iter().collect();
            let three: String = c[i..(i + 3).min(c.len())].iter().collect();
            let (ph, n): (&str, usize) = if three == "sch" {
                ("ʃ", 3)
            } else {
                match two.as_str() {
                    "ch" => ("ç", 2),
                    "ei" | "ai" => ("aɪ", 2),
                    "eu" | "äu" => ("ɔø", 2),
                    "au" => ("aʊ", 2),
                    "ie" => ("iː", 2),
                    "ng" => ("ŋ", 2),
                    "ck" => ("k", 2),
                    _ => {
                        let s = match c[i] {
                            'a' => "a",
                            'b' => "b",
                            'c' => "k",
                            'd' => "d",
                            'e' => "ɛ",
                            'f' | 'v' => "f",
                            'g' => "ɡ",
                            'h' => "h",
                            'i' => "ɪ",
                            'j' => "j",
                            'k' | 'q' => "k",
                            'l' => "l",
                            'm' => "m",
                            'n' => "n",
                            'o' => "ɔ",
                            'p' => "p",
                            'r' => "ɾ",
                            's' => "s",
                            't' => "t",
                            'u' => "ʊ",
                            'w' => "v",
                            'x' => "ks",
                            'y' => "ʏ",
                            'z' => "ts",
                            'ä' => "ɛ",
                            'ö' => "œ",
                            'ü' => "ʏ",
                            'ß' => "s",
                            _ => "",
                        };
                        (s, 1)
                    }
                }
            };
            if !ph.is_empty() {
                out.push(ph.to_string());
            }
            i += n;
        }
        out
    }

    /// One word -> espeak-style IPA with a primary stress on the first vowel
    /// (the lexicon has no stress marks; German stresses the first syllable
    /// in most native words).
    pub fn word(&mut self, w: &str) -> String {
        let lw = w.to_lowercase();
        let syms = match self.split(&lw, 0) {
            Some(s) => s.into_iter().filter(|x| !x.is_empty()).collect(),
            None => {
                self.oov.push(w.to_string());
                Self::letters(&lw)
            }
        };
        // espeak conventions the voices were trained on: word-initial r is a
        // trill "r", vocalic r after a long vowel is "ɾ" (fyːɾ, bɛːɾ), else "ɜ".
        let mut syms: Vec<String> = syms;
        for k in 0..syms.len() {
            if k == 0 && syms[k] == "ɾ" {
                syms[k] = "r".into();
            } else if k > 0 && syms[k] == "ɜ" && syms[k - 1].ends_with('ː') {
                syms[k] = "ɾ".into();
            }
        }
        let mut out = String::new();
        // Function words stay unstressed; with an unstressed prefix the
        // stress moves to the second vowel ("verschoben", "Bereich").
        let mut stressed = FUNCTION_WORDS.contains(&lw.as_str());
        let mut skip = usize::from(["be", "ge", "er", "ver", "zer", "ent", "emp"].iter().any(|p| lw.starts_with(p) && lw.len() > p.len() + 3));
        for s in syms {
            if !stressed && is_vowel(&s) && skip > 0 {
                skip -= 1;
            } else if !stressed && is_vowel(&s) {
                out.push('ˈ');
                stressed = true;
            }
            out.push_str(&s);
        }
        out
    }

    /// Text (already normalised: no digits) -> IPA with punctuation.
    pub fn phonemize(&mut self, text: &str) -> String {
        let mut out = String::new();
        let mut word = String::new();
        for ch in text.chars().chain(std::iter::once(' ')) {
            if ch.is_alphabetic() || ch == '\'' {
                word.push(ch);
                continue;
            }
            if !word.is_empty() {
                if !out.is_empty() && !out.ends_with(' ') {
                    out.push(' ');
                }
                let w = std::mem::take(&mut word);
                out.push_str(&self.word(&w));
            }
            if matches!(ch, '.' | ',' | ';' | ':' | '!' | '?') {
                out.push(ch);
            }
        }
        out.trim().to_string()
    }
}
