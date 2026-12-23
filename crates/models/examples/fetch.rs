//! Downloads packages of the model catalog into a folder, with the pinned sizes
//! and SHA-256 sums. CI uses it for the test models, so URLs and hashes live
//! only in the catalog. Files that are present and intact are not fetched again.
//!
//! ```text
//! cargo run --release -p emberwick-models --example fetch -- <models folder> <package id>...
//! ```

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use emberwick_models::{PACKAGES, Package, human_size};

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let ids: Vec<&str> = PACKAGES.iter().map(|p| p.id).collect();
    let Some((dir, wanted)) = args.split_first().filter(|(_, w)| !w.is_empty()) else {
        eprintln!(
            "Aufruf: fetch <Modellordner> <Paket>... (Pakete: {})",
            ids.join(", ")
        );
        return ExitCode::FAILURE;
    };
    let dir = PathBuf::from(dir);
    // The folder named on the command line is the only one this program may change.
    emberwick_core::files::init(emberwick_core::files::Role::Tool);
    let _grant = match emberwick_core::files::grant_dir(
        &dir,
        emberwick_core::files::model_download_perms(),
    ) {
        Ok(g) => g,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    let cancel = AtomicBool::new(false);
    for id in wanted {
        let Some(pkg) = Package::by_id(id) else {
            eprintln!("Unbekanntes Paket {id} (bekannt: {})", ids.join(", "));
            return ExitCode::FAILURE;
        };
        let result = emberwick_models::verify(pkg, &dir, &cancel, &mut |_, _| {})
            .and_then(|bad| emberwick_models::download(pkg, &dir, &bad, &cancel, &mut |_, _| {}));
        if let Err(e) = result {
            eprintln!("{id}: {e}");
            return ExitCode::FAILURE;
        }
        println!(
            "{id}: {} Dateien, {} in {}",
            pkg.files.len(),
            human_size(pkg.total_size()),
            dir.join(pkg.folder.replace('/', "\\")).display()
        );
    }
    ExitCode::SUCCESS
}
