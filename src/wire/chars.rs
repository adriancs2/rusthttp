//! Byte classes from RFC 9110 / 9112 with compile-time 256-entry lookup tables.

const TOKEN_TABLE: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = b'0';
    while i <= b'9' {
        t[i as usize] = true;
        i += 1;
    }
    let mut i = b'a';
    while i <= b'z' {
        t[i as usize] = true;
        i += 1;
    }
    let mut i = b'A';
    while i <= b'Z' {
        t[i as usize] = true;
        i += 1;
    }
    let specials = b"!#$%&'*+-.^_`|~";
    let mut k = 0;
    while k < specials.len() {
        t[specials[k] as usize] = true;
        k += 1;
    }
    t
};

const HOST_TABLE: [bool; 256] = {
    let mut t = [false; 256];
    let mut i = b'0';
    while i <= b'9' {
        t[i as usize] = true;
        i += 1;
    }
    let mut i = b'a';
    while i <= b'z' {
        t[i as usize] = true;
        i += 1;
    }
    let mut i = b'A';
    while i <= b'Z' {
        t[i as usize] = true;
        i += 1;
    }
    let specials = b"-._~!$&'()*+,;=:[]%";
    let mut k = 0;
    while k < specials.len() {
        t[specials[k] as usize] = true;
        k += 1;
    }
    t
};

/// `tchar` from RFC 9110 §5.6.2: the characters allowed in a token (method, header name).
#[inline]
pub fn is_tchar(b: u8) -> bool {
    TOKEN_TABLE[b as usize]
}

/// A non-empty sequence of `tchar`.
pub fn is_token(s: &[u8]) -> bool {
    !s.is_empty() && s.iter().all(|&b| is_tchar(b))
}

/// Bytes allowed inside a header field value: HTAB, visible ASCII, space and obs-text (>= 0x80).
/// Rejects NUL, CR, LF, DEL (0x7F) and all other control characters.
#[inline]
pub fn is_field_value_byte(b: u8) -> bool {
    b == b'\t' || (b >= 0x20 && b != 0x7f)
}

/// Request-target bytes: visible, no space or control. Raw non-ASCII bytes are tolerated.
#[inline]
pub fn is_target_byte(b: u8) -> bool {
    b > 0x20 && b != 0x7f
}

/// True when a header value or reason phrase can be sent safely (no controls except HTAB).
pub fn is_safe_field_value(s: &str) -> bool {
    s.bytes().all(is_field_value_byte)
}

/// True when `host` contains only valid RFC 3986 host / port characters.
pub fn is_valid_host(host: &str) -> bool {
    host.bytes().all(|b| HOST_TABLE[b as usize])
}

/// Parses one ASCII hex digit.
#[inline]
pub fn hex_value(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Finds `needle` in `hay`, starting at `from`.
pub fn find(hay: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || hay.len() < needle.len() || from > hay.len() - needle.len() {
        return None;
    }
    (from..=hay.len() - needle.len()).find(|&i| &hay[i..i + needle.len()] == needle)
}

/// Maps bytes to chars one-to-one (ISO-8859-1), so no byte is ever lost or replaced.
pub fn latin1(bytes: &[u8]) -> String {
    bytes.iter().map(|&b| b as char).collect()
}

/// Trims spaces and tabs from both ends.
pub fn trim_ows(mut s: &[u8]) -> &[u8] {
    while let [b' ' | b'\t', rest @ ..] = s {
        s = rest;
    }
    while let [rest @ .., b' ' | b'\t'] = s {
        s = rest;
    }
    s
}
