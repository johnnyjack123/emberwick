//! Which provider answers, with its client and key: the chosen one, or the local one the
//! user picked for when the computer has no internet (`assistant.offline_provider`).

use std::any::Any;

use emberwick_core::config::{AiService, Assistant, Config, LocalServer, Provider};
use emberwick_core::{info, tr, warn};
use emberwick_net::{ApiKey, Client, ClientConfig, Prepare, Prepared, Progress, ProviderKind};
use emberwick_runtime_client::protocol::method;
use emberwick_store::secrets;

/// The client, or why there is none.
pub struct Backend {
    pub client: Option<Client>,
    /// Shown instead of answers while there is no client.
    pub problem: Option<String>,
    /// The provider that answers.
    pub provider: Provider,
    /// Set when a local provider answers because there is no internet: the name of the
    /// chosen one, for the line that says so.
    pub offline_instead_of: Option<String>,
    /// Kept alive with the client (the fake server of `--mock-llm`).
    _keep: Option<Box<dyn Any + Send>>,
    /// A fixed client: no local server to start before a request.
    fixed: bool,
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

/// The chosen provider, else the first; a default one for an empty list.
pub fn active(cfg: &Assistant) -> Provider {
    cfg.active_provider().cloned().unwrap_or_default()
}

/// Whether the provider runs on this computer (Foundry Local, LM Studio, Ollama).
pub fn runs_here(p: &Provider) -> bool {
    p.local_server() != LocalServer::None
        || (p.kind == AiService::OpenAi && emberwick_models::foundry::loopback_port(&p.base_url).is_some())
}

/// Whether the provider needs the internet: the cloud services always, a compatible
/// server unless it is on this computer or in the local network.
pub fn needs_internet(p: &Provider) -> bool {
    match p.kind {
        AiService::OpenRouter | AiService::Anthropic => true,
        AiService::OpenAi => !runs_here(p) && !in_local_network(&p.base_url),
    }
}

/// A private address, a `.local`/`.lan` name or a name without dots (`http://nas:1234`).
fn in_local_network(url: &str) -> bool {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let host = match host.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or(""),
        None => host.rsplit_once(':').map_or(host, |(h, _)| h),
    };
    let host = host.to_ascii_lowercase();
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return match ip {
            std::net::IpAddr::V4(v4) => v4.is_private() || v4.is_loopback() || v4.is_link_local(),
            std::net::IpAddr::V6(v6) => {
                v6.is_loopback() || (v6.segments()[0] & 0xfe00) == 0xfc00 || (v6.segments()[0] & 0xffc0) == 0xfe80
            }
        };
    }
    !host.is_empty() && (!host.contains('.') || host.ends_with(".local") || host.ends_with(".lan"))
}

/// Whether `p` may answer without internet now: it runs on this computer, and for
/// Foundry Local the runtime's module `llm` is on.
pub fn available_offline(cfg: &Config, p: &Provider) -> bool {
    runs_here(p) && (p.local_server() != LocalServer::Foundry || cfg.runtime.llm.enabled)
}

/// The provider picked for answering without internet, if it may answer now.
pub fn offline_provider(cfg: &Config) -> Option<&Provider> {
    let id = cfg.assistant.offline_provider.trim();
    if id.is_empty() {
        return None;
    }
    cfg.assistant.providers.iter().find(|p| p.id == id && available_offline(cfg, p))
}

/// Whether Windows sees a way to the internet; `None` when it can't tell. Asks the
/// network status Windows keeps anyway, so it costs no request.
pub fn online() -> Option<bool> {
    use windows::Win32::NetworkManagement::IpHelper::GetNetworkConnectivityHint;
    use windows::Win32::Networking::WinSock::{
        NL_NETWORK_CONNECTIVITY_HINT, NetworkConnectivityLevelHintConstrainedInternetAccess,
        NetworkConnectivityLevelHintInternetAccess, NetworkConnectivityLevelHintLocalAccess,
        NetworkConnectivityLevelHintNone,
    };
    let mut hint = NL_NETWORK_CONNECTIVITY_HINT::default();
    // SAFETY: plain query into a local struct.
    let err = unsafe { GetNetworkConnectivityHint(&mut hint) };
    if err.is_err() {
        return None;
    }
    let level = hint.ConnectivityLevel;
    if level == NetworkConnectivityLevelHintInternetAccess {
        Some(true)
    } else if [
        NetworkConnectivityLevelHintNone,
        NetworkConnectivityLevelHintLocalAccess,
        // A captive portal lets nothing through until someone signs in.
        NetworkConnectivityLevelHintConstrainedInternetAccess,
    ]
    .contains(&level)
    {
        Some(false)
    } else {
        None
    }
}

/// The provider for the next question: the chosen one, or the one picked for answering
/// without internet while `online` says there is none. The second value names the chosen
/// provider when it was swapped.
pub fn pick(cfg: &Config, online: Option<bool>) -> (Provider, Option<String>) {
    let chosen = active(&cfg.assistant);
    if online == Some(false)
        && needs_internet(&chosen)
        && let Some(local) = offline_provider(cfg)
    {
        return (local.clone(), Some(chosen.display_name().to_string()));
    }
    (chosen, None)
}

impl Backend {
    /// No client and no complaint (offscreen snapshots).
    pub fn none() -> Backend {
        Backend::fixed(Provider::default(), None, None, None)
    }

    /// A client made elsewhere (`--mock-llm`), kept as it is.
    pub fn fixed(
        provider: Provider,
        client: Option<Client>,
        problem: Option<String>,
        keep: Option<Box<dyn Any + Send>>,
    ) -> Backend {
        Backend { client, problem, provider, offline_instead_of: None, _keep: keep, fixed: true }
    }

    /// The chosen provider, with its key.
    pub fn from_config(cfg: &Assistant) -> Backend {
        Backend::for_provider(active(cfg))
    }

    /// The provider for the next question (see [`pick`]); asks Windows whether there is
    /// internet only when it matters.
    pub fn for_question(cfg: &Config) -> Backend {
        let chosen = active(&cfg.assistant);
        let ask = needs_internet(&chosen) && offline_provider(cfg).is_some();
        let net = if ask { online() } else { None };
        let (provider, instead_of) = pick(cfg, net);
        if let Some(name) = &instead_of {
            info!("Kein Internet: {} antwortet statt {name}", provider.display_name());
        }
        let mut b = Backend::for_provider(provider);
        b.offline_instead_of = instead_of;
        b
    }

    /// `provider` with its key from the Credential Manager. The key goes straight into
    /// `ApiKey`, which never prints it.
    pub fn for_provider(provider: Provider) -> Backend {
        let kind = provider_kind(provider.kind);
        let (client, problem) = match secrets::provider_key(&provider.id) {
            Ok(key) => match key.and_then(ApiKey::new) {
                None if kind.needs_key() => (None, Some(no_key(&provider))),
                key => (Some(Client::new(ClientConfig::for_service(kind, base_url(&provider), key))), None),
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
        Backend { client, problem, provider, offline_instead_of: None, _keep: None, fixed: false }
    }

    /// Starts the provider's local server before a request, if it has one.
    pub fn prepare(&self, model: &str) -> Option<Prepare> {
        if self.fixed {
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

    /// A client made elsewhere, which no setting changes.
    pub fn is_fixed(&self) -> bool {
        self.fixed
    }

    /// Whether the model runs on this computer: small and slow to read, so web results
    /// are kept short.
    pub fn is_local(&self) -> bool {
        runs_here(&self.provider)
    }

    /// The line that says a local model answers because there is no internet.
    pub fn offline_note(&self) -> Option<String> {
        self.offline_instead_of.as_ref().map(|chosen| {
            tr!(
                "Kein Internet: Es antwortet „{local}“ auf diesem Gerät statt „{chosen}“.",
                "No internet: \"{local}\" on this device answers instead of \"{chosen}\".",
                local = self.provider.display_name(),
                chosen = chosen
            )
        })
    }
}

/// Has the runtime start Foundry Local and load `model` (module `llm`), so one place starts
/// it for every program and its switch counts for the assistant too; the steps show as
/// status. Should the runtime serve Foundry on another address than the provider's, the
/// request goes there.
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

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_core::config::Preset;

    fn backend(p: Provider) -> Backend {
        Backend { client: None, problem: None, provider: p, offline_instead_of: None, _keep: None, fixed: false }
    }

    #[test]
    fn local_servers_count_as_local() {
        let foundry = Provider::from_preset(Preset::FoundryLocal, "openai-2");
        assert!(backend(foundry.clone()).is_local());
        assert!(backend(foundry).prepare("phi-4-mini").is_some());
        let lm = Provider::from_preset(Preset::LmStudio, "openai-3");
        assert!(backend(lm.clone()).is_local());
        assert!(backend(lm).prepare("x").is_none(), "LM Studio runs by itself");
        assert!(!backend(Provider::default()).is_local());
        let mut fixed = Backend::fixed(Provider::from_preset(Preset::FoundryLocal, "f"), None, None, None);
        assert!(fixed.prepare("m").is_none(), "a fixed client starts nothing");
        fixed.offline_instead_of = None;
    }

    #[test]
    fn only_services_outside_the_house_need_the_internet() {
        let mut p = Provider::new(AiService::OpenAi, "openai");
        for (url, needs) in [
            ("https://api.openai.com/v1", true),
            ("http://127.0.0.1:5273/v1", false),
            ("http://localhost:1234/v1", false),
            ("http://192.168.1.20:1234/v1", false),
            ("http://10.0.0.5/v1", false),
            ("http://[fd00::5]:8080/v1", false),
            ("http://nas:11434/v1", false),
            ("http://server.local/v1", false),
            ("https://user@llm.example.org:8443/v1", true),
        ] {
            p.base_url = url.into();
            assert_eq!(needs_internet(&p), needs, "{url}");
        }
        assert!(needs_internet(&Provider::default()), "OpenRouter");
        assert!(needs_internet(&Provider::new(AiService::Anthropic, "anthropic")));
    }

    #[test]
    fn without_internet_the_picked_local_provider_answers() {
        let mut cfg = Config::default();
        let cloud = cfg.assistant.providers[0].clone();
        let lm = Provider::from_preset(Preset::LmStudio, "openai-2");
        let foundry = Provider::from_preset(Preset::FoundryLocal, "openai-3");
        cfg.assistant.providers.extend([foundry.clone(), lm.clone()]);
        let name = |(p, why): (Provider, Option<String>)| (p.id, why);

        // Off by default.
        assert_eq!(name(pick(&cfg, Some(false))), (cloud.id.clone(), None));
        cfg.assistant.offline_provider = foundry.id.clone();
        assert_eq!(name(pick(&cfg, Some(true))), (cloud.id.clone(), None));
        assert_eq!(name(pick(&cfg, None)), (cloud.id.clone(), None), "unknown: try the chosen one");
        assert_eq!(
            name(pick(&cfg, Some(false))),
            (foundry.id.clone(), Some(cloud.display_name().to_string()))
        );
        // Foundry Local is off in the runtime: no switch.
        cfg.runtime.llm.enabled = false;
        assert_eq!(name(pick(&cfg, Some(false))).0, cloud.id);
        cfg.assistant.offline_provider = lm.id.clone();
        assert_eq!(name(pick(&cfg, Some(false))).0, lm.id);
        // A cloud provider can't be picked, nor one that is gone.
        cfg.assistant.offline_provider = cloud.id.clone();
        assert_eq!(name(pick(&cfg, Some(false))).0, cloud.id);
        cfg.assistant.offline_provider = "gone".into();
        assert_eq!(name(pick(&cfg, Some(false))).0, cloud.id);
        // A local provider chosen anyway stays.
        cfg.assistant.offline_provider = foundry.id.clone();
        cfg.assistant.active = lm.id.clone();
        assert_eq!(name(pick(&cfg, Some(false))), (lm.id.clone(), None));
    }

    #[test]
    fn the_offline_note_names_both() {
        let _de = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let mut b = backend(Provider::from_preset(Preset::FoundryLocal, "f"));
        assert_eq!(b.offline_note(), None);
        b.offline_instead_of = Some("OpenRouter".into());
        let note = b.offline_note().unwrap();
        assert!(note.starts_with("Kein Internet: Es antwortet „Foundry Local“"), "{note}");
        assert!(note.ends_with("statt „OpenRouter“."), "{note}");
    }

    #[test]
    fn the_network_status_answers_without_waiting() {
        let started = std::time::Instant::now();
        let _ = online();
        assert!(started.elapsed() < std::time::Duration::from_millis(500));
    }
}
