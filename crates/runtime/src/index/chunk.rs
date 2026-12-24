//! Cutting notes into chunks of about 256 model tokens, each with the path of
//! headings above it (Obsidian-flavoured Markdown; plain text without headings).
//!
//! Ported from `spikes/embed-bench/src/chunk.rs`, where these parameters won: no
//! overlap, the heading path at the top of every chunk, sections under 48 tokens
//! merged with the next one, the front matter kept out of the text.

/// Counts model tokens; the embedder's tokenizer in the runtime, words in tests.
pub trait TokenCount {
    fn count(&self, text: &str) -> usize;
}

#[derive(Clone, Copy, Debug)]
pub struct Params {
    /// Budget for heading path and text, without the model's special tokens and prefix.
    pub max_tokens: usize,
    /// Sections shorter than this ride along with the next one.
    pub min_tokens: usize,
}

pub const PARAMS: Params = Params {
    max_tokens: 256,
    min_tokens: 48,
};

/// Separator of the heading path, as stored and shown.
pub const HEADING_SEPARATOR: &str = " › ";

#[derive(Default, Debug, Clone, PartialEq)]
pub struct NoteMeta {
    pub title: String,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Chunk {
    /// Headings above the text, outermost first, joined with [`HEADING_SEPARATOR`].
    pub heading: String,
    /// What gets embedded: the heading path on the first line, then the text.
    pub text: String,
    pub tokens: usize,
    /// 1-based line of the note where the chunk starts.
    pub line: usize,
}

#[derive(Debug)]
enum Block {
    Heading(usize, String),
    Text { text: String, line: usize, kind: Kind },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Prose,
    /// Lists, tables, code: split at line breaks, never inside a line.
    Lines,
}

/// Front matter (`---` … `---`): title, tags and aliases; returns the lines it took.
fn strip_frontmatter(md: &str, meta: &mut NoteMeta) -> (usize, String) {
    let mut lines = md.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return (0, md.to_string());
    }
    let mut n = 1;
    let mut key = String::new();
    for line in lines.by_ref() {
        n += 1;
        let t = line.trim_end();
        if t == "---" || t == "..." {
            let rest: Vec<&str> = md.lines().skip(n).collect();
            return (n, rest.join("\n"));
        }
        if let Some(item) = t.trim_start().strip_prefix("- ") {
            push_meta(meta, &key, item);
        } else if let Some((k, v)) = t.split_once(':') {
            key = k.trim().to_lowercase();
            let v = v.trim();
            if let Some(list) = v.strip_prefix('[').and_then(|v| v.strip_suffix(']')) {
                for item in list.split(',') {
                    push_meta(meta, &key, item);
                }
            } else if !v.is_empty() {
                push_meta(meta, &key, v);
            }
        }
    }
    // No closing line: not front matter after all.
    (0, md.to_string())
}

fn push_meta(meta: &mut NoteMeta, key: &str, v: &str) {
    let v = v
        .trim()
        .trim_matches(|c| c == '"' || c == '\'')
        .trim_start_matches('#')
        .to_string();
    if v.is_empty() {
        return;
    }
    match key {
        "tags" | "tag" => meta.tags.push(v),
        "aliases" | "alias" => meta.aliases.push(v),
        "title" => meta.title = v,
        _ => {}
    }
}

/// Wiki links and Markdown links to their text; embeds and comments removed.
pub fn clean_inline(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while !rest.is_empty() {
        if let Some(r) = rest.strip_prefix("![[") {
            match r.find("]]") {
                Some(end) => {
                    rest = &r[end + 2..];
                    continue;
                }
                None => break,
            }
        }
        if let Some(r) = rest.strip_prefix("[[")
            && let Some(end) = r.find("]]")
        {
            let inner = &r[..end];
            let (target, alias) = inner
                .split_once('|')
                .map_or((inner, None), |(t, a)| (t, Some(a)));
            out.push_str(
                alias
                    .unwrap_or_else(|| target.split('#').next().unwrap_or(target))
                    .trim(),
            );
            rest = &r[end + 2..];
            continue;
        }
        for (open, close) in [("%%", "%%"), ("<!--", "-->")] {
            if let Some(r) = rest.strip_prefix(open) {
                rest = match r.find(close) {
                    Some(end) => &r[end + close.len()..],
                    None => "",
                };
            }
        }
        if rest.starts_with('[')
            && let Some(close) = rest.find("](")
            && let Some(paren) = rest[close + 2..].find(')')
            && !rest[1..close].contains('[')
        {
            // [text](url) -> text
            out.push_str(&rest[1..close]);
            rest = &rest[close + 2 + paren + 1..];
            continue;
        }
        let Some(c) = rest.chars().next() else {
            break;
        };
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

fn parse(body: &str, first_line: usize, markdown: bool) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut para_kind = Kind::Prose;
    let mut para_line = 0;
    let mut in_code = false;
    let mut code: Vec<String> = Vec::new();
    let flush = |para: &mut Vec<String>, kind: Kind, line: usize, blocks: &mut Vec<Block>| {
        if !para.is_empty() {
            let sep = if kind == Kind::Lines { "\n" } else { " " };
            blocks.push(Block::Text {
                text: para.join(sep),
                line,
                kind,
            });
            para.clear();
        }
    };
    for (i, raw) in body.lines().enumerate() {
        let line_no = first_line + i + 1;
        let t = raw.trim_end();
        let trimmed = t.trim_start();
        if markdown && (trimmed.starts_with("```") || trimmed.starts_with("~~~")) {
            if in_code {
                blocks.push(Block::Text {
                    text: code.join("\n"),
                    line: para_line,
                    kind: Kind::Lines,
                });
                code.clear();
                in_code = false;
            } else {
                flush(&mut para, para_kind, para_line, &mut blocks);
                in_code = true;
                para_line = line_no;
            }
            continue;
        }
        if in_code {
            code.push(t.to_string());
            continue;
        }
        if trimmed.is_empty() {
            flush(&mut para, para_kind, para_line, &mut blocks);
            continue;
        }
        if !markdown {
            if para.is_empty() {
                para_kind = Kind::Prose;
                para_line = line_no;
            }
            para.push(trimmed.to_string());
            continue;
        }
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            flush(&mut para, para_kind, para_line, &mut blocks);
            blocks.push(Block::Heading(hashes, clean_inline(trimmed[hashes..].trim())));
            continue;
        }
        let is_list = trimmed.starts_with("- ")
            || trimmed.starts_with("* ")
            || trimmed.starts_with("+ ")
            || trimmed
                .split_once(". ")
                .is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
        let is_table = trimmed.starts_with('|');
        if is_table && trimmed.chars().all(|c| matches!(c, '|' | '-' | ':' | ' ')) {
            continue; // table separator row
        }
        let kind = if is_list || is_table { Kind::Lines } else { Kind::Prose };
        if para.is_empty() {
            para_kind = kind;
            para_line = line_no;
        } else if kind != para_kind {
            flush(&mut para, para_kind, para_line, &mut blocks);
            para_kind = kind;
            para_line = line_no;
        }
        let mut text = trimmed.to_string();
        for prefix in ["- [ ] ", "- [x] ", "- [X] "] {
            if let Some(r) = text.strip_prefix(prefix) {
                text = format!("- {r}");
            }
        }
        if let Some(r) = text.strip_prefix("> ") {
            text = r.to_string();
        }
        para.push(clean_inline(&text));
    }
    if in_code {
        blocks.push(Block::Text {
            text: code.join("\n"),
            line: para_line,
            kind: Kind::Lines,
        });
    }
    flush(&mut para, para_kind, para_line, &mut blocks);
    blocks
}

fn split_sentences(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let chars: Vec<char> = text.chars().collect();
    for (i, &c) in chars.iter().enumerate() {
        cur.push(c);
        let next_space = chars.get(i + 1).is_none_or(|n| n.is_whitespace());
        let next_upper = chars
            .get(i + 2)
            .is_none_or(|n| n.is_uppercase() || !n.is_alphabetic());
        if matches!(c, '.' | '!' | '?') && next_space && next_upper && cur.trim().chars().count() > 20
        {
            out.push(cur.trim().to_string());
            cur.clear();
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// Splits `text` into pieces of at most `budget` tokens: sentences (prose) or lines
/// (lists, code, tables); overlong pieces are cut between words.
fn units(text: &str, kind: Kind, budget: usize, tok: &dyn TokenCount) -> Vec<(String, usize)> {
    let n = tok.count(text);
    if n <= budget {
        return vec![(text.to_string(), n)];
    }
    let parts: Vec<String> = match kind {
        Kind::Prose => split_sentences(text),
        Kind::Lines => text.lines().map(str::to_string).collect(),
    };
    let mut out = Vec::new();
    for p in parts {
        let n = tok.count(&p);
        if n <= budget {
            out.push((p, n));
            continue;
        }
        // Word by word, summing the words' own counts: counting the growing piece
        // again for every word would be quadratic in a long line without breaks.
        let (mut cur, mut cur_n) = (String::new(), 0);
        for w in p.split_whitespace() {
            let wn = tok.count(w).max(1);
            if cur_n + wn > budget && !cur.is_empty() {
                out.push((std::mem::take(&mut cur), cur_n));
                cur_n = 0;
            }
            if !cur.is_empty() {
                cur.push(' ');
            }
            cur.push_str(w);
            cur_n += wn;
        }
        if !cur.is_empty() {
            out.push((cur, cur_n));
        }
    }
    out
}

/// Parses a note and cuts it into chunks. `file_title` (the file name without its
/// extension) is the title unless the front matter has one; `markdown` is false for
/// plain text, which has no front matter, headings or links.
pub fn chunk_note(
    file_title: &str,
    text: &str,
    markdown: bool,
    p: &Params,
    tok: &dyn TokenCount,
) -> (NoteMeta, Vec<Chunk>) {
    let mut meta = NoteMeta::default();
    let (skip, body) = if markdown {
        strip_frontmatter(text, &mut meta)
    } else {
        (0, text.to_string())
    };
    if meta.title.is_empty() {
        meta.title = file_title.to_string();
    }
    let blocks = parse(&body, skip, markdown);
    let mut chunks: Vec<Chunk> = Vec::new();
    let mut path: Vec<(usize, String)> = Vec::new();

    struct Open {
        heading: String,
        parts: Vec<(String, usize)>,
        tokens: usize,
        line: usize,
    }
    let mut open: Option<Open> = None;
    let heading_of = |path: &[(usize, String)], title: &str| -> String {
        // The H1 usually repeats the title; leave it out of the path.
        path.iter()
            .filter(|(_, h)| h != title)
            .map(|(_, h)| h.as_str())
            .collect::<Vec<_>>()
            .join(HEADING_SEPARATOR)
    };
    let close = |open: &mut Option<Open>, chunks: &mut Vec<Chunk>| {
        if let Some(o) = open.take()
            && !o.parts.is_empty()
        {
            let text = o
                .parts
                .iter()
                .map(|p| p.0.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            let body = if o.heading.is_empty() {
                text
            } else {
                format!("{}\n{text}", o.heading)
            };
            chunks.push(Chunk {
                heading: o.heading,
                tokens: tok.count(&body),
                text: body,
                line: o.line,
            });
        }
    };

    for b in blocks {
        match b {
            Block::Heading(level, text) => {
                // Small sections ride along with the next one instead of becoming tiny chunks.
                if open.as_ref().is_some_and(|o| o.tokens >= p.min_tokens) {
                    close(&mut open, &mut chunks);
                } else if let Some(o) = open.as_mut() {
                    let n = tok.count(&text);
                    o.parts.push((text.clone(), n));
                    o.tokens += n;
                }
                path.retain(|(l, _)| *l < level);
                path.push((level, text));
            }
            Block::Text { text, line, kind } => {
                let heading = heading_of(&path, &meta.title);
                let header_tokens = if heading.is_empty() {
                    0
                } else {
                    tok.count(&heading) + 1
                };
                let budget = p.max_tokens.saturating_sub(header_tokens).max(16);
                for (u, n) in units(&text, kind, budget, tok) {
                    // A chunk still open under another heading is a short section that
                    // rides along: it keeps its own heading and took the new one as text.
                    let fits = open.as_ref().is_some_and(|o| o.tokens + n <= budget);
                    if !fits {
                        close(&mut open, &mut chunks);
                        open = Some(Open {
                            heading: heading.clone(),
                            parts: Vec::new(),
                            tokens: 0,
                            line,
                        });
                    }
                    if let Some(o) = open.as_mut() {
                        o.parts.push((u, n));
                        o.tokens += n;
                    }
                }
            }
        }
    }
    close(&mut open, &mut chunks);
    (meta, chunks)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// One token per word: close enough to see where chunks break.
    pub struct Words;

    impl TokenCount for Words {
        fn count(&self, text: &str) -> usize {
            text.split_whitespace().count()
        }
    }

    fn chunks(md: &str, max: usize) -> (NoteMeta, Vec<Chunk>) {
        let p = Params {
            max_tokens: max,
            min_tokens: 8,
        };
        chunk_note("Datei", md, true, &p, &Words)
    }

    #[test]
    fn chunks_carry_their_heading_path() {
        let md = "---\ntitle: Kochbuch\ntags: [rezept, \"#suppe\"]\naliases:\n  - Rezepte\n---\n\
                  # Kochbuch\n\n## Suppen\n\n### Linsensuppe\n\n\
                  Rote Linsen mit Karotten und Kreuzkümmel kochen, bis alles weich ist und gut duftet.\n\n\
                  ## Kuchen\n\nEin Rührkuchen mit Zitrone, Butter, Zucker, Mehl und vier Eiern backen.\n";
        let (meta, cs) = chunks(md, 64);
        assert_eq!(meta.title, "Kochbuch");
        assert_eq!(meta.tags, ["rezept", "suppe"]);
        assert_eq!(meta.aliases, ["Rezepte"]);
        assert_eq!(cs.len(), 2, "{cs:#?}");
        // The H1 equals the title and stays out of the path.
        assert_eq!(cs[0].heading, "Suppen › Linsensuppe");
        assert!(cs[0].text.starts_with("Suppen › Linsensuppe\nRote Linsen"));
        assert_eq!(cs[0].line, 13, "line in the file, front matter included");
        assert_eq!(cs[1].heading, "Kuchen");
        assert!(cs[1].text.contains("Rührkuchen"));
    }

    #[test]
    fn long_sections_split_at_sentences_and_stay_within_budget() {
        let sentence = "Dies ist ein ziemlich langer Satz über das Wetter in Hamburg im Herbst.";
        let md = format!("## Wetter\n\n{}", [sentence; 12].join(" "));
        let (_, cs) = chunks(&md, 40);
        assert!(cs.len() >= 3, "{cs:#?}");
        for c in &cs {
            assert!(c.tokens <= 40, "{} tokens: {}", c.tokens, c.text);
            assert!(c.text.starts_with("Wetter\n"), "every piece keeps its heading");
            assert!(c.text.trim_end().ends_with('.'), "cut between sentences");
        }
        // A line without breaks is cut between words, not dropped.
        let md = format!("{}\n", "wort ".repeat(100));
        let (_, cs) = chunks(&md, 30);
        assert_eq!(cs.iter().map(|c| c.tokens).sum::<usize>(), 100);
    }

    #[test]
    fn small_sections_ride_along_and_markup_is_cleaned() {
        let md = "## Kurz\n\nNur zwei Worte.\n\n## Lang\n\n\
                  Siehe [[Andere Notiz|die andere Notiz]] und [Link](https://example.org) \
                  sowie [[Ziel#Abschnitt]]. ![[bild.png]] %%geheim%% <!-- weg --> Ende des Absatzes hier.\n\n\
                  - [ ] Aufgabe eins\n- [x] Aufgabe zwei\n\n```\ncode zeile\n```\n";
        let (_, cs) = chunks(md, 200);
        assert_eq!(cs.len(), 1, "{cs:#?}");
        let t = &cs[0].text;
        assert!(t.contains("Nur zwei Worte."));
        assert!(t.contains("die andere Notiz") && t.contains("Link") && t.contains("Ziel"));
        assert!(!t.contains("[[") && !t.contains("https://") && !t.contains("bild.png"));
        assert!(!t.contains("geheim") && !t.contains("weg"));
        assert!(t.contains("- Aufgabe eins") && t.contains("code zeile"));
    }

    #[test]
    fn plain_text_has_no_headings_or_front_matter() {
        let txt = "---\ntitle: Kein Titel\n---\n# Keine Überschrift\n\nText.";
        let (meta, cs) = chunk_note("Notiz", txt, false, &PARAMS, &Words);
        assert_eq!(meta.title, "Notiz");
        assert_eq!(cs.len(), 1);
        assert_eq!(cs[0].heading, "");
        assert!(cs[0].text.contains("# Keine Überschrift"));
    }

    #[test]
    fn empty_notes_give_no_chunks() {
        assert!(chunks("", 64).1.is_empty());
        assert!(chunks("---\ntags: [a]\n---\n", 64).1.is_empty());
        assert!(chunks("# Nur Titel\n", 64).1.is_empty());
    }
}
