//! The AI service for the pill: client and key, which model gets images,
//! what a model costs, and the messages of a conversation.

use std::sync::mpsc::{self, Receiver};

use pilotlight_core::config::{AiService, Assistant, DataCollection as CfgDataCollection};
use pilotlight_core::{info, tr, warn};
use pilotlight_net::chat::DataCollection;
use pilotlight_net::{
    ApiKey, ChatRequest, Client, ClientConfig, EncodedImage, Message, Model, ModelCatalog,
    ProviderKind, ProviderPrefs, ReasoningOpts,
};
use pilotlight_store::{AnswerMeta, CostSource, Tariff, TariffSource, Usage};

use super::Wake;
use super::mock::MockServer;
use super::options::Options;

/// The client, or why there is none.
pub struct Backend {
    pub client: Option<Client>,
    /// Shown instead of answers while there is no client.
    pub problem: Option<String>,
    /// Keeps the fake server of `--mock-llm` alive.
    _mock: Option<MockServer>,
}

/// Why the assistant cannot answer without a key.
pub fn no_key(service: AiService) -> String {
    let key = match service {
        AiService::OpenRouter => tr!("OpenRouter-API-Schlüssel", "OpenRouter API key"),
        AiService::OpenAi => tr!(
            "API-Schlüssel für den OpenAI-kompatiblen Dienst",
            "API key for the OpenAI-compatible service"
        ),
        AiService::Anthropic => tr!("Anthropic-API-Schlüssel", "Anthropic API key"),
    };
    tr!(
        "Es ist kein {key} hinterlegt. Ohne Schlüssel kann der Assistent nicht antworten.",
        "No {key} is stored. Without a key, the assistant can't answer.",
        key = key
    )
}

pub fn provider_kind(service: AiService) -> ProviderKind {
    match service {
        AiService::OpenRouter => ProviderKind::OpenRouter,
        AiService::OpenAi => ProviderKind::OpenAiCompatible,
        AiService::Anthropic => ProviderKind::Anthropic,
    }
}

fn base_url(cfg: &Assistant) -> &str {
    match cfg.service {
        AiService::OpenAi => &cfg.openai.base_url,
        AiService::OpenRouter | AiService::Anthropic => "",
    }
}

impl Backend {
    /// No client and no complaint (offscreen snapshots).
    pub fn none() -> Backend {
        Backend {
            client: None,
            problem: None,
            _mock: None,
        }
    }

    /// The configured service with its key from the Credential Manager. The
    /// key goes straight into `ApiKey`, which never prints it.
    pub fn from_config(cfg: &Assistant) -> Backend {
        let kind = provider_kind(cfg.service);
        let (client, problem) = match pilotlight_store::secrets::api_key(cfg.service) {
            Ok(key) => match key.and_then(ApiKey::new) {
                None if kind.needs_key() => (None, Some(no_key(cfg.service))),
                key => (
                    Some(Client::new(ClientConfig::for_service(
                        kind,
                        base_url(cfg),
                        key,
                    ))),
                    None,
                ),
            },
            Err(e) => {
                warn!("API-Schlüssel nicht lesbar: {e}");
                (
                    None,
                    Some(tr!(
                        "Der API-Schlüssel konnte nicht gelesen werden: {e}",
                        "Couldn't read the API key: {e}",
                        e = e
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
    /// same client code, in the wire format of the configured service.
    pub fn mock(opts: &Options, cfg: &Assistant) -> Backend {
        if opts.mock_no_key {
            return Backend {
                client: None,
                problem: Some(no_key(cfg.service)),
                _mock: None,
            };
        }
        match MockServer::start(opts.mock_failure) {
            Ok(server) => {
                let cfg = ClientConfig::for_service(
                    provider_kind(cfg.service),
                    &server.base_url,
                    ApiKey::new("mock"),
                );
                Backend {
                    client: Some(Client::new(cfg)),
                    problem: None,
                    _mock: Some(server),
                }
            }
            Err(e) => Backend {
                client: None,
                problem: Some(tr!(
                    "Test-Server startet nicht: {e}",
                    "Test server doesn't start: {e}",
                    e = e
                )),
                _mock: None,
            },
        }
    }
}

/// Whether the configured models take images, and their tariffs, from
/// OpenRouter's model list. Other services publish neither.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ImageSupport {
    pub model: Option<bool>,
    pub vision: Option<bool>,
    pub model_tariff: Option<Tariff>,
    pub vision_tariff: Option<Tariff>,
}

impl ImageSupport {
    /// The tariff of `model` if it is one of the configured models.
    pub fn tariff(&self, cfg: &Assistant, model: &str) -> Option<Tariff> {
        if model == cfg.chat_model() {
            self.model_tariff
        } else if model == cfg.vision_model() {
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
pub fn image_support(cfg: &Assistant, opts: &Options, wake: Wake) -> Receiver<ImageSupport> {
    let (tx, rx) = mpsc::channel();
    let (model, vision) = (cfg.chat_model().to_string(), cfg.vision_model().to_string());
    match cfg.service {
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
        .name("pilotlight-models".into())
        .spawn(move || {
            let catalog = match mock {
                Some(images) => Some(mock_catalog(&model, images)),
                None => {
                    let client = Client::openrouter();
                    match ModelCatalog::load(
                        &client,
                        &pilotlight_core::paths::data_dir(),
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
                })
                .unwrap_or_default();
            info!("Bildfähigkeit: {support:?}");
            pilotlight_speech::diag::compact_heap();
            if tx.send(support).is_ok() {
                wake.wake();
            }
        });
    rx
}

/// A tariff from OpenRouter's model list; `None` for variable prices (router
/// pseudo-models).
pub fn catalog_tariff(m: &Model) -> Option<Tariff> {
    let per_mtok = |s: &Option<String>| {
        let v: f64 = s.as_deref()?.trim().parse().ok()?;
        (v >= 0.0).then_some(v * 1e6)
    };
    Some(Tariff {
        input: per_mtok(&m.pricing.prompt)?,
        output: per_mtok(&m.pricing.completion)?,
        cached_input: per_mtok(&m.pricing.input_cache_read),
        source: TariffSource::Catalog,
    })
}

/// The tariff the user entered for the active service.
pub fn user_tariff(cfg: &Assistant) -> Option<Tariff> {
    let (input, output, cached_input) = cfg.user_prices()?.parsed()?;
    Some(Tariff {
        input,
        output,
        cached_input,
        source: TariffSource::User,
    })
}

/// Service, upstream provider and tariff of an answer from `model` (the model
/// that was asked for: the tariffs belong to the configured models).
pub fn answer_meta(
    cfg: &Assistant,
    service: &str,
    provider: Option<String>,
    model: &str,
    support: Option<&ImageSupport>,
) -> AnswerMeta {
    let tariff = match cfg.service {
        AiService::OpenRouter => support.and_then(|s| s.tariff(cfg, model)),
        AiService::OpenAi | AiService::Anthropic => user_tariff(cfg),
    };
    AnswerMeta {
        service: Some(service.to_string()),
        provider: provider.filter(|p| !p.trim().is_empty()),
        tariff,
    }
}

/// Fills in an estimated cost when the service reported none but a tariff
/// is known; a reported cost is never replaced.
pub fn priced(mut usage: Usage, tariff: Option<&Tariff>) -> Usage {
    if usage.cost.is_none()
        && let Some(cost) = tariff.and_then(|t| t.estimate(&usage))
    {
        usage.cost = Some(cost);
        usage.cost_source = Some(CostSource::Estimated);
    }
    usage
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

pub fn image_route(cfg: &Assistant, support: Option<&ImageSupport>) -> ImageRoute {
    let model = cfg.chat_model();
    let vision = cfg.vision_model();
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
pub fn is_key_problem(e: &pilotlight_net::Error) -> bool {
    matches!(
        e,
        pilotlight_net::Error::MissingApiKey(_) | pilotlight_net::Error::Api { status: 401, .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn support(model: Option<bool>, vision: Option<bool>) -> ImageSupport {
        ImageSupport {
            model,
            vision,
            ..ImageSupport::default()
        }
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
    fn tariffs_come_from_the_list_or_the_user() {
        let models: Vec<Model> = serde_json::from_value(serde_json::json!([
            {"id": "a/b", "pricing": {"prompt": "0.000000034", "completion": "0.0000006"}},
            {"id": "openrouter/auto", "pricing": {"prompt": "-1", "completion": "-1"}},
        ]))
        .unwrap();
        let t = catalog_tariff(&models[0]).unwrap();
        assert!((t.input - 0.034).abs() < 1e-9 && (t.output - 0.6).abs() < 1e-9);
        assert_eq!((t.cached_input, t.source), (None, TariffSource::Catalog));
        assert_eq!(catalog_tariff(&models[1]), None, "variable prices");

        let mut cfg = Assistant::default();
        assert_eq!(user_tariff(&cfg), None, "OpenRouter has no user prices");
        cfg.service = AiService::Anthropic;
        assert_eq!(user_tariff(&cfg), None, "nothing entered");
        cfg.anthropic.prices.input = "4".into();
        cfg.anthropic.prices.output = "20,5".into();
        let t = user_tariff(&cfg).unwrap();
        assert_eq!(
            (t.input, t.output, t.source),
            (4.0, 20.5, TariffSource::User)
        );
    }

    /// One question to the mock server in the configured service's format,
    /// through the real client and session: what the pill would show.
    fn ask_mock(
        cfg: &Assistant,
    ) -> (
        Option<String>,
        Option<String>,
        String,
        Option<pilotlight_net::Usage>,
    ) {
        use pilotlight_net::{ChatEvent, ChatSession};
        let opts = Options {
            mock_llm: true,
            ..Options::default()
        };
        let backend = Backend::mock(&opts, cfg);
        let client = backend.client.clone().expect("mock client");
        let req = request(cfg, cfg.chat_model(), &[user_message("Hallo", None)]);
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
                Some(ChatEvent::Reasoning(_)) => {}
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
        assert_eq!(model.as_deref(), Some(cfg.chat_model()));
        assert_eq!(provider.as_deref(), Some("Mock"));
        assert!(text.contains("Wetter"));
        let u = super::super::history::usage(&usage.unwrap());
        assert_eq!(
            (u.prompt_tokens, u.cached_tokens, u.reasoning_tokens),
            (Some(1312), Some(1024), Some(21))
        );
        assert_eq!(u.cost_source, Some(CostSource::Reported));
        let cost = super::super::mock::openrouter_cost(u.completion_tokens.unwrap().into());
        assert!((u.cost.unwrap() - cost).abs() < 1e-12);

        // OpenAI-compatible without prices: tokens only.
        let mut cfg = Assistant {
            service: AiService::OpenAi,
            ..Assistant::default()
        };
        cfg.openai.model = "qwen3-8b".into();
        let (model, provider, _, usage) = ask_mock(&cfg);
        assert_eq!((model.as_deref(), provider), (Some("qwen3-8b"), None));
        let u = priced(
            super::super::history::usage(&usage.unwrap()),
            user_tariff(&cfg).as_ref(),
        );
        assert_eq!(
            (u.prompt_tokens, u.cached_tokens, u.cost),
            (Some(1312), Some(1024), None)
        );
        let meta = answer_meta(&cfg, "LM Studio", None, "qwen3-8b", None);
        let lines = pilotlight_store::meta::describe(Some("qwen3-8b"), &u, &meta, false);
        assert!(
            lines[0].starts_with("qwen3-8b · 1.312 Tokens ein, "),
            "{lines:?}"
        );

        // Anthropic with the user's prices: an estimate.
        let mut cfg = Assistant {
            service: AiService::Anthropic,
            ..Assistant::default()
        };
        cfg.anthropic.prices.input = "4".into();
        cfg.anthropic.prices.output = "20".into();
        cfg.anthropic.prices.cached_input = "0,4".into();
        let (model, _, text, usage) = ask_mock(&cfg);
        assert_eq!(
            model.as_deref(),
            Some(pilotlight_core::config::DEFAULT_ANTHROPIC_MODEL)
        );
        assert!(text.contains("Wetter"));
        let u = priced(
            super::super::history::usage(&usage.unwrap()),
            user_tariff(&cfg).as_ref(),
        );
        assert_eq!((u.prompt_tokens, u.cached_tokens), (Some(1312), Some(1024)));
        assert_eq!(u.cost_source, Some(CostSource::Estimated));
        let meta = answer_meta(
            &cfg,
            "Anthropic",
            None,
            pilotlight_core::config::DEFAULT_ANTHROPIC_MODEL,
            None,
        );
        let lines = pilotlight_store::meta::describe(model.as_deref(), &u, &meta, true);
        assert!(lines[0].contains(" · ≈ 0,"), "{lines:?}");
        assert_eq!(lines[1], "Über Anthropic");
        assert!(lines[2].ends_with("(eigene Angabe)"), "{lines:?}");
    }

    #[test]
    fn costs_are_estimated_only_when_none_was_reported() {
        let tariff = Tariff {
            input: 4.0,
            output: 20.0,
            cached_input: Some(0.4),
            source: TariffSource::User,
        };
        let usage = Usage {
            prompt_tokens: Some(1000),
            completion_tokens: Some(100),
            cached_tokens: Some(500),
            ..Usage::default()
        };
        let u = priced(usage, Some(&tariff));
        let want = (500.0 * 4.0 + 500.0 * 0.4 + 100.0 * 20.0) / 1e6;
        assert!((u.cost.unwrap() - want).abs() < 1e-12);
        assert_eq!(u.cost_source, Some(CostSource::Estimated));

        let reported = Usage {
            cost: Some(0.5),
            cost_source: Some(CostSource::Reported),
            ..usage
        };
        assert_eq!(priced(reported, Some(&tariff)), reported);
        assert_eq!(priced(usage, None), usage);
    }

    #[test]
    fn answers_carry_service_provider_and_the_right_tariff() {
        let mut cfg = Assistant::default();
        let catalog = Tariff {
            input: 0.25,
            output: 1.0,
            cached_input: None,
            source: TariffSource::Catalog,
        };
        let support = ImageSupport {
            model_tariff: Some(catalog),
            ..ImageSupport::default()
        };
        let m = answer_meta(
            &cfg,
            "OpenRouter",
            Some("DeepInfra".into()),
            &cfg.model.clone(),
            Some(&support),
        );
        assert_eq!(m.service.as_deref(), Some("OpenRouter"));
        assert_eq!(m.provider.as_deref(), Some("DeepInfra"));
        assert_eq!(m.tariff, Some(catalog));
        let other = answer_meta(&cfg, "OpenRouter", None, "x/y", Some(&support));
        assert_eq!(other.tariff, None, "not a configured model");

        cfg.service = AiService::Anthropic;
        let m = answer_meta(&cfg, "Anthropic", None, "claude-opus-5-6", Some(&support));
        assert_eq!(
            m.tariff, None,
            "the OpenRouter list does not price Anthropic"
        );
        cfg.anthropic.prices.input = "4".into();
        cfg.anthropic.prices.output = "20".into();
        let m = answer_meta(&cfg, "Anthropic", None, "claude-opus-5-6", None);
        assert_eq!(m.tariff.map(|t| t.source), Some(TariffSource::User));
    }

    #[test]
    fn other_services_use_their_own_models_for_images() {
        let mut cfg = Assistant {
            service: AiService::Anthropic,
            ..Assistant::default()
        };
        cfg.anthropic.vision_model = "claude-x".into();
        assert_eq!(
            image_route(&cfg, Some(&support(Some(true), Some(true)))),
            ImageRoute::Model(cfg.anthropic.model.clone())
        );
        cfg.service = AiService::OpenAi;
        cfg.openai.model = "qwen3-8b".into();
        assert_eq!(
            image_route(&cfg, Some(&support(None, None))),
            ImageRoute::Model("qwen3-8b".into())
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
