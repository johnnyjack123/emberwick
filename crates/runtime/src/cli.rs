//! `--rpc <method> [params]` (of `emberwick.exe` and `emberwick-runtime.exe`): calls the local
//! runtime, starting it if needed, and prints the result as JSON, for scripts and
//! manual tests.
//!
//! `params` is JSON, or `@<file>` with the JSON in a file (quoting JSON on a
//! PowerShell command line is error-prone). Notifications go to stderr, one per
//! line. Exit code: 0 result, 1 JSON-RPC error (printed as `{"error": …}`),
//! 2 wrong usage, 3 runtime not reachable.
//!
//! Both are GUI programs, so the shell does not wait for them: pipe the output
//! (`emberwick.exe --rpc runtime.status | Out-String`) to see the result in PowerShell.

use serde_json::{Value, json};
use windows::Win32::Foundation::{GENERIC_READ, GENERIC_WRITE, HANDLE};
use windows::Win32::Storage::FileSystem::{
    CreateFileW, FILE_FLAGS_AND_ATTRIBUTES, FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING,
};
use windows::Win32::System::Console::{
    ATTACH_PARENT_PROCESS, AttachConsole, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE,
    STD_OUTPUT_HANDLE, SetStdHandle,
};
use windows::core::w;

use emberwick_runtime_client::{Client, Error};

const USAGE: emberwick_core::i18n::Text = emberwick_core::i18n::Text::new(
    "Aufruf: emberwick.exe --rpc <Methode> [JSON-Parameter | @Datei]\n\
    Beispiel: emberwick.exe --rpc ocr.recognize \"{\\\"image\\\":{\\\"path\\\":\\\"C:\\\\\\\\bild.png\\\"}}\"",
    "Usage: emberwick.exe --rpc <method> [JSON parameters | @file]\n\
    Example: emberwick.exe --rpc ocr.recognize \"{\\\"image\\\":{\\\"path\\\":\\\"C:\\\\\\\\image.png\\\"}}\"",
);

pub fn run(args: &[String]) -> i32 {
    attach_console();
    emberwick_core::files::init(emberwick_core::files::Role::Rpc);
    emberwick_core::i18n::init(&emberwick_core::config::Config::load().config);
    let Some(method) = args.first() else {
        eprintln!("{USAGE}");
        return 2;
    };
    let params = match args.get(1) {
        None => json!({}),
        Some(arg) => {
            let text = match arg.strip_prefix('@') {
                Some(path) => match emberwick_core::files::grant_read(path)
                    .and_then(|_grant| emberwick_core::files::read_to_string(path))
                {
                    Ok(t) => t,
                    Err(e) => {
                        eprintln!(
                            "{}",
                            emberwick_core::tr!(
                                "Parameterdatei {path} nicht lesbar: {e}",
                                "Can't read the parameter file {path}: {e}",
                                path = path,
                                e = e
                            )
                        );
                        return 2;
                    }
                },
                None => arg.clone(),
            };
            // Windows PowerShell 5.1 writes UTF-8 files with a byte order mark.
            match serde_json::from_str::<Value>(text.trim_start_matches('\u{feff}')) {
                Ok(v) => v,
                Err(e) => {
                    eprintln!(
                        "{}\n{USAGE}",
                        emberwick_core::tr!(
                            "Parameter sind kein gültiges JSON: {e}",
                            "The parameters aren't valid JSON: {e}",
                            e = e
                        )
                    );
                    return 2;
                }
            }
        }
    };
    let mut client = match Client::connect() {
        Ok(c) => c,
        Err(e) => {
            eprintln!("{e}");
            return 3;
        }
    };
    if method != emberwick_runtime_client::protocol::method::HELLO
        && let Err(e) = client.hello(&format!("{} --rpc", emberwick_core::app::EXE_NAME))
    {
        eprintln!("{e}");
        return 3;
    }
    let result = client.call_with(method, params, &mut |n| {
        eprintln!("{}", json!({ "method": n.method, "params": n.params }));
    });
    match result {
        Ok(v) => {
            println!("{}", pretty(&v));
            0
        }
        Err(Error::Rpc {
            code,
            message,
            data,
        }) => {
            println!(
                "{}",
                pretty(&json!({ "error": { "code": code, "message": message, "data": data } }))
            );
            1
        }
        Err(e) => {
            eprintln!("{e}");
            3
        }
    }
}

fn pretty(v: &Value) -> String {
    serde_json::to_string_pretty(v).unwrap_or_else(|_| v.to_string())
}

fn std_handle(id: STD_HANDLE) -> Option<HANDLE> {
    // SAFETY: plain query.
    unsafe { GetStdHandle(id) }
        .ok()
        .filter(|h| !h.is_invalid() && !h.0.is_null())
}

/// Redirected output works as it is. Otherwise print into the console of the shell
/// that started us; a GUI program gets no standard handles from AttachConsole, so
/// they are opened explicitly.
fn attach_console() {
    if std_handle(STD_OUTPUT_HANDLE).is_some() {
        return;
    }
    // SAFETY: plain calls; the console handles stay open until the process exits.
    unsafe {
        if AttachConsole(ATTACH_PARENT_PROCESS).is_err() {
            return;
        }
        for id in [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            if std_handle(id).is_some() {
                continue;
            }
            // fsguard: allow(the parent's console, CONOUT$, not a file)
            if let Ok(h) = CreateFileW(
                w!("CONOUT$"),
                (GENERIC_READ | GENERIC_WRITE).0,
                FILE_SHARE_READ | FILE_SHARE_WRITE,
                None,
                OPEN_EXISTING,
                FILE_FLAGS_AND_ATTRIBUTES(0),
                None,
            ) {
                let _ = SetStdHandle(id, h);
            }
        }
    }
}

/// `--index-sync`, started by the scheduled task: asks the runtime (starting it if
/// needed) to bring every search index up to date and exits at once; the runtime
/// syncs on its own and exits when it is done.
pub fn index_sync() -> i32 {
    emberwick_core::files::init(emberwick_core::files::Role::Rpc);
    let mut client = match Client::connect() {
        Ok(c) => c,
        Err(e) => {
            emberwick_core::warn!("Indexabgleich: Laufzeit nicht erreichbar: {e}");
            return 3;
        }
    };
    let result = client
        .hello("index-sync")
        .and_then(|_| client.call(emberwick_runtime_client::protocol::method::INDEX_SYNC, json!({ "all": true })));
    match result {
        Ok(v) => {
            emberwick_core::info!("Indexabgleich angestoßen: {v}");
            0
        }
        Err(e) => {
            emberwick_core::warn!("Indexabgleich: {e}");
            1
        }
    }
}
