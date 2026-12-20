//! The explicit flavour: every handler receives `&mut HttpContext`.
//!
//!     cargo run --example explicit_style
//!     open http://127.0.0.1:8080
//!
//! The same app is written in the ambient flavour in `ambient_style.rs`.

use rusthttp::utility::html_encode;
use rusthttp::{default_log, HttpContext, HttpCookie, HttpServer, ServerOptions};
use std::time::Duration;

fn main() -> std::io::Result<()> {
    let mut options = ServerOptions::new("127.0.0.1:8080");
    options.log = Some(default_log);
    let server = HttpServer::bind(options)?;
    println!("Explicit style → http://{}", server.local_addrs()[0]);
    server.run(route)
}

/// One explicit router: a `match` on the path.
fn route(ctx: &mut HttpContext) {
    match ctx.request.path().as_str() {
        "/" => home(ctx),
        "/hello" => hello(ctx),
        "/signup" => signup(ctx),
        "/welcome" => welcome(ctx),
        "/upload" => upload(ctx),
        "/stream" => stream(ctx),
        _ => not_found(ctx),
    }
}

fn home(ctx: &mut HttpContext) {
    ctx.response.write(page(
        "Explicit style",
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
        "#,
    ));
}

fn hello(ctx: &mut HttpContext) {
    let name = ctx.request.query_string()["name"].to_string();
    let name = if name.is_empty() { "stranger".to_string() } else { name };
    ctx.response.write(page("Hello", &format!("<p>Hello, <b>{}</b>!</p>", html_encode(&name))));
}

fn signup(ctx: &mut HttpContext) {
    if !ctx.request.is_post() {
        ctx.response.redirect("/");
        return;
    }
    let name = ctx.request.form()["name"].trim().to_string();
    let tel = ctx.request.form()["tel"].trim().to_string();
    if name.is_empty() {
        ctx.response.status_code = 400;
        ctx.response.write(page("Error", "<p>Name is required.</p>"));
        return;
    }
    ctx.response.set_cookie(HttpCookie::new("member", name).with_http_only(true));
    ctx.response.set_cookie(HttpCookie::new("tel", tel).with_http_only(true));
    ctx.response.redirect("/welcome");
}

fn welcome(ctx: &mut HttpContext) {
    let name = ctx.request.cookies().get("member").unwrap_or("(no cookie)").to_string();
    let tel = ctx.request.cookies().get("tel").unwrap_or("").to_string();
    ctx.response.write(page(
        "Welcome",
        &format!("<p>Welcome, <b>{}</b> ({}). This came from a cookie.</p>", html_encode(&name), html_encode(&tel)),
    ));
}

fn upload(ctx: &mut HttpContext) {
    let Some(file) = ctx.request.files().get("file") else {
        ctx.response.status_code = 400;
        ctx.response.write(page("Upload", "<p>No file received.</p>"));
        return;
    };
    let Some(safe_name) = file.safe_file_name() else {
        ctx.response.status_code = 400;
        ctx.response.write(page("Upload", "<p>The file has no usable name.</p>"));
        return;
    };
    let dir = ctx.request.map_path("~/uploads");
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
    ctx.response.write(page("Upload", &msg));
}

fn stream(ctx: &mut HttpContext) {
    ctx.response.content_type = "text/plain; charset=utf-8".to_string();
    for i in 1..=5 {
        ctx.response.write(format!("line {i} of 5\n"));
        // Sends what is buffered now, as one chunk.
        if ctx.response.flush().is_err() {
            return; // client went away
        }
        std::thread::sleep(Duration::from_millis(500));
    }
    ctx.response.write("done\n");
}

fn not_found(ctx: &mut HttpContext) {
    ctx.response.status_code = 404;
    ctx.response.write(page("Not found", "<p>No such page.</p>"));
}

fn page(title: &str, body: &str) -> String {
    format!(
        "<!DOCTYPE html><html><head><meta charset=utf-8><title>{t}</title></head>\
         <body style=\"font-family:sans-serif;max-width:720px;margin:2em auto\">\
         <h1>{t}</h1>{body}<p><a href=\"/\">Home</a></p></body></html>",
        t = html_encode(title)
    )
}
