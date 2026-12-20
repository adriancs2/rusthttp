//! Ambient access to the current request: the `HttpContext.Current` flavour.
//!
//! While the server runs an ambient handler, the current `HttpContext` is registered for the
//! **current thread**. [`Request`] and [`Response`] reach it without any parameter:
//!
//! ```no_run
//! use rusthttp::{Request, Response, WebApp};
//!
//! fn main() -> std::io::Result<()> {
//!     WebApp::run(8080, || {
//!         let name = Request::query("name");
//!         Response::write(format!("Hello {name}"));
//!     })
//! }
//! ```
//!
//! ## Things to take note of
//!
//! * The context lives in a **thread-local**. It is not visible from threads you spawn
//!   (`std::thread::spawn`, thread pools, …): there, `Request::*` panics with a clear message.
//!   Copy the values you need before handing work to another thread.
//! * Getters return **owned copies** (`String`, `NameValueCollection`, `PostedFile`). For large
//!   uploads, borrow instead with [`with`].
//! * [`with`] must not be nested: calling `Request::*` or `Response::*` inside a `with`
//!   closure panics (it would create two `&mut HttpContext` at once).

use super::collections::NameValueCollection;
use super::context::HttpContext;
use super::cookies::HttpCookie;
use super::multipart::{FileCollection, PostedFile};
use std::cell::Cell;
use std::io;
use std::path::{Path, PathBuf};
use std::ptr;

thread_local! {
    static CURRENT: Cell<*mut HttpContext> = const { Cell::new(ptr::null_mut()) };
    static BORROWED: Cell<bool> = const { Cell::new(false) };
}

/// Makes `ctx` the current context for this thread while `f` runs.
///
/// The server does this for ambient handlers. You can also call it yourself, for example to
/// call an ambient-style function from an explicit handler, or in tests.
pub fn enter<R>(ctx: &mut HttpContext, f: impl FnOnce() -> R) -> R {
    struct Restore {
        prev: *mut HttpContext,
        prev_borrowed: bool,
    }
    impl Drop for Restore {
        fn drop(&mut self) {
            CURRENT.with(|c| c.set(self.prev));
            BORROWED.with(|b| b.set(self.prev_borrowed));
        }
    }
    let prev = CURRENT.with(|c| c.replace(ctx as *mut HttpContext));
    let prev_borrowed = BORROWED.with(|b| b.replace(false));
    let _restore = Restore { prev, prev_borrowed };
    f()
}

/// True when a context is registered on this thread.
pub fn is_active() -> bool {
    CURRENT.with(|c| !c.get().is_null())
}

/// Borrows the current context for the duration of `f`.
///
/// # Panics
/// If there is no current context on this thread, or if called re-entrantly.
pub fn with<R>(f: impl FnOnce(&mut HttpContext) -> R) -> R {
    match try_with(f) {
        Some(r) => r,
        None => panic!(
            "rusthttp: no current HttpContext on this thread. The ambient Request/Response API \
             only works on the thread running the handler; copy the values you need before \
             spawning threads, or use the explicit `&mut HttpContext` style."
        ),
    }
}

/// Like [`with`], but returns `None` when there is no current context.
///
/// # Panics
/// If called re-entrantly (inside another `with` closure).
pub fn try_with<R>(f: impl FnOnce(&mut HttpContext) -> R) -> Option<R> {
    let p = CURRENT.with(|c| c.get());
    if p.is_null() {
        return None;
    }
    if BORROWED.with(|b| b.replace(true)) {
        panic!(
            "rusthttp: re-entrant ambient access. Do not call Request::*/Response::* inside an \
             `ambient::with` closure; use the `&mut HttpContext` it gives you instead."
        );
    }
    struct Release;
    impl Drop for Release {
        fn drop(&mut self) {
            BORROWED.with(|b| b.set(false));
        }
    }
    let _release = Release;
    // SAFETY: `p` was registered by `enter`, which holds the exclusive `&mut HttpContext` for
    // as long as it is registered and unregisters it (even on panic) before returning. The
    // BORROWED flag guarantees only one `&mut` derived from it exists at a time, and the
    // thread-local keeps it on the thread that owns the borrow.
    Some(f(unsafe { &mut *p }))
}

/// The current request, reached without parameters.
pub struct Request;

impl Request {
    pub fn http_method() -> String {
        with(|c| c.request.http_method().to_string())
    }

    pub fn is_get() -> bool {
        with(|c| c.request.is_get())
    }

    pub fn is_post() -> bool {
        with(|c| c.request.is_post())
    }

    /// Decoded path.
    pub fn path() -> String {
        with(|c| c.request.path())
    }

    pub fn host() -> String {
        with(|c| c.request.host().to_string())
    }

    pub fn raw_url() -> String {
        with(|c| c.request.raw_url().to_string())
    }

    /// One query-string value, or `""`.
    pub fn query(key: &str) -> String {
        with(|c| c.request.query_string()[key].to_string())
    }

    /// A copy of all query-string values.
    pub fn query_string() -> NameValueCollection {
        with(|c| c.request.query_string().clone())
    }

    /// One form field, or `""`.
    pub fn form(key: &str) -> String {
        with(|c| c.request.form()[key].to_string())
    }

    /// A copy of all form fields.
    pub fn form_collection() -> NameValueCollection {
        with(|c| c.request.form().clone())
    }

    /// A copy of an uploaded file (including its data).
    pub fn file(field_name: &str) -> Option<PostedFile> {
        with(|c| c.request.files().get(field_name).cloned())
    }

    /// A copy of all uploaded files.
    pub fn files() -> FileCollection {
        with(|c| c.request.files().clone())
    }

    /// Saves an uploaded file without copying it into memory first.
    /// Returns `Ok(false)` when there is no such file.
    pub fn save_file(field_name: &str, path: impl AsRef<Path>) -> io::Result<bool> {
        with(|c| match c.request.files().get(field_name) {
            Some(f) => f.save_as(path).map(|_| true),
            None => Ok(false),
        })
    }

    pub fn cookie(name: &str) -> Option<String> {
        with(|c| c.request.cookies().get(name).map(str::to_string))
    }

    pub fn header(name: &str) -> Option<String> {
        with(|c| c.request.header(name).map(str::to_string))
    }

    /// Query string, then form, then cookies.
    pub fn item(key: &str) -> Option<String> {
        with(|c| c.request.item(key).map(str::to_string))
    }

    pub fn content_type() -> String {
        with(|c| c.request.content_type().to_string())
    }

    pub fn body_text() -> String {
        with(|c| c.request.body_text())
    }

    pub fn body_bytes() -> Vec<u8> {
        with(|c| c.request.body_bytes().to_vec())
    }

    pub fn user_host_address() -> String {
        with(|c| c.request.user_host_address())
    }

    pub fn user_agent() -> String {
        with(|c| c.request.user_agent().to_string())
    }

    pub fn map_path(virtual_path: &str) -> PathBuf {
        with(|c| c.request.map_path(virtual_path))
    }

    /// A value stored in `HttpContext::items`.
    pub fn context_item(key: &str) -> Option<String> {
        with(|c| c.items.get(key).cloned())
    }
}

/// The current response, reached without parameters.
pub struct Response;

impl Response {
    pub fn write(s: impl AsRef<str>) {
        with(|c| c.response.write(s))
    }

    pub fn write_bytes(b: &[u8]) {
        with(|c| c.response.write_bytes(b))
    }

    pub fn status_code() -> u16 {
        with(|c| c.response.status_code)
    }

    pub fn set_status_code(code: u16) {
        with(|c| c.response.status_code = code)
    }

    pub fn set_content_type(ct: &str) {
        with(|c| c.response.content_type = ct.to_string())
    }

    pub fn set_cache_control(cc: &str) {
        with(|c| c.response.cache_control = Some(cc.to_string()))
    }

    pub fn set_header(name: &str, value: &str) {
        with(|c| c.response.set_header(name, value))
    }

    pub fn append_header(name: &str, value: &str) {
        with(|c| c.response.append_header(name, value))
    }

    pub fn set_cookie(cookie: HttpCookie) {
        with(|c| c.response.set_cookie(cookie))
    }

    pub fn redirect(url: &str) {
        with(|c| c.response.redirect(url))
    }

    pub fn redirect_permanent(url: &str) {
        with(|c| c.response.redirect_permanent(url))
    }

    pub fn flush() -> io::Result<()> {
        with(|c| c.response.flush())
    }

    pub fn clear() {
        with(|c| c.response.clear())
    }

    /// See [`super::HttpResponse::end`]: it does not abort the handler.
    pub fn end() {
        with(|c| c.response.end())
    }

    pub fn transmit_file(path: impl AsRef<Path>) -> io::Result<()> {
        with(|c| c.response.transmit_file(path))
    }

    /// Stores a value in `HttpContext::items` for later functions of the same request.
    pub fn set_context_item(key: &str, value: &str) {
        with(|c| {
            c.items.insert(key.to_string(), value.to_string());
        })
    }
}
