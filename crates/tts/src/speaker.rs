//! Reads text aloud while it is still arriving.
//!
//! Two threads: the synthesis thread splits the text into pieces
//! ([`Segmenter`]), picks language and voice for each piece ([`PieceVoice`]: an
//! answer may switch language between sentences) and synthesises at most [`AHEAD`]
//! pieces ahead of playback; the playback thread plays them one after the other
//! through a [`Sink`], starting with a piece's first block while the engine still
//! makes the rest. Utterances queue up and are spoken in order. Stopping one skips its
//! remaining pieces and fades out the one playing; every utterance ends with exactly
//! one [`Event::Done`].

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use emberwick_core::{info, warn};

use crate::engine::{Audio, Engine, EngineFactory, Prosody, TtsError, Voice};
use crate::lang::Tracker;
use crate::normalize::Lang;
use crate::player::{Flow, More, Sink, SinkFactory};
use crate::segment::{Piece, Segmenter};

/// Pieces synthesised ahead of the one playing.
pub const AHEAD: usize = 2;
/// Pause after each piece; the voices add almost none themselves.
pub const GAP_MS: u32 = 220;
/// The output device is released after this long without anything to play.
const RELEASE_AFTER: Duration = Duration::from_millis(1500);
/// Text kept per utterance for language detection.
const DETECT_CHARS: usize = 600;

/// How to speak one utterance.
#[derive(Clone, Debug, Default)]
pub struct Request {
    /// `None`: detected sentence by sentence, else [`Request::fallback`].
    pub lang: Option<Lang>,
    pub fallback: Option<Lang>,
    /// Voice ids chosen by the user per language; empty for the default voice.
    pub voice_de: Option<String>,
    pub voice_en: Option<String>,
    pub prosody: Prosody,
    /// Plain text instead of Markdown.
    pub plain: bool,
}

impl Request {
    fn voice(&self, lang: Lang) -> Option<&str> {
        match lang {
            Lang::De => self.voice_de.as_deref(),
            Lang::En => self.voice_en.as_deref(),
        }
        .filter(|v| !v.trim().is_empty())
    }
}

fn other(lang: Lang) -> Lang {
    match lang {
        Lang::De => Lang::En,
        Lang::En => Lang::De,
    }
}

/// Language and voice for each piece of an utterance.
pub struct PieceVoice {
    tracker: Tracker,
    voices: HashMap<Lang, Voice>,
    warned: bool,
}

impl PieceVoice {
    pub fn new() -> Self {
        Self {
            tracker: Tracker::default(),
            voices: HashMap::new(),
            warned: false,
        }
    }

    /// The voice for `lang`: the one chosen for it; else the voice chosen for the other
    /// language if the same engine has it in this one too (George speaks both); else
    /// the default.
    fn choose(engine: &dyn Engine, lang: Lang, req: &Request) -> Option<Voice> {
        let voices = engine.voices();
        let speaks = |v: &&Voice| v.lang() == Some(lang);
        if let Some(id) = req.voice(lang)
            && let Some(v) = voices
                .iter()
                .filter(speaks)
                .find(|v| v.id.eq_ignore_ascii_case(id))
        {
            return Some(v.clone());
        }
        if let Some(id) = req.voice(other(lang))
            && let Some(chosen) = voices.iter().find(|v| v.id.eq_ignore_ascii_case(id))
            && let Some(v) = voices.iter().filter(speaks).find(|v| {
                v.engine == chosen.engine && v.name.eq_ignore_ascii_case(&chosen.name)
            })
        {
            return Some(v.clone());
        }
        engine.default_voice(lang)
    }

    /// Language (from `source`, the piece's written text, and `context`, the text so
    /// far) and voice. Without a voice for the language the other language's voice
    /// reads it, in that language's rules.
    pub fn next(
        &mut self,
        engine: &dyn Engine,
        req: &Request,
        source: &str,
        context: &str,
    ) -> Result<(Lang, Voice), TtsError> {
        let lang = match req.lang {
            Some(l) => l,
            None => self
                .tracker
                .next(source, context, req.fallback.unwrap_or(Lang::De)),
        };
        for l in [lang, other(lang)] {
            if let Some(v) = self.voices.get(&l) {
                return Ok((l, v.clone()));
            }
            if let Some(v) = Self::choose(engine, l, req) {
                if l != lang && !self.warned {
                    self.warned = true;
                    warn!(
                        "Vorlesen: keine Stimme für {}, {} liest",
                        lang.code(),
                        v.id
                    );
                }
                self.voices.insert(l, v.clone());
                return Ok((l, v));
            }
        }
        Err(TtsError::NoVoice(
            match lang {
                Lang::De => emberwick_core::tr!("Deutsch", "German"),
                Lang::En => emberwick_core::tr!("Englisch", "English"),
            }
            .into(),
        ))
    }
}

impl PieceVoice {
    /// Chooses again for the next pieces, after the request's voices changed; the
    /// language detected so far stays.
    fn forget_voices(&mut self) {
        self.voices.clear();
        self.warned = false;
    }
}

impl Default for PieceVoice {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Reason {
    /// Spoken to the end.
    End,
    Stopped,
    /// Stopped because something else is to be read.
    Replaced,
    Error(String),
}

impl Reason {
    pub fn as_str(&self) -> &'static str {
        match self {
            Reason::End => "end",
            Reason::Stopped => "stopped",
            Reason::Replaced => "replaced",
            Reason::Error(_) => "error",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// A piece starts playing. `start_ms` counts the utterance's audio before it;
    /// `duration_ms` is `None` while the voice is still making the piece.
    Segment {
        utterance: u64,
        index: u32,
        text: String,
        lang: Lang,
        voice: String,
        start_ms: u64,
        duration_ms: Option<u64>,
    },
    Done {
        utterance: u64,
        reason: Reason,
    },
}

type Events = Box<dyn Fn(Event) + Send + Sync>;

struct Shared {
    /// Utterances not done yet; `Some` once asked to stop, with the reason.
    live: Mutex<HashMap<u64, Option<Reason>>>,
    paused: AtomicBool,
    events: Events,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    fn stopping(&self, id: u64) -> bool {
        !matches!(lock(&self.live).get(&id), Some(None))
    }

    /// Marks `id` as stopping; false if it is unknown or already done.
    fn cancel(&self, id: u64, reason: Reason) -> bool {
        match lock(&self.live).get_mut(&id) {
            Some(r) => {
                if r.is_none() {
                    *r = Some(reason);
                }
                true
            }
            None => false,
        }
    }

    fn done(&self, id: u64, reason: Reason) {
        let stopped = lock(&self.live).remove(&id);
        let reason = match stopped {
            Some(Some(r)) => r,
            Some(None) => reason,
            // Reported already.
            None => return,
        };
        (self.events)(Event::Done {
            utterance: id,
            reason,
        });
    }
}

enum Cmd {
    Speak {
        id: u64,
        req: Box<Request>,
        text: String,
        last: bool,
    },
    Append {
        id: u64,
        text: String,
        last: bool,
    },
    Voices {
        id: u64,
        voice_de: Option<String>,
        voice_en: Option<String>,
    },
    Cancel(u64),
    WarmUp,
    Run(EngineJob),
}

/// Work on the engine itself (`None` if it cannot be loaded).
type EngineJob = Box<dyn FnOnce(Option<&mut (dyn Engine + 'static)>) + Send>;

enum ToPlayer {
    Chunk(Chunk),
    End { id: u64, reason: Reason },
}

/// A piece whose first block is made; the rest follows through `rest` (closed at
/// its end).
struct Chunk {
    id: u64,
    index: u32,
    text: String,
    lang: Lang,
    voice: String,
    audio: Audio,
    rest: Receiver<Vec<i16>>,
    /// When the piece's text was complete, for the first piece's latency.
    ready: Instant,
    /// Until the first block.
    synth_ms: u64,
}

/// Utterance ids are unique in the process, also across speakers, so an id a
/// client kept never names another client's utterance.
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

pub struct Speaker {
    cmds: Option<Sender<Cmd>>,
    shared: Arc<Shared>,
    synth: Option<JoinHandle<()>>,
    player: Option<JoinHandle<()>>,
}

impl Speaker {
    /// `events` is called on the playback thread.
    pub fn new(
        engine: EngineFactory,
        sink: SinkFactory,
        events: impl Fn(Event) + Send + Sync + 'static,
    ) -> Result<Self, TtsError> {
        let shared = Arc::new(Shared {
            live: Mutex::new(HashMap::new()),
            paused: AtomicBool::new(false),
            events: Box::new(events),
        });
        let (cmd_tx, cmd_rx) = mpsc::channel();
        let (play_tx, play_rx) = mpsc::sync_channel(AHEAD);
        let spawn_err = |e: std::io::Error| TtsError::Output(e.to_string());
        let synth = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("tts-synth".into())
                .spawn(move || synth_thread(engine, &cmd_rx, &play_tx, &shared))
                .map_err(spawn_err)?
        };
        let player = {
            let shared = shared.clone();
            std::thread::Builder::new()
                .name("tts-play".into())
                .spawn(move || player_thread(sink, &play_rx, &shared))
                .map_err(spawn_err)?
        };
        Ok(Self {
            cmds: Some(cmd_tx),
            shared,
            synth: Some(synth),
            player: Some(player),
        })
    }

    fn send(&self, cmd: Cmd) {
        if let Some(tx) = &self.cmds {
            let _ = tx.send(cmd);
        }
    }

    /// Loads the engine now, so the first sentence starts without that delay.
    pub fn warm_up(&self) {
        self.send(Cmd::WarmUp);
    }

    /// Runs `job` on this speaker's engine, loading it if needed, between two pieces of
    /// what it reads: a file rendered meanwhile shares the loaded voices instead of
    /// loading them a second time. Reading waits while the job runs.
    pub fn with_engine<R: Send + 'static>(
        &self,
        job: impl FnOnce(&mut (dyn Engine + 'static)) -> R + Send + 'static,
    ) -> Result<R, TtsError> {
        let (tx, rx) = mpsc::channel();
        self.send(Cmd::Run(Box::new(move |engine| {
            let _ = tx.send(engine.map(job));
        })));
        rx.recv()
            .map_err(|_| TtsError::Engine("Sprachausgabe beendet".into()))?
            .ok_or_else(|| TtsError::Engine("nicht geladen".into()))
    }

    /// Queues `text` (Markdown unless [`Request::plain`]); more may follow with
    /// [`Speaker::append`] unless `last`. Returns the utterance id.
    pub fn speak(&self, text: &str, last: bool, req: Request) -> u64 {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        lock(&self.shared.live).insert(id, None);
        self.send(Cmd::Speak {
            id,
            req: Box::new(req),
            text: text.to_string(),
            last,
        });
        id
    }

    /// More text for utterance `id`; false if it is done or stopping.
    pub fn append(&self, id: u64, text: &str, last: bool) -> bool {
        if self.shared.stopping(id) {
            return false;
        }
        self.send(Cmd::Append {
            id,
            text: text.to_string(),
            last,
        });
        true
    }

    /// New voices for what utterance `id` has not synthesised yet; false if it is done or
    /// stopping.
    pub fn set_voices(&self, id: u64, voice_de: Option<String>, voice_en: Option<String>) -> bool {
        if self.shared.stopping(id) {
            return false;
        }
        self.send(Cmd::Voices {
            id,
            voice_de,
            voice_en,
        });
        true
    }

    /// Stops utterance `id` (playing or queued); false if it is already done.
    pub fn stop(&self, id: u64, reason: Reason) -> bool {
        let known = self.shared.cancel(id, reason);
        if known {
            self.send(Cmd::Cancel(id));
        }
        known
    }

    /// Stops everything; returns how many utterances that were.
    pub fn stop_all(&self, reason: Reason) -> usize {
        let ids = self.live();
        ids.iter()
            .filter(|&&id| self.stop(id, reason.clone()))
            .count()
    }

    pub fn pause(&self) {
        self.shared.paused.store(true, Ordering::Release);
    }

    pub fn resume(&self) {
        self.shared.paused.store(false, Ordering::Release);
    }

    pub fn paused(&self) -> bool {
        self.shared.paused.load(Ordering::Acquire)
    }

    /// Utterances not done yet, oldest first.
    pub fn live(&self) -> Vec<u64> {
        let mut ids: Vec<u64> = lock(&self.shared.live).keys().copied().collect();
        ids.sort_unstable();
        ids
    }

    pub fn is_speaking(&self) -> bool {
        !lock(&self.shared.live).is_empty()
    }
}

impl Drop for Speaker {
    fn drop(&mut self) {
        self.stop_all(Reason::Stopped);
        // Closing the command channel ends the synthesis thread, which closes
        // the playback channel and so ends the playback thread.
        self.cmds = None;
        for t in [self.synth.take(), self.player.take()]
            .into_iter()
            .flatten()
        {
            let _ = t.join();
        }
        for id in self.live() {
            self.shared.done(id, Reason::Stopped);
        }
    }
}

struct Utterance {
    id: u64,
    req: Box<Request>,
    seg: Segmenter,
    pieces: VecDeque<(Piece, Instant)>,
    last: bool,
    /// Text seen so far, for language detection.
    seen: String,
    voice: PieceVoice,
    index: u32,
}

impl Utterance {
    fn feed(&mut self, text: &str, last: bool) {
        if self.seen.len() < DETECT_CHARS {
            self.seen.push_str(text);
        }
        let now = Instant::now();
        let mut pieces = self.seg.push(text);
        if last {
            pieces.extend(self.seg.finish());
            self.last = true;
        }
        self.pieces.extend(pieces.into_iter().map(|p| (p, now)));
    }
}

fn synth_thread(
    factory: EngineFactory,
    cmds: &Receiver<Cmd>,
    out: &SyncSender<ToPlayer>,
    shared: &Shared,
) {
    let mut engine: Option<Box<dyn Engine>> = None;
    let mut queue: VecDeque<Utterance> = VecDeque::new();
    loop {
        let ready = queue
            .front()
            .is_some_and(|u| !u.pieces.is_empty() || u.last);
        let cmd = if ready {
            cmds.try_recv().ok()
        } else {
            match cmds.recv() {
                Ok(c) => Some(c),
                Err(_) => return,
            }
        };
        if let Some(cmd) = cmd {
            match cmd {
                Cmd::Speak {
                    id,
                    req,
                    text,
                    last,
                } => {
                    let seg = if req.plain {
                        Segmenter::plain()
                    } else {
                        Segmenter::new()
                    };
                    let mut u = Utterance {
                        id,
                        req,
                        seg,
                        pieces: VecDeque::new(),
                        last: false,
                        seen: String::new(),
                        voice: PieceVoice::new(),
                        index: 0,
                    };
                    u.feed(&text, last);
                    queue.push_back(u);
                }
                Cmd::Append { id, text, last } => {
                    if let Some(u) = queue.iter_mut().find(|u| u.id == id && !u.last) {
                        u.feed(&text, last);
                    }
                }
                Cmd::Voices {
                    id,
                    voice_de,
                    voice_en,
                } => {
                    if let Some(u) = queue.iter_mut().find(|u| u.id == id) {
                        u.req.voice_de = voice_de;
                        u.req.voice_en = voice_en;
                        u.voice.forget_voices();
                    }
                }
                Cmd::Cancel(id) => {
                    if let Some(k) = queue.iter().position(|u| u.id == id) {
                        queue.remove(k);
                        let _ = out.send(ToPlayer::End {
                            id,
                            reason: Reason::Stopped,
                        });
                    }
                }
                Cmd::WarmUp => {
                    if engine.is_none() {
                        engine = load(&factory);
                    }
                }
                Cmd::Run(job) => {
                    if engine.is_none() {
                        engine = load(&factory);
                    }
                    job(engine.as_deref_mut());
                }
            }
            // Take every waiting command before synthesising.
            continue;
        }
        let Some(u) = queue.front_mut() else {
            continue;
        };
        let Some((piece, ready)) = u.pieces.pop_front() else {
            // `ready` and nothing left: the utterance is complete.
            let id = u.id;
            queue.pop_front();
            let _ = out.send(ToPlayer::End {
                id,
                reason: Reason::End,
            });
            continue;
        };
        if engine.is_none() {
            engine = load(&factory);
        }
        let result = match engine.as_mut() {
            Some(e) => synthesize(e.as_mut(), u, &piece, ready, out, shared),
            None => Err(TtsError::Engine("nicht geladen".into())),
        };
        match result {
            Ok(true) => {}
            // The player is gone.
            Ok(false) => return,
            Err(e) => {
                warn!("Vorlesen: {e}");
                let id = u.id;
                queue.pop_front();
                let _ = out.send(ToPlayer::End {
                    id,
                    reason: Reason::Error(e.to_string()),
                });
            }
        }
    }
}

fn load(factory: &EngineFactory) -> Option<Box<dyn Engine>> {
    let t = Instant::now();
    match factory() {
        Ok(e) => {
            info!(
                "Vorlesen: Sprachausgabe geladen in {} ms",
                t.elapsed().as_millis()
            );
            Some(e)
        }
        Err(e) => {
            warn!("Vorlesen: Sprachausgabe nicht verfügbar: {e}");
            None
        }
    }
}

/// Synthesises one piece and hands it to the player block by block; `false` if the
/// player is gone.
fn synthesize(
    engine: &mut dyn Engine,
    u: &mut Utterance,
    piece: &Piece,
    ready: Instant,
    out: &SyncSender<ToPlayer>,
    shared: &Shared,
) -> Result<bool, TtsError> {
    let (lang, voice) = u.voice.next(engine, &u.req, piece.source(), &u.seen)?;
    let Some(text) = piece.speakable(lang) else {
        return Ok(true);
    };
    let t = Instant::now();
    let mut rest: Option<mpsc::Sender<Vec<i16>>> = None;
    let mut rate = 0;
    let mut alive = true;
    let id = u.id;
    let index = u.index;
    engine.stream(&text, &voice.id, u.req.prosody, &mut |block, r| {
        if shared.stopping(id) {
            return false;
        }
        match &rest {
            Some(tx) => {
                let _ = tx.send(block.to_vec());
            }
            None => {
                rate = r;
                let (tx, rx) = mpsc::channel();
                rest = Some(tx);
                let chunk = Chunk {
                    id,
                    index,
                    text: text.clone(),
                    lang,
                    voice: voice.id.clone(),
                    audio: Audio {
                        samples: block.to_vec(),
                        rate: r,
                    },
                    rest: rx,
                    ready,
                    synth_ms: t.elapsed().as_millis() as u64,
                };
                // Blocks while AHEAD pieces wait for playback.
                if out.send(ToPlayer::Chunk(chunk)).is_err() {
                    alive = false;
                    return false;
                }
            }
        }
        true
    })?;
    if let Some(tx) = rest {
        u.index += 1;
        let mut gap = Audio {
            samples: Vec::new(),
            rate,
        };
        gap.pad(GAP_MS);
        let _ = tx.send(gap.samples);
    }
    Ok(alive)
}

fn player_thread(factory: SinkFactory, chunks: &Receiver<ToPlayer>, shared: &Shared) {
    let mut sink: Box<dyn Sink> = factory();
    let mut open = false;
    let mut position: HashMap<u64, u64> = HashMap::new();
    loop {
        let msg = if open {
            match chunks.recv_timeout(RELEASE_AFTER) {
                Ok(m) => m,
                Err(RecvTimeoutError::Timeout) => {
                    if lock(&shared.live).is_empty() {
                        sink.close();
                        open = false;
                    }
                    continue;
                }
                Err(RecvTimeoutError::Disconnected) => break,
            }
        } else {
            match chunks.recv() {
                Ok(m) => m,
                Err(_) => break,
            }
        };
        match msg {
            ToPlayer::Chunk(mut c) => {
                if shared.stopping(c.id) {
                    continue;
                }
                let start_ms = position.get(&c.id).copied().unwrap_or(0);
                // What the voice has made by now; complete for engines that make a
                // piece at once, and usually for later pieces of a streaming one.
                let mut ended = false;
                loop {
                    match c.rest.try_recv() {
                        Ok(b) => c.audio.samples.extend(b),
                        Err(mpsc::TryRecvError::Empty) => break,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            ended = true;
                            break;
                        }
                    }
                }
                let duration_ms = ended.then(|| c.audio.duration_ms());
                (shared.events)(Event::Segment {
                    utterance: c.id,
                    index: c.index,
                    text: c.text.clone(),
                    lang: c.lang,
                    voice: c.voice.clone(),
                    start_ms,
                    duration_ms,
                });
                let flow = || {
                    if shared.stopping(c.id) {
                        Flow::Stop
                    } else if shared.paused.load(Ordering::Acquire) {
                        Flow::Pause
                    } else {
                        Flow::Play
                    }
                };
                let mut started = || {
                    if c.index == 0 {
                        info!(
                            "Vorlesen: erster Satz nach {} ms hörbar (Synthese {} ms, {} Zeichen, {})",
                            c.ready.elapsed().as_millis(),
                            c.synth_ms,
                            c.text.chars().count(),
                            c.voice
                        );
                    }
                };
                let rest = &c.rest;
                let mut more = || {
                    if ended {
                        return More::End;
                    }
                    match rest.try_recv() {
                        Ok(b) => More::Samples(b),
                        Err(mpsc::TryRecvError::Empty) => More::Later,
                        Err(mpsc::TryRecvError::Disconnected) => {
                            ended = true;
                            More::End
                        }
                    }
                };
                open = true;
                let mut audio = std::mem::take(&mut c.audio);
                if let Err(e) = sink.play(&mut audio, &mut more, &flow, &mut started) {
                    warn!("Vorlesen: {e}");
                    shared.cancel(c.id, Reason::Error(e.to_string()));
                    sink.close();
                    open = false;
                }
                position.insert(c.id, start_ms + audio.duration_ms());
            }
            ToPlayer::End { id, reason } => {
                position.remove(&id);
                shared.done(id, reason);
            }
        }
    }
    sink.close();
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::engine::fake::FakeEngine;
    use crate::player::NullSink;
    use std::sync::atomic::AtomicUsize;

    struct Rig {
        speaker: Speaker,
        events: Receiver<Event>,
        spoken: Arc<Mutex<Vec<String>>>,
        samples: Arc<AtomicUsize>,
    }

    fn rig(delay_ms: u64, realtime: bool) -> Rig {
        let spoken = Arc::new(Mutex::new(Vec::new()));
        let engine: EngineFactory = {
            let spoken = spoken.clone();
            Box::new(move || {
                Ok(Box::new(FakeEngine {
                    spoken: spoken.clone(),
                    delay_ms,
                }) as Box<dyn Engine>)
            })
        };
        let sink = NullSink {
            realtime,
            ..NullSink::default()
        };
        let samples = sink.samples.clone();
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let speaker = Speaker::new(engine, Box::new(move || Box::new(sink)), move |e| {
            let _ = lock(&tx).send(e);
        })
        .unwrap();
        Rig {
            speaker,
            events: rx,
            spoken,
            samples,
        }
    }

    fn until_done(events: &Receiver<Event>, id: u64) -> (Vec<String>, Reason) {
        let mut texts = Vec::new();
        loop {
            match events.recv_timeout(Duration::from_secs(10)).expect("event") {
                Event::Segment {
                    utterance, text, ..
                } if utterance == id => texts.push(text),
                Event::Done { utterance, reason } if utterance == id => return (texts, reason),
                _ => {}
            }
        }
    }

    #[test]
    fn speaks_a_streamed_answer_in_order() {
        let r = rig(0, false);
        let req = Request {
            fallback: Some(Lang::En),
            ..Request::default()
        };
        let id = r.speaker.speak("Das ist der erste Satz. Und", false, req);
        assert!(
            r.speaker
                .append(id, " das der zweite mit 3 °C.\n\n- Punkt", false)
        );
        assert!(r.speaker.append(id, " eins\n", true));
        let (texts, reason) = until_done(&r.events, id);
        assert_eq!(reason, Reason::End);
        assert_eq!(
            texts,
            [
                "Das ist der erste Satz.",
                "Und das der zweite mit drei Grad Celsius.",
                "Punkt eins."
            ]
        );
        let spoken = lock(&r.spoken).clone();
        assert!(
            spoken.iter().all(|s| s.starts_with("fake:de-DE:Anna|")),
            "{spoken:?}"
        );
        assert!(r.samples.load(Ordering::Relaxed) > 0);
        assert!(!r.speaker.is_speaking());
        assert!(!r.speaker.append(id, "zu spät", true));
    }

    #[test]
    fn reading_starts_before_the_answer_is_complete() {
        let r = rig(0, true);
        r.speaker.warm_up();
        let id = r.speaker.speak("", false, Request::default());
        for chunk in ["## Wetter", " in München\n", "\nFür **morgen** sieht"] {
            assert!(r.speaker.append(id, chunk, false));
        }
        match r.events.recv_timeout(Duration::from_secs(5)) {
            Ok(Event::Segment { text, index, .. }) => {
                assert_eq!((index, text.as_str()), (0, "Wetter in München."));
            }
            other => panic!("{other:?}"),
        }
        assert!(r.speaker.append(id, " es aus.\n", true));
        let (texts, reason) = until_done(&r.events, id);
        assert_eq!(reason, Reason::End);
        assert_eq!(texts, ["Für morgen sieht es aus."]);
    }

    #[test]
    fn language_and_voice_follow_the_text() {
        let r = rig(0, false);
        let req = Request {
            fallback: Some(Lang::De),
            voice_en: Some("fake:en-US:Cleo".into()),
            voice_de: Some("fake:de-DE:Bernd".into()),
            ..Request::default()
        };
        let id = r
            .speaker
            .speak("This is what the weather will be.", true, req.clone());
        until_done(&r.events, id);
        let id = r.speaker.speak("OK.", true, req);
        until_done(&r.events, id);
        let spoken = lock(&r.spoken).clone();
        assert_eq!(
            spoken,
            [
                "fake:en-US:Cleo|This is what the weather will be.",
                "fake:de-DE:Bernd|OK."
            ]
        );
    }

    #[test]
    fn new_voices_apply_to_what_is_not_spoken_yet() {
        let r = rig(0, false);
        let req = Request {
            fallback: Some(Lang::De),
            voice_de: Some("fake:de-DE:Bernd".into()),
            ..Request::default()
        };
        let id = r.speaker.speak("Erster Satz.\n\n", false, req);
        // The first piece is made once it sounds.
        loop {
            if let Ok(Event::Segment { .. }) = r.events.recv_timeout(Duration::from_secs(5)) {
                break;
            }
        }
        assert!(r.speaker.set_voices(id, Some("fake:de-DE:Anna".into()), None));
        assert!(r.speaker.append(id, "Zweiter Satz.", true));
        until_done(&r.events, id);
        assert_eq!(
            lock(&r.spoken).clone(),
            ["fake:de-DE:Bernd|Erster Satz.", "fake:de-DE:Anna|Zweiter Satz."]
        );
        assert!(!r.speaker.set_voices(id, None, None), "done");
    }

    #[test]
    fn stop_ends_playback_and_reports_once() {
        let r = rig(0, true);
        let long = "Ein ziemlich langer Satz, der eine Weile dauert. ".repeat(20);
        let id = r.speaker.speak(&long, false, Request::default());
        // Wait until it plays.
        loop {
            if let Ok(Event::Segment { .. }) = r.events.recv_timeout(Duration::from_secs(5)) {
                break;
            }
        }
        let t = Instant::now();
        assert_eq!(r.speaker.stop_all(Reason::Stopped), 1);
        let (_, reason) = until_done(&r.events, id);
        assert_eq!(reason, Reason::Stopped);
        assert!(
            t.elapsed() < Duration::from_millis(500),
            "{:?}",
            t.elapsed()
        );
        assert!(!r.speaker.stop(id, Reason::Stopped), "already done");
        assert!(!r.speaker.is_speaking());
        // Nothing more arrives for it.
        assert!(r.events.recv_timeout(Duration::from_millis(200)).is_err());
    }

    #[test]
    fn queued_utterances_follow_each_other_and_can_be_replaced() {
        let r = rig(0, false);
        let a = r.speaker.speak("Erstens.", true, Request::default());
        let b = r.speaker.speak("Zweitens.", true, Request::default());
        assert_eq!(until_done(&r.events, a).1, Reason::End);
        assert_eq!(until_done(&r.events, b).1, Reason::End);

        let c = r.speaker.speak("Dauert", false, Request::default());
        assert!(r.speaker.stop(c, Reason::Replaced));
        assert_eq!(until_done(&r.events, c).1, Reason::Replaced);
    }

    #[test]
    fn jobs_share_the_loaded_engine() {
        let loads = Arc::new(AtomicUsize::new(0));
        let spoken = Arc::new(Mutex::new(Vec::new()));
        let engine: EngineFactory = {
            let (loads, spoken) = (loads.clone(), spoken.clone());
            Box::new(move || {
                loads.fetch_add(1, Ordering::Relaxed);
                Ok(Box::new(FakeEngine {
                    spoken: spoken.clone(),
                    delay_ms: 0,
                }) as Box<dyn Engine>)
            })
        };
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let speaker = Speaker::new(engine, Box::new(|| Box::new(NullSink::default())), move |e| {
            let _ = lock(&tx).send(e);
        })
        .unwrap();
        let id = speaker.speak("Erst das.", true, Request::default());
        let voice = speaker
            .with_engine(|e| e.default_voice(Lang::De).map(|v| v.id))
            .unwrap();
        assert_eq!(voice.as_deref(), Some("fake:de-DE:Anna"));
        assert_eq!(until_done(&rx, id).1, Reason::End);
        assert_eq!(loads.load(Ordering::Relaxed), 1);

        let failing: EngineFactory = Box::new(|| Err(TtsError::Engine("kaputt".into())));
        let speaker = Speaker::new(failing, Box::new(|| Box::new(NullSink::default())), |_| {}).unwrap();
        assert!(speaker.with_engine(|_| ()).is_err());
    }

    #[test]
    fn missing_voice_is_an_error() {
        let failing: EngineFactory = Box::new(|| Err(TtsError::Engine("kaputt".into())));
        let (tx, rx) = mpsc::channel();
        let tx = Mutex::new(tx);
        let speaker = Speaker::new(
            failing,
            Box::new(|| Box::new(NullSink::default())),
            move |e| {
                let _ = lock(&tx).send(e);
            },
        )
        .unwrap();
        let id = speaker.speak("Hallo Welt.", true, Request::default());
        let (_, reason) = until_done(&rx, id);
        assert!(matches!(reason, Reason::Error(_)), "{reason:?}");
    }

    #[test]
    fn dropping_the_speaker_reports_the_rest() {
        let r = rig(50, true);
        let id = r
            .speaker
            .speak("Eins. Zwei. Drei. Vier.", false, Request::default());
        drop(r.speaker);
        let (_, reason) = until_done(&r.events, id);
        assert_eq!(reason, Reason::Stopped);
    }

    #[test]
    fn pause_holds_playback() {
        let r = rig(0, true);
        r.speaker.pause();
        let id = r.speaker.speak("Kurz.", true, Request::default());
        std::thread::sleep(Duration::from_millis(300));
        assert!(r.speaker.is_speaking(), "held while paused");
        r.speaker.resume();
        assert_eq!(until_done(&r.events, id).1, Reason::End);
    }
}
