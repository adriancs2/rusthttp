//! Response-head serialisation.

use super::chars::is_token;
use super::headers::HttpHeaders;

/// Standard reason phrase for a status code ("" when unknown).
pub fn reason_phrase(code: u16) -> &'static str {
    match code {
        100 => "Continue",
        101 => "Switching Protocols",
        200 => "OK",
        201 => "Created",
        202 => "Accepted",
        204 => "No Content",
        206 => "Partial Content",
        301 => "Moved Permanently",
        302 => "Found",
        303 => "See Other",
        304 => "Not Modified",
        307 => "Temporary Redirect",
        308 => "Permanent Redirect",
        400 => "Bad Request",
        401 => "Unauthorized",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        411 => "Length Required",
        413 => "Content Too Large",
        414 => "URI Too Long",
        415 => "Unsupported Media Type",
        416 => "Range Not Satisfiable",
        417 => "Expectation Failed",
        429 => "Too Many Requests",
        431 => "Request Header Fields Too Large",
        500 => "Internal Server Error",
        501 => "Not Implemented",
        502 => "Bad Gateway",
        503 => "Service Unavailable",
        505 => "HTTP Version Not Supported",
        _ => "",
    }
}

pub fn is_valid_header_name(name: &str) -> bool {
    is_token(name.as_bytes())
}

/// Rejects CR, LF and NUL, the characters that would allow header injection.
pub fn is_valid_header_value(value: &str) -> bool {
    !value.bytes().any(|b| b == b'\r' || b == b'\n' || b == 0)
}

/// Writes `HTTP/1.1 <status> <reason>`, the headers and the blank line.
///
/// Header fields with an invalid name or value are skipped, so user input placed in a header
/// can never split the response.
pub fn write_head(out: &mut Vec<u8>, status: u16, reason: &str, headers: &HttpHeaders) {
    let reason = if is_valid_header_value(reason) { reason } else { "" };
    out.extend_from_slice(format!("HTTP/1.1 {status} {reason}\r\n").as_bytes());
    for (name, value) in headers.iter() {
        if is_valid_header_name(name) && is_valid_header_value(value) {
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(value.as_bytes());
            out.extend_from_slice(b"\r\n");
        }
    }
    out.extend_from_slice(b"\r\n");
}

/// A complete small plain-text response, used for protocol-level errors.
pub fn simple_response(status: u16, body: &str, close: bool) -> Vec<u8> {
    let mut h = HttpHeaders::new();
    h.add("Content-Type", "text/plain; charset=utf-8");
    h.add("Content-Length", body.len().to_string());
    if close {
        h.add("Connection", "close");
    }
    let mut out = Vec::with_capacity(128 + body.len());
    write_head(&mut out, status, reason_phrase(status), &h);
    out.extend_from_slice(body.as_bytes());
    out
}
