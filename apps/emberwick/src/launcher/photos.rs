//! Photos from the runtime's photo search, by what they show, with thumbnails from the
//! shell's thumbnail cache.
//!
//! One connection to the runtime, only when a photo folder is shared with the launcher:
//! it loads the text tower as soon as the launcher opens, so the first real query costs
//! only its own embedding. Thumbnails come from a thread of their own and arrive after
//! the first frame; the newest request goes first.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, channel};
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use windows::Win32::Foundation::SIZE;
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAP, BITMAPINFO, BITMAPINFOHEADER, CreateCompatibleDC, DIB_RGB_COLORS, DeleteDC, DeleteObject,
    GetDIBits, GetObjectW, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::{
    IShellItemImageFactory, SHCreateItemFromParsingName, SIIGBF_BIGGERSIZEOK, SIIGBF_CROPTOSQUARE, SIIGBF_THUMBNAILONLY,
};
use windows::core::HSTRING;

use emberwick_core::files::{self, Op};
use emberwick_core::{app, info, warn};
use emberwick_runtime_client::protocol::{code, method};
use emberwick_runtime_client::{Client, Error};

use super::notes::{has_content, reaches};
use super::results::PhotoHit;

/// Typing pauses this long before a search starts.
const DEBOUNCE: Duration = Duration::from_millis(150);
/// One strip of thumbnails.
pub const MAX_PHOTOS: usize = 6;
/// Below this cosine similarity a photo rarely shows what the query says. Measured on
/// 400 photos (XM3600) with SigLIP 2: the photos a query means score 0.10 to 0.14,
/// queries for programs and documents ("pdf", "spotify", "editor") stay below 0.095.
pub const MIN_SCORE: f64 = 0.095;

#[derive(Debug)]
pub enum Event {
    /// How many photo folders are shared with the launcher, or why the runtime is not
    /// reachable.
    Folders(Result<usize, String>),
    Hits { generation: u64, hits: Vec<PhotoHit> },
    /// The text tower is loaded.
    Warm,
    /// No search by meaning (model missing, module off): tags and names only.
    MeaningOff(String),
    Thumb(Thumb),
}

/// A thumbnail as premultiplied BGRA rows; empty when the shell had none.
#[derive(Clone, Debug)]
pub struct Thumb {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

struct Query {
    generation: u64,
    text: String,
}

pub struct Photos {
    queries: Sender<Query>,
    thumbs: Sender<Job>,
    pub events: Receiver<Event>,
}

type Wake = Arc<dyn Fn() + Send + Sync>;

impl Photos {
    /// Connects in the background; `folder` limits every search (`--folder`).
    pub fn start(folder: Option<PathBuf>, wake: Wake) -> Photos {
        let (tx, events) = channel();
        let (queries, qrx) = channel();
        let (thumbs, trx) = channel();
        {
            let (tx, wake) = (tx.clone(), wake.clone());
            spawn("emberwick-photos", move || search_loop(qrx, folder, tx, wake));
        }
        spawn("emberwick-thumbs", move || thumb_loop(trx, tx, wake));
        Photos {
            queries,
            thumbs,
            events,
        }
    }

    pub fn search(&self, generation: u64, text: &str) {
        let _ = self.queries.send(Query {
            generation,
            text: text.to_string(),
        });
    }

    /// Thumbnails for `paths`, `px` pixels on each side; replaces a request still waiting.
    pub fn thumbnails(&self, paths: Vec<PathBuf>, px: i32) {
        if !paths.is_empty() {
            let _ = self.thumbs.send((paths, px));
        }
    }
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    if let Err(e) = std::thread::Builder::new().name(name.into()).spawn(f) {
        warn!("Thread {name} startet nicht: {e}");
    }
}

fn since_start() -> f64 {
    emberwick_ui::metrics::ms_since_process_start()
}

/// Photo folders in an `index.list` answer that a search limited to `scope` reaches;
/// with none, the text tower is not even loaded.
pub fn photo_folders(v: &Value, scope: Option<&Path>) -> usize {
    v["indexes"].as_array().map_or(0, |a| {
        a.iter()
            .filter(|f| has_content(f, "photos"))
            .filter(|f| f["path"].as_str().is_some_and(|p| reaches(scope, Path::new(p))))
            .count()
    })
}

fn search_loop(rx: Receiver<Query>, folder: Option<PathBuf>, tx: Sender<Event>, wake: Wake) {
    let t = Instant::now();
    let connected = Client::connect().and_then(|mut c| {
        c.hello(app::RUNTIME_CLIENT_NAME)?;
        let list = c.call(method::INDEX_LIST, json!({}))?;
        Ok((c, photo_folders(&list, folder.as_deref())))
    });
    let (mut c, n) = match connected {
        Ok(v) => v,
        Err(e) => {
            let _ = tx.send(Event::Folders(Err(e.to_string())));
            wake();
            return;
        }
    };
    info!(
        "Fotos: Laufzeit verbunden nach {} ms ({:.0} ms seit Start), {n} Fotoordner",
        t.elapsed().as_millis(),
        since_start()
    );
    let _ = tx.send(Event::Folders(Ok(n)));
    wake();
    if n == 0 {
        return;
    }
    let t = Instant::now();
    let mut mode = "semantic";
    match search(&mut c, "warm", mode, folder.as_deref()) {
        Ok(_) => {
            info!(
                "Fotos: Modell warm nach {} ms ({:.0} ms seit Start)",
                t.elapsed().as_millis(),
                since_start()
            );
            let _ = tx.send(Event::Warm);
            wake();
        }
        Err(e) => {
            let off = matches!(&e, Error::Rpc { code: c, .. }
                if [code::MODEL_MISSING, code::MODULE_DISABLED, code::SERVICE_UNAVAILABLE].contains(c));
            warn!("Fotosuche nach Bedeutung nicht möglich: {e}");
            if !off {
                return;
            }
            mode = "keyword";
            let _ = tx.send(Event::MeaningOff(e.to_string()));
            wake();
        }
    }
    let mut first = true;
    while let Ok(mut q) = rx.recv() {
        loop {
            match rx.recv_timeout(DEBOUNCE) {
                Ok(newer) => q = newer,
                Err(RecvTimeoutError::Timeout) => break,
                Err(RecvTimeoutError::Disconnected) => return,
            }
        }
        if q.text.trim().is_empty() {
            continue;
        }
        let t = Instant::now();
        match search(&mut c, &q.text, mode, folder.as_deref()) {
            Ok(hits) => {
                info!(
                    "Fotos: {} Treffer in {} ms{}",
                    hits.len(),
                    t.elapsed().as_millis(),
                    if first {
                        format!(" (erste, {:.0} ms seit Start)", since_start())
                    } else {
                        String::new()
                    }
                );
                first = false;
                let _ = tx.send(Event::Hits {
                    generation: q.generation,
                    hits,
                });
                wake();
            }
            Err(e) => warn!("Fotosuche fehlgeschlagen: {e}"),
        }
    }
}

fn search(c: &mut Client, text: &str, mode: &str, folder: Option<&Path>) -> Result<Vec<PhotoHit>, Error> {
    let mut params = json!({ "query": text, "kind": "photo", "mode": mode, "k": MAX_PHOTOS });
    if mode == "semantic" {
        params["min_score"] = json!(MIN_SCORE);
    }
    if let Some(f) = folder {
        params["folder"] = json!(f);
    }
    let v = c.call(method::INDEX_SEARCH, params)?;
    Ok(hits(&v))
}

pub fn hits(v: &Value) -> Vec<PhotoHit> {
    let lang = emberwick_core::i18n::lang();
    v["results"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter(|h| h["kind"] == "photo")
                .filter_map(|h| {
                    let path = PathBuf::from(h["path"].as_str()?);
                    let title = h["title"]
                        .as_str()
                        .filter(|t| !t.is_empty())
                        .map(str::to_string)
                        .or_else(|| Some(path.file_name()?.to_string_lossy().into_owned()))?;
                    let key = match lang {
                        emberwick_core::i18n::Lang::De => "de",
                        emberwick_core::i18n::Lang::En => "en",
                    };
                    let tags = h["tags"]
                        .as_array()
                        .map(|t| t.iter().filter_map(|t| t[key].as_str().map(str::to_string)).collect())
                        .unwrap_or_default();
                    Some(PhotoHit {
                        title,
                        taken: h["taken"].as_str().unwrap_or_default().to_string(),
                        tags,
                        path,
                    })
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Balances a successful `CoInitializeEx` on the thread that made it.
struct Com(bool);

impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful CoInitializeEx of this thread.
            unsafe { CoUninitialize() };
        }
    }
}

type Job = (Vec<PathBuf>, i32);

fn thumb_loop(rx: Receiver<Job>, tx: Sender<Event>, wake: Wake) {
    // The shell's thumbnail handlers may hand work to the MTA; it must outlive
    // whichever thread happened to start it.
    emberwick_core::com::keep_mta();
    // The shell's thumbnail handlers expect a single-threaded apartment.
    // SAFETY: plain call; balanced by `Com`.
    let _com = Com(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) }.is_ok());
    let mut first = true;
    let mut next: Option<Job> = None;
    loop {
        let mut job = match next.take() {
            Some(j) => j,
            None => match rx.recv() {
                Ok(j) => j,
                Err(_) => return,
            },
        };
        while let Ok(newer) = rx.try_recv() {
            job = newer;
        }
        let (paths, px) = job;
        for path in paths {
            let t = Instant::now();
            let thumb = thumbnail(&path, px).unwrap_or_else(|e| {
                info!("Fotos: kein Vorschaubild ({e})");
                Thumb {
                    path: path.clone(),
                    width: 0,
                    height: 0,
                    bgra: Vec::new(),
                }
            });
            if first && !thumb.bgra.is_empty() {
                first = false;
                info!(
                    "Fotos: erstes Vorschaubild in {} ms ({:.0} ms seit Start)",
                    t.elapsed().as_millis(),
                    since_start()
                );
            }
            if tx.send(Event::Thumb(thumb)).is_err() {
                return;
            }
            wake();
            // A newer query asks for other photos: those first. It names every photo
            // still missing, so nothing of this request is lost.
            if let Ok(newer) = rx.try_recv() {
                next = Some(newer);
                break;
            }
        }
    }
}

/// The shell's thumbnail of a photo, cropped to a square of at least `px` pixels.
fn thumbnail(path: &Path, px: i32) -> windows::core::Result<Thumb> {
    let fail = |e: files::FileError| windows::core::Error::new(windows::core::HRESULT(0x8007_0005u32 as i32), e.to_string());
    // Read access to exactly this photo while the shell reads it.
    let _grant = files::grant_read(path).map_err(fail)?;
    files::check(Op::Read, path).map_err(fail)?;
    // SAFETY: COM calls on this thread's apartment; the bitmap is deleted below.
    unsafe {
        let factory: IShellItemImageFactory = SHCreateItemFromParsingName(&HSTRING::from(path), None)?;
        let hbm = factory.GetImage(
            SIZE { cx: px, cy: px },
            SIIGBF_THUMBNAILONLY | SIIGBF_CROPTOSQUARE | SIIGBF_BIGGERSIZEOK,
        )?;
        let out = pixels(hbm);
        let _ = DeleteObject(HGDIOBJ(hbm.0));
        let (width, height, bgra) = out.ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(0x8000_4005u32 as i32)))?;
        Ok(Thumb {
            path: path.to_path_buf(),
            width,
            height,
            bgra,
        })
    }
}

/// The bitmap's pixels, top row first, as premultiplied BGRA.
///
/// # Safety
/// `hbm` must be a valid bitmap handle.
unsafe fn pixels(hbm: HBITMAP) -> Option<(u32, u32, Vec<u8>)> {
    let mut bm = BITMAP::default();
    // SAFETY: `bm` is a BITMAP of the size given.
    let got = unsafe {
        GetObjectW(
            HGDIOBJ(hbm.0),
            std::mem::size_of::<BITMAP>() as i32,
            Some(&mut bm as *mut BITMAP as *mut std::ffi::c_void),
        )
    };
    let (w, h) = (bm.bmWidth, bm.bmHeight.abs());
    if got == 0 || w <= 0 || h <= 0 || w > 4096 || h > 4096 {
        return None;
    }
    let mut info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            // Negative: top row first.
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    let mut buf = vec![0u8; w as usize * h as usize * 4];
    // SAFETY: the buffer holds `h` rows of `w` 32-bit pixels, as `info` describes.
    let lines = unsafe {
        let dc = CreateCompatibleDC(None);
        let n = GetDIBits(dc, hbm, 0, h as u32, Some(buf.as_mut_ptr().cast()), &mut info, DIB_RGB_COLORS);
        let _ = DeleteDC(dc);
        n
    };
    if lines != h {
        return None;
    }
    opaque_if_unset(&mut buf, bm.bmBitsPixel);
    Some((w as u32, h as u32, buf))
}

/// Photo thumbnails often come without alpha (all zero), which would draw nothing.
fn opaque_if_unset(bgra: &mut [u8], bits: u16) {
    if bits < 32 || bgra.as_chunks::<4>().0.iter().all(|p| p[3] == 0) {
        for p in bgra.as_chunks_mut::<4>().0 {
            p[3] = 255;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_results_become_photos() {
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::De);
        let v = json!({ "results": [
            { "kind": "note", "path": "C:\\N\\a.md", "title": "a" },
            { "kind": "photo", "path": "C:\\B\\Urlaub\\IMG_1.jpg", "title": "IMG_1.jpg", "taken": "2024-08-12T14:03:00",
              "tags": [{ "id": "cat", "de": "Katze", "en": "cat" }, { "id": "pet", "de": "Haustier", "en": "pet" }] },
            { "kind": "photo", "path": "C:\\B\\ohne.png" },
            { "kind": "photo", "title": "ohne Pfad" },
        ]});
        let h = hits(&v);
        assert_eq!(h.len(), 2);
        assert_eq!(h[0].title, "IMG_1.jpg");
        assert_eq!(h[0].tags, ["Katze", "Haustier"]);
        assert_eq!(h[0].taken, "2024-08-12T14:03:00");
        assert_eq!((h[1].title.as_str(), h[1].taken.as_str()), ("ohne.png", ""));
        let _l = emberwick_core::i18n::scoped(emberwick_core::i18n::Lang::En);
        assert_eq!(hits(&v)[0].tags, ["cat", "pet"]);
    }

    #[test]
    fn only_photo_folders_count() {
        let v = json!({ "indexes": [
            { "path": "C:\\N" },
            { "path": "C:\\B", "content": ["photos"] },
            { "path": "C:\\C", "content": ["notes", "photos"] },
            { "path": "C:\\D", "content": ["notes"] },
        ]});
        assert_eq!(photo_folders(&v, None), 2);
        assert_eq!(photo_folders(&json!({}), None), 0);
        // `--folder`: a photo folder around it or inside it, not one beside it.
        let scope = |s: &str| photo_folders(&v, Some(Path::new(s)));
        assert_eq!(scope(r"c:\b\Urlaub"), 1);
        assert_eq!(scope(r"C:\"), 2);
        assert_eq!(scope(r"C:\D"), 0);
        assert_eq!(scope(r"C:\Bilder"), 0);
    }

    #[test]
    fn thumbnails_without_alpha_become_opaque() {
        let mut flat = vec![10, 20, 30, 0, 40, 50, 60, 0];
        opaque_if_unset(&mut flat, 32);
        assert_eq!(flat, [10, 20, 30, 255, 40, 50, 60, 255]);
        let mut alpha = vec![10, 20, 30, 128, 0, 0, 0, 0];
        opaque_if_unset(&mut alpha, 32);
        assert_eq!(alpha, [10, 20, 30, 128, 0, 0, 0, 0], "real alpha stays");
    }
}
