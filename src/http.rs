//! A minimal HTTP server for `/livez`, `/readyz`, `/metrics` and the controls (no dependencies).

use std::io::{Read, Write};
use std::net::TcpListener;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::Arc;
use std::time::Duration;

use crate::controls::Controls;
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

/// A parsed request: method, path (without query), whether the body is JSON, the body.
struct Request<'a> {
    method: &'a str,
    path: &'a str,
    json: bool,
    body: &'a str,
}

fn parse(raw: &str) -> Option<Request<'_>> {
    let (head, body) = raw.split_once("\r\n\r\n").unwrap_or((raw, ""));
    let mut lines = head.lines();
    let mut parts = lines.next()?.split_whitespace();
    let method = parts.next()?;
    let target = parts.next()?;
    let json = lines.any(|l| {
        let l = l.to_ascii_lowercase();
        l.starts_with("content-type:") && l.contains("application/json")
    });
    Some(Request {
        method,
        path: target.split('?').next().unwrap_or(target),
        json,
        body,
    })
}

/// The web page of the controls.
const UI: &str = include_str!("ui.html");

/// Answer one request: the probes, the metrics and, when there are controls, the page and
/// the API. A write must come as `application/json` (a web page of another origin cannot
/// send that without a preflight, which is not answered).
fn route(raw: &str, metrics: &Metrics, controls: Option<&Controls>) -> (u16, &'static str, String) {
    let Some(request) = parse(raw) else {
        return (400, "text/plain", "bad request\n".into());
    };
    let json =
        |(code, body): (u16, serde_json::Value)| (code, "application/json", body.to_string());
    match (request.method, request.path, controls) {
        ("GET", "/" | "/ui", Some(c)) if c.mode != crate::controls::Mode::Off => {
            (200, "text/html; charset=utf-8", UI.into())
        }
        ("GET", "/api/controls", Some(c)) => json(c.get()),
        ("PUT", "/api/controls", Some(c)) => {
            if request.json {
                json(c.put(request.body))
            } else {
                (415, "text/plain", "send application/json\n".into())
            }
        }
        ("GET", path, _) => response(path, metrics),
        _ => (405, "text/plain", "method not allowed\n".into()),
    }
}

/// Read a request: the head, and the body as far as `Content-Length` says (at most 8 KiB).
fn read_request(stream: &mut impl Read) -> String {
    let mut data = Vec::new();
    let mut buf = [0u8; 1024];
    loop {
        let n = stream.read(&mut buf).unwrap_or(0);
        if n == 0 {
            break;
        }
        data.extend_from_slice(&buf[..n]);
        let text = String::from_utf8_lossy(&data);
        if let Some((head, body)) = text.split_once("\r\n\r\n") {
            let length = head
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .and_then(|v| v.trim().parse::<usize>().ok())
                })
                .unwrap_or(0);
            if body.len() >= length.min(8192) {
                break;
            }
        }
        if data.len() > 16 * 1024 {
            break;
        }
    }
    String::from_utf8_lossy(&data).into_owned()
}

/// Serve until `stop` is set. Runs on the calling thread.
pub fn serve(
    listener: TcpListener,
    metrics: Arc<Metrics>,
    stop: Arc<AtomicBool>,
    controls: Option<Arc<Controls>>,
) {
    let _ = listener.set_nonblocking(true);
    while !stop.load(Relaxed) {
        match listener.accept() {
            Ok((mut stream, _)) => {
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
                let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
                let raw = read_request(&mut stream);
                let (code, kind, body) = route(&raw, &metrics, controls.as_deref());
                let reason = match code {
                    200 => "OK",
                    400 => "Bad Request",
                    403 => "Forbidden",
                    404 => "Not Found",
                    405 => "Method Not Allowed",
                    409 => "Conflict",
                    415 => "Unsupported Media Type",
                    _ => "Service Unavailable",
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 {code} {reason}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nContent-Security-Policy: default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'\r\nX-Content-Type-Options: nosniff\r\nConnection: close\r\n\r\n{body}",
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
            std::thread::spawn(move || serve(listener, m, stop, None))
        };
        let mut c = std::net::TcpStream::connect(addr).unwrap();
        c.write_all(b"GET /livez HTTP/1.1\r\n\r\n").unwrap();
        let mut reply = String::new();
        c.read_to_string(&mut reply).unwrap();
        assert!(reply.starts_with("HTTP/1.1 200"), "{reply}");
        stop.store(true, Relaxed);
        handle.join().unwrap();
    }

    struct One;
    impl crate::controls::Backend for One {
        fn list(&self) -> Result<Vec<crate::controls::Control>, String> {
            Ok(vec![crate::controls::Control {
                id: "capture/volume/Gain/0".into(),
                name: "Gain".into(),
                direction: "capture",
                kind: "volume",
                class: crate::controls::Class::Gain,
                channels: vec!["Front Left".into()],
                values: vec![3],
                min: 0,
                max: 10,
                db: None,
            }])
        }
        fn set(&self, _: &crate::controls::Control, _: &[i64]) -> Result<(), String> {
            Ok(())
        }
    }

    fn controls(mode: crate::controls::Mode) -> Controls {
        Controls::new(Box::new(One), mode, false, "hw:Fake".into())
    }

    #[test]
    fn the_page_and_the_api_are_served_only_with_controls() {
        let m = Metrics::default();
        let get = |path: &str, c: Option<&Controls>| {
            route(&format!("GET {path} HTTP/1.1\r\n\r\n"), &m, c)
        };
        let c = controls(crate::controls::Mode::ReadOnly);
        assert_eq!(get("/", Some(&c)).0, 200);
        assert!(get("/", Some(&c)).2.contains("<html"));
        assert_eq!(get("/api/controls", Some(&c)).0, 200);
        assert_eq!(get("/", None).0, 404);
        assert_eq!(get("/api/controls", None).0, 404);
        assert_eq!(get("/livez", Some(&c)).0, 200);
        let off = controls(crate::controls::Mode::Off);
        assert_eq!(get("/", Some(&off)).0, 404);
    }

    #[test]
    fn a_write_needs_json_and_the_read_write_mode() {
        let m = Metrics::default();
        let body = r#"{"id":"capture/volume/Gain/0","values":[5]}"#;
        let put = |content_type: &str, c: &Controls| {
            route(
                &format!(
                    "PUT /api/controls HTTP/1.1\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                ),
                &m,
                Some(c),
            )
            .0
        };
        let rw = controls(crate::controls::Mode::ReadWrite);
        assert_eq!(put("application/json", &rw), 200);
        assert_eq!(put("text/plain", &rw), 415, "a form post from another page");
        let ro = controls(crate::controls::Mode::ReadOnly);
        assert_eq!(put("application/json", &ro), 403);
        assert_eq!(route("POST /x HTTP/1.1\r\n\r\n", &m, Some(&rw)).0, 405);
    }

    #[test]
    fn a_body_that_arrives_in_pieces_is_read_whole() {
        let raw = "PUT /api/controls HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello";
        assert!(read_request(&mut raw.as_bytes()).ends_with("hello"));
    }
}
