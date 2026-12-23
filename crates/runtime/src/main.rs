//! `cts-runtime.exe`: the local AI runtime on its own, for installations without
//! the apps. `cts-runtime.exe [--runtime]` serves the pipe (clients start it);
//! `cts-runtime.exe --rpc <method> [params]` calls it from the command line.

#![windows_subsystem = "windows"]

use cts_core::app;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some(a) if a == app::ARG_RPC => cts_runtime::cli::run(&args[1..]),
        None => cts_runtime::run(),
        Some(a) if a == app::ARG_RUNTIME => cts_runtime::run(),
        Some(_) => 2,
    };
    std::process::exit(code);
}
