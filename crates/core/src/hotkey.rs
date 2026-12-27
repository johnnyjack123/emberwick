//! Parses user-written key chords such as „Strg+Alt+Leertaste“ or "Ctrl+Shift+F" into
//! what `RegisterHotKey` needs. German and English key names are accepted in either
//! UI language. The settings file keeps the German spelling ([`Chord::canonical`]),
//! so its value does not change with the language; the UI shows [`Chord`]'s
//! `Display`, which follows the language.

use std::fmt;

use crate::i18n::{self, Lang};
use crate::tr;

/// Modifier bits, identical to the Win32 `MOD_*` values.
pub const MOD_ALT: u32 = 0x1;
pub const MOD_CONTROL: u32 = 0x2;
pub const MOD_SHIFT: u32 = 0x4;
pub const MOD_WIN: u32 = 0x8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Chord {
    /// `MOD_*` bits.
    pub modifiers: u32,
    /// Virtual-key code.
    pub vk: u32,
}

/// Accepted spellings (lower case), virtual-key code, and the names shown in
/// German and English. The shown names parse again.
const NAMED_KEYS: &[(&[&str], u32, &str, &str)] = &[
    (&["leertaste", "space", "leer"], 0x20, "Leertaste", "Space"),
    (&["eingabe", "enter", "return"], 0x0D, "Eingabe", "Enter"),
    (&["tab", "tabulator"], 0x09, "Tab", "Tab"),
    (&["esc", "escape"], 0x1B, "Esc", "Esc"),
    (&["einfg", "insert", "ins"], 0x2D, "Einfg", "Insert"),
    (&["entf", "delete", "del"], 0x2E, "Entf", "Delete"),
    (&["pos1", "home"], 0x24, "Pos1", "Home"),
    (&["ende", "end"], 0x23, "Ende", "End"),
    (&["bildauf", "pageup", "pgup"], 0x21, "BildAuf", "PageUp"),
    (&["bildab", "pagedown", "pgdn"], 0x22, "BildAb", "PageDown"),
    (&["links", "left"], 0x25, "Links", "Left"),
    (&["oben", "up"], 0x26, "Oben", "Up"),
    (&["rechts", "right"], 0x27, "Rechts", "Right"),
    (&["unten", "down"], 0x28, "Unten", "Down"),
    (
        &["druck", "printscreen", "print", "prtsc"],
        0x2C,
        "Druck",
        "PrintScreen",
    ),
    (&["pause"], 0x13, "Pause", "Pause"),
];

impl Chord {
    /// Parses a chord. Error messages are in the UI language, for the settings page.
    pub fn parse(text: &str) -> Result<Chord, String> {
        let mut modifiers = 0;
        let mut key = None;
        for raw in text.split('+') {
            let part = raw.trim();
            if part.is_empty() {
                return Err(tr!(
                    "„{text}“ enthält einen leeren Teil",
                    "\"{text}\" has an empty part",
                    text = text
                ));
            }
            let lower = part.to_lowercase();
            let modifier = match lower.as_str() {
                "strg" | "ctrl" | "control" => Some(MOD_CONTROL),
                "alt" => Some(MOD_ALT),
                "umschalt" | "shift" | "hochstelltaste" => Some(MOD_SHIFT),
                "win" | "windows" | "super" => Some(MOD_WIN),
                _ => None,
            };
            if let Some(m) = modifier {
                modifiers |= m;
                continue;
            }
            if key.is_some() {
                return Err(tr!(
                    "„{text}“ enthält mehr als eine normale Taste",
                    "\"{text}\" has more than one regular key",
                    text = text
                ));
            }
            key = Some(parse_key(&lower).ok_or_else(|| {
                tr!(
                    "Unbekannte Taste „{part}“",
                    "Unknown key \"{part}\"",
                    part = part
                )
            })?);
        }
        let vk = key.ok_or_else(|| {
            tr!(
                "„{text}“ enthält keine normale Taste",
                "\"{text}\" has no regular key",
                text = text
            )
        })?;
        // A bare letter would swallow normal typing; only keys nobody types alone may go without a modifier.
        let standalone_ok = (0x7C..=0x87).contains(&vk) || vk == 0x13 || vk == 0x2C;
        if modifiers == 0 && !standalone_ok {
            return Err(tr!(
                "Das Kürzel braucht mindestens Strg, Alt, Umschalt oder Win",
                "The shortcut needs at least Ctrl, Alt, Shift or Win"
            )
            .into());
        }
        Ok(Chord { modifiers, vk })
    }

    /// The spelling stored in the settings file (German, whatever the UI language).
    pub fn canonical(&self) -> String {
        self.spelled(Lang::De)
    }

    /// The spelling in `lang`, e.g. „Strg+Alt+K“ or "Ctrl+Alt+K".
    pub fn spelled(&self, lang: Lang) -> String {
        let mut out = String::new();
        for (bit, de, en) in [
            (MOD_CONTROL, "Strg", "Ctrl"),
            (MOD_ALT, "Alt", "Alt"),
            (MOD_SHIFT, "Umschalt", "Shift"),
            (MOD_WIN, "Win", "Win"),
        ] {
            if self.modifiers & bit != 0 {
                out.push_str(if lang == Lang::De { de } else { en });
                out.push('+');
            }
        }
        match self.vk {
            0x30..=0x39 | 0x41..=0x5A => out.push(char::from_u32(self.vk).unwrap_or('?')),
            0x70..=0x87 => out.push_str(&format!("F{}", self.vk - 0x6F)),
            vk => match NAMED_KEYS.iter().find(|(_, v, ..)| *v == vk) {
                Some((_, _, de, en)) => out.push_str(if lang == Lang::De { de } else { en }),
                None => out.push_str(&format!("0x{vk:02X}")),
            },
        }
        out
    }
}

/// A stored chord as the UI shows it; text that does not parse is shown as it is.
pub fn display(stored: &str) -> String {
    match Chord::parse(stored) {
        Ok(chord) => chord.to_string(),
        Err(_) => stored.to_string(),
    }
}

fn parse_key(lower: &str) -> Option<u32> {
    let mut chars = lower.chars();
    if let (Some(c), None) = (chars.next(), chars.next())
        && c.is_ascii_alphanumeric()
    {
        return Some(c.to_ascii_uppercase() as u32);
    }
    if let Some(n) = lower.strip_prefix('f').and_then(|n| n.parse::<u32>().ok()) {
        return (1..=24).contains(&n).then_some(0x6F + n);
    }
    NAMED_KEYS
        .iter()
        .find(|(names, ..)| names.contains(&lower))
        .map(|(_, vk, ..)| *vk)
}

impl fmt::Display for Chord {
    /// Spelling in the UI language.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.spelled(i18n::lang()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_german_and_english_names() {
        let a = Chord::parse("Strg+Alt+Leertaste").unwrap();
        let b = Chord::parse("ctrl + alt + space").unwrap();
        assert_eq!(a, b);
        assert_eq!(
            a,
            Chord {
                modifiers: MOD_CONTROL | MOD_ALT,
                vk: 0x20
            }
        );
        assert_eq!(Chord::parse("Win+Umschalt+s").unwrap().vk, 'S' as u32);
        assert_eq!(Chord::parse("Shift+F12").unwrap().vk, 0x7B);
    }

    #[test]
    fn rejects_bad_chords() {
        assert!(Chord::parse("").is_err());
        assert!(Chord::parse("Strg+").is_err());
        assert!(Chord::parse("Strg+Alt").is_err());
        assert!(Chord::parse("Strg+A+B").is_err());
        assert!(Chord::parse("Strg+Hyper").is_err());
        assert!(
            Chord::parse("A").is_err(),
            "a bare letter would block typing"
        );
        assert!(Chord::parse("F25").is_err());
    }

    #[test]
    fn rare_keys_work_without_modifier() {
        assert_eq!(
            Chord::parse("F23").unwrap(),
            Chord {
                modifiers: 0,
                vk: 0x86
            }
        );
        assert!(Chord::parse("Pause").is_ok());
    }

    #[test]
    fn display_is_canonical_and_reparsable() {
        for text in [
            "Strg+Alt+Leertaste",
            "Umschalt+Win+F5",
            "Alt+7",
            "Strg+Entf",
        ] {
            let chord = Chord::parse(text).unwrap();
            let shown = chord.to_string();
            assert_eq!(Chord::parse(&shown).unwrap(), chord, "{shown}");
        }
        assert_eq!(
            Chord::parse("alt+ctrl+k").unwrap().to_string(),
            "Strg+Alt+K"
        );
    }

    #[test]
    fn english_spelling_parses_and_storage_stays_german() {
        let _en = i18n::scoped(Lang::En);
        for (vk, ..) in NAMED_KEYS.iter().map(|(_, vk, de, en)| (*vk, de, en)) {
            let chord = Chord {
                modifiers: MOD_CONTROL | MOD_SHIFT,
                vk,
            };
            for lang in Lang::ALL {
                let spelled = chord.spelled(lang);
                assert_eq!(Chord::parse(&spelled), Ok(chord), "{spelled}");
            }
        }
        let chord = Chord::parse("Strg+Alt+Leertaste").unwrap();
        assert_eq!(chord.to_string(), "Ctrl+Alt+Space");
        assert_eq!(chord.canonical(), "Strg+Alt+Leertaste");
        assert_eq!(display("Umschalt+Win+Entf"), "Shift+Win+Delete");
        assert_eq!(display("kaputt+"), "kaputt+");
        assert!(Chord::parse("A").unwrap_err().contains("Ctrl"));
    }
}
