//! Debug switches of the assist worker. They let the whole flow run without
//! the user's microphone, screen, API key or attention:
//!
//! ```text
//! --wav <file>             test audio instead of the microphone (repeatable: one per dictation)
//! --wav-fast               feed the audio as fast as the recogniser takes it
//! --no-mic                 do not dictate at start (the mic button still works)
//! --screen-image <file>    an image file instead of a screen capture
//! --mock-llm               a local fake of the configured AI service (no key, no network)
//! --mock-no-key            with --mock-llm: behave as if no API key is stored
//! --mock-error <http401|stream>   with --mock-llm: fail the request
//! --mock-text-only         with --mock-llm: the model takes no images
//! --snapshot <dir>         render the main states offscreen as PNGs and exit
//! --max-seconds <s>        close after s seconds (plus a hard watchdog)
//! --no-activate            show without taking focus
//! --sim <cmd>@<s>          pretend the daemon sent cmd (open, tap, hold-start,
//!                          hold-stop, ask-about, quit) after s seconds
//! --auto-ask <text>        type and send a question at start
//! --auto-screen <text|image>  press the screen button and choose (needs --screen-image)
//! --auto-followup <text>   send a follow-up once the first answer is complete
//! --auto-close             close once the last answer is complete (and read aloud)
//! --read-aloud <off|voice|always>  instead of the setting `assistant.read_aloud`
//! --tts-silent             read aloud into nothing (measurements; nothing is heard)
//! ```

use std::path::PathBuf;

use emberwick_core::config::ReadAloud;
use emberwick_core::ipc::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MockFailure {
    Unauthorized,
    Stream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScreenChoice {
    Text,
    Image,
}

#[derive(Debug, Default)]
pub struct Options {
    pub wav: Vec<PathBuf>,
    pub wav_fast: bool,
    pub no_mic: bool,
    pub screen_image: Option<PathBuf>,
    pub mock_llm: bool,
    pub mock_no_key: bool,
    pub mock_failure: Option<MockFailure>,
    pub mock_text_only: bool,
    pub snapshot_dir: Option<PathBuf>,
    pub max_seconds: Option<f64>,
    pub no_activate: bool,
    pub simulate: Vec<(f64, Command)>,
    pub auto_ask: Option<String>,
    pub auto_screen: Option<ScreenChoice>,
    pub auto_followup: Option<String>,
    pub auto_close: bool,
    pub read_aloud: Option<ReadAloud>,
    pub tts_silent: bool,
}

impl Options {
    pub fn from_args() -> (Self, Vec<String>) {
        Self::parse(std::env::args().skip(1))
    }

    /// Returns the options and the problems found (unknown values).
    /// Arguments that are not ours (`--assist`, `--via x`) are skipped.
    pub fn parse(args: impl IntoIterator<Item = String>) -> (Self, Vec<String>) {
        let mut o = Options::default();
        let mut problems = Vec::new();
        let mut it = args.into_iter();
        while let Some(arg) = it.next() {
            let mut value = |name: &str| {
                let v = it.next();
                if v.is_none() {
                    problems.push(format!("{name} ohne Wert"));
                }
                v
            };
            match arg.as_str() {
                "--wav" => o.wav.extend(value("--wav").map(PathBuf::from)),
                "--wav-fast" => o.wav_fast = true,
                "--no-mic" => o.no_mic = true,
                "--screen-image" => o.screen_image = value("--screen-image").map(PathBuf::from),
                "--mock-llm" => o.mock_llm = true,
                "--mock-no-key" => o.mock_no_key = true,
                "--mock-error" => {
                    o.mock_failure = match value("--mock-error").as_deref() {
                        Some("http401") => Some(MockFailure::Unauthorized),
                        Some("stream") => Some(MockFailure::Stream),
                        other => {
                            problems.push(format!("--mock-error {other:?} unbekannt"));
                            None
                        }
                    }
                }
                "--mock-text-only" => o.mock_text_only = true,
                "--snapshot" => o.snapshot_dir = value("--snapshot").map(PathBuf::from),
                "--max-seconds" => {
                    o.max_seconds = value("--max-seconds").and_then(|v| v.parse().ok())
                }
                "--no-activate" => o.no_activate = true,
                "--sim" => {
                    if let Some(v) = value("--sim") {
                        match parse_sim(&v) {
                            Some(s) => o.simulate.push(s),
                            None => problems.push(format!("--sim {v} unbekannt")),
                        }
                    }
                }
                "--auto-ask" => o.auto_ask = value("--auto-ask"),
                "--auto-screen" => {
                    o.auto_screen = match value("--auto-screen").as_deref() {
                        Some("text") => Some(ScreenChoice::Text),
                        Some("image") => Some(ScreenChoice::Image),
                        other => {
                            problems.push(format!("--auto-screen {other:?} unbekannt"));
                            None
                        }
                    }
                }
                "--auto-followup" => o.auto_followup = value("--auto-followup"),
                "--auto-close" => o.auto_close = true,
                "--read-aloud" => {
                    let v = value("--read-aloud");
                    o.read_aloud = ReadAloud::ALL
                        .iter()
                        .copied()
                        .find(|r| Some(r.as_str()) == v.as_deref());
                    if o.read_aloud.is_none() {
                        problems.push(format!("--read-aloud {v:?} unbekannt"));
                    }
                }
                "--tts-silent" => o.tts_silent = true,
                _ => {}
            }
        }
        // Never press the screen button for real on the user's screen.
        if o.auto_screen.is_some() && o.screen_image.is_none() {
            problems.push("--auto-screen ohne --screen-image ignoriert".into());
            o.auto_screen = None;
        }
        (o, problems)
    }
}

fn parse_sim(v: &str) -> Option<(f64, Command)> {
    let (name, at) = v.split_once('@')?;
    let cmd = match name {
        "open" => Command::OpenAssist,
        "tap" => Command::CopilotTap,
        "hold-start" => Command::CopilotHoldStart,
        "hold-stop" => Command::CopilotHoldStop,
        "ask-about" => Command::AskAbout,
        "quit" => Command::Quit,
        _ => return None,
    };
    Some((at.parse().ok()?, cmd))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(args: &[&str]) -> (Options, Vec<String>) {
        Options::parse(args.iter().map(|s| s.to_string()))
    }

    #[test]
    fn reads_debug_switches_and_skips_foreign_ones() {
        let (o, problems) = parse(&[
            "--assist",
            "--via",
            "hold",
            "--wav",
            "a.wav",
            "--wav",
            "b.wav",
            "--mock-llm",
            "--sim",
            "hold-stop@2.5",
            "--auto-followup",
            "Und morgen?",
            "--max-seconds",
            "4.5",
        ]);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(o.wav, [PathBuf::from("a.wav"), PathBuf::from("b.wav")]);
        assert!(o.mock_llm);
        assert_eq!(o.simulate, [(2.5, Command::CopilotHoldStop)]);
        assert_eq!(o.auto_followup.as_deref(), Some("Und morgen?"));
        assert_eq!(o.max_seconds, Some(4.5));
    }

    #[test]
    fn auto_screen_needs_an_image_file() {
        let (o, problems) = parse(&["--auto-screen", "image"]);
        assert_eq!(o.auto_screen, None);
        assert_eq!(problems.len(), 1);
        let (o, problems) = parse(&["--auto-screen", "text", "--screen-image", "x.png"]);
        assert_eq!(o.auto_screen, Some(ScreenChoice::Text));
        assert!(problems.is_empty());
    }

    #[test]
    fn bad_values_are_reported() {
        let (o, problems) = parse(&[
            "--sim",
            "explode@1",
            "--mock-error",
            "x",
            "--read-aloud",
            "loud",
        ]);
        assert!(o.simulate.is_empty());
        assert_eq!(o.mock_failure, None);
        assert_eq!(o.read_aloud, None);
        assert_eq!(problems.len(), 3);
    }

    #[test]
    fn read_aloud_can_be_forced_and_silenced() {
        let (o, problems) = parse(&["--read-aloud", "always", "--tts-silent"]);
        assert!(problems.is_empty(), "{problems:?}");
        assert_eq!(o.read_aloud, Some(ReadAloud::Always));
        assert!(o.tts_silent);
    }
}
