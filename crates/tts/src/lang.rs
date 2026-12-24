//! Which language an answer is in, German or English, for picking the voice
//! and the normaliser. Frequent short words decide; this is enough for the two
//! languages the app speaks and costs nothing.

use crate::normalize::Lang;

const DE: &[&str] = &[
    "der", "die", "das", "und", "ist", "nicht", "ein", "eine", "einen", "ich", "du", "sie", "es",
    "mit", "für", "auf", "zu", "den", "dem", "im", "sich", "auch", "wie", "wird", "sind", "oder",
    "von", "bei", "nach", "noch", "kann", "hier", "dass", "aber", "wenn", "sehr", "gibt", "zum",
    "zur", "nur", "über", "dir", "dein", "deine", "ihr", "wir", "was", "man",
];
const EN: &[&str] = &[
    "the", "and", "is", "are", "not", "a", "an", "you", "it", "with", "for", "on", "to", "of",
    "this", "that", "be", "or", "can", "will", "here", "what", "your", "if", "but", "there",
    "it's", "from", "by", "as", "at", "have", "has", "was", "were", "they", "we", "i", "my", "how",
    "which", "would", "should", "about",
];

/// German or English, if the text says so clearly enough (two more hints for
/// one side than for the other); `None` for very short or mixed text.
pub fn detect(text: &str) -> Option<Lang> {
    let (mut de, mut en) = (0i32, 0i32);
    for word in text
        .split(|c: char| !(c.is_alphabetic() || c == '\''))
        .filter(|w| !w.is_empty())
    {
        let w = word.to_lowercase();
        if DE.contains(&w.as_str()) {
            de += 1;
        }
        if EN.contains(&w.as_str()) {
            en += 1;
        }
        if w.contains(['ä', 'ö', 'ü', 'ß']) {
            de += 1;
        }
    }
    if de >= en + 2 {
        Some(Lang::De)
    } else if en >= de + 2 {
        Some(Lang::En)
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tells_german_from_english() {
        assert_eq!(
            detect("Für morgen sieht es in München so aus:"),
            Some(Lang::De)
        );
        assert_eq!(
            detect("Here is what tomorrow looks like in Munich:"),
            Some(Lang::En)
        );
        assert_eq!(detect("Das ist der erste Satz."), Some(Lang::De));
        assert_eq!(detect("It is the first sentence."), Some(Lang::En));
    }

    #[test]
    fn short_or_mixed_text_is_undecided() {
        assert_eq!(detect("OK."), None);
        assert_eq!(detect("Weather in Munich"), None);
        assert_eq!(detect(""), None);
    }
}
