//! Parses user-written key chords such as „Strg+Alt+Leertaste“ or "Ctrl+Shift+F" into
//! what `RegisterHotKey` needs. German and English key names are accepted.

use std::fmt;

/// Modifier bits, identical to the Win32 `MOD_*` values.
pub const MOD_ALT: u32 = 0x1;
pub const MOD_CONTROL: u32 = 0x2;
pub const MOD_SHIFT: u32 = 0x4;
pub const MOD_WIN: u32 = 0x8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Chord {
    /// `MOD_*` bits.
    pub modifiers: u32,
    /// Virtual-key code.
    pub vk: u32,
}

const NAMED_KEYS: &[(&[&str], u32, &str)] = &[
    (&["leertaste", "space", "leer"], 0x20, "Leertaste"),
    (&["eingabe", "enter", "return"], 0x0D, "Eingabe"),
    (&["tab", "tabulator"], 0x09, "Tab"),
    (&["esc", "escape"], 0x1B, "Esc"),
    (&["einfg", "insert", "ins"], 0x2D, "Einfg"),
    (&["entf", "delete", "del"], 0x2E, "Entf"),
    (&["pos1", "home"], 0x24, "Pos1"),
    (&["ende", "end"], 0x23, "Ende"),
    (&["bildauf", "pageup", "pgup"], 0x21, "BildAuf"),
    (&["bildab", "pagedown", "pgdn"], 0x22, "BildAb"),
    (&["links", "left"], 0x25, "Links"),
    (&["oben", "up"], 0x26, "Oben"),
    (&["rechts", "right"], 0x27, "Rechts"),
    (&["unten", "down"], 0x28, "Unten"),
    (&["druck", "printscreen", "print", "prtsc"], 0x2C, "Druck"),
    (&["pause"], 0x13, "Pause"),
];

impl Chord {
    /// Parses a chord. Error messages are German, for the settings UI.
    pub fn parse(text: &str) -> Result<Chord, String> {
        let mut modifiers = 0;
        let mut key = None;
        for raw in text.split('+') {
            let part = raw.trim();
            if part.is_empty() {
                return Err(format!("„{text}“ enthält einen leeren Teil"));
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
                return Err(format!("„{text}“ enthält mehr als eine normale Taste"));
            }
            key = Some(parse_key(&lower).ok_or_else(|| format!("Unbekannte Taste „{part}“"))?);
        }
        let vk = key.ok_or_else(|| format!("„{text}“ enthält keine normale Taste"))?;
        // A bare letter would swallow normal typing; only keys nobody types alone may go without a modifier.
        let standalone_ok = (0x7C..=0x87).contains(&vk) || vk == 0x13 || vk == 0x2C;
        if modifiers == 0 && !standalone_ok {
            return Err("Das Kürzel braucht mindestens Strg, Alt, Umschalt oder Win".into());
        }
        Ok(Chord { modifiers, vk })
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
        .find(|(names, _, _)| names.contains(&lower))
        .map(|(_, vk, _)| *vk)
}

impl fmt::Display for Chord {
    /// Canonical German spelling, e.g. „Strg+Alt+K“.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (bit, name) in [
            (MOD_CONTROL, "Strg"),
            (MOD_ALT, "Alt"),
            (MOD_SHIFT, "Umschalt"),
            (MOD_WIN, "Win"),
        ] {
            if self.modifiers & bit != 0 {
                write!(f, "{name}+")?;
            }
        }
        match self.vk {
            0x30..=0x39 | 0x41..=0x5A => write!(f, "{}", char::from_u32(self.vk).unwrap_or('?')),
            0x70..=0x87 => write!(f, "F{}", self.vk - 0x6F),
            vk => match NAMED_KEYS.iter().find(|(_, v, _)| *v == vk) {
                Some((_, _, name)) => f.write_str(name),
                None => write!(f, "0x{vk:02X}"),
            },
        }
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
}
