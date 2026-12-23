//! Hands an image to Google Lens in the default browser.
//!
//! ```text
//! cargo run -p pilotlight-net --example lens -- bild.png [--server] [--dry-run]
//! ```
//!
//! `--dry-run` only builds the handoff page and prints what would be
//! launched; open the printed URL by hand to test without this process.

use std::path::Path;

use pilotlight_net::image::encode_file;
use pilotlight_net::lens::{self, LensMode, LensOptions};
use pilotlight_net::ImageLimits;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let Some(path) = args.first().filter(|a| !a.starts_with("--")) else {
        eprintln!("Aufruf: lens <bild.png> [--server] [--dry-run]");
        std::process::exit(2);
    };
    let mode = if args.iter().any(|a| a == "--server") { LensMode::Server } else { LensMode::File };
    let image = encode_file(Path::new(path), &ImageLimits::LENS).unwrap_or_else(|e| fail(e));
    eprintln!("Bild {}×{}, JPEG {} KB", image.width, image.height, image.bytes.len() / 1024);

    let options = LensOptions { mode, ..Default::default() };
    let prepared = lens::prepare(&image, &options).unwrap_or_else(|e| fail(e));
    let browser = prepared.browser();
    eprintln!("Standardbrowser: {} ({})", browser.https_progid.as_deref().unwrap_or("?"), browser.family());
    eprintln!("Weg: {:?}", prepared.mode());
    if args.iter().any(|a| a == "--dry-run") {
        eprintln!("Würde starten: {}", prepared.command());
        if let Some(file) = prepared.file() {
            eprintln!(
                "Übergabeseite: {} (die nächste Übergabe löscht sie, sobald sie {} s alt ist)",
                file.display(),
                lens::STALE_AFTER.as_secs()
            );
        } else {
            eprintln!("Ohne Start bleibt der Server nicht erreichbar; für einen Handtest --server weglassen.");
        }
        return;
    }
    let handoff = prepared.launch().unwrap_or_else(|e| fail(e));
    eprintln!("Browser gestartet, warte auf Abruf …");
    let fetched = handoff.wait();
    eprintln!("{}", if fetched { "Fertig." } else { "Der Browser hat die Seite nicht abgerufen." });
}

fn fail(e: impl std::fmt::Display) -> ! {
    eprintln!("Fehler: {e}");
    std::process::exit(1);
}
