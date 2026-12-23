//! Brute-force search cost for 10k and 100k vectors: f32, int8, binary with
//! int8 rescoring; one thread and several; reading the vectors from SQLite.

use std::time::Instant;

use anyhow::Result;
use rusqlite::{Connection, params};
use serde::Serialize;

use crate::embed;
use crate::eval::{dot_i8, hamming, quantize_i8, to_bits};
use crate::sys;
use crate::vault::Rng;

#[derive(Serialize)]
struct Row {
    n: usize,
    dim: usize,
    format: String,
    threads: usize,
    ms: f64,
    vectors_mib: f64,
}

#[derive(Serialize)]
struct DbRow {
    n: usize,
    dim: usize,
    format: String,
    db_mib: f64,
    load_all_ms: f64,
    scan_from_db_ms: f64,
}

fn random_unit(rng: &mut Rng, dim: usize) -> Vec<f32> {
    // Sum of uniforms is close enough to Gaussian for timing purposes.
    let mut v: Vec<f32> = (0..dim).map(|_| (0..4).map(|_| rng.f() as f32 - 0.5).sum()).collect();
    embed::normalize(&mut v);
    v
}

fn top_k(scores: &mut Vec<(f32, u32)>, k: usize) {
    let k = k.min(scores.len());
    scores.select_nth_unstable_by(k - 1, |a, b| b.0.total_cmp(&a.0));
    scores.truncate(k);
}

fn timed(reps: usize, mut f: impl FnMut()) -> f64 {
    f();
    let t = Instant::now();
    for _ in 0..reps {
        f();
    }
    t.elapsed().as_secs_f64() * 1e3 / reps as f64
}

fn par_scan(n: usize, threads: usize, score: impl Fn(usize) -> f32 + Sync) -> Vec<(f32, u32)> {
    let per = n.div_ceil(threads);
    let mut parts: Vec<Vec<(f32, u32)>> = Vec::new();
    std::thread::scope(|s| {
        let hs: Vec<_> = (0..threads)
            .map(|t| {
                let score = &score;
                s.spawn(move || {
                    let mut v: Vec<(f32, u32)> = (t * per..((t + 1) * per).min(n)).map(|i| (score(i), i as u32)).collect();
                    top_k(&mut v, 10);
                    v
                })
            })
            .collect();
        parts = hs.into_iter().map(|h| h.join().unwrap()).collect();
    });
    let mut all: Vec<(f32, u32)> = parts.into_iter().flatten().collect();
    top_k(&mut all, 10);
    all
}

pub fn run(args: &crate::Args) -> Result<()> {
    let dims: Vec<usize> = args.list("dims", "384,768")?;
    let ns: Vec<usize> = args.list("n", "10000,100000")?;
    let mut rows = Vec::new();
    let mut db_rows = Vec::new();
    let mut rng = Rng::new(5);
    for &dim in &dims {
        for &n in &ns {
            let before = sys::mem().private;
            let data: Vec<f32> = (0..n).flat_map(|_| random_unit(&mut rng, dim)).collect();
            let q = random_unit(&mut rng, dim);
            let i8s: Vec<(Vec<i8>, f32)> = (0..n).map(|i| quantize_i8(&data[i * dim..(i + 1) * dim])).collect();
            let flat_i8: Vec<i8> = i8s.iter().flat_map(|x| x.0.iter().copied()).collect();
            let scales: Vec<f32> = i8s.iter().map(|x| x.1).collect();
            drop(i8s);
            let bits: Vec<u64> = (0..n).flat_map(|i| to_bits(&data[i * dim..(i + 1) * dim])).collect();
            let words = dim / 64;
            let (qq, _) = quantize_i8(&q);
            let qb = to_bits(&q);
            let reps = if n > 50_000 { 10 } else { 50 };
            eprintln!("n={n} dim={dim}: vectors built (+{:.0} MiB)", sys::mem().private - before);
            for threads in [1usize, 4] {
                let f32_ms = timed(reps, || {
                    let _ = par_scan(n, threads, |i| embed::dot(&q, &data[i * dim..(i + 1) * dim]));
                });
                let i8_ms = timed(reps, || {
                    let _ = par_scan(n, threads, |i| dot_i8(&qq, &flat_i8[i * dim..(i + 1) * dim]) as f32 * scales[i]);
                });
                let bin_ms = timed(reps, || {
                    // Hamming over all, then int8 on the best 200.
                    let mut cand: Vec<(u32, u32)> = (0..n).map(|i| (hamming(&qb, &bits[i * words..(i + 1) * words]), i as u32)).collect();
                    cand.select_nth_unstable(200.min(n - 1));
                    let mut best: Vec<(f32, u32)> = cand[..200.min(n)]
                        .iter()
                        .map(|&(_, i)| (dot_i8(&qq, &flat_i8[i as usize * dim..(i as usize + 1) * dim]) as f32 * scales[i as usize], i))
                        .collect();
                    top_k(&mut best, 10);
                });
                for (fmt, ms, mib) in [
                    ("f32", f32_ms, (n * dim * 4) as f64),
                    ("int8", i8_ms, (n * (dim + 4)) as f64),
                    ("binär + int8 (200)", bin_ms, (n * dim / 8 + n * (dim + 4)) as f64),
                ] {
                    if fmt.starts_with("bin") && threads > 1 {
                        continue;
                    }
                    eprintln!("  {fmt:20} threads {threads}: {ms:7.2} ms");
                    rows.push(Row { n, dim, format: fmt.into(), threads, ms, vectors_mib: mib / 1048576.0 });
                }
            }

            // Reading all vectors from SQLite per search instead of keeping them in RAM.
            for (fmt, blob_len) in [("f32", dim * 4), ("int8", dim + 4)] {
                let p = args.out().join("index").join(format!("scale-{n}-{dim}-{fmt}.db"));
                std::fs::create_dir_all(p.parent().unwrap())?;
                let _ = std::fs::remove_file(&p);
                let mut db = Connection::open(&p)?;
                db.execute_batch("CREATE TABLE v(id INTEGER PRIMARY KEY, emb BLOB NOT NULL);")?;
                let tx = db.transaction()?;
                {
                    let mut ins = tx.prepare("INSERT INTO v(id, emb) VALUES (?1, ?2)")?;
                    for i in 0..n {
                        let blob: Vec<u8> = if fmt == "f32" {
                            data[i * dim..(i + 1) * dim].iter().flat_map(|x| x.to_le_bytes()).collect()
                        } else {
                            let mut b = scales[i].to_le_bytes().to_vec();
                            b.extend(flat_i8[i * dim..(i + 1) * dim].iter().map(|&x| x as u8));
                            b
                        };
                        debug_assert_eq!(blob.len(), blob_len);
                        ins.execute(params![i as i64, blob])?;
                    }
                }
                tx.commit()?;
                let db_mib = std::fs::metadata(&p)?.len() as f64 / 1048576.0;
                let load_all_ms = timed(3, || {
                    let mut st = db.prepare("SELECT emb FROM v").unwrap();
                    let mut rows = st.query([]).unwrap();
                    let mut total = 0usize;
                    while let Some(r) = rows.next().unwrap() {
                        total += r.get_ref(0).unwrap().as_blob().unwrap().len();
                    }
                    assert!(total > 0);
                });
                let scan_from_db_ms = timed(3, || {
                    let mut st = db.prepare("SELECT id, emb FROM v").unwrap();
                    let mut rows = st.query([]).unwrap();
                    let mut best: Vec<(f32, u32)> = Vec::with_capacity(n);
                    while let Some(r) = rows.next().unwrap() {
                        let id = r.get::<_, i64>(0).unwrap() as u32;
                        let b = r.get_ref(1).unwrap().as_blob().unwrap();
                        let s = if fmt == "f32" {
                            let v: Vec<f32> = b.chunks_exact(4).map(|c| f32::from_le_bytes(c.try_into().unwrap())).collect();
                            embed::dot(&q, &v)
                        } else {
                            let scale = f32::from_le_bytes(b[..4].try_into().unwrap());
                            // SAFETY: i8 and u8 have the same size and alignment; the slice borrows `b`.
                            let v: &[i8] = unsafe { std::slice::from_raw_parts(b[4..].as_ptr().cast(), b.len() - 4) };
                            dot_i8(&qq, v) as f32 * scale
                        };
                        best.push((s, id));
                    }
                    top_k(&mut best, 10);
                });
                eprintln!("  sqlite {fmt}: {db_mib:.1} MiB, read all {load_all_ms:.1} ms, scan from db {scan_from_db_ms:.1} ms");
                db_rows.push(DbRow { n, dim, format: fmt.into(), db_mib, load_all_ms, scan_from_db_ms });
                drop(db);
                let _ = std::fs::remove_file(&p);
            }
        }
    }
    crate::write_json(&args.out().join("search.json"), &serde_json::json!({"memory": rows, "sqlite": db_rows}))?;
    Ok(())
}
