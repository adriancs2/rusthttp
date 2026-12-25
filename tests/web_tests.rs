//! Tier 2: request/response objects, fully in memory (no sockets).

use rusthttp::{ambient, HttpContext, HttpCookie, HttpRequest, Request, Response, SameSite};

fn split_response(text: &str) -> (&str, &str) {
    text.split_once("\r\n\r\n").expect("no header/body separator")
}

#[test]
fn query_string_is_decoded() {
    let req = HttpRequest::parse(b"GET /s?q=rust+http&x=%E2%9C%93&empty HTTP/1.1\r\n\r\n").unwrap();
    assert_eq!(&req.query_string()["q"], "rust http");
    assert_eq!(&req.query_string()["x"], "✓");
    assert!(req.query_string().contains("empty"));
    assert_eq!(&req.query_string()["missing"], "");
}

#[test]
fn request_host() {
    let req = HttpRequest::parse(b"GET http://proxy-target.example/x HTTP/1.1\r\nHost: other\r\n\r\n").unwrap();
    assert_eq!(req.host(), "proxy-target.example");
    assert_eq!(req.header("host"), Some("proxy-target.example"));
    let (mut ctx, _out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\nHost: site.example\r\n\r\n").unwrap();
    assert_eq!(ambient::enter(&mut ctx, Request::host), "site.example");
}

#[test]
fn path_is_decoded_but_plus_kept() {
    let req = HttpRequest::parse(b"GET /my%20doc+1.txt HTTP/1.1\r\n\r\n").unwrap();
    assert_eq!(req.path(), "/my doc+1.txt");
    assert_eq!(req.raw_path(), "/my%20doc+1.txt");
}

#[test]
fn urlencoded_form_post() {
    let body = "name=Jane+Doe&tel=0123&tag=a&tag=b";
    let raw = format!(
        "POST /signup HTTP/1.1\r\nContent-Type: application/x-www-form-urlencoded\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    );
    let req = HttpRequest::parse(raw.as_bytes()).unwrap();
    assert_eq!(&req.form()["name"], "Jane Doe");
    assert_eq!(&req.form()["tel"], "0123");
    assert_eq!(req.form().get_values("tag"), vec!["a", "b"]);
    assert!(req.files().is_empty());
}

#[test]
fn form_is_empty_for_json_body() {
    let raw = b"POST / HTTP/1.1\r\nContent-Type: application/json\r\nContent-Length: 9\r\n\r\n{\"a\":\"b\"}";
    let req = HttpRequest::parse(raw).unwrap();
    assert!(req.form().is_empty());
    assert_eq!(req.body_text(), "{\"a\":\"b\"}");
}

fn multipart_request() -> Vec<u8> {
    let b = "----rusthttpBoundary42";
    let body = format!(
        "--{b}\r\n\
         Content-Disposition: form-data; name=\"title\"\r\n\r\n\
         My holiday\r\n\
         --{b}\r\n\
         Content-Disposition: form-data; name=\"file\"; filename=\"C:\\\\photos\\\\beach; 1.txt\"\r\n\
         Content-Type: text/plain\r\n\r\n\
         line one\r\nline two\r\n\
         --{b}\r\n\
         Content-Disposition: form-data; name=\"empty\"; filename=\"\"\r\n\
         Content-Type: application/octet-stream\r\n\r\n\
         \r\n\
         --{b}--\r\n"
    );
    let mut raw = format!(
        "POST /upload HTTP/1.1\r\nContent-Type: multipart/form-data; boundary={b}\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    raw.extend_from_slice(body.as_bytes());
    raw
}

#[test]
fn multipart_fields_and_files() {
    let req = HttpRequest::parse(&multipart_request()).unwrap();
    assert_eq!(&req.form()["title"], "My holiday");
    let f = req.files().get("file").expect("file part");
    assert_eq!(f.file_name, "C:\\photos\\beach; 1.txt");
    assert_eq!(f.safe_file_name().as_deref(), Some("beach; 1.txt"));
    assert_eq!(f.content_type, "text/plain");
    assert_eq!(f.data, b"line one\r\nline two");
    let empty = req.files().get("empty").expect("empty file part");
    assert_eq!(empty.content_length(), 0);
    assert_eq!(empty.safe_file_name(), None);
}

#[test]
fn chunked_request_body() {
    let raw = b"POST /c HTTP/1.1\r\nTransfer-Encoding: chunked\r\n\r\n5\r\nhello\r\n6\r\n world\r\n0\r\n\r\n";
    let req = HttpRequest::parse(raw).unwrap();
    assert_eq!(req.body_text(), "hello world");
}

#[test]
fn cookies_and_item_precedence() {
    let raw = b"GET /?id=from-query HTTP/1.1\r\nCookie: id=from-cookie; theme=\"dark\"\r\nCookie: lang=en\r\n\r\n";
    let req = HttpRequest::parse(raw).unwrap();
    assert_eq!(req.cookies().get("theme"), Some("dark"));
    assert_eq!(req.cookies().get("lang"), Some("en"));
    assert_eq!(req.item("id"), Some("from-query"));
    assert_eq!(req.item("theme"), Some("dark"));
    assert_eq!(req.item("nope"), None);
}

#[test]
fn map_path_stays_inside_content_root() {
    let req = HttpRequest::parse(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    let root = req.content_root().to_path_buf();
    assert_eq!(req.map_path("~/App_Data/x.db"), root.join("App_Data").join("x.db"));
    assert_eq!(req.map_path("/../../etc/passwd"), root.join("etc").join("passwd"));
    // ".." is dropped, not followed: a public folder cannot lead to a private one.
    assert_eq!(req.map_path("/js/../app_data/x.json"), root.join("js").join("app_data").join("x.json"));
}

#[test]
#[cfg(windows)]
fn map_path_drops_drive_letters_anywhere() {
    let req = HttpRequest::parse(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    let root = req.content_root().to_path_buf();
    // Pushing "D:" onto a PathBuf would replace everything before it.
    for p in ["/js/D:/secret.txt", "~/D:/secret.txt", "/js/D:secret.txt", "D:\\secret.txt", "/js\\D:\\secret.txt"] {
        assert!(req.map_path(p).starts_with(&root), "{p} -> {:?}", req.map_path(p));
    }
}

#[test]
fn managed_headers_are_sent_once() {
    let (mut ctx, out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    ctx.response.cache_control = Some("private".to_string());
    ctx.response.set_header("content-type", "application/json");
    ctx.response.set_header("Cache-Control", "no-store");
    ctx.response.set_header("Server", "mine");
    ctx.response.write("{}");
    assert_eq!(ctx.response.content_type, "application/json");
    ctx.response.complete().unwrap();
    let text = out.text().to_ascii_lowercase();
    for (name, value) in [("content-type", "application/json"), ("cache-control", "no-store"), ("server", "mine")] {
        assert_eq!(text.matches(&format!("\r\n{name}: ")).count(), 1, "{name}: {text}");
        assert!(text.contains(&format!("\r\n{name}: {value}\r\n")), "{name}: {text}");
    }
}

#[test]
fn short_file_closes_the_connection() {
    let file = std::env::temp_dir().join(format!("rusthttp-short-{}", std::process::id()));
    std::fs::write(&file, b"0123456789").unwrap();
    let (mut ctx, _out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    ctx.response.transmit_file(&file).unwrap();
    assert!(ctx.response.keep_alive());
    // Fewer bytes than the announced Content-Length: the client must not wait for the rest.
    let (mut ctx, _out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    ctx.response.transmit_file_range(&file, 0, 100).unwrap();
    assert!(!ctx.response.keep_alive());
    let _ = std::fs::remove_file(file);
}

#[test]
fn buffered_response_uses_content_length() {
    let (mut ctx, out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    ctx.response.write("Hello ");
    ctx.response.write("world");
    ctx.response.complete().unwrap();
    let text = out.text();
    let (head, body) = split_response(&text);
    assert!(head.starts_with("HTTP/1.1 200 OK\r\n"));
    assert!(head.contains("Content-Length: 11"));
    assert!(head.contains("Content-Type: text/html; charset=utf-8"));
    assert!(!head.contains("Transfer-Encoding"));
    assert_eq!(body, "Hello world");
}

#[test]
fn flush_switches_to_chunked() {
    let (mut ctx, out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    ctx.response.write("part 1\n");
    ctx.response.flush().unwrap();
    assert!(ctx.response.headers_written());
    ctx.response.status_code = 500; // too late: headers are already out
    ctx.response.write("part 2\n");
    ctx.response.complete().unwrap();
    let text = out.text();
    let (head, body) = split_response(&text);
    assert!(head.starts_with("HTTP/1.1 200 OK"));
    assert!(head.contains("Transfer-Encoding: chunked"));
    assert_eq!(body, "7\r\npart 1\n\r\n7\r\npart 2\n\r\n0\r\n\r\n");
}

#[test]
fn http10_flush_closes_instead_of_chunking() {
    let (mut ctx, out) = HttpContext::from_raw(b"GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n").unwrap();
    ctx.response.write("a");
    ctx.response.flush().unwrap();
    ctx.response.write("b");
    ctx.response.complete().unwrap();
    let text = out.text();
    let (head, body) = split_response(&text);
    assert!(head.contains("Connection: close"));
    assert!(!head.contains("chunked"));
    assert_eq!(body, "ab");
    assert!(!ctx.response.keep_alive());
}

#[test]
fn redirect_and_cookies() {
    let (mut ctx, out) = HttpContext::from_raw(b"POST /login HTTP/1.1\r\n\r\n").unwrap();
    ctx.response.write("ignored");
    ctx.response.set_cookie(HttpCookie::new("ssid", "abc").with_http_only(true).with_same_site(SameSite::Lax));
    ctx.response.set_cookie(HttpCookie::new("ssid", "def")); // replaces the first
    ctx.response.set_cookie(HttpCookie::new("bad name", "x")); // invalid: dropped
    ctx.response.redirect("/dashboard\r\nX-Injected: 1");
    ctx.response.write("after end: ignored");
    ctx.response.complete().unwrap();
    let text = out.text();
    let (head, body) = split_response(&text);
    assert!(head.starts_with("HTTP/1.1 302 Found"));
    assert!(head.contains("Location: /dashboardX-Injected: 1"));
    assert!(!head.contains("\r\nX-Injected"));
    assert_eq!(head.matches("Set-Cookie:").count(), 1);
    assert!(head.contains("Set-Cookie: ssid=def; Path=/"));
    assert!(body.contains("Object moved"));
    assert!(!body.contains("ignored"));
}

#[test]
fn cookie_value_is_encoded() {
    let c = HttpCookie::new("n", "a b;c").with_max_age(60).with_secure(true);
    assert_eq!(c.to_header_value(), "n=a%20b%3Bc; Path=/; Max-Age=60; Secure");
    let e = HttpCookie::expired("n").to_header_value();
    assert!(e.contains("Max-Age=0") && e.contains("Expires=Thu, 01 Jan 1970 00:00:00 GMT"));
}

#[test]
fn header_injection_is_blocked() {
    let (mut ctx, out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    ctx.response.set_header("X-Ok", "fine");
    ctx.response.set_header("X-Evil", "a\r\nSet-Cookie: pwned=1");
    ctx.response.complete().unwrap();
    let text = out.text();
    assert!(text.contains("X-Ok: fine"));
    assert!(!text.contains("pwned"));
}

#[test]
fn head_request_has_no_body() {
    let (mut ctx, out) = HttpContext::from_raw(b"HEAD / HTTP/1.1\r\n\r\n").unwrap();
    ctx.response.write("12345");
    ctx.response.complete().unwrap();
    let text = out.text();
    let (head, body) = split_response(&text);
    assert!(head.contains("Content-Length: 5"));
    assert_eq!(body, "");
}

#[test]
fn no_content_status_has_no_body_or_length() {
    let (mut ctx, out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    ctx.response.status_code = 204;
    ctx.response.write("should not be sent");
    ctx.response.complete().unwrap();
    let text = out.text();
    let (head, body) = split_response(&text);
    assert!(head.starts_with("HTTP/1.1 204 No Content"));
    assert!(!head.contains("Content-Length"));
    assert_eq!(body, "");
}

// ---- ambient flavour ----------------------------------------------------------------------

#[test]
fn ambient_request_and_response() {
    let (mut ctx, out) = HttpContext::from_raw(b"GET /hi?name=Ann HTTP/1.1\r\nCookie: a=1\r\n\r\n").unwrap();
    assert!(!ambient::is_active());
    ambient::enter(&mut ctx, || {
        assert!(ambient::is_active());
        assert_eq!(Request::path(), "/hi");
        assert_eq!(Request::query("name"), "Ann");
        assert_eq!(Request::cookie("a").as_deref(), Some("1"));
        Response::set_status_code(201);
        Response::write(format!("Hello {}", Request::query("name")));
    });
    assert!(!ambient::is_active());
    assert_eq!(ctx.response.status_code, 201);
    ctx.response.complete().unwrap();
    assert!(out.text().ends_with("Hello Ann"));
}

#[test]
fn ambient_is_invisible_from_spawned_threads() {
    let (mut ctx, _out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    ambient::enter(&mut ctx, || {
        let seen = std::thread::spawn(ambient::is_active).join().unwrap();
        assert!(!seen);
    });
}

#[test]
#[should_panic(expected = "no current HttpContext")]
fn ambient_outside_a_request_panics() {
    let _ = Request::path();
}

#[test]
#[should_panic(expected = "re-entrant ambient access")]
fn ambient_reentrancy_panics() {
    let (mut ctx, _out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\n\r\n").unwrap();
    ambient::enter(&mut ctx, || {
        ambient::with(|_ctx| {
            let _ = Request::path();
        });
    });
}

#[test]
fn ambient_with_lends_the_full_context() {
    let (mut ctx, _out) = HttpContext::from_raw(&multipart_request()).unwrap();
    ambient::enter(&mut ctx, || {
        let size = ambient::with(|c| c.request.files().get("file").map(|f| f.content_length()));
        assert_eq!(size, Some(18));
    });
}
