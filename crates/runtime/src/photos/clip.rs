//! SigLIP 2 B/16-224: the vision tower turns a photo into a vector, the text tower
//! a query into one in the same space. Loaded separately: indexing needs only the
//! vision tower (~120 MB), a search only the text tower (~300 MB).
//!
//! From `spikes/photo-search`: both towers as 4-bit MatMulNBits (the dynamic int8
//! exports lose a third of the quality), the text tower's 256k token table as int8;
//! text lower-cased (SigLIP was trained on lower-case text; German nouns otherwise
//! become foreign tokens) and padded to exactly 64 tokens, because the model pools
//! the last position.

use std::path::{Path, PathBuf};

use emberwick_core::config::Config;
use emberwick_core::files;
use emberwick_ort::ort;
use ort::session::Session;
use ort::session::builder::GraphOptimizationLevel;
use ort::value::{Tensor, TensorElementType, ValueType};
use tokenizers::{EncodeOptions, Override, TruncationParams};

use super::decode::SIZE;
use crate::rpc::RpcError;
use crate::vector;

/// Package in `emberwick_models::PACKAGES`.
pub const PACKAGE: &str = "photos";
pub const NAME: &str = "siglip2-b16-224";
const FOLDER: &str = r"photos\siglip2-b16-224";
const VISION: &str = "vision_model_q4.onnx";
const TEXT: &str = "text_model_q4g8.onnx";
const TOKENIZER: &str = "tokenizer.json";
pub const DIM: usize = 768;
const TEXT_LEN: usize = 64;
/// Texts per run of the text tower when many are embedded (the tag vocabulary). One at
/// a time is faster here: the 484 vocabulary texts took 65 s one by one and 89 s in
/// runs of 16 (2 threads).
const TEXT_BATCH: usize = 1;

/// Name plus the start of the vision graph's checksum: photo vectors of another model
/// or revision are made again. The text tower belongs to the same package and release.
pub fn model_id() -> String {
    let sum = emberwick_models::Package::by_id(PACKAGE)
        .and_then(|p| p.files.iter().find(|f| f.rel.ends_with(VISION)))
        .map_or("", |f| &f.sha256[..12]);
    format!("{NAME}@{sum}")
}

pub fn dir(models_dir: &Path) -> PathBuf {
    models_dir.join(FOLDER)
}

fn session(model: &Path, ort_dll: &Path, threads: usize) -> Result<Session, RpcError> {
    // ONNX Runtime opens the graph itself.
    emberwick_ort::check_file(model).map_err(|e| RpcError::unavailable(format!("{}: {e}", model.display())))?;
    let env = emberwick_ort::environment(ort_dll).map_err(|e| RpcError::unavailable(e.to_string()))?;
    // Builder errors are not Send; converting inside the closure drops them.
    let build = || -> ort::Result<Session> {
        Session::builder(&env)?
            .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(true).build()])?
            .with_optimization_level(GraphOptimizationLevel::All)?
            .with_intra_threads(threads)?
            .with_inter_threads(1)?
            .with_intra_op_spinning(false)?
            .with_memory_pattern(false)?
            .commit_from_file(model)
    };
    build().map_err(|e| RpcError::unavailable(format!("{}: {e}", model.display())))
}

fn output(out: &ort::session::SessionOutputs, rows: usize) -> ort::Result<Vec<Vec<f32>>> {
    let v = out.get("pooler_output").unwrap_or(&out[0]);
    let (_, data) = v.try_extract_tensor::<f32>()?;
    let dim = data.len() / rows.max(1);
    Ok(data
        .chunks_exact(dim.max(1))
        .map(|r| {
            let mut r = r.to_vec();
            vector::normalize(&mut r);
            r
        })
        .collect())
}

pub struct Vision {
    session: Session,
    input: String,
}

impl Vision {
    pub fn load(models_dir: &Path, ort_dll: &Path, threads: usize) -> Result<Self, RpcError> {
        let session = session(&dir(models_dir).join(VISION), ort_dll, threads)?;
        let input = session
            .inputs()
            .first()
            .map(|i| i.name().to_string())
            .unwrap_or_else(|| "pixel_values".into());
        Ok(Self { session, input })
    }

    /// A unit vector for one photo; `chw` from [`super::decode::to_chw`].
    pub fn embed(&mut self, chw: Vec<f32>) -> Result<Vec<f32>, String> {
        let s = SIZE as usize;
        if chw.len() != 3 * s * s {
            return Err(format!("{} statt {} Eingabewerte", chw.len(), 3 * s * s));
        }
        let run = || -> ort::Result<Vec<Vec<f32>>> {
            let t = Tensor::from_array(([1usize, 3, s, s], chw))?;
            let out = self.session.run(vec![(self.input.clone(), ort::session::SessionInputValue::from(t))])?;
            output(&out, 1)
        };
        let v = run().map_err(|e| e.to_string())?.pop().unwrap_or_default();
        if v.len() != DIM {
            return Err(format!("Das Modell lieferte {} statt {DIM} Dimensionen.", v.len()));
        }
        Ok(v)
    }
}

pub struct Text {
    session: Session,
    tok: tokenizers::Tokenizer,
    pad: u32,
    /// Input names, and whether the graph wants int32 ids.
    inputs: Vec<(String, bool)>,
}

impl Text {
    pub fn load(models_dir: &Path, ort_dll: &Path, threads: usize) -> Result<Self, RpcError> {
        let d = dir(models_dir);
        let tok_path = d.join(TOKENIZER);
        // Read through the guard; the tokenizer itself only parses bytes.
        let bytes = files::read(&tok_path).map_err(|e| RpcError::unavailable(format!("{}: {e}", tok_path.display())))?;
        let tok = tokenizers::from_bytes(&bytes).map_err(|e| RpcError::unavailable(format!("{}: {e}", tok_path.display())))?;
        let pad = ["<pad>", "[PAD]"].iter().find_map(|t| tok.token_to_id(t)).unwrap_or(0);
        let session = session(&d.join(TEXT), ort_dll, threads)?;
        let inputs = session
            .inputs()
            .iter()
            .map(|i| {
                let int32 = matches!(i.dtype(), ValueType::Tensor { ty: TensorElementType::Int32, .. });
                (i.name().to_string(), int32)
            })
            .collect();
        Ok(Self { session, tok, pad, inputs })
    }

    /// Token ids of a lower-cased text, at most 64.
    pub fn ids(&self, text: &str) -> Result<Vec<u32>, String> {
        let mut trunc = TruncationParams::default();
        trunc.max_length = TEXT_LEN;
        let opts = EncodeOptions::default().with_padding(Override::Off).with_truncation(trunc);
        let lower = text.trim().to_lowercase();
        let enc = self.tok.encode(lower.as_str(), &opts).wait().map_err(|e| e.to_string())?;
        Ok(enc.first().map(|e| e.ids().to_vec()).unwrap_or_default())
    }

    /// Unit vectors for `texts`, in batches.
    pub fn embed(&mut self, texts: &[&str]) -> Result<Vec<Vec<f32>>, String> {
        let mut res = Vec::with_capacity(texts.len());
        for group in texts.chunks(TEXT_BATCH) {
            let seqs: Vec<Vec<u32>> = group.iter().map(|t| self.ids(t)).collect::<Result<_, _>>()?;
            let (b, l) = (seqs.len(), TEXT_LEN);
            let mut ids = vec![self.pad as i64; b * l];
            let mut mask = vec![0i64; b * l];
            for (r, s) in seqs.iter().enumerate() {
                for (c, &t) in s.iter().take(l).enumerate() {
                    ids[r * l + c] = t as i64;
                    mask[r * l + c] = 1;
                }
            }
            let run = |this: &mut Self| -> ort::Result<Vec<Vec<f32>>> {
                let mut feed: Vec<(String, ort::session::SessionInputValue)> = Vec::new();
                for (name, int32) in &this.inputs {
                    let v = if name.contains("mask") { &mask } else { &ids };
                    let value: ort::session::SessionInputValue = if *int32 {
                        let v: Vec<i32> = v.iter().map(|&x| x as i32).collect();
                        Tensor::from_array(([b, l], v))?.into()
                    } else {
                        Tensor::from_array(([b, l], v.clone()))?.into()
                    };
                    feed.push((name.clone(), value));
                }
                let out = this.session.run(feed)?;
                output(&out, b)
            };
            let rows = run(self).map_err(|e| e.to_string())?;
            if rows.iter().any(|r| r.len() != DIM) {
                return Err(format!("Das Modell lieferte nicht {DIM} Dimensionen."));
            }
            res.extend(rows);
        }
        Ok(res)
    }

    pub fn embed_one(&mut self, text: &str) -> Result<Vec<f32>, String> {
        self.embed(&[text])?.pop().ok_or_else(|| "keine Ausgabe".to_string())
    }
}

pub fn load_vision(cfg: &Config) -> Result<Vision, RpcError> {
    let threads = crate::power::index_threads(cfg);
    Vision::load(&emberwick_core::paths::models_dir(), &emberwick_core::paths::ort_dll(), threads)
}

pub fn load_text(cfg: &Config) -> Result<Text, RpcError> {
    let threads = crate::power::index_threads(cfg);
    Text::load(&emberwick_core::paths::models_dir(), &emberwick_core::paths::ort_dll(), threads)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use emberwick_core::test_assets;

    const GROUP: &str = test_assets::PHOTO_MODEL;

    pub fn available() -> bool {
        files::init_for_tests();
        let d = dir(&emberwick_core::paths::models_dir());
        let ort = emberwick_core::paths::ort_dll();
        test_assets::available(&[
            (test_assets::ORT, &ort),
            (GROUP, &d.join(VISION)),
            (GROUP, &d.join(TEXT)),
            (GROUP, &d.join(TOKENIZER)),
        ])
    }

    pub fn vision() -> Vision {
        Vision::load(&emberwick_core::paths::models_dir(), &emberwick_core::paths::ort_dll(), crate::power::ECO_THREADS)
            .unwrap_or_else(|e| panic!("{}", e.message))
    }

    pub fn text() -> Text {
        Text::load(&emberwick_core::paths::models_dir(), &emberwick_core::paths::ort_dll(), crate::power::ECO_THREADS)
            .unwrap_or_else(|e| panic!("{}", e.message))
    }

    #[test]
    fn model_id_names_the_vision_graph() {
        assert_eq!(model_id(), "siglip2-b16-224@03e61be280fb");
    }

    #[test]
    fn text_is_lower_cased_and_batches_match_single_runs() {
        if !available() {
            return;
        }
        let mut t = text();
        assert_eq!(t.ids("Ein Hund").unwrap(), t.ids("ein hund").unwrap());
        assert!(t.ids(&"sehr lange beschreibung ".repeat(40)).unwrap().len() <= TEXT_LEN);
        let texts = ["hund", "katze", "ein foto von einem strand"];
        let batch = t.embed(&texts).unwrap();
        for (i, s) in texts.iter().enumerate() {
            let one = t.embed_one(s).unwrap();
            let dot: f32 = one.iter().zip(&batch[i]).map(|(a, b)| a * b).sum();
            assert!(dot > 0.999, "{s}: {dot}");
        }
    }
}
