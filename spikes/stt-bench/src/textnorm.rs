//! Text normalisation and WER/CER for German.
//!
//! Engines differ in style (Whisper writes "15", Parakeet may write
//! "fünfzehn"; punctuation and casing vary), and none of that matters for an
//! LLM prompt. So both reference and hypothesis go through the same
//! normaliser before scoring: lowercase, digits spelled out, ß -> ss,
//! punctuation and hyphens become spaces.

const ONES: [&str; 20] = [
    "null", "eins", "zwei", "drei", "vier", "fünf", "sechs", "sieben", "acht", "neun", "zehn", "elf", "zwölf",
    "dreizehn", "vierzehn", "fünfzehn", "sechzehn", "siebzehn", "achtzehn", "neunzehn",
];
const TENS: [&str; 10] = ["", "", "zwanzig", "dreißig", "vierzig", "fünfzig", "sechzig", "siebzig", "achtzig", "neunzig"];

fn under_100(n: u64) -> String {
    if n < 20 {
        return ONES[n as usize].to_string();
    }
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match u {
        0 => TENS[t].to_string(),
        1 => format!("einund{}", TENS[t]),
        _ => format!("{}und{}", ONES[u], TENS[t]),
    }
}

fn under_1000(n: u64) -> String {
    let (h, r) = (n / 100, n % 100);
    let mut s = String::new();
    if h > 0 {
        s.push_str(if h == 1 { "ein" } else { ONES[h as usize] });
        s.push_str("hundert");
    }
    if r > 0 || h == 0 {
        s.push_str(&under_100(r));
    }
    s
}

/// Spells out an integer the way it is spoken. Four-digit numbers from 1100
/// to 1999 are read as years ("neunzehnhundertdreiundsechzig") because in
/// running text they almost always are.
pub fn number_to_words(n: u64) -> Option<String> {
    if (1100..2000).contains(&n) {
        let mut s = under_100(n / 100) + "hundert";
        if n % 100 > 0 {
            s.push_str(&under_100(n % 100));
        }
        return Some(s);
    }
    if n < 1000 {
        return Some(under_1000(n));
    }
    if n < 1_000_000 {
        let (t, r) = (n / 1000, n % 1000);
        let mut head = if t == 1 { "ein".to_string() } else { under_1000(t) };
        if head.ends_with("eins") {
            head.truncate(head.len() - 1); // "einundzwanzig..." is fine, "...eins tausend" is not
        }
        let mut s = head + "tausend";
        if r > 0 {
            s.push_str(&under_1000(r));
        }
        return Some(s);
    }
    None
}

/// Replaces digit runs (with German "1.000" grouping and "3,5" decimals) by
/// words.
fn spell_numbers(s: &str) -> String {
    let chars: Vec<char> = s.chars().collect();
    let mut out = String::with_capacity(s.len() + 16);
    let mut i = 0;
    while i < chars.len() {
        if !chars[i].is_ascii_digit() {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        let mut int_part = String::new();
        while i < chars.len() {
            if chars[i].is_ascii_digit() {
                int_part.push(chars[i]);
                i += 1;
            } else if chars[i] == '.'
                && i + 3 < chars.len()
                && chars[i + 1..i + 4].iter().all(|c| c.is_ascii_digit())
                && chars.get(i + 4).is_none_or(|c| !c.is_ascii_digit())
            {
                i += 1; // thousands separator
            } else {
                break;
            }
        }
        let mut frac = String::new();
        if i + 1 < chars.len() && chars[i] == ',' && chars[i + 1].is_ascii_digit() {
            i += 1;
            while i < chars.len() && chars[i].is_ascii_digit() {
                frac.push(chars[i]);
                i += 1;
            }
        }
        out.push(' ');
        match int_part.parse::<u64>().ok().and_then(number_to_words) {
            Some(w) => out.push_str(&w),
            None => out.push_str(&int_part),
        }
        if !frac.is_empty() {
            out.push_str(" komma");
            for d in frac.chars() {
                out.push(' ');
                out.push_str(ONES[d.to_digit(10).unwrap() as usize]);
            }
        }
        out.push(' ');
    }
    out
}

pub fn normalize(s: &str) -> String {
    let lower = s.to_lowercase().replace('%', " prozent ");
    let spelled = spell_numbers(&lower).replace('ß', "ss");
    let mut out = String::with_capacity(spelled.len());
    let mut last_space = true;
    for ch in spelled.chars() {
        if ch.is_alphanumeric() {
            out.push(ch);
            last_space = false;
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

/// Edit counts for one utterance, so corpus-level rates can be summed
/// (averaging per-clip rates would overweight short clips).
#[derive(Debug, Clone, Copy, Default)]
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

pub fn score(reference: &str, hypothesis: &str) -> ErrorCounts {
    let r = normalize(reference);
    let h = normalize(hypothesis);
    let rw: Vec<&str> = r.split_whitespace().collect();
    let hw: Vec<&str> = h.split_whitespace().collect();
    let rc: Vec<char> = r.chars().collect();
    let hc: Vec<char> = h.chars().collect();
    ErrorCounts {
        word_edits: levenshtein(&rw, &hw),
        ref_words: rw.len(),
        char_edits: levenshtein(&rc, &hc),
        ref_chars: rc.len(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers() {
        assert_eq!(number_to_words(21).unwrap(), "einundzwanzig");
        assert_eq!(number_to_words(101).unwrap(), "einhunderteins");
        assert_eq!(number_to_words(1963).unwrap(), "neunzehnhundertdreiundsechzig");
        assert_eq!(number_to_words(2024).unwrap(), "zweitausendvierundzwanzig");
        assert_eq!(number_to_words(101_000).unwrap(), "einhunderteintausend");
        assert_eq!(number_to_words(70).unwrap(), "siebzig");
    }

    #[test]
    fn normalisation() {
        assert_eq!(normalize("Am 15. August 1940 fielen"), "am fünfzehn august neunzehnhundertvierzig fielen");
        assert_eq!(normalize("Wolfs- oder Hunderudel, Tiere"), "wolfs oder hunderudel tiere");
        assert_eq!(normalize("Größe 3,5 %"), "grösse drei komma fünf prozent");
        assert_eq!(normalize("1.000 Leute"), "eintausend leute");
    }

    #[test]
    fn wer() {
        let e = score("Das ist ein Test.", "das ist kein Test");
        assert_eq!(e.word_edits, 1);
        assert_eq!(e.ref_words, 4);
    }
}
