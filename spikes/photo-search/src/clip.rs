//! Dual encoders (SigLIP 2, multilingual OpenCLIP): one image embedding per
//! photo, one text embedding per query, ranked by cosine.

use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result};
use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use tokenizers::{EncodeOptions, Override, TruncationParams};

use crate::onnx;
use crate::wic::{self, Fit, Interp, Wic};

#[derive(Clone, Debug)]
pub struct Spec {
    pub name: &'static str,
    pub dir: &'static str,
    pub vision: &'static str,
    pub text: &'static str,
    pub tokenizer: &'static str,
    pub fit: Fit,
    pub mean: [f32; 3],
    pub std: [f32; 3],
    /// Text is padded (and truncated) to exactly this many tokens: SigLIP
    /// pools the last position, so sequences must look like training (64);
    /// the OpenCLIP export takes a fixed [1, 77].
    pub text_len: usize,
    /// SigLIP was trained on lower-cased text.
    pub lowercase: bool,
    pub vision_out: &'static str,
    pub text_out: &'static str,
    pub license: &'static str,
}

const HALF: [f32; 3] = [0.5, 0.5, 0.5];
const CLIP_MEAN: [f32; 3] = [0.481_454_66, 0.457_827_5, 0.408_210_73];
const CLIP_STD: [f32; 3] = [0.268_629_54, 0.261_302_6, 0.275_777_1];

macro_rules! siglip {
    ($name:literal, $dir:literal, $vision:literal, $size:literal) => {
        siglip!($name, $dir, $vision, "text_model_quantized.onnx", $size)
    };
    ($name:literal, $dir:literal, $vision:literal, $text:literal, $size:literal) => {
        Spec {
            name: $name, dir: $dir, vision: $vision, text: $text, tokenizer: "tokenizer.json",
            fit: Fit::Squash($size, $size), mean: HALF, std: HALF, text_len: 64, lowercase: true,
            vision_out: "pooler_output", text_out: "pooler_output", license: "Apache-2.0",
        }
    };
}

pub static SPECS: &[Spec] = &[
    siglip!("siglip2-b16-224", "siglip2-b16-224", "vision_model_quantized.onnx", 224),
    siglip!("siglip2-b16-224-q4", "siglip2-b16-224", "vision_model_q4.onnx", 224),
    siglip!("siglip2-b16-224-fp32", "siglip2-b16-224", "vision_model.onnx", 224),
    // 4-bit weights in both towers, token table int8 (scripts/quantize_q4.py gather8).
    siglip!("siglip2-b16-224-q4g8", "siglip2-b16-224", "vision_model_q4.onnx", "text_model_q4g8.onnx", 224),
    siglip!("siglip2-b16-256-q4g8", "siglip2-b16-256", "vision_model_q4.onnx", "text_model_q4g8.onnx", 256),
    siglip!("siglip2-so400m-14-224-q4g8", "siglip2-so400m-14-224", "vision_model_q4.onnx", "text_model_q4g8.onnx", 224),
    Spec {
        name: "xlmr-b32", dir: "xlmr-b32", vision: "visual_int8.onnx", text: "textual_int8.onnx", tokenizer: "tokenizer.json",
        fit: Fit::CropShort(224), mean: CLIP_MEAN, std: CLIP_STD, text_len: 77, lowercase: false,
        vision_out: "", text_out: "", license: "MIT",
    },
    Spec {
        name: "xlmr-b32-fp32", dir: "xlmr-b32", vision: "visual_fp32.onnx", text: "textual_fp32.onnx", tokenizer: "tokenizer.json",
        fit: Fit::CropShort(224), mean: CLIP_MEAN, std: CLIP_STD, text_len: 77, lowercase: false,
        vision_out: "", text_out: "", license: "MIT",
    },
    Spec {
        name: "xlmr-b32-q4", dir: "xlmr-b32", vision: "visual_q4.onnx", text: "textual_q4g8.onnx", tokenizer: "tokenizer.json",
        fit: Fit::CropShort(224), mean: CLIP_MEAN, std: CLIP_STD, text_len: 77, lowercase: false,
        vision_out: "", text_out: "", license: "MIT",
    },
];

pub fn spec(name: &str) -> Result<&'static Spec> {
    SPECS.iter().find(|s| s.name == name).with_context(|| {
        let names: Vec<_> = SPECS.iter().map(|s| s.name).collect();
        format!("unknown model {name}; known: {names:?}")
    })
}

impl Spec {
    pub fn vision_path(&self, models: &Path) -> PathBuf {
        models.join(self.dir).join(self.vision)
    }

    pub fn text_paths(&self, models: &Path) -> Vec<PathBuf> {
        let d = models.join(self.dir);
        vec![d.join(self.text), d.join(self.tokenizer)]
    }

    pub fn disk(&self, models: &Path) -> (u64, u64) {
        let size = |p: &Path| std::fs::metadata(p).map(|m| m.len()).unwrap_or(0);
        (size(&self.vision_path(models)), self.text_paths(models).iter().map(|p| size(p)).sum())
    }
}

/// The Immich exports are traced with a fixed batch of 1.
pub fn fixed_batch_one(s: &Session) -> bool {
    match s.inputs()[0].dtype() {
        ort::value::ValueType::Tensor { shape, .. } => shape.first() == Some(&1),
        _ => false,
    }
}

/// First output, or the named one.
fn output<'a>(out: &'a ort::session::SessionOutputs, name: &str) -> Result<(Vec<usize>, &'a [f32])> {
    let v = if name.is_empty() { &out[0] } else { &out[name] };
    let (shape, data) = v.try_extract_tensor::<f32>()?;
    Ok((shape.iter().map(|&d| d as usize).collect(), data))
}

pub struct Vision {
    pub spec: &'static Spec,
    session: Session,
    pub interp: Interp,
    pub load_secs: f64,
}

impl Vision {
    pub fn load(env: &Environment, models: &Path, spec: &'static Spec, threads: usize, interp: Interp) -> Result<Self> {
        let t = Instant::now();
        let session = onnx::session(env, &spec.vision_path(models), threads)?;
        Ok(Self { spec, session, interp, load_secs: t.elapsed().as_secs_f64() })
    }

    pub fn describe(&self) -> String {
        onnx::describe(&self.session)
    }

    pub fn max_batch(&self) -> usize {
        if fixed_batch_one(&self.session) { 1 } else { usize::MAX }
    }

    /// Decoded and normalised model input for one file.
    pub fn prepare(&self, wic: &Wic, path: &Path, out: &mut Vec<f32>) -> Result<()> {
        let img = wic.load(path, self.spec.fit, self.interp)?;
        wic::to_chw(&img, self.spec.mean, self.spec.std, out);
        Ok(())
    }

    /// `pixels` holds `n` images back to back (CHW each).
    pub fn embed(&mut self, pixels: Vec<f32>, n: usize) -> Result<Vec<Vec<f32>>> {
        let (w, h) = self.spec.fit.out_size();
        let t = Tensor::from_array(([n, 3, h as usize, w as usize], pixels))?;
        let input = self.session.inputs()[0].name().to_string();
        let out = self.session.run(vec![(input, ort::session::SessionInputValue::from(t))])?;
        let (shape, data) = output(&out, self.spec.vision_out)?;
        Ok(onnx::rows(data, *shape.last().unwrap()))
    }
}

pub struct Text {
    pub spec: &'static Spec,
    session: Session,
    tok: tokenizers::Tokenizer,
    opts: EncodeOptions,
    pad: u32,
    pub lowercase: bool,
    pub load_secs: f64,
}

impl Text {
    pub fn load(env: &Environment, models: &Path, spec: &'static Spec, threads: usize) -> Result<Self> {
        let t = Instant::now();
        let dir = models.join(spec.dir);
        let tok = tokenizers::from_file(dir.join(spec.tokenizer)).map_err(|e| anyhow::anyhow!("tokenizer: {e}"))?;
        let mut trunc = TruncationParams::default();
        trunc.max_length = spec.text_len;
        let opts = EncodeOptions::default().with_padding(Override::Off).with_truncation(trunc);
        let pad = ["<pad>", "[PAD]"].iter().find_map(|t| tok.token_to_id(t)).unwrap_or(0);
        let session = onnx::session(env, &dir.join(spec.text), threads)?;
        Ok(Self { spec, session, tok, opts, pad, lowercase: spec.lowercase, load_secs: t.elapsed().as_secs_f64() })
    }

    pub fn describe(&self) -> String {
        onnx::describe(&self.session)
    }

    pub fn ids(&self, text: &str) -> Result<Vec<u32>> {
        let t = if self.lowercase { text.to_lowercase() } else { text.to_string() };
        let enc = self.tok.encode(t.as_str(), &self.opts).wait().map_err(|e| anyhow::anyhow!("encode: {e}"))?;
        Ok(enc[0].ids().to_vec())
    }

    pub fn embed(&mut self, texts: &[String], batch: usize) -> Result<Vec<Vec<f32>>> {
        let mut res = Vec::with_capacity(texts.len());
        let batch = if fixed_batch_one(&self.session) { 1 } else { batch.max(1) };
        for group in texts.chunks(batch) {
            let seqs: Vec<Vec<u32>> = group.iter().map(|t| self.ids(t)).collect::<Result<_>>()?;
            let l = self.spec.text_len;
            let b = seqs.len();
            let mut ids = vec![self.pad as i64; b * l];
            let mut mask = vec![0i64; b * l];
            for (r, s) in seqs.iter().enumerate() {
                for (c, &t) in s.iter().enumerate() {
                    ids[r * l + c] = t as i64;
                    mask[r * l + c] = 1;
                }
            }
            let mut feed: Vec<(String, ort::session::SessionInputValue)> = Vec::new();
            for i in self.session.inputs() {
                let v = if i.name().contains("mask") { mask.clone() } else { ids.clone() };
                let int32 = matches!(i.dtype(), ort::value::ValueType::Tensor { ty: ort::value::TensorElementType::Int32, .. });
                if int32 {
                    let v: Vec<i32> = v.into_iter().map(|x| x as i32).collect();
                    feed.push((i.name().to_string(), Tensor::from_array(([b, l], v))?.into()));
                } else {
                    feed.push((i.name().to_string(), Tensor::from_array(([b, l], v))?.into()));
                }
            }
            let out = self.session.run(feed)?;
            let (shape, data) = output(&out, self.spec.text_out)?;
            res.extend(onnx::rows(data, *shape.last().unwrap()));
        }
        Ok(res)
    }
}
