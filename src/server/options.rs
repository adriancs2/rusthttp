use std::path::PathBuf;
use std::time::Duration;

/// Server configuration. Start from `ServerOptions::new("127.0.0.1:8080")` and adjust fields.
#[derive(Clone)]
pub struct ServerOptions {
    /// Addresses to listen on, e.g. `"127.0.0.1:8080"`, `"0.0.0.0:80"`, `"[::1]:8080"`.
    /// Port `0` picks a free port (see `ServerHandle::local_addr`).
    pub bindings: Vec<String>,
    /// Worker threads: how many requests are processed at the same time.
    ///
    /// With `park_idle_connections` (the default), idle connections don't occupy a worker,
    /// so this limits concurrent *work*, not open connections. Without it, each open
    /// connection holds a worker for its whole life, including idle keep-alive time.
    pub workers: usize,
    /// Hand connections that are waiting for the client (new, idle keep-alive, or a slowly
    /// arriving request head) to a single parking thread that watches them all with the OS
    /// (`WSAPoll` on Windows, `poll` on Unix). Workers then only handle connections with
    /// bytes ready. Default: `true`.
    pub park_idle_connections: bool,
    /// Most open connections at once (busy, parked or queued). New connections beyond this
    /// get `503` and are closed.
    pub max_connections: usize,
    /// Largest request head. Larger → 431.
    pub max_head_bytes: usize,
    /// Largest request target. Longer → 414.
    pub max_target_bytes: usize,
    /// Largest request body (it is fully read into memory). Larger → 413.
    pub max_body_bytes: u64,
    /// How long an idle keep-alive connection is kept waiting for its next request.
    pub keep_alive_timeout: Duration,
    /// Once the first byte of a request arrives, the whole head must arrive within this time
    /// (slowloris defence). Also the wait for the first request on a new connection. → 408.
    pub header_timeout: Duration,
    /// Timeout for each read of the body and each write of the response.
    pub io_timeout: Duration,
    /// Requests served on one connection before it is closed.
    pub max_requests_per_connection: usize,
    /// `Server` response header; `None` to omit.
    pub server_header: Option<String>,
    /// Root for `HttpRequest::map_path`.
    pub content_root: PathBuf,
    /// When set, GET/HEAD requests matching a file under this folder are served before the
    /// handler runs.
    pub static_root: Option<PathBuf>,
    /// Receives server messages (listening addresses, handler panics, I/O errors).
    pub log: Option<fn(&str)>,
}

impl Default for ServerOptions {
    fn default() -> Self {
        Self {
            bindings: vec!["127.0.0.1:8080".to_string()],
            workers: 64,
            park_idle_connections: true,
            max_connections: 10_000,
            max_head_bytes: 32 * 1024,
            max_target_bytes: 8 * 1024,
            max_body_bytes: 30 * 1024 * 1024,
            keep_alive_timeout: Duration::from_secs(5),
            header_timeout: Duration::from_secs(10),
            io_timeout: Duration::from_secs(30),
            max_requests_per_connection: 1000,
            server_header: Some("rusthttp".to_string()),
            content_root: std::env::current_dir().unwrap_or_default(),
            static_root: None,
            log: None,
        }
    }
}

impl ServerOptions {
    pub fn new(binding: impl Into<String>) -> Self {
        Self {
            bindings: vec![binding.into()],
            ..Default::default()
        }
    }
}
