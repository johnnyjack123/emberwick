//! What leaves the overlay: the files for the assistant and the text search.

use std::io;
use std::path::Path;

use emberwick_core::files;

pub const SELECTION_PNG: &str = "selection.png";
pub const SELECTION_TXT: &str = "selection.txt";

/// Longest query sent to the text search; Google cuts off far earlier anyway.
const MAX_QUERY_CHARS: usize = 400;

/// A cropped image, tightly packed BGRA.
pub struct Crop {
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Writes `selection.png` / `selection.txt` for the assistant into `dir`.
///
/// Each file is written atomically ([`files::write`]), so the assistant never reads a
/// half-written file. A part that is missing this time is deleted, so it cannot pair
/// a new image with the text of an older handoff.
pub fn write_assist(dir: &Path, crop: Option<&Crop>, text: Option<&str>) -> io::Result<()> {
    files::create_dirs(dir)?;
    let png = dir.join(SELECTION_PNG);
    match crop {
        Some(c) => emberwick_ui::gfx::write_png(
            &png.to_string_lossy(),
            c.width,
            c.height,
            c.width * 4,
            &c.bgra,
        )
        .map_err(io::Error::other)?,
        None => {
            files::delete_file_if_present(&png)?;
        }
    }
    let txt = dir.join(SELECTION_TXT);
    match text.filter(|t| !t.trim().is_empty()) {
        Some(t) => files::write(&txt, t.as_bytes())?,
        None => {
            files::delete_file_if_present(&txt)?;
        }
    }
    Ok(())
}

/// Google web search for selected text (Lens is for images; for text the
/// plain search gives the better answer, like "Search" on selected text on
/// Android).
pub fn text_search_url(text: &str) -> Option<String> {
    let words: Vec<&str> = text.split_whitespace().collect();
    if words.is_empty() {
        return None;
    }
    let query: String = words.join(" ").chars().take(MAX_QUERY_CHARS).collect();
    Some(format!(
        "https://www.google.com/search?q={}&hl=de",
        form_encode(&query)
    ))
}

/// `application/x-www-form-urlencoded`: unreserved characters stay, spaces
/// become `+`, everything else is percent-encoded UTF-8.
fn form_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 3);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(b as char)
            }
            b' ' => out.push('+'),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_urls_are_encoded() {
        assert_eq!(text_search_url("  \n "), None);
        assert_eq!(
            text_search_url("Größe &\nPreis=10 €?").unwrap(),
            "https://www.google.com/search?q=Gr%C3%B6%C3%9Fe+%26+Preis%3D10+%E2%82%AC%3F&hl=de"
        );
        let long = "a ".repeat(1000);
        let url = text_search_url(&long).unwrap();
        assert!(url.len() < 500, "{}", url.len());
    }

    #[test]
    fn assist_files_are_written_and_replaced() {
        let tmp = files::TestDir::new("handoff");
        let dir = tmp.join("handoff");
        let crop = Crop {
            width: 2,
            height: 2,
            bgra: vec![255; 16],
        };
        write_assist(&dir, Some(&crop), Some("Hallo Welt")).unwrap();
        assert!(files::is_file(dir.join(SELECTION_PNG)));
        assert_eq!(
            files::read_to_string(dir.join(SELECTION_TXT)).unwrap(),
            "Hallo Welt"
        );
        // The next handoff without text must not leave the old text behind.
        write_assist(&dir, Some(&crop), None).unwrap();
        assert!(!files::exists(dir.join(SELECTION_TXT)).unwrap());
        write_assist(&dir, None, Some("nur Text")).unwrap();
        assert!(!files::exists(dir.join(SELECTION_PNG)).unwrap());
        let names: Vec<_> = files::list_dir(&dir)
            .unwrap()
            .into_iter()
            .map(|e| e.name.to_string_lossy().into_owned())
            .collect();
        assert_eq!(names, [SELECTION_TXT], "no temporary files are left");
    }
}
