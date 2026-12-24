//! Streams one chat answer, like the assistant pill does.
//!
//! ```text
//! $env:OPENROUTER_API_KEY = "..."
//! cargo run -p emberwick-net --example chat -- "Frage" [--model ID] [--image bild.png] [--reasoning low|none|high]
//!     [--base http://127.0.0.1:5273/v1] [--web] [--compact] [--text-tools] [--rounds N]
//! ```
//!
//! `--base` talks to an OpenAI-compatible server instead of OpenRouter (no
//! key needed); `--web` adds the web tools with Wikipedia search,
//! `--text-tools` asks for them in plain text instead of tool calling.
//! The key comes from the environment here only; the app passes it in from
//! the Windows credential store.

use std::path::Path;
use std::sync::Arc;
use std::time::Instant;

use emberwick_net::image::encode_file;
use emberwick_net::provider::ProviderKind;
use emberwick_net::web::{Engine, WebConfig, WebTools};
use emberwick_net::{
    ApiKey, ChatEvent, ChatRequest, ChatSession, Client, ClientConfig, ImageLimits, Message, ModelCatalog, ReasoningOpts,
    SessionOptions, ToolMode,
};

const DEFAULT_MODEL: &str = "deepseek/deepseek-v4.1-flash";

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let opt = |name: &str| args.iter().position(|a| a == name).and_then(|i| args.get(i + 1)).cloned();
    let Some(prompt) = args.first().filter(|a| !a.starts_with("--")).cloned() else {
        eprintln!("Aufruf: chat \"Frage\" [--model ID] [--image bild.png] [--reasoning low|none|high]");
        std::process::exit(2);
    };
    let client = match opt("--base") {
        Some(base) => Client::new(ClientConfig::for_service(ProviderKind::OpenAiCompatible, &base, None)),
        None => {
            let Some(key) = std::env::var("OPENROUTER_API_KEY").ok().and_then(ApiKey::new) else {
                eprintln!("Es ist kein API-Schlüssel hinterlegt.");
                eprintln!("Für dieses Beispiel OPENROUTER_API_KEY setzen.");
                std::process::exit(1);
            };
            Client::new(ClientConfig::with_key(key))
        }
    };
    let model = opt("--model").unwrap_or_else(|| DEFAULT_MODEL.into());

    let mut request = ChatRequest::new(&model);
    if opt("--base").is_none() {
        request.reasoning = Some(ReasoningOpts::effort(opt("--reasoning").unwrap_or_else(|| "low".into())));
    }
    request.messages.push(Message::system("Antworte knapp auf Deutsch, in Markdown."));
    match opt("--image") {
        Some(path) => {
            // The image named here, and a cache folder of its own, nothing else.
            use emberwick_core::files::{self, Perms};
            files::init(files::Role::Tool);
            let cache = emberwick_core::paths::temp_dir().join("example-cache");
            let _cache = files::grant_dir(&cache, Perms::READ | Perms::CREATE | Perms::MODIFY)
                .unwrap_or_else(|e| fail(e.to_string()));
            let _image = files::grant_read(&path).unwrap_or_else(|e| fail(e.to_string()));
            match ModelCatalog::load(&client, &cache, ModelCatalog::MAX_AGE).map(|c| c.accepts_images(&model)) {
                Ok(Some(false)) => fail(format!("{model} nimmt keine Bilder an.")),
                Ok(None) => eprintln!("Hinweis: {model} steht nicht in der Modellliste."),
                Ok(Some(true)) => {}
                Err(e) => eprintln!("Hinweis: Modellliste nicht verfügbar: {e}"),
            }
            let image = encode_file(Path::new(&path), &ImageLimits::LLM).unwrap_or_else(|e| fail(e.to_string()));
            eprintln!("[Bild {}×{}, {} KB]", image.width, image.height, image.bytes.len() / 1024);
            request.messages.push(Message::user_with_image(prompt.as_str(), &image));
        }
        None => request.messages.push(Message::user(prompt.as_str())),
    }

    let mut options = SessionOptions::default();
    if args.iter().any(|a| a == "--web") {
        let cfg = if args.iter().any(|a| a == "--compact") {
            WebConfig::compact(Engine::Wikipedia, "de")
        } else {
            WebConfig::new(Engine::Wikipedia, "de")
        };
        let tools = WebTools::new(cfg);
        tools.allow_text(&prompt);
        options.tools = Some(Arc::new(tools));
        if args.iter().any(|a| a == "--text-tools") {
            options.mode = Some(ToolMode::Text);
        }
        options.max_rounds = opt("--rounds").and_then(|r| r.parse().ok());
    }
    let started = Instant::now();
    let session = ChatSession::start_with(&client, request, options, None);
    let mut thinking = false;
    // A real UI polls `try_recv` from its event loop; a console can block.
    while let Ok(event) = session.events().recv() {
        match event {
            ChatEvent::Started { model, provider } => eprintln!(
                "[{} über {}, erste Antwort nach {} ms]",
                model.unwrap_or_default(),
                provider.unwrap_or_default(),
                started.elapsed().as_millis()
            ),
            ChatEvent::Reasoning(r) => {
                thinking = true;
                eprint!("\x1b[2m{r}\x1b[0m");
            }
            ChatEvent::Content(c) => {
                if std::mem::take(&mut thinking) {
                    eprintln!();
                }
                print!("{c}");
                use std::io::Write;
                let _ = std::io::stdout().flush();
            }
            ChatEvent::Usage(u) => eprintln!(
                "\n[{} Token rein, {} raus, Kosten {}]",
                u.prompt_tokens.unwrap_or(0),
                u.completion_tokens.unwrap_or(0),
                u.cost.map_or("?".into(), |c| format!("{c:.6} $"))
            ),
            ChatEvent::Error(e) => eprintln!("\nFehler: {e}"),
            ChatEvent::Status(s) => eprintln!("[{s} nach {} ms]", started.elapsed().as_millis()),
            ChatEvent::Source(s) => eprintln!("[Quelle: {} {}]", s.title, s.url),
            ChatEvent::Confirm { id, url } => {
                eprintln!("[Modell will {url} öffnen: abgelehnt]");
                session.confirm(id, false);
            }
            ChatEvent::ToolTurn(t) => eprintln!("[Werkzeugrunde mit {} Nachrichten]", t.len()),
            ChatEvent::Done(summary) => {
                eprintln!("[fertig nach {} ms: {:?}]", started.elapsed().as_millis(), summary.end);
                std::process::exit(if summary.is_success() { 0 } else { 1 });
            }
        }
    }
}

fn fail(msg: String) -> ! {
    eprintln!("{msg}");
    std::process::exit(1);
}
