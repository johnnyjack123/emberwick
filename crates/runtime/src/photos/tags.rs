//! Tags from a fixed, hand-translated vocabulary (`vocab.tsv`, 242 Open Images
//! labels with a German word each): a tag fits a photo when the cosine between the
//! photo's vector and the tag's vector reaches a fixed threshold.
//!
//! From `spikes/photo-search` ("Feste Schwelle statt Top-k"): one subject needs two
//! tags, a market scene ten, so a threshold beats a fixed number. With the German
//! words, each the mean of "{tag}" and "ein Foto von {tag}":
//! cos ≥ 0.075 gives 8.9 tags per photo at 83 % precision, ≥ 0.086 3.8 at 88 %,
//! ≥ 0.097 1.5 at 91 %. Stored from [`STORE`] (at most [`MAX_TAGS`], with their
//! values), shown and searchable from [`SHOW`]. The thresholds hold only for this
//! model and vocabulary.
//!
//! The tag vectors need the text tower once per model; they are cached in the
//! module's data folder, so indexing afterwards runs with the vision tower alone.

use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use emberwick_core::files;

use super::clip::{self, DIM};

/// Stored from here.
pub const STORE: f32 = 0.08;
/// Shown to the user and found by keyword from here.
pub const SHOW: f32 = 0.09;
pub const MAX_TAGS: usize = 10;

const VOCAB: &str = include_str!("vocab.tsv");
const MAGIC: &[u8; 8] = b"EWTAGS01";

/// One vocabulary entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Word {
    /// The English name, also the tag's id in the index (`dog`).
    pub en: String,
    pub de: String,
}

/// The vocabulary in file order.
pub fn vocabulary() -> Vec<Word> {
    VOCAB
        .lines()
        .filter(|l| !l.starts_with('#') && !l.trim().is_empty())
        .filter_map(|l| {
            let mut cols = l.trim_end_matches('\r').split('\t');
            let (_mid, en, de) = (cols.next()?, cols.next()?, cols.next()?);
            Some(Word {
                en: en.trim().to_string(),
                de: de.trim().to_string(),
            })
        })
        .collect()
}

/// A word by its id, without loading anything.
pub fn word(en: &str) -> Option<&'static Word> {
    static WORDS: std::sync::OnceLock<Vec<Word>> = std::sync::OnceLock::new();
    WORDS.get_or_init(vocabulary).iter().find(|w| w.en == en)
}

/// What the model embeds for a word: the bare word and the photo template, averaged.
pub fn templates(w: &Word) -> [String; 2] {
    [w.de.clone(), format!("ein Foto von {}", w.de)]
}

/// Changes with the model, the vocabulary and the thresholds: stored tags of another
/// id are computed again from the stored vectors.
pub fn table_id() -> String {
    let mut h = Sha256::new();
    h.update(VOCAB.replace('\r', "").as_bytes());
    let sum: String = h.finalize()[..4].iter().map(|b| format!("{b:02x}")).collect();
    format!("{}/{sum}/{STORE}", clip::model_id())
}

/// One tag of a photo.
#[derive(Clone, Debug, PartialEq)]
pub struct Tag {
    pub index: usize,
    pub score: f32,
}

/// The vocabulary with a unit vector per word.
pub struct Table {
    pub words: Vec<Word>,
    vectors: Vec<f32>,
}

impl Table {
    /// From the per-template vectors (`templates` order, two per word).
    pub fn from_template_vectors(words: Vec<Word>, per_template: &[Vec<f32>]) -> Result<Table, String> {
        if per_template.len() != words.len() * 2 {
            return Err(format!("{} Vektoren für {} Wörter", per_template.len(), words.len()));
        }
        let mut vectors = Vec::with_capacity(words.len() * DIM);
        for [plain, photo] in per_template.as_chunks::<2>().0 {
            let mut v: Vec<f32> = plain.iter().zip(photo).map(|(a, b)| a + b).collect();
            if v.len() != DIM {
                return Err(format!("{} statt {DIM} Dimensionen", v.len()));
            }
            crate::vector::normalize(&mut v);
            vectors.extend(v);
        }
        Ok(Table { words, vectors })
    }

    /// Computes the table with the text tower.
    pub fn compute(text: &mut clip::Text) -> Result<Table, String> {
        let words = vocabulary();
        let texts: Vec<String> = words.iter().flat_map(templates).collect();
        let refs: Vec<&str> = texts.iter().map(String::as_str).collect();
        let vectors = text.embed(&refs)?;
        Table::from_template_vectors(words, &vectors)
    }

    fn vector(&self, i: usize) -> &[f32] {
        &self.vectors[i * DIM..(i + 1) * DIM]
    }

    /// The tags of a photo vector: from [`STORE`], best first, at most [`MAX_TAGS`].
    pub fn tag(&self, photo: &[f32]) -> Vec<Tag> {
        if photo.len() != DIM {
            return Vec::new();
        }
        let mut tags: Vec<Tag> = (0..self.words.len())
            .map(|i| Tag {
                index: i,
                score: self.vector(i).iter().zip(photo).map(|(a, b)| a * b).sum(),
            })
            .filter(|t| t.score >= STORE)
            .collect();
        tags.sort_by(|a, b| b.score.total_cmp(&a.score));
        tags.truncate(MAX_TAGS);
        tags
    }

    pub fn word(&self, index: usize) -> Option<&Word> {
        self.words.get(index)
    }

    pub fn by_id(&self, en: &str) -> Option<&Word> {
        self.words.iter().find(|w| w.en == en)
    }

    /// `modules\photos\tags-<hash>.bin`, the cache of this table.
    pub fn cache_path(modules_dir: &Path) -> PathBuf {
        let digest = Sha256::digest(table_id().as_bytes());
        let name: String = digest[..6].iter().map(|b| format!("{b:02x}")).collect();
        modules_dir.join("photos").join(format!("tags-{name}.bin"))
    }

    pub fn to_bytes(&self) -> Vec<u8> {
        let mut b = Vec::with_capacity(16 + self.vectors.len() * 4);
        b.extend_from_slice(MAGIC);
        b.extend_from_slice(&(self.words.len() as u32).to_le_bytes());
        b.extend_from_slice(&(DIM as u32).to_le_bytes());
        for x in &self.vectors {
            b.extend_from_slice(&x.to_le_bytes());
        }
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<Table> {
        let words = vocabulary();
        let head = b.get(..16)?;
        let n = u32::from_le_bytes(head[8..12].try_into().ok()?) as usize;
        let dim = u32::from_le_bytes(head[12..16].try_into().ok()?) as usize;
        if &head[..8] != MAGIC || n != words.len() || dim != DIM || b.len() != 16 + n * dim * 4 {
            return None;
        }
        let vectors = b[16..].as_chunks::<4>().0.iter().map(|c| f32::from_le_bytes(*c)).collect();
        Some(Table { words, vectors })
    }

    /// The cached table, if it is there and whole.
    pub fn load_cached(modules_dir: &Path) -> Option<Table> {
        let path = Self::cache_path(modules_dir);
        if files::probe(&path) != Some(files::Kind::File) {
            return None;
        }
        files::read(&path).ok().and_then(|b| Table::from_bytes(&b))
    }

    pub fn save_cache(&self, modules_dir: &Path) -> Result<(), String> {
        let path = Self::cache_path(modules_dir);
        if let Some(dir) = path.parent() {
            files::create_dirs(dir).map_err(|e| e.to_string())?;
        }
        files::write(&path, self.to_bytes()).map_err(|e| e.to_string())
    }
}

/// Tags as stored in the index: `dog:0.1234 sports_car:0.0912` (spaces of the id as `_`).
pub fn encode(table: &Table, tags: &[Tag]) -> String {
    tags.iter()
        .filter_map(|t| Some(format!("{}:{:.4}", table.word(t.index)?.en.replace(' ', "_"), t.score)))
        .collect::<Vec<_>>()
        .join(" ")
}

/// Stored tags back as (id, score).
pub fn decode(stored: &str) -> Vec<(String, f32)> {
    stored
        .split(' ')
        .filter_map(|t| {
            let (id, score) = t.rsplit_once(':')?;
            Some((id.replace('_', " "), score.parse().ok()?))
        })
        .collect()
}

/// The searchable text of the shown tags: both languages.
pub fn searchable(table: &Table, tags: &[Tag]) -> String {
    tags.iter()
        .filter(|t| t.score >= SHOW)
        .filter_map(|t| table.word(t.index))
        .map(|w| format!("{} {}", w.de, w.en))
        .collect::<Vec<_>>()
        .join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unit(dim_hot: usize, other: Option<(usize, f32)>) -> Vec<f32> {
        let mut v = vec![0f32; DIM];
        v[dim_hot] = 1.0;
        if let Some((i, x)) = other {
            v[i] = x;
        }
        crate::vector::normalize(&mut v);
        v
    }

    /// Three words whose vectors are axes 0, 1 and 2.
    fn table() -> Table {
        let words: Vec<Word> = ["dog", "beach", "car"]
            .iter()
            .zip(["Hund", "Strand", "Auto"])
            .map(|(en, de)| Word { en: en.to_string(), de: de.to_string() })
            .collect();
        let per: Vec<Vec<f32>> = (0..3).flat_map(|i| [unit(i, None), unit(i, None)]).collect();
        Table::from_template_vectors(words, &per).unwrap()
    }

    #[test]
    fn vocabulary_is_complete_and_unique() {
        let v = vocabulary();
        assert_eq!(v.len(), 242);
        let mut en: Vec<&str> = v.iter().map(|w| w.en.as_str()).collect();
        en.sort();
        en.dedup();
        assert_eq!(en.len(), v.len(), "English ids are unique");
        assert!(v.iter().all(|w| !w.de.is_empty() && !w.en.contains([':', '_'])));
        assert!(v.iter().any(|w| w.en == "sports car"), "ids may hold spaces");
        assert!(v.iter().any(|w| w.en == "dog" && w.de == "Hund"));
        assert_eq!(templates(&v[0]), ["Pflanze".to_string(), "ein Foto von Pflanze".to_string()]);
    }

    #[test]
    fn a_fixed_threshold_picks_the_tags() {
        let t = table();
        // cos 0.1 with dog, 0.085 with beach, 0.05 with car.
        let mut photo = vec![0f32; DIM];
        photo[0] = 0.1;
        photo[1] = 0.085;
        photo[2] = 0.05;
        photo[3] = (1.0f32 - 0.1 * 0.1 - 0.085 * 0.085 - 0.05 * 0.05).sqrt();
        let tags = t.tag(&photo);
        assert_eq!(tags.iter().map(|x| x.index).collect::<Vec<_>>(), vec![0, 1], "car is below STORE");
        assert!((tags[0].score - 0.1).abs() < 1e-5);
        // Only dog reaches SHOW.
        assert_eq!(searchable(&t, &tags), "Hund dog");
        let stored = encode(&t, &tags);
        assert_eq!(stored, "dog:0.1000 beach:0.0850");
        assert_eq!(decode(&stored), vec![("dog".to_string(), 0.1), ("beach".to_string(), 0.085)]);
        assert!(t.tag(&[0.5; 3]).is_empty(), "wrong dimension");
    }

    #[test]
    fn at_most_ten_tags() {
        let words: Vec<Word> = (0..12).map(|i| Word { en: format!("w{i}"), de: format!("W{i}") }).collect();
        let per: Vec<Vec<f32>> = (0..12).flat_map(|i| [unit(i, None), unit(i, None)]).collect();
        let t = Table::from_template_vectors(words, &per).unwrap();
        let mut photo = vec![0.2f32; 12];
        photo.resize(DIM, 0.0);
        assert_eq!(t.tag(&photo).len(), MAX_TAGS);
    }

    #[test]
    fn the_cache_round_trips() {
        let words = vocabulary();
        let per: Vec<Vec<f32>> = (0..words.len() * 2).map(|i| unit(i % DIM, Some(((i + 1) % DIM, 0.5)))).collect();
        let t = Table::from_template_vectors(words, &per).unwrap();
        let back = Table::from_bytes(&t.to_bytes()).unwrap();
        assert_eq!(back.vectors, t.vectors);
        assert!(Table::from_bytes(&t.to_bytes()[..100]).is_none());
        let dir = files::TestDir::new("photo-tags");
        t.save_cache(dir.path()).unwrap();
        assert!(Table::load_cached(dir.path()).is_some());
        assert!(table_id().starts_with("siglip2-b16-224@"));
    }

    #[test]
    fn real_tags_for_real_photos() {
        if !clip::tests::available() {
            return;
        }
        let images = emberwick_core::paths::dev_checkout()
            .unwrap_or_default()
            .join(r"spikes\photo-search\testdata\large");
        let photo = images.join("large-12mp-1.jpg");
        if !emberwick_core::test_assets::available(&[(emberwick_core::test_assets::PHOTO_IMAGES, &photo)]) {
            return;
        }
        let table = Table::compute(&mut clip::tests::text()).unwrap();
        let mut vision = clip::tests::vision();
        let wic = super::super::decode::Wic::new().unwrap();
        let d = wic.decode(&photo).unwrap();
        let v = vision.embed(super::super::decode::to_chw(&d.rgb)).unwrap();
        let tags = table.tag(&v);
        let names: Vec<&str> = tags.iter().filter_map(|t| table.word(t.index)).map(|w| w.de.as_str()).collect();
        eprintln!("Schlagwörter: {names:?} ({:?})", tags.iter().map(|t| t.score).collect::<Vec<_>>());
        assert!(tags.len() <= MAX_TAGS);
    }
}
