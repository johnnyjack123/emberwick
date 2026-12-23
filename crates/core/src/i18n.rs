//! User-visible text in German and English.
//!
//! A text is a German/English pair, written where it is used ([`tr!`](crate::tr)) or
//! kept in a table as [`Text`]. Both take both languages, so a missing translation
//! does not compile, and [`tr!`](crate::tr) with arguments makes the compiler check
//! that both languages use every argument.
//!
//! Each process picks its language once from the setting `general.language`
//! ([`init`]); `--lang de|en` on the command line wins (snapshots). Until then the
//! language is German, so tests do not depend on the machine they run on.
//!
//! No tables are loaded at run time: the texts are string literals in the binary.

use std::cell::Cell;
use std::fmt;
use std::sync::atomic::{AtomicU8, Ordering};

use crate::config::{Config, UiLanguage};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Lang {
    De,
    En,
}

impl Lang {
    pub const ALL: [Lang; 2] = [Lang::De, Lang::En];

    /// ISO 639-1 code.
    pub fn code(self) -> &'static str {
        match self {
            Lang::De => "de",
            Lang::En => "en",
        }
    }

    /// Locale name for DirectWrite and the like.
    pub fn locale(self) -> &'static str {
        match self {
            Lang::De => "de-DE",
            Lang::En => "en-US",
        }
    }

    /// `de`, `en` or a locale such as `de-AT`.
    pub fn from_code(code: &str) -> Option<Lang> {
        let primary = code.split(['-', '_']).next()?.to_ascii_lowercase();
        match primary.as_str() {
            "de" => Some(Lang::De),
            "en" => Some(Lang::En),
            _ => None,
        }
    }

    fn to_u8(self) -> u8 {
        match self {
            Lang::De => 1,
            Lang::En => 2,
        }
    }
}

static CURRENT: AtomicU8 = AtomicU8::new(0);

thread_local! {
    static THREAD: Cell<Option<Lang>> = const { Cell::new(None) };
}

/// The language of this process (or of this thread, see [`scoped`]).
pub fn lang() -> Lang {
    if let Some(l) = THREAD.with(Cell::get) {
        return l;
    }
    match CURRENT.load(Ordering::Relaxed) {
        2 => Lang::En,
        _ => Lang::De,
    }
}

/// Sets the language of the whole process.
pub fn set(lang: Lang) {
    CURRENT.store(lang.to_u8(), Ordering::Relaxed);
}

/// The language a setting stands for; `auto` follows Windows.
pub fn resolve(setting: UiLanguage) -> Lang {
    match setting {
        UiLanguage::Auto => system(),
        UiLanguage::De => Lang::De,
        UiLanguage::En => Lang::En,
    }
}

/// Sets the process language from the settings, unless `--lang` was given.
pub fn init(config: &Config) -> Lang {
    let lang = from_args().unwrap_or_else(|| resolve(config.general.language));
    set(lang);
    lang
}

/// `--lang de|en` on the command line.
pub fn from_args() -> Option<Lang> {
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == ARG_LANG {
            return args.next().as_deref().and_then(Lang::from_code);
        }
    }
    None
}

/// Command-line switch that fixes the language, e.g. `--lang en`.
pub const ARG_LANG: &str = "--lang";

/// German for a German Windows display language, English for every other.
pub fn system() -> Lang {
    // SAFETY: no arguments, no failure mode.
    let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
    // The low 10 bits are the primary language; 0x07 is LANG_GERMAN.
    if id & 0x3ff == 0x07 {
        Lang::De
    } else {
        Lang::En
    }
}

/// Fixes the language of the calling thread until the guard drops, for tests that
/// check both languages without disturbing tests on other threads.
pub fn scoped(lang: Lang) -> ScopedLang {
    let previous = THREAD.with(|t| t.replace(Some(lang)));
    ScopedLang { previous }
}

#[must_use]
pub struct ScopedLang {
    previous: Option<Lang>,
}

impl Drop for ScopedLang {
    fn drop(&mut self) {
        THREAD.with(|t| t.set(self.previous));
    }
}

/// A text in both languages, for tables and constants.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Text {
    pub de: &'static str,
    pub en: &'static str,
}

impl Text {
    pub const fn new(de: &'static str, en: &'static str) -> Text {
        Text { de, en }
    }

    /// In the current language.
    pub fn get(self) -> &'static str {
        self.of(lang())
    }

    pub fn of(self, lang: Lang) -> &'static str {
        match lang {
            Lang::De => self.de,
            Lang::En => self.en,
        }
    }
}

impl fmt::Display for Text {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.get())
    }
}

/// Whether a literal contains braces; [`tr!`](crate::tr) without arguments would
/// show them as they are.
#[doc(hidden)]
pub const fn has_braces(s: &str) -> bool {
    let b = s.as_bytes();
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{' || b[i] == b'}' {
            return true;
        }
        i += 1;
    }
    false
}

/// A German/English text in the current language.
///
/// `tr!("Abbrechen", "Cancel")` gives a `&'static str`. With arguments it formats and
/// gives a `String`: `tr!("{n} Dateien", "{n} files", n = count)`. Placeholders need
/// explicit arguments, so the compiler rejects a language that leaves one out.
#[macro_export]
macro_rules! tr {
    ($de:literal, $en:literal $(,)?) => {{
        const _: () = ::std::assert!(
            !$crate::i18n::has_braces($de) && !$crate::i18n::has_braces($en),
            "tr!: placeholders need arguments"
        );
        $crate::i18n::Text::new($de, $en).get()
    }};
    ($de:literal, $en:literal, $($args:tt)+) => {
        match $crate::i18n::lang() {
            $crate::i18n::Lang::De => ::std::format!($de, $($args)+),
            $crate::i18n::Lang::En => ::std::format!($en, $($args)+),
        }
    };
}

/// Integer with thousands separators: `1.234` in German, `1,234` in English.
pub fn int(n: u64) -> String {
    let sep = match lang() {
        Lang::De => '.',
        Lang::En => ',',
    };
    let digits = n.to_string();
    let mut out = String::with_capacity(digits.len() + digits.len() / 3);
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(ch);
    }
    out
}

/// A number with a fixed count of decimals and the language's decimal mark:
/// `fixed(1.26, 1)` is `1,3` in German and `1.3` in English (no grouping).
pub fn fixed(v: f64, decimals: usize) -> String {
    decimal(&format!("{v:.decimals$}"))
}

/// Swaps the decimal point of an already formatted number for a comma in German.
pub fn decimal(formatted: &str) -> String {
    match lang() {
        Lang::De => formatted.replace('.', ","),
        Lang::En => formatted.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn german_until_set_and_per_thread_override() {
        // Other tests in this binary never call `set`, so the process default holds.
        assert_eq!(lang(), Lang::De);
        {
            let _en = scoped(Lang::En);
            assert_eq!(lang(), Lang::En);
            assert_eq!(tr!("Abbrechen", "Cancel"), "Cancel");
            assert_eq!(tr!("{n} Dateien", "{n} files", n = 3), "3 files");
            {
                let _de = scoped(Lang::De);
                assert_eq!(tr!("Abbrechen", "Cancel"), "Abbrechen");
            }
            assert_eq!(lang(), Lang::En);
        }
        assert_eq!(lang(), Lang::De);
        assert_eq!(tr!("{} von {}", "{} of {}", 1, 2), "1 von 2");
    }

    #[test]
    fn numbers_follow_the_language() {
        let _de = scoped(Lang::De);
        assert_eq!(int(1_234_567), "1.234.567");
        assert_eq!(int(57), "57");
        assert_eq!(fixed(1.26, 1), "1,3");
        assert_eq!(fixed(0.5, 2), "0,50");
        let _en = scoped(Lang::En);
        assert_eq!(int(1_234_567), "1,234,567");
        assert_eq!(fixed(2.0, 1), "2.0");
    }

    #[test]
    fn codes_and_locales() {
        assert_eq!(Lang::from_code("de-AT"), Some(Lang::De));
        assert_eq!(Lang::from_code("EN_gb"), Some(Lang::En));
        assert_eq!(Lang::from_code("fr"), None);
        for l in Lang::ALL {
            assert_eq!(Lang::from_code(l.code()), Some(l));
            assert!(l.locale().starts_with(l.code()));
        }
        assert!(has_braces("{x}") && !has_braces("x"));
        assert_eq!(Text::new("Ja", "Yes").of(Lang::En), "Yes");
    }

    #[test]
    fn system_language_is_one_of_ours() {
        assert!(Lang::ALL.contains(&system()));
    }
}
