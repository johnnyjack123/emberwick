//! Which language a text is in, German or English, for picking the voice and the
//! normaliser. Frequent short words decide first; for sentences without them,
//! letter trigrams ([`whatlang`], limited to the two languages) decide. Answers may
//! switch language from sentence to sentence; [`Tracker`] follows that and lets very
//! short sentences keep the language of the one before.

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

/// Fewer words than this say too little about their language.
const MIN_WORDS: usize = 3;

/// Below this, trigrams guess: measured on short sentences without function words,
/// whatlang gave 0.53 for German on an English sentence, and 1.0 where it was right.
const TRIGRAM_CONFIDENCE: f64 = 0.9;

/// The language of one sentence, if it tells: [`detect`] first, else letter trigrams
/// when they are sure. `None` for very short sentences.
pub fn sentence_lang(sentence: &str) -> Option<Lang> {
    let words = sentence
        .split(|c: char| !c.is_alphabetic())
        .filter(|w| !w.is_empty())
        .count();
    if words < MIN_WORDS {
        return None;
    }
    if let Some(l) = detect(sentence) {
        return Some(l);
    }
    let detector =
        whatlang::Detector::with_allowlist(vec![whatlang::Lang::Deu, whatlang::Lang::Eng]);
    let info = detector.detect(sentence)?;
    if info.confidence() < TRIGRAM_CONFIDENCE {
        return None;
    }
    match info.lang() {
        whatlang::Lang::Deu => Some(Lang::De),
        whatlang::Lang::Eng => Some(Lang::En),
        _ => None,
    }
}

/// Follows the language through an answer, sentence by sentence.
#[derive(Clone, Debug, Default)]
pub struct Tracker {
    current: Option<Lang>,
}

impl Tracker {
    /// The language for the next sentence: its own if it tells, else the language of the
    /// sentence before, else that of `context` (the text so far), else `fallback`.
    pub fn next(&mut self, sentence: &str, context: &str, fallback: Lang) -> Lang {
        let lang = sentence_lang(sentence)
            .or(self.current)
            .or_else(|| detect(context))
            .unwrap_or(fallback);
        self.current = Some(lang);
        lang
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sentences_switch_language_and_short_ones_follow() {
        let mut t = Tracker::default();
        let answer = [
            ("Klar, hier ist die Übersetzung.", Lang::De),
            ("The meeting starts at three in the afternoon.", Lang::En),
            ("Thanks!", Lang::En),
            ("Emberwick runs on Windows on Arm.", Lang::En),
            ("Auf Deutsch heißt das: Das Treffen beginnt um drei.", Lang::De),
            ("Erledigt.", Lang::De),
            ("Öffne einfach das Settings-Menü und klicke auf Update.", Lang::De),
        ];
        for (s, want) in answer {
            assert_eq!(t.next(s, "", Lang::En), want, "{s}");
        }
    }

    #[test]
    fn a_short_first_sentence_uses_the_context_or_fallback() {
        let mut t = Tracker::default();
        assert_eq!(
            t.next("OK.", "OK. Das ist der Plan für morgen.", Lang::En),
            Lang::De
        );
        let mut t = Tracker::default();
        assert_eq!(t.next("OK.", "OK.", Lang::En), Lang::En);
        assert_eq!(sentence_lang("Gerne."), None);
    }

    #[test]
    fn trigrams_decide_only_when_sure() {
        assert_eq!(detect("Eichhörnchen vergraben Futter."), None);
        assert_eq!(sentence_lang("Eichhörnchen vergraben Futter."), Some(Lang::De));
        // whatlang leans to German here, unsure: the sentence keeps the language before.
        assert_eq!(
            sentence_lang("Squirrels bury food during autumn because winter brings hunger."),
            None
        );
        assert_eq!(sentence_lang("Emberwick Runtime installieren."), None);
    }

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

