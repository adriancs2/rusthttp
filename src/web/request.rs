//! `HttpRequest`: everything the client sent, parsed lazily.

use super::collections::NameValueCollection;
use super::cookies::parse_cookie_header;
use super::multipart::{self, FileCollection};
use super::url_encoding::{parse_urlencoded, url_path_decode};
use crate::wire::{
    parse_head, BodyKind, ChunkedDecoder, HttpHeaders, HttpRequestHead, ParseError, ParseOutcome,
    ParserOptions,
};
use std::cell::OnceCell;
use std::net::SocketAddr;
use std::path::{Component, Path, PathBuf};

/// The incoming request.
///
/// The head is parsed by the server before the handler runs and the body is fully read.
/// `query_string()`, `form()`, `files()` and `cookies()` are parsed the first time they are
/// called and cached afterwards.
pub struct HttpRequest {
    head: HttpRequestHead,
    body: Vec<u8>,
    remote_addr: Option<SocketAddr>,
    content_root: PathBuf,
    query: OnceCell<NameValueCollection>,
    form_data: OnceCell<(NameValueCollection, FileCollection)>,
    cookies: OnceCell<NameValueCollection>,
}

impl HttpRequest {
    pub fn new(
        head: HttpRequestHead,
        body: Vec<u8>,
        remote_addr: Option<SocketAddr>,
        content_root: PathBuf,
    ) -> Self {
        Self {
            head,
            body,
            remote_addr,
            content_root,
            query: OnceCell::new(),
            form_data: OnceCell::new(),
            cookies: OnceCell::new(),
        }
    }

    /// Builds a request from raw HTTP bytes, without a socket. Handy in tests.
    ///
    /// `Host` is not required here, and the body is taken from `Content-Length` or decoded
    /// from chunked framing.
    pub fn parse(raw: &[u8]) -> Result<HttpRequest, ParseError> {
        let opts = ParserOptions {
            require_host: false,
            ..Default::default()
        };
        let (head, consumed) = match parse_head(raw, &opts) {
            ParseOutcome::Complete { head, consumed } => (head, consumed),
            ParseOutcome::Error(e) => return Err(e),
            ParseOutcome::Incomplete => {
                return Err(ParseError { status: 400, message: "Incomplete request head" })
            }
        };
        let rest = &raw[consumed..];
        let incomplete = ParseError { status: 400, message: "Incomplete request body" };
        let body = match head.body_kind {
            BodyKind::None => Vec::new(),
            BodyKind::ContentLength(n) => {
                let n = n as usize;
                if rest.len() < n {
                    return Err(incomplete);
                }
                rest[..n].to_vec()
            }
            BodyKind::Chunked => {
                let mut dec = ChunkedDecoder::new();
                let mut out = Vec::new();
                dec.feed(rest, &mut out)
                    .map_err(|m| ParseError { status: 400, message: m })?;
                if !dec.is_done() {
                    return Err(incomplete);
                }
                out
            }
        };
        let root = std::env::current_dir().unwrap_or_default();
        Ok(HttpRequest::new(head, body, None, root))
    }

    /// The parsed request head (method, target, version, headers, framing).
    pub fn head(&self) -> &HttpRequestHead {
        &self.head
    }

    /// `GET`, `POST`, …
    pub fn http_method(&self) -> &str {
        &self.head.method
    }

    pub fn is_get(&self) -> bool {
        self.head.method == "GET"
    }

    pub fn is_post(&self) -> bool {
        self.head.method == "POST"
    }

    pub fn is_head(&self) -> bool {
        self.head.method == "HEAD"
    }

    /// The request target exactly as sent: `/search?q=rust%20http`.
    pub fn raw_url(&self) -> &str {
        &self.head.target
    }

    /// The path, still percent-encoded: `/files/my%20doc.txt`.
    pub fn raw_path(&self) -> &str {
        &self.head.path
    }

    /// The host the request is addressed to, e.g. `example.com:8080`.
    ///
    /// Taken from the target when the client sent an absolute URL (as proxies do), otherwise
    /// from the `Host` header. `""` when neither is present (HTTP/1.0 without `Host`).
    pub fn host(&self) -> &str {
        &self.head.host
    }

    /// The decoded path: `/files/my doc.txt`.
    pub fn path(&self) -> String {
        url_path_decode(&self.head.path)
    }

    /// The raw query string, without `?`.
    pub fn query_string_raw(&self) -> &str {
        &self.head.query
    }

    /// Decoded query-string values.
    pub fn query_string(&self) -> &NameValueCollection {
        self.query.get_or_init(|| parse_urlencoded(&self.head.query))
    }

    /// Decoded form fields from an `application/x-www-form-urlencoded` or
    /// `multipart/form-data` body. Empty for any other content type.
    pub fn form(&self) -> &NameValueCollection {
        &self.form_data().0
    }

    /// Uploaded files from a `multipart/form-data` body.
    pub fn files(&self) -> &FileCollection {
        &self.form_data().1
    }

    fn form_data(&self) -> &(NameValueCollection, FileCollection) {
        self.form_data.get_or_init(|| {
            let mut form = NameValueCollection::new();
            let mut files = FileCollection::new();
            let ct = self.content_type();
            let mime = ct.split(';').next().unwrap_or("").trim();
            if mime.eq_ignore_ascii_case("application/x-www-form-urlencoded") {
                form = parse_urlencoded(&String::from_utf8_lossy(&self.body));
            } else if let Some(boundary) = multipart::boundary_from_content_type(ct) {
                // A malformed body yields whatever parts were read before the error.
                let _ = multipart::parse(&self.body, &boundary, &mut form, &mut files);
            }
            (form, files)
        })
    }

    /// Cookies sent by the client.
    pub fn cookies(&self) -> &NameValueCollection {
        self.cookies.get_or_init(|| {
            let mut c = NameValueCollection::new();
            for h in self.head.headers.get_all("cookie") {
                parse_cookie_header(h, &mut c);
            }
            c
        })
    }

    pub fn headers(&self) -> &HttpHeaders {
        &self.head.headers
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.head.headers.get(name)
    }

    /// The `Content-Type` header, or `""`.
    pub fn content_type(&self) -> &str {
        self.header("content-type").unwrap_or("")
    }

    /// Length of the received body in bytes.
    pub fn content_length(&self) -> usize {
        self.body.len()
    }

    pub fn body_bytes(&self) -> &[u8] {
        &self.body
    }

    /// The body as UTF-8 text (invalid sequences replaced).
    pub fn body_text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }

    /// Looks `key` up in the query string, then the form, then cookies.
    pub fn item(&self, key: &str) -> Option<&str> {
        self.query_string()
            .get(key)
            .or_else(|| self.form().get(key))
            .or_else(|| self.cookies().get(key))
    }

    pub fn remote_addr(&self) -> Option<SocketAddr> {
        self.remote_addr
    }

    /// The client IP address, or `""` when unknown (in-memory requests).
    pub fn user_host_address(&self) -> String {
        self.remote_addr.map(|a| a.ip().to_string()).unwrap_or_default()
    }

    pub fn user_agent(&self) -> &str {
        self.header("user-agent").unwrap_or("")
    }

    pub fn url_referrer(&self) -> Option<&str> {
        self.header("referer")
    }

    pub fn keep_alive(&self) -> bool {
        self.head.keep_alive
    }

    pub fn content_root(&self) -> &Path {
        &self.content_root
    }

    /// Maps `~/App_Data/x.db` or `/App_Data/x.db` to a path under the content root.
    ///
    /// `..`, drive prefixes and absolute segments are dropped, so the result stays inside.
    /// It does not know which of your folders are private: serve public files from
    /// `static_root`, a folder that holds nothing else.
    pub fn map_path(&self, virtual_path: &str) -> PathBuf {
        let rel = virtual_path
            .trim_start_matches('~')
            .trim_start_matches(['/', '\\']);
        let mut out = self.content_root.clone();
        for comp in Path::new(rel).components() {
            if let Component::Normal(seg) = comp {
                let s = seg.to_string_lossy();
                // Pushing "D:" would replace the whole path, and Windows strips trailing dots
                // and spaces, so ".. " must not get through either.
                let drive = cfg!(windows) && s.contains(':');
                if !drive && !s.trim_end_matches(['.', ' ']).is_empty() {
                    out.push(seg);
                }
            }
        }
        out
    }
}
