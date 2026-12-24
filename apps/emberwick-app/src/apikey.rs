//! API keys of the AI providers and the search engines: stored only in the
//! Windows Credential Manager (via emberwick-store), one per provider, shown only
//! as a masked tail. A check never costs anything: OpenRouter's `/key` endpoint,
//! or the model list of the other services. Search keys are not checked: every
//! search counts against the quota.
//!
//! A key is read only to mask it or to send it to its service, and never logged.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::Duration;

use emberwick_core::config::{AiService, Provider};
use emberwick_core::tr;
use emberwick_net::{ApiKey, Client, ClientConfig, ProviderKind};
use emberwick_store::secrets;

/// Development override of the credential names, so tests never touch the
/// real keys: the `openrouter` provider's key is stored under this name, the
/// others under `<name>-<id>`.
pub const ENV_KEY_NAME: &str = "EMBERWICK_API_KEY_NAME";

pub const OPENROUTER_API: &str = "https://openrouter.ai/api/v1";

/// Whose key a card holds.
#[derive(Clone, Debug, PartialEq)]
pub enum Slot {
    Provider(Provider),
    Brave,
    Tavily,
    /// Password or header value of the user's SearXNG.
    Searxng,
}

impl Slot {
    /// The card's row key: `provider:<id>`, `brave`, `tavily` or `searxng`.
    pub fn key(&self) -> String {
        match self {
            Slot::Provider(p) => format!("provider:{}", p.id),
            Slot::Brave => "brave".into(),
            Slot::Tavily => "tavily".into(),
            Slot::Searxng => "searxng".into(),
        }
    }

    /// The slot of a row key; `provider` looks up the provider by id.
    pub fn parse(key: &str, provider: impl FnOnce(&str) -> Option<Provider>) -> Option<Slot> {
        match key {
            "brave" => Some(Slot::Brave),
            "tavily" => Some(Slot::Tavily),
            "searxng" => Some(Slot::Searxng),
            _ => provider(key.strip_prefix("provider:")?).map(Slot::Provider),
        }
    }

    fn name(&self) -> String {
        match self {
            Slot::Provider(p) => p.display_name().to_string(),
            Slot::Brave => "Brave Search".into(),
            Slot::Tavily => "Tavily".into(),
            Slot::Searxng => "SearXNG".into(),
        }
    }

    /// Search keys are not checked: a test search would count against the quota.
    fn checkable(&self) -> bool {
        matches!(self, Slot::Provider(_))
    }
}

pub fn credential_name(slot: &Slot) -> String {
    let base = match slot {
        Slot::Provider(p) => p.id.clone(),
        Slot::Brave => secrets::BRAVE_API_KEY.into(),
        Slot::Tavily => secrets::TAVILY_API_KEY.into(),
        Slot::Searxng => secrets::SEARXNG_SECRET.into(),
    };
    match std::env::var(ENV_KEY_NAME)
        .ok()
        .filter(|n| !n.trim().is_empty())
    {
        Some(name) if base == AiService::OpenRouter.as_str() => name,
        Some(name) => format!("{name}-{base}"),
        None => match slot {
            Slot::Provider(p) => secrets::provider_key_name(&p.id),
            _ => base,
        },
    }
}

pub fn provider_kind(service: AiService) -> ProviderKind {
    match service {
        AiService::OpenRouter => ProviderKind::OpenRouter,
        AiService::OpenAi => ProviderKind::OpenAiCompatible,
        AiService::Anthropic => ProviderKind::Anthropic,
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct KeyStatus {
    pub stored: bool,
    pub masked: String,
}

/// At most the last four characters, and never more than a third of the key.
pub fn mask(key: &str) -> String {
    let chars: Vec<char> = key.trim().chars().collect();
    let tail = (chars.len() / 3).min(4);
    let shown: String = chars[chars.len() - tail..].iter().collect();
    format!("••••••••{shown}")
}

pub fn status(slot: &Slot) -> Result<KeyStatus, String> {
    let key = secrets::get(&credential_name(slot)).map_err(|e| e.to_string())?;
    Ok(match key.filter(|k| !k.trim().is_empty()) {
        Some(k) => KeyStatus {
            stored: true,
            masked: mask(&k),
        },
        None => KeyStatus::default(),
    })
}

/// Stores a key. Returns a hint if it does not look like a key of the service.
pub fn store(slot: &Slot, key: &str) -> Result<Option<String>, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err(tr!("Bitte einen Schlüssel eingeben.", "Please enter a key.").into());
    }
    if key.chars().any(char::is_whitespace) {
        return Err(tr!(
            "Der Schlüssel darf keine Leerzeichen enthalten.",
            "The key can't contain spaces."
        )
        .into());
    }
    secrets::set(&credential_name(slot), key).map_err(|e| e.to_string())?;
    let (prefix, service) = match slot {
        Slot::Provider(p) if p.kind == AiService::OpenRouter => (Some("sk-or-"), "OpenRouter"),
        Slot::Provider(p) if p.kind == AiService::Anthropic => (Some("sk-ant-"), "Anthropic"),
        Slot::Tavily => (Some("tvly-"), "Tavily"),
        _ => (None, ""),
    };
    Ok(prefix.filter(|p| !key.starts_with(p)).map(|p| {
        tr!(
            "Gespeichert. Schlüssel von {service} beginnen normalerweise mit „{p}“.",
            "Saved. {service} keys usually start with \"{p}\".",
            service = service,
            p = p
        )
    }))
}

pub fn remove(slot: &Slot) -> Result<bool, String> {
    secrets::delete(&credential_name(slot)).map_err(|e| e.to_string())
}

/// Deletes the key of a provider that was removed from the list and saved.
pub fn forget_provider(id: &str) {
    let slot = Slot::Provider(Provider {
        id: id.to_string(),
        ..Provider::default()
    });
    match remove(&slot) {
        Ok(_) => emberwick_core::info!("API-Schlüssel eines entfernten Anbieters gelöscht"),
        Err(e) => emberwick_core::warn!("API-Schlüssel nicht gelöscht: {e}"),
    }
    CARDS.with(|c| c.borrow_mut().remove(&slot.key()));
}

#[derive(Clone, Debug, PartialEq)]
pub enum Check {
    Valid(String),
    Rejected(String),
    Failed(String),
}

/// Checks the stored key of a provider at the address in its settings.
pub fn check_stored(slot: &Slot) -> Check {
    let Slot::Provider(p) = slot else {
        return Check::Failed(String::new());
    };
    let key = match secrets::get(&credential_name(slot)) {
        Ok(k) => k.filter(|k| !k.trim().is_empty()),
        Err(e) => return Check::Failed(e.to_string()),
    };
    match (p.kind, key) {
        (AiService::OpenRouter, Some(key)) => check_key(&key, OPENROUTER_API),
        // Local servers need no key, so the address alone can be checked.
        (AiService::OpenAi, key) => check_by_models(p.kind, &p.base_url, key),
        (AiService::Anthropic, Some(key)) => check_by_models(p.kind, "", Some(key)),
        (_, None) => {
            Check::Failed(tr!("Es ist kein Schlüssel hinterlegt.", "No key is stored.").into())
        }
    }
}

/// Lists the service's models: free, and proves address and key.
pub fn check_by_models(service: AiService, base_url: &str, key: Option<String>) -> Check {
    let mut cfg =
        ClientConfig::for_service(provider_kind(service), base_url, key.and_then(ApiKey::new));
    cfg.response_timeout = Duration::from_secs(20);
    let client = Client::new(cfg);
    let name = client.service().name.to_string();
    match client.list_models() {
        Ok(models) => Check::Valid(match models.len() {
            0 => tr!(
                "{name} ist erreichbar.",
                "{name} is reachable.",
                name = name
            ),
            1 => tr!(
                "{name} ist erreichbar, 1 Modell verfügbar.",
                "{name} is reachable, 1 model available.",
                name = name
            ),
            n => tr!(
                "{name} ist erreichbar, {n} Modelle verfügbar.",
                "{name} is reachable, {n} models available.",
                name = name,
                n = n
            ),
        }),
        Err(emberwick_net::Error::Api {
            status: 401 | 403, ..
        }) => Check::Rejected(tr!(
            "{name} hat den Schlüssel abgelehnt. Er ist ungültig oder wurde gelöscht.",
            "{name} rejected the key. It's invalid or was deleted.",
            name = name
        )),
        Err(e) => Check::Failed(e.to_string()),
    }
}

#[derive(serde::Deserialize)]
struct KeyEnvelope {
    data: KeyData,
}

#[derive(serde::Deserialize)]
struct KeyData {
    #[serde(default)]
    usage: Option<f64>,
    #[serde(default)]
    limit: Option<f64>,
    #[serde(default)]
    is_free_tier: Option<bool>,
}

fn dollars(v: f64) -> String {
    let amount = emberwick_core::i18n::fixed(v, 2);
    tr!("{amount} $", "${amount}", amount = amount)
}

/// `GET {base}/key` with the key; `base` is configurable for tests.
pub fn check_key(key: &str, base: &str) -> Check {
    let agent = crate::http::agent(Some(Duration::from_secs(20)));
    let url = format!("{}/key", base.trim_end_matches('/'));
    let response = agent
        .get(&url)
        .header("Authorization", &format!("Bearer {}", key.trim()))
        .header("Accept", "application/json")
        .call();
    let response = match response {
        Ok(r) => r,
        Err(e) => {
            return Check::Failed(tr!(
                "Keine Verbindung zu OpenRouter: {e}",
                "Can't connect to OpenRouter: {e}",
                e = crate::http::describe(&e)
            ));
        }
    };
    let status = response.status().as_u16();
    match status {
        200 => {
            let body = response
                .into_body()
                .into_with_config()
                .limit(64 * 1024)
                .read_to_string()
                .unwrap_or_default();
            let Ok(info) = serde_json::from_str::<KeyEnvelope>(&body) else {
                return Check::Valid(tr!("Der Schlüssel ist gültig.", "The key is valid.").into());
            };
            let mut text = String::from(tr!("Der Schlüssel ist gültig.", "The key is valid."));
            if let Some(usage) = info.data.usage {
                text.push_str(&tr!(
                    " Bisher verbraucht: {n}",
                    " Used so far: {n}",
                    n = dollars(usage)
                ));
                match info.data.limit {
                    Some(limit) => text.push_str(&tr!(" von {n}.", " of {n}.", n = dollars(limit))),
                    None => text.push('.'),
                }
            }
            if info.data.is_free_tier == Some(true) {
                text.push_str(tr!(" Kostenloses Kontingent.", " Free tier."));
            }
            Check::Valid(text)
        }
        401 | 403 => Check::Rejected(
            tr!(
                "OpenRouter hat den Schlüssel abgelehnt. Er ist ungültig oder wurde gelöscht.",
                "OpenRouter rejected the key. It's invalid or was deleted."
            )
            .into(),
        ),
        429 => Check::Failed(
            tr!(
                "Zu viele Anfragen. Bitte kurz warten und erneut prüfen.",
                "Too many requests. Wait a moment and check again."
            )
            .into(),
        ),
        s => Check::Failed(tr!(
            "OpenRouter antwortet mit HTTP {s}.",
            "OpenRouter responded with HTTP {s}.",
            s = s
        )),
    }
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

use slint::ComponentHandle;

use crate::ui::{self, Severity};
use crate::{AppWindow, SettingRow, SettingsState};

/// What a key card shows besides the key's status.
#[derive(Clone, Default)]
struct Card {
    status: KeyStatus,
    message: String,
    /// 0 neutral, 1 valid, 2 problem.
    kind: i32,
    busy: bool,
}

thread_local! {
    /// By [`Slot::key`].
    static CARDS: RefCell<HashMap<String, Card>> = RefCell::new(HashMap::new());
}

fn with_card<R>(slot: &Slot, f: impl FnOnce(&mut Card) -> R) -> R {
    let key = slot.key();
    let known = CARDS.with(|c| c.borrow().contains_key(&key));
    if !known {
        load_status(slot);
    }
    CARDS.with(|c| f(c.borrow_mut().entry(key).or_default()))
}

/// The slot of a card's row key, with the provider as currently edited.
fn slot_from(key: &str) -> Option<Slot> {
    Slot::parse(key, crate::settings::provider)
}

/// Fills a key card row (kind 9) of the settings page.
pub fn fill_row(row: &mut SettingRow, slot: &Slot) {
    let card = with_card(slot, |c| c.clone());
    row.kind = 9;
    row.key = slot.key().into();
    row.label = match slot {
        Slot::Provider(p) => match p.kind {
            AiService::OpenRouter => tr!("OpenRouter-API-Schlüssel", "OpenRouter API key").to_string(),
            AiService::Anthropic => tr!("Anthropic-API-Schlüssel", "Anthropic API key").to_string(),
            AiService::OpenAi => tr!(
                "API-Schlüssel für „{name}“",
                "API key for \"{name}\"",
                name = p.display_name()
            ),
        },
        Slot::Brave => tr!("API-Schlüssel für Brave Search", "Brave Search API key").into(),
        Slot::Tavily => tr!("API-Schlüssel für Tavily", "Tavily API key").into(),
        Slot::Searxng => tr!("Passwort oder Schlüssel für SearXNG", "SearXNG password or key").into(),
    }
    .into();
    row.checked = card.status.stored;
    row.text = card.status.masked.as_str().into();
    row.help = if card.status.stored {
        tr!(
            "Hinterlegt: {key}",
            "Stored: {key}",
            key = card.status.masked
        )
    } else {
        match slot {
            Slot::Provider(p) if p.kind == AiService::OpenAi => tr!(
                "Kein Schlüssel hinterlegt. Lokale Server wie Foundry Local, LM Studio oder Ollama brauchen keinen.",
                "No key stored. Local servers such as Foundry Local, LM Studio or Ollama don't need one."
            ),
            Slot::Provider(_) => tr!(
                "Kein Schlüssel hinterlegt. Ohne Schlüssel kann der Assistent nicht antworten.",
                "No key stored. Without a key, the assistant can't answer."
            ),
            Slot::Brave | Slot::Tavily | Slot::Searxng => tr!(
                "Nichts hinterlegt. Bis dahin sucht der Assistent in der Wikipedia.",
                "Nothing stored. Until then, the assistant searches Wikipedia."
            ),
        }
        .into()
    }
    .into();
    row.placeholder = match slot {
        Slot::Provider(p) if p.kind == AiService::OpenRouter => "sk-or-v1-…",
        Slot::Provider(p) if p.kind == AiService::Anthropic => "sk-ant-…",
        Slot::Tavily => "tvly-…",
        Slot::Searxng => tr!("Passwort oder Schlüssel", "Password or key"),
        _ => tr!("Schlüssel des Dienstes", "Service key"),
    }
    .into();
    // The card hides its check button for keys that cannot be checked for free.
    row.unit = if slot.checkable() { "" } else { "no-check" }.into();
    row.note = card.message.as_str().into();
    row.note_kind = card.kind;
    row.busy = card.busy;
    row.can_check = slot.checkable()
        && (card.status.stored || matches!(slot, Slot::Provider(p) if p.kind == AiService::OpenAi));
}

pub fn init(ui: &AppWindow) {
    let state = ui.global::<SettingsState>();
    let w = ui.as_weak();
    state.on_key_save(move |which, text| {
        let ui = w.unwrap();
        let Some(slot) = slot_from(&which) else {
            return;
        };
        match store(&slot, &text) {
            Ok(hint) => {
                load_status(&slot);
                set_message(&slot, "", 0);
                match hint {
                    Some(h) => ui::toast(&ui, &h, Severity::Warning),
                    None => ui::toast(
                        &ui,
                        tr!("API-Schlüssel gespeichert.", "API key saved."),
                        Severity::Success,
                    ),
                }
            }
            Err(e) => set_message(&slot, &e, 2),
        }
    });
    let w = ui.as_weak();
    state.on_key_remove(move |which| {
        let Some(slot) = slot_from(&which) else {
            return;
        };
        ui::confirm(
            &w.unwrap(),
            tr!("API-Schlüssel entfernen?", "Remove API key?"),
            &tr!(
                "Der Schlüssel für {service} wird aus der Windows-Anmeldeinformationsverwaltung gelöscht.",
                "The key for {service} will be deleted from Windows Credential Manager.",
                service = slot.name()
            ),
            tr!("Entfernen", "Remove"),
            &format!("remove-key:{}", slot.key()),
        );
    });
    let w = ui.as_weak();
    state.on_key_check(move |which| {
        let ui = w.unwrap();
        let Some(slot) = slot_from(&which).filter(Slot::checkable) else {
            return;
        };
        if with_card(&slot, |c| std::mem::replace(&mut c.busy, true)) {
            return;
        }
        crate::settings::refresh_keys();
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let result = check_stored(&slot);
            let _ = weak.upgrade_in_event_loop(move |_| {
                with_card(&slot, |c| c.busy = false);
                match result {
                    Check::Valid(t) => set_message(&slot, &t, 1),
                    Check::Rejected(t) | Check::Failed(t) => set_message(&slot, &t, 2),
                }
            });
        });
    });
}

/// Called after the user confirmed the remove dialog; `which` is the card's key.
pub fn remove_confirmed(ui: &AppWindow, which: &str) {
    let Some(slot) = slot_from(which) else {
        return;
    };
    match remove(&slot) {
        Ok(_) => {
            load_status(&slot);
            set_message(&slot, "", 0);
            ui::toast(
                ui,
                tr!("API-Schlüssel entfernt.", "API key removed."),
                Severity::Info,
            );
        }
        Err(e) => set_message(&slot, &e, 2),
    }
}

fn load_status(slot: &Slot) {
    let (status, problem) = match status(slot) {
        Ok(s) => (s, None),
        Err(e) => (
            KeyStatus::default(),
            Some(tr!(
                "Anmeldeinformationen nicht lesbar: {e}",
                "Can't read the credentials: {e}",
                e = e
            )),
        ),
    };
    CARDS.with(|c| {
        let mut cards = c.borrow_mut();
        let card = cards.entry(slot.key()).or_default();
        card.status = status;
        if let Some(p) = problem {
            card.message = p;
            card.kind = 2;
        }
    });
}

fn set_message(slot: &Slot, text: &str, kind: i32) {
    with_card(slot, |c| {
        c.message = text.to_string();
        c.kind = kind;
    });
    crate::settings::refresh_keys();
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// One-shot HTTP server answering with `status` and `body`; returns the base
    /// URL and the request it received.
    fn serve(
        status: &'static str,
        body: &'static str,
    ) -> (String, std::thread::JoinHandle<String>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/api/v1", listener.local_addr().unwrap());
        let handle = std::thread::spawn(move || {
            let (mut s, _) = listener.accept().unwrap();
            let mut buf = [0u8; 4096];
            let n = s.read(&mut buf).unwrap_or(0);
            let _ = write!(
                s,
                "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            String::from_utf8_lossy(&buf[..n]).into_owned()
        });
        (base, handle)
    }

    #[test]
    fn masks_show_at_most_four_characters() {
        assert_eq!(mask("sk-or-v1-0123456789abcdef"), "••••••••cdef");
        assert_eq!(mask("abcdef"), "••••••••ef");
        assert_eq!(mask("abc"), "••••••••c");
        assert_eq!(mask("ab"), "••••••••");
    }

    #[test]
    fn rejected_key_is_reported() {
        let (base, req) = serve(
            "401 Unauthorized",
            r#"{"error":{"code":401,"message":"No auth"}}"#,
        );
        assert!(matches!(
            check_key("sk-or-v1-invalid", &base),
            Check::Rejected(_)
        ));
        let req = req.join().unwrap();
        assert!(req.starts_with("GET /api/v1/key "));
        assert!(
            req.to_ascii_lowercase()
                .contains("authorization: bearer sk-or-v1-invalid")
        );
    }

    #[test]
    fn valid_key_reports_usage() {
        let (base, _) = serve(
            "200 OK",
            r#"{"data":{"label":"x","usage":1.5,"limit":10,"is_free_tier":false}}"#,
        );
        match check_key("sk-or-v1-good", &base) {
            Check::Valid(text) => assert!(text.contains("1,50 $ von 10,00 $"), "{text}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn unreachable_server_is_a_failure_not_a_rejection() {
        assert!(matches!(
            check_key("k", "http://127.0.0.1:9/api/v1"),
            Check::Failed(_)
        ));
    }

    #[test]
    fn other_services_are_checked_by_their_model_list() {
        let (base, req) = serve(
            "200 OK",
            r#"{"object":"list","data":[{"id":"qwen3-8b"},{"id":"qwen3-vl"}]}"#,
        );
        match check_by_models(AiService::OpenAi, &base, None) {
            Check::Valid(text) => assert!(text.ends_with("2 Modelle verfügbar."), "{text}"),
            other => panic!("{other:?}"),
        }
        let req = req.join().unwrap();
        assert!(req.starts_with("GET /api/v1/models "));
        assert!(!req.to_ascii_lowercase().contains("authorization"));

        let (base, _) = serve("401 Unauthorized", r#"{"error":{"message":"bad key"}}"#);
        assert!(matches!(
            check_by_models(AiService::OpenAi, &base, Some("sk-x".into())),
            Check::Rejected(_)
        ));
    }

    #[test]
    fn credential_names_per_provider_and_engine() {
        // Without the override the names come from emberwick-store; the first
        // provider of each kind keeps the name older versions used.
        let p = |kind, id: &str| Slot::Provider(Provider::new(kind, id));
        if std::env::var(ENV_KEY_NAME).is_err() {
            assert_eq!(credential_name(&p(AiService::OpenRouter, "openrouter")), "openrouter-api-key");
            assert_eq!(credential_name(&p(AiService::Anthropic, "anthropic")), "anthropic-api-key");
            assert_eq!(
                credential_name(&p(AiService::OpenAi, "openai")),
                "openai-compatible-api-key"
            );
            assert_eq!(credential_name(&p(AiService::OpenAi, "openai-2")), "provider-openai-2-api-key");
            assert_eq!(credential_name(&Slot::Brave), "web-brave-api-key");
        }
        let slot = p(AiService::OpenAi, "openai-2");
        assert_eq!(Slot::parse(&slot.key(), |id| (id == "openai-2").then(|| Provider::new(AiService::OpenAi, id))), Some(slot));
        assert_eq!(Slot::parse("tavily", |_| None), Some(Slot::Tavily));
        assert_eq!(Slot::parse("provider:gone", |_| None), None);
    }

    #[test]
    fn store_and_remove_use_the_test_credential() {
        // A test-only name; the real key is never read.
        let name = format!("test-emberwick-app-{}", std::process::id());
        secrets::set(&name, "sk-or-v1-placeholder-0000").unwrap();
        let read = secrets::get(&name).unwrap().unwrap();
        assert_eq!(mask(&read), "••••••••0000");
        assert!(secrets::delete(&name).unwrap());
        assert_eq!(secrets::get(&name).unwrap(), None);
    }
}
