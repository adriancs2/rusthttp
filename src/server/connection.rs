//! One connection's life: read request -> run handler -> send response -> repeat.
//!
//! A worker runs [`serve`] only while there is something to do. When the connection has to
//! wait for the client (no request bytes yet), `serve` returns [`Outcome::Park`] and the
//! worker hands the connection to the parking lot instead of blocking on it.

use super::http_server::Shared;
use crate::web::response::ResponseOptions;
use crate::web::{static_files, HttpContext, HttpRequest, HttpResponse};
use crate::wire::writer::simple_response;
use crate::wire::{parse_head, BodyKind, ChunkedDecoder, ParseOutcome};
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, SocketAddr, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Decrements the open-connection count when the connection is dropped (closed).
pub(crate) struct LiveGuard(Arc<AtomicUsize>);

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// A connection plus everything needed to resume it on any worker.
pub(crate) struct Conn {
    pub stream: TcpStream,
    pub peer: Option<SocketAddr>,
    /// Bytes received but not yet consumed (a partial head, or pipelined requests).
    pub buf: Vec<u8>,
    /// Requests already answered on this connection.
    pub served: usize,
    /// When the first byte of the current request arrived (slowloris clock).
    pub head_started: Option<Instant>,
    /// When the connection was opened or last finished a response (idle clock).
    pub last_active: Instant,
    _live: LiveGuard,
}

impl Conn {
    pub fn new(stream: TcpStream, live: &Arc<AtomicUsize>) -> Conn {
        live.fetch_add(1, Ordering::SeqCst);
        let _ = stream.set_nodelay(true);
        Conn {
            peer: stream.peer_addr().ok(),
            stream,
            buf: Vec::new(),
            served: 0,
            head_started: None,
            last_active: Instant::now(),
            _live: LiveGuard(Arc::clone(live)),
        }
    }

    /// When this connection must be closed if no complete request head has arrived.
    pub fn deadline(&self, header_timeout: Duration, keep_alive_timeout: Duration) -> Instant {
        match self.head_started {
            Some(t) => t + header_timeout,
            None if self.served == 0 => self.last_active + header_timeout,
            None => self.last_active + keep_alive_timeout,
        }
    }
}

/// What the worker should do with the connection after `serve` returns.
pub(crate) enum Outcome {
    /// The connection is finished (closed or dropped).
    Closed,
    /// Waiting for the client: give it to the parking lot.
    Park(Conn),
}

enum ReadResult {
    Data,
    Timeout,
    Closed,
}

/// Blocking read with a timeout (used when parking is disabled, and for bodies).
fn read_blocking(stream: &mut TcpStream, buf: &mut Vec<u8>, timeout: Duration) -> ReadResult {
    if timeout.is_zero() {
        return ReadResult::Timeout;
    }
    if stream.set_read_timeout(Some(timeout)).is_err() {
        return ReadResult::Closed;
    }
    read_into(stream, buf)
}

/// Reads whatever is available right now, without waiting.
fn read_now(stream: &mut TcpStream, buf: &mut Vec<u8>) -> ReadResult {
    if stream.set_nonblocking(true).is_err() {
        return ReadResult::Closed;
    }
    let r = read_into(stream, buf);
    let _ = stream.set_nonblocking(false);
    r
}

fn read_into(stream: &mut TcpStream, buf: &mut Vec<u8>) -> ReadResult {
    let mut tmp = [0u8; 16 * 1024];
    loop {
        match stream.read(&mut tmp) {
            Ok(0) => return ReadResult::Closed,
            Ok(n) => {
                buf.extend_from_slice(&tmp[..n]);
                return ReadResult::Data;
            }
            Err(e) if e.kind() == ErrorKind::Interrupted => continue,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return ReadResult::Timeout
            }
            Err(_) => return ReadResult::Closed,
        }
    }
}

/// Sends a protocol-level error and closes the connection gracefully.
fn reject(stream: &mut TcpStream, status: u16, message: &str) {
    let _ = stream.write_all(&simple_response(status, message, true));
    let _ = stream.flush();
    close_gracefully(stream);
}

/// Half-closes, then briefly drains input so the client reads our response before the socket
/// is reset by unread data.
fn close_gracefully(stream: &mut TcpStream) {
    let _ = stream.shutdown(Shutdown::Write);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(200)));
    let mut sink = [0u8; 4096];
    let deadline = Instant::now() + Duration::from_millis(500);
    while Instant::now() < deadline {
        match stream.read(&mut sink) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }
    }
}

/// Serves requests on `c` while it has work; returns when it closes or must wait.
pub(crate) fn serve(mut c: Conn, shared: &Shared) -> Outcome {
    let opts = &shared.options;
    let parking = shared.parking.is_some();
    let _ = c.stream.set_write_timeout(Some(opts.io_timeout));

    loop {
        // ---- 1. request head ----------------------------------------------------------
        let (head, consumed) = loop {
            match parse_head(&c.buf, &shared.parser) {
                ParseOutcome::Complete { head, consumed } => break (head, consumed),
                ParseOutcome::Error(e) => {
                    reject(&mut c.stream, e.status, e.message);
                    return Outcome::Closed;
                }
                ParseOutcome::Incomplete => {
                    if shared.is_stopping() && c.buf.is_empty() {
                        return Outcome::Closed;
                    }
                    let now = Instant::now();
                    let deadline = c.deadline(opts.header_timeout, opts.keep_alive_timeout);
                    if now >= deadline {
                        // Time spent waiting in our own queue is not the client's fault:
                        // if its request is already here, serve it.
                        if c.buf.is_empty() {
                            if let ReadResult::Data = read_now(&mut c.stream, &mut c.buf) {
                                c.head_started = Some(now);
                                continue;
                            }
                        }
                        if !c.buf.is_empty() {
                            reject(&mut c.stream, 408, "Request timeout");
                        }
                        return Outcome::Closed;
                    }
                    let r = if parking {
                        read_now(&mut c.stream, &mut c.buf)
                    } else {
                        // Wake at least once a second so a graceful stop is noticed.
                        let wait = (deadline - now).min(Duration::from_secs(1));
                        read_blocking(&mut c.stream, &mut c.buf, wait)
                    };
                    match r {
                        ReadResult::Data => {
                            if c.head_started.is_none() {
                                c.head_started = Some(Instant::now());
                            }
                        }
                        ReadResult::Timeout if parking => return Outcome::Park(c),
                        ReadResult::Timeout => {}
                        ReadResult::Closed => return Outcome::Closed,
                    }
                }
            }
        };
        c.buf.drain(..consumed);

        // ---- 2. request body (read on the worker, bounded by io_timeout) --------------
        let body = match head.body_kind {
            BodyKind::None => Vec::new(),
            BodyKind::ContentLength(n) => {
                if n > opts.max_body_bytes {
                    reject(&mut c.stream, 413, "Request body too large");
                    return Outcome::Closed;
                }
                let n = n as usize;
                if head.expect_continue && c.buf.len() < n {
                    let _ = c.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                }
                while c.buf.len() < n {
                    match read_blocking(&mut c.stream, &mut c.buf, opts.io_timeout) {
                        ReadResult::Data => {}
                        ReadResult::Timeout => {
                            reject(&mut c.stream, 408, "Request timeout");
                            return Outcome::Closed;
                        }
                        ReadResult::Closed => return Outcome::Closed,
                    }
                }
                c.buf.drain(..n).collect()
            }
            BodyKind::Chunked => {
                if head.expect_continue && c.buf.is_empty() {
                    let _ = c.stream.write_all(b"HTTP/1.1 100 Continue\r\n\r\n");
                }
                let mut decoder = ChunkedDecoder::new();
                let mut body = Vec::new();
                loop {
                    match decoder.feed(&c.buf, &mut body) {
                        Ok(used) => {
                            c.buf.drain(..used);
                        }
                        Err(msg) => {
                            reject(&mut c.stream, 400, msg);
                            return Outcome::Closed;
                        }
                    }
                    if body.len() as u64 > opts.max_body_bytes {
                        reject(&mut c.stream, 413, "Request body too large");
                        return Outcome::Closed;
                    }
                    if decoder.is_done() {
                        break;
                    }
                    match read_blocking(&mut c.stream, &mut c.buf, opts.io_timeout) {
                        ReadResult::Data => {}
                        ReadResult::Timeout => {
                            reject(&mut c.stream, 408, "Request timeout");
                            return Outcome::Closed;
                        }
                        ReadResult::Closed => return Outcome::Closed,
                    }
                }
                body
            }
        };

        // ---- 3. context ---------------------------------------------------------------
        let out = match c.stream.try_clone() {
            Ok(s) => s,
            Err(_) => return Outcome::Closed,
        };
        let keep_alive = head.keep_alive
            && c.served + 1 < opts.max_requests_per_connection
            && !shared.is_stopping();
        let response_opts = ResponseOptions {
            http_minor: head.version_minor,
            head_request: head.method == "HEAD",
            keep_alive,
            server_header: opts.server_header.clone(),
        };
        let request = HttpRequest::new(head, body, c.peer, opts.content_root.clone());
        let response = HttpResponse::new(Box::new(out), response_opts);
        let mut ctx = HttpContext::new(request, response);

        // ---- 4. static files, then the handler ----------------------------------------
        let served_static = match &opts.static_root {
            Some(root) => static_files::try_serve(&mut ctx, root),
            None => false,
        };
        if !served_static {
            let result = catch_unwind(AssertUnwindSafe(|| (shared.handler)(&mut ctx)));
            if let Err(panic) = result {
                let msg = panic
                    .downcast_ref::<&str>()
                    .map(|s| s.to_string())
                    .or_else(|| panic.downcast_ref::<String>().cloned())
                    .unwrap_or_else(|| "unknown panic".to_string());
                shared.log(&format!(
                    "handler panicked on {} {}: {msg}",
                    ctx.request.http_method(),
                    ctx.request.raw_url()
                ));
                ctx.response.fail_after_panic();
            }
        }

        // ---- 5. finish ----------------------------------------------------------------
        let _ = ctx.response.complete();
        c.served += 1;
        c.last_active = Instant::now();
        // Pipelined bytes already received start the next request's header clock.
        c.head_started = if c.buf.is_empty() { None } else { Some(c.last_active) };
        if !ctx.response.keep_alive() || shared.is_stopping() {
            if !ctx.response.is_client_disconnected() {
                close_gracefully(&mut c.stream);
            }
            return Outcome::Closed;
        }
        // Keep-alive: loop. With parking, an empty buffer leads to Outcome::Park above.
    }
}
