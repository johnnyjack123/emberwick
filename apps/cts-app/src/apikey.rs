//! The OpenRouter API key: stored only in the Windows Credential Manager (via
//! cts-store), shown only as a masked tail, checked against OpenRouter's `/key`
//! endpoint (which costs nothing).
//!
//! The key is read only to mask it or to send it to OpenRouter, and never logged.

use std::time::Duration;

use cts_store::secrets;

/// Development override of the credential name, so tests never touch the real key.
pub const ENV_KEY_NAME: &str = "CTS_API_KEY_NAME";

pub const OPENROUTER_API: &str = "https://openrouter.ai/api/v1";

pub fn credential_name() -> String {
    std::env::var(ENV_KEY_NAME)
        .ok()
        .filter(|n| !n.trim().is_empty())
        .unwrap_or_else(|| secrets::OPENROUTER_API_KEY.to_string())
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

pub fn status() -> Result<KeyStatus, String> {
    let key = secrets::get(&credential_name()).map_err(|e| e.to_string())?;
    Ok(match key.filter(|k| !k.trim().is_empty()) {
        Some(k) => KeyStatus {
            stored: true,
            masked: mask(&k),
        },
        None => KeyStatus::default(),
    })
}

/// Stores a key. Returns a hint if it does not look like an OpenRouter key.
pub fn store(key: &str) -> Result<Option<String>, String> {
    let key = key.trim();
    if key.is_empty() {
        return Err("Bitte einen Schlüssel eingeben.".into());
    }
    if key.chars().any(char::is_whitespace) {
        return Err("Der Schlüssel darf keine Leerzeichen enthalten.".into());
    }
    secrets::set(&credential_name(), key).map_err(|e| e.to_string())?;
    Ok((!key.starts_with("sk-or-"))
        .then(|| "Gespeichert. OpenRouter-Schlüssel beginnen normalerweise mit „sk-or-“.".to_string()))
}

pub fn remove() -> Result<bool, String> {
    secrets::delete(&credential_name()).map_err(|e| e.to_string())
}

#[derive(Clone, Debug, PartialEq)]
pub enum Check {
    Valid(String),
    Rejected(String),
    Failed(String),
}

/// Checks the stored key.
pub fn check_stored() -> Check {
    match secrets::get(&credential_name()) {
        Ok(Some(key)) if !key.trim().is_empty() => check_key(&key, OPENROUTER_API),
        Ok(_) => Check::Failed("Es ist kein Schlüssel hinterlegt.".into()),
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
    format!("{v:.2} $").replace('.', ",")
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
            return Check::Failed(format!(
                "Keine Verbindung zu OpenRouter: {}",
                crate::http::describe(&e)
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
                return Check::Valid("Der Schlüssel ist gültig.".into());
            };
            let mut text = String::from("Der Schlüssel ist gültig.");
            if let Some(usage) = info.data.usage {
                text.push_str(&format!(" Bisher verbraucht: {}", dollars(usage)));
                match info.data.limit {
                    Some(limit) => text.push_str(&format!(" von {}.", dollars(limit))),
                    None => text.push('.'),
                }
            }
            if info.data.is_free_tier == Some(true) {
                text.push_str(" Kostenloses Kontingent.");
            }
            Check::Valid(text)
        }
        401 | 403 => Check::Rejected(
            "OpenRouter hat den Schlüssel abgelehnt. Er ist ungültig oder wurde gelöscht.".into(),
        ),
        429 => Check::Failed("Zu viele Anfragen. Bitte kurz warten und erneut prüfen.".into()),
        s => Check::Failed(format!("OpenRouter antwortet mit HTTP {s}.")),
    }
}

// ---------------------------------------------------------------------------
// UI
// ---------------------------------------------------------------------------

use slint::{ComponentHandle, SharedString};

use crate::ui::{self, Severity};
use crate::{AppWindow, SettingsState};

pub fn init(ui: &AppWindow) {
    show_status(ui);
    let state = ui.global::<SettingsState>();
    let w = ui.as_weak();
    state.on_key_save(move |text| {
        let ui = w.unwrap();
        match store(&text) {
            Ok(hint) => {
                show_status(&ui);
                set_message(&ui, "", 0);
                match hint {
                    Some(h) => ui::toast(&ui, &h, Severity::Warning),
                    None => ui::toast(&ui, "API-Schlüssel gespeichert.", Severity::Success),
                }
            }
            Err(e) => set_message(&ui, &e, 2),
        }
    });
    let w = ui.as_weak();
    state.on_key_remove(move || {
        ui::confirm(
            &w.unwrap(),
            "API-Schlüssel entfernen?",
            "Der Schlüssel wird aus der Windows-Anmeldeinformationsverwaltung gelöscht. Ohne Schlüssel kann der Assistent nicht antworten.",
            "Entfernen",
            "remove-key",
        );
    });
    let w = ui.as_weak();
    state.on_key_check(move || {
        let ui = w.unwrap();
        let state = ui.global::<SettingsState>();
        if state.get_key_busy() {
            return;
        }
        state.set_key_busy(true);
        let weak = ui.as_weak();
        std::thread::spawn(move || {
            let result = check_stored();
            let _ = weak.upgrade_in_event_loop(move |ui| {
                ui.global::<SettingsState>().set_key_busy(false);
                match result {
                    Check::Valid(t) => set_message(&ui, &t, 1),
                    Check::Rejected(t) | Check::Failed(t) => set_message(&ui, &t, 2),
                }
            });
        });
    });
}

/// Called after the user confirmed the remove dialog.
pub fn remove_confirmed(ui: &AppWindow) {
    match remove() {
        Ok(_) => {
            show_status(ui);
            set_message(ui, "", 0);
            ui::toast(ui, "API-Schlüssel entfernt.", Severity::Info);
        }
        Err(e) => set_message(ui, &e, 2),
    }
}

fn show_status(ui: &AppWindow) {
    let state = ui.global::<SettingsState>();
    match status() {
        Ok(s) => {
            state.set_key_stored(s.stored);
            state.set_key_masked(s.masked.into());
        }
        Err(e) => {
            state.set_key_stored(false);
            state.set_key_masked(SharedString::new());
            set_message(ui, &format!("Anmeldeinformationen nicht lesbar: {e}"), 2);
        }
    }
}

fn set_message(ui: &AppWindow, text: &str, kind: i32) {
    let state = ui.global::<SettingsState>();
    state.set_key_status(text.into());
    state.set_key_status_kind(kind);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    /// One-shot HTTP server answering with `status` and `body`; returns the base
    /// URL and the request it received.
    fn serve(status: &'static str, body: &'static str) -> (String, std::thread::JoinHandle<String>) {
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
        let (base, req) = serve("401 Unauthorized", r#"{"error":{"code":401,"message":"No auth"}}"#);
        assert!(matches!(check_key("sk-or-v1-invalid", &base), Check::Rejected(_)));
        let req = req.join().unwrap();
        assert!(req.starts_with("GET /api/v1/key "));
        assert!(req.to_ascii_lowercase().contains("authorization: bearer sk-or-v1-invalid"));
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
        assert!(matches!(check_key("k", "http://127.0.0.1:9/api/v1"), Check::Failed(_)));
    }

    #[test]
    fn store_and_remove_use_the_test_credential() {
        // A test-only name; the real key is never read.
        let name = format!("test-cts-app-{}", std::process::id());
        secrets::set(&name, "sk-or-v1-placeholder-0000").unwrap();
        let read = secrets::get(&name).unwrap().unwrap();
        assert_eq!(mask(&read), "••••••••0000");
        assert!(secrets::delete(&name).unwrap());
        assert_eq!(secrets::get(&name).unwrap(), None);
    }
}
