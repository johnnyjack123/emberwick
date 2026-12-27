//! The messages and settings of a request, and what an error means for the user.

use emberwick_core::config::{AiService, Assistant, DataCollection as CfgDataCollection, Provider};
use emberwick_core::i18n;
use emberwick_net::chat::DataCollection;
use emberwick_net::{ChatRequest, EncodedImage, Message, ProviderPrefs, ReasoningOpts, ToolMode};

/// The question's language (`de`, `en`), else the UI's.
pub fn question_lang(question: &str) -> i18n::Lang {
    emberwick_tts::lang::detect(question).unwrap_or_else(i18n::lang)
}

/// How the model gets its tools: the API's own, unless OpenRouter's model list says the
/// model takes none (`tools`). A server that refuses them anyway gets the text protocol
/// (see `emberwick_net::session`).
pub fn tool_mode(provider: &Provider, tools: Option<bool>) -> ToolMode {
    match provider.kind {
        AiService::OpenRouter if tools == Some(false) => ToolMode::Text,
        _ => ToolMode::Native,
    }
}

/// Context that goes with a question.
pub struct Context<'a> {
    pub label: &'a str,
    pub text: Option<&'a str>,
    pub image: Option<&'a EncodedImage>,
}

/// The user turn as the model sees it: question first, then the context (OpenRouter
/// recommends text before images).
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
    matches!(e, emberwick_net::Error::MissingApiKey(_) | emberwick_net::Error::Api { status: 401, .. })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_follows_the_question() {
        let m = user_message(
            "Was steht da?",
            Some(&Context { label: "Text auf dem Bildschirm", text: Some("Hallo Welt"), image: None }),
        );
        let json = String::from_utf8(ChatRequest { messages: vec![m], ..ChatRequest::new("m") }.to_json()).unwrap();
        assert!(json.contains(r#"Was steht da?\n\nText auf dem Bildschirm:\n\"\"\"\nHallo Welt\n\"\"\""#), "{json}");
    }

    #[test]
    fn tools_and_language() {
        let mut p = Provider::default();
        assert_eq!(tool_mode(&p, None), ToolMode::Native);
        assert_eq!(tool_mode(&p, Some(false)), ToolMode::Text);
        p.kind = AiService::Anthropic;
        assert_eq!(tool_mode(&p, Some(false)), ToolMode::Native, "OpenRouter's list says nothing about Claude");
        assert_eq!(question_lang("What is the capital of Australia?"), i18n::Lang::En);
        assert_eq!(question_lang("Wie heißt die Hauptstadt von Australien?"), i18n::Lang::De);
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
