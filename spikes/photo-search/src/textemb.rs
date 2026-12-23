//! EmbeddingGemma-300m (4 bit), the text model the runtime already chose in
//! embed-bench; here it embeds captions so photos and notes share one index.

use std::path::Path;
use std::time::Instant;

use anyhow::Result;
use ort::environment::Environment;
use ort::session::Session;
use ort::value::Tensor;
use tokenizers::{EncodeOptions, Override, TruncationParams};

use crate::onnx;

pub const DIR: &str = "embeddinggemma-300m";
pub const QUERY: &str = "task: search result | query: ";

pub fn doc(text: &str) -> String {
    format!("title: none | text: {}", text.trim())
}

pub struct Gemma {
    session: Session,
    tok: tokenizers::Tokenizer,
    opts: EncodeOptions,
    pad: u32,
    pub load_secs: f64,
}

impl Gemma {
    pub fn load(env: &Environment, models: &Path, threads: usize) -> Result<Self> {
        let t = Instant::now();
        let dir = models.join(DIR);
        let tok = tokenizers::from_file(dir.join("tokenizer.json")).map_err(|e| anyhow::anyhow!("tokenizer: {e}"))?;
        let mut trunc = TruncationParams::default();
        trunc.max_length = 512;
        let opts = EncodeOptions::default().with_padding(Override::Off).with_truncation(trunc);
        let pad = tok.token_to_id("<pad>").unwrap_or(0);
        let session = onnx::session(env, &dir.join("model_q4.onnx"), threads)?;
        Ok(Self { session, tok, opts, pad, load_secs: t.elapsed().as_secs_f64() })
    }

    /// Sorted by length so batches pad little; results in input order.
    pub fn embed(&mut self, texts: &[String], batch: usize) -> Result<Vec<Vec<f32>>> {
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let enc = self.tok.encode(refs, &self.opts).wait().map_err(|e| anyhow::anyhow!("encode: {e}"))?;
        let seqs: Vec<Vec<u32>> = enc.iter().map(|e| e.ids().to_vec()).collect();
        let mut order: Vec<usize> = (0..seqs.len()).collect();
        order.sort_by_key(|&i| std::cmp::Reverse(seqs[i].len()));
        let mut out = vec![Vec::new(); seqs.len()];
        for group in order.chunks(batch.max(1)) {
            let b = group.len();
            let l = seqs[group[0]].len().max(1);
            let mut ids = vec![self.pad as i64; b * l];
            let mut mask = vec![0i64; b * l];
            for (r, &k) in group.iter().enumerate() {
                for (c, &t) in seqs[k].iter().enumerate() {
                    ids[r * l + c] = t as i64;
                    mask[r * l + c] = 1;
                }
            }
            let res = self.session.run(vec![
                ("input_ids".to_string(), ort::session::SessionInputValue::from(Tensor::from_array(([b, l], ids))?)),
                ("attention_mask".to_string(), Tensor::from_array(([b, l], mask))?.into()),
            ])?;
            let (shape, data) = res["sentence_embedding"].try_extract_tensor::<f32>()?;
            for (r, v) in onnx::rows(data, shape[1] as usize).into_iter().enumerate() {
                out[group[r]] = v;
            }
        }
        Ok(out)
    }
}
