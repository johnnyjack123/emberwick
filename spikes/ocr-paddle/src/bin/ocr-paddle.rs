//! Spike CLI: run, evaluate and benchmark the PaddleOCR pipeline.
//!
//! ocr-paddle run    <image> [opts] [--json out.json] [--draw out.png]
//! ocr-paddle select <image> --rect x,y,w,h [opts]   (time to first words under a selection)
//! ocr-paddle eval   <dir|image>... [opts] [--draw-dir dir] [--worst N]
//! ocr-paddle bench  <image> [opts] [--repeat N]      (one JSON line on stdout)
//! ocr-paddle matrix <image> [opts] --vary key=v1,v2 [--vary ...] [--runs K] [--repeat N]
//! ocr-paddle scan   <page.png> --out <scan.jpg> [--angle 1.5] [--blur 0.8] [--noise 6] [--jpeg 70] [--seed 1]
//! ocr-paddle crop   <image> --rect x,y,w,h --out <crop.png>   (keeps GT lines fully inside)
//! ocr-paddle probe  --model rec|det --shapes 1x320,8x320 | 512x2560 [--repeat N]
//! ocr-paddle dump-rec <dir|image>... --out <dir> [--every N]   (rec inputs as .npy, for quantization calibration)
//! ocr-paddle dict   [--rec latin|server]
//!
//! Engine options: --det mobile|server|<onnx>  --rec latin|server|<onnx>
//!   --max-side N --threads N --det-threads N --rec-threads N --workers N
//!   --arena 0|1|shared --mem-pattern 0|1 --strip N --strip-overlap N
//!   --spin 0|1 --opt all|basic|none --batch-budget N --max-batch N
//!   --min-width N --min-conf F --ctc-offset F --thresh F --box-thresh F --unclip F
//!   --charset all|latin|de --models DIR --ort onnxruntime.dll
//! Process option (any command): --high-qos 0|1  (opt out of EcoQoS)

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Instant;

use anyhow::{Context, bail};
use image::{Rgb, RgbImage};
use ocr_paddle::det::DetParams;
use ocr_paddle::dict::Charset;
use ocr_paddle::eval::{EvalResult, GroundTruth, evaluate};
use ocr_paddle::mem::{self, MemSnapshot};
use ocr_paddle::rec::RecParams;
use ocr_paddle::synth::{ScanOptions, simulate_scan};
use ocr_paddle::{Arena, ImageView, OcrEngine, PaddleConfig, PaddleOcr, Quad, RuntimeOptions, TextLine, Timings};
use ort::session::builder::GraphOptimizationLevel;
use serde::Serialize;

struct Args {
    positional: Vec<String>,
    opts: BTreeMap<String, Vec<String>>,
}

impl Args {
    fn parse(raw: impl Iterator<Item = String>) -> anyhow::Result<Self> {
        let mut positional = Vec::new();
        let mut opts: BTreeMap<String, Vec<String>> = BTreeMap::new();
        let mut it = raw.peekable();
        while let Some(a) = it.next() {
            if let Some(key) = a.strip_prefix("--") {
                let v = it.next().with_context(|| format!("--{key} needs a value"))?;
                opts.entry(key.to_string()).or_default().push(v);
            } else {
                positional.push(a);
            }
        }
        Ok(Self { positional, opts })
    }

    fn get(&self, key: &str) -> Option<&str> {
        self.opts.get(key).and_then(|v| v.last()).map(String::as_str)
    }

    fn num<T: std::str::FromStr>(&self, key: &str, default: T) -> anyhow::Result<T>
    where
        T::Err: std::fmt::Display,
    {
        match self.get(key) {
            None => Ok(default),
            Some(v) => v.parse().map_err(|e| anyhow::anyhow!("--{key} {v}: {e}")),
        }
    }

    fn flag(&self, key: &str, default: bool) -> anyhow::Result<bool> {
        Ok(self.num::<u8>(key, default as u8)? != 0)
    }
}

fn repo_root() -> PathBuf {
    // The spike lives in <repo>/spikes/ocr-paddle.
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

fn engine_config(a: &Args) -> anyhow::Result<PaddleConfig> {
    let models = a.get("models").map(PathBuf::from).unwrap_or_else(|| repo_root().join("models").join("ocr"));
    let ort_dylib = a.get("ort").map(PathBuf::from).unwrap_or_else(|| {
        repo_root().join("third_party").join("onnxruntime-win-arm64-1.32.0").join("lib").join("onnxruntime.dll")
    });
    let det_model = match a.get("det").unwrap_or("mobile") {
        "mobile" => models.join("PP-OCRv5_mobile_det_onnx").join("inference.onnx"),
        "server" => models.join("PP-OCRv5_server_det_onnx").join("inference.onnx"),
        p => PathBuf::from(p),
    };
    let rec_model = match a.get("rec").unwrap_or("latin") {
        "latin" => models.join("latin_PP-OCRv5_mobile_rec_onnx").join("inference.onnx"),
        "server" => models.join("PP-OCRv5_server_rec_onnx").join("inference.onnx"),
        p => PathBuf::from(p),
    };
    let rec_dict = match a.get("dict") {
        Some(d) => PathBuf::from(d),
        None => rec_model.with_file_name("inference.yml"),
    };
    let opt_level = match a.get("opt").unwrap_or("all") {
        "all" => GraphOptimizationLevel::All,
        "basic" => GraphOptimizationLevel::Level1,
        "extended" => GraphOptimizationLevel::Level2,
        "none" => GraphOptimizationLevel::Disable,
        o => bail!("unknown --opt {o}"),
    };
    let dd = DetParams::default();
    let rd = RecParams::default();
    let rt = RuntimeOptions::default();
    Ok(PaddleConfig {
        ort_dylib,
        det_model,
        rec_model,
        rec_dict,
        det: DetParams {
            max_side: a.num("max-side", dd.max_side)?,
            thresh: a.num("thresh", dd.thresh)?,
            box_thresh: a.num("box-thresh", dd.box_thresh)?,
            unclip_ratio: a.num("unclip", dd.unclip_ratio)?,
            strip_height: a.num("strip", dd.strip_height)?,
            strip_overlap: a.num("strip-overlap", dd.strip_overlap)?,
            ..dd
        },
        rec: RecParams {
            min_width: a.num("min-width", rd.min_width)?,
            batch_width_budget: a.num("batch-budget", rd.batch_width_budget)?,
            max_batch: a.num("max-batch", rd.max_batch)?,
            min_confidence: a.num("min-conf", rd.min_confidence)?,
            ctc_peak_offset: a.num("ctc-offset", rd.ctc_peak_offset)?,
            charset: match a.get("charset") {
                None => rd.charset,
                Some("all") => Charset::All,
                Some("latin") => Charset::Latin,
                Some("de") => Charset::German,
                Some(v) => bail!("--charset must be all, latin or de, got {v}"),
            },
            ..rd
        },
        runtime: RuntimeOptions {
            det_threads: a.num("det-threads", a.num("threads", rt.det_threads)?)?,
            rec_threads: a.num("rec-threads", a.num("threads", rt.rec_threads)?)?,
            rec_workers: a.num("workers", rt.rec_workers)?,
            spinning: a.flag("spin", rt.spinning)?,
            arena: match a.get("arena") {
                None => rt.arena,
                Some("0") => Arena::Off,
                Some("1") => Arena::PerSession,
                Some("shared") => Arena::Shared,
                Some(o) => bail!("unknown --arena {o} (0|1|shared)"),
            },
            mem_pattern: a.flag("mem-pattern", rt.mem_pattern)?,
            opt_level,
        },
    })
}

fn load_rgb(path: &Path) -> anyhow::Result<RgbImage> {
    Ok(image::open(path).with_context(|| format!("opening {}", path.display()))?.to_rgb8())
}

fn view(img: &RgbImage) -> ImageView<'_> {
    ImageView::rgb(img.as_raw(), img.width(), img.height())
}

fn main() -> anyhow::Result<()> {
    let mut raw = std::env::args().skip(1);
    let cmd = raw.next().unwrap_or_default();
    let a = Args::parse(raw)?;
    // Off by default so the measurements stay comparable with the earlier
    // runs; `--high-qos 1` is what the app's worker should do.
    if a.flag("high-qos", false)? && !ocr_paddle::power::opt_out_of_power_throttling() {
        eprintln!("warning: SetProcessInformation(ProcessPowerThrottling) failed");
    }
    match cmd.as_str() {
        "run" => cmd_run(&a),
        "select" => cmd_select(&a),
        "eval" => cmd_eval(&a),
        "bench" => cmd_bench(&a),
        "matrix" => cmd_matrix(&a),
        "scan" => cmd_scan(&a),
        "dict" => cmd_dict(&a),
        "probe" => cmd_probe(&a),
        "crop" => cmd_crop(&a),
        "dump-rec" => cmd_dump_rec(&a),
        _ => {
            eprintln!("usage: see the header of src/bin/ocr-paddle.rs");
            std::process::exit(2);
        }
    }
}

fn cmd_run(a: &Args) -> anyhow::Result<()> {
    let path = PathBuf::from(a.positional.first().context("image path missing")?);
    let cfg = engine_config(a)?;
    let m0 = mem::snapshot();
    let mut ocr = PaddleOcr::new(&cfg)?;
    let m1 = mem::snapshot();
    let img = load_rgb(&path)?;
    let lines = ocr.recognize(&view(&img))?;
    let m2 = mem::snapshot();
    for l in &lines {
        println!("{:5.3}  {}", l.confidence, l.text);
    }
    let t = &ocr.last;
    eprintln!(
        "load det {:.0} ms, rec {:.0} ms | det {:?} x{} pre {:.1} infer {:.1} post {:.1} | rec {} boxes / {} batches wall {:.1} (sum pre {:.1} infer {:.1} post {:.1}) | total {:.0} ms",
        ocr.load_det_ms, ocr.load_rec_ms, t.det_input, t.det_strips, t.det_pre_ms, t.det_infer_ms, t.det_post_ms,
        t.boxes, t.rec_batches, t.rec_wall_ms, t.rec_pre_sum_ms, t.rec_infer_sum_ms, t.rec_post_sum_ms, t.total_ms()
    );
    eprintln!("mem start {}\nmem load  {}\nmem run   {}", fmt_mem(&m0), fmt_mem(&m1), fmt_mem(&m2));
    if let Some(out) = a.get("json") {
        std::fs::write(out, serde_json::to_string_pretty(&lines)?)?;
    }
    if let Some(out) = a.get("draw") {
        draw_result(&img, &lines, None).save(out)?;
    }
    Ok(())
}

/// Simulates the overlay flow: detect the whole screen, recognize the lines
/// under the user's selection first, then the rest. Reports how long the user
/// waits for selectable words versus the full screen.
fn cmd_select(a: &Args) -> anyhow::Result<()> {
    let path = PathBuf::from(a.positional.first().context("image path missing")?);
    let r: Vec<f32> = a.get("rect").context("--rect x,y,w,h")?.split(',').map(str::parse).collect::<Result<_, _>>()?;
    let [x, y, w, h] = r[..] else { bail!("--rect needs 4 numbers") };
    let cfg = engine_config(a)?;
    let img = load_rgb(&path)?;
    let t0 = Instant::now();
    let mut ocr = PaddleOcr::new(&cfg)?;
    let t_load = t0.elapsed().as_secs_f64() * 1e3;
    let boxes = ocr.detect(&view(&img))?;
    let t_det = t0.elapsed().as_secs_f64() * 1e3;
    let hits = |q: &Quad| q.iter().any(|p| p.x >= x && p.x <= x + w && p.y >= y && p.y <= y + h);
    let (sel, rest): (Vec<_>, Vec<_>) = boxes.into_iter().partition(|b| hits(&b.quad));
    let sel_lines = ocr.recognize_boxes(&view(&img), &sel)?;
    let t_sel = t0.elapsed().as_secs_f64() * 1e3;
    let rest_lines = ocr.recognize_boxes(&view(&img), &rest)?;
    let t_all = t0.elapsed().as_secs_f64() * 1e3;
    let m = mem::snapshot();
    println!(
        "loaded {t_load:.0} ms | boxes on screen {t_det:.0} ms | {} selected lines readable {t_sel:.0} ms | all {} lines {t_all:.0} ms | {}",
        sel_lines.len(),
        sel_lines.len() + rest_lines.len(),
        fmt_mem(&m)
    );
    Ok(())
}

fn fmt_mem(m: &MemSnapshot) -> String {
    format!(
        "ws {:6.1} MiB (peak {:6.1}) | private {:6.1} MiB (peak {:6.1})",
        m.working_set, m.peak_working_set, m.private, m.peak_private
    )
}

/// Collects `(image, ground truth)` pairs from directories and files.
fn collect_cases(inputs: &[String]) -> anyhow::Result<Vec<(PathBuf, PathBuf)>> {
    let mut cases = Vec::new();
    for input in inputs {
        let p = PathBuf::from(input);
        let mut files: Vec<PathBuf> = if p.is_dir() {
            std::fs::read_dir(&p)?.filter_map(|e| e.ok().map(|e| e.path())).collect()
        } else {
            vec![p]
        };
        files.sort();
        for f in files {
            let ext = f.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
            if !matches!(ext.as_str(), "png" | "jpg" | "jpeg") {
                continue;
            }
            let gt = f.with_extension("json");
            if gt.exists() {
                cases.push((f, gt));
            }
        }
    }
    Ok(cases)
}

fn cmd_eval(a: &Args) -> anyhow::Result<()> {
    let cases = collect_cases(&a.positional)?;
    if cases.is_empty() {
        bail!("no images with ground truth found");
    }
    let cfg = engine_config(a)?;
    let mut ocr = PaddleOcr::new(&cfg)?;
    let worst_n: usize = a.num("worst", 0)?;
    let draw_dir = a.get("draw-dir").map(PathBuf::from);
    if let Some(d) = &draw_dir {
        std::fs::create_dir_all(d)?;
    }

    // Group by parent directory name = test set.
    let mut sets: BTreeMap<String, (EvalResult, f64, usize)> = BTreeMap::new();
    println!("| Bild | Zeilen GT/OCR | CER | CER o. Leerz. | Wörter exakt | Wort-IoU | IoU>=0.7 | Kante L/R px | Zeit ms |");
    println!("|---|---|---|---|---|---|---|---|---|");
    for (img_path, gt_path) in &cases {
        let gt = GroundTruth::load(gt_path)?;
        let img = load_rgb(img_path)?;
        let lines = ocr.recognize(&view(&img))?;
        let r = evaluate(&gt, &lines);
        let ms = ocr.last.total_ms();
        let name = img_path.file_name().unwrap().to_string_lossy().to_string();
        println!(
            "| {} | {}/{} | {:.2} % | {:.2} % | {:.1} % | {:.3} | {:.1} % | {:+.1}/{:+.1} | {:.0} |",
            name,
            gt.lines.len(),
            lines.len(),
            100.0 * r.cer(),
            100.0 * r.cer_nospace(),
            100.0 * r.word_acc(),
            r.mean_word_iou(),
            100.0 * r.words_iou70 as f64 / r.gt_words.max(1) as f64,
            r.left_err_sum / r.edge_samples.max(1) as f64,
            r.right_err_sum / r.edge_samples.max(1) as f64,
            ms
        );
        if let Some(d) = &draw_dir {
            draw_result(&img, &lines, Some(&gt)).save(d.join(format!("{name}.draw.png")))?;
        }
        let set = img_path.parent().and_then(|p| p.file_name()).map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        let e = sets.entry(set).or_default();
        e.0.add(&r);
        e.1 += ms;
        e.2 += 1;
    }
    println!();
    println!("| Testset | Bilder | Zeichen | CER | CER o. Leerz. | Wörter exakt | Umlaut-Wörter exakt | Wort-IoU | IoU>=0.5 | IoU>=0.7 | Fehlzeilen | Ø Zeit ms |");
    println!("|---|---|---|---|---|---|---|---|---|---|---|---|");
    for (set, (r, ms, n)) in &sets {
        println!(
            "| {} | {} | {} | {:.2} % | {:.2} % | {:.1} % | {}/{} | {:.3} | {:.1} % | {:.1} % | {} | {:.0} |",
            set,
            n,
            r.gt_chars,
            100.0 * r.cer(),
            100.0 * r.cer_nospace(),
            100.0 * r.word_acc(),
            r.umlaut_exact,
            r.umlaut_words,
            r.mean_word_iou(),
            100.0 * r.words_iou50 as f64 / r.gt_words.max(1) as f64,
            100.0 * r.words_iou70 as f64 / r.gt_words.max(1) as f64,
            r.false_lines,
            ms / *n as f64
        );
    }
    if worst_n > 0 {
        for (set, (r, _, _)) in &sets {
            let mut w = r.worst.clone();
            w.sort_by_key(|x| std::cmp::Reverse(x.2));
            println!("\n{set}: worst lines");
            for (g, o, e) in w.iter().take(worst_n) {
                println!("  [{e}] GT : {g}\n      OCR: {o}");
            }
        }
    }
    Ok(())
}

#[derive(Serialize)]
struct BenchReport {
    image: String,
    image_size: (u32, u32),
    det_threads: usize,
    rec_threads: usize,
    rec_workers: usize,
    strip: usize,
    spin: bool,
    arena: String,
    mem_pattern: bool,
    max_side: u32,
    det: String,
    rec: String,
    load_det_ms: f64,
    load_rec_ms: f64,
    /// Process start to engine ready, including DLL load and dict parsing.
    load_total_ms: f64,
    first: Timings,
    warm_median_total_ms: f64,
    warm_median_det_ms: f64,
    warm_median_rec_ms: f64,
    lines: usize,
    mem_start: MemSnapshot,
    mem_loaded: MemSnapshot,
    mem_after_first: MemSnapshot,
    mem_after_all: MemSnapshot,
    mem_after_drop: MemSnapshot,
}

fn cmd_bench(a: &Args) -> anyhow::Result<()> {
    let path = PathBuf::from(a.positional.first().context("image path missing")?);
    let repeat: usize = a.num("repeat", 0)?;
    let cfg = engine_config(a)?;
    // Decode before measuring so the baseline includes the screenshot buffer,
    // just like in the app where the capture exists before OCR starts.
    let img = load_rgb(&path)?;
    let mem_start = mem::snapshot();
    let t0 = Instant::now();
    let mut ocr = PaddleOcr::new(&cfg)?;
    let load_total_ms = t0.elapsed().as_secs_f64() * 1e3;
    let mem_loaded = mem::snapshot();
    // The first call is the one that matters: the app's OCR worker loads,
    // recognizes once and exits. `--det-only 1` isolates the detector's
    // share of time and peak memory (peak counters are cumulative, so this
    // needs its own process).
    let det_only = a.flag("det-only", false)?;
    let run = |ocr: &mut PaddleOcr| -> anyhow::Result<usize> {
        Ok(if det_only { ocr.detect(&view(&img))?.len() } else { ocr.recognize(&view(&img))?.len() })
    };
    let lines = run(&mut ocr)?;
    let first = ocr.last.clone();
    let mem_after_first = mem::snapshot();
    let mut warm: Vec<Timings> = Vec::new();
    for _ in 0..repeat {
        run(&mut ocr)?;
        warm.push(ocr.last.clone());
    }
    let mem_after_all = mem::snapshot();
    let (load_det_ms, load_rec_ms) = (ocr.load_det_ms, ocr.load_rec_ms);
    drop(ocr);
    let mem_after_drop = mem::snapshot();
    let med = |f: &dyn Fn(&Timings) -> f64| median(warm.iter().map(f).collect());
    let r = BenchReport {
        image: path.file_name().unwrap().to_string_lossy().to_string(),
        image_size: img.dimensions(),
        det_threads: cfg.runtime.det_threads,
        rec_threads: cfg.runtime.rec_threads,
        rec_workers: cfg.runtime.rec_workers,
        strip: cfg.det.strip_height,
        spin: cfg.runtime.spinning,
        arena: format!("{:?}", cfg.runtime.arena),
        mem_pattern: cfg.runtime.mem_pattern,
        max_side: cfg.det.max_side,
        det: a.get("det").unwrap_or("mobile").to_string(),
        rec: a.get("rec").unwrap_or("latin").to_string(),
        load_det_ms,
        load_rec_ms,
        load_total_ms,
        first,
        warm_median_total_ms: med(&|t| t.total_ms()),
        warm_median_det_ms: med(&|t| t.det_ms()),
        warm_median_rec_ms: med(&|t| t.rec_wall_ms),
        lines,
        mem_start,
        mem_loaded,
        mem_after_first,
        mem_after_all,
        mem_after_drop,
    };
    println!("{}", serde_json::to_string(&r)?);
    Ok(())
}

fn median(mut v: Vec<f64>) -> f64 {
    if v.is_empty() {
        return f64::NAN;
    }
    v.sort_by(f64::total_cmp);
    let n = v.len();
    if n % 2 == 1 { v[n / 2] } else { (v[n / 2 - 1] + v[n / 2]) / 2.0 }
}

/// Runs `bench` in a fresh child process per configuration (and per run), so
/// peak memory counters and ORT's one-environment-per-process rule never mix
/// configurations. Timings are medians over `--runs` processes.
fn cmd_matrix(a: &Args) -> anyhow::Result<()> {
    let image = a.positional.first().context("image path missing")?.clone();
    let runs: usize = a.num("runs", 3)?;
    let exe = std::env::current_exe()?;
    // Fixed options are passed through. `--vary key=v1,v2` spans a grid;
    // `--alt k=v+k=v` adds hand-picked option sets instead (repeatable).
    let mut base: Vec<(String, String)> = Vec::new();
    for (k, vs) in &a.opts {
        if !matches!(k.as_str(), "vary" | "alt" | "runs" | "dump" | "header") {
            base.push((k.clone(), vs.last().unwrap().clone()));
        }
    }
    let parse_kv = |kv: &str| -> anyhow::Result<(String, String)> {
        let (k, v) = kv.split_once('=').context("expected key=value")?;
        Ok((k.to_string(), v.to_string()))
    };
    let mut grid: Vec<Vec<(String, String)>> = vec![Vec::new()];
    if let Some(alts) = a.opts.get("alt") {
        grid = alts.iter().map(|alt| alt.split('+').map(parse_kv).collect()).collect::<anyhow::Result<_>>()?;
    }
    for spec in a.opts.get("vary").map(Vec::as_slice).unwrap_or(&[]) {
        let (k, vs) = spec.split_once('=').context("--vary key=v1,v2")?;
        let mut next = Vec::new();
        for combo in &grid {
            for v in vs.split(',') {
                let mut c = combo.clone();
                c.push((k.to_string(), v.to_string()));
                next.push(c);
            }
        }
        grid = next;
    }

    if a.flag("header", true)? {
        println!(
            "| Variante | Det-Eingabe | Laden ms | 1. Lauf ms (Det/Rec) | warm ms | Zeilen | WS geladen | WS Peak | Private Peak | Private nach Drop |"
        );
        println!("|---|---|---|---|---|---|---|---|---|---|");
    }
    for combo in grid {
        let mut reports: Vec<serde_json::Value> = Vec::new();
        for _ in 0..runs {
            let mut cmd = Command::new(&exe);
            cmd.arg("bench").arg(&image);
            for (k, v) in base.iter().filter(|(k, _)| !combo.iter().any(|(ck, _)| ck == k)).chain(combo.iter()) {
                cmd.arg(format!("--{k}")).arg(v);
            }
            let out = cmd.output()?;
            if !out.status.success() {
                bail!("bench failed for {combo:?}: {}", String::from_utf8_lossy(&out.stderr));
            }
            let line = String::from_utf8_lossy(&out.stdout);
            reports.push(serde_json::from_str(line.trim())?);
        }
        let f = |path: &[&str]| -> f64 {
            median(
                reports
                    .iter()
                    .map(|r| path.iter().fold(r, |v, k| &v[*k]).as_f64().unwrap_or(f64::NAN))
                    .collect(),
            )
        };
        let first_det = f(&["first", "det_pre_ms"]) + f(&["first", "det_infer_ms"]) + f(&["first", "det_post_ms"]);
        let first_rec = f(&["first", "rec_wall_ms"]);
        let label = if combo.is_empty() {
            "Basis".to_string()
        } else {
            combo.iter().map(|(k, v)| format!("{k}={v}")).collect::<Vec<_>>().join(" ")
        };
        let det_in = &reports[0]["first"]["det_input"];
        println!(
            "| {} | {}x{} | {:.0} | {:.0} ({:.0}/{:.0}) | {} | {} | {:.0} MiB | {:.0} MiB | {:.0} MiB | {:.0} MiB |",
            label,
            det_in[0],
            det_in[1],
            f(&["load_total_ms"]),
            first_det + first_rec,
            first_det,
            first_rec,
            match f(&["warm_median_total_ms"]) {
                v if v.is_nan() => "-".to_string(),
                v => format!("{v:.0}"),
            },
            reports[0]["lines"],
            f(&["mem_loaded", "working_set"]),
            f(&["mem_after_all", "peak_working_set"]),
            f(&["mem_after_all", "peak_private"]),
            f(&["mem_after_drop", "private"]),
        );
        if let Some(dump) = a.get("dump") {
            let mut s = std::fs::read_to_string(dump).unwrap_or_default();
            for r in &reports {
                s.push_str(&format!("{{\"variant\":{:?},\"report\":{}}}\n", label, r));
            }
            std::fs::write(dump, s)?;
        }
    }
    Ok(())
}

fn cmd_scan(a: &Args) -> anyhow::Result<()> {
    let src = PathBuf::from(a.positional.first().context("page path missing")?);
    let out = PathBuf::from(a.get("out").context("--out missing")?);
    let mut gt = GroundTruth::load(&src.with_extension("json"))?;
    let img = load_rgb(&src)?;
    let o = ScanOptions {
        angle_deg: a.num("angle", 1.5)?,
        blur_sigma: a.num("blur", 0.8)?,
        noise: a.num("noise", 6.0)?,
        levels: (a.num("ink", 30)?, a.num("paper", 240)?),
        seed: a.num("seed", 1)?,
    };
    let scanned = simulate_scan(&img, &mut gt, &o);
    let ext = out.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
    if ext == "jpg" || ext == "jpeg" {
        let quality: u8 = a.num("jpeg", 70)?;
        let mut f = std::io::BufWriter::new(std::fs::File::create(&out)?);
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut f, quality).encode_image(&scanned)?;
    } else {
        scanned.save(&out)?;
    }
    gt.image = out.file_name().unwrap().to_string_lossy().to_string();
    std::fs::write(out.with_extension("json"), serde_json::to_string(&gt)?)?;
    Ok(())
}

/// Times a raw model on synthetic input shapes, e.g.
/// `probe --model rec --shapes 1x320,8x320,1x2048` or `--model det --shapes 800x1216`.
/// Isolates model cost from pre/post-processing.
fn cmd_probe(a: &Args) -> anyhow::Result<()> {
    use ort::session::Session;
    use ort::value::TensorRef;
    let cfg = engine_config(a)?;
    let rt = &cfg.runtime;
    let env = ort::init_from(&cfg.ort_dylib)?.with_telemetry(false).build()?;
    let is_rec = a.get("model").unwrap_or("rec") == "rec";
    let model = if is_rec { &cfg.rec_model } else { &cfg.det_model };
    let build = || -> ort::Result<Session> {
        Session::builder(&env)?
            .with_execution_providers([ort::ep::CPU::default().with_arena_allocator(rt.arena != Arena::Off).build()])?
            .with_optimization_level(rt.opt_level)?
            .with_memory_pattern(rt.mem_pattern)?
            .with_intra_threads(if is_rec { rt.rec_threads } else { rt.det_threads })?
            .with_intra_op_spinning(rt.spinning)?
            .commit_from_file(model)
    };
    let mut s = build()?;
    let reps: usize = a.num("repeat", 5)?;
    for spec in a.get("shapes").unwrap_or("1x320").split(',') {
        let (x, y) = spec.split_once('x').context("shape NxW (rec) or HxW (det)")?;
        let (x, y): (usize, usize) = (x.parse()?, y.parse()?);
        let shape = if is_rec { [x, 3, 48, y] } else { [1, 3, x, y] };
        let data = vec![0.1f32; shape.iter().product()];
        let mut times = Vec::new();
        for _ in 0..reps + 1 {
            let t = Instant::now();
            s.run(ort::inputs![TensorRef::from_array_view((shape, &data[..]))?])?;
            times.push(t.elapsed().as_secs_f64() * 1e3);
        }
        let first = times.remove(0);
        let m = mem::snapshot();
        println!("{spec:>10}: first {first:7.1} ms, warm median {:7.1} ms | peak private {:.0} MiB", median(times), m.peak_private);
    }
    Ok(())
}

/// Cuts a region out of a test image, e.g. to mimic a circled selection,
/// and keeps the ground truth lines that lie completely inside it.
fn cmd_crop(a: &Args) -> anyhow::Result<()> {
    let src = PathBuf::from(a.positional.first().context("image path missing")?);
    let out = PathBuf::from(a.get("out").context("--out missing")?);
    let r: Vec<u32> = a.get("rect").context("--rect x,y,w,h")?.split(',').map(str::parse).collect::<Result<_, _>>()?;
    let [x, y, w, h] = r[..] else { bail!("--rect needs 4 numbers") };
    let img = load_rgb(&src)?;
    image::imageops::crop_imm(&img, x, y, w, h).to_image().save(&out)?;
    let gt_path = src.with_extension("json");
    if gt_path.exists() {
        let mut gt = GroundTruth::load(&gt_path)?;
        let inside = |q: &[[f32; 2]; 4]| {
            q.iter().all(|p| p[0] >= x as f32 && p[1] >= y as f32 && p[0] <= (x + w) as f32 && p[1] <= (y + h) as f32)
        };
        gt.lines.retain(|l| inside(&l.quad));
        let shift = |q: &mut [[f32; 2]; 4]| q.iter_mut().for_each(|p| *p = [p[0] - x as f32, p[1] - y as f32]);
        for l in &mut gt.lines {
            shift(&mut l.quad);
            l.words.iter_mut().for_each(|w| shift(&mut w.quad));
        }
        gt.image = out.file_name().unwrap().to_string_lossy().to_string();
        gt.width = w;
        gt.height = h;
        std::fs::write(out.with_extension("json"), serde_json::to_string(&gt)?)?;
    }
    Ok(())
}

/// Writes preprocessed recognizer inputs (1x3x48xW, float32) as .npy files so
/// a static int8 quantization can be calibrated on realistic crops.
fn cmd_dump_rec(a: &Args) -> anyhow::Result<()> {
    use ocr_paddle::imgops::{Normalize, sample_quad_to_chw};
    use ocr_paddle::rec::Crop;
    let out = PathBuf::from(a.get("out").context("--out missing")?);
    std::fs::create_dir_all(&out)?;
    let every: usize = a.num("every", 4)?;
    let cfg = engine_config(a)?;
    let mut ocr = PaddleOcr::new(&cfg)?;
    let mut n = 0;
    for (img_path, _) in collect_cases(&a.positional)? {
        let img = load_rgb(&img_path)?;
        let boxes = ocr.detect(&view(&img))?;
        for b in boxes.iter().step_by(every.max(1)) {
            let crop = Crop::new(b.quad, &cfg.rec);
            let width = crop.dst_w.max(cfg.rec.min_width).div_ceil(8) * 8;
            let mut data = vec![0.0f32; 3 * cfg.rec.height * width];
            let (src, dst) = ((crop.src_w, crop.src_h), (crop.dst_w, cfg.rec.height));
            sample_quad_to_chw(&view(&img), &crop.map, src, dst, width, Normalize::REC, &mut data);
            write_npy(&out.join(format!("rec_{n:05}.npy")), &[1, 3, cfg.rec.height, width], &data)?;
            n += 1;
        }
    }
    eprintln!("wrote {n} tensors to {}", out.display());
    Ok(())
}

fn write_npy(path: &Path, shape: &[usize], data: &[f32]) -> anyhow::Result<()> {
    let dims = shape.iter().map(|d| d.to_string()).collect::<Vec<_>>().join(", ");
    let mut header = format!("{{'descr': '<f4', 'fortran_order': False, 'shape': ({dims}), }}");
    // Magic (6) + version (2) + length (2) + header must be a multiple of 64.
    while (10 + header.len() + 1) % 64 != 0 {
        header.push(' ');
    }
    header.push('\n');
    let mut bytes = Vec::with_capacity(10 + header.len() + data.len() * 4);
    bytes.extend_from_slice(b"\x93NUMPY\x01\x00");
    bytes.extend_from_slice(&(header.len() as u16).to_le_bytes());
    bytes.extend_from_slice(header.as_bytes());
    for v in data {
        bytes.extend_from_slice(&v.to_le_bytes());
    }
    std::fs::write(path, bytes)?;
    Ok(())
}

fn cmd_dict(a: &Args) -> anyhow::Result<()> {
    let cfg = engine_config(a)?;
    let d = ocr_paddle::dict::CharDict::load(&cfg.rec_dict)?;
    println!("{}: {} classes (blank + {} chars + space)", cfg.rec_dict.display(), d.num_classes(), d.num_classes() - 2);
    for c in ["ä", "ö", "ü", "ß", "Ä", "Ö", "Ü", "ẞ", "€", "„", "“", "–", "—", "…", "§", "°", "@", "\\"] {
        println!("  {c:>2}  {}", if d.contains(c) { "ja" } else { "FEHLT" });
    }
    for cs in [Charset::All, Charset::Latin, Charset::German] {
        let n = d.clone().restrict(cs);
        println!("  --charset {cs:?}: {n} von {} Klassen erlaubt", d.num_classes());
    }
    Ok(())
}

// ----- visualisation -----

fn draw_result(img: &RgbImage, lines: &[TextLine], gt: Option<&GroundTruth>) -> RgbImage {
    let mut out = img.clone();
    if let Some(gt) = gt {
        for l in &gt.lines {
            for w in &l.words {
                draw_quad(&mut out, &ocr_paddle::eval::to_quad(&w.quad), Rgb([0, 170, 255]));
            }
        }
    }
    for l in lines {
        draw_quad(&mut out, &l.quad, Rgb([255, 140, 0]));
        for w in &l.words {
            draw_quad(&mut out, &w.quad, Rgb([230, 0, 60]));
        }
    }
    out
}

fn draw_quad(img: &mut RgbImage, q: &Quad, c: Rgb<u8>) {
    for i in 0..4 {
        let (a, b) = (q[i], q[(i + 1) % 4]);
        let n = (a.dist(b).ceil() as usize).max(1);
        for k in 0..=n {
            let p = a.lerp(b, k as f32 / n as f32);
            let (x, y) = (p.x.round() as i64, p.y.round() as i64);
            if x >= 0 && y >= 0 && (x as u32) < img.width() && (y as u32) < img.height() {
                img.put_pixel(x as u32, y as u32, c);
            }
        }
    }
}
