//! `multipart/form-data` parsing (RFC 7578): form fields and file uploads.

use super::collections::NameValueCollection;
use crate::wire::chars::find;
use std::io;
use std::path::Path;

/// One uploaded file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PostedFile {
    /// The form field name (`<input type="file" name="...">`).
    pub field_name: String,
    /// The file name as sent by the browser. Never trust it as a path: see [`PostedFile::safe_file_name`].
    pub file_name: String,
    pub content_type: String,
    pub data: Vec<u8>,
}

impl PostedFile {
    pub fn content_length(&self) -> usize {
        self.data.len()
    }

    /// The last path segment of `file_name`, with `/`, `\` and `:` removed, or `None` if empty.
    pub fn safe_file_name(&self) -> Option<String> {
        let last = self
            .file_name
            .rsplit(['/', '\\'])
            .next()
            .unwrap_or("");
        let cleaned: String = last
            .chars()
            .filter(|&c| c != ':' && c != '\0' && !c.is_control())
            .collect();
        let cleaned = cleaned.trim().trim_matches('.').to_string();
        if cleaned.is_empty() {
            None
        } else {
            Some(cleaned)
        }
    }

    /// Writes the file content to `path`.
    pub fn save_as(&self, path: impl AsRef<Path>) -> io::Result<()> {
        std::fs::write(path, &self.data)
    }
}

/// The uploaded files of a request, in the order received.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FileCollection {
    items: Vec<PostedFile>,
}

impl FileCollection {
    pub fn new() -> Self {
        Self::default()
    }

    /// First file posted under `field_name` (case-insensitive).
    pub fn get(&self, field_name: &str) -> Option<&PostedFile> {
        self.items
            .iter()
            .find(|f| f.field_name.eq_ignore_ascii_case(field_name))
    }

    /// All files posted under `field_name` (`<input type="file" multiple>`).
    pub fn get_all(&self, field_name: &str) -> Vec<&PostedFile> {
        self.items
            .iter()
            .filter(|f| f.field_name.eq_ignore_ascii_case(field_name))
            .collect()
    }

    pub fn push(&mut self, f: PostedFile) {
        self.items.push(f);
    }

    pub fn iter(&self) -> impl Iterator<Item = &PostedFile> {
        self.items.iter()
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }
}

/// Extracts the `boundary` parameter from a `multipart/form-data` content type.
pub fn boundary_from_content_type(content_type: &str) -> Option<String> {
    let mut parts = content_type.split(';');
    let mime = parts.next()?.trim();
    if !mime.eq_ignore_ascii_case("multipart/form-data") {
        return None;
    }
    for p in parts {
        if let Some((k, v)) = p.trim().split_once('=') {
            if k.trim().eq_ignore_ascii_case("boundary") {
                let v = v.trim().trim_matches('"');
                if !v.is_empty() && v.len() <= 200 {
                    return Some(v.to_string());
                }
            }
        }
    }
    None
}

/// Parses a multipart body, adding text fields to `form` and file parts to `files`.
pub fn parse(
    body: &[u8],
    boundary: &str,
    form: &mut NameValueCollection,
    files: &mut FileCollection,
) -> Result<(), &'static str> {
    let delim = format!("--{boundary}").into_bytes();
    let mut sep = b"\r\n".to_vec();
    sep.extend_from_slice(&delim);

    // The first delimiter may be preceded by a preamble.
    let mut pos = if body.starts_with(&delim) {
        delim.len()
    } else {
        find(body, 0, &sep).ok_or("Multipart boundary not found")? + sep.len()
    };

    loop {
        if body[pos..].starts_with(b"--") {
            return Ok(()); // closing delimiter
        }
        // Skip transport padding, then expect CRLF.
        while pos < body.len() && (body[pos] == b' ' || body[pos] == b'\t') {
            pos += 1;
        }
        if !body[pos..].starts_with(b"\r\n") {
            return Err("Malformed multipart delimiter line");
        }
        pos += 2;

        let headers_end = find(body, pos, b"\r\n\r\n").ok_or("Malformed multipart part headers")?;
        let header_block = String::from_utf8_lossy(&body[pos..headers_end]).into_owned();
        let data_start = headers_end + 4;
        let data_end = find(body, data_start, &sep).ok_or("Unterminated multipart part")?;
        let data = &body[data_start..data_end];

        let mut name: Option<String> = None;
        let mut file_name: Option<String> = None;
        let mut content_type = String::from("application/octet-stream");
        for line in header_block.split("\r\n") {
            let Some((k, v)) = line.split_once(':') else { continue };
            let k = k.trim();
            if k.eq_ignore_ascii_case("content-disposition") {
                for param in split_params(v).into_iter().skip(1) {
                    if let Some((pk, pv)) = param.split_once('=') {
                        let pk = pk.trim().to_ascii_lowercase();
                        let pv = unquote(pv.trim());
                        match pk.as_str() {
                            "name" => name = Some(pv),
                            "filename" => file_name = Some(pv),
                            _ => {}
                        }
                    }
                }
            } else if k.eq_ignore_ascii_case("content-type") {
                content_type = v.trim().to_string();
            }
        }

        if let Some(name) = name {
            match file_name {
                Some(file_name) => files.push(PostedFile {
                    field_name: name,
                    file_name,
                    content_type,
                    data: data.to_vec(),
                }),
                None => form.add(name, String::from_utf8_lossy(data).into_owned()),
            }
        }

        pos = data_end + sep.len();
        if pos > body.len() {
            return Err("Unterminated multipart body");
        }
    }
}

/// Splits on `;` outside double quotes.
fn split_params(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    let mut escaped = false;
    for c in s.chars() {
        if escaped {
            cur.push(c);
            escaped = false;
            continue;
        }
        match c {
            '\\' if in_quotes => {
                cur.push(c);
                escaped = true;
            }
            '"' => {
                in_quotes = !in_quotes;
                cur.push(c);
            }
            ';' if !in_quotes => out.push(std::mem::take(&mut cur)),
            _ => cur.push(c),
        }
    }
    out.push(cur);
    out
}

fn unquote(v: &str) -> String {
    match v.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        Some(inner) => {
            let mut out = String::with_capacity(inner.len());
            let mut chars = inner.chars();
            while let Some(c) = chars.next() {
                if c == '\\' {
                    if let Some(n) = chars.next() {
                        out.push(n);
                    }
                } else {
                    out.push(c);
                }
            }
            out
        }
        None => v.to_string(),
    }
}
