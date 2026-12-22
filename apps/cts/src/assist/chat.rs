//! OpenRouter for the pill: client and key, which model gets images, and the
//! messages of a conversation.

use std::sync::mpsc::{self, Receiver};

use cts_core::config::{Assistant, DataCollection as CfgDataCollection};
use cts_core::{info, warn};
use cts_net::chat::DataCollection;
use cts_net::{
    ApiKey, ChatRequest, ClientConfig, EncodedImage, Message, Model, ModelCatalog, OpenRouter,
    ProviderPrefs, ReasoningOpts,
};

use super::Wake;
use super::mock::MockServer;
use super::options::Options;

/// The client, or why there is none.
pub struct Backend {
    pub client: Option<OpenRouter>,
    /// Shown instead of answers while there is no client.
    pub problem: Option<String>,
    /// Keeps the fake server of `--mock-llm` alive.
    _mock: Option<MockServer>,
}

pub const NO_KEY: &str = "Es ist kein OpenRouter-API-Schlüssel hinterlegt. \
    Ohne Schlüssel kann der Assistent nicht antworten.";

impl Backend {
    /// No client and no complaint (offscreen snapshots).
    pub fn none() -> Backend {
        Backend {
            client: None,
            problem: None,
            _mock: None,
        }
    }

    /// The real OpenRouter with the key from the Credential Manager. The key
    /// goes straight into `ApiKey`, which never prints it.
    pub fn openrouter() -> Backend {
        let (client, problem) = match cts_store::secrets::openrouter_api_key() {
            Ok(Some(key)) => match ApiKey::new(key) {
                Some(key) => (Some(OpenRouter::new(ClientConfig::with_key(key))), None),
                None => (None, Some(NO_KEY.to_string())),
            },
            Ok(None) => (None, Some(NO_KEY.to_string())),
            Err(e) => {
                warn!("API-Schlüssel nicht lesbar: {e}");
                (
                    None,
                    Some(format!(
                        "Der API-Schlüssel konnte nicht gelesen werden: {e}"
                    )),
                )
            }
        };
        Backend {
            client,
            problem,
            _mock: None,
        }
    }

    /// `--mock-llm`: a local server that streams canned answers through the
    /// same client code.
    pub fn mock(opts: &Options) -> Backend {
        if opts.mock_no_key {
            return Backend {
                client: None,
                problem: Some(NO_KEY.into()),
                _mock: None,
            };
        }
        match MockServer::start(opts.mock_failure) {
            Ok(server) => {
                let cfg = ClientConfig {
                    base_url: server.base_url.clone(),
                    api_key: ApiKey::new("mock"),
                    ..ClientConfig::default()
                };
                Backend {
                    client: Some(OpenRouter::new(cfg)),
                    problem: None,
                    _mock: Some(server),
                }
            }
            Err(e) => Backend {
                client: None,
                problem: Some(format!("Test-Server startet nicht: {e}")),
                _mock: None,
            },
        }
    }
}

/// Whether the configured models take images, from OpenRouter's model list.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageSupport {
    pub model: Option<bool>,
    pub vision: Option<bool>,
}

/// Loads the model list (cache, or the public endpoint once a day) on a
/// background thread and keeps only the two answers the pill needs; the
/// full list would cost several MB for the whole session.
pub fn image_support(cfg: &Assistant, opts: &Options, wake: Wake) -> Receiver<ImageSupport> {
    let (tx, rx) = mpsc::channel();
    let (model, vision) = (
        cfg.model.trim().to_string(),
        cfg.vision_model.trim().to_string(),
    );
    let mock = opts.mock_llm.then_some(!opts.mock_text_only);
    let _ = std::thread::Builder::new()
        .name("cts-models".into())
        .spawn(move || {
            let catalog = match mock {
                Some(images) => Some(mock_catalog(&model, images)),
                None => {
                    let client = OpenRouter::new(ClientConfig::default());
                    match ModelCatalog::load(
                        &client,
                        &cts_core::paths::data_dir(),
                        ModelCatalog::MAX_AGE,
                    ) {
                        Ok(c) => Some(c),
                        Err(e) => {
                            warn!("Modellliste nicht verfügbar: {e}");
                            None
                        }
                    }
                }
            };
            let support = catalog
                .map(|c| ImageSupport {
                    model: c.accepts_images(&model),
                    vision: (!vision.is_empty())
                        .then(|| c.accepts_images(&vision))
                        .flatten(),
                })
                .unwrap_or_default();
            info!("Bildfähigkeit: {support:?}");
            cts_speech::diag::compact_heap();
            if tx.send(support).is_ok() {
                wake.wake();
            }
        });
    rx
}

fn mock_catalog(model: &str, images: bool) -> ModelCatalog {
    let inputs: &[&str] = if images {
        &["text", "image"]
    } else {
        &["text"]
    };
    let json = serde_json::json!([{
        "id": model,
        "name": "Testmodell",
        "architecture": {"input_modalities": inputs, "output_modalities": ["text"]},
    }]);
    let models: Vec<Model> = serde_json::from_value(json).unwrap_or_default();
    ModelCatalog::new(models, std::time::SystemTime::now())
}

/// Which model a request with an image goes to.
#[derive(Clone, Debug, PartialEq)]
pub enum ImageRoute {
    Model(String),
    /// German reason for the UI.
    Unavailable(String),
}

pub fn image_route(cfg: &Assistant, support: Option<&ImageSupport>) -> ImageRoute {
    let model = cfg.model.trim();
    let vision = cfg.vision_model.trim();
    let main_ok = support.and_then(|s| s.model);
    if main_ok == Some(true) {
        return ImageRoute::Model(model.into());
    }
    if !vision.is_empty() {
        return match support.and_then(|s| s.vision) {
            Some(false) => ImageRoute::Unavailable(format!(
                "Das eingestellte Bildmodell „{vision}“ versteht keine Bilder."
            )),
            _ => ImageRoute::Model(vision.into()),
        };
    }
    match main_ok {
        Some(false) => ImageRoute::Unavailable(format!(
            "„{model}“ versteht keine Bilder. In den Einstellungen lässt sich ein Bildmodell wählen."
        )),
        // Unknown (offline, no cache): let OpenRouter decide.
        _ => ImageRoute::Model(model.into()),
    }
}

/// Context that goes with a question.
pub struct Context<'a> {
    pub label: &'a str,
    pub text: Option<&'a str>,
    pub image: Option<&'a EncodedImage>,
}

/// The user turn as the model sees it: question first, then the context
/// (OpenRouter recommends text before images).
pub fn user_message(question: &str, ctx: Option<&Context>) -> Message {
    let Some(ctx) = ctx else {
        return Message::user(question);
    };
    let mut text = question.to_string();
    if let Some(t) = ctx.text.filter(|t| !t.trim().is_empty()) {
        text.push_str(&format!("\n\n{}:\n\"\"\"\n{}\n\"\"\"", ctx.label, t.trim()));
    }
    match ctx.image {
        Some(img) => Message::user_with_image(text, img),
        None => Message::user(text),
    }
}

pub fn request(cfg: &Assistant, model: &str, messages: &[Message]) -> ChatRequest {
    let mut r = ChatRequest::new(model);
    r.messages = messages.to_vec();
    r.reasoning = Some(ReasoningOpts::effort(cfg.reasoning_effort.as_str()));
    r.provider = ProviderPrefs {
        data_collection: Some(match cfg.provider.data_collection {
            CfgDataCollection::Deny => DataCollection::Deny,
            CfgDataCollection::Allow => DataCollection::Allow,
        }),
        zdr: cfg.provider.zdr.then_some(true),
        ..ProviderPrefs::default()
    };
    r
}

/// True for errors the user fixes in the settings (missing or rejected key).
pub fn is_key_problem(e: &cts_net::Error) -> bool {
    matches!(
        e,
        cts_net::Error::MissingApiKey | cts_net::Error::Api { status: 401, .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn support(model: Option<bool>, vision: Option<bool>) -> ImageSupport {
        ImageSupport { model, vision }
    }

    #[test]
    fn images_go_to_a_model_that_takes_them() {
        let mut cfg = Assistant::default();
        let main = cfg.model.clone();
        assert_eq!(
            image_route(&cfg, Some(&support(Some(true), None))),
            ImageRoute::Model(main.clone())
        );
        assert!(matches!(
            image_route(&cfg, Some(&support(Some(false), None))),
            ImageRoute::Unavailable(_)
        ));
        // Unknown capability: try the main model.
        assert_eq!(image_route(&cfg, None), ImageRoute::Model(main));
        cfg.vision_model = "x/vision".into();
        assert_eq!(
            image_route(&cfg, Some(&support(Some(false), Some(true)))),
            ImageRoute::Model("x/vision".into())
        );
        assert_eq!(
            image_route(&cfg, Some(&support(Some(false), None))),
            ImageRoute::Model("x/vision".into())
        );
        assert!(matches!(
            image_route(&cfg, Some(&support(Some(false), Some(false)))),
            ImageRoute::Unavailable(_)
        ));
    }

    #[test]
    fn context_follows_the_question() {
        let m = user_message(
            "Was steht da?",
            Some(&Context {
                label: "Text auf dem Bildschirm",
                text: Some("Hallo Welt"),
                image: None,
            }),
        );
        let json = String::from_utf8(
            ChatRequest {
                messages: vec![m],
                ..ChatRequest::new("m")
            }
            .to_json(),
        )
        .unwrap();
        assert!(
            json.contains(
                r#"Was steht da?\n\nText auf dem Bildschirm:\n\"\"\"\nHallo Welt\n\"\"\""#
            ),
            "{json}"
        );
    }

    #[test]
    fn request_carries_settings() {
        let mut cfg = Assistant::default();
        cfg.provider.zdr = true;
        let r = request(&cfg, "a/b", &[Message::user("x")]);
        let json = String::from_utf8(r.to_json()).unwrap();
        assert!(json.contains(r#""effort":"low""#), "{json}");
        assert!(json.contains(r#""data_collection":"deny""#), "{json}");
        assert!(json.contains(r#""zdr":true"#), "{json}");
        assert!(json.contains(r#""stream":true"#), "{json}");
    }
}
