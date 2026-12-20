//! `HttpContext`: one request and its response, for one round trip.

use super::request::HttpRequest;
use super::response::{HttpResponse, MemorySink, ResponseOptions};
use crate::wire::ParseError;
use std::collections::HashMap;

/// Created by the server for every request and dropped once the response is sent.
pub struct HttpContext {
    pub request: HttpRequest,
    pub response: HttpResponse,
    /// Per-request scratch values shared between functions (e.g. the logged-in user id).
    pub items: HashMap<String, String>,
}

impl HttpContext {
    pub fn new(request: HttpRequest, response: HttpResponse) -> Self {
        Self {
            request,
            response,
            items: HashMap::new(),
        }
    }

    /// Builds a context from raw request bytes with an in-memory response. For tests:
    ///
    /// ```
    /// use rusthttp::HttpContext;
    /// let (mut ctx, out) = HttpContext::from_raw(b"GET /hi?name=Ann HTTP/1.1\r\n\r\n").unwrap();
    /// let name = ctx.request.query_string()["name"].to_string();
    /// ctx.response.write(format!("Hello {name}"));
    /// ctx.response.complete().unwrap();
    /// assert!(out.text().ends_with("Hello Ann"));
    /// ```
    pub fn from_raw(raw: &[u8]) -> Result<(HttpContext, MemorySink), ParseError> {
        let request = HttpRequest::parse(raw)?;
        let opts = ResponseOptions {
            http_minor: request.head().version_minor,
            head_request: request.is_head(),
            keep_alive: request.keep_alive(),
            ..Default::default()
        };
        let (response, sink) = HttpResponse::in_memory(opts);
        Ok((HttpContext::new(request, response), sink))
    }
}
