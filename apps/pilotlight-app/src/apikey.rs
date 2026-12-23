//! API keys of the AI services: stored only in the Windows Credential Manager
//! (via pilotlight-store), one per service, shown only as a masked tail. A check
//! never costs anything: OpenRouter's `/key` endpoint, or the model list of
//! the other services.
//!
//! A key is read only to mask it or to send it to its service, and never logged.

use std::cell::RefCell;
use std::time::Duration;

use pilotlight_core::config::AiService;
use pilotlight_core::tr;
use pilotlight_net::{ApiKey, Client, ClientConfig, ProviderKind};
use pilotlight_store::secrets;

/// Development override of the credential names, so tests never touch the
/// real keys: OpenRouter's key is stored under this name, the others under
/// `<name>-<service>`.
pub const ENV_KEY_NAME: &str = "PILOTLIGHT_API_KEY_NAME";

pub const OPENROUTER_API: &str = "https://openrouter.ai/api/v1";

pub fn credential_name(service: AiService) -> String {
    match std::env::var(ENV_KEY_NAME)
        .ok()
        .filter(|n| !n.trim().is_empty())
    {
        Some(name) if service == AiService::OpenRouter => name,
        Some(name) => format!("{name}-{}", service.as_str()),
        None => secrets::api_key_name(service).to_string(),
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

pub fn status(service: AiService) -> Result<KeyStatus, String> {
    let key = secrets::get(&credential_name(service)).map_err(|e| e.to_string())?;
    Ok(match key.filter(|k| !k.trim().is_empty()) {
        Some(k) => KeyStatus {
            stored: true,
            masked: mask(&k),
        },
        None => KeyStatus::default(),
    })
}

/// Stores a key. Returns a hint if it does not look like a key of the service.
pub fn store(service: AiService, key: &str) -> Result<Option<String>, String> {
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
    secrets::set(&credential_name(service), key).map_err(|e| e.to_string())?;
    let prefix = match service {
        AiService::OpenRouter => Some("sk-or-"),
        AiService::Anthropic => Some("sk-ant-"),
        AiService::OpenAi => None,
    };
    Ok(prefix.filter(|p| !key.starts_with(p)).map(|p| {
        tr!(
            "Gespeichert. Schlüssel von {service} beginnen normalerweise mit „{p}“.",
            "Saved. {service} keys usually start with \"{p}\".",
            service = service.label(),
            p = p
        )
    }))
}

pub fn remove(service: AiService) -> Result<bool, String> {
    secrets::delete(&credential_name(service)).map_err(|e| e.to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub enum Check {
    Valid(String),
    Rejected(String),
    Failed(String),
}

/// Checks the stored key; `base_url` is the compatible service's address.
pub fn check_stored(service: AiService, base_url: &str) -> Check {
    let key = match secrets::get(&credential_name(service)) {
        Ok(k) => k.filter(|k| !k.trim().is_empty()),
        Err(e) => return Check::Failed(e.to_string()),
    };
    match (service, key) {
        (AiService::OpenRouter, Some(key)) => check_key(&key, OPENROUTER_API),
        // Local servers need no key, so the address alone can be checked.
        (AiService::OpenAi, key) => check_by_models(service, base_url, key),
        (AiService::Anthropic, Some(key)) => check_by_models(service, "", Some(key)),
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
        Err(pilotlight_net::Error::Api {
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
    let amount = pilotlight_core::i18n::fixed(v, 2);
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
    static CARDS: RefCell<[Card; 3]> = RefCell::new(Default::default());
}

fn index(service: AiService) -> usize {
    AiService::ALL
        .iter()
        .position(|s| *s == service)
        .unwrap_or(0)
}

fn service_from(key: &str) -> Option<AiService> {
    AiService::ALL.iter().copied().find(|s| s.as_str() == key)
}

fn with_card<R>(service: AiService, f: impl FnOnce(&mut Card) -> R) -> R {
    CARDS.with(|c| f(&mut c.borrow_mut()[index(service)]))
}

/// Fills a key card row (kind 9) of the settings page.
pub fn fill_row(row: &mut SettingRow, service: AiService) {
    let card = with_card(service, |c| c.clone());
    row.kind = 9;
    row.key = service.as_str().into();
    row.label = match service {
        AiService::OpenRouter => tr!("OpenRouter-API-Schlüssel", "OpenRouter API key"),
        AiService::OpenAi => tr!("API-Schlüssel des Dienstes", "Service API key"),
        AiService::Anthropic => tr!("Anthropic-API-Schlüssel", "Anthropic API key"),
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
    } else if service == AiService::OpenAi {
        tr!(
            "Kein Schlüssel hinterlegt. Lokale Server wie LM Studio oder Ollama brauchen keinen.",
            "No key stored. Local servers such as LM Studio or Ollama don't need one."
        )
        .into()
    } else {
        tr!(
            "Kein Schlüssel hinterlegt. Ohne Schlüssel kann der Assistent nicht antworten.",
            "No key stored. Without a key, the assistant can't answer."
        )
        .into()
    }
    .into();
    row.placeholder = match service {
        AiService::OpenRouter => "sk-or-v1-…",
        AiService::OpenAi => tr!("Schlüssel des Dienstes", "Service key"),
        AiService::Anthropic => "sk-ant-…",
    }
    .into();
    row.note = card.message.as_str().into();
    row.note_kind = card.kind;
    row.busy = card.busy;
    row.can_check = card.status.stored || service == AiService::OpenAi;
}

pub fn init(ui: &AppWindow) {
    for service in AiService::ALL {
        load_status(*service);
    }
    let state = ui.global::<SettingsState>();
    let w = ui.as_weak();
    state.on_key_save(move |which, text| {
        let ui = w.unwrap();
        let Some(service) = service_from(&which) else {
            return;
        };
        match store(service, &text) {
            Ok(hint) => {
                load_status(service);
                set_message(service, "", 0);
                match hint {
                    Some(h) => ui::toast(&ui, &h, Severity::Warning),
                    None => ui::toast(
                        &ui,
                        tr!("API-Schlüssel gespeichert.", "API key saved."),
                        Severity::Success,
                    ),
                }
            }
            Err(e) => set_message(service, &e, 2),
        }
    });
    let w = ui.as_weak();
    state.on_key_remove(move |which| {
        let Some(service) = service_from(&which) else {
            return;
        };
        ui::confirm(
            &w.unwrap(),
            tr!("API-Schlüssel entfernen?", "Remove API key?"),
            &tr!(
                "Der Schlüssel für {service} wird aus der Windows-Anmeldeinformationsverwaltung gelöscht.",
                "The key for {service} will be deleted from Windows Credential Manager.",
                service = service.label()
            ),
            tr!("Entfernen", "Remove"),
            &format!("remove-key:{}", service.as_str()),
        );
    });
    let w = ui.as_weak();
    state.on_key_check(move |which| {
        let ui = w.unwrap();
        let Some(service) = service_from(&which) else {
            return;
        };
        if with_card(service, |c| std::mem::replace(&mut c.busy, true)) {
            return;
        }
        crate::settings::refresh_keys();
        let base_url = crate::settings::text_value("assistant.openai.base_url");
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let result = check_stored(service, &base_url);
            let _ = weak.upgrade_in_event_loop(move |_| {
                with_card(service, |c| c.busy = false);
                match result {
                    Check::Valid(t) => set_message(service, &t, 1),
                    Check::Rejected(t) | Check::Failed(t) => set_message(service, &t, 2),
                }
            });
        });
    });
}

/// Called after the user confirmed the remove dialog; `which` is the
/// service's TOML name.
pub fn remove_confirmed(ui: &AppWindow, which: &str) {
    let Some(service) = service_from(which) else {
        return;
    };
    match remove(service) {
        Ok(_) => {
            load_status(service);
            set_message(service, "", 0);
            ui::toast(
                ui,
                tr!("API-Schlüssel entfernt.", "API key removed."),
                Severity::Info,
            );
        }
        Err(e) => set_message(service, &e, 2),
    }
}

fn load_status(service: AiService) {
    let (status, problem) = match status(service) {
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
    with_card(service, |c| {
        c.status = status;
        if let Some(p) = problem {
            c.message = p;
            c.kind = 2;
        }
    });
}

fn set_message(service: AiService, text: &str, kind: i32) {
    with_card(service, |c| {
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
    fn credential_names_per_service() {
        // Without the override the names come from pilotlight-store; OpenRouter's is
        // the one older versions used.
        if std::env::var(ENV_KEY_NAME).is_err() {
            assert_eq!(credential_name(AiService::OpenRouter), "openrouter-api-key");
            assert_eq!(credential_name(AiService::Anthropic), "anthropic-api-key");
            assert_eq!(
                credential_name(AiService::OpenAi),
                "openai-compatible-api-key"
            );
        }
    }

    #[test]
    fn store_and_remove_use_the_test_credential() {
        // A test-only name; the real key is never read.
        let name = format!("test-pilotlight-app-{}", std::process::id());
        secrets::set(&name, "sk-or-v1-placeholder-0000").unwrap();
        let read = secrets::get(&name).unwrap().unwrap();
        assert_eq!(mask(&read), "••••••••0000");
        assert!(secrets::delete(&name).unwrap());
        assert_eq!(secrets::get(&name).unwrap(), None);
    }
}
