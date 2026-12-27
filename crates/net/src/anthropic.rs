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
    StreamSummary, ToolCall, Usage, report_error,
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
///
/// Tools are the API's own: a tool call is a `tool_use` block, its results go
/// back as `tool_result` blocks in one user turn. Within an answer the turn
/// that asked is sent back as it came ([`Message::native`]), signed thinking
/// included, which the API requires before a tool result.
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
    let tools = !req.tools.is_empty();
    let mut messages: Vec<Value> = Vec::new();
    for m in req.messages.iter().filter(|m| m.role != Role::System) {
        // The API refuses tool blocks in a request without tools (web search
        // switched off for a follow-up question, or the text protocol); the
        // answer after them still says what they found.
        if !tools && (m.role == Role::Tool || !m.tool_calls.is_empty()) {
            continue;
        }
        match m.role {
            Role::Tool => push_result(&mut messages, m),
            Role::Assistant if m.native.is_some() => {
                messages.push(json!({"role": "assistant", "content": m.native}));
            }
            Role::Assistant if !m.tool_calls.is_empty() => {
                let text = m.plain_text();
                let text = (!text.is_empty()).then(|| json!({"type": "text", "text": text}));
                let calls = m.tool_calls.iter().map(|c| {
                    json!({"type": "tool_use", "id": c.id, "name": c.name, "input": input(&c.arguments)})
                });
                let content: Vec<Value> = text.into_iter().chain(calls).collect();
                messages.push(json!({"role": "assistant", "content": content}));
            }
            // A turn without text would be rejected.
            _ if m.parts.is_empty() => {}
            role => {
                let role = if role == Role::Assistant {
                    "assistant"
                } else {
                    "user"
                };
                messages.push(json!({"role": role, "content": content(&m.parts)}));
            }
        }
    }

    let mut body = json!({
        "model": req.model,
        "max_tokens": req.max_tokens.unwrap_or(DEFAULT_MAX_TOKENS),
        "stream": req.stream,
        "messages": messages,
    });
    if !system.is_empty() {
        body["system"] = json!(system.join("\n\n"));
    }
    if tools {
        // No `eager_input_streaming`: the inputs are a short query or address,
        // so the API's buffering costs nothing, and it validates them, which
        // keeps every `tool_use` input a JSON object to send back as it came.
        let specs: Vec<Value> = req
            .tools
            .iter()
            .map(|t| json!({"name": t.name, "description": t.description, "input_schema": t.parameters}))
            .collect();
        body["tools"] = json!(specs);
        // Only "auto" and "none": several current models refuse forced tool use.
        if let Some(choice @ ("auto" | "none")) = req.tool_choice.as_deref() {
            body["tool_choice"] = json!({"type": choice});
        }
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

/// Text alone as a string, otherwise blocks with the images first.
fn content(parts: &[Part]) -> Value {
    match parts {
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
    }
}

/// A tool result; the results of one round share one user turn, as the API
/// requires.
fn push_result(messages: &mut Vec<Value>, m: &crate::chat::Message) {
    let block = json!({
        "type": "tool_result",
        "tool_use_id": m.tool_call_id.as_deref().unwrap_or_default(),
        "content": m.plain_text(),
    });
    if let Some(Value::Array(blocks)) = messages
        .last_mut()
        .filter(|last| last["role"] == "user")
        .map(|last| &mut last["content"])
        && blocks.iter().all(|b| b["type"] == "tool_result")
    {
        blocks.push(block);
        return;
    }
    messages.push(json!({"role": "user", "content": [block]}));
}

/// A call's arguments as the `input` object; `{}` where they are no object.
fn input(arguments: &str) -> Value {
    serde_json::from_str::<Value>(arguments)
        .ok()
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}))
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
        #[serde(default)]
        signature: String,
    },
    RedactedThinking {
        #[serde(default)]
        data: String,
    },
    ToolUse {
        #[serde(default)]
        id: String,
        #[serde(default)]
        name: String,
        /// `{}` when streamed; the input follows as `input_json_delta`.
        #[serde(default)]
        input: Value,
    },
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
    #[serde(rename = "signature_delta")]
    Signature { signature: String },
    #[serde(rename = "input_json_delta")]
    InputJson { partial_json: String },
    #[serde(other)]
    Other,
}

/// A content block of the answer as it grows. With tool calls, the blocks
/// become the assistant turn sent back with the results.
#[derive(Debug)]
enum Piece {
    Text(String),
    Thinking { thinking: String, signature: String },
    Redacted(String),
    ToolUse { id: String, name: String, start: Value, input: String },
    Other,
}

impl Piece {
    fn new(block: Block) -> Self {
        match block {
            Block::Text { text } => Piece::Text(text),
            Block::Thinking { thinking, signature } => Piece::Thinking { thinking, signature },
            Block::RedactedThinking { data } => Piece::Redacted(data),
            Block::ToolUse { id, name, input } => Piece::ToolUse { id, name, start: input, input: String::new() },
            Block::Other => Piece::Other,
        }
    }

    /// The block for the request; `None` for empty text, which the API
    /// refuses, and for blocks this decoder does not know.
    fn block(&self) -> Option<Value> {
        Some(match self {
            Piece::Text(t) if t.is_empty() => return None,
            Piece::Text(t) => json!({"type": "text", "text": t}),
            Piece::Thinking { thinking, signature } => {
                json!({"type": "thinking", "thinking": thinking, "signature": signature})
            }
            Piece::Redacted(data) => json!({"type": "redacted_thinking", "data": data}),
            Piece::ToolUse { id, name, .. } => {
                json!({"type": "tool_use", "id": id, "name": name, "input": input(&self.arguments()?)})
            }
            Piece::Other => return None,
        })
    }

    /// A tool call's input as JSON text: the streamed pieces, else the input
    /// the block started with.
    fn arguments(&self) -> Option<String> {
        match self {
            Piece::ToolUse { input, .. } if !input.trim().is_empty() => Some(input.clone()),
            Piece::ToolUse { start: Value::Null, .. } => Some("{}".into()),
            Piece::ToolUse { start, .. } => Some(start.to_string()),
            _ => None,
        }
    }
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
        #[serde(default)]
        index: usize,
        content_block: Block,
    },
    ContentBlockDelta {
        #[serde(default)]
        index: usize,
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
    /// By the stream's block index.
    pieces: Vec<Piece>,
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
            Event::ContentBlockStart { index, content_block } => {
                match &content_block {
                    Block::Text { text } => emit_text(text, sum, out),
                    Block::Thinking { thinking, .. } => emit_thinking(thinking, sum, out),
                    Block::RedactedThinking { .. } => sum.encrypted_reasoning_parts += 1,
                    Block::ToolUse { .. } | Block::Other => {}
                }
                // Indexes count up from 0; a gap would only come from a
                // block this decoder missed.
                while self.pieces.len() <= index {
                    self.pieces.push(Piece::Other);
                }
                self.pieces[index] = Piece::new(content_block);
            }
            Event::ContentBlockDelta { index, delta } => {
                match &delta {
                    Delta::Text { text } => emit_text(text, sum, out),
                    Delta::Thinking { thinking } => emit_thinking(thinking, sum, out),
                    _ => {}
                }
                match (self.pieces.get_mut(index), delta) {
                    (Some(Piece::Text(t)), Delta::Text { text }) => t.push_str(&text),
                    (Some(Piece::Thinking { thinking, .. }), Delta::Thinking { thinking: more }) => {
                        thinking.push_str(&more)
                    }
                    (Some(Piece::Thinking { signature, .. }), Delta::Signature { signature: more }) => {
                        signature.push_str(&more)
                    }
                    (Some(Piece::ToolUse { input, .. }), Delta::InputJson { partial_json }) => {
                        input.push_str(&partial_json)
                    }
                    _ => {}
                }
            }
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
                self.conclude();
                self.summary.end = StreamEnd::Done;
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

impl AnthropicDecoder {
    /// Tool calls only from an answer that stopped to call them: one cut off
    /// at `max_tokens` may carry a truncated input, and a refusal can end a
    /// call midway; neither runs.
    fn conclude(&mut self) {
        if self.summary.finish_reason.as_deref() != Some("tool_use") {
            return;
        }
        let calls: Vec<ToolCall> = self
            .pieces
            .iter()
            .filter_map(|p| match p {
                Piece::ToolUse { id, name, .. } => Some(ToolCall {
                    id: id.clone(),
                    name: name.clone(),
                    arguments: p.arguments().unwrap_or_default(),
                }),
                _ => None,
            })
            .collect();
        if calls.is_empty() {
            return;
        }
        let blocks: Vec<Value> = self.pieces.iter().filter_map(Piece::block).collect();
        self.summary.native_turn = Some(Value::Array(blocks));
        self.summary.tool_calls = calls;
    }
}

fn emit_text(text: &str, sum: &mut StreamSummary, out: &mut dyn FnMut(StreamEvent)) {
    if !text.is_empty() {
        sum.content_chars += text.chars().count();
        sum.content.push_str(text);
        out(StreamEvent::Content(text.to_string()));
    }
}

fn emit_thinking(text: &str, sum: &mut StreamSummary, out: &mut dyn FnMut(StreamEvent)) {
    if !text.is_empty() {
        sum.reasoning_chars += text.chars().count();
        out(StreamEvent::Reasoning(text.to_string()));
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

    /// A round that stops to search: summarized thinking with its signature,
    /// a sentence, then a `tool_use` whose input arrives in pieces.
    pub(crate) const TOOL_STREAM: &str = concat!(
        r#"data: {"type":"message_start","message":{"id":"msg_03","model":"claude-opus-5-6","usage":{"input_tokens":900,"output_tokens":1}}}"#,
        "\n\n",
        r#"data: {"type":"content_block_start","index":0,"content_block":{"type":"thinking","thinking":"","signature":""}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"thinking_delta","thinking":"Aktuelle Daten nötig."}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":0,"delta":{"type":"signature_delta","signature":"EqQBCkYI"}}"#,
        "\n\n",
        r#"data: {"type":"content_block_stop","index":0}"#,
        "\n\n",
        r#"data: {"type":"content_block_start","index":1,"content_block":{"type":"text","text":""}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":1,"delta":{"type":"text_delta","text":"Ich suche kurz."}}"#,
        "\n\n",
        r#"data: {"type":"content_block_stop","index":1}"#,
        "\n\n",
        r#"data: {"type":"content_block_start","index":2,"content_block":{"type":"tool_use","id":"toolu_01","name":"web_search","input":{}}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":""}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"{\"query\": \"Hauptstadt "}}"#,
        "\n\n",
        r#"data: {"type":"content_block_delta","index":2,"delta":{"type":"input_json_delta","partial_json":"Australien\"}"}}"#,
        "\n\n",
        r#"data: {"type":"content_block_stop","index":2}"#,
        "\n\n",
        r#"data: {"type":"message_delta","delta":{"stop_reason":"tool_use"},"usage":{"output_tokens":40}}"#,
        "\n\n",
        r#"data: {"type":"message_stop"}"#,
        "\n\n",
    );

    fn decode(stream: &str) -> StreamSummary {
        let mut d = AnthropicDecoder::new();
        StreamDecoder::feed(&mut d, stream.as_bytes(), &mut |_| {}).unwrap();
        StreamDecoder::finish(&mut d, &mut |_| {});
        d.summary
    }

    #[test]
    fn a_tool_use_becomes_a_call_and_the_turn_is_kept_as_sent() {
        let b = TOOL_STREAM.as_bytes();
        let sum = decode(TOOL_STREAM);
        assert!(sum.is_success(), "{sum:?}");
        assert_eq!(sum.finish_reason.as_deref(), Some("tool_use"));
        assert_eq!(
            sum.tool_calls,
            vec![ToolCall {
                id: "toolu_01".into(),
                name: "web_search".into(),
                arguments: r#"{"query": "Hauptstadt Australien"}"#.into(),
            }]
        );
        assert_eq!(sum.content, "Ich suche kurz.");
        let turn = sum.native_turn.clone().unwrap();
        assert_eq!(
            turn,
            json!([
                {"type": "thinking", "thinking": "Aktuelle Daten nötig.", "signature": "EqQBCkYI"},
                {"type": "text", "text": "Ich suche kurz."},
                {"type": "tool_use", "id": "toolu_01", "name": "web_search", "input": {"query": "Hauptstadt Australien"}},
            ])
        );
        for i in 0..=b.len() {
            let mut d = AnthropicDecoder::new();
            StreamDecoder::feed(&mut d, &b[..i], &mut |_| {}).unwrap();
            StreamDecoder::feed(&mut d, &b[i..], &mut |_| {}).unwrap();
            StreamDecoder::finish(&mut d, &mut |_| {});
            assert_eq!(d.summary.tool_calls, sum.tool_calls, "split at byte {i}");
            assert_eq!(d.summary.native_turn, sum.native_turn, "split at byte {i}");
        }
    }

    #[test]
    fn calls_run_only_when_the_answer_stopped_for_them() {
        for reason in ["max_tokens", "refusal", "end_turn"] {
            let s = TOOL_STREAM.replace(r#""stop_reason":"tool_use""#, &format!(r#""stop_reason":"{reason}""#));
            let sum = decode(&s);
            assert!(sum.tool_calls.is_empty() && sum.native_turn.is_none(), "{reason}");
        }
        // An answer without a call keeps the plain fields only.
        assert!(decode(CLAUDE_STREAM).native_turn.is_none());
        // A call with no input at all is an empty object.
        let s = TOOL_STREAM
            .replace(r#"{\"query\": \"Hauptstadt "#, "")
            .replace(r#"Australien\"}"#, "");
        assert_eq!(decode(&s).tool_calls[0].arguments, "{}");
    }

    fn tools_request() -> ChatRequest {
        let mut r = ChatRequest::new("claude-opus-5-6");
        r.messages.push(Message::system("kurz"));
        r.messages.push(Message::user("Hauptstadt von Australien?"));
        r.tools = vec![crate::chat::ToolSpec {
            name: "web_search".into(),
            description: "Sucht im Web.".into(),
            parameters: json!({"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}),
        }];
        r
    }

    #[test]
    fn tools_and_their_turns_take_the_messages_api_shape() {
        let sum = decode(TOOL_STREAM);
        let mut r = tools_request();
        let mut asked = Message::assistant_tool_calls(sum.content.clone(), sum.tool_calls.clone());
        asked.native = sum.native_turn.clone();
        r.messages.push(asked.clone());
        r.messages.push(Message::tool_result("toolu_01", "Canberra ist die Hauptstadt."));
        r.messages.push(Message::tool_result("toolu_02", "Zweites Ergebnis."));
        r.tool_choice = Some("none".into());
        let v: Value = serde_json::from_slice(&body(&r)).unwrap();
        assert_eq!(
            v["tools"],
            json!([{"name": "web_search", "description": "Sucht im Web.",
                    "input_schema": {"type": "object", "properties": {"query": {"type": "string"}}, "required": ["query"]}}])
        );
        assert_eq!(v["tool_choice"], json!({"type": "none"}));
        let m = v["messages"].as_array().unwrap();
        assert_eq!(m.len(), 3, "{m:?}");
        assert_eq!(m[1]["role"], "assistant");
        assert_eq!(m[1]["content"], sum.native_turn.unwrap(), "sent back as it came, signature included");
        assert_eq!(m[2]["role"], "user");
        assert_eq!(
            m[2]["content"],
            json!([
                {"type": "tool_result", "tool_use_id": "toolu_01", "content": "Canberra ist die Hauptstadt."},
                {"type": "tool_result", "tool_use_id": "toolu_02", "content": "Zweites Ergebnis."},
            ]),
            "the results of a round share one user turn"
        );

        // A later question replays the turn without the signed blocks.
        r.messages[2] = asked.portable();
        r.tool_choice = None;
        let v: Value = serde_json::from_slice(&body(&r)).unwrap();
        assert!(v.get("tool_choice").is_none());
        assert_eq!(
            v["messages"][1]["content"],
            json!([
                {"type": "text", "text": "Ich suche kurz."},
                {"type": "tool_use", "id": "toolu_01", "name": "web_search", "input": {"query": "Hauptstadt Australien"}},
            ])
        );

        // Without tools in the request, the tool turns stay out.
        r.tools.clear();
        r.messages.push(Message::assistant("Canberra."));
        r.messages.push(Message::user("Und Neuseeland?"));
        let v: Value = serde_json::from_slice(&body(&r)).unwrap();
        assert!(v.get("tools").is_none());
        let roles: Vec<&str> = v["messages"].as_array().unwrap().iter().map(|m| m["role"].as_str().unwrap()).collect();
        assert_eq!(roles, ["user", "assistant", "user"]);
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
