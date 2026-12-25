//! Background work for attachments: OCR of a screen capture, JPEG encoding,
//! decoding the screen search handoff. Each job runs on its own thread
//! and drops its large buffers (capture, OCR models) when done, so the pill
//! falls back to its idle footprint.

use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::Instant;

use emberwick_core::config::Charset;
use emberwick_core::{info, warn};
use emberwick_net::{EncodedImage, ImageLimits};
use emberwick_ocr::{ImageView, OcrEngine, PaddleConfig, PaddleOcr};

use super::Wake;
use super::image::{self, Pixels};
use super::options::ScreenChoice;

/// Thumbnails are made this large (pixels) and scaled down when drawn.
const THUMB_W: u32 = 192;
const THUMB_H: u32 = 120;

#[derive(Debug)]
pub enum JobEvent {
    /// Shown in the chip while the rest is still running.
    Thumb { id: u64, thumb: Pixels },
    Done {
        id: u64,
        text: Option<String>,
        image: Option<EncodedImage>,
        error: Option<String>,
    },
}

/// Pixels to start from: already captured, or a file to decode first.
pub enum ScreenInput {
    Pixels(Pixels),
    File(PathBuf),
}

pub struct Jobs {
    tx: Sender<JobEvent>,
    rx: Receiver<JobEvent>,
    wake: Wake,
}

impl Jobs {
    pub fn new(wake: Wake) -> Self {
        let (tx, rx) = mpsc::channel();
        Self { tx, rx, wake }
    }

    pub fn try_recv(&self) -> Option<JobEvent> {
        self.rx.try_recv().ok()
    }

    fn spawn(&self, name: &str, f: impl FnOnce(&dyn Fn(JobEvent)) + Send + 'static) {
        let (tx, wake) = (self.tx.clone(), self.wake.clone());
        let send = move |e: JobEvent| {
            if tx.send(e).is_ok() {
                wake.wake();
            }
        };
        let spawned = std::thread::Builder::new()
            .name(name.into())
            .spawn(move || f(&send));
        if let Err(e) = spawned {
            warn!("Hintergrund-Thread {name} fehlgeschlagen: {e}");
        }
    }

    /// Thumbnail, then OCR text or a JPEG for the model.
    pub fn screen(
        &self,
        id: u64,
        input: ScreenInput,
        choice: ScreenChoice,
        dpi_scale: f32,
        charset: Charset,
    ) {
        self.spawn("emberwick-screen", move |send| {
            let t = Instant::now();
            let pixels = match input {
                ScreenInput::Pixels(p) => p,
                ScreenInput::File(path) => match image::decode_file(&path) {
                    Ok(p) => p,
                    Err(e) => {
                        return send(JobEvent::Done {
                            id,
                            text: None,
                            image: None,
                            error: Some(emberwick_core::tr!(
                                "Bild nicht lesbar: {e}",
                                "Can't read the image: {e}",
                                e = e
                            )),
                        });
                    }
                },
            };
            send(JobEvent::Thumb {
                id,
                thumb: image::thumbnail(&pixels, THUMB_W, THUMB_H, true),
            });
            let done = match choice {
                ScreenChoice::Text => match ocr(&pixels, dpi_scale, charset) {
                    Ok(text) => {
                        info!(
                            "Bildschirmtext erkannt: {} Zeichen in {} ms",
                            text.chars().count(),
                            t.elapsed().as_millis()
                        );
                        let error = text.trim().is_empty().then(|| {
                            emberwick_core::tr!(
                                "Auf dem Bildschirm wurde kein Text gefunden.",
                                "No text was found on the screen."
                            )
                            .to_string()
                        });
                        JobEvent::Done {
                            id,
                            text: Some(text),
                            image: None,
                            error,
                        }
                    }
                    Err(e) => JobEvent::Done {
                        id,
                        text: None,
                        image: None,
                        error: Some(e),
                    },
                },
                ScreenChoice::Image => encode(id, &pixels, None),
            };
            drop(pixels);
            emberwick_speech::diag::compact_heap();
            info!(
                "Bildschirm verarbeitet in {} ms, Speicher danach: {}",
                t.elapsed().as_millis(),
                crate::process::memory()
                    .map(|m| m.to_string())
                    .unwrap_or_default()
            );
            send(done);
        });
    }

    /// The selection the screen search left behind: image and/or text.
    pub fn handoff(&self, id: u64, png: Option<Vec<u8>>, text: Option<String>) {
        self.spawn("emberwick-handoff", move |send| {
            let Some(png) = png else {
                return send(JobEvent::Done {
                    id,
                    text,
                    image: None,
                    error: None,
                });
            };
            match image::decode_bytes(&png) {
                Ok(pixels) => {
                    send(JobEvent::Thumb {
                        id,
                        thumb: image::thumbnail(&pixels, THUMB_W, THUMB_H, false),
                    });
                    send(encode(id, &pixels, text));
                }
                Err(e) => send(JobEvent::Done {
                    id,
                    error: text.is_none().then(|| {
                        emberwick_core::tr!(
                            "Die Auswahl ist nicht lesbar: {e}",
                            "Can't read the selection: {e}",
                            e = e
                        )
                    }),
                    text,
                    image: None,
                }),
            }
        });
    }
}

fn encode(id: u64, p: &Pixels, text: Option<String>) -> JobEvent {
    let t = Instant::now();
    match emberwick_net::image::encode_bgra(
        &p.data,
        p.width,
        p.height,
        p.stride,
        &ImageLimits::LLM,
    ) {
        Ok(img) => {
            info!(
                "Bild kodiert: {}x{} → {}x{}, {} KB in {} ms",
                img.src_width,
                img.src_height,
                img.width,
                img.height,
                img.bytes.len() / 1024,
                t.elapsed().as_millis()
            );
            JobEvent::Done {
                id,
                text,
                image: Some(img),
                error: None,
            }
        }
        Err(e) => JobEvent::Done {
            id,
            text,
            image: None,
            error: Some(e.to_string()),
        },
    }
}

fn ocr(p: &Pixels, dpi_scale: f32, charset: Charset) -> Result<String, String> {
    let mut cfg = PaddleConfig::from_models_dir(
        emberwick_core::paths::ort_dll(),
        emberwick_core::paths::models_dir(),
    );
    cfg.rec.charset = match charset {
        Charset::Latin => emberwick_ocr::Charset::Latin,
        Charset::Full => emberwick_ocr::Charset::All,
    };
    let missing = [&cfg.det_model, &cfg.rec_model]
        .into_iter()
        .any(|m| !emberwick_core::files::is_file(m));
    if missing {
        return Err(emberwick_core::tr!(
            "Die Texterkennung ist nicht installiert. Die Modelle lassen sich in {runtime} unter „Modelle“ herunterladen.",
            "Text recognition isn't installed. You can download the models in {runtime} under \"Models\".",
            runtime = emberwick_core::app::RUNTIME_DISPLAY_NAME
        ));
    }
    let mut engine = PaddleOcr::new(&cfg).map_err(|e| e.to_string())?;
    let view = ImageView::bgra(&p.data, p.width, p.height, p.stride as usize)
        .map_err(|e| e.to_string())?
        .with_dpi_scale(dpi_scale);
    let lines = engine.read_all(&view).map_err(|e| e.to_string())?;
    Ok(lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n"))
}
