//! WER of the ASR transcript against the text the voice was given.
//!
//! Parakeet writes "18" or "achtzehn", with or without punctuation, so both
//! sides go through the same normaliser: lowercase, digits spelled out, ß ->
//! ss, punctuation and hyphens become spaces. The scoring follows
//! `spikes/stt-bench` (corpus-level counts, not averaged per clip).

use serde::Serialize;

use crate::normalize::{Lang, de_cardinal, de_year, en_cardinal};

fn spell_digits(s: &str, lang: Lang) -> String {
    let c: Vec<char> = s.chars().collect();
    let (group, dec) = match lang {
        Lang::De => ('.', ','),
        Lang::En => (',', '.'),
    };
    let mut out = String::with_capacity(s.len() + 16);
    let mut i = 0;
    while i < c.len() {
        if !c[i].is_ascii_digit() {
            out.push(c[i]);
            i += 1;
            continue;
        }
        let mut int = String::new();
        while i < c.len() {
            if c[i].is_ascii_digit() {
                int.push(c[i]);
                i += 1;
            } else if c[i] == group
                && i + 3 < c.len()
                && c[i + 1..i + 4].iter().all(|d| d.is_ascii_digit())
                && c.get(i + 4).is_none_or(|d| !d.is_ascii_digit())
            {
                i += 1;
            } else {
                break;
            }
        }
        let mut frac = String::new();
        if i + 1 < c.len() && c[i] == dec && c[i + 1].is_ascii_digit() {
            i += 1;
            while i < c.len() && c[i].is_ascii_digit() {
                frac.push(c[i]);
                i += 1;
            }
        }
        let n: u64 = int.parse().unwrap_or(0);
        out.push(' ');
        out.push_str(&match lang {
            Lang::De if int.len() == 4 => de_year(n),
            Lang::De => de_cardinal(n),
            Lang::En => en_cardinal(n),
        });
        if !frac.is_empty() {
            out.push_str(match lang {
                Lang::De => " komma",
                Lang::En => " point",
            });
            for d in frac.chars() {
                out.push(' ');
                let k = d.to_digit(10).unwrap() as u64;
                out.push_str(&match lang {
                    Lang::De => de_cardinal(k),
                    Lang::En => en_cardinal(k),
                });
            }
        }
        out.push(' ');
    }
    out
}

pub fn normalize(s: &str, lang: Lang) -> String {
    let lower = s.to_lowercase();
    let lower = match lang {
        Lang::De => lower.replace('%', " prozent ").replace('€', " euro ").replace("°c", " grad celsius "),
        Lang::En => lower.replace('%', " percent ").replace("°c", " degrees celsius "),
    };
    let spelled = spell_digits(&lower, lang).replace('ß', "ss");
    let mut out = String::with_capacity(spelled.len());
    let mut last_space = true;
    for ch in spelled.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            last_space = false;
        } else if ch == '\'' && lang == Lang::En {
            // "museum's" stays one word.
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim_end().to_string()
}

fn levenshtein<T: PartialEq>(a: &[T], b: &[T]) -> usize {
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, x) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, y) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(x != y);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

#[derive(Debug, Clone, Copy, Default, Serialize)]
pub struct ErrorCounts {
    pub word_edits: usize,
    pub ref_words: usize,
    pub char_edits: usize,
    pub ref_chars: usize,
}

impl ErrorCounts {
    pub fn add(&mut self, o: ErrorCounts) {
        self.word_edits += o.word_edits;
        self.ref_words += o.ref_words;
        self.char_edits += o.char_edits;
        self.ref_chars += o.ref_chars;
    }
    pub fn wer(&self) -> f64 {
        self.word_edits as f64 / self.ref_words.max(1) as f64
    }
    pub fn cer(&self) -> f64 {
        self.char_edits as f64 / self.ref_chars.max(1) as f64
    }
}

pub fn score(reference: &str, hypothesis: &str, lang: Lang) -> ErrorCounts {
    // Parakeet writes what it hears in written form ("Dr.", "2,4 GB",
    // "14.30 Uhr", "24. Dezember"); the speech normaliser turns that back
    // into the spoken words, so only real mispronunciations count.
    let r = normalize(&crate::normalize::for_speech(reference, lang), lang);
    let h = normalize(&crate::normalize::for_speech(hypothesis, lang), lang);
    // Compounds are often split or joined by the ASR ("Donnerstag Nachmittag");
    // the CER catches that, the WER counts it.
    let rw: Vec<&str> = r.split_whitespace().collect();
    let hw: Vec<&str> = h.split_whitespace().collect();
    let rc: Vec<char> = r.chars().filter(|c| !c.is_whitespace()).collect();
    let hc: Vec<char> = h.chars().filter(|c| !c.is_whitespace()).collect();
    ErrorCounts { word_edits: levenshtein(&rw, &hw), ref_words: rw.len(), char_edits: levenshtein(&rc, &hc), ref_chars: rc.len() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalisation() {
        assert_eq!(normalize("Am 15. August 1940 fielen", Lang::De), "am fünfzehn august neunzehnhundertvierzig fielen");
        assert_eq!(normalize("Größe 3,5 %", Lang::De), "grösse drei komma fünf prozent");
        assert_eq!(normalize("It's 21.5 %", Lang::En), "its twenty one point five percent");
        let e = score("Das ist ein Test.", "das ist kein Test", Lang::De);
        assert_eq!((e.word_edits, e.ref_words), (1, 4));
    }
}
