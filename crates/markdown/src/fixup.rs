//! Streaming fixups: edits applied to the text handed to the parser (never to
//! the stored source) so an unfinished answer renders the way it will look
//! once the missing characters arrive.

use std::ops::Range;

use crate::model::Block;
use crate::parse::{LastLeaf, Parsed};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Edit {
    Insert(usize, String),
    Delete(Range<usize>),
}

impl Edit {
    fn key(&self) -> (usize, u8) {
        match self {
            // Inserts at a position go before a deletion starting there, so a
            // closer placed after "text" lands before a dropped "]".
            Edit::Insert(p, _) => (*p, 0),
            Edit::Delete(r) => (r.start, 1),
        }
    }
}

/// Applies `edits` (any order; equal positions keep their relative order).
pub(crate) fn apply(text: &str, mut edits: Vec<Edit>) -> String {
    edits.sort_by_key(Edit::key);
    let mut out = String::with_capacity(text.len() + 16);
    let mut cur = 0;
    for e in &edits {
        match e {
            Edit::Insert(p, s) => {
                if *p > cur {
                    out.push_str(&text[cur..*p]);
                    cur = *p;
                }
                out.push_str(s);
            }
            Edit::Delete(r) => {
                if r.start > cur {
                    out.push_str(&text[cur..r.start]);
                }
                cur = cur.max(r.end);
            }
        }
    }
    out.push_str(&text[cur..]);
    out
}

/// Length of `tail` to hand to the parser: an incomplete last line that is
/// nothing but markup is held back, so half-typed markers ("#", "- ", "1.",
/// "```rust", "|---|:-") neither show up as text nor flicker between block
/// types. Holding back digits and bullets also keeps a list from being closed
/// by what is about to become its next item.
pub(crate) fn held_back_cut(tail: &str) -> usize {
    let line_start = tail.rfind('\n').map_or(0, |i| i + 1);
    if line_start < tail.len() && is_pending_markup(&tail[line_start..]) {
        line_start
    } else {
        tail.len()
    }
}

fn is_pending_markup(line: &str) -> bool {
    let mut s = line.trim_start_matches([' ', '\t']);
    let mut after_list_marker = false;
    loop {
        if let Some(r) = s.strip_prefix('>') {
            s = r.trim_start_matches([' ', '\t']);
        } else if let Some(r) = strip_list_marker(s) {
            s = r.trim_start_matches([' ', '\t']);
            after_list_marker = true;
        } else {
            break;
        }
    }
    let s = s.trim_end();
    if s.chars().all(|c| {
        matches!(
            c,
            '#' | '-' | '*' | '+' | '=' | '_' | '~' | '`' | '|' | ':' | ' ' | '\t'
        )
    }) {
        return true;
    }
    let digits = s.bytes().take_while(u8::is_ascii_digit).count();
    if (1..=9).contains(&digits)
        && (digits == s.len()
            || (digits + 1 == s.len() && matches!(s.as_bytes()[digits], b'.' | b')')))
    {
        return true;
    }
    if matches!(s, "[" | "!" | "![") {
        return true;
    }
    if after_list_marker && matches!(s, "[x" | "[X" | "[ ]" | "[x]" | "[X]") {
        return true;
    }
    is_fence_opener(s)
}

fn strip_list_marker(s: &str) -> Option<&str> {
    let b = s.as_bytes();
    let is_space = |i: usize| matches!(b.get(i), Some(b' ' | b'\t'));
    if matches!(b.first(), Some(b'-' | b'*' | b'+')) && is_space(1) {
        return Some(&s[2..]);
    }
    let d = b.iter().take_while(|c| c.is_ascii_digit()).count();
    if (1..=9).contains(&d) && matches!(b.get(d), Some(b'.' | b')')) && is_space(d + 1) {
        return Some(&s[d + 2..]);
    }
    None
}

fn is_fence_opener(s: &str) -> bool {
    let Some(c) = s.chars().next().filter(|c| *c == '`' || *c == '~') else {
        return false;
    };
    let n = s.chars().take_while(|x| *x == c).count();
    n >= 3 && (c == '~' || !s[n..].contains('`'))
}

/// Computes the fixup edits for `text` (already cut by [`held_back_cut`]),
/// given its unfixed parse.
pub(crate) fn compute(text: &str, parsed: &Parsed) -> Vec<Edit> {
    let mut edits = Vec::new();
    let table = table_header(text, parsed);
    if let LastLeaf::Inline {
        start,
        content_end: Some(end),
    } = parsed.last_leaf
        && leaf_is_open(text, end)
    {
        let seg_start = match &table {
            Some(t) => t.cell_start,
            None => Some(start),
        };
        if let Some(s) = seg_start
            && s < end
        {
            repair_inline(text, s, end, &mut edits);
        }
    }
    if let Some(t) = table {
        edits.push(Edit::Insert(t.insert_at, t.row));
    }
    edits
}

/// Inline content is still growing if nothing but whitespace, and no blank
/// line, follows its last inline event.
fn leaf_is_open(text: &str, content_end: usize) -> bool {
    let rest = &text[content_end..];
    rest.trim().is_empty() && rest.matches('\n').count() < 2
}

struct TableFix {
    insert_at: usize,
    row: String,
    /// Start of the last header cell's content, the only part whose inline
    /// markup may still be unfinished.
    cell_start: Option<usize>,
}

/// A single-line top-level paragraph starting with `|` is most likely a
/// table header whose delimiter row has not arrived yet; a synthetic one
/// makes it render as a table right away.
fn table_header(text: &str, parsed: &Parsed) -> Option<TableFix> {
    let (Some(Block::Paragraph(_)), Some(&start)) = (parsed.blocks.last(), parsed.starts.last())
    else {
        return None;
    };
    let para = &text[start..];
    let line = para.trim_end();
    if !line.starts_with('|') || line.contains('\n') || para[line.len()..].matches('\n').count() > 1
    {
        return None;
    }
    let cols = count_cells(line);
    if cols == 0 {
        return None;
    }
    let mut row = String::with_capacity(1 + cols * 4 + 1);
    row.push('\n');
    for _ in 0..cols {
        row.push_str("|---");
    }
    row.push('|');
    let cell_start = last_unescaped_pipe(line)
        .map(|p| start + p + 1)
        .filter(|&s| s < start + line.len());
    Some(TableFix {
        insert_at: start + line.len(),
        row,
        cell_start,
    })
}

fn pipe_positions(line: &str) -> impl Iterator<Item = usize> + '_ {
    let b = line.as_bytes();
    let mut escaped = false;
    (0..b.len()).filter(move |&i| {
        let hit = !escaped && b[i] == b'|';
        escaped = !escaped && b[i] == b'\\';
        hit
    })
}

fn last_unescaped_pipe(line: &str) -> Option<usize> {
    pipe_positions(line).last()
}

fn count_cells(line: &str) -> usize {
    let line = line.trim();
    let pipes: Vec<usize> = pipe_positions(line).collect();
    let mut cells = pipes.len() + 1;
    if pipes.first() == Some(&0) {
        cells -= 1;
    }
    if line.len() > 1 && pipes.last() == Some(&(line.len() - 1)) {
        cells -= 1;
    }
    cells
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Delim(u8),
    Bracket { bang: bool },
}

#[derive(Clone, Copy, Debug)]
struct Opener {
    kind: Kind,
    /// Start of the still-unmatched delimiter characters.
    pos: usize,
    len: usize,
    /// Intraword openers ("2*3") are left alone: closing them would turn
    /// ordinary text into emphasis until the paragraph ends.
    repairable: bool,
}

/// What is still open where the text ends.
enum Tail {
    None,
    Code { pos: usize, len: usize },
    LinkDest(&'static str),
    Autolink,
    PartialTag(usize),
}

/// Closes or drops unfinished inline markup in `text[start..end]`, the inline
/// content of the last leaf block.
fn repair_inline(text: &str, start: usize, end: usize, edits: &mut Vec<Edit>) {
    let b = text.as_bytes();
    let mut stack: Vec<Opener> = Vec::new();
    let mut dels: Vec<Range<usize>> = Vec::new();
    let mut tail = Tail::None;
    let mut i = start;
    while i < end {
        match b[i] {
            b'\\' => {
                i += if i + 1 < end && b[i + 1].is_ascii_punctuation() {
                    2
                } else {
                    1
                }
            }
            b'`' => {
                let n = run_len(b, i, end, b'`');
                match closing_backticks(b, i + n, end, n) {
                    Some(after) => i = after,
                    None => {
                        tail = Tail::Code { pos: i, len: n };
                        break;
                    }
                }
            }
            b'<' => match scan_angle(text, i, end) {
                Angle::Skip(j) => i = j,
                Angle::OpenAutolink => {
                    tail = Tail::Autolink;
                    break;
                }
                Angle::PartialTag => {
                    tail = Tail::PartialTag(i);
                    break;
                }
                Angle::Literal => i += 1,
            },
            b'h' if is_url_start(text, i) => i = skip_url(text, i, end),
            b'[' => {
                stack.push(Opener {
                    kind: Kind::Bracket {
                        bang: i > start && b[i - 1] == b'!',
                    },
                    pos: i,
                    len: 1,
                    repairable: true,
                });
                i += 1;
            }
            b']' => {
                i += 1;
                let Some(bi) = stack
                    .iter()
                    .rposition(|o| matches!(o.kind, Kind::Bracket { .. }))
                else {
                    continue;
                };
                if i < end && b[i] == b'(' {
                    match scan_link_dest(b, i + 1, end) {
                        Dest::Closed(j) => {
                            // Unclosed delimiters inside link text stay literal.
                            stack.truncate(bi);
                            i = j;
                        }
                        Dest::Open(closer) => {
                            stack.truncate(bi);
                            tail = Tail::LinkDest(closer);
                            break;
                        }
                        Dest::Invalid => {
                            stack.remove(bi);
                        }
                    }
                } else if i == end {
                    // "[text]" with the "(url)" still to come: show plain text.
                    let o = stack.remove(bi);
                    dels.push(bracket_start(o)..o.pos + 1);
                    dels.push(i - 1..i);
                } else {
                    stack.remove(bi);
                }
            }
            c @ (b'*' | b'_' | b'~') => i = delim_run(text, i, end, c, &mut stack),
            _ => i += 1,
        }
    }

    let mut closers: Vec<String> = Vec::new();
    let mut code_tail = false;
    match tail {
        Tail::None => {}
        Tail::Code { pos, len } => {
            let content = &text[pos + len..end];
            if content.trim().is_empty() {
                dels.push(pos..pos + len);
            } else {
                code_tail = true;
                let mut c = String::with_capacity(len + 1);
                if content.ends_with('`') {
                    c.push(' ');
                }
                c.extend(std::iter::repeat_n('`', len));
                closers.push(c);
            }
        }
        Tail::LinkDest(c) => closers.push(c.to_owned()),
        Tail::Autolink => closers.push(">".to_owned()),
        Tail::PartialTag(p) => dels.push(p..end),
    }
    for o in stack
        .iter()
        .filter(|o| matches!(o.kind, Kind::Bracket { .. }))
    {
        let from = bracket_start(*o);
        // "arr[i" is more likely code-ish text than a link in progress.
        if text[..from]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
        {
            continue;
        }
        dels.push(from..o.pos + 1);
    }
    for o in stack.iter().rev() {
        let Kind::Delim(c) = o.kind else { continue };
        let after = o.pos + o.len;
        if !has_content(text, after, end, &dels) {
            dels.push(o.pos..after);
        } else if o.repairable {
            closers.push(String::from(c as char).repeat(o.len));
        }
    }

    let mut at = end;
    loop {
        let before = at;
        at = start + text[start..at].trim_end().len();
        if let Some(d) = dels.iter().find(|d| d.end == at && d.start < at) {
            at = d.start;
        }
        if at == before {
            break;
        }
    }
    if !closers.is_empty() && !code_tail {
        let backslashes = text[start..at]
            .bytes()
            .rev()
            .take_while(|c| *c == b'\\')
            .count();
        if backslashes % 2 == 1 {
            // A dangling "\" would escape the first closer.
            dels.push(at - 1..at);
            at -= 1;
        }
    }
    edits.extend(closers.into_iter().map(|c| Edit::Insert(at, c)));
    edits.extend(dels.into_iter().map(Edit::Delete));
}

fn bracket_start(o: Opener) -> usize {
    match o.kind {
        Kind::Bracket { bang: true } => o.pos - 1,
        _ => o.pos,
    }
}

fn has_content(text: &str, from: usize, to: usize, dels: &[Range<usize>]) -> bool {
    text[from..to].char_indices().any(|(k, c)| {
        let p = from + k;
        !c.is_whitespace() && !dels.iter().any(|d| d.contains(&p))
    })
}

fn run_len(b: &[u8], i: usize, end: usize, c: u8) -> usize {
    b[i..end].iter().take_while(|x| **x == c).count()
}

fn closing_backticks(b: &[u8], from: usize, end: usize, n: usize) -> Option<usize> {
    let mut k = from;
    while k < end {
        if b[k] == b'`' {
            let m = run_len(b, k, end, b'`');
            if m == n {
                return Some(k + m);
            }
            k += m;
        } else {
            k += 1;
        }
    }
    None
}

fn is_punct(c: char) -> bool {
    c.is_ascii_punctuation() || (!c.is_ascii() && !c.is_alphanumeric() && !c.is_whitespace())
}

/// CommonMark (left-flanking, right-flanking) for a delimiter run.
fn flanking(prev: Option<char>, next: Option<char>) -> (bool, bool) {
    let prev_ws = prev.is_none_or(char::is_whitespace);
    let next_ws = next.is_none_or(char::is_whitespace);
    let prev_p = prev.is_some_and(is_punct);
    let next_p = next.is_some_and(is_punct);
    let left = !next_ws && (!next_p || prev_ws || prev_p);
    let right = !prev_ws && (!prev_p || next_ws || next_p);
    (left, right)
}

/// Handles a run of `*`, `_` or `~` at `i`; returns the index after it.
fn delim_run(text: &str, i: usize, end: usize, c: u8, stack: &mut Vec<Opener>) -> usize {
    let b = text.as_bytes();
    let j = i + run_len(b, i, end, c);
    let n = j - i;
    if c == b'~' && n > 2 {
        return j;
    }
    let prev = text[..i].chars().next_back();
    let at_end = j == end;
    let next = if at_end {
        None
    } else {
        text[j..].chars().next()
    };
    let (lf, rf) = flanking(prev, next);
    let can_close = if c == b'_' {
        rf && (!lf || next.is_some_and(is_punct))
    } else {
        rf
    };
    let mut remaining = n;
    if can_close {
        while remaining > 0 {
            let Some(oi) = stack.iter().rposition(|o| o.kind == Kind::Delim(c)) else {
                break;
            };
            if c == b'~' && stack[oi].len != remaining {
                break;
            }
            let m = stack[oi].len.min(remaining);
            remaining -= m;
            // Delimiters between a matched pair can no longer be closed.
            let mut k = stack.len();
            while k > oi + 1 {
                k -= 1;
                if matches!(stack[k].kind, Kind::Delim(_)) {
                    stack.remove(k);
                }
            }
            if stack[oi].len == m {
                stack.remove(oi);
            } else {
                stack[oi].len -= m;
            }
        }
    }
    if remaining > 0 {
        // A run at the very end is judged as if a letter followed: more text
        // is about to arrive, and if none does the opener is dropped anyway.
        let (lf, rf) = if at_end {
            flanking(prev, Some('a'))
        } else {
            (lf, rf)
        };
        let can_open = if c == b'_' {
            lf && (!rf || prev.is_some_and(is_punct))
        } else {
            lf
        };
        if can_open {
            stack.push(Opener {
                kind: Kind::Delim(c),
                pos: j - remaining,
                len: remaining,
                repairable: !rf,
            });
        }
    }
    j
}

enum Angle {
    Skip(usize),
    OpenAutolink,
    PartialTag,
    Literal,
}

fn scan_angle(text: &str, i: usize, end: usize) -> Angle {
    let rest = &text[i + 1..end];
    if has_scheme(rest) {
        return match rest.find(|c: char| c == '>' || c == '<' || c.is_whitespace()) {
            Some(k) if rest.as_bytes()[k] == b'>' => Angle::Skip(i + 1 + k + 1),
            Some(_) => Angle::Literal,
            None => Angle::OpenAutolink,
        };
    }
    let tag_like = rest
        .bytes()
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || matches!(c, b'/' | b'!' | b'?'));
    if !tag_like {
        return Angle::Literal;
    }
    match rest.find('>') {
        Some(k) => Angle::Skip(i + 1 + k + 1),
        None if is_partial_tag(rest) => Angle::PartialTag,
        None => Angle::Literal,
    }
}

fn has_scheme(rest: &str) -> bool {
    let b = rest.as_bytes();
    if !b.first().is_some_and(u8::is_ascii_alphabetic) {
        return false;
    }
    let n = b
        .iter()
        .take_while(|c| c.is_ascii_alphanumeric() || matches!(c, b'+' | b'.' | b'-'))
        .count();
    (2..=32).contains(&n) && b.get(n) == Some(&b':')
}

/// `<br`, `</b`, `<br /`: the start of an inline tag whose `>` is missing.
fn is_partial_tag(rest: &str) -> bool {
    let r = rest.strip_prefix('/').unwrap_or(rest);
    if !r.bytes().next().is_some_and(|c| c.is_ascii_alphabetic()) {
        return false;
    }
    let name = r
        .bytes()
        .take_while(|c| c.is_ascii_alphanumeric() || *c == b'-')
        .count();
    let after = r[name..].trim_start();
    after.is_empty() || after == "/"
}

fn is_url_start(text: &str, i: usize) -> bool {
    let t = &text[i..];
    (t.starts_with("https://") || t.starts_with("http://"))
        && !text[..i]
            .chars()
            .next_back()
            .is_some_and(char::is_alphanumeric)
}

/// Skips a bare URL so `_` or `*` inside it are not taken for emphasis;
/// trailing punctuation and delimiters stay to be scanned normally.
fn skip_url(text: &str, i: usize, end: usize) -> usize {
    let t = &text[i..end];
    let raw = t
        .find(|c: char| c.is_whitespace() || matches!(c, '<' | ']'))
        .unwrap_or(t.len());
    let kept = t[..raw]
        .trim_end_matches(['*', '_', '~', '.', ',', ';', ':', '!', '?', ')', '\'', '"'])
        .len();
    i + kept.max(1)
}

enum Dest {
    Closed(usize),
    Open(&'static str),
    Invalid,
}

fn skip_ws(b: &[u8], mut i: usize, end: usize) -> usize {
    while i < end && b[i].is_ascii_whitespace() {
        i += 1;
    }
    i
}

/// Scans an inline link destination (+ optional title) starting after `(`.
fn scan_link_dest(b: &[u8], i: usize, end: usize) -> Dest {
    const PARENS: [&str; 4] = [")", "))", ")))", "))))"];
    let mut i = skip_ws(b, i, end);
    if i >= end {
        return Dest::Open(")");
    }
    if b[i] == b'<' {
        i += 1;
        while i < end && b[i] != b'>' && b[i] != b'\n' {
            i += if b[i] == b'\\' { 2 } else { 1 };
        }
        if i >= end {
            return Dest::Open(">)");
        }
        if b[i] != b'>' {
            return Dest::Invalid;
        }
        i += 1;
    } else {
        let mut depth = 0usize;
        while i < end {
            match b[i] {
                b'\\' => i += 1,
                b'(' => depth += 1,
                b')' if depth == 0 => break,
                b')' => depth -= 1,
                c if c.is_ascii_whitespace() || c.is_ascii_control() => break,
                _ => {}
            }
            i += 1;
        }
        if i >= end {
            return Dest::Open(PARENS[depth.min(PARENS.len() - 1)]);
        }
    }
    i = skip_ws(b, i, end);
    if i >= end {
        return Dest::Open(")");
    }
    match b[i] {
        b')' => Dest::Closed(i + 1),
        q @ (b'"' | b'\'' | b'(') => {
            let close = if q == b'(' { b')' } else { q };
            i += 1;
            while i < end && b[i] != close {
                i += if b[i] == b'\\' { 2 } else { 1 };
            }
            if i >= end {
                return Dest::Open(match close {
                    b'"' => "\")",
                    b'\'' => "')",
                    _ => "))",
                });
            }
            i = skip_ws(b, i + 1, end);
            if i >= end {
                Dest::Open(")")
            } else if b[i] == b')' {
                Dest::Closed(i + 1)
            } else {
                Dest::Invalid
            }
        }
        _ => Dest::Invalid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::parse::parse_tracked;

    fn fix(text: &str) -> String {
        let cut = held_back_cut(text);
        let t = &text[..cut];
        let parsed = parse_tracked(t);
        apply(t, compute(t, &parsed))
    }

    #[test]
    fn held_back_lines() {
        for l in [
            "#", "##", "## ", "-", "- ", "*", "1.", "12", "3)", ">", "> -", "`", "``", "```",
            "```rust", "~~~", "|", "|---|:-", "---", "===", "- [", "- [ ]", "- [x]", "  ", "[",
            "![", "> 1. ",
        ] {
            assert!(is_pending_markup(l), "{l:?} should be held back");
        }
        for l in [
            "a", "# a", "- a", "1. a", "1.5", "| A", "```a`", "- [x] a", "[a", "Größe",
        ] {
            assert!(!is_pending_markup(l), "{l:?} should not be held back");
        }
        assert_eq!(held_back_cut("Text\n##"), 5);
        assert_eq!(held_back_cut("Text\n## T"), 9);
        assert_eq!(held_back_cut("Text"), 4);
        assert_eq!(held_back_cut("Text\n"), 5);
    }

    #[test]
    fn emphasis_repair() {
        assert_eq!(fix("Das ist **fett"), "Das ist **fett**");
        assert_eq!(fix("Das ist **fett\n"), "Das ist **fett**\n");
        assert_eq!(fix("Das ist **"), "Das ist ");
        assert_eq!(
            fix("Das ist **fett** und *kurs"),
            "Das ist **fett** und *kurs*"
        );
        assert_eq!(fix("a **b *c"), "a **b *c***");
        assert_eq!(fix("**fett *"), "**fett** ");
        assert_eq!(fix("**fett*"), "**fett**");
        assert_eq!(fix("~~weg"), "~~weg~~");
        assert_eq!(fix("_Größe"), "_Größe_");
        assert_eq!(fix("snake_case und mehr"), "snake_case und mehr");
        assert_eq!(fix("2*3 = 6"), "2*3 = 6");
        assert_eq!(fix("**fett.**"), "**fett.**");
        assert_eq!(fix("Text **b\n\n"), "Text **b\n\n");
        assert_eq!(fix("**a\\"), "**a**");
    }

    #[test]
    fn code_span_repair() {
        assert_eq!(fix("Nutze `cargo"), "Nutze `cargo`");
        assert_eq!(fix("**Nutze `cargo"), "**Nutze `cargo`**");
        assert_eq!(fix("Nutze `"), "Nutze ");
        assert_eq!(fix("Nutze `a**b"), "Nutze `a**b`");
        assert_eq!(fix("``a`"), "``a` ``");
    }

    #[test]
    fn link_repair() {
        assert_eq!(fix("Ein [Link](https://exa"), "Ein [Link](https://exa)");
        assert_eq!(fix("Ein [Link"), "Ein Link");
        assert_eq!(fix("Ein [Link]"), "Ein Link");
        assert_eq!(fix("Ein [**Link**]"), "Ein **Link**");
        assert_eq!(
            fix("**Ein [Link](https://x.de/a_b"),
            "**Ein [Link](https://x.de/a_b)**"
        );
        assert_eq!(
            fix("[a](https://x.de/Foo_(Bar"),
            "[a](https://x.de/Foo_(Bar))"
        );
        assert_eq!(
            fix("[a](https://x.de \"Titel"),
            "[a](https://x.de \"Titel\")"
        );
        assert_eq!(fix("arr[i"), "arr[i");
        assert_eq!(fix("[x] und [y](z)"), "[x] und [y](z)");
        assert_eq!(
            fix("![Bild](https://x.de/b.png"),
            "![Bild](https://x.de/b.png)"
        );
        assert_eq!(fix("Siehe <https://exa"), "Siehe <https://exa>");
        assert_eq!(fix("Zeile<b"), "Zeile");
        assert_eq!(fix("Zeile<br /"), "Zeile");
        assert_eq!(fix("x < y"), "x < y");
    }

    #[test]
    fn urls_are_not_emphasis() {
        assert_eq!(fix("Siehe https://x.de/_a_b"), "Siehe https://x.de/_a_b");
        assert_eq!(fix("**https://x.de/a_b**"), "**https://x.de/a_b**");
        assert_eq!(fix("**https://x.de/a_b"), "**https://x.de/a_b**");
    }

    #[test]
    fn table_header() {
        assert_eq!(fix("| A | B |"), "| A | B |\n|---|---|");
        assert_eq!(fix("| A | B"), "| A | B\n|---|---|");
        assert_eq!(fix("| A | **B"), "| A | **B**\n|---|---|");
        assert_eq!(fix("| A | B |\n"), "| A | B |\n|---|---|\n");
        assert_eq!(fix("| A | B |\n|--"), "| A | B |\n|---|---|\n");
        assert_eq!(fix("| A | B |\n\n"), "| A | B |\n\n");
        assert_eq!(fix("Text\n| A | B |"), "Text\n| A | B |");
        assert_eq!(count_cells("| A \\| B |"), 1);
        assert_eq!(count_cells("|"), 1);
    }

    #[test]
    fn open_code_block_untouched() {
        assert_eq!(fix("```rust\nlet a = **b"), "```rust\nlet a = **b");
        assert_eq!(fix("Text\n\n```\n[x](y"), "Text\n\n```\n[x](y");
    }

    #[test]
    fn containers() {
        assert_eq!(fix("> a **b\n> c"), "> a **b\n> c**");
        assert_eq!(fix("- a **b\n- c"), "- a **b\n- c");
        assert_eq!(fix("- a\n- b **x\n  cont"), "- a\n- b **x\n  cont**");
        assert_eq!(
            fix("| x | y |\n|---|---|\n| 1 | **2"),
            "| x | y |\n|---|---|\n| 1 | **2**"
        );
        assert_eq!(
            fix("| x | y |\n|---|---|\n| 1 | **2 |"),
            "| x | y |\n|---|---|\n| 1 | **2 |"
        );
    }
}
