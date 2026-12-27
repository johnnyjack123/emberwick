//! The AI service for the pill: client and key, which model gets images,
//! what a model costs, the web tools, and the messages of a conversation.

use std::sync::mpsc::{self, Receiver};

use emberwick_core::config::{
    AiService, Assistant, DataCollection as CfgDataCollection, LocalServer, Provider, SearchEngine,
    SearxngAuth as CfgSearxngAuth, Web,
};
use emberwick_core::{i18n, info, tr, warn};
use emberwick_net::chat::DataCollection;
use emberwick_net::web::{Engine, SearxngAuth, WebConfig, WebTools};
use emberwick_net::{
    ApiKey, ChatRequest, Client, ClientConfig, EncodedImage, Message, Model, ModelCatalog, Prepare,
    Prepared, Progress, ProviderKind, ProviderPrefs, ReasoningOpts, ToolMode,
};
use emberwick_runtime_client::protocol::method;
use emberwick_store::secrets;
use emberwick_store::{AnswerMeta, CostSource, Tariff, TariffSource, Usage};

use super::Wake;
use super::mock::MockServer;
use super::options::Options;

/// The client, or why there is none.
pub struct Backend {
    pub client: Option<Client>,
    /// Shown instead of answers while there is no client.
    pub problem: Option<String>,
    /// The provider that answers.
    pub provider: Provider,
    /// Keeps the fake server of `--mock-llm` alive.
    _mock: Option<MockServer>,
}

/// Why the assistant cannot answer without a key.
pub fn no_key(provider: &Provider) -> String {
    tr!(
        "Für „{name}“ ist kein API-Schlüssel hinterlegt. Ohne Schlüssel kann der Assistent nicht antworten.",
        "No API key is stored for \"{name}\". Without a key, the assistant can't answer.",
        name = provider.display_name()
    )
}

pub fn provider_kind(service: AiService) -> ProviderKind {
    match service {
        AiService::OpenRouter => ProviderKind::OpenRouter,
        AiService::OpenAi => ProviderKind::OpenAiCompatible,
        AiService::Anthropic => ProviderKind::Anthropic,
    }
}

fn base_url(p: &Provider) -> &str {
    if p.kind.has_base_url() { &p.base_url } else { "" }
}

fn active(cfg: &Assistant) -> Provider {
    cfg.active_provider().cloned().unwrap_or_default()
}

impl Backend {
    /// No client and no complaint (offscreen snapshots).
    pub fn none() -> Backend {
        Backend {
            client: None,
            problem: None,
            provider: Provider::default(),
            _mock: None,
        }
    }

    /// The active provider with its key from the Credential Manager. The
    /// key goes straight into `ApiKey`, which never prints it.
    pub fn from_config(cfg: &Assistant) -> Backend {
        let provider = active(cfg);
        let kind = provider_kind(provider.kind);
        let (client, problem) = match secrets::provider_key(&provider.id) {
            Ok(key) => match key.and_then(ApiKey::new) {
                None if kind.needs_key() => (None, Some(no_key(&provider))),
                key => (
                    Some(Client::new(ClientConfig::for_service(
                        kind,
                        base_url(&provider),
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
            provider,
            _mock: None,
        }
    }

    /// `--mock-llm`: a local server that streams canned answers through the
    /// same client code, in the wire format of the active provider.
    pub fn mock(opts: &Options, cfg: &Assistant) -> Backend {
        let provider = active(cfg);
        if opts.mock_no_key {
            return Backend {
                client: None,
                problem: Some(no_key(&provider)),
                provider,
                _mock: None,
            };
        }
        match MockServer::start(opts.mock_failure) {
            Ok(server) => {
                let cfg = ClientConfig::for_service(
                    provider_kind(provider.kind),
                    &server.base_url,
                    ApiKey::new("mock"),
                );
                Backend {
                    client: Some(Client::new(cfg)),
                    problem: None,
                    provider,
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
                provider,
                _mock: None,
            },
        }
    }

    /// Starts the provider's local server before a request, if it has one.
    pub fn prepare(&self, model: &str) -> Option<Prepare> {
        if self._mock.is_some() {
            return None;
        }
        match self.provider.local_server() {
            LocalServer::Foundry => {
                emberwick_models::foundry::loopback_port(&self.provider.base_url)?;
                Some(foundry_prepare(
                    self.provider.base_url.clone(),
                    provider_kind(self.provider.kind),
                    model.to_string(),
                ))
            }
            LocalServer::None => None,
        }
    }

    /// Whether the model runs on this computer: small and slow to read, so
    /// web results are kept short.
    pub fn is_local(&self) -> bool {
        self.provider.local_server() != LocalServer::None
            || (self.provider.kind == AiService::OpenAi
                && emberwick_models::foundry::loopback_port(&self.provider.base_url).is_some())
    }
}

/// Has the runtime start Foundry Local and load `model` (module `llm`), so one place starts
/// it for every program and its switch counts for the assistant too; the steps show as the
/// pill's status. Should the runtime serve Foundry on another address than the provider's,
/// the request goes there.
fn foundry_prepare(base_url: String, kind: ProviderKind, model: String) -> Prepare {
    Box::new(move |p: &Progress| {
        let fail = |e: emberwick_runtime_client::Error| {
            emberwick_net::Error::LocalServer(match e {
                emberwick_runtime_client::Error::Rpc { message, .. } => message,
                e => e.to_string(),
            })
        };
        let mut runtime = emberwick_runtime_client::Client::connect().map_err(fail)?;
        let _ = runtime.hello(emberwick_core::app::RUNTIME_CLIENT_NAME);
        let started = std::time::Instant::now();
        let result = runtime
            .call_with(method::LLM_ENDPOINT, serde_json::json!({ "model": model }), &mut |n| {
                if n.method == method::LLM_PROGRESS
                    && let Some(text) = n.params.get("message").and_then(serde_json::Value::as_str)
                {
                    p.status(text);
                }
            })
            .map_err(fail)?;
        let served = result["base_url"].as_str().unwrap_or(&base_url).to_string();
        let id = result["model"].as_str().map(str::to_string);
        info!("Lokales Sprachmodell bereit nach {} ms: {served}", started.elapsed().as_millis());
        let same = served.trim_end_matches('/').eq_ignore_ascii_case(base_url.trim_end_matches('/'));
        let client = (!same).then(|| Client::new(ClientConfig::for_service(kind, &served, None)));
        Ok(Prepared { client, model: id })
    })
}

/// The question's language (`de`, `en`), else the UI's.
pub fn question_lang(question: &str) -> i18n::Lang {
    emberwick_tts::lang::detect(question).unwrap_or_else(i18n::lang)
}

/// The search engine as configured, with its key or login. A missing key
/// or address falls back to Wikipedia, which needs neither.
pub fn search_engine(web: &Web) -> Engine {
    let secret = |name: &str| match secrets::get(name) {
        Ok(v) => v.filter(|v| !v.trim().is_empty()),
        Err(e) => {
            warn!("Schlüssel für die Websuche nicht lesbar: {e}");
            None
        }
    };
    let engine = match web.engine {
        SearchEngine::Wikipedia => Some(Engine::Wikipedia),
        SearchEngine::Searxng if web.searxng_url.trim().is_empty() => None,
        SearchEngine::Searxng => {
            let auth = match web.searxng_auth {
                CfgSearxngAuth::None => Some(SearxngAuth::None),
                CfgSearxngAuth::Basic => secret(secrets::SEARXNG_SECRET).map(|password| SearxngAuth::Basic {
                    user: web.searxng_user.trim().to_string(),
                    password,
                }),
                CfgSearxngAuth::Header => secret(secrets::SEARXNG_SECRET).map(|value| SearxngAuth::Header {
                    name: web.searxng_header.trim().to_string(),
                    value,
                }),
            };
            auth.map(|auth| Engine::Searxng {
                url: web.searxng_url.trim().to_string(),
                auth,
            })
        }
        SearchEngine::Brave => secret(secrets::BRAVE_API_KEY).map(|key| Engine::Brave { key }),
        SearchEngine::Tavily => secret(secrets::TAVILY_API_KEY).map(|key| Engine::Tavily { key }),
    };
    engine.unwrap_or_else(|| {
        info!("Suchmaschine {:?} nicht eingerichtet, suche in Wikipedia", web.engine);
        Engine::Wikipedia
    })
}

/// The web tools for one question; addresses in the question and the screen
/// text open without asking.
pub fn web_tools(web: &Web, lang: i18n::Lang, local: bool, allowed: &[&str]) -> WebTools {
    let engine = search_engine(web);
    let cfg = if local {
        WebConfig::compact(engine, lang.code())
    } else {
        WebConfig::new(engine, lang.code())
    };
    let tools = WebTools::new(cfg);
    for text in allowed {
        tools.allow_text(text);
    }
    tools
}

/// How the model gets its tools: the API's own, unless OpenRouter says the
/// model takes none. A server that refuses them anyway gets the text protocol
/// (see `emberwick_net::session`).
pub fn tool_mode(provider: &Provider, support: Option<&ImageSupport>) -> ToolMode {
    match provider.kind {
        AiService::OpenRouter if support.and_then(|s| s.tools) == Some(false) => ToolMode::Text,
        _ => ToolMode::Native,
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

/// The tariff the user entered for the provider.
pub fn user_tariff(p: &Provider) -> Option<Tariff> {
    let (input, output, cached_input) = p.user_prices()?.parsed()?;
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
    p: &Provider,
    service: &str,
    provider: Option<String>,
    model: &str,
    support: Option<&ImageSupport>,
) -> AnswerMeta {
    let tariff = match p.kind {
        AiService::OpenRouter => support.and_then(|s| s.tariff(p, model)),
        AiService::OpenAi | AiService::Anthropic => user_tariff(p),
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
pub fn is_key_problem(e: &emberwick_net::Error) -> bool {
    matches!(
        e,
        emberwick_net::Error::MissingApiKey(_) | emberwick_net::Error::Api { status: 401, .. }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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

        let mut cfg = Provider::default();
        assert_eq!(user_tariff(&cfg), None, "OpenRouter has no user prices");
        cfg.kind = AiService::Anthropic;
        assert_eq!(user_tariff(&cfg), None, "nothing entered");
        cfg.prices.input = "4".into();
        cfg.prices.output = "20,5".into();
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
        Option<emberwick_net::Usage>,
    ) {
        use emberwick_net::{ChatEvent, ChatSession};
        let opts = Options {
            mock_llm: true,
            ..Options::default()
        };
        let backend = Backend::mock(&opts, cfg);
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
        let u = super::super::history::usage(&usage.unwrap());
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
            super::super::history::usage(&usage.unwrap()),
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
            super::super::history::usage(&usage.unwrap()),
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
        let mut cfg = Provider::default();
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

        cfg.kind = AiService::Anthropic;
        let m = answer_meta(&cfg, "Anthropic", None, "claude-opus-5-6", Some(&support));
        assert_eq!(
            m.tariff, None,
            "the OpenRouter list does not price Anthropic"
        );
        cfg.prices.input = "4".into();
        cfg.prices.output = "20".into();
        let m = answer_meta(&cfg, "Anthropic", None, "claude-opus-5-6", None);
        assert_eq!(m.tariff.map(|t| t.source), Some(TariffSource::User));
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
    fn web_research_picks_engine_and_tool_mode() {
        let mut web = Web::default();
        assert_eq!(search_engine(&web), Engine::Wikipedia);
        web.engine = SearchEngine::Searxng;
        assert_eq!(search_engine(&web), Engine::Wikipedia, "no address yet");
        web.searxng_url = " https://suche.example.org ".into();
        assert_eq!(
            search_engine(&web),
            Engine::Searxng {
                url: "https://suche.example.org".into(),
                auth: SearxngAuth::None
            }
        );
        let mut p = Provider::default();
        let no_tools = ImageSupport {
            tools: Some(false),
            ..ImageSupport::default()
        };
        assert_eq!(tool_mode(&p, None), ToolMode::Native);
        assert_eq!(tool_mode(&p, Some(&no_tools)), ToolMode::Text);
        p.kind = AiService::Anthropic;
        assert_eq!(tool_mode(&p, None), ToolMode::Native);
        assert_eq!(tool_mode(&p, Some(&no_tools)), ToolMode::Native, "OpenRouter's list says nothing about Claude");
        assert_eq!(question_lang("What is the capital of Australia?"), i18n::Lang::En);
        assert_eq!(question_lang("Wie heißt die Hauptstadt von Australien?"), i18n::Lang::De);
    }

    #[test]
    fn local_servers_count_as_local() {
        let backend = |p: Provider| Backend {
            client: None,
            problem: None,
            provider: p,
            _mock: None,
        };
        let foundry = Provider::from_preset(emberwick_core::config::Preset::FoundryLocal, "openai-2");
        assert!(backend(foundry.clone()).is_local());
        assert!(backend(foundry).prepare("phi-4-mini").is_some());
        let lm = Provider::from_preset(emberwick_core::config::Preset::LmStudio, "openai-3");
        assert!(backend(lm.clone()).is_local());
        assert!(backend(lm).prepare("x").is_none(), "LM Studio runs by itself");
        assert!(!backend(Provider::default()).is_local());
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
