use super::options::ServerOptions;
use super::http_server::HttpServer;
use std::io;

/// The shortest way to start an ambient-style app, like cshttp's `WebApp.Run`.
///
/// ```no_run
/// use rusthttp::{Request, Response, WebApp};
///
/// fn main() -> std::io::Result<()> {
///     WebApp::run(8080, handler)
/// }
///
/// fn handler() {
///     match Request::path().as_str() {
///         "/" => Response::write("<h1>Home</h1>"),
///         _ => {
///             Response::set_status_code(404);
///             Response::write("Not found");
///         }
///     }
/// }
/// ```
pub struct WebApp;

impl WebApp {
    /// Listens on `127.0.0.1:<port>` and blocks. If a `wwwroot` folder exists in the current
    /// directory, files in it are served automatically before the handler runs.
    pub fn run<F>(port: u16, handler: F) -> io::Result<()>
    where
        F: Fn() + Send + Sync + 'static,
    {
        let mut options = ServerOptions::new(format!("127.0.0.1:{port}"));
        options.log = Some(default_log);
        let www = options.content_root.join("wwwroot");
        if www.is_dir() {
            options.static_root = Some(www);
        }
        Self::run_with(options, handler)
    }

    /// Like [`WebApp::run`] with full control over the options.
    pub fn run_with<F>(options: ServerOptions, handler: F) -> io::Result<()>
    where
        F: Fn() + Send + Sync + 'static,
    {
        HttpServer::bind(options)?.run_ambient(handler)
    }
}

/// Prints server messages to stderr with a `[rusthttp]` prefix.
pub fn default_log(msg: &str) {
    eprintln!("[rusthttp] {msg}");
}
