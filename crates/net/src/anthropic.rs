//! Anthropic's Messages API: request body and stream decoder.
//!
//! Raw HTTP on purpose: the official Rust SDK is async (tokio) and would
//! bring its own TLS stack, both against the RAM and clang-free constraints
//! of the workers. The events are mapped onto the same [`StreamEvent`]s as
//! Chat Completions, so the pill does not care which service answers.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::chat::{
    ApiError, ChatRequest, Part, PromptTokensDetails, Role, StreamDecoder, StreamEnd, StreamEvent,
    StreamSummary, Usage, report_error,
};
use crate::sse::{SseDecoder, SseError, SseItem};

/// API version sent with every request.
pub const VERSION: &str = "2026-10-21";

/// The Messages API requires a limit. Answers in the pill are short; the
/// room above them is for adaptive thinking, which counts against it.
pub const DEFAULT_MAX_TOKENS: u32 = 32_000;

/// Request body. System messages become the top-level `system` field, images
/// base64 blocks (before the text, as Anthropic recommends). The effort
/// setting maps to adaptive thinking with summarized reasoning, so the pill
/// can show "thinking" text; "none" sends neither, which every model
/// accepts. `temperature` is never sent: API version 2026-10-21 rejects it.
pub fn body(req: &ChatRequest) -> Vec<u8> {
    let system: Vec<String> = req
        .messages
        .iter()
        .filter(|m| m.role == Role::System)
        .flat_map(|m| m.parts.iter())
        .filter_map(|p| match p {
            Part::Text(t) => Some(t.clone()),
            Part::ImageUrl(_) => None,
        })
        .collect();
    let messages: Vec<Value> = req
        .messages
        .iter()
        // Tool turns only exist with native tool calling, which this body does
        // not offer; a turn without text would be rejected.
        .filter(|m| m.role != Role::System && !m.parts.is_empty())
        .map(|m| {
            let role = if m.role == Role::Assistant {
                "assistant"
            } else {
                "user"
            };
            let content = match m.parts.as_slice() {
                [Part::Text(t)] => json!(t),
                parts => {
                    let images = parts.iter().filter_map(|p| match p {
                        Part::ImageUrl(u) => Some(image_block(u)),
                        Part::Text(_) => None,
                    });
                    let texts = parts.iter().filter_map(|p| match p {
                        Part::Text(t) => Some(json!({"type": "text", "text": t})),
                        Part::ImageUrl(_) => None,
                    });
                    Value::Array(images.chain(texts).collect())
                }
            };
            json!({"role": role, "content": content})
        })
        .collect();

    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
        "stream": req.stream,
        "messages": messages,
    });
    if !system.is_empty() {
        body["system"] = json!(system.join("\n\n"));
    }
    if let Some(effort) = req
        .reasoning
        .as_ref()
        .and_then(|r| r.effort.as_deref())
        .and_then(effort)
    {
        body["thinking"] = json!({"type": "adaptive", "display": "summarized"});
        body["output_config"] = json!({"effort": effort});
    }
    serde_json::to_vec(&body).expect("request serialization cannot fail")
}

/// OpenRouter's effort names on Anthropic's scale; `None` for "no thinking".
fn effort(name: &str) -> Option<&'static str> {
    Some(match name {
        "minimal" | "low" => "low",
        "medium" => "medium",
        "high" => "high",
        "xhigh" => "xhigh",
        "max" => "max",
        _ => return None,
    })
}

/// `data:image/jpeg;base64,...` -> base64 block; anything else is a URL.
fn image_block(url: &str) -> Value {
    if let Some(rest) = url.strip_prefix("data:")
        && let Some((meta, data)) = rest.split_once(',')
        && let Some(mime) = meta.strip_suffix(";base64")
    {
        return json!({"type": "image", "source": {"type": "base64", "media_type": mime, "data": data}});
    }
    json!({"type": "image", "source": {"type": "url", "url": url}})
}

// ---------------------------------------------------------------------------
// Stream
// ---------------------------------------------------------------------------

/// Token counts as Anthropic reports them: `input_tokens` excludes the
/// cached part, and `message_delta` repeats only what changed.
#[derive(Debug, Clone, Copy, Default, Deserialize, Serialize, PartialEq)]
struct AnthropicUsage {
    #[serde(default)]
    input_tokens: Option<u64>,
    #[serde(default)]
    output_tokens: Option<u64>,
    #[serde(default)]
    cache_creation_input_tokens: Option<u64>,
    #[serde(default)]
    cache_read_input_tokens: Option<u64>,
}

impl AnthropicUsage {
    fn merge(&mut self, newer: &AnthropicUsage) {
        let pick = |old: &mut Option<u64>, new: Option<u64>| {
            if new.is_some() {
                *old = new;
            }
        };
        pick(&mut self.input_tokens, newer.input_tokens);
        pick(&mut self.output_tokens, newer.output_tokens);
        pick(
            &mut self.cache_creation_input_tokens,
            newer.cache_creation_input_tokens,
        );
        pick(
            &mut self.cache_read_input_tokens,
            newer.cache_read_input_tokens,
        );
    }

    /// In Chat Completions terms: prompt tokens include the cached ones.
    fn to_usage(self) -> Usage {
        let cached = self.cache_read_input_tokens;
        let written = self.cache_creation_input_tokens;
        let prompt = self
            .input_tokens
            .map(|i| i + cached.unwrap_or(0) + written.unwrap_or(0));
        Usage {
            prompt_tokens: prompt,
            completion_tokens: self.output_tokens,
            total_tokens: prompt.zip(self.output_tokens).map(|(p, c)| p + c),
            prompt_tokens_details: Some(PromptTokensDetails {
                cached_tokens: cached,
                cache_write_tokens: written,
                audio_tokens: None,
            }),
            ..Usage::default()
        }
    }
}

#[derive(Debug, Deserialize)]
struct MessageStart {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    usage: Option<AnthropicUsage>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Block {
    Text {
        #[serde(default)]
        text: String,
    },
    Thinking {
        #[serde(default)]
        thinking: String,
    },
    RedactedThinking,
    #[serde(other)]
    Other,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Delta {
    #[serde(rename = "text_delta")]
    Text { text: String },
    #[serde(rename = "thinking_delta")]
    Thinking { thinking: String },
    #[serde(other)]
    Other,
}

#[derive(Debug, Default, Deserialize)]
struct MessageDelta {
    #[serde(default)]
    stop_reason: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Event {
    MessageStart {
        message: MessageStart,
    },
    ContentBlockStart {
        content_block: Block,
    },
    ContentBlockDelta {
        delta: Delta,
    },
    MessageDelta {
        #[serde(default)]
        delta: MessageDelta,
        #[serde(default)]
        usage: Option<AnthropicUsage>,
    },
    MessageStop,
    Ping,
    Error {
        error: ApiError,
    },
    /// `content_block_stop` and whatever the API adds later.
    #[serde(other)]
    Other,
}

/// Decodes a Messages API stream into [`StreamEvent`]s.
#[derive(Default)]
pub struct AnthropicDecoder {
    sse: SseDecoder,
    usage: AnthropicUsage,
    pub summary: StreamSummary,
}

impl AnthropicDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    fn handle(&mut self, item: SseItem, out: &mut dyn FnMut(StreamEvent)) {
        let sum = &mut self.summary;
        let data = match item {
            SseItem::Comment(c) => {
                sum.keepalives += 1;
                out(StreamEvent::KeepAlive(c));
                return;
            }
            SseItem::Event { data, .. } => data,
        };
        let event: Event = match serde_json::from_str(&data) {
            Ok(e) => e,
            Err(_) => {
                sum.malformed += 1;
                out(StreamEvent::Malformed(data));
                return;
            }
        };
        match event {
            Event::MessageStart { message } => {
                sum.id = message.id.clone();
                sum.model = message.model.clone();
                out(StreamEvent::Started {
                    id: message.id,
                    model: message.model,
                    provider: None,
                });
                if let Some(u) = message.usage {
                    self.usage.merge(&u);
                    let usage = self.usage.to_usage();
                    sum.usage = Some(usage.clone());
                    out(StreamEvent::Usage(usage));
                }
            }
            Event::ContentBlockStart { content_block } => match content_block {
                Block::Text { text } => emit_text(text, sum, out),
                Block::Thinking { thinking } => emit_thinking(thinking, sum, out),
                Block::RedactedThinking => sum.encrypted_reasoning_parts += 1,
                Block::Other => {}
            },
            Event::ContentBlockDelta { delta } => match delta {
                Delta::Text { text } => emit_text(text, sum, out),
                Delta::Thinking { thinking } => emit_thinking(thinking, sum, out),
                Delta::Other => {}
            },
            Event::MessageDelta { delta, usage } => {
                if let Some(u) = usage {
                    self.usage.merge(&u);
                    let usage = self.usage.to_usage();
                    sum.usage = Some(usage.clone());
                    out(StreamEvent::Usage(usage));
                }
                if let Some(reason) = delta.stop_reason
                    && sum.finish_reason.is_none()
                {
                    sum.finish_reason = Some(reason.clone());
                    let refused = reason == "refusal";
                    out(StreamEvent::Finish {
                        reason,
                        native_reason: None,
                    });
                    if refused {
                        let e = ApiError {
                            kind: Some("refusal".into()),
                            message: "Das Modell hat die Antwort verweigert.".into(),
                            ..ApiError::default()
                        };
                        report_error(e, sum, out);
                    }
                }
            }
            Event::MessageStop => {
                sum.end = StreamEnd::Done;
                out(StreamEvent::Done);
            }
            Event::Ping => {
                sum.keepalives += 1;
                out(StreamEvent::KeepAlive("ping".into()));
            }
            Event::Error { error } => report_error(error, sum, out),
            Event::Other => {}
        }
    }
}

fn emit_text(text: String, sum: &mut StreamSummary, out: &mut dyn FnMut(StreamEvent)) {
    if !text.is_empty() {
        sum.content_chars += text.chars().count();
        out(StreamEvent::Content(text));
    }
}

fn emit_thinking(text: String, sum: &mut StreamSummary, out: &mut dyn FnMut(StreamEvent)) {
    if !text.is_empty() {
        sum.reasoning_chars += text.chars().count();
        out(StreamEvent::Reasoning(text));
    }
}

impl StreamDecoder for AnthropicDecoder {
    fn feed(&mut self, bytes: &[u8], out: &mut dyn FnMut(StreamEvent)) -> Result<(), SseError> {
        let mut items = Vec::new();
        let r = self.sse.feed(bytes, &mut |i| items.push(i));
        for item in items {
            self.handle(item, out);
        }
        r
    }

    fn finish(&mut self, out: &mut dyn FnMut(StreamEvent)) {
        let mut items = Vec::new();
        self.sse.finish(&mut |i| items.push(i));
        for item in items {
            self.handle(item, out);
        }
        if self.summary.end == StreamEnd::Running {
            self.summary.end = StreamEnd::Eof;
        }
    }

    fn summary(&mut self) -> &mut StreamSummary {
        &mut self.summary
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::chat::{Message, ReasoningOpts};

    /// Shaped like a Messages API stream with summarized adaptive thinking:
    /// ping, a thinking block with signature, a text block, the usage in
    /// `message_start` and the final output count in `message_delta`.
    pub(crate) const CLAUDE_STREAM: &str = concat!(
        "event: message_start\n",
        r#"data: {"type":"message_start","message":{"id":"msg_01","type":"message","role":"assistant","model":"claude-opus-5-6","content":[],"stop_reason":null,"usage":{"input_tokens":1200,"cache_creation_input_tokens":0,"cache_read_input_tokens":100,"output_tokens":1}}}"#,
        "\n\n",
        "event: ping\ndata: {\"type\":\"ping\"}\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Der Nutzer fragt nach Größen."}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBCkYI"}}"#,
        "\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":0}\n\n",
        "event: content_block_start\n",
        r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Die Größe beträgt "}}"#,
        "\n\n",
        "event: content_block_delta\n",
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"42 cm – schön übersichtlich. 🙂"}}"#,
        "\n\n",
        "event: content_block_stop\ndata: {\"type\":\"content_block_stop\",\"index\":1}\n\n",
        "event: message_delta\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"end_turn","stop_sequence":null},"usage":{"output_tokens":57}}"#,
        "\n\n",
        "event: message_stop\ndata: {\"type\":\"message_stop\"}\n\n",
    );

    #[derive(Debug, Default, PartialEq)]
    struct Collected {
        content: String,
        reasoning: String,
        started: Vec<(Option<String>, Option<String>)>,
        errors: Vec<String>,
        finishes: Vec<String>,
        done: bool,
    }

    fn run(chunks: &[&[u8]]) -> (Collected, StreamSummary) {
        let mut d = AnthropicDecoder::new();
        let mut c = Collected::default();
        let mut sink = |e: StreamEvent| match e {
            StreamEvent::Started {
                model, provider, ..
            } => c.started.push((model, provider)),
            StreamEvent::Reasoning(r) => c.reasoning.push_str(&r),
            StreamEvent::Content(t) => c.content.push_str(&t),
            StreamEvent::Finish { reason, .. } => c.finishes.push(reason),
            StreamEvent::Error(e) => c.errors.push(e.to_string()),
            StreamEvent::Done => c.done = true,
            _ => {}
        };
        for ch in chunks {
            StreamDecoder::feed(&mut d, ch, &mut sink).unwrap();
        }
        StreamDecoder::finish(&mut d, &mut sink);
        (c, d.summary)
    }

    #[test]
    fn claude_stream_at_every_split() {
        let b = CLAUDE_STREAM.as_bytes();
        let (whole, sum) = run(&[b]);
        assert_eq!(
            whole.content,
            "Die Größe beträgt 42 cm – schön übersichtlich. 🙂"
        );
        assert_eq!(whole.reasoning, "Der Nutzer fragt nach Größen.");
        assert_eq!(whole.started, vec![(Some("claude-opus-5-6".into()), None)]);
        assert_eq!(whole.finishes, vec!["end_turn"]);
        assert!(whole.done && whole.errors.is_empty());
        assert!(sum.is_success(), "{sum:?}");
        assert_eq!(sum.keepalives, 1, "ping");
        let u = sum.usage.unwrap();
        assert_eq!(
            u.prompt_tokens,
            Some(1300),
            "cached tokens are part of the prompt"
        );
        assert_eq!(u.cached_tokens(), Some(100));
        assert_eq!(u.completion_tokens, Some(57));
        assert_eq!(u.cost, None, "Anthropic does not report a price");
        for i in 0..=b.len() {
            let (c, _) = run(&[&b[..i], &b[i..]]);
            assert_eq!(c, whole, "split at byte {i}");
        }
    }

    #[test]
    fn overloaded_error_mid_stream() {
        let s = concat!(
            "event: message_start\n",
            r#"data: {"type":"message_start","message":{"id":"msg_02","model":"claude-opus-5-6","usage":{"input_tokens":10,"output_tokens":1}}}"#,
            "\n\n",
            "event: content_block_delta\n",
            r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"Teil"}}"#,
            "\n\n",
            "event: error\n",
            r#"data: {"type":"error","error":{"type":"overloaded_error","message":"Overloaded"}}"#,
            "\n\n",
        );
        let (c, sum) = run(&[s.as_bytes()]);
        assert_eq!(c.content, "Teil");
        assert_eq!(c.errors, vec!["[overloaded_error] Overloaded"]);
        assert_eq!(sum.end, StreamEnd::Eof);
        assert!(!sum.is_success());
    }

    #[test]
    fn refusal_is_an_error() {
        let s = concat!(
            r#"data: {"type":"message_delta","delta":{"stop_reason":"refusal"},"usage":{"output_tokens":3}}"#,
            "\n\n",
            r#"data: {"type":"message_stop"}"#,
            "\n\n",
        );
        let (c, sum) = run(&[s.as_bytes()]);
        assert_eq!(c.errors.len(), 1);
        assert!(c.errors[0].contains("verweigert"));
        assert!(!sum.is_success());
    }

    #[test]
    fn unknown_events_and_garbage_are_not_fatal() {
        let s = "event: future\ndata: {\"type\":\"future_event\"}\n\ndata: {kaputt\n\ndata: {\"type\":\"message_stop\"}\n\n";
        let (c, sum) = run(&[s.as_bytes()]);
        assert!(c.done);
        assert_eq!(sum.malformed, 1);
    }

    #[test]
    fn body_shape() {
        let mut r = ChatRequest::new("claude-opus-5-6");
        r.messages.push(Message::system("kurz"));
        r.messages.push(Message::user_with_image_url(
            "Was ist das?",
            "data:image/jpeg;base64,AAAA".into(),
        ));
        r.messages.push(Message::assistant("Ein Bild."));
        r.messages.push(Message::user("Und?"));
        r.temperature = Some(0.3);
        r.reasoning = Some(ReasoningOpts::effort("low"));
        let v: Value = serde_json::from_slice(&body(&r)).unwrap();
        assert_eq!(v["system"], "kurz");
        assert_eq!(v["max_tokens"], DEFAULT_MAX_TOKENS);
        assert_eq!(v["stream"], true);
        let first = &v["messages"][0];
        assert_eq!(first["role"], "user");
        assert_eq!(first["content"][0]["type"], "image");
        assert_eq!(first["content"][0]["source"]["media_type"], "image/jpeg");
        assert_eq!(first["content"][0]["source"]["data"], "AAAA");
        assert_eq!(first["content"][1]["text"], "Was ist das?");
        assert_eq!(v["messages"][1]["content"], "Ein Bild.");
        assert_eq!(v["messages"].as_array().unwrap().len(), 3);
        assert_eq!(v["thinking"]["type"], "adaptive");
        assert_eq!(v["thinking"]["display"], "summarized");
        assert_eq!(v["output_config"]["effort"], "low");
        assert!(
            v.get("temperature").is_none(),
            "2026-10-21 rejects temperature"
        );

        r.reasoning = Some(ReasoningOpts::effort("none"));
        let v: Value = serde_json::from_slice(&body(&r)).unwrap();
        assert!(v.get("thinking").is_none() && v.get("output_config").is_none());
    }
}
