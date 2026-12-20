//! Request cookie parsing and `Set-Cookie` building.

use super::collections::NameValueCollection;
use crate::wire::chars::is_token;
use crate::wire::date::http_date;
use std::time::SystemTime;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SameSite {
    Lax,
    Strict,
    None,
}

/// A cookie to send with `Response::set_cookie`.
///
/// ```
/// use rusthttp::{HttpCookie, SameSite};
/// let c = HttpCookie::new("ssid", "abc123")
///     .with_http_only(true)
///     .with_same_site(SameSite::Lax)
///     .with_max_age(3600);
/// assert!(c.to_header_value().starts_with("ssid=abc123; Path=/"));
/// ```
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HttpCookie {
    pub name: String,
    pub value: String,
    /// Defaults to `/`.
    pub path: Option<String>,
    pub domain: Option<String>,
    /// Lifetime in seconds. `None` = session cookie; `0` = delete now.
    pub max_age: Option<i64>,
    pub expires: Option<SystemTime>,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: Option<SameSite>,
}

impl HttpCookie {
    pub fn new(name: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            value: value.into(),
            path: Some("/".to_string()),
            domain: None,
            max_age: None,
            expires: None,
            secure: false,
            http_only: false,
            same_site: None,
        }
    }

    /// A cookie that tells the browser to delete `name`.
    pub fn expired(name: impl Into<String>) -> Self {
        Self::new(name, "")
            .with_max_age(0)
            .with_expires(SystemTime::UNIX_EPOCH)
    }

    pub fn with_path(mut self, path: impl Into<String>) -> Self {
        self.path = Some(path.into());
        self
    }

    pub fn with_domain(mut self, domain: impl Into<String>) -> Self {
        self.domain = Some(domain.into());
        self
    }

    pub fn with_max_age(mut self, seconds: i64) -> Self {
        self.max_age = Some(seconds);
        self
    }

    pub fn with_expires(mut self, at: SystemTime) -> Self {
        self.expires = Some(at);
        self
    }

    pub fn with_secure(mut self, on: bool) -> Self {
        self.secure = on;
        self
    }

    pub fn with_http_only(mut self, on: bool) -> Self {
        self.http_only = on;
        self
    }

    pub fn with_same_site(mut self, s: SameSite) -> Self {
        self.same_site = Some(s);
        self
    }

    /// Whether the name is a valid token. Invalid cookies are dropped by `set_cookie`.
    pub fn is_valid(&self) -> bool {
        is_token(self.name.as_bytes())
    }

    /// The `Set-Cookie` header value. Bytes not allowed in a cookie value are percent-encoded.
    pub fn to_header_value(&self) -> String {
        let mut s = format!("{}={}", self.name, encode_value(&self.value));
        if let Some(p) = &self.path {
            s.push_str("; Path=");
            s.push_str(&attr(p));
        }
        if let Some(d) = &self.domain {
            s.push_str("; Domain=");
            s.push_str(&attr(d));
        }
        if let Some(m) = self.max_age {
            s.push_str(&format!("; Max-Age={m}"));
        }
        if let Some(e) = self.expires {
            s.push_str("; Expires=");
            s.push_str(&http_date(e));
        }
        if self.secure {
            s.push_str("; Secure");
        }
        if self.http_only {
            s.push_str("; HttpOnly");
        }
        match self.same_site {
            Some(SameSite::Lax) => s.push_str("; SameSite=Lax"),
            Some(SameSite::Strict) => s.push_str("; SameSite=Strict"),
            Some(SameSite::None) => s.push_str("; SameSite=None"),
            None => {}
        }
        s
    }
}

fn encode_value(v: &str) -> String {
    let mut out = String::with_capacity(v.len());
    for b in v.bytes() {
        let ok = b == 0x21
            || (0x23..=0x2b).contains(&b)
            || (0x2d..=0x3a).contains(&b)
            || (0x3c..=0x5b).contains(&b)
            || (0x5d..=0x7e).contains(&b);
        if ok {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn attr(v: &str) -> String {
    v.chars()
        .filter(|&c| c != ';' && c != '\r' && c != '\n' && c != '\0')
        .collect()
}

/// Parses a request `Cookie:` header (`a=1; b=2`) into `into`.
pub fn parse_cookie_header(header: &str, into: &mut NameValueCollection) {
    for part in header.split(';') {
        let part = part.trim();
        if let Some((name, value)) = part.split_once('=') {
            let name = name.trim();
            if name.is_empty() {
                continue;
            }
            let value = value.trim();
            let value = value
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .unwrap_or(value);
            into.add(name, value);
        }
    }
}
