//! `emberwick-runtime.exe`: the local AI runtime on its own, for installations without
//! the apps. `emberwick-runtime.exe [--runtime]` serves the pipe (clients start it);
//! `emberwick-runtime.exe --rpc <method> [params]` calls it from the command line;
//! `emberwick-runtime.exe --index-sync` asks it to bring the search indexes up to date.

#![windows_subsystem = "windows"]

use emberwick_core::app;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some(a) if a == app::ARG_RPC => emberwick_runtime::cli::run(&args[1..]),
        None => emberwick_runtime::run(),
        Some(a) if a == app::ARG_RUNTIME => emberwick_runtime::run(),
        Some(a) if a == app::ARG_INDEX_SYNC => emberwick_runtime::cli::index_sync(),
        Some(_) => 2,
    };
    std::process::exit(code);
}
