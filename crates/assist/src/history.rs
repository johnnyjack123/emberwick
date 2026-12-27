//! Writes a conversation to the history on a background thread, so a busy database
//! (another program writing at the same time) never stalls a frame. The pill starts new
//! conversations; the client app continues one from the history. Also runs the retention
//! purge once per start.

use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::time::Duration;

use emberwick_core::config;
use emberwick_core::{info, warn};
use emberwick_store::{
    AnswerMeta, AttachmentKind, CostSource, History, MessageStatus, MessageUpdate, NewMessage,
    Role, Source, Usage,
};

/// A file that goes with a question.
pub struct HistAttachment {
    pub kind: AttachmentKind,
    pub mime: &'static str,
    pub bytes: Vec<u8>,
}

pub enum Op {
    /// A question was sent; its answer starts streaming.
    Turn {
        question: String,
        model: String,
        attachments: Vec<HistAttachment>,
    },
    /// The answer so far (throttled by the caller).
    Progress { content: String },
    Finish {
        content: String,
        reasoning: Option<String>,
        usage: Option<Usage>,
        /// The model the service named, if it said.
        model: Option<String>,
        meta: AnswerMeta,
        status: MessageStatus,
    },
}

pub struct Writer {
    tx: Option<Sender<Op>>,
    done: Receiver<()>,
}

impl Writer {
    /// For a new conversation, created with the first question.
    pub fn start(cfg: &config::History) -> Writer {
        Writer::start_in(cfg, None)
    }

    /// Questions and answers go to `conversation`, or to a new one if `None`.
    pub fn start_in(cfg: &config::History, conversation: Option<i64>) -> Writer {
        let (tx, rx) = mpsc::channel::<Op>();
        let (done_tx, done) = mpsc::channel::<()>();
        let enabled = cfg.enabled;
        let days = cfg.retention_days;
        let spawned = std::thread::Builder::new()
            .name("emberwick-history".into())
            .spawn(move || {
                run(enabled, days, conversation, rx);
                drop(done_tx);
            });
        if let Err(e) = spawned {
            warn!("Verlauf-Thread startet nicht: {e}");
        }
        Writer {
            tx: enabled.then_some(tx),
            done,
        }
    }

    pub fn send(&self, op: Op) {
        if let Some(tx) = &self.tx {
            let _ = tx.send(op);
        }
    }

    /// Lets the thread write what is queued, waiting at most `timeout`.
    pub fn close(mut self, timeout: Duration) {
        self.tx = None;
        if let Err(RecvTimeoutError::Timeout) = self.done.recv_timeout(timeout) {
            warn!("Verlauf nicht rechtzeitig geschrieben");
        }
    }
}

fn run(enabled: bool, days: u32, initial: Option<i64>, rx: Receiver<Op>) {
    let exists = emberwick_core::files::is_file(emberwick_core::paths::history_db());
    // A disabled history is not created just to purge it.
    let history = if enabled || exists {
        match History::open_default() {
            Ok(h) => Some(h),
            Err(e) => {
                warn!("Verlauf nicht verfügbar: {e}");
                None
            }
        }
    } else {
        None
    };
    if let Some(h) = &history
        && days > 0
    {
        match h.purge_older_than(days) {
            Ok(0) => {}
            Ok(n) => info!("Verlauf: {n} Unterhaltungen älter als {days} Tage gelöscht"),
            Err(e) => warn!("Verlauf aufräumen fehlgeschlagen: {e}"),
        }
    }
    let Some(history) = history.filter(|_| enabled) else {
        return;
    };
    let mut conversation: Option<i64> = initial;
    let mut answer: Option<i64> = None;
    for op in rx {
        if let Err(e) = apply(&history, op, &mut conversation, &mut answer) {
            warn!("Verlauf schreiben fehlgeschlagen: {e}");
        }
    }
}

fn apply(
    h: &History,
    op: Op,
    conversation: &mut Option<i64>,
    answer: &mut Option<i64>,
) -> emberwick_store::Result<()> {
    match op {
        Op::Turn {
            question,
            model,
            attachments,
        } => {
            let id = match *conversation {
                Some(id) => id,
                None => {
                    let id =
                        h.create_conversation(Source::Assist, &title(&question), Some(&model))?;
                    *conversation = Some(id);
                    id
                }
            };
            let user = h.append_message(id, &NewMessage::new(Role::User, &question))?;
            for a in attachments {
                h.add_attachment(id, Some(user), a.kind, a.mime, &a.bytes)?;
            }
            *answer = Some(h.append_message(id, &NewMessage::streaming(Some(&model)))?);
        }
        Op::Progress { content } => {
            if let Some(id) = *answer {
                h.update_message(
                    id,
                    &MessageUpdate {
                        content: Some(&content),
                        ..MessageUpdate::default()
                    },
                )?;
            }
        }
        Op::Finish {
            content,
            reasoning,
            usage,
            model,
            meta,
            status,
        } => {
            if let Some(id) = answer.take() {
                h.update_message(
                    id,
                    &MessageUpdate {
                        content: Some(&content),
                        reasoning: reasoning.as_deref().filter(|r| !r.is_empty()),
                        model: model.as_deref().filter(|m| !m.trim().is_empty()),
                        usage,
                        meta: Some(&meta),
                        status: Some(status),
                    },
                )?;
            }
        }
    }
    Ok(())
}

/// The first question, shortened, names the conversation in the app.
pub fn title(question: &str) -> String {
    const MAX: usize = 80;
    let q = question.split_whitespace().collect::<Vec<_>>().join(" ");
    if q.chars().count() <= MAX {
        return q;
    }
    let cut: String = q.chars().take(MAX).collect();
    let cut = cut.rsplit_once(' ').map_or(cut.as_str(), |(a, _)| a);
    format!("{cut} …")
}

/// Token counts and the billed cost as the service reported them. With
/// OpenRouter's BYOK the provider bills the user's own key and `cost` is only
/// OpenRouter's fee, so the upstream part is added to show what was paid.
pub fn usage(u: &emberwick_net::Usage) -> Usage {
    let n = |v: Option<u64>| v.map(|v| v.min(u32::MAX as u64) as u32);
    let upstream = u
        .cost_details
        .as_ref()
        .and_then(|d| d.upstream_inference_cost)
        .filter(|_| u.is_byok == Some(true));
    let cost = match (u.cost, upstream) {
        (Some(c), Some(up)) => Some(c + up),
        (c, _) => c,
    };
    Usage {
        prompt_tokens: n(u.prompt_tokens),
        completion_tokens: n(u.completion_tokens),
        reasoning_tokens: n(u.reasoning_tokens()),
        cached_tokens: n(u.cached_tokens()),
        cache_write_tokens: n(u.cache_write_tokens()),
        cost,
        cost_source: cost.map(|_| CostSource::Reported),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn titles_are_short_and_on_word_boundaries() {
        assert_eq!(title("  Wie   wird das Wetter? "), "Wie wird das Wetter?");
        let long = "Wort ".repeat(40);
        let t = title(&long);
        assert!(t.ends_with(" …") && t.chars().count() <= 82, "{t}");
    }

    #[test]
    fn writes_a_conversation_with_follow_up() {
        let dir = emberwick_core::files::TestDir::new("assist-history");
        let h = History::open(&dir.join("h.db"), &dir.join("att")).unwrap();
        let (mut c, mut a) = (None, None);
        for (q, content) in [
            ("Erste Frage", "Antwort eins"),
            ("Rückfrage", "Antwort zwei"),
        ] {
            apply(
                &h,
                Op::Turn {
                    question: q.into(),
                    model: "m/x".into(),
                    attachments: vec![HistAttachment {
                        kind: AttachmentKind::OcrText,
                        mime: "text/plain",
                        bytes: b"Bildschirmtext".to_vec(),
                    }],
                },
                &mut c,
                &mut a,
            )
            .unwrap();
            let id = a.unwrap();
            assert_eq!(
                h.message(id).unwrap().unwrap().status,
                MessageStatus::Streaming
            );
            apply(
                &h,
                Op::Progress {
                    content: "Antw".into(),
                },
                &mut c,
                &mut a,
            )
            .unwrap();
            apply(
                &h,
                Op::Finish {
                    content: content.into(),
                    reasoning: Some(String::new()),
                    usage: Some(Usage::default()),
                    model: Some("vendor/model-2026".into()),
                    meta: AnswerMeta {
                        service: Some("OpenRouter".into()),
                        provider: Some("DeepInfra".into()),
                        tariff: None,
                    },
                    status: MessageStatus::Done,
                },
                &mut c,
                &mut a,
            )
            .unwrap();
            let m = h.message(id).unwrap().unwrap();
            assert_eq!(
                (m.content.as_str(), m.status),
                (content, MessageStatus::Done)
            );
            assert_eq!(m.reasoning, None);
            assert_eq!(m.model.as_deref(), Some("vendor/model-2026"));
            assert_eq!(m.meta.provider.as_deref(), Some("DeepInfra"));
        }
        let conv = c.unwrap();
        assert_eq!(h.conversation(conv).unwrap().unwrap().title, "Erste Frage");
        assert_eq!(h.messages(conv).unwrap().len(), 4);
        assert_eq!(h.attachments(conv).unwrap().len(), 2);
        drop(h);
    }
}
