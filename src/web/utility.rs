//! Encoding helpers (the `HttpUtility` equivalents).

pub use super::url_encoding::{parse_urlencoded, url_decode, url_encode, url_path_decode};
pub use crate::wire::date::http_date;

/// Escapes `& < > " '` for safe insertion into HTML text.
pub fn html_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    for c in s.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(c),
        }
    }
    out
}

/// Escapes a value for use inside a quoted HTML attribute.
pub fn html_attribute_encode(s: &str) -> String {
    html_encode(s)
}
