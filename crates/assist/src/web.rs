//! The search engine as configured, the web tools for a question, and the connection
//! test of the settings page.

use std::time::{Duration, Instant};

use emberwick_core::config::{SearchEngine, SearxngAuth as CfgSearxngAuth, Web};
use emberwick_core::{i18n, info, tr, warn};
use emberwick_net::web::{Engine, SearchOptions, SearxngAuth, WebConfig, WebError, WebTools};
use emberwick_store::secrets;

/// The engine with its key or login, or why it can't search yet (the UI language).
pub fn configured_engine(web: &Web) -> Result<Engine, String> {
    let secret = |name: &str, missing: String| match secrets::get(name) {
        Ok(Some(v)) if !v.trim().is_empty() => Ok(v),
        Ok(_) => Err(missing),
        Err(e) => {
            warn!("Schlüssel für die Websuche nicht lesbar: {e}");
            Err(tr!("Der Schlüssel kann nicht gelesen werden: {e}", "Can't read the key: {e}", e = e))
        }
    };
    match web.engine {
        SearchEngine::Wikipedia => Ok(Engine::Wikipedia),
        SearchEngine::Searxng => {
            let url = web.searxng_url.trim();
            if url.is_empty() {
                return Err(tr!("Die Adresse von SearXNG fehlt.", "The SearXNG address is missing.").into());
            }
            let auth = match web.searxng_auth {
                CfgSearxngAuth::None => SearxngAuth::None,
                CfgSearxngAuth::Basic => SearxngAuth::Basic {
                    user: web.searxng_user.trim().to_string(),
                    password: secret(
                        secrets::SEARXNG_SECRET,
                        tr!("Das Passwort für SearXNG fehlt.", "The SearXNG password is missing.").into(),
                    )?,
                },
                CfgSearxngAuth::Header => SearxngAuth::Header {
                    name: web.searxng_header.trim().to_string(),
                    value: secret(
                        secrets::SEARXNG_SECRET,
                        tr!("Der Schlüssel für SearXNG fehlt.", "The SearXNG key is missing.").into(),
                    )?,
                },
            };
            Ok(Engine::Searxng { url: url.to_string(), auth })
        }
        SearchEngine::Brave => secret(
            secrets::BRAVE_API_KEY,
            tr!("Der API-Schlüssel für Brave Search fehlt.", "The Brave Search API key is missing.").into(),
        )
        .map(|key| Engine::Brave { key }),
        SearchEngine::Tavily => secret(
            secrets::TAVILY_API_KEY,
            tr!("Der API-Schlüssel für Tavily fehlt.", "The Tavily API key is missing.").into(),
        )
        .map(|key| Engine::Tavily { key }),
    }
}

/// The search engine as configured. A missing key or address falls back to Wikipedia,
/// which needs neither.
pub fn search_engine(web: &Web) -> Engine {
    configured_engine(web).unwrap_or_else(|why| {
        info!("Suchmaschine {:?} nicht eingerichtet ({why}), suche in Wikipedia", web.engine);
        Engine::Wikipedia
    })
}

/// The web tools for one question; addresses in `allowed` (question, screen text,
/// earlier answers) open without asking.
pub fn web_tools(web: &Web, lang: i18n::Lang, local: bool, allowed: &[&str]) -> WebTools {
    let engine = search_engine(web);
    let cfg = if local { WebConfig::compact(engine, lang.code()) } else { WebConfig::new(engine, lang.code()) };
    let tools = WebTools::new(cfg);
    for text in allowed {
        tools.allow_text(text);
    }
    tools
}

/// What a connection test found.
#[derive(Debug, Clone, PartialEq)]
pub struct Tested {
    pub engine: &'static str,
    pub hits: usize,
    pub took: Duration,
}

impl Tested {
    /// „Verbunden mit SearXNG: 5 Treffer in 0,8 s.“
    pub fn message(&self) -> String {
        let secs = i18n::fixed(self.took.as_secs_f64(), 1);
        match self.hits {
            0 => tr!(
                "Verbunden mit {engine}, aber ohne Treffer ({secs} s). Sucht der Dienst in Websuchmaschinen?",
                "Connected to {engine}, but without results ({secs} s). Does the service search web engines?",
                engine = self.engine,
                secs = secs
            ),
            1 => tr!(
                "Verbunden mit {engine}: 1 Treffer in {secs} s.",
                "Connected to {engine}: 1 result in {secs} s.",
                engine = self.engine,
                secs = secs
            ),
            n => tr!(
                "Verbunden mit {engine}: {n} Treffer in {secs} s.",
                "Connected to {engine}: {n} results in {secs} s.",
                engine = self.engine,
                n = n,
                secs = secs
            ),
        }
    }
}

/// One search with the engine as configured: whether address, login and key work.
/// Blocks for up to the search timeout; run it off the UI thread.
pub fn test(web: &Web, opts: &SearchOptions) -> Result<Tested, String> {
    let engine = configured_engine(web)?;
    let lang = i18n::lang().code();
    let started = Instant::now();
    let hits = emberwick_net::web::search::search(&engine, "Wikipedia", lang, opts).map_err(|e| explain(&engine, e))?;
    let tested = Tested { engine: engine.name(), hits: hits.len(), took: started.elapsed() };
    info!("Websuche getestet: {} mit {} Treffern in {} ms", tested.engine, tested.hits, tested.took.as_millis());
    Ok(tested)
}

/// What a failed test means, in words the settings page can show. The system's own
/// text of a connection error says nothing about what to check.
fn explain(engine: &Engine, e: WebError) -> String {
    match (engine, &e) {
        (Engine::Searxng { url, .. }, WebError::Network(detail)) => {
            info!("Websuche-Test: keine Verbindung zu SearXNG: {detail}");
            tr!(
                "Keine Verbindung zu {url}. Stimmt die Adresse, und läuft SearXNG dort?",
                "No connection to {url}. Is the address right, and does SearXNG run there?",
                url = url
            )
        }
        (Engine::Searxng { .. }, WebError::Json(_) | WebError::Status(404)) => {
            info!("Websuche-Test: unerwartete Antwort: {e}");
            tr!(
                "Die Antwort ist kein Suchergebnis von SearXNG. Stimmt die Adresse (ohne /search)?",
                "The answer isn't a SearXNG search result. Is the address right (without /search)?"
            )
            .to_string()
        }
        (_, WebError::Network(detail)) => {
            info!("Websuche-Test: keine Verbindung zu {}: {detail}", engine.name());
            tr!(
                "Keine Verbindung zu {engine}. Ist der Computer online?",
                "No connection to {engine}. Is the computer online?",
                engine = engine.name()
            )
        }
        _ => e.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_net::web::Endpoints;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[test]
    fn web_research_picks_the_engine() {
        let mut web = Web::default();
        assert_eq!(search_engine(&web), Engine::Wikipedia);
        web.engine = SearchEngine::Searxng;
        assert_eq!(search_engine(&web), Engine::Wikipedia, "no address yet");
        assert!(configured_engine(&web).unwrap_err().contains("Adresse") || i18n::lang() == i18n::Lang::En);
        web.searxng_url = " https://suche.example.org ".into();
        assert_eq!(
            search_engine(&web),
            Engine::Searxng { url: "https://suche.example.org".into(), auth: SearxngAuth::None }
        );
    }

    /// A SearXNG stand-in that answers one search with two results.
    fn searxng(status: &'static str, body: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        std::thread::spawn(move || {
            if let Ok((mut s, _)) = listener.accept() {
                let mut buf = [0u8; 4096];
                let _ = s.read(&mut buf);
                let _ = write!(
                    s,
                    "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        format!("http://127.0.0.1:{port}")
    }

    fn opts() -> SearchOptions {
        SearchOptions { timeout: Duration::from_secs(5), endpoints: Endpoints::default(), ..SearchOptions::default() }
    }

    #[test]
    fn the_connection_test_counts_results_and_names_problems() {
        let _de = i18n::scoped(i18n::Lang::De);
        let mut web = Web { engine: SearchEngine::Searxng, ..Web::default() };
        assert_eq!(test(&web, &opts()).unwrap_err(), "Die Adresse von SearXNG fehlt.");

        web.searxng_url = searxng(
            "200 OK",
            r#"{"results":[{"title":"A","url":"https://a.example/","content":"x"},{"title":"B","url":"https://b.example/","content":"y"}]}"#,
        );
        let t = test(&web, &opts()).unwrap();
        assert_eq!((t.engine, t.hits), ("SearXNG", 2));
        assert!(t.message().starts_with("Verbunden mit SearXNG: 2 Treffer in "), "{}", t.message());

        web.searxng_url = searxng("403 Forbidden", "{}");
        let e = test(&web, &opts()).unwrap_err();
        assert!(e.contains("search.formats") || e.contains("abgelehnt"), "{e}");

        // A web page instead of SearXNG's JSON, and nobody listening.
        web.searxng_url = searxng("200 OK", "<html>Willkommen</html>");
        let e = test(&web, &opts()).unwrap_err();
        assert!(e.starts_with("Die Antwort ist kein Suchergebnis von SearXNG"), "{e}");
        let closed = TcpListener::bind("127.0.0.1:0").unwrap();
        web.searxng_url = format!("http://{}", closed.local_addr().unwrap());
        drop(closed);
        let e = test(&web, &opts()).unwrap_err();
        assert!(e.starts_with("Keine Verbindung zu http://127.0.0.1:"), "{e}");
        assert!(e.ends_with("läuft SearXNG dort?"), "{e}");
    }
}
