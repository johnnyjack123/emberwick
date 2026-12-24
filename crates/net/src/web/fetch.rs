//! Reads one web page as text, within size and time limits, and only from
//! public addresses.

use std::io::Read;
use std::time::Duration;

use ureq::Agent;
use ureq::unversioned::transport::DefaultConnector;

use super::guard::{GuardedResolver, check_uri, normalize};
use super::{WebError, clip, html};

#[derive(Debug, Clone)]
pub struct FetchOptions {
    /// Bytes read from the body; the rest is cut off.
    pub max_bytes: usize,
    /// For the whole page, redirects included.
    pub timeout: Duration,
    /// Characters of text handed to the model.
    pub max_chars: usize,
    pub user_agent: String,
    /// `de`, `en`: which language a page should prefer.
    pub language: String,
    /// Only for tests: their mock server on 127.0.0.1 at this port.
    pub(crate) test_port: Option<u16>,
}

impl Default for FetchOptions {
    fn default() -> Self {
        FetchOptions {
            max_bytes: 2 << 20,
            timeout: Duration::from_secs(15),
            // Enough for an article's substance; small local models have short
            // contexts and every character costs tokens.
            max_chars: 8000,
            user_agent: emberwick_core::app::user_agent(),
            language: "en".into(),
            test_port: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Page {
    /// Where the page was in the end, after redirects.
    pub url: String,
    pub title: String,
    pub text: String,
    /// The page was longer than the limits.
    pub truncated: bool,
}

const MAX_REDIRECTS: usize = 5;

/// Loads `url` and turns it into text. Redirects are followed by hand so
/// that every hop passes the same checks.
pub fn fetch(url: &str, opts: &FetchOptions) -> Result<Page, WebError> {
    let config = Agent::config_builder()
        .tls_config(crate::client::tls_config())
        .http_status_as_error(false)
        .max_redirects(0)
        // A proxy would resolve the name itself, past the guard.
        .proxy(None)
        .timeout_global(Some(opts.timeout))
        .user_agent(opts.user_agent.as_str())
        .build();
    let agent = Agent::with_parts(config, DefaultConnector::default(), GuardedResolver::new(opts.test_port));
    let mut current = normalize(url).ok_or(WebError::InvalidUrl)?;
    for _ in 0..=MAX_REDIRECTS {
        let uri = current.parse().map_err(|_| WebError::InvalidUrl)?;
        check_uri(&uri, opts.test_port)?;
        let resp = agent
            .get(&current)
            .header("Accept", "text/html,application/xhtml+xml,text/plain;q=0.9,application/json;q=0.8,*/*;q=0.1")
            .header("Accept-Language", &format!("{},en;q=0.5", opts.language))
            .call()?;
        let status = resp.status().as_u16();
        if (300..400).contains(&status) && status != 304 {
            let loc = resp.headers().get("location").and_then(|v| v.to_str().ok()).ok_or(WebError::Status(status))?;
            current = join(&current, loc).ok_or(WebError::InvalidUrl)?;
            continue;
        }
        if !(200..300).contains(&status) {
            return Err(WebError::Status(status));
        }
        let ctype = resp
            .headers()
            .get("content-type")
            .and_then(|v| v.to_str().ok())
            .unwrap_or("")
            .to_ascii_lowercase();
        let mime = ctype.split(';').next().unwrap_or("").trim().to_string();
        let kind = match mime.as_str() {
            "text/html" | "application/xhtml+xml" => Kind::Html,
            "text/plain" | "text/markdown" | "text/csv" | "application/json" => Kind::Text,
            "application/xml" | "text/xml" | "application/rss+xml" | "application/atom+xml" => Kind::Html,
            "" => Kind::Sniff,
            other => return Err(WebError::Unsupported(other.to_string())),
        };
        let mut bytes = Vec::new();
        resp.into_body()
            .into_with_config()
            .limit(opts.max_bytes as u64 + 1)
            .reader()
            .take(opts.max_bytes as u64)
            .read_to_end(&mut bytes)
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::TimedOut => WebError::Timeout,
                _ => WebError::Network(e.to_string()),
            })?;
        let cut = bytes.len() >= opts.max_bytes;
        let body = decode(&bytes, &ctype);
        let html_like = match kind {
            Kind::Html => true,
            Kind::Text => false,
            Kind::Sniff => body.trim_start().starts_with('<'),
        };
        let (title, text) = if html_like { html::to_text(&body) } else { (String::new(), body) };
        let (text, clipped) = clip(&text, opts.max_chars);
        return Ok(Page { url: current, title, text, truncated: cut || clipped });
    }
    Err(WebError::TooManyRedirects)
}

enum Kind {
    Html,
    Text,
    Sniff,
}

/// The target of a redirect, relative to the page that sent it.
fn join(base: &str, loc: &str) -> Option<String> {
    let loc = loc.trim();
    let lower = loc.to_ascii_lowercase();
    if lower.starts_with("http://") || lower.starts_with("https://") {
        return normalize(loc);
    }
    let (scheme, rest) = base.split_once("://")?;
    if let Some(r) = loc.strip_prefix("//") {
        return normalize(&format!("{scheme}://{r}"));
    }
    let host_end = rest.find('/').unwrap_or(rest.len());
    let origin = format!("{scheme}://{}", &rest[..host_end]);
    if loc.starts_with('/') {
        return normalize(&format!("{origin}{loc}"));
    }
    let path = rest[host_end..].split('?').next().unwrap_or("/");
    let dir = &path[..path.rfind('/').map_or(0, |p| p + 1)];
    normalize(&format!("{origin}{}{loc}", if dir.is_empty() { "/" } else { dir }))
}

/// UTF-8 unless the page says Latin-1/Windows-1252 or is not valid UTF-8.
fn decode(bytes: &[u8], ctype: &str) -> String {
    let head = String::from_utf8_lossy(&bytes[..bytes.len().min(2048)]).to_ascii_lowercase();
    let latin = ["iso-8859-1", "windows-1252", "latin1", "iso-8859-15"];
    let in_meta = |c: &&str| head.contains(&format!("charset={c}")) || head.contains(&format!("charset=\"{c}"));
    let declared_latin = latin.iter().any(|c| ctype.contains(c)) || (!ctype.contains("charset") && latin.iter().any(in_meta));
    if !declared_latin {
        match std::str::from_utf8(bytes) {
            Ok(s) => return s.to_string(),
            // Cut off inside a character by the size limit.
            Err(e) if e.error_len().is_none() => return String::from_utf8_lossy(bytes).into_owned(),
            Err(_) => {}
        }
    }
    // Windows-1252's extra characters in 0x80..0x9F are rare in text; Latin-1
    // is close enough.
    bytes.iter().map(|&b| b as char).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::read_request;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};

    /// A server for `n` requests; `respond(i, port, stream)` answers request `i`.
    fn server(n: usize, respond: impl Fn(usize, u16, &mut TcpStream) + Send + 'static) -> (u16, std::sync::mpsc::Receiver<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for i in 0..n {
                let Ok((mut s, _)) = l.accept() else { return };
                let req = read_request(&mut s);
                respond(i, port, &mut s);
                let _ = tx.send(req);
            }
        });
        (port, rx)
    }

    fn reply(s: &mut TcpStream, status: &str, headers: &str, body: &[u8]) {
        let _ = write!(s, "HTTP/1.1 {status}\r\n{headers}Content-Length: {}\r\nConnection: close\r\n\r\n", body.len());
        let _ = s.write_all(body);
    }

    fn local(port: u16) -> FetchOptions {
        FetchOptions { test_port: Some(port), language: "de".into(), ..FetchOptions::default() }
    }

    #[test]
    fn a_page_is_read_as_text_after_a_redirect() {
        let (port, reqs) = server(2, |i, port, s| match i {
            0 => reply(s, "301 Moved Permanently", &format!("Location: http://127.0.0.1:{port}/neu/seite\r\n"), b""),
            _ => reply(
                s,
                "200 OK",
                "Content-Type: text/html; charset=utf-8\r\n",
                "<html><head><title>Größe</title></head><body><p>Inhalt äöü</p></body></html>".as_bytes(),
            ),
        });
        let page = fetch(&format!("http://127.0.0.1:{port}/alt#teil"), &local(port)).unwrap();
        assert_eq!(page.url, format!("http://127.0.0.1:{port}/neu/seite"));
        assert_eq!((page.title.as_str(), page.text.as_str(), page.truncated), ("Größe", "Inhalt äöü", false));
        let first = reqs.recv().unwrap();
        assert!(first.starts_with("GET /alt HTTP/1.1"), "no fragment on the wire: {first}");
        assert!(first.to_ascii_lowercase().contains("accept-language: de,en;q=0.5"));
        assert!(reqs.recv().unwrap().starts_with("GET /neu/seite "));
    }

    #[test]
    fn redirects_into_the_local_network_are_refused() {
        for target in ["http://192.168.0.1/admin", "http://127.0.0.1:1/", "http://localhost/", "http://169.254.169.254/"] {
            let (port, reqs) = server(1, move |_, _, s| reply(s, "302 Found", &format!("Location: {target}\r\n"), b""));
            let e = fetch(&format!("http://127.0.0.1:{port}/"), &local(port)).unwrap_err();
            assert!(matches!(e, WebError::Blocked | WebError::Port), "{target}: {e:?}");
            assert!(reqs.recv().is_ok());
        }
        let e = fetch("http://localhost:8080/", &FetchOptions::default()).unwrap_err();
        assert!(matches!(e, WebError::Blocked), "{e:?}");
    }

    #[test]
    fn limits_hold() {
        let (port, _reqs) = server(3, |i, _, s| match i {
            0 => reply(s, "200 OK", "Content-Type: application/pdf\r\n", b"%PDF-1.7"),
            1 => reply(s, "200 OK", "Content-Type: text/plain\r\n", "Wort ".repeat(5000).as_bytes()),
            _ => reply(s, "404 Not Found", "Content-Type: text/html\r\n", b"<p>weg</p>"),
        });
        let base = format!("http://127.0.0.1:{port}");
        assert!(matches!(fetch(&format!("{base}/a.pdf"), &local(port)), Err(WebError::Unsupported(t)) if t == "application/pdf"));
        let opts = FetchOptions { max_bytes: 1000, max_chars: 100, ..local(port) };
        let page = fetch(&format!("{base}/lang"), &opts).unwrap();
        assert!(page.truncated);
        assert!(page.text.chars().count() <= 102 && page.text.ends_with('…'), "{}", page.text);
        assert!(matches!(fetch(&format!("{base}/weg"), &local(port)), Err(WebError::Status(404))));
        assert!(matches!(fetch("ftp://example.org/", &local(port)), Err(WebError::InvalidUrl | WebError::Scheme)));
    }

    #[test]
    fn redirect_targets_are_joined() {
        let base = "https://example.org/a/b?x=1";
        assert_eq!(join(base, "/c").unwrap(), "https://example.org/c");
        assert_eq!(join(base, "c").unwrap(), "https://example.org/a/c");
        assert_eq!(join(base, "//other.example/d").unwrap(), "https://other.example/d");
        assert_eq!(join(base, "HTTP://Other.example").unwrap(), "http://other.example/");
    }

    #[test]
    fn latin1_pages_are_decoded() {
        assert_eq!(decode(b"Gr\xf6\xdfe", "text/html; charset=iso-8859-1"), "Größe");
        assert_eq!(decode(b"<meta charset=windows-1252>Gr\xf6\xdfe", "text/html"), "<meta charset=windows-1252>Größe");
        assert_eq!(decode("Größe".as_bytes(), "text/html"), "Größe");
        assert_eq!(decode(b"Gr\xf6\xdfe ohne Angabe, aber kein UTF-8", ""), "Größe ohne Angabe, aber kein UTF-8");
    }
}
