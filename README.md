# rusthttp

**A zero-dependency, synchronous HTTP/1.1 web server and toolkit for Rust.**
Standard library only. No async runtime. No framework. A `match` router and plain functions.

rusthttp gives you the web-development baseline and stops there: it parses HTTP safely, reads every kind of input (query string, form posts, file uploads, cookies, headers, raw body), writes every kind of output (buffered, streamed, files, redirects, cookies) and serves static files. Routing style, templates, sessions, authentication and data access stay in your application.

It follows the design of [cshttp](https://github.com/adriancs2/cshttp) (the C# version): three tiers, a classic `Request` / `Response` API, and synchronous handlers. The API comes in **two flavours**, and you choose.

**Further reading:**

- [Specification and feature coverage (RFC 9112)](docs/specification.md)
- [How rusthttp handles connections](docs/connection-handling.md)
- [Proposed web application architecture](docs/architecture.md)
- [Server-Sent Events](docs/server-sent-events.md)

---

## Contents

1. [Getting started](#1-getting-started)
2. [Accessing Request and Response: two patterns](#2-accessing-request-and-response-two-patterns)
3. [Routing: yours, by design](#3-routing-yours-by-design)
4. [Reading the request](#4-reading-the-request)
5. [Writing the response](#5-writing-the-response)
6. [Cookies](#6-cookies)
7. [File uploads](#7-file-uploads)
8. [Streaming a response](#8-streaming-a-response)
9. [Static files](#9-static-files)
10. [Running the server](#10-running-the-server)
11. [Testing handlers without a socket](#11-testing-handlers-without-a-socket)
12. [API reference](#12-api-reference)
13. [Things to take note of](#13-things-to-take-note-of)
14. [How rusthttp handles connections](#14-how-rusthttp-handles-connections)
15. [What is not included](#15-what-is-not-included)
16. [Build, test, examples](#16-build-test-examples)

---

## 1. Getting started

```toml
[dependencies]
rusthttp = "0.1"
```

or `cargo add rusthttp`. Source: <https://github.com/adriancs2/rusthttp>.

The smallest app:

```rust,no_run
use rusthttp::{Request, Response, WebApp};

fn main() -> std::io::Result<()> {
    WebApp::run(8080, || {
        Response::write(format!("Hello, {}!", Request::query("name")));
    })
}
```

Run it and open `http://127.0.0.1:8080/?name=World`.

---

## 2. Accessing Request and Response: two patterns

For every request, the server creates **one `HttpContext`**: the request, its response, and a small `items` map for your own per-request values. It exists only while your handler runs:

```text
bytes arrive ─► server builds HttpContext ─► your handler runs ─► response sent ─► HttpContext dropped
                                              ▲ the context lives only here ▲
```

There are two ways for your code to reach that context. Both reach the **same object**; only the access path differs.

| | Pattern 1: ambient (implicit) | Pattern 2: explicit (parameter) |
|---|---|---|
| Handler | `fn page()` | `fn page(ctx: &mut HttpContext)` |
| Read a form field | `Request::form("name")` | `ctx.request.form()["name"]` |
| Write output | `Response::write("hi")` | `ctx.response.write("hi")` |
| Feels like | ASP.NET Web Forms `HttpContext.Current`, classic ASP, PHP, cshttp | Rust, Go, Express, ASP.NET Core |

### Pattern 1: ambient (implicit, global-style access)

**How it works.** Just before the server calls an ambient handler, it puts that request's `HttpContext` into a **thread-local slot** of the worker thread running it. `Request::*` and `Response::*` read that slot. When the handler returns (or panics), the slot is cleared.

The syntax looks global, but the storage isn't: each worker thread has its own slot. Two requests handled at the same moment by two workers each see only their own request, never each other's.

The benefit: any function, at any depth, can reach the request without it being passed down.

```rust
use rusthttp::{ambient, HttpContext, Request, Response};

fn profile_page() {
    let user = current_user();                     // no parameters needed
    Response::write(format!("Hello, {user}!"));
}

fn current_user() -> String {                      // deep helper, still sees the request
    Request::cookie("user").unwrap_or_else(|| "guest".to_string())
}

let (mut ctx, out) = HttpContext::from_raw(b"GET /profile HTTP/1.1\r\nCookie: user=Ann\r\n\r\n").unwrap();
ambient::enter(&mut ctx, profile_page);            // the server does this for you
ctx.response.complete().unwrap();
assert!(out.text().ends_with("Hello, Ann!"));
```

#### Caveat: the ambient context stays on the handler's thread

Because the slot belongs to one thread, the context **does not travel** to other threads or to code that runs later:

| Where your code runs | Ambient works? | Why |
|---|---|---|
| Plain function calls, any depth, during the handler | ✅ | same thread, slot is set |
| After the handler has returned | ❌ | slot cleared, request is over |
| `std::thread::spawn`, a thread pool, a background job | ❌ | different thread: `Request::*` **panics** with a clear message |
| Threads from `std::thread::scope` inside the handler | ❌ | still different threads |
| An async future you `block_on` **on the handler's thread** | ✅ while it stays on that thread | same thread |
| A multi-threaded async runtime (e.g. Tokio) | ❌ don't rely on it | after an `.await` a task may resume on another thread |
| Timers or callbacks that fire later | ❌ | different thread and/or after the request ended |

This is the main difference from cshttp: .NET's `AsyncLocal` automatically flows into `Task.Run` and across `await`, and Rust has no equivalent. The rule is simple: **read what you need on the request thread, and hand copies to other threads.**

```rust
use rusthttp::{ambient, HttpContext, Request, Response};

fn send_welcome() {
    let user = Request::cookie("user").unwrap_or_default();   // 1. copy on the request thread

    let worker = std::thread::spawn(move || {
        // Request::cookie("user") here would panic: no current HttpContext on this thread.
        assert!(!ambient::is_active());
        format!("email queued for {user}")                     // 2. use the copy
    });

    Response::write(worker.join().unwrap());                  // 3. back on the request thread
}

let (mut ctx, out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\nCookie: user=Ann\r\n\r\n").unwrap();
ambient::enter(&mut ctx, send_welcome);
ctx.response.complete().unwrap();
assert!(out.text().ends_with("email queued for Ann"));
```

For long work handed to a background job, the same rule applies: put ids and values in the job, never the context. See [the connection story, section 9](docs/connection-handling.md#9-the-fix-long-work-becomes-a-background-job).

Two more ambient notes:
* Getters return **copies** (`String`, `NameValueCollection`, `PostedFile`). For a large upload, use `Request::save_file(...)` or borrow with `ambient::with(|ctx| ...)`.
* Don't call `Request::*` inside an `ambient::with` closure: that would create two mutable references to one context, so it panics. Use the `ctx` the closure gives you.

### Pattern 2: explicit (passed in as a parameter)

**How it tracks the request.** Your handler receives `ctx: &mut HttpContext`, an **exclusive borrow** of that request's context. You pass `ctx` (or just `&ctx.request`) down to the functions that need it. Tracking is the call chain itself: whoever holds `ctx` is working on that request, and each function's signature shows what it touches.

```rust
use rusthttp::{HttpContext, HttpRequest};

fn profile_page(ctx: &mut HttpContext) {
    let user = current_user(&ctx.request);         // pass only what the helper needs
    ctx.response.write(format!("Hello, {user}!"));
}

fn current_user(req: &HttpRequest) -> String {     // signature says: reads the request, writes nothing
    req.cookies().get("user").unwrap_or("guest").to_string()
}

let (mut ctx, out) = HttpContext::from_raw(b"GET /profile HTTP/1.1\r\nCookie: user=Ann\r\n\r\n").unwrap();
profile_page(&mut ctx);
ctx.response.complete().unwrap();
assert!(out.text().ends_with("Hello, Ann!"));
```

Because it's an exclusive borrow, the compiler guarantees **exactly one piece of code can write to the response at a time**, and **no code can keep the context after the request**. That's what makes the explicit pattern safe with threads.

**Spawning a thread with the context doesn't compile.** A spawned thread may outlive the request, so the compiler refuses to let `ctx` into it:

```rust,compile_fail
use rusthttp::HttpContext;

fn handler(ctx: &mut HttpContext) {
    std::thread::spawn(move || {
        ctx.response.write("too late"); // error: borrowed data escapes outside of function
    });
}
```

**The fix is the same as pattern 1: copy out, work, write back.** Here three tasks run in parallel with scoped threads, which are guaranteed to finish before the handler returns:

```rust
use rusthttp::HttpContext;

fn dashboard(ctx: &mut HttpContext) {
    let user = ctx.request.query_string()["user"].to_string();       // copy out

    let (orders, messages) = std::thread::scope(|s| {
        let a = s.spawn(|| format!("{user} has 3 orders"));           // borrow the copy
        let b = s.spawn(|| format!("{user} has 2 messages"));
        (a.join().unwrap(), b.join().unwrap())
    });                                                               // all threads done here

    ctx.response.write(format!("{orders}, {messages}"));              // write back
}

let (mut ctx, out) = HttpContext::from_raw(b"GET /?user=Ann HTTP/1.1\r\n\r\n").unwrap();
dashboard(&mut ctx);
ctx.response.complete().unwrap();
assert!(out.text().ends_with("Ann has 3 orders, Ann has 2 messages"));
```

`HttpContext` deliberately can't be shared between threads at all: one request is handled by one thread, start to finish.

### Mixing the two

They share the same objects, so you can switch per function. An explicit handler can run an ambient-style function, and an ambient handler can borrow the full context for a moment:

```rust
use rusthttp::{ambient, HttpContext, Request, Response};

fn route(ctx: &mut HttpContext) {
    match ctx.request.path().as_str() {
        "/legacy" => ambient::enter(ctx, legacy_page), // ambient only during this call
        _ => ctx.response.write("explicit"),
    }
}

fn legacy_page() {
    Response::write(format!("hello {}", Request::query("name")));
    ambient::with(|ctx| ctx.response.set_header("X-Mode", "borrowed"));
}

let (mut ctx, out) = HttpContext::from_raw(b"GET /legacy?name=Ann HTTP/1.1\r\n\r\n").unwrap();
route(&mut ctx);
ctx.response.complete().unwrap();
assert!(out.text().ends_with("hello Ann"));
```

`examples/explicit_style.rs` and `examples/ambient_style.rs` are **the same app written in each pattern**. Read them side by side.

### After the request ends: there is no "null"

Rust has no null references. Instead, once a request is finished, both patterns make the old request **unreachable**:

| | Pattern 1: ambient | Pattern 2: explicit |
|---|---|---|
| After the handler returns | `Request::*` **panics** ("no current HttpContext"); `ambient::try_with` returns **`None`**, the closest thing to null | keeping a reference **doesn't compile** |
| In another thread | same as above | can't get there (doesn't compile) |
| When it's detected | at run time | at compile time, before the program ever runs |

```rust
use rusthttp::{ambient, HttpContext, Request};

let (mut ctx, _out) = HttpContext::from_raw(b"GET /?q=1 HTTP/1.1\r\n\r\n").unwrap();

let during = ambient::enter(&mut ctx, || ambient::try_with(|c| c.request.path()));
let after = ambient::try_with(|c| c.request.path());

assert_eq!(during.as_deref(), Some("/"));   // inside the request: the context is there
assert_eq!(after, None);                    // request over: None, never a stale request
```

```rust,compile_fail
use rusthttp::{HttpContext, HttpRequest};

// Trying to keep the request beyond the handler: rejected by the compiler.
fn keep(ctx: &mut HttpContext) -> &'static HttpRequest {
    &ctx.request
}
```

**When the client leaves early** (closes the tab mid-request), the context does *not* disappear: it stays valid until your handler returns, so your code never touches freed memory. What changes is that sending fails: `ctx.response.flush()` returns `Err`, and `ctx.response.is_client_disconnected()` becomes `true`. Check it in long loops and stop early:

```rust,no_run
use rusthttp::HttpContext;

fn export(ctx: &mut HttpContext) {
    for row in 0..1_000_000 {
        ctx.response.write(format!("row {row}\n"));
        if row % 1000 == 0 && ctx.response.flush().is_err() {
            return; // the client is gone: stop working for nobody
        }
    }
}
```

---

## 3. Routing: yours, by design

rusthttp **does not route**. It gives you the path and the method, and you decide what runs. There is no router type, no route table, no attributes and no macros.

That's deliberate:
* **Routing is application style, not baseline.** MVC controllers, route tables, attribute routing and file-based routing are all valid choices; a baseline toolkit shouldn't pick one for you.
* **One place, no magic.** Every URL your app answers is visible in one `match`. Nothing is registered at startup or discovered by reflection.
* **Debuggable and fast.** It's ordinary code: step through it, put a breakpoint on a branch. Rust compiles a `match` on strings into direct comparisons.
* **It's how cshttp works**, and how classic C# `switch` routers look:

```csharp
// C# (cshttp / ASP.NET Web Forms style)
switch (Request.Path.ToLower())
{
    case "/":        HomePage();     break;
    case "/login":   LoginPage();    break;
    case "/logout":  Logout();       break;
    default:         NotFoundPage(); break;
}
```

```rust,no_run
// Rust, ambient pattern: the same shape
use rusthttp::{Request, Response, WebApp};

fn main() -> std::io::Result<()> {
    WebApp::run(8080, || match Request::path().to_ascii_lowercase().as_str() {
        "/" => home_page(),
        "/login" => login_page(),
        "/logout" => logout(),
        _ => not_found_page(),
    })
}

fn home_page() { Response::write("home") }
fn login_page() { Response::write("login") }
fn logout() { Response::redirect("/") }
fn not_found_page() {
    Response::set_status_code(404);
    Response::write("not found");
}
```

### A fuller router: methods, parameters, areas, 404 and 405

Rust's `match` can match the **method and the path segments together**, including segments captured as variables. One `match` covers what route tables usually do:

```rust
use rusthttp::HttpContext;

fn route(ctx: &mut HttpContext) {
    let method = ctx.request.http_method().to_string();
    let path = ctx.request.path().to_ascii_lowercase();       // case-insensitive URLs
    let segments: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();

    match (method.as_str(), segments.as_slice()) {
        ("GET", []) => ctx.response.write("home"),                        // "/"
        ("GET", ["login"]) => ctx.response.write("login form"),            // "/login"
        ("POST", ["login"]) => ctx.response.write("logging in"),
        (_, ["login"]) => method_not_allowed(ctx, "GET, POST"),

        ("GET", ["member", id]) => match id.parse::<u64>() {               // "/member/42"
            Ok(id) => ctx.response.write(format!("member {id}")),
            Err(_) => not_found(ctx),
        },
        ("GET", ["api", "members", id, "photos"]) => {                      // "/api/members/42/photos"
            ctx.response.content_type = "application/json".to_string();
            ctx.response.write(format!(r#"{{"member":"{id}","photos":[]}}"#));
        }

        (_, ["admin", rest @ ..]) => admin_area(ctx, rest),                // everything under /admin/
        _ => not_found(ctx),
    }
}

/// A sub-router for one area of the site.
fn admin_area(ctx: &mut HttpContext, rest: &[&str]) {
    match rest {
        [] => ctx.response.write("admin home"),
        ["users"] => ctx.response.write("admin users"),
        _ => not_found(ctx),
    }
}

fn not_found(ctx: &mut HttpContext) {
    ctx.response.status_code = 404;
    ctx.response.write("Not found");
}

fn method_not_allowed(ctx: &mut HttpContext, allowed: &str) {
    ctx.response.status_code = 405;
    ctx.response.set_header("Allow", allowed);
    ctx.response.write("Method not allowed");
}

// Try it:
fn call(method: &str, url: &str) -> String {
    let raw = format!("{method} {url} HTTP/1.1\r\n\r\n");
    let (mut ctx, out) = HttpContext::from_raw(raw.as_bytes()).unwrap();
    route(&mut ctx);
    ctx.response.complete().unwrap();
    let text = out.text();
    let status = &text[9..12];
    let body = text.split("\r\n\r\n").nth(1).unwrap_or("").to_string();
    format!("{status} {body}")
}
assert_eq!(call("GET", "/"), "200 home");
assert_eq!(call("GET", "/Login/"), "200 login form");                 // case and trailing slash ignored
assert_eq!(call("DELETE", "/login"), "405 Method not allowed");
assert_eq!(call("GET", "/member/42"), "200 member 42");
assert_eq!(call("GET", "/member/abc"), "404 Not found");
assert_eq!(call("GET", "/api/members/7/photos"), r#"200 {"member":"7","photos":[]}"#);
assert_eq!(call("GET", "/admin/users"), "200 admin users");
assert_eq!(call("GET", "/nowhere"), "404 Not found");
```

What each piece does:

| Technique | Example | Effect |
|---|---|---|
| Lowercase once | `path.to_ascii_lowercase()` | `/Login` and `/login` are the same page (skip this if a path segment is case-sensitive, like a username) |
| Split into segments | `split('/').filter(..)` | `/login/` and `/login` match the same arm |
| Match method + segments | `("POST", ["login"])` | different handlers for GET and POST of one URL |
| Capture a segment | `["member", id]` | `id` is the text in that position; parse and validate it |
| Catch-all arm | `(_, ["login"])` after the specific ones | 405 with an `Allow` header for unsupported methods |
| Rest pattern | `["admin", rest @ ..]` | hands a whole area to a sub-router function |
| Final `_` | `_ => not_found(ctx)` | the 404 page |

Arms are tried **top to bottom**, so put specific routes before general ones, like `case` labels before `default`.

---

## 4. Reading the request

```rust
use rusthttp::HttpContext;

let raw = b"POST /signup?ref=home HTTP/1.1\r\n\
            Host: example.com\r\n\
            Cookie: theme=dark\r\n\
            Content-Type: application/x-www-form-urlencoded\r\n\
            Content-Length: 22\r\n\r\n\
            name=Jane+Doe&tel=0123";
let (ctx, _) = HttpContext::from_raw(raw).unwrap();
let req = &ctx.request;

assert_eq!(req.http_method(), "POST");
assert_eq!(req.path(), "/signup");                   // decoded path
assert_eq!(req.host(), "example.com");
assert_eq!(&req.query_string()["ref"], "home");      // query string
assert_eq!(&req.form()["name"], "Jane Doe");         // form field (urlencoded or multipart)
assert_eq!(req.cookies().get("theme"), Some("dark")); // cookie
assert_eq!(req.header("content-type"), Some("application/x-www-form-urlencoded"));
assert_eq!(req.item("tel"), Some("0123"));           // query → form → cookies
assert_eq!(&req.form()["missing"], "");              // indexing never panics
```

| Input | Explicit | Ambient |
|---|---|---|
| Method | `ctx.request.http_method()` | `Request::http_method()` |
| Path (decoded) | `ctx.request.path()` | `Request::path()` |
| Query value | `ctx.request.query_string()["q"]` | `Request::query("q")` |
| Form field | `ctx.request.form()["name"]` | `Request::form("name")` |
| All values of a key | `ctx.request.form().get_values("tag")` | `Request::form_collection().get_values("tag")` |
| Uploaded file | `ctx.request.files().get("file")` | `Request::file("file")` |
| Cookie | `ctx.request.cookies().get("ssid")` | `Request::cookie("ssid")` |
| Header | `ctx.request.header("user-agent")` | `Request::header("user-agent")` |
| Raw body (JSON etc.) | `ctx.request.body_text()` | `Request::body_text()` |
| Client IP | `ctx.request.user_host_address()` | `Request::user_host_address()` |

**Form posts work for both `<form>` styles.** An HTML form without `enctype` (`application/x-www-form-urlencoded`) and one with `enctype="multipart/form-data"` both fill `form()`. A `GET` form fills `query_string()`. JSON bodies aren't parsed for you (zero dependencies): read `body_text()` and use the JSON library of your choice.

---

## 5. Writing the response

```rust
use rusthttp::HttpContext;

let (mut ctx, out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\n\r\n").unwrap();
let res = &mut ctx.response;

res.status_code = 201;                                  // default 200
res.content_type = "application/json".to_string();      // default text/html; charset=utf-8
res.cache_control = Some("no-store".to_string());
res.set_header("X-Request-Id", "abc123");
res.write(r#"{"ok":true}"#);

res.complete().unwrap(); // the server does this for you after the handler returns
assert!(out.text().starts_with("HTTP/1.1 201 Created"));
```

| Output | Explicit | Ambient |
|---|---|---|
| Write text / bytes | `ctx.response.write(s)` / `write_bytes(b)` | `Response::write(s)` / `write_bytes(b)` |
| Status | `ctx.response.status_code = 404` | `Response::set_status_code(404)` |
| Content type | `ctx.response.content_type = "...".into()` | `Response::set_content_type("...")` |
| Header | `ctx.response.set_header(n, v)` | `Response::set_header(n, v)` |
| Redirect (302 / 301) | `ctx.response.redirect(url)` / `redirect_permanent(url)` | `Response::redirect(url)` |
| Send a file | `ctx.response.transmit_file(path)?` | `Response::transmit_file(path)?` |
| Send what's buffered now | `ctx.response.flush()?` | `Response::flush()?` |
| Discard buffered body | `ctx.response.clear()` | `Response::clear()` |
| Stop further output | `ctx.response.end()` | `Response::end()` |

**Redirect, then `return`:**

```rust
use rusthttp::HttpContext;

fn dashboard(ctx: &mut HttpContext) {
    if ctx.request.cookies().get("ssid").is_none() {
        ctx.response.redirect("/login");
        return; // redirect() does not stop your function
    }
    ctx.response.write("welcome back");
}

let (mut ctx, out) = HttpContext::from_raw(b"GET /dashboard HTTP/1.1\r\n\r\n").unwrap();
dashboard(&mut ctx);
ctx.response.complete().unwrap();
assert!(out.text().contains("Location: /login"));
```

Output is HTML-unsafe by default: escape user input with `rusthttp::utility::html_encode`.

---

## 6. Cookies

```rust
use rusthttp::{HttpContext, HttpCookie, SameSite};

let (mut ctx, out) = HttpContext::from_raw(b"GET / HTTP/1.1\r\nCookie: visits=3\r\n\r\n").unwrap();

let visits: u32 = ctx.request.cookies().get("visits").and_then(|v| v.parse().ok()).unwrap_or(0);

ctx.response.set_cookie(
    HttpCookie::new("visits", (visits + 1).to_string())
        .with_http_only(true)
        .with_same_site(SameSite::Lax)
        .with_max_age(30 * 24 * 3600), // seconds; omit for a session cookie
);
ctx.response.set_cookie(HttpCookie::expired("old_cookie")); // delete a cookie

ctx.response.complete().unwrap();
assert!(out.text().contains("Set-Cookie: visits=4; Path=/; Max-Age=2592000; HttpOnly; SameSite=Lax"));
```

Builder methods: `with_path`, `with_domain`, `with_max_age`, `with_expires`, `with_secure`, `with_http_only`, `with_same_site`. Cookie path defaults to `/`.

---

## 7. File uploads

```html
<form action="/upload" method="post" enctype="multipart/form-data">
  <input name="title"> <input type="file" name="file"> <button>Upload</button>
</form>
```

```rust
use rusthttp::HttpContext;

fn upload(ctx: &mut HttpContext) {
    let title = ctx.request.form()["title"].to_string(); // text fields of the same form
    let Some(file) = ctx.request.files().get("file") else {
        ctx.response.status_code = 400;
        ctx.response.write("no file");
        return;
    };
    // Never trust file_name as a path: safe_file_name() keeps only a clean last segment.
    let Some(name) = file.safe_file_name() else { return };
    let dir = ctx.request.map_path("~/uploads");
    let saved = std::fs::create_dir_all(&dir).and_then(|_| file.save_as(dir.join(&name)));
    match saved {
        Ok(()) => ctx.response.write(format!("{title}: saved {name} ({} bytes)", file.content_length())),
        Err(e) => ctx.response.write(format!("failed: {e}")),
    }
}
```

`PostedFile` has `field_name`, `file_name`, `content_type`, `data`, plus `content_length()`, `safe_file_name()` and `save_as(path)`. For `<input type="file" multiple>`, use `files().get_all("file")`.

Ambient: `Request::file("file")` returns a **copy**; `Request::save_file("file", path)?` saves without copying.

---

## 8. Streaming a response

By default the whole response is buffered and sent when the handler returns, with `Content-Length`. Call `flush()` to send what you have right away. The response then switches to `Transfer-Encoding: chunked`, one chunk per flush.

```rust,no_run
use rusthttp::HttpContext;
use std::time::Duration;

fn progress(ctx: &mut HttpContext) {
    ctx.response.content_type = "text/plain; charset=utf-8".to_string();
    for i in 1..=5 {
        ctx.response.write(format!("step {i} of 5\n"));
        if ctx.response.flush().is_err() {
            return; // the client went away
        }
        std::thread::sleep(Duration::from_millis(500));
    }
}
```

After the first `flush()`, status, headers and cookies are already sent; changing them has no effect.

A streaming handler keeps its worker busy until it returns. For Server-Sent Events, see [Server-Sent Events with rusthttp](docs/server-sent-events.md).

---

## 9. Static files

Serve a folder before your handler runs:

```rust,no_run
use rusthttp::{HttpServer, ServerOptions};

let mut options = ServerOptions::new("127.0.0.1:8080");
options.static_root = Some("wwwroot".into()); // /css/site.css → wwwroot/css/site.css
HttpServer::bind(options).unwrap().run(|ctx| ctx.response.write("dynamic page")).unwrap();
```

`WebApp::run` does this automatically when a `wwwroot` folder exists. Files get `ETag`, `Last-Modified`, `304 Not Modified` and byte ranges (`206` / `416`). Paths with `..`, drive letters or backslashes are refused, and so are files and folders whose name starts with `.` (`.env`, `.git`), except `.well-known`. Keep only public files in this folder. From a handler: `rusthttp::web::static_files::serve_file(ctx, path)`.

---

## 10. Running the server

```rust,no_run
use rusthttp::{default_log, HttpServer, ServerOptions};
use std::time::Duration;

let mut o = ServerOptions::new("0.0.0.0:8080");
o.bindings.push("[::]:8080".into());   // several addresses
o.workers = 64;                        // requests processed at the same time
o.max_body_bytes = 200 * 1024 * 1024;  // allow larger uploads
o.keep_alive_timeout = Duration::from_secs(5);
o.static_root = Some("wwwroot".into());
o.log = Some(default_log);             // print to stderr

let handle = HttpServer::bind(o).unwrap().start(|ctx| ctx.response.write("hi")); // returns at once
// ... later:
handle.stop(); // graceful: finish in-flight requests, close idle connections
```

| Option | Default | Meaning |
|---|---|---|
| `bindings` | `["127.0.0.1:8080"]` | addresses to listen on; port `0` = any free port |
| `workers` | 64 | requests processed at the same time |
| `park_idle_connections` | `true` | idle connections wait in the parking lot instead of holding a worker ([§14](#14-how-rusthttp-handles-connections)) |
| `max_connections` | 10,000 | open connections at once; beyond → `503` |
| `max_head_bytes` | 32 KB | larger request head → `431` |
| `max_target_bytes` | 8 KB | longer URL → `414` |
| `max_body_bytes` | 30 MB | larger body → `413` |
| `keep_alive_timeout` | 5 s | how long an idle keep-alive connection is kept |
| `header_timeout` | 10 s | the whole request head must arrive within this → `408` |
| `io_timeout` | 30 s | per body read / response write |
| `max_requests_per_connection` | 1000 | then `Connection: close` |
| `server_header` | `Some("rusthttp")` | `Server` header; `None` to omit |
| `content_root` | current dir | base folder of `map_path` |
| `static_root` | `None` | serve files from here before the handler |
| `log` | `None` | `Some(default_log)` prints server messages to stderr |

A panicking handler doesn't stop the server: the client gets `500` and the panic message goes to `log`.

---

## 11. Testing handlers without a socket

Tier 2 needs no network. Build a context from raw bytes, call your handler, read what was written:

```rust
use rusthttp::{ambient, HttpContext, Request, Response};

fn hello(ctx: &mut HttpContext) {
    ctx.response.write(format!("Hello {}", &ctx.request.query_string()["name"]));
}
fn hello_ambient() {
    Response::write(format!("Hello {}", Request::query("name")));
}

let (mut ctx, out) = HttpContext::from_raw(b"GET /?name=Ann HTTP/1.1\r\n\r\n").unwrap();
hello(&mut ctx);
ctx.response.complete().unwrap();
assert!(out.text().ends_with("Hello Ann"));

let (mut ctx, out) = HttpContext::from_raw(b"GET /?name=Bo HTTP/1.1\r\n\r\n").unwrap();
ambient::enter(&mut ctx, hello_ambient);
ctx.response.complete().unwrap();
assert!(out.text().ends_with("Hello Bo"));
```

---

## 12. API reference

Everything below is re-exported from the crate root (`use rusthttp::...`) unless a path is shown.

### Server

```rust,ignore
impl HttpServer {
    fn bind(options: ServerOptions) -> io::Result<HttpServer>;
    fn local_addrs(&self) -> Vec<SocketAddr>;
    fn start<F>(self, handler: F) -> ServerHandle          where F: Fn(&mut HttpContext) + Send + Sync + 'static;
    fn start_ambient<F>(self, handler: F) -> ServerHandle  where F: Fn() + Send + Sync + 'static;
    fn run<F>(self, handler: F) -> io::Result<()>          // start + wait (blocks)
    fn run_ambient<F>(self, handler: F) -> io::Result<()>
}

impl ServerHandle {
    fn local_addr(&self) -> SocketAddr;
    fn local_addrs(&self) -> &[SocketAddr];
    fn stop(self);   // graceful shutdown
    fn wait(self);   // block until stopped
}

impl WebApp {
    fn run<F: Fn() + Send + Sync + 'static>(port: u16, handler: F) -> io::Result<()>;   // 127.0.0.1:port, ambient
    fn run_with<F: Fn() + Send + Sync + 'static>(options: ServerOptions, handler: F) -> io::Result<()>;
}

impl ServerOptions {
    fn new(binding: impl Into<String>) -> ServerOptions;   // + Default; all fields public (see §10)
}

fn default_log(msg: &str);
type rusthttp::server::Handler = Arc<dyn Fn(&mut HttpContext) + Send + Sync + 'static>;
```

### HttpContext

```rust,ignore
pub struct HttpContext {
    pub request: HttpRequest,
    pub response: HttpResponse,
    pub items: HashMap<String, String>,   // per-request scratch values
}
impl HttpContext {
    fn new(request: HttpRequest, response: HttpResponse) -> HttpContext;
    fn from_raw(raw: &[u8]) -> Result<(HttpContext, MemorySink), wire::ParseError>;   // for tests
}
```

### HttpRequest

```rust,ignore
impl HttpRequest {
    // method and URL
    fn http_method(&self) -> &str;
    fn is_get(&self) -> bool;    fn is_post(&self) -> bool;    fn is_head(&self) -> bool;
    fn path(&self) -> String;              // decoded:  /my doc.txt
    fn raw_path(&self) -> &str;            // encoded:  /my%20doc.txt
    fn raw_url(&self) -> &str;             // path + query as sent
    fn host(&self) -> &str;                // absolute-form target host, else Host header
    fn query_string_raw(&self) -> &str;

    // parsed collections (lazy, cached)
    fn query_string(&self) -> &NameValueCollection;
    fn form(&self) -> &NameValueCollection;        // urlencoded or multipart body
    fn files(&self) -> &FileCollection;            // multipart uploads
    fn cookies(&self) -> &NameValueCollection;
    fn item(&self, key: &str) -> Option<&str>;     // query → form → cookies

    // headers and body
    fn headers(&self) -> &HttpHeaders;
    fn header(&self, name: &str) -> Option<&str>;
    fn content_type(&self) -> &str;
    fn content_length(&self) -> usize;
    fn body_bytes(&self) -> &[u8];
    fn body_text(&self) -> String;
    fn user_agent(&self) -> &str;
    fn url_referrer(&self) -> Option<&str>;

    // connection and paths
    fn remote_addr(&self) -> Option<SocketAddr>;
    fn user_host_address(&self) -> String;         // client IP, "" in tests
    fn keep_alive(&self) -> bool;
    fn content_root(&self) -> &Path;
    fn map_path(&self, virtual_path: &str) -> PathBuf;   // "~/App_Data/x" → <content_root>/App_Data/x
    fn head(&self) -> &wire::HttpRequestHead;

    // construction
    fn new(head: HttpRequestHead, body: Vec<u8>, remote_addr: Option<SocketAddr>, content_root: PathBuf) -> HttpRequest;
    fn parse(raw: &[u8]) -> Result<HttpRequest, wire::ParseError>;
}
```

### HttpResponse

```rust,ignore
pub struct HttpResponse {
    pub status_code: u16,                    // default 200
    pub status_description: Option<String>,  // custom reason phrase
    pub content_type: String,                // default "text/html; charset=utf-8"
    pub cache_control: Option<String>,
    /* private fields */
}
impl HttpResponse {
    // body
    fn write(&mut self, s: impl AsRef<str>);
    fn write_bytes(&mut self, b: &[u8]);
    fn clear(&mut self);
    fn buffered_len(&self) -> usize;
    fn end(&mut self);                       // stop accepting output (does not return for you)
    fn is_ended(&self) -> bool;

    // headers and cookies (ignored once headers are sent)
    fn headers(&self) -> &HttpHeaders;
    fn set_header(&mut self, name: &str, value: impl Into<String>);
    fn append_header(&mut self, name: &str, value: impl Into<String>);
    fn remove_header(&mut self, name: &str);
    fn clear_headers(&mut self);
    fn set_cookie(&mut self, cookie: HttpCookie);
    fn cookies(&self) -> &[HttpCookie];

    // redirects and files
    fn redirect(&mut self, url: &str);             // 302 + end()
    fn redirect_permanent(&mut self, url: &str);   // 301 + end()
    fn transmit_file(&mut self, path: impl AsRef<Path>) -> io::Result<()>;
    fn transmit_file_range(&mut self, path: impl AsRef<Path>, offset: u64, length: u64) -> io::Result<()>;

    // sending
    fn flush(&mut self) -> io::Result<()>;         // send now, switch to chunked
    fn complete(&mut self) -> io::Result<()>;      // finish (the server calls it for you)

    // state
    fn headers_written(&self) -> bool;
    fn is_completed(&self) -> bool;
    fn keep_alive(&self) -> bool;
    fn close_connection(&mut self);                // send Connection: close
    fn is_client_disconnected(&self) -> bool;

    // construction
    fn new(out: Box<dyn Write + Send>, opts: ResponseOptions) -> HttpResponse;
    fn in_memory(opts: ResponseOptions) -> (HttpResponse, MemorySink);
}

pub struct ResponseOptions { pub http_minor: u8, pub head_request: bool, pub keep_alive: bool, pub server_header: Option<String> }  // + Default
impl MemorySink { fn new() -> Self; fn contents(&self) -> Vec<u8>; fn text(&self) -> String; }   // + Write, Clone
```

### Cookies

```rust,ignore
pub struct HttpCookie {
    pub name: String, pub value: String,
    pub path: Option<String>, pub domain: Option<String>,
    pub max_age: Option<i64>, pub expires: Option<SystemTime>,
    pub secure: bool, pub http_only: bool, pub same_site: Option<SameSite>,
}
impl HttpCookie {
    fn new(name: impl Into<String>, value: impl Into<String>) -> HttpCookie;   // path "/"
    fn expired(name: impl Into<String>) -> HttpCookie;                          // deletes the cookie
    fn with_path(self, path: impl Into<String>) -> Self;
    fn with_domain(self, domain: impl Into<String>) -> Self;
    fn with_max_age(self, seconds: i64) -> Self;
    fn with_expires(self, at: SystemTime) -> Self;
    fn with_secure(self, on: bool) -> Self;
    fn with_http_only(self, on: bool) -> Self;
    fn with_same_site(self, s: SameSite) -> Self;
    fn is_valid(&self) -> bool;
    fn to_header_value(&self) -> String;
}
pub enum SameSite { Lax, Strict, None }
```

### Collections and uploads

```rust,ignore
impl NameValueCollection {          // ordered, case-insensitive keys, multi-value
    fn new() -> Self;
    fn get(&self, key: &str) -> Option<&str>;       // first value
    fn get_values(&self, key: &str) -> Vec<&str>;   // all values
    fn contains(&self, key: &str) -> bool;
    fn add(&mut self, key: impl Into<String>, value: impl Into<String>);
    fn set(&mut self, key: impl Into<String>, value: impl Into<String>);
    fn remove(&mut self, key: &str);
    fn keys(&self) -> Vec<&str>;
    fn iter(&self) -> impl Iterator<Item = (&str, &str)>;
    fn len(&self) -> usize;  fn is_empty(&self) -> bool;
}
// collection["key"] returns "" when missing (impl Index<&str>)

impl FileCollection {
    fn get(&self, field_name: &str) -> Option<&PostedFile>;
    fn get_all(&self, field_name: &str) -> Vec<&PostedFile>;
    fn iter(&self) -> impl Iterator<Item = &PostedFile>;
    fn len(&self) -> usize;  fn is_empty(&self) -> bool;
    fn new() -> Self;  fn push(&mut self, f: PostedFile);
}

pub struct PostedFile { pub field_name: String, pub file_name: String, pub content_type: String, pub data: Vec<u8> }
impl PostedFile {
    fn content_length(&self) -> usize;
    fn safe_file_name(&self) -> Option<String>;
    fn save_as(&self, path: impl AsRef<Path>) -> io::Result<()>;
}

impl HttpHeaders {                   // ordered, case-insensitive
    fn get(&self, name: &str) -> Option<&str>;
    fn get_all(&self, name: &str) -> impl Iterator<Item = &str>;
    fn contains(&self, name: &str) -> bool;
    fn add(&mut self, name, value);  fn set(&mut self, name, value);  fn remove(&mut self, name: &str);
    fn iter(&self) -> impl Iterator<Item = (&str, &str)>;
    fn len(&self) -> usize;  fn is_empty(&self) -> bool;  fn new() -> Self;
}
```

### Ambient API

```rust,ignore
mod ambient {
    fn enter<R>(ctx: &mut HttpContext, f: impl FnOnce() -> R) -> R;     // make ctx current while f runs
    fn with<R>(f: impl FnOnce(&mut HttpContext) -> R) -> R;            // borrow the current context
    fn try_with<R>(f: impl FnOnce(&mut HttpContext) -> R) -> Option<R>;
    fn is_active() -> bool;
}

impl Request {
    fn http_method() -> String;   fn is_get() -> bool;   fn is_post() -> bool;
    fn path() -> String;          fn host() -> String;   fn raw_url() -> String;
    fn query(key: &str) -> String;                 fn query_string() -> NameValueCollection;
    fn form(key: &str) -> String;                  fn form_collection() -> NameValueCollection;
    fn file(field_name: &str) -> Option<PostedFile>;   fn files() -> FileCollection;
    fn save_file(field_name: &str, path: impl AsRef<Path>) -> io::Result<bool>;
    fn cookie(name: &str) -> Option<String>;       fn header(name: &str) -> Option<String>;
    fn item(key: &str) -> Option<String>;          fn content_type() -> String;
    fn body_text() -> String;                      fn body_bytes() -> Vec<u8>;
    fn user_host_address() -> String;              fn user_agent() -> String;
    fn map_path(virtual_path: &str) -> PathBuf;    fn context_item(key: &str) -> Option<String>;
}

impl Response {
    fn write(s: impl AsRef<str>);                  fn write_bytes(b: &[u8]);
    fn status_code() -> u16;                       fn set_status_code(code: u16);
    fn set_content_type(ct: &str);                 fn set_cache_control(cc: &str);
    fn set_header(name: &str, value: &str);        fn append_header(name: &str, value: &str);
    fn set_cookie(cookie: HttpCookie);
    fn redirect(url: &str);                        fn redirect_permanent(url: &str);
    fn flush() -> io::Result<()>;                  fn clear();   fn end();
    fn transmit_file(path: impl AsRef<Path>) -> io::Result<()>;
    fn set_context_item(key: &str, value: &str);
}
```

### Utilities and static files

```rust,ignore
mod utility {
    fn html_encode(s: &str) -> String;
    fn html_attribute_encode(s: &str) -> String;
    fn url_encode(s: &str) -> String;
    fn url_decode(s: &str) -> String;        // + becomes space
    fn url_path_decode(s: &str) -> String;   // + kept
    fn parse_urlencoded(s: &str) -> NameValueCollection;
    fn http_date(t: SystemTime) -> String;
}

mod rusthttp::web::static_files {
    fn try_serve(ctx: &mut HttpContext, root: &Path) -> bool;
    fn serve_file(ctx: &mut HttpContext, file: &Path) -> io::Result<()>;
    fn safe_join(root: &Path, url_path: &str) -> Option<PathBuf>;
    fn content_type_for(path: &Path) -> &'static str;
}
```

### Tier 1: `rusthttp::wire` (protocol only, no I/O)

```rust,ignore
fn parse_head(buf: &[u8], opts: &ParserOptions) -> ParseOutcome;
enum ParseOutcome { Incomplete, Complete { head: HttpRequestHead, consumed: usize }, Error(ParseError) }
struct ParseError { pub status: u16, pub message: &'static str }
struct ParserOptions { pub max_head_bytes: usize, pub max_target_bytes: usize, pub max_headers: usize, pub require_host: bool }
struct HttpRequestHead {
    pub method: String, pub target: String, pub host: String, pub path: String, pub query: String,
    pub version_minor: u8, pub headers: HttpHeaders, pub keep_alive: bool,
    pub body_kind: BodyKind, pub expect_continue: bool,
}
enum BodyKind { None, ContentLength(u64), Chunked }

impl ChunkedDecoder {
    fn new() -> Self;
    fn feed(&mut self, input: &[u8], out: &mut Vec<u8>) -> Result<usize, &'static str>;   // bytes consumed
    fn is_done(&self) -> bool;
}

fn http_date(t: SystemTime) -> String;
fn reason_phrase(code: u16) -> &'static str;
mod writer {
    fn write_head(out: &mut Vec<u8>, status: u16, reason: &str, headers: &HttpHeaders);
    fn simple_response(status: u16, body: &str, close: bool) -> Vec<u8>;
    fn is_valid_header_name(name: &str) -> bool;
    fn is_valid_header_value(value: &str) -> bool;
}
```

---

## 13. Things to take note of

1. **The ambient context lives on the handler's thread.** Threads you spawn can't see it: `Request::*` panics there. Copy what you need first:
   ```rust,ignore
   let user = Request::cookie("user").unwrap_or_default();   // copy on the request thread
   std::thread::spawn(move || send_welcome_email(&user));    // use the copy
   ```
2. **Ambient getters return copies.** Cheap for text, not for uploads: use `Request::save_file` or `ambient::with(|ctx| ...)` for large files.
3. **Don't nest `ambient::with`.** Calling `Request::*` inside a `with` closure panics (it would create two `&mut` to the same context). Use the `ctx` it gives you.
4. **`end()` and `redirect()` don't stop your function.** Unlike ASP.NET's `Response.End()`, code after them still runs: `return` right after.
5. **The first `flush()` fixes status, headers and cookies.** Later changes to them are ignored. HTTP/1.0 clients get close-delimited output instead of chunks.
6. **Request bodies are read fully into memory** before your handler runs, up to `max_body_bytes` (default 30 MB).
7. **Indexing never panics.** `form()["missing"]` is `""`; use `.get(key)` to tell missing from empty. Repeated keys: `get` returns the first, `get_values` returns all. Keys are case-insensitive.
8. **Safety defaults.** Strict HTTP/1.1 parsing (request-smuggling patterns are rejected and the connection closed; the full rule list is in [Specification and feature coverage](docs/specification.md)). Header values with CR/LF are dropped. Cookie values are encoded. `map_path` and static files refuse `..`. `PostedFile::file_name` is untrusted: use `safe_file_name()`. There's no HTTPS: put a reverse proxy (IIS, nginx, Caddy) in front for TLS.
9. **Long work belongs in a background job**, not in a request handler. See [the connection story](docs/connection-handling.md#9-the-fix-long-work-becomes-a-background-job) and `examples/background_jobs.rs`.

---

## 14. How rusthttp handles connections

> **[Read the story: how rusthttp handles connections, and why it protects your app from floods →](docs/connection-handling.md)**

It covers, in plain terms: how the acceptor, the parking lot and the 64 workers pass connections between them; a timeline of what waits where; why opening the front gate wider doesn't make slow work finish sooner; how the worker limit works as a dam that protects your CPU, your database and the APIs you call; how an overloaded server collapses from the inside out; and how to restructure long tasks as background jobs.

---

## 15. What is not included

On purpose, to keep the baseline small: routing tables, templates, sessions, authentication, ORM, middleware pipelines, dependency injection, async handlers.

Not yet: HTTPS, HTTP/2, WebSockets, an SSE stream hub (streams that don't hold a worker), streaming request bodies, multi-range responses, `X-Forwarded-*` handling, compression.

---

## 16. Build, test, examples

```powershell
cargo build
cargo test                               # protocol, in-memory web and real-socket server tests
cargo run --example explicit_style       # http://127.0.0.1:8080
cargo run --example ambient_style        # http://127.0.0.1:8081  (same app, ambient flavour)
cargo run --example mixed_style          # http://127.0.0.1:8082
cargo run --example background_jobs      # http://127.0.0.1:8086  (long task with progress polling)
```

The repo doesn't pin a toolchain: rusthttp is std-only and builds the same with MSVC or GNU. On Windows without Visual Studio Build Tools (no `link.exe`), use the GNU toolchain, which brings its own linker:

```powershell
rustup default stable-x86_64-pc-windows-gnu
```

License: [Unlicense](LICENSE) (public domain).
