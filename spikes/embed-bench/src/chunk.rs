//! Heading-aware Markdown chunking (Obsidian flavour) and the chunk-size test.

use std::collections::HashMap;
use std::time::Instant;

use anyhow::Result;
use serde::Serialize;

use crate::data::{self, Article, Query};
use crate::embed::{self, Embedder, RunOpts, Spec, Tok};
use crate::eval::Metrics;

#[derive(Clone, Copy, Debug, Serialize)]
pub struct Params {
    /// Budget for header + text, without the model's special tokens and prefix.
    pub max_tokens: usize,
    /// Sentences repeated at the start of the next chunk when a section is split.
    pub overlap_sentences: usize,
    /// Prepend "heading path" to the chunk text (the note title goes in the doc format).
    pub header: bool,
    /// Sections shorter than this are merged with the following section.
    pub min_tokens: usize,
}

#[derive(Default, Debug, Clone, Serialize)]
pub struct NoteMeta {
    pub title: String,
    pub tags: Vec<String>,
    pub aliases: Vec<String>,
    pub links: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Chunk {
    pub heading: String,
    pub text: String,
    pub tokens: usize,
    pub first_line: usize,
}

#[derive(Debug)]
enum Block {
    Heading(usize, String),
    /// Text block (paragraph, list, table or code), already cleaned.
    Text { text: String, line: usize, kind: Kind },
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum Kind {
    Prose,
    Lines,
}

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
    (0, md.to_string())
}

fn push_meta(meta: &mut NoteMeta, key: &str, v: &str) {
    let v = v.trim().trim_matches(|c| c == '"' || c == '\'').trim_start_matches('#').to_string();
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

/// Wiki links and Markdown links to plain text; embeds and comments removed.
pub fn clean_inline(s: &str, links: &mut Vec<String>) -> String {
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
        if let Some(r) = rest.strip_prefix("[[") {
            if let Some(end) = r.find("]]") {
                let inner = &r[..end];
                let (target, alias) = inner.split_once('|').map_or((inner, None), |(t, a)| (t, Some(a)));
                let target_note = target.split('#').next().unwrap_or(target).trim();
                links.push(target_note.to_string());
                out.push_str(alias.unwrap_or_else(|| target.split('#').next().unwrap_or(target)).trim());
                rest = &r[end + 2..];
                continue;
            }
        }
        if let Some(r) = rest.strip_prefix("%%") {
            match r.find("%%") {
                Some(end) => {
                    rest = &r[end + 2..];
                    continue;
                }
                None => break,
            }
        }
        if let Some(r) = rest.strip_prefix("<!--") {
            match r.find("-->") {
                Some(end) => {
                    rest = &r[end + 3..];
                    continue;
                }
                None => break,
            }
        }
        if rest.starts_with('[') {
            // [text](url) -> text
            if let Some(close) = rest.find("](") {
                if let Some(paren) = rest[close + 2..].find(')') {
                    if !rest[1..close].contains('[') {
                        out.push_str(&rest[1..close]);
                        rest = &rest[close + 2 + paren + 1..];
                        continue;
                    }
                }
            }
        }
        let c = rest.chars().next().unwrap();
        out.push(c);
        rest = &rest[c.len_utf8()..];
    }
    out
}

fn parse(body: &str, first_line: usize, meta: &mut NoteMeta) -> Vec<Block> {
    let mut blocks = Vec::new();
    let mut para: Vec<String> = Vec::new();
    let mut para_kind = Kind::Prose;
    let mut para_line = 0;
    let mut in_code = false;
    let mut code: Vec<String> = Vec::new();
    let flush = |para: &mut Vec<String>, kind: Kind, line: usize, blocks: &mut Vec<Block>| {
        if !para.is_empty() {
            let sep = if kind == Kind::Lines { "\n" } else { " " };
            blocks.push(Block::Text { text: para.join(sep), line, kind });
            para.clear();
        }
    };
    for (i, raw) in body.lines().enumerate() {
        let line_no = first_line + i + 1;
        let t = raw.trim_end();
        if t.trim_start().starts_with("```") || t.trim_start().starts_with("~~~") {
            if in_code {
                blocks.push(Block::Text { text: code.join("\n"), line: para_line, kind: Kind::Lines });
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
        let trimmed = t.trim_start();
        if trimmed.is_empty() {
            flush(&mut para, para_kind, para_line, &mut blocks);
            continue;
        }
        let hashes = trimmed.chars().take_while(|&c| c == '#').count();
        if (1..=6).contains(&hashes) && trimmed[hashes..].starts_with(' ') {
            flush(&mut para, para_kind, para_line, &mut blocks);
            let text = clean_inline(trimmed[hashes..].trim(), &mut meta.links);
            blocks.push(Block::Heading(hashes, text));
            continue;
        }
        let is_list = trimmed.starts_with("- ") || trimmed.starts_with("* ") || trimmed.starts_with("+ ")
            || trimmed.split_once(". ").is_some_and(|(n, _)| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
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
        para.push(clean_inline(&text, &mut meta.links));
    }
    if in_code {
        blocks.push(Block::Text { text: code.join("\n"), line: para_line, kind: Kind::Lines });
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
        let next_upper = chars.get(i + 2).is_none_or(|n| n.is_uppercase() || !n.is_alphabetic());
        if matches!(c, '.' | '!' | '?') && next_space && next_upper && cur.trim().chars().count() > 20 {
            out.push(cur.trim().to_string());
            cur.clear();
        }
    }
    if !cur.trim().is_empty() {
        out.push(cur.trim().to_string());
    }
    out
}

/// Splits `text` into pieces of at most `budget` tokens: sentences (prose) or
/// lines (lists, code, tables); overlong pieces are cut by words.
fn units(text: &str, kind: Kind, budget: usize, tok: &Tok) -> Vec<(String, usize)> {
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
        let mut cur = String::new();
        for w in p.split_whitespace() {
            let cand = if cur.is_empty() { w.to_string() } else { format!("{cur} {w}") };
            if tok.count(&cand) > budget && !cur.is_empty() {
                let n = tok.count(&cur);
                out.push((std::mem::take(&mut cur), n));
                cur = w.to_string();
            } else {
                cur = cand;
            }
        }
        if !cur.is_empty() {
            let n = tok.count(&cur);
            out.push((cur, n));
        }
    }
    out
}

/// Parses a note and cuts it into chunks. `file_title` is used when the
/// frontmatter has no title.
pub fn chunk_note(file_title: &str, md: &str, p: &Params, tok: &Tok) -> (NoteMeta, Vec<Chunk>) {
    let mut meta = NoteMeta::default();
    let (skip, body) = strip_frontmatter(md, &mut meta);
    if meta.title.is_empty() {
        meta.title = file_title.to_string();
    }
    let blocks = parse(&body, skip, &mut meta);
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
        path.iter().filter(|(_, h)| h != title).map(|(_, h)| h.as_str()).collect::<Vec<_>>().join(" › ")
    };
    let close = |open: &mut Option<Open>, chunks: &mut Vec<Chunk>| {
        if let Some(o) = open.take() {
            if !o.parts.is_empty() {
                let text = o.parts.iter().map(|p| p.0.as_str()).collect::<Vec<_>>().join("\n");
                let body = if p.header && !o.heading.is_empty() { format!("{}\n{text}", o.heading) } else { text };
                chunks.push(Chunk { heading: o.heading, tokens: tok.count(&body), text: body, first_line: o.line });
            }
        }
    };

    for b in blocks {
        match b {
            Block::Heading(level, text) => {
                // Small sections ride along with the next one instead of becoming tiny chunks.
                if open.as_ref().is_some_and(|o| o.tokens >= p.min_tokens) {
                    close(&mut open, &mut chunks);
                } else if let Some(o) = open.as_mut() {
                    o.parts.push((text.clone(), tok.count(&text)));
                }
                path.retain(|(l, _)| *l < level);
                path.push((level, text));
            }
            Block::Text { text, line, kind } => {
                let heading = heading_of(&path, &meta.title);
                let header_tokens = if p.header && !heading.is_empty() { tok.count(&heading) + 1 } else { 0 };
                let budget = p.max_tokens.saturating_sub(header_tokens).max(16);
                for (u, n) in units(&text, kind, budget, tok) {
                    let fits = open.as_ref().is_some_and(|o| o.tokens + n <= budget);
                    if !fits {
                        let carry: Vec<(String, usize)> = match open.as_ref() {
                            Some(o) if p.overlap_sentences > 0 && o.heading == heading => {
                                let k = o.parts.len().saturating_sub(p.overlap_sentences);
                                o.parts[k..].iter().filter(|x| x.1 * 3 < budget).cloned().collect()
                            }
                            _ => Vec::new(),
                        };
                        close(&mut open, &mut chunks);
                        let tokens = carry.iter().map(|c| c.1).sum();
                        open = Some(Open { heading: heading.clone(), parts: carry, tokens, line });
                    }
                    let o = open.as_mut().unwrap();
                    o.parts.push((u, n));
                    o.tokens += n;
                }
            }
        }
    }
    close(&mut open, &mut chunks);
    (meta, chunks)
}

// ---------------------------------------------------------------------------
// Chunk-size test: GermanQuAD articles as notes, questions against chunks.
// ---------------------------------------------------------------------------

pub fn article_markdown(a: &Article) -> String {
    let mut md = format!("---\ntags: [wissen]\n---\n# {}\n\n", a.title);
    for s in &a.sections {
        if !s.heading.is_empty() {
            md.push_str(&format!("## {}\n\n", s.heading));
        }
        for p in s.text.split('\n').filter(|p| !p.trim().is_empty()) {
            md.push_str(p.trim());
            md.push_str("\n\n");
        }
    }
    md
}

#[derive(Serialize)]
struct ChunkEvalRow {
    params: Params,
    chunks: usize,
    avg_tokens: f64,
    embed_secs: f64,
    note_level: Metrics,
    /// Top-k chunk is from the right note and contains the answer text.
    answer_hit1: f64,
    answer_hit5: f64,
    answer_hit10: f64,
}

pub fn eval(args: &crate::Args) -> Result<()> {
    let spec: &'static Spec = embed::spec(args.str_or("model", "granite-97m-r2"))?;
    let td = args.testdata();
    let articles: Vec<Article> = data::jsonl(&td.join("notes_gq.jsonl"))?;
    let queries: Vec<Query> = data::jsonl(&td.join("q_gq.jsonl"))?;
    let doc_note: HashMap<&str, usize> =
        articles.iter().enumerate().flat_map(|(i, a)| a.sections.iter().map(move |s| (s.doc.as_str(), i))).collect();
    let env = embed::ort_env(&args.ort())?;
    let mut e = Embedder::load(&env, &args.models(), spec, RunOpts { threads: args.num("threads", 8)?, arena: true })?;
    let qtexts: Vec<String> = queries.iter().map(|q| spec.query_text(&q.text)).collect();
    let qemb = e.embed_texts(&qtexts, 32)?;
    let mds: Vec<String> = articles.iter().map(article_markdown).collect();

    let sizes: Vec<usize> = args.list("max", "128,256,384,512")?;
    let overlaps: Vec<usize> = args.list("overlap", "0")?;
    let headers: Vec<u8> = args.list("header", "1")?;
    let mut rows = Vec::new();
    for &max_tokens in &sizes {
        for &overlap_sentences in &overlaps {
            for &h in &headers {
                let p = Params { max_tokens, overlap_sentences, header: h == 1, min_tokens: 48 };
                let mut chunks: Vec<(usize, Chunk)> = Vec::new();
                for (i, md) in mds.iter().enumerate() {
                    let (meta, cs) = chunk_note(&articles[i].title, md, &p, &e.tok);
                    let _ = meta;
                    chunks.extend(cs.into_iter().map(|c| (i, c)));
                }
                // Without header the chunk carries no note title either.
                let texts: Vec<String> = chunks
                    .iter()
                    .map(|(i, c)| spec.doc_text(if p.header { &articles[*i].title } else { "" }, &c.text))
                    .collect();
                let seqs = e.tok.encode_batch(&texts)?;
                let t = Instant::now();
                let cemb = e.embed_many(&seqs, 8, 4096, |_| {})?;
                let embed_secs = t.elapsed().as_secs_f64();
                let lower: Vec<String> = chunks.iter().map(|(_, c)| c.text.to_lowercase()).collect();

                let mut note_ranks = Vec::new();
                let (mut h1, mut h5, mut h10) = (0usize, 0usize, 0usize);
                for (qi, q) in queries.iter().enumerate() {
                    let target = doc_note[q.pos[0].as_str()];
                    let mut scored: Vec<(f32, usize)> = cemb.iter().enumerate().map(|(k, v)| (embed::dot(&qemb[qi], v), k)).collect();
                    scored.sort_unstable_by(|a, b| b.0.total_cmp(&a.0));
                    let mut seen = Vec::new();
                    let mut rank = usize::MAX;
                    for &(_, k) in &scored {
                        let note = chunks[k].0;
                        if !seen.contains(&note) {
                            if note == target {
                                rank = seen.len();
                                break;
                            }
                            seen.push(note);
                        }
                    }
                    note_ranks.push(rank);
                    let answers: Vec<String> = q.answers.iter().map(|a| a.to_lowercase()).collect();
                    let hit = |k: usize| {
                        scored.iter().take(k).any(|&(_, c)| chunks[c].0 == target && answers.iter().any(|a| lower[c].contains(a.as_str())))
                    };
                    h1 += hit(1) as usize;
                    h5 += hit(5) as usize;
                    h10 += hit(10) as usize;
                }
                let n = queries.len() as f64;
                let row = ChunkEvalRow {
                    params: p,
                    chunks: chunks.len(),
                    avg_tokens: chunks.iter().map(|c| c.1.tokens).sum::<usize>() as f64 / chunks.len() as f64,
                    embed_secs,
                    note_level: Metrics::from_ranks(&note_ranks),
                    answer_hit1: h1 as f64 / n,
                    answer_hit5: h5 as f64 / n,
                    answer_hit10: h10 as f64 / n,
                };
                eprintln!(
                    "{} max {max_tokens} overlap {overlap_sentences} header {h}: {} chunks (avg {:.0} tok, {:.0} s); note {}; answer-chunk @1 {:.3} @5 {:.3} @10 {:.3}",
                    spec.name, row.chunks, row.avg_tokens, embed_secs, row.note_level.short(), row.answer_hit1, row.answer_hit5, row.answer_hit10
                );
                rows.push(row);
            }
        }
    }
    let name = args.str_or("out-name", spec.name);
    crate::write_json(&args.out().join("chunkeval").join(format!("{name}.json")), &rows)?;
    Ok(())
}
