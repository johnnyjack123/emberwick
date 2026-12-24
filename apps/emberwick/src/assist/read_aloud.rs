//! Reading answers aloud in the pill (`assistant.read_aloud`). The speaker is
//! made on first use, so a pill that never reads does not load the voices;
//! reading starts with the first finished sentence while the answer still
//! streams. A pill that closes stops reading: the speaker ends with it.

use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Instant;

use emberwick_core::config::Config;
use emberwick_core::i18n::{self, Lang};
use emberwick_core::{info, warn};
use emberwick_tts::{Event, Prosody, Reason, Request, Speaker};

use super::Wake;

pub struct ReadAloud {
    /// Plays into nothing (`--tts-silent`, measurements).
    silent: bool,
    wake: Wake,
    speaker: Option<Speaker>,
    tx: Sender<Event>,
    rx: Receiver<Event>,
    current: Option<Utterance>,
}

struct Utterance {
    id: u64,
    /// The answer still streams: more text follows with [`ReadAloud::append`].
    open: bool,
    since: Instant,
}

/// How reading ended, from [`ReadAloud::poll`].
#[derive(Debug, PartialEq, Eq)]
pub enum Ended {
    Done,
    /// Shown to the user, e.g. no voice for the language.
    Failed(String),
}

impl ReadAloud {
    pub fn new(silent: bool, wake: Wake) -> Self {
        let (tx, rx) = channel();
        ReadAloud {
            silent,
            wake,
            speaker: None,
            tx,
            rx,
            current: None,
        }
    }

    pub fn is_reading(&self) -> bool {
        self.current.is_some()
    }

    fn speaker(&mut self) -> Result<&Speaker, String> {
        let speaker = match self.speaker.take() {
            Some(s) => s,
            None => {
                let tx = self.tx.clone();
                let wake = self.wake.clone();
                let events = move |e: Event| {
                    let _ = tx.send(e);
                    wake.wake();
                };
                let made = if self.silent {
                    emberwick_tts::silent_speaker(events)
                } else {
                    emberwick_tts::speaker(events)
                };
                made.map_err(|e| e.to_string())?
            }
        };
        Ok(self.speaker.insert(speaker))
    }

    /// Reads `text`, replacing what was being read. `open`: the answer still
    /// streams and [`append`](Self::append) and [`finish`](Self::finish) follow.
    pub fn start(&mut self, text: &str, open: bool, req: Request) -> Result<(), String> {
        if let Some(u) = self.current.take()
            && let Some(s) = &self.speaker
        {
            s.stop(u.id, Reason::Replaced);
        }
        let speaker = self.speaker()?;
        // Loads the voices now, while the answer is still on its way.
        speaker.warm_up();
        let id = speaker.speak(text, !open, req);
        info!(
            "Vorlesen startet ({} Zeichen{})",
            text.chars().count(),
            if open { ", Antwort läuft noch" } else { "" }
        );
        self.current = Some(Utterance {
            id,
            open,
            since: Instant::now(),
        });
        Ok(())
    }

    /// More of the streaming answer.
    pub fn append(&mut self, chunk: &str) {
        if let (Some(u), Some(s)) = (&self.current, &self.speaker)
            && u.open
        {
            s.append(u.id, chunk, false);
        }
    }

    /// The answer is complete: read the rest.
    pub fn finish(&mut self) {
        if let (Some(u), Some(s)) = (self.current.as_mut(), &self.speaker)
            && u.open
        {
            u.open = false;
            s.append(u.id, "", true);
        }
    }

    pub fn stop(&mut self, why: &str) {
        if let Some(u) = self.current.take() {
            info!(
                "Vorlesen beendet ({why}) nach {} ms",
                u.since.elapsed().as_millis()
            );
            if let Some(s) = &self.speaker {
                s.stop(u.id, Reason::Stopped);
            }
        }
    }

    /// Takes the speaker's news; `Some` once the current reading ended by itself.
    pub fn poll(&mut self) -> Option<Ended> {
        let mut ended = None;
        while let Ok(e) = self.rx.try_recv() {
            let Event::Done { utterance, reason } = e else {
                continue;
            };
            let Some(u) = self.current.as_ref().filter(|u| u.id == utterance) else {
                continue;
            };
            info!(
                "Vorlesen fertig ({}) nach {} ms, Speicher {}",
                reason.as_str(),
                u.since.elapsed().as_millis(),
                crate::process::memory()
                    .map(|m| m.to_string())
                    .unwrap_or_default()
            );
            self.current = None;
            ended = Some(match reason {
                Reason::Error(e) => {
                    warn!("Vorlesen fehlgeschlagen: {e}");
                    Ended::Failed(e)
                }
                _ => Ended::Done,
            });
        }
        ended
    }
}

/// How to read an answer to `question`: its language is detected from the
/// answer; the question's (or else the interface's) language is the fallback.
pub fn request(config: &Config, question: &str) -> Request {
    let tts = &config.tts;
    Request {
        lang: None,
        fallback: Some(emberwick_tts::lang::detect(question).unwrap_or_else(i18n::lang)),
        voice_de: tts.voice(Lang::De).map(str::to_string),
        voice_en: tts.voice(Lang::En).map(str::to_string),
        prosody: Prosody {
            rate: tts.rate_factor(),
            volume: 1.0,
        },
        plain: false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn requests_follow_the_settings() {
        let mut config = Config::default();
        config.tts.voice_en = "onecore:en-GB:Hazel".into();
        config.tts.rate = 150;
        let r = request(&config, "What is the weather like in Munich tomorrow?");
        assert_eq!(r.fallback, Some(Lang::En));
        assert_eq!(r.voice_de, None);
        assert_eq!(r.voice_en.as_deref(), Some("onecore:en-GB:Hazel"));
        assert_eq!(r.prosody.rate, 1.5);
        assert_eq!(r.lang, None);
        let r = request(&config, "Wie wird das Wetter morgen in München?");
        assert_eq!(r.fallback, Some(Lang::De));
    }

    #[test]
    fn nothing_is_loaded_until_something_is_read() {
        let mut r = ReadAloud::new(true, Wake::default());
        r.append("Hallo.");
        r.finish();
        r.stop("Test");
        assert!(r.speaker.is_none());
        assert!(!r.is_reading());
        assert_eq!(r.poll(), None);
    }
}
