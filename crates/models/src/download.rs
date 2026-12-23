//! Downloads one file with progress, cancellation and SHA-256 verification.
//!
//! The file is written to `<name>.part` and only renamed into place once size and
//! hash match, so an aborted or corrupted download never looks like a model.

use std::fs::File;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use pilotlight_core::i18n::{Lang, Text};
use pilotlight_core::tr;
use sha2::{Digest, Sha256};

/// Message of [`Error::Cancelled`]; [`crate::verify`] returns it too.
pub const CANCELLED: Text = Text::new("Abgebrochen.", "Cancelled.");

/// Whether an error message of [`crate::download()`] or [`crate::verify`] means the
/// user cancelled. Either language: the UI language may change during a download.
pub fn is_cancelled(message: &str) -> bool {
    Lang::ALL.iter().any(|&l| {
        let c = CANCELLED.of(l);
        message == c
            || message
                .strip_suffix(c)
                .is_some_and(|rest| rest.ends_with(": "))
    })
}

#[derive(Debug, PartialEq)]
pub enum Error {
    Cancelled,
    Http(String),
    Status(u16),
    Io(String),
    /// Size or SHA-256 differ from what the source should deliver.
    Mismatch(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Cancelled => f.write_str(CANCELLED.get()),
            Error::Http(e) => f.write_str(&tr!(
                "Download fehlgeschlagen: {e}",
                "Download failed: {e}",
                e = e
            )),
            Error::Status(404) => f.write_str(tr!(
                "Die Datei gibt es an der Quelle nicht mehr (HTTP 404).",
                "The file no longer exists at the source (HTTP 404)."
            )),
            Error::Status(s) => f.write_str(&tr!(
                "Der Server antwortet mit HTTP {s}.",
                "The server responded with HTTP {s}.",
                s = s
            )),
            Error::Io(e) => f.write_str(&tr!(
                "Datei konnte nicht geschrieben werden: {e}",
                "Couldn't write the file: {e}",
                e = e
            )),
            Error::Mismatch(e) => f.write_str(&tr!(
                "Die Datei ist beschädigt oder verändert: {e}",
                "The file is damaged or was changed: {e}",
                e = e
            )),
        }
    }
}

pub struct Expected<'a> {
    pub size: u64,
    pub sha256: &'a str,
}

fn part_path(dest: &Path) -> PathBuf {
    let mut name = dest.file_name().unwrap_or_default().to_os_string();
    name.push(".part");
    dest.with_file_name(name)
}

/// Downloads `url` to `dest`. `progress` gets the bytes of this file written so far.
pub fn fetch(
    agent: &ureq::Agent,
    url: &str,
    dest: &Path,
    expected: &Expected,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), Error> {
    if let Some(dir) = dest.parent() {
        std::fs::create_dir_all(dir).map_err(|e| Error::Io(e.to_string()))?;
    }
    let part = part_path(dest);
    let result = fetch_to(agent, url, &part, expected, cancel, progress);
    match result {
        Ok(()) => std::fs::rename(&part, dest).map_err(|e| {
            let _ = std::fs::remove_file(&part);
            Error::Io(e.to_string())
        }),
        Err(e) => {
            let _ = std::fs::remove_file(&part);
            Err(e)
        }
    }
}

fn fetch_to(
    agent: &ureq::Agent,
    url: &str,
    part: &Path,
    expected: &Expected,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> Result<(), Error> {
    let response = agent
        .get(url)
        .call()
        .map_err(|e| Error::Http(crate::http::describe(&e)))?;
    let status = response.status().as_u16();
    if status != 200 {
        return Err(Error::Status(status));
    }
    let mut reader = response
        .into_body()
        .into_with_config()
        // Allow a little slack; the hash check below decides.
        .limit(expected.size + 1024 * 1024)
        .reader();
    let mut file = File::create(part).map_err(|e| Error::Io(e.to_string()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut written = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(Error::Cancelled);
        }
        let n = match reader.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(Error::Http(e.to_string())),
        };
        file.write_all(&buf[..n])
            .map_err(|e| Error::Io(e.to_string()))?;
        hasher.update(&buf[..n]);
        written += n as u64;
        progress(written);
    }
    file.sync_all().map_err(|e| Error::Io(e.to_string()))?;
    if written != expected.size {
        return Err(Error::Mismatch(tr!(
            "{written} statt {size} Bytes erhalten",
            "received {written} instead of {size} bytes",
            written = written,
            size = expected.size
        )));
    }
    let hash = hex(&hasher.finalize());
    if !hash.eq_ignore_ascii_case(expected.sha256) {
        return Err(Error::Mismatch(
            tr!(
                "Prüfsumme (SHA-256) stimmt nicht",
                "checksum (SHA-256) doesn't match"
            )
            .into(),
        ));
    }
    Ok(())
}

/// SHA-256 of a file, reporting bytes hashed so far.
pub fn hash_file(
    path: &Path,
    cancel: &AtomicBool,
    progress: &mut dyn FnMut(u64),
) -> std::io::Result<Option<String>> {
    let mut file = File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut done = 0u64;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Ok(None);
        }
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        done += n as u64;
        progress(done);
    }
    Ok(Some(hex(&hasher.finalize())))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Read timeout for downloads: a connection silent this long is dead.
pub const STALL: Duration = Duration::from_secs(30);

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    const BODY: &[u8] = b"Kleine Testdatei fuer den Download.\n";
    // sha256 of BODY
    fn body_hash() -> String {
        hex(&Sha256::digest(BODY))
    }

    fn serve(times: usize, body: &'static [u8], status: &'static str) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/modell.bin", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            for _ in 0..times {
                let Ok((mut s, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0u8; 2048];
                let _ = s.read(&mut buf);
                let _ = write!(
                    s,
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                // Two writes, so the client sees more than one read.
                let (a, b) = body.split_at(body.len() / 2);
                let _ = s.write_all(a);
                let _ = s.flush();
                std::thread::sleep(Duration::from_millis(20));
                let _ = s.write_all(b);
            }
        });
        url
    }

    fn temp(tag: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("pilotlight-app-dl-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn downloads_verifies_and_renames() {
        let url = serve(1, BODY, "200 OK");
        let dir = temp("ok");
        let dest = dir.join("sub").join("modell.bin");
        let mut seen = Vec::new();
        let hash = body_hash();
        let expected = Expected {
            size: BODY.len() as u64,
            sha256: &hash,
        };
        fetch(
            &crate::http::agent(Some(STALL)),
            &url,
            &dest,
            &expected,
            &AtomicBool::new(false),
            &mut |n| seen.push(n),
        )
        .unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), BODY);
        assert!(!part_path(&dest).exists());
        assert_eq!(*seen.last().unwrap(), BODY.len() as u64);
        let again = hash_file(&dest, &AtomicBool::new(false), &mut |_| {})
            .unwrap()
            .unwrap();
        assert_eq!(again, hash);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn wrong_hash_leaves_nothing_behind() {
        let url = serve(1, BODY, "200 OK");
        let dir = temp("bad");
        let dest = dir.join("modell.bin");
        let expected = Expected {
            size: BODY.len() as u64,
            sha256: "00",
        };
        let err = fetch(
            &crate::http::agent(Some(STALL)),
            &url,
            &dest,
            &expected,
            &AtomicBool::new(false),
            &mut |_| {},
        )
        .unwrap_err();
        assert!(matches!(err, Error::Mismatch(_)), "{err:?}");
        assert!(!dest.exists() && !part_path(&dest).exists());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn cancel_and_http_errors() {
        let url = serve(2, BODY, "404 Not Found");
        let dir = temp("err");
        let dest = dir.join("modell.bin");
        let hash = body_hash();
        let expected = Expected {
            size: BODY.len() as u64,
            sha256: &hash,
        };
        let agent = crate::http::agent(Some(STALL));
        assert_eq!(
            fetch(
                &agent,
                &url,
                &dest,
                &expected,
                &AtomicBool::new(false),
                &mut |_| {}
            ),
            Err(Error::Status(404))
        );
        let ok_url = serve(1, BODY, "200 OK");
        assert_eq!(
            fetch(
                &agent,
                &ok_url,
                &dest,
                &expected,
                &AtomicBool::new(true),
                &mut |_| {}
            ),
            Err(Error::Cancelled)
        );
        assert!(!dest.exists() && !part_path(&dest).exists());
        let _ = std::fs::remove_dir_all(dir);
    }
}
