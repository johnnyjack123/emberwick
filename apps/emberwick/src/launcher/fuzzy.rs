//! Name matching for apps, files and note titles: forgiving about case, accents and
//! the German ways of writing umlauts ("Größe" is found by "grosse", "groesse" and
//! "größe").

/// A name prepared once for many queries.
#[derive(Clone, Debug, Default)]
pub struct Name {
    /// Accents dropped: "Größe" → "grosse".
    plain: String,
    /// Umlauts spelt out: "Größe" → "groesse". Empty when it equals `plain`.
    spelt: String,
}

impl Name {
    pub fn new(name: &str) -> Name {
        let plain = fold(name, false);
        let spelt = fold(name, true);
        Name {
            spelt: if spelt == plain { String::new() } else { spelt },
            plain,
        }
    }

    /// How well `query` matches, 0 (not at all) to 1 (exactly).
    pub fn score(&self, query: &Query) -> Option<f32> {
        if query.text.is_empty() {
            return None;
        }
        let a = score_folded(&query.text, &self.plain);
        let b = if self.spelt.is_empty() {
            None
        } else {
            score_folded(&query.text, &self.spelt)
        };
        match (a, b) {
            (Some(a), Some(b)) => Some(a.max(b)),
            (a, b) => a.or(b),
        }
    }
}

/// A query prepared once for many names.
#[derive(Clone, Debug, Default)]
pub struct Query {
    text: String,
}

impl Query {
    pub fn new(q: &str) -> Query {
        let text = fold(q, false);
        Query {
            text: text.split_whitespace().collect::<Vec<_>>().join(" "),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.text.is_empty()
    }
}

/// Lower case without accents; `spell` writes ä, ö, ü as ae, oe, ue.
pub fn fold(s: &str, spell: bool) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        let lower = c.to_lowercase();
        for c in lower {
            match c {
                'ä' if spell => out.push_str("ae"),
                'ö' if spell => out.push_str("oe"),
                'ü' if spell => out.push_str("ue"),
                'ß' => out.push_str("ss"),
                'æ' => out.push_str("ae"),
                'œ' => out.push_str("oe"),
                _ => out.push(strip_accent(c)),
            }
        }
    }
    out
}

fn strip_accent(c: char) -> char {
    match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => 'a',
        'ç' | 'ć' | 'č' => 'c',
        'ď' | 'đ' => 'd',
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ė' | 'ę' | 'ě' => 'e',
        'ì' | 'í' | 'î' | 'ï' | 'ī' | 'į' => 'i',
        'ł' | 'ľ' => 'l',
        'ñ' | 'ń' | 'ň' => 'n',
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ő' => 'o',
        'ř' => 'r',
        'ś' | 'š' | 'ş' => 's',
        'ť' | 'ţ' => 't',
        'ù' | 'ú' | 'û' | 'ü' | 'ū' | 'ů' | 'ű' => 'u',
        'ý' | 'ÿ' => 'y',
        'ź' | 'ż' | 'ž' => 'z',
        c => c,
    }
}

fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty())
}

/// Scores on folded text: exact, prefix, word prefix, all words, initials,
/// substring, then letters in order.
fn score_folded(q: &str, name: &str) -> Option<f32> {
    if name.is_empty() {
        return None;
    }
    // Short names rank a little higher among equals: "Editor" before "Editor für …".
    let shortness = (q.len() as f32 / name.len().max(1) as f32).min(1.0) * 0.03;
    if name == q {
        return Some(1.0);
    }
    // A whole word beats part of one: "word" finds "Microsoft Word" before "WordPad".
    let ends_word = |rest: &str| rest.chars().next().is_none_or(|c| !c.is_alphanumeric());
    if let Some(rest) = name.strip_prefix(q) {
        return Some(if ends_word(rest) { 0.95 } else { 0.85 } + shortness);
    }
    if words(name).any(|w| w == q) {
        return Some(0.88 + shortness);
    }
    if words(name).any(|w| w.starts_with(q)) {
        return Some(0.8 + shortness);
    }
    let tokens: Vec<&str> = q.split(' ').filter(|t| !t.is_empty()).collect();
    if tokens.len() > 1 && tokens.iter().all(|t| words(name).any(|w| w.starts_with(t))) {
        return Some(0.75 + shortness);
    }
    let compact: String = q.chars().filter(|c| !c.is_whitespace()).collect();
    let initials: String = words(name).filter_map(|w| w.chars().next()).collect();
    if compact.chars().count() >= 2 && initials.starts_with(&compact) {
        return Some(0.7 + shortness);
    }
    if name.contains(q) {
        return Some(0.6 + shortness);
    }
    subsequence(&compact, name).map(|tight| 0.3 + 0.2 * tight)
}

/// The query's letters in order within `name`: how tightly (1 = no gaps).
fn subsequence(q: &str, name: &str) -> Option<f32> {
    let qn = q.chars().count();
    // Two letters scattered through a long name say nothing.
    if qn < 3 {
        return None;
    }
    let mut want = q.chars().peekable();
    let (mut first, mut last) = (None, 0);
    for (i, c) in name.chars().enumerate() {
        if want.peek() == Some(&c) {
            want.next();
            first.get_or_insert(i);
            last = i;
            if want.peek().is_none() {
                break;
            }
        }
    }
    if want.peek().is_some() {
        return None;
    }
    let span = last - first.unwrap_or(0) + 1;
    let tight = qn as f32 / span as f32;
    // Mostly gaps: noise, not a match.
    (tight >= 0.4).then_some(tight)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(q: &str, name: &str) -> f32 {
        Name::new(name).score(&Query::new(q)).unwrap_or(0.0)
    }

    #[test]
    fn umlauts_match_in_every_spelling() {
        for q in ["größe", "grösse", "grosse", "groesse", "GRÖSSE"] {
            assert!(s(q, "Größe ändern") >= 0.9, "{q}");
        }
        for q in ["über", "uber", "ueber"] {
            assert!(s(q, "Übersicht") >= 0.85, "{q}");
        }
        assert!(s("aender", "Größe ändern") >= 0.8);
        assert!(s("résumé", "Resume") >= 0.99);
        assert_eq!(fold("Straße", false), "strasse");
    }

    #[test]
    fn better_kinds_of_match_score_higher() {
        let chain = [
            ("exact", s("word", "Word")),
            ("first word", s("word", "Word Viewer")),
            ("whole word", s("word", "Microsoft Word")),
            ("prefix", s("wor", "WordPad")),
            ("word prefix", s("wor", "Microsoft Word")),
            ("all words", s("mic wo", "Microsoft Word")),
            ("initials", s("vsc", "Visual Studio Code")),
            ("inside", s("ord", "WordPad")),
            ("letters", s("wdpd", "WordPad")),
        ];
        for pair in chain.windows(2) {
            assert!(pair[0].1 > pair[1].1, "{pair:?}");
        }
        assert!(chain[8].1 > 0.0);
        // Among equal kinds the shorter name wins.
        assert!(s("edit", "Editor") > s("edit", "Editor für Registrierung"));
    }

    #[test]
    fn unrelated_names_do_not_match() {
        assert_eq!(s("xyz", "Rechner"), 0.0);
        assert_eq!(s("", "Rechner"), 0.0);
        assert_eq!(s("  ", "Rechner"), 0.0);
        // Scattered letters are noise.
        assert_eq!(s("rfw", "Rechner für alle Formeln der Welt"), 0.0);
        assert_eq!(s("ab", "xaxb"), 0.0);
    }

    #[test]
    fn spaces_in_the_query_are_forgiven() {
        assert!(s("  visual   studio ", "Visual Studio Code") >= 0.9);
        assert!(s("code studio", "Visual Studio Code") >= 0.75);
    }
}
