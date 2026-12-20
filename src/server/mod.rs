//! Tier 3: the standalone server.
//!
//! ```text
//! acceptor ──► parking lot ──(bytes ready)──► worker pool ──► handler
//!                   ▲                                  │
//!                   └────────(keep-alive, idle)────────┘
//! ```
//!
//! * One **acceptor** thread per listening address accepts connections.
//! * The **parking lot** (one thread) holds every connection that is waiting for the client,
//!   and asks the OS (`WSAPoll` / `poll`) to report which ones have bytes to read.
//! * A fixed pool of **workers** reads, runs the handler synchronously and writes the
//!   response, but only for connections that are ready. When a connection goes idle again,
//!   it returns to the parking lot and the worker moves on.
//!
//! With `ServerOptions::park_idle_connections = false`, workers instead keep their connection
//! for its whole life and block while it is idle (simpler, no `unsafe`).

mod connection;
mod http_server;
mod options;
mod parking;
mod poller;
mod webapp;

pub use http_server::{Handler, HttpServer, ServerHandle};
pub use options::ServerOptions;
pub use webapp::{default_log, WebApp};
