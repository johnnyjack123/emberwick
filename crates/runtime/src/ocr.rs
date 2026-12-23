//! `ocr.recognize`: PaddleOCR on an image file, encoded image bytes or raw pixels.

use std::path::PathBuf;

use emberwick_core::{files, tr};
use serde_json::{Value, json};

use emberwick_core::config::{Charset, Config};
use emberwick_ocr::{ImageView, OcrEngine, PaddleConfig, PaddleOcr, Quad, TextLine};
use emberwick_runtime_client::protocol::base64;

use super::rpc::{Params, RpcError};

/// 40 MP: an A4 page at 600 dpi still fits; the pixels alone take 160 MB.
pub const MAX_PIXELS: u64 = 40_000_000;
const MAX_FILE_BYTES: u64 = 256 * 1024 * 1024;

pub fn paddle_config(cfg: &Config) -> PaddleConfig {
    let mut paddle = PaddleConfig::from_models_dir(
        emberwick_core::paths::ort_dll(),
        emberwick_core::paths::models_dir(),
    );
    paddle.rec.charset = match cfg.ocr.charset {
        Charset::Latin => emberwick_ocr::Charset::Latin,
        Charset::Full => emberwick_ocr::Charset::All,
    };
    paddle
}

pub fn load(cfg: &Config) -> Result<PaddleOcr, RpcError> {
    PaddleOcr::new(&paddle_config(cfg)).map_err(|e| RpcError::unavailable(e.to_string()))
}

pub enum Source {
    Path(PathBuf),
    /// PNG (or any other format Windows can decode) in memory.
    Encoded(Vec<u8>),
    Bgra {
        data: Vec<u8>,
        width: u32,
        height: u32,
        stride: usize,
    },
}

/// Opaque BGRA, top-down.
pub struct Image {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub stride: usize,
}

pub struct Request {
    pub source: Source,
    pub dpi_scale: f32,
}

/// Validates the parameters; cheap, before any model loads.
pub fn parse(p: &Params) -> Result<Request, RpcError> {
    let image = p.object("image")?;
    let source = match image.one_of(&["path", "png_base64", "bgra_base64"])? {
        "path" => Source::Path(super::absolute_path(
            image.str("path")?.unwrap_or_default(),
            "image.path",
        )?),
        "png_base64" => Source::Encoded(decode_b64(
            image.str("png_base64")?.unwrap_or_default(),
            "image.png_base64",
        )?),
        _ => {
            let width = image.u32("width", 1..=16_384)?;
            let height = image.u32("height", 1..=16_384)?;
            let (Some(width), Some(height)) = (width, height) else {
                return Err(RpcError::invalid_params(tr!(
                    "Zu „image.bgra_base64“ gehören „width“ und „height“.",
                    "\"image.bgra_base64\" needs \"width\" and \"height\"."
                )));
            };
            let stride = image.u32("stride", 1..=16_384 * 4)?.unwrap_or(width * 4) as usize;
            if stride < width as usize * 4 {
                return Err(RpcError::invalid_params(tr!(
                    "„image.stride“ ist kleiner als width × 4.",
                    "\"image.stride\" is less than width × 4."
                )));
            }
            let data = decode_b64(
                image.str("bgra_base64")?.unwrap_or_default(),
                "image.bgra_base64",
            )?;
            let needed = stride * (height as usize - 1) + width as usize * 4;
            if data.len() < needed {
                return Err(RpcError::invalid_input(tr!(
                    "„image.bgra_base64“ enthält {len} Bytes, für {width}×{height} nötig sind {needed}.",
                    "\"image.bgra_base64\" holds {len} bytes, {width}×{height} needs {needed}.",
                    len = data.len(),
                    width = width,
                    height = height,
                    needed = needed
                )));
            }
            Source::Bgra {
                data,
                width,
                height,
                stride,
            }
        }
    };
    let dpi_scale = p.f32("dpi_scale", 0.5..=4.0)?.unwrap_or(1.0);
    Ok(Request { source, dpi_scale })
}

fn decode_b64(text: &str, field: &str) -> Result<Vec<u8>, RpcError> {
    base64::decode(text).map_err(|e| {
        RpcError::invalid_params(tr!(
            "„{field}“ ist kein gültiges Base64: {e}",
            "\"{field}\" isn't valid Base64: {e}",
            field = field,
            e = e
        ))
    })
}

/// Turns the source into pixels. Runs before the model is taken, so a large
/// image decodes while another request still uses the model.
pub fn decode(source: Source) -> Result<Image, RpcError> {
    let pixels = match source {
        Source::Bgra {
            data,
            width,
            height,
            stride,
        } => {
            check_size(width, height)?;
            return Ok(Image {
                data,
                width,
                height,
                stride,
            });
        }
        Source::Path(path) => {
            let unreadable = |e: files::FileError| {
                RpcError::invalid_input(tr!(
                    "Bild nicht lesbar ({path}): {e}",
                    "Can't read the image ({path}): {e}",
                    path = path.display(),
                    e = e
                ))
            };
            // The client's file is readable for this request only.
            let _grant = files::grant_read(&path).map_err(unreadable)?;
            let len = files::metadata(&path).map_err(unreadable)?.size;
            if len > MAX_FILE_BYTES {
                return Err(RpcError::invalid_input(tr!(
                    "Die Bilddatei ist mit {size} MB zu groß (höchstens {max} MB).",
                    "The image file is too large at {size} MB (at most {max} MB).",
                    size = len >> 20,
                    max = MAX_FILE_BYTES >> 20
                )));
            }
            // WIC opens the file itself; the grant above covers exactly this file.
            files::check(files::Op::Read, &path).map_err(unreadable)?;
            crate::image::decode_file(&path)
        }
        Source::Encoded(bytes) => crate::image::decode_bytes(&bytes),
    }
    .map_err(|e| {
        RpcError::invalid_input(tr!(
            "Bild nicht lesbar: {e}",
            "Can't read the image: {e}",
            e = e
        ))
    })?;
    check_size(pixels.width, pixels.height)?;
    let mut data = pixels.data;
    // WIC hands out premultiplied pixels; on white, transparent areas read as
    // paper instead of black (dark text on a transparent PNG stays readable).
    for px in data.as_chunks_mut::<4>().0 {
        let lift = 255 - px[3];
        px[0] = px[0].saturating_add(lift);
        px[1] = px[1].saturating_add(lift);
        px[2] = px[2].saturating_add(lift);
        px[3] = 255;
    }
    Ok(Image {
        data,
        width: pixels.width,
        height: pixels.height,
        stride: pixels.width as usize * 4,
    })
}

fn check_size(width: u32, height: u32) -> Result<(), RpcError> {
    if width as u64 * height as u64 > MAX_PIXELS {
        return Err(RpcError::invalid_input(tr!(
            "Das Bild ist mit {width}×{height} Pixeln zu groß (höchstens {max} Megapixel).",
            "The image is too large at {width}×{height} pixels (at most {max} megapixels).",
            width = width,
            height = height,
            max = MAX_PIXELS / 1_000_000
        )));
    }
    Ok(())
}

pub fn recognize(
    engine: &mut PaddleOcr,
    image: &Image,
    dpi_scale: f32,
) -> Result<Vec<TextLine>, RpcError> {
    let view = ImageView::bgra(&image.data, image.width, image.height, image.stride)
        .map_err(|e| RpcError::invalid_input(e.to_string()))?
        .with_dpi_scale(dpi_scale);
    engine
        .read_all(&view)
        .map_err(|e| RpcError::failed(e.to_string()))
}

fn round1(v: f32) -> f64 {
    (v as f64 * 10.0).round() / 10.0
}

fn quad_json(q: &Quad) -> Value {
    Value::Array(
        q.iter()
            .map(|p| json!([round1(p.x), round1(p.y)]))
            .collect(),
    )
}

fn box_json(q: &Quad) -> Value {
    let (mut x0, mut y0, mut x1, mut y1) = (f32::MAX, f32::MAX, f32::MIN, f32::MIN);
    for p in q {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    json!({ "x": round1(x0), "y": round1(y0), "width": round1(x1 - x0), "height": round1(y1 - y0) })
}

fn confidence(c: f32) -> f64 {
    (c as f64 * 1000.0).round() / 1000.0
}

/// The result as sent to the client: pixel coordinates of the input image.
pub fn result_json(image: &Image, lines: &[TextLine]) -> Value {
    let text = lines
        .iter()
        .map(|l| l.text.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    let lines: Vec<Value> = lines
        .iter()
        .map(|l| {
            json!({
                "text": l.text,
                "confidence": confidence(l.confidence),
                "box": box_json(&l.quad),
                "quad": quad_json(&l.quad),
                "words": l.words.iter().map(|w| json!({
                    "text": w.text,
                    "confidence": confidence(w.confidence),
                    "box": box_json(&w.quad),
                    "quad": quad_json(&w.quad),
                })).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({
        "width": image.width,
        "height": image.height,
        "text": text,
        "lines": lines,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use emberwick_ocr::{Point, Word};
    use emberwick_runtime_client::protocol::code;

    fn params(v: Value) -> serde_json::Map<String, Value> {
        v.as_object().unwrap().clone()
    }

    #[test]
    fn image_sources_are_validated() {
        let ok = params(
            json!({"image": {"bgra_base64": base64::encode(&[0u8; 16]), "width": 2, "height": 2}}),
        );
        let r = parse(&Params::new(&ok)).unwrap();
        assert!(matches!(r.source, Source::Bgra { stride: 8, .. }));
        assert_eq!(r.dpi_scale, 1.0);

        let err = |v: Value| parse(&Params::new(&params(v))).err().unwrap();
        assert_eq!(err(json!({})).code, code::INVALID_PARAMS);
        assert_eq!(err(json!({"image": {}})).code, code::INVALID_PARAMS);
        assert_eq!(
            err(json!({"image": {"path": "a.png", "png_base64": "AA=="}})).code,
            code::INVALID_PARAMS
        );
        assert_eq!(
            err(json!({"image": {"path": "relativ.png"}})).code,
            code::INVALID_PARAMS
        );
        assert_eq!(
            err(json!({"image": {"png_base64": "!!"}})).code,
            code::INVALID_PARAMS
        );
        assert_eq!(
            err(json!({"image": {"bgra_base64": "AAAA", "width": 2}})).code,
            code::INVALID_PARAMS
        );
        assert_eq!(
            err(json!({"image": {"bgra_base64": base64::encode(&[0u8; 15]), "width": 2, "height": 2}})).code,
            code::INVALID_INPUT,
            "one byte short"
        );
        assert_eq!(
            err(json!({"image": {"bgra_base64": base64::encode(&[0u8; 4]), "width": 1, "height": 1}, "dpi_scale": 9})).code,
            code::INVALID_PARAMS
        );
    }

    #[test]
    fn missing_files_and_oversized_images_are_input_errors() {
        let missing = Source::Path(PathBuf::from(r"C:\emberwick-gibt-es-nicht\bild.png"));
        assert_eq!(decode(missing).err().unwrap().code, code::INVALID_INPUT);
        let huge = Source::Bgra {
            data: Vec::new(),
            width: 16_384,
            height: 16_384,
            stride: 16_384 * 4,
        };
        assert_eq!(decode(huge).err().unwrap().code, code::INVALID_INPUT);
    }

    #[test]
    fn results_carry_text_boxes_and_words() {
        let q = [
            Point::new(10.04, 20.0),
            Point::new(110.0, 20.0),
            Point::new(110.0, 40.0),
            Point::new(10.04, 40.0),
        ];
        let line = TextLine {
            text: "Hallo Welt".into(),
            confidence: 0.98765,
            quad: q,
            words: vec![Word {
                text: "Hallo".into(),
                quad: q,
                confidence: 0.9,
            }],
        };
        let image = Image {
            data: Vec::new(),
            width: 200,
            height: 100,
            stride: 800,
        };
        let v = result_json(&image, &[line.clone(), line]);
        assert_eq!(v["text"], "Hallo Welt\nHallo Welt");
        assert_eq!(
            v["lines"][0]["box"],
            json!({"x": 10.0, "y": 20.0, "width": 100.0, "height": 20.0})
        );
        assert_eq!(v["lines"][0]["confidence"], 0.988);
        assert_eq!(v["lines"][0]["words"][0]["text"], "Hallo");
        assert_eq!(v["lines"][0]["quad"][1], json!([110.0, 20.0]));
    }
}
