//! Tier 2: the web toolkit.
//!
//! Wraps a parsed request head and body in the familiar `HttpContext` / `HttpRequest` /
//! `HttpResponse` objects. Query string, form, files and cookies are parsed lazily, on first
//! access. Nothing here opens a socket, so handlers can be tested fully in memory.

pub mod ambient;
pub mod collections;
pub mod context;
pub mod cookies;
pub mod multipart;
pub mod request;
pub mod response;
pub mod static_files;
pub mod url_encoding;
pub mod utility;

pub use collections::NameValueCollection;
pub use context::HttpContext;
pub use cookies::{HttpCookie, SameSite};
pub use multipart::{FileCollection, PostedFile};
pub use request::HttpRequest;
pub use response::{HttpResponse, MemorySink, ResponseOptions};
