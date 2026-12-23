//! XM3600 captions, Open Images labels and the tag vocabulary.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use serde::Deserialize;

#[derive(Deserialize)]
pub struct Item {
    pub id: String,
    pub de: Vec<String>,
    pub en: Vec<String>,
}

pub struct Data {
    pub items: Vec<Item>,
    pub images: PathBuf,
}

impl Data {
    pub fn load(testdata: &Path) -> Result<Self> {
        let text = std::fs::read_to_string(testdata.join("xm3600.jsonl")).context("xm3600.jsonl (prepare_data.py captions)")?;
        let mut items: Vec<Item> = text.lines().filter(|l| !l.is_empty()).map(serde_json::from_str).collect::<Result<_, _>>()?;
        items.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(Self { items, images: testdata.join("images") })
    }

    pub fn path(&self, i: usize) -> PathBuf {
        self.images.join(format!("{}.jpg", self.items[i].id))
    }

    /// (caption, image index) for one language.
    pub fn queries(&self, lang: &str) -> Vec<(String, usize)> {
        let mut q = Vec::new();
        for (i, it) in self.items.iter().enumerate() {
            let caps = if lang == "de" { &it.de } else { &it.en };
            q.extend(caps.iter().map(|c| (c.trim().to_string(), i)));
        }
        q
    }
}

pub struct Tag {
    pub mid: String,
    pub en: String,
    pub de: String,
}

pub fn vocab(spike: &Path) -> Result<Vec<Tag>> {
    let text = std::fs::read_to_string(spike.join("scripts").join("vocab.tsv"))?;
    let mut v = Vec::new();
    for line in text.lines().filter(|l| !l.starts_with('#') && !l.trim().is_empty()) {
        let f: Vec<&str> = line.split('\t').collect();
        anyhow::ensure!(f.len() == 3, "vocab line {line:?}");
        v.push(Tag { mid: f[0].into(), en: f[1].into(), de: f[2].into() });
    }
    Ok(v)
}

/// Verified labels: `truth[image][tag] = Some(true|false)`, `None` = not verified.
pub struct Labels {
    pub truth: Vec<Vec<Option<bool>>>,
}

impl Labels {
    pub fn load(testdata: &Path, data: &Data, tags: &[Tag]) -> Result<Self> {
        let idx: HashMap<&str, usize> = data.items.iter().enumerate().map(|(i, it)| (it.id.as_str(), i)).collect();
        let tag: HashMap<&str, usize> = tags.iter().enumerate().map(|(i, t)| (t.mid.as_str(), i)).collect();
        let mut truth = vec![vec![None; tags.len()]; data.items.len()];
        let text = std::fs::read_to_string(testdata.join("labels.csv")).context("labels.csv (prepare_data.py labels)")?;
        for line in text.lines().skip(1) {
            let f: Vec<&str> = line.split(',').collect();
            if let (Some(&i), Some(&t)) = (idx.get(f[0]), tag.get(f[1])) {
                truth[i][t] = Some(f[2] == "1");
            }
        }
        Ok(Self { truth })
    }

    /// Images with at least `n` verified labels of any kind (from the CSV,
    /// not only the vocabulary) – the ones whose labels are worth scoring.
    pub fn well_labelled(testdata: &Path, data: &Data, n: usize) -> Result<Vec<bool>> {
        let idx: HashMap<&str, usize> = data.items.iter().enumerate().map(|(i, it)| (it.id.as_str(), i)).collect();
        let mut count = vec![0usize; data.items.len()];
        let text = std::fs::read_to_string(testdata.join("labels.csv"))?;
        for line in text.lines().skip(1) {
            if let Some(&i) = idx.get(line.split(',').next().unwrap_or("")) {
                count[i] += 1;
            }
        }
        Ok(count.into_iter().map(|c| c >= n).collect())
    }
}
