//! The pill: input row with dictation, the screen-context prompt, an
//! attachment chip, a banner for problems, and the streamed conversation
//! above it. Grows upwards from the input row.
//!
//! Focus: the pill closes when it loses focus only while it is blank (no
//! dictation, answer, typed text, attachment or open prompt), like a
//! launcher. Once there is something to lose it stays open until Esc, the
//! X, or a Copilot key tap, so the user can follow an answer in another
//! window.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::mpsc::Receiver;

use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_F;
use windows::Win32::Graphics::Direct2D::{
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_ELLIPSE, D2D1_INTERPOLATION_MODE_LINEAR, ID2D1Bitmap1,
    ID2D1LinearGradientBrush,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_TRIMMING, DWRITE_TRIMMING_GRANULARITY_CHARACTER, DWRITE_WORD_WRAPPING_WRAP,
    IDWriteTextFormat, IDWriteTextLayout,
};
use windows::Win32::UI::Input::KeyboardAndMouse::{VK_BACK, VK_DELETE, VK_ESCAPE, VK_RETURN};
use windows::Win32::UI::WindowsAndMessaging::SetForegroundWindow;
use windows::core::Result;

use emberwick_core::config::{Config, LocalServer, ReadAloud as ReadMode, ScreenContext};
use emberwick_core::i18n::Text;
use emberwick_core::ipc::{Command, WorkerMode};
use emberwick_core::tr;
use emberwick_core::{info, warn};
use emberwick_models::modules::{self, OffHint};
use emberwick_net::{
    ChatEvent, ChatSession, EncodedImage, Message, SessionOptions, Source as WebSource, StreamEnd,
};
use emberwick_speech::Mode;
use emberwick_store::{AttachmentKind, MessageStatus};
use emberwick_ui::anim::{FLUENT_DECELERATE, Follower, Spring, clamp01, lerp, progress};
use emberwick_ui::capture::capture_monitor;
use emberwick_ui::clipboard;
use emberwick_ui::gfx::{Gfx, Rect, RectExt, rect, rrect, v2, xywh};
use emberwick_ui::host::{Presence, Scene};
use emberwick_ui::metrics::now_s;
use emberwick_ui::text::{self, icon};
use emberwick_ui::theme::{Color, Theme, rgba, with_alpha};
use emberwick_ui::widget::{Action, Cx, DrawCx, Input, Router, Widget, WidgetId};
use emberwick_ui::widgets::{
    Button, ButtonStyle, MarkdownView, ScrollContent, ScrollView, TextField, TextFieldStyle,
};
use emberwick_ui::window;

use super::chat::{self, Backend, Context, ImageRoute, ImageSupport};
use super::history::{self, HistAttachment, Op, Writer};
use super::image::{self, Pixels};
use super::jobs::{JobEvent, Jobs, ScreenInput};
use super::options::{Options, ScreenChoice};
use super::read_aloud::{self, Ended, ReadAloud};
use super::voice::{self, Source, Voice, VoiceEvent};
use super::{Wake, now_ms};
use crate::worker::Ipc;

pub const WIDTH: f32 = 600.0;
pub const INPUT_H: f32 = 56.0;
/// The app's tab with the assistant's settings (`--page`, see `apps/emberwick-app`).
const SETTINGS_PAGE: &str = "assistent";
const HEADER_H: f32 = 44.0;
pub const MAX_H: f32 = 520.0;
/// Room for the "thinking" line before the first token arrives.
const MIN_ANSWER: f32 = 40.0;
const CHIP_H: f32 = 56.0;
const CHOICE_H: f32 = 52.0;
const BUTTON: f32 = 32.0;

const ICON_ERROR: &str = "\u{E783}";
const ICON_INFO: &str = "\u{E946}";
const ICON_TEXT: &str = "\u{E8D2}";
const ICON_SPEAKER: &str = "\u{E767}";
const ICON_STOP_READING: &str = "\u{E71A}";

const PLACEHOLDER: Text = Text::new("Frag mich etwas …", "Ask me anything…");
/// An answer finishing without its window gets at most this long.
const HEADLESS_LIMIT: std::time::Duration = std::time::Duration::from_secs(180);
const PLACEHOLDER_FOLLOW_UP: Text = Text::new("Rückfrage stellen …", "Ask a follow-up…");
const PLACEHOLDER_LISTENING: Text = Text::new("Ich höre zu …", "Listening…");

// Tooltips. Shortcuts in parentheses are the pill's own keys (Enter in the
// text field, Esc); the Copilot key is left out because its actions are
// configurable.
const TIP_SCREEN: Text = Text::new("Bildschirm mitschicken", "Share screen");
const TIP_MIC: Text = Text::new("Diktieren", "Dictate");
const TIP_MIC_STOP: Text = Text::new("Diktat beenden", "Stop dictation");
const TIP_SEND: Text = Text::new("Senden (Eingabe)", "Send (Enter)");
const TIP_STOP: Text = Text::new("Antwort stoppen", "Stop answer");
const TIP_COPY: Text = Text::new("Antwort kopieren", "Copy answer");
const TIP_READ: Text = Text::new("Vorlesen (Strg+Umschalt+U)", "Read aloud (Ctrl+Shift+U)");
const TIP_READ_STOP: Text = Text::new("Vorlesen beenden (Esc)", "Stop reading (Esc)");
const TIP_CLOSE: Text = Text::new("Schließen (Esc)", "Close (Esc)");
const TIP_AS_TEXT: Text = Text::new(
    "Liest den Text auf dem Bildschirm jetzt einmalig lokal aus und schickt ihn mit deiner nächsten Frage.",
    "Reads the text on your screen once, right now and on this device, and sends it with your next question.",
);
const TIP_AS_IMAGE: Text = Text::new(
    "Schickt jetzt einmalig ein Bildschirmfoto mit deiner nächsten Frage.",
    "Sends a screenshot, taken once right now, with your next question.",
);
const TIP_CANCEL_CHOICE: Text = Text::new("Abbrechen (Esc)", "Cancel (Esc)");
const TIP_REMOVE: Text = Text::new("Anhang entfernen", "Remove attachment");

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AttachKind {
    ScreenText,
    ScreenImage,
    Selection,
}

impl AttachKind {
    fn title(self) -> &'static str {
        match self {
            AttachKind::ScreenText => tr!("Bildschirm als Text", "Screen as text"),
            AttachKind::ScreenImage => tr!("Bildschirm als Bild", "Screen as image"),
            AttachKind::Selection => tr!(
                "Auswahl aus der Bildschirmsuche",
                "Selection from screen search"
            ),
        }
    }

    /// How the context is introduced to the model.
    fn context_label(self) -> &'static str {
        match self {
            AttachKind::ScreenText => tr!(
                "Text auf meinem Bildschirm (lokal per Texterkennung gelesen, kann Fehler enthalten)",
                "Text on my screen (read locally with text recognition, may contain errors)"
            ),
            AttachKind::ScreenImage => tr!("Text auf meinem Bildschirm", "Text on my screen"),
            AttachKind::Selection => tr!("Markierter Text", "Selected text"),
        }
    }
}

pub struct Attachment {
    pub id: u64,
    pub kind: AttachKind,
    pub thumb: Option<Pixels>,
    bitmap: Option<ID2D1Bitmap1>,
    pub text: Option<String>,
    pub image: Option<EncodedImage>,
    pub pending: bool,
    pub error: Option<String>,
}

impl Attachment {
    pub fn new(id: u64, kind: AttachKind) -> Self {
        Self {
            id,
            kind,
            thumb: None,
            bitmap: None,
            text: None,
            image: None,
            pending: true,
            error: None,
        }
    }

    fn subtitle(&self) -> String {
        if self.pending {
            return match self.kind {
                AttachKind::ScreenText => tr!("Text wird erkannt …", "Recognizing text…").into(),
                _ => tr!("Wird vorbereitet …", "Preparing…").into(),
            };
        }
        if let Some(e) = &self.error {
            return e.clone();
        }
        let chars = self.text.as_deref().map_or(0, |t| t.chars().count());
        match (self.kind, &self.image) {
            (AttachKind::ScreenText, _) => {
                tr!(
                    "{n} Zeichen erkannt",
                    "{n} characters recognized",
                    n = group(chars)
                )
            }
            (_, Some(img)) if chars > 0 => tr!(
                "Bild {w}×{h} und {n} Zeichen Text",
                "Image {w}×{h} and {n} characters of text",
                w = img.width,
                h = img.height,
                n = group(chars)
            ),
            (_, Some(img)) => tr!(
                "Bild {w}×{h}",
                "Image {w}×{h}",
                w = img.width,
                h = img.height
            ),
            (_, None) => tr!(
                "{n} Zeichen Text",
                "{n} characters of text",
                n = group(chars)
            ),
        }
    }

    fn usable(&self) -> bool {
        self.image.is_some() || self.text.as_deref().is_some_and(|t| !t.trim().is_empty())
    }
}

/// 1234 → "1.234" (German) or "1,234" (English).
fn group(n: usize) -> String {
    emberwick_core::i18n::int(n as u64)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerKind {
    Info,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BannerAction {
    OpenSettings,
    /// Windows' microphone privacy page, where blocked access is allowed.
    OpenMicSettings,
    /// The model wants to open an address nobody gave it; a second button
    /// says no.
    AllowUrl(u64),
    /// The runtime manager at the page of this module, which is turned off there.
    OpenRuntime(&'static str),
}

impl BannerAction {
    fn label(self) -> &'static str {
        match self {
            Self::OpenSettings => tr!("Einstellungen öffnen", "Open settings"),
            Self::OpenMicSettings => tr!("Mikrofon-Einstellungen", "Microphone settings"),
            Self::AllowUrl(_) => tr!("Öffnen", "Open"),
            Self::OpenRuntime(_) => OffHint::action(),
        }
    }
}

pub struct Banner {
    pub kind: BannerKind,
    pub text: String,
    pub action: Option<BannerAction>,
    layout: Option<(IDWriteTextLayout, f32, f32)>,
}

impl Banner {
    pub fn new(kind: BannerKind, text: impl Into<String>, action: Option<BannerAction>) -> Self {
        Self {
            kind,
            text: text.into(),
            action,
            layout: None,
        }
    }

    /// A module the pill needs is turned off in the runtime; the button leads there.
    pub fn off(hint: OffHint) -> Self {
        Self::new(
            BannerKind::Info,
            hint.text,
            Some(BannerAction::OpenRuntime(hint.module)),
        )
    }
}

/// Scripted input for snapshots, resolved against the layout when it is
/// delivered.
#[derive(Clone, Copy, Debug)]
pub enum DemoInput {
    /// The pointer moves onto the middle of a control.
    Hover(Control),
    Key(u16),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Control {
    Mic,
    Close,
    AsText,
    Read,
}

pub struct Turn {
    pub question: String,
    pub answer: String,
    /// Model, cost and (extended) tokens, shown under the answer.
    pub caption: Vec<String>,
}

struct Stream {
    session: ChatSession,
    /// The model asked for; the service may answer with a more exact name.
    model: String,
    service: String,
    reported_model: Option<String>,
    provider: Option<String>,
    answer: String,
    reasoning: String,
    thinking: bool,
    sent_ms: f64,
    first_token_ms: Option<f64>,
    usage: Option<emberwick_net::Usage>,
    error: Option<(String, bool)>,
    last_progress: f64,
    /// What happens before the answer ("Searching the web: …").
    status: Option<String>,
    /// Search results and pages the answer may draw on.
    sources: Vec<WebSource>,
    /// Tool calls and results, kept for the follow-up questions.
    tool_turns: Vec<Message>,
}

#[derive(Default)]
struct Auto {
    screen_done: bool,
    ask_done: bool,
    followup_done: bool,
    close_at: Option<f64>,
}

/// Cached single-line labels.
#[derive(Default)]
struct Labels(Vec<(u8, String, IDWriteTextLayout, f32, f32)>);

impl Labels {
    fn get(
        &mut self,
        gfx: &Gfx,
        fmt_id: u8,
        fmt: &IDWriteTextFormat,
        s: &str,
    ) -> Result<(IDWriteTextLayout, f32, f32)> {
        if let Some((_, _, l, w, h)) = self.0.iter().find(|(f, t, ..)| *f == fmt_id && t == s) {
            return Ok((l.clone(), *w, *h));
        }
        if self.0.len() > 64 {
            self.0.clear();
        }
        let l = text::label(gfx, fmt, s)?;
        self.0
            .push((fmt_id, s.to_string(), l.layout.clone(), l.width, l.height));
        Ok((l.layout, l.width, l.height))
    }
}

/// Where the rows are, top to bottom.
#[derive(Clone, Copy, Debug, Default)]
struct Rows {
    header: Option<Rect>,
    answer: Option<Rect>,
    banner: Option<Rect>,
    choice: Option<Rect>,
    chip: Option<Rect>,
}

pub struct Setup<'a> {
    pub ipc: Option<&'a Ipc>,
    pub hwnd: Option<HWND>,
    pub config: Config,
    pub opts: &'a Options,
    pub wake: Wake,
    pub backend: Backend,
    pub history: Option<Writer>,
    pub images: Option<Receiver<ImageSupport>>,
    pub voice: Option<std::result::Result<Voice, Banner>>,
    pub wavs: VecDeque<PathBuf>,
    pub monitor_scale: f32,
    pub max_h: f32,
    pub width: f32,
}

pub struct Pill<'a> {
    ipc: Option<&'a Ipc>,
    hwnd: Option<HWND>,
    config: Config,
    opts: &'a Options,
    wake: Wake,
    backend: Backend,
    history: Option<Writer>,
    jobs: Jobs,
    images: Option<Receiver<ImageSupport>>,
    pub image_support: Option<ImageSupport>,
    wavs: VecDeque<PathBuf>,
    monitor_scale: f32,
    max_h: f32,
    /// Snapshots: state is set from outside, no backend is polled.
    pub demo: bool,

    seen_first_command: bool,
    pub voice: Option<Voice>,
    voice_prefix: String,
    /// Snapshots: draw as if listening at this level.
    pub demo_listening: Option<f32>,
    stream: Option<Stream>,
    /// Snapshots: draw as if an answer were streaming.
    pub demo_streaming: bool,
    /// Snapshots: the status line while waiting, e.g. a web search.
    pub demo_status: Option<String>,
    /// Snapshots: input delivered at the given second.
    pub demo_input: Vec<(f64, DemoInput)>,
    read: ReadAloud,
    /// Snapshots: draw as if the answer were being read aloud.
    pub demo_reading: bool,
    /// The question being sent was dictated (for `assistant.read_aloud = "voice"`).
    asked_by_voice: bool,
    messages: Vec<Message>,
    pub turns: Vec<Turn>,
    has_image: bool,
    pub attachment: Option<Attachment>,
    next_id: u64,
    pub choosing: bool,
    pub banner: Option<Banner>,
    pending_submit: Option<String>,
    focused: bool,
    had_focus: bool,
    t0: Option<f64>,
    t: f64,
    started: bool,
    sims: Vec<(f64, Command)>,
    auto: Auto,
    closing: bool,
    /// Closed by a click elsewhere while an answer streamed: finish it
    /// without the window.
    finish_after_close: bool,

    router: Router,
    pub field: TextField,
    screen_btn: Button,
    mic_btn: Button,
    send_btn: Button,
    copy_btn: Button,
    read_btn: Button,
    close_btn: Button,
    as_text: Button,
    as_image: Button,
    choice_cancel: Button,
    chip_remove: Button,
    banner_btn: Button,
    banner_deny: Button,
    pub scroll: ScrollView<MarkdownView>,

    w: f32,
    h: f32,
    height: Spring,
    rows: Rows,
    level: Follower,
    busy: Follower,
    flame: Option<emberwick_ui::brand::Flame>,
    ring: Option<ID2D1LinearGradientBrush>,
    labels: Labels,
    question_layout: Option<IDWriteTextLayout>,
    copied_at: Option<f64>,
    image_reason: Option<String>,
    /// Wrapped reason under the choice row: text, layout, height.
    reason_layout: Option<(String, IDWriteTextLayout, f32)>,

    pub update_ms: Vec<f32>,
    pub draw_ms: Vec<f32>,
    /// Intervals between animation frames (ms) while listening, streaming
    /// and otherwise, to see whether background work disturbs the UI.
    pub frame_ms: [Vec<f32>; 3],
    animating: bool,
}

impl<'a> Pill<'a> {
    pub fn new(s: Setup<'a>) -> Self {
        let mut messages = Vec::new();
        let prompt = s.config.assistant.effective_system_prompt();
        if !prompt.is_empty() {
            messages.push(Message::system(prompt));
        }
        let mut sims = s.opts.simulate.clone();
        sims.sort_by(|a, b| a.0.total_cmp(&b.0));
        let banner = s.backend.problem.as_ref().map(|p| {
            Banner::new(
                BannerKind::Error,
                p.clone(),
                Some(BannerAction::OpenSettings),
            )
        });
        let read = ReadAloud::new(s.opts.tts_silent, s.wake.clone());
        let mut pill = Pill {
            ipc: s.ipc,
            hwnd: s.hwnd,
            jobs: Jobs::new(s.wake.clone()),
            config: s.config,
            opts: s.opts,
            wake: s.wake,
            backend: s.backend,
            history: s.history,
            images: s.images,
            image_support: None,
            wavs: s.wavs,
            monitor_scale: s.monitor_scale,
            max_h: s.max_h,
            demo: false,
            seen_first_command: false,
            voice: None,
            voice_prefix: String::new(),
            demo_listening: None,
            stream: None,
            demo_streaming: false,
            demo_status: None,
            demo_input: Vec::new(),
            read,
            demo_reading: false,
            asked_by_voice: false,
            messages,
            turns: Vec::new(),
            has_image: false,
            attachment: None,
            next_id: 1,
            choosing: false,
            banner,
            pending_submit: None,
            focused: false,
            had_focus: false,
            t0: None,
            t: 0.0,
            started: false,
            sims,
            auto: Auto::default(),
            closing: false,
            finish_after_close: false,
            router: Router::default(),
            field: TextField::new(PLACEHOLDER.get()).with_style(TextFieldStyle::Embedded),
            screen_btn: Button::icon(icon::SCREEN).with_tooltip(TIP_SCREEN.get()),
            mic_btn: Button::icon(icon::MICROPHONE)
                .with_corner(16.0)
                .with_tooltip(TIP_MIC.get()),
            send_btn: Button::icon(icon::SEND)
                .with_style(ButtonStyle::Accent)
                .with_corner(16.0)
                .with_tooltip(TIP_SEND.get()),
            copy_btn: Button::icon(icon::COPY).with_tooltip(TIP_COPY.get()),
            read_btn: Button::icon(ICON_SPEAKER).with_tooltip(TIP_READ.get()),
            close_btn: Button::icon(icon::CANCEL).with_tooltip(TIP_CLOSE.get()),
            // Labelled, but what gets sent where is not obvious from the label.
            as_text: Button::new(tr!("Als Text", "As text")).with_tooltip(TIP_AS_TEXT.get()),
            as_image: Button::new(tr!("Als Bild", "As image")).with_tooltip(TIP_AS_IMAGE.get()),
            choice_cancel: Button::icon(icon::CANCEL).with_tooltip(TIP_CANCEL_CHOICE.get()),
            chip_remove: Button::icon(icon::CANCEL).with_tooltip(TIP_REMOVE.get()),
            banner_btn: Button::new(BannerAction::OpenSettings.label()),
            banner_deny: Button::new(tr!("Nicht öffnen", "Don't open")),
            scroll: ScrollView::new(MarkdownView::new().with_padding(16.0, 4.0, 22.0, 14.0))
                .with_follow_tail(true),
            w: s.width,
            h: INPUT_H,
            height: Spring::new(INPUT_H),
            rows: Rows::default(),
            level: Follower::default(),
            busy: Follower::default(),
            flame: None,
            ring: None,
            labels: Labels::default(),
            question_layout: None,
            copied_at: None,
            image_reason: None,
            reason_layout: None,
            update_ms: Vec::new(),
            draw_ms: Vec::new(),
            frame_ms: Default::default(),
            animating: false,
        };
        match s.voice {
            Some(Ok(v)) => pill.voice = Some(v),
            Some(Err(b)) => pill.show_banner(b),
            None => {}
        }
        pill
    }

    fn set_banner(
        &mut self,
        kind: BannerKind,
        text: impl Into<String>,
        action: Option<BannerAction>,
    ) {
        self.show_banner(Banner::new(kind, text, action));
    }

    pub(crate) fn show_banner(&mut self, b: Banner) {
        if let Some(a) = b.action {
            self.banner_btn.set_text(a.label());
        }
        self.banner = Some(b);
    }

    fn confirming(&self) -> bool {
        self.banner
            .as_ref()
            .is_some_and(|b| matches!(b.action, Some(BannerAction::AllowUrl(_))))
    }

    fn next_id(&mut self) -> u64 {
        self.next_id += 1;
        self.next_id
    }

    fn listening(&self) -> bool {
        self.demo_listening.is_some() || self.voice.is_some()
    }

    fn streaming(&self) -> bool {
        self.demo_streaming || self.stream.is_some()
    }

    fn has_conversation(&self) -> bool {
        !self.turns.is_empty()
    }

    /// Nothing the user would lose by a close.
    fn close(&mut self, cx: &mut Cx, why: &str) {
        if !self.closing {
            info!("Pille schließt: {why}");
            self.closing = true;
        }
        // A closed pill does not keep talking.
        self.read.stop("Pille schließt");
        cx.close();
    }

    // -------------------------------------------------------- read aloud

    fn reading(&self) -> bool {
        self.demo_reading || self.read.is_reading()
    }

    fn read_mode(&self) -> ReadMode {
        self.opts
            .read_aloud
            .unwrap_or(self.config.assistant.read_aloud)
    }

    /// Reads the latest answer, from its start; a streaming one is followed.
    fn read_answer(&mut self) {
        let answer = self.current_answer();
        let open = self.stream.is_some();
        if answer.trim().is_empty() && !open {
            return;
        }
        let question = self
            .turns
            .last()
            .map(|t| t.question.clone())
            .unwrap_or_default();
        let req = read_aloud::request(&self.config, &question);
        let runtime = read_aloud::via_runtime(&self.config);
        if let Err(e) = self.read.start(&answer, open, req, runtime) {
            self.set_banner(BannerKind::Info, e, None);
        }
    }

    fn toggle_reading(&mut self) {
        if self.read.is_reading() {
            self.read.stop("vom Nutzer");
        } else {
            self.read_answer();
        }
    }

    fn poll_reading(&mut self, cx: &mut Cx) {
        if let Some(ended) = self.read.poll() {
            if let Ended::Failed(e) = ended {
                self.set_banner(BannerKind::Info, e, None);
            }
            cx.redraw();
        }
    }

    fn activate(&self) {
        if let Some(hwnd) = self.hwnd {
            // SAFETY: own window; the daemon granted the foreground right.
            let _ = unsafe { SetForegroundWindow(hwnd) };
        }
    }

    // ------------------------------------------------------------- voice

    fn start_voice(&mut self, mode: Mode) {
        self.read.stop("Diktat beginnt");
        self.voice = None;
        self.voice_prefix = self.field.text();
        match start_voice(&self.config, mode, &mut self.wavs, self.opts, &self.wake) {
            Ok(v) => {
                self.voice = Some(v);
                if matches!(&self.banner, Some(b) if b.kind == BannerKind::Info) {
                    self.banner = None;
                }
            }
            Err(b) => self.show_banner(b),
        }
    }

    /// Typing (or Enter) while dictating: keep what was heard as text and
    /// stop listening.
    fn take_over_dictation(&mut self) {
        if let Some(v) = self.voice.take() {
            let text = voice::join_words(&self.voice_prefix, &v.heard());
            info!("Diktat durch Tippen beendet");
            self.field.set_text(&text);
            self.field.set_preview("");
        }
    }

    fn poll_voice(&mut self, cx: &mut Cx) {
        let Some(v) = self.voice.as_mut() else {
            return;
        };
        let mut ready = None;
        let mut ended = false;
        let mut banner = None;
        let mut transcript = false;
        let mut type_instead = false;
        let mut no_speech = false;
        for ev in v.poll() {
            match ev {
                VoiceEvent::Listening { ms } => info!("Mikrofon offen nach {ms:.0} ms"),
                VoiceEvent::Transcript => transcript = true,
                VoiceEvent::Ready(text) => ready = Some(super::wake::strip(&text, true)),
                VoiceEvent::NoSpeech => {
                    info!("Diktat: nichts gehört");
                    no_speech = true;
                }
                VoiceEvent::Notice(t) => banner = Some((BannerKind::Info, t, None)),
                VoiceEvent::MicUnavailable { text, denied } => {
                    type_instead = true;
                    let action = denied.then_some(BannerAction::OpenMicSettings);
                    banner = Some((BannerKind::Info, text, action));
                }
                VoiceEvent::Failed(t) => banner = Some((BannerKind::Error, t, None)),
                VoiceEvent::Ended => ended = true,
            }
        }
        if transcript && ready.is_none() {
            let committed = voice::join_words(
                &self.voice_prefix,
                &super::wake::strip(&v.committed, false),
            );
            self.field.set_text(&committed);
            let partial = v.partial.trim();
            let sep = if committed.is_empty() || partial.is_empty() {
                ""
            } else {
                " "
            };
            self.field.set_preview(&format!("{sep}{partial}"));
        }
        let speech_end = v.speech_end;
        if let Some((kind, t, action)) = banner {
            self.set_banner(kind, t, action);
        }
        if type_instead {
            self.focus_field(cx);
        }
        if ended || ready.is_some() {
            // The crate has released microphone and models by now.
            info!(
                "Diktat beendet, Speicher danach: {}",
                crate::process::memory()
                    .map(|m| m.to_string())
                    .unwrap_or_default()
            );
            self.voice = None;
            self.field.set_preview("");
        }
        let untouched = self.turns.is_empty() && self.field.text().trim().is_empty();
        if super::wake::via_wake() && untouched {
            // Only the wake word was said: listen once more, then give up.
            if ready.as_deref().is_some_and(|t| t.trim().is_empty()) {
                ready = None;
                if super::wake::listen_again() {
                    self.start_voice(Mode::Continuous);
                    return;
                }
                no_speech = true;
            }
            if no_speech {
                self.close(cx, "Weckwort ohne Frage");
                return;
            }
        }
        if let Some(text) = ready {
            let q = voice::join_words(&self.voice_prefix, &text);
            self.field.set_text(&q);
            if let Some(t) = speech_end {
                info!("Sprechende bis Absenden: {} ms", t.elapsed().as_millis());
            }
            self.asked_by_voice = true;
            self.submit(q, cx);
        }
    }

    // ------------------------------------------------------------ screen

    fn image_route(&self) -> ImageRoute {
        chat::image_route(&self.backend.provider, self.image_support.as_ref())
    }

    fn open_choice(&mut self, cx: &mut Cx) {
        self.choosing = true;
        let default = match self.config.assistant.screen_context {
            ScreenContext::Text => Some(self.as_text.id()),
            ScreenContext::Image if self.as_image_enabled() => Some(self.as_image.id()),
            _ => None,
        };
        if let Some(id) = default {
            let (router, mut ws) = self.widgets();
            router.set_focus(Some(id), &mut ws, cx);
        }
    }

    fn as_image_enabled(&self) -> bool {
        matches!(self.image_route(), ImageRoute::Model(_))
    }

    fn focus_field(&mut self, cx: &mut Cx) {
        let id = self.field.id();
        let (router, mut ws) = self.widgets();
        router.set_focus(Some(id), &mut ws, cx);
    }

    fn choose_screen(&mut self, choice: ScreenChoice, cx: &mut Cx) {
        self.choosing = false;
        self.focus_field(cx);
        // The screen as text needs text recognition, which counts as off here too (B9).
        if choice == ScreenChoice::Text
            && let Some(hint) = modules::off_hint(&self.config, "ocr")
        {
            info!("Bildschirm als Text: Texterkennung ist ausgeschaltet");
            self.show_banner(Banner::off(hint));
            return;
        }
        if choice == ScreenChoice::Image
            && let ImageRoute::Unavailable(why) = self.image_route()
        {
            self.set_banner(BannerKind::Error, why, None);
            return;
        }
        let input = match &self.opts.screen_image {
            Some(path) => ScreenInput::File(path.clone()),
            None => match self.capture(cx.gfx) {
                Ok(p) => ScreenInput::Pixels(p),
                Err(e) => {
                    self.set_banner(BannerKind::Error, e, None);
                    return;
                }
            },
        };
        let id = self.next_id();
        let kind = match choice {
            ScreenChoice::Text => AttachKind::ScreenText,
            ScreenChoice::Image => AttachKind::ScreenImage,
        };
        self.attachment = Some(Attachment::new(id, kind));
        self.jobs.screen(
            id,
            input,
            choice,
            self.monitor_scale,
            self.config.ocr.charset,
        );
    }

    /// The monitor the pill is on. The pill itself is excluded from
    /// captures (display affinity), so it does not cover anything.
    fn capture(&self, gfx: &Gfx) -> std::result::Result<Pixels, String> {
        let mon = match self.hwnd {
            Some(h) => window::monitor_of_window(h),
            None => window::primary_monitor(),
        };
        let cap = capture_monitor(gfx, mon.handle).map_err(|e| e.to_string())?;
        let full = RECT {
            left: 0,
            top: 0,
            right: cap.width as i32,
            bottom: cap.height as i32,
        };
        let (w, h, stride, data) = gfx.texture_region_bgra(&cap.texture, full).map_err(|e| {
            tr!(
                "Bildschirmaufnahme fehlgeschlagen: {e}",
                "Screen capture failed: {e}",
                e = e.message()
            )
        })?;
        info!(
            "Bildschirm aufgenommen: {w}x{h} in {:.0} ms",
            cap.timings.total_ms
        );
        Ok(Pixels {
            data,
            width: w,
            height: h,
            stride,
        })
    }

    /// `AskAbout`: what the screen search left in the handoff folder.
    fn load_handoff(&mut self) {
        let dir = emberwick_core::paths::handoff_dir();
        let (png_path, txt_path) = (dir.join("selection.png"), dir.join("selection.txt"));
        let png = emberwick_core::files::read(&png_path).ok();
        let text = emberwick_core::files::read_to_string(&txt_path)
            .ok()
            .filter(|t| !t.trim().is_empty());
        let _ = emberwick_core::files::delete_file_if_present(&png_path);
        let _ = emberwick_core::files::delete_file_if_present(&txt_path);
        if png.is_none() && text.is_none() {
            warn!("Übergabe der Bildschirmsuche ist leer");
            self.set_banner(
                BannerKind::Info,
                tr!(
                    "Die Auswahl aus der Bildschirmsuche ist nicht mehr verfügbar.",
                    "The selection from screen search is no longer available."
                ),
                None,
            );
            return;
        }
        info!(
            "Übergabe gelesen: Bild {}, Text {} Zeichen",
            png.as_ref().map_or(0, |b| b.len()),
            text.as_deref().map_or(0, |t| t.chars().count())
        );
        let id = self.next_id();
        let mut a = Attachment::new(id, AttachKind::Selection);
        a.text = text.clone();
        self.attachment = Some(a);
        self.jobs.handoff(id, png, text);
    }

    fn poll_jobs(&mut self, cx: &mut Cx) {
        while let Some(ev) = self.jobs.try_recv() {
            let Some(a) = self.attachment.as_mut() else {
                continue;
            };
            match ev {
                JobEvent::Thumb { id, thumb } if id == a.id => {
                    a.thumb = Some(thumb);
                    a.bitmap = None;
                }
                JobEvent::Done {
                    id,
                    text,
                    image,
                    error,
                } if id == a.id => {
                    a.pending = false;
                    if text.is_some() {
                        a.text = text;
                    }
                    a.image = image;
                    a.error = error;
                }
                _ => {}
            }
        }
        let ready = self.attachment.as_ref().is_none_or(|a| !a.pending);
        if ready && let Some(q) = self.pending_submit.take() {
            if self.attachment.as_ref().is_some_and(|a| !a.usable()) {
                let why = self
                    .attachment
                    .take()
                    .and_then(|a| a.error)
                    .unwrap_or_else(|| {
                        tr!("Der Anhang ist leer.", "The attachment is empty.").into()
                    });
                self.field.set_text(&q);
                self.set_banner(BannerKind::Error, why, None);
            } else {
                self.submit(q, cx);
            }
        }
    }

    // --------------------------------------------------------------- LLM

    fn submit(&mut self, text: String, cx: &mut Cx) {
        let by_voice = std::mem::take(&mut self.asked_by_voice);
        let q = text.trim().to_string();
        if q.is_empty() {
            return;
        }
        self.take_over_dictation();
        let Some(client) = self.backend.client.clone() else {
            self.field.set_text(&q);
            let why = self.backend.problem.clone().unwrap_or_default();
            self.set_banner(BannerKind::Error, why, Some(BannerAction::OpenSettings));
            return;
        };
        // The local model starts through the runtime, whose switch counts here too (B9).
        if self.backend.provider.local_server() == LocalServer::Foundry
            && let Some(hint) = modules::off_hint(&self.config, "llm")
        {
            info!("Frage: das Sprachmodell ist in der Laufzeit ausgeschaltet");
            self.field.set_text(&q);
            self.show_banner(Banner::off(hint));
            return;
        }
        if self.attachment.as_ref().is_some_and(|a| a.pending) {
            // Sent as soon as the OCR or encoding is done.
            self.field.set_text(&q);
            self.pending_submit = Some(q);
            self.asked_by_voice = by_voice;
            return;
        }
        if self.stream.is_some() {
            self.finish_stream(MessageStatus::Cancelled);
        }
        self.read.stop("neue Frage");

        let mut attachment = self.attachment.take();
        let mut use_image = attachment.as_ref().is_some_and(|a| a.image.is_some());
        let route = self.image_route();
        if use_image && let ImageRoute::Unavailable(why) = &route {
            let has_text = attachment
                .as_ref()
                .and_then(|a| a.text.as_deref())
                .is_some_and(|t| !t.trim().is_empty());
            if !has_text {
                self.attachment = attachment;
                self.field.set_text(&q);
                self.set_banner(BannerKind::Error, why.clone(), None);
                return;
            }
            use_image = false;
            self.set_banner(
                BannerKind::Info,
                tr!(
                    "{why} Es wird nur der Text gesendet.",
                    "{why} Only the text is sent.",
                    why = why
                ),
                None,
            );
        } else {
            self.banner = None;
        }
        if let Some(a) = attachment.as_mut()
            && !use_image
        {
            a.image = None;
        }
        let model = match (&route, use_image || self.has_image) {
            (ImageRoute::Model(m), true) => m.clone(),
            _ => self.backend.provider.chat_model().to_string(),
        };
        let msg = chat::user_message(
            &q,
            attachment
                .as_ref()
                .map(|a| Context {
                    label: a.kind.context_label(),
                    text: a.text.as_deref(),
                    image: a.image.as_ref(),
                })
                .as_ref(),
        );
        self.has_image |= use_image;
        self.messages.push(msg);
        self.turns.push(Turn {
            question: q.clone(),
            answer: String::new(),
            caption: Vec::new(),
        });
        self.rebuild_answer_view();
        self.question_layout = None;
        self.field.clear();
        self.field.set_placeholder(PLACEHOLDER_FOLLOW_UP.get());
        self.focus_field(cx);

        let mut request = chat::request(&self.config.assistant, &model, &self.messages);
        let lang = chat::question_lang(&q);
        // Small models drift into the system prompt's language; the question's
        // language for this answer, without changing the stored conversation.
        if let Some(hint) = emberwick_net::web::prompt::language_hint(lang.code()) {
            emberwick_net::append_system(&mut request.messages, &hint);
        }
        let mut options = SessionOptions {
            prepare: self.backend.prepare(&model),
            ..SessionOptions::default()
        };
        let web = &self.config.assistant.web;
        if web.enabled {
            let screen = attachment.as_ref().and_then(|a| a.text.as_deref()).unwrap_or("");
            let tools = chat::web_tools(web, lang, self.backend.is_local(), &[&q, screen]);
            options.tools = Some(std::sync::Arc::new(tools));
            options.mode = Some(chat::tool_mode(&self.backend.provider, self.image_support.as_ref()));
            if self.backend.is_local() {
                // Each round re-reads everything: on a small local model one
                // search and the answer already take half a minute.
                options.max_rounds = Some(2);
            }
        }
        let session = ChatSession::start_with(&client, request, options, Some(self.wake.boxed()));
        let sent_ms = now_ms();
        info!(
            "Anfrage gesendet nach {sent_ms:.0} ms: Runde {}, {} Nachrichten, Bild {}, Kontext {} Zeichen",
            self.turns.len(),
            self.messages.len(),
            use_image,
            attachment
                .as_ref()
                .and_then(|a| a.text.as_deref())
                .map_or(0, |t| t.chars().count())
        );
        let read = match self.read_mode() {
            ReadMode::Off => false,
            ReadMode::Voice => by_voice,
            ReadMode::Always => true,
        };
        if read {
            // Starts before the first token, so the voice is loaded by then.
            let req = read_aloud::request(&self.config, &q);
            let runtime = read_aloud::via_runtime(&self.config);
            if let Err(e) = self.read.start("", true, req, runtime) {
                self.set_banner(BannerKind::Info, e, None);
            }
        }
        self.stream = Some(Stream {
            session,
            model: model.clone(),
            service: client.service().to_string(),
            reported_model: None,
            provider: None,
            answer: String::new(),
            reasoning: String::new(),
            thinking: false,
            sent_ms,
            first_token_ms: None,
            usage: None,
            error: None,
            last_progress: now_s(),
            status: None,
            sources: Vec::new(),
            tool_turns: Vec::new(),
        });
        if let Some(h) = &self.history {
            h.send(Op::Turn {
                question: q,
                model,
                attachments: attachment
                    .map(|a| history_attachments(a, self.config.history.store_screenshots))
                    .unwrap_or_default(),
            });
        }
    }

    /// Previous turns (question as quote, answer, rule) and, from the second
    /// turn on, the current question; the new answer streams in after it.
    pub fn rebuild_answer_view(&mut self) {
        let n = self.turns.len();
        let mut md = String::new();
        if n >= 2 {
            for t in &self.turns[..n - 1] {
                md.push_str(&format!("> {}\n\n", escape_md(&t.question)));
                if !t.answer.trim().is_empty() {
                    md.push_str(&close_fences(&t.answer));
                    md.push_str("\n\n");
                }
                if !t.caption.is_empty() {
                    md.push_str(&MarkdownView::caption_markdown(&t.caption));
                    md.push_str("\n\n");
                }
                md.push_str("---\n\n");
            }
            md.push_str(&format!("> {}\n\n", escape_md(&self.turns[n - 1].question)));
        }
        self.scroll.content.clear();
        if !md.is_empty() {
            self.scroll.content.push(&md);
        }
        self.scroll.scroll_to_end();
    }

    fn poll_stream(&mut self) {
        let Some(s) = self.stream.as_mut() else {
            return;
        };
        let mut done = None;
        let mut confirm = None;
        while let Some(ev) = s.session.try_recv() {
            match ev {
                ChatEvent::Started { model, provider } => {
                    info!(
                        "Antwort startet: Modell {}, Anbieter {}",
                        model.as_deref().unwrap_or("?"),
                        provider.as_deref().unwrap_or("?")
                    );
                    s.reported_model = s.reported_model.take().or(model);
                    s.provider = s.provider.take().or(provider);
                }
                ChatEvent::Reasoning(r) => {
                    s.reasoning.push_str(&r);
                    s.thinking = true;
                }
                ChatEvent::Status(text) => {
                    info!("Status: {text}");
                    s.status = Some(text);
                }
                ChatEvent::Source(src) => {
                    if !s.sources.iter().any(|x| x.url == src.url) {
                        s.sources.push(src);
                    } else if src.read
                        && let Some(x) = s.sources.iter_mut().find(|x| x.url == src.url)
                    {
                        x.read = true;
                    }
                }
                ChatEvent::Confirm { id, url } => {
                    info!("Modell will eine nicht freigegebene Adresse öffnen");
                    s.status = Some(
                        tr!("Wartet auf deine Entscheidung …", "Waiting for your decision…")
                            .to_string(),
                    );
                    confirm = Some((id, url));
                }
                ChatEvent::ToolTurn(turn) => s.tool_turns.extend(turn),
                ChatEvent::Content(c) => {
                    s.status = None;
                    if s.first_token_ms.is_none() {
                        let ms = now_ms();
                        s.first_token_ms = Some(ms);
                        info!("Erstes Token nach {:.0} ms", ms - s.sent_ms);
                    }
                    s.answer.push_str(&c);
                    s.thinking = false;
                    self.scroll.content.push(&c);
                    self.read.append(&c);
                }
                ChatEvent::Usage(u) => s.usage = Some(u),
                ChatEvent::Error(e) => {
                    warn!("Antwort-Fehler: {e}");
                    if s.error.is_none() {
                        s.error = Some((e.to_string(), chat::is_key_problem(&e)));
                    }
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
        if let Some((id, url)) = confirm {
            self.ask_confirm(id, &url);
        }
        if let Some(status) = done {
            self.finish_stream(status);
            return;
        }
        let now = now_s();
        if let Some(s) = self.stream.as_mut()
            && now - s.last_progress > 0.5
            && !s.answer.is_empty()
        {
            s.last_progress = now;
            if let Some(h) = &self.history {
                h.send(Op::Progress {
                    content: s.answer.clone(),
                });
            }
        }
    }

    fn finish_stream(&mut self, status: MessageStatus) {
        let Some(mut s) = self.stream.take() else {
            return;
        };
        if status == MessageStatus::Done && s.error.is_none() {
            self.read.finish();
        } else {
            self.read.stop("Antwort abgebrochen");
        }
        // Dropping the session cancels it if it is still running.
        drop(s.session);
        if self.confirming() {
            self.banner = None;
        }
        if status == MessageStatus::Done
            && let Some(list) = sources_block(&s.answer, &s.sources)
        {
            self.scroll.content.push(&list);
            s.answer.push_str(&list);
        }
        let cfg = &self.config.assistant;
        let meta = chat::answer_meta(
            &self.backend.provider,
            &s.service,
            s.provider.clone(),
            &s.model,
            self.image_support.as_ref(),
        );
        let usage = s
            .usage
            .as_ref()
            .map(|u| chat::priced(history::usage(u), meta.tariff.as_ref()));
        let model = s.reported_model.clone().unwrap_or_else(|| s.model.clone());
        let caption = if s.answer.trim().is_empty() {
            Vec::new()
        } else {
            emberwick_store::meta::describe(
                Some(&model),
                &usage.unwrap_or_default(),
                &meta,
                cfg.extended_metadata,
            )
        };
        if !caption.is_empty() {
            // Closes a fence the answer left open, so the caption is not code.
            let closed = close_fences(&s.answer);
            self.scroll.content.push(&closed[s.answer.len()..]);
            self.scroll
                .content
                .push(&format!("\n\n{}", MarkdownView::caption_markdown(&caption)));
        }
        self.scroll.content.finish();
        if let Some(t) = self.turns.last_mut() {
            t.answer = s.answer.clone();
            t.caption = caption;
        }
        if s.answer.trim().is_empty() {
            // A question without answer would make the next request start
            // with two user turns in a row.
            if matches!(self.messages.last(), Some(m) if m.role == emberwick_net::Role::User) {
                self.messages.pop();
            }
        } else {
            // The searches belong before the answer they led to; follow-up
            // questions can build on them.
            self.messages.extend(s.tool_turns.iter().cloned());
            self.messages.push(Message::assistant(s.answer.clone()));
        }
        match &s.error {
            Some((msg, key)) => self.set_banner(
                BannerKind::Error,
                msg.clone(),
                key.then_some(BannerAction::OpenSettings),
            ),
            None if s.answer.trim().is_empty() && status == MessageStatus::Done => self.set_banner(
                BannerKind::Error,
                tr!(
                    "Das Modell hat keine Antwort geschickt.",
                    "The model didn't send an answer."
                ),
                None,
            ),
            None => {}
        }
        let status = if s.error.is_some() && status == MessageStatus::Done {
            MessageStatus::Error
        } else {
            status
        };
        info!(
            "Antwort {:?}: {} Zeichen, {} Zeichen Denken, Modell {}, {:.0} ms nach dem Senden, Speicher {}",
            status,
            s.answer.chars().count(),
            s.reasoning.chars().count(),
            s.model,
            now_ms() - s.sent_ms,
            crate::process::memory()
                .map(|m| m.to_string())
                .unwrap_or_default()
        );
        if let Some(h) = &self.history {
            h.send(Op::Finish {
                content: s.answer,
                reasoning: Some(s.reasoning),
                usage,
                model: s.reported_model,
                meta,
                status,
            });
        }
    }

    /// Asks whether the model may open an address nobody gave it.
    pub fn ask_confirm(&mut self, id: u64, url: &str) {
        self.set_banner(
            BannerKind::Info,
            tr!(
                "Das Modell möchte eine Adresse öffnen, die weder in den Suchergebnissen noch in deiner Frage vorkommt: {url}",
                "The model wants to open an address that is neither in the search results nor in your question: {url}",
                url = url
            ),
            Some(BannerAction::AllowUrl(id)),
        );
    }

    /// The user's yes or no to opening an address nobody gave the model.
    fn answer_confirm(&mut self, id: u64, allow: bool) {
        info!("Adresse {}", if allow { "erlaubt" } else { "abgelehnt" });
        self.banner = None;
        if let Some(s) = self.stream.as_mut() {
            s.session.confirm(id, allow);
            s.status = None;
        }
    }

    fn has_answer(&self) -> bool {
        match &self.stream {
            Some(s) => !s.answer.trim().is_empty(),
            None => self
                .turns
                .last()
                .is_some_and(|t| !t.answer.trim().is_empty()),
        }
    }

    fn current_answer(&self) -> String {
        match &self.stream {
            Some(s) => s.answer.clone(),
            None => self
                .turns
                .last()
                .map(|t| t.answer.clone())
                .unwrap_or_default(),
        }
    }

    /// The runtime manager at the page of `module`; says so if it can't.
    fn open_runtime(&mut self, module: &str) {
        if let Err(e) = crate::manager::open(module) {
            self.set_banner(
                BannerKind::Error,
                tr!(
                    "{runtime} lässt sich nicht öffnen: {e}",
                    "Can't open {runtime}: {e}",
                    runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME,
                    e = e
                ),
                None,
            );
        }
    }

    /// The app on the assistant's tab; an app that is open already switches to it.
    fn open_settings(&mut self) {
        let exe = emberwick_core::paths::client_exe();
        let started = std::process::Command::new(&exe)
            .args([emberwick_core::app::ARG_PAGE, SETTINGS_PAGE])
            .spawn();
        match started {
            Ok(_) => info!("App auf der Seite {SETTINGS_PAGE} geöffnet"),
            Err(e) => {
                warn!("App nicht startbar: {e}");
                self.set_banner(
                    BannerKind::Error,
                    tr!(
                        "Die App mit den Einstellungen konnte nicht geöffnet werden.",
                        "Couldn't open the settings app."
                    ),
                    None,
                );
            }
        }
    }

    // ---------------------------------------------------------- commands

    fn on_command(&mut self, cmd: Command, cx: &mut Cx) {
        // The first command says how the worker was started; the voice was
        // already set up from `--via`, so it only fixes up the mode.
        let first = !std::mem::replace(&mut self.seen_first_command, true);
        info!("Befehl {cmd:?} (erster: {first})");
        match cmd {
            Command::OpenAssist => {
                if !first {
                    self.activate();
                }
            }
            Command::CopilotTap => {
                if first {
                } else if let Some(v) = self.voice.as_mut() {
                    v.stop();
                } else {
                    self.close(cx, "Copilot-Taste");
                }
            }
            Command::CopilotHoldStart => {
                let ptt = self
                    .voice
                    .as_ref()
                    .is_some_and(|v| v.mode == Mode::PushToTalk);
                if !(first && ptt) {
                    self.take_over_dictation();
                    self.start_voice(Mode::PushToTalk);
                }
                if !first {
                    self.activate();
                }
            }
            Command::CopilotHoldStop => {
                if let Some(v) = self.voice.as_mut()
                    && v.mode == Mode::PushToTalk
                    && v.release()
                {
                    info!("Kurz gehalten, nichts gesagt: höre weiter zu bis zur Pause");
                }
            }
            Command::AskAbout => {
                self.load_handoff();
                if !first {
                    self.activate();
                }
            }
            Command::Quit => self.close(cx, "Befehl"),
            Command::ConfigChanged => {
                let loaded = Config::load();
                for p in &loaded.problems {
                    warn!("Einstellungen: {p}");
                }
                self.config = loaded.config;
                info!("Einstellungen neu geladen");
            }
            Command::OpenCircle
            | Command::OpenLauncher
            | Command::QueryLauncherHotkey
            | Command::ShowApp
            | Command::WorkerReady(_)
            | Command::WorkerLeaving(_) => {}
        }
    }

    /// A question from the launcher: asked at once, as if typed and sent.
    fn on_question(&mut self, text: String, cx: &mut Cx) {
        let first = !std::mem::replace(&mut self.seen_first_command, true);
        info!("Frage aus dem Launcher (erste Übergabe: {first})");
        if !first {
            self.activate();
        }
        self.submit(text, cx);
    }

    fn autopilot(&mut self, cx: &mut Cx) {
        let t = self.t;
        if let Some(choice) = self.opts.auto_screen
            && !self.auto.screen_done
            && t >= 0.15
        {
            self.auto.screen_done = true;
            self.open_choice(cx);
            self.choose_screen(choice, cx);
        }
        if let Some(q) = self.opts.auto_ask.clone()
            && !self.auto.ask_done
            && t >= 0.4
        {
            self.auto.ask_done = true;
            self.submit(q, cx);
        }
        let answered = self.stream.is_none() && self.pending_submit.is_none();
        if let Some(q) = self.opts.auto_followup.clone()
            && !self.auto.followup_done
            && answered
            && self.turns.len() == 1
        {
            self.auto.followup_done = true;
            self.submit(q, cx);
        }
        let answered = self.stream.is_none() && self.pending_submit.is_none();
        let all_asked = self.opts.auto_followup.is_none() || self.auto.followup_done;
        if self.opts.auto_close
            && self.auto.close_at.is_none()
            && answered
            && all_asked
            && self.voice.is_none()
            && !self.read.is_reading()
            && !self.turns.is_empty()
        {
            self.auto.close_at = Some(t + 0.6);
        }
        if self.auto.close_at.is_some_and(|at| t >= at) {
            self.close(cx, "--auto-close");
        }
    }

    // ------------------------------------------------------------ widgets

    fn widgets(&mut self) -> (&mut Router, Vec<&mut dyn Widget>) {
        let Pill {
            router,
            field,
            screen_btn,
            mic_btn,
            send_btn,
            as_text,
            as_image,
            choice_cancel,
            chip_remove,
            banner_btn,
            banner_deny,
            scroll,
            copy_btn,
            read_btn,
            close_btn,
            choosing,
            attachment,
            banner,
            turns,
            ..
        } = self;
        let mut v: Vec<&mut dyn Widget> = vec![field, screen_btn, mic_btn, send_btn];
        if *choosing {
            v.push(as_text);
            v.push(as_image);
            v.push(choice_cancel);
        }
        if attachment.is_some() {
            v.push(chip_remove);
        }
        if banner.as_ref().is_some_and(|b| b.action.is_some()) {
            v.push(banner_btn);
        }
        if banner
            .as_ref()
            .is_some_and(|b| matches!(b.action, Some(BannerAction::AllowUrl(_))))
        {
            v.push(banner_deny);
        }
        if !turns.is_empty() {
            v.push(scroll);
            v.push(read_btn);
            v.push(copy_btn);
            v.push(close_btn);
        }
        (router, v)
    }

    fn handle_actions(&mut self, cx: &mut Cx) {
        let actions = std::mem::take(&mut cx.out.actions);
        for a in actions {
            match a {
                Action::Submitted(id, text) if id == self.field.id() => self.submit(text, cx),
                Action::Clicked(id) if id == self.send_btn.id() => {
                    if self.stream.is_some() {
                        info!("Antwort vom Nutzer gestoppt");
                        self.finish_stream(MessageStatus::Cancelled);
                    } else {
                        self.take_over_dictation();
                        let text = self.field.text();
                        self.submit(text, cx);
                    }
                }
                Action::Clicked(id) if id == self.mic_btn.id() => match self.voice.as_mut() {
                    Some(v) => v.stop(),
                    None => self.start_voice(Mode::Continuous),
                },
                Action::Clicked(id) if id == self.screen_btn.id() => {
                    if self.choosing {
                        self.choosing = false;
                        self.focus_field(cx);
                    } else {
                        self.open_choice(cx);
                    }
                }
                Action::Clicked(id) if id == self.as_text.id() => {
                    self.choose_screen(ScreenChoice::Text, cx)
                }
                Action::Clicked(id) if id == self.as_image.id() => {
                    self.choose_screen(ScreenChoice::Image, cx)
                }
                Action::Clicked(id) if id == self.choice_cancel.id() => {
                    self.choosing = false;
                    self.focus_field(cx);
                }
                Action::Clicked(id) if id == self.chip_remove.id() => {
                    self.attachment = None;
                    self.pending_submit = None;
                    self.focus_field(cx);
                }
                Action::Clicked(id) if id == self.banner_btn.id() => {
                    match self.banner.as_ref().and_then(|b| b.action) {
                        Some(BannerAction::OpenMicSettings) => open_mic_settings(),
                        Some(BannerAction::AllowUrl(n)) => self.answer_confirm(n, true),
                        Some(BannerAction::OpenRuntime(module)) => self.open_runtime(module),
                        _ => self.open_settings(),
                    }
                }
                Action::Clicked(id) if id == self.banner_deny.id() => {
                    if let Some(BannerAction::AllowUrl(n)) =
                        self.banner.as_ref().and_then(|b| b.action)
                    {
                        self.answer_confirm(n, false);
                    }
                }
                Action::Clicked(id) if id == self.close_btn.id() => self.close(cx, "X"),
                Action::Clicked(id) if id == self.read_btn.id() => self.toggle_reading(),
                Action::Clicked(id) if id == self.copy_btn.id() => {
                    let plain = emberwick_markdown::to_plain_text(&emberwick_markdown::parse(
                        &self.current_answer(),
                    ));
                    if clipboard::set_text(plain.trim()).is_ok() {
                        self.copy_btn.set_glyph(Some(icon::CHECK));
                        self.copied_at = Some(cx.now);
                        cx.wake_at(cx.now + 1.5);
                    }
                }
                _ => {}
            }
        }
    }

    // ------------------------------------------------------------- layout

    fn bottom_rows(&self) -> (f32, f32, f32) {
        let chip = if self.attachment.is_some() {
            CHIP_H
        } else {
            0.0
        };
        let choice = if self.choosing {
            CHOICE_H
                + match (&self.image_reason, &self.reason_layout) {
                    (Some(_), Some((_, _, h))) => h + 6.0,
                    _ => 0.0,
                }
        } else {
            0.0
        };
        let banner = self
            .banner
            .as_ref()
            .and_then(|b| b.layout.as_ref())
            .map_or(0.0, |(_, _, h)| (h + 24.0).max(48.0));
        (chip, choice, banner)
    }

    fn layout(&mut self) {
        let (w, h) = (self.w, self.h);
        let (chip_h, choice_h, banner_h) = self.bottom_rows();
        let mut y = h - INPUT_H;
        let input = rect(0.0, y, w, h);
        let mut take = |hh: f32| {
            (hh > 0.0).then(|| {
                y -= hh;
                rect(0.0, y, w, y + hh)
            })
        };
        let chip = take(chip_h);
        let choice = take(choice_h);
        let banner = take(banner_h);
        let conv = !self.turns.is_empty();
        let header = conv.then(|| rect(0.0, 0.0, w, HEADER_H));
        let answer = conv.then(|| rect(0.0, HEADER_H, w, (y - 1.0).max(HEADER_H)));
        self.rows = Rows {
            header,
            answer,
            banner,
            choice,
            chip,
        };

        let cy = input.top + INPUT_H / 2.0;
        let b = BUTTON;
        let right = w - 12.0;
        self.send_btn.set_rect(xywh(right - b, cy - b / 2.0, b, b));
        self.mic_btn
            .set_rect(xywh(right - 2.0 * b - 6.0, cy - b / 2.0, b, b));
        self.screen_btn
            .set_rect(xywh(right - 3.0 * b - 8.0, cy - b / 2.0, b, b));
        self.field
            .set_rect(rect(48.0, cy - 16.0, right - 3.0 * b - 16.0, cy + 16.0));
        if let Some(hd) = header {
            let by = (HEADER_H - b) / 2.0 + 2.0;
            self.close_btn
                .set_rect(xywh(w - 8.0 - b, hd.top + by, b, b));
            self.copy_btn
                .set_rect(xywh(w - 8.0 - 2.0 * b - 2.0, hd.top + by, b, b));
            self.read_btn
                .set_rect(xywh(w - 8.0 - 3.0 * b - 4.0, hd.top + by, b, b));
        }
        if let Some(a) = answer {
            self.scroll.set_rect(a);
        }
        if let Some(c) = chip {
            let card = rect(12.0, c.top + 6.0, w - 12.0, c.bottom - 6.0);
            let bb = 28.0;
            self.chip_remove.set_rect(xywh(
                card.right - 8.0 - bb,
                (card.top + card.bottom - bb) / 2.0,
                bb,
                bb,
            ));
        }
        if let Some(c) = choice {
            let cy = c.top + CHOICE_H / 2.0;
            let mut x = w - 12.0;
            self.choice_cancel.set_rect(xywh(x - b, cy - b / 2.0, b, b));
            x -= b + 8.0;
            let wi = self.as_image.bounds().width().max(80.0);
            self.as_image.set_rect(xywh(x - wi, cy - b / 2.0, wi, b));
            x -= wi + 8.0;
            let wt = self.as_text.bounds().width().max(80.0);
            self.as_text.set_rect(xywh(x - wt, cy - b / 2.0, wt, b));
        }
        if let Some(bn) = banner {
            let bw = self.banner_btn.bounds().width().max(if self.confirming() { 80.0 } else { 120.0 });
            let by = (bn.top + bn.bottom - b) / 2.0;
            self.banner_btn.set_rect(xywh(w - 20.0 - bw, by, bw, b));
            let dw = self.banner_deny.bounds().width().max(80.0);
            self.banner_deny
                .set_rect(xywh(w - 20.0 - bw - 8.0 - dw, by, dw, b));
        }
    }

    /// Text layouts whose size the layout depends on.
    fn measure_rows(&mut self, cx: &mut Cx) {
        for (btn, min) in [(&mut self.as_text, 80.0), (&mut self.as_image, 80.0)] {
            if let Ok((bw, _)) = btn.preferred_size(cx.gfx, cx.fonts) {
                let r = btn.bounds();
                btn.set_rect(xywh(r.left, r.top, bw.max(min), BUTTON));
            }
        }
        for btn in [&mut self.banner_btn, &mut self.banner_deny] {
            if let Ok((bw, _)) = btn.preferred_size(cx.gfx, cx.fonts) {
                let r = btn.bounds();
                btn.set_rect(xywh(r.left, r.top, bw, BUTTON));
            }
        }
        let mut button_w = self.banner_btn.bounds().width() + 12.0;
        if self.confirming() {
            button_w += self.banner_deny.bounds().width().max(80.0) + 8.0;
        }
        let w = self.w;
        if let Some(b) = self.banner.as_mut() {
            let text_w = w - 24.0 - 44.0 - if b.action.is_some() { button_w } else { 8.0 } - 16.0;
            let stale = b
                .layout
                .as_ref()
                .is_none_or(|(_, lw, _)| (*lw - text_w).abs() > 0.5);
            if stale && let Ok((l, h)) = wrapped(cx.gfx, &cx.fonts.body, &b.text, text_w) {
                b.layout = Some((l, text_w, h));
            }
        }
        self.image_reason = match self.image_route() {
            ImageRoute::Unavailable(why) => Some(why),
            ImageRoute::Model(_) => None,
        };
        self.as_image.set_enabled(self.image_reason.is_none());
        match &self.image_reason {
            Some(why) if self.reason_layout.as_ref().is_none_or(|(t, ..)| t != why) => {
                self.reason_layout = wrapped(cx.gfx, &cx.fonts.caption, why, w - 46.0 - 20.0)
                    .ok()
                    .map(|(l, h)| (why.clone(), l, h));
            }
            None => self.reason_layout = None,
            _ => {}
        }
    }

    // ------------------------------------------------------------ drawing

    /// The brand flame in the input row; it flickers while an answer is in flight.
    fn draw_flame(&mut self, dc: &DrawCx) -> Result<()> {
        if self.flame.is_none() {
            self.flame = Some(emberwick_ui::brand::Flame::new(dc.gfx)?);
        }
        if let Some(f) = &self.flame {
            let c = v2(28.0, self.h - INPUT_H / 2.0);
            // Without animation effects the flame stays still, like every other motion.
            let busy = if emberwick_ui::anim::animations_enabled() {
                self.busy.value
            } else {
                0.0
            };
            f.draw(dc.gfx, c, 9.0, 1.0, busy, self.t as f32);
        }
        Ok(())
    }

    /// Gradient edge while something is in flight.
    fn draw_ring(&mut self, dc: &DrawCx) -> Result<()> {
        let v = self.busy.value;
        if v < 0.01 {
            return Ok(());
        }
        let gfx = dc.gfx;
        if self.ring.is_none() {
            self.ring = Some(gfx.cycle_brush(&dc.theme.glow)?);
        }
        let Some(brush) = self.ring.as_ref() else {
            return Ok(());
        };
        let (w, h) = (self.w, self.h);
        let phase = (self.t as f32 * 160.0) % (w * 1.5);
        // SAFETY: drawing between BeginDraw/EndDraw of the host.
        unsafe {
            brush.SetStartPoint(v2(-phase, 0.0));
            brush.SetEndPoint(v2(-phase + w * 1.5, h * 0.35));
            brush.SetOpacity(v * if dc.theme.is_dark() { 0.9 } else { 0.8 });
            let r = rect(0.75, 0.75, w - 0.75, h - 0.75);
            gfx.dc
                .DrawRoundedRectangle(&rrect(r, 7.25), brush, 1.5, None);
        }
        Ok(())
    }

    /// A halo behind the mic button that breathes with the input level.
    fn draw_mic_halo(&self, dc: &DrawCx) {
        if !self.listening() {
            return;
        }
        let c = self.mic_btn.bounds();
        let (x, y) = ((c.left + c.right) / 2.0, (c.top + c.bottom) / 2.0);
        let level = self.level.value;
        let accent = dc.theme.c.accent_fill;
        let warming = self.voice.as_ref().is_some_and(|v| !v.listening);
        let breathe = if warming {
            0.5 + 0.5 * (self.t as f32 * 4.0).sin()
        } else {
            0.0
        };
        let r = 16.0 + 3.0 + 9.0 * level + 2.0 * breathe;
        // SAFETY: drawing between BeginDraw/EndDraw of the host.
        unsafe {
            dc.gfx.dc.FillEllipse(
                &D2D1_ELLIPSE {
                    point: v2(x, y),
                    radiusX: r,
                    radiusY: r,
                },
                dc.gfx
                    .solid(with_alpha(accent, 0.16 + 0.22 * level + 0.08 * breathe)),
            );
        }
    }

    fn text(&self, dc: &DrawCx, l: &IDWriteTextLayout, x: f32, y: f32, c: Color) {
        // SAFETY: drawing between BeginDraw/EndDraw of the host.
        unsafe {
            dc.gfx
                .dc
                .DrawTextLayout(v2(x, y), l, dc.gfx.solid(c), D2D1_DRAW_TEXT_OPTIONS_NONE)
        };
    }

    fn draw_header(&mut self, dc: &DrawCx, hd: Rect) -> Result<()> {
        let (gfx, th) = (dc.gfx, dc.theme);
        let question = self
            .turns
            .last()
            .map(|t| t.question.clone())
            .unwrap_or_default();
        if self.question_layout.is_none() {
            let wide = text::wide(&question);
            let max_w = (self.read_btn.bounds().left - 8.0 - 16.0).max(40.0);
            // SAFETY: plain DirectWrite calls with valid arguments.
            unsafe {
                let l = gfx
                    .dwrite
                    .CreateTextLayout(&wide, &dc.fonts.body_strong, max_w, 40.0)?;
                let sign = gfx
                    .dwrite
                    .CreateEllipsisTrimmingSign(&dc.fonts.body_strong)?;
                let trim = DWRITE_TRIMMING {
                    granularity: DWRITE_TRIMMING_GRANULARITY_CHARACTER,
                    delimiter: 0,
                    delimiterCount: 0,
                };
                l.SetTrimming(&trim, &sign)?;
                self.question_layout = Some(l);
            }
        }
        if let Some(l) = &self.question_layout {
            self.text(
                dc,
                l,
                16.0,
                hd.top + (HEADER_H - 20.0) / 2.0 + 2.0,
                th.c.text_primary,
            );
        }
        self.read_btn.draw(dc)?;
        self.copy_btn.draw(dc)?;
        self.close_btn.draw(dc)?;
        if self.scroll.offset() > 0.5 {
            gfx.fill_rect(rect(0.0, hd.bottom - 1.0, self.w, hd.bottom), th.c.divider);
        }
        Ok(())
    }

    fn draw_thinking(&mut self, dc: &DrawCx, a: Rect) -> Result<()> {
        let waiting = match &self.stream {
            Some(s) => s.answer.is_empty(),
            None => self.demo_streaming && self.scroll.content.source().is_empty(),
        };
        if !waiting {
            return Ok(());
        }
        let status = match &self.stream {
            Some(s) => s.status.clone(),
            None => self.demo_status.clone(),
        };
        let label = if let Some(status) = status.as_deref() {
            status
        } else if self.stream.as_ref().is_some_and(|s| s.thinking) || self.demo_streaming {
            tr!("Denkt nach …", "Thinking…")
        } else {
            tr!("Einen Moment …", "One moment…")
        };
        let (l, _, _) = self.labels.get(dc.gfx, 1, &dc.fonts.body, label)?;
        let content = self.scroll.content_height();
        let y = if self.scroll.content.source().is_empty() {
            a.top + 4.0
        } else {
            (a.top + content - self.scroll.offset() - 14.0).min(a.bottom - 24.0)
        };
        let alpha = 0.55 + 0.45 * (self.t as f32 * 4.0).sin().abs();
        let c = dc.theme.c.text_secondary;
        self.text(dc, &l, 16.0, y, with_alpha(c, c.a * alpha));
        Ok(())
    }

    fn draw_banner(&mut self, dc: &DrawCx, r: Rect) -> Result<()> {
        let (gfx, th) = (dc.gfx, dc.theme);
        let Some(b) = self.banner.as_ref() else {
            return Ok(());
        };
        let dark = th.is_dark();
        let (fill, fg) = match b.kind {
            BannerKind::Error if dark => (rgba(0x442726, 1.0), rgba(0xFF99A4, 1.0)),
            BannerKind::Error => (rgba(0xFDE7E9, 1.0), rgba(0xC42B1C, 1.0)),
            BannerKind::Info => (th.c.card_fill, th.c.accent_text),
        };
        let card = rect(12.0, r.top + 4.0, self.w - 12.0, r.bottom - 4.0);
        gfx.fill_rrect(card, 6.0, fill);
        gfx.stroke_rrect(card, 6.0, th.c.card_stroke, 1.0);
        let glyph = if b.kind == BannerKind::Error {
            ICON_ERROR
        } else {
            ICON_INFO
        };
        let text_layout = b.layout.as_ref().map(|(l, _, h)| (l.clone(), *h));
        let has_action = b.action.is_some();
        let (il, _, ih) = self.labels.get(gfx, 3, &dc.fonts.icon, glyph)?;
        let cy = (card.top + card.bottom) / 2.0;
        self.text(dc, &il, card.left + 14.0, cy - ih / 2.0, fg);
        if let Some((l, h)) = text_layout {
            self.text(dc, &l, card.left + 44.0, cy - h / 2.0, th.c.text_primary);
        }
        if has_action {
            self.banner_btn.draw(dc)?;
        }
        if self.confirming() {
            self.banner_deny.draw(dc)?;
        }
        Ok(())
    }

    fn draw_choice(&mut self, dc: &DrawCx, r: Rect) -> Result<()> {
        let th = dc.theme;
        let cy = r.top + CHOICE_H / 2.0;
        let (il, _, ih) = self.labels.get(dc.gfx, 3, &dc.fonts.icon, icon::SCREEN)?;
        self.text(dc, &il, 20.0, cy - ih / 2.0, th.c.text_secondary);
        let (l, _, h) = self.labels.get(
            dc.gfx,
            1,
            &dc.fonts.body,
            tr!("Bildschirm mitschicken?", "Share your screen?"),
        )?;
        self.text(dc, &l, 46.0, cy - h / 2.0, th.c.text_primary);
        // The configured default is the accent button; "ask" has none.
        let default = self.config.assistant.screen_context;
        self.as_text.set_style(if default == ScreenContext::Text {
            ButtonStyle::Accent
        } else {
            ButtonStyle::Standard
        });
        self.as_image.set_style(
            if default == ScreenContext::Image && self.image_reason.is_none() {
                ButtonStyle::Accent
            } else {
                ButtonStyle::Standard
            },
        );
        self.as_text.draw(dc)?;
        self.as_image.draw(dc)?;
        self.choice_cancel.draw(dc)?;
        if let Some((_, l, _)) = &self.reason_layout {
            self.text(dc, l, 46.0, r.top + CHOICE_H - 6.0, th.c.text_secondary);
        }
        Ok(())
    }

    fn draw_chip(&mut self, dc: &DrawCx, r: Rect) -> Result<()> {
        let (gfx, th) = (dc.gfx, dc.theme);
        let card = rect(12.0, r.top + 6.0, self.w - 12.0, r.bottom - 6.0);
        gfx.fill_rrect(card, 6.0, th.c.card_fill);
        gfx.stroke_rrect(card, 6.0, th.c.card_stroke, 1.0);
        let Some(a) = self.attachment.as_mut() else {
            return Ok(());
        };
        let slot = xywh(card.left + 6.0, card.top + 6.0, 52.0, card.height() - 12.0);
        if a.bitmap.is_none()
            && let Some(t) = &a.thumb
        {
            a.bitmap = image::to_bitmap(gfx, t).ok();
        }
        gfx.fill_rrect(slot, 4.0, th.c.control_fill_secondary);
        if let (Some(bmp), Some(t)) = (&a.bitmap, &a.thumb) {
            // Cover: crop the thumbnail to the slot's aspect.
            let (tw, tth) = (t.width as f32, t.height as f32);
            let k = (slot.width() / tw).max(slot.height() / tth);
            let (sw, sh) = (slot.width() / k, slot.height() / tth.max(1.0) * tth / k);
            let src = D2D_RECT_F {
                left: (tw - sw) / 2.0,
                top: (tth - sh) / 2.0,
                right: (tw + sw) / 2.0,
                bottom: (tth + sh) / 2.0,
            };
            gfx.push_rounded_layer(slot, 4.0, 1.0)?;
            // SAFETY: drawing between BeginDraw/EndDraw of the host.
            unsafe {
                gfx.dc.DrawBitmap(
                    bmp,
                    Some(&slot),
                    1.0,
                    D2D1_INTERPOLATION_MODE_LINEAR,
                    Some(&src),
                    None,
                );
            }
            gfx.pop_layer();
        }
        let (kind, pending, error) = (a.kind, a.pending, a.error.is_some());
        let subtitle = a.subtitle();
        if kind == AttachKind::ScreenText || a.thumb.is_none() {
            let (il, iw, ih) = self.labels.get(gfx, 3, &dc.fonts.icon, ICON_TEXT)?;
            let badge = xywh(slot.right - 18.0, slot.bottom - 18.0, 16.0, 16.0);
            if self.attachment.as_ref().is_some_and(|a| a.thumb.is_some()) {
                gfx.fill_rrect(badge, 3.0, with_alpha(th.c.solid_base, 0.85));
                self.text(
                    dc,
                    &il,
                    badge.left + (16.0 - iw) / 2.0,
                    badge.top + (16.0 - ih) / 2.0,
                    th.c.text_primary,
                );
            } else {
                self.text(
                    dc,
                    &il,
                    slot.left + (slot.width() - iw) / 2.0,
                    slot.top + (slot.height() - ih) / 2.0,
                    th.c.text_secondary,
                );
            }
        }
        let x = slot.right + 12.0;
        let (tl, _, _) = self
            .labels
            .get(gfx, 2, &dc.fonts.body_strong, kind.title())?;
        self.text(dc, &tl, x, card.top + 5.0, th.c.text_primary);
        let (sl, _, _) = self.labels.get(gfx, 0, &dc.fonts.caption, &subtitle)?;
        let sub_c = if error {
            if th.is_dark() {
                rgba(0xFF99A4, 1.0)
            } else {
                rgba(0xC42B1C, 1.0)
            }
        } else {
            th.c.text_secondary
        };
        let alpha = if pending {
            0.55 + 0.45 * (self.t as f32 * 4.0).sin().abs()
        } else {
            1.0
        };
        self.text(
            dc,
            &sl,
            x,
            card.top + 25.0,
            with_alpha(sub_c, sub_c.a * alpha),
        );
        self.chip_remove.draw(dc)?;
        Ok(())
    }
}

impl Scene for Pill<'_> {
    fn input(&mut self, e: &Input, cx: &mut Cx) {
        if let Input::WindowFocus(f) = e {
            self.focused = *f;
            self.had_focus |= *f;
        }
        if self.voice.is_some() && self.field.is_focused() && is_typing(e) {
            self.take_over_dictation();
        }
        if self.read.is_reading() && is_typing(e) {
            self.read.stop("Tippen");
        }
        if let Input::KeyDown { key, mods, .. } = e
            && *key == b'U' as u16
            && mods.ctrl_only()
            && mods.shift
        {
            if self.has_conversation() {
                self.toggle_reading();
            }
            self.handle_actions(cx);
            return;
        }
        let consumed = {
            let (router, mut ws) = self.widgets();
            router.dispatch(e, &mut ws, cx)
        };
        if !consumed
            && let Input::KeyDown { key, .. } = e
            && *key == VK_ESCAPE.0
        {
            if self.choosing {
                self.choosing = false;
                self.focus_field(cx);
            } else if self.read.is_reading() {
                self.read.stop("Esc");
            } else {
                self.close(cx, "Esc");
            }
        }
        self.handle_actions(cx);
    }

    fn update(&mut self, cx: &mut Cx) {
        let t_cpu = now_s();
        if self.animating {
            let phase = if self.voice.is_some() {
                0
            } else if self.stream.is_some() {
                1
            } else {
                2
            };
            self.frame_ms[phase].push(cx.dt * 1000.0);
        }
        let t0 = *self.t0.get_or_insert(cx.now);
        self.t = cx.now - t0;
        if !self.started {
            self.started = true;
            self.focus_field(cx);
        }
        if !self.demo {
            if let Some(ipc) = self.ipc {
                for cmd in ipc.take_commands() {
                    self.on_command(cmd, cx);
                }
                for q in ipc.take_questions() {
                    self.on_question(q, cx);
                }
            }
            while self.sims.first().is_some_and(|(at, _)| *at <= self.t) {
                let (_, cmd) = self.sims.remove(0);
                self.on_command(cmd, cx);
            }
            if let Some(rx) = &self.images
                && let Ok(s) = rx.try_recv()
            {
                self.image_support = Some(s);
                self.images = None;
            }
            self.poll_voice(cx);
            self.poll_jobs(cx);
            self.poll_stream();
            self.poll_reading(cx);
            self.autopilot(cx);
            if !self.sims.is_empty() || self.opts.auto_close {
                // Scripted runs need frames while nothing else happens.
                cx.wake_at(cx.now + 0.05);
            }
        }
        self.handle_actions(cx);
        // A click next to the pill dismisses it, like a flyout. An answer still
        // streaming is finished without the window (see `shutdown`).
        if self.had_focus && !self.focused && !self.demo && !self.closing {
            self.finish_after_close = self.streaming();
            self.close(cx, "Fokus verloren");
        }

        // Controls follow the state.
        let listening = self.listening();
        let placeholder = if listening {
            PLACEHOLDER_LISTENING
        } else if self.turns.is_empty() {
            PLACEHOLDER
        } else {
            PLACEHOLDER_FOLLOW_UP
        }
        .get();
        self.field.set_placeholder(placeholder);
        self.mic_btn.set_style(if listening {
            ButtonStyle::Accent
        } else {
            ButtonStyle::Subtle
        });
        self.mic_btn
            .set_tooltip(if listening { TIP_MIC_STOP } else { TIP_MIC }.get());
        let streaming = self.stream.is_some();
        self.send_btn
            .set_glyph(Some(if streaming { icon::STOP } else { icon::SEND }));
        self.send_btn
            .set_tooltip(if streaming { TIP_STOP } else { TIP_SEND }.get());
        let reading = self.reading();
        self.read_btn.set_glyph(Some(if reading {
            ICON_STOP_READING
        } else {
            ICON_SPEAKER
        }));
        self.read_btn
            .set_tooltip(if reading { TIP_READ_STOP } else { TIP_READ }.get());
        self.read_btn
            .set_enabled(reading || streaming || self.has_answer());
        self.measure_rows(cx);

        // Size first, so the scroll view updates against its final rect.
        let (chip_h, choice_h, banner_h) = self.bottom_rows();
        let mut target = INPUT_H + chip_h + choice_h + banner_h;
        if self.has_conversation() {
            let waiting = self.stream.as_ref().is_some_and(|s| s.answer.is_empty())
                && !self.scroll.content.source().is_empty();
            let extra = if waiting { 28.0 } else { 0.0 };
            target +=
                HEADER_H + 1.0 + (self.scroll.content.measure(self.w, cx) + extra).max(MIN_ANSWER);
        }
        let target = target.clamp(INPUT_H, self.max_h);
        self.height.step(target, cx.dt, 20.0);
        if self.height.moving(target) {
            cx.animate();
        }
        let h = (self.height.value * cx.scale).round() / cx.scale;
        if (h - self.h).abs() > 0.01 {
            self.h = h;
            cx.request_size(self.w, h);
        }
        self.layout();
        if self.demo {
            self.replay_demo_input(cx);
        }

        for w in [
            &mut self.field as &mut dyn Widget,
            &mut self.screen_btn,
            &mut self.mic_btn,
            &mut self.send_btn,
            &mut self.copy_btn,
            &mut self.read_btn,
            &mut self.close_btn,
            &mut self.as_text,
            &mut self.as_image,
            &mut self.choice_cancel,
            &mut self.chip_remove,
            &mut self.banner_btn,
            &mut self.banner_deny,
        ] {
            w.update(cx);
        }
        if self.has_conversation() {
            self.scroll.update(cx);
        }
        if let Some(t) = self.copied_at
            && cx.now - t >= 1.5
        {
            self.copied_at = None;
            self.copy_btn.set_glyph(Some(icon::COPY));
            cx.redraw();
        }

        // Motion: level halo, busy ring, flame.
        let dt = cx.dt;
        let level_target = match (&self.voice, self.demo_listening) {
            (Some(v), _) => v.level(),
            (None, Some(l)) => l,
            _ => 0.0,
        };
        self.level.step(level_target, dt, 0.05, 0.2);
        let pending = self.attachment.as_ref().is_some_and(|a| a.pending);
        let busy = self.streaming() || pending;
        self.busy.step(if busy { 1.0 } else { 0.0 }, dt, 0.12, 0.15);
        let warming = self.voice.as_ref().is_some_and(|v| !v.listening);
        if busy || self.busy.value > 0.001 || self.level.moving(level_target) || warming {
            cx.animate();
        }
        {
            let (router, mut ws) = self.widgets();
            router.update_tooltip(&mut ws, cx);
        }
        self.animating = cx.out.animating;
        self.update_ms.push(((now_s() - t_cpu) * 1000.0) as f32);
    }

    fn draw(&mut self, dc: &mut DrawCx) -> Result<()> {
        let t_draw = now_s();
        let th: &Theme = dc.theme;
        let (w, h) = (self.w, self.h);
        let rows = self.rows;
        if let (Some(hd), Some(a)) = (rows.header, rows.answer)
            && h > INPUT_H + 8.0
        {
            self.draw_header(dc, hd)?;
            self.draw_thinking(dc, a)?;
            self.scroll.draw(dc)?;
            dc.gfx
                .fill_rect(rect(0.0, a.bottom, w, a.bottom + 1.0), th.c.divider);
        }
        if let Some(r) = rows.banner {
            self.draw_banner(dc, r)?;
        }
        if let Some(r) = rows.choice {
            self.draw_choice(dc, r)?;
        }
        if let Some(r) = rows.chip {
            self.draw_chip(dc, r)?;
        }
        self.draw_flame(dc)?;
        self.field.draw(dc)?;
        self.screen_btn.draw(dc)?;
        self.draw_mic_halo(dc);
        self.mic_btn.draw(dc)?;
        self.send_btn.draw(dc)?;
        self.draw_ring(dc)?;
        self.draw_ms.push(((now_s() - t_draw) * 1000.0) as f32);
        Ok(())
    }

    fn resized(&mut self, w: f32, h: f32, _cx: &mut Cx) {
        self.w = w;
        self.h = h;
        self.layout();
    }

    fn presence(&self, now: f64) -> Presence {
        let Some(t0) = self.t0 else {
            return Presence::VISIBLE;
        };
        let t = now - t0;
        if t >= 0.3 {
            return Presence::VISIBLE;
        }
        let e = FLUENT_DECELERATE.eval(progress(t, 0.0, 0.3));
        Presence {
            opacity: clamp01((t / 0.12) as f32),
            scale: lerp(0.96, 1.0, e),
            origin: v2(self.w / 2.0, self.h),
            offset_y: lerp(10.0, 0.0, e),
        }
    }

    fn close_requested(&mut self, cx: &mut Cx) {
        self.close(cx, "Fenster schließen");
    }

    fn focus_state(&self) -> (Option<WidgetId>, bool) {
        (self.router.focus, self.router.focus_visible)
    }
}

impl Pill<'_> {
    fn replay_demo_input(&mut self, cx: &mut Cx) {
        while self.demo_input.first().is_some_and(|(at, _)| *at <= self.t) {
            let e = match self.demo_input.remove(0).1 {
                DemoInput::Hover(c) => {
                    let b = match c {
                        Control::Mic => &self.mic_btn,
                        Control::Close => &self.close_btn,
                        Control::Read => &self.read_btn,
                        Control::AsText => &self.as_text,
                    };
                    Input::PointerMove {
                        pos: b.bounds().center(),
                        down: false,
                        mods: Default::default(),
                    }
                }
                DemoInput::Key(key) => Input::KeyDown {
                    key,
                    repeat: false,
                    mods: Default::default(),
                },
            };
            Scene::input(self, &e, cx);
        }
    }

    /// Ends what is still running and returns the history writer, so the
    /// caller can let it finish writing before the process exits.
    pub fn shutdown(&mut self) -> Option<Writer> {
        self.voice = None;
        super::wake::finish(self.turns.is_empty() && self.field.text().trim().is_empty());
        self.read.stop("Pille schließt");
        if self.stream.is_some() && self.finish_after_close {
            self.finish_headless();
        }
        if self.stream.is_some() {
            self.finish_stream(MessageStatus::Cancelled);
        }
        self.history.take()
    }

    /// The window is gone but an answer is still streaming: let it complete
    /// into the history. The daemon starts a new pill meanwhile if asked.
    fn finish_headless(&mut self) {
        if let Some(ipc) = self.ipc
            && let Err(e) = ipc.send_to_daemon(Command::WorkerLeaving(WorkerMode::Assist))
        {
            warn!("Abmeldung beim Hintergrundprozess fehlgeschlagen: {e}");
        }
        info!("Antwort läuft ohne Fenster weiter");
        let deadline = std::time::Instant::now() + HEADLESS_LIMIT;
        while self.stream.is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(std::time::Duration::from_millis(50));
            self.poll_stream();
        }
    }
}

/// Starts a dictation from the settings, taking the next test WAV if any
/// were given (and then never the microphone).
fn open_mic_settings() {
    use windows::Win32::UI::Shell::ShellExecuteW;
    use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
    use windows::core::{HSTRING, w};
    let uri = HSTRING::from("ms-settings:privacy-microphone");
    let ok = unsafe { ShellExecuteW(None, w!("open"), &uri, None, None, SW_SHOWNORMAL) };
    // ShellExecute reports success as a value above 32.
    if ok.0 as usize <= 32 {
        warn!("Mikrofon-Einstellungen ließen sich nicht öffnen");
    }
}

pub fn start_voice(
    config: &Config,
    mode: Mode,
    wavs: &mut VecDeque<PathBuf>,
    opts: &Options,
    wake: &Wake,
) -> std::result::Result<Voice, Banner> {
    // Turned off in the runtime means off for the dictation too (B9): no microphone,
    // no models, and the way to turn it on instead.
    if let Some(hint) = modules::off_hint(config, "stt") {
        info!("Diktat: Spracherkennung ist ausgeschaltet");
        return Err(Banner::off(hint));
    }
    let notice = |text: String| Banner::new(BannerKind::Info, text, None);
    let source = if opts.wav.is_empty() {
        Source::Microphone
    } else {
        let path = wavs.pop_front().ok_or_else(|| {
            notice(
                tr!(
                    "Keine weitere Testaudiodatei (--wav).",
                    "No more test audio files (--wav)."
                )
                .to_string(),
            )
        })?;
        Source::wav(&path, !opts.wav_fast).map_err(notice)?
    };
    Voice::start(&config.speech, mode, source, Some(wake.shared()))
        .map_err(|e| notice(voice::start_error_text(&e)))
}

/// A word-wrapped layout `width` wide and its height.
fn wrapped(
    gfx: &Gfx,
    fmt: &IDWriteTextFormat,
    s: &str,
    width: f32,
) -> Result<(IDWriteTextLayout, f32)> {
    let wide = text::wide(s);
    // SAFETY: plain DirectWrite calls with valid arguments.
    let l = unsafe {
        let l = gfx
            .dwrite
            .CreateTextLayout(&wide, fmt, width.max(80.0), 1000.0)?;
        l.SetWordWrapping(DWRITE_WORD_WRAPPING_WRAP)?;
        l
    };
    let h = text::metrics(&l).height;
    Ok((l, h))
}

fn history_attachments(a: Attachment, store_images: bool) -> Vec<HistAttachment> {
    let mut out = Vec::new();
    if let Some(t) = a.text.filter(|t| !t.trim().is_empty()) {
        out.push(HistAttachment {
            kind: AttachmentKind::OcrText,
            mime: "text/plain",
            bytes: t.into_bytes(),
        });
    }
    if store_images && let Some(img) = a.image {
        out.push(HistAttachment {
            kind: match a.kind {
                AttachKind::Selection => AttachmentKind::Crop,
                _ => AttachmentKind::Screenshot,
            },
            mime: img.mime,
            bytes: img.bytes,
        });
    }
    out
}

fn is_typing(e: &Input) -> bool {
    match e {
        Input::Char(_) | Input::ImeStart | Input::ImeComposition { .. } | Input::ImeCommit(_) => {
            true
        }
        Input::KeyDown { key, mods, .. } => {
            *key == VK_BACK.0
                || *key == VK_DELETE.0
                || *key == VK_RETURN.0
                || (mods.ctrl_only() && (*key == b'V' as u16 || *key == b'X' as u16))
        }
        _ => false,
    }
}

/// Backslash-escapes Markdown punctuation, so a question shows literally.
/// A list of sources under an answer that names none itself: the pages
/// read, else the first search results. `None` when the answer links already
/// or nothing was searched.
pub fn sources_block(answer: &str, sources: &[WebSource]) -> Option<String> {
    if sources.is_empty() || answer.trim().is_empty() || answer.contains("http") {
        return None;
    }
    let read: Vec<&WebSource> = sources.iter().filter(|s| s.read).collect();
    let list: Vec<&WebSource> = if read.is_empty() {
        sources.iter().take(3).collect()
    } else {
        read
    };
    let links: Vec<String> = list
        .iter()
        .map(|s| {
            let title = s.title.replace(['[', ']'], "");
            format!("[{}](<{}>)", title.trim(), s.url.replace('>', "%3E"))
        })
        .collect();
    Some(format!(
        "\n\n{} {}",
        tr!("**Quellen:**", "**Sources:**"),
        links.join(" · ")
    ))
}

pub fn escape_md(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if "\\`*_{}[]<>()#+-.!|~".contains(c) {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Closes a code fence a cancelled answer left open, so what follows it is
/// not swallowed by the code block.
pub fn close_fences(md: &str) -> String {
    let fences = md
        .lines()
        .filter(|l| l.trim_start().starts_with("```"))
        .count();
    if fences % 2 == 1 {
        format!("{md}\n```")
    } else {
        md.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn answers_without_links_get_their_sources() {
        let src = |t: &str, u: &str, read: bool| WebSource {
            title: t.into(),
            url: u.into(),
            read,
        };
        let hits = [
            src("Canberra", "https://de.wikipedia.org/wiki/Canberra", false),
            src("Australien", "https://de.wikipedia.org/wiki/Australien", true),
        ];
        let _de = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        assert_eq!(
            sources_block("Canberra hat 460 000 Einwohner.", &hits).as_deref(),
            Some("\n\n**Quellen:** [Australien](<https://de.wikipedia.org/wiki/Australien>)")
        );
        assert_eq!(
            sources_block("Siehe [Canberra](https://de.wikipedia.org/wiki/Canberra).", &hits),
            None
        );
        assert_eq!(sources_block("Ohne Suche.", &[]), None);
        let unread = [src("A [1]", "https://a.example/", false)];
        assert_eq!(
            sources_block("x", &unread).as_deref(),
            Some("\n\n**Quellen:** [A 1](<https://a.example/>)")
        );
    }

    #[test]
    fn questions_are_escaped_for_markdown() {
        assert_eq!(escape_md("Was ist *2*?"), "Was ist \\*2\\*?");
        assert_eq!(escape_md("# a [b](c)"), "\\# a \\[b\\]\\(c\\)");
    }

    #[test]
    fn open_fences_get_closed() {
        assert_eq!(close_fences("a\n```rust\nlet x"), "a\n```rust\nlet x\n```");
        assert_eq!(close_fences("```\nx\n```"), "```\nx\n```");
    }

    #[test]
    fn numbers_get_german_grouping() {
        assert_eq!(group(7), "7");
        assert_eq!(group(1234), "1.234");
        assert_eq!(group(1234567), "1.234.567");
    }

    #[test]
    fn typing_keys_take_over_dictation() {
        use emberwick_ui::widget::Mods;
        assert!(is_typing(&Input::Char('a')));
        let key = |k: u16, ctrl: bool| Input::KeyDown {
            key: k,
            repeat: false,
            mods: Mods {
                ctrl,
                ..Mods::default()
            },
        };
        assert!(is_typing(&key(VK_BACK.0, false)));
        assert!(is_typing(&key(b'V' as u16, true)));
        assert!(!is_typing(&key(b'C' as u16, true)));
        assert!(!is_typing(&key(0x25, false)));
    }

    #[test]
    fn history_keeps_images_only_when_allowed() {
        let mut a = Attachment::new(1, AttachKind::Selection);
        a.text = Some("Text".into());
        a.image = Some(EncodedImage {
            bytes: vec![1, 2, 3],
            mime: "image/jpeg",
            width: 1,
            height: 1,
            src_width: 1,
            src_height: 1,
        });
        let kinds = |v: Vec<HistAttachment>| v.into_iter().map(|h| h.kind).collect::<Vec<_>>();
        let mut b = Attachment::new(2, AttachKind::Selection);
        b.text = a.text.clone();
        b.image = a.image.clone();
        assert_eq!(
            kinds(history_attachments(a, false)),
            [AttachmentKind::OcrText]
        );
        assert_eq!(
            kinds(history_attachments(b, true)),
            [AttachmentKind::OcrText, AttachmentKind::Crop]
        );
    }

    #[test]
    fn dictation_follows_the_speech_recognition_switch() {
        use emberwick_core::i18n::{Lang, scoped};
        let mut config = Config::default();
        config.runtime.stt.enabled = false;
        // A test file, so a broken check could never open the microphone.
        let opts = Options {
            wav: vec![PathBuf::from("gibt-es-nicht.wav")],
            ..Options::default()
        };
        let mut wavs: VecDeque<PathBuf> = opts.wav.iter().cloned().collect();
        let _l = scoped(Lang::De);
        let Err(banner) = start_voice(&config, Mode::Continuous, &mut wavs, &opts, &Wake::default())
        else {
            panic!("dictation started with speech recognition off");
        };
        assert_eq!(banner.action, Some(BannerAction::OpenRuntime("stt")));
        assert_eq!(banner.kind, BannerKind::Info);
        assert!(banner.text.starts_with("Spracherkennung ist in"), "{}", banner.text);
        assert_eq!(wavs.len(), 1, "nothing was taken for a dictation");
        assert_eq!(BannerAction::OpenRuntime("stt").label(), "Öffnen");
        let _l = scoped(Lang::En);
        assert_eq!(BannerAction::OpenRuntime("ocr").label(), "Open");
    }
}
