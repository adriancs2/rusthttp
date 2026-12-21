//! Resumable HTTP/1.1 request-head parser (RFC 9112).
//!
//! Call [`parse_head`] with everything received so far. It returns
//! [`ParseOutcome::Incomplete`] until the blank line arrives, then either a validated
//! [`HttpRequestHead`] plus the number of bytes consumed, or an error carrying the status
//! code the server should answer with.

use super::chars::{is_field_value_byte, is_target_byte, is_token, is_valid_host, latin1, trim_ows};
use super::headers::HttpHeaders;

/// Limits and strictness options applied while parsing.
#[derive(Debug, Clone)]
pub struct ParserOptions {
    /// Largest accepted request head (request line + headers). Larger → 431.
    pub max_head_bytes: usize,
    /// Longest accepted request target. Longer → 414.
    pub max_target_bytes: usize,
    /// Most header fields accepted. More → 431.
    pub max_headers: usize,
    /// Reject HTTP/1.1 requests without a `Host` header (RFC 9112 §3.2).
    pub require_host: bool,
    /// Accept a bare LF as a line terminator. Off by default (strict CRLF guards against smuggling).
    pub allow_bare_lf: bool,
    /// Maximum number of leading empty lines ignored before the request line (RFC 9112 §2.2).
    pub max_empty_lines: usize,
}

impl Default for ParserOptions {
    fn default() -> Self {
        Self {
            max_head_bytes: 32 * 1024,
            max_target_bytes: 8 * 1024,
            max_headers: 100,
            require_host: true,
            allow_bare_lf: false,
            max_empty_lines: 8,
        }
    }
}

/// How the request body is framed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BodyKind {
    None,
    ContentLength(u64),
    Chunked,
}

/// A validated request head.
#[derive(Debug, Clone)]
pub struct HttpRequestHead {
    /// Method token, as sent (`GET`, `POST`, …).
    pub method: String,
    /// The raw request target (`/path?query`).
    pub target: String,
    /// The effective host (`example.com:8080`): the authority of an absolute-form target if
    /// present (RFC 9112 §3.2.2), otherwise the `Host` header, otherwise `""`.
    pub host: String,
    /// Raw (still percent-encoded) path part of the target.
    pub path: String,
    /// Raw query string, without the `?`.
    pub query: String,
    /// `0` for HTTP/1.0, `1` for HTTP/1.1.
    pub version_minor: u8,
    pub headers: HttpHeaders,
    /// Whether the client allows the connection to be reused.
    pub keep_alive: bool,
    pub body_kind: BodyKind,
    /// The client sent `Expect: 100-continue`.
    pub expect_continue: bool,
}

impl HttpRequestHead {
    pub fn version(&self) -> &'static str {
        if self.version_minor == 0 {
            "HTTP/1.0"
        } else {
            "HTTP/1.1"
        }
    }
}

/// A rejected request: the status to answer with and a short reason.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParseError {
    pub status: u16,
    pub message: &'static str,
}

#[derive(Debug)]
pub enum ParseOutcome {
    /// More bytes are needed.
    Incomplete,
    /// The head is complete; the body (or the next pipelined request) starts at `consumed`.
    Complete { head: HttpRequestHead, consumed: usize },
    /// The request is malformed or unsupported.
    Error(ParseError),
}

fn err(status: u16, message: &'static str) -> ParseOutcome {
    ParseOutcome::Error(ParseError { status, message })
}

/// Parses a request head from the start of `buf`.
pub fn parse_head(buf: &[u8], opts: &ParserOptions) -> ParseOutcome {
    // RFC 9112 §2.2: ignore leading empty lines, capped to prevent leading-CRLF DoS.
    let mut start = 0;
    let mut empties = 0;
    loop {
        if start >= buf.len() {
            return ParseOutcome::Incomplete;
        }
        match buf[start] {
            b'\r' => {
                if start + 1 >= buf.len() {
                    return ParseOutcome::Incomplete;
                }
                if buf[start + 1] != b'\n' {
                    return err(400, "Bare CR in request head");
                }
                start += 2;
            }
            b'\n' => {
                if !opts.allow_bare_lf {
                    return err(400, "Bare LF in request head");
                }
                start += 1;
            }
            _ => break,
        }
        empties += 1;
        if empties > opts.max_empty_lines {
            return err(400, "Too many empty lines before the request line");
        }
    }

    let available = buf.len() - start;
    let scan_limit = available.min(opts.max_target_bytes + 64);
    let first_lf = match buf[start..start + scan_limit].iter().position(|&b| b == b'\n') {
        Some(rel) => start + rel,
        None => {
            if available > opts.max_target_bytes + 32 {
                return err(414, "URI too long");
            }
            if available > opts.max_head_bytes {
                return err(431, "Request header fields too large");
            }
            return ParseOutcome::Incomplete;
        }
    };

    // Locate the blank line ending the head.
    let max_end = start + opts.max_head_bytes;
    let mut p = first_lf + 1;
    let head_end = loop {
        if p >= buf.len() {
            return if buf.len() > max_end {
                err(431, "Request header fields too large")
            } else {
                ParseOutcome::Incomplete
            };
        }
        match buf[p] {
            b'\n' => {
                if !opts.allow_bare_lf {
                    return err(400, "Bare LF in request head");
                }
                break p + 1;
            }
            b'\r' => {
                if p + 1 >= buf.len() {
                    return if buf.len() > max_end {
                        err(431, "Request header fields too large")
                    } else {
                        ParseOutcome::Incomplete
                    };
                }
                if buf[p + 1] == b'\n' {
                    break p + 2;
                }
                return err(400, "Bare CR in request head");
            }
            _ => {
                let search_end = buf.len().min(max_end);
                if p >= search_end {
                    return err(431, "Request header fields too large");
                }
                match buf[p..search_end].iter().position(|&b| b == b'\n') {
                    Some(rel) => p += rel + 1,
                    None => {
                        return if buf.len() > max_end {
                            err(431, "Request header fields too large")
                        } else {
                            ParseOutcome::Incomplete
                        };
                    }
                }
            }
        }
    };
    if head_end - start > opts.max_head_bytes {
        return err(431, "Request header fields too large");
    }

    if buf[start..head_end].contains(&0) {
        return err(400, "NUL byte in request head");
    }

    // ---- request line -------------------------------------------------------------------
    let req_line_end = match get_line_end(buf, start, first_lf, opts.allow_bare_lf) {
        Ok(e) => e,
        Err(e) => return e,
    };
    let request_line = &buf[start..req_line_end];
    let parts: Vec<&[u8]> = request_line.split(|&b| b == b' ').collect();
    if parts.len() != 3 {
        if request_line.len() > opts.max_target_bytes {
            return err(414, "URI too long");
        }
        return err(400, "Malformed request line");
    }
    let (m, t, v) = (parts[0], parts[1], parts[2]);
    if !is_token(m) {
        return err(400, "Invalid method");
    }
    if t.is_empty() {
        return err(400, "Empty request target");
    }
    if t.len() > opts.max_target_bytes {
        return err(414, "URI too long");
    }
    if !t.iter().all(|&b| is_target_byte(b)) {
        return err(400, "Invalid character in request target");
    }
    if t.contains(&b'#') {
        return err(400, "Fragment in request target");
    }
    let well_formed = v.len() == 8
        && v.starts_with(b"HTTP/")
        && v[5].is_ascii_digit()
        && v[6] == b'.'
        && v[7].is_ascii_digit();
    if !well_formed {
        return err(400, "Malformed HTTP version");
    }
    // RFC 9110 §2.5: minor versions are compatible within a major version, so HTTP/1.2+ is
    // handled as HTTP/1.1, the highest minor version this server implements.
    let version_minor = match (v[5], v[7]) {
        (b'1', b'0') => 0,
        (b'1', _) => 1,
        _ => return err(505, "HTTP version not supported"),
    };

    let method = latin1(m);
    let target = latin1(t);
    // `target_authority` is set for absolute-form only (RFC 9112 §3.2.2).
    let mut target_authority: Option<String> = None;
    let (path, query) = if target == "*" {
        if method != "OPTIONS" {
            return err(400, "Asterisk target is only valid for OPTIONS");
        }
        ("*".to_string(), String::new())
    } else if target.starts_with('/') {
        split_target(&target)
    } else if let Some(rest) = strip_scheme(&target) {
        // absolute-form: http://host/path?query
        let end = rest.find(['/', '?']).unwrap_or(rest.len());
        let authority = &rest[..end];
        if authority.is_empty() || authority.contains('@') {
            return err(400, "Invalid authority in absolute-form target");
        }
        target_authority = Some(authority.to_string());
        let rest = &rest[end..];
        if rest.starts_with('/') {
            split_target(rest)
        } else if let Some(q) = rest.strip_prefix('?') {
            ("/".to_string(), q.to_string())
        } else {
            ("/".to_string(), String::new())
        }
    } else if method == "CONNECT" {
        return err(501, "CONNECT is not supported");
    } else {
        return err(400, "Invalid request target");
    };

    // ---- header fields ------------------------------------------------------------------
    let mut headers = HttpHeaders::new();
    let mut line_start = first_lf + 1;
    loop {
        let lf = match buf[line_start..head_end].iter().position(|&b| b == b'\n') {
            Some(rel) => line_start + rel,
            None => return err(400, "Malformed header block"),
        };
        let line_end = match get_line_end(buf, line_start, lf, opts.allow_bare_lf) {
            Ok(e) => e,
            Err(e) => return e,
        };
        if line_end == line_start {
            break; // blank line
        }
        let line = &buf[line_start..line_end];
        if line[0] == b' ' || line[0] == b'\t' {
            return err(400, "Obsolete line folding is not allowed");
        }
        let colon = match line.iter().position(|&b| b == b':') {
            Some(c) => c,
            None => return err(400, "Malformed header line"),
        };
        let name = &line[..colon];
        if !is_token(name) {
            // Also rejects whitespace between the name and the colon (RFC 9112 §5.1).
            return err(400, "Invalid header name");
        }
        let value = trim_ows(&line[colon + 1..]);
        if !value.iter().all(|&b| is_field_value_byte(b)) {
            return err(400, "Invalid header value");
        }
        if headers.len() >= opts.max_headers {
            return err(431, "Too many header fields");
        }
        headers.add(latin1(name), latin1(value));
        line_start = lf + 1;
    }

    // ---- Host ---------------------------------------------------------------------------
    let host_count = headers.get_all("host").count();
    if host_count > 1 {
        return err(400, "Multiple Host headers");
    }
    if version_minor == 1 && opts.require_host && host_count == 0 {
        return err(400, "Missing Host header");
    }
    // §3.2.2: with an absolute-form target, the host in the target wins and the received Host
    // header is ignored. Replace it, so every reader of "Host" sees the same value.
    let host = match target_authority {
        Some(authority) => {
            headers.set("Host", authority.clone());
            authority
        }
        None => headers.get("host").unwrap_or("").to_string(),
    };
    if !is_valid_host(&host) {
        return err(400, "Invalid Host header");
    }

    // ---- body framing (request smuggling rules, RFC 9112 §6) ----------------------------
    let has_te = headers.contains("transfer-encoding");
    let codings: Vec<String> = headers
        .get_all("transfer-encoding")
        .flat_map(|v| v.split(','))
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    let lengths: Vec<&str> = headers
        .get_all("content-length")
        .flat_map(|v| v.split(','))
        .map(str::trim)
        .collect();

    let body_kind = if has_te {
        if !lengths.is_empty() {
            return err(400, "Both Transfer-Encoding and Content-Length present");
        }
        if version_minor == 0 {
            return err(400, "Transfer-Encoding is not allowed in HTTP/1.0");
        }
        if codings.last().map(String::as_str) != Some("chunked") {
            return err(400, "chunked is not the final transfer coding");
        }
        if codings[..codings.len() - 1].iter().any(|c| c == "chunked") {
            return err(400, "chunked applied more than once");
        }
        if codings.len() > 1 {
            return err(501, "Unsupported transfer coding");
        }
        BodyKind::Chunked
    } else if !lengths.is_empty() {
        let first = lengths[0];
        if first.is_empty() || first.len() > 19 || !first.bytes().all(|b| b.is_ascii_digit()) {
            return err(400, "Invalid Content-Length");
        }
        if lengths.iter().any(|v| *v != first) {
            return err(400, "Conflicting Content-Length values");
        }
        match first.parse::<u64>() {
            Ok(0) => BodyKind::None,
            Ok(n) => BodyKind::ContentLength(n),
            Err(_) => return err(400, "Invalid Content-Length"),
        }
    } else {
        BodyKind::None
    };

    // ---- connection management ----------------------------------------------------------
    let tokens: Vec<String> = headers
        .get_all("connection")
        .flat_map(|v| v.split(','))
        .map(|s| s.trim().to_ascii_lowercase())
        .collect();
    let keep_alive = if tokens.iter().any(|t| t == "close") {
        false
    } else if version_minor == 1 {
        true
    } else {
        tokens.iter().any(|t| t == "keep-alive")
    };

    let mut expect_continue = false;
    if let Some(e) = headers.get("expect") {
        if e.trim().eq_ignore_ascii_case("100-continue") {
            expect_continue = version_minor == 1;
        } else {
            return err(417, "Expectation failed");
        }
    }

    ParseOutcome::Complete {
        head: HttpRequestHead {
            method,
            target,
            host,
            path,
            query,
            version_minor,
            headers,
            keep_alive,
            body_kind,
            expect_continue,
        },
        consumed: head_end,
    }
}

fn get_line_end(buf: &[u8], line_start: usize, lf: usize, allow_bare_lf: bool) -> Result<usize, ParseOutcome> {
    let line_end = if lf > line_start && buf[lf - 1] == b'\r' {
        lf - 1
    } else if allow_bare_lf {
        lf
    } else {
        return Err(err(400, "Bare LF in request head"));
    };
    if buf[line_start..line_end].contains(&b'\r') {
        return Err(err(400, "Bare CR in request head"));
    }
    Ok(line_end)
}

fn split_target(t: &str) -> (String, String) {
    match t.find('?') {
        Some(i) => (t[..i].to_string(), t[i + 1..].to_string()),
        None => (t.to_string(), String::new()),
    }
}

fn strip_scheme(t: &str) -> Option<&str> {
    let lower = t.get(..8).map(|s| s.to_ascii_lowercase()).unwrap_or_default();
    if lower.starts_with("http://") {
        Some(&t[7..])
    } else if lower.starts_with("https://") {
        Some(&t[8..])
    } else {
        None
    }
}
