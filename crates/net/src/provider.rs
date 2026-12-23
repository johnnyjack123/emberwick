//! Which LLM service a [`crate::Client`] talks to.
//!
//! The pill and the client app only see [`ChatRequest`](crate::ChatRequest),
//! [`ChatSession`](crate::ChatSession) and [`ChatEvent`](crate::ChatEvent);
//! the wire format (request body, headers, stream events) is chosen here.

/// Wire protocol of an LLM service.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProviderKind {
    /// OpenRouter: Chat Completions plus routing preferences, attribution
    /// headers and the real cost in every usage record.
    OpenRouter,
    /// Any Chat Completions endpoint (OpenAI, Mistral, Groq, Gemini's
    /// compatibility layer, LM Studio, Ollama, ...). The key is optional
    /// because local servers do not need one.
    OpenAiCompatible,
    /// Anthropic's Messages API.
    Anthropic,
}

impl ProviderKind {
    pub fn default_base_url(self) -> &'static str {
        match self {
            ProviderKind::OpenRouter => "https://openrouter.ai/api/v1",
            ProviderKind::OpenAiCompatible => "https://api.openai.com/v1",
            ProviderKind::Anthropic => "https://api.anthropic.com/v1",
        }
    }

    pub fn needs_key(self) -> bool {
        self != ProviderKind::OpenAiCompatible
    }
}

/// A service as named in messages to the user: the kind decides which
/// explanations fit an HTTP status, the name is what the user recognises
/// ("OpenRouter", "Anthropic", "Mistral", "localhost:8080").
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Service {
    pub kind: ProviderKind,
    /// Shared: every error carries the service, and errors should stay small.
    pub name: std::sync::Arc<str>,
}

impl Service {
    pub fn new(kind: ProviderKind, base_url: &str) -> Self {
        Service {
            kind,
            name: service_name(kind, base_url).into(),
        }
    }
}

impl std::fmt::Display for Service {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.name)
    }
}

/// Display name of the service behind `base_url`. Compatible endpoints are
/// named after well-known hosts, otherwise after the host itself.
pub fn service_name(kind: ProviderKind, base_url: &str) -> String {
    match kind {
        ProviderKind::OpenRouter => "OpenRouter".into(),
        ProviderKind::Anthropic => "Anthropic".into(),
        ProviderKind::OpenAiCompatible => {
            let host = host(base_url);
            let port = host.rsplit_once(':').map(|(_, p)| p);
            let known = match host.split(':').next().unwrap_or("") {
                "api.openai.com" => Some("OpenAI"),
                "api.mistral.ai" => Some("Mistral"),
                "api.groq.com" => Some("Groq"),
                "generativelanguage.googleapis.com" => Some("Google Gemini"),
                "api.deepseek.com" => Some("DeepSeek"),
                "api.x.ai" => Some("xAI"),
                "openrouter.ai" => Some("OpenRouter"),
                "localhost" | "127.0.0.1" | "[::1]" => match port {
                    Some("1234") => Some("LM Studio"),
                    Some("11434") => Some("Ollama"),
                    _ => None,
                },
                _ => None,
            };
            match known {
                Some(name) => name.into(),
                None if host.is_empty() => "dem KI-Dienst".into(),
                None => host.into(),
            }
        }
    }
}

/// `https://api.example.com/v1` -> `api.example.com`.
fn host(url: &str) -> &str {
    let rest = url.trim().split_once("://").map_or(url.trim(), |(_, r)| r);
    rest.split(['/', '?', '#']).next().unwrap_or("")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatible_services_are_named_after_known_hosts() {
        let name = |url| service_name(ProviderKind::OpenAiCompatible, url);
        assert_eq!(name("https://api.openai.com/v1"), "OpenAI");
        assert_eq!(name("https://api.mistral.ai/v1/"), "Mistral");
        assert_eq!(
            name("https://generativelanguage.googleapis.com/v1beta/openai"),
            "Google Gemini"
        );
        assert_eq!(name("http://localhost:1234/v1"), "LM Studio");
        assert_eq!(name("http://127.0.0.1:11434/v1"), "Ollama");
        assert_eq!(name("http://localhost:8080/v1"), "localhost:8080");
        assert_eq!(name("https://llm.example.org/openai/v1"), "llm.example.org");
        assert_eq!(
            service_name(ProviderKind::Anthropic, "http://127.0.0.1:5/v1"),
            "Anthropic"
        );
    }
}
