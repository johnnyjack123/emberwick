//! `/api/v1/models` catalogue.
//!
//! The response is about 1 MB of JSON for ~500 models. It is deserialized
//! straight from the socket into typed structs, so the raw body and unknown
//! fields (descriptions, benchmarks) are never held in memory.

use std::io::Read;

use serde::Deserialize;

#[derive(Debug, Clone, Default, Deserialize)]
pub struct Architecture {
    #[serde(default)]
    pub modality: Option<String>,
    #[serde(default)]
    pub input_modalities: Vec<String>,
    #[serde(default)]
    pub output_modalities: Vec<String>,
}

/// Prices are decimal strings in USD per token (or per image/request).
/// `-1` marks variable pricing (router pseudo-models).
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Pricing {
    #[serde(default)]
    pub prompt: Option<String>,
    #[serde(default)]
    pub completion: Option<String>,
    #[serde(default)]
    pub image: Option<String>,
    #[serde(default)]
    pub request: Option<String>,
    #[serde(default)]
    pub input_cache_read: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct AliasTarget {
    pub slug: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct TopProvider {
    #[serde(default)]
    pub context_length: Option<u64>,
    #[serde(default)]
    pub max_completion_tokens: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ReasoningInfo {
    #[serde(default)]
    pub mandatory: Option<bool>,
    #[serde(default)]
    pub default_enabled: Option<bool>,
    #[serde(default)]
    pub supported_efforts: Vec<String>,
    #[serde(default)]
    pub default_effort: Option<String>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Model {
    pub id: String,
    #[serde(default)]
    pub name: String,
    #[serde(default)]
    pub context_length: Option<u64>,
    #[serde(default)]
    pub architecture: Architecture,
    #[serde(default)]
    pub pricing: Pricing,
    /// Set for `~vendor/...-latest` aliases.
    #[serde(default)]
    pub alias_target: Option<AliasTarget>,
    #[serde(default)]
    pub top_provider: Option<TopProvider>,
    #[serde(default)]
    pub supported_parameters: Vec<String>,
    #[serde(default)]
    pub reasoning: Option<ReasoningInfo>,
    #[serde(default)]
    pub expiration_date: Option<String>,
}

impl Model {
    pub fn accepts_images(&self) -> bool {
        self.architecture.input_modalities.iter().any(|m| m == "image")
    }

    pub fn outputs_text(&self) -> bool {
        self.architecture.output_modalities.iter().any(|m| m == "text")
    }

    pub fn supports_param(&self, p: &str) -> bool {
        self.supported_parameters.iter().any(|x| x == p)
    }

    /// USD per million prompt tokens.
    pub fn prompt_per_mtok(&self) -> Option<f64> {
        per_mtok(self.pricing.prompt.as_deref())
    }

    /// USD per million completion tokens.
    pub fn completion_per_mtok(&self) -> Option<f64> {
        per_mtok(self.pricing.completion.as_deref())
    }

    /// Estimated cost of one request, for showing a price hint before sending.
    pub fn estimate_cost(&self, prompt_tokens: u64, completion_tokens: u64) -> Option<f64> {
        let p = parse_price(self.pricing.prompt.as_deref())?;
        let c = parse_price(self.pricing.completion.as_deref())?;
        Some(p * prompt_tokens as f64 + c * completion_tokens as f64)
    }
}

fn parse_price(s: Option<&str>) -> Option<f64> {
    let v: f64 = s?.trim().parse().ok()?;
    (v >= 0.0).then_some(v)
}

fn per_mtok(s: Option<&str>) -> Option<f64> {
    parse_price(s).map(|v| v * 1_000_000.0)
}

#[derive(Deserialize)]
struct ModelList {
    data: Vec<Model>,
}

pub fn parse_models(reader: impl Read) -> serde_json::Result<Vec<Model>> {
    // BufReader matters: serde_json's reader path pulls single bytes.
    let r = std::io::BufReader::with_capacity(16 * 1024, reader);
    Ok(serde_json::from_reader::<_, ModelList>(r)?.data)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Trimmed copy of two live entries (2026-12-21), including fields the
    // parser has to skip.
    const SAMPLE: &str = r#"{"data":[
      {"id":"~deepseek/deepseek-flash-latest","canonical_slug":"~deepseek/deepseek-flash-latest",
       "alias_target":{"slug":"deepseek/deepseek-v4.1-flash-1214","name":"DeepSeek: DeepSeek V4.1 Flash 1214"},
       "name":"DeepSeek: DeepSeek Flash Latest","created":1789399150,"description":"redirects",
       "context_length":1048576,
       "architecture":{"modality":"text+image->text","input_modalities":["text","image"],"output_modalities":["text"],"tokenizer":"Router","instruct_type":null},
       "pricing":{"prompt":"0.000000034","completion":"0.0000006","input_cache_read":"0.0000000165"},
       "top_provider":{"context_length":1048576,"max_completion_tokens":943718,"is_moderated":false},
       "supported_parameters":["reasoning","temperature"],
       "benchmarks":{"artificial_analysis":{"cyber_index":41}},
       "reasoning":{"mandatory":false,"default_enabled":true,"supported_efforts":["max","high","low","none"],"default_effort":"high"}},
      {"id":"deepseek/deepseek-v4-pro","name":"DeepSeek: DeepSeek V4 Pro 0423","context_length":1048576,
       "architecture":{"modality":"text->text","input_modalities":["text"],"output_modalities":["text"]},
       "pricing":{"prompt":"0.00000079613","completion":"0.0000015652"},
       "supported_parameters":["temperature"],"links":{"details":"/x"}},
      {"id":"openrouter/auto","name":"Auto","pricing":{"prompt":"-1","completion":"-1"},
       "architecture":{"input_modalities":["text","image"],"output_modalities":["text"]}}
    ],"total_count":3,"links":{"next":null}}"#;

    #[test]
    fn parses_live_shape() {
        let m = parse_models(SAMPLE.as_bytes()).unwrap();
        assert_eq!(m.len(), 3);
        assert!(m[0].accepts_images());
        assert_eq!(m[0].alias_target.as_ref().unwrap().slug, "deepseek/deepseek-v4.1-flash-1214");
        assert!((m[0].prompt_per_mtok().unwrap() - 0.034).abs() < 1e-9);
        assert!((m[0].completion_per_mtok().unwrap() - 0.6).abs() < 1e-9);
        assert_eq!(m[0].reasoning.as_ref().unwrap().default_effort.as_deref(), Some("high"));
        assert!(!m[1].accepts_images());
        assert!(m[1].supports_param("temperature"));
        assert_eq!(m[2].prompt_per_mtok(), None, "variable price must not show as $0");
    }

    #[test]
    fn estimate() {
        let m = parse_models(SAMPLE.as_bytes()).unwrap();
        let c = m[0].estimate_cost(1_000_000, 1_000_000).unwrap();
        assert!((c - 0.634).abs() < 1e-9);
    }
}
