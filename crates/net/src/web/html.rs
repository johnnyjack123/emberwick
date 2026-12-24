//! HTML to readable text for a model: no scripts, styles or navigation, one
//! line per block. Not a full HTML parser; pages that need one rarely read
//! well as text anyway.

/// Elements whose content is never text for the reader.
const SKIP: [&str; 14] = [
    "script", "style", "noscript", "svg", "template", "iframe", "canvas", "object", "nav", "footer", "aside", "form",
    "button", "select",
];

/// Elements that start a new line.
const BLOCK: [&str; 28] = [
    "p", "div", "br", "tr", "table", "ul", "ol", "dl", "dd", "dt", "section", "article", "header", "main",
    "blockquote", "pre", "hr", "figure", "figcaption", "h1", "h2", "h3", "h4", "h5", "h6", "li", "td", "th",
];

/// Title and text of a page. When the page marks its content (`<main>`,
/// `<article>`) and that is long enough, only that is returned.
pub fn to_text(html: &str) -> (String, String) {
    let mut all = String::new();
    let mut main = String::new();
    let mut title = String::new();
    let mut in_main = 0usize;
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    let mut text_start = 0;
    while let Some(off) = html[i..].find('<') {
        let lt = i + off;
        push_text(&html[text_start..lt], &mut all, &mut main, in_main > 0);
        let rest = &lower[lt..];
        if rest.starts_with("<!--") {
            i = rest.find("-->").map_or(html.len(), |e| lt + e + 3);
            text_start = i;
            continue;
        }
        let Some(gt) = tag_end(&html[lt..]) else {
            // A lone `<` in text.
            push_text("<", &mut all, &mut main, in_main > 0);
            i = lt + 1;
            text_start = i;
            continue;
        };
        let tag = &rest[1..gt];
        let closing = tag.starts_with('/');
        let name: String =
            tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
        i = lt + gt + 1;
        text_start = i;
        if name.is_empty() {
            continue;
        }
        if !closing && name == "title" {
            if let Some(e) = lower[i..].find("</title") {
                title = collapse(&decode(&html[i..i + e]));
                i += e;
                text_start = i;
            }
            continue;
        }
        if !closing && (SKIP.contains(&name.as_str()) || name == "head") && !tag.ends_with('/') {
            let close = format!("</{name}");
            // Keep the title of a skipped <head>.
            if name == "head"
                && let Some(t) = lower[i..].find("<title")
                && lower[i..].find(&close).is_none_or(|c| t < c)
            {
                continue;
            }
            match lower[i..].find(&close) {
                Some(e) => {
                    i += e;
                    text_start = i;
                }
                None => {
                    i = html.len();
                    text_start = i;
                }
            }
            continue;
        }
        if name == "main" || name == "article" {
            if closing {
                in_main = in_main.saturating_sub(1);
            } else {
                in_main += 1;
            }
        }
        if BLOCK.contains(&name.as_str()) {
            let sep = match (name.as_str(), closing) {
                ("li", false) => "\n- ",
                ("li", true) => "",
                ("td" | "th", _) => " ",
                ("h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "p", _) => PARAGRAPH,
                _ => "\n",
            };
            push_raw(sep, &mut all, &mut main, in_main > 0);
        }
    }
    push_text(&html[text_start.min(html.len())..], &mut all, &mut main, in_main > 0);
    let main = tidy(&main);
    let text = if main.chars().count() >= 200 { main } else { tidy(&all) };
    (title, text)
}

/// A line of its own that asks for an empty line; plain line breaks of
/// nested blocks do not.
const PARAGRAPH: &str = "\n\u{1}\n";

/// Index of the `>` that ends the tag at the start of `s`, skipping quoted
/// attribute values.
fn tag_end(s: &str) -> Option<usize> {
    let b = s.as_bytes();
    if b.len() < 2 || !(b[1].is_ascii_alphabetic() || b[1] == b'/' || b[1] == b'!' || b[1] == b'?') {
        return None;
    }
    let mut quote = 0u8;
    for (k, &c) in b.iter().enumerate().skip(1) {
        match (quote, c) {
            (0, b'"' | b'\'') => quote = c,
            (0, b'>') => return Some(k),
            (q, c) if q == c => quote = 0,
            _ => {}
        }
    }
    None
}

fn push_text(raw: &str, all: &mut String, main: &mut String, in_main: bool) {
    if raw.is_empty() {
        return;
    }
    let t = decode(raw).replace(|c: char| c.is_control() && c != '\n' && c != '\t', " ");
    push_raw(&t, all, main, in_main);
}

fn push_raw(t: &str, all: &mut String, main: &mut String, in_main: bool) {
    all.push_str(t);
    if in_main {
        main.push_str(t);
    }
}

/// One space between words, at most one empty line between blocks.
fn tidy(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut blank = 0;
    for line in s.lines() {
        let line = collapse(line);
        if line == "\u{1}" {
            blank += 1;
            continue;
        }
        if line.is_empty() || line == "-" {
            continue;
        }
        if !out.is_empty() {
            out.push_str(if blank > 0 { "\n\n" } else { "\n" });
        }
        blank = 0;
        out.push_str(&line);
    }
    out
}

fn collapse(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Character references: numeric ones and the named ones common in German
/// and English text.
pub fn decode(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        rest = &rest[p..];
        let end = rest[1..].find(|c: char| !(c.is_ascii_alphanumeric() || c == '#')).map(|e| e + 1);
        let (name, len) = match end {
            Some(e) if rest[e..].starts_with(';') => (&rest[1..e], e + 1),
            _ => ("", 0),
        };
        match entity(name) {
            Some(c) if len > 0 => {
                out.push_str(&c);
                rest = &rest[len..];
            }
            _ => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

fn entity(name: &str) -> Option<String> {
    if let Some(num) = name.strip_prefix('#') {
        let code = match num.strip_prefix(['x', 'X']) {
            Some(hex) => u32::from_str_radix(hex, 16).ok()?,
            None => num.parse().ok()?,
        };
        return char::from_u32(code).map(String::from);
    }
    let c = match name {
        "amp" => "&",
        "lt" => "<",
        "gt" => ">",
        "quot" => "\"",
        "apos" => "'",
        "nbsp" => " ",
        "shy" => "",
        "ndash" => "–",
        "mdash" => "—",
        "hellip" => "…",
        "laquo" => "«",
        "raquo" => "»",
        "bdquo" => "„",
        "ldquo" => "“",
        "rdquo" => "”",
        "sbquo" => "‚",
        "lsquo" => "‘",
        "rsquo" => "’",
        "copy" => "©",
        "reg" => "®",
        "trade" => "™",
        "euro" => "€",
        "auml" => "ä",
        "ouml" => "ö",
        "uuml" => "ü",
        "Auml" => "Ä",
        "Ouml" => "Ö",
        "Uuml" => "Ü",
        "szlig" => "ß",
        "eacute" => "é",
        "egrave" => "è",
        "agrave" => "à",
        "middot" => "·",
        "bull" => "•",
        "times" => "×",
        "deg" => "°",
        "sect" => "§",
        "para" => "¶",
        "frac12" => "½",
        _ => return None,
    };
    Some(c.to_string())
}

/// Text with any tags removed, e.g. highlighted search snippets.
pub fn strip_tags(s: &str) -> String {
    let (_, text) = to_text(s);
    text.replace('\n', " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_become_readable_text() {
        let html = r#"<!DOCTYPE html><html><head><title>Canberra &ndash; Wikipedia</title>
            <style>body { color: red }</style><script>var x = "<p>nicht</p>";</script></head>
            <body><nav><a href="/">Start</a> | <a href="/x">Menü</a></nav>
            <h1>Canberra</h1><p>Canberra ist die <b>Hauptstadt</b> Australiens.<br>Sie liegt im ACT.</p>
            <!-- <p>Kommentar</p> --><ul><li>Einwohner: 460&nbsp;000</li><li>Gründung: 1913</li></ul>
            <p data-x='a > b'>Preis: 5 &euro; &amp; mehr &#x263A; &#9731; &unknown; a < b</p>
            <footer>Impressum</footer></body></html>"#;
        let (title, text) = to_text(html);
        assert_eq!(title, "Canberra – Wikipedia");
        assert_eq!(
            text,
            "Canberra\n\nCanberra ist die Hauptstadt Australiens.\nSie liegt im ACT.\n\n- Einwohner: 460 000\n- Gründung: 1913\n\nPreis: 5 € & mehr ☺ ☃ &unknown; a < b"
        );
    }

    #[test]
    fn the_marked_content_wins_when_it_is_long_enough() {
        let body = "Wort ".repeat(60);
        let html = format!("<div>Werbung</div><article><p>{body}</p></article><div>Kommentare</div>");
        let (_, text) = to_text(&html);
        assert_eq!(text, body.trim());
        let (_, short) = to_text("<div>Einleitung</div><main>kurz</main>");
        assert_eq!(short, "Einleitung\nkurz");
    }

    #[test]
    fn snippets_lose_their_markup() {
        assert_eq!(strip_tags(r#"Die <span class="searchmatch">Hauptstadt</span> &quot;Canberra&quot;"#), "Die Hauptstadt \"Canberra\"");
    }
}
