//! Character dictionary for CTC decoding.
//!
//! The official PaddlePaddle ONNX exports ship the dictionary inside
//! `inference.yml` (`PostProcess.character_dict`) instead of a separate
//! `*_dict.txt`. We read that list directly so the model folder from Hugging
//! Face can be used as-is, without a YAML dependency: the list only uses plain
//! and single-quoted scalars.

use std::path::Path;

use anyhow::{Context, bail};

/// Class index -> string. Index 0 is the CTC blank and maps to "".
#[derive(Clone, Debug)]
pub struct CharDict {
    classes: Vec<String>,
}

impl CharDict {
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let text = std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let chars = if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("yml") || e.eq_ignore_ascii_case("yaml")) {
            parse_yml_dict(&text)?
        } else {
            // Classic PaddleOCR dict: one entry per line.
            text.lines().map(|l| l.trim_end_matches('\r').to_string()).filter(|l| !l.is_empty()).collect()
        };
        Ok(Self::from_chars(chars))
    }

    /// PaddleOCR's `CTCLabelDecode` prepends the blank and, with
    /// `use_space_char` (on for all PP-OCRv5 rec models), appends a space.
    pub fn from_chars(chars: Vec<String>) -> Self {
        let mut classes = Vec::with_capacity(chars.len() + 2);
        classes.push(String::new());
        classes.extend(chars);
        classes.push(" ".to_string());
        Self { classes }
    }

    pub fn num_classes(&self) -> usize {
        self.classes.len()
    }

    pub fn get(&self, class: usize) -> &str {
        self.classes.get(class).map(String::as_str).unwrap_or("")
    }

    pub fn contains(&self, s: &str) -> bool {
        self.classes.iter().any(|c| c == s)
    }

    pub fn space_class(&self) -> usize {
        self.classes.len() - 1
    }
}

fn parse_yml_dict(text: &str) -> anyhow::Result<Vec<String>> {
    let mut lines = text.lines();
    let mut found = false;
    for l in lines.by_ref() {
        if l.trim_end() == "  character_dict:" {
            found = true;
            break;
        }
    }
    if !found {
        bail!("no `character_dict:` list in yml");
    }
    let mut out = Vec::new();
    for l in lines {
        let l = l.trim_end_matches('\r');
        let Some(item) = l.strip_prefix("  - ") else { break };
        out.push(unquote_yaml_scalar(item)?);
    }
    if out.is_empty() {
        bail!("empty character_dict");
    }
    Ok(out)
}

fn unquote_yaml_scalar(s: &str) -> anyhow::Result<String> {
    if let Some(inner) = s.strip_prefix('\'').and_then(|r| r.strip_suffix('\'')) {
        return Ok(inner.replace("''", "'"));
    }
    if s.starts_with('"') {
        // Not used by the PP-OCRv5 exports; refuse rather than mis-decode.
        bail!("double-quoted yaml scalar not supported: {s}");
    }
    Ok(s.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_quoted_and_plain_entries() {
        let yml = "PostProcess:\n  name: CTCLabelDecode\n  character_dict:\n  - '0'\n  - ''''\n  - ä\n  - ß\nFoo: 1\n";
        let d = parse_yml_dict(yml).unwrap();
        assert_eq!(d, vec!["0", "'", "ä", "ß"]);
    }
}
