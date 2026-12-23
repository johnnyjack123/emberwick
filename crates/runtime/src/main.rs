//! `pilotlight-runtime.exe`: the local AI runtime on its own, for installations without
//! the apps. `pilotlight-runtime.exe [--runtime]` serves the pipe (clients start it);
//! `pilotlight-runtime.exe --rpc <method> [params]` calls it from the command line.

#![windows_subsystem = "windows"]

use pilotlight_core::app;

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let code = match args.first().map(String::as_str) {
        Some(a) if a == app::ARG_RPC => pilotlight_runtime::cli::run(&args[1..]),
        None => pilotlight_runtime::run(),
        Some(a) if a == app::ARG_RUNTIME => pilotlight_runtime::run(),
        Some(_) => 2,
    };
    std::process::exit(code);
}
