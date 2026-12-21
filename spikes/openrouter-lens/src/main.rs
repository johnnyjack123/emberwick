//! Manual test CLI for the spike. Argument parsing is hand-rolled to keep
//! the binary size representative of the library alone.

use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

use openrouter_lens::chat::{
    ChatRequest, ChatStreamDecoder, DataCollection, Message, ReasoningOpts, Role, StreamEvent, StreamSummary,
};
use openrouter_lens::client::{CancelToken, ClientConfig, OpenRouter, build_agent};
use openrouter_lens::image::{self, ImageLimits};
use openrouter_lens::{lens, testimage, win};

use windows::Win32::Foundation::TRUE;
use windows::Win32::System::Console::{
    CONSOLE_MODE, ENABLE_VIRTUAL_TERMINAL_PROCESSING, GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, SetConsoleCtrlHandler,
    SetConsoleMode,
};
use windows::core::BOOL;

const DEFAULT_MODEL: &str = "deepseek/deepseek-v4.1-flash";
const BROWSER_UA: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/143.0.0.0 Safari/537.36";

const USAGE: &str = r#"openrouter-lens <command> [options]

OpenRouter
  models [--filter TEXT | --all] [--mem]      list models (public endpoint, no key)
  chat "<prompt>" [--model ID] [--image PATH] [--system TEXT] [--temperature F]
       [--max-tokens N] [--reasoning max|high|low|none] [--hide-reasoning]
       [--zdr] [--allow-data-collection] [--cancel-after SECS]
       [--record FILE] [--dry-run] [--mem]    stream a chat (needs OPENROUTER_API_KEY)
  replay FILE                                 decode a recorded SSE stream offline

Images
  make-test-image OUT.png [--width W] [--height H]
  encode-image IN [--lens] [--out OUT.jpg]    show what would be sent
  bench-encode [--width W] [--height H] [--lens] [--quality F] [--chroma 420|444] [--out OUT.jpg]
                                              encode an in-memory BGRA frame like a capture

Google Lens
  browser-info                                default browser and launch command
  lens-probe IMAGE                            direct POSTs to the Lens endpoint
  lens-html IMAGE [--out FILE] [--hl de]      write the handoff page only
  lens-open IMAGE [--via file|server] [--hl de] [--keep-secs N] [--no-launch]
                                              full handoff in the default browser
  open-html FILE                              open an existing page with the https handler
"#;

static CANCEL: OnceLock<CancelToken> = OnceLock::new();

unsafe extern "system" fn on_ctrl(_ctrl: u32) -> BOOL {
    if let Some(t) = CANCEL.get() {
        cancel_and_bail(t);
    }
    TRUE
}

/// Cancels, then exits if the worker has not returned within 2 s. On Windows
/// a blocked recv only wakes at the next server write, and while a model
/// queues that can take a while; process exit closes the socket for sure.
fn cancel_and_bail(t: &CancelToken) {
    t.cancel();
    std::thread::spawn(|| {
        std::thread::sleep(Duration::from_secs(2));
        eprintln!("\n[cancelled; exiting without waiting for the server]");
        std::process::exit(130);
    });
}

struct Args {
    pos: Vec<String>,
    opts: Vec<(String, Option<String>)>,
}

impl Args {
    fn parse(raw: Vec<String>) -> Args {
        const FLAGS: &[&str] = &["--all", "--mem", "--hide-reasoning", "--zdr", "--allow-data-collection", "--dry-run", "--lens", "--no-launch"];
        let mut pos = Vec::new();
        let mut opts = Vec::new();
        let mut it = raw.into_iter();
        while let Some(a) = it.next() {
            if a.starts_with("--") {
                if FLAGS.contains(&a.as_str()) {
                    opts.push((a, None));
                } else {
                    let v = it.next();
                    opts.push((a, v));
                }
            } else {
                pos.push(a);
            }
        }
        Args { pos, opts }
    }
    fn get(&self, k: &str) -> Option<&str> {
        self.opts.iter().rev().find(|(n, _)| n == k).and_then(|(_, v)| v.as_deref())
    }
    fn has(&self, k: &str) -> bool {
        self.opts.iter().any(|(n, _)| n == k)
    }
    fn num<T: std::str::FromStr>(&self, k: &str) -> Option<T> {
        self.get(k).and_then(|v| v.parse().ok())
    }
}

fn main() {
    let raw: Vec<String> = std::env::args().skip(1).collect();
    if raw.is_empty() || raw[0] == "-h" || raw[0] == "--help" {
        print!("{USAGE}");
        return;
    }
    enable_vt();
    let cmd = raw[0].clone();
    let args = Args::parse(raw[1..].to_vec());
    let r = match cmd.as_str() {
        "models" => cmd_models(&args),
        "chat" => cmd_chat(&args),
        "replay" => cmd_replay(&args),
        "make-test-image" => cmd_make_test_image(&args),
        "encode-image" => cmd_encode_image(&args),
        "bench-encode" => cmd_bench_encode(&args),
        "browser-info" => cmd_browser_info(),
        "lens-probe" => cmd_lens_probe(&args),
        "lens-html" => cmd_lens_html(&args),
        "lens-open" => cmd_lens_open(&args),
        "open-html" => cmd_open_html(&args),
        _ => Err(format!("unknown command `{cmd}`\n\n{USAGE}").into()),
    };
    if let Err(e) = r {
        eprintln!("error: {e}");
        std::process::exit(1);
    }
}

type R = std::result::Result<(), Box<dyn std::error::Error>>;

fn enable_vt() {
    unsafe {
        if let Ok(h) = GetStdHandle(STD_ERROR_HANDLE) {
            let mut mode = CONSOLE_MODE::default();
            if GetConsoleMode(h, &mut mode).is_ok() {
                let _ = SetConsoleMode(h, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING);
            }
        }
    }
}

fn print_mem(label: &str) {
    if let Some(m) = win::mem_info() {
        eprintln!("[mem {label}] {m}");
    }
}

// ---------------------------------------------------------------------------

fn cmd_models(a: &Args) -> R {
    print_mem("start");
    let client = OpenRouter::new(ClientConfig::from_env());
    let t = Instant::now();
    let models = client.list_models()?;
    let elapsed = t.elapsed();
    print_mem("after models request");
    let filter = if a.has("--all") { String::new() } else { a.get("--filter").unwrap_or("deepseek").to_lowercase() };
    let mut shown: Vec<_> = models.iter().filter(|m| m.id.to_lowercase().contains(&filter)).collect();
    shown.sort_by(|x, y| x.id.cmp(&y.id));
    println!("{} models total, {} match `{}` ({} ms)\n", models.len(), shown.len(), filter, elapsed.as_millis());
    println!("{:<44} {:>9} {:<11} {:>9} {:>9}  reasoning", "id", "context", "input", "$/M in", "$/M out");
    for m in shown {
        let price = |v: Option<f64>| v.map(|x| format!("{x:.4}")).unwrap_or_else(|| "var".into());
        let reasoning = m
            .reasoning
            .as_ref()
            .filter(|r| !r.supported_efforts.is_empty())
            .map(|r| format!("{} (default {})", r.supported_efforts.join("/"), r.default_effort.as_deref().unwrap_or("-")))
            .unwrap_or_else(|| if m.supports_param("reasoning") { "yes".into() } else { "-".into() });
        let alias = m.alias_target.as_ref().map(|t| format!("  -> {}", t.slug)).unwrap_or_default();
        println!(
            "{:<44} {:>9} {:<11} {:>9} {:>9}  {}{}",
            m.id,
            m.context_length.map(|c| c.to_string()).unwrap_or_default(),
            m.architecture.input_modalities.join("+"),
            price(m.prompt_per_mtok()),
            price(m.completion_per_mtok()),
            reasoning,
            alias
        );
    }
    drop(models);
    if a.has("--mem") {
        print_mem("end");
    }
    Ok(())
}

fn cmd_chat(a: &Args) -> R {
    let prompt = a.pos.first().ok_or("missing prompt")?;
    let model = a.get("--model").unwrap_or(DEFAULT_MODEL).to_string();
    let mut req = ChatRequest::new(model.clone());
    if let Some(s) = a.get("--system") {
        req.messages.push(Message::text(Role::System, s));
    }
    match a.get("--image") {
        Some(p) => {
            let t = Instant::now();
            let img = image::encode_file(Path::new(p), &ImageLimits::LLM)?;
            eprintln!(
                "[image] {}x{} -> {}x{} JPEG, {} KB ({} KB base64) in {} ms",
                img.src_width,
                img.src_height,
                img.width,
                img.height,
                img.bytes.len() / 1024,
                img.bytes.len().div_ceil(3) * 4 / 1024,
                t.elapsed().as_millis()
            );
            req.messages.push(Message::user_with_image(prompt.as_str(), img.data_url()));
        }
        None => req.messages.push(Message::text(Role::User, prompt.as_str())),
    }
    req.temperature = a.num("--temperature");
    req.max_tokens = a.num("--max-tokens");
    if let Some(e) = a.get("--reasoning") {
        req.reasoning = Some(ReasoningOpts { effort: Some(e.into()), ..Default::default() });
    }
    if a.has("--hide-reasoning") {
        req.reasoning.get_or_insert_with(Default::default).exclude = Some(true);
    }
    if a.has("--zdr") {
        req.provider.zdr = Some(true);
    }
    if a.has("--allow-data-collection") {
        req.provider.data_collection = Some(DataCollection::Allow);
    }

    if a.has("--dry-run") {
        let mut v: serde_json::Value = serde_json::from_slice(&req.to_json())?;
        // Keep the console readable; the image is the bulk of the body.
        if let Some(msgs) = v["messages"].as_array_mut() {
            for m in msgs {
                if let Some(parts) = m["content"].as_array_mut() {
                    for p in parts {
                        if let Some(u) = p["image_url"]["url"].as_str() {
                            let short = format!("{}... ({} chars)", &u[..u.len().min(40)], u.len());
                            p["image_url"]["url"] = short.into();
                        }
                    }
                }
            }
        }
        println!("POST https://openrouter.ai/api/v1/chat/completions\n{}", serde_json::to_string_pretty(&v)?);
        return Ok(());
    }

    let client = OpenRouter::new(ClientConfig::from_env());
    let cancel = CANCEL.get_or_init(CancelToken::new).clone();
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(on_ctrl), true);
    }
    if let Some(secs) = a.num::<f64>("--cancel-after") {
        let c = cancel.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs_f64(secs));
            eprintln!("\n[cancel after {secs} s]");
            cancel_and_bail(&c);
        });
    }
    let mut record = match a.get("--record") {
        Some(p) => Some(std::fs::File::create(p)?),
        None => None,
    };
    let t0 = Instant::now();
    let mut first_token: Option<Duration> = None;
    let mut in_reasoning = false;
    let mut out = std::io::stdout().lock();
    let summary = client.chat_stream_tapped(
        &req,
        &cancel,
        &mut |bytes| {
            if let Some(f) = record.as_mut() {
                let _ = f.write_all(bytes);
            }
        },
        &mut |ev| match ev {
            StreamEvent::Started { provider, model, .. } => {
                eprintln!("[started] model {} via {}", model.as_deref().unwrap_or("?"), provider.as_deref().unwrap_or("?"));
            }
            StreamEvent::KeepAlive(_) => {}
            StreamEvent::Reasoning(r) => {
                first_token.get_or_insert(t0.elapsed());
                if !in_reasoning {
                    eprint!("\x1b[2m[reasoning] ");
                    in_reasoning = true;
                }
                eprint!("{r}");
            }
            StreamEvent::Content(c) => {
                first_token.get_or_insert(t0.elapsed());
                if in_reasoning {
                    eprintln!("\x1b[0m");
                    in_reasoning = false;
                }
                let _ = out.write_all(c.as_bytes());
                let _ = out.flush();
            }
            StreamEvent::Error(e) => eprintln!("\n[stream error] {e}"),
            StreamEvent::Malformed(d) => eprintln!("\n[malformed] {}", &d[..d.len().min(200)]),
            StreamEvent::Finish { .. } | StreamEvent::Usage(_) | StreamEvent::Done => {}
        },
    );
    if in_reasoning {
        eprint!("\x1b[0m");
    }
    println!();
    let summary = summary?;
    print_summary(&summary, t0.elapsed(), first_token);
    if a.has("--mem") {
        print_mem("end");
    }
    if !summary.is_success() {
        std::process::exit(2);
    }
    Ok(())
}

fn print_summary(s: &StreamSummary, total: Duration, first: Option<Duration>) {
    eprintln!("---");
    eprintln!(
        "end: {:?} · finish: {} · provider: {} · model: {}",
        s.end,
        s.finish_reason.as_deref().unwrap_or("-"),
        s.provider.as_deref().unwrap_or("-"),
        s.model.as_deref().unwrap_or("-")
    );
    if let Some(u) = &s.usage {
        let n = |v: Option<u64>| v.map(|x| x.to_string()).unwrap_or_else(|| "-".into());
        eprintln!(
            "tokens: prompt {} (cached {}) · completion {} (reasoning {}) · total {}",
            n(u.prompt_tokens),
            n(u.cached_tokens()),
            n(u.completion_tokens),
            n(u.reasoning_tokens()),
            n(u.total_tokens)
        );
        match u.cost {
            Some(c) => eprintln!("cost: ${c:.6} ({:.4} ct)", c * 100.0),
            None => eprintln!("cost: -"),
        }
    } else {
        eprintln!("usage: not received");
    }
    let ttft = first.map(|d| format!("{} ms", d.as_millis())).unwrap_or_else(|| "-".into());
    eprintln!(
        "time: first token {ttft} · total {} ms · keep-alives {} · chars answer {} / reasoning {}",
        total.as_millis(),
        s.keepalives,
        s.content_chars,
        s.reasoning_chars
    );
    if let Some(e) = &s.error {
        eprintln!("error: {e}");
    }
}

fn cmd_replay(a: &Args) -> R {
    let path = a.pos.first().ok_or("missing file")?;
    let data = std::fs::read(path)?;
    let mut dec = ChatStreamDecoder::new();
    let mut out = std::io::stdout().lock();
    let mut sink = |ev: StreamEvent| match ev {
        StreamEvent::Content(c) => {
            let _ = out.write_all(c.as_bytes());
        }
        StreamEvent::Reasoning(r) => eprint!("\x1b[2m{r}\x1b[0m"),
        other => eprintln!("\n[{other:?}]"),
    };
    // Odd chunk size on purpose: exercises line and UTF-8 splits.
    for c in data.chunks(7) {
        dec.feed(c, &mut sink)?;
    }
    dec.finish(&mut sink);
    println!();
    print_summary(&dec.summary, Duration::ZERO, None);
    Ok(())
}

fn cmd_make_test_image(a: &Args) -> R {
    let out = a.pos.first().ok_or("missing output path")?;
    let w = a.num("--width").unwrap_or(1600u32);
    let h = a.num("--height").unwrap_or(900u32);
    let px = testimage::render(w, h)?;
    let png = image::encode_png_bgra(&px, w, h, w * 4)?;
    std::fs::write(out, &png)?;
    println!("wrote {out} ({w}x{h}, {} KB)", png.len() / 1024);
    Ok(())
}

fn cmd_encode_image(a: &Args) -> R {
    let inp = a.pos.first().ok_or("missing input")?;
    let lim = if a.has("--lens") { ImageLimits::LENS } else { ImageLimits::LLM };
    let t = Instant::now();
    let img = image::encode_file(Path::new(inp), &lim)?;
    let ms = t.elapsed().as_millis();
    println!(
        "{}x{} -> {}x{} ({:?}), JPEG {} KB, data URL {} KB, {} ms",
        img.src_width,
        img.src_height,
        img.width,
        img.height,
        lim,
        img.bytes.len() / 1024,
        img.data_url().len() / 1024,
        ms
    );
    if let Some(o) = a.get("--out") {
        std::fs::write(o, &img.bytes)?;
        println!("wrote {o}");
    }
    print_mem("end");
    Ok(())
}

fn cmd_browser_info() -> R {
    let b = lens::default_browser();
    println!("https UserChoice ProgId : {}", b.https_progid.as_deref().unwrap_or("-"));
    println!("https command (shell)   : {}", b.https_command.as_deref().unwrap_or("-"));
    if let Some(p) = &b.https_progid {
        println!("HKCR\\{p}\\shell\\open\\command : {}", lens::progid_command(p).as_deref().unwrap_or("-"));
    }
    println!(".html UserChoice ProgId : {}", b.html_progid.as_deref().unwrap_or("-"));
    println!(".html command (shell)   : {}", b.html_command.as_deref().unwrap_or("-"));
    println!("browser family          : {}", b.family());
    let sample = lens::file_url(&lens::handoff_dir().join("lens-example.html"));
    if let Some((exe, t)) = b.https_command.as_deref().and_then(lens::split_command) {
        println!("would launch            : \"{exe}\" {}", lens::fill_args(&t, &sample));
    }
    Ok(())
}

fn cmd_lens_probe(a: &Args) -> R {
    let path = a.pos.first().ok_or("missing image")?;
    let img = image::encode_file(Path::new(path), &ImageLimits::LENS)?;
    println!("image: {}x{} JPEG {} KB (synthetic test image expected)\n", img.width, img.height, img.bytes.len() / 1024);
    let agent = build_agent(Duration::from_secs(15), Duration::from_secs(30), Some(Duration::from_secs(30)), 0);
    let dims = format!("{},{}", img.width, img.height);

    struct Variant<'a> {
        label: &'a str,
        url: String,
        ua: &'a str,
        origin: Option<&'a str>,
        fields: Vec<(&'a str, &'a str)>,
    }
    let variants = vec![
        Variant { label: "bare URL, browser UA", url: lens::UPLOAD_URL.into(), ua: BROWSER_UA, origin: None, fields: vec![] },
        Variant {
            label: "hl=de&re=df&st&ep, browser UA",
            url: lens::upload_url(Some("de"), None),
            ua: BROWSER_UA,
            origin: None,
            fields: vec![],
        },
        Variant {
            label: "same + Origin: null (as sent from a file:// page)",
            url: lens::upload_url(Some("de"), None),
            ua: BROWSER_UA,
            origin: Some("null"),
            fields: vec![],
        },
        Variant {
            label: "same + Origin: http://127.0.0.1:50000 (localhost page)",
            url: lens::upload_url(Some("de"), None),
            ua: BROWSER_UA,
            origin: Some("http://127.0.0.1:50000"),
            fields: vec![],
        },
        Variant {
            label: "same + Origin: https://example.com (any other site)",
            url: lens::upload_url(Some("de"), None),
            ua: BROWSER_UA,
            origin: Some("https://example.com"),
            fields: vec![],
        },
        Variant {
            label: "same + vpw/vph + processed_image_dimensions",
            url: lens::upload_url(Some("de"), Some((1440, 900))),
            ua: BROWSER_UA,
            origin: Some("null"),
            fields: vec![("processed_image_dimensions", dims.as_str())],
        },
        Variant {
            label: "non-browser User-Agent",
            url: lens::upload_url(Some("de"), None),
            ua: "lens-assistant-probe/0.1",
            origin: None,
            fields: vec![],
        },
    ];
    let mut follow: Option<String> = None;
    for v in &variants {
        let (ct, body) = lens::multipart(&v.fields, "encoded_image", "image.jpg", "image/jpeg", &img.bytes);
        let mut rb = agent
            .post(&v.url)
            .header("User-Agent", v.ua)
            .header("Content-Type", &ct)
            .header("Accept", "text/html,application/xhtml+xml")
            .header("Accept-Language", "de-DE,de;q=0.9,en;q=0.8");
        if let Some(o) = v.origin {
            rb = rb.header("Origin", o);
        }
        let t = Instant::now();
        match rb.send(&body[..]) {
            Ok(resp) => {
                let s = lens::snapshot(resp, t);
                print_snapshot(v.label, &v.url, &s);
                if follow.is_none() && v.origin == Some("null") {
                    follow = s.location.clone().or_else(|| s.body_urls.first().cloned());
                }
            }
            Err(e) => println!("== {}\n   POST {}\n   error: {e}\n", v.label, v.url),
        }
    }
    if let Some(mut url) = follow {
        if url.starts_with('/') {
            url = format!("https://lens.google.com{url}");
        }
        let t = Instant::now();
        match agent.get(&url).header("User-Agent", BROWSER_UA).header("Accept-Language", "de-DE,de;q=0.9").call() {
            Ok(resp) => print_snapshot("follow redirect target with GET (no cookies)", &url, &lens::snapshot(resp, t)),
            Err(e) => println!("follow {url}: {e}"),
        }
    }
    Ok(())
}

fn print_snapshot(label: &str, url: &str, s: &lens::Snapshot) {
    println!("== {label}");
    println!("   {url}");
    println!("   status {} in {} ms, content-type {}", s.status, s.elapsed_ms, s.content_type.as_deref().unwrap_or("-"));
    if let Some(l) = &s.location {
        println!("   location: {l}");
    }
    if let Some(t) = &s.title {
        println!("   title: {t}");
    }
    for u in &s.body_urls {
        println!("   url in body: {u}");
    }
    println!("   body {} bytes, cookies set: {}\n", s.body_len, if s.cookie_names.is_empty() { "-".into() } else { s.cookie_names.join(", ") });
}

fn lens_page(a: &Args) -> std::result::Result<String, Box<dyn std::error::Error>> {
    let path = a.pos.first().ok_or("missing image")?;
    let img = image::encode_file(Path::new(path), &ImageLimits::LENS)?;
    let action = lens::upload_url(Some(a.get("--hl").unwrap_or("de")), None);
    let html = lens::handoff_html(&img.bytes, img.mime, &action);
    eprintln!("[lens] image {}x{} JPEG {} KB, page {} KB", img.width, img.height, img.bytes.len() / 1024, html.len() / 1024);
    Ok(html)
}

fn cmd_lens_html(a: &Args) -> R {
    let html = lens_page(a)?;
    let out = PathBuf::from(a.get("--out").unwrap_or("out/lens_handoff_test.html"));
    if let Some(dir) = out.parent().filter(|d| !d.as_os_str().is_empty()) {
        std::fs::create_dir_all(dir)?;
    }
    std::fs::write(&out, html)?;
    let abs = std::fs::canonicalize(&out)?;
    println!("wrote {}\nfile URL: {}", out.display(), lens::file_url(&abs));
    Ok(())
}

fn cmd_open_html(a: &Args) -> R {
    let p = std::fs::canonicalize(a.pos.first().ok_or("missing file")?)?;
    let url = lens::file_url(&p);
    let l = lens::open_with_https_handler(&url, &lens::default_browser())?;
    println!("launched via {}: {} {}", l.method, l.exe.unwrap_or_default(), l.args.unwrap_or_default());
    Ok(())
}

fn cmd_lens_open(a: &Args) -> R {
    let html = lens_page(a)?;
    let info = lens::default_browser();
    eprintln!("[lens] default browser: {} ({})", info.https_progid.as_deref().unwrap_or("?"), info.family());
    match a.get("--via").unwrap_or("file") {
        "file" => {
            let removed = lens::cleanup_stale(Duration::from_secs(120));
            let path = lens::write_handoff_file(&html)?;
            drop(html);
            let url = lens::file_url(&path);
            launch(a, &url, &info)?;
            let keep = a.num("--keep-secs").unwrap_or(20u64);
            eprintln!("[lens] {} stale file(s) removed; deleting {} in {keep} s", removed, path.display());
            std::thread::sleep(Duration::from_secs(keep));
            std::fs::remove_file(&path)?;
            eprintln!("[lens] temp file deleted");
        }
        "server" => {
            let srv = lens::OneShotServer::bind()?;
            let url = srv.url.clone();
            // The socket is already listening, so the browser's request waits
            // in the backlog even if it is faster than serve().
            launch(a, &url, &info)?;
            let ok = srv.serve(html, Duration::from_secs(a.num("--keep-secs").unwrap_or(30u64)))?;
            eprintln!("[lens] page {}", if ok { "delivered, server closed" } else { "NOT fetched before timeout" });
        }
        other => return Err(format!("--via must be file or server, not {other}").into()),
    }
    print_mem("end");
    Ok(())
}

/// `--no-launch` prints what would run, for checking the handoff without a
/// browser (fetch the server URL with curl, or open the file by hand).
fn launch(a: &Args, url: &str, info: &lens::BrowserInfo) -> R {
    if a.has("--no-launch") {
        let cmd = info
            .https_command
            .as_deref()
            .and_then(lens::split_command)
            .map(|(exe, t)| format!("\"{exe}\" {}", lens::fill_args(&t, url)))
            .unwrap_or_else(|| format!("(ShellExecute) {url}"));
        eprintln!("[lens] --no-launch, would run: {cmd}");
        eprintln!("[lens] URL: {url}");
        return Ok(());
    }
    let l = lens::open_with_https_handler(url, info)?;
    eprintln!("[lens] launched via {}: {} {}", l.method, l.exe.unwrap_or_default(), l.args.unwrap_or_default());
    Ok(())
}

/// Mimics the real app: a BGRA frame already in memory (as from screen
/// capture) is scaled and JPEG-encoded. Reports time, size and the RAM the
/// encode itself adds on top of the frame.
fn cmd_bench_encode(a: &Args) -> R {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let w = a.num("--width").unwrap_or(2880u32);
    let h = a.num("--height").unwrap_or(1800u32);
    let mut lim = if a.has("--lens") { ImageLimits::LENS } else { ImageLimits::LLM };
    if let Some(q) = a.num("--quality") {
        lim.jpeg_quality = q;
    }
    if let Some(c) = a.get("--chroma") {
        lim.chroma_444 = c == "444";
    }
    let px = testimage::render(w, h)?;
    let base = win::mem_info().map(|m| m.private_bytes).unwrap_or(0);
    // Peak counters cannot be reset and the GDI render already set them, so
    // a sampler thread tracks the maximum during the encodes only.
    let peak = Arc::new(AtomicUsize::new(base));
    let run = Arc::new(AtomicBool::new(true));
    let sampler = {
        let (peak, run) = (peak.clone(), run.clone());
        std::thread::spawn(move || {
            while run.load(Ordering::Relaxed) {
                if let Some(m) = win::mem_info() {
                    peak.fetch_max(m.private_bytes, Ordering::Relaxed);
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        })
    };
    let mut times = Vec::new();
    let mut last = None;
    for _ in 0..5 {
        let t = Instant::now();
        last = Some(image::encode_bgra(&px, w, h, w * 4, &lim)?);
        times.push(t.elapsed().as_secs_f64() * 1000.0);
    }
    run.store(false, Ordering::Relaxed);
    let _ = sampler.join();
    let img = last.unwrap();
    if let Some(o) = a.get("--out") {
        std::fs::write(o, &img.bytes)?;
    }
    times.sort_by(|x, y| x.partial_cmp(y).unwrap());
    let mb = |x: usize| x as f64 / 1048576.0;
    println!(
        "{w}x{h} BGRA -> {}x{} JPEG {} KB (q {:.2}, 4:4:4 {}), median {:.1} ms, min {:.1} ms",
        img.width,
        img.height,
        img.bytes.len() / 1024,
        lim.jpeg_quality,
        lim.chroma_444,
        times[2],
        times[0]
    );
    println!(
        "frame {:.1} MB; private before encode {:.1} MB, sampled peak during encode +{:.1} MB",
        mb((w * h * 4) as usize),
        mb(base),
        mb(peak.load(Ordering::Relaxed).saturating_sub(base))
    );
    Ok(())
}
