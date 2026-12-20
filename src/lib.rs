// The README is the crate documentation, so every `rust` code block in it is compiled
// (and, unless marked `no_run` or `ignore`, run) by `cargo test`.
#![doc = include_str!("../README.md")]

pub mod server;
pub mod web;
pub mod wire;

pub use server::{default_log, HttpServer, ServerHandle, ServerOptions, WebApp};
pub use web::ambient::{self, Request, Response};
pub use web::{
    utility, FileCollection, HttpContext, HttpCookie, HttpRequest, HttpResponse, MemorySink,
    NameValueCollection, PostedFile, ResponseOptions, SameSite,
};
pub use wire::HttpHeaders;
