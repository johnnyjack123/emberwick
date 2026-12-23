//! Typed phrase -> keyword slots, for character models (zipfa) and for the
//! IPA phone model (ZIPA).
//!
//! The phone path needs a pronunciation. A full G2P (espeak-ng is GPL, neural
//! G2P models are large) is overkill: the matcher compares broad phone
//! classes (all front close vowels alike, voiced = voiceless, all r sounds
//! alike, length ignored), so a page of German and English spelling rules is
//! enough. Each word gets a German and an English reading; the phrase keeps
//! the distinct combinations as variants and the spotter takes the best.

use crate::kwspot::{Phrase, Slot, Variant};

/// One phone of a reading; `opt` = may be missing in fast speech or accents.
#[derive(Clone, Debug, PartialEq)]
pub struct Ph {
    pub p: &'static str,
    pub opt: bool,
}

fn ph(p: &'static str) -> Ph {
    Ph { p, opt: false }
}
fn opt(p: &'static str) -> Ph {
    Ph { p, opt: true }
}

pub fn normalize_words(text: &str) -> Vec<String> {
    text.to_lowercase()
        .split(|c: char| !(c.is_alphabetic() || c == '\''))
        .filter(|w| !w.is_empty())
        .map(|w| w.replace('\'', ""))
        .collect()
}

fn is_vowel(c: char) -> bool {
    matches!(c, 'a' | 'e' | 'i' | 'o' | 'u' | 'y' | 'ä' | 'ö' | 'ü')
}

/// Small lexicon for words whose spelling rules fail and that are typical
/// in wake phrases. Both readings, German first.
fn lexicon(word: &str) -> Option<(Vec<Ph>, Vec<Ph>)> {
    let v = |x: &[&'static str]| -> Vec<Ph> {
        x.iter().map(|s| if let Some(r) = s.strip_prefix('?') { opt(leak(r)) } else { ph(leak(s)) }).collect()
    };
    Some(match word {
        "hey" | "hei" | "hej" => (v(&["h", "a", "?ɪ"]), v(&["h", "e", "?ɪ"])),
        "hi" => (v(&["h", "a", "?ɪ"]), v(&["h", "a", "?ɪ"])),
        "hallo" => (v(&["h", "a", "l", "o"]), v(&["h", "a", "l", "o", "?ʊ"])),
        "hello" => (v(&["h", "ɛ", "l", "o"]), v(&["h", "ɛ", "l", "o", "?ʊ"])),
        "ok" | "okay" | "okey" | "oke" => (v(&["o", "k", "e", "?ɪ"]), v(&["o", "?ʊ", "k", "e", "?ɪ"])),
        "computer" => (v(&["k", "ɔ", "m", "p", "j", "u", "t", "ɐ"]), v(&["k", "ə", "m", "p", "j", "u", "t", "ə", "?ɹ"])),
        _ => return None,
    })
}

fn leak(s: &str) -> &'static str {
    // Lexicon strings are literals already; this only satisfies the type.
    Box::leak(s.to_string().into_boxed_str())
}

pub fn german(word: &str) -> Vec<Ph> {
    if let Some((de, _)) = lexicon(word) {
        return de;
    }
    let w: Vec<char> = word.chars().collect();
    let n = w.len();
    let at = |i: usize, s: &str| -> bool {
        let s: Vec<char> = s.chars().collect();
        i + s.len() <= n && w[i..i + s.len()] == s[..]
    };
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let c = w[i];
        let prev = if i > 0 { Some(w[i - 1]) } else { None };
        let next = w.get(i + 1).copied();
        let end = |len: usize| i + len == n;
        macro_rules! emit { ($len:expr, $($p:expr),*) => {{ $(out.push($p);)* i += $len; continue; }} }
        if at(i, "tsch") { emit!(4, ph("t"), ph("ʃ")) }
        if at(i, "sch") { emit!(3, ph("ʃ")) }
        if i == 0 && (at(i, "sp") || at(i, "st")) { emit!(1, ph("ʃ")) }
        if at(i, "chs") { emit!(3, ph("k"), ph("s")) }
        if at(i, "ch") {
            let back = matches!(prev, Some('a' | 'o' | 'u'));
            emit!(2, ph(if back { "x" } else { "ç" }))
        }
        if at(i, "ck") { emit!(2, ph("k")) }
        if at(i, "ph") { emit!(2, ph("f")) }
        if at(i, "qu") { emit!(2, ph("k"), ph("v")) }
        if at(i, "th") { emit!(2, ph("t")) }
        if at(i, "dt") || at(i, "tt") || at(i, "td") { emit!(2, ph("t")) }
        if at(i, "tz") { emit!(2, ph("t"), ph("s")) }
        if at(i, "ng") { emit!(2, ph("ŋ")) }
        if at(i, "nk") { emit!(2, ph("ŋ"), ph("k")) }
        if at(i, "ig") && end(2) { emit!(2, ph("ɪ"), ph("ç")) }
        if at(i, "ie") { emit!(2, ph("i")) }
        if at(i, "ei") || at(i, "ai") || at(i, "ey") || at(i, "ay") { emit!(2, ph("a"), opt("ɪ")) }
        if at(i, "eu") || at(i, "äu") { emit!(2, ph("ɔ"), opt("ʏ")) }
        if at(i, "au") { emit!(2, ph("a"), opt("ʊ")) }
        if at(i, "er") && end(2) && i > 0 { emit!(2, ph("ɐ")) }
        if at(i, "en") && end(2) && i > 0 { emit!(2, opt("ə"), ph("n")) }
        if at(i, "el") && end(2) && i > 0 { emit!(2, opt("ə"), ph("l")) }
        if c == 'e' && end(1) && i > 0 { emit!(1, ph("ə")) }
        if is_vowel(c) && next == Some('h') && w.get(i + 2).is_none_or(|&x| !is_vowel(x)) {
            // Lengthening h.
            let p = vowel_de(c);
            emit!(2, ph(p))
        }
        if is_vowel(c) && next == Some(c) { emit!(2, ph(vowel_de(c))) }
        if is_vowel(c) { emit!(1, ph(vowel_de(c))) }
        // Double consonants are one sound.
        if next == Some(c) { i += 1; continue; }
        match c {
            'r' => {
                let post_vocalic = prev.is_some_and(is_vowel) && next.is_none_or(|x| !is_vowel(x));
                out.push(if post_vocalic { opt("ʁ") } else { ph("ʁ") });
            }
            'h' => {
                if i == 0 || next.is_some_and(is_vowel) {
                    out.push(ph("h"));
                }
            }
            'c' => out.push(ph(if next.is_some_and(|x| matches!(x, 'e' | 'i' | 'ä')) { "t" } else { "k" })),
            'z' => {
                out.push(ph("t"));
                out.push(ph("s"));
            }
            'x' => {
                out.push(ph("k"));
                out.push(ph("s"));
            }
            'w' => out.push(ph("v")),
            'v' => out.push(ph("f")),
            'j' => out.push(ph("j")),
            'ß' => out.push(ph("s")),
            'b' => out.push(ph("b")),
            'd' => out.push(ph("d")),
            'f' => out.push(ph("f")),
            'g' => out.push(ph("g")),
            'k' => out.push(ph("k")),
            'l' => out.push(ph("l")),
            'm' => out.push(ph("m")),
            'n' => out.push(ph("n")),
            'p' => out.push(ph("p")),
            's' => out.push(ph("s")),
            't' => out.push(ph("t")),
            _ => {}
        }
        i += 1;
    }
    out
}

fn vowel_de(c: char) -> &'static str {
    match c {
        'a' => "a",
        'e' => "e",
        'i' => "i",
        'o' => "o",
        'u' => "u",
        'ä' => "ɛ",
        'ö' => "ø",
        'ü' | 'y' => "y",
        _ => "ə",
    }
}

pub fn english(word: &str) -> Vec<Ph> {
    if let Some((_, en)) = lexicon(word) {
        return en;
    }
    let w: Vec<char> = word.chars().map(|c| match c { 'ä' => 'a', 'ö' => 'o', 'ü' => 'u', 'ß' => 's', c => c }).collect();
    let n = w.len();
    let at = |i: usize, s: &str| -> bool {
        let s: Vec<char> = s.chars().collect();
        i + s.len() <= n && w[i..i + s.len()] == s[..]
    };
    // Silent final e ("magic e") when another vowel precedes it.
    let silent_e = n > 2 && w[n - 1] == 'e' && w[..n - 1].iter().any(|&c| is_vowel(c));
    let mut out = Vec::new();
    let mut i = 0;
    while i < n {
        let c = w[i];
        let prev = if i > 0 { Some(w[i - 1]) } else { None };
        let next = w.get(i + 1).copied();
        macro_rules! emit { ($len:expr, $($p:expr),*) => {{ $(out.push($p);)* i += $len; continue; }} }
        if silent_e && i == n - 1 { break; }
        if at(i, "tch") { emit!(3, ph("t"), ph("ʃ")) }
        if at(i, "igh") { emit!(3, ph("a"), opt("ɪ")) }
        if at(i, "ch") { emit!(2, ph("t"), ph("ʃ")) }
        if at(i, "sh") { emit!(2, ph("ʃ")) }
        if at(i, "th") { emit!(2, ph("θ")) }
        if at(i, "ph") { emit!(2, ph("f")) }
        if at(i, "ck") { emit!(2, ph("k")) }
        if at(i, "ng") { emit!(2, ph("ŋ")) }
        if at(i, "qu") { emit!(2, ph("k"), ph("w")) }
        if at(i, "wh") { emit!(2, ph("w")) }
        if at(i, "gh") { i += 2; continue; }
        if at(i, "ee") || at(i, "ea") || at(i, "ie") { emit!(2, ph("i")) }
        if at(i, "oo") { emit!(2, ph("u")) }
        if at(i, "ou") { emit!(2, ph("a"), opt("ʊ")) }
        if at(i, "ow") || at(i, "oa") { emit!(2, ph("o"), opt("ʊ")) }
        if at(i, "ai") || at(i, "ay") || at(i, "ey") || at(i, "ei") { emit!(2, ph("e"), opt("ɪ")) }
        if at(i, "oi") || at(i, "oy") { emit!(2, ph("ɔ"), opt("ɪ")) }
        if at(i, "au") || at(i, "aw") { emit!(2, ph("ɔ")) }
        if at(i, "ew") { emit!(2, opt("j"), ph("u")) }
        if at(i, "ar") { emit!(2, ph("ɑ"), opt("ɹ")) }
        if at(i, "or") { emit!(2, ph("ɔ"), opt("ɹ")) }
        if at(i, "er") || at(i, "ir") || at(i, "ur") { emit!(2, ph("ə"), opt("ɹ")) }
        if is_vowel(c) && !(c == 'y' && i == 0) {
            // Open syllable (vowel + one consonant + vowel, or word end) reads long.
            let consonant = |x: Option<&char>| x.is_some_and(|&x| !is_vowel(x));
            let open = next.is_none()
                || (consonant(next.as_ref()) && w.get(i + 2).is_some_and(|&y| is_vowel(y)))
                || (silent_e && i + 2 == n - 1 && consonant(next.as_ref()));
            match (c, open) {
                ('a', true) => { out.push(ph("e")); out.push(opt("ɪ")); }
                ('a', false) => out.push(ph("æ")),
                ('e', true) => out.push(ph("i")),
                ('e', false) => out.push(ph("ɛ")),
                ('i' | 'y', true) => { out.push(ph("a")); out.push(opt("ɪ")); }
                ('i' | 'y', false) => out.push(ph("ɪ")),
                ('o', true) => { out.push(ph("o")); out.push(opt("ʊ")); }
                ('o', false) => out.push(ph("ɑ")),
                ('u', true) => out.push(ph("u")),
                ('u', false) => out.push(ph("ʌ")),
                _ => out.push(ph("ə")),
            }
            i += 1;
            continue;
        }
        if next == Some(c) { i += 1; continue; }
        match c {
            'j' => { out.push(ph("d")); out.push(ph("ʒ")); }
            'g' if next.is_some_and(|x| matches!(x, 'e' | 'i' | 'y')) => { out.push(ph("d")); out.push(ph("ʒ")); }
            'c' if next.is_some_and(|x| matches!(x, 'e' | 'i' | 'y')) => out.push(ph("s")),
            'c' => out.push(ph("k")),
            'x' => { out.push(ph("k")); out.push(ph("s")); }
            'y' => out.push(ph("j")),
            'r' => out.push(if prev.is_some_and(is_vowel) && next.is_none_or(|x| !is_vowel(x)) { opt("ɹ") } else { ph("ɹ") }),
            'h' => if i == 0 || next.is_some_and(is_vowel) { out.push(ph("h")) },
            'w' => out.push(ph("w")),
            'v' => out.push(ph("v")),
            'z' => out.push(ph("z")),
            'b' => out.push(ph("b")),
            'd' => out.push(ph("d")),
            'f' => out.push(ph("f")),
            'g' => out.push(ph("g")),
            'k' => out.push(ph("k")),
            'l' => out.push(ph("l")),
            'm' => out.push(ph("m")),
            'n' => out.push(ph("n")),
            'p' => out.push(ph("p")),
            's' => out.push(ph("s")),
            't' => out.push(ph("t")),
            _ => {}
        }
        i += 1;
    }
    out
}

const CLASSES: &[&[&str]] = &[
    &["i", "ɪ", "y", "ʏ", "ɨ", "ʉ"],
    &["e", "ɛ", "æ", "ə", "ɘ", "ɜ", "ɞ", "ø", "œ", "ɤ", "ɵ"],
    &["a", "ɑ", "ɐ", "ʌ", "ɒ", "æ", "ɶ", "ə"],
    &["o", "ɔ", "ɒ", "ɵ", "ø", "œ", "ɤ"],
    &["u", "ʊ", "ʉ", "ɯ", "w"],
    &["p", "b", "ɓ"],
    &["t", "d", "ʈ", "ɖ", "ɗ", "ɾ", "θ", "ð"],
    &["k", "g", "ɡ", "q", "ɢ", "ɠ", "c", "ɟ"],
    &["f", "v", "ʋ", "β", "ɸ", "w", "ʍ"],
    &["v", "f", "ʋ", "β", "w", "ʍ"],
    &["w", "ʋ", "v", "β", "u", "ʊ"],
    &["s", "z", "θ", "ð"],
    &["ʃ", "ʒ", "ɕ", "ʂ", "ʑ", "ʐ", "ç"],
    &["ç", "x", "χ", "ɣ", "ʝ", "ɕ", "ʃ", "h"],
    &["x", "χ", "ç", "ɣ", "h"],
    &["h", "ɦ", "ħ", "x", "χ"],
    &["r", "ʁ", "ɾ", "ɹ", "ʀ", "ɻ", "ɽ", "ɐ", "χ"],
    &["l", "ɭ", "ʎ", "ɬ", "ʟ"],
    &["m", "ɱ"],
    &["n", "ŋ", "ɲ", "ɳ", "ɴ"],
    &["ŋ", "n", "ɲ", "ɴ"],
    &["j", "ʝ", "i", "ɪ"],
];

/// Vowel classes that are often confused across accents and TTS voices
/// (e/i in "okay", e/a in "hey", o/u in final "o").
const NEIGHBOURS: &[(&str, &str)] = &[("e", "i"), ("i", "e"), ("e", "a"), ("a", "e"), ("o", "u"), ("u", "o"), ("a", "o"), ("o", "a")];

/// Accepted tokens with weights: the phone itself 1, its class `class_w`,
/// a neighbouring vowel class `neigh_w`.
pub fn phone_weights(p: &str, class_w: f32, neigh_w: f32) -> Vec<(&'static str, f32)> {
    let find = |p: &str| CLASSES.iter().find(|c| c[0] == p).or_else(|| CLASSES.iter().find(|c| c.contains(&p)));
    let mut out: Vec<(&'static str, f32)> = Vec::new();
    let mut add = |t: &'static str, w: f32| {
        if let Some(e) = out.iter_mut().find(|e| e.0 == t) {
            e.1 = e.1.max(w);
        } else {
            out.push((t, w));
        }
    };
    let own = find(p);
    if let Some(c) = own {
        for &t in c.iter() {
            add(t, if t == p { 1.0 } else { class_w });
        }
    }
    add(leak(p), 1.0);
    if neigh_w > 0.0
        && let Some(c) = own
    {
        for (a, b) in NEIGHBOURS {
            if *a == c[0]
                && let Some(nc) = CLASSES.iter().find(|x| x[0] == *b)
            {
                for &t in nc.iter() {
                    add(t, neigh_w);
                }
            }
        }
    }
    out
}

/// Tokens a phone model emits that carry no segment of their own.
pub const IGNORABLE: &[&str] = &["ː", "ˑ", "˞", "ʰ", "ʲ", "ʷ", "ˠ", "ˤ", "ʼ", "\u{303}", "\u{31a}", "\u{325}", "\u{329}", "\u{32a}", "\u{334}", "\u{33a}", "ʔ", "<sos/eos>", "<unk>", "\u{2581}"];

#[derive(Clone, Copy, Debug)]
pub struct MatchOpts {
    pub class_w: f32,
    pub neigh_w: f32,
}

fn slots_from_phones(phones: &[Ph], words: &[u16], tokens: &[String], m: MatchOpts) -> Vec<Slot> {
    phones
        .iter()
        .zip(words)
        .map(|(p, &word)| {
            let (ids, weights) = phone_weights(p.p, m.class_w, m.neigh_w).iter().filter_map(|(s, w)| tokens.iter().position(|t| t == s).map(|i| (i, *w))).unzip();
            Slot { tokens: ids, weights, optional: p.opt, word }
        })
        .filter(|s| !s.tokens.is_empty())
        .collect()
}

pub fn ipa(phones: &[Ph]) -> String {
    phones.iter().map(|p| if p.opt { format!("({})", p.p) } else { p.p.to_string() }).collect()
}

/// Phrase for the IPA phone model: German and English readings per word,
/// combined into at most four distinct variants.
pub fn phone_phrase(text: &str, tokens: &[String], m: MatchOpts, langs: &str) -> Phrase {
    let words = normalize_words(text);
    let readings: Vec<Vec<(String, Vec<Ph>)>> = words
        .iter()
        .map(|w| {
            let mut r = Vec::new();
            if langs.contains("de") {
                r.push(("de".to_string(), german(w)));
            }
            if langs.contains("en") {
                let e = english(w);
                if !r.iter().any(|(_, p)| *p == e) {
                    r.push(("en".to_string(), e));
                }
            }
            r
        })
        .collect();
    // Cartesian product of the per-word readings.
    let mut combos: Vec<(String, Vec<Ph>, Vec<u16>)> = vec![(String::new(), Vec::new(), Vec::new())];
    for (wi, r) in readings.iter().enumerate() {
        let mut next = Vec::new();
        for (l, p, w) in &combos {
            for (l2, p2) in r {
                let mut p = p.clone();
                let mut w = w.clone();
                p.extend(p2.iter().cloned());
                w.extend(std::iter::repeat_n(wi as u16, p2.len()));
                next.push((if l.is_empty() { l2.clone() } else { format!("{l}+{l2}") }, p, w));
            }
        }
        combos = next;
    }
    let variants = combos
        .into_iter()
        .take(8)
        .map(|(l, p, w)| Variant { label: format!("{l}:{}", ipa(&p)), slots: slots_from_phones(&p, &w, tokens, m) })
        .collect();
    Phrase { text: text.to_string(), variants }
}

/// Phrase for a character model with a word-start token: "▁hey▁pilo".
/// Umlauts fold to the base letter (zipfa's alphabet).
pub fn char_phrase(text: &str, tokens: &[String]) -> Phrase {
    let mut slots = Vec::new();
    let tok = |s: &str| tokens.iter().position(|t| t == s);
    for (wi, w) in normalize_words(text).into_iter().enumerate() {
        let word = wi as u16;
        if let Some(sep) = tok("\u{2581}") {
            slots.push(Slot { tokens: vec![sep], weights: vec![1.0], optional: false, word });
        }
        let folded = w.replace('ä', "a").replace('ö', "o").replace('ü', "u").replace('ß', "ss");
        for c in folded.chars() {
            if let Some(id) = tok(&c.to_string()) {
                slots.push(Slot { tokens: vec![id], weights: vec![1.0], optional: false, word });
            }
        }
    }
    Phrase { text: text.to_string(), variants: vec![Variant { label: "chars".into(), slots }] }
}

/// A variant from phones the model itself produced (greedy decoding of an
/// enrollment recording), matched with the same phone classes.
pub fn variant_from_heard(label: &str, phones: &[String], tokens: &[String], m: MatchOpts) -> Variant {
    let slots = phones
        .iter()
        .map(|p| {
            let (ids, weights) = phone_weights(p, m.class_w, m.neigh_w).iter().filter_map(|(s, w)| tokens.iter().position(|t| t == s).map(|i| (i, *w))).unzip();
            // Heard phones carry no word boundaries: one "word".
            Slot { tokens: ids, weights, optional: false, word: 0 }
        })
        .filter(|s: &Slot| !s.tokens.is_empty())
        .collect();
    Variant { label: format!("{label}:{}", phones.concat()), slots }
}

/// Letters only, umlauts folded: for matching transcripts against the phrase.
pub fn letters(s: &str) -> String {
    s.to_lowercase()
        .replace('ä', "a")
        .replace('ö', "o")
        .replace('ü', "u")
        .replace('ß', "ss")
        .chars()
        .filter(|c| c.is_ascii_lowercase())
        .collect()
}

/// Kölner Phonetik: German sound code of a word ("Jarvis" -> "0738").
pub fn koelner(word: &str) -> String {
    let w: Vec<char> = letters(word).chars().collect();
    let mut codes: Vec<char> = Vec::new();
    for i in 0..w.len() {
        let c = w[i];
        let prev = if i > 0 { Some(w[i - 1]) } else { None };
        let next = w.get(i + 1).copied();
        let code = match c {
            'a' | 'e' | 'i' | 'j' | 'o' | 'u' | 'y' => "0",
            'h' => "",
            'b' => "1",
            'p' => if next == Some('h') { "3" } else { "1" },
            'd' | 't' => if matches!(next, Some('c' | 's' | 'z')) { "8" } else { "2" },
            'f' | 'v' | 'w' => "3",
            'g' | 'k' | 'q' => "4",
            'c' => {
                if i == 0 {
                    if matches!(next, Some('a' | 'h' | 'k' | 'l' | 'o' | 'q' | 'r' | 'u' | 'x')) { "4" } else { "8" }
                } else if matches!(prev, Some('s' | 'z')) {
                    "8"
                } else if matches!(next, Some('a' | 'h' | 'k' | 'o' | 'q' | 'u' | 'x')) {
                    "4"
                } else {
                    "8"
                }
            }
            'x' => if matches!(prev, Some('c' | 'k' | 'q')) { "8" } else { "48" },
            'l' => "5",
            'm' | 'n' => "6",
            'r' => "7",
            's' | 'z' => "8",
            _ => "",
        };
        codes.extend(code.chars());
    }
    let mut out = String::new();
    for (i, &c) in codes.iter().enumerate() {
        if i > 0 && codes[i - 1] == c {
            continue;
        }
        if c == '0' && i > 0 {
            continue;
        }
        out.push(c);
    }
    out
}

pub fn levenshtein(a: &str, b: &str) -> usize {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for i in 1..=a.len() {
        cur[0] = i;
        for j in 1..=b.len() {
            let sub = prev[j - 1] + usize::from(a[i - 1] != b[j - 1]);
            cur[j] = sub.min(prev[j] + 1).min(cur[j - 1] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    prev[b.len()]
}

/// Best similarity (1 - edit distance / length) of the phrase against any
/// run of consecutive words; returns (similarity, first word, last word).
pub fn text_match(phrase: &str, words: &[String], phonetic: bool) -> (f32, usize, usize) {
    let enc = |s: &str| if phonetic { normalize_words(s).iter().map(|w| koelner(w)).collect::<String>() } else { letters(s) };
    let p = enc(phrase);
    let nw = normalize_words(phrase).len();
    let mut best = (0.0f32, 0, 0);
    for i in 0..words.len() {
        for k in nw.saturating_sub(1).max(1)..=nw + 1 {
            if i + k > words.len() {
                break;
            }
            let c: String = words[i..i + k].iter().map(|w| enc(w)).collect();
            let d = levenshtein(&p, &c);
            let sim = 1.0 - d as f32 / p.chars().count().max(c.chars().count()).max(1) as f32;
            if sim > best.0 {
                best = (sim, i, i + k - 1);
            }
        }
    }
    best
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn readings() {
        assert_eq!(ipa(&german("jarvis")), "ja(ʁ)fis");
        assert_eq!(ipa(&english("jarvis")), "dʒɑ(ɹ)vɪs");
        assert_eq!(ipa(&german("rechner")), "ʁeçnɐ");
        assert_eq!(ipa(&english("pilo")), "pa(ɪ)lo(ʊ)");
        assert_eq!(ipa(&german("pilo")), "pilo");
    }

    #[test]
    fn koelner_codes() {
        assert_eq!(koelner("Müller-Lüdenscheidt"), "65752682");
        assert_eq!(koelner("Wikipedia"), "3412");
        let w: Vec<String> = ["na", "hey", "jarvis", "wie"].iter().map(|s| s.to_string()).collect();
        assert_eq!(text_match("Hey Jarvis", &w, false), (1.0, 1, 2));
    }
}
