//! For the apps' tests: every `@tr("…")` text of their `.slint` files (and of the shared
//! ones) needs an English entry in the app's bundled `.po` file, and every entry a use.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use emberwick_core::files;

/// `@tr("…")` texts of the `.slint` files in `dirs`.
pub fn slint_texts(dirs: &[&Path]) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for dir in dirs {
        for entry in files::list_dir(dir).expect("listing the .slint files") {
            if entry.path.extension().is_none_or(|e| e != "slint") {
                continue;
            }
            let src = files::read_to_string(&entry.path).expect("reading a .slint file");
            for part in src.split("@tr(\"").skip(1) {
                let end = part.find('"').expect("closing quote");
                out.insert(part[..end].to_string());
            }
        }
    }
    out
}

/// msgid → msgstr of a `.po` file (one-line entries only).
pub fn po_entries(po: &str) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let mut id: Option<String> = None;
    for line in po.lines() {
        let quoted = |prefix: &str| {
            line.strip_prefix(prefix)
                .map(|rest| rest.trim().trim_matches('"').replace("\\\"", "\""))
        };
        if let Some(m) = quoted("msgid ") {
            id = Some(m);
        } else if let (Some(s), Some(m)) = (quoted("msgstr "), id.take()) {
            out.insert(m, s);
        }
    }
    out.remove("");
    out
}

/// Panics with the first text that lacks a translation, has other placeholders, or is
/// translated but no longer used.
pub fn assert_complete(dirs: &[&Path], po: &str) {
    files::init_for_tests();
    let texts = slint_texts(dirs);
    let po = po_entries(po);
    assert!(!texts.is_empty(), "no @tr texts found");
    for t in &texts {
        let en = po.get(t).unwrap_or_else(|| panic!("no English for „{t}“"));
        assert!(!en.is_empty(), "empty English for „{t}“");
        assert_eq!(
            t.matches("{}").count(),
            en.matches("{}").count(),
            "placeholders of „{t}“"
        );
    }
    for id in po.keys() {
        assert!(
            texts.contains(id),
            "„{id}“ in the .po file is not used any more"
        );
    }
}

/// The shared widgets' texts, for the apps' checks.
pub fn ui_dir() -> &'static Path {
    Path::new(crate::UI_DIR)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn po_files_parse() {
        let po = "msgid \"\"\nmsgstr \"\"\n\nmsgid \"Hallo {}\"\nmsgstr \"Hello {}\"\n\nmsgid \"Ein \\\"Wort\\\" hier\"\nmsgstr \"A \\\"word\\\" here\"\n";
        let e = po_entries(po);
        assert_eq!(e.len(), 2);
        assert_eq!(e["Hallo {}"], "Hello {}");
        assert_eq!(e["Ein \"Wort\" hier"], "A \"word\" here");
    }

    #[test]
    fn the_shared_widgets_have_texts() {
        files::init_for_tests();
        assert!(slint_texts(&[ui_dir()]).contains("Abbrechen"));
    }
}
