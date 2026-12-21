//! Tier 1: pure HTTP/1.1 wire format. No sockets, no threads, no web concepts.
//!
//! Turns raw bytes into a validated [`HttpRequestHead`], decodes `Transfer-Encoding: chunked`
//! bodies incrementally, and serialises response heads.

pub mod chars;
pub mod chunked;
pub mod date;
pub mod headers;
pub mod parser;
pub mod writer;

pub use chunked::{ChunkedDecoder, ChunkedStep};
pub use date::http_date;
pub use headers::HttpHeaders;
pub use parser::{parse_head, BodyKind, HttpRequestHead, ParseError, ParseOutcome, ParserOptions};
pub use writer::reason_phrase;
