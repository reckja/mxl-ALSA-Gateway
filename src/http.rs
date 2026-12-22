//! A minimal HTTP server for `/livez`, `/readyz` and `/metrics` (no dependencies).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

use crate::metrics::Metrics;

pub fn response(path: &str, metrics: &Metrics) -> (u16, &'static str, String) {
    match path {
        "/livez" => {
            let (alive, text) = metrics.liveness(crate::timing::tai_ns());
            (if alive { 200 } else { 503 }, "text/plain", text)
        }
        "/readyz" => {
            let (ready, body) = metrics.readiness();
            (if ready { 200 } else { 503 }, "application/json", body)
        }
        "/metrics" => (200, "text/plain; version=0.0.4", metrics.render()),
        _ => (404, "text/plain", "not found\n".into()),
    }
}

/// The request path of a `GET` request line, if it is one.
pub fn request_path(head: &str) -> Option<&str> {
    let line = head.lines().next()?;
    let mut parts = line.split_whitespace();
    (parts.next()? == "GET").then(|| parts.next()).flatten()
}

/// Serve until `stop` is set. Runs on the calling thread.
pub fn serve(listener: TcpListener, metrics: Arc<Metrics>, stop: Arc<AtomicBool>) {
    let _ = listener.set_nonblocking(true);
    while !stop.load(Relaxed) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(100)));
                let mut buf = [0u8; 1024];
                let n = stream.read(&mut buf).unwrap_or(0);
                let head = String::from_utf8_lossy(&buf[..n]);
                let (code, kind, body) = match request_path(&head) {
                    Some(path) => response(path.split('?').next().unwrap_or(path), &metrics),
                    None => (405, "text/plain", "method not allowed\n".into()),
                };
                let reason = match code {
                    200 => "OK",
                    404 => "Not Found",
                    405 => "Method Not Allowed",
                    _ => "Service Unavailable",
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {code} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(25));
            }
            Err(_) => std::thread::sleep(Duration::from_millis(100)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_map_to_status_codes() {
        let m = Metrics::default();
        assert_eq!(response("/livez", &m).0, 200);
        assert_eq!(response("/readyz", &m).0, 503);
        assert_eq!(response("/metrics", &m).0, 200);
        assert_eq!(response("/x", &m).0, 404);
    }

    #[test]
    fn only_get_requests_are_served() {
        assert_eq!(request_path("GET /livez HTTP/1.1\r\n\r\n"), Some("/livez"));
        assert_eq!(request_path("POST /livez HTTP/1.1\r\n"), None);
    }

    #[test]
    fn the_server_answers_over_a_socket() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let m = Arc::new(Metrics::default());
        let handle = {
            let (m, stop) = (m.clone(), stop.clone());
            std::thread::spawn(move || serve(listener, m, stop))
        };
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        c.write_all(b"GET /livez HTTP/1.1\r\n\r\n").unwrap();
        let mut reply = String::new();
        c.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        stop.store(true, Relaxed);
        handle.join().unwrap();
    }
}
