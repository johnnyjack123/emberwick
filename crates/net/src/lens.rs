//! Google Lens handoff.
//!
//! There is no public Lens API. The browser itself uploads the image so the
//! results open with the user's own Google session: a generated page puts
//! the image into a file input and auto-submits a multipart form to
//! `lens.google.com/v3/upload`.
//!
//! Lens rejects uploads whose `Origin` is a real foreign origin (403, also
//! for `http://127.0.0.1`) and accepts `Origin: null` (measured 2026-12-21).
//! Both delivery paths below therefore make the page's origin opaque.
//!
//! Two ways to get that page into the default browser:
//! * `file://` ([`LensMode::File`]): write a temp HTML file and start the
//!   https handler with its file URL. File pages have an opaque origin
//!   already. No server, but the file must outlive the browser's load, so it
//!   is deleted later by [`cleanup_stale`].
//! * one-shot `http://127.0.0.1` server ([`LensMode::Server`]): nothing
//!   touches the disk and the URL works in every browser, but the process
//!   must stay alive until the browser has fetched the page (usually < 2 s).
//!   A CSP sandbox makes the origin opaque.
//!
//! ```no_run
//! # fn demo(crop: &[u8], w: u32, h: u32, stride: u32) -> emberwick_net::Result<()> {
//! use emberwick_net::image::{ImageLimits, encode_bgra};
//! use emberwick_net::lens::{self, LensMode};
//! let image = encode_bgra(crop, w, h, stride, &ImageLimits::LENS)?;
//! let handoff = lens::open(&image, LensMode::File)?;
//! // Before the process exits: returns at once for file://, waits for the
//! // browser's fetch (at most 30 s) for the server.
//! handoff.wait();
//! # Ok(()) }
//! ```

use std::io::{Read, Write};
use std::net::{Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, SystemTime};

use windows::Win32::Foundation::ERROR_SUCCESS;
use windows::Win32::System::Registry::{HKEY, HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW};
use windows::Win32::UI::Shell::{
    ASSOCF, ASSOCF_IS_PROTOCOL, ASSOCF_NONE, ASSOCF_NOTRUNCATE, ASSOCSTR_COMMAND,
    AssocQueryStringW, ShellExecuteW,
};
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
use windows::core::{HSTRING, PCWSTR, PWSTR, w};

use emberwick_core::files;

use crate::error::{Error, Result};
use crate::image::EncodedImage;

pub const UPLOAD_URL: &str = "https://lens.google.com/v3/upload";

/// Upload URL with the query parameters Chrome-like clients send. None are
/// required (a bare POST works). `hl` sets the results language; `st`
/// becomes `qsubts`, `vpw`/`vph` become `biw`/`bih` and `ep` becomes
/// `source=lns.web.<ep>` in the redirect target.
pub fn upload_url(hl: Option<&str>, viewport: Option<(u32, u32)>) -> String {
    let mut q: Vec<String> = Vec::new();
    if let Some(hl) = hl {
        q.push(format!("hl={hl}"));
    }
    q.push("re=df".into());
    let ms = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0);
    q.push(format!("st={ms}"));
    if let Some((w, h)) = viewport {
        q.push(format!("vpw={w}"));
        q.push(format!("vph={h}"));
    }
    q.push("ep=gsbubb".into());
    format!("{UPLOAD_URL}?{}", q.join("&"))
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LensMode {
    /// Temp file opened as `file://`. Proven in the spike; nothing has to
    /// wait for the browser.
    #[default]
    File,
    /// One-shot localhost server; leaves no file behind. Needed when
    /// `file://` is blocked by policy or the browser is a packaged app.
    Server,
}

#[derive(Debug, Clone)]
pub struct LensOptions {
    pub mode: LensMode,
    /// Results language (`hl`), e.g. `de`; `None` lets Google decide.
    pub language: Option<String>,
    /// Where `file://` pages are written. Must be private to the user.
    pub handoff_dir: PathBuf,
    /// How long the server waits for the browser's request.
    pub server_timeout: Duration,
}

impl Default for LensOptions {
    fn default() -> Self {
        LensOptions {
            mode: LensMode::File,
            language: Some("de".into()),
            handoff_dir: default_handoff_dir(),
            server_timeout: Duration::from_secs(30),
        }
    }
}

/// `%TEMP%\Emberwick\lens`: per-user and only readable by the user.
pub fn default_handoff_dir() -> PathBuf {
    emberwick_core::paths::lens_dir()
}

/// Handoff files older than this are certainly loaded (or abandoned).
pub const STALE_AFTER: Duration = Duration::from_secs(120);

/// Opens `image` in Google Lens in the default browser, with default
/// options. Encode crops with [`ImageLimits::LENS`](crate::image::ImageLimits::LENS).
pub fn open(image: &EncodedImage, mode: LensMode) -> Result<Handoff> {
    open_with(
        image,
        &LensOptions {
            mode,
            ..Default::default()
        },
    )
}

pub fn open_with(image: &EncodedImage, options: &LensOptions) -> Result<Handoff> {
    prepare(image, options)?.launch()
}

/// Builds the handoff page without starting the browser, so callers can log
/// or show what [`Prepared::launch`] would run.
///
/// A file handoff falls back to the server when the https handler is not a
/// plain exe (a packaged browser): the file URL could then only go through
/// the `.html` association, which may be a different app.
pub fn prepare(image: &EncodedImage, options: &LensOptions) -> Result<Prepared> {
    let action = upload_url(options.language.as_deref(), None);
    let html = handoff_html(&image.bytes, image.mime, &action);
    let browser = default_browser();
    let mode = if options.mode == LensMode::File && handler_exe(&browser).is_none() {
        LensMode::Server
    } else {
        options.mode
    };
    let page = match mode {
        LensMode::File => {
            cleanup_stale(&options.handoff_dir, STALE_AFTER);
            Page::File(write_handoff_file(&options.handoff_dir, &html)?)
        }
        // Bound now: the socket listens before the browser starts, so its
        // request waits in the backlog even if it beats the serving thread.
        LensMode::Server => Page::Server(OneShotServer::bind()?, html),
    };
    Ok(Prepared {
        page,
        browser,
        timeout: options.server_timeout,
    })
}

pub struct Prepared {
    page: Page,
    browser: BrowserInfo,
    timeout: Duration,
}

enum Page {
    File(PathBuf),
    Server(OneShotServer, String),
}

impl Prepared {
    pub fn mode(&self) -> LensMode {
        match self.page {
            Page::File(_) => LensMode::File,
            Page::Server(..) => LensMode::Server,
        }
    }

    pub fn url(&self) -> String {
        match &self.page {
            Page::File(path) => file_url(path),
            Page::Server(server, _) => server.url.clone(),
        }
    }

    /// The handoff file, for [`LensMode::File`].
    pub fn file(&self) -> Option<&Path> {
        match &self.page {
            Page::File(path) => Some(path),
            Page::Server(..) => None,
        }
    }

    pub fn browser(&self) -> &BrowserInfo {
        &self.browser
    }

    /// The command line [`launch`](Self::launch) will run.
    pub fn command(&self) -> String {
        let url = self.url();
        match handler_exe(&self.browser) {
            Some((exe, template)) => format!("\"{exe}\" {}", fill_args(&template, &url)),
            None => format!("ShellExecute {url}"),
        }
    }

    /// Starts the default browser with the page.
    pub fn launch(self) -> Result<Handoff> {
        let url = self.url();
        // The browser opens the page itself; it gets only a file this process may read.
        if let Page::File(path) = &self.page {
            files::check(files::Op::Read, path)?;
        }
        open_with_https_handler(&url, &self.browser)?;
        let server = match self.page {
            Page::File(_) => None,
            Page::Server(server, html) => {
                let timeout = self.timeout;
                let thread = std::thread::Builder::new()
                    .name("lens".into())
                    .spawn(move || server.serve(html, timeout).unwrap_or(false))?;
                Some(thread)
            }
        };
        Ok(Handoff { server })
    }
}

/// A launched handoff.
pub struct Handoff {
    server: Option<JoinHandle<bool>>,
}

impl Handoff {
    pub fn mode(&self) -> LensMode {
        if self.server.is_some() {
            LensMode::Server
        } else {
            LensMode::File
        }
    }

    /// Call before the process exits. For the server, blocks until the
    /// browser fetched the page and returns whether it did before the
    /// timeout; for a file, returns `true` at once.
    pub fn wait(self) -> bool {
        self.server.is_none_or(|t| t.join().unwrap_or(false))
    }
}

// ---------------------------------------------------------------------------
// Handoff page
// ---------------------------------------------------------------------------

const PAGE: &str = r#"<!DOCTYPE html>
<html lang="{{LANG}}">
<head>
<meta charset="utf-8">
<meta name="referrer" content="no-referrer">
<meta http-equiv="Content-Security-Policy" content="default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; form-action https:">
<meta name="color-scheme" content="light dark">
<title>Google Lens</title>
<style>
html,body{height:100%;margin:0}
body{display:grid;place-items:center;font:15px/1.45 "Segoe UI Variable Text","Segoe UI",system-ui,sans-serif;background:Canvas;color:CanvasText}
.card{display:flex;flex-direction:column;align-items:center;gap:16px;text-align:center;padding:24px}
.spin{width:30px;height:30px;border-radius:50%;border:3px solid rgba(128,128,128,.25);border-top-color:#1a73e8;animation:r .8s linear infinite}
@keyframes r{to{transform:rotate(360deg)}}
button{font:inherit;padding:7px 16px;border-radius:8px;border:1px solid rgba(128,128,128,.4);background:transparent;color:inherit;cursor:pointer}
button:hover{background:rgba(128,128,128,.12)}
[hidden]{display:none!important}
</style>
</head>
<body>
<form id="f" method="POST" enctype="multipart/form-data" action="{{ACTION}}" rel="noreferrer">
<input type="file" name="encoded_image" id="img" hidden>
<div class="card">
<div class="spin" id="spin"></div>
<div id="msg">{{SENDING}}</div>
<button type="submit" id="again" hidden>{{AGAIN}}</button>
</div>
</form>
<noscript>{{NOSCRIPT}}</noscript>
<script>
(function () {
  "use strict";
  var KEY = "lens-sent-{{TOKEN}}";
  var form = document.getElementById("f");
  var msg = document.getElementById("msg");
  var again = document.getElementById("again");
  var spin = document.getElementById("spin");
  function idle(text) { spin.hidden = true; msg.textContent = text; again.hidden = false; }
  // Restored from the back/forward cache: the script does not run again.
  window.addEventListener("pageshow", function (e) {
    if (e.persisted) idle("{{SENT}}");
  });
  try {
    var bin = atob("{{B64}}");
    var bytes = new Uint8Array(bin.length);
    for (var i = 0; i < bin.length; i++) bytes[i] = bin.charCodeAt(i);
    var dt = new DataTransfer();
    dt.items.add(new File([bytes], "{{FILENAME}}", { type: "{{MIME}}" }));
    document.getElementById("img").files = dt.files;
  } catch (err) {
    idle("{{PREPARE_FAILED}}" + err);
    again.hidden = true;
    return;
  }
  // Going back from the results reloads this page; without this guard it
  // would upload again and trap the user in a loop.
  var sent = false;
  try { sent = sessionStorage.getItem(KEY) === "1"; sessionStorage.setItem(KEY, "1"); } catch (err) {}
  if (sent) { idle("{{ALREADY_SENT}}"); return; }
  form.submit();
})();
</script>
</body>
</html>
"#;

/// Builds the auto-submitting page. The image is inlined so the page needs
/// no further requests (and the CSP forbids any).
fn handoff_html(image: &[u8], mime: &str, action: &str) -> String {
    let ext = if mime == "image/png" { "png" } else { "jpg" };
    let mut b64 = String::new();
    crate::b64::encode_into(image, &mut b64);
    use emberwick_core::tr;
    // The texts contain no double quotes or markup, so they need no escaping in
    // the HTML and the JavaScript strings.
    PAGE.replace("{{LANG}}", emberwick_core::i18n::lang().code())
        .replace(
            "{{SENDING}}",
            tr!(
                "Bild wird an Google Lens gesendet …",
                "Sending the image to Google Lens…"
            ),
        )
        .replace("{{AGAIN}}", tr!("Erneut senden", "Send again"))
        .replace(
            "{{NOSCRIPT}}",
            tr!(
                "Für die Übergabe an Google Lens wird JavaScript benötigt.",
                "Sending to Google Lens needs JavaScript."
            ),
        )
        .replace(
            "{{SENT}}",
            tr!(
                "Bild wurde gesendet. Dieser Tab kann geschlossen werden.",
                "Image sent. You can close this tab."
            ),
        )
        .replace(
            "{{PREPARE_FAILED}}",
            tr!(
                "Das Bild konnte nicht vorbereitet werden: ",
                "Couldn't prepare the image: "
            ),
        )
        .replace(
            "{{ALREADY_SENT}}",
            tr!(
                "Bild wurde bereits gesendet. Dieser Tab kann geschlossen werden.",
                "Image already sent. You can close this tab."
            ),
        )
        .replace("{{ACTION}}", &html_attr_escape(action))
        .replace("{{TOKEN}}", &crate::win::random_hex::<8>())
        .replace("{{FILENAME}}", &format!("image.{ext}"))
        .replace("{{MIME}}", mime)
        .replace("{{B64}}", &b64)
}

fn html_attr_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

// ---------------------------------------------------------------------------
// file:// handoff
// ---------------------------------------------------------------------------

fn write_handoff_file(dir: &Path, html: &str) -> Result<PathBuf> {
    files::create_dirs(dir)?;
    let path = dir.join(format!("lens-{}.html", crate::win::random_hex::<8>()));
    files::write_new(&path, html)?;
    Ok(path)
}

/// Deletes handoff files in `dir` older than `max_age` and returns how many.
/// The worker process exits right after launching the browser, so the next
/// handoff (or the resident process, e.g. [`STALE_AFTER`] after a handoff)
/// cleans up instead of waiting for the browser.
pub fn cleanup_stale(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = files::list_dir(dir) else {
        return 0;
    };
    let now = SystemTime::now();
    let mut n = 0;
    for e in entries {
        let name = e.name.to_string_lossy();
        if e.kind != files::Kind::File || !(name.starts_with("lens-") && name.ends_with(".html")) {
            continue;
        }
        let old = files::metadata(&e.path)
            .ok()
            .and_then(|m| m.modified)
            .and_then(|t| now.duration_since(t).ok())
            .is_some_and(|age| age >= max_age);
        if old && files::delete_file(&e.path).is_ok() {
            n += 1;
        }
    }
    n
}

/// `file:///C:/...` with UTF-8 percent-encoding (user names with umlauts).
fn file_url(path: &Path) -> String {
    let p = path.to_string_lossy().replace('\\', "/");
    let p = p.strip_prefix("//?/").unwrap_or(&p);
    let mut out = String::from("file:///");
    for b in p.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' | b'/' | b':' => {
                out.push(b as char)
            }
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

// ---------------------------------------------------------------------------
// One-shot localhost server
// ---------------------------------------------------------------------------

struct OneShotServer {
    listener: TcpListener,
    path: String,
    url: String,
}

impl OneShotServer {
    /// Binds to loopback only, so no firewall prompt appears and nothing on
    /// the network can connect. The random path keeps other local processes
    /// from fetching the image by guessing the port.
    fn bind() -> std::io::Result<Self> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let port = listener.local_addr()?.port();
        let path = format!("/{}", crate::win::random_hex::<16>());
        Ok(OneShotServer {
            url: format!("http://127.0.0.1:{port}{path}"),
            listener,
            path,
        })
    }

    /// Serves `html` once, then stops. Returns whether the browser fetched it
    /// before `timeout`.
    fn serve(self, html: String, timeout: Duration) -> std::io::Result<bool> {
        let addr = self.listener.local_addr()?;
        let html = Arc::new(html);
        let served = Arc::new(AtomicBool::new(false));
        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel::<()>();
        let path = Arc::new(self.path);
        let listener = self.listener;
        let accept = {
            let stop = stop.clone();
            std::thread::spawn(move || {
                for conn in listener.incoming() {
                    if stop.load(Ordering::SeqCst) {
                        break;
                    }
                    let Ok(conn) = conn else { continue };
                    // Browsers open speculative connections that never send
                    // a request; one thread per connection keeps such a
                    // socket from blocking the real request.
                    let (html, served, tx, path) =
                        (html.clone(), served.clone(), tx.clone(), path.clone());
                    std::thread::spawn(move || {
                        if handle_conn(conn, &path, &html, &served).unwrap_or(false) {
                            let _ = tx.send(());
                        }
                    });
                }
            })
        };
        let ok = rx.recv_timeout(timeout).is_ok();
        stop.store(true, Ordering::SeqCst);
        wake(addr);
        let _ = accept.join();
        Ok(ok)
    }
}

/// Unblocks `incoming()` so the accept thread can see the stop flag.
fn wake(addr: SocketAddr) {
    let _ = TcpStream::connect_timeout(&addr, Duration::from_millis(200));
}

fn handle_conn(
    mut s: TcpStream,
    path: &str,
    html: &str,
    served: &AtomicBool,
) -> std::io::Result<bool> {
    s.set_read_timeout(Some(Duration::from_secs(10)))?;
    let mut head = Vec::with_capacity(1024);
    let mut buf = [0u8; 1024];
    while !head.windows(4).any(|w| w == b"\r\n\r\n") {
        let n = s.read(&mut buf)?;
        if n == 0 || head.len() > 16 * 1024 {
            return Ok(false);
        }
        head.extend_from_slice(&buf[..n]);
    }
    let line = String::from_utf8_lossy(&head);
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
    let is_page = method == "GET" && target == path;
    let first = is_page && !served.swap(true, Ordering::SeqCst);
    let resp = if first {
        format!(
            // Lens answers 403 to `Origin: http://127.0.0.1:...` but accepts
            // `Origin: null` (what file:// pages send). The CSP sandbox gives
            // the page an opaque origin, so the browser sends `null` here too;
            // `no-referrer` has the same effect per the Fetch spec and acts
            // as a second line.
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
             Cache-Control: no-store\r\nReferrer-Policy: no-referrer\r\nX-Content-Type-Options: nosniff\r\n\
             Content-Security-Policy: sandbox allow-scripts allow-forms\r\n\
             Connection: close\r\n\r\n",
            html.len()
        )
    } else if is_page {
        // Second fetch (reload, back): the image is gone on purpose.
        "HTTP/1.1 410 Gone\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
    } else {
        "HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string()
    };
    s.write_all(resp.as_bytes())?;
    if first {
        s.write_all(html.as_bytes())?;
    }
    s.flush()?;
    let _ = s.shutdown(Shutdown::Write);
    Ok(first)
}

// ---------------------------------------------------------------------------
// Default browser
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Default)]
pub struct BrowserInfo {
    /// ProgId from the https UserChoice (e.g. `ChromeHTML`, `MSEdgeHTM`).
    pub https_progid: Option<String>,
    /// Command template resolved by the shell for `https` (`... %1`).
    pub https_command: Option<String>,
    /// ProgId and command for `.html` files; may be a different app.
    pub html_progid: Option<String>,
    pub html_command: Option<String>,
}

impl BrowserInfo {
    pub fn exe(&self) -> Option<String> {
        self.https_command
            .as_deref()
            .and_then(|c| split_command(c).map(|(e, _)| e))
    }

    pub fn family(&self) -> &'static str {
        let exe = self.exe().unwrap_or_default().to_ascii_lowercase();
        let file = exe.rsplit(['\\', '/']).next().unwrap_or("");
        match file {
            "chrome.exe" => "Chrome",
            "msedge.exe" => "Edge",
            "firefox.exe" | "librewolf.exe" | "floorp.exe" | "zen.exe" | "waterfox.exe" => {
                "Firefox-based"
            }
            "brave.exe" | "vivaldi.exe" | "opera.exe" | "launcher.exe" | "thorium.exe"
            | "chromium.exe" => "Chromium-based",
            "" => "unknown",
            _ => "other",
        }
    }
}

pub fn default_browser() -> BrowserInfo {
    // Current Windows 11 builds store the choice in `UserChoiceLatest\ProgId`
    // and may leave a stale classic `UserChoice` behind (seen here: .html
    // said MSEdgeHTM there while the shell really used Vivaldi). The ProgId
    // is informational only; the launch command comes from the shell.
    let https = r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https";
    let html = r"Software\Microsoft\Windows\CurrentVersion\Explorer\FileExts\.html";
    let progid = |base: &str| {
        reg_string(
            HKEY_CURRENT_USER,
            &format!(r"{base}\UserChoiceLatest\ProgId"),
            "ProgId",
        )
        .or_else(|| {
            reg_string(
                HKEY_CURRENT_USER,
                &format!(r"{base}\UserChoiceLatest"),
                "ProgId",
            )
        })
        .or_else(|| reg_string(HKEY_CURRENT_USER, &format!(r"{base}\UserChoice"), "ProgId"))
    };
    BrowserInfo {
        https_progid: progid(https),
        https_command: assoc_command("https", true),
        html_progid: progid(html),
        html_command: assoc_command(".html", false),
    }
}

fn reg_string(root: HKEY, subkey: &str, value: &str) -> Option<String> {
    let sk = HSTRING::from(subkey);
    let val = HSTRING::from(value);
    let valp: PCWSTR = if value.is_empty() {
        PCWSTR::null()
    } else {
        PCWSTR(val.as_ptr())
    };
    let mut size = 0u32;
    let r = unsafe { RegGetValueW(root, &sk, valp, RRF_RT_REG_SZ, None, None, Some(&mut size)) };
    if r != ERROR_SUCCESS || size < 2 {
        return None;
    }
    let mut buf = vec![0u16; size as usize / 2];
    let r = unsafe {
        RegGetValueW(
            root,
            &sk,
            valp,
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if r != ERROR_SUCCESS {
        return None;
    }
    let s = String::from_utf16_lossy(&buf);
    Some(s.trim_end_matches('\0').to_owned())
}

/// Uses the shell's own resolution (honours UserChoice, per-user and
/// machine-wide registrations) instead of re-implementing it.
fn assoc_command(assoc: &str, protocol: bool) -> Option<String> {
    // The lookup may use shell COM objects; this thread has no apartment of its
    // own, so it relies on the implicit MTA.
    emberwick_core::com::keep_mta();
    let flags = ASSOCF(
        (if protocol {
            ASSOCF_IS_PROTOCOL
        } else {
            ASSOCF_NONE
        })
        .0 | ASSOCF_NOTRUNCATE.0,
    );
    let a = HSTRING::from(assoc);
    let mut len = 0u32;
    let _ = unsafe { AssocQueryStringW(flags, ASSOCSTR_COMMAND, &a, w!("open"), None, &mut len) };
    if len == 0 {
        return None;
    }
    let mut buf = vec![0u16; len as usize];
    let hr = unsafe {
        AssocQueryStringW(
            flags,
            ASSOCSTR_COMMAND,
            &a,
            w!("open"),
            Some(PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    hr.ok().ok()?;
    Some(
        String::from_utf16_lossy(&buf)
            .trim_end_matches('\0')
            .to_owned(),
    )
}

/// Splits `"C:\path\app.exe" --flag %1` into exe and argument template.
fn split_command(cmd: &str) -> Option<(String, String)> {
    let cmd = cmd.trim();
    if let Some(rest) = cmd.strip_prefix('"') {
        let end = rest.find('"')?;
        Some((rest[..end].to_owned(), rest[end + 1..].trim().to_owned()))
    } else {
        // Unquoted: assume the exe path ends at ".exe".
        let lower = cmd.to_ascii_lowercase();
        let end = lower
            .find(".exe")
            .map(|i| i + 4)
            .unwrap_or_else(|| cmd.find(' ').unwrap_or(cmd.len()));
        Some((cmd[..end].to_owned(), cmd[end..].trim().to_owned()))
    }
}

/// Fills a shell command template with `url`. `%1`/`%L` take the URL;
/// `%*` (remaining args) is dropped. Templates without a placeholder get the
/// URL appended, quoted.
fn fill_args(template: &str, url: &str) -> String {
    let mut found = false;
    let mut out = String::with_capacity(template.len() + url.len());
    let mut it = template.chars().peekable();
    while let Some(c) = it.next() {
        if c == '%' {
            match it.peek().copied() {
                Some('1') | Some('l') | Some('L') => {
                    it.next();
                    out.push_str(url);
                    found = true;
                    continue;
                }
                Some('*') => {
                    it.next();
                    continue;
                }
                _ => {}
            }
        }
        out.push(c);
    }
    if !found {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push('"');
        out.push_str(url);
        out.push('"');
    }
    out.trim().to_owned()
}

/// Exe and argument template of the https handler, if it is a plain exe.
fn handler_exe(info: &BrowserInfo) -> Option<(String, String)> {
    info.https_command
        .as_deref()
        .and_then(split_command)
        // A program to start, not a file to open: only whether it is there.
        .filter(|(exe, _)| files::probe(exe) == Some(files::Kind::File))
}

/// Opens `url` with the https handler. A `file://` URL must not go through
/// ShellExecute, because that would pick the `.html` handler, which can be a
/// different app (an editor, or Edge while Chrome is the default browser).
fn open_with_https_handler(url: &str, info: &BrowserInfo) -> Result<()> {
    if let Some((exe, template)) = handler_exe(info) {
        use std::os::windows::process::CommandExt;
        // raw_arg: the template is already in Windows command-line syntax;
        // std's quoting would mangle `--single-argument %1`.
        std::process::Command::new(&exe)
            .raw_arg(fill_args(&template, url))
            .spawn()
            .map_err(|e| Error::NoBrowser(format!("{exe}: {e}")))?;
        return Ok(());
    }
    if url.starts_with("http://") || url.starts_with("https://") {
        return shell_open(url);
    }
    Err(Error::NoBrowser(
        emberwick_core::tr!(
            "Für https ist kein startbarer Standardbrowser eingetragen.",
            "No default browser that can be started is set for https."
        )
        .into(),
    ))
}

fn shell_open(url: &str) -> Result<()> {
    // As in `assoc_command`: shell extensions may be COM objects.
    emberwick_core::com::keep_mta();
    let r = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            &HSTRING::from(url),
            None,
            None,
            SW_SHOWNORMAL,
        )
    };
    if r.0 as isize <= 32 {
        return Err(Error::NoBrowser(emberwick_core::tr!(
            "ShellExecute meldet Fehler {code}",
            "ShellExecute reports error {code}",
            code = r.0 as isize
        )));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_templates() {
        let chrome =
            r#""C:\Program Files\Google\Chrome\Application\chrome.exe" --single-argument %1"#;
        let (exe, t) = split_command(chrome).unwrap();
        assert_eq!(
            exe,
            r"C:\Program Files\Google\Chrome\Application\chrome.exe"
        );
        assert_eq!(
            fill_args(&t, "file:///C:/x.html"),
            "--single-argument file:///C:/x.html"
        );

        let ff = r#""C:\Program Files\Mozilla Firefox\firefox.exe" -osint -url "%1""#;
        let (_, t) = split_command(ff).unwrap();
        assert_eq!(
            fill_args(&t, "http://127.0.0.1:5/a"),
            r#"-osint -url "http://127.0.0.1:5/a""#
        );

        assert_eq!(fill_args("", "u"), "\"u\"");
        assert_eq!(fill_args("%1 %*", "u"), "u");
    }

    #[test]
    fn file_urls_are_encoded() {
        let p = Path::new(r"C:\Users\Jörg Müller\AppData\Local\Temp\emberwick\lens\lens-1.html");
        assert_eq!(
            file_url(p),
            "file:///C:/Users/J%C3%B6rg%20M%C3%BCller/AppData/Local/Temp/emberwick/lens/lens-1.html"
        );
    }

    #[test]
    fn page_contains_form_and_image() {
        let html = handoff_html(
            &[0xFF, 0xD8, 0xFF],
            "image/jpeg",
            "https://lens.google.com/v3/upload?hl=de&re=df",
        );
        assert!(html.contains(r#"action="https://lens.google.com/v3/upload?hl=de&amp;re=df""#));
        assert!(html.contains(r#"name="encoded_image""#));
        assert!(html.contains(r#"atob("/9j/")"#));
        assert!(!html.contains("{{"));
    }

    #[test]
    fn one_shot_server_serves_once() {
        let srv = OneShotServer::bind().unwrap();
        let url = srv.url.clone();
        let t = std::thread::spawn(move || {
            srv.serve("<p>hi</p>".into(), Duration::from_secs(5))
                .unwrap()
        });
        let addr = url.trim_start_matches("http://");
        let (hostport, path) = addr.split_at(addr.find('/').unwrap());
        // A speculative connection that never sends must not block the real one.
        let _idle = TcpStream::connect(hostport).unwrap();
        let fetch = |p: &str| {
            let mut s = TcpStream::connect(hostport).unwrap();
            write!(s, "GET {p} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
            let mut r = String::new();
            s.read_to_string(&mut r).unwrap();
            r
        };
        assert!(fetch("/favicon.ico").starts_with("HTTP/1.1 404"));
        let r = fetch(path);
        assert!(r.starts_with("HTTP/1.1 200") && r.ends_with("<p>hi</p>"));
        assert!(t.join().unwrap(), "serve() reports success");
    }

    fn tiny_jpeg() -> EncodedImage {
        let px = vec![90u8; 32 * 24 * 4];
        crate::image::encode_bgra(&px, 32, 24, 32 * 4, &crate::image::ImageLimits::LENS).unwrap()
    }

    fn temp_dir(name: &str) -> files::TestDir {
        files::TestDir::new(&format!("lens-{name}"))
    }

    /// Prepares both modes without launching anything.
    #[test]
    fn prepare_builds_the_page_without_a_browser() {
        let tmp = temp_dir("lens");
        let dir = tmp.join("lens");
        let img = tiny_jpeg();
        let opts = LensOptions {
            handoff_dir: dir.clone(),
            ..Default::default()
        };
        let p = prepare(&img, &opts).unwrap();
        if p.mode() == LensMode::File {
            let path = p.file().unwrap().to_owned();
            assert!(path.starts_with(&dir));
            assert!(p.url().starts_with("file:///"));
            let html = files::read_to_string(&path).unwrap();
            assert!(html.contains("lens.google.com/v3/upload?hl=de&amp;re=df"));
            assert!(p.command().contains(&p.url()));
        }
        let s = prepare(
            &img,
            &LensOptions {
                mode: LensMode::Server,
                ..opts
            },
        )
        .unwrap();
        assert_eq!(s.mode(), LensMode::Server);
        assert!(s.url().starts_with("http://127.0.0.1:"));
        assert!(s.file().is_none());
    }

    #[test]
    fn stale_handoff_files_are_removed() {
        let tmp = temp_dir("stale");
        let dir = tmp.join("lens");
        let page = write_handoff_file(&dir, "<p></p>").unwrap();
        let other = dir.join("keep.txt");
        files::write(&other, "x").unwrap();
        assert_eq!(
            cleanup_stale(&dir, Duration::from_secs(3600)),
            0,
            "young file stays"
        );
        assert_eq!(cleanup_stale(&dir, Duration::ZERO), 1);
        assert!(
            !files::exists(&page).unwrap() && files::exists(&other).unwrap(),
            "only handoff pages are touched"
        );
    }
}
