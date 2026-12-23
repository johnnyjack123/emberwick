//! OpenRouter's model list for the model pickers, from pilotlight-net's 24 h cache.

use std::path::PathBuf;

use pilotlight_net::{Client, Model, ModelCatalog};

use crate::settings::form::ModelInfo;

/// Where the catalog cache lives; workers read the same file.
pub fn cache_dir() -> PathBuf {
    pilotlight_core::paths::data_dir()
}

/// Loads the list (cache if fresh, else network). Blocking: call off the UI thread.
pub fn load(force_refresh: bool) -> Result<ModelCatalog, String> {
    let client = Client::openrouter();
    let dir = cache_dir();
    let result = if force_refresh {
        ModelCatalog::refresh(&client, &dir)
    } else {
        ModelCatalog::load(&client, &dir, ModelCatalog::MAX_AGE)
    };
    result.map_err(|e| e.to_string())
}

#[derive(Default)]
pub struct Catalog {
    pub list: Option<ModelCatalog>,
}

impl ModelInfo for Catalog {
    fn accepts_images(&self, id: &str) -> Option<bool> {
        self.list.as_ref()?.accepts_images(id.trim())
    }
    fn is_loaded(&self) -> bool {
        self.list.is_some()
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub name: String,
    pub image: bool,
    pub price: String,
}

impl Catalog {
    /// Text models matching every word of `query` in id or name; image models only
    /// for the vision picker. Sorted by name.
    pub fn filter(&self, query: &str, vision: bool) -> Vec<Entry> {
        let Some(list) = &self.list else {
            return Vec::new();
        };
        let words: Vec<String> = query.split_whitespace().map(str::to_lowercase).collect();
        let mut out: Vec<Entry> = list
            .models()
            .iter()
            .filter(|m| m.outputs_text() && (!vision || m.accepts_images()))
            .filter(|m| {
                let hay = format!("{} {}", m.id, m.name).to_lowercase();
                words.iter().all(|w| hay.contains(w))
            })
            .map(entry)
            .collect();
        out.sort_by_key(|e| e.name.to_lowercase());
        out
    }

    pub fn status(&self) -> String {
        match &self.list {
            None => String::new(),
            Some(list) => {
                let fetched = list
                    .fetched_at()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as i64)
                    .unwrap_or(0);
                pilotlight_core::tr!(
                    "{n} Modelle · Stand {date}",
                    "{n} models · as of {date}",
                    n = list.models().len(),
                    date = pilotlight_core::time::LocalTime::from_unix_ms(fetched).display()
                )
            }
        }
    }
}

fn entry(m: &Model) -> Entry {
    Entry {
        id: m.id.clone(),
        name: if m.name.is_empty() {
            m.id.clone()
        } else {
            m.name.clone()
        },
        image: m.accepts_images(),
        price: price(m),
    }
}

fn price(m: &Model) -> String {
    match (m.prompt_per_mtok(), m.completion_per_mtok()) {
        (Some(p), Some(c)) if p == 0.0 && c == 0.0 => {
            pilotlight_core::tr!("kostenlos", "free").into()
        }
        (Some(p), Some(c)) => pilotlight_core::tr!(
            "{p} / {c} $ je Mio. Tokens",
            "${p} / ${c} per million tokens",
            p = num(p),
            c = num(c)
        ),
        _ => String::new(),
    }
}

/// Decimal separator of the UI language.
fn num(v: f64) -> String {
    let text = if v >= 10.0 {
        format!("{v:.1}")
    } else if v >= 0.1 {
        format!("{v:.2}")
    } else {
        format!("{v:.3}")
    };
    pilotlight_core::i18n::decimal(&text)
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE: &str = r#"{"data":[
      {"id":"deepseek/deepseek-v4.1-flash","name":"DeepSeek: V4.1 Flash",
       "architecture":{"input_modalities":["text","image"],"output_modalities":["text"]},
       "pricing":{"prompt":"0.000000034","completion":"0.0000006"}},
      {"id":"deepseek/deepseek-v4-pro","name":"DeepSeek: V4 Pro",
       "architecture":{"input_modalities":["text"],"output_modalities":["text"]},
       "pricing":{"prompt":"0.0000008","completion":"0.0000016"}},
      {"id":"x/free","name":"Gratis","architecture":{"input_modalities":["text"],"output_modalities":["text"]},
       "pricing":{"prompt":"0","completion":"0"}},
      {"id":"x/image-gen","name":"Bilder","architecture":{"input_modalities":["text"],"output_modalities":["image"]}}
    ]}"#;

    fn catalog() -> Catalog {
        let models = pilotlight_net::models::parse_models(SAMPLE.as_bytes()).unwrap();
        Catalog {
            list: Some(ModelCatalog::new(models, std::time::SystemTime::now())),
        }
    }

    #[test]
    fn filters_by_words_and_vision() {
        let c = catalog();
        assert_eq!(
            c.filter("", false).len(),
            3,
            "image generators are no chat models"
        );
        assert_eq!(
            c.filter("deepseek pro", false)[0].id,
            "deepseek/deepseek-v4-pro"
        );
        let vision = c.filter("", true);
        assert_eq!(vision.len(), 1);
        assert!(vision[0].image);
        assert_eq!(c.accepts_images("deepseek/deepseek-v4-pro"), Some(false));
        assert!(c.status().starts_with("4 Modelle"));
    }

    #[test]
    fn prices_are_german() {
        let c = catalog();
        let flash = c.filter("flash", false).remove(0);
        assert_eq!(flash.price, "0,034 / 0,60 $ je Mio. Tokens");
        assert_eq!(c.filter("gratis", false)[0].price, "kostenlos");
    }
}
