//! Test data written by scripts/prepare_data.py.

use std::io::BufRead;
use std::path::Path;

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Deserialize, Clone)]
pub struct Doc {
    pub id: String,
    pub title: String,
    pub text: String,
}

#[derive(Deserialize, Clone)]
pub struct Query {
    #[allow(dead_code)]
    pub id: String,
    pub text: String,
    pub pos: Vec<String>,
    pub answers: Vec<String>,
}

#[derive(Deserialize, Clone)]
pub struct Section {
    pub heading: String,
    pub text: String,
    pub doc: String,
}

#[derive(Deserialize, Clone)]
pub struct Article {
    pub title: String,
    pub sections: Vec<Section>,
}

pub fn jsonl<T: for<'de> Deserialize<'de>>(path: &Path) -> Result<Vec<T>> {
    let f = std::fs::File::open(path).with_context(|| path.display().to_string())?;
    std::io::BufReader::new(f)
        .lines()
        .map(|l| Ok(serde_json::from_str(&l?)?))
        .collect::<Result<Vec<T>>>()
        .with_context(|| path.display().to_string())
}

/// Cuts `text` after the last sentence end before `max_chars` (at least `min_chars`).
pub fn cut_sentence(text: &str, min_chars: usize, max_chars: usize) -> Option<String> {
    let chars: Vec<(usize, char)> = text.char_indices().collect();
    if chars.len() < min_chars {
        return None;
    }
    let end = chars.len().min(max_chars);
    let mut cut = None;
    for i in (min_chars..end).rev() {
        if matches!(chars[i].1, '.' | '!' | '?') && chars.get(i + 1).is_none_or(|c| c.1.is_whitespace()) {
            cut = Some(chars[i].0 + 1);
            break;
        }
    }
    let byte_end = cut.unwrap_or_else(|| chars.get(end).map_or(text.len(), |c| c.0));
    Some(text[..byte_end].trim().to_string())
}
