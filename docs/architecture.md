# Proposed web application architecture for rusthttp

[← Back to README](../README.md)

> **Status: proposed.** This is a suggested way to structure a server-rendered web application on rusthttp, not a set of rules. rusthttp itself doesn't require any of it. Take what fits your project, and change what doesn't.
>
> The Rust code on this page is taken from a small sample application ("Bookshelf") that was compiled and tested against rusthttp 0.1 while writing this document. The short ❌ / ✅ fragments in §6 are illustrations.

---

## Contents

1. [Overview and principles](#1-overview-and-principles)
2. [Project structure](#2-project-structure)
3. [Entry point and routing](#3-entry-point-and-routing)
4. [Session and sign-in (`AppSession`)](#4-session-and-sign-in-appsession)
5. [API and JSON conventions](#5-api-and-json-conventions)
6. [Composing HTML](#6-composing-html)
7. [Page template and static assets](#7-page-template-and-static-assets)
8. [JavaScript organisation](#8-javascript-organisation)
9. [CSS organisation](#9-css-organisation)
10. [Frontend to backend communication](#10-frontend-to-backend-communication)
11. [Backend handlers and the HTTP-free core](#11-backend-handlers-and-the-http-free-core)
12. [Security baseline](#12-security-baseline)
13. [Caching headers](#13-caching-headers)
14. [Background tasks](#14-background-tasks)
15. [Request lifecycle](#15-request-lifecycle)
16. [Rust conventions for handlers](#16-rust-conventions-for-handlers)

---

## 1. Overview and principles

**Server-rendered pages, composed in Rust.** Each request is answered by a handler that builds the complete HTML document as a Rust string and writes it to the response. There are no template files, no view engine and no client-side framework required. Pages are made interactive with small, external JavaScript files that call JSON or HTML-fragment endpoints.

| Principle | In practice |
|---|---|
| **One entry point** | every dynamic request passes through one `route()` function: a `match` on the path |
| **Two routes per feature** | a page route (`/books`) that renders HTML, and an API route (`/bookapi`) that handles actions |
| **One handler per file** | `src/rh/book_page.rs`, `src/rh/book_api.rs` |
| **Thin handlers, HTTP-free core** | handlers read the request and write the response; data access and business rules live in plain functions with no `HttpContext` |
| **Short, synchronous handlers** | anything predictably longer than ~5–10 seconds becomes a background task ([§14](#14-background-tasks)) |
| **Errors as values** | API actions return `Result`, and `?` replaces exceptions |

**Choose one access pattern per project.** rusthttp offers explicit (`ctx: &mut HttpContext`) and ambient (`Request::*`, `Response::*`) access. This document uses the **explicit** pattern, because the compiler then tracks which functions touch the request. The structure works the same way with the ambient pattern; mixing both in one codebase makes it harder to read.

**Dependencies are the application's choice.** rusthttp has none. The sample app adds `serde` and `serde_json` for JSON, `sha2` for hashing login tokens and `getrandom` for secure random tokens, since the standard library has neither JSON nor cryptographic randomness.

---

## 2. Project structure

```
Cargo.toml
src/
    main.rs                  <-- server start-up and the route() match
    engine/                  <-- shared application plumbing
        mod.rs
        config.rs            <-- settings, read once at start-up
        api.rs               <-- JSON helpers, ApiError, Cache-Control decision
        guard.rs             <-- access checks (signed in, POST only)
        session.rs           <-- AppSession: ssid / lsid cookies
        page_template.rs     <-- the HTML shell around every page
        static_asset.rs      <-- cache-busting <link>/<script> tags
        models.rs            <-- plain data types (User, Book)
    rh/                      <-- request handlers: one per file
        home_page.rs
        book_page.rs         <-- page handler for /books
        book_api.rs          <-- API handler for /bookapi
        book_detail_page.rs  <-- /book/{id}
        not_found_page.rs
    repo/                    <-- HTTP-free core: data access and business rules
        books.rs
        login_sessions.rs
wwwroot/                     <-- single static root (served only for /assets/)
    assets/                  <-- all public static folders live under /assets/
        css/    site.css, books.css, components/book-picker.css
        js/     site.js,  books.js,  components/book-picker.js
        images/ favicon.ico, logo.png
        acc/    (optional per-module subfolders: css/, js/, images/)
App_Data/                    <-- databases, uploads: never under wwwroot
```

**Naming.** Types are `PascalCase` (`Book`, `PageTemplate`); functions, fields and modules are `snake_case`. Model fields match database columns and JSON keys, so one name is used everywhere:

```rust
#[derive(Clone, Debug, Serialize)]
pub struct Book {
    pub id: u64,
    pub user_id: u64,
    pub title: String,
}
```

---

## 3. Entry point and routing

`main.rs` starts the server and holds the router. Put **all** public static files (shared and per-module `css/`, `js/`, `images/`) inside one `/assets/` folder (`wwwroot/assets/`) and handle them with a **single `if` check** at the top of `route()`. Dynamic requests then skip filesystem lookups completely and go straight to `match path`.

```rust
fn main() -> std::io::Result<()> {
    engine::config::init();

    let mut options = ServerOptions::new("127.0.0.1:8080");
    options.server_header = None; // no platform fingerprint
    options.log = Some(default_log);

    HttpServer::bind(options)?.run(route)
}

/// The application's single entry point: every request passes through here.
fn route(ctx: &mut HttpContext) {
    let path = ctx.request.path().to_ascii_lowercase();
    let path = path.trim_end_matches('/');

    // 1. Single static file branch: all public folders live under /assets/
    if path.starts_with("/assets/") {
        let has_version = ctx.request.query_string().get("v").is_some();
        ctx.response.cache_control = Some(
            if has_version { "public, max-age=31536000, immutable" } else { "public, no-cache" }.to_string(),
        );
        if !rusthttp::web::static_files::try_serve(ctx, std::path::Path::new("wwwroot")) {
            rh::not_found_page::handle(ctx);
        }
        return;
    }

    // 2. Restore session for dynamic routes
    AppSession::restore(ctx); // ssid -> RAM, else lsid -> persistent login

    // 3. Application route match
    match path {
        "" | "/home" => rh::home_page::handle(ctx),
        "/login" => rh::login_page::handle(ctx),
        "/books" => rh::book_page::handle(ctx),
        "/bookapi" => rh::book_api::handle(ctx),
        "/favicon.ico" => {
            let _ = rusthttp::web::static_files::serve_file(ctx, std::path::Path::new("wwwroot/assets/images/favicon.ico"));
        }
        _ => {
            // Prefix routes for parameterised URLs (path segments, not query strings)
            if let Some(id) = path.strip_prefix("/book/") {
                rh::book_detail_page::handle(ctx, id);
            } else {
                rh::not_found_page::handle(ctx);
            }
        }
    }

    engine::api::apply_cache_control(ctx); // one place decides Cache-Control
}
```

* **Why one `/assets/` folder and one `if` check?** Grouping `css/`, `js/`, `images/`, and module folders (`acc/js/`, `hostel/css/`, etc.) under `wwwroot/assets/` means every dynamic request does **1 prefix check** (and zero disk `stat` calls), keeps one clear security boundary, and maps to a single `location /assets/` rule in Nginx or a CDN.
* **Normalise once:** lowercase and trim the trailing slash, so `/Books/` and `/books` are the same route. (Skip lowercasing if a path segment is case-sensitive.)
* **Parameters in the path, not the query string**, for page URLs: `/book/42` rather than `/book?id=42`.
* **Code before and after the `match`** is the place for work every request needs: static assets and session restore before, and the caching decision after.
* For method matching, captured segments and sub-routers, see [README §3](../README.md#3-routing-yours-by-design).

---

## 4. Session and sign-in (`AppSession`)

rusthttp has no session object; this is a proposed design built from cookies and a map in memory.

| Piece | Role |
|---|---|
| `ssid` cookie | random token, key into an in-memory map (`RwLock<HashMap<String, SessionState>>`). Fast path for every request |
| `lsid` cookie | optional "remember me" token. Only its **SHA-256 hash** is stored, in a database table (`login_sessions`) |
| restore | `ssid` found in memory: done. Otherwise a valid `lsid`: look up the user, issue a fresh `ssid` |
| sliding expiry | renewed only when less than 1/12 of the window remains, to avoid a write on every request |
| cookie flags | `HttpOnly`, `SameSite=Lax`, `Secure` when served over HTTPS (behind a proxy: `X-Forwarded-Proto: https`) |

The in-memory map is lost when the process restarts. Users with an `lsid` are signed back in automatically; anonymous session state is not durable.

```rust
pub struct AppSession;

impl AppSession {
    /// Called by the router before dispatch.
    pub fn restore(ctx: &mut HttpContext) {
        // Fast path: ssid -> RAM
        if let Some(ssid) = ctx.request.cookies().get("ssid").map(str::to_string) {
            if let Some(user) = Self::lookup(&ssid) {
                ctx.items.insert(USER_ID.to_string(), user.id.to_string());
                return;
            }
        }
        // Fallback: lsid -> persistent login record (database), then issue a fresh ssid
        if let Some(lsid) = ctx.request.cookies().get("lsid").map(str::to_string) {
            if let Some(user) = crate::repo::login_sessions::find_user(&sha256_hex(&lsid)) {
                Self::login(ctx, user, false);
            }
        }
    }

    fn lookup(ssid: &str) -> Option<User> {
        let window = Duration::from_secs(super::config::get().session_hours * 3600);
        let mut map = sessions().write().ok()?;
        let state = map.get_mut(ssid)?;
        let now = Instant::now();
        if state.expires <= now {
            map.remove(ssid);
            return None;
        }
        // Sliding expiry, renewed only when less than 1/12 of the window remains
        if state.expires - now < window / 12 {
            state.expires = now + window;
        }
        Some(state.user.clone())
    }
}

fn cookie(ctx: &HttpContext, name: &str, value: &str) -> HttpCookie {
    let https = ctx.request.header("x-forwarded-proto") == Some("https");
    HttpCookie::new(name, value)
        .with_http_only(true)
        .with_same_site(SameSite::Lax)
        .with_secure(https)
}

fn new_token() -> String {
    let mut bytes = [0u8; 32];
    getrandom::getrandom(&mut bytes).expect("OS random source unavailable");
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
```

The resolved user id is stored in `ctx.items`, so handlers ask `AppSession::user(ctx)` without parsing cookies again:

```rust
let Some(me) = AppSession::user(ctx) else {
    ctx.response.redirect("/login");
    return;
};
```

---

## 5. API and JSON conventions

* **Keys are `snake_case`**, the same names as the model fields and database columns.
* **One envelope for every JSON response:** `{ "success": true, "message": "...", "data": {...}, "items": [...] }`. The frontend always branches on `success`.
* **Errors are values.** API actions return `Result<(), ApiError>`; `?` passes an error to the dispatcher, which writes it once.

```rust
/// An error an API action can return; `?` propagates it to the dispatcher.
pub struct ApiError {
    pub status: u16,
    pub message: String,
}

pub type ApiResult = Result<(), ApiError>;

pub fn write_json<T: Serialize>(ctx: &mut HttpContext, value: &T) {
    ctx.response.content_type = "application/json; charset=utf-8".to_string();
    match serde_json::to_string(value) {
        Ok(s) => ctx.response.write(s),
        Err(_) => ctx.response.write(r#"{"success":false,"message":"Serialization error"}"#),
    }
}

pub fn write_success(ctx: &mut HttpContext, message: &str) {
    write_json(ctx, &json!({ "success": true, "message": message }));
}

pub fn write_items<T: Serialize>(ctx: &mut HttpContext, items: &[T]) {
    write_json(ctx, &json!({ "success": true, "message": "Success", "items": items }));
}

pub fn write_error(ctx: &mut HttpContext, e: &ApiError) {
    ctx.response.status_code = e.status;
    write_json(ctx, &json!({ "success": false, "message": e.message }));
}
```

---

## 6. Composing HTML

Write HTML as **multi-line raw strings** (`r#"..."#`) with `format!` or `write!`, so the markup keeps its shape. Avoid long chains of one-line `push_str` calls joined with `+`: they hide the structure and make encoding mistakes easy to miss.

**Two phases:** first **collect** the values (run the logic, encode the text), then **compose** the HTML in one block.

```rust
// ❌ Avoid: HTML shape hidden, logic tangled into markup
out.push_str("<div class=\"card-book\" data-id=\"");
out.push_str(&book.id.to_string());
out.push_str("\"><strong>");
out.push_str(&book.title); // not encoded!
out.push_str("</strong></div>");
```

```rust
// ✅ Phase 1: collect and encode
let title = html_encode(&book.title);
let status = if book.stock == 0 { "Sold out" } else if book.stock < 5 { "Low stock" } else { "In stock" };

// ✅ Phase 2: compose in one block
let card = format!(r#"
<div class="card-book" data-id="{id}">
    <strong>{title}</strong><br>
    Status: {status}
    <button type="button" class="btn-edit">Edit</button>
</div>"#, id = book.id);
```

**Split only around control flow** (loops, `if`/`match`), and keep each piece a readable multi-line block. `std::fmt::Write` lets `write!` append to a `String`:

```rust
/// Shared by the page (first render) and the API (refresh).
pub fn render_book_list(books: &[Book]) -> String {
    let mut out = String::new();
    let _ = write!(out, r#"
<div class="book-list">"#);
    for book in books {
        let title = html_encode(&book.title);
        let _ = write!(out, r#"
    <div class="card-book" data-id="{}">
        <strong>{title}</strong>
        <button type="button" class="btn-delete">Delete</button>
    </div>"#, book.id);
    }
    out.push_str("\n</div>");
    out
}
```

| Rule | Detail |
|---|---|
| String forms | `r#"..."#` for multi-line HTML (double quotes need no escaping); `format!` / `write!` when values are inserted; `"..."` for short single tags |
| Encoding | text content: `html_encode(v)`; attribute values: `html_attribute_encode(v)`; values inside `<script>`: `serde_json::to_string(&v)` |
| Literal braces | inside `format!`, write `{{` and `}}` for literal `{` and `}` (inline CSS or JavaScript) |
| Buttons | any `<button>` that triggers JavaScript declares `type="button"`; a button inside a `<form>` otherwise submits it |
| Accessibility | semantic elements; `aria-label` or `aria-labelledby` on inputs and icon buttons |
| Separation | never insert raw user markup; prefer `data-` attributes and delegated listeners over inline `onclick` |

---

## 7. Page template and static assets

### `PageTemplate`: the shell around every page

One struct sets the title, description, body class, shared CSS and JavaScript, the navigation bar, and slots for page-specific tags.

```rust
#[derive(Default)]
pub struct PageTemplate {
    pub title: String,
    pub description: String,
    pub body_class: String,
    /// Page-specific tags for <head> (page CSS, data islands).
    pub extra_head: String,
    /// Page-specific tags before </body> (page scripts).
    pub extra_foot: String,
}

impl PageTemplate {
    pub fn render(&self, ctx: &HttpContext, body: &str) -> String {
        let site = &super::config::get().site_name;
        let title = html_encode(&self.title);
        let description = html_attribute_encode(&self.description);
        let body_class = html_attribute_encode(&self.body_class);
        let site_css = static_asset::css(ctx, "/assets/css/site.css");
        let site_js = static_asset::script(ctx, "/assets/js/site.js");
        let nav = match AppSession::user(ctx) {
            Some(u) => format!(r#"<a href="/books">My books</a> <span>{}</span>"#, html_encode(&u.display_name)),
            None => r#"<a href="/login">Sign in</a>"#.to_string(),
        };
        let extra_head = &self.extra_head;
        let extra_foot = &self.extra_foot;

        format!(
            r#"<!DOCTYPE html>
<html lang="en">
<head>
    <meta charset="utf-8">
    <meta name="viewport" content="width=device-width, initial-scale=1">
    <title>{title} - {site}</title>
    <meta name="description" content="{description}">
    {site_css}
    {extra_head}
</head>
<body class="{body_class}">
    <nav class="navbar"><a href="/" class="brand">{site}</a> {nav}</nav>
    <main class="container">
{body}
    </main>
    {site_js}
    {extra_foot}
</body>
</html>"#
        )
    }
}
```

A page handler then only describes its own content:

```rust
pub fn handle(ctx: &mut HttpContext) {
    let pt = PageTemplate {
        title: "Home".to_string(),
        description: "Welcome".to_string(),
        body_class: "page-home".to_string(),
        extra_head: static_asset::css(ctx, "/assets/css/home.css"),
        ..Default::default()
    };
    let body = r#"
        <section class="content">
            <h1>Welcome</h1>
        </section>"#;
    let html = pt.render(ctx, body);
    write_page(ctx, html);
}
```

### `static_asset`: cache-busting

Every CSS and JavaScript reference gets `?v=<file modified time>`, so browsers fetch a new copy as soon as the file changes, and otherwise revalidate cheaply.

```rust
pub fn css(ctx: &HttpContext, path: &str) -> String {
    format!(r#"<link rel="stylesheet" href="{}?v={}">"#, html_attribute_encode(path), version(ctx, path))
}

pub fn script(ctx: &HttpContext, path: &str) -> String {
    format!(r#"<script src="{}?v={}" defer></script>"#, html_attribute_encode(path), version(ctx, path))
}

/// A reusable widget: its stylesheet plus its script.
pub fn component(ctx: &HttpContext, name: &str) -> String {
    format!(
        "{}\n{}",
        css(ctx, &format!("/assets/css/components/{name}.css")),
        script(ctx, &format!("/assets/js/components/{name}.js"))
    )
}

/// Read the timestamp on every call: a cached value would keep an old URL after an edit.
fn version(ctx: &HttpContext, path: &str) -> u64 {
    let file = ctx.request.map_path(&format!("~/wwwroot{path}"));
    std::fs::metadata(file)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs())
        .unwrap_or(0)
}
```

* Use `static_asset` for **every** CSS and JavaScript reference, including `site.css` and `site.js`.
* **Don't memoise `version()`** in a map: a file can be edited while the server runs, and a cached version would keep serving the old URL. A metadata lookup per tag is cheap.

---

## 8. JavaScript organisation

1. **Only data inline.** The server passes values to JavaScript through small inline "data islands", always serialised with `serde_json::to_string`, never hand-built string literals. Numbers already parsed as integers may be inserted directly. No functions or logic inline.

   ```rust
   let books_json = serde_json::to_string(&books).unwrap_or_else(|_| "[]".to_string());
   // in extra_head:
   format!("<script>const books = {books_json};</script>")
   ```
2. **Behaviour in external files**, loaded with `static_asset::script`.
3. **File scope:**
   * `/assets/js/site.js`: app-wide behaviour; guard element lookups (`if (!el) return;`) because it runs on every page.
   * `/assets/js/<page>.js`: one page's behaviour.
   * `/assets/js/components/<name>.js`: reusable widgets. Expose a constructor, take data through an `options` object, query only inside the mount element, provide `destroy()`.
4. **Timing.** Data islands come before the scripts that read them. Scripts are emitted with `defer`, or wait for `DOMContentLoaded`.
5. **Print documents.** A route whose output is meant for printing or PDF generation should be complete, static HTML with no JavaScript, so printing never depends on script timing.

---

## 9. CSS organisation

1. **App-wide** `/assets/css/site.css`: reset, layout, colours, navigation bar, footer.
2. **Page** `/assets/css/<page>.css`: scoped under the page's body class, e.g. `.page-books .card { ... }`.
3. **Component** `/assets/css/components/<name>.css`: scoped by a component prefix, e.g. `.bookpicker-item`.
4. **Dynamic values** as CSS custom properties in a small inline block (`<style>:root {{ --brand: #E0F3EF; }}</style>` inside `format!`); the rules themselves stay in `.css` files.
5. **Print documents:** a self-contained `<style>` block in `<head>` instead of external files, so headless printing doesn't wait on extra requests. Normal pages keep using versioned external CSS.

---

## 10. Frontend to backend communication

Mutating calls send `FormData` with an `action` field to the feature's API route. rusthttp parses both multipart and URL-encoded bodies into `ctx.request.form()`, so `FormData` works without extra code.

```javascript
// site.js: returns the parsed JSON envelope
async function apiPost(url, formData) {
    const res = await fetch(url, { method: 'POST', body: formData });
    if (!res.ok && res.status !== 400 && res.status !== 404) throw new Error('Server error ' + res.status);
    return await res.json();
}

async function addBook() {
    const fd = new FormData();
    fd.append('action', 'save');
    fd.append('id', '0');
    fd.append('title', document.getElementById('book-title').value);

    const data = await apiPost('/bookapi', fd);
    if (data.success) {
        await refreshBooks();
    } else {
        alert(data.message);
    }
}
```

For lists that are rendered on the server, an action can return a **pre-rendered HTML fragment** instead of JSON. The page and the API share the same Rust render function, so the first render and a refresh produce identical markup:

```javascript
// site.js: helper for HTML-fragment endpoints
async function apiPostText(url, formData) {
    const res = await fetch(url, { method: 'POST', body: formData });
    if (!res.ok) throw new Error('Server error ' + res.status);
    return await res.text();
}

async function refreshBooks() {
    const fd = new FormData();
    fd.append('action', 'get-html');
    document.getElementById('div-my-books').innerHTML = await apiPostText('/bookapi', fd);
}
```

---

## 11. Backend handlers and the HTTP-free core

### The action dispatcher

One API handler per feature reads `action` and dispatches. Each action returns `ApiResult`; errors are written in one place.

```rust
/// The API endpoint for the books feature: one route, many actions.
pub fn handle(ctx: &mut HttpContext) {
    let action = ctx.request.item("action").unwrap_or("").trim().to_ascii_lowercase();
    let result = match action.as_str() {
        "get-json" => get_json(ctx),
        "get-html" => get_html(ctx),
        "save" => save(ctx),
        "delete" => delete(ctx),
        _ => Err(ApiError::bad_request(format!("Unknown action: {action}"))),
    };
    if let Err(e) = result {
        api::write_error(ctx, &e);
    }
}
```

### An action: validate, authorise the row, call the core

```rust
fn save(ctx: &mut HttpContext) -> ApiResult {
    let me = guard::mutating(ctx)?;
    let id: u64 = ctx.request.form()["id"].parse().unwrap_or(0);
    let title = ctx.request.form()["title"].trim().to_string();
    if title.is_empty() {
        return Err(ApiError::bad_request("Title is required"));
    }
    if id == 0 {
        repo::books::insert(me.id, &title);
        api::write_success(ctx, "Book added");
    } else {
        if !repo::books::is_owned_by(id, me.id) {
            return Err(ApiError::not_found()); // 404, not 403: don't reveal it exists
        }
        repo::books::update(id, &title);
        api::write_success(ctx, "Book updated");
    }
    Ok(())
}
```

* **Row ownership:** scope every query by the owner (`WHERE id = ? AND user_id = ?`), or check ownership first. Answer **404** when it fails, so other users' ids aren't confirmed.
* **One save action:** `id == 0` inserts, otherwise updates.
* **Thin handlers:** read input, check access, call the core, write output. Nothing else.

### The HTTP-free core

`src/repo/` contains data access and business rules with **no `HttpContext`**. That keeps them reusable (from handlers, background tasks, command-line tools) and testable with plain `cargo test`, without starting a server:

```rust
pub fn is_owned_by(id: u64, user_id: u64) -> bool {
    store().lock().unwrap().iter().any(|b| b.id == id && b.user_id == user_id)
}

#[cfg(test)]
mod tests {
    // The core is testable with plain cargo test: no server, no HTTP.
    #[test]
    fn insert_and_ownership() {
        let id = super::insert(42, "Core test");
        assert!(super::is_owned_by(id, 42));
        assert!(!super::is_owned_by(id, 43));
    }
}
```

Handlers themselves are testable too, in memory: `HttpContext::from_raw(...)`, call `route(&mut ctx)`, inspect the output (see [README §11](../README.md#11-testing-handlers-without-a-socket)).

---

## 12. Security baseline

### Guards

Access checks return `Result`, so a handler states its requirements in one line with `?`:

```rust
/// The signed-in user, or 401.
pub fn logged_in(ctx: &HttpContext) -> Result<User, ApiError> {
    super::session::AppSession::user(ctx).ok_or_else(|| ApiError::new(401, "Not signed in"))
}

/// State-changing actions: POST only, and signed in.
pub fn mutating(ctx: &HttpContext) -> Result<User, ApiError> {
    if !ctx.request.is_post() {
        return Err(ApiError::new(405, "POST required"));
    }
    logged_in(ctx)
}
```

### Checklist

* **Mutations only by POST**, with `SameSite=Lax` session cookies; this blocks the common cross-site request forgery paths. Add a CSRF token for higher-risk actions.
* **Encode all output** ([§6](#6-composing-html)); never insert user input as raw HTML.
* **Uploads:**
  1. store them outside the web root (`App_Data/uploads/`), never under `wwwroot`;
  2. allow only known file extensions;
  3. generate the stored file name (a random token plus the extension); never use the client's file name as a path (`PostedFile::safe_file_name()` is for display);
  4. set `ServerOptions::max_body_bytes` to the largest upload you accept.
* **Secrets and data files** (`App_Data/`, configuration) live outside `wwwroot`, so the static file server can never return them.
* **Hash persistent tokens** (`lsid`) before storing them; compare hashes.

---

## 13. Caching headers

| Response | `Cache-Control` | Paired with |
| :--- | :--- | :--- |
| Public-facing HTML pages | `no-cache` | `ETag` (hash of rendered HTML) -> `If-None-Match` answered with `304 Not Modified` |
| Versioned static files (`.css`, `.js` with `?v=...`) and images | `public, max-age=31536000, immutable` | Versioned URLs via `StaticAsset` (`?v=timestamp`) |
| Unversioned static files (e.g., `/favicon.ico`, direct images) | `public, no-cache` | Revalidates on change while allowing public caching |
| Admin pages, APIs, dynamic forms, 404s, redirects | `no-store` | (none) |

**Decide in one place.** The router calls `apply_cache_control` after every handler. Pages that are safe to cache opt in (by calling `send_public_html`); everything else defaults to `no-store`, which is the safe choice for new pages:

```rust
/// Called once by the router after every handler.
pub fn apply_cache_control(ctx: &mut HttpContext) {
    if ctx.response.headers_written() || ctx.response.cache_control.is_some() {
        return; // streamed responses and handlers that chose explicitly
    }
    let public = ctx.items.contains_key(PUBLIC_HTML) && ctx.response.status_code == 200;
    ctx.response.cache_control = Some(if public { "no-cache" } else { "no-store" }.to_string());
}

/// Sends a public page with an ETag, answering 304 when the browser already has it.
pub fn send_public_html(ctx: &mut HttpContext, html: &str) {
    let mut h = DefaultHasher::new();
    html.hash(&mut h);
    let etag = format!("\"{:016x}\"", h.finish());

    ctx.items.insert(PUBLIC_HTML.to_string(), "1".to_string());
    ctx.response.set_header("ETag", etag.clone());

    let matches = ctx
        .request
        .header("if-none-match")
        .map(|v| v.split(',').map(str::trim).any(|t| t == etag || t == "*" || t.strip_prefix("W/") == Some(etag.as_str())))
        .unwrap_or(false);
    if matches {
        ctx.response.status_code = 304;
        return;
    }
    ctx.response.write(html);
}
```

**Fingerprints.** rusthttp sends only `Server: rusthttp`; set `ServerOptions::server_header = None` to omit it. There are no other platform markers in responses or error pages.

---

## 14. Background tasks

Work that predictably takes longer than about 5–10 seconds doesn't belong in a request. Use three layers:

1. **A task tracker:** id → status, progress, result, owner. In memory (`Mutex<HashMap<u64, Job>>`) or a database table when tasks must survive a restart.
2. **A fixed pool of background workers** fed by a bounded queue; it does the work and updates the tracker. Answer `503` when the queue is full.
3. **Two small endpoints:** "start" returns the task id at once (`202`); "status" is polled by the page every few seconds.

* Check the **owner** on every status request.
* After a restart, an in-memory tracker is empty: the page must handle "no such task" gracefully.
* Copy values out of the request before queuing; never pass the `HttpContext` to a task.

A complete runnable version is [`examples/background_jobs.rs`](../examples/background_jobs.rs), and the reasoning behind it is in [How rusthttp handles connections, §9](connection-handling.md#9-the-fix-long-work-becomes-a-background-job).

---

## 15. Request lifecycle

```text
HTTP request
  │
  ▼
rusthttp server: parse, limits, keep-alive (see connection-handling.md)
  │
route(ctx)                                              src/main.rs
  │
  ├──► Static files (single check: /assets/ -> try_serve under wwwroot + ETag / 304 / ranges)
  │
  ├──► AppSession::restore(ctx)        ssid → RAM; else lsid → database → new ssid
  │
  ├──► match path → handler                              src/rh/*.rs
  │       │
  │       ├── page handler:  guard / session check → collect values → PageTemplate::render
  │       │                  → write_page (or send_public_html for public pages)
  │       │
  │       └── API handler:   read action → guard::mutating()? → validate
  │                          → authorise row → repo call → JSON or HTML fragment
  │
  ├──► apply_cache_control(ctx)        no-cache for public pages, no-store otherwise
  │
  ▼
rusthttp completes the response (Content-Length or chunked) → connection kept or closed
```

---

## 16. Rust conventions for handlers

* **No `unwrap()` on input.** Parse with `.parse().unwrap_or(default)` or return an `ApiError`. A panic becomes a `500`, but it's not a substitute for validation.
* **Don't hold a lock across slow work.** Copy what you need out of a `Mutex`/`RwLock`, release it, then do the work.
* **Shared state is explicit:** `OnceLock` for things initialised once (configuration), `RwLock`/`Mutex` for shared maps (sessions, caches). Keep the number of globals small.
* **Build strings efficiently:** `write!` into one `String` instead of many temporary strings; `String::with_capacity` for large pages.
* **Borrow request data, copy only when needed:** `ctx.request.form()["title"]` is a `&str`; call `.to_string()` only when it must outlive the borrow.
* **Keep handlers short.** Throughput is `workers ÷ handler time`; long work goes to background tasks ([§14](#14-background-tasks)).

---

[← Back to README](../README.md)
