//! Local HTTP server for transport tests: the whole client loop runs
//! without an API key or network.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::mpsc;

pub fn read_request(s: &mut TcpStream) -> String {
    let mut data = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = s.read(&mut buf).unwrap();
        data.extend_from_slice(&buf[..n]);
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).to_ascii_lowercase();
            let len: usize = head
                .lines()
                .find_map(|l| l.strip_prefix("content-length:"))
                .map(|v| v.trim().parse().unwrap())
                .unwrap_or(0);
            while data.len() < end + 4 + len {
                let n = s.read(&mut buf).unwrap();
                data.extend_from_slice(&buf[..n]);
            }
            return String::from_utf8_lossy(&data).into_owned();
        }
        if n == 0 {
            return String::from_utf8_lossy(&data).into_owned();
        }
    }
}

/// Starts a one-request server; the request text is sent back on the
/// returned channel.
pub fn mock(handler: impl FnOnce(&mut TcpStream) + Send + 'static) -> (String, mpsc::Receiver<String>) {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    let addr = l.local_addr().unwrap();
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let (mut s, _) = l.accept().unwrap();
        let req = read_request(&mut s);
        let _ = tx.send(req);
        handler(&mut s);
    });
    (format!("http://{addr}/api/v1"), rx)
}

pub fn sse_head(s: &mut TcpStream) {
    s.write_all(b"HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nTransfer-Encoding: chunked\r\n\r\n").unwrap();
}

pub fn chunk(s: &mut TcpStream, data: &[u8]) {
    let _ = write!(s, "{:x}\r\n", data.len());
    let _ = s.write_all(data);
    let _ = s.write_all(b"\r\n");
    let _ = s.flush();
}
