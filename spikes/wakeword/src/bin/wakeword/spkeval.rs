//! Speaker verification on a multi-speaker corpus: enrol each speaker from a
//! few short clips, then score every test clip against every enrolled
//! speaker (cosine to the centroid). Reports EER and error rates at fixed
//! operating points for wake-word-length (1.2 s) and longer (3 s) clips.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::Result;
use serde::Deserialize;
use serde_json::json;
use wakeword::audio::load_wav;
use wakeword::ortrt::SessionOpts;
use wakeword::spk::{SpeakerModel, centroid, cosine};
use wakeword::sys;

use crate::Args;

#[derive(Deserialize)]
struct Row {
    audio: String,
    speaker: String,
}

const SR: usize = 16_000;
/// MLS segments start almost directly with speech; skip a little anyway.
const SKIP: usize = SR * 3 / 10;

fn crop(w: &[f32], dur_s: f32) -> Option<&[f32]> {
    let n = (dur_s * SR as f32) as usize;
    (w.len() >= SKIP + n).then(|| &w[SKIP..SKIP + n])
}

/// EER plus FRR at FAR = 1 % and FAR at FRR = 5 %, from raw trial scores.
fn rates(target: &[f32], nontarget: &[f32]) -> serde_json::Value {
    let mut t = target.to_vec();
    let mut n = nontarget.to_vec();
    t.sort_by(f32::total_cmp);
    n.sort_by(f32::total_cmp);
    let frr = |th: f32| t.partition_point(|&s| s < th) as f64 / t.len() as f64;
    let far = |th: f32| (n.len() - n.partition_point(|&s| s < th)) as f64 / n.len() as f64;
    let mut cands: Vec<f32> = t.iter().chain(n.iter()).copied().collect();
    cands.sort_by(f32::total_cmp);
    let mut frr_at_far1 = (1.0, 0.0f32);
    let mut far_at_frr5 = (1.0, 0.0f32);
    // EER: the threshold where FAR and FRR cross.
    let mut best = (f64::MAX, 0.0, 0.0f32);
    for &th in &cands {
        let (a, r) = (far(th), frr(th));
        if (a - r).abs() < best.0 {
            best = ((a - r).abs(), (a + r) / 2.0, th);
        }
        if a <= 0.01 && r < frr_at_far1.0 {
            frr_at_far1 = (r, th);
        }
        if r <= 0.05 && a < far_at_frr5.0 {
            far_at_frr5 = (a, th);
        }
    }
    json!({
        "eer": best.1, "eer_threshold": best.2,
        "frr_at_far1": frr_at_far1.0, "threshold_far1": frr_at_far1.1,
        "far_at_frr5": far_at_frr5.0, "threshold_frr5": far_at_frr5.1,
        "n_target": t.len(), "n_nontarget": n.len(),
    })
}

pub fn run(args: &Args) -> Result<()> {
    let model_path = PathBuf::from(args.req("model")?);
    let manifest = PathBuf::from(args.req("manifest")?);
    let base = manifest.parent().unwrap_or(Path::new("."));
    let rows: Vec<Row> = std::fs::read_to_string(&manifest)?.lines().map(serde_json::from_str).collect::<Result<_, _>>()?;
    let mut by_spk: BTreeMap<String, Vec<PathBuf>> = BTreeMap::new();
    for r in rows {
        by_spk.entry(r.speaker).or_default().push(base.join(r.audio));
    }

    let mem0 = sys::mem();
    let t = Instant::now();
    let mut model = SpeakerModel::load(&model_path, SessionOpts { intra_threads: args.num("threads", 1), arena: false })?;
    let load_ms = t.elapsed().as_secs_f64() * 1000.0;
    let mem_loaded = sys::mem();

    let n_enrol_pool = 5;
    let enrol_cfgs: [(&str, usize, f32); 3] = [("3x1.2s", 3, 1.2), ("5x1.2s", 5, 1.2), ("3x4s", 3, 4.0)];
    let test_durs = [1.2f32, 3.0];

    let mut enrol: BTreeMap<&str, Vec<(String, Vec<f32>)>> = BTreeMap::new();
    let mut tests: BTreeMap<String, Vec<(String, Vec<f32>)>> = BTreeMap::new();
    let mut times: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    for (spk, files) in &by_spk {
        let wavs: Vec<Vec<f32>> = files.iter().map(|f| load_wav(f)).collect::<Result<_>>()?;
        for (name, k, dur) in enrol_cfgs {
            let mut embs = Vec::new();
            for w in wavs.iter().take(n_enrol_pool) {
                if embs.len() == k {
                    break;
                }
                if let Some(c) = crop(w, dur) {
                    embs.push(model.embed(c)?);
                }
            }
            if embs.len() == k {
                enrol.entry(name).or_default().push((spk.clone(), centroid(&embs)));
            }
        }
        for w in wavs.iter().skip(n_enrol_pool) {
            for &d in &test_durs {
                if let Some(c) = crop(w, d) {
                    let t0 = Instant::now();
                    let e = model.embed(c)?;
                    times.entry(format!("{d}s")).or_default().push(t0.elapsed().as_secs_f64() * 1000.0);
                    tests.entry(format!("{d}s")).or_default().push((spk.clone(), e));
                }
            }
        }
        eprintln!("{spk}: done");
    }
    let mem_end = sys::mem();

    let mut results = BTreeMap::new();
    for (ename, models) in &enrol {
        for (tname, segs) in &tests {
            let (mut tgt, mut non) = (Vec::new(), Vec::new());
            // Hardest impostor per test clip: the closest other speaker.
            let mut hardest = Vec::new();
            for (spk, e) in segs {
                let mut best_other = f32::MIN;
                for (mspk, c) in models {
                    let s = cosine(e, c);
                    if mspk == spk {
                        tgt.push(s);
                    } else {
                        non.push(s);
                        best_other = best_other.max(s);
                    }
                }
                hardest.push(best_other);
            }
            let mut r = rates(&tgt, &non);
            r["hardest_impostor"] = rates(&tgt, &hardest);
            results.insert(format!("enrol {ename} / test {tname}"), r);
        }
    }
    let timing: BTreeMap<String, serde_json::Value> = times
        .iter_mut()
        .map(|(k, v)| {
            v.sort_by(f64::total_cmp);
            (k.clone(), json!({"p50_ms": v[v.len() / 2], "p90_ms": v[v.len() * 9 / 10]}))
        })
        .collect();
    let report = json!({
        "model": model_path.display().to_string(),
        "speakers": by_spk.len(),
        "load_ms": load_ms,
        "embed_timing": timing,
        "mem_start": mem0, "mem_loaded": mem_loaded, "mem_end": mem_end,
        "results": results,
    });
    let text = serde_json::to_string_pretty(&report)?;
    if let Some(out) = args.get("out") {
        std::fs::write(out, &text)?;
    }
    for (k, r) in &results {
        println!(
            "{k}: EER {:.1} % (th {:.3}), FRR@FAR1% {:.1} %, FAR@FRR5% {:.1} % | hardest impostor EER {:.1} %",
            r["eer"].as_f64().unwrap() * 100.0,
            r["eer_threshold"].as_f64().unwrap(),
            r["frr_at_far1"].as_f64().unwrap() * 100.0,
            r["far_at_frr5"].as_f64().unwrap() * 100.0,
            r["hardest_impostor"]["eer"].as_f64().unwrap() * 100.0
        );
    }
    println!("timing {timing:?}; load {load_ms:.0} ms; private {:.1} → {:.1} → {:.1} MB", mem0.private_mb, mem_loaded.private_mb, mem_end.private_mb);
    Ok(())
}
