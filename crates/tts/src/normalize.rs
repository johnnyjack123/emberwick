//! Text normalisation for speech (German and English): what an LLM writes
//! ("am 3. Oktober", "21,5 °C", "z. B.", URLs, emoji) turned into words a
//! voice can read. The Windows voices normalise much of this themselves, but
//! not dates, units after a space, URLs or emoji, and the planned local voices
//! do not normalise at all, so every engine gets this pass.

pub use emberwick_core::i18n::Lang;

// ---------------------------------------------------------------- German numbers

const DE_ONES: [&str; 20] = [
    "null",
    "eins",
    "zwei",
    "drei",
    "vier",
    "fünf",
    "sechs",
    "sieben",
    "acht",
    "neun",
    "zehn",
    "elf",
    "zwölf",
    "dreizehn",
    "vierzehn",
    "fünfzehn",
    "sechzehn",
    "siebzehn",
    "achtzehn",
    "neunzehn",
];
const DE_TENS: [&str; 10] = [
    "", "", "zwanzig", "dreißig", "vierzig", "fünfzig", "sechzig", "siebzig", "achtzig", "neunzig",
];

fn de_under_100(n: u64) -> String {
    if n < 20 {
        return DE_ONES[n as usize].to_string();
    }
    let (t, u) = ((n / 10) as usize, (n % 10) as usize);
    match u {
        0 => DE_TENS[t].to_string(),
        1 => format!("einund{}", DE_TENS[t]),
        _ => format!("{}und{}", DE_ONES[u], DE_TENS[t]),
    }
}

fn de_under_1000(n: u64) -> String {
    let (h, r) = (n / 100, n % 100);
    let mut s = String::new();
    if h > 0 {
        s.push_str(if h == 1 { "ein" } else { DE_ONES[h as usize] });
        s.push_str("hundert");
    }
    if r > 0 || h == 0 {
        s.push_str(&de_under_100(r));
    }
    s
}

/// Cardinal as spoken on its own ("eins", "einundzwanzig",
/// "zweitausendsechsundzwanzig"). Years 1100–1999 are not special here; see
/// [`de_year`].
pub fn de_cardinal(n: u64) -> String {
    if n < 1000 {
        return de_under_1000(n);
    }
    if n < 1_000_000 {
        let (t, r) = (n / 1000, n % 1000);
        let head = if t == 1 {
            "ein".to_string()
        } else {
            de_under_1000(t)
        };
        let head = head
            .strip_suffix("eins")
            .map(|h| format!("{h}ein"))
            .unwrap_or(head);
        let mut s = head + "tausend";
        if r > 0 {
            s.push_str(&de_under_1000(r));
        }
        return s;
    }
    for (scale, one, many) in [
        (1_000_000_000u64, "eine Milliarde", "Milliarden"),
        (1_000_000, "eine Million", "Millionen"),
    ] {
        if n >= scale {
            let (q, r) = (n / scale, n % scale);
            let mut s = if q == 1 {
                one.to_string()
            } else {
                format!("{} {many}", de_cardinal(q))
            };
            if r > 0 {
                s.push(' ');
                s.push_str(&de_cardinal(r));
            }
            return s;
        }
    }
    unreachable!()
}

/// Four-digit years before 2000 are read in hundreds ("neunzehnhundertneunundachtzig").
pub fn de_year(n: u64) -> String {
    if (1100..2000).contains(&n) {
        let mut s = de_under_100(n / 100) + "hundert";
        if !n.is_multiple_of(100) {
            s.push_str(&de_under_100(n % 100));
        }
        s
    } else {
        de_cardinal(n)
    }
}

/// Ordinal stem without ending: 3 -> "dritt", 20 -> "zwanzigst".
fn de_ordinal_stem(n: u64) -> String {
    let small = |k: u64| -> String {
        match k {
            1 => "erst".into(),
            3 => "dritt".into(),
            7 => "siebt".into(),
            8 => "acht".into(),
            k if k < 20 => format!("{}t", DE_ONES[k as usize]),
            _ => unreachable!(),
        }
    };
    let r = n % 100;
    if n < 20 {
        small(n)
    } else if n >= 100 && (1..20).contains(&r) {
        let head = de_cardinal(n - r);
        format!("{head}{}", small(r))
    } else {
        format!("{}st", de_cardinal(n))
    }
}

/// Ordinal with a case ending: "e" (der dritte), "en" (am dritten), "er" (dritter Oktober).
pub fn de_ordinal(n: u64, ending: &str) -> String {
    format!("{}{ending}", de_ordinal_stem(n))
}

const DE_MONTHS: [&str; 12] = [
    "Januar",
    "Februar",
    "März",
    "April",
    "Mai",
    "Juni",
    "Juli",
    "August",
    "September",
    "Oktober",
    "November",
    "Dezember",
];
const EN_MONTHS: [&str; 12] = [
    "January",
    "February",
    "March",
    "April",
    "May",
    "June",
    "July",
    "August",
    "September",
    "October",
    "November",
    "December",
];

// ---------------------------------------------------------------- English numbers

const EN_ONES: [&str; 20] = [
    "zero",
    "one",
    "two",
    "three",
    "four",
    "five",
    "six",
    "seven",
    "eight",
    "nine",
    "ten",
    "eleven",
    "twelve",
    "thirteen",
    "fourteen",
    "fifteen",
    "sixteen",
    "seventeen",
    "eighteen",
    "nineteen",
];
const EN_TENS: [&str; 10] = [
    "", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety",
];

fn en_under_1000(n: u64) -> String {
    let (h, r) = (n / 100, n % 100);
    let mut parts = Vec::new();
    if h > 0 {
        parts.push(format!("{} hundred", EN_ONES[h as usize]));
    }
    if r > 0 || h == 0 {
        if r < 20 {
            parts.push(EN_ONES[r as usize].to_string());
        } else if r % 10 == 0 {
            parts.push(EN_TENS[(r / 10) as usize].to_string());
        } else {
            parts.push(format!(
                "{} {}",
                EN_TENS[(r / 10) as usize],
                EN_ONES[(r % 10) as usize]
            ));
        }
    }
    parts.join(" ")
}

pub fn en_cardinal(n: u64) -> String {
    if n < 1000 {
        return en_under_1000(n);
    }
    let mut parts = Vec::new();
    let mut rest = n;
    for (scale, name) in [
        (1_000_000_000u64, "billion"),
        (1_000_000, "million"),
        (1000, "thousand"),
    ] {
        if rest >= scale {
            parts.push(format!("{} {name}", en_cardinal(rest / scale)));
            rest %= scale;
        }
    }
    if rest > 0 {
        parts.push(en_under_1000(rest));
    }
    parts.join(" ")
}

pub fn en_year(n: u64) -> String {
    if (1100..2000).contains(&n) || (2010..2100).contains(&n) {
        let (a, b) = (n / 100, n % 100);
        let tail = if b == 0 {
            "hundred".to_string()
        } else if b < 10 {
            format!("oh {}", EN_ONES[b as usize])
        } else {
            en_under_1000(b)
        };
        format!("{} {tail}", en_under_1000(a))
    } else {
        en_cardinal(n)
    }
}

pub fn en_ordinal(n: u64) -> String {
    let card = en_cardinal(n);
    let (head, last) = match card.rsplit_once(' ') {
        Some((h, l)) => (format!("{h} "), l.to_string()),
        None => (String::new(), card.clone()),
    };
    let last = match last.as_str() {
        "one" => "first".to_string(),
        "two" => "second".to_string(),
        "three" => "third".to_string(),
        "five" => "fifth".to_string(),
        "eight" => "eighth".to_string(),
        "nine" => "ninth".to_string(),
        "twelve" => "twelfth".to_string(),
        l if l.ends_with('y') => format!("{}ieth", &l[..l.len() - 1]),
        l => format!("{l}th"),
    };
    format!("{head}{last}")
}

// ---------------------------------------------------------------- the pass

pub fn is_emoji(c: char) -> bool {
    matches!(c as u32,
        0x1F000..=0x1FAFF | 0x2600..=0x27BF | 0x2B00..=0x2BFF | 0xFE00..=0xFE0F | 0x200D | 0x20E3 | 0xE0020..=0xE007F)
}

/// Abbreviations with their spoken form. Matched case-sensitively at word
/// boundaries; spaces inside ("z. B.") are optional.
fn abbreviations(lang: Lang) -> &'static [(&'static str, &'static str)] {
    match lang {
        Lang::De => &[
            ("z. B.", "zum Beispiel"),
            ("d. h.", "das heißt"),
            ("u. a.", "unter anderem"),
            ("u. U.", "unter Umständen"),
            ("o. Ä.", "oder Ähnliches"),
            ("z. T.", "zum Teil"),
            ("s. o.", "siehe oben"),
            ("s. u.", "siehe unten"),
            ("usw.", "und so weiter"),
            ("bzw.", "beziehungsweise"),
            ("ca.", "circa"),
            ("Dr.", "Doktor"),
            ("Prof.", "Professor"),
            ("Nr.", "Nummer"),
            ("inkl.", "inklusive"),
            ("exkl.", "exklusive"),
            ("ggf.", "gegebenenfalls"),
            ("evtl.", "eventuell"),
            ("vgl.", "vergleiche"),
            ("bspw.", "beispielsweise"),
            ("etc.", "et cetera"),
            ("Mio.", "Millionen"),
            ("Mrd.", "Milliarden"),
            ("Min.", "Minuten"),
            ("Std.", "Stunden"),
            ("Sek.", "Sekunden"),
            ("Tel.", "Telefon"),
            ("max.", "maximal"),
            ("min.", "mindestens"),
        ],
        Lang::En => &[
            ("e.g.", "for example"),
            ("i.e.", "that is"),
            ("etc.", "et cetera"),
            ("approx.", "approximately"),
            ("Dr.", "Doctor"),
            ("Mr.", "Mister"),
            ("Mrs.", "Missus"),
            ("vs.", "versus"),
            ("min.", "minutes"),
            ("max.", "maximum"),
        ],
    }
}

/// Units after a number: (symbol, German singular, German plural, English singular, English plural).
const UNITS: &[(&str, &str, &str, &str, &str)] = &[
    (
        "°C",
        "Grad Celsius",
        "Grad Celsius",
        "degree Celsius",
        "degrees Celsius",
    ),
    (
        "°F",
        "Grad Fahrenheit",
        "Grad Fahrenheit",
        "degree Fahrenheit",
        "degrees Fahrenheit",
    ),
    ("°", "Grad", "Grad", "degree", "degrees"),
    ("%", "Prozent", "Prozent", "percent", "percent"),
    ("€", "Euro", "Euro", "euro", "euros"),
    ("$", "Dollar", "Dollar", "dollar", "dollars"),
    (
        "km/h",
        "Kilometer pro Stunde",
        "Kilometer pro Stunde",
        "kilometer per hour",
        "kilometers per hour",
    ),
    (
        "m/s",
        "Meter pro Sekunde",
        "Meter pro Sekunde",
        "meter per second",
        "meters per second",
    ),
    (
        "kWh",
        "Kilowattstunde",
        "Kilowattstunden",
        "kilowatt hour",
        "kilowatt hours",
    ),
    (
        "mAh",
        "Milliamperestunde",
        "Milliamperestunden",
        "milliamp hour",
        "milliamp hours",
    ),
    ("km", "Kilometer", "Kilometer", "kilometer", "kilometers"),
    (
        "cm",
        "Zentimeter",
        "Zentimeter",
        "centimeter",
        "centimeters",
    ),
    (
        "mm",
        "Millimeter",
        "Millimeter",
        "millimeter",
        "millimeters",
    ),
    ("m", "Meter", "Meter", "meter", "meters"),
    ("kg", "Kilogramm", "Kilogramm", "kilogram", "kilograms"),
    ("g", "Gramm", "Gramm", "gram", "grams"),
    (
        "ml",
        "Milliliter",
        "Milliliter",
        "milliliter",
        "milliliters",
    ),
    ("l", "Liter", "Liter", "liter", "liters"),
    ("TB", "Terabyte", "Terabyte", "terabyte", "terabytes"),
    ("GB", "Gigabyte", "Gigabyte", "gigabyte", "gigabytes"),
    ("MB", "Megabyte", "Megabyte", "megabyte", "megabytes"),
    ("KB", "Kilobyte", "Kilobyte", "kilobyte", "kilobytes"),
    ("GHz", "Gigahertz", "Gigahertz", "gigahertz", "gigahertz"),
    ("MHz", "Megahertz", "Megahertz", "megahertz", "megahertz"),
    ("kW", "Kilowatt", "Kilowatt", "kilowatt", "kilowatts"),
    ("W", "Watt", "Watt", "watt", "watts"),
    ("V", "Volt", "Volt", "volt", "volts"),
    (
        "ms",
        "Millisekunde",
        "Millisekunden",
        "millisecond",
        "milliseconds",
    ),
    ("Min.", "Minute", "Minuten", "minute", "minutes"),
    ("min", "Minute", "Minuten", "minute", "minutes"),
    ("Std.", "Stunde", "Stunden", "hour", "hours"),
    ("h", "Stunde", "Stunden", "hour", "hours"),
    ("s", "Sekunde", "Sekunden", "second", "seconds"),
];

/// Words after which a German ordinal takes the dative ending ("am dritten").
const DE_DATIVE: &[&str] = &["am", "vom", "zum", "beim", "im", "dem", "seit", "ab", "bis"];
const DE_NOMINATIVE: &[&str] = &["der", "die", "das", "den"];

struct Num {
    int: u64,
    /// Decimal digits as written, if any.
    frac: Option<String>,
    /// Characters consumed.
    len: usize,
    /// Written with thousands separators.
    grouped: bool,
}

/// Parses a number at `i`. German: "1.299" (thousands), "21,5" (decimal);
/// English: "1,299" and "21.5".
fn parse_num(c: &[char], i: usize, lang: Lang) -> Option<Num> {
    let (group, dec) = match lang {
        Lang::De => ('.', ','),
        Lang::En => (',', '.'),
    };
    let mut j = i;
    let mut digits = String::new();
    let mut grouped = false;
    while j < c.len() {
        if c[j].is_ascii_digit() {
            digits.push(c[j]);
            j += 1;
        } else if c[j] == group
            && !digits.is_empty()
            && j + 3 < c.len() + 1
            && c.get(j + 1..j + 4)
                .is_some_and(|s| s.iter().all(|d| d.is_ascii_digit()))
            && c.get(j + 4).is_none_or(|d| !d.is_ascii_digit())
        {
            grouped = true;
            j += 1;
        } else {
            break;
        }
    }
    if digits.is_empty() || digits.len() > 15 {
        return None;
    }
    let mut frac = None;
    if j + 1 < c.len() && c[j] == dec && c[j + 1].is_ascii_digit() {
        let mut f = String::new();
        j += 1;
        while j < c.len() && c[j].is_ascii_digit() {
            f.push(c[j]);
            j += 1;
        }
        frac = Some(f);
    }
    Some(Num {
        int: digits.parse().ok()?,
        frac,
        len: j - i,
        grouped,
    })
}

fn digits_spoken(frac: &str, lang: Lang) -> String {
    frac.chars()
        .map(|d| {
            let k = d.to_digit(10).unwrap() as usize;
            match lang {
                Lang::De => DE_ONES[k],
                Lang::En => EN_ONES[k],
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn number_spoken(n: &Num, lang: Lang, before_noun: bool) -> String {
    let mut s = match lang {
        Lang::De if n.frac.is_none() && n.int == 1 && before_noun => "ein".to_string(),
        Lang::De => de_cardinal(n.int),
        Lang::En => en_cardinal(n.int),
    };
    if let Some(f) = &n.frac {
        s.push_str(match lang {
            Lang::De => " Komma ",
            Lang::En => " point ",
        });
        s.push_str(&digits_spoken(f, lang));
    }
    s
}

fn starts_with_at(c: &[char], i: usize, pat: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    i + p.len() <= c.len() && c[i..i + p.len()] == p[..]
}

fn word_before(out: &str) -> String {
    out.trim_end()
        .rsplit(|ch: char| !ch.is_alphabetic())
        .next()
        .unwrap_or("")
        .to_lowercase()
}

/// Is position `i` the start of a word (not preceded by a letter or digit)?
fn at_word_start(c: &[char], i: usize) -> bool {
    i == 0 || !(c[i - 1].is_alphanumeric())
}

/// Speaks a URL as its host ("support punkt example punkt com"); paths and
/// query strings are noise when listening.
fn url_spoken(url: &str, lang: Lang) -> String {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let host = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let host = host.strip_prefix("www.").unwrap_or(host);
    let dot = match lang {
        Lang::De => " punkt ",
        Lang::En => " dot ",
    };
    host.split('.')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(dot)
}

const TLDS: &[&str] = &[
    "com", "de", "org", "net", "io", "at", "ch", "eu", "info", "dev", "ai",
];

/// "example.com" / "support.example.de/x" at `i`.
fn bare_domain(c: &[char], i: usize) -> bool {
    if !c[i].is_ascii_alphanumeric() {
        return false;
    }
    let mut j = i;
    while j < c.len() && (c[j].is_ascii_alphanumeric() || c[j] == '.' || c[j] == '-') {
        j += 1;
    }
    let host: String = c[i..j]
        .iter()
        .collect::<String>()
        .trim_end_matches('.')
        .to_lowercase();
    let mut parts = host.split('.');
    let n = host.split('.').count();
    n >= 2
        && parts.all(|p| !p.is_empty())
        && host.rsplit('.').next().is_some_and(|t| TLDS.contains(&t))
}

/// Normalises one paragraph or sentence for speech.
pub fn for_speech(text: &str, lang: Lang) -> String {
    let c: Vec<char> = text.chars().filter(|&ch| !is_emoji(ch)).collect();
    let mut out = String::with_capacity(text.len() + 32);
    let mut i = 0;
    'outer: while i < c.len() {
        let ch = c[i];

        // URLs, also bare domains ("example.com")
        if at_word_start(&c, i)
            && (starts_with_at(&c, i, "http://")
                || starts_with_at(&c, i, "https://")
                || starts_with_at(&c, i, "www.")
                || bare_domain(&c, i))
        {
            let mut j = i;
            while j < c.len()
                && !c[j].is_whitespace()
                && !matches!(c[j], '“' | '”' | '"' | ')' | '>')
            {
                j += 1;
            }
            // A sentence period or comma right after the URL is not part of it.
            while j > i && matches!(c[j - 1], '.' | ',' | ';' | ':' | '!' | '?') {
                j -= 1;
            }
            let url: String = c[i..j].iter().collect();
            out.push_str(&url_spoken(&url, lang));
            i = j;
            continue;
        }

        // Abbreviations
        if at_word_start(&c, i) {
            for (abbr, spoken) in abbreviations(lang) {
                let compact: String = abbr.chars().filter(|x| *x != ' ').collect();
                for form in [*abbr, compact.as_str()] {
                    if starts_with_at(&c, i, form) {
                        let j = i + form.chars().count();
                        if c.get(j).is_some_and(|x| x.is_alphanumeric()) {
                            continue;
                        }
                        out.push_str(spoken);
                        // The abbreviation's period may also end the sentence.
                        let rest_starts_sentence = {
                            let mut k = j;
                            while k < c.len() && c[k] == ' ' {
                                k += 1;
                            }
                            k == c.len() || c[k].is_uppercase() || c[k] == '\n'
                        };
                        // Only these can close a sentence; "z. B. Obst" must not get a period.
                        if rest_starts_sentence
                            && matches!(
                                *abbr,
                                "usw."
                                    | "etc."
                                    | "bzw."
                                    | "Min."
                                    | "Std."
                                    | "Sek."
                                    | "min."
                                    | "max."
                            )
                        {
                            out.push('.');
                        }
                        i = j;
                        continue 'outer;
                    }
                }
            }
        }

        // Currency sign before the number ("$200")
        if (ch == '$' || ch == '€')
            && c.get(i + 1).is_some_and(|d| d.is_ascii_digit())
            && let Some(n) = parse_num(&c, i + 1, lang)
        {
            {
                let (sg, pl) = match (lang, ch) {
                    (Lang::De, '$') => ("Dollar", "Dollar"),
                    (Lang::De, _) => ("Euro", "Euro"),
                    (Lang::En, '$') => ("dollar", "dollars"),
                    (Lang::En, _) => ("euro", "euros"),
                };
                out.push_str(&number_spoken(&n, lang, true));
                out.push(' ');
                out.push_str(if n.int == 1 && n.frac.is_none() {
                    sg
                } else {
                    pl
                });
                i += 1 + n.len;
                continue;
            }
        }

        if ch.is_ascii_digit() && at_word_start(&c, i) {
            // Dates: 24.12.2026 / 24.12.
            if lang == Lang::De
                && let Some((d, m, y, len)) = parse_de_date(&c, i)
            {
                {
                    let ending = ordinal_ending(&out);
                    out.push_str(&de_ordinal(d, ending));
                    out.push(' ');
                    out.push_str(DE_MONTHS[m as usize - 1]);
                    if let Some(y) = y {
                        out.push(' ');
                        out.push_str(&de_year(y));
                    }
                    i += len;
                    continue;
                }
            }
            // Times: 14:30 (Uhr) / 2:30 pm
            if let Some((h, m, len)) = parse_time(&c, i) {
                match lang {
                    Lang::De => {
                        let has_uhr = starts_with_at(&c, i + len, " Uhr");
                        out.push_str(&de_cardinal(h));
                        out.push_str(" Uhr");
                        if m > 0 {
                            out.push(' ');
                            out.push_str(&de_cardinal(m));
                        }
                        i += len + if has_uhr { 4 } else { 0 };
                    }
                    Lang::En => {
                        out.push_str(&en_cardinal(h));
                        if m > 0 {
                            out.push(' ');
                            out.push_str(&if m < 10 {
                                format!("oh {}", en_cardinal(m))
                            } else {
                                en_cardinal(m)
                            });
                        }
                        i += len;
                        for (pat, spoken) in [
                            (" pm", " p m"),
                            (" am", " a m"),
                            (" PM", " p m"),
                            (" AM", " a m"),
                        ] {
                            if starts_with_at(&c, i, pat) {
                                out.push_str(spoken);
                                i += pat.len();
                            }
                        }
                    }
                }
                continue;
            }
            // German ordinal "3. Oktober" / "der 2. Platz"
            if lang == Lang::De
                && let Some(n) = parse_num(&c, i, lang)
            {
                {
                    let j = i + n.len;
                    if n.frac.is_none()
                        && !n.grouped
                        && c.get(j) == Some(&'.')
                        && c.get(j + 1) == Some(&' ')
                    {
                        let next: String = c[j + 2..]
                            .iter()
                            .take_while(|x| x.is_alphabetic())
                            .collect();
                        let prev = word_before(&out);
                        let month = DE_MONTHS.iter().any(|m| *m == next);
                        if month
                            || DE_DATIVE.contains(&prev.as_str())
                            || DE_NOMINATIVE.contains(&prev.as_str())
                        {
                            out.push_str(&de_ordinal(n.int, ordinal_ending(&out)));
                            i = j + 1;
                            continue;
                        }
                    }
                    // "Version 2.0": a period with fewer than three digits is a decimal point.
                    if !n.grouped
                        && n.frac.is_none()
                        && c.get(j) == Some(&'.')
                        && c.get(j + 1).is_some_and(|d| d.is_ascii_digit())
                    {
                        let mut k = j + 1;
                        let mut f = String::new();
                        while k < c.len() && c[k].is_ascii_digit() {
                            f.push(c[k]);
                            k += 1;
                        }
                        out.push_str(&de_cardinal(n.int));
                        out.push_str(" Punkt ");
                        out.push_str(&digits_spoken(&f, lang));
                        i = k;
                        continue;
                    }
                }
            }
            // English "October 3, 2026" / "3 October 2026" day numbers.
            if lang == Lang::En {
                let prev = out.trim_end().rsplit(' ').next().unwrap_or("").to_string();
                if let Some(n) = parse_num(&c, i, lang)
                    && EN_MONTHS.contains(&prev.as_str())
                    && n.int <= 31
                    && n.frac.is_none()
                {
                    out.push_str(&en_ordinal(n.int));
                    i += n.len;
                    continue;
                }
            }
            if let Some(n) = parse_num(&c, i, lang) {
                let mut j = i + n.len;
                // Unit right after the number, with or without a space.
                let mut k = j;
                if c.get(k) == Some(&' ')
                    || c.get(k) == Some(&'\u{a0}')
                    || c.get(k) == Some(&'\u{202f}')
                {
                    k += 1;
                }
                for (sym, de_sg, de_pl, en_sg, en_pl) in UNITS {
                    if starts_with_at(&c, k, sym) {
                        let after = k + sym.chars().count();
                        if c.get(after).is_some_and(|x| x.is_alphanumeric()) {
                            continue;
                        }
                        let one = n.int == 1 && n.frac.is_none();
                        let unit = match lang {
                            Lang::De => {
                                if one {
                                    de_sg
                                } else {
                                    de_pl
                                }
                            }
                            Lang::En => {
                                if one {
                                    en_sg
                                } else {
                                    en_pl
                                }
                            }
                        };
                        out.push_str(&number_spoken(&n, lang, true));
                        out.push(' ');
                        out.push_str(unit);
                        i = after;
                        continue 'outer;
                    }
                }
                // Plain number; four digits without grouping are usually years.
                let spoken = if n.frac.is_none()
                    && !n.grouped
                    && (1100..2100).contains(&n.int)
                    && n.len == 4
                {
                    match lang {
                        Lang::De => de_year(n.int),
                        Lang::En => en_year(n.int),
                    }
                } else {
                    // German "1 Grad", "1 Tag": before a noun it is "ein".
                    let noun_follows =
                        c.get(j) == Some(&' ') && c.get(j + 1).is_some_and(|x| x.is_uppercase());
                    number_spoken(&n, lang, noun_follows)
                };
                out.push_str(&spoken);
                // "1.000" with a trailing sentence period stays a period.
                j = j.min(c.len());
                i = j;
                continue;
            }
        }

        match ch {
            '„' | '“' | '”' | '‚' | '‘' | '’' | '"' | '«' | '»' | '*' | '_' | '`' | '#' =>
                {}
            '&' => out.push_str(match lang {
                Lang::De => " und ",
                Lang::En => " and ",
            }),
            '+' if c.get(i + 1).is_some_and(|x| x.is_whitespace()) => out.push_str(" plus "),
            '=' => out.push_str(match lang {
                Lang::De => " gleich ",
                Lang::En => " equals ",
            }),
            '~' | '≈' => out.push_str(match lang {
                Lang::De => " etwa ",
                Lang::En => " about ",
            }),
            '→' | '–' | '—' => out.push_str(", "),
            '/' => out.push(' '),
            '(' | ')' | '[' | ']' | '|' => out.push_str(", "),
            '\u{a0}' | '\u{202f}' => out.push(' '),
            _ => out.push(ch),
        }
        i += 1;
    }
    tidy(&out)
}

/// Collapses spaces and the punctuation runs that the replacements above
/// leave behind (", ," or " .").
fn tidy(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if ch.is_whitespace() {
            if !out.ends_with(' ') && !out.is_empty() {
                out.push(' ');
            }
            continue;
        }
        if matches!(ch, ',' | '.' | '!' | '?' | ';' | ':') {
            while out.ends_with(' ') {
                out.pop();
            }
            if ch == ','
                && (out.ends_with(',')
                    || out.ends_with('.')
                    || out.ends_with(':')
                    || out.is_empty())
            {
                continue;
            }
            if ch != ',' && out.ends_with(',') {
                out.pop();
            }
            // A closing period added after removed emoji ("Fertig! 🎉" -> "Fertig!.").
            if ch == '.' && (out.ends_with('.') || out.ends_with('!') || out.ends_with('?')) {
                continue;
            }
        }
        out.push(ch);
    }
    out.trim().trim_start_matches([',', ' ']).to_string()
}

fn ordinal_ending(out: &str) -> &'static str {
    let prev = word_before(out);
    if DE_DATIVE.contains(&prev.as_str()) || prev == "den" {
        "en"
    } else if DE_NOMINATIVE.contains(&prev.as_str()) {
        "e"
    } else {
        "er"
    }
}

/// Reads up to `max_len` digits at `*j`.
fn digits_at(c: &[char], j: &mut usize, max_len: usize) -> Option<u64> {
    let start = *j;
    while *j < c.len() && c[*j].is_ascii_digit() && *j - start < max_len {
        *j += 1;
    }
    if *j == start {
        return None;
    }
    c[start..*j].iter().collect::<String>().parse().ok()
}

/// "24.12.2026", "24.12." -> (day, month, year).
fn parse_de_date(c: &[char], i: usize) -> Option<(u64, u64, Option<u64>, usize)> {
    let mut j = i;
    let d = digits_at(c, &mut j, 2)?;
    if c.get(j) != Some(&'.') {
        return None;
    }
    j += 1;
    let m = digits_at(c, &mut j, 2)?;
    if c.get(j) != Some(&'.') || !(1..=31).contains(&d) || !(1..=12).contains(&m) {
        return None;
    }
    j += 1;
    let save = j;
    match digits_at(c, &mut j, 4) {
        Some(y) if j - save == 4 && c.get(j).is_none_or(|x| !x.is_ascii_digit()) => {
            Some((d, m, Some(y), j - i))
        }
        _ => Some((d, m, None, save - i)),
    }
}

/// "14:30" -> (14, 30).
fn parse_time(c: &[char], i: usize) -> Option<(u64, u64, usize)> {
    let mut j = i;
    while j < c.len() && c[j].is_ascii_digit() && j - i < 2 {
        j += 1;
    }
    // "14:30", and the German "14.30 Uhr" (only with "Uhr", else it is a decimal).
    let dot_time = c.get(j) == Some(&'.') && starts_with_at(c, j + 3, " Uhr");
    if j == i || (c.get(j) != Some(&':') && !dot_time) {
        return None;
    }
    let h: u64 = c[i..j].iter().collect::<String>().parse().ok()?;
    let m_start = j + 1;
    if !(c.get(m_start).is_some_and(|x| x.is_ascii_digit())
        && c.get(m_start + 1).is_some_and(|x| x.is_ascii_digit()))
    {
        return None;
    }
    if c.get(m_start + 2).is_some_and(|x| x.is_ascii_digit()) {
        return None;
    }
    let m: u64 = c[m_start..m_start + 2]
        .iter()
        .collect::<String>()
        .parse()
        .ok()?;
    if h > 24 || m > 59 {
        return None;
    }
    Some((h, m, m_start + 2 - i))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn german_numbers() {
        assert_eq!(de_cardinal(21), "einundzwanzig");
        assert_eq!(de_cardinal(2026), "zweitausendsechsundzwanzig");
        assert_eq!(de_cardinal(21_000), "einundzwanzigtausend");
        assert_eq!(de_cardinal(2_500_000), "zwei Millionen fünfhunderttausend");
        assert_eq!(de_year(1989), "neunzehnhundertneunundachtzig");
        assert_eq!(de_ordinal(3, "en"), "dritten");
        assert_eq!(de_ordinal(24, "en"), "vierundzwanzigsten");
        assert_eq!(de_ordinal(1, "er"), "erster");
    }

    #[test]
    fn english_numbers() {
        assert_eq!(en_cardinal(21), "twenty one");
        assert_eq!(en_cardinal(1399), "one thousand three hundred ninety nine");
        assert_eq!(en_year(2026), "twenty twenty six");
        assert_eq!(en_ordinal(3), "third");
        assert_eq!(en_ordinal(20), "twentieth");
    }

    #[test]
    fn german_text() {
        let n = |s| for_speech(s, Lang::De);
        assert_eq!(
            n("Am 3. Oktober 2026 war es 21,5 °C warm."),
            "Am dritten Oktober zweitausendsechsundzwanzig war es einundzwanzig Komma fünf Grad Celsius warm."
        );
        assert_eq!(
            n("mit 30 km/h, bei 65 %."),
            "mit dreißig Kilometer pro Stunde, bei fünfundsechzig Prozent."
        );
        assert_eq!(
            n("um 14:30 Uhr, ca. 45 Minuten"),
            "um vierzehn Uhr dreißig, circa fünfundvierzig Minuten"
        );
        assert_eq!(
            n("Dr. Müller empfiehlt z. B. Obst usw."),
            "Doktor Müller empfiehlt zum Beispiel Obst und so weiter."
        );
        assert_eq!(
            n("Am 24.12.2026 nur bis 14 Uhr."),
            "Am vierundzwanzigsten Dezember zweitausendsechsundzwanzig nur bis vierzehn Uhr."
        );
        assert_eq!(
            n("von 2.299 € auf 1,5 km"),
            "von zweitausendzweihundertneunundneunzig Euro auf eins Komma fünf Kilometer"
        );
        assert_eq!(n("Version 2.0 bringt"), "Version zwei Punkt null bringt");
        assert_eq!(
            n("unter https://www.example.com/hilfe."),
            "unter example punkt com."
        );
        assert_eq!(n("Super! 🎉 Viel Spaß 😊"), "Super! Viel Spaß");
        assert_eq!(
            n("Klick auf „Update & Security“."),
            "Klick auf Update und Security."
        );
        assert_eq!(n("1 km und 1 Grad"), "ein Kilometer und ein Grad");
        assert_eq!(
            n("um 14.30 Uhr auf example.com"),
            "um vierzehn Uhr dreißig auf example punkt com"
        );
    }

    #[test]
    fn english_text() {
        let n = |s| for_speech(s, Lang::En);
        assert_eq!(
            n("It was 21.5 °C on October 3, 2026."),
            "It was twenty one point five degrees Celsius on October third, twenty twenty six."
        );
        assert_eq!(
            n("at 2:30 pm, approx. 45 minutes"),
            "at two thirty p m, approximately forty five minutes"
        );
        assert_eq!(
            n("about $200 cheaper, $1,399"),
            "about two hundred dollars cheaper, one thousand three hundred ninety nine dollars"
        );
    }
}
