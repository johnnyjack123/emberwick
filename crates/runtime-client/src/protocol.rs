//! Wire format of the local AI runtime, shared by the runtime and its clients.
//!
//! JSON-RPC 2.0, one UTF-8 JSON object per line (`\n`), over the named pipe from
//! [`emberwick_core::paths::runtime_pipe`]. The full description for client authors is
//! `docs/runtime-api.md`.

/// Bumped only on incompatible changes. New methods, modules and fields keep it.
pub const PROTOCOL_VERSION: u32 = 1;

/// Longest accepted line in bytes. A 48 MB file still fits as base64.
pub const MAX_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// JSON-RPC error codes. The -32700…-32600 ones are the standard's; the -320xx ones
/// are ours and stable, so clients may match on them.
pub mod code {
    pub const PARSE_ERROR: i64 = -32700;
    pub const INVALID_REQUEST: i64 = -32600;
    pub const METHOD_NOT_FOUND: i64 = -32601;
    pub const INVALID_PARAMS: i64 = -32602;
    pub const INTERNAL_ERROR: i64 = -32603;
    /// The module's models are not installed; `data.missing` lists the packages.
    pub const MODEL_MISSING: i64 = -32001;
    /// The module cannot run on this installation (e.g. ONNX Runtime is missing).
    pub const SERVICE_UNAVAILABLE: i64 = -32002;
    /// The image or audio could not be read: missing file, unknown format, too large.
    pub const INVALID_INPUT: i64 = -32003;
    /// A line was longer than [`super::MAX_MESSAGE_BYTES`].
    pub const MESSAGE_TOO_LARGE: i64 = -32004;
    /// Too many requests of this connection are still running.
    pub const BUSY: i64 = -32005;
    /// The model ran but failed.
    pub const PROCESSING_FAILED: i64 = -32006;
    /// `runtime.hello` asked for a protocol version this runtime does not speak.
    pub const UNSUPPORTED_PROTOCOL: i64 = -32007;
    /// The module is installed but switched off in the settings.
    pub const MODULE_DISABLED: i64 = -32008;
    /// The folder, index or wake word is not approved for this program, or the wake
    /// word was recorded with another program and only that one may change it.
    pub const NOT_APPROVED: i64 = -32009;
    /// The user declined the program's request.
    pub const CONSENT_DENIED: i64 = -32010;
    /// Nobody answered the request in time.
    pub const CONSENT_TIMEOUT: i64 = -32011;
    /// There is no program to ask the user (the runtime manager is not installed).
    pub const CONSENT_UNAVAILABLE: i64 = -32012;
    /// Only the runtime manager may call this method.
    pub const NOT_MANAGER: i64 = -32013;
    /// No such index, consent request, wake word recording or detection.
    pub const NOT_FOUND: i64 = -32014;
}

/// Method and notification names.
pub mod method {
    pub const HELLO: &str = "runtime.hello";
    pub const STATUS: &str = "runtime.status";
    pub const MODULES: &str = "runtime.modules";
    pub const OCR_RECOGNIZE: &str = "ocr.recognize";
    pub const STT_TRANSCRIBE: &str = "stt.transcribe";
    /// Notification: one finished segment of a running `stt.transcribe`.
    pub const STT_SEGMENT: &str = "stt.segment";
    pub const EMBED_TEXTS: &str = "embed.texts";
    pub const INDEX_ADD_FOLDER: &str = "index.add_folder";
    pub const INDEX_REMOVE: &str = "index.remove";
    pub const INDEX_LIST: &str = "index.list";
    pub const INDEX_STATUS: &str = "index.status";
    pub const INDEX_SYNC: &str = "index.sync";
    pub const INDEX_SEARCH: &str = "index.search";
    pub const PHOTOS_SIMILAR: &str = "photos.similar";
    pub const PHOTOS_TAGS: &str = "photos.tags";
    /// Notification: how far a running sync of an index is.
    pub const INDEX_PROGRESS: &str = "index.progress";
    /// For the runtime manager only: a pending consent request and its answer.
    pub const CONSENT_LIST: &str = "runtime.consent.list";
    pub const CONSENT_GET: &str = "runtime.consent.get";
    pub const CONSENT_ANSWER: &str = "runtime.consent.answer";
    /// For the runtime manager only: folders and the programs they are approved for.
    pub const APPROVALS_LIST: &str = "runtime.approvals.list";
    pub const APPROVALS_REVOKE: &str = "runtime.approvals.revoke";
    /// For the runtime manager only: the user's wake words and the programs they are
    /// shared with.
    pub const WAKEWORD_APPROVALS: &str = "runtime.wakeword.list";
    pub const WAKEWORD_REVOKE: &str = "runtime.wakeword.revoke";
    pub const TTS_VOICES: &str = "tts.voices";
    pub const TTS_SPEAK: &str = "tts.speak";
    pub const TTS_APPEND: &str = "tts.append";
    pub const TTS_STOP: &str = "tts.stop";
    pub const TTS_PAUSE: &str = "tts.pause";
    pub const TTS_RESUME: &str = "tts.resume";
    /// Notification: a piece of a `tts.speak` utterance starts playing.
    pub const TTS_SEGMENT: &str = "tts.segment";
    /// Notification: an utterance ended (`reason`: end, stopped, replaced, error).
    pub const TTS_DONE: &str = "tts.done";
    pub const WAKEWORD_CHECK: &str = "wakeword.check";
    pub const WAKEWORD_ADD_SAMPLES: &str = "wakeword.add_samples";
    pub const WAKEWORD_PHRASES: &str = "wakeword.phrases";
    pub const WAKEWORD_UPDATE: &str = "wakeword.update";
    pub const WAKEWORD_DELETE: &str = "wakeword.delete";
    /// Asks the user's consent to a phrase without listening yet.
    pub const WAKEWORD_REQUEST: &str = "wakeword.request";
    pub const WAKEWORD_SUBSCRIBE: &str = "wakeword.subscribe";
    pub const WAKEWORD_UNSUBSCRIBE: &str = "wakeword.unsubscribe";
    pub const WAKEWORD_PAUSE: &str = "wakeword.pause";
    pub const WAKEWORD_RESUME: &str = "wakeword.resume";
    pub const WAKEWORD_TAKE_AUDIO: &str = "wakeword.take_audio";
    pub const WAKEWORD_FEEDBACK: &str = "wakeword.feedback";
    pub const WAKEWORD_STATS: &str = "wakeword.stats";
    /// Notification: the wake word of a subscription was heard.
    pub const WAKEWORD_DETECTED: &str = "wakeword.detected";
    /// Notification for a subscription with `test`: the live score every 80 ms of speech.
    pub const WAKEWORD_SCORE: &str = "wakeword.score";
    /// Notification: listening started, paused or stopped, and why.
    pub const WAKEWORD_STATE: &str = "wakeword.state";
    /// Starts the local language model if needed; the address to send chat requests to.
    pub const LLM_ENDPOINT: &str = "llm.endpoint";
    /// Notification: a step of a running `llm.endpoint` (starting Foundry, loading).
    pub const LLM_PROGRESS: &str = "llm.progress";
}

/// What [`LineBuffer::push`] found.
#[derive(Debug, PartialEq, Eq)]
pub enum Frame<'a> {
    /// One message without its line break.
    Line(&'a [u8]),
    /// A line grew past the limit. Its bytes are dropped up to the next line
    /// break, after which reading continues normally.
    TooLarge,
}

/// Splits a byte stream into lines, with a size limit so a client that never
/// sends a line break cannot grow the buffer without bound.
pub struct LineBuffer {
    buf: Vec<u8>,
    max: usize,
    /// Inside a line that was already reported as too large.
    discarding: bool,
}

/// Capacity kept after a large message; more would stay committed for nothing.
const KEEP_CAPACITY: usize = 64 * 1024;

impl LineBuffer {
    pub fn new(max: usize) -> Self {
        Self {
            buf: Vec::new(),
            max,
            discarding: false,
        }
    }

    /// Feeds received bytes; `on` sees every complete line in order. Empty lines
    /// and a `\r` before the `\n` are skipped.
    pub fn push(&mut self, mut data: &[u8], mut on: impl FnMut(Frame<'_>)) {
        while !data.is_empty() {
            let Some(nl) = data.iter().position(|&b| b == b'\n') else {
                if self.discarding {
                    return;
                }
                if self.buf.len() + data.len() > self.max {
                    self.reset();
                    self.discarding = true;
                    on(Frame::TooLarge);
                } else {
                    self.buf.extend_from_slice(data);
                }
                return;
            };
            let head = &data[..nl];
            data = &data[nl + 1..];
            if self.discarding {
                self.discarding = false;
                continue;
            }
            if self.buf.len() + head.len() > self.max {
                self.reset();
                on(Frame::TooLarge);
                continue;
            }
            if self.buf.is_empty() {
                emit(head, &mut on);
            } else {
                self.buf.extend_from_slice(head);
                emit(&self.buf, &mut on);
                self.reset();
            }
        }
    }

    /// The end of the stream: a last line without a line break still counts.
    pub fn finish(&mut self, mut on: impl FnMut(Frame<'_>)) {
        if !self.discarding && !self.buf.is_empty() {
            emit(&self.buf, &mut on);
        }
        self.reset();
        self.discarding = false;
    }

    fn reset(&mut self) {
        self.buf.clear();
        if self.buf.capacity() > KEEP_CAPACITY {
            self.buf.shrink_to(KEEP_CAPACITY);
        }
    }
}

fn emit(line: &[u8], on: &mut impl FnMut(Frame<'_>)) {
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    if !line.trim_ascii().is_empty() {
        on(Frame::Line(line));
    }
}

/// Standard base64 (RFC 4648) for images and audio in requests.
pub mod base64 {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

    pub fn encode(input: &[u8]) -> String {
        let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
        for chunk in input.chunks(3) {
            let b = [
                chunk[0],
                *chunk.get(1).unwrap_or(&0),
                *chunk.get(2).unwrap_or(&0),
            ];
            let n = (b[0] as u32) << 16 | (b[1] as u32) << 8 | b[2] as u32;
            for (i, shift) in [18, 12, 6, 0].into_iter().enumerate() {
                if i <= chunk.len() {
                    out.push(ALPHABET[(n >> shift) as usize & 63] as char);
                } else {
                    out.push('=');
                }
            }
        }
        out
    }

    /// Accepts padding or none, and skips ASCII whitespace (wrapped base64).
    pub fn decode(input: &str) -> Result<Vec<u8>, String> {
        const INVALID: u8 = 0xFF;
        let mut table = [INVALID; 256];
        for (i, &c) in ALPHABET.iter().enumerate() {
            table[c as usize] = i as u8;
        }
        let mut out = Vec::with_capacity(input.len() / 4 * 3 + 3);
        let (mut acc, mut bits) = (0u32, 0u32);
        let mut padding = 0;
        for (pos, &c) in input.as_bytes().iter().enumerate() {
            if c.is_ascii_whitespace() {
                continue;
            }
            if c == b'=' {
                padding += 1;
                continue;
            }
            let v = table[c as usize];
            if v == INVALID || padding > 0 {
                return Err(format!("ungültiges Zeichen an Stelle {pos}"));
            }
            acc = acc << 6 | v as u32;
            bits += 6;
            if bits >= 8 {
                bits -= 8;
                out.push((acc >> bits) as u8);
                acc &= (1 << bits) - 1;
            }
        }
        // 6 leftover bits cannot come from whole bytes.
        if bits >= 6 || padding > 2 {
            return Err("unvollständige Daten".into());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(buf: &mut LineBuffer, chunks: &[&[u8]]) -> Vec<String> {
        let mut out = Vec::new();
        for chunk in chunks {
            buf.push(chunk, |f| {
                out.push(match f {
                    Frame::Line(l) => String::from_utf8(l.to_vec()).unwrap(),
                    Frame::TooLarge => "<too large>".into(),
                })
            });
        }
        out
    }

    #[test]
    fn lines_split_across_and_within_chunks() {
        let mut buf = LineBuffer::new(100);
        assert_eq!(
            lines(
                &mut buf,
                &[b"{\"a\"", b":1}\n{\"b\":2}\r\n\n  \n{\"c\"", b":3}\n"]
            ),
            ["{\"a\":1}", "{\"b\":2}", "{\"c\":3}"]
        );
        let mut tail = Vec::new();
        buf.push(b"{\"d\":4}", |f| tail.push(format!("{f:?}")));
        assert!(tail.is_empty(), "no line break yet");
        buf.finish(|f| tail.push(format!("{f:?}")));
        assert_eq!(tail.len(), 1);
    }

    #[test]
    fn oversized_lines_are_reported_once_and_skipped() {
        let mut buf = LineBuffer::new(10);
        assert_eq!(
            lines(
                &mut buf,
                &[
                    b"0123456789AB",
                    b"CDEF",
                    b"GH\nok\n",
                    b"0123456789ABC\nfine\n"
                ]
            ),
            ["<too large>", "ok", "<too large>", "fine"]
        );
        // Exactly the limit is fine.
        assert_eq!(lines(&mut buf, &[b"0123456789\n"]), ["0123456789"]);
    }

    #[test]
    fn base64_round_trips_rfc_vectors() {
        for (plain, coded) in [
            ("", ""),
            ("f", "Zg=="),
            ("fo", "Zm8="),
            ("foo", "Zm9v"),
            ("foob", "Zm9vYg=="),
            ("fooba", "Zm9vYmE="),
            ("foobar", "Zm9vYmFy"),
        ] {
            assert_eq!(base64::encode(plain.as_bytes()), coded);
            assert_eq!(base64::decode(coded).unwrap(), plain.as_bytes());
        }
        assert_eq!(
            base64::decode("Zm9vYg").unwrap(),
            b"foob",
            "padding is optional"
        );
        assert_eq!(base64::decode("Zm9v\r\nYmFy").unwrap(), b"foobar");
        let all: Vec<u8> = (0..=255).collect();
        assert_eq!(base64::decode(&base64::encode(&all)).unwrap(), all);
        assert!(base64::decode("Zm9v!").is_err());
        assert!(base64::decode("Z").is_err());
        assert!(base64::decode("Zg==Zg").is_err(), "data after padding");
    }
}
