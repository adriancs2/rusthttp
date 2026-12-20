//! Mixing the two flavours in one app.
//!
//! The router is explicit; one handler is written in the ambient style and is run through
//! `ambient::enter`, which makes the context current only for that call.
//!
//!     cargo run --example mixed_style
//!     open http://127.0.0.1:8082/legacy?name=Ann

use rusthttp::{ambient, HttpContext, HttpServer, Request, Response, ServerOptions};

fn main() -> std::io::Result<()> {
    let server = HttpServer::bind(ServerOptions::new("127.0.0.1:8082"))?;
    println!("Mixed style → http://{}", server.local_addrs()[0]);
    server.run(|ctx: &mut HttpContext| match ctx.request.path().as_str() {
        "/" => ctx.response.write("explicit handler. Try <a href=\"/legacy?name=Ann\">/legacy</a>"),
        "/legacy" => ambient::enter(ctx, legacy_page), // ambient only inside this call
        _ => {
            ctx.response.status_code = 404;
            ctx.response.write("Not found");
        }
    })
}

/// Written in the ambient style, e.g. ported from System.Web or cshttp code.
fn legacy_page() {
    let name = Request::query("name");
    Response::write(format!("ambient handler says hello to {name}"));

    // Need the full object for a moment? Borrow it explicitly.
    ambient::with(|ctx| {
        let agent = ctx.request.user_agent().to_string();
        ctx.response.write(format!("<br>user agent: {agent}"));
    });
}
