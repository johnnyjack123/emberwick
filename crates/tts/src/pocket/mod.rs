//! Local voices: Kyutai's Pocket TTS (CC BY 4.0), exported to ONNX.
//!
//! One shared package holds the Mimi audio decoder (`tts/pocket-mimi`), one package per
//! language the flow model, its tokenizer, `config.json` and the voice states
//! (`tts/pocket-de`, `tts/pocket-en`). This part lists the installed voices and prepares
//! text; it needs no ONNX Runtime, so the app can show the voices. The engine itself
//! ([`Pocket`], feature `pocket`) runs only in the runtime.
//!
//! Export, measurements and licences: `spikes/pocket-tts/RESULTS.md`.

#[cfg(feature = "pocket")]
mod engine;
mod safetensors;

#[cfg(feature = "pocket")]
pub use engine::Pocket;
pub use safetensors::{Tensor, read_tensors};

use std::path::{Path, PathBuf};

use serde_json::Value;

use emberwick_core::files;

use crate::engine::{Gender, Voice};
use crate::normalize::Lang;

/// Engine name in voice ids (`pocket:de-DE:george`).
pub const ENGINE: &str = "pocket";
/// The voice spoken when the user chose none, in every language.
pub const DEFAULT_VOICE: &str = "george";

/// Folder of the shared decoder, relative to the models folder (the package table in
/// `emberwick-models` uses the same paths).
pub const MIMI_DIR: &str = "tts/pocket-mimi";
pub const MIMI_FILE: &str = "mimi_decoder.onnx";
pub const FLOW_FILE: &str = "flow_lm_int8.onnx";
pub const TOKENIZER_FILE: &str = "tokenizer.json";
pub const CONFIG_FILE: &str = "config.json";

/// Folder of a language's package, relative to the models folder.
pub fn lang_dir(lang: Lang) -> &'static str {
    match lang {
        Lang::De => "tts/pocket-de",
        Lang::En => "tts/pocket-en",
    }
}

fn join(models_dir: &Path, rel: &str) -> PathBuf {
    models_dir.join(rel.replace('/', "\\"))
}

/// One voice of a language package.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceInfo {
    /// File name without extension (`caro_davy`).
    pub id: String,
    /// Shown name (`Caro Davy`).
    pub name: String,
    pub gender: Gender,
}

/// The settings of one language model, from its `config.json` (written by the export).
#[derive(Clone, Debug, PartialEq)]
pub struct ModelConfig {
    pub lang: Lang,
    pub sample_rate: u32,
    pub frame_rate: f32,
    pub latent_dim: usize,
    pub num_layers: usize,
    pub num_heads: usize,
    pub head_dim: usize,
    pub mimi_steps_per_latent: i64,
    /// Name and shape of each streaming state of the decoder.
    pub mimi_states: Vec<(String, Vec<usize>)>,
    pub temperature: f32,
    pub eos_threshold: f32,
    pub min_frames_before_eos: usize,
    pub max_tokens_per_chunk: usize,
    pub tokens_per_second_estimate: f32,
    pub gen_seconds_padding: f32,
    pub remove_semicolons: bool,
    pub append_terminal_punctuation: bool,
    pub capitalize_first_letter: bool,
    pub pad_with_spaces_for_short_inputs: bool,
    pub replace_characters: Vec<(String, String)>,
    pub fade_in_samples: usize,
    pub voices: Vec<VoiceInfo>,
}

fn field<'a>(v: &'a Value, key: &str) -> Result<&'a Value, String> {
    v.get(key).ok_or_else(|| format!("{CONFIG_FILE}: „{key}“ fehlt"))
}

fn num(v: &Value, key: &str) -> Result<f64, String> {
    field(v, key)?
        .as_f64()
        .ok_or_else(|| format!("{CONFIG_FILE}: „{key}“ ist keine Zahl"))
}

fn flag(v: &Value, key: &str) -> Result<bool, String> {
    field(v, key)?
        .as_bool()
        .ok_or_else(|| format!("{CONFIG_FILE}: „{key}“ ist kein Wahrheitswert"))
}

impl ModelConfig {
    pub fn parse(text: &str) -> Result<Self, String> {
        let v: Value = serde_json::from_str(text).map_err(|e| format!("{CONFIG_FILE}: {e}"))?;
        if num(&v, "format")? as i64 != 1 {
            return Err(format!("{CONFIG_FILE}: unbekanntes Format"));
        }
        let lang = field(&v, "language")?
            .as_str()
            .and_then(Lang::from_code)
            .ok_or_else(|| format!("{CONFIG_FILE}: unbekannte Sprache"))?;
        let mimi_states = field(&v, "mimi_states")?
            .as_array()
            .ok_or_else(|| format!("{CONFIG_FILE}: „mimi_states“ ist keine Liste"))?
            .iter()
            .map(|s| {
                let name = s.get("name").and_then(Value::as_str);
                let shape: Option<Vec<usize>> = s.get("shape").and_then(Value::as_array).map(|a| {
                    a.iter()
                        .filter_map(Value::as_u64)
                        .map(|d| d as usize)
                        .collect()
                });
                match (name, shape) {
                    (Some(n), Some(sh)) if !sh.is_empty() => Ok((n.to_string(), sh)),
                    _ => Err(format!("{CONFIG_FILE}: ungültiger Decoder-Zustand")),
                }
            })
            .collect::<Result<Vec<_>, _>>()?;
        let replace_characters = field(&v, "replace_characters")?
            .as_object()
            .map(|m| {
                m.iter()
                    .filter_map(|(k, r)| r.as_str().map(|r| (k.clone(), r.to_string())))
                    .collect()
            })
            .unwrap_or_default();
        let voices = field(&v, "voices")?
            .as_array()
            .ok_or_else(|| format!("{CONFIG_FILE}: „voices“ ist keine Liste"))?
            .iter()
            .filter_map(|x| {
                let id = x.get("id")?.as_str()?;
                // Ids become file names: only plain names.
                if id.is_empty() || !id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                    return None;
                }
                let name = x.get("name").and_then(Value::as_str).unwrap_or(id);
                let gender = match x.get("gender").and_then(Value::as_str) {
                    Some("female") => Gender::Female,
                    Some("male") => Gender::Male,
                    _ => Gender::Unknown,
                };
                Some(VoiceInfo {
                    id: id.to_string(),
                    name: name.to_string(),
                    gender,
                })
            })
            .collect();
        let size = |key: &str| num(&v, key).map(|n| n as usize);
        Ok(Self {
            lang,
            sample_rate: num(&v, "sample_rate")? as u32,
            frame_rate: num(&v, "frame_rate")? as f32,
            latent_dim: size("latent_dim")?,
            num_layers: size("num_layers")?,
            num_heads: size("num_heads")?,
            head_dim: size("head_dim")?,
            mimi_steps_per_latent: num(&v, "mimi_steps_per_latent")? as i64,
            mimi_states,
            temperature: num(&v, "temperature")? as f32,
            eos_threshold: num(&v, "eos_threshold")? as f32,
            min_frames_before_eos: size("min_frames_before_eos")?,
            max_tokens_per_chunk: size("max_tokens_per_chunk")?.max(8),
            tokens_per_second_estimate: num(&v, "tokens_per_second_estimate")? as f32,
            gen_seconds_padding: num(&v, "gen_seconds_padding")? as f32,
            remove_semicolons: flag(&v, "remove_semicolons")?,
            append_terminal_punctuation: flag(&v, "append_terminal_punctuation")?,
            capitalize_first_letter: flag(&v, "capitalize_first_letter")?,
            pad_with_spaces_for_short_inputs: flag(&v, "pad_with_spaces_for_short_inputs")?,
            replace_characters,
            fade_in_samples: size("fade_in_samples")?,
            voices,
        })
    }

    pub fn load(models_dir: &Path, lang: Lang) -> Result<Self, String> {
        let path = join(models_dir, lang_dir(lang)).join(CONFIG_FILE);
        let bytes = files::read(&path).map_err(|e| format!("{}: {e}", path.display()))?;
        let cfg = Self::parse(&String::from_utf8_lossy(&bytes))?;
        if cfg.lang != lang {
            return Err(format!("{}: falsche Sprache", path.display()));
        }
        Ok(cfg)
    }
}

/// Whether the files a language needs are there (sizes and hashes are the package
/// table's business).
pub fn installed(models_dir: &Path, lang: Lang) -> bool {
    let dir = join(models_dir, lang_dir(lang));
    files::is_file(join(models_dir, MIMI_DIR).join(MIMI_FILE))
        && [FLOW_FILE, TOKENIZER_FILE, CONFIG_FILE]
            .iter()
            .all(|f| files::is_file(dir.join(f)))
}

/// The voice file of `voice` in a language package.
pub fn voice_file(models_dir: &Path, lang: Lang, voice: &str) -> PathBuf {
    join(models_dir, lang_dir(lang))
        .join("voices")
        .join(format!("{voice}.safetensors"))
}

/// Installed voices of all languages, the default voice first in each.
pub fn voices(models_dir: &Path) -> Vec<Voice> {
    let mut out = Vec::new();
    for lang in Lang::ALL {
        if !installed(models_dir, lang) {
            continue;
        }
        let Ok(cfg) = ModelConfig::load(models_dir, lang) else {
            continue;
        };
        let mut list: Vec<&VoiceInfo> = cfg
            .voices
            .iter()
            .filter(|v| files::is_file(voice_file(models_dir, lang, &v.id)))
            .collect();
        list.sort_by_key(|v| v.id != DEFAULT_VOICE);
        out.extend(list.into_iter().map(|v| voice(lang, v)));
    }
    out
}

fn voice(lang: Lang, v: &VoiceInfo) -> Voice {
    Voice {
        id: voice_id(lang, &v.id),
        engine: ENGINE,
        language: lang.locale().to_string(),
        name: v.name.clone(),
        gender: v.gender,
    }
}

pub fn voice_id(lang: Lang, voice: &str) -> String {
    format!("{ENGINE}:{}:{voice}", lang.locale())
}

/// Language and voice file name of a Pocket voice id.
pub fn parse_voice_id(id: &str) -> Option<(Lang, &str)> {
    let mut parts = id.splitn(3, ':');
    let engine = parts.next()?;
    let lang = Lang::from_code(parts.next()?)?;
    let name = parts.next()?;
    (engine.eq_ignore_ascii_case(ENGINE) && !name.is_empty()).then_some((lang, name))
}

/// English words in German text, respelled so the German model says them closer to
/// English (`data/pocket-respell-de.txt`).
const RESPELL_DE: &str = include_str!("../../data/pocket-respell-de.txt");

fn respell_table(lang: Lang) -> Vec<(&'static str, &'static str)> {
    let text = match lang {
        Lang::De => RESPELL_DE,
        Lang::En => return Vec::new(),
    };
    text.lines()
        .map(str::trim)
        .filter(|l| !l.is_empty() && !l.starts_with('#'))
        .filter_map(|l| l.split_once('='))
        .map(|(w, r)| (w.trim(), r.trim()))
        .filter(|(w, r)| !w.is_empty() && !r.is_empty())
        .collect()
}

fn lower_first(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_lowercase().chain(c).collect())
        .unwrap_or_default()
}

/// Applies the respelling table of `lang` to whole words.
pub fn respell(text: &str, lang: Lang) -> String {
    let table = respell_table(lang);
    if table.is_empty() {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        let w = std::mem::take(word);
        let hit = table.iter().find_map(|(from, to)| {
            if w == *from {
                Some(to.to_string())
            } else if w == lower_first(from) {
                Some(lower_first(to))
            } else {
                None
            }
        });
        out.push_str(hit.as_deref().unwrap_or(&w));
    };
    for c in text.chars() {
        if c.is_alphanumeric() {
            word.push(c);
        } else {
            flush(&mut word, &mut out);
            out.push(c);
        }
    }
    flush(&mut word, &mut out);
    out
}

const TERMINAL: &[char] = &['.', '!', '?', '…'];
const WEAK: &[char] = &[',', ';', ':', '-', '–', '—'];
const CLOSERS: &[char] = &['"', '\'', '”', '’', ')', ']', '»'];

/// The text as the model was trained to see it (Kyutai's `prepare_text_prompt`), and how
/// many frames to keep after the end signal (short texts need a few more).
pub fn prepare(cfg: &ModelConfig, text: &str) -> Option<(String, usize)> {
    let mut t = text.trim().to_string();
    if !cfg.replace_characters.is_empty() {
        for (from, to) in &cfg.replace_characters {
            t = t.replace(from.as_str(), to);
        }
        t = t.split_whitespace().collect::<Vec<_>>().join(" ");
        // "Fertig. , weiter": a sentence end followed by a weak mark loses the mark.
        let chars: Vec<char> = t.chars().collect();
        let mut out = String::with_capacity(t.len());
        let mut i = 0;
        while i < chars.len() {
            out.push(chars[i]);
            if matches!(chars[i], '.' | '!' | '?' | '…') {
                let mut j = i + 1;
                while j < chars.len() && chars[j].is_whitespace() {
                    j += 1;
                }
                if j < chars.len() && matches!(chars[j], ',' | ';' | ':') {
                    i = j + 1;
                    continue;
                }
            }
            i += 1;
        }
        t = out;
    }
    t = t.replace(['\n', '\r'], " ").replace("  ", " ");
    if t.trim().is_empty() {
        return None;
    }
    if cfg.remove_semicolons {
        t = t.replace(';', ",");
    }
    let frames_after_eos = if t.split_whitespace().count() <= 4 { 3 } else { 1 };
    if cfg.capitalize_first_letter
        && let Some(first) = t.chars().next()
        && !first.is_uppercase()
    {
        let rest = &t[first.len_utf8()..];
        t = first.to_uppercase().chain(rest.chars()).collect();
    }
    if cfg.append_terminal_punctuation {
        let core = t.trim_end_matches(|c: char| CLOSERS.contains(&c) || c == ' ');
        let closers = t[core.len()..].trim().to_string();
        if let Some(last) = core.chars().last()
            && !TERMINAL.contains(&last)
        {
            t = if WEAK.contains(&last) {
                format!(
                    "{}.{closers}",
                    core.trim_end_matches(|c: char| WEAK.contains(&c) || c == ' ')
                )
            } else {
                format!("{t}.")
            };
        }
    }
    if cfg.pad_with_spaces_for_short_inputs && t.split_whitespace().count() < 5 {
        t = format!("        {t}");
    }
    Some((t, frames_after_eos))
}

/// Splits a sentence that is too long for one pass of the model: at commas and similar
/// marks first, at word boundaries if a part is still too long; `count` gives a part's
/// length in tokens.
pub fn split_long(text: &str, max_tokens: usize, count: &dyn Fn(&str) -> usize) -> Vec<String> {
    if count(text) <= max_tokens {
        return vec![text.to_string()];
    }
    let mut parts: Vec<String> = Vec::new();
    let mut cur = String::new();
    for c in text.chars() {
        cur.push(c);
        if matches!(c, ',' | ';' | ':' | '.' | '!' | '?') {
            parts.push(std::mem::take(&mut cur));
        }
    }
    if !cur.trim().is_empty() {
        parts.push(cur);
    }
    // Parts still too long are cut between words.
    let mut pieces: Vec<String> = Vec::new();
    for p in parts {
        if count(&p) <= max_tokens {
            pieces.push(p);
            continue;
        }
        let mut words = String::new();
        for w in p.split_inclusive(' ') {
            if !words.is_empty() && count(&format!("{words}{w}")) > max_tokens {
                pieces.push(std::mem::take(&mut words));
            }
            words.push_str(w);
        }
        if !words.trim().is_empty() {
            pieces.push(words);
        }
    }
    // Greedily join neighbours again while they fit.
    let mut out: Vec<String> = Vec::new();
    for p in pieces {
        let p = p.trim();
        if p.is_empty() {
            continue;
        }
        match out.last_mut() {
            Some(last) if count(&format!("{last} {p}")) <= max_tokens => {
                last.push(' ');
                last.push_str(p);
            }
            _ => out.push(p.to_string()),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    pub(crate) fn config_json(lang: &str) -> String {
        format!(
            r#"{{"format": 1, "language": "{lang}", "sample_rate": 24000, "frame_rate": 12.5,
            "samples_per_frame": 1920, "mimi_steps_per_latent": 16, "latent_dim": 32,
            "num_layers": 6, "num_heads": 16, "head_dim": 64, "mimi_window": 250,
            "mimi_states": [{{"name": "upsample_partial", "shape": [1, 512, 16]}}],
            "temperature": 0.3, "eos_threshold": -4.0, "min_frames_before_eos": 6,
            "max_tokens_per_chunk": 50, "tokens_per_second_estimate": 3.0, "gen_seconds_padding": 2.0,
            "remove_semicolons": true, "append_terminal_punctuation": true,
            "capitalize_first_letter": true, "pad_with_spaces_for_short_inputs": false,
            "replace_characters": {{"„": "", "“": "", "–": ","}}, "fade_in_samples": 120,
            "voices": [{{"id": "george", "name": "George", "gender": "male"}},
                       {{"id": "vera", "name": "Vera", "gender": "female"}},
                       {{"id": "../x", "name": "Böse"}}]}}"#
        )
    }

    #[test]
    fn config_reads_the_export() {
        let c = ModelConfig::parse(&config_json("de")).unwrap();
        assert_eq!(c.lang, Lang::De);
        assert_eq!((c.num_layers, c.num_heads, c.head_dim), (6, 16, 64));
        assert_eq!(c.mimi_states, [("upsample_partial".to_string(), vec![1, 512, 16])]);
        assert_eq!(c.voices.len(), 2, "path-like ids are dropped");
        assert_eq!(c.voices[1].gender, Gender::Female);
        assert!(ModelConfig::parse("{}").is_err());
        assert!(ModelConfig::parse(&config_json("fr")).is_err());
    }

    #[test]
    fn text_is_prepared_like_kyutai_does() {
        let c = ModelConfig::parse(&config_json("de")).unwrap();
        assert_eq!(prepare(&c, "hallo welt").unwrap(), ("Hallo welt.".into(), 3));
        assert_eq!(
            prepare(&c, "Er sagte „ja“ – und ging; dann kam sie zurück,").unwrap(),
            ("Er sagte ja , und ging, dann kam sie zurück.".into(), 1)
        );
        assert_eq!(prepare(&c, "Wirklich? ").unwrap().0, "Wirklich?");
        assert_eq!(prepare(&c, "  \n ").map(|p| p.0), None);
    }

    #[test]
    fn long_sentences_are_split_at_commas_then_words() {
        let words = |s: &str| s.split_whitespace().count();
        let s = "eins zwei drei, vier fünf sechs, sieben acht neun zehn elf zwölf";
        assert_eq!(split_long(s, 20, &words), [s]);
        assert_eq!(
            split_long(s, 6, &words),
            ["eins zwei drei, vier fünf sechs,", "sieben acht neun zehn elf zwölf"]
        );
        assert_eq!(
            split_long(s, 3, &words),
            ["eins zwei drei,", "vier fünf sechs,", "sieben acht neun", "zehn elf zwölf"]
        );
    }

    #[test]
    fn english_words_in_german_are_respelled() {
        assert_eq!(
            respell("Copilot lädt das Update-Paket, zwei Updates.", Lang::De),
            "Co-Pilot lädt das Apdeit-Paket, zwei Apdeits."
        );
        assert_eq!(respell("Kein update nötig, Updater bleibt.", Lang::De), "Kein apdeit nötig, Updater bleibt.");
        assert_eq!(respell("Copilot gets an update.", Lang::En), "Copilot gets an update.");
        for (word, spelling) in respell_table(Lang::De) {
            assert!(!word.contains(' ') && !spelling.is_empty(), "{word}");
        }
    }

    #[test]
    fn voice_ids_round_trip() {
        let id = voice_id(Lang::En, "caro_davy");
        assert_eq!(id, "pocket:en-US:caro_davy");
        assert_eq!(parse_voice_id(&id), Some((Lang::En, "caro_davy")));
        assert_eq!(parse_voice_id("onecore:de-DE:Katja"), None);
        assert_eq!(parse_voice_id("pocket:de-DE:"), None);
    }

    #[test]
    fn voices_come_from_installed_packages() {
        let tmp = files::TestDir::new("pocket-voices");
        let dir = tmp.join("models");
        assert!(voices(&dir).is_empty());
        let de = join(&dir, lang_dir(Lang::De));
        files::create_dirs(de.join("voices")).unwrap();
        files::create_dirs(join(&dir, MIMI_DIR)).unwrap();
        files::write(join(&dir, MIMI_DIR).join(MIMI_FILE), b"x").unwrap();
        for f in [FLOW_FILE, TOKENIZER_FILE] {
            files::write(de.join(f), b"x").unwrap();
        }
        files::write(de.join(CONFIG_FILE), config_json("de")).unwrap();
        files::write(voice_file(&dir, Lang::De, "vera"), b"x").unwrap();
        let names = |d: &Path| voices(d).into_iter().map(|v| v.id).collect::<Vec<_>>();
        assert_eq!(names(&dir), ["pocket:de-DE:vera"]);
        files::write(voice_file(&dir, Lang::De, "george"), b"x").unwrap();
        assert_eq!(names(&dir), ["pocket:de-DE:george", "pocket:de-DE:vera"]);
        assert!(installed(&dir, Lang::De));
        assert!(!installed(&dir, Lang::En));
    }
}
