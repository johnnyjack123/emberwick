//! Blocking LLM client on top of `ureq`, for OpenRouter, any Chat
//! Completions endpoint and Anthropic's Messages API.
//!
//! Blocking I/O on a worker thread is enough for one streaming request at a
//! time and avoids an async runtime (tokio alone would cost more RAM and
//! binary size than everything else here).

use std::io::Read;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use ureq::Agent;
use ureq::tls::{RootCerts, TlsConfig, TlsProvider};

use crate::anthropic::{self, AnthropicDecoder};
use crate::chat::{
    ChatRequest, ChatStreamDecoder, ErrorEnvelope, StreamDecoder, StreamEnd, StreamEvent, StreamSummary,
    compatible_body,
};
use crate::error::{Error, Result};
use crate::models::{Model, parse_models};
use crate::provider::{ProviderKind, Service};

/// OpenRouter's API; the default service.
pub const BASE_URL: &str = "https://openrouter.ai/api/v1";

/// API key, passed in by the caller (the app keeps it in the Windows
/// credential store). Never printed: `Debug` is redacted and there is no
/// `Display`.
#[derive(Clone, PartialEq, Eq)]
pub struct ApiKey(String);

impl ApiKey {
    /// `None` for an empty or blank key.
    pub fn new(key: impl Into<String>) -> Option<Self> {
        let key = key.into();
        let trimmed = key.trim();
        (!trimmed.is_empty()).then(|| ApiKey(trimmed.to_owned()))
    }

    pub(crate) fn expose(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Debug for ApiKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("ApiKey(<redacted>)")
    }
}

/// App attribution headers. OpenRouter only uses them for its app pages and
/// rankings; they carry no user data.
#[derive(Debug, Clone)]
pub struct Attribution {
    /// `HTTP-Referer`; required by OpenRouter for an app page to exist.
    pub referer: String,
    /// `X-OpenRouter-Title` (and legacy `X-Title`).
    pub title: String,
    /// `X-OpenRouter-App-Visibility: hidden` keeps the app out of public
    /// rankings. Only evaluated when OpenRouter first sees the app.
    pub hidden: bool,
}

impl Attribution {
    pub const DEFAULT_TITLE: &str = "Circle to Search";

    /// Attribution for an app called `title`, hidden from public rankings.
    pub fn new(title: impl Into<String>) -> Self {
        let title = title.into();
        let slug: String = title
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c.to_ascii_lowercase() } else { '-' })
            .collect::<String>()
            .split('-')
            .filter(|p| !p.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        Attribution { referer: format!("http://localhost/{slug}"), title, hidden: true }
    }
}

impl Default for Attribution {
    fn default() -> Self {
        Attribution::new(Self::DEFAULT_TITLE)
    }
}

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub kind: ProviderKind,
    pub base_url: String,
    pub api_key: Option<ApiKey>,
    pub attribution: Option<Attribution>,
    pub user_agent: String,
    pub connect_timeout: Duration,
    /// Until response headers arrive. OpenRouter answers quickly and then
    /// keeps the stream alive with comments, so this can stay short-ish.
    pub response_timeout: Duration,
    /// Maximum silence between two reads of the body. Keep-alive comments
    /// reset it, so it only fires on a dead connection.
    pub idle_timeout: Duration,
}

impl Default for ClientConfig {
    fn default() -> Self {
        ClientConfig {
            kind: ProviderKind::OpenRouter,
            base_url: BASE_URL.into(),
            api_key: None,
            attribution: Some(Attribution::default()),
            user_agent: concat!("circle-to-search/", env!("CARGO_PKG_VERSION")).into(),
            connect_timeout: Duration::from_secs(15),
            response_timeout: Duration::from_secs(90),
            idle_timeout: Duration::from_secs(90),
        }
    }
}

impl ClientConfig {
    /// OpenRouter with `api_key`.
    pub fn with_key(api_key: ApiKey) -> Self {
        ClientConfig { api_key: Some(api_key), ..Default::default() }
    }

    /// Any service; an empty `base_url` means the service's default.
    /// Attribution headers only go to OpenRouter, which defines them.
    pub fn for_service(kind: ProviderKind, base_url: &str, api_key: Option<ApiKey>) -> Self {
        let base_url = match base_url.trim() {
            "" => kind.default_base_url().to_string(),
            url => url.trim_end_matches('/').to_string(),
        };
        let attribution = (kind == ProviderKind::OpenRouter).then(Attribution::default);
        ClientConfig { kind, base_url, api_key, attribution, ..Default::default() }
    }
}

/// Cancels a running stream from any thread.
///
/// `cancel()` sets a flag and shuts the agent's socket down (`shutdown`,
/// both directions). The FIN reaches OpenRouter at once, which is what makes
/// it stop the model and billing on providers that support aborts.
///
/// Windows caveat (measured): unlike Linux, `shutdown` does not wake a
/// `recv` that is already blocked in another thread. The worker returns
/// `Cancelled` only when the next bytes arrive (a token or a keep-alive
/// comment) or the idle timeout fires. Callers must therefore never wait for
/// the worker after cancelling; the pill simply stops rendering, and closing
/// the pill ends the process, which closes the socket for good.
#[derive(Clone, Default)]
pub struct CancelToken {
    inner: Arc<CancelInner>,
}

#[derive(Default)]
struct CancelInner {
    flag: AtomicBool,
    agent: Mutex<Option<Agent>>,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        self.inner.flag.store(true, Ordering::SeqCst);
        if let Some(agent) = self.inner.agent.lock().unwrap().take() {
            agent.shutdown();
        }
    }

    pub fn is_cancelled(&self) -> bool {
        self.inner.flag.load(Ordering::SeqCst)
    }

    fn attach(&self, agent: &Agent) {
        let mut slot = self.inner.agent.lock().unwrap();
        // Checked under the lock so a cancel() racing with attach() can never
        // leave a live connection behind.
        if self.is_cancelled() {
            agent.clone().shutdown();
        } else {
            *slot = Some(agent.clone());
        }
    }

    fn detach(&self) {
        self.inner.agent.lock().unwrap().take();
    }
}

/// Blocking client for one service. Cheap to clone; clones share the
/// connection pool for the models list, while every chat stream gets its own
/// connection so it can be cancelled alone.
#[derive(Clone)]
pub struct Client {
    cfg: ClientConfig,
    agent: Agent,
    service: Service,
}

/// SChannel with the Windows certificate store: no embedded root list, and
/// corporate TLS-inspection roots work like in the browser.
fn tls_config() -> TlsConfig {
    TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build()
}

/// Agent with the settings every request here needs. Status codes are not
/// turned into errors because the error bodies carry the useful message.
fn build_agent(cfg: &ClientConfig, per_read: Option<Duration>, max_redirects: u32) -> Agent {
    Agent::config_builder()
        .tls_config(tls_config())
        .http_status_as_error(false)
        .max_redirects(max_redirects)
        .timeout_connect(Some(cfg.connect_timeout))
        .timeout_recv_response(Some(cfg.response_timeout))
        .timeout_per_read(per_read)
        .user_agent(cfg.user_agent.as_str())
        .build()
        .into()
}

impl Client {
    pub fn new(cfg: ClientConfig) -> Self {
        let agent = build_agent(&cfg, Some(cfg.idle_timeout), 3);
        let service = Service::new(cfg.kind, &cfg.base_url);
        Client { cfg, agent, service }
    }

    /// OpenRouter without a key: enough for its public model list.
    pub fn openrouter() -> Self {
        Client::new(ClientConfig::default())
    }

    pub fn config(&self) -> &ClientConfig {
        &self.cfg
    }

    pub fn kind(&self) -> ProviderKind {
        self.cfg.kind
    }

    /// The service as named in messages to the user.
    pub fn service(&self) -> &Service {
        &self.service
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.cfg.base_url.trim_end_matches('/'), path)
    }

    /// The service's model list. OpenRouter's is public and carries prices
    /// and modalities; the others need the key and list little more than ids.
    pub fn list_models(&self) -> Result<Vec<Model>> {
        let (path, key) = match self.cfg.kind {
            ProviderKind::OpenRouter => ("/models", None),
            ProviderKind::OpenAiCompatible => ("/models", self.cfg.api_key.as_ref()),
            ProviderKind::Anthropic => ("/models?limit=1000", Some(self.key()?)),
        };
        let rb = self.agent.get(&self.url(path)).header("Accept", "application/json");
        let rb = match (self.cfg.kind, key) {
            (ProviderKind::Anthropic, Some(k)) => {
                rb.header("x-api-key", k.expose()).header("anthropic-version", anthropic::VERSION)
            }
            (_, Some(k)) => rb.header("Authorization", &format!("Bearer {}", k.expose())),
            (_, None) => rb,
        };
        let resp = rb.call().map_err(|e| Error::Http(self.service.clone(), e))?;
        let status = resp.status().as_u16();
        let body = resp.into_body();
        if status != 200 {
            return Err(api_error(&self.service, status, body));
        }
        // 32 MiB cap: today's list is ~1 MB; the cap only stops runaway bodies.
        Ok(parse_models(body.into_with_config().limit(32 << 20).reader())?)
    }

    fn key(&self) -> Result<&ApiKey> {
        self.cfg.api_key.as_ref().ok_or_else(|| Error::MissingApiKey(self.service.clone()))
    }

    /// Streams a chat completion and reports every event to `on_event`.
    ///
    /// Returns `Err` only when the request fails before streaming starts.
    /// Everything after HTTP 200 (mid-stream errors, truncation, cancel,
    /// idle timeout) is described by the returned summary, because partial
    /// answers are still worth showing.
    pub fn chat_stream(
        &self,
        req: &ChatRequest,
        cancel: &CancelToken,
        on_event: &mut dyn FnMut(&StreamEvent),
    ) -> Result<StreamSummary> {
        self.chat_stream_tapped(req, cancel, &mut |_| {}, on_event)
    }

    /// Like [`chat_stream`](Self::chat_stream), but also hands every raw body
    /// chunk to `tap`, e.g. to record real streams as test fixtures.
    pub fn chat_stream_tapped(
        &self,
        req: &ChatRequest,
        cancel: &CancelToken,
        tap: &mut dyn FnMut(&[u8]),
        on_event: &mut dyn FnMut(&StreamEvent),
    ) -> Result<StreamSummary> {
        let key = match self.cfg.kind.needs_key() {
            true => Some(self.key()?),
            false => self.cfg.api_key.as_ref(),
        };
        match self.cfg.kind {
            ProviderKind::OpenRouter => {
                self.stream(key, &req.to_json(), "/chat/completions", ChatStreamDecoder::new(), cancel, tap, on_event)
            }
            ProviderKind::Anthropic => {
                self.stream(key, &anthropic::body(req), "/messages", AnthropicDecoder::new(), cancel, tap, on_event)
            }
            ProviderKind::OpenAiCompatible => {
                let first = compatible_body(req, true);
                match self.stream(key, &first, "/chat/completions", ChatStreamDecoder::new(), cancel, tap, on_event) {
                    // Older or strict servers reject the usage option; the
                    // answer matters more than the token counts.
                    Err(Error::Api { status: 400 | 422, body, .. }) if body.contains("stream_options") => {
                        let plain = compatible_body(req, false);
                        self.stream(key, &plain, "/chat/completions", ChatStreamDecoder::new(), cancel, tap, on_event)
                    }
                    other => other,
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stream(
        &self,
        key: Option<&ApiKey>,
        body: &[u8],
        path: &str,
        dec: impl StreamDecoder,
        cancel: &CancelToken,
        tap: &mut dyn FnMut(&[u8]),
        on_event: &mut dyn FnMut(&StreamEvent),
    ) -> Result<StreamSummary> {
        // A dedicated agent per stream: shutting it down for cancellation must
        // not break other requests, and a shut-down agent refuses new ones.
        let agent = build_agent(&self.cfg, Some(self.cfg.idle_timeout), 0);
        cancel.attach(&agent);
        let res = self.run_stream(&agent, key, body, path, dec, cancel, tap, on_event);
        cancel.detach();
        res
    }

    #[allow(clippy::too_many_arguments)]
    fn run_stream(
        &self,
        agent: &Agent,
        key: Option<&ApiKey>,
        body: &[u8],
        path: &str,
        mut dec: impl StreamDecoder,
        cancel: &CancelToken,
        tap: &mut dyn FnMut(&[u8]),
        on_event: &mut dyn FnMut(&StreamEvent),
    ) -> Result<StreamSummary> {
        let mut rb = agent
            .post(&self.url(path))
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream");
        rb = match (self.cfg.kind, key) {
            (ProviderKind::Anthropic, Some(k)) => {
                rb.header("x-api-key", k.expose()).header("anthropic-version", anthropic::VERSION)
            }
            (_, Some(k)) => rb.header("Authorization", &format!("Bearer {}", k.expose())),
            (_, None) => rb,
        };
        if let Some(a) = &self.cfg.attribution {
            rb = rb.header("HTTP-Referer", &a.referer).header("X-OpenRouter-Title", &a.title).header("X-Title", &a.title);
            if a.hidden {
                rb = rb.header("X-OpenRouter-App-Visibility", "hidden");
            }
        }
        let resp = match rb.send(body) {
            Ok(r) => r,
            Err(_) if cancel.is_cancelled() => {
                return Ok(StreamSummary { end: StreamEnd::Cancelled, ..Default::default() });
            }
            Err(e) => return Err(Error::Http(self.service.clone(), e)),
        };
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(api_error(&self.service, status, resp.into_body()));
        }

        let mut reader = resp.into_body().into_reader();
        // Deltas are tens of bytes; 8 KiB never limits throughput.
        let mut buf = [0u8; 8 * 1024];
        let mut emit = |e: StreamEvent| on_event(&e);
        loop {
            if cancel.is_cancelled() {
                dec.summary().end = StreamEnd::Cancelled;
                break;
            }
            match reader.read(&mut buf) {
                Ok(0) => {
                    dec.finish(&mut emit);
                    if cancel.is_cancelled() && dec.summary().end != StreamEnd::Done {
                        // Socket shutdown can surface as a clean EOF.
                        dec.summary().end = StreamEnd::Cancelled;
                    }
                    break;
                }
                Ok(n) => {
                    tap(&buf[..n]);
                    if let Err(e) = dec.feed(&buf[..n], &mut emit) {
                        dec.summary().end = StreamEnd::Broken(e.to_string());
                        break;
                    }
                    if dec.summary().end == StreamEnd::Done {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    dec.summary().end = if cancel.is_cancelled() {
                        StreamEnd::Cancelled
                    } else if is_timeout(&e) {
                        StreamEnd::IdleTimeout
                    } else {
                        StreamEnd::Broken(e.to_string())
                    };
                    break;
                }
            }
        }
                let kind = self.cfg.kind;
        let sum = dec.summary();
        // Some local servers close after the last chunk without `[DONE]`;
        // a clean finish reason says the answer is complete anyway.
        if kind == ProviderKind::OpenAiCompatible
            && sum.end == StreamEnd::Eof
            && sum.error.is_none()
            && sum.finish_reason.as_deref().is_some_and(|r| r != "error")
        {
            sum.end = StreamEnd::Done;
        }
        Ok(std::mem::take(sum))
    }
}

fn is_timeout(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::TimedOut
        || e.get_ref()
            .and_then(|inner| inner.downcast_ref::<ureq::Error>())
            .is_some_and(|u| matches!(u, ureq::Error::Timeout(_)))
}

fn api_error(service: &Service, status: u16, body: ureq::Body) -> Error {
    let text = body.into_with_config().limit(64 * 1024).lossy_utf8(true).read_to_string().unwrap_or_default();
    let error = serde_json::from_str::<ErrorEnvelope>(&text).ok().map(|e| Box::new(e.error));
    Error::Api { service: service.clone(), status, error, body: text }
}

#[cfg(test)]
mod tests {
    //! Transport tests against a local mock server speaking chunked HTTP, so
    //! the whole client loop runs without an API key or network.

    use super::*;
    use crate::chat::tests::DEEPSEEK_STREAM;
    use crate::chat::{Message, Role};
    use crate::mock::{chunk, mock, sse_head};
    use std::io::Write;
    use std::sync::mpsc;
    use std::time::Instant;

    fn client(base: String, idle: Duration) -> Client {
        Client::new(ClientConfig { base_url: base, api_key: ApiKey::new("test-key"), idle_timeout: idle, ..Default::default() })
    }

    fn request() -> ChatRequest {
        let mut r = ChatRequest::new("deepseek/deepseek-v4.1-flash");
        r.messages.push(Message::text(Role::User, "Wie groß?"));
        r
    }

    #[test]
    fn streams_over_chunked_http_with_odd_splits() {
        let (base, req_rx) = mock(|s| {
            sse_head(s);
            // 5-byte HTTP chunks with tiny pauses: line, JSON and UTF-8
            // boundaries all land mid-chunk, like a slow mobile link.
            for piece in DEEPSEEK_STREAM.as_bytes().chunks(5) {
                chunk(s, piece);
                std::thread::sleep(Duration::from_micros(200));
            }
            chunk(s, b"");
        });
        let mut content = String::new();
        let mut reasoning = String::new();
        let sum = client(base, Duration::from_secs(5))
            .chat_stream(&request(), &CancelToken::new(), &mut |e| match e {
                StreamEvent::Content(c) => content.push_str(c),
                StreamEvent::Reasoning(r) => reasoning.push_str(r),
                _ => {}
            })
            .unwrap();
        assert_eq!(content, "Die Größe beträgt 42 cm – schön übersichtlich. 🙂");
        assert_eq!(reasoning, "Der Nutzer fragt nach Größen.");
        assert!(sum.is_success(), "{sum:?}");
        assert_eq!(sum.usage.unwrap().cost, Some(0.00020427));

        let req = req_rx.recv().unwrap();
        let lower = req.to_ascii_lowercase();
        assert!(req.starts_with("POST /api/v1/chat/completions "));
        assert!(lower.contains("authorization: bearer test-key"));
        assert!(lower.contains("accept: text/event-stream"));
        assert!(lower.contains("http-referer: http://localhost/circle-to-search"));
        assert!(lower.contains("x-openrouter-title: circle to search"));
        assert!(lower.contains("x-title: circle to search"));
        assert!(lower.contains("user-agent: circle-to-search/"));
        assert!(lower.contains("x-openrouter-app-visibility: hidden"));
        assert!(req.contains(r#""provider":{"data_collection":"deny"}"#));
        assert!(req.contains("Wie groß?"));
    }

    fn compatible(base: String, key: Option<&str>) -> Client {
        let mut cfg = ClientConfig::for_service(ProviderKind::OpenAiCompatible, &base, key.and_then(ApiKey::new));
        cfg.idle_timeout = Duration::from_secs(5);
        Client::new(cfg)
    }

    fn json_response(s: &mut std::net::TcpStream, status: &str, body: &str) {
        let _ = write!(
            s,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
    }

    #[test]
    fn compatible_endpoint_without_key_or_done() {
        // Like a local server: no key, usage in the last chunk, and the
        // connection closes after the finish reason without `[DONE]`.
        let (base, req_rx) = mock(|s| {
            sse_head(s);
            chunk(s, br#"data: {"id":"c1","model":"qwen3-8b","choices":[{"index":0,"delta":{"role":"assistant","content":"Hallo"}}]}"#);
            chunk(s, b"\n\n");
            chunk(s, br#"data: {"id":"c1","model":"qwen3-8b","choices":[{"index":0,"delta":{},"finish_reason":"stop"}],"usage":{"prompt_tokens":12,"completion_tokens":3,"total_tokens":15}}"#);
            chunk(s, b"\n\n");
            chunk(s, b"");
        });
        let c = compatible(base, None);
        assert!(c.service().name.starts_with("127.0.0.1:"), "named after host and port");
        let mut content = String::new();
        let sum = c
            .chat_stream(&request(), &CancelToken::new(), &mut |e| {
                if let StreamEvent::Content(t) = e {
                    content.push_str(t)
                }
            })
            .unwrap();
        assert_eq!(content, "Hallo");
        assert!(sum.is_success(), "{sum:?}");
        assert_eq!(sum.usage.unwrap().prompt_tokens, Some(12));
        let req = req_rx.recv().unwrap();
        let lower = req.to_ascii_lowercase();
        assert!(req.starts_with("POST /api/v1/chat/completions "));
        assert!(!lower.contains("authorization:"), "no key, no header");
        assert!(!lower.contains("x-openrouter-title") && !lower.contains("http-referer"));
        assert!(req.contains(r#""stream_options":{"include_usage":true}"#));
        assert!(!req.contains(r#""provider""#));
    }

    #[test]
    fn compatible_endpoint_retries_without_stream_options() {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", l.local_addr().unwrap());
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for attempt in 0..2 {
                let (mut s, _) = l.accept().unwrap();
                let req = crate::mock::read_request(&mut s);
                let _ = tx.send(req);
                if attempt == 0 {
                    let body = r#"{"object":"error","message":"Extra inputs are not permitted: stream_options","type":"invalid_request_error"}"#;
                    json_response(&mut s, "422 Unprocessable Entity", body);
                } else {
                    sse_head(&mut s);
                    chunk(&mut s, b"data: {\"choices\":[{\"delta\":{\"content\":\"ok\"},\"finish_reason\":\"stop\"}]}\n\ndata: [DONE]\n\n");
                    chunk(&mut s, b"");
                }
            }
        });
        let sum = compatible(base, Some("sk-test")).chat_stream(&request(), &CancelToken::new(), &mut |_| {}).unwrap();
        assert!(sum.is_success(), "{sum:?}");
        let first = rx.recv().unwrap();
        let second = rx.recv().unwrap();
        assert!(first.contains("stream_options") && !second.contains("stream_options"));
        assert!(second.to_ascii_lowercase().contains("authorization: bearer sk-test"));
    }

    #[test]
    fn compatible_error_names_the_service() {
        let (base, _rx) = mock(|s| {
            json_response(s, "401 Unauthorized", r#"{"error":{"message":"Incorrect API key provided","type":"invalid_request_error","code":"invalid_api_key"}}"#);
        });
        match compatible(base, Some("sk-test")).chat_stream(&request(), &CancelToken::new(), &mut |_| {}) {
            Err(e @ Error::Api { status: 401, .. }) => {
                let text = e.to_string();
                assert!(text.starts_with("127.0.0.1:"), "{text}");
                assert!(text.ends_with(" hat den API-Schlüssel abgelehnt. Bitte in den Einstellungen prüfen."), "{text}");
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn anthropic_stream_over_http() {
        let (base, req_rx) = mock(|s| {
            sse_head(s);
            for piece in crate::anthropic::tests::CLAUDE_STREAM.as_bytes().chunks(7) {
                chunk(s, piece);
            }
            chunk(s, b"");
        });
        let mut cfg = ClientConfig::for_service(ProviderKind::Anthropic, &base, ApiKey::new("sk-ant-test"));
        cfg.idle_timeout = Duration::from_secs(5);
        let mut content = String::new();
        let mut reasoning = String::new();
        let sum = Client::new(cfg)
            .chat_stream(&request(), &CancelToken::new(), &mut |e| match e {
                StreamEvent::Content(c) => content.push_str(c),
                StreamEvent::Reasoning(r) => reasoning.push_str(r),
                _ => {}
            })
            .unwrap();
        assert_eq!(content, "Die Größe beträgt 42 cm – schön übersichtlich. 🙂");
        assert_eq!(reasoning, "Der Nutzer fragt nach Größen.");
        assert!(sum.is_success(), "{sum:?}");
        assert_eq!(sum.usage.unwrap().completion_tokens, Some(57));
        let req = req_rx.recv().unwrap();
        let lower = req.to_ascii_lowercase();
        assert!(req.starts_with("POST /api/v1/messages "));
        assert!(lower.contains("x-api-key: sk-ant-test"));
        assert!(lower.contains(&format!("anthropic-version: {}", crate::anthropic::VERSION)));
        assert!(!lower.contains("authorization:") && !lower.contains("http-referer"));
        assert!(req.contains(r#""max_tokens":32000"#));
    }

    #[test]
    fn anthropic_error_body_is_parsed() {
        let (base, _rx) = mock(|s| {
            json_response(
                s,
                "529 Overloaded",
                r#"{"type":"error","error":{"type":"overloaded_error","message":"Overloaded"},"request_id":"req_1"}"#,
            );
        });
        let c = Client::new(ClientConfig::for_service(ProviderKind::Anthropic, &base, ApiKey::new("k")));
        match c.chat_stream(&request(), &CancelToken::new(), &mut |_| {}) {
            Err(e @ Error::Api { status: 529, .. }) => {
                assert_eq!(e.to_string(), "Anthropic ist gerade überlastet oder nicht erreichbar: Overloaded")
            }
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn model_lists_of_other_services() {
        let (base, req_rx) = mock(|s| {
            json_response(
                s,
                "200 OK",
                r#"{"data":[{"type":"model","id":"claude-opus-5-6","display_name":"Claude Opus 5.6","created_at":"2026-11-01T00:00:00Z"}],"has_more":false}"#,
            );
        });
        let c = Client::new(ClientConfig::for_service(ProviderKind::Anthropic, &base, ApiKey::new("k")));
        let models = c.list_models().unwrap();
        assert_eq!((models[0].id.as_str(), models[0].name.as_str()), ("claude-opus-5-6", "Claude Opus 5.6"));
        let req = req_rx.recv().unwrap().to_ascii_lowercase();
        assert!(req.starts_with("get /api/v1/models?limit=1000 ") && req.contains("x-api-key: k"));

        let (base, req_rx) = mock(|s| {
            json_response(s, "200 OK", r#"{"object":"list","data":[{"id":"mistral-small-latest","object":"model","owned_by":"mistralai"}]}"#);
        });
        let models = compatible(base, Some("sk-m")).list_models().unwrap();
        assert_eq!(models[0].id, "mistral-small-latest");
        assert!(req_rx.recv().unwrap().to_ascii_lowercase().contains("authorization: bearer sk-m"));
    }

    #[test]
    fn cancel_stops_stream_and_server_sees_disconnect() {
        // Server behaves like OpenRouter while a model queues: keep-alive
        // comments every 250 ms. It reports when a write first fails, i.e.
        // when it has noticed that the client is gone.
        let (gone_tx, gone_rx) = mpsc::channel();
        let (base, _rx) = mock(move |s| {
            sse_head(s);
            let t = Instant::now();
            while t.elapsed() < Duration::from_secs(10) {
                let ka = ": OPENROUTER PROCESSING\n\n";
                let r = write!(s, "{:x}\r\n{ka}\r\n", ka.len()).and_then(|_| s.flush());
                if r.is_err() {
                    let _ = gone_tx.send(Instant::now());
                    return;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        });
        let cancel = CancelToken::new();
        let c2 = cancel.clone();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let r = client(base, Duration::from_secs(60)).chat_stream(&request(), &c2, &mut |_| {});
            let _ = tx.send(r.map(|s| s.end));
        });
        std::thread::sleep(Duration::from_millis(600));
        let t_cancel = Instant::now();
        cancel.cancel();
        let end = rx.recv_timeout(Duration::from_secs(3)).expect("stream did not stop after cancel").unwrap();
        let client_done = t_cancel.elapsed();
        assert_eq!(end, StreamEnd::Cancelled);
        // Bounded by the keep-alive interval (Windows does not wake a blocked
        // recv on shutdown; the next keep-alive does).
        assert!(client_done < Duration::from_millis(1000), "client took {client_done:?}");
        let gone = gone_rx.recv_timeout(Duration::from_secs(3)).expect("server never noticed the abort");
        eprintln!("client returned after {client_done:?}, server noticed after {:?}", gone - t_cancel);
    }

    #[test]
    fn cancel_before_start_is_honoured() {
        let (base, _rx) = mock(|s| {
            sse_head(s);
            std::thread::sleep(Duration::from_secs(5));
        });
        let cancel = CancelToken::new();
        cancel.cancel();
        let sum = client(base, Duration::from_secs(60)).chat_stream(&request(), &cancel, &mut |_| {}).unwrap();
        assert_eq!(sum.end, StreamEnd::Cancelled);
    }

    #[test]
    fn idle_timeout_fires_on_silent_connection() {
        let (base, _rx) = mock(|s| {
            sse_head(s);
            chunk(s, b"data: {\"choices\":[{\"delta\":{\"content\":\"Hal\"}}]}\n\n");
            std::thread::sleep(Duration::from_secs(5));
        });
        let t0 = Instant::now();
        let mut got = String::new();
        let sum = client(base, Duration::from_millis(400))
            .chat_stream(&request(), &CancelToken::new(), &mut |e| {
                if let StreamEvent::Content(c) = e {
                    got.push_str(c)
                }
            })
            .unwrap();
        assert_eq!(sum.end, StreamEnd::IdleTimeout);
        assert_eq!(got, "Hal", "partial answer is kept");
        assert!(t0.elapsed() < Duration::from_secs(3));
    }

    #[test]
    fn http_error_body_is_parsed() {
        let (base, _rx) = mock(|s| {
            let body = r#"{"error":{"code":401,"message":"No auth credentials found"}}"#;
            let _ = write!(
                s,
                "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
        });
        match client(base, Duration::from_secs(5)).chat_stream(&request(), &CancelToken::new(), &mut |_| {}) {
            Err(Error::Api { status: 401, error: Some(e), .. }) => assert_eq!(e.message, "No auth credentials found"),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn connection_drop_without_done_is_eof() {
        let (base, _rx) = mock(|s| {
            sse_head(s);
            chunk(s, b"data: {\"choices\":[{\"delta\":{\"content\":\"abgebroch\"}}]}\n\n");
            // Close without the terminating zero-length chunk.
        });
        let sum = client(base, Duration::from_secs(5)).chat_stream(&request(), &CancelToken::new(), &mut |_| {}).unwrap();
        assert!(matches!(sum.end, StreamEnd::Eof | StreamEnd::Broken(_)), "{:?}", sum.end);
        assert!(!sum.is_success());
    }

    #[test]
    fn missing_key_fails_fast() {
        let c = Client::new(ClientConfig { api_key: None, ..Default::default() });
        assert!(matches!(c.chat_stream(&request(), &CancelToken::new(), &mut |_| {}), Err(Error::MissingApiKey(_))));
        let c = Client::new(ClientConfig::for_service(ProviderKind::Anthropic, "", None));
        match c.chat_stream(&request(), &CancelToken::new(), &mut |_| {}) {
            Err(e @ Error::MissingApiKey(_)) => assert_eq!(e.to_string(), "Es ist kein API-Schlüssel für Anthropic hinterlegt."),
            other => panic!("unexpected {other:?}"),
        }
    }

    #[test]
    fn api_key_is_never_printed() {
        let key = ApiKey::new("  very-secret-value \n").unwrap();
        assert_eq!(key.expose(), "very-secret-value");
        let cfg = ClientConfig::with_key(key);
        assert!(!format!("{cfg:?}").contains("very-secret-value"));
        assert!(ApiKey::new("   ").is_none());
    }

    #[test]
    fn attribution_is_configurable() {
        let a = Attribution::new("Mein Lens (Test)");
        assert_eq!(a.referer, "http://localhost/mein-lens-test");
        assert_eq!(a.title, "Mein Lens (Test)");
    }

    /// Network test: shutting down the agent aborts a TLS (SChannel) read,
    /// not just plain TCP. Run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn tls_shutdown_aborts_read() {
        let agent = build_agent(&ClientConfig::default(), None, 3);
        let resp = agent.get("https://openrouter.ai/api/v1/models").call().unwrap();
        let mut r = resp.into_body().into_reader();
        let mut buf = [0u8; 1024];
        let mut total = 0;
        let killer = agent.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            killer.shutdown();
        });
        let t0 = Instant::now();
        let outcome = loop {
            match r.read(&mut buf) {
                Ok(0) => break "eof",
                Ok(n) => total += n,
                Err(_) => break "error",
            }
            std::thread::sleep(Duration::from_millis(20));
        };
        eprintln!("read {total} bytes, then {outcome} after {:?}", t0.elapsed());
        assert!(t0.elapsed() < Duration::from_secs(5));
        assert!(total < 900_000, "should stop well before the ~1 MB body ends");
    }
}
