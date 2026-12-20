use super::connection::{self, Conn, Outcome};
use super::options::ServerOptions;
use super::parking::{ParkingConfig, ParkingLot};
use crate::web::{ambient, HttpContext};
use crate::wire::writer::simple_response;
use crate::wire::ParserOptions;
use std::io::{self, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{channel, Sender};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// A request handler in the explicit style.
pub type Handler = Arc<dyn Fn(&mut HttpContext) + Send + Sync + 'static>;

pub(crate) struct Shared {
    pub options: ServerOptions,
    pub parser: ParserOptions,
    pub handler: Handler,
    pub stopping: Arc<AtomicBool>,
    /// Present when `park_idle_connections` is on.
    pub parking: Option<Arc<ParkingLot>>,
}

impl Shared {
    pub fn log(&self, msg: &str) {
        if let Some(log) = self.options.log {
            log(msg);
        }
    }

    pub fn is_stopping(&self) -> bool {
        self.stopping.load(Ordering::SeqCst)
    }
}

/// A bound, not-yet-running server.
///
/// ```no_run
/// use rusthttp::{HttpServer, ServerOptions};
///
/// let server = HttpServer::bind(ServerOptions::new("127.0.0.1:8080")).unwrap();
/// server.run(|ctx| ctx.response.write("Hello")).unwrap();
/// ```
pub struct HttpServer {
    options: ServerOptions,
    listeners: Vec<TcpListener>,
}

impl HttpServer {
    /// Opens every address in `options.bindings`.
    pub fn bind(options: ServerOptions) -> io::Result<HttpServer> {
        if options.bindings.is_empty() {
            return Err(io::Error::new(io::ErrorKind::InvalidInput, "no bindings configured"));
        }
        let mut listeners = Vec::new();
        for b in &options.bindings {
            listeners.push(TcpListener::bind(b.as_str())?);
        }
        Ok(HttpServer { options, listeners })
    }

    pub fn local_addrs(&self) -> Vec<SocketAddr> {
        self.listeners.iter().filter_map(|l| l.local_addr().ok()).collect()
    }

    /// Starts serving with an explicit-style handler and returns immediately.
    pub fn start<F>(self, handler: F) -> ServerHandle
    where
        F: Fn(&mut HttpContext) + Send + Sync + 'static,
    {
        self.start_handler(Arc::new(handler))
    }

    /// Starts serving with an ambient-style handler (`Request::*` / `Response::*`).
    pub fn start_ambient<F>(self, handler: F) -> ServerHandle
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.start(move |ctx: &mut HttpContext| ambient::enter(ctx, &handler))
    }

    /// Serves with an explicit-style handler, blocking until the server stops.
    pub fn run<F>(self, handler: F) -> io::Result<()>
    where
        F: Fn(&mut HttpContext) + Send + Sync + 'static,
    {
        self.start(handler).wait();
        Ok(())
    }

    /// Serves with an ambient-style handler, blocking until the server stops.
    pub fn run_ambient<F>(self, handler: F) -> io::Result<()>
    where
        F: Fn() + Send + Sync + 'static,
    {
        self.start_ambient(handler).wait();
        Ok(())
    }

    fn start_handler(self, handler: Handler) -> ServerHandle {
        let addrs = self.local_addrs();
        let parser = ParserOptions {
            max_head_bytes: self.options.max_head_bytes,
            max_target_bytes: self.options.max_target_bytes,
            ..Default::default()
        };
        let workers_n = self.options.workers.max(1);
        let max_connections = self.options.max_connections.max(1);
        let stopping = Arc::new(AtomicBool::new(false));
        let live = Arc::new(AtomicUsize::new(0));

        // Ready connections (with bytes to read) flow to the workers through this queue.
        let (work_tx, work_rx) = channel::<Conn>();
        let work_rx = Arc::new(Mutex::new(work_rx));

        let mut parking_thread = None;
        let parking = if self.options.park_idle_connections {
            let config = ParkingConfig {
                header_timeout: self.options.header_timeout,
                keep_alive_timeout: self.options.keep_alive_timeout,
                log: self.options.log,
            };
            match ParkingLot::start(config, Arc::clone(&stopping), work_tx.clone()) {
                Ok((lot, handle)) => {
                    parking_thread = Some(handle);
                    Some(lot)
                }
                Err(e) => {
                    if let Some(log) = self.options.log {
                        log(&format!("parking unavailable, using blocking workers: {e}"));
                    }
                    None
                }
            }
        } else {
            None
        };

        let shared = Arc::new(Shared {
            options: self.options,
            parser,
            handler,
            stopping: Arc::clone(&stopping),
            parking,
        });

        let mut workers = Vec::with_capacity(workers_n);
        for i in 0..workers_n {
            let rx = Arc::clone(&work_rx);
            let shared = Arc::clone(&shared);
            let h = thread::Builder::new()
                .name(format!("rusthttp-worker-{i}"))
                .spawn(move || loop {
                    let next = match rx.lock() {
                        Ok(guard) => guard.recv(),
                        Err(_) => break,
                    };
                    let Ok(conn) = next else { break }; // queue closed: stopping
                    if let Outcome::Park(conn) = connection::serve(conn, &shared) {
                        if let Some(lot) = &shared.parking {
                            lot.park(conn);
                        }
                    }
                })
                .expect("failed to spawn worker thread");
            workers.push(h);
        }

        let mut acceptors = Vec::with_capacity(self.listeners.len());
        for listener in self.listeners {
            // With parking, new connections go to the parking lot first; the acceptor then
            // does not need the work queue at all.
            let work_tx: Option<Sender<Conn>> =
                if shared.parking.is_some() { None } else { Some(work_tx.clone()) };
            let shared = Arc::clone(&shared);
            let live = Arc::clone(&live);
            let h = thread::Builder::new()
                .name("rusthttp-acceptor".to_string())
                .spawn(move || {
                    for conn in listener.incoming() {
                        if shared.is_stopping() {
                            break;
                        }
                        let stream = match conn {
                            Ok(s) => s,
                            Err(e) => {
                                shared.log(&format!("accept error: {e}"));
                                thread::sleep(Duration::from_millis(10));
                                continue;
                            }
                        };
                        if live.load(Ordering::SeqCst) >= max_connections {
                            reject_busy(stream);
                            continue;
                        }
                        let conn = Conn::new(stream, &live);
                        match (&shared.parking, &work_tx) {
                            (Some(lot), _) => lot.park(conn),
                            (None, Some(tx)) => {
                                if tx.send(conn).is_err() {
                                    break;
                                }
                            }
                            (None, None) => break,
                        }
                    }
                })
                .expect("failed to spawn acceptor thread");
            acceptors.push(h);
        }
        // Only the parking thread (or the acceptors) keep the work queue open now, so it
        // closes, and the workers exit, once they stop.
        drop(work_tx);

        let mode = if shared.parking.is_some() { "idle parking on" } else { "blocking" };
        for a in &addrs {
            shared.log(&format!("listening on http://{a} ({workers_n} workers, {mode})"));
        }

        ServerHandle {
            shared,
            addrs,
            acceptors,
            parking_thread,
            workers,
        }
    }
}

/// Over `max_connections`: answer 503 and close, without involving any worker.
fn reject_busy(mut stream: TcpStream) {
    let _ = stream.set_write_timeout(Some(Duration::from_millis(500)));
    let _ = stream.write_all(&simple_response(503, "Server busy", true));
}

/// A running server.
pub struct ServerHandle {
    shared: Arc<Shared>,
    addrs: Vec<SocketAddr>,
    acceptors: Vec<JoinHandle<()>>,
    parking_thread: Option<JoinHandle<()>>,
    workers: Vec<JoinHandle<()>>,
}

impl ServerHandle {
    /// The first listening address (useful with port `0`).
    pub fn local_addr(&self) -> SocketAddr {
        self.addrs[0]
    }

    pub fn local_addrs(&self) -> &[SocketAddr] {
        &self.addrs
    }

    /// Graceful stop: stop accepting, close idle connections, let in-flight requests
    /// finish, then return.
    pub fn stop(self) {
        self.shared.stopping.store(true, Ordering::SeqCst);
        if let Some(lot) = &self.shared.parking {
            lot.wake();
        }
        for a in &self.addrs {
            // Wake the blocking accept() so the acceptor notices the flag.
            let mut wake = *a;
            if wake.ip().is_unspecified() {
                wake.set_ip(if wake.is_ipv4() {
                    std::net::Ipv4Addr::LOCALHOST.into()
                } else {
                    std::net::Ipv6Addr::LOCALHOST.into()
                });
            }
            let _ = TcpStream::connect_timeout(&wake, Duration::from_secs(1));
        }
        self.wait();
    }

    /// Blocks until the server has stopped.
    pub fn wait(self) {
        for h in self.acceptors {
            let _ = h.join();
        }
        if let Some(h) = self.parking_thread {
            let _ = h.join();
        }
        for h in self.workers {
            let _ = h.join();
        }
    }
}
