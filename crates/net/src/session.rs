//! One streaming chat request on a background thread, as events.

use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};

use crate::chat::{ChatRequest, StreamEnd, StreamEvent, StreamSummary, Usage};
use crate::client::{CancelToken, Client};
use crate::error::Error;

/// Called after every event, from the session's thread. Use it to wake the
/// UI thread (e.g. `PostMessageW`); it must not block.
pub type Waker = Box<dyn Fn() + Send + Sync>;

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
    /// (OpenRouter). Anthropic sends counts twice: at the start and at the end.
    Usage(Usage),
    /// Something went wrong; text received so far stays valid. More than one
    /// may arrive (a provider error, then the truncated stream).
    Error(Error),
    /// Always the last event, also after errors and cancellation. Boxed:
    /// it is sent once and would otherwise double every event's size.
    Done(Box<StreamSummary>),
}

/// A chat completion streaming on its own thread.
///
/// The UI thread polls [`try_recv`](Self::try_recv) (or waits on
/// [`events`](Self::events)) and never blocks on the network. Dropping the
/// session or calling [`cancel`](Self::cancel) closes the connection, which
/// makes the service stop the model and billing where it supports that. The thread itself only notices with the next byte from the server
/// (Windows does not wake a blocked `recv` on shutdown), so nothing should
/// wait for it; the worker process exiting closes the socket for good.
pub struct ChatSession {
    events: Receiver<ChatEvent>,
    cancel: CancelToken,
}

impl ChatSession {
    pub fn start(client: &Client, request: ChatRequest, waker: Option<Waker>) -> Self {
        let (tx, events) = mpsc::channel();
        let cancel = CancelToken::new();
        let worker = Worker { tx, waker: waker.map(Arc::new) };
        let (client, token) = (client.clone(), cancel.clone());
        let spawned = std::thread::Builder::new()
            .name("pilotlight-chat".into())
            .spawn({
                let worker = worker.clone();
                move || worker.run(&client, &request, &token)
            });
        if let Err(e) = spawned {
            worker.emit(ChatEvent::Error(Error::Io(e)));
            worker.emit(ChatEvent::Done(Box::new(StreamSummary { end: StreamEnd::Failed, ..Default::default() })));
        }
        ChatSession { events, cancel }
    }

    /// Stops the stream. Returns at once; a final `Done` event with
    /// [`StreamEnd::Cancelled`] may still arrive.
    pub fn cancel(&self) {
        self.cancel.cancel();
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

#[derive(Clone)]
struct Worker {
    tx: Sender<ChatEvent>,
    waker: Option<Arc<Waker>>,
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

    fn run(&self, client: &Client, request: &ChatRequest, cancel: &CancelToken) {
        let mut provider_error = false;
        let result = client.chat_stream(request, cancel, &mut |event| match event {
            StreamEvent::Started { model, provider, .. } => {
                self.emit(ChatEvent::Started { model: model.clone(), provider: provider.clone() })
            }
            StreamEvent::Reasoning(r) => self.emit(ChatEvent::Reasoning(r.clone())),
            StreamEvent::Content(c) => self.emit(ChatEvent::Content(c.clone())),
            StreamEvent::Usage(u) => self.emit(ChatEvent::Usage(u.clone())),
            StreamEvent::Error(e) => {
                provider_error = true;
                self.emit(ChatEvent::Error(Error::Provider(e.clone())));
            }
            StreamEvent::KeepAlive(_) | StreamEvent::Finish { .. } | StreamEvent::Done | StreamEvent::Malformed(_) => {}
        });
        let summary = match result {
            Ok(summary) => {
                // A provider error usually also ends the stream early; one
                // message about it is enough.
                let ended_badly = match &summary.end {
                    StreamEnd::Eof => Some(Error::Interrupted),
                    StreamEnd::IdleTimeout => Some(Error::Timeout(client.service().clone())),
                    StreamEnd::Broken(e) => Some(Error::Broken(client.service().clone(), e.clone())),
                    _ => None,
                };
                if let Some(e) = ended_badly.filter(|_| !provider_error) {
                    self.emit(ChatEvent::Error(e));
                }
                summary
            }
            Err(e) => {
                self.emit(ChatEvent::Error(e));
                StreamSummary { end: StreamEnd::Failed, ..Default::default() }
            }
        };
        self.emit(ChatEvent::Done(Box::new(summary)));
    }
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
}
