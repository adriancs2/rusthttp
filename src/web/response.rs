//! `HttpResponse`: buffered by default, streamable with `flush()`.

use super::cookies::HttpCookie;
use crate::wire::writer::write_head;
use crate::wire::{http_date, reason_phrase, HttpHeaders};
use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

/// Facts about the request that decide how the response is framed.
#[derive(Debug, Clone)]
pub struct ResponseOptions {
    /// `0` for HTTP/1.0 clients (no chunked encoding), `1` for HTTP/1.1.
    pub http_minor: u8,
    /// HEAD request: send headers only.
    pub head_request: bool,
    /// Whether the connection may stay open after this response.
    pub keep_alive: bool,
    /// Value of the `Server` header, if any.
    pub server_header: Option<String>,
}

impl Default for ResponseOptions {
    fn default() -> Self {
        Self {
            http_minor: 1,
            head_request: false,
            keep_alive: true,
            server_header: Some("rusthttp".to_string()),
        }
    }
}

/// An in-memory output stream, for testing handlers without a socket.
#[derive(Clone, Default)]
pub struct MemorySink(Arc<Mutex<Vec<u8>>>);

impl MemorySink {
    pub fn new() -> Self {
        Self::default()
    }

    /// Everything written so far (status line, headers and body bytes).
    pub fn contents(&self) -> Vec<u8> {
        self.0.lock().map(|g| g.clone()).unwrap_or_default()
    }

    pub fn text(&self) -> String {
        String::from_utf8_lossy(&self.contents()).into_owned()
    }
}

impl Write for MemorySink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .map_err(|_| io::Error::other("sink poisoned"))?
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// The outgoing response.
///
/// * **Buffered (default):** `write` appends to a buffer. When the handler returns, the server
///   sends status, headers and the whole body at once with `Content-Length`.
/// * **Streaming:** `flush()` sends the headers immediately (status and headers are fixed from
///   that moment) and switches to `Transfer-Encoding: chunked`. Each later `flush()` sends the
///   buffered bytes as one chunk; the terminating chunk is sent when the handler returns.
pub struct HttpResponse {
    /// Status code. Changes after the headers are sent have no effect.
    pub status_code: u16,
    /// Custom reason phrase; the standard one is used when `None`.
    pub status_description: Option<String>,
    /// Defaults to `text/html; charset=utf-8`.
    pub content_type: String,
    /// Optional `Cache-Control` value.
    pub cache_control: Option<String>,
    headers: HttpHeaders,
    cookies: Vec<HttpCookie>,
    buffer: Vec<u8>,
    out: Box<dyn Write + Send>,
    opts: ResponseOptions,
    headers_written: bool,
    chunked: bool,
    ended: bool,
    completed: bool,
    keep_alive: bool,
    io_failed: bool,
}

impl HttpResponse {
    pub fn new(out: Box<dyn Write + Send>, opts: ResponseOptions) -> Self {
        Self {
            status_code: 200,
            status_description: None,
            content_type: "text/html; charset=utf-8".to_string(),
            cache_control: None,
            headers: HttpHeaders::new(),
            cookies: Vec::new(),
            buffer: Vec::new(),
            out,
            keep_alive: opts.keep_alive,
            opts,
            headers_written: false,
            chunked: false,
            ended: false,
            completed: false,
            io_failed: false,
        }
    }

    /// A response that writes into memory instead of a socket.
    pub fn in_memory(opts: ResponseOptions) -> (Self, MemorySink) {
        let sink = MemorySink::new();
        (Self::new(Box::new(sink.clone()), opts), sink)
    }

    // ---- body ---------------------------------------------------------------------------

    /// Appends text to the body. Ignored after `end()`.
    pub fn write(&mut self, s: impl AsRef<str>) {
        self.write_bytes(s.as_ref().as_bytes());
    }

    /// Appends bytes to the body. Ignored after `end()`.
    pub fn write_bytes(&mut self, b: &[u8]) {
        if !self.ended && !self.completed {
            self.buffer.extend_from_slice(b);
        }
    }

    /// Discards the buffered (not yet sent) body.
    pub fn clear(&mut self) {
        self.buffer.clear();
    }

    /// Bytes currently buffered and not yet sent.
    pub fn buffered_len(&self) -> usize {
        self.buffer.len()
    }

    /// Stops accepting body content. Already-buffered content is still sent.
    ///
    /// Unlike System.Web's `Response.End()`, this does **not** abort the handler: code after
    /// it keeps running, so `return` right after calling it.
    pub fn end(&mut self) {
        self.ended = true;
    }

    pub fn is_ended(&self) -> bool {
        self.ended
    }

    // ---- headers and cookies ------------------------------------------------------------

    pub fn headers(&self) -> &HttpHeaders {
        &self.headers
    }

    /// Sets a header, replacing earlier values. Ignored once headers are sent.
    ///
    /// `Content-Length`, `Transfer-Encoding` and `Connection` are managed by the response and
    /// are ignored here. `Content-Type` sets the `content_type` field.
    pub fn set_header(&mut self, name: &str, value: impl Into<String>) {
        if self.headers_written {
            return;
        }
        if name.eq_ignore_ascii_case("content-type") {
            self.content_type = value.into();
        } else {
            self.headers.set(name, value);
        }
    }

    /// Adds a header, keeping earlier values. Ignored once headers are sent.
    /// `Content-Type` sets the `content_type` field.
    pub fn append_header(&mut self, name: &str, value: impl Into<String>) {
        if self.headers_written {
            return;
        }
        if name.eq_ignore_ascii_case("content-type") {
            self.content_type = value.into();
        } else {
            self.headers.add(name, value);
        }
    }

    pub fn remove_header(&mut self, name: &str) {
        if !self.headers_written {
            self.headers.remove(name);
        }
    }

    /// Removes all custom headers and cookies (not yet sent).
    pub fn clear_headers(&mut self) {
        if !self.headers_written {
            self.headers = HttpHeaders::new();
            self.cookies.clear();
        }
    }

    /// Adds a cookie, replacing one with the same name and path. Invalid names are dropped.
    pub fn set_cookie(&mut self, cookie: HttpCookie) {
        if self.headers_written || !cookie.is_valid() {
            return;
        }
        self.cookies
            .retain(|c| !(c.name == cookie.name && c.path == cookie.path));
        self.cookies.push(cookie);
    }

    pub fn cookies(&self) -> &[HttpCookie] {
        &self.cookies
    }

    // ---- redirects ----------------------------------------------------------------------

    /// 302 redirect: clears the body, sets `Location` and calls `end()`.
    pub fn redirect(&mut self, url: &str) {
        self.redirect_with(302, url);
    }

    /// 301 redirect.
    pub fn redirect_permanent(&mut self, url: &str) {
        self.redirect_with(301, url);
    }

    fn redirect_with(&mut self, status: u16, url: &str) {
        if self.headers_written {
            return;
        }
        let url: String = url.chars().filter(|&c| c != '\r' && c != '\n').collect();
        self.status_code = status;
        self.buffer.clear();
        self.set_header("Location", url.clone());
        self.content_type = "text/html; charset=utf-8".to_string();
        let href = super::utility::html_attribute_encode(&url);
        self.write(format!(
            "<html><body>Object moved to <a href=\"{href}\">here</a>.</body></html>"
        ));
        self.end();
    }

    // ---- state --------------------------------------------------------------------------

    /// True once status and headers have been sent (after the first `flush()`).
    pub fn headers_written(&self) -> bool {
        self.headers_written
    }

    /// True once the response has been fully sent.
    pub fn is_completed(&self) -> bool {
        self.completed
    }

    /// Whether the connection may be reused after this response.
    pub fn keep_alive(&self) -> bool {
        self.keep_alive && !self.io_failed
    }

    /// Ask for the connection to be closed after this response (`Connection: close`).
    pub fn close_connection(&mut self) {
        if !self.headers_written {
            self.keep_alive = false;
        }
    }

    /// True if writing to the client failed (for example, the client disconnected).
    pub fn is_client_disconnected(&self) -> bool {
        self.io_failed
    }

    // ---- sending ------------------------------------------------------------------------

    /// Sends what is buffered so far.
    ///
    /// The first call sends status and headers and switches to chunked encoding (HTTP/1.1) or
    /// to close-delimited output (HTTP/1.0, the connection then closes when done).
    pub fn flush(&mut self) -> io::Result<()> {
        if self.completed {
            return Ok(());
        }
        if !self.headers_written {
            self.chunked = self.opts.http_minor >= 1 && self.body_allowed();
            if !self.chunked {
                self.keep_alive = false;
            }
            self.send_head(None)?;
        }
        if !self.buffer.is_empty() {
            let data = std::mem::take(&mut self.buffer);
            self.send_body(&data)?;
        }
        self.flush_out()
    }

    /// Sends a whole file as the body (`Content-Length` framing) and completes the response.
    ///
    /// Anything already buffered is sent before the file.
    pub fn transmit_file(&mut self, path: impl AsRef<Path>) -> io::Result<()> {
        let len = std::fs::metadata(path.as_ref())?.len();
        self.transmit_file_range(path, 0, len)
    }

    /// Sends `length` bytes of a file starting at `offset`, and completes the response.
    pub fn transmit_file_range(
        &mut self,
        path: impl AsRef<Path>,
        offset: u64,
        length: u64,
    ) -> io::Result<()> {
        if self.completed || self.ended {
            return Ok(());
        }
        let mut file = File::open(path.as_ref())?;
        file.seek(SeekFrom::Start(offset))?;
        let mut reader = file.take(length);
        let mut chunk = vec![0u8; 64 * 1024];

        if !self.headers_written {
            let pre = std::mem::take(&mut self.buffer);
            self.send_head(Some(pre.len() as u64 + length))?;
            let send_body = !self.opts.head_request && self.body_allowed();
            if send_body {
                // The connection can only be reused once every announced byte was sent (the
                // file may be shorter than expected, or reading it may fail).
                let keep_alive = std::mem::replace(&mut self.keep_alive, false);
                let mut left = length;
                self.raw_write(&pre)?;
                loop {
                    let n = reader.read(&mut chunk)?;
                    if n == 0 {
                        break;
                    }
                    self.raw_write(&chunk[..n])?;
                    left -= n as u64;
                }
                self.keep_alive = keep_alive && left == 0;
            }
            self.completed = true;
            self.flush_out()
        } else {
            // Already streaming: pass the file through as chunks.
            let pre = std::mem::take(&mut self.buffer);
            self.send_body(&pre)?;
            loop {
                let n = reader.read(&mut chunk)?;
                if n == 0 {
                    break;
                }
                self.send_body(&chunk[..n])?;
            }
            self.flush_out()
        }
    }

    /// Finishes the response: sends headers and body if nothing was flushed yet, or the
    /// remaining chunk and the terminating zero-size chunk if streaming.
    ///
    /// The server calls this after the handler returns; calling it again does nothing.
    pub fn complete(&mut self) -> io::Result<()> {
        if self.completed {
            return Ok(());
        }
        let result = self.complete_inner();
        self.completed = true;
        result
    }

    fn complete_inner(&mut self) -> io::Result<()> {
        let send_body = !self.opts.head_request && self.body_allowed();
        if !self.headers_written {
            let body = std::mem::take(&mut self.buffer);
            let len = if self.body_allowed() { Some(body.len() as u64) } else { None };
            self.send_head(len)?;
            if send_body && !body.is_empty() {
                self.raw_write(&body)?;
            }
        } else {
            let data = std::mem::take(&mut self.buffer);
            self.send_body(&data)?;
            if self.chunked && send_body {
                self.raw_write(b"0\r\n\r\n")?;
            }
        }
        self.flush_out()
    }

    /// Used by the server when the handler panicked.
    pub(crate) fn fail_after_panic(&mut self) {
        if !self.headers_written {
            self.status_code = 500;
            self.status_description = None;
            self.headers = HttpHeaders::new();
            self.cookies.clear();
            self.buffer.clear();
            self.content_type = "text/plain; charset=utf-8".to_string();
            self.ended = false;
            self.write("500 Internal Server Error");
            self.keep_alive = false;
        } else {
            // Part of the body is already out. Never send the terminating chunk, so the
            // client sees a truncated response instead of a falsely complete one.
            self.completed = true;
            self.keep_alive = false;
        }
    }

    fn body_allowed(&self) -> bool {
        !(self.status_code == 204 || self.status_code == 304 || (100..200).contains(&self.status_code))
    }

    fn send_head(&mut self, content_length: Option<u64>) -> io::Result<()> {
        let mut h = HttpHeaders::new();
        // A header the application set itself wins over the built-in one.
        if let Some(s) = &self.opts.server_header {
            if !self.headers.contains("Server") {
                h.add("Server", s.clone());
            }
        }
        h.add("Date", http_date(SystemTime::now()));
        if self.body_allowed() {
            if !self.content_type.is_empty() {
                h.add("Content-Type", self.content_type.clone());
            }
            if self.chunked {
                h.add("Transfer-Encoding", "chunked");
            } else if let Some(n) = content_length {
                h.add("Content-Length", n.to_string());
            }
        }
        if let Some(cc) = &self.cache_control {
            if !self.headers.contains("Cache-Control") {
                h.add("Cache-Control", cc.clone());
            }
        }
        for (name, value) in self.headers.iter() {
            let managed = name.eq_ignore_ascii_case("content-length")
                || name.eq_ignore_ascii_case("transfer-encoding")
                || name.eq_ignore_ascii_case("connection")
                || name.eq_ignore_ascii_case("date");
            if !managed {
                h.add(name, value);
            }
        }
        for c in &self.cookies {
            h.add("Set-Cookie", c.to_header_value());
        }
        if !self.keep_alive {
            h.add("Connection", "close");
        } else if self.opts.http_minor == 0 {
            h.add("Connection", "keep-alive");
        }

        let reason = match &self.status_description {
            Some(r) => r.clone(),
            None => reason_phrase(self.status_code).to_string(),
        };
        let mut head = Vec::with_capacity(256);
        write_head(&mut head, self.status_code, &reason, &h);
        self.headers_written = true;
        self.raw_write(&head)
    }

    fn send_body(&mut self, data: &[u8]) -> io::Result<()> {
        if data.is_empty() || self.opts.head_request || !self.body_allowed() {
            return Ok(());
        }
        if self.chunked {
            let mut frame = format!("{:X}\r\n", data.len()).into_bytes();
            frame.extend_from_slice(data);
            frame.extend_from_slice(b"\r\n");
            self.raw_write(&frame)
        } else {
            self.raw_write(data)
        }
    }

    fn raw_write(&mut self, data: &[u8]) -> io::Result<()> {
        if self.io_failed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected"));
        }
        if data.is_empty() {
            return Ok(());
        }
        self.out.write_all(data).inspect_err(|_| self.io_failed = true)
    }

    fn flush_out(&mut self) -> io::Result<()> {
        if self.io_failed {
            return Err(io::Error::new(io::ErrorKind::BrokenPipe, "client disconnected"));
        }
        self.out.flush().inspect_err(|_| self.io_failed = true)
    }
}
