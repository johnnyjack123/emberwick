//! Incremental Server-Sent Events decoder.
//!
//! Network reads deliver arbitrary byte slices: a chunk can end in the middle
//! of a line, in the middle of a CRLF pair or in the middle of a multi-byte
//! UTF-8 character. The decoder therefore buffers raw bytes and only decodes
//! complete lines. Splitting on raw `\n`/`\r` bytes is safe because those byte
//! values never occur inside a multi-byte UTF-8 sequence.

/// One decoded SSE item.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseItem {
    /// A dispatched event. `data` holds all `data:` lines joined by `\n`.
    Event { event: Option<String>, data: String },
    /// A comment line (`: OPENROUTER PROCESSING`). Servers send these as
    /// keep-alives; surfacing them lets callers reset idle timers.
    Comment(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SseError {
    /// A single line grew beyond the configured cap. Guards against a broken
    /// or hostile server making us buffer without bound.
    LineTooLong(usize),
}

impl std::fmt::Display for SseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SseError::LineTooLong(n) => write!(f, "SSE line exceeds {n} bytes"),
        }
    }
}

impl std::error::Error for SseError {}

pub struct SseDecoder {
    line: Vec<u8>,
    data: String,
    has_data: bool,
    event: Option<String>,
    /// The previous chunk ended with `\r`; a leading `\n` in the next chunk
    /// belongs to the same CRLF terminator and must not produce an empty line
    /// (which would dispatch an event too early).
    pending_cr: bool,
    at_stream_start: bool,
    max_line: usize,
}

impl Default for SseDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl SseDecoder {
    /// Default line cap. Chat deltas are tiny; 4 MiB leaves room for
    /// non-streaming payloads that some providers send as a single event.
    pub const DEFAULT_MAX_LINE: usize = 4 * 1024 * 1024;

    pub fn new() -> Self {
        Self::with_max_line(Self::DEFAULT_MAX_LINE)
    }

    pub fn with_max_line(max_line: usize) -> Self {
        SseDecoder {
            line: Vec::with_capacity(512),
            data: String::new(),
            has_data: false,
            event: None,
            pending_cr: false,
            at_stream_start: true,
            max_line,
        }
    }

    /// Feeds raw bytes and reports every completed item through `out`.
    pub fn feed(&mut self, mut bytes: &[u8], out: &mut dyn FnMut(SseItem)) -> Result<(), SseError> {
        if self.pending_cr && !bytes.is_empty() {
            self.pending_cr = false;
            if bytes[0] == b'\n' {
                bytes = &bytes[1..];
            }
        }
        while !bytes.is_empty() {
            match bytes.iter().position(|&b| b == b'\n' || b == b'\r') {
                Some(pos) => {
                    self.push_line_bytes(&bytes[..pos])?;
                    let term = bytes[pos];
                    bytes = &bytes[pos + 1..];
                    if term == b'\r' {
                        match bytes.first() {
                            Some(b'\n') => bytes = &bytes[1..],
                            Some(_) => {}
                            None => self.pending_cr = true,
                        }
                    }
                    self.end_line(out);
                }
                None => {
                    self.push_line_bytes(bytes)?;
                    break;
                }
            }
        }
        Ok(())
    }

    /// Flushes state at end of stream.
    ///
    /// The SSE spec drops an event that is not followed by a blank line. We
    /// dispatch it anyway: a proxy cutting the final blank line should not
    /// make us lose the last delta or the usage record.
    pub fn finish(&mut self, out: &mut dyn FnMut(SseItem)) {
        if !self.line.is_empty() {
            self.end_line(out);
        }
        self.dispatch(out);
        self.pending_cr = false;
    }

    fn push_line_bytes(&mut self, b: &[u8]) -> Result<(), SseError> {
        if self.line.len() + b.len() > self.max_line {
            self.line.clear();
            return Err(SseError::LineTooLong(self.max_line));
        }
        self.line.extend_from_slice(b);
        Ok(())
    }

    fn end_line(&mut self, out: &mut dyn FnMut(SseItem)) {
        let mut raw: &[u8] = &self.line;
        if self.at_stream_start {
            self.at_stream_start = false;
            raw = raw.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(raw);
        }
        // Lossy decoding: one corrupt byte should cost one character, not the
        // whole answer.
        let line = String::from_utf8_lossy(raw);
        if line.is_empty() {
            self.dispatch(out);
        } else if let Some(comment) = line.strip_prefix(':') {
            out(SseItem::Comment(comment.trim_start().to_owned()));
        } else {
            let (field, value) = match line.find(':') {
                Some(i) => {
                    let v = &line[i + 1..];
                    (&line[..i], v.strip_prefix(' ').unwrap_or(v))
                }
                None => (&line[..], ""),
            };
            match field {
                "data" => {
                    if self.has_data {
                        self.data.push('\n');
                    }
                    self.data.push_str(value);
                    self.has_data = true;
                }
                "event" => self.event = Some(value.to_owned()),
                // `id` and `retry` only matter for EventSource reconnects,
                // which make no sense for a POST that already billed tokens.
                _ => {}
            }
        }
        self.line.clear();
    }

    fn dispatch(&mut self, out: &mut dyn FnMut(SseItem)) {
        if self.has_data {
            out(SseItem::Event { event: self.event.take(), data: std::mem::take(&mut self.data) });
        }
        self.has_data = false;
        self.event = None;
        self.data.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode_chunks(chunks: &[&[u8]]) -> Vec<SseItem> {
        let mut d = SseDecoder::new();
        let mut items = Vec::new();
        for c in chunks {
            d.feed(c, &mut |i| items.push(i)).unwrap();
        }
        d.finish(&mut |i| items.push(i));
        items
    }

    fn ev(data: &str) -> SseItem {
        SseItem::Event { event: None, data: data.to_owned() }
    }

    #[test]
    fn basic_events_and_comments() {
        let s = b": OPENROUTER PROCESSING\n\ndata: {\"a\":1}\n\ndata: [DONE]\n\n";
        assert_eq!(
            decode_chunks(&[s]),
            vec![SseItem::Comment("OPENROUTER PROCESSING".into()), ev("{\"a\":1}"), ev("[DONE]")]
        );
    }

    #[test]
    fn crlf_split_across_chunks_does_not_dispatch_early() {
        // "data: x\r" | "\n\r\n" must be one event, not an event with an
        // empty line inserted between CR and LF.
        let items = decode_chunks(&[b"data: x\r", b"", b"\n", b"data: y\r", b"\n\r\n"]);
        assert_eq!(items, vec![ev("x\ny")]);
    }

    #[test]
    fn bare_cr_line_endings() {
        assert_eq!(decode_chunks(&[b"data: a\r\rdata: b\r\r"]), vec![ev("a"), ev("b")]);
    }

    #[test]
    fn multiline_data_and_event_field() {
        let items = decode_chunks(&[b"event: error\ndata: line1\ndata:line2\n\n"]);
        assert_eq!(items, vec![SseItem::Event { event: Some("error".into()), data: "line1\nline2".into() }]);
    }

    #[test]
    fn bom_is_stripped_only_at_start() {
        let items = decode_chunks(&[b"\xEF\xBB\xBFdata: a\n\n"]);
        assert_eq!(items, vec![ev("a")]);
    }

    #[test]
    fn missing_final_blank_line_still_dispatches() {
        assert_eq!(decode_chunks(&[b"data: last"]), vec![ev("last")]);
    }

    #[test]
    fn comment_only_block_does_not_dispatch_empty_event() {
        let items = decode_chunks(&[b": ping\n\n: ping\n\n"]);
        assert_eq!(items, vec![SseItem::Comment("ping".into()), SseItem::Comment("ping".into())]);
    }

    #[test]
    fn every_split_point_of_utf8_stream() {
        let text = "data: Größe Ä ö ü ß € 🙂 fertig\r\n\r\ndata: zwei\n\n";
        let bytes = text.as_bytes();
        let want = decode_chunks(&[bytes]);
        assert_eq!(want, vec![ev("Größe Ä ö ü ß € 🙂 fertig"), ev("zwei")]);
        for a in 0..=bytes.len() {
            for b in a..=bytes.len() {
                let got = decode_chunks(&[&bytes[..a], &bytes[a..b], &bytes[b..]]);
                assert_eq!(got, want, "split at {a}/{b}");
            }
        }
    }

    #[test]
    fn byte_by_byte() {
        let text = "data: Übergrößenträger\n\n".as_bytes();
        let chunks: Vec<&[u8]> = text.chunks(1).collect();
        assert_eq!(decode_chunks(&chunks), vec![ev("Übergrößenträger")]);
    }

    #[test]
    fn invalid_utf8_is_replaced_not_fatal() {
        let items = decode_chunks(&[b"data: a\xFFb\n\n"]);
        assert_eq!(items, vec![ev("a\u{FFFD}b")]);
    }

    #[test]
    fn line_cap() {
        let mut d = SseDecoder::with_max_line(8);
        let r = d.feed(b"data: 0123456789", &mut |_| {});
        assert_eq!(r, Err(SseError::LineTooLong(8)));
    }
}
