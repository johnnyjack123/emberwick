//! Retrieval and tagging metrics, and plain f32 matrices on disk.

use std::path::Path;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::data::Labels;
use crate::onnx::dot;

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct Ret {
    pub n: usize,
    pub r1: f64,
    pub r5: f64,
    pub r10: f64,
    pub mrr10: f64,
}

impl std::fmt::Display for Ret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "R@1 {:.3}  R@5 {:.3}  R@10 {:.3}  MRR@10 {:.3}  (n={})", self.r1, self.r5, self.r10, self.mrr10, self.n)
    }
}

/// Rank of the one correct image per query among all images (ties count against it).
pub fn retrieval_from_scores(scores: impl Fn(usize) -> Vec<f32>, gold: &[usize]) -> Ret {
    let mut r = Ret { n: gold.len(), ..Default::default() };
    for (q, &g) in gold.iter().enumerate() {
        let s = scores(q);
        let gs = s[g];
        let rank = 1 + s.iter().enumerate().filter(|&(i, &v)| i != g && v >= gs).count();
        r.r1 += (rank <= 1) as u8 as f64;
        r.r5 += (rank <= 5) as u8 as f64;
        r.r10 += (rank <= 10) as u8 as f64;
        if rank <= 10 {
            r.mrr10 += 1.0 / rank as f64;
        }
    }
    let n = gold.len().max(1) as f64;
    r.r1 /= n;
    r.r5 /= n;
    r.r10 /= n;
    r.mrr10 /= n;
    r
}

pub fn retrieval(queries: &[Vec<f32>], gold: &[usize], images: &[Vec<f32>]) -> Ret {
    retrieval_from_scores(|q| images.iter().map(|im| dot(&queries[q], im)).collect(), gold)
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Tagging {
    /// Tags with at least 3 verified positives in the scored images.
    pub tags: usize,
    pub images: usize,
    /// Open Images style: per tag, AP over the images verified for it (yes or no).
    pub map_verified: f64,
    /// Per tag as a search query: share of verified positives among the
    /// first 10 images (unverified count as misses, so a lower bound).
    pub p10_query: f64,
    /// Per image, the top 5 tags: verified positives / 5 (lower bound).
    pub p5: f64,
    /// Same, counting only tags with a verdict (yes or no).
    pub p5_verified: f64,
    /// Per image: share of its positive vocabulary labels among the top 5 / top 10.
    pub r5: f64,
    pub r10: f64,
}

impl std::fmt::Display for Tagging {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "mAP {:.3}  P@10(query) {:.3}  P@5 {:.3} (verified {:.3})  R@5 {:.3}  R@10 {:.3}  ({} tags, {} images)",
            self.map_verified, self.p10_query, self.p5, self.p5_verified, self.r5, self.r10, self.tags, self.images
        )
    }
}

/// `scores[image][tag]`; only images with `use_image` count.
pub fn tagging(scores: &[Vec<f32>], labels: &Labels, use_image: &[bool]) -> Tagging {
    let imgs: Vec<usize> = (0..scores.len()).filter(|&i| use_image[i]).collect();
    let ntags = scores.first().map_or(0, Vec::len);
    let mut t = Tagging { images: imgs.len(), ..Default::default() };
    let mut ap_sum = 0.0;
    let mut p10_sum = 0.0;
    for tag in 0..ntags {
        let pos = imgs.iter().filter(|&&i| labels.truth[i][tag] == Some(true)).count();
        if pos < 3 {
            continue;
        }
        t.tags += 1;
        // AP over verified images only.
        let mut ver: Vec<(f32, bool)> = imgs.iter().filter_map(|&i| labels.truth[i][tag].map(|y| (scores[i][tag], y))).collect();
        ver.sort_by(|a, b| b.0.total_cmp(&a.0));
        let (mut hits, mut ap) = (0.0, 0.0);
        for (k, &(_, y)) in ver.iter().enumerate() {
            if y {
                hits += 1.0;
                ap += hits / (k + 1) as f64;
            }
        }
        ap_sum += ap / pos as f64;
        // Search view: top 10 among all scored images.
        let mut all: Vec<(f32, usize)> = imgs.iter().map(|&i| (scores[i][tag], i)).collect();
        all.sort_by(|a, b| b.0.total_cmp(&a.0));
        p10_sum += all.iter().take(10).filter(|&&(_, i)| labels.truth[i][tag] == Some(true)).count() as f64 / 10.0;
    }
    t.map_verified = ap_sum / t.tags.max(1) as f64;
    t.p10_query = p10_sum / t.tags.max(1) as f64;
    let (mut p5, mut p5v, mut nv, mut r5, mut r10, mut nr) = (0.0, 0.0, 0usize, 0.0, 0.0, 0usize);
    for &i in &imgs {
        let mut order: Vec<usize> = (0..ntags).collect();
        order.sort_by(|&a, &b| scores[i][b].total_cmp(&scores[i][a]));
        let top5 = &order[..5.min(ntags)];
        let hits5 = top5.iter().filter(|&&k| labels.truth[i][k] == Some(true)).count();
        p5 += hits5 as f64 / 5.0;
        let verdicts = top5.iter().filter(|&&k| labels.truth[i][k].is_some()).count();
        if verdicts > 0 {
            p5v += hits5 as f64 / verdicts as f64;
            nv += 1;
        }
        let npos = (0..ntags).filter(|&k| labels.truth[i][k] == Some(true)).count();
        if npos > 0 {
            let hits10 = order[..10.min(ntags)].iter().filter(|&&k| labels.truth[i][k] == Some(true)).count();
            r5 += hits5 as f64 / npos as f64;
            r10 += hits10 as f64 / npos as f64;
            nr += 1;
        }
    }
    let n = imgs.len().max(1) as f64;
    t.p5 = p5 / n;
    t.p5_verified = p5v / nv.max(1) as f64;
    t.r5 = r5 / nr.max(1) as f64;
    t.r10 = r10 / nr.max(1) as f64;
    t
}

#[derive(Clone, Debug, Serialize)]
pub struct Threshold {
    pub cos: f32,
    /// Tags at or above the threshold per image, on average.
    pub tags_per_image: f64,
    /// Share of verified positives among predicted tags that have a verdict.
    pub precision_verified: f64,
    /// Share of all verified positives (vocabulary) that are predicted.
    pub recall: f64,
}

/// Fixed cosine thresholds for storing tags: what an index would keep per photo.
pub fn thresholds(scores: &[Vec<f32>], labels: &Labels, use_image: &[bool], cuts: &[f32]) -> Vec<Threshold> {
    let imgs: Vec<usize> = (0..scores.len()).filter(|&i| use_image[i]).collect();
    cuts.iter()
        .map(|&c| {
            let (mut pred, mut tp, mut fp, mut pos) = (0usize, 0usize, 0usize, 0usize);
            for &i in &imgs {
                for (t, &s) in scores[i].iter().enumerate() {
                    let truth = labels.truth[i][t];
                    pos += (truth == Some(true)) as usize;
                    if s >= c {
                        pred += 1;
                        match truth {
                            Some(true) => tp += 1,
                            Some(false) => fp += 1,
                            None => {}
                        }
                    }
                }
            }
            Threshold {
                cos: c,
                tags_per_image: pred as f64 / imgs.len().max(1) as f64,
                precision_verified: tp as f64 / (tp + fp).max(1) as f64,
                recall: tp as f64 / pos.max(1) as f64,
            }
        })
        .collect()
}

/// Per-tag centring: subtracts each tag's mean score over the collection, so
/// tags whose text sits close to every image stop dominating the top-k.
pub fn centre_tags(scores: &mut [Vec<f32>]) {
    let n = scores.len().max(1) as f32;
    let ntags = scores.first().map_or(0, Vec::len);
    for t in 0..ntags {
        let m = scores.iter().map(|r| r[t]).sum::<f32>() / n;
        scores.iter_mut().for_each(|r| r[t] -= m);
    }
}

/// int8 per vector (scale = max |x| / 127), dequantised again: what an index
/// with 1 byte per dimension would return.
pub fn int8_roundtrip(v: &[Vec<f32>]) -> Vec<Vec<f32>> {
    v.iter()
        .map(|r| {
            let m = r.iter().fold(0f32, |a, &x| a.max(x.abs())).max(1e-12);
            let s = m / 127.0;
            r.iter().map(|&x| (x / s).round().clamp(-127.0, 127.0) * s).collect()
        })
        .collect()
}

pub fn save(path: &Path, rows: &[Vec<f32>]) -> Result<()> {
    if let Some(p) = path.parent() {
        std::fs::create_dir_all(p)?;
    }
    let d = rows.first().map_or(0, Vec::len);
    let mut buf = Vec::with_capacity(8 + rows.len() * d * 4);
    buf.extend_from_slice(&(rows.len() as u32).to_le_bytes());
    buf.extend_from_slice(&(d as u32).to_le_bytes());
    for r in rows {
        for x in r {
            buf.extend_from_slice(&x.to_le_bytes());
        }
    }
    std::fs::write(path, buf)?;
    Ok(())
}

pub fn load(path: &Path) -> Result<Vec<Vec<f32>>> {
    let b = std::fs::read(path).with_context(|| format!("{}", path.display()))?;
    let n = u32::from_le_bytes(b[0..4].try_into()?) as usize;
    let d = u32::from_le_bytes(b[4..8].try_into()?) as usize;
    anyhow::ensure!(b.len() == 8 + n * d * 4, "{}: bad size", path.display());
    Ok((0..n)
        .map(|i| (0..d).map(|k| f32::from_le_bytes(b[8 + (i * d + k) * 4..12 + (i * d + k) * 4].try_into().unwrap())).collect())
        .collect())
}
