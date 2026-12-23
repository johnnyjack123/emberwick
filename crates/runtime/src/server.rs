//! One connected client: reading lines, answering cheap methods at once and
//! running model work on its own thread, writing replies as they finish.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use pilotlight_core::tr;
use serde_json::{Map, Value, json};

use pilotlight_core::{app, info, warn};
use pilotlight_runtime_client::protocol::{
    Frame, LineBuffer, MAX_MESSAGE_BYTES, PROTOCOL_VERSION, code, method,
};

use super::rpc::{self, Params, Request, RpcError};
use super::{State, modules, ocr, pipe, stt};
use crate::handle::OwnedHandle;

/// Model requests of one connection that may run or wait at the same time.
const MAX_IN_FLIGHT: usize = 8;

pub struct Conn {
    pipe: OwnedHandle,
    pub id: u32,
    pub client_pid: u32,
    /// Set by `runtime.hello`, for the log.
    name: Mutex<String>,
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
            name: Mutex::new(String::new()),
            write: Mutex::new(pipe::Overlapped::new().ok()),
            closed: AtomicBool::new(false),
            in_flight: AtomicUsize::new(0),
        }
    }

    pub fn is_open(&self) -> bool {
        !self.closed.load(Ordering::Relaxed)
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
    info!("Client {} verbunden", conn.label());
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
    info!("Client {} getrennt", conn.label());
}

fn handle_line(conn: &Arc<Conn>, state: &Arc<State>, line: &[u8]) {
    let req = match rpc::parse(line) {
        Ok(r) => r,
        Err((id, e)) => {
            conn.send(&rpc::error(&id, &e));
            return;
        }
    };
    match req.method.as_str() {
        method::HELLO => conn.reply(&req.id, hello(conn, state, &req.params)),
        method::STATUS => conn.reply(&req.id, Ok(status(state))),
        method::MODULES => conn.reply(&req.id, Ok(list_modules(state))),
        method::OCR_RECOGNIZE | method::STT_TRANSCRIBE => spawn_model_request(conn, state, req),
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
            let outcome = match req.method.as_str() {
                method::OCR_RECOGNIZE => ocr_recognize(&state, &req.params),
                _ => stt_transcribe(&conn, &state, &req),
            };
            match &outcome {
                Ok(_) => info!(
                    "{} für Client {} fertig nach {} ms",
                    req.method,
                    conn.label(),
                    started.elapsed().as_millis()
                ),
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
    *conn.name.lock().unwrap_or_else(PoisonError::into_inner) = if version.is_empty() {
        name
    } else {
        format!("{name} {version}")
    };
    info!("Client #{} stellt sich vor: {}", conn.id, conn.label());
    let cfg = state.config();
    Ok(json!({
        "runtime": app::RUNTIME_DISPLAY_NAME,
        "version": env!("CARGO_PKG_VERSION"),
        "protocol": PROTOCOL_VERSION,
        "modules": {
            "ocr": modules::summary(&state.ocr, &cfg),
            "stt": modules::summary(&state.stt, &cfg),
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
        "memory": {
            "private_bytes": memory.map(|m| m.private_bytes),
            "working_set": memory.map(|m| m.working_set),
        },
        "modules": {
            "ocr": modules::status(&state.ocr, &cfg, "paddle"),
            "stt": modules::status(&state.stt, &cfg, stt::engine_kind(&cfg).id()),
        },
    })
}

fn list_modules(state: &State) -> Value {
    let cfg = state.reload_config();
    json!({
        "modules": pilotlight_models::modules::MODULES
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
