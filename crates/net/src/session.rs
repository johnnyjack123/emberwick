//! One streaming chat request on a background thread, as events. With tools,
//! the session runs the rounds of calls and results until the model answers.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use crate::chat::{ChatRequest, Message, Part, Role, StreamEnd, StreamEvent, StreamSummary, ToolCall, ToolSpec, Usage};
use crate::client::{CancelToken, Client};
use crate::error::Error;
use crate::textcall::Detector;
pub use crate::textcall::parse_text_call;

/// Called after every event, from the session's thread. Use it to wake the
/// UI thread (e.g. `PostMessageW`); it must not block.
pub type Waker = Box<dyn Fn() + Send + Sync>;

/// A search result or a page the answer may draw on, for the source list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Source {
    pub title: String,
    pub url: String,
    /// The page itself was read, not just found.
    pub read: bool,
}

#[derive(Debug)]
pub enum ChatEvent {
    /// The first chunk arrived. Model and provider may differ from the
    /// request when OpenRouter falls back; only OpenRouter names the
    /// upstream provider.
    Started { model: Option<String>, provider: Option<String> },
    /// Reasoning ("thinking") text delta.
    Reasoning(String),
    /// Answer text delta (Markdown).
    Content(String),
    /// Token counts, and the cost in USD where the service reports it
    /// (OpenRouter). Anthropic sends counts twice: at the start and at the
    /// end. With tools, the counts of all rounds so far.
    Usage(Usage),
    /// What happens before or between answers, for the UI ("Searching the
    /// web: …", "Starting Foundry Local …"). In the UI language.
    Status(String),
    /// A source the answer may draw on.
    Source(Source),
    /// The model wants to open `url`, which appeared nowhere the user put it.
    /// The UI asks and answers with [`ChatSession::confirm`]; until then the
    /// session waits (a cancel or two minutes count as "no").
    Confirm { id: u64, url: String },
    /// The tool calls of a round and their results, in order, to keep in
    /// the conversation before the answer ([`Message::portable`]).
    ToolTurn(Vec<Message>),
    /// Something went wrong; text received so far stays valid. More than one
    /// may arrive (a provider error, then the truncated stream).
    Error(Error),
    /// Always the last event, also after errors and cancellation. Boxed:
    /// it is sent once and would otherwise double every event's size.
    Done(Box<StreamSummary>),
}

/// Functions a model may call. Implementations must be read-only: their
/// results carry text from the web, and nothing in it may cause an action.
pub trait Tools: Send + Sync {
    /// The functions, for models with tool calling.
    fn specs(&self) -> Vec<ToolSpec>;
    /// Runs one call and returns the text for the model.
    fn run(&self, call: &ToolCall, progress: &Progress) -> String;
    /// Rules for the system prompt, whichever way the model calls tools.
    fn instructions(&self) -> String {
        String::new()
    }
    /// Instructions for models without tool calling: they ask for a tool by
    /// answering with one line (see [`parse_text_call`]).
    fn text_protocol(&self) -> String;
}

/// How the model asks for tools.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolMode {
    /// The API's own tool calling (`tools` in the request).
    Native,
    /// A line like `[[search: …]]` as the whole answer; for models and servers
    /// without tool calling.
    Text,
}

/// Prepares the service on the session's thread before the first request,
/// e.g. starts a local server and loads the model.
pub type Prepare = Box<dyn FnOnce(&Progress) -> Result<Prepared, Error> + Send>;

/// What preparing changed.
#[derive(Default)]
pub struct Prepared {
    /// The client to use instead, if the address changed.
    pub client: Option<Client>,
    /// The model name the server expects instead of the configured one.
    pub model: Option<String>,
}

/// What a session may do besides streaming one answer.
#[derive(Default)]
pub struct SessionOptions {
    pub tools: Option<Arc<dyn Tools>>,
    pub mode: Option<ToolMode>,
    pub prepare: Option<Prepare>,
    /// Tool rounds before the model must answer; default [`MAX_TOOL_ROUNDS`].
    pub max_rounds: Option<usize>,
}

/// Tool rounds per question. Each round is a full request; more than a few
/// searches rarely help a short answer and cost tokens (and search credits).
pub const MAX_TOOL_ROUNDS: usize = 4;

/// A user who stepped away should not leave a request hanging forever.
const CONFIRM_TIMEOUT: Duration = Duration::from_secs(120);

/// A chat completion streaming on its own thread.
///
/// The UI thread polls [`try_recv`](Self::try_recv) (or waits on
/// [`events`](Self::events)) and never blocks on the network. Dropping the
/// session or calling [`cancel`](Self::cancel) closes the connection, which
/// makes the service stop the model and billing where it supports that. The
/// thread itself only notices with the next byte from the server (Windows
/// does not wake a blocked `recv` on shutdown), so nothing should wait for
/// it; the worker process exiting closes the socket for good.
pub struct ChatSession {
    events: Receiver<ChatEvent>,
    cancel: CancelToken,
    answers: Sender<(u64, bool)>,
}

impl ChatSession {
    pub fn start(client: &Client, request: ChatRequest, waker: Option<Waker>) -> Self {
        Self::start_with(client, request, SessionOptions::default(), waker)
    }

    /// Like [`start`](Self::start), with tools and a preparation step.
    pub fn start_with(client: &Client, request: ChatRequest, options: SessionOptions, waker: Option<Waker>) -> Self {
        let (tx, events) = mpsc::channel();
        let (answers, answer_rx) = mpsc::channel();
        let cancel = CancelToken::new();
        let worker = Worker { tx, waker: waker.map(Arc::new), answers: Arc::new(Mutex::new(answer_rx)), next_id: Arc::default() };
        let (client, token) = (client.clone(), cancel.clone());
        let spawned = std::thread::Builder::new().name("chat".into()).spawn({
            let worker = worker.clone();
            move || worker.run(client, request, options, &token)
        });
        if let Err(e) = spawned {
            worker.emit(ChatEvent::Error(Error::Io(e)));
            worker.emit(ChatEvent::Done(Box::new(StreamSummary { end: StreamEnd::Failed, ..Default::default() })));
        }
        ChatSession { events, cancel, answers }
    }

    /// Stops the stream. Returns at once; a final `Done` event with
    /// [`StreamEnd::Cancelled`] may still arrive.
    pub fn cancel(&self) {
        self.cancel.cancel();
    }

    /// The user's answer to [`ChatEvent::Confirm`] `id`.
    pub fn confirm(&self, id: u64, allow: bool) {
        let _ = self.answers.send((id, allow));
    }

    pub fn events(&self) -> &Receiver<ChatEvent> {
        &self.events
    }

    /// Next event if one is waiting; never blocks.
    pub fn try_recv(&self) -> Option<ChatEvent> {
        self.events.try_recv().ok()
    }
}

impl Drop for ChatSession {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

/// Handed to tools and the preparation step: reports progress and asks the
/// user, from the session's thread.
pub struct Progress<'a> {
    worker: &'a Worker,
    cancel: &'a CancelToken,
}

impl Progress<'_> {
    pub fn status(&self, text: impl Into<String>) {
        self.worker.emit(ChatEvent::Status(text.into()));
    }

    pub fn source(&self, source: Source) {
        self.worker.emit(ChatEvent::Source(source));
    }

    pub fn is_cancelled(&self) -> bool {
        self.cancel.is_cancelled()
    }

    /// Asks the user whether `url` may be opened; blocks until the answer,
    /// a cancel or the timeout (both "no").
    pub fn confirm(&self, url: &str) -> bool {
        let id = {
            let mut n = self.worker.next_id.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *n += 1;
            *n
        };
        self.worker.emit(ChatEvent::Confirm { id, url: url.to_string() });
        let answers = self.worker.answers.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let deadline = Instant::now() + CONFIRM_TIMEOUT;
        while Instant::now() < deadline {
            if self.cancel.is_cancelled() {
                return false;
            }
            match answers.recv_timeout(Duration::from_millis(100)) {
                Ok((answered, allow)) if answered == id => return allow,
                Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return false,
            }
        }
        false
    }
}

#[derive(Clone)]
struct Worker {
    tx: Sender<ChatEvent>,
    waker: Option<Arc<Waker>>,
    answers: Arc<Mutex<Receiver<(u64, bool)>>>,
    next_id: Arc<Mutex<u64>>,
}

/// What one request of a session produced.
struct Round {
    result: Result<StreamSummary, Error>,
    provider_error: bool,
    /// Calls the model wrote into its answer instead of making them.
    text_calls: Option<Vec<ToolCall>>,
}

impl Worker {
    fn emit(&self, event: ChatEvent) {
        // The receiver may be gone (session dropped); nothing left to tell.
        if self.tx.send(event).is_ok()
            && let Some(wake) = &self.waker
        {
            wake();
        }
    }

    fn run(&self, client: Client, request: ChatRequest, options: SessionOptions, cancel: &CancelToken) {
        let progress = Progress { worker: self, cancel };
        let SessionOptions { tools, mode, prepare, max_rounds } = options;
        let max_rounds = max_rounds.unwrap_or(MAX_TOOL_ROUNDS);
        let mut request = request;
        let client = match prepare.map(|p| p(&progress)).unwrap_or_else(|| Ok(Prepared::default())) {
            Ok(Prepared { client: other, model }) => {
                if let Some(m) = model {
                    request.model = m;
                }
                other.unwrap_or(client)
            }
            Err(e) => {
                self.emit(ChatEvent::Error(e));
                self.emit(ChatEvent::Done(Box::new(StreamSummary { end: StreamEnd::Failed, ..Default::default() })));
                return;
            }
        };
        let mut mode = tools.as_ref().map(|_| mode.unwrap_or(ToolMode::Native));
        let names: Vec<String> = tools.as_ref().map(|t| t.specs().into_iter().map(|s| s.name).collect()).unwrap_or_default();
        let mut req = request;
        if let (Some(t), Some(m)) = (&tools, mode) {
            append_system(&mut req.messages, &t.instructions());
            dress(&mut req, t.as_ref(), m);
        }
        let mut total: Option<Usage> = None;
        let mut wrote = false;
        let mut round = 0;
        loop {
            let last = round >= max_rounds;
            if last && mode == Some(ToolMode::Native) {
                req.tool_choice = Some("none".into());
            }
            let r = self.stream(&client, &req, cancel, names.clone(), &total, &mut wrote);
            // A server that does not know tools says so in a 4xx/5xx body;
            // the answer matters more than the tools, so the same round runs
            // again with the text protocol.
            if let (Err(Error::Api { status, body, .. }), Some(ToolMode::Native), Some(t)) = (&r.result, mode, &tools)
                && matches!(status, 400 | 404 | 422 | 500 | 501)
                && mentions_tools(body)
            {
                emberwick_core::info!("Dienst kennt keine Werkzeuge (HTTP {status}), weiter mit dem Textprotokoll");
                mode = Some(ToolMode::Text);
                strip_native(&mut req);
                dress(&mut req, t.as_ref(), ToolMode::Text);
                continue;
            }
            let mut summary = match r.result {
                Ok(s) => s,
                Err(e) => {
                    self.emit(ChatEvent::Error(e));
                    self.emit(ChatEvent::Done(Box::new(StreamSummary { end: StreamEnd::Failed, usage: total, ..Default::default() })));
                    return;
                }
            };
            if let Some(u) = summary.usage.take() {
                total = Some(add_usage(total.as_ref(), &u));
            }
            summary.usage = total.clone();
            let in_text = r.text_calls.is_some();
            let calls: Vec<ToolCall> = match r.text_calls {
                Some(calls) => calls,
                None if summary.end == StreamEnd::Done => std::mem::take(&mut summary.tool_calls),
                None => Vec::new(),
            };
            if last && !calls.is_empty() {
                // Out of rounds, and the model still asks instead of answering.
                emberwick_core::info!("Modell will nach {round} Werkzeugrunden weiter suchen");
                if !wrote {
                    self.emit(ChatEvent::Content(
                        emberwick_core::tr!(
                            "Das Modell wollte weiter suchen, statt zu antworten. Bitte die Frage genauer stellen oder ein größeres Modell wählen.",
                            "The model wanted to keep searching instead of answering. Please ask more precisely or choose a larger model."
                        )
                        .to_string(),
                    ));
                }
            }
            let Some(tools) = tools.as_ref().filter(|_| !last && !calls.is_empty() && !cancel.is_cancelled()) else {
                self.finish(&client, summary, r.provider_error);
                return;
            };
            let mut turn = self.run_tools(tools.as_ref(), &summary, calls, in_text, &progress);
            round += 1;
            if round >= max_rounds
                && let Some(Part::Text(t)) = turn.last_mut().and_then(|m| m.parts.last_mut())
            {
                t.push_str("\n\nNo more tool calls are possible. Answer now with what you have.");
            }
            self.emit(ChatEvent::ToolTurn(turn.iter().cloned().map(Message::portable).collect()));
            req.messages.extend(turn);
        }
    }

    /// Runs the calls of one round; returns the messages for the conversation.
    fn run_tools(
        &self,
        tools: &dyn Tools,
        summary: &StreamSummary,
        calls: Vec<ToolCall>,
        text: bool,
        progress: &Progress,
    ) -> Vec<Message> {
        let mut turn = Vec::new();
        if text {
            // Written, not called: the answer as it was, then the results as
            // the user's next turn (a model that writes its calls may not know
            // the tool role).
            let results: Vec<String> = calls.iter().map(|c| tools.run(c, progress)).collect();
            turn.push(Message::assistant(summary.content.trim()));
            turn.push(Message::user(results.join("\n\n")));
            return turn;
        }
        let calls: Vec<ToolCall> = calls
            .into_iter()
            .enumerate()
            .map(|(i, mut c)| {
                // A few local servers leave the id out; the result must name one.
                if c.id.is_empty() {
                    c.id = format!("call_{i}");
                }
                c
            })
            .collect();
        let mut asked = Message::assistant_tool_calls(summary.content.clone(), calls.clone());
        asked.native = summary.native_turn.clone();
        turn.push(asked);
        for call in &calls {
            let out = tools.run(call, progress);
            turn.push(Message::tool_result(&call.id, out));
        }
        turn
    }

    /// One request, its events passed on. With tools, lines that may be a
    /// written tool request are held back until that is clear.
    fn stream(
        &self,
        client: &Client,
        req: &ChatRequest,
        cancel: &CancelToken,
        tools: Vec<String>,
        before: &Option<Usage>,
        wrote: &mut bool,
    ) -> Round {
        let mut provider_error = false;
        let mut held = Detector::new(tools);
        let mut separated = !*wrote;
        let mut emit_text = |w: &Worker, text: String, wrote: &mut bool| {
            if text.is_empty() {
                return;
            }
            // Text from an earlier round (before a tool call) and the answer
            // are separate paragraphs.
            if !separated {
                separated = true;
                w.emit(ChatEvent::Content("\n\n".into()));
            }
            *wrote = true;
            w.emit(ChatEvent::Content(text));
        };
        let result = client.chat_stream(req, cancel, &mut |event| match event {
            StreamEvent::Started { model, provider, .. } => {
                self.emit(ChatEvent::Started { model: model.clone(), provider: provider.clone() })
            }
            StreamEvent::Reasoning(r) => self.emit(ChatEvent::Reasoning(r.clone())),
            StreamEvent::Content(c) => {
                let out = held.push(c);
                emit_text(self, out, wrote);
            }
            StreamEvent::Usage(u) => self.emit(ChatEvent::Usage(add_usage(before.as_ref(), u))),
            StreamEvent::Error(e) => {
                provider_error = true;
                self.emit(ChatEvent::Error(Error::Provider(e.clone())));
            }
            StreamEvent::KeepAlive(_) | StreamEvent::Finish { .. } | StreamEvent::Done | StreamEvent::Malformed(_) => {}
        });
        let rest = held.finish();
        emit_text(self, rest, wrote);
        let text_calls = held.call().cloned();
        Round { result, provider_error, text_calls }
    }

    fn finish(&self, client: &Client, summary: StreamSummary, provider_error: bool) {
        // A provider error usually also ends the stream early; one message
        // about it is enough.
        let ended_badly = match &summary.end {
            StreamEnd::Eof => Some(Error::Interrupted),
            StreamEnd::IdleTimeout => Some(Error::Timeout(client.service().clone())),
            StreamEnd::Broken(e) => Some(Error::Broken(client.service().clone(), e.clone())),
            _ => None,
        };
        if let Some(e) = ended_badly.filter(|_| !provider_error) {
            self.emit(ChatEvent::Error(e));
        }
        self.emit(ChatEvent::Done(Box::new(summary)));
    }
}

/// Adds the tools to a request: their specs (native) or the protocol's
/// instructions in the system prompt (text).
fn dress(req: &mut ChatRequest, tools: &dyn Tools, mode: ToolMode) {
    match mode {
        ToolMode::Native => req.tools = tools.specs(),
        ToolMode::Text => append_system(&mut req.messages, &tools.text_protocol()),
    }
}

fn strip_native(req: &mut ChatRequest) {
    req.tools.clear();
    req.tool_choice = None;
}

/// Appends to the first system message, or adds one: several system messages
/// break the chat templates of some local models.
pub fn append_system(messages: &mut Vec<Message>, text: &str) {
    if text.trim().is_empty() {
        return;
    }
    match messages.first_mut() {
        Some(m) if m.role == Role::System => match m.parts.iter_mut().find_map(|p| match p {
            Part::Text(t) => Some(t),
            Part::ImageUrl(_) => None,
        }) {
            Some(t) => {
                t.push_str("\n\n");
                t.push_str(text);
            }
            None => m.parts.push(Part::Text(text.to_string())),
        },
        _ => messages.insert(0, Message::system(text)),
    }
}

fn mentions_tools(body: &str) -> bool {
    let b = body.to_ascii_lowercase();
    b.contains("tool") || b.contains("function")
}

/// Token counts and cost of two rounds together.
fn add_usage(before: Option<&Usage>, now: &Usage) -> Usage {
    let Some(b) = before else {
        return now.clone();
    };
    let add = |x: Option<u64>, y: Option<u64>| match (x, y) {
        (None, None) => None,
        (x, y) => Some(x.unwrap_or(0) + y.unwrap_or(0)),
    };
    let addf = |x: Option<f64>, y: Option<f64>| match (x, y) {
        (None, None) => None,
        (x, y) => Some(x.unwrap_or(0.0) + y.unwrap_or(0.0)),
    };
    let mut u = now.clone();
    u.prompt_tokens = add(b.prompt_tokens, now.prompt_tokens);
    u.completion_tokens = add(b.completion_tokens, now.completion_tokens);
    u.total_tokens = add(b.total_tokens, now.total_tokens);
    u.cost = addf(b.cost, now.cost);
    if let (Some(bd), Some(nd)) = (&b.prompt_tokens_details, &mut u.prompt_tokens_details) {
        nd.cached_tokens = add(bd.cached_tokens, nd.cached_tokens);
        nd.cache_write_tokens = add(bd.cache_write_tokens, nd.cache_write_tokens);
    } else if u.prompt_tokens_details.is_none() {
        u.prompt_tokens_details = b.prompt_tokens_details.clone();
    }
    if let (Some(bd), Some(nd)) = (&b.completion_tokens_details, &mut u.completion_tokens_details) {
        nd.reasoning_tokens = add(bd.reasoning_tokens, nd.reasoning_tokens);
    } else if u.completion_tokens_details.is_none() {
        u.completion_tokens_details = b.completion_tokens_details.clone();
    }
    u
}

/// Runs `f` with a progress whose questions are answered "no" at once.
#[cfg(test)]
pub(crate) fn test_progress<R>(f: impl FnOnce(&Progress) -> R) -> R {
    let (tx, _events) = mpsc::channel();
    let (_, answers) = mpsc::channel();
    let worker = Worker { tx, waker: None, answers: Arc::new(Mutex::new(answers)), next_id: Arc::default() };
    let cancel = CancelToken::new();
    f(&Progress { worker: &worker, cancel: &cancel })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::chat::Message;
    use crate::chat::tests::DEEPSEEK_STREAM;
    use crate::client::{ApiKey, ClientConfig};
    use crate::mock::{chunk, mock, sse_head};
    use std::io::Write;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    fn client(base: String) -> Client {
        Client::new(ClientConfig {
            base_url: base,
            api_key: ApiKey::new("test-key"),
            idle_timeout: Duration::from_secs(5),
            ..Default::default()
        })
    }

    fn request() -> ChatRequest {
        let mut r = ChatRequest::new("deepseek/deepseek-v4.1-flash");
        r.messages.push(Message::user("Wie groß?"));
        r
    }

    /// Collects events until `Done`, which must be the last one.
    fn drain(s: &ChatSession) -> Vec<ChatEvent> {
        let mut out = Vec::new();
        loop {
            let e = s.events().recv_timeout(Duration::from_secs(5)).expect("event");
            let done = matches!(e, ChatEvent::Done(_));
            out.push(e);
            if done {
                assert!(s.events().recv_timeout(Duration::from_millis(50)).is_err(), "nothing after Done");
                return out;
            }
        }
    }

    #[test]
    fn streams_events_in_order_and_wakes_the_ui() {
        let (base, _rx) = mock(|s| {
            sse_head(s);
            for piece in DEEPSEEK_STREAM.as_bytes().chunks(7) {
                chunk(s, piece);
            }
            chunk(s, b"");
        });
        let wakes = Arc::new(AtomicUsize::new(0));
        let w = wakes.clone();
        let session = ChatSession::start(
            &client(base),
            request(),
            Some(Box::new(move || {
                w.fetch_add(1, Ordering::SeqCst);
            })),
        );
        let events = drain(&session);
        assert!(matches!(&events[0], ChatEvent::Started { provider: Some(p), .. } if p == "DeepInfra"));
        let text: String = events.iter().filter_map(|e| if let ChatEvent::Content(c) = e { Some(c.as_str()) } else { None }).collect();
        let thinking: String =
            events.iter().filter_map(|e| if let ChatEvent::Reasoning(r) = e { Some(r.as_str()) } else { None }).collect();
        assert_eq!(text, "Die Größe beträgt 42 cm – schön übersichtlich. 🙂");
        assert_eq!(thinking, "Der Nutzer fragt nach Größen.");
        let cost = events.iter().find_map(|e| if let ChatEvent::Usage(u) = e { u.cost } else { None });
        assert_eq!(cost, Some(0.00020427));
        assert!(!events.iter().any(|e| matches!(e, ChatEvent::Error(_))));
        match events.last() {
            Some(ChatEvent::Done(sum)) => assert!(sum.is_success()),
            e => panic!("{e:?}"),
        }
        assert_eq!(wakes.load(Ordering::SeqCst), events.len());
    }

    #[test]
    fn rejected_key_becomes_error_then_done() {
        let (base, _rx) = mock(|s| {
            let body = r#"{"error":{"code":401,"message":"User not found."}}"#;
            let _ = write!(s, "HTTP/1.1 401 Unauthorized\r\nContent-Length: {}\r\n\r\n{body}", body.len());
        });
        let events = drain(&ChatSession::start(&client(base), request(), None));
        assert_eq!(events.len(), 2, "{events:?}");
        match &events[0] {
            ChatEvent::Error(e) => {
                assert!(matches!(e, Error::Api { status: 401, .. }));
                assert!(e.to_string().contains("API-Schlüssel"), "{e}");
                assert!(!e.to_string().contains("test-key"));
            }
            e => panic!("{e:?}"),
        }
        assert!(matches!(&events[1], ChatEvent::Done(s) if s.end == StreamEnd::Failed));
    }

    #[test]
    fn truncated_stream_reports_interruption_once() {
        let (base, _rx) = mock(|s| {
            sse_head(s);
            chunk(s, b"data: {\"choices\":[{\"delta\":{\"content\":\"Halb\"}}]}\n\n");
        });
        let events = drain(&ChatSession::start(&client(base), request(), None));
        let errors: Vec<&Error> = events.iter().filter_map(|e| if let ChatEvent::Error(e) = e { Some(e) } else { None }).collect();
        assert_eq!(errors.len(), 1, "{events:?}");
        assert!(matches!(errors[0], Error::Interrupted | Error::Broken(..)), "{:?}", errors[0]);
        assert!(events.iter().any(|e| matches!(e, ChatEvent::Content(c) if c == "Halb")));
    }

    #[test]
    fn provider_error_mid_stream_is_reported_once() {
        let (base, _rx) = mock(|s| {
            sse_head(s);
            chunk(
                s,
                br#"data: {"error":{"code":502,"message":"Provider disconnected"},"choices":[{"delta":{"content":""},"finish_reason":"error"}]}

"#,
            );
        });
        let events = drain(&ChatSession::start(&client(base), request(), None));
        let errors: Vec<&Error> = events.iter().filter_map(|e| if let ChatEvent::Error(e) = e { Some(e) } else { None }).collect();
        assert_eq!(errors.len(), 1, "{events:?}");
        assert!(errors[0].to_string().contains("Provider disconnected"));
    }

    #[test]
    fn cancel_ends_with_cancelled_done() {
        let (base, _rx) = mock(|s| {
            sse_head(s);
            for _ in 0..40 {
                chunk(s, b": OPENROUTER PROCESSING\n\n");
                std::thread::sleep(Duration::from_millis(100));
            }
        });
        let session = ChatSession::start(&client(base), request(), None);
        std::thread::sleep(Duration::from_millis(250));
        session.cancel();
        let events = drain(&session);
        assert!(matches!(events.last(), Some(ChatEvent::Done(s)) if s.end == StreamEnd::Cancelled), "{events:?}");
        assert!(!events.iter().any(|e| matches!(e, ChatEvent::Error(_))));
    }

    #[test]
    fn missing_key_fails_without_network() {
        let c = Client::new(ClientConfig { base_url: "http://127.0.0.1:9/api/v1".into(), ..Default::default() });
        let events = drain(&ChatSession::start(&c, request(), None));
        assert!(matches!(&events[0], ChatEvent::Error(Error::MissingApiKey(_))));
    }

    /// A server that answers request `i` with `respond(i, request)`; the
    /// requests are sent back on the channel.
    fn server(n: usize, respond: impl Fn(usize, &str, &mut std::net::TcpStream) + Send + 'static) -> (String, std::sync::mpsc::Receiver<String>) {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}/v1", l.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for i in 0..n {
                let Ok((mut s, _)) = l.accept() else { return };
                let req = crate::mock::read_request(&mut s);
                respond(i, &req, &mut s);
                let _ = tx.send(req);
            }
        });
        (base, rx)
    }

    fn sse(s: &mut std::net::TcpStream, lines: &[&str]) {
        sse_head(s);
        for l in lines {
            chunk(s, format!("data: {l}\n\n").as_bytes());
        }
        chunk(s, b"data: [DONE]\n\n");
        chunk(s, b"");
    }

    fn compatible(base: String) -> Client {
        let mut cfg = ClientConfig::for_service(crate::provider::ProviderKind::OpenAiCompatible, &base, None);
        cfg.idle_timeout = Duration::from_secs(5);
        Client::new(cfg)
    }

    /// Answers every search with one line; asks before opening a URL with "?".
    struct FakeTools;
    impl Tools for FakeTools {
        fn specs(&self) -> Vec<ToolSpec> {
            vec![ToolSpec {
                name: "web_search".into(),
                description: "Sucht.".into(),
                parameters: serde_json::json!({"type": "object"}),
            }]
        }
        fn run(&self, call: &ToolCall, p: &Progress) -> String {
            p.status(format!("Suche: {}", call.arguments));
            p.source(Source { title: "Quelle".into(), url: "https://example.org/a".into(), read: false });
            if call.arguments.contains('?') {
                return format!("erlaubt: {}", p.confirm("https://example.org/?q=geheim"));
            }
            "Canberra ist die Hauptstadt.".into()
        }
        fn text_protocol(&self) -> String {
            "Antworte mit [[search: Suchbegriff]], um zu suchen.".into()
        }
    }

    fn with_tools() -> SessionOptions {
        SessionOptions { tools: Some(Arc::new(FakeTools)), ..SessionOptions::default() }
    }

    fn request_with_system() -> ChatRequest {
        let mut r = ChatRequest::new("phi-4-mini");
        r.messages.push(Message::system("Sei knapp."));
        r.messages.push(Message::user("Hauptstadt von Australien?"));
        r
    }

    #[test]
    fn native_tool_calls_run_and_the_answer_follows() {
        let (base, reqs) = server(2, |i, _, s| match i {
            0 => sse(s, &[
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"web_search","arguments":"{\"query\":\"Australien\"}"}}]}}]}"#,
                r#"{"choices":[{"delta":{},"finish_reason":"tool_calls"}],"usage":{"prompt_tokens":100,"completion_tokens":10,"total_tokens":110}}"#,
            ]),
            _ => sse(s, &[
                r#"{"choices":[{"delta":{"content":"Canberra."},"finish_reason":"stop"}],"usage":{"prompt_tokens":150,"completion_tokens":5,"total_tokens":155}}"#,
            ]),
        });
        let session = ChatSession::start_with(&compatible(base), request_with_system(), with_tools(), None);
        let events = drain(&session);
        let first = reqs.recv().unwrap();
        let second = reqs.recv().unwrap();
        assert!(first.contains(r#""tools":[{"#) && first.contains(r#""type":"function""#), "{first}");
        assert!(second.contains(r#""role":"tool""#) && second.contains(r#""tool_call_id":"c1""#), "{second}");
        assert!(second.contains("Canberra ist die Hauptstadt."));
        let text: String = events.iter().filter_map(|e| if let ChatEvent::Content(c) = e { Some(c.as_str()) } else { None }).collect();
        assert_eq!(text, "Canberra.");
        assert!(events.iter().any(|e| matches!(e, ChatEvent::Status(s) if s.starts_with("Suche: "))));
        assert!(events.iter().any(|e| matches!(e, ChatEvent::Source(s) if s.url == "https://example.org/a")));
        let turn = events.iter().find_map(|e| if let ChatEvent::ToolTurn(t) = e { Some(t) } else { None }).unwrap();
        assert_eq!(turn.len(), 2);
        assert_eq!((turn[0].role, turn[0].tool_calls.len()), (Role::Assistant, 1));
        assert_eq!(turn[1].tool_call_id.as_deref(), Some("c1"));
        match events.last() {
            Some(ChatEvent::Done(sum)) => {
                assert!(sum.is_success(), "{sum:?}");
                let u = sum.usage.as_ref().unwrap();
                assert_eq!((u.prompt_tokens, u.completion_tokens), (Some(250), Some(15)), "both rounds count");
            }
            e => panic!("{e:?}"),
        }
    }

    #[test]
    fn claude_gets_its_signed_turn_back_but_later_questions_do_not() {
        let (base, reqs) = server(2, |i, _, s| {
            sse_head(s);
            let stream = match i {
                0 => crate::anthropic::tests::TOOL_STREAM.to_string(),
                _ => crate::anthropic::tests::CLAUDE_STREAM.to_string(),
            };
            chunk(s, stream.as_bytes());
            chunk(s, b"");
        });
        let mut cfg = ClientConfig::for_service(
            crate::provider::ProviderKind::Anthropic,
            &base,
            crate::client::ApiKey::new("k"),
        );
        cfg.idle_timeout = Duration::from_secs(5);
        let session = ChatSession::start_with(&Client::new(cfg), request_with_system(), with_tools(), None);
        let events = drain(&session);
        let first = reqs.recv().unwrap();
        let second = reqs.recv().unwrap();
        assert!(first.contains(r#""input_schema""#) && !first.contains(r#""type":"function""#), "{first}");
        assert!(second.contains(r#""signature":"EqQBCkYI""#), "the thinking goes back within the answer: {second}");
        assert!(second.contains(r#""tool_use_id":"toolu_01","type":"tool_result""#), "{second}");
        let turn = events.iter().find_map(|e| if let ChatEvent::ToolTurn(t) = e { Some(t) } else { None }).unwrap();
        assert_eq!(turn[0].tool_calls[0].id, "toolu_01");
        assert!(turn.iter().all(|m| m.native.is_none()), "kept for later questions without it");
        let text: String = events.iter().filter_map(|e| if let ChatEvent::Content(c) = e { Some(c.as_str()) } else { None }).collect();
        assert_eq!(text, "Ich suche kurz.\n\nDie Größe beträgt 42 cm – schön übersichtlich. 🙂");
        match events.last() {
            Some(ChatEvent::Done(sum)) => assert!(sum.is_success(), "{sum:?}"),
            e => panic!("{e:?}"),
        }
    }

    #[test]
    fn servers_without_tools_get_the_text_protocol() {
        let (base, reqs) = server(3, |i, _, s| match i {
            0 => {
                let body = r#"{"error":{"message":"This model does not support tools","type":"invalid_request_error"}}"#;
                let _ = write!(s, "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len());
            }
            // The request line arrives in pieces and must not show.
            1 => sse(s, &[
                r#"{"choices":[{"delta":{"content":" [["}}]}"#,
                r#"{"choices":[{"delta":{"content":"search: Hauptstadt Austr"}}]}"#,
                r#"{"choices":[{"delta":{"content":"alien]]"},"finish_reason":"stop"}]}"#,
            ]),
            _ => sse(s, &[r#"{"choices":[{"delta":{"content":"Canberra."},"finish_reason":"stop"}]}"#]),
        });
        let session = ChatSession::start_with(&compatible(base), request_with_system(), with_tools(), None);
        let events = drain(&session);
        let _rejected = reqs.recv().unwrap();
        let protocol = reqs.recv().unwrap();
        let result = reqs.recv().unwrap();
        assert!(!protocol.contains(r#""tools""#), "{protocol}");
        assert!(protocol.contains(r#"Sei knapp.\n\nAntworte mit [[search: Suchbegriff]]"#), "one system message: {protocol}");
        assert!(result.contains("Canberra ist die Hauptstadt.") && result.contains("[[search: Hauptstadt Australien]]"));
        let text: String = events.iter().filter_map(|e| if let ChatEvent::Content(c) = e { Some(c.as_str()) } else { None }).collect();
        assert_eq!(text, "Canberra.");
        assert!(!events.iter().any(|e| matches!(e, ChatEvent::Error(_))), "{events:?}");
    }

    #[test]
    fn an_unknown_url_waits_for_the_user() {
        let (base, reqs) = server(2, |i, _, s| match i {
            0 => sse(s, &[
                r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c1","function":{"name":"web_search","arguments":"?"}}]},"finish_reason":"tool_calls"}]}"#,
            ]),
            _ => sse(s, &[r#"{"choices":[{"delta":{"content":"ok"},"finish_reason":"stop"}]}"#]),
        });
        let session = ChatSession::start_with(&compatible(base), request_with_system(), with_tools(), None);
        let id = loop {
            match session.events().recv_timeout(Duration::from_secs(5)).expect("event") {
                ChatEvent::Confirm { id, url } => {
                    assert_eq!(url, "https://example.org/?q=geheim");
                    break id;
                }
                ChatEvent::Done(s) => panic!("{s:?}"),
                _ => {}
            }
        };
        session.confirm(id + 100, true);
        session.confirm(id, false);
        drain(&session);
        let _ = reqs.recv().unwrap();
        assert!(reqs.recv().unwrap().contains("erlaubt: false"), "only the answer to this question counts");
    }

    #[test]
    fn prepare_runs_first_and_can_fail() {
        let options = SessionOptions {
            prepare: Some(Box::new(|p: &Progress| {
                p.status("Modell wird geladen …");
                Err::<Prepared, Error>(Error::Interrupted)
            })),
            ..SessionOptions::default()
        };
        let session = ChatSession::start_with(&compatible("http://127.0.0.1:9/v1".into()), request(), options, None);
        let events = drain(&session);
        assert!(matches!(&events[0], ChatEvent::Status(s) if s == "Modell wird geladen …"));
        assert!(matches!(&events[1], ChatEvent::Error(Error::Interrupted)));
        assert!(matches!(events.last(), Some(ChatEvent::Done(s)) if s.end == StreamEnd::Failed));
    }

    #[test]
    fn extra_instructions_join_the_first_system_message() {
        let mut m = vec![Message::system("A"), Message::user("B")];
        append_system(&mut m, "C");
        assert_eq!((m.len(), m[0].plain_text().as_str()), (2, "A\n\nC"));
        let mut m = vec![Message::user("B")];
        append_system(&mut m, "C");
        assert_eq!((m[0].role, m[0].plain_text().as_str()), (Role::System, "C"));
    }
}
