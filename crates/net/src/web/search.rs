//! Search engines: the user's SearXNG, the Brave Search API, Tavily, and
//! Wikipedia's own search, which needs no key and is the fallback.

use std::time::Duration;

use serde::Deserialize;
use ureq::Agent;

use super::fetch::Page;
use super::{WebError, clip, html, query_param};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub title: String,
    pub url: String,
    pub snippet: String,
}

/// How to log in to a SearXNG instance that is reachable from the internet.
#[derive(Clone, PartialEq, Eq)]
pub enum SearxngAuth {
    None,
    /// Basic auth, as a reverse proxy in front of SearXNG asks for it.
    Basic { user: String, password: String },
    /// A header the proxy checks, e.g. `X-API-Key`.
    Header { name: String, value: String },
}

#[derive(Clone, PartialEq, Eq)]
pub enum Engine {
    Wikipedia,
    Searxng { url: String, auth: SearxngAuth },
    Brave { key: String },
    Tavily { key: String },
}

// Keys and passwords never reach a log.
impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.name())
    }
}

impl Engine {
    pub fn name(&self) -> &'static str {
        match self {
            Engine::Wikipedia => "Wikipedia",
            Engine::Searxng { .. } => "SearXNG",
            Engine::Brave { .. } => "Brave Search",
            Engine::Tavily { .. } => "Tavily",
        }
    }
}

/// Where the fixed services are; tests point these at a mock server.
#[derive(Debug, Clone)]
pub struct Endpoints {
    pub brave: String,
    pub tavily: String,
    /// `{lang}` stands for the language: `https://{lang}.wikipedia.org`.
    pub wikipedia: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints {
            brave: "https://api.search.brave.com/res/v1/web/search".into(),
            tavily: "https://api.tavily.com/search".into(),
            wikipedia: "https://{lang}.wikipedia.org".into(),
        }
    }
}

#[derive(Debug, Clone)]
pub struct SearchOptions {
    pub max_results: usize,
    /// Characters per result excerpt.
    pub snippet_chars: usize,
    pub timeout: Duration,
    /// Wikipedia asks clients to name themselves; no personal data.
    pub user_agent: String,
    pub endpoints: Endpoints,
}

impl Default for SearchOptions {
    fn default() -> Self {
        SearchOptions {
            max_results: 5,
            snippet_chars: 900,
            timeout: Duration::from_secs(12),
            user_agent: format!("{} (Windows desktop assistant)", emberwick_core::app::user_agent()),
            endpoints: Endpoints::default(),
        }
    }
}

fn agent(opts: &SearchOptions) -> Agent {
    Agent::config_builder()
        .tls_config(crate::client::tls_config())
        .http_status_as_error(false)
        .timeout_global(Some(opts.timeout))
        .user_agent(opts.user_agent.as_str())
        .build()
        .into()
}

/// A language code safe to put into a host name.
fn lang_code(lang: &str) -> &str {
    let ok = (2..=3).contains(&lang.len()) && lang.bytes().all(|b| b.is_ascii_lowercase());
    if ok { lang } else { "en" }
}

/// Searches with `engine`; `lang` (`de`, `en`) is the question's language.
pub fn search(engine: &Engine, query: &str, lang: &str, opts: &SearchOptions) -> Result<Vec<Hit>, WebError> {
    let mut hits = match engine {
        Engine::Wikipedia => wikipedia(query, lang, opts),
        Engine::Searxng { url, auth } => searxng(url, auth, query, lang, opts),
        Engine::Brave { key } => brave(key, query, lang, opts),
        Engine::Tavily { key } => tavily(key, query, opts),
    }?;
    hits.retain(|h| h.url.starts_with("https://") || h.url.starts_with("http://"));
    hits.truncate(opts.max_results);
    Ok(hits)
}

fn status_error(status: u16) -> WebError {
    match status {
        401 | 403 => WebError::Auth,
        429 => WebError::RateLimited,
        s => WebError::Status(s),
    }
}

fn read_json<T: for<'de> Deserialize<'de>>(resp: ureq::http::Response<ureq::Body>) -> Result<T, WebError> {
    let text = resp
        .into_body()
        .into_with_config()
        .limit(4 << 20)
        .read_to_string()
        .map_err(WebError::from)?;
    serde_json::from_str(&text).map_err(|e| WebError::Json(e.to_string()))
}

fn snippet(s: &str, max: usize) -> String {
    clip(&html::strip_tags(s), max).0
}

#[derive(Deserialize)]
struct PlainResult {
    #[serde(default)]
    title: String,
    #[serde(default)]
    url: String,
    #[serde(default, alias = "description")]
    content: String,
}

impl PlainResult {
    fn hit(self, max: usize) -> Hit {
        Hit { title: html::strip_tags(&self.title), url: self.url, snippet: snippet(&self.content, max) }
    }
}

fn searxng(base: &str, auth: &SearxngAuth, query: &str, lang: &str, opts: &SearchOptions) -> Result<Vec<Hit>, WebError> {
    let base = base.trim().trim_end_matches('/');
    let base = base.strip_suffix("/search").unwrap_or(base);
    if !(base.starts_with("https://") || base.starts_with("http://")) {
        return Err(WebError::InvalidUrl);
    }
    let url = format!("{base}/search?q={}&format=json&language={}", query_param(query), lang_code(lang));
    let rb = agent(opts).get(&url).header("Accept", "application/json");
    let rb = match auth {
        SearxngAuth::None => rb,
        SearxngAuth::Basic { user, password } => {
            let mut b64 = String::new();
            crate::b64::encode_into(format!("{user}:{password}").as_bytes(), &mut b64);
            rb.header("Authorization", &format!("Basic {b64}"))
        }
        SearxngAuth::Header { name, value } => rb.header(name.as_str(), value.as_str()),
    };
    let resp = rb.call()?;
    match resp.status().as_u16() {
        200 => {}
        401 => return Err(WebError::Auth),
        // SearXNG's own 403 means the JSON format is switched off.
        403 => return Err(WebError::SearxngFormat),
        s => return Err(status_error(s)),
    }
    #[derive(Deserialize)]
    struct Answer {
        #[serde(default)]
        results: Vec<PlainResult>,
    }
    let a: Answer = read_json(resp)?;
    Ok(a.results.into_iter().map(|r| r.hit(opts.snippet_chars)).collect())
}

fn brave(key: &str, query: &str, lang: &str, opts: &SearchOptions) -> Result<Vec<Hit>, WebError> {
    if key.trim().is_empty() {
        return Err(WebError::MissingKey);
    }
    let url = format!(
        "{}?q={}&count={}&search_lang={}&text_decorations=false",
        opts.endpoints.brave,
        query_param(query),
        opts.max_results,
        lang_code(lang)
    );
    let resp = agent(opts)
        .get(&url)
        .header("Accept", "application/json")
        .header("X-Subscription-Token", key.trim())
        .call()?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(status_error(status));
    }
    #[derive(Deserialize)]
    struct Web {
        #[serde(default)]
        results: Vec<PlainResult>,
    }
    #[derive(Deserialize)]
    struct Answer {
        web: Option<Web>,
    }
    let a: Answer = read_json(resp)?;
    Ok(a.web.map(|w| w.results).unwrap_or_default().into_iter().map(|r| r.hit(opts.snippet_chars)).collect())
}

fn tavily(key: &str, query: &str, opts: &SearchOptions) -> Result<Vec<Hit>, WebError> {
    if key.trim().is_empty() {
        return Err(WebError::MissingKey);
    }
    // "basic" costs one credit; "advanced" two.
    let body = serde_json::json!({
        "query": query,
        "search_depth": "basic",
        "max_results": opts.max_results,
        "include_answer": false,
    });
    let resp = agent(opts)
        .post(&opts.endpoints.tavily)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("Authorization", &format!("Bearer {}", key.trim()))
        .send(body.to_string())?;
    let status = resp.status().as_u16();
    if status != 200 {
        // Tavily says 432 and 433 when the plan's credits are used up.
        return Err(if matches!(status, 432 | 433) { WebError::RateLimited } else { status_error(status) });
    }
    #[derive(Deserialize)]
    struct Answer {
        #[serde(default)]
        results: Vec<PlainResult>,
    }
    let a: Answer = read_json(resp)?;
    Ok(a.results.into_iter().map(|r| r.hit(opts.snippet_chars)).collect())
}

fn wiki_base(opts: &SearchOptions, lang: &str) -> String {
    opts.endpoints.wikipedia.replace("{lang}", lang_code(lang))
}

#[derive(Deserialize)]
struct WikiAnswer {
    query: Option<WikiQuery>,
}

#[derive(Deserialize)]
struct WikiQuery {
    #[serde(default)]
    pages: Vec<WikiPage>,
}

#[derive(Deserialize)]
struct WikiPage {
    #[serde(default)]
    title: String,
    #[serde(default)]
    extract: String,
    #[serde(default)]
    fullurl: String,
    #[serde(default)]
    index: u32,
    #[serde(default)]
    missing: bool,
}

/// Wikipedia's search, with the opening paragraphs of the best articles: a
/// small model can often answer from these without a second round.
fn wikipedia(query: &str, lang: &str, opts: &SearchOptions) -> Result<Vec<Hit>, WebError> {
    // Models add "Wikipedia" to their queries; inside Wikipedia it only
    // matches articles about Wikipedia.
    let cleaned: Vec<&str> = query.split_whitespace().filter(|w| !w.to_lowercase().starts_with("wikipedia")).collect();
    let query = if cleaned.is_empty() { query.to_string() } else { cleaned.join(" ") };
    let query = query.as_str();
    let hits = wikipedia_in(query, lang, opts)?;
    if hits.is_empty() && lang_code(lang) != "en" {
        return wikipedia_in(query, "en", opts);
    }
    Ok(hits)
}

fn wikipedia_in(query: &str, lang: &str, opts: &SearchOptions) -> Result<Vec<Hit>, WebError> {
    let n = opts.max_results.min(5);
    let url = format!(
        "{}/w/api.php?action=query&format=json&formatversion=2&generator=search&gsrnamespace=0&gsrlimit={n}\
         &gsrsearch={}&prop=extracts%7Cinfo&exintro=1&explaintext=1&exlimit={n}&inprop=url&redirects=1",
        wiki_base(opts, lang),
        query_param(query),
    );
    let resp = agent(opts).get(&url).header("Accept", "application/json").call()?;
    let status = resp.status().as_u16();
    if status != 200 {
        return Err(status_error(status));
    }
    let a: WikiAnswer = read_json(resp)?;
    let mut pages = a.query.map(|q| q.pages).unwrap_or_default();
    pages.sort_by_key(|p| p.index);
    Ok(pages
        .into_iter()
        .filter(|p| !p.missing && !p.fullurl.is_empty())
        .map(|p| Hit { title: p.title, url: p.fullurl, snippet: clip(&p.extract, opts.snippet_chars).0 })
        .collect())
}

/// Language and title of a Wikipedia article address.
fn wiki_article(url: &str, opts: &SearchOptions) -> Option<(String, String)> {
    let (prefix, suffix) = opts.endpoints.wikipedia.split_once("{lang}")?;
    let rest = url.strip_prefix(prefix)?;
    let dot = if suffix.is_empty() { rest.find('/')? } else { rest.find(suffix)? };
    let lang = &rest[..dot];
    if lang.is_empty() || lang.len() > 12 || !lang.bytes().all(|b| b.is_ascii_lowercase() || b == b'-') {
        return None;
    }
    let title = rest[dot + suffix.len()..].strip_prefix("/wiki/")?;
    if title.is_empty() || title.contains('?') {
        return None;
    }
    Some((lang.to_string(), percent_decode(title)))
}

fn percent_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).replace('_', " ")
}

/// A Wikipedia article as plain text through the API, instead of a page
/// full of navigation. `None` if `url` is not an article.
pub fn wikipedia_page(url: &str, max_chars: usize, opts: &SearchOptions) -> Option<Result<Page, WebError>> {
    let (lang, title) = wiki_article(url, opts)?;
    Some((|| {
        let api = format!(
            "{}/w/api.php?action=query&format=json&formatversion=2&prop=extracts%7Cinfo&explaintext=1\
             &inprop=url&redirects=1&titles={}",
            opts.endpoints.wikipedia.replace("{lang}", &lang),
            query_param(&title),
        );
        let resp = agent(opts).get(&api).header("Accept", "application/json").call()?;
        let status = resp.status().as_u16();
        if status != 200 {
            return Err(status_error(status));
        }
        let a: WikiAnswer = read_json(resp)?;
        let page = a.query.and_then(|q| q.pages.into_iter().next()).filter(|p| !p.missing).ok_or(WebError::Status(404))?;
        let (text, truncated) = clip(&page.extract, max_chars);
        let url = if page.fullurl.is_empty() { url.to_string() } else { page.fullurl };
        Ok(Page { url, title: page.title, text, truncated })
    })())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mock::read_request;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};

    fn server(n: usize, respond: impl Fn(usize, &str, &mut TcpStream) + Send + 'static) -> (String, std::sync::mpsc::Receiver<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", l.local_addr().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for i in 0..n {
                let Ok((mut s, _)) = l.accept() else { return };
                let req = read_request(&mut s);
                respond(i, &req, &mut s);
                let _ = tx.send(req);
            }
        });
        (base, rx)
    }

    fn json(s: &mut TcpStream, status: &str, body: &str) {
        let _ = write!(
            s,
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
    }

    fn opts(base: &str) -> SearchOptions {
        SearchOptions {
            endpoints: Endpoints {
                brave: format!("{base}/brave"),
                tavily: format!("{base}/tavily"),
                wikipedia: format!("{base}/{{lang}}"),
            },
            ..SearchOptions::default()
        }
    }

    const WIKI: &str = r#"{"batchcomplete":true,"query":{"pages":[
        {"pageid":2,"ns":0,"title":"Australien","index":2,"extract":"Australien ist ein Staat.","fullurl":"https://de.wikipedia.org/wiki/Australien"},
        {"pageid":1,"ns":0,"title":"Canberra","index":1,"extract":"Canberra ist die Hauptstadt Australiens.","fullurl":"https://de.wikipedia.org/wiki/Canberra"}]}}"#;

    #[test]
    fn wikipedia_search_returns_articles_in_order() {
        let (base, reqs) = server(1, |_, _, s| json(s, "200 OK", WIKI));
        let hits = search(&Engine::Wikipedia, "Hauptstadt Australien? Wikipedia", "de", &opts(&base)).unwrap();
        assert_eq!(hits.iter().map(|h| h.title.as_str()).collect::<Vec<_>>(), ["Canberra", "Australien"]);
        assert_eq!(hits[0].snippet, "Canberra ist die Hauptstadt Australiens.");
        let req = reqs.recv().unwrap();
        assert!(req.starts_with("GET /de/w/api.php?action=query"), "{req}");
        assert!(req.contains("gsrsearch=Hauptstadt%20Australien%3F"), "{req}");
        let lower = req.to_ascii_lowercase();
        assert!(lower.contains("user-agent: emberwick/") && lower.contains("(windows desktop assistant)"), "{req}");
    }

    #[test]
    fn wikipedia_tries_english_when_the_language_has_nothing() {
        let (base, reqs) = server(2, |i, _, s| match i {
            0 => json(s, "200 OK", r#"{"batchcomplete":true}"#),
            _ => json(s, "200 OK", WIKI),
        });
        let hits = search(&Engine::Wikipedia, "x", "de", &opts(&base)).unwrap();
        assert_eq!(hits.len(), 2);
        assert!(reqs.recv().unwrap().starts_with("GET /de/"));
        assert!(reqs.recv().unwrap().starts_with("GET /en/"));
        // Nothing but letters reaches the host name.
        assert_eq!(lang_code("de.evil.example/"), "en");
    }

    #[test]
    fn searxng_with_basic_auth_and_its_format_hint() {
        let (base, reqs) = server(2, |i, _, s| match i {
            0 => json(
                s,
                "200 OK",
                r#"{"query":"x","results":[{"url":"https://example.org/","title":"Beispiel","content":"Ein <b>Beispiel</b>","engine":"brave"},{"url":"javascript:alert(1)","title":"böse"}]}"#,
            ),
            _ => json(s, "403 Forbidden", r#"{}"#),
        });
        let engine = Engine::Searxng {
            url: format!("{base}/searx/search/"),
            auth: SearxngAuth::Basic { user: "nutzer".into(), password: "pass:wort".into() },
        };
        let hits = search(&engine, "Wetter Köln", "de", &opts(&base)).unwrap();
        assert_eq!(hits, [Hit { title: "Beispiel".into(), url: "https://example.org/".into(), snippet: "Ein Beispiel".into() }]);
        let req = reqs.recv().unwrap();
        assert!(req.starts_with("GET /searx/search?q=Wetter%20K%C3%B6ln&format=json&language=de "), "{req}");
        assert!(req.contains("Basic bnV0emVyOnBhc3M6d29ydA=="), "{req}");
        assert!(matches!(search(&engine, "x", "de", &opts(&base)), Err(WebError::SearxngFormat)));
        assert_eq!(format!("{engine:?}"), "SearXNG", "no password in logs");
    }

    #[test]
    fn brave_and_tavily_send_their_keys_and_map_errors() {
        let (base, reqs) = server(4, |i, _, s| match i {
            0 => json(s, "200 OK", r#"{"web":{"results":[{"title":"A","url":"https://a.example/","description":"<strong>a</strong>"}]}}"#),
            1 => json(s, "200 OK", r#"{"query":"q","results":[{"title":"T","url":"https://t.example/","content":"t","score":0.9}]}"#),
            2 => json(s, "401 Unauthorized", r#"{"detail":"bad key"}"#),
            _ => json(s, "432 Plan Limit", r#"{"detail":"limit"}"#),
        });
        let o = opts(&base);
        let brave = Engine::Brave { key: "bk".into() };
        let tav = Engine::Tavily { key: "tk".into() };
        assert_eq!(search(&brave, "q", "en", &o).unwrap()[0].snippet, "a");
        let r = reqs.recv().unwrap();
        assert!(r.starts_with("GET /brave?q=q&count=5&search_lang=en&text_decorations=false "), "{r}");
        assert!(r.to_ascii_lowercase().contains("x-subscription-token: bk"));
        assert_eq!(search(&tav, "q", "en", &o).unwrap()[0].url, "https://t.example/");
        let r = reqs.recv().unwrap();
        assert!(r.starts_with("POST /tavily ") && r.to_ascii_lowercase().contains("authorization: bearer tk"), "{r}");
        assert!(r.contains(r#""search_depth":"basic""#), "{r}");
        assert!(matches!(search(&brave, "q", "en", &o), Err(WebError::Auth)));
        assert!(matches!(search(&tav, "q", "en", &o), Err(WebError::RateLimited)));
        assert!(matches!(search(&Engine::Brave { key: " ".into() }, "q", "en", &o), Err(WebError::MissingKey)));
    }

    #[test]
    fn wikipedia_articles_are_read_through_the_api() {
        let (base, reqs) = server(1, |_, _, s| {
            json(s, "200 OK", r#"{"query":{"pages":[{"title":"Größe","extract":"Die Größe ist …","fullurl":"https://de.wikipedia.org/wiki/Gr%C3%B6%C3%9Fe"}]}}"#)
        });
        let o = opts(&base);
        let page = wikipedia_page(&format!("{base}/de/wiki/Gr%C3%B6%C3%9Fe_(Physik)"), 8000, &o).unwrap().unwrap();
        assert_eq!((page.title.as_str(), page.text.as_str()), ("Größe", "Die Größe ist …"));
        assert!(reqs.recv().unwrap().contains("titles=Gr%C3%B6%C3%9Fe%20%28Physik%29"));
        assert!(wikipedia_page("https://example.org/wiki/X", 100, &o).is_none());
        assert!(wikipedia_page(&format!("{base}/de/wiki/X?action=edit"), 100, &o).is_none());
        assert_eq!(
            wiki_article("https://de.wikipedia.org/wiki/Canberra", &SearchOptions::default()),
            Some(("de".into(), "Canberra".into()))
        );
    }
}
