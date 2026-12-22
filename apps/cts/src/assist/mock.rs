//! `--mock-llm`: a fake OpenRouter on 127.0.0.1 that streams canned German
//! Markdown as server-sent events. The pill talks to it through the real
//! client, decoder and session, so only the network and the key are fake.
//! The answer reports what arrived (messages, image, context length), which
//! makes end-to-end runs checkable.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::time::Duration;

use serde_json::{Value, json};

use super::options::MockFailure;

pub struct MockServer {
    pub base_url: String,
}

impl MockServer {
    pub fn start(failure: Option<MockFailure>) -> std::io::Result<MockServer> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        std::thread::Builder::new()
            .name("cts-mock-llm".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let _ = std::thread::Builder::new()
                        .name("cts-mock-conn".into())
                        .spawn(move || serve(stream, failure));
                }
            })?;
        Ok(MockServer {
            base_url: format!("http://{addr}/api/v1"),
        })
    }
}

/// What the request contained, as far as the canned answer cares.
#[derive(Debug, Default, PartialEq)]
pub struct Seen {
    pub messages: usize,
    pub user_turns: usize,
    pub image: bool,
    pub context_chars: usize,
    pub model: String,
}

pub fn inspect(body: &str) -> Seen {
    let Ok(v) = serde_json::from_str::<Value>(body) else {
        return Seen::default();
    };
    let msgs = v["messages"].as_array().cloned().unwrap_or_default();
    let mut seen = Seen {
        messages: msgs.len(),
        model: v["model"].as_str().unwrap_or_default().to_string(),
        ..Seen::default()
    };
    for m in &msgs {
        if m["role"] == "user" {
            seen.user_turns += 1;
        }
    }
    if let Some(last) = msgs.iter().rev().find(|m| m["role"] == "user") {
        let text = match &last["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => {
                seen.image = parts.iter().any(|p| p["type"] == "image_url");
                parts
                    .iter()
                    .filter_map(|p| p["text"].as_str())
                    .collect::<Vec<_>>()
                    .join("")
            }
            _ => String::new(),
        };
        seen.context_chars = text
            .split_once("\"\"\"")
            .map_or(0, |(_, rest)| rest.chars().count());
    }
    seen
}

pub fn answer(seen: &Seen) -> String {
    let facts = format!(
        "_(Testantwort: {} Nachrichten, Bild: {}, Kontext: {} Zeichen, Modell: {})_",
        seen.messages,
        if seen.image { "ja" } else { "nein" },
        seen.context_chars,
        seen.model
    );
    if seen.user_turns <= 1 {
        format!(
            "## Wetter in München\n\n\
             Für **morgen** sieht es in München so aus:\n\n\
             - Vormittags *bewölkt*, um die 4 °C\n\
             - Nachmittags Sonne, bis 9 °C\n\
             - Wind aus Südwest, schwach\n\n\
             | Zeit | Temperatur | Regen |\n\
             |---|---|---|\n\
             | 9 Uhr | 4 °C | 10 % |\n\
             | 15 Uhr | 9 °C | 5 % |\n\n\
             Ein Schirm ist kaum nötig. Für Details: [Deutscher Wetterdienst](https://www.dwd.de).\n\n\
             {facts}\n"
        )
    } else {
        format!(
            "Gern, hier die Kurzfassung als Befehl:\n\n\
             ```powershell\n\
             Get-Weather -Ort München -Tag morgen | Format-Table\n\
             ```\n\n\
             Das war die **Rückfrage**; der Verlauf ist angekommen.\n\n\
             {facts}\n"
        )
    }
}

fn serve(mut s: TcpStream, failure: Option<MockFailure>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let Some(body) = read_body(&mut s) else {
        return;
    };
    let seen = inspect(&body);
    if failure == Some(MockFailure::Unauthorized) {
        let body = r#"{"error":{"code":401,"message":"User not found."}}"#;
        let _ = write!(
            s,
            "HTTP/1.1 401 Unauthorized\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        return;
    }
    let _ = s.write_all(
        b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n",
    );
    let event = |s: &mut TcpStream, v: Value| chunk(s, format!("data: {v}\n\n").as_bytes());
    if !chunk(&mut s, b": OPENROUTER PROCESSING\n\n") {
        return;
    }
    for piece in [
        "Der Nutzer ",
        "fragt nach ",
        "dem Wetter. ",
        "Kurz antworten.",
    ] {
        std::thread::sleep(Duration::from_millis(60));
        let v = json!({"id":"mock-1","model":seen.model,"provider":"Mock",
            "choices":[{"delta":{"reasoning":piece}}]});
        if !event(&mut s, v) {
            return;
        }
    }
    let text = answer(&seen);
    let tokens = tokenize(&text);
    let cut = if failure == Some(MockFailure::Stream) {
        tokens.len() / 3
    } else {
        tokens.len()
    };
    for (a, b) in &tokens[..cut] {
        std::thread::sleep(Duration::from_millis(7));
        let v = json!({"id":"mock-1","model":seen.model,"provider":"Mock",
            "choices":[{"delta":{"content":&text[*a..*b]}}]});
        if !event(&mut s, v) {
            return;
        }
    }
    if failure == Some(MockFailure::Stream) {
        let v = json!({"error":{"code":502,"message":"Provider disconnected"},
            "choices":[{"delta":{"content":""},"finish_reason":"error"}]});
        let _ = event(&mut s, v);
        let _ = chunk(&mut s, b"");
        return;
    }
    let v = json!({"id":"mock-1","model":seen.model,"provider":"Mock",
        "choices":[{"delta":{"content":""},"finish_reason":"stop"}],
        "usage":{"prompt_tokens":420,"completion_tokens":tokens.len(),"total_tokens":420 + tokens.len(),"cost":0.0}});
    let _ = event(&mut s, v);
    let _ = chunk(&mut s, b"data: [DONE]\n\n");
    let _ = chunk(&mut s, b"");
}

/// One HTTP chunk; false once the client hung up.
fn chunk(s: &mut TcpStream, data: &[u8]) -> bool {
    write!(s, "{:x}\r\n", data.len()).is_ok()
        && s.write_all(data).is_ok()
        && s.write_all(b"\r\n").is_ok()
        && s.flush().is_ok()
}

/// Reads one request and returns its body (Content-Length or chunked).
fn read_body(s: &mut TcpStream) -> Option<String> {
    let mut data = Vec::new();
    let mut buf = [0u8; 16 * 1024];
    let head_end = loop {
        let n = s.read(&mut buf).ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&buf[..n]);
        if let Some(i) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
    };
    let head = String::from_utf8_lossy(&data[..head_end]).to_ascii_lowercase();
    let length = head
        .lines()
        .find_map(|l| l.strip_prefix("content-length:"))
        .and_then(|v| v.trim().parse::<usize>().ok());
    let chunked = head.contains("transfer-encoding: chunked");
    let complete = |d: &[u8]| match length {
        Some(len) => d.len() >= head_end + len,
        None if chunked => d.ends_with(b"0\r\n\r\n"),
        None => true,
    };
    while !complete(&data) {
        let n = s.read(&mut buf).ok()?;
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
    }
    let body = &data[head_end..];
    let body = if chunked {
        dechunk(body)
    } else {
        body.to_vec()
    };
    Some(String::from_utf8_lossy(&body).into_owned())
}

fn dechunk(mut d: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    while let Some(i) = d.windows(2).position(|w| w == b"\r\n") {
        let size = std::str::from_utf8(&d[..i])
            .ok()
            .and_then(|h| usize::from_str_radix(h.trim(), 16).ok())
            .unwrap_or(0);
        if size == 0 || d.len() < i + 2 + size {
            break;
        }
        out.extend_from_slice(&d[i + 2..i + 2 + size]);
        d = &d[(i + 4 + size).min(d.len())..];
    }
    out
}

/// Token-sized pieces (a few characters, cut before spaces when possible),
/// so streaming hits the awkward boundaries a real model produces.
fn tokenize(s: &str) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let (mut start, mut n) = (0, 0);
    for (i, c) in s.char_indices() {
        if i > start && (n >= 6 || (n >= 2 && (c == ' ' || c == '\n'))) {
            out.push((start, i));
            start = i;
            n = 0;
        }
        n += 1;
    }
    if start < s.len() {
        out.push((start, s.len()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inspect_counts_turns_images_and_context() {
        let body = json!({"model":"m/x","messages":[
            {"role":"system","content":"sei nett"},
            {"role":"user","content":"Hallo"},
            {"role":"assistant","content":"Hi"},
            {"role":"user","content":[
                {"type":"text","text":"Frage\n\nText:\n\"\"\"\nabc\n\"\"\""},
                {"type":"image_url","image_url":{"url":"data:image/jpeg;base64,AA=="}}
            ]}
        ]});
        let seen = inspect(&body.to_string());
        assert_eq!(seen.messages, 4);
        assert_eq!(seen.user_turns, 2);
        assert!(seen.image);
        assert_eq!(seen.context_chars, "\nabc\n\"\"\"".chars().count());
        assert!(answer(&seen).contains("Rückfrage"));
    }

    #[test]
    fn tokens_cover_the_text() {
        let t = "Größe: 42 cm – schön.\n\n| a | b |";
        let pieces = tokenize(t);
        let joined: String = pieces.iter().map(|(a, b)| &t[*a..*b]).collect();
        assert_eq!(joined, t);
        assert!(pieces.len() > 4);
    }

    #[test]
    fn chunked_bodies_are_reassembled() {
        assert_eq!(dechunk(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"), b"abcde");
    }
}
