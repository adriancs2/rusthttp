//! Tier 3: real sockets against a running server.

use rusthttp::{HttpContext, HttpServer, Request, Response, ServerHandle, ServerOptions};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

fn test_options() -> ServerOptions {
    let mut o = ServerOptions::new("127.0.0.1:0");
    o.workers = 8;
    o.keep_alive_timeout = Duration::from_secs(2);
    o.header_timeout = Duration::from_secs(2);
    o.io_timeout = Duration::from_secs(5);
    o.max_body_bytes = 1024 * 1024;
    o
}

fn start_explicit() -> ServerHandle {
    HttpServer::bind(test_options()).unwrap().start(app)
}

fn app(ctx: &mut HttpContext) {
    match ctx.request.path().as_str() {
        "/" => ctx.response.write("home"),
        "/echo" => {
            let body = ctx.request.body_text();
            ctx.response.write(format!("{}:{}", ctx.request.http_method(), body));
        }
        "/form" => {
            let name = ctx.request.form()["name"].to_string();
            let tel = ctx.request.form()["tel"].to_string();
            ctx.response.write(format!("{name}|{tel}"));
        }
        "/upload" => {
            let info = match ctx.request.files().get("file") {
                Some(f) => format!("{}:{}", f.file_name, f.content_length()),
                None => "none".to_string(),
            };
            ctx.response.write(info);
        }
        "/stream" => {
            ctx.response.content_type = "text/plain".to_string();
            for i in 0..3 {
                ctx.response.write(format!("chunk{i};"));
                ctx.response.flush().unwrap();
            }
        }
        "/panic" => panic!("boom"),
        "/panic-late" => {
            ctx.response.write("partial");
            ctx.response.flush().unwrap();
            panic!("late boom");
        }
        _ => {
            ctx.response.status_code = 404;
            ctx.response.write("nf");
        }
    }
}

struct Resp {
    status: u16,
    head: String,
    body: Vec<u8>,
}

impl Resp {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

fn connect(addr: SocketAddr) -> TcpStream {
    let s = TcpStream::connect(addr).unwrap();
    s.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    s
}

/// Reads exactly one response (Content-Length, chunked, or until close) from `s`,
/// keeping any extra bytes in `pending`.
fn read_response(s: &mut TcpStream, pending: &mut Vec<u8>, head_request: bool) -> Resp {
    let mut tmp = [0u8; 8192];
    let head_end = loop {
        if let Some(i) = pending.windows(4).position(|w| w == b"\r\n\r\n") {
            break i;
        }
        let n = s.read(&mut tmp).unwrap();
        assert!(n > 0, "connection closed before head");
        pending.extend_from_slice(&tmp[..n]);
    };
    let head = String::from_utf8_lossy(&pending[..head_end]).into_owned();
    pending.drain(..head_end + 4);
    let status: u16 = head[9..12].parse().unwrap();
    let lower = head.to_ascii_lowercase();
    let mut body = Vec::new();

    if head_request || status == 204 || status == 304 || status == 100 {
        return Resp { status, head, body };
    }
    if let Some(cl) = lower.lines().find_map(|l| l.strip_prefix("content-length: ")) {
        let n: usize = cl.trim().parse().unwrap();
        while pending.len() < n {
            let r = s.read(&mut tmp).unwrap();
            assert!(r > 0, "closed mid-body");
            pending.extend_from_slice(&tmp[..r]);
        }
        body = pending.drain(..n).collect();
    } else if lower.contains("transfer-encoding: chunked") {
        let mut dec = rusthttp::wire::ChunkedDecoder::new();
        loop {
            let used = dec.feed(pending, &mut body).unwrap();
            pending.drain(..used);
            if dec.is_done() {
                break;
            }
            let r = s.read(&mut tmp).unwrap();
            if r == 0 {
                break; // truncated
            }
            pending.extend_from_slice(&tmp[..r]);
        }
    } else {
        body.append(pending);
        loop {
            match s.read(&mut tmp) {
                Ok(0) | Err(_) => break,
                Ok(r) => body.extend_from_slice(&tmp[..r]),
            }
        }
    }
    Resp { status, head, body }
}

fn request(addr: SocketAddr, raw: &[u8]) -> Resp {
    let mut s = connect(addr);
    s.write_all(raw).unwrap();
    let mut pending = Vec::new();
    read_response(&mut s, &mut pending, raw.starts_with(b"HEAD"))
}

fn is_closed(s: &mut TcpStream) -> bool {
    let mut b = [0u8; 1];
    matches!(s.read(&mut b), Ok(0) | Err(_))
}

#[test]
fn simple_get() {
    let h = start_explicit();
    let r = request(h.local_addr(), b"GET / HTTP/1.1\r\nHost: t\r\n\r\n");
    assert_eq!(r.status, 200);
    assert_eq!(r.text(), "home");
    assert!(r.head.contains("Server: rusthttp"));
    assert!(r.head.contains("Date: "));
    h.stop();
}

#[test]
fn keep_alive_reuses_connection() {
    let h = start_explicit();
    let mut s = connect(h.local_addr());
    let mut pending = Vec::new();
    for _ in 0..3 {
        s.write_all(b"GET / HTTP/1.1\r\nHost: t\r\n\r\n").unwrap();
        let r = read_response(&mut s, &mut pending, false);
        assert_eq!(r.text(), "home");
        assert!(!r.head.to_ascii_lowercase().contains("connection: close"));
    }
    h.stop();
}

#[test]
fn pipelined_requests_in_one_write() {
    let h = start_explicit();
    let mut s = connect(h.local_addr());
    s.write_all(
        b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 3\r\n\r\nabc\
          GET / HTTP/1.1\r\nHost: t\r\n\r\n\
          GET /missing HTTP/1.1\r\nHost: t\r\nConnection: close\r\n\r\n",
    )
    .unwrap();
    let mut pending = Vec::new();
    assert_eq!(read_response(&mut s, &mut pending, false).text(), "POST:abc");
    assert_eq!(read_response(&mut s, &mut pending, false).text(), "home");
    let last = read_response(&mut s, &mut pending, false);
    assert_eq!(last.status, 404);
    assert!(last.head.contains("Connection: close"));
    assert!(is_closed(&mut s));
    h.stop();
}

#[test]
fn form_post_fields() {
    let h = start_explicit();
    let body = "name=Jane+Doe&tel=012%2034";
    let raw = format!(
        "POST /form HTTP/1.1\r\nHost: t\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let r = request(h.local_addr(), raw.as_bytes());
    assert_eq!(r.text(), "Jane Doe|012 34");
    h.stop();
}

#[test]
fn multipart_upload() {
    let h = start_explicit();
    let data = vec![b'x'; 200_000];
    let mut body = b"--BND\r\nContent-Disposition: form-data; name=\"file\"; filename=\"big.bin\"\r\nContent-Type: application/octet-stream\r\n\r\n".to_vec();
    body.extend_from_slice(&data);
    body.extend_from_slice(b"\r\n--BND--\r\n");
    let mut raw = format!(
        "POST /upload HTTP/1.1\r\nHost: t\r\nContent-Type: multipart/form-data; boundary=BND\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(&body);
    let r = request(h.local_addr(), &raw);
    assert_eq!(r.text(), "big.bin:200000");
    h.stop();
}

#[test]
fn chunked_request_body() {
    let h = start_explicit();
    let r = request(
        h.local_addr(),
        b"POST /echo HTTP/1.1\r\nHost: t\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nWiki\r\n5\r\npedia\r\n0\r\n\r\n",
    );
    assert_eq!(r.text(), "POST:Wikipedia");
    h.stop();
}

#[test]
fn expect_100_continue() {
    let h = start_explicit();
    let mut s = connect(h.local_addr());
    s.write_all(b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 5\r\nExpect: 100-continue\r\n\r\n").unwrap();
    let mut pending = Vec::new();
    let interim = read_response(&mut s, &mut pending, false);
    assert_eq!(interim.status, 100);
    s.write_all(b"hello").unwrap();
    let r = read_response(&mut s, &mut pending, false);
    assert_eq!(r.status, 200);
    assert_eq!(r.text(), "POST:hello");
    h.stop();
}

#[test]
fn streaming_response_is_chunked() {
    let h = start_explicit();
    let r = request(h.local_addr(), b"GET /stream HTTP/1.1\r\nHost: t\r\n\r\n");
    assert!(r.head.contains("Transfer-Encoding: chunked"));
    assert_eq!(r.text(), "chunk0;chunk1;chunk2;");
    h.stop();
}

#[test]
fn smuggling_attempt_is_rejected_and_closed() {
    let h = start_explicit();
    let mut s = connect(h.local_addr());
    s.write_all(b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 4\r\nTransfer-Encoding: chunked\r\n\r\n0\r\n\r\n").unwrap();
    let mut pending = Vec::new();
    let r = read_response(&mut s, &mut pending, false);
    assert_eq!(r.status, 400);
    assert!(r.head.contains("Connection: close"));
    assert!(is_closed(&mut s));
    h.stop();
}

#[test]
fn body_too_large_is_413() {
    let h = start_explicit();
    let r = request(h.local_addr(), b"POST /echo HTTP/1.1\r\nHost: t\r\nContent-Length: 99999999\r\n\r\n");
    assert_eq!(r.status, 413);
    h.stop();
}

#[test]
fn panic_becomes_500_and_server_keeps_working() {
    let h = start_explicit();
    let r = request(h.local_addr(), b"GET /panic HTTP/1.1\r\nHost: t\r\n\r\n");
    assert_eq!(r.status, 500);
    assert!(r.head.contains("Connection: close"));
    let r = request(h.local_addr(), b"GET / HTTP/1.1\r\nHost: t\r\n\r\n");
    assert_eq!(r.text(), "home");
    h.stop();
}

#[test]
fn late_panic_truncates_instead_of_completing() {
    let h = start_explicit();
    let r = request(h.local_addr(), b"GET /panic-late HTTP/1.1\r\nHost: t\r\n\r\n");
    assert_eq!(r.status, 200);
    assert_eq!(r.text(), "partial"); // no terminating chunk was sent
    h.stop();
}

#[test]
fn head_request() {
    let h = start_explicit();
    let r = request(h.local_addr(), b"HEAD / HTTP/1.1\r\nHost: t\r\n\r\n");
    assert_eq!(r.status, 200);
    assert!(r.head.contains("Content-Length: 4"));
    assert!(r.body.is_empty());
    h.stop();
}

#[test]
fn ambient_server() {
    let h = HttpServer::bind(test_options()).unwrap().start_ambient(|| {
        let name = Request::query("name");
        if Request::path() == "/hi" {
            Response::write(format!("hi {name}"));
        } else {
            Response::set_status_code(404);
        }
    });
    let r = request(h.local_addr(), b"GET /hi?name=Bo HTTP/1.1\r\nHost: t\r\n\r\n");
    assert_eq!(r.text(), "hi Bo");
    let r = request(h.local_addr(), b"GET /x HTTP/1.1\r\nHost: t\r\n\r\n");
    assert_eq!(r.status, 404);
    h.stop();
}

#[test]
fn static_files_etag_and_range() {
    let dir = std::env::temp_dir().join(format!("rusthttp-static-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("css")).unwrap();
    std::fs::write(dir.join("css").join("site.css"), b"0123456789").unwrap();

    let mut o = test_options();
    o.static_root = Some(dir.clone());
    let h = HttpServer::bind(o).unwrap().start(app);
    let addr = h.local_addr();

    let r = request(addr, b"GET /css/site.css HTTP/1.1\r\nHost: t\r\n\r\n");
    assert_eq!(r.status, 200);
    assert_eq!(r.text(), "0123456789");
    assert!(r.head.contains("Content-Type: text/css"));
    let etag = r
        .head
        .lines()
        .find_map(|l| l.strip_prefix("ETag: "))
        .expect("etag")
        .to_string();

    let raw = format!("GET /css/site.css HTTP/1.1\r\nHost: t\r\nIf-None-Match: {etag}\r\n\r\n");
    assert_eq!(request(addr, raw.as_bytes()).status, 304);

    let r = request(addr, b"GET /css/site.css HTTP/1.1\r\nHost: t\r\nRange: bytes=2-5\r\n\r\n");
    assert_eq!(r.status, 206);
    assert_eq!(r.text(), "2345");
    assert!(r.head.contains("Content-Range: bytes 2-5/10"));

    for (tag, status) in [(etag.as_str(), 206), ("\"stale\"", 200)] {
        let raw = format!("GET /css/site.css HTTP/1.1\r\nHost: t\r\nRange: bytes=2-5\r\nIf-Range: {tag}\r\n\r\n");
        assert_eq!(request(addr, raw.as_bytes()).status, status, "If-Range: {tag}");
    }

    let r = request(addr, b"GET /css/site.css HTTP/1.1\r\nHost: t\r\nRange: bytes=50-\r\n\r\n");
    assert_eq!(r.status, 416);

    // Traversal attempts fall through to the handler (404 here), never to the file system.
    let r = request(addr, b"GET /css/..%2f..%2fsecret HTTP/1.1\r\nHost: t\r\n\r\n");
    assert_eq!(r.status, 404);

    h.stop();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn private_files_cannot_be_reached() {
    let dir = std::env::temp_dir().join(format!("rusthttp-private-{}", std::process::id()));
    for d in ["wwwroot/js", "wwwroot/.git", "wwwroot/.well-known", "app_data"] {
        std::fs::create_dir_all(dir.join(d)).unwrap();
    }
    std::fs::write(dir.join("wwwroot/js/site.js"), "ok").unwrap();
    std::fs::write(dir.join("wwwroot/.well-known/token"), "ok").unwrap();
    for f in ["app_data/config.json", "wwwroot/.env", "wwwroot/.git/config", "wwwroot/js/.hidden.js"] {
        std::fs::write(dir.join(f), "TOP SECRET").unwrap();
    }

    let mut o = test_options();
    o.content_root = dir.clone();
    o.static_root = Some(dir.join("wwwroot"));
    let h = HttpServer::bind(o).unwrap().start(|ctx| {
        // A handler that maps the URL itself must not reach a private folder either.
        let p = ctx.request.path();
        let sent = p.starts_with("/js/") && {
            let file = ctx.request.map_path(&p);
            file.is_file() && ctx.response.transmit_file(file).is_ok()
        };
        if !sent {
            ctx.response.status_code = 404;
        }
    });
    let get = |p: &str| request(h.local_addr(), format!("GET {p} HTTP/1.1\r\nHost: t\r\n\r\n").as_bytes());

    assert_eq!(get("/js/site.js").text(), "ok");
    assert_eq!(get("/.well-known/token").text(), "ok");
    let mut paths: Vec<String> = ["/.env", "/.git/config", "/js/.hidden.js", "/js/%2ehidden.js", "/%2egit/config"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    for up in ["..%2f", "%2e%2e/", "../", "..%5c", "%2e%2e%5c", "..%20/", "...%2f", "%2f..%2f"] {
        paths.push(format!("/js/{up}app_data/config.json"));
        paths.push(format!("/js/{up}{up}app_data/config.json"));
    }
    for p in paths {
        let r = get(&p);
        assert_eq!(r.status, 404, "{p}");
        assert!(!r.text().contains("SECRET"), "{p}");
    }
    h.stop();
    let _ = std::fs::remove_dir_all(dir);
}

#[test]
fn idle_connections_do_not_hold_workers() {
    let mut o = test_options();
    o.workers = 2;
    o.keep_alive_timeout = Duration::from_secs(10);
    o.header_timeout = Duration::from_secs(10);
    let h = HttpServer::bind(o).unwrap().start(app);
    let addr = h.local_addr();

    // 20 connections that never send anything (abandoned / pre-connected).
    let silent: Vec<TcpStream> = (0..20).map(|_| connect(addr)).collect();
    // 5 keep-alive connections that make one request, then sit idle.
    let mut idle = Vec::new();
    for _ in 0..5 {
        let mut s = connect(addr);
        s.write_all(b"GET / HTTP/1.1\r\nHost: t\r\n\r\n").unwrap();
        let mut pending = Vec::new();
        assert_eq!(read_response(&mut s, &mut pending, false).text(), "home");
        idle.push(s);
    }

    // Only 2 workers, 25 open connections: a new request must still be answered at once.
    let t0 = std::time::Instant::now();
    let r = request(addr, b"GET / HTTP/1.1\r\nHost: t\r\n\r\n");
    assert_eq!(r.text(), "home");
    assert!(t0.elapsed() < Duration::from_millis(1000), "took {:?}", t0.elapsed());

    // And an idle keep-alive connection wakes up and is served when it speaks again.
    let mut s = idle.pop().unwrap();
    s.write_all(b"GET / HTTP/1.1\r\nHost: t\r\n\r\n").unwrap();
    let mut pending = Vec::new();
    assert_eq!(read_response(&mut s, &mut pending, false).text(), "home");

    drop(silent);
    h.stop();
}

#[test]
fn blocking_mode_still_works() {
    let mut o = test_options();
    o.park_idle_connections = false;
    let h = HttpServer::bind(o).unwrap().start(app);
    let mut s = connect(h.local_addr());
    let mut pending = Vec::new();
    for _ in 0..3 {
        s.write_all(b"GET / HTTP/1.1\r\nHost: t\r\n\r\n").unwrap();
        assert_eq!(read_response(&mut s, &mut pending, false).text(), "home");
    }
    s.write_all(b"GET / HTTP/1.1\r\nHost: t\r\n\r\nGET /missing HTTP/1.1\r\nHost: t\r\n\r\n")
        .unwrap();
    assert_eq!(read_response(&mut s, &mut pending, false).text(), "home");
    assert_eq!(read_response(&mut s, &mut pending, false).status, 404);
    h.stop();
}

#[test]
fn over_max_connections_gets_503() {
    let mut o = test_options();
    o.max_connections = 2;
    let h = HttpServer::bind(o).unwrap().start(app);
    let addr = h.local_addr();
    let _a = connect(addr);
    let _b = connect(addr);
    std::thread::sleep(Duration::from_millis(100)); // let the acceptor count them
    let r = request(addr, b"GET / HTTP/1.1\r\nHost: t\r\n\r\n");
    assert_eq!(r.status, 503);
    h.stop();
}

#[test]
fn slow_header_gets_408() {
    let mut o = test_options();
    o.header_timeout = Duration::from_millis(300);
    let h = HttpServer::bind(o).unwrap().start(app);
    let mut s = connect(h.local_addr());
    s.write_all(b"GET / HTTP/1.1\r\nHost: t\r\n").unwrap(); // never finishes
    let mut pending = Vec::new();
    let r = read_response(&mut s, &mut pending, false);
    assert_eq!(r.status, 408);
    h.stop();
}
