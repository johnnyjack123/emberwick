//! Florence-2 captions with the onnx-community export: vision encoder, token
//! embeddings, BART encoder and the merged decoder with KV cache.

use std::collections::HashSet;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};
use ort::environment::Environment;
use ort::session::{Session, SessionInputValue};
use ort::value::{DynValue, Tensor};
use tokenizers::{EncodeOptions, Override};

use crate::onnx;
use crate::wic::{self, Fit, Interp, Wic};

const LAYERS: usize = 6;
const HEADS: usize = 12;
const HEAD_DIM: usize = 64;
const DECODER_START: u32 = 2;
const BOS: u32 = 0;
const EOS: u32 = 2;
/// From generation_config.json; greedy instead of its 3 beams (3x decoder cost).
const NO_REPEAT_NGRAM: usize = 3;
pub const SIZE: u32 = 768;
const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
const STD: [f32; 3] = [0.229, 0.224, 0.225];

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Task {
    Caption,
    Detailed,
    MoreDetailed,
}

impl Task {
    pub fn parse(s: &str) -> Result<Self> {
        Ok(match s {
            "caption" => Task::Caption,
            "detailed" => Task::Detailed,
            "more" => Task::MoreDetailed,
            _ => anyhow::bail!("unknown task {s} (caption | detailed | more)"),
        })
    }

    /// Florence2Processor's prompt for the task token.
    fn prompt(self) -> &'static str {
        match self {
            Task::Caption => "What does the image describe?",
            Task::Detailed => "Describe in detail what is shown in the image.",
            Task::MoreDetailed => "Describe with a paragraph what is shown in the image.",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize)]
pub struct Timing {
    pub vision: f64,
    pub encoder: f64,
    pub decoder: f64,
    pub tokens: usize,
}

pub struct Florence {
    vision: Session,
    embed: Session,
    encoder: Session,
    decoder: Session,
    tok: tokenizers::Tokenizer,
    pub load_secs: f64,
}

fn run1(s: &mut Session, name: &str, v: SessionInputValue<'_>) -> Result<DynValue> {
    let mut out = s.run(vec![(name.to_string(), v)])?;
    let first = out.keys().next().context("no output")?.to_string();
    out.remove(&first).context("output")
}

impl Florence {
    pub fn load(env: &Environment, dir: &Path, vision: &str, decoder: &str, threads: usize) -> Result<Self> {
        let t = Instant::now();
        let tok = tokenizers::from_file(dir.join("tokenizer.json")).map_err(|e| anyhow::anyhow!("tokenizer: {e}"))?;
        Ok(Self {
            vision: onnx::session(env, &dir.join(vision), threads)?,
            embed: onnx::session(env, &dir.join("embed_tokens_quantized.onnx"), threads)?,
            encoder: onnx::session(env, &dir.join("encoder_model_quantized.onnx"), threads)?,
            decoder: onnx::session(env, &dir.join(decoder), threads)?,
            tok,
            load_secs: t.elapsed().as_secs_f64(),
        })
    }

    pub fn prepare(wic: &Wic, path: &Path, interp: Interp, out: &mut Vec<f32>) -> Result<()> {
        let img = wic.load(path, Fit::Squash(SIZE, SIZE), interp)?;
        wic::to_chw(&img, MEAN, STD, out);
        Ok(())
    }

    fn embed_ids(&mut self, ids: &[u32]) -> Result<(Vec<usize>, Vec<f32>)> {
        let ids: Vec<i64> = ids.iter().map(|&i| i as i64).collect();
        let t = Tensor::from_array(([1usize, ids.len()], ids))?;
        let v = run1(&mut self.embed, "input_ids", t.into())?;
        let (shape, data) = v.try_extract_tensor::<f32>()?;
        Ok((shape.iter().map(|&d| d as usize).collect(), data.to_vec()))
    }

    pub fn caption(&mut self, pixels: Vec<f32>, task: Task, max_new: usize) -> Result<(String, Timing)> {
        let t0 = Instant::now();
        let feats = self.image_features(pixels)?;
        let vision = t0.elapsed().as_secs_f64();
        let (text, mut tm) = self.generate(&feats, task, max_new)?;
        tm.vision = vision;
        Ok((text, tm))
    }

    /// Vision encoder output `[577 * 768]`; the expensive part, shared by all tasks.
    pub fn image_features(&mut self, pixels: Vec<f32>) -> Result<Vec<f32>> {
        let px = Tensor::from_array(([1usize, 3, SIZE as usize, SIZE as usize], pixels))?;
        let img = run1(&mut self.vision, "pixel_values", px.into())?;
        let (_, idata) = img.try_extract_tensor::<f32>()?;
        Ok(idata.to_vec())
    }

    pub fn generate(&mut self, idata: &[f32], task: Task, max_new: usize) -> Result<(String, Timing)> {
        let mut tm = Timing::default();
        let n_img = idata.len() / 768;
        let t1 = Instant::now();
        let opts = EncodeOptions::default().with_padding(Override::Off);
        let enc = self.tok.encode(task.prompt(), &opts).wait().map_err(|e| anyhow::anyhow!("encode: {e}"))?;
        let prompt: Vec<u32> = enc[0].ids().to_vec();
        let (_, pdata) = self.embed_ids(&prompt)?;
        let s = n_img + prompt.len();
        let mut embeds = Vec::with_capacity(s * 768);
        embeds.extend_from_slice(idata);
        embeds.extend_from_slice(&pdata);
        let mask = Tensor::from_array(([1usize, s], vec![1i64; s]))?;
        let out = self.encoder.run(vec![
            ("attention_mask".to_string(), SessionInputValue::from(mask)),
            ("inputs_embeds".to_string(), Tensor::from_array(([1usize, s, 768usize], embeds))?.into()),
        ])?;
        let (_, hidden) = out["last_hidden_state"].try_extract_tensor::<f32>()?;
        let hidden = hidden.to_vec();
        drop(out);
        tm.encoder = t1.elapsed().as_secs_f64();

        let t2 = Instant::now();
        let empty = |part: &str| -> Result<Vec<(String, DynValue)>> {
            let mut v = Vec::new();
            for l in 0..LAYERS {
                for kv in ["key", "value"] {
                    let t = Tensor::from_array(([1usize, HEADS, 0, HEAD_DIM], Vec::<f32>::new()))?;
                    v.push((format!("past_key_values.{l}.{part}.{kv}"), t.into_dyn()));
                }
            }
            Ok(v)
        };
        // Self-attention cache grows each step; the cross-attention cache is
        // computed once at step 0 (the cached branch only returns placeholders).
        let mut dec_past = empty("decoder")?;
        let mut enc_past = empty("encoder")?;
        let mask = Tensor::from_array(([1usize, s], vec![1i64; s]))?.into_dyn();
        let states = Tensor::from_array(([1usize, s, 768usize], hidden))?.into_dyn();
        let mut generated: Vec<u32> = vec![DECODER_START];
        for step in 0..max_new {
            let (_, e) = self.embed_ids(&generated[generated.len() - 1..])?;
            let mut feed: Vec<(String, SessionInputValue)> = vec![
                ("encoder_attention_mask".into(), (&mask).into()),
                ("encoder_hidden_states".into(), (&states).into()),
                ("inputs_embeds".into(), Tensor::from_array(([1usize, 1usize, 768usize], e))?.into()),
                ("use_cache_branch".into(), Tensor::from_array(([1usize], vec![step > 0]))?.into()),
            ];
            for (name, v) in dec_past.iter().chain(enc_past.iter()) {
                feed.push((name.clone(), v.into()));
            }
            let mut out = self.decoder.run(feed).with_context(|| format!("decoder step {step}"))?;
            let next = {
                let (_, logits) = out["logits"].try_extract_tensor::<f32>()?;
                if step == 0 {
                    BOS
                } else {
                    let banned = banned_tokens(&generated[1..], NO_REPEAT_NGRAM);
                    let mut best = (f32::NEG_INFINITY, EOS);
                    for (i, &v) in logits.iter().enumerate() {
                        if v > best.0 && !banned.contains(&(i as u32)) {
                            best = (v, i as u32);
                        }
                    }
                    best.1
                }
            };
            let mut new_dec = Vec::with_capacity(dec_past.len());
            let mut new_enc = Vec::new();
            for l in 0..LAYERS {
                for kv in ["key", "value"] {
                    new_dec.push((format!("past_key_values.{l}.decoder.{kv}"), out.remove(format!("present.{l}.decoder.{kv}")).context("present")?));
                    if step == 0 {
                        new_enc.push((format!("past_key_values.{l}.encoder.{kv}"), out.remove(format!("present.{l}.encoder.{kv}")).context("present")?));
                    }
                }
            }
            drop(out);
            dec_past = new_dec;
            if step == 0 {
                enc_past = new_enc;
            }
            generated.push(next);
            tm.tokens += 1;
            if next == EOS {
                break;
            }
        }
        tm.decoder = t2.elapsed().as_secs_f64();
        let text = self.tok.decode(&generated, &tokenizers::DecodeOptions::default()).map_err(|e| anyhow::anyhow!("decode: {e}"))?;
        Ok((text.trim().to_string(), tm))
    }
}
/// Tokens that would repeat an n-gram already in `seq` (HF no_repeat_ngram_size).
fn banned_tokens(seq: &[u32], n: usize) -> HashSet<u32> {
    let mut banned = HashSet::new();
    if seq.len() + 1 < n {
        return banned;
    }
    let prefix = &seq[seq.len() + 1 - n..];
    for w in seq.windows(n) {
        if &w[..n - 1] == prefix {
            banned.insert(w[n - 1]);
        }
    }
    banned
}
