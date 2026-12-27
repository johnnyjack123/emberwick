//! Chat Completions request model and the streaming response decoder.
//!
//! [`ChatRequest`] is the provider-neutral request; its own serialization is
//! OpenRouter's dialect, [`compatible_body`] the plain Chat Completions one.
//! The decoder is pure (bytes in, events out) so that it can be tested with
//! recorded or synthetic streams and reused with any transport.

use serde::ser::{SerializeMap, SerializeStruct};
use serde::{Deserialize, Serialize, Serializer};

use crate::image::EncodedImage;
use crate::sse::{SseDecoder, SseError, SseItem};

// ---------------------------------------------------------------------------
// Request
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    System,
    User,
    Assistant,
    /// The result of a tool call, answering [`Message::tool_calls`] of the
    /// assistant turn before it.
    Tool,
}

/// A function the model asked to run.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ToolCall {
    pub id: String,
    pub name: String,
    /// JSON object as text, exactly as the model wrote it (it may be invalid).
    pub arguments: String,
}

/// A function the model may call, in the Chat Completions `tools` shape.
#[derive(Debug, Clone, PartialEq)]
pub struct ToolSpec {
    pub name: String,
    pub description: String,
    /// JSON Schema of the arguments object.
    pub parameters: serde_json::Value,
}

impl Serialize for ToolSpec {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        serde_json::json!({
            "type": "function",
            "function": {
                "name": self.name,
                "description": self.description,
                "parameters": self.parameters,
            }
        })
        .serialize(s)
    }
}

#[derive(Debug, Clone)]
pub enum Part {
    Text(String),
    /// `data:image/jpeg;base64,...` or an https URL.
    ImageUrl(String),
}

#[derive(Debug, Clone)]
pub struct Message {
    pub role: Role,
    pub parts: Vec<Part>,
    /// Assistant turns: the tools the model asked for.
    pub tool_calls: Vec<ToolCall>,
    /// Tool turns: the call this result answers.
    pub tool_call_id: Option<String>,
    /// Assistant turns: the content exactly as the service sent it, for services
    /// that want it back unchanged within the same answer (Anthropic's signed
    /// thinking blocks before a tool call). Bound to that answer's request, so
    /// turns kept for later questions drop it ([`Message::portable`]).
    pub native: Option<serde_json::Value>,
}

impl Message {
    pub fn text(role: Role, text: impl Into<String>) -> Self {
        Message { role, parts: vec![Part::Text(text.into())], tool_calls: Vec::new(), tool_call_id: None, native: None }
    }

    /// The assistant turn that asked for `calls`, with any text it wrote first.
    pub fn assistant_tool_calls(text: impl Into<String>, calls: Vec<ToolCall>) -> Self {
        let text = text.into();
        let parts = if text.is_empty() { Vec::new() } else { vec![Part::Text(text)] };
        Message { role: Role::Assistant, parts, tool_calls: calls, tool_call_id: None, native: None }
    }

    /// The result of the call `id`.
    pub fn tool_result(id: impl Into<String>, text: impl Into<String>) -> Self {
        Message { role: Role::Tool, parts: vec![Part::Text(text.into())], tool_calls: Vec::new(), tool_call_id: Some(id.into()), native: None }
    }

    /// The text parts, joined.
    pub fn plain_text(&self) -> String {
        self.parts
            .iter()
            .filter_map(|p| match p {
                Part::Text(t) => Some(t.as_str()),
                Part::ImageUrl(_) => None,
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    pub fn system(text: impl Into<String>) -> Self {
        Self::text(Role::System, text)
    }

    pub fn user(text: impl Into<String>) -> Self {
        Self::text(Role::User, text)
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self::text(Role::Assistant, text)
    }

    /// A user message with a screenshot or crop, sent inline as a data URL.
    /// Only for models that accept images (see
    /// [`ModelCatalog::accepts_images`](crate::models::ModelCatalog::accepts_images)).
    pub fn user_with_image(text: impl Into<String>, image: &EncodedImage) -> Self {
        Self::user_with_image_url(text, image.data_url())
    }

    /// OpenRouter recommends the text prompt before the image, so the image
    /// part always goes last.
    pub fn user_with_image_url(text: impl Into<String>, image_url: String) -> Self {
        Message {
            role: Role::User,
            parts: vec![Part::Text(text.into()), Part::ImageUrl(image_url)],
            tool_calls: Vec::new(),
            tool_call_id: None,
            native: None,
        }
    }

    /// The turn as a later question may replay it: without [`native`](Self::native)
    /// content. Anthropic checks a signed thinking block against the request it
    /// came from, and a later question's request differs (system prompt, tools).
    pub fn portable(mut self) -> Self {
        self.native = None;
        self
    }

    pub fn has_image(&self) -> bool {
        self.parts.iter().any(|p| matches!(p, Part::ImageUrl(_)))
    }
}

impl Serialize for Message {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        struct Parts<'a>(&'a [Part]);
        impl Serialize for Parts<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                use serde::ser::SerializeSeq;
                let mut seq = s.serialize_seq(Some(self.0.len()))?;
                for p in self.0 {
                    seq.serialize_element(&PartJson(p))?;
                }
                seq.end()
            }
        }
        struct PartJson<'a>(&'a Part);
        impl Serialize for PartJson<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let mut m = s.serialize_map(Some(2))?;
                match self.0 {
                    Part::Text(t) => {
                        m.serialize_entry("type", "text")?;
                        m.serialize_entry("text", t)?;
                    }
                    Part::ImageUrl(u) => {
                        m.serialize_entry("type", "image_url")?;
                        m.serialize_entry("image_url", &UrlObj { url: u })?;
                    }
                }
                m.end()
            }
        }
        #[derive(Serialize)]
        struct UrlObj<'a> {
            url: &'a str,
        }

        struct Calls<'a>(&'a [ToolCall]);
        impl Serialize for Calls<'_> {
            fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
                let calls: Vec<serde_json::Value> = self
                    .0
                    .iter()
                    .map(|c| {
                        serde_json::json!({
                            "id": c.id,
                            "type": "function",
                            "function": {"name": c.name, "arguments": c.arguments},
                        })
                    })
                    .collect();
                calls.serialize(s)
            }
        }

        let mut st = s.serialize_struct("Message", 4)?;
        st.serialize_field("role", &self.role)?;
        // A plain string keeps text-only requests compatible with providers
        // that reject the array form.
        match self.parts.as_slice() {
            // An assistant turn with only tool calls has no content; `null`
            // is what the Chat Completions API itself sends back.
            [] if !self.tool_calls.is_empty() => st.serialize_field("content", &None::<&str>)?,
            [] => st.serialize_field("content", "")?,
            [Part::Text(t)] => st.serialize_field("content", t)?,
            parts => st.serialize_field("content", &Parts(parts))?,
        }
        if !self.tool_calls.is_empty() {
            st.serialize_field("tool_calls", &Calls(&self.tool_calls))?;
        }
        if let Some(id) = &self.tool_call_id {
            st.serialize_field("tool_call_id", id)?;
        }
        st.end()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DataCollection {
    Allow,
    Deny,
}

/// OpenRouter's `provider` routing object (subset that matters for privacy
/// and determinism). Field names follow
/// <https://openrouter.ai/docs/features/provider-routing>.
#[derive(Debug, Clone, Default, Serialize)]
pub struct ProviderPrefs {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub data_collection: Option<DataCollection>,
    /// Only route to Zero-Data-Retention endpoints. Fewer providers qualify,
    /// so requests can fail with 404 "no endpoints" for some models.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub zdr: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allow_fallbacks: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub require_parameters: Option<bool>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub order: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub only: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ignore: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
}

impl ProviderPrefs {
    /// Default for the app: never route to providers that may train on or
    /// store prompts. Screen content is sensitive by nature.
    pub fn private() -> Self {
        ProviderPrefs { data_collection: Some(DataCollection::Deny), ..Default::default() }
    }

    pub fn is_empty(&self) -> bool {
        self.data_collection.is_none()
            && self.zdr.is_none()
            && self.allow_fallbacks.is_none()
            && self.require_parameters.is_none()
            && self.order.is_empty()
            && self.only.is_empty()
            && self.ignore.is_empty()
            && self.sort.is_none()
    }
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct ReasoningOpts {
    /// `max`, `xhigh`, `high`, `medium`, `low`, `minimal` or `none`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    /// Model still reasons (and bills) but the text is not sent to us.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exclude: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub enabled: Option<bool>,
}

impl ReasoningOpts {
    /// DeepSeek V4.x reasons at "high" by default. The pill wants "low" or
    /// "none": less waiting, and reasoning tokens are billed as output.
    pub fn effort(effort: impl Into<String>) -> Self {
        ReasoningOpts { effort: Some(effort.into()), ..Default::default() }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<Message>,
    pub stream: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reasoning: Option<ReasoningOpts>,
    #[serde(skip_serializing_if = "ProviderPrefs::is_empty")]
    pub provider: ProviderPrefs,
    /// Functions the model may call; empty = none.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tools: Vec<ToolSpec>,
    /// `"none"` keeps the tools in view but makes the model answer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tool_choice: Option<String>,
}

impl ChatRequest {
    pub fn new(model: impl Into<String>) -> Self {
        ChatRequest {
            model: model.into(),
            messages: Vec::new(),
            stream: true,
            temperature: None,
            max_tokens: None,
            reasoning: None,
            provider: ProviderPrefs::private(),
            tools: Vec::new(),
            tool_choice: None,
        }
    }

    /// The request in OpenRouter's dialect.
    pub fn to_json(&self) -> Vec<u8> {
        serde_json::to_vec(self).expect("request serialization cannot fail")
    }
}

/// Request body for a plain Chat Completions endpoint: no OpenRouter routing
/// object and no `reasoning` object, which strict servers (Mistral, OpenAI)
/// reject as unknown parameters. `include_usage` asks for the token counts in
/// a last chunk; servers that do not know `stream_options` get a retry
/// without it.
pub fn compatible_body(req: &ChatRequest, include_usage: bool) -> Vec<u8> {
    #[derive(Serialize)]
    struct StreamOptions {
        include_usage: bool,
    }
    #[derive(Serialize)]
    struct Body<'a> {
        model: &'a str,
        messages: &'a [Message],
        stream: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        stream_options: Option<StreamOptions>,
        #[serde(skip_serializing_if = "Option::is_none")]
        temperature: Option<f32>,
        #[serde(skip_serializing_if = "Option::is_none")]
        max_tokens: Option<u32>,
        #[serde(skip_serializing_if = "<[ToolSpec]>::is_empty")]
        tools: &'a [ToolSpec],
        #[serde(skip_serializing_if = "Option::is_none")]
        tool_choice: Option<&'a str>,
    }
    let body = Body {
        model: &req.model,
        messages: &req.messages,
        stream: req.stream,
        stream_options: (req.stream && include_usage).then_some(StreamOptions { include_usage: true }),
        temperature: req.temperature,
        max_tokens: req.max_tokens,
        tools: &req.tools,
        tool_choice: req.tool_choice.as_deref(),
    };
    serde_json::to_vec(&body).expect("request serialization cannot fail")
}

// ---------------------------------------------------------------------------
// Response chunks
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(untagged)]
pub enum ErrorCode {
    Num(i64),
    Text(String),
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ErrorCode::Num(n) => write!(f, "{n}"),
            ErrorCode::Text(t) => f.write_str(t),
        }
    }
}

/// Error object, both in error bodies and in mid-stream chunks. The code is a
/// number in current docs but was a string (`"server_error"`) in older
/// streams, so both are accepted. Anthropic and OpenAI name the kind of
/// error in `type` instead.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct ApiError {
    #[serde(default)]
    pub code: Option<ErrorCode>,
    #[serde(rename = "type", default)]
    pub kind: Option<String>,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub metadata: Option<serde_json::Value>,
}

impl std::fmt::Display for ApiError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match (&self.code, &self.kind) {
            (Some(c), _) => write!(f, "[{c}] {}", self.message)?,
            (None, Some(k)) => write!(f, "[{k}] {}", self.message)?,
            (None, None) => f.write_str(&self.message)?,
        }
        if let Some(m) = &self.metadata {
            write!(f, " ({m})")?;
        }
        Ok(())
    }
}

#[derive(Debug, Deserialize)]
pub(crate) struct ErrorEnvelope {
    pub error: ApiError,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct PromptTokensDetails {
    #[serde(default)]
    pub cached_tokens: Option<u64>,
    #[serde(default)]
    pub cache_write_tokens: Option<u64>,
    #[serde(default)]
    pub audio_tokens: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CompletionTokensDetails {
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
    #[serde(default)]
    pub image_tokens: Option<u64>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct CostDetails {
    #[serde(default)]
    pub upstream_inference_cost: Option<f64>,
    #[serde(default)]
    pub upstream_inference_prompt_cost: Option<f64>,
    #[serde(default)]
    pub upstream_inference_completions_cost: Option<f64>,
}

/// Usage is sent automatically in the last chunk before `[DONE]`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct Usage {
    #[serde(default)]
    pub prompt_tokens: Option<u64>,
    #[serde(default)]
    pub completion_tokens: Option<u64>,
    #[serde(default)]
    pub total_tokens: Option<u64>,
    /// Credits charged, in USD.
    #[serde(default)]
    pub cost: Option<f64>,
    #[serde(default)]
    pub is_byok: Option<bool>,
    #[serde(default)]
    pub prompt_tokens_details: Option<PromptTokensDetails>,
    #[serde(default)]
    pub completion_tokens_details: Option<CompletionTokensDetails>,
    #[serde(default)]
    pub cost_details: Option<CostDetails>,
}

impl Usage {
    pub fn reasoning_tokens(&self) -> Option<u64> {
        self.completion_tokens_details.as_ref()?.reasoning_tokens
    }
    /// Prompt tokens read from the provider's cache (part of `prompt_tokens`).
    pub fn cached_tokens(&self) -> Option<u64> {
        self.prompt_tokens_details.as_ref()?.cached_tokens
    }
    /// Prompt tokens written to the provider's cache (part of `prompt_tokens`).
    pub fn cache_write_tokens(&self) -> Option<u64> {
        self.prompt_tokens_details.as_ref()?.cache_write_tokens
    }
}

#[derive(Debug, Default, Deserialize)]
struct Chunk {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    choices: Vec<Choice>,
    #[serde(default)]
    usage: Option<Usage>,
    #[serde(default)]
    error: Option<ApiError>,
}

#[derive(Debug, Default, Deserialize)]
struct Choice {
    #[serde(default)]
    delta: Option<Delta>,
    /// Non-streaming fallback: some error paths return a full message.
    #[serde(default)]
    message: Option<Delta>,
    #[serde(default)]
    finish_reason: Option<String>,
    #[serde(default)]
    native_finish_reason: Option<String>,
    #[serde(default)]
    error: Option<ApiError>,
}

#[derive(Debug, Default, Deserialize)]
struct Delta {
    #[serde(default)]
    content: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    // Kept as a separate field instead of a serde alias: an alias would make
    // a chunk carrying both names fail with "duplicate field".
    #[serde(default)]
    reasoning_content: Option<String>,
    #[serde(default)]
    reasoning_details: Option<Vec<ReasoningDetail>>,
    #[serde(default)]
    tool_calls: Option<Vec<ToolCallDelta>>,
}

/// A piece of a tool call: the first names it, the rest append to the
/// arguments. Some servers send the whole call at once, some leave out the
/// index.
#[derive(Debug, Default, Deserialize)]
struct ToolCallDelta {
    #[serde(default)]
    index: Option<usize>,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    function: Option<FunctionDelta>,
}

#[derive(Debug, Default, Deserialize)]
struct FunctionDelta {
    #[serde(default)]
    name: Option<String>,
    /// Usually a string; a few servers send the object itself.
    #[serde(default)]
    arguments: Option<serde_json::Value>,
}

#[derive(Debug, Clone, Default, Deserialize)]
pub struct ReasoningDetail {
    #[serde(rename = "type", default)]
    pub kind: String,
    #[serde(default)]
    pub text: Option<String>,
    #[serde(default)]
    pub summary: Option<String>,
    #[serde(default)]
    pub data: Option<String>,
}

// ---------------------------------------------------------------------------
// Stream decoding
// ---------------------------------------------------------------------------

#[derive(Debug, Clone)]
pub enum StreamEvent {
    /// First parsed chunk: tells the UI which model/provider actually serves
    /// the request (fallbacks can change it).
    Started { id: Option<String>, model: Option<String>, provider: Option<String> },
    /// SSE comment such as `OPENROUTER PROCESSING`; proves the connection is
    /// alive while the model queues or thinks.
    KeepAlive(String),
    Reasoning(String),
    Content(String),
    Finish { reason: String, native_reason: Option<String> },
    Usage(Usage),
    /// Error reported after HTTP 200 was already sent.
    Error(ApiError),
    Done,
    /// A data line that is not valid chunk JSON. Not fatal.
    Malformed(String),
}

/// How the stream ended, as seen by the transport loop.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub enum StreamEnd {
    #[default]
    Running,
    /// `data: [DONE]` received.
    Done,
    /// Connection closed without `[DONE]`; the answer may be truncated.
    Eof,
    Cancelled,
    /// No bytes (not even keep-alives) within the idle timeout.
    IdleTimeout,
    /// Transport error mid-stream.
    Broken(String),
    /// The request failed before any streaming started.
    Failed,
}

#[derive(Debug, Clone, Default)]
pub struct StreamSummary {
    pub id: Option<String>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub content_chars: usize,
    pub reasoning_chars: usize,
    pub encrypted_reasoning_parts: usize,
    pub keepalives: u32,
    pub malformed: u32,
    pub finish_reason: Option<String>,
    pub usage: Option<Usage>,
    pub error: Option<ApiError>,
    pub end: StreamEnd,
    /// Tools the model asked for, complete once the stream ended.
    pub tool_calls: Vec<ToolCall>,
    /// The answer text of this stream: when the model also asked for tools,
    /// it belongs into the assistant turn that carries the calls.
    pub content: String,
    /// With tool calls, the assistant turn as the service wants it back
    /// ([`Message::native`]); `None` where the plain fields say everything.
    pub native_turn: Option<serde_json::Value>,
}

impl StreamSummary {
    /// A 200 stream can still be a failure: OpenRouter may send only an error
    /// chunk, or the provider may die before `[DONE]`.
    pub fn is_success(&self) -> bool {
        self.error.is_none()
            && self.end == StreamEnd::Done
            && self.finish_reason.as_deref() != Some("error")
    }
}

/// A stream decoder for one wire format; the transport loop is shared.
pub(crate) trait StreamDecoder {
    fn feed(&mut self, bytes: &[u8], out: &mut dyn FnMut(StreamEvent)) -> Result<(), SseError>;
    fn finish(&mut self, out: &mut dyn FnMut(StreamEvent));
    fn summary(&mut self) -> &mut StreamSummary;
}

/// Decodes Chat Completions streams (OpenRouter and compatible servers).
#[derive(Default)]
pub struct ChatStreamDecoder {
    sse: SseDecoder,
    started: bool,
    pub summary: StreamSummary,
}

impl ChatStreamDecoder {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn feed(&mut self, bytes: &[u8], out: &mut dyn FnMut(StreamEvent)) -> Result<(), SseError> {
        let Self { sse, started, summary } = self;
        sse.feed(bytes, &mut |item| handle_item(item, started, summary, out))
    }

    pub fn finish(&mut self, out: &mut dyn FnMut(StreamEvent)) {
        let Self { sse, started, summary } = self;
        sse.finish(&mut |item| handle_item(item, started, summary, out));
        if summary.end == StreamEnd::Running {
            summary.end = StreamEnd::Eof;
        }
    }
}

impl StreamDecoder for ChatStreamDecoder {
    fn feed(&mut self, bytes: &[u8], out: &mut dyn FnMut(StreamEvent)) -> Result<(), SseError> {
        ChatStreamDecoder::feed(self, bytes, out)
    }
    fn finish(&mut self, out: &mut dyn FnMut(StreamEvent)) {
        ChatStreamDecoder::finish(self, out)
    }
    fn summary(&mut self) -> &mut StreamSummary {
        &mut self.summary
    }
}

fn handle_item(item: SseItem, started: &mut bool, sum: &mut StreamSummary, out: &mut dyn FnMut(StreamEvent)) {
    let data = match item {
        SseItem::Comment(c) => {
            sum.keepalives += 1;
            out(StreamEvent::KeepAlive(c));
            return;
        }
        SseItem::Event { data, .. } => data,
    };
    if data.trim() == "[DONE]" {
        sum.end = StreamEnd::Done;
        out(StreamEvent::Done);
        return;
    }
    let chunk: Chunk = match serde_json::from_str(&data) {
        Ok(c) => c,
        Err(_) => {
            sum.malformed += 1;
            out(StreamEvent::Malformed(data));
            return;
        }
    };

    if !*started {
        *started = true;
        sum.id = chunk.id.clone();
        sum.model = chunk.model.clone();
        sum.provider = chunk.provider.clone();
        out(StreamEvent::Started { id: chunk.id, model: chunk.model, provider: chunk.provider });
    }

    // n > 1 is never requested, so only the first choice matters.
    if let Some(choice) = chunk.choices.into_iter().next() {
        if let Some(delta) = choice.delta.or(choice.message) {
            emit_reasoning(&delta, sum, out);
            if let Some(calls) = &delta.tool_calls {
                merge_tool_calls(&mut sum.tool_calls, calls);
            }
            if let Some(c) = delta.content.filter(|c| !c.is_empty()) {
                sum.content_chars += c.chars().count();
                sum.content.push_str(&c);
                out(StreamEvent::Content(c));
            }
        }
        // The usage chunk repeats the finish reason; report it only once.
        if let Some(reason) = choice.finish_reason
            && sum.finish_reason.is_none()
        {
            sum.finish_reason = Some(reason.clone());
            out(StreamEvent::Finish { reason, native_reason: choice.native_finish_reason });
        }
        if let Some(e) = choice.error {
            report_error(e, sum, out);
        }
    }
    if let Some(u) = chunk.usage {
        sum.usage = Some(u.clone());
        out(StreamEvent::Usage(u));
    }
    if let Some(e) = chunk.error {
        report_error(e, sum, out);
    }
}

fn merge_tool_calls(calls: &mut Vec<ToolCall>, deltas: &[ToolCallDelta]) {
    for d in deltas {
        let slot = match d.index {
            Some(i) => {
                while calls.len() <= i {
                    calls.push(ToolCall::default());
                }
                i
            }
            // Without an index a new id starts a new call; pieces without
            // either belong to the last one.
            None if d.id.is_some() || calls.is_empty() => {
                calls.push(ToolCall::default());
                calls.len() - 1
            }
            None => calls.len() - 1,
        };
        let call = &mut calls[slot];
        if let Some(id) = d.id.as_ref().filter(|id| !id.is_empty()) {
            call.id = id.clone();
        }
        if let Some(f) = &d.function {
            if let Some(name) = f.name.as_ref().filter(|n| !n.is_empty()) {
                call.name = name.clone();
            }
            match &f.arguments {
                Some(serde_json::Value::String(piece)) => call.arguments.push_str(piece),
                Some(serde_json::Value::Null) | None => {}
                Some(other) => call.arguments.push_str(&other.to_string()),
            }
        }
    }
}

pub(crate) fn report_error(e: ApiError, sum: &mut StreamSummary, out: &mut dyn FnMut(StreamEvent)) {
    if sum.error.is_none() {
        sum.error = Some(e.clone());
    }
    out(StreamEvent::Error(e));
}

fn emit_reasoning(delta: &Delta, sum: &mut StreamSummary, out: &mut dyn FnMut(StreamEvent)) {
    // `reasoning` (string) and `reasoning_details` usually carry the same
    // text. Use the plain string when present and fall back to the details so
    // the text is never shown twice.
    let plain = delta
        .reasoning
        .as_deref()
        .filter(|r| !r.is_empty())
        .or(delta.reasoning_content.as_deref().filter(|r| !r.is_empty()));
    let details = delta.reasoning_details.as_deref().unwrap_or(&[]);
    sum.encrypted_reasoning_parts += details.iter().filter(|d| d.kind == "reasoning.encrypted").count();
    if let Some(r) = plain {
        sum.reasoning_chars += r.chars().count();
        out(StreamEvent::Reasoning(r.to_owned()));
        return;
    }
    for d in details {
        let text = match d.kind.as_str() {
            "reasoning.text" => d.text.as_deref(),
            "reasoning.summary" => d.summary.as_deref(),
            _ => None,
        };
        if let Some(t) = text.filter(|t| !t.is_empty()) {
            sum.reasoning_chars += t.chars().count();
            out(StreamEvent::Reasoning(t.to_owned()));
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// Collected result of decoding a stream in arbitrary pieces.
    #[derive(Debug, Default, PartialEq)]
    struct Collected {
        content: String,
        reasoning: String,
        finishes: Vec<String>,
        errors: Vec<String>,
        keepalives: usize,
        usage_cost: Option<String>,
        done: bool,
        malformed: usize,
        started: usize,
    }

    fn run(chunks: &[&[u8]]) -> (Collected, StreamSummary) {
        let mut d = ChatStreamDecoder::new();
        let mut c = Collected::default();
        let mut sink = |e: StreamEvent| match e {
            StreamEvent::Started { .. } => c.started += 1,
            StreamEvent::KeepAlive(_) => c.keepalives += 1,
            StreamEvent::Reasoning(r) => c.reasoning.push_str(&r),
            StreamEvent::Content(t) => c.content.push_str(&t),
            StreamEvent::Finish { reason, .. } => c.finishes.push(reason),
            StreamEvent::Usage(u) => c.usage_cost = u.cost.map(|x| format!("{x:.8}")),
            StreamEvent::Error(e) => c.errors.push(e.to_string()),
            StreamEvent::Done => c.done = true,
            StreamEvent::Malformed(_) => c.malformed += 1,
        };
        for ch in chunks {
            d.feed(ch, &mut sink).unwrap();
        }
        d.finish(&mut sink);
        (c, d.summary)
    }

    /// Shaped like a real OpenRouter DeepSeek stream: keep-alive comments,
    /// reasoning deltas carrying both `reasoning` and `reasoning_details`,
    /// German text, the usage chunk repeating finish_reason, then [DONE].
    pub(crate) const DEEPSEEK_STREAM: &str = concat!(
        ": OPENROUTER PROCESSING\n\n",
        ": OPENROUTER PROCESSING\n\n",
        r#"data: {"id":"gen-1766000000-abc","provider":"DeepInfra","model":"deepseek/deepseek-v4.1-flash","object":"chat.completion.chunk","created":1766000000,"choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":"Der Nutzer fragt nach ","reasoning_details":[{"type":"reasoning.text","text":"Der Nutzer fragt nach ","format":"unknown","index":0}]},"finish_reason":null,"native_finish_reason":null,"logprobs":null}]}"#,
        "\n\n",
        r#"data: {"id":"gen-1766000000-abc","provider":"DeepInfra","model":"deepseek/deepseek-v4.1-flash","object":"chat.completion.chunk","created":1766000000,"choices":[{"index":0,"delta":{"role":"assistant","content":"","reasoning":"Größen.","reasoning_details":[{"type":"reasoning.text","text":"Größen.","format":"unknown","index":0}]},"finish_reason":null,"native_finish_reason":null,"logprobs":null}]}"#,
        "\n\n",
        r#"data: {"id":"gen-1766000000-abc","provider":"DeepInfra","model":"deepseek/deepseek-v4.1-flash","object":"chat.completion.chunk","created":1766000000,"choices":[{"index":0,"delta":{"role":"assistant","content":"Die Größe beträgt "},"finish_reason":null,"native_finish_reason":null,"logprobs":null}]}"#,
        "\n\n",
        r#"data: {"id":"gen-1766000000-abc","provider":"DeepInfra","model":"deepseek/deepseek-v4.1-flash","object":"chat.completion.chunk","created":1766000000,"choices":[{"index":0,"delta":{"role":"assistant","content":"42 cm – schön übersichtlich. 🙂"},"finish_reason":null,"native_finish_reason":null,"logprobs":null}]}"#,
        "\n\n",
        r#"data: {"id":"gen-1766000000-abc","provider":"DeepInfra","model":"deepseek/deepseek-v4.1-flash","object":"chat.completion.chunk","created":1766000000,"choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":"stop","native_finish_reason":"stop","logprobs":null}]}"#,
        "\n\n",
        r#"data: {"id":"gen-1766000000-abc","provider":"DeepInfra","model":"deepseek/deepseek-v4.1-flash","object":"chat.completion.chunk","created":1766000000,"choices":[{"index":0,"delta":{"role":"assistant","content":""},"finish_reason":"stop","native_finish_reason":"stop","logprobs":null}],"usage":{"prompt_tokens":1312,"completion_tokens":57,"total_tokens":1369,"cost":0.00020427,"is_byok":false,"prompt_tokens_details":{"cached_tokens":0,"cache_write_tokens":0,"audio_tokens":0},"cost_details":{"upstream_inference_cost":null,"upstream_inference_prompt_cost":0.00017056,"upstream_inference_completions_cost":0.00003363},"completion_tokens_details":{"reasoning_tokens":21,"image_tokens":0}}}"#,
        "\n\n",
        "data: [DONE]\n\n",
    );

    fn expected_deepseek() -> Collected {
        Collected {
            content: "Die Größe beträgt 42 cm – schön übersichtlich. 🙂".into(),
            reasoning: "Der Nutzer fragt nach Größen.".into(),
            finishes: vec!["stop".into()],
            errors: vec![],
            keepalives: 2,
            usage_cost: Some("0.00020427".into()),
            done: true,
            malformed: 0,
            started: 1,
        }
    }

    #[test]
    fn deepseek_stream_whole() {
        let (c, s) = run(&[DEEPSEEK_STREAM.as_bytes()]);
        assert_eq!(c, expected_deepseek());
        assert!(s.is_success());
        assert_eq!(s.provider.as_deref(), Some("DeepInfra"));
        let u = s.usage.unwrap();
        assert_eq!(u.prompt_tokens, Some(1312));
        assert_eq!(u.reasoning_tokens(), Some(21));
    }

    #[test]
    fn deepseek_stream_every_single_split() {
        // Covers splits inside "data:", inside JSON, inside umlauts, inside
        // the 4-byte emoji and between the two newlines of an event end.
        let b = DEEPSEEK_STREAM.as_bytes();
        for i in 0..=b.len() {
            let (c, _) = run(&[&b[..i], &b[i..]]);
            assert_eq!(c, expected_deepseek(), "split at byte {i}");
        }
    }

    #[test]
    fn deepseek_stream_tiny_chunks_with_crlf() {
        let crlf = DEEPSEEK_STREAM.replace('\n', "\r\n");
        for size in [1usize, 2, 3, 5, 7, 13, 64] {
            let chunks: Vec<&[u8]> = crlf.as_bytes().chunks(size).collect();
            let (c, _) = run(&chunks);
            assert_eq!(c, expected_deepseek(), "chunk size {size}");
        }
    }

    #[test]
    fn mid_stream_error_numeric_code() {
        let s = concat!(
            r#"data: {"id":"gen-x","provider":"Chutes","model":"deepseek/deepseek-v4-pro","choices":[{"index":0,"delta":{"content":"Teil"},"finish_reason":null}]}"#,
            "\n\n",
            r#"data: {"id":"gen-x","object":"chat.completion.chunk","created":1,"model":"deepseek/deepseek-v4-pro","provider":"Chutes","error":{"code":502,"message":"Provider disconnected unexpectedly"},"choices":[{"index":0,"delta":{"content":""},"finish_reason":"error"}]}"#,
            "\n\n",
        );
        let (c, sum) = run(&[s.as_bytes()]);
        assert_eq!(c.content, "Teil");
        assert_eq!(c.finishes, vec!["error"]);
        assert_eq!(c.errors, vec!["[502] Provider disconnected unexpectedly"]);
        assert!(!c.done);
        assert_eq!(sum.end, StreamEnd::Eof);
        assert!(!sum.is_success());
    }

    #[test]
    fn mid_stream_error_string_code_only_event() {
        // Error as the only event of a 200 response (legacy string code).
        let s = r#"data: {"error":{"code":"server_error","message":"No endpoints found matching your data policy","metadata":{"provider_name":null}},"choices":[{"index":0,"delta":{"content":""},"finish_reason":"error"}]}

data: [DONE]

"#;
        let (c, sum) = run(&[s.as_bytes()]);
        assert_eq!(c.errors.len(), 1);
        assert!(c.errors[0].starts_with("[server_error] No endpoints"));
        assert!(c.done);
        assert!(!sum.is_success(), "error-only stream must not count as success");
    }

    #[test]
    fn reasoning_only_in_details_and_encrypted_parts() {
        let s = concat!(
            r#"data: {"choices":[{"delta":{"content":null,"reasoning_details":[{"type":"reasoning.summary","summary":"Plan: "},{"type":"reasoning.encrypted","data":"[REDACTED]"}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"delta":{"reasoning_content":"native field"}}]}"#,
            "\n\n",
            "data: [DONE]\n\n"
        );
        let (c, sum) = run(&[s.as_bytes()]);
        assert_eq!(c.reasoning, "Plan: native field");
        assert_eq!(sum.encrypted_reasoning_parts, 1);
    }

    #[test]
    fn garbage_line_is_reported_not_fatal() {
        let s = "data: {not json\n\ndata: {\"choices\":[{\"delta\":{\"content\":\"ok\"}}]}\n\ndata: [DONE]\n\n";
        let (c, _) = run(&[s.as_bytes()]);
        assert_eq!(c.malformed, 1);
        assert_eq!(c.content, "ok");
    }

    #[test]
    fn truncated_stream_reports_eof() {
        let s = "data: {\"choices\":[{\"delta\":{\"content\":\"abgeschnit";
        let (c, sum) = run(&[s.as_bytes()]);
        // Incomplete JSON at EOF is malformed, and the end state says so.
        assert_eq!(c.malformed, 1);
        assert_eq!(sum.end, StreamEnd::Eof);
    }

    #[test]
    fn compatible_body_leaves_out_openrouter_fields() {
        let mut r = ChatRequest::new("gpt-5-mini");
        r.messages.push(Message::user_with_image_url("Was ist das?", "data:image/jpeg;base64,AAAA".into()));
        r.reasoning = Some(ReasoningOpts::effort("low"));
        let v: serde_json::Value = serde_json::from_slice(&compatible_body(&r, true)).unwrap();
        assert_eq!(v["model"], "gpt-5-mini");
        assert_eq!(v["stream_options"]["include_usage"], true);
        assert_eq!(v["messages"][0]["content"][1]["image_url"]["url"], "data:image/jpeg;base64,AAAA");
        assert!(v.get("provider").is_none() && v.get("reasoning").is_none(), "{v}");
        let v: serde_json::Value = serde_json::from_slice(&compatible_body(&r, false)).unwrap();
        assert!(v.get("stream_options").is_none());
    }

    #[test]
    fn usage_chunk_of_a_compatible_server() {
        // OpenAI with include_usage: the last chunk has no choices.
        let s = concat!(
            r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","model":"gpt-5-mini","choices":[{"index":0,"delta":{"content":"Hallo"},"finish_reason":null}]}"#,
            "\n\n",
            r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","model":"gpt-5-mini","choices":[{"index":0,"delta":{},"finish_reason":"stop"}]}"#,
            "\n\n",
            r#"data: {"id":"chatcmpl-1","object":"chat.completion.chunk","model":"gpt-5-mini","choices":[],"usage":{"prompt_tokens":20,"completion_tokens":5,"total_tokens":25,"prompt_tokens_details":{"cached_tokens":16},"completion_tokens_details":{"reasoning_tokens":2}}}"#,
            "\n\n",
            "data: [DONE]\n\n",
        );
        let (c, sum) = run(&[s.as_bytes()]);
        assert_eq!(c.content, "Hallo");
        assert!(sum.is_success());
        let u = sum.usage.unwrap();
        assert_eq!((u.prompt_tokens, u.completion_tokens, u.cost), (Some(20), Some(5), None));
        assert_eq!((u.cached_tokens(), u.reasoning_tokens()), (Some(16), Some(2)));
    }

    #[test]
    fn error_type_is_shown_when_there_is_no_code() {
        let e: ApiError = serde_json::from_str(r#"{"type":"overloaded_error","message":"Overloaded"}"#).unwrap();
        assert_eq!(e.to_string(), "[overloaded_error] Overloaded");
    }

    #[test]
    fn request_json_shapes() {
        let mut r = ChatRequest::new("deepseek/deepseek-v4.1-flash");
        r.messages.push(Message::text(Role::System, "kurz"));
        r.messages.push(Message::user_with_image_url("Was ist das?", "data:image/jpeg;base64,AAAA".into()));
        r.temperature = Some(0.3);
        r.reasoning = Some(ReasoningOpts::effort("low"));
        let v: serde_json::Value = serde_json::from_slice(&r.to_json()).unwrap();
        assert_eq!(v["stream"], true);
        assert_eq!(v["messages"][0]["content"], "kurz");
        assert_eq!(v["messages"][1]["content"][0]["type"], "text");
        assert_eq!(v["messages"][1]["content"][1]["image_url"]["url"], "data:image/jpeg;base64,AAAA");
        assert_eq!(v["provider"]["data_collection"], "deny");
        assert!(v["provider"].get("zdr").is_none());
        assert_eq!(v["reasoning"]["effort"], "low");
        assert!(v.get("max_tokens").is_none());
    }

    #[test]
    fn tool_calls_are_assembled_from_pieces() {
        // OpenAI style: the first piece names the call, the rest append to the
        // arguments; a second call follows with its own index.
        let s = concat!(
            r#"data: {"choices":[{"index":0,"delta":{"role":"assistant","content":null,"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"web_search","arguments":""}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"{\"query\":\"Haupt"}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":0,"function":{"arguments":"stadt Australien\"}"}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"index":0,"delta":{"tool_calls":[{"index":1,"id":"call_2","function":{"name":"fetch_page","arguments":"{\"url\":\"https://example.org/\"}"}}]}}]}"#,
            "\n\n",
            r#"data: {"choices":[{"index":0,"delta":{},"finish_reason":"tool_calls"}]}"#,
            "\n\n",
            "data: [DONE]\n\n",
        );
        for size in [1, 7, s.len()] {
            let chunks: Vec<&[u8]> = s.as_bytes().chunks(size).collect();
            let (c, sum) = run(&chunks);
            assert_eq!(c.content, "");
            assert!(sum.is_success(), "{sum:?}");
            assert_eq!(sum.finish_reason.as_deref(), Some("tool_calls"));
            assert_eq!(
                sum.tool_calls,
                [
                    ToolCall {
                        id: "call_1".into(),
                        name: "web_search".into(),
                        arguments: r#"{"query":"Hauptstadt Australien"}"#.into()
                    },
                    ToolCall {
                        id: "call_2".into(),
                        name: "fetch_page".into(),
                        arguments: r#"{"url":"https://example.org/"}"#.into()
                    },
                ]
            );
        }

        // Some local servers send the whole call at once, without an index
        // and with the arguments as an object.
        let s = concat!(
            r#"data: {"choices":[{"delta":{"tool_calls":[{"id":"c1","function":{"name":"web_search","arguments":{"query":"x"}}}]},"finish_reason":"tool_calls"}]}"#,
            "\n\n",
        );
        let (_, sum) = run(&[s.as_bytes()]);
        assert_eq!(sum.tool_calls.len(), 1);
        assert_eq!(sum.tool_calls[0].arguments, r#"{"query":"x"}"#);
    }

    #[test]
    fn tool_turns_serialize_like_chat_completions() {
        let mut r = ChatRequest::new("phi-4-mini");
        r.messages.push(Message::user("Wie heißt die Hauptstadt?"));
        r.messages.push(Message::assistant_tool_calls(
            "",
            vec![ToolCall { id: "c1".into(), name: "web_search".into(), arguments: r#"{"query":"x"}"#.into() }],
        ));
        r.messages.push(Message::tool_result("c1", "Canberra"));
        r.tools.push(ToolSpec {
            name: "web_search".into(),
            description: "Sucht im Web.".into(),
            parameters: serde_json::json!({"type": "object", "properties": {"query": {"type": "string"}}}),
        });
        r.tool_choice = Some("none".into());
        for body in [r.to_json(), compatible_body(&r, true)] {
            let v: serde_json::Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(v["messages"][1]["role"], "assistant");
            assert!(v["messages"][1]["content"].is_null());
            assert_eq!(v["messages"][1]["tool_calls"][0]["function"]["name"], "web_search");
            assert_eq!(v["messages"][1]["tool_calls"][0]["function"]["arguments"], r#"{"query":"x"}"#);
            assert_eq!(v["messages"][2]["role"], "tool");
            assert_eq!(v["messages"][2]["tool_call_id"], "c1");
            assert_eq!(v["messages"][2]["content"], "Canberra");
            assert_eq!(v["tools"][0]["type"], "function");
            assert_eq!(v["tools"][0]["function"]["name"], "web_search");
            assert_eq!(v["tool_choice"], "none");
            assert!(v["messages"][0].get("tool_calls").is_none());
        }
        let plain: serde_json::Value = serde_json::from_slice(&ChatRequest::new("m").to_json()).unwrap();
        assert!(plain.get("tools").is_none() && plain.get("tool_choice").is_none());
    }
}
