//! The list of sources under an answer the web tools helped with.

use emberwick_core::tr;
use emberwick_net::Source;

/// Merges a source the session reported into the list: one entry per address, marked
/// as read once the page was opened.
pub fn add(list: &mut Vec<Source>, src: Source) {
    match list.iter_mut().find(|x| x.url == src.url) {
        Some(x) => x.read |= src.read,
        None => list.push(src),
    }
}

/// Markdown appended to an answer: the pages the assistant read, else the search results
/// it saw, even when the answer links some of them itself. `None` without an answer or
/// without any search.
pub fn block(answer: &str, sources: &[Source]) -> Option<String> {
    if sources.is_empty() || answer.trim().is_empty() {
        return None;
    }
    let read: Vec<&Source> = sources.iter().filter(|s| s.read).collect();
    let list: Vec<&Source> = if read.is_empty() { sources.iter().take(5).collect() } else { read };
    let lines: Vec<String> = list
        .iter()
        .map(|s| {
            let title = s.title.replace(['[', ']', '\n'], " ");
            let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
            let title = if title.is_empty() { s.url.clone() } else { title };
            format!("- [{title}](<{}>)", s.url.replace('>', "%3E"))
        })
        .collect();
    Some(format!("\n\n{}\n\n{}", tr!("**Quellen**", "**Sources**"), lines.join("\n")))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn src(t: &str, u: &str, read: bool) -> Source {
        Source { title: t.into(), url: u.into(), read }
    }

    #[test]
    fn answers_get_the_pages_read_else_the_results() {
        let _de = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let hits = [
            src("Canberra", "https://de.wikipedia.org/wiki/Canberra", false),
            src("Australien", "https://de.wikipedia.org/wiki/Australien", true),
        ];
        let want = "\n\n**Quellen**\n\n- [Australien](<https://de.wikipedia.org/wiki/Australien>)";
        assert_eq!(block("Canberra hat 460 000 Einwohner.", &hits).as_deref(), Some(want));
        // Also when the answer links a page itself.
        assert_eq!(block("Siehe [Canberra](https://de.wikipedia.org/wiki/Canberra).", &hits).as_deref(), Some(want));
        assert_eq!(block("Ohne Suche.", &[]), None);
        assert_eq!(block("  ", &hits), None);
        let unread = [src("A [1]", "https://a.example/", false), src("", "https://b.example/", false)];
        assert_eq!(
            block("x", &unread).as_deref(),
            Some("\n\n**Quellen**\n\n- [A 1](<https://a.example/>)\n- [https://b.example/](<https://b.example/>)")
        );
    }

    #[test]
    fn sources_are_merged_by_address() {
        let mut list = Vec::new();
        add(&mut list, src("A", "https://a.example/", false));
        add(&mut list, src("B", "https://b.example/", false));
        add(&mut list, src("A, gelesen", "https://a.example/", true));
        add(&mut list, src("A", "https://a.example/", false));
        assert_eq!(list.len(), 2);
        assert!(list[0].read && !list[1].read);
    }
}
