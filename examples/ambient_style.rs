//! The ambient flavour: handlers take no parameters and use `Request::*` / `Response::*`,
//! like `HttpContext.Current` in System.Web and cshttp.
//!
//!     cargo run --example ambient_style
//!     open http://127.0.0.1:8081
//!
//! The same app is written in the explicit flavour in `explicit_style.rs`.

use rusthttp::utility::html_encode;
use rusthttp::{HttpCookie, Request, Response, WebApp};
use std::time::Duration;

fn main() -> std::io::Result<()> {
    println!("Ambient style → http://127.0.0.1:8081");
    WebApp::run(8081, route)
}

/// One ambient router: a `match` on the path, no parameters anywhere.
fn route() {
    match Request::path().as_str() {
        "/" => home(),
        "/hello" => hello(),
        "/signup" => signup(),
        "/welcome" => welcome(),
        "/upload" => upload(),
        "/stream" => stream(),
        "/background" => background(),
        _ => not_found(),
    }
}

fn home() {
    Response::write(page(
        "Ambient style",
        r#"
        <h2>1. Query string (GET form)</h2>
        <form action="/hello"><input name="name" placeholder="Your name"> <button>Say hello</button></form>

        <h2>2. Form POST + cookie + redirect</h2>
        <form action="/signup" method="post">
            <input name="name" placeholder="Name"> <input name="tel" placeholder="Tel">
            <button>Sign up</button>
        </form>

        <h2>3. File upload (multipart)</h2>
        <form action="/upload" method="post" enctype="multipart/form-data">
            <input type="file" name="file"> <button>Upload</button>
        </form>

        <h2>4. Streaming (flush)</h2>
        <a href="/stream">Open a page that arrives line by line</a>

        <h2>5. Background thread (take note)</h2>
        <a href="/background?name=Ann">Copy values before spawning a thread</a>
        "#,
    ));
}

fn hello() {
    let name = Request::query("name");
    let name = if name.is_empty() { "stranger".to_string() } else { name };
    Response::write(page("Hello", &format!("<p>Hello, <b>{}</b>!</p>", html_encode(&name))));
}

fn signup() {
    if !Request::is_post() {
        Response::redirect("/");
        return;
    }
    let name = Request::form("name").trim().to_string();
    let tel = Request::form("tel").trim().to_string();
    if name.is_empty() {
        Response::set_status_code(400);
        Response::write(page("Error", "<p>Name is required.</p>"));
        return;
    }
    Response::set_cookie(HttpCookie::new("member", name).with_http_only(true));
    Response::set_cookie(HttpCookie::new("tel", tel).with_http_only(true));
    Response::redirect("/welcome");
}

fn welcome() {
    let name = Request::cookie("member").unwrap_or_else(|| "(no cookie)".to_string());
    let tel = Request::cookie("tel").unwrap_or_default();
    Response::write(page(
        "Welcome",
        &format!("<p>Welcome, <b>{}</b> ({}). This came from a cookie.</p>", html_encode(&name), html_encode(&tel)),
    ));
}

fn upload() {
    // Request::file() returns a copy of the file. For large uploads, borrow it instead
    // through rusthttp::ambient::with(|ctx| ...) or use Request::save_file().
    let Some(file) = Request::file("file") else {
        Response::set_status_code(400);
        Response::write(page("Upload", "<p>No file received.</p>"));
        return;
    };
    let Some(safe_name) = file.safe_file_name() else {
        Response::set_status_code(400);
        Response::write(page("Upload", "<p>The file has no usable name.</p>"));
        return;
    };
    let dir = Request::map_path("~/uploads");
    let saved = std::fs::create_dir_all(&dir).and_then(|_| file.save_as(dir.join(&safe_name)));
    let msg = match saved {
        Ok(()) => format!(
            "<p>Saved <b>{}</b> ({} bytes, {}) to uploads/.</p>",
            html_encode(&safe_name),
            file.content_length(),
            html_encode(&file.content_type)
        ),
        Err(e) => format!("<p>Could not save: {}</p>", html_encode(&e.to_string())),
    };
    Response::write(page("Upload", &msg));
}

fn stream() {
    Response::set_content_type("text/plain; charset=utf-8");
    for i in 1..=5 {
        Response::write(format!("line {i} of 5\n"));
        if Response::flush().is_err() {
            return;
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    Response::write("done\n");
}

/// The ambient context lives in a thread-local: a spawned thread cannot see it.
/// Copy what you need first, then hand the copy to the thread.
fn background() {
    let name = Request::query("name"); // copied on the request thread

    let worker = std::thread::spawn(move || {
        // Calling Request::query("name") here would panic: no current HttpContext.
        let ambient_visible = rusthttp::ambient::is_active();
        format!("worked for {name}; ambient context visible here: {ambient_visible}")
    });
    let result = worker.join().unwrap_or_else(|_| "worker failed".to_string());

    Response::write(page("Background", &format!("<p>{}</p>", html_encode(&result))));
}

fn not_found() {
    Response::set_status_code(404);
    Response::write(page("Not found", "<p>No such page.</p>"));
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=utf-8><title>{t}</title></head>\
         <body style=\"font-family:sans-serif;max-width:720px;margin:2em auto\">\
         <h1>{t}</h1>{body}<p><a href=\"/\">Home</a></p></body></html>",
        t = html_encode(title)
    )
}
