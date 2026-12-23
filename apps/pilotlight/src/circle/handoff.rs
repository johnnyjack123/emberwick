//! What leaves the overlay: the files for the assistant and the text search.

use std::io;
use std::path::{Path, PathBuf};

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
/// Each file is written under a `.tmp` name and renamed, so the assistant
/// never reads a half-written file. A part that is missing this time is
/// deleted, so it cannot pair a new image with the text of an older handoff.
pub fn write_assist(dir: &Path, crop: Option<&Crop>, text: Option<&str>) -> io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let png = dir.join(SELECTION_PNG);
    match crop {
        Some(c) => {
            let tmp = tmp_name(&png);
            pilotlight_ui::gfx::write_png(
                &tmp.to_string_lossy(),
                c.width,
                c.height,
                c.width * 4,
                &c.bgra,
            )
            .map_err(io::Error::other)?;
            std::fs::rename(&tmp, &png)?;
        }
        None => remove_if_present(&png)?,
    }
    let txt = dir.join(SELECTION_TXT);
    match text.filter(|t| !t.trim().is_empty()) {
        Some(t) => {
            let tmp = tmp_name(&txt);
            std::fs::write(&tmp, t.as_bytes())?;
            std::fs::rename(&tmp, &txt)?;
        }
        None => remove_if_present(&txt)?,
    }
    Ok(())
}

fn tmp_name(p: &Path) -> PathBuf {
    let mut s = p.as_os_str().to_owned();
    s.push(".tmp");
    PathBuf::from(s)
}

fn remove_if_present(p: &Path) -> io::Result<()> {
    match std::fs::remove_file(p) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Google web search for selected text (Lens is for images; for text the
/// plain search gives the better answer, like "Search" on selected text in
/// Android's Circle to Search).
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
        let dir =
            std::env::temp_dir().join(format!("pilotlight-handoff-test-{}", std::process::id()));
        let crop = Crop {
            width: 2,
            height: 2,
            bgra: vec![255; 16],
        };
        write_assist(&dir, Some(&crop), Some("Hallo Welt")).unwrap();
        assert!(dir.join(SELECTION_PNG).is_file());
        assert_eq!(
            std::fs::read_to_string(dir.join(SELECTION_TXT)).unwrap(),
            "Hallo Welt"
        );
        // The next handoff without text must not leave the old text behind.
        write_assist(&dir, Some(&crop), None).unwrap();
        assert!(!dir.join(SELECTION_TXT).exists());
        write_assist(&dir, None, Some("nur Text")).unwrap();
        assert!(!dir.join(SELECTION_PNG).exists());
        let leftovers: Vec<_> = std::fs::read_dir(&dir)
            .unwrap()
            .filter_map(|e| e.ok())
            .filter(|e| e.file_name().to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
