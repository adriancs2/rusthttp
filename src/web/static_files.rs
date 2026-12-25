//! Static file serving: content types, ETag / 304, byte ranges / 206, path-traversal guard.

use super::context::HttpContext;
use super::url_encoding::url_path_decode;
use crate::wire::http_date;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Serves the request path from `root` if it names an existing file. Returns `true` when a
/// response was produced. Only GET and HEAD are considered.
///
/// Files and folders whose name starts with `.` (`.env`, `.git`) are not served, except
/// `.well-known`. On Windows, files with the hidden or system attribute are not served either.
pub fn try_serve(ctx: &mut HttpContext, root: &Path) -> bool {
    if !(ctx.request.is_get() || ctx.request.is_head()) {
        return false;
    }
    let Some(path) = safe_join(root, ctx.request.raw_path()) else {
        return false;
    };
    if is_hidden(root, &path) || !path.is_file() {
        return false;
    }
    if serve_file(ctx, &path).is_err() && !ctx.response.headers_written() {
        ctx.response.status_code = 500;
        ctx.response.clear();
        ctx.response.write("500 Internal Server Error");
    }
    true
}

fn is_hidden(root: &Path, path: &Path) -> bool {
    let dot = path.strip_prefix(root).unwrap_or(path).components().any(|c| {
        let name = c.as_os_str().to_string_lossy();
        name.starts_with('.') && name != ".well-known"
    });
    dot || has_hidden_attribute(path)
}

#[cfg(windows)]
fn has_hidden_attribute(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    const HIDDEN_OR_SYSTEM: u32 = 0x2 | 0x4;
    std::fs::metadata(path).is_ok_and(|m| m.file_attributes() & HIDDEN_OR_SYSTEM != 0)
}

#[cfg(not(windows))]
fn has_hidden_attribute(_path: &Path) -> bool {
    false
}

/// Joins a URL path onto `root`, refusing anything that could leave it
/// (`..`, absolute paths, drive letters, backslashes, NUL, and names ending with a dot or
/// space, which Windows silently strips).
pub fn safe_join(root: &Path, url_path: &str) -> Option<PathBuf> {
    let decoded = url_path_decode(url_path);
    if decoded.contains('\0') || decoded.contains('\\') || decoded.contains(':') {
        return None;
    }
    let rel = decoded.trim_start_matches('/');
    if rel.is_empty() {
        return None;
    }
    let mut out = root.to_path_buf();
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(seg) if !seg.to_string_lossy().ends_with(['.', ' ']) => out.push(seg),
            _ => return None,
        }
    }
    Some(out)
}

/// Sends `file` with caching validators and range support.
pub fn serve_file(ctx: &mut HttpContext, file: &Path) -> io::Result<()> {
    let meta = std::fs::metadata(file)?;
    let len = meta.len();
    let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
    let mtime_secs = mtime.duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0);
    let etag = format!("\"{len:x}-{mtime_secs:x}\"");
    let last_modified = http_date(UNIX_EPOCH + std::time::Duration::from_secs(mtime_secs));

    let if_none_match = ctx.request.header("if-none-match").map(str::to_string);
    let if_modified_since = ctx.request.header("if-modified-since").map(str::to_string);
    // If-Range with an outdated validator: the client's part belongs to another version of the
    // file, so everything is sent.
    let current = match ctx.request.header("if-range").map(str::trim) {
        Some(v) => v == etag || v == last_modified,
        None => true,
    };
    let range = ctx.request.header("range").filter(|_| current).map(str::to_string);

    let resp = &mut ctx.response;
    resp.content_type = content_type_for(file).to_string();
    resp.set_header("ETag", etag.clone());
    resp.set_header("Last-Modified", last_modified.clone());
    resp.set_header("Accept-Ranges", "bytes");
    if resp.cache_control.is_none() {
        resp.cache_control = Some("no-cache".to_string());
    }

    let not_modified = match &if_none_match {
        Some(inm) => inm.split(',').map(str::trim).any(|t| {
            t == "*" || t == etag || t.strip_prefix("W/") == Some(etag.as_str())
        }),
        None => if_modified_since.as_deref() == Some(last_modified.as_str()),
    };
    if not_modified {
        resp.status_code = 304;
        resp.end();
        return Ok(());
    }

    if let Some(r) = range {
        match parse_range(&r, len) {
            Some(Ok((start, end))) => {
                resp.status_code = 206;
                resp.set_header("Content-Range", format!("bytes {start}-{end}/{len}"));
                return resp.transmit_file_range(file, start, end - start + 1);
            }
            Some(Err(())) => {
                resp.status_code = 416;
                resp.set_header("Content-Range", format!("bytes */{len}"));
                resp.end();
                return Ok(());
            }
            None => {} // unsupported form (e.g. several ranges): send the whole file
        }
    }
    resp.transmit_file(file)
}

/// Parses a single `bytes=` range. `None` = not handled, `Some(Err)` = unsatisfiable.
fn parse_range(header: &str, len: u64) -> Option<Result<(u64, u64), ()>> {
    let spec = header.trim().strip_prefix("bytes=")?;
    if spec.contains(',') {
        return None;
    }
    let (a, b) = spec.split_once('-')?;
    let (a, b) = (a.trim(), b.trim());
    if a.is_empty() {
        let n: u64 = b.parse().ok()?;
        if n == 0 || len == 0 {
            return Some(Err(()));
        }
        let n = n.min(len);
        return Some(Ok((len - n, len - 1)));
    }
    let start: u64 = a.parse().ok()?;
    if start >= len {
        return Some(Err(()));
    }
    let end = if b.is_empty() {
        len - 1
    } else {
        let e: u64 = b.parse().ok()?;
        if e < start {
            return Some(Err(()));
        }
        e.min(len - 1)
    };
    Some(Ok((start, end)))
}

/// Content type by file extension.
pub fn content_type_for(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    match ext.as_str() {
        "html" | "htm" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "txt" | "log" | "md" => "text/plain; charset=utf-8",
        "csv" => "text/csv; charset=utf-8",
        "xml" => "application/xml; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "gif" => "image/gif",
        "webp" => "image/webp",
        "avif" => "image/avif",
        "ico" => "image/x-icon",
        "bmp" => "image/bmp",
        "woff" => "font/woff",
        "woff2" => "font/woff2",
        "ttf" => "font/ttf",
        "otf" => "font/otf",
        "pdf" => "application/pdf",
        "zip" => "application/zip",
        "wasm" => "application/wasm",
        "mp3" => "audio/mpeg",
        "wav" => "audio/wav",
        "ogg" => "audio/ogg",
        "mp4" => "video/mp4",
        "webm" => "video/webm",
        _ => "application/octet-stream",
    }
}
