# Specification and feature coverage

[← Back to README](../README.md)

rusthttp's protocol layer (`rusthttp::wire`) and server (`rusthttp::server`) are designed and tested against **RFC 9112** (*HTTP/1.1*), together with the parts of **RFC 9110** (*HTTP Semantics*) that a server must apply when receiving requests and framing responses.

This page lists what is implemented and how. Every rule marked ✅ is covered by the test suite (`tests/wire_tests.rs`, `tests/web_tests.rs`, `tests/server_tests.rs`). The coverage was checked against the RFC text by the project; it has not been certified by an external conformance suite.

---

## Contents

1. [RFC 9112: message syntax and framing](#1-rfc-9112-message-syntax-and-framing)
2. [RFC 9110: semantics applied by the server](#2-rfc-9110-semantics-applied-by-the-server)
3. [Where rusthttp is stricter than required](#3-where-rusthttp-is-stricter-than-required)
4. [Not implemented](#4-not-implemented)
5. [Feature list](#5-feature-list)

---

## 1. RFC 9112: message syntax and framing

### Message format (§2)

| Section | Rule | rusthttp |
|---|---|---|
| §2.2 | Ignore empty lines received before the request line | ✅ |
| §2.2 | A bare CR must be rejected (or replaced) | ✅ rejected with `400` |
| §2.2 | A recipient *may* accept a bare LF as a line terminator | rejects with `400` (see [§3](#3-where-rusthttp-is-stricter-than-required)) |
| §2.3 | A server sends its own highest supported version | ✅ every response starts `HTTP/1.1` |
| §2.3 (RFC 9110 §2.5) | A later minor version (`HTTP/1.2`+) is handled as the highest one supported | ✅ treated as HTTP/1.1, including its rules (e.g. `Host` required) |
| §2.3 | Unsupported major version | ✅ `505 HTTP Version Not Supported` |
| §2.3 | Malformed version string | ✅ `400` |

### Request line and target (§3)

| Section | Rule | rusthttp |
|---|---|---|
| §3 | Request line is `method SP request-target SP HTTP-version` | ✅ exactly one space between parts |
| §3.1 | Method is a token | ✅ otherwise `400` |
| §3 | Request target longer than the server accepts | ✅ `414 URI Too Long` (limit configurable, default 8 KB) |
| §3.2.1 | origin-form: `/path?query` | ✅ |
| §3.2.2 | absolute-form: `http://host/path?query` is accepted | ✅ |
| §3.2.2 | With absolute-form, the target's host replaces the received `Host` header | ✅ exposed as `request.host()`; the `Host` header is replaced too |
| §3.2.3 | authority-form (`CONNECT`) | not implemented: `400` |
| §3.2.4 | asterisk-form `*` only for `OPTIONS` | ✅ other methods get `400` |
| §3.2 | HTTP/1.1 request without `Host`, or with several `Host` fields | ✅ `400` |

### Status line (§4)

| Section | Rule | rusthttp |
|---|---|---|
| §4 | `HTTP-version SP status-code SP [reason-phrase]` | ✅ standard reason phrases; custom phrase via `status_description` (a phrase containing CR/LF is replaced by an empty one) |

### Field syntax (§5)

| Section | Rule | rusthttp |
|---|---|---|
| §5.1 | No whitespace between a field name and the colon: such a request must be rejected | ✅ `400` |
| §5.1 | Field name is a token | ✅ otherwise `400` |
| §5.1 | Leading and trailing whitespace around a field value is not part of it | ✅ trimmed |
| §5.1 (RFC 9110 §5.5) | Field values contain no CR, LF or NUL | ✅ requests: `400`; responses: such header fields are dropped |
| §5.2 | Obsolete line folding: reject or replace with spaces | ✅ rejected with `400` |
| (RFC 6585) | Too many or too large header fields | ✅ `431` (limits configurable: 32 KB head, 100 fields) |

### Message body and framing (§6)

| Section | Rule | rusthttp |
|---|---|---|
| §6.1 | `Transfer-Encoding` in an HTTP/1.0 request is treated as faulty | ✅ `400` and close |
| §6.1 | `chunked` must not be applied more than once | ✅ `400` and close |
| §6.1 / RFC 9110 §15.6.2 | Valid framing with a transfer coding the server doesn't implement (e.g. `gzip, chunked`) | ✅ `501 Not Implemented` |
| §6.3 rule 3 | Both `Transfer-Encoding` and `Content-Length` (request smuggling) | ✅ rejected with `400` and the connection closed (the spec allows rejecting) |
| §6.3 rule 4 | `Transfer-Encoding` where `chunked` is not the final coding | ✅ `400` and close |
| §6.3 rule 5 | Invalid `Content-Length`, or several different values | ✅ `400` and close; a list of identical values (`5, 5`) is accepted as one |
| §6.3 rule 6 | Neither header: the request has no body | ✅ |
| §6.3 | Body larger than the server accepts | ✅ `413` (limit configurable, default 30 MB) |

### Transfer codings (§7)

| Section | Rule | rusthttp |
|---|---|---|
| §7.1 | Chunked decoding: hexadecimal chunk size, CRLF framing, zero-size last chunk | ✅ incremental decoder, resumable across reads |
| §7.1.1 | Chunk extensions | ✅ accepted and ignored |
| §7.1.2 | Trailer section | ✅ read and discarded (bounded to 16 KB) |
| §7.1 | Malformed chunk framing | ✅ `400` and close; chunk-size lines limited to 4 KB |
| §6.1 | Never send `Transfer-Encoding` to an HTTP/1.0 client | ✅ a flushed response to HTTP/1.0 is close-delimited instead |

### Connection management (§9)

| Section | Rule | rusthttp |
|---|---|---|
| §9.3 | HTTP/1.1 connections persist by default | ✅ |
| §9.3 | `Connection: close` ends persistence | ✅ |
| §9.3 | HTTP/1.0 persists only with `Connection: keep-alive` | ✅ answered with `Connection: keep-alive` |
| §9.3.2 | Pipelined requests are answered in the order received | ✅ |
| §9.5 | Idle connections may be closed after a timeout | ✅ `keep_alive_timeout` (default 5 s) |
| §9.6 | After a response with `Connection: close`, process no further requests on that connection | ✅ |
| §9.6 | Close gracefully: stop writing, then keep reading briefly so the client receives the response | ✅ half-close, then drain (up to 500 ms) |

### Response framing (§6, with RFC 9110 §6.4.1)

| Rule | rusthttp |
|---|---|
| Complete responses carry `Content-Length` | ✅ default (buffered) mode |
| Responses of unknown length use `chunked` (HTTP/1.1) | ✅ after `flush()` |
| No body for `1xx`, `204` and `304` | ✅ body and `Content-Length` omitted |
| `HEAD`: same headers as `GET`, no body | ✅ `Content-Length` of the would-be body, no body bytes |

---

## 2. RFC 9110: semantics applied by the server

| Section | Rule | rusthttp |
|---|---|---|
| §10.1.1 | `Expect: 100-continue`: send `100 Continue` before reading the body | ✅ only when the body hasn't already arrived |
| §10.1.1 | An expectation the server doesn't support | ✅ `417 Expectation Failed` |
| §6.6.1 | `Date` header in responses | ✅ IMF-fixdate |
| §10.2.4 | `Server` header | ✅ `rusthttp` by default, configurable or removable |
| §15.5.9 | A request whose head doesn't arrive in time | ✅ `408` (`header_timeout`, default 10 s) |
| §15.6.4 | Server overloaded | ✅ `503` beyond `max_connections` |
| §8.8.2 / §8.8.3 / §13.1.2 | `ETag`, `Last-Modified`, `If-None-Match`, `If-Modified-Since` (static files) | ✅ `304 Not Modified` |
| §14 | `Range: bytes=` (static files) | ✅ single range: `206` with `Content-Range`; unsatisfiable: `416`; multiple ranges: full content |
| §15.4 | Redirects | ✅ `301` / `302` with `Location` (CR/LF removed) |
| RFC 6265 | `Cookie` parsing and `Set-Cookie` | ✅ attributes `Path`, `Domain`, `Max-Age`, `Expires`, `Secure`, `HttpOnly`, `SameSite`; values percent-encoded where needed |
| RFC 7578 | `multipart/form-data` | ✅ fields and files, quoted parameters, preamble |
| (WHATWG URL) | `application/x-www-form-urlencoded` | ✅ `+` as space, percent-decoding |

---

## 3. Where rusthttp is stricter than required

The RFC lets recipients be lenient in a few places. rusthttp chooses the strict option, because leniency in a parser is a common source of request-smuggling differences between servers and proxies.

| Case | RFC allows | rusthttp |
|---|---|---|
| Bare LF as a line terminator (§2.2) | recipient *may* accept it | rejects with `400` |
| Several spaces or tabs between request-line parts (§3) | recipient *may* accept them | requires exactly one space |
| Obsolete line folding (§5.2) | reject, or replace with spaces | rejects |
| `Transfer-Encoding` plus `Content-Length` (§6.3) | process with `Transfer-Encoding`, or reject | rejects and closes |

---

## 4. Not implemented

| Feature | Behaviour |
|---|---|
| `CONNECT` / authority-form targets (§3.2.3) | `400` |
| `Upgrade` and `101 Switching Protocols` (WebSocket, h2c) | not supported; requests are handled as normal HTTP/1.1 |
| Transfer codings other than `chunked` (`gzip`, `deflate`, …) | `501` |
| Response trailer fields | not sent |
| Multiple byte ranges in one response | the full content is sent instead |
| `X-Forwarded-*` / `Forwarded` interpretation | headers are available but not applied |
| HTTP/2, HTTP/3 | out of scope |
| TLS (HTTPS) | out of scope: run behind a reverse proxy |

---

## 5. Feature list

### Protocol

| Feature | rusthttp |
|---|---|
| Request parsing | own strict, resumable RFC 9112 parser; no I/O in the parser |
| `Content-Length` request bodies | ✅ |
| Chunked request bodies | ✅ incremental decoder |
| Request-smuggling defence (TE + CL, chunked rules, bare CR/LF) | ✅ `400` and close |
| `Host` and version validation | ✅ |
| Header size limit | 32 KB default, configurable, `431` |
| Body size limit | 30 MB default, configurable, `413` |
| Timeouts | header (`408`), idle keep-alive, per-read and per-write I/O |
| Error status codes | `400`, `408`, `413`, `414`, `417`, `431`, `501`, `503`, `505` |
| Keep-alive | RFC rules for HTTP/1.0 and HTTP/1.1 |
| Pipelining | ✅ answered in order |
| `Expect: 100-continue` | ✅ |
| Response framing | `Content-Length` or `chunked`, chosen automatically; no body for 1xx/204/304/HEAD |
| `Date` header | ✅ |
| Header-injection guard | ✅ response fields with CR/LF/NUL are dropped |

### Server

| Feature | rusthttp |
|---|---|
| Execution model | synchronous handlers on a fixed worker pool (default 64) |
| Idle connections | parked on one thread with OS readiness polling (`WSAPoll` / `poll`); no worker held while waiting for the client |
| Connection cap | `max_connections` (default 10,000), then `503` |
| Handler panic | `500`, connection closed, server keeps running |
| Static files before the handler | ✅ `static_root` |
| Several listening addresses (IPv4 and IPv6) | ✅ |
| Graceful stop | ✅ finishes in-flight requests, closes idle connections |
| Dependencies | none (standard library only) |
| Platforms | Windows, Linux, macOS |

### Web toolkit

| Feature | rusthttp |
|---|---|
| Path | decoded (`path()`) and raw (`raw_path()`) |
| Host | `host()`, absolute-form aware |
| Query string | parsed and decoded, multi-value |
| Form POST fields | urlencoded and multipart |
| File uploads | multipart, with `safe_file_name()` and `save_as()` |
| Cookies | read; `Set-Cookie` with all common attributes |
| Raw body | bytes or text |
| Redirects | `301` / `302` helpers |
| Buffered responses | default, with `Content-Length` |
| Streaming responses | `flush()` switches to chunked |
| File responses | whole file or byte range |
| Static files | `ETag`, `Last-Modified`, `304`, single byte ranges, path-traversal guard |
| Access patterns | explicit `&mut HttpContext`, or ambient `Request` / `Response` (thread-local) |
| Per-request values | `HttpContext::items` |
| Encoding helpers | HTML, attribute and URL encoding, URL decoding, HTTP dates |
| In-memory handler testing | `HttpContext::from_raw` and `MemorySink` |
| Routing | left to the application (a `match`), by design |
| HTTPS | not included |

---

[← Back to README](../README.md)
