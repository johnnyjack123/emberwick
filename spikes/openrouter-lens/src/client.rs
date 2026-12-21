//! Blocking OpenRouter client on top of `ureq`.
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

use crate::chat::{ChatRequest, ChatStreamDecoder, ErrorEnvelope, StreamEnd, StreamEvent, StreamSummary};
use crate::error::{Error, Result};
use crate::models::{Model, parse_models};

pub const BASE_URL: &str = "https://openrouter.ai/api/v1";

/// App attribution headers. OpenRouter only uses them for its app rankings;
/// they carry no user data.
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

impl Default for Attribution {
    fn default() -> Self {
        Attribution { referer: "http://localhost/lens-assistant".into(), title: "Lens Assistant (Windows)".into(), hidden: true }
    }
}

#[derive(Debug, Clone)]
pub struct ClientConfig {
    pub base_url: String,
    pub api_key: Option<String>,
    pub attribution: Option<Attribution>,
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
            base_url: BASE_URL.into(),
            api_key: None,
            attribution: Some(Attribution::default()),
            connect_timeout: Duration::from_secs(15),
            response_timeout: Duration::from_secs(90),
            idle_timeout: Duration::from_secs(90),
        }
    }
}

impl ClientConfig {
    pub fn from_env() -> Self {
        let key = std::env::var("OPENROUTER_API_KEY").ok().filter(|k| !k.trim().is_empty());
        ClientConfig { api_key: key, ..Default::default() }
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

pub struct OpenRouter {
    cfg: ClientConfig,
    agent: Agent,
}

pub fn tls_config() -> TlsConfig {
    #[cfg(feature = "tls-native")]
    {
        // SChannel with the Windows certificate store: no embedded root list,
        // and corporate TLS-inspection roots work like in the browser.
        TlsConfig::builder().provider(TlsProvider::NativeTls).root_certs(RootCerts::PlatformVerifier).build()
    }
    #[cfg(all(feature = "tls-rustls", not(feature = "tls-native")))]
    {
        TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(Arc::new(rustls::crypto::ring::default_provider()))
            .build()
    }
    #[cfg(all(feature = "tls-rustls-rustcrypto", not(any(feature = "tls-native", feature = "tls-rustls"))))]
    {
        TlsConfig::builder()
            .provider(TlsProvider::Rustls)
            .root_certs(RootCerts::WebPki)
            .unversioned_rustls_crypto_provider(Arc::new(rustls_rustcrypto::provider()))
            .build()
    }
}

/// Agent with the settings every request here needs. Status codes are not
/// turned into errors because OpenRouter's error bodies carry the useful
/// message.
pub fn build_agent(connect: Duration, response: Duration, per_read: Option<Duration>, max_redirects: u32) -> Agent {
    Agent::config_builder()
        .tls_config(tls_config())
        .http_status_as_error(false)
        .max_redirects(max_redirects)
        .timeout_connect(Some(connect))
        .timeout_recv_response(Some(response))
        .timeout_per_read(per_read)
        .user_agent(concat!("lens-assistant/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

impl OpenRouter {
    pub fn new(cfg: ClientConfig) -> Self {
        let agent = build_agent(cfg.connect_timeout, cfg.response_timeout, Some(cfg.idle_timeout), 3);
        OpenRouter { cfg, agent }
    }

    pub fn config(&self) -> &ClientConfig {
        &self.cfg
    }

    fn url(&self, path: &str) -> String {
        format!("{}{}", self.cfg.base_url.trim_end_matches('/'), path)
    }

    /// Public endpoint; no key needed.
    pub fn list_models(&self) -> Result<Vec<Model>> {
        let resp = self.agent.get(&self.url("/models")).header("Accept", "application/json").call()?;
        let status = resp.status().as_u16();
        let body = resp.into_body();
        if status != 200 {
            return Err(api_error(status, body));
        }
        // 32 MiB cap: today's list is ~1 MB; the cap only stops runaway bodies.
        Ok(parse_models(body.into_with_config().limit(32 << 20).reader())?)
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
        let key = self.cfg.api_key.as_deref().ok_or(Error::MissingApiKey)?;
        let body = req.to_json();
        // A dedicated agent per stream: shutting it down for cancellation must
        // not break other requests, and a shut-down agent refuses new ones.
        let agent =
            build_agent(self.cfg.connect_timeout, self.cfg.response_timeout, Some(self.cfg.idle_timeout), 0);
        cancel.attach(&agent);
        let res = self.run_stream(&agent, key, &body, cancel, tap, on_event);
        cancel.detach();
        res
    }

    fn run_stream(
        &self,
        agent: &Agent,
        key: &str,
        body: &[u8],
        cancel: &CancelToken,
        tap: &mut dyn FnMut(&[u8]),
        on_event: &mut dyn FnMut(&StreamEvent),
    ) -> Result<StreamSummary> {
        let mut rb = agent
            .post(&self.url("/chat/completions"))
            .header("Authorization", &format!("Bearer {key}"))
            .header("Content-Type", "application/json")
            .header("Accept", "text/event-stream");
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
            Err(e) => return Err(e.into()),
        };
        let status = resp.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(api_error(status, resp.into_body()));
        }

        let mut reader = resp.into_body().into_reader();
        let mut dec = ChatStreamDecoder::new();
        // Deltas are tens of bytes; 8 KiB never limits throughput.
        let mut buf = [0u8; 8 * 1024];
        let mut emit = |e: StreamEvent| on_event(&e);
        loop {
            if cancel.is_cancelled() {
                dec.summary.end = StreamEnd::Cancelled;
                break;
            }
            match reader.read(&mut buf) {
                Ok(0) => {
                    dec.finish(&mut emit);
                    if cancel.is_cancelled() && dec.summary.end != StreamEnd::Done {
                        // Socket shutdown can surface as a clean EOF.
                        dec.summary.end = StreamEnd::Cancelled;
                    }
                    break;
                }
                Ok(n) => {
                    tap(&buf[..n]);
                    if let Err(e) = dec.feed(&buf[..n], &mut emit) {
                        dec.summary.end = StreamEnd::Broken(e.to_string());
                        break;
                    }
                    if dec.summary.end == StreamEnd::Done {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    dec.summary.end = if cancel.is_cancelled() {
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
        Ok(dec.summary)
    }
}

fn is_timeout(e: &std::io::Error) -> bool {
    e.kind() == std::io::ErrorKind::TimedOut
        || e.get_ref()
            .and_then(|inner| inner.downcast_ref::<ureq::Error>())
            .is_some_and(|u| matches!(u, ureq::Error::Timeout(_)))
}

fn api_error(status: u16, body: ureq::Body) -> Error {
    let text = body.into_with_config().limit(64 * 1024).lossy_utf8(true).read_to_string().unwrap_or_default();
    let error = serde_json::from_str::<ErrorEnvelope>(&text).ok().map(|e| e.error);
    Error::Api { status, error, body: text }
}

#[cfg(test)]
mod tests {
    //! Transport tests against a local mock server speaking chunked HTTP, so
    //! the whole client loop runs without an API key or network.

    use super::*;
    use crate::chat::tests::DEEPSEEK_STREAM;
    use crate::chat::{Message, Role};
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};
    use std::sync::mpsc;
    use std::time::Instant;

    fn read_request(s: &mut TcpStream) -> String {
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = s.read(&mut buf).unwrap();
            data.extend_from_slice(&buf[..n]);
            if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
                let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
                let len: usize = head
                    .lines()
                    .find_map(|l| l.strip_prefix("content-length:"))
                    .map(|v| v.trim().parse().unwrap())
                    .unwrap_or(0);
                while data.len() < end + 4 + len {
                    let n = s.read(&mut buf).unwrap();
                    data.extend_from_slice(&buf[..n]);
                }
                return String::from_utf8_lossy(&data).into_owned();
            }
            if n == 0 {
                return String::from_utf8_lossy(&data).into_owned();
            }
        }
    }

    /// Starts a one-request server; the request text is sent back on the
    /// returned channel.
    fn mock(handler: impl FnOnce(&mut TcpStream) + Send + 'static) -> (String, mpsc::Receiver<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = l.local_addr().unwrap();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            let (mut s, _) = l.accept().unwrap();
            let req = read_request(&mut s);
            let _ = tx.send(req);
            handler(&mut s);
        });
        (format!("http://{addr}/api/v1"), rx)
    }

    fn sse_head(s: &mut TcpStream) {
        s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
    }

    fn chunk(s: &mut TcpStream, data: &[u8]) {
        let _ = write!(s, "{:x}\r\n", data.len());
        let _ = s.write_all(data);
        let _ = s.write_all(b"\r\n");
        let _ = s.flush();
    }

    fn client(base: String, idle: Duration) -> OpenRouter {
        OpenRouter::new(ClientConfig { base_url: base, api_key: Some("sk-test".into()), idle_timeout: idle, ..Default::default() })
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
        assert!(lower.contains("authorization: bearer sk-test"));
        assert!(lower.contains("accept: text/event-stream"));
        assert!(lower.contains("http-referer: http://localhost/lens-assistant"));
        assert!(lower.contains("x-openrouter-title: lens assistant (windows)"));
        assert!(lower.contains("x-openrouter-app-visibility: hidden"));
        assert!(req.contains(r#""provider":{"data_collection":"deny"}"#));
        assert!(req.contains("Wie groß?"));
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
        let c = OpenRouter::new(ClientConfig { api_key: None, ..Default::default() });
        assert!(matches!(c.chat_stream(&request(), &CancelToken::new(), &mut |_| {}), Err(Error::MissingApiKey)));
    }

    /// Network test: shutting down the agent aborts a TLS (SChannel) read,
    /// not just plain TCP. Run with `cargo test -- --ignored`.
    #[test]
    #[ignore]
    fn tls_shutdown_aborts_read() {
        let agent = build_agent(Duration::from_secs(10), Duration::from_secs(20), None, 3);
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
