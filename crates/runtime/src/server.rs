//! One connected client: reading lines, answering cheap methods at once and
//! running model work on its own thread, writing replies as they finish.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use emberwick_core::tr;
use serde_json::{Map, Value, json};

use emberwick_core::{app, debug, info, warn};
use emberwick_runtime_client::protocol::{
    Frame, LineBuffer, MAX_MESSAGE_BYTES, PROTOCOL_VERSION, code, method,
};

use super::rpc::{self, Params, Request, RpcError};
use super::{State, embed, index, llm, modules, ocr, photos, pipe, stt, tts, usage, wakeword};
use crate::handle::OwnedHandle;
use crate::index::registry::App;

/// Model requests of one connection that may run or wait at the same time.
const MAX_IN_FLIGHT: usize = 8;

/// A request that took longer is logged as INFO, others only at debug level.
const SLOW_MS: u128 = 1000;

pub struct Conn {
    pipe: OwnedHandle,
    pub id: u32,
    pub client_pid: u32,
    /// Full path of the client's executable, empty if Windows cannot tell. With
    /// [`Conn::app`] what approvals are bound to.
    pub exe: String,
    /// Set by `runtime.hello`, for the log.
    name: Mutex<String>,
    /// The client name from `runtime.hello`, without the version.
    app_name: Mutex<String>,
    write: Mutex<Option<pipe::Overlapped>>,
    closed: AtomicBool,
    in_flight: AtomicUsize,
}

impl Conn {
    pub fn new(pipe: OwnedHandle, id: u32, client_pid: u32) -> Self {
        Self {
            pipe,
            id,
            client_pid,
            exe: process_image(client_pid).unwrap_or_default(),
            name: Mutex::new(String::new()),
            app_name: Mutex::new(String::new()),
            write: Mutex::new(pipe::Overlapped::new().ok()),
            closed: AtomicBool::new(false),
            in_flight: AtomicUsize::new(0),
        }
    }

    pub fn is_open(&self) -> bool {
        !self.closed.load(Ordering::Relaxed)
    }

    /// The program on the other end, as approvals know it.
    pub fn app(&self) -> App {
        App {
            name: self
                .app_name
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .clone(),
            exe: self.exe.clone(),
        }
    }

    /// Writes one message as a line. Replies from several threads never
    /// interleave; a failed write marks the connection closed.
    pub fn send(&self, message: &Value) {
        if !self.is_open() {
            return;
        }
        let mut line = match serde_json::to_vec(message) {
            Ok(l) => l,
            Err(e) => {
                warn!("Antwort nicht serialisierbar: {e}");
                return;
            }
        };
        line.push(b'\n');
        let mut io = self.write.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(io) = io.as_mut() else {
            self.close();
            return;
        };
        if pipe::write_all(self.pipe.0, &line, io).is_err() {
            self.close();
        }
    }

    fn reply(&self, id: &Option<Value>, outcome: Result<Value, RpcError>) {
        // Notifications get no reply, not even an error.
        let Some(id) = id else {
            return;
        };
        self.send(&match outcome {
            Ok(result) => rpc::result(id, result),
            Err(e) => rpc::error(id, &e),
        });
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::Relaxed) {
            pipe::cancel_io(self.pipe.0);
        }
    }

    fn label(&self) -> String {
        let name = self.name.lock().unwrap_or_else(PoisonError::into_inner);
        if name.is_empty() {
            format!("#{} (PID {})", self.id, self.client_pid)
        } else {
            format!("#{} „{name}“ (PID {})", self.id, self.client_pid)
        }
    }
}

/// Reads requests until the client hangs up. Runs on the connection's thread.
pub fn serve(conn: Arc<Conn>, state: Arc<State>) {
    debug!("Client {} verbunden", conn.label());
    let mut io = match pipe::Overlapped::new() {
        Ok(io) => io,
        Err(e) => {
            warn!("Client {}: {e}", conn.label());
            return;
        }
    };
    let mut lines = LineBuffer::new(MAX_MESSAGE_BYTES);
    let mut buf = vec![0u8; 64 * 1024];
    while conn.is_open() {
        let n = match pipe::read(conn.pipe.0, &mut buf, &mut io) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                warn!("Client {}: Lesen fehlgeschlagen: {e}", conn.label());
                break;
            }
        };
        lines.push(&buf[..n], |frame| match frame {
            Frame::Line(line) => handle_line(&conn, &state, line),
            Frame::TooLarge => conn.send(&rpc::error(
                &Value::Null,
                &RpcError::new(
                    code::MESSAGE_TOO_LARGE,
                    tr!(
                        "Die Nachricht ist größer als {max} MB und wurde verworfen.",
                        "The message is larger than {max} MB and was discarded.",
                        max = MAX_MESSAGE_BYTES >> 20
                    ),
                ),
            )),
        });
    }
    lines.finish(|frame| {
        if let Frame::Line(line) = frame {
            handle_line(&conn, &state, line);
        }
    });
    conn.closed.store(true, Ordering::Relaxed);
    state.tts.disconnected(conn.id);
    state.wakeword.disconnected(conn.id);
    debug!("Client {} getrennt", conn.label());
}

fn handle_line(conn: &Arc<Conn>, state: &Arc<State>, line: &[u8]) {
    let req = match rpc::parse(line) {
        Ok(r) => r,
        Err((id, e)) => {
            conn.send(&rpc::error(&id, &e));
            return;
        }
    };
    if let Some(module) = usage::module_of(&req.method) {
        state.usage.record(conn.app(), module);
    }
    match req.method.as_str() {
        method::HELLO => conn.reply(&req.id, hello(conn, state, &req.params)),
        method::STATUS => conn.reply(&req.id, Ok(status(state))),
        method::MODULES => conn.reply(&req.id, Ok(list_modules(state))),
        method::OCR_RECOGNIZE
        | method::STT_TRANSCRIBE
        | method::EMBED_TEXTS
        | method::INDEX_ADD_FOLDER
        | method::INDEX_REMOVE
        | method::INDEX_LIST
        | method::INDEX_STATUS
        | method::INDEX_SYNC
        | method::INDEX_SEARCH
        | method::PHOTOS_SIMILAR
        | method::PHOTOS_TAGS
        | method::CONSENT_LIST
        | method::CONSENT_GET
        | method::CONSENT_ANSWER
        | method::APPROVALS_LIST
        | method::APPROVALS_REVOKE
        | method::WAKEWORD_APPROVALS
        | method::WAKEWORD_REVOKE
        | method::WAKEWORD_ADD_SAMPLES
        // Both may wait for the user's answer.
        | method::WAKEWORD_REQUEST
        | method::WAKEWORD_SUBSCRIBE
        | method::LLM_ENDPOINT => spawn_model_request(conn, state, req),
        method::WAKEWORD_CHECK => conn.reply(&req.id, wakeword::check(&req.params)),
        method::WAKEWORD_PHRASES => conn.reply(&req.id, wakeword::phrases(conn, state)),
        method::WAKEWORD_UPDATE => conn.reply(&req.id, wakeword::update(conn, state, &req.params)),
        method::WAKEWORD_DELETE => conn.reply(&req.id, wakeword::delete(conn, state, &req.params)),
        method::WAKEWORD_UNSUBSCRIBE => {
            conn.reply(&req.id, wakeword::unsubscribe(conn, state, &req.params))
        }
        method::WAKEWORD_PAUSE => conn.reply(&req.id, wakeword::pause(conn, state, &req.params, true)),
        method::WAKEWORD_RESUME => {
            conn.reply(&req.id, wakeword::pause(conn, state, &req.params, false))
        }
        method::WAKEWORD_TAKE_AUDIO => {
            conn.reply(&req.id, wakeword::take_audio(conn, state, &req.params))
        }
        method::WAKEWORD_FEEDBACK => {
            conn.reply(&req.id, wakeword::feedback(conn, state, &req.params))
        }
        method::WAKEWORD_STATS => conn.reply(&req.id, wakeword::stats(conn, state, &req.params)),
        // Writing a file takes as long as the synthesis; playing returns at once
        // and must keep its order with tts.stop and tts.append.
        method::TTS_SPEAK if tts::wants_file(&req.params) => spawn_model_request(conn, state, req),
        method::TTS_SPEAK => conn.reply(&req.id, tts::speak(conn, state, &req.params)),
        method::TTS_VOICES => conn.reply(&req.id, tts::voices(state, &req.params)),
        method::TTS_APPEND => conn.reply(&req.id, tts::append(conn, state, &req.params)),
        method::TTS_STOP => conn.reply(&req.id, tts::stop(conn, state, &req.params)),
        method::TTS_PAUSE => conn.reply(&req.id, tts::pause(conn, state, true)),
        method::TTS_RESUME => conn.reply(&req.id, tts::pause(conn, state, false)),
        other => conn.reply(
            &req.id,
            Err(RpcError::new(
                code::METHOD_NOT_FOUND,
                tr!(
                    "Unbekannte Methode „{other}“.",
                    "Unknown method \"{other}\".",
                    other = other
                ),
            )),
        ),
    }
}

/// Whether a program with this name and file introduces itself for the first time
/// since the runtime started.
fn first_introduction(key: &str) -> bool {
    static SEEN: Mutex<Vec<String>> = Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(PoisonError::into_inner);
    if seen.iter().any(|k| k == key) {
        return false;
    }
    seen.push(key.to_string());
    true
}

/// Methods the runtime manager asks every second or few while it is open; their
/// answers would bury everything else in the log, even at debug level. Refusals are
/// still logged.
fn polled(method: &str) -> bool {
    matches!(
        method,
        method::CONSENT_LIST | method::APPROVALS_LIST | method::WAKEWORD_APPROVALS
    )
}

/// Model work runs on its own thread, so this connection keeps answering
/// (`runtime.status` during a long transcription) and other connections are
/// never blocked by it.
fn spawn_model_request(conn: &Arc<Conn>, state: &Arc<State>, req: Request) {
    if conn.in_flight.fetch_add(1, Ordering::SeqCst) >= MAX_IN_FLIGHT {
        conn.in_flight.fetch_sub(1, Ordering::SeqCst);
        conn.reply(
            &req.id,
            Err(RpcError::new(
                code::BUSY,
                tr!(
                    "Zu viele gleichzeitige Anfragen (höchstens {max}).",
                    "Too many concurrent requests (at most {max}).",
                    max = MAX_IN_FLIGHT
                ),
            )),
        );
        return;
    }
    let (conn, state) = (conn.clone(), state.clone());
    let spawned = std::thread::Builder::new()
        .name(format!("request-{}", conn.id))
        .spawn(move || {
            let started = Instant::now();
            let p = &req.params;
            let outcome = match req.method.as_str() {
                method::OCR_RECOGNIZE => ocr_recognize(&state, p),
                method::EMBED_TEXTS => embed_texts(&state, p),
                method::INDEX_ADD_FOLDER => index::add_folder(&state, &conn, p),
                method::INDEX_REMOVE => index::remove(&state, &conn, p),
                method::INDEX_LIST => index::list(&state, &conn),
                method::INDEX_STATUS => index::status(&state, &conn, p),
                method::INDEX_SYNC => index::sync_request(&state, &conn, p),
                method::INDEX_SEARCH => index::search_request(&state, &conn, p),
                method::PHOTOS_SIMILAR => photos::similar_request(&state, &conn, p),
                method::PHOTOS_TAGS => photos::tags_request(&state, &conn, p),
                method::CONSENT_LIST => index::consent_list(&state, &conn),
                method::CONSENT_GET => index::consent_get(&state, &conn, p),
                method::CONSENT_ANSWER => index::consent_answer(&state, &conn, p),
                method::APPROVALS_LIST => index::approvals_list(&state, &conn),
                method::APPROVALS_REVOKE => index::approvals_revoke(&state, &conn, p),
                method::TTS_SPEAK => tts::speak(&conn, &state, p),
                method::WAKEWORD_ADD_SAMPLES => wakeword::add_samples(&conn, &state, p),
                method::WAKEWORD_REQUEST => wakeword::request(&conn, &state, p),
                method::WAKEWORD_SUBSCRIBE => wakeword::subscribe(&conn, &state, p),
                method::WAKEWORD_APPROVALS => wakeword::manager_list(&conn, &state),
                method::WAKEWORD_REVOKE => wakeword::manager_revoke(&conn, &state, p),
                method::LLM_ENDPOINT => llm::endpoint(&conn, &state, p),
                _ => stt_transcribe(&conn, &state, &req),
            };
            let ms = started.elapsed().as_millis();
            match &outcome {
                Ok(_) if polled(&req.method) => {}
                Ok(_) if ms >= SLOW_MS => info!("{} für Client {} fertig nach {ms} ms", req.method, conn.label()),
                Ok(_) => debug!("{} für Client {} fertig nach {ms} ms", req.method, conn.label()),
                Err(e) => info!(
                    "{} für Client {} abgelehnt ({}): {}",
                    req.method,
                    conn.label(),
                    e.code,
                    e.message
                ),
            }
            conn.reply(&req.id, outcome);
            conn.in_flight.fetch_sub(1, Ordering::SeqCst);
            state.changed();
        });
    if let Err(e) = spawned {
        warn!("Anfrage-Thread fehlgeschlagen: {e}");
    }
}

fn hello(conn: &Conn, state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let p = Params::new(params);
    let client = p.str("client")?.unwrap_or("").trim();
    let version = p.str("version")?.unwrap_or("").trim();
    if let Some(wanted) = p.u32("protocol", 0..=u32::MAX)?
        && wanted != PROTOCOL_VERSION
    {
        return Err(RpcError::new(
            code::UNSUPPORTED_PROTOCOL,
            format!(
                "Protokollversion {wanted} wird nicht unterstützt; diese Laufzeit spricht \
                 Version {PROTOCOL_VERSION}."
            ),
        )
        .with_data(json!({ "protocol": PROTOCOL_VERSION })));
    }
    // Names only for the log; keep them short and printable.
    let name: String = client
        .chars()
        .filter(|c| !c.is_control())
        .take(64)
        .collect();
    let version: String = version
        .chars()
        .filter(|c| !c.is_control())
        .take(32)
        .collect();
    *conn.app_name.lock().unwrap_or_else(PoisonError::into_inner) = name.clone();
    *conn.name.lock().unwrap_or_else(PoisonError::into_inner) = if version.is_empty() {
        name
    } else {
        format!("{name} {version}")
    };
    let exe = if conn.exe.is_empty() { "Programm unbekannt" } else { &conn.exe };
    // Which programs use the runtime stays in the log; a client that connects anew for
    // every call (a page that polls) does not fill it.
    let app_name = conn.app_name.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if first_introduction(&format!("{app_name} {exe}")) {
        info!("Client #{} stellt sich vor: {} ({exe})", conn.id, conn.label());
    } else {
        debug!("Client #{} stellt sich vor: {} ({exe})", conn.id, conn.label());
    }
    let cfg = state.config();
    Ok(json!({
        "runtime": app::RUNTIME_DISPLAY_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": PROTOCOL_VERSION,
        "modules": {
            "ocr": modules::summary(&state.ocr, &cfg),
            "stt": modules::summary(&state.stt, &cfg),
            "embed": modules::summary(&state.embed, &cfg),
            "index": modules::summary(&state.index.vectors, &cfg),
            "tts": modules::summary(&state.tts.service, &cfg),
            "wakeword": modules::summary(&state.wakeword.service, &cfg),
            "photos": state.photos.summary(&cfg),
            "llm": llm::summary(&cfg),
        },
        "limits": {
            "max_message_bytes": MAX_MESSAGE_BYTES,
            "max_image_pixels": ocr::MAX_PIXELS,
            "max_audio_ms": stt::MAX_AUDIO_MS,
        },
    }))
}

pub fn status(state: &State) -> Value {
    let cfg = state.reload_config();
    let memory = crate::memory::current();
    json!({
        "runtime": app::RUNTIME_DISPLAY_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": PROTOCOL_VERSION,
        "pid": std::process::id(),
        "uptime_ms": state.started.elapsed().as_millis() as u64,
        "clients": state.clients(),
        "programs": state.usage.to_json(&state.connections().iter().map(|c| c.app()).collect::<Vec<_>>()),
        "memory": {
            "private_bytes": memory.map(|m| m.private_bytes),
            "working_set": memory.map(|m| m.working_set),
        },
        // The package application it runs as, so a check sees whether Windows' switches
        // for the package (microphone) concern it.
        "identity": emberwick_core::privacy::current_app_id(),
        "modules": {
            "ocr": modules::status(&state.ocr, &cfg, "paddle"),
            "stt": modules::status(&state.stt, &cfg, stt::engine_kind(&cfg).id()),
            "embed": modules::status(&state.embed, &cfg, embed::spec(cfg.runtime.embed.model).name),
            "index": modules::status(&state.index.vectors, &cfg, "sqlite"),
            "tts": modules::status(&state.tts.service, &cfg, "onecore"),
            "wakeword": wakeword_status(state, &cfg),
            "photos": state.photos.status(&cfg),
            "llm": llm::status(&cfg),
        },
    })
}

fn wakeword_status(state: &State, cfg: &emberwick_core::config::Config) -> Value {
    let mut v = modules::status(&state.wakeword.service, cfg, "openwakeword-qbe");
    v["listening"] = state.wakeword.status_json();
    v
}

fn list_modules(state: &State) -> Value {
    let cfg = state.reload_config();
    json!({
        "modules": emberwick_models::modules::MODULES
            .iter()
            .map(|m| modules::manifest(m, &cfg))
            .collect::<Vec<_>>(),
    })
}

fn ocr_recognize(state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let req = ocr::parse(&Params::new(params))?;
    let cfg = state.reload_config();
    modules::check(state.ocr.module, &cfg)?;
    let started = Instant::now();
    let image = ocr::decode(req.source)?;
    let decode_ms = started.elapsed().as_millis() as u64;
    let work_started = Instant::now();
    let run = state.ocr.run(
        &format!("{:?}", cfg.ocr.charset),
        || ocr::load(&cfg),
        |engine| ocr::recognize(engine, &image, req.dpi_scale),
    )?;
    state.changed();
    let mut result = ocr::result_json(&image, &run.value);
    result["timing_ms"] = json!({
        "decode": decode_ms,
        "queued": run.queued_ms,
        "load": run.load_ms,
        "recognize": (work_started.elapsed().as_millis() as u64)
            .saturating_sub(run.queued_ms + run.load_ms.unwrap_or(0)),
    });
    Ok(result)
}

fn stt_transcribe(conn: &Arc<Conn>, state: &State, req: &Request) -> Result<Value, RpcError> {
    let parsed = stt::parse(&Params::new(&req.params))?;
    let cfg = state.reload_config();
    modules::check(state.stt.module, &cfg)?;
    let started = Instant::now();
    let pcm = stt::decode(parsed.source)?;
    let decode_ms = started.elapsed().as_millis() as u64;
    let work_started = Instant::now();
    let request_id = req.id.clone().unwrap_or(Value::Null);
    let mut index = 0usize;
    let run = state.stt.run(
        stt::engine_kind(&cfg).id(),
        || stt::load(&cfg),
        |models| {
            let kind = models.kind;
            let transcript = stt::transcribe(
                models,
                &pcm,
                &mut |segment| {
                    if parsed.notify {
                        let mut params = stt::segment_json(segment);
                        params["request"] = request_id.clone();
                        params["index"] = json!(index);
                        conn.send(&rpc::notification(method::STT_SEGMENT, params));
                    }
                    index += 1;
                },
                // A client that went away does not need the rest.
                &|| conn.is_open(),
            )?;
            Ok((transcript, kind))
        },
    )?;
    state.changed();
    let (transcript, kind) = run.value;
    let mut result = stt::result_json(&transcript, pcm.len(), kind);
    result["timing_ms"] = json!({
        "decode": decode_ms,
        "queued": run.queued_ms,
        "load": run.load_ms,
        "transcribe": (work_started.elapsed().as_millis() as u64)
            .saturating_sub(run.queued_ms + run.load_ms.unwrap_or(0)),
    });
    Ok(result)
}

fn embed_texts(state: &State, params: &Map<String, Value>) -> Result<Value, RpcError> {
    let req = embed::parse(&Params::new(params))?;
    let cfg = state.reload_config();
    modules::check(state.embed.module, &cfg)?;
    let started = Instant::now();
    let run = state.embed.run(&embed::service_key(&cfg), || embed::load(&cfg), |e| embed::texts(e, &req))?;
    state.changed();
    let mut result = run.value;
    result["timing_ms"] = json!({
        "queued": run.queued_ms,
        "load": run.load_ms,
        "embed": (started.elapsed().as_millis() as u64)
            .saturating_sub(run.queued_ms + run.load_ms.unwrap_or(0)),
    });
    Ok(result)
}

/// The executable of process `pid`, for binding approvals to programs.
fn process_image(pid: u32) -> Option<String> {
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
        QueryFullProcessImageNameW,
    };
    if pid == 0 {
        return None;
    }
    // SAFETY: plain calls; the handle is closed by OwnedHandle.
    unsafe {
        let process = OwnedHandle(OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?);
        let mut buf = vec![0u16; 32 * 1024];
        let mut len = buf.len() as u32;
        QueryFullProcessImageNameW(
            process.0,
            PROCESS_NAME_WIN32,
            windows::core::PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
        Some(String::from_utf16_lossy(&buf[..len as usize]))
    }
}
