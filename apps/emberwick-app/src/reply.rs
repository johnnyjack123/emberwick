//! Continuing a conversation from the history (ui-plan 14.5). The question goes to the
//! assistant's provider as in the pill, with web search and, without internet, the local
//! provider the user picked. The answer is written through the history writer; the page
//! shows it as it grows because it follows the database ([`crate::history::follow`]).
//!
//! Only this window writes to an old conversation: the pill always starts a new one.
//! Dictation and reading the answer aloud are in [`crate::reply_voice`].

use std::cell::RefCell;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use emberwick_assist::backend::Backend;
use emberwick_assist::history::{Op, Writer};
use emberwick_assist::request::{self, Context};
use emberwick_core::config::Config;
use emberwick_core::{info, tr, warn};
use emberwick_net::{ChatEvent, ChatSession, Message, SessionOptions, Source, StreamEnd};
use emberwick_store::{MessageStatus, Role};
use slint::{ComponentHandle, SharedString};

use crate::{AppWindow, HistoryState};

/// How often the growing answer is written; the page reads it four times a second.
const PROGRESS_EVERY: Duration = Duration::from_millis(300);

struct Live {
    conversation: i64,
    session: ChatSession,
    writer: Writer,
    backend: Backend,
    model: String,
    service: String,
    provider: Option<String>,
    reported_model: Option<String>,
    answer: String,
    reasoning: String,
    usage: Option<emberwick_net::Usage>,
    error: Option<String>,
    sources: Vec<Source>,
    written: Instant,
    confirm: Option<u64>,
}

thread_local! {
    static LIVE: RefCell<Option<Live>> = const { RefCell::new(None) };
}

pub fn init(ui: &AppWindow) {
    let state = ui.global::<HistoryState>();
    let w = ui.as_weak();
    state.on_send_reply(move |text| {
        let ui = w.unwrap();
        crate::reply_voice::take_over(&ui);
        send(&ui, text.trim(), false);
    });
    let w = ui.as_weak();
    state.on_stop_reply(move || finish(&w.unwrap(), MessageStatus::Cancelled));
    let w = ui.as_weak();
    state.on_allow_url(move |allow| {
        let id = LIVE.with(|l| l.borrow_mut().as_mut().and_then(|live| live.confirm.take()));
        if let Some(id) = id {
            LIVE.with(|l| {
                if let Some(live) = l.borrow().as_ref() {
                    live.session.confirm(id, allow);
                }
            });
        }
        w.unwrap().global::<HistoryState>().set_reply_confirm(SharedString::new());
    });
    blocked(ui);
}

/// Why the open conversation can't be continued, or empty: shown above the field.
pub fn blocked(ui: &AppWindow) {
    let cfg = Config::load().config;
    let why = if !cfg.assistant.enabled {
        tr!(
            "Der Assistent ist ausgeschaltet. Unter Antworten schaltest du ihn wieder ein.",
            "The assistant is off. You switch it back on under Answers."
        )
        .to_string()
    } else if !cfg.history.enabled {
        tr!(
            "Der Verlauf ist ausgeschaltet: Eine Fortsetzung würde nicht gespeichert.",
            "The history is off: a continuation wouldn't be saved."
        )
        .to_string()
    } else {
        String::new()
    };
    ui.global::<HistoryState>().set_reply_blocked(why.into());
}

/// Another conversation was opened (or none): an answer for the previous one keeps
/// streaming into it, but the field and its messages start fresh.
pub fn conversation_changed(ui: &AppWindow) {
    crate::reply_voice::take_over(ui);
    let state = ui.global::<HistoryState>();
    state.set_reply_error(SharedString::new());
    let open = state.get_selected_id();
    let live_here = LIVE.with(|l| l.borrow().as_ref().map(|live| live.conversation));
    state.set_sending(live_here.is_some());
    state.set_following(live_here.is_some_and(|id| id == i64::from(open)));
}

/// Sends a dictated question; its answer is read aloud if `assistant.read_aloud` says so.
pub fn send_spoken(ui: &AppWindow, text: &str) {
    send(ui, text, true);
}

fn send(ui: &AppWindow, text: &str, by_voice: bool) {
    if text.is_empty() || LIVE.with(|l| l.borrow().is_some()) {
        return;
    }
    let state = ui.global::<HistoryState>();
    state.set_reply_error(SharedString::new());
    let Some((conversation, turns)) = crate::history::open_conversation() else {
        return;
    };
    let cfg = Config::load().config;
    if !cfg.history.enabled || !cfg.assistant.enabled {
        blocked(ui);
        return;
    }
    let backend = Backend::for_question(&cfg);
    let Some(client) = backend.client.clone() else {
        state.set_reply_error(backend.problem.clone().unwrap_or_default().into());
        return;
    };
    let offline = backend.offline_note();

    let mut messages = Vec::new();
    let prompt = cfg.assistant.effective_system_prompt();
    if !prompt.is_empty() {
        messages.push(Message::system(prompt));
    }
    let label = tr!("Text auf meinem Bildschirm", "Text on my screen");
    for (role, content, screen) in &turns {
        match role {
            Role::User => {
                let ctx = Context { label, text: screen.as_deref(), image: None };
                messages.push(request::user_message(content, Some(&ctx)));
            }
            _ => messages.push(Message::assistant(content.clone())),
        }
    }
    // A question whose answer failed would make two user turns in a row.
    if matches!(messages.last(), Some(m) if m.role == emberwick_net::Role::User) {
        messages.pop();
    }
    messages.push(request::user_message(text, None));

    let model = backend.provider.chat_model().to_string();
    let mut req = request::request(&cfg.assistant, &model, &messages);
    let lang = request::question_lang(text);
    if let Some(hint) = emberwick_net::web::prompt::language_hint(lang.code()) {
        emberwick_net::append_system(&mut req.messages, &hint);
    }
    let mut options = SessionOptions { prepare: backend.prepare(&model), ..SessionOptions::default() };
    let web = &cfg.assistant.web;
    if web.enabled && backend.offline_instead_of.is_none() {
        let tools = emberwick_assist::web::web_tools(web, lang, backend.is_local(), &[text]);
        options.tools = Some(Arc::new(tools));
        options.mode = Some(request::tool_mode(&backend.provider, None));
        if backend.is_local() {
            options.max_rounds = Some(2);
        }
    }
    let session = ChatSession::start_with(&client, req, options, Some(waker(ui)));
    let writer = Writer::start_in(&cfg.history, Some(conversation));
    writer.send(Op::Turn { question: text.to_string(), model: model.clone(), attachments: Vec::new() });
    info!("Unterhaltung {conversation} fortgesetzt: {} Nachrichten", messages.len());
    LIVE.with(|l| {
        *l.borrow_mut() = Some(Live {
            conversation,
            session,
            writer,
            service: client.service().to_string(),
            backend,
            model,
            provider: None,
            reported_model: None,
            answer: String::new(),
            reasoning: String::new(),
            usage: None,
            error: None,
            sources: Vec::new(),
            written: Instant::now(),
            confirm: None,
        })
    });
    state.set_reply_text(SharedString::new());
    state.set_reply_status(offline.unwrap_or_default().into());
    state.set_sending(true);
    state.set_following(true);
    crate::history::follow(ui, true);
    crate::reply_voice::answer_started(ui, &cfg, text, by_voice);
}

/// Wakes the UI thread for new events; one wake-up at a time, however fast they come.
fn waker(ui: &AppWindow) -> emberwick_net::Waker {
    let pending = Arc::new(AtomicBool::new(false));
    let weak = ui.as_weak();
    Box::new(move || {
        if pending.swap(true, Ordering::AcqRel) {
            return;
        }
        let pending = pending.clone();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            pending.store(false, Ordering::Release);
            poll(&ui);
        });
    })
}

fn poll(ui: &AppWindow) {
    let state = ui.global::<HistoryState>();
    let mut done = None;
    LIVE.with(|l| {
        let mut l = l.borrow_mut();
        let Some(live) = l.as_mut() else { return };
        while let Some(ev) = live.session.try_recv() {
            match ev {
                ChatEvent::Started { model, provider } => {
                    live.reported_model = live.reported_model.take().or(model);
                    live.provider = live.provider.take().or(provider);
                }
                ChatEvent::Reasoning(r) => live.reasoning.push_str(&r),
                ChatEvent::Status(text) => state.set_reply_status(text.into()),
                ChatEvent::Source(src) => emberwick_assist::sources::add(&mut live.sources, src),
                ChatEvent::Confirm { id, url } => {
                    live.confirm = Some(id);
                    state.set_reply_confirm(url.into());
                }
                ChatEvent::ToolTurn(_) => {}
                ChatEvent::Content(c) => {
                    if live.answer.is_empty() {
                        state.set_reply_status(SharedString::new());
                    }
                    crate::reply_voice::answer_chunk(&c);
                    live.answer.push_str(&c);
                }
                ChatEvent::Usage(u) => live.usage = Some(u),
                ChatEvent::Error(e) => {
                    warn!("Antwort-Fehler: {e}");
                    live.error.get_or_insert_with(|| e.to_string());
                }
                ChatEvent::Done(summary) => {
                    done = Some(if summary.is_success() {
                        MessageStatus::Done
                    } else if summary.end == StreamEnd::Cancelled {
                        MessageStatus::Cancelled
                    } else {
                        MessageStatus::Error
                    });
                }
            }
        }
        if done.is_none() && !live.answer.is_empty() && live.written.elapsed() >= PROGRESS_EVERY {
            live.written = Instant::now();
            live.writer.send(Op::Progress { content: live.answer.clone() });
        }
    });
    if let Some(status) = done {
        finish(ui, status);
    }
}

/// Writes the answer as it ended and frees the field. Also when the window closes.
fn finish(ui: &AppWindow, status: MessageStatus) {
    let Some(live) = LIVE.with(|l| l.borrow_mut().take()) else {
        return;
    };
    crate::reply_voice::answer_ended(ui, status == MessageStatus::Done && live.error.is_none());
    let state = ui.global::<HistoryState>();
    state.set_sending(false);
    state.set_following(false);
    state.set_reply_status(SharedString::new());
    state.set_reply_confirm(SharedString::new());
    crate::history::follow(ui, false);
    let open = i64::from(state.get_selected_id()) == live.conversation;
    if let Some(e) = &live.error
        && open
    {
        state.set_reply_error(e.as_str().into());
    } else if live.answer.trim().is_empty() && status == MessageStatus::Done && open {
        state.set_reply_error(tr!("Das Modell hat keine Antwort geschickt.", "The model didn't send an answer.").into());
    }
    write_end(live, status);
    // The writer thread wrote the end; the page reads it on its next look.
}

fn write_end(live: Live, status: MessageStatus) {
    let Live { session, writer, backend, mut answer, sources, error, usage, service, provider, model, reported_model, reasoning, .. } =
        live;
    // Dropping the session cancels it if it still runs.
    drop(session);
    if status == MessageStatus::Done
        && let Some(list) = emberwick_assist::sources::block(&answer, &sources)
    {
        answer.push_str(&list);
    }
    let meta = emberwick_assist::meta::answer_meta(&backend.provider, &service, provider, None);
    let usage = usage.as_ref().map(|u| {
        emberwick_assist::meta::priced(emberwick_assist::history::usage(u), meta.tariff.as_ref())
    });
    let status = if error.is_some() && status == MessageStatus::Done { MessageStatus::Error } else { status };
    info!("Fortsetzung {status:?}: {} Zeichen, Modell {model}", answer.chars().count());
    writer.send(Op::Finish {
        content: answer,
        reasoning: Some(reasoning),
        usage,
        model: reported_model,
        meta,
        status,
    });
    writer.close(Duration::from_secs(2));
}

/// The window closes: an answer still streaming is kept as cancelled.
pub fn shutdown() {
    if let Some(live) = LIVE.with(|l| l.borrow_mut().take()) {
        write_end(live, MessageStatus::Cancelled);
    }
}
