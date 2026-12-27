//! The AI service for the pill: which model gets images, what OpenRouter's list says
//! about a model, and the fake server of `--mock-llm`. Provider, key, web tools and
//! requests come from `emberwick_assist`, which the client app shares.

use std::sync::mpsc::{self, Receiver};

use emberwick_core::config::{AiService, Assistant, Provider};
use emberwick_core::{info, tr, warn};
use emberwick_net::{ApiKey, Client, ClientConfig, Model, ModelCatalog, ToolMode};
use emberwick_store::{AnswerMeta, Tariff};

pub use emberwick_assist::backend::{Backend, active, no_key, provider_kind};
pub use emberwick_assist::meta::{catalog_tariff, priced};
pub use emberwick_assist::request::{Context, is_key_problem, question_lang, request, user_message};
pub use emberwick_assist::web::web_tools;

use super::Wake;
use super::mock::MockServer;
use super::options::Options;

/// `--mock-llm`: a local server that streams canned answers through the same client
/// code, in the wire format of the active provider.
pub fn mock_backend(opts: &Options, cfg: &Assistant) -> Backend {
    let provider = active(cfg);
    if opts.mock_no_key {
        let problem = no_key(&provider);
        return Backend::fixed(provider, None, Some(problem), None);
    }
    match MockServer::start(opts.mock_failure) {
        Ok(server) => {
            let cfg = ClientConfig::for_service(provider_kind(provider.kind), &server.base_url, ApiKey::new("mock"));
            Backend::fixed(provider, Some(Client::new(cfg)), None, Some(Box::new(server)))
        }
        Err(e) => {
            let problem = tr!("Test-Server startet nicht: {e}", "Test server doesn't start: {e}", e = e);
            Backend::fixed(provider, None, Some(problem), None)
        }
    }
}

/// How the model gets its tools: the API's own, unless OpenRouter says the model takes
/// none.
pub fn tool_mode(provider: &Provider, support: Option<&ImageSupport>) -> ToolMode {
    emberwick_assist::request::tool_mode(provider, support.and_then(|s| s.tools))
}

/// Service, upstream provider and tariff of an answer from `model` (the model that was
/// asked for: the tariffs belong to the configured models).
pub fn answer_meta(
    p: &Provider,
    service: &str,
    provider: Option<String>,
    model: &str,
    support: Option<&ImageSupport>,
) -> AnswerMeta {
    emberwick_assist::meta::answer_meta(p, service, provider, support.and_then(|s| s.tariff(p, model)))
}

/// Whether the configured models take images, and their tariffs, from
/// OpenRouter's model list. Other services publish neither.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageSupport {
    pub model: Option<bool>,
    pub vision: Option<bool>,
    pub model_tariff: Option<Tariff>,
    pub vision_tariff: Option<Tariff>,
    /// Whether the chat model takes tools (web research).
    pub tools: Option<bool>,
}

impl ImageSupport {
    /// The tariff of `model` if it is one of the configured models.
    pub fn tariff(&self, p: &Provider, model: &str) -> Option<Tariff> {
        if model == p.chat_model() {
            self.model_tariff
        } else if model == p.vision_model() {
            self.vision_tariff
        } else {
            None
        }
    }
}

/// Loads the model list (cache, or the public endpoint once a day) on a
/// background thread and keeps only the answers the pill needs; the full
/// list would cost several MB for the whole session. Only for OpenRouter:
/// the model list of another service says nothing about images or prices,
/// and asking OpenRouter about it would tell OpenRouter for nothing.
pub fn image_support(p: &Provider, opts: &Options, wake: Wake) -> Receiver<ImageSupport> {
    let (tx, rx) = mpsc::channel();
    let (model, vision) = (p.chat_model().to_string(), p.vision_model().to_string());
    match p.kind {
        AiService::OpenRouter => {}
        // Every Claude model since Claude 3 reads images.
        AiService::Anthropic => {
            let _ = tx.send(ImageSupport {
                model: Some(true),
                vision: (!vision.is_empty()).then_some(true),
                ..ImageSupport::default()
            });
            return rx;
        }
        AiService::OpenAi => {
            let _ = tx.send(ImageSupport::default());
            return rx;
        }
    }
    let mock = opts.mock_llm.then_some(!opts.mock_text_only);
    let _ = std::thread::Builder::new()
        .name("emberwick-models".into())
        .spawn(move || {
            let catalog = match mock {
                Some(images) => Some(mock_catalog(&model, images)),
                None => {
                    let client = Client::openrouter();
                    match ModelCatalog::load(
                        &client,
                        &emberwick_core::paths::cache_dir(),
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
                    model_tariff: c.get(&model).and_then(catalog_tariff),
                    vision_tariff: c.get(&vision).and_then(catalog_tariff),
                    tools: c.get(&model).map(|m| m.supports_param("tools")),
                })
                .unwrap_or_default();
            info!("Bildfähigkeit: {support:?}");
            emberwick_speech::diag::compact_heap();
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
        "pricing": {"prompt": "0.00000025", "completion": "0.000001", "input_cache_read": "0.00000003"},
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

pub fn image_route(p: &Provider, support: Option<&ImageSupport>) -> ImageRoute {
    let model = p.chat_model();
    let vision = p.vision_model();
    let main_ok = support.and_then(|s| s.model);
    if main_ok == Some(true) {
        return ImageRoute::Model(model.into());
    }
    if !vision.is_empty() {
        return match support.and_then(|s| s.vision) {
            Some(false) => ImageRoute::Unavailable(tr!(
                "Das eingestellte Bildmodell „{vision}“ versteht keine Bilder.",
                "The image model you chose, \"{vision}\", doesn't understand images.",
                vision = vision
            )),
            _ => ImageRoute::Model(vision.into()),
        };
    }
    match main_ok {
        Some(false) => ImageRoute::Unavailable(tr!(
            "„{model}“ versteht keine Bilder. In den Einstellungen lässt sich ein Bildmodell wählen.",
            "\"{model}\" doesn't understand images. You can choose an image model in the settings.",
            model = model
        )),
        // Unknown (offline, no cache, or a service without a list): let the
        // service decide.
        _ => ImageRoute::Model(model.into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_store::meta::CostSource;
    use emberwick_assist::meta::user_tariff;

    fn with(p: Provider) -> Assistant {
        Assistant {
            active: p.id.clone(),
            providers: vec![p],
            ..Assistant::default()
        }
    }

    fn support(model: Option<bool>, vision: Option<bool>) -> ImageSupport {
        ImageSupport {
            model,
            vision,
            ..ImageSupport::default()
        }
    }

    #[test]
    fn images_go_to_a_model_that_takes_them() {
        let mut cfg = Provider::default();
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

    /// One question to the mock server in the configured service's format,
    /// through the real client and session: what the pill would show.
    fn ask_mock(
        cfg: &Assistant,
    ) -> (
        Option<String>,
        Option<String>,
        String,
        Option<emberwick_net::Usage>,
    ) {
        use emberwick_net::{ChatEvent, ChatSession};
        let opts = Options {
            mock_llm: true,
            ..Options::default()
        };
        let backend = mock_backend(&opts, cfg);
        let client = backend.client.clone().expect("mock client");
        let req = request(cfg, active(cfg).chat_model(), &[user_message("Hallo", None)]);
        let session = ChatSession::start(&client, req, None);
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        let (mut model, mut provider, mut text, mut usage) = (None, None, String::new(), None);
        loop {
            match session.try_recv() {
                Some(ChatEvent::Started {
                    model: m,
                    provider: p,
                }) => {
                    model = model.or(m);
                    provider = provider.or(p);
                }
                Some(ChatEvent::Content(c)) => text.push_str(&c),
                Some(ChatEvent::Usage(u)) => usage = Some(u),
                Some(ChatEvent::Error(e)) => panic!("{e}"),
                Some(ChatEvent::Done(sum)) => {
                    assert!(sum.is_success(), "{sum:?}");
                    break;
                }
                Some(_) => {}
                None => {
                    assert!(std::time::Instant::now() < deadline, "no answer");
                    std::thread::sleep(std::time::Duration::from_millis(5));
                }
            }
        }
        drop(backend);
        (model, provider, text, usage)
    }

    #[test]
    fn every_service_answers_with_model_and_usage_through_the_mock() {
        // OpenRouter: real cost and the upstream provider.
        let cfg = Assistant::default();
        let (model, provider, text, usage) = ask_mock(&cfg);
        assert_eq!(model.as_deref(), Some(active(&cfg).chat_model()));
        assert_eq!(provider.as_deref(), Some("Mock"));
        assert!(text.contains("Wetter"));
        let u = emberwick_assist::history::usage(&usage.unwrap());
        assert_eq!(
            (u.prompt_tokens, u.cached_tokens, u.reasoning_tokens),
            (Some(1312), Some(1024), Some(21))
        );
        assert_eq!(u.cost_source, Some(CostSource::Reported));
        let cost = super::super::mock::openrouter_cost(u.completion_tokens.unwrap().into());
        assert!((u.cost.unwrap() - cost).abs() < 1e-12);

        // OpenAI-compatible without prices: tokens only.
        let mut p = Provider::new(AiService::OpenAi, "openai");
        p.model = "qwen3-8b".into();
        let (model, provider, _, usage) = ask_mock(&with(p.clone()));
        assert_eq!((model.as_deref(), provider), (Some("qwen3-8b"), None));
        let u = priced(
            emberwick_assist::history::usage(&usage.unwrap()),
            user_tariff(&p).as_ref(),
        );
        assert_eq!(
            (u.prompt_tokens, u.cached_tokens, u.cost),
            (Some(1312), Some(1024), None)
        );
        let meta = answer_meta(&p, "LM Studio", None, "qwen3-8b", None);
        let lines = emberwick_store::meta::describe(Some("qwen3-8b"), &u, &meta, false);
        assert!(
            lines[0].starts_with("qwen3-8b · 1.312 Tokens ein, "),
            "{lines:?}"
        );

        // Anthropic with the user's prices: an estimate.
        let mut p = Provider::new(AiService::Anthropic, "anthropic");
        p.prices.input = "4".into();
        p.prices.output = "20".into();
        p.prices.cached_input = "0,4".into();
        let (model, _, text, usage) = ask_mock(&with(p.clone()));
        assert_eq!(
            model.as_deref(),
            Some(emberwick_core::config::DEFAULT_ANTHROPIC_MODEL)
        );
        assert!(text.contains("Wetter"));
        let u = priced(
            emberwick_assist::history::usage(&usage.unwrap()),
            user_tariff(&p).as_ref(),
        );
        assert_eq!((u.prompt_tokens, u.cached_tokens), (Some(1312), Some(1024)));
        assert_eq!(u.cost_source, Some(CostSource::Estimated));
        let meta = answer_meta(
            &p,
            "Anthropic",
            None,
            emberwick_core::config::DEFAULT_ANTHROPIC_MODEL,
            None,
        );
        let lines = emberwick_store::meta::describe(model.as_deref(), &u, &meta, true);
        assert!(lines[0].contains(" · ≈ 0,"), "{lines:?}");
        assert_eq!(lines[1], "Über Anthropic");
        assert!(lines[2].ends_with("(eigene Angabe)"), "{lines:?}");
    }

    #[test]
    fn other_services_use_their_own_models_for_images() {
        let mut cfg = Provider::new(AiService::Anthropic, "anthropic");
        cfg.vision_model = "claude-x".into();
        assert_eq!(
            image_route(&cfg, Some(&support(Some(true), Some(true)))),
            ImageRoute::Model(cfg.model.clone())
        );
        cfg = Provider::new(AiService::OpenAi, "openai");
        cfg.model = "qwen3-8b".into();
        assert_eq!(
            image_route(&cfg, Some(&support(None, None))),
            ImageRoute::Model("qwen3-8b".into())
        );
    }

    #[test]
    fn tools_follow_what_openrouter_says() {
        let mut p = Provider::default();
        let no_tools = ImageSupport { tools: Some(false), ..ImageSupport::default() };
        assert_eq!(tool_mode(&p, None), ToolMode::Native);
        assert_eq!(tool_mode(&p, Some(&no_tools)), ToolMode::Text);
        p.kind = AiService::Anthropic;
        assert_eq!(tool_mode(&p, Some(&no_tools)), ToolMode::Native);
    }
}
