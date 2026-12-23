//! `/api/v1/models` catalogue and its on-disk cache.
//!
//! The response is about 1 MB of JSON for ~500 models. It is deserialized
//! straight from the socket into typed structs, so the raw body and unknown
//! fields (descriptions, benchmarks) are never held in memory. The cache
//! stores only those typed fields, so short-lived workers answer "does this
//! model take images?" from a small local file instead of the network.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::client::Client;
use crate::error::Result;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct AliasTarget {
    pub slug: String,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TopProvider {
    #[serde(default)]
    pub context_length: Option<u64>,
    #[serde(default)]
    pub max_completion_tokens: Option<u64>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Model {
    pub id: String,
    /// Anthropic's list calls it `display_name`.
    #[serde(default, alias = "display_name")]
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

/// Shape of both the API response and the cache file; the cache adds
/// `fetched_at` (Unix seconds).
#[derive(Serialize, Deserialize)]
struct ModelList {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    fetched_at: Option<u64>,
    data: Vec<Model>,
}

fn read_list(reader: impl Read) -> serde_json::Result<ModelList> {
    // BufReader matters: serde_json's reader path pulls single bytes.
    serde_json::from_reader(std::io::BufReader::with_capacity(16 * 1024, reader))
}

pub fn parse_models(reader: impl Read) -> serde_json::Result<Vec<Model>> {
    Ok(read_list(reader)?.data)
}

/// The models list, from the cache or freshly fetched.
#[derive(Debug, Clone)]
pub struct ModelCatalog {
    models: Vec<Model>,
    fetched_at: SystemTime,
}

impl ModelCatalog {
    pub const CACHE_FILE: &str = "openrouter-models.json";
    /// Models and their capabilities change rarely; a day keeps the
    /// network out of nearly every worker start.
    pub const MAX_AGE: Duration = Duration::from_secs(24 * 60 * 60);

    pub fn new(models: Vec<Model>, fetched_at: SystemTime) -> Self {
        ModelCatalog { models, fetched_at }
    }

    /// The cached list of any age, without touching the network. `None` if
    /// there is no readable cache in `dir`.
    pub fn cached(dir: &Path) -> Option<Self> {
        let file = std::fs::File::open(cache_path(dir)).ok()?;
        let list = read_list(file).ok()?;
        let fetched_at = UNIX_EPOCH + Duration::from_secs(list.fetched_at?);
        Some(ModelCatalog { models: list.data, fetched_at })
    }

    /// The cache in `dir` if it is younger than `max_age`, otherwise a fresh
    /// list, which then replaces the cache. Offline, a stale cache is still
    /// better than nothing and is returned instead of the error.
    pub fn load(client: &Client, dir: &Path, max_age: Duration) -> Result<Self> {
        match Self::cached(dir) {
            Some(c) if c.age() < max_age => Ok(c),
            stale => Self::refresh(client, dir).or_else(|e| stale.ok_or(e)),
        }
    }

    /// Fetches the list (public endpoint, no key needed) and stores it in
    /// `dir`.
    pub fn refresh(client: &Client, dir: &Path) -> Result<Self> {
        let catalog = ModelCatalog { models: client.list_models()?, fetched_at: SystemTime::now() };
        // The fetched list is valid even if it cannot be cached (read-only
        // or full disk); the next start simply fetches again.
        let _ = catalog.store(dir);
        Ok(catalog)
    }

    /// Writes the cache atomically, so a concurrent reader never sees half a
    /// file.
    pub fn store(&self, dir: &Path) -> Result<()> {
        std::fs::create_dir_all(dir)?;
        let fetched_at = self.fetched_at.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
        let list = ModelList { fetched_at: Some(fetched_at), data: self.models.clone() };
        let tmp = dir.join(format!("{}.tmp", Self::CACHE_FILE));
        std::fs::write(&tmp, serde_json::to_vec(&list)?)?;
        std::fs::rename(&tmp, cache_path(dir))?;
        Ok(())
    }

    pub fn models(&self) -> &[Model] {
        &self.models
    }

    pub fn fetched_at(&self) -> SystemTime {
        self.fetched_at
    }

    pub fn age(&self) -> Duration {
        SystemTime::now().duration_since(self.fetched_at).unwrap_or_default()
    }

    /// Looks up `id`; a routing suffix such as `:nitro` that is not listed as
    /// a model of its own falls back to the base model.
    pub fn get(&self, id: &str) -> Option<&Model> {
        let find = |id: &str| self.models.iter().find(|m| m.id == id);
        find(id).or_else(|| id.split_once(':').and_then(|(base, _)| find(base)))
    }

    /// Whether `id` takes images; `None` for an unknown model.
    pub fn accepts_images(&self, id: &str) -> Option<bool> {
        self.get(id).map(Model::accepts_images)
    }
}

fn cache_path(dir: &Path) -> PathBuf {
    dir.join(ModelCatalog::CACHE_FILE)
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

    fn temp_dir(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pilotlight-net-test-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn offline() -> Client {
        // Port 9 (discard) is closed on any normal machine: connecting fails
        // immediately.
        Client::new(crate::client::ClientConfig { base_url: "http://127.0.0.1:9/api/v1".into(), ..Default::default() })
    }

    #[test]
    fn cache_roundtrip_and_lookup() {
        let dir = temp_dir("roundtrip");
        let models = parse_models(SAMPLE.as_bytes()).unwrap();
        ModelCatalog::new(models, SystemTime::now()).store(&dir).unwrap();
        let c = ModelCatalog::cached(&dir).unwrap();
        assert!(c.age() < Duration::from_secs(60));
        assert_eq!(c.accepts_images("~deepseek/deepseek-flash-latest"), Some(true));
        assert_eq!(c.accepts_images("deepseek/deepseek-v4-pro"), Some(false));
        assert_eq!(c.accepts_images("deepseek/deepseek-v4-pro:nitro"), Some(false), "routing suffix");
        assert_eq!(c.accepts_images("unknown/model"), None);
        assert_eq!(c.get("deepseek/deepseek-v4-pro").unwrap().prompt_per_mtok().map(|p| (p * 1e5).round()), Some(79613.0));
        let size = std::fs::metadata(dir.join(ModelCatalog::CACHE_FILE)).unwrap().len();
        assert!(size < 4096, "cache keeps typed fields only ({size} bytes)");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn fresh_cache_needs_no_network_and_stale_cache_beats_offline() {
        let dir = temp_dir("offline");
        let models = parse_models(SAMPLE.as_bytes()).unwrap();
        let old = SystemTime::now() - Duration::from_secs(3 * 24 * 3600);
        ModelCatalog::new(models, old).store(&dir).unwrap();
        let c = ModelCatalog::load(&offline(), &dir, Duration::from_secs(7 * 24 * 3600)).unwrap();
        assert_eq!(c.models().len(), 3);
        let stale = ModelCatalog::load(&offline(), &dir, ModelCatalog::MAX_AGE).unwrap();
        assert!(stale.age() > ModelCatalog::MAX_AGE, "stale list instead of an error");
        let _ = std::fs::remove_dir_all(&dir);
        assert!(ModelCatalog::load(&offline(), &dir, ModelCatalog::MAX_AGE).is_err(), "no cache, no network");
    }

    #[test]
    fn missing_cache_is_fetched_and_stored() {
        let dir = temp_dir("fetch");
        let (base, rx) = crate::mock::mock(|s| {
            use std::io::Write;
            let _ = write!(s, "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{SAMPLE}", SAMPLE.len());
        });
        let client = Client::new(crate::client::ClientConfig { base_url: base, ..Default::default() });
        let c = ModelCatalog::load(&client, &dir, ModelCatalog::MAX_AGE).unwrap();
        assert_eq!(c.models().len(), 3);
        let req = rx.recv().unwrap();
        assert!(req.starts_with("GET /api/v1/models "));
        assert!(!req.to_ascii_lowercase().contains("authorization"), "the models list needs no key");
        assert_eq!(ModelCatalog::cached(&dir).unwrap().models().len(), 3);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn estimate() {
        let m = parse_models(SAMPLE.as_bytes()).unwrap();
        let c = m[0].estimate_cost(1_000_000, 1_000_000).unwrap();
        assert!((c - 0.634).abs() < 1e-9);
    }
}
