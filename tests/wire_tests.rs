//! Tier 1: parser and chunked decoder.

use rusthttp::wire::{parse_head, BodyKind, ChunkedDecoder, ParseOutcome, ParserOptions};

fn opts() -> ParserOptions {
    ParserOptions::default()
}

fn complete(raw: &[u8]) -> (rusthttp::wire::HttpRequestHead, usize) {
    match parse_head(raw, &opts()) {
        ParseOutcome::Complete { head, consumed } => (head, consumed),
        other => panic!("expected Complete, got {other:?}"),
    }
}

fn status(raw: &[u8]) -> u16 {
    match parse_head(raw, &opts()) {
        ParseOutcome::Error(e) => e.status,
        other => panic!("expected Error, got {other:?}"),
    }
}

#[test]
fn parses_simple_get() {
    let raw = b"GET /a/b?x=1&y=two HTTP/1.1\r\nHost: example\r\nUser-Agent: t\r\n\r\n";
    let (h, consumed) = complete(raw);
    assert_eq!(h.method, "GET");
    assert_eq!(h.path, "/a/b");
    assert_eq!(h.query, "x=1&y=two");
    assert_eq!(h.version_minor, 1);
    assert!(h.keep_alive);
    assert_eq!(h.body_kind, BodyKind::None);
    assert_eq!(h.headers.get("user-agent"), Some("t"));
    assert_eq!(consumed, raw.len());
}

#[test]
fn incomplete_until_blank_line() {
    let raw = b"GET / HTTP/1.1\r\nHost: x\r\n";
    assert!(matches!(parse_head(raw, &opts()), ParseOutcome::Incomplete));
}

#[test]
fn consumed_stops_at_body_for_pipelining() {
    let raw = b"POST /p HTTP/1.1\r\nHost: x\r\nContent-Length: 3\r\n\r\nabcGET / HTTP/1.1\r\n";
    let (h, consumed) = complete(raw);
    assert_eq!(h.body_kind, BodyKind::ContentLength(3));
    assert_eq!(&raw[consumed..consumed + 3], b"abc");
}

#[test]
fn http10_keep_alive_rules() {
    let (h, _) = complete(b"GET / HTTP/1.0\r\n\r\n");
    assert!(!h.keep_alive);
    let (h, _) = complete(b"GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n");
    assert!(h.keep_alive);
    let (h, _) = complete(b"GET / HTTP/1.1\r\nHost: x\r\nConnection: close\r\n\r\n");
    assert!(!h.keep_alive);
}

#[test]
fn absolute_form_target() {
    let (h, _) = complete(b"GET http://example.com/x/y?q=1 HTTP/1.1\r\nHost: example.com\r\n\r\n");
    assert_eq!(h.path, "/x/y");
    assert_eq!(h.query, "q=1");
    assert_eq!(h.host, "example.com");
}

#[test]
fn absolute_form_host_overrides_host_header() {
    // RFC 9112 §3.2.2: the target's host wins; the received Host header is ignored.
    let (h, _) = complete(b"GET http://real.example:8080/p HTTP/1.1\r\nHost: spoofed.example\r\n\r\n");
    assert_eq!(h.host, "real.example:8080");
    assert_eq!(h.headers.get("host"), Some("real.example:8080"));
    assert_eq!(h.headers.get_all("host").count(), 1);

    // Query directly after the authority, uppercase scheme.
    let (h, _) = complete(b"GET HTTP://a.example?x=1 HTTP/1.1\r\nHost: b\r\n\r\n");
    assert_eq!(h.host, "a.example");
    assert_eq!(h.path, "/");
    assert_eq!(h.query, "x=1");

    // Deprecated userinfo (@) in absolute-form is rejected (RFC 9110 §4.2.4).
    assert_eq!(status(b"GET http://user:pw@a.example/p HTTP/1.1\r\nHost: b\r\n\r\n"), 400);

    // An empty host is invalid; HTTP/1.1 still requires a Host header.
    assert_eq!(status(b"GET http:///p HTTP/1.1\r\nHost: x\r\n\r\n"), 400);
    assert_eq!(status(b"GET http://a.example/p HTTP/1.1\r\n\r\n"), 400);
}

#[test]
fn origin_form_host_comes_from_header() {
    let (h, _) = complete(b"GET /p HTTP/1.1\r\nHost: site.example\r\n\r\n");
    assert_eq!(h.host, "site.example");
    let (h, _) = complete(b"GET /p HTTP/1.0\r\n\r\n");
    assert_eq!(h.host, "");
}

#[test]
fn rejects_bare_lf_and_bare_cr() {
    assert_eq!(status(b"GET / HTTP/1.1\nHost: x\r\n\r\n"), 400);
    assert_eq!(status(b"GET / HTTP/1.1\r\nHost: x\rY: z\r\n\r\n"), 400);
}

#[test]
fn rejects_obs_fold() {
    assert_eq!(status(b"GET / HTTP/1.1\r\nHost: x\r\nX-A: 1\r\n  continued\r\n\r\n"), 400);
}

#[test]
fn rejects_space_before_colon() {
    assert_eq!(status(b"GET / HTTP/1.1\r\nHost : x\r\n\r\n"), 400);
}

#[test]
fn smuggling_te_and_cl_together() {
    assert_eq!(
        status(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\nTransfer-Encoding: chunked\r\n\r\n"),
        400
    );
}

#[test]
fn conflicting_content_lengths() {
    assert_eq!(status(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 5\r\nContent-Length: 6\r\n\r\n"), 400);
    let (h, _) = complete(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 5, 5\r\n\r\n");
    assert_eq!(h.body_kind, BodyKind::ContentLength(5));
    assert_eq!(status(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: -1\r\n\r\n"), 400);
}

#[test]
fn transfer_coding_status_codes() {
    let te = |v: &str| {
        let raw = format!("POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: {v}\r\n\r\n");
        status(raw.as_bytes())
    };
    // RFC 9112 §6.3 rule 4: chunked not final → length unknown → 400.
    assert_eq!(te("gzip"), 400);
    assert_eq!(te("chunked, gzip"), 400);
    // §6.1: chunked more than once → 400.
    assert_eq!(te("chunked, chunked"), 400);
    // Valid framing, unsupported coding before chunked → 501.
    assert_eq!(te("gzip, chunked"), 501);
    // Several header lines are combined in order.
    assert_eq!(
        status(b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: chunked\r\nTransfer-Encoding: gzip\r\n\r\n"),
        400
    );
    // TE in HTTP/1.0 is treated as faulty.
    assert_eq!(status(b"POST / HTTP/1.0\r\nTransfer-Encoding: chunked\r\n\r\n"), 400);
    // Case-insensitive coding name.
    let (h, _) = complete(b"POST / HTTP/1.1\r\nHost: x\r\nTransfer-Encoding: Chunked\r\n\r\n");
    assert_eq!(h.body_kind, BodyKind::Chunked);
}

#[test]
fn host_rules() {
    assert_eq!(status(b"GET / HTTP/1.1\r\n\r\n"), 400);
    assert_eq!(status(b"GET / HTTP/1.1\r\nHost: a\r\nHost: b\r\n\r\n"), 400);
}

#[test]
fn version_handling() {
    // RFC 9110 §2.5: higher HTTP/1 minor versions are handled as HTTP/1.1.
    for v in ["HTTP/1.2", "HTTP/1.9"] {
        let raw = format!("GET / {v}\r\nHost: x\r\n\r\n");
        let (h, _) = complete(raw.as_bytes());
        assert_eq!(h.version_minor, 1, "{v}");
        assert!(h.keep_alive, "{v}");
    }
    // A later minor version still has to follow HTTP/1.1 rules (Host required).
    assert_eq!(status(b"GET / HTTP/1.2\r\n\r\n"), 400);
    // Other major versions are unsupported.
    assert_eq!(status(b"GET / HTTP/2.0\r\nHost: x\r\n\r\n"), 505);
    assert_eq!(status(b"GET / HTTP/0.9\r\nHost: x\r\n\r\n"), 505);
    // Malformed version strings.
    assert_eq!(status(b"GET / HTTX/1.1\r\nHost: x\r\n\r\n"), 400);
    assert_eq!(status(b"GET / HTTP/1.10\r\nHost: x\r\n\r\n"), 400);
    assert_eq!(status(b"GET / HTTP/1\r\nHost: x\r\n\r\n"), 400);
}

#[test]
fn size_limits() {
    let long = format!("GET /{} HTTP/1.1\r\nHost: x\r\n\r\n", "a".repeat(9000));
    assert_eq!(status(long.as_bytes()), 414);
    let big = format!("GET / HTTP/1.1\r\nHost: x\r\nX-Big: {}\r\n\r\n", "b".repeat(40_000));
    assert_eq!(status(big.as_bytes()), 431);
    let pending = format!("GET / HTTP/1.1\r\nX: {}", "c".repeat(40_000));
    assert_eq!(status(pending.as_bytes()), 431);
}

#[test]
fn expect_header() {
    let (h, _) = complete(b"POST / HTTP/1.1\r\nHost: x\r\nContent-Length: 1\r\nExpect: 100-continue\r\n\r\n");
    assert!(h.expect_continue);
    assert_eq!(status(b"POST / HTTP/1.1\r\nHost: x\r\nExpect: something\r\n\r\n"), 417);
}

#[test]
fn leading_empty_lines_are_ignored_up_to_limit() {
    let (h, _) = complete(b"\r\n\r\nGET / HTTP/1.1\r\nHost: x\r\n\r\n");
    assert_eq!(h.method, "GET");
    // More than 8 leading empty lines are rejected (leading-CRLF DoS protection).
    assert_eq!(
        status(b"\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\n\r\nGET / HTTP/1.1\r\nHost: x\r\n\r\n"),
        400
    );
}

#[test]
fn strict_rfc9112_edge_cases() {
    // Fragment '#' in request target is rejected.
    assert_eq!(status(b"GET /a#frag HTTP/1.1\r\nHost: x\r\n\r\n"), 400);
    // Invalid Host header characters are rejected; IPv6 literal is accepted.
    assert_eq!(status(b"GET / HTTP/1.1\r\nHost: bad host\r\n\r\n"), 400);
    assert_eq!(status(b"GET / HTTP/1.1\r\nHost: a/b\r\n\r\n"), 400);
    assert_eq!(status(b"GET / HTTP/1.1\r\nHost: a@b\r\n\r\n"), 400);
    let (h, _) = complete(b"GET / HTTP/1.1\r\nHost: [::1]:8080\r\n\r\n");
    assert_eq!(h.host, "[::1]:8080");
    // CONNECT returns 501 Not Implemented.
    assert_eq!(status(b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\n"), 501);
    // Optional allow_bare_lf switch (strict false by default).
    let mut lenient = opts();
    lenient.allow_bare_lf = true;
    match parse_head(b"GET / HTTP/1.1\nHost: x\n\n", &lenient) {
        ParseOutcome::Complete { head, .. } => assert_eq!(head.host, "x"),
        other => panic!("expected Complete with allow_bare_lf, got {other:?}"),
    }
    // Response header safety rejects control chars (< 0x20 except HTAB) and 0x7F.
    assert!(rusthttp::wire::writer::is_valid_header_value("ok\tvalue"));
    assert!(!rusthttp::wire::writer::is_valid_header_value("bad\x01val"));
    assert!(!rusthttp::wire::writer::is_valid_header_value("bad\x7fval"));
}

// ---- chunked ------------------------------------------------------------------------------

const CHUNKED: &[u8] = b"7\r\npart 1\n\r\n7;ext=1\r\npart 2\n\r\n0\r\nX-Trailer: yes\r\n\r\nNEXT";

#[test]
fn chunked_decodes_whole_body_and_stops_at_end() {
    let mut d = ChunkedDecoder::new();
    let mut out = Vec::new();
    let used = d.feed(CHUNKED, &mut out).unwrap();
    assert!(d.is_done());
    assert_eq!(out, b"part 1\npart 2\n");
    assert_eq!(&CHUNKED[used..], b"NEXT");
}

#[test]
fn chunked_decodes_byte_by_byte() {
    let mut d = ChunkedDecoder::new();
    let mut out = Vec::new();
    let body = &CHUNKED[..CHUNKED.len() - 4];
    for b in body {
        let used = d.feed(std::slice::from_ref(b), &mut out).unwrap();
        assert_eq!(used, 1);
    }
    assert!(d.is_done());
    assert_eq!(out, b"part 1\npart 2\n");
}

#[test]
fn chunked_rejects_malformed() {
    let mut out = Vec::new();
    assert!(ChunkedDecoder::new().feed(b"zz\r\n", &mut out).is_err());
    assert!(ChunkedDecoder::new().feed(b"3\r\nabcX", &mut out).is_err());
    assert!(ChunkedDecoder::new().feed(b"3\nabc", &mut out).is_err());
    assert!(ChunkedDecoder::new().feed(b"ffffffffffffffffff\r\n", &mut out).is_err());
    // Control char in chunk extension and invalid trailer field.
    assert!(ChunkedDecoder::new().feed(b"5;a\x01\r\n", &mut out).is_err());
    assert!(ChunkedDecoder::new().feed(b"0\r\nBad Trailer\x01\r\n\r\n", &mut out).is_err());
}

#[test]
fn http_date_format() {
    use std::time::{Duration, UNIX_EPOCH};
    assert_eq!(rusthttp::wire::http_date(UNIX_EPOCH), "Thu, 01 Jan 1970 00:00:00 GMT");
    let t = UNIX_EPOCH + Duration::from_secs(784_111_777);
    assert_eq!(rusthttp::wire::http_date(t), "Sun, 06 Nov 1994 08:49:37 GMT");
}
