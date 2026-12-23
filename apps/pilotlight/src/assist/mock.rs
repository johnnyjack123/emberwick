//! `--mock-llm`: a fake AI service on 127.0.0.1 that streams canned German
//! Markdown as server-sent events, in the wire format the request asks for:
//! OpenRouter, a plain OpenAI-compatible server, or Anthropic's Messages API.
//! The pill talks to it through the real client, decoder and session, so only
//! the network and the key are fake. The answer reports what arrived
//! (messages, image, context length), which makes end-to-end runs checkable;
//! the usage looks like the real services' (cost only where they send one).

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
            .name("pilotlight-mock-llm".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    let _ = std::thread::Builder::new()
                        .name("pilotlight-mock-conn".into())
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
                seen.image = parts
                    .iter()
                    .any(|p| p["type"] == "image_url" || p["type"] == "image");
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

/// Which service the request was meant for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Flavor {
    OpenRouter,
    /// Asks for usage with `stream_options`, which OpenRouter does not need.
    Compatible,
    Anthropic,
}

pub fn flavor(path: &str, body: &str) -> Flavor {
    if path.ends_with("/messages") {
        Flavor::Anthropic
    } else if body.contains("\"stream_options\"") {
        Flavor::Compatible
    } else {
        Flavor::OpenRouter
    }
}

const THOUGHTS: [&str; 4] = [
    "Der Nutzer ",
    "fragt nach ",
    "dem Wetter. ",
    "Kurz antworten.",
];

/// Prompt, cached and reasoning tokens of every mock answer.
const PROMPT: u64 = 1312;
const CACHED: u64 = 1024;
const REASONING: u64 = 21;

/// What OpenRouter would charge at the mock catalog's tariff (0,25 $ input,
/// 0,03 $ cached input and 1 $ output per million tokens).
pub fn openrouter_cost(completion: u64) -> f64 {
    ((PROMPT - CACHED) as f64 * 0.25 + CACHED as f64 * 0.03 + completion as f64) / 1e6
}

fn serve(mut s: TcpStream, failure: Option<MockFailure>) {
    let _ = s.set_read_timeout(Some(Duration::from_secs(10)));
    let Some((path, body)) = read_request(&mut s) else {
        return;
    };
    let flavor = flavor(&path, &body);
    let seen = inspect(&body);
    if failure == Some(MockFailure::Unauthorized) {
        let body = match flavor {
            Flavor::Anthropic => {
                r#"{"type":"error","error":{"type":"authentication_error","message":"invalid x-api-key"}}"#
            }
            Flavor::OpenRouter => r#"{"error":{"code":401,"message":"User not found."}}"#,
            Flavor::Compatible => {
                r#"{"error":{"message":"Incorrect API key provided.","type":"invalid_request_error","code":"invalid_api_key"}}"#
            }
        };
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
    let text = answer(&seen);
    let tokens = tokenize(&text);
    let cut = if failure == Some(MockFailure::Stream) {
        tokens.len() / 3
    } else {
        tokens.len()
    };
    let pieces: Vec<&str> = tokens[..cut].iter().map(|(a, b)| &text[*a..*b]).collect();
    let broken = failure == Some(MockFailure::Stream);
    match flavor {
        Flavor::Anthropic => stream_anthropic(&mut s, &seen.model, &pieces, broken),
        _ => stream_openai(&mut s, flavor, &seen.model, &pieces, broken),
    };
    let _ = chunk(&mut s, b"");
}

/// OpenRouter and OpenAI-compatible chunks; false once the client hung up.
fn stream_openai(
    s: &mut TcpStream,
    flavor: Flavor,
    model: &str,
    pieces: &[&str],
    broken: bool,
) -> bool {
    let router = flavor == Flavor::OpenRouter;
    let event = |s: &mut TcpStream, mut v: Value| {
        v["id"] = json!("mock-1");
        v["model"] = json!(model);
        if router {
            v["provider"] = json!("Mock");
        }
        chunk(s, format!("data: {v}\n\n").as_bytes())
    };
    if router && !chunk(s, b": OPENROUTER PROCESSING\n\n") {
        return false;
    }
    // OpenRouter calls it `reasoning`, servers like DeepSeek or LM Studio
    // `reasoning_content`.
    let field = if router {
        "reasoning"
    } else {
        "reasoning_content"
    };
    for piece in THOUGHTS {
        std::thread::sleep(Duration::from_millis(60));
        if !event(s, json!({"choices":[{"delta":{field:piece}}]})) {
            return false;
        }
    }
    for piece in pieces {
        std::thread::sleep(Duration::from_millis(7));
        if !event(s, json!({"choices":[{"delta":{"content":piece}}]})) {
            return false;
        }
    }
    if broken {
        let v = json!({"error":{"code":502,"message":"Provider disconnected"},
            "choices":[{"delta":{"content":""},"finish_reason":"error"}]});
        return event(s, v);
    }
    let completion = pieces.len() as u64 + REASONING;
    let mut usage = json!({
        "prompt_tokens": PROMPT,
        "completion_tokens": completion,
        "total_tokens": PROMPT + completion,
        "prompt_tokens_details": {"cached_tokens": CACHED},
        "completion_tokens_details": {"reasoning_tokens": REASONING},
    });
    let done = if router {
        usage["cost"] = json!(openrouter_cost(completion));
        usage["is_byok"] = json!(false);
        event(
            s,
            json!({"choices":[{"delta":{"content":""},"finish_reason":"stop"}], "usage": usage}),
        )
    } else {
        // OpenAI sends the usage in an extra chunk without choices.
        event(s, json!({"choices":[{"delta":{},"finish_reason":"stop"}]}))
            && event(s, json!({"choices":[], "usage": usage}))
    };
    done && chunk(s, b"data: [DONE]\n\n")
}

/// Anthropic's Messages API events; false once the client hung up.
fn stream_anthropic(s: &mut TcpStream, model: &str, pieces: &[&str], broken: bool) -> bool {
    let event = |s: &mut TcpStream, v: Value| {
        let name = v["type"].as_str().unwrap_or_default().to_string();
        chunk(s, format!("event: {name}\ndata: {v}\n\n").as_bytes())
    };
    let start = json!({"type":"message_start","message":{
        "id":"msg_mock","type":"message","role":"assistant","model":model,"content":[],
        "stop_reason":null,"usage":{"input_tokens":PROMPT - CACHED,
        "cache_read_input_tokens":CACHED,"cache_creation_input_tokens":0,"output_tokens":1}}});
    if !event(s, start)
        || !event(
            s,
            json!({"type":"content_block_start","index":0,
            "content_block":{"type":"thinking","thinking":"","signature":""}}),
        )
    {
        return false;
    }
    for piece in THOUGHTS {
        std::thread::sleep(Duration::from_millis(60));
        let v = json!({"type":"content_block_delta","index":0,
            "delta":{"type":"thinking_delta","thinking":piece}});
        if !event(s, v) {
            return false;
        }
    }
    if !event(s, json!({"type":"content_block_stop","index":0}))
        || !event(
            s,
            json!({"type":"content_block_start","index":1,
            "content_block":{"type":"text","text":""}}),
        )
    {
        return false;
    }
    for piece in pieces {
        std::thread::sleep(Duration::from_millis(7));
        let v = json!({"type":"content_block_delta","index":1,
            "delta":{"type":"text_delta","text":piece}});
        if !event(s, v) {
            return false;
        }
    }
    if broken {
        return event(
            s,
            json!({"type":"error",
            "error":{"type":"overloaded_error","message":"Overloaded"}}),
        );
    }
    event(s, json!({"type":"content_block_stop","index":1}))
        && event(
            s,
            json!({"type":"message_delta",
            "delta":{"stop_reason":"end_turn","stop_sequence":null},
            "usage":{"output_tokens":pieces.len() as u64 + REASONING}}),
        )
        && event(s, json!({"type":"message_stop"}))
}

/// One HTTP chunk; false once the client hung up.
fn chunk(s: &mut TcpStream, data: &[u8]) -> bool {
    write!(s, "{:x}\r\n", data.len()).is_ok()
        && s.write_all(data).is_ok()
        && s.write_all(b"\r\n").is_ok()
        && s.flush().is_ok()
}

/// Reads one request and returns its path and body (Content-Length or
/// chunked).
fn read_request(s: &mut TcpStream) -> Option<(String, String)> {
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
    let path = head
        .split_whitespace()
        .nth(1)
        .unwrap_or_default()
        .to_string();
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
    Some((path, String::from_utf8_lossy(&body).into_owned()))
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
    fn the_request_names_the_flavor() {
        assert_eq!(flavor("/api/v1/messages", "{}"), Flavor::Anthropic);
        let compatible = r#"{"model":"m","stream":true,"stream_options":{"include_usage":true}}"#;
        assert_eq!(
            flavor("/api/v1/chat/completions", compatible),
            Flavor::Compatible
        );
        assert_eq!(
            flavor("/api/v1/chat/completions", r#"{"model":"m"}"#),
            Flavor::OpenRouter
        );
        let anthropic_image = json!({"model":"c","messages":[{"role":"user","content":[
            {"type":"image","source":{"type":"base64","media_type":"image/jpeg","data":"AA=="}},
            {"type":"text","text":"Was ist das?"}]}]});
        assert!(inspect(&anthropic_image.to_string()).image);
    }

    #[test]
    fn chunked_bodies_are_reassembled() {
        assert_eq!(dechunk(b"3\r\nabc\r\n2\r\nde\r\n0\r\n\r\n"), b"abcde");
    }
}
