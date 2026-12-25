//! Helpers around the wake word that runtime and clients share: how a phrase is
//! compared, a rough length check that needs no model, removing the phrase from the
//! start of a transcript (the audio handed out after a detection contains it), and what
//! the runtime reports about the microphone.

use emberwick_core::privacy::{Blocker, Microphone};
use serde_json::Value;

/// Phrases are matched without case and with single spaces.
pub fn normalize(phrase: &str) -> String {
    phrase
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
}

/// Below this many sounds a phrase is short: it triggers by mistake more often.
pub const SHORT_PHONES: usize = 8;
/// Below this many it is too short to be a good wake word.
pub const TOO_SHORT_PHONES: usize = 6;

/// Spellings that are one sound in German or English, longest first.
const GROUPS: &[&str] = &[
    "tsch", "sch", "ch", "ck", "ph", "th", "sh", "ng", "ei", "ai", "ey", "ay", "au", "eu", "äu",
    "ie", "ee", "oo", "aa", "ou", "oi", "oy", "ll", "mm", "nn", "ss", "tt", "pp", "rr", "ff", "bb",
    "dd", "gg", "kk", "zz", "ß",
];

/// Estimated number of sounds (phones) of a German or English phrase, from its
/// spelling: letter groups that are one sound count once, `x` counts twice. Good
/// enough to warn about short phrases; the detector itself works on the recordings.
pub fn phones(phrase: &str) -> usize {
    let mut n = 0;
    for word in phrase.split_whitespace() {
        let word: String = word
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphabetic())
            .collect();
        let mut rest = word.as_str();
        while let Some(c) = rest.chars().next() {
            if let Some(g) = GROUPS.iter().find(|g| rest.starts_with(**g)) {
                n += 1;
                rest = &rest[g.len()..];
                continue;
            }
            n += if c == 'x' { 2 } else { 1 };
            rest = &rest[c.len_utf8()..];
        }
    }
    n
}

/// What the length check says about a phrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Length {
    TooShort,
    Short,
    Good,
}

pub fn length(phrase: &str) -> Length {
    match phones(phrase) {
        n if n < TOO_SHORT_PHONES => Length::TooShort,
        n if n < SHORT_PHONES => Length::Short,
        _ => Length::Good,
    }
}

/// What to tell the user about the phrase's length, if anything.
pub fn length_note(phrase: &str) -> Option<&'static str> {
    match length(phrase) {
        Length::TooShort => Some(emberwick_core::tr!(
            "Sehr kurz: Das löst wahrscheinlich oft versehentlich aus. Besser zwei Wörter mit mehreren Silben, z. B. „Hallo Rechner“.",
            "Very short: this will probably trigger by mistake often. Better use two words with several syllables, such as \"Hello Computer\"."
        )),
        Length::Short => Some(emberwick_core::tr!(
            "Eher kurz: Längere Phrasen lösen seltener versehentlich aus.",
            "Rather short: longer phrases trigger by mistake less often."
        )),
        Length::Good => None,
    }
}

/// `text` without the wake phrase at its start, if the first words sound close
/// enough to it ("Hey Pille, wie spät ist es?" → "Wie spät ist es?"). A safety net:
/// the runtime hands out the audio from the end of the phrase on, but a phrase that
/// ended later than the detector thought still reaches the transcript. The speech
/// recognizer may spell a made-up name differently, split or join its words and put
/// punctuation anywhere, so the comparison is by letters with an edit distance;
/// anything that does not match stays.
pub fn strip_phrase(text: &str, phrase: &str) -> String {
    let target = letters(phrase);
    let want = phrase.split_whitespace().count();
    if target.is_empty() || want == 0 {
        return text.to_string();
    }
    // Words with letters; dashes, ellipses and quotes on their own do not count.
    let words: Vec<(usize, &str)> = word_spans(text)
        .into_iter()
        .filter(|(_, w)| !letters(w).is_empty())
        .collect();
    let mut best: Option<(f32, usize)> = None;
    for k in [want, want + 1, want.saturating_sub(1), want + 2] {
        if k == 0 || k > words.len() {
            continue;
        }
        let head: String = words[..k].iter().map(|(_, w)| letters(w)).collect();
        let score = similarity(&head, &target);
        if best.is_none_or(|(s, _)| score > s) {
            best = Some((score, k));
        }
    }
    let Some((score, k)) = best else {
        return text.to_string();
    };
    if score < 0.6 {
        return text.to_string();
    }
    let (start, word) = words[k - 1];
    let rest = text[start + word.len()..].trim_start_matches(|c: char| {
        c.is_whitespace() || ",.;:!?-–—…\"'„“”‚‘’»«()".contains(c)
    });
    let mut chars = rest.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

fn letters(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect()
}

fn word_spans(text: &str) -> Vec<(usize, &str)> {
    let mut out = Vec::new();
    let mut start = None;
    for (i, c) in text.char_indices() {
        match (c.is_whitespace(), start) {
            (true, Some(s)) => {
                out.push((s, &text[s..i]));
                start = None;
            }
            (false, None) => start = Some(i),
            _ => {}
        }
    }
    if let Some(s) = start {
        out.push((s, &text[s..]));
    }
    out
}

/// 1 − normalised edit distance.
fn similarity(a: &str, b: &str) -> f32 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    let max = a.len().max(b.len());
    if max == 0 {
        return 1.0;
    }
    let mut prev: Vec<usize> = (0..=b.len()).collect();
    let mut cur = vec![0; b.len() + 1];
    for (i, ca) in a.iter().enumerate() {
        cur[0] = i + 1;
        for (j, cb) in b.iter().enumerate() {
            let sub = prev[j] + usize::from(ca != cb);
            cur[j + 1] = sub.min(prev[j + 1] + 1).min(cur[j] + 1);
        }
        std::mem::swap(&mut prev, &mut cur);
    }
    1.0 - prev[b.len()] as f32 / max as f32
}

/// Whether the wake word may open the microphone: what the runtime reports, or Windows'
/// switches as a program reads them itself while the runtime does not run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MicAccess {
    Allowed,
    /// Windows asks the user the first time.
    Ask,
    /// Closed; which switch closes it, in the UI language.
    Blocked(String),
}

impl From<Microphone> for MicAccess {
    fn from(m: Microphone) -> Self {
        match m {
            Microphone::Allowed => MicAccess::Allowed,
            Microphone::Ask => MicAccess::Ask,
            Microphone::Blocked(b) => MicAccess::Blocked(b.message()),
        }
    }
}

/// The microphone as `runtime.status` reports it under `modules.wakeword.listening`: a
/// listener Windows refused (`error` with `microphone_denied`) first, else the switches
/// while the runtime records from the microphone. `None` if it says nothing about it.
pub fn microphone(listening: &Value) -> Option<MicAccess> {
    let blocked = |blocker: &Value, message: &Value| {
        let text = blocker
            .as_str()
            .and_then(Blocker::from_id)
            .map(Blocker::message)
            .or_else(|| message.as_str().filter(|m| !m.trim().is_empty()).map(str::to_string))
            .unwrap_or_else(|| {
                emberwick_core::tr!(
                    "Windows lässt das Mikrofon nicht zu (Windows-Einstellungen › Datenschutz und Sicherheit › Mikrofon).",
                    "Windows doesn't allow the microphone (Windows Settings › Privacy & security › Microphone)."
                )
                .to_string()
            });
        MicAccess::Blocked(text)
    };
    if listening["state"] == "error" && listening["reason"] == "microphone_denied" {
        return Some(blocked(&listening["blocker"], &listening["message"]));
    }
    let m = &listening["microphone"];
    match m["access"].as_str()? {
        "allowed" => Some(MicAccess::Allowed),
        "ask" => Some(MicAccess::Ask),
        "blocked" => Some(blocked(&m["blocker"], &Value::Null)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phones_count_sounds_not_letters() {
        assert_eq!(phones("Hey Pille"), 6);
        assert_eq!(phones("Hey Jarvis"), 8);
        assert_eq!(phones("Okay Lumo"), 7);
        assert_eq!(phones("Hallo Rechner"), 10);
        assert_eq!(phones("Max"), 4);
        assert_eq!(length("Pille"), Length::TooShort);
        assert_eq!(length("Hey Pille"), Length::Short);
        assert_eq!(length("Hallo Rechner"), Length::Good);
    }

    #[test]
    fn phrases_match_without_case_and_extra_spaces() {
        assert_eq!(normalize("  Hey   Pille "), "hey pille");
    }

    #[test]
    fn the_phrase_is_stripped_only_when_it_sounds_alike() {
        assert_eq!(
            strip_phrase("Hey Pille, wie spät ist es?", "Hey Pille"),
            "Wie spät ist es?"
        );
        assert_eq!(
            strip_phrase("Hey Pilla wie spät ist es?", "hey pille"),
            "Wie spät ist es?"
        );
        assert_eq!(
            strip_phrase("Hei, Pille. Mach Licht.", "Hey Pille"),
            "Mach Licht."
        );
        assert_eq!(
            strip_phrase("Wie spät ist es?", "Hey Pille"),
            "Wie spät ist es?"
        );
        assert_eq!(strip_phrase("Hey Pille.", "Hey Pille"), "");
        assert_eq!(strip_phrase("", "Hey Pille"), "");
    }

    #[test]
    fn punctuation_case_and_small_misspellings_do_not_hide_the_phrase() {
        let jarvis = |t: &str| strip_phrase(t, "Hey Jarvis");
        assert_eq!(jarvis("hey jarvis! wie spät ist es?"), "Wie spät ist es?");
        assert_eq!(jarvis("HEY JARVIS wie spät ist es"), "Wie spät ist es");
        assert_eq!(jarvis("Hey, Javis — mach das Licht an."), "Mach das Licht an.");
        assert_eq!(jarvis("Hej Charvis: wie spät?"), "Wie spät?");
        // Joined or split by the recognizer.
        assert_eq!(jarvis("Hejarvis, wie spät?"), "Wie spät?");
        assert_eq!(jarvis("Hey Jar vis, wie spät?"), "Wie spät?");
        assert_eq!(jarvis("Hey, Jar-Vis. Wie spät?"), "Wie spät?");
        // Punctuation and quotes around it.
        assert_eq!(jarvis("… Hey Jarvis, wie spät?"), "Wie spät?");
        assert_eq!(jarvis("„Hey Jarvis“ – wie spät?"), "Wie spät?");
        // Only its second word got through.
        assert_eq!(jarvis("Jarvis, wie spät ist es?"), "Wie spät ist es?");
        // Questions that only start alike stay whole.
        assert_eq!(jarvis("Hey, wie spät ist es?"), "Hey, wie spät ist es?");
        assert_eq!(jarvis("Hast du Zeit?"), "Hast du Zeit?");
        assert_eq!(jarvis("Wie war das Spiel von Jarvis?"), "Wie war das Spiel von Jarvis?");
        assert_eq!(
            strip_phrase("Okay Lumo, stell einen Timer", "okay lumo"),
            "Stell einen Timer"
        );
    }

    #[test]
    fn the_microphone_reads_from_what_the_runtime_reports() {
        use serde_json::json;
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        assert_eq!(microphone(&json!({ "state": "idle" })), None);
        assert_eq!(
            microphone(&json!({ "state": "listening", "microphone": { "access": "allowed", "blocker": null } })),
            Some(MicAccess::Allowed)
        );
        assert_eq!(
            microphone(&json!({ "microphone": { "access": "ask" } })),
            Some(MicAccess::Ask)
        );
        assert_eq!(
            microphone(&json!({ "microphone": { "access": "blocked", "blocker": "desktop_apps" } })),
            Some(MicAccess::Blocked(Blocker::DesktopApps.message()))
        );
        // A refusal while opening wins over switches that looked open.
        let denied = json!({
            "state": "error", "reason": "microphone_denied", "blocker": null,
            "message": "Zugriff verweigert.", "microphone": { "access": "allowed" },
        });
        assert_eq!(microphone(&denied), Some(MicAccess::Blocked("Zugriff verweigert.".into())));
        let known = json!({ "state": "error", "reason": "microphone_denied", "blocker": "app" });
        assert_eq!(microphone(&known), Some(MicAccess::Blocked(Blocker::App.message())));
        let Some(MicAccess::Blocked(text)) = microphone(&json!({ "microphone": { "access": "blocked" } })) else {
            panic!("blocked without a switch");
        };
        assert!(text.contains("Mikrofon"), "{text}");
        assert_eq!(MicAccess::from(Microphone::Ask), MicAccess::Ask);
    }
}
