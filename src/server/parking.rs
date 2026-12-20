//! The parking lot: one thread that holds every connection waiting for its next request.
//!
//! ```text
//! acceptor ──new connection──► ┌──────────── parking lot (1 thread) ────────────┐
//! worker ──idle keep-alive───► │ OS poll() on all parked sockets + a waker       │
//!                              │ · bytes arrived      → hand to a worker         │
//!                              │ · deadline passed    → close (408 if partial)   │
//!                              └─────────────────────────────────────────────────┘
//! ```
//!
//! A connection that is open but silent (keep-alive between clicks, an abandoned tab, a client
//! trickling its request) therefore costs no worker thread. Workers only ever handle
//! connections that have bytes ready to read.

use super::connection::Conn;
use super::poller::{self, PollFd};
use crate::wire::writer::simple_response;
use std::io::{self, Write};
use std::net::UdpSocket;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

/// Settings the parking thread needs.
#[derive(Clone)]
pub(crate) struct ParkingConfig {
    pub header_timeout: Duration,
    pub keep_alive_timeout: Duration,
    pub log: Option<fn(&str)>,
}

/// Handle used by acceptors and workers to park connections.
pub(crate) struct ParkingLot {
    tx: Sender<Conn>,
    waker: UdpSocket,
}

impl ParkingLot {
    /// Starts the parking thread. Ready connections are sent to `work_tx`.
    pub fn start(
        config: ParkingConfig,
        stopping: Arc<AtomicBool>,
        work_tx: Sender<Conn>,
    ) -> io::Result<(Arc<ParkingLot>, JoinHandle<()>)> {
        // A loopback UDP pair lets other threads interrupt the blocking poll() immediately
        // when they park a connection (the "self-pipe" technique).
        let wake_rx = UdpSocket::bind("127.0.0.1:0")?;
        wake_rx.set_nonblocking(true)?;
        let waker = UdpSocket::bind("127.0.0.1:0")?;
        waker.connect(wake_rx.local_addr()?)?;

        let (tx, rx) = channel::<Conn>();
        let handle = thread::Builder::new()
            .name("rusthttp-parking".to_string())
            .spawn(move || run(config, stopping, rx, wake_rx, work_tx))?;
        Ok((Arc::new(ParkingLot { tx, waker }), handle))
    }

    /// Parks a connection until its next bytes arrive.
    pub fn park(&self, conn: Conn) {
        if self.tx.send(conn).is_ok() {
            self.wake();
        }
    }

    /// Interrupts the parking thread's wait (used on park and on shutdown).
    pub fn wake(&self) {
        let _ = self.waker.send(&[1]);
    }
}

fn deadline(c: &Conn, cfg: &ParkingConfig) -> Instant {
    c.deadline(cfg.header_timeout, cfg.keep_alive_timeout)
}

fn run(
    cfg: ParkingConfig,
    stopping: Arc<AtomicBool>,
    rx: Receiver<Conn>,
    wake_rx: UdpSocket,
    work_tx: Sender<Conn>,
) {
    let mut parked: Vec<Conn> = Vec::new();
    let mut fds: Vec<PollFd> = Vec::new();
    let mut drain = [0u8; 64];

    loop {
        while let Ok(c) = rx.try_recv() {
            parked.push(c);
        }
        if stopping.load(Ordering::SeqCst) {
            return; // dropping `parked` closes every idle connection
        }

        // Close connections whose idle or header deadline has passed.
        let now = Instant::now();
        parked.retain_mut(|c| {
            if now < deadline(c, &cfg) {
                return true;
            }
            if !c.buf.is_empty() {
                // A request started but never finished: say so before closing.
                let _ = c.stream.set_nonblocking(true);
                let _ = c.stream.write_all(&simple_response(408, "Request timeout", true));
            }
            false
        });

        // Wait for any parked socket (or the waker) to become readable.
        fds.clear();
        fds.push(PollFd::readable(&wake_rx));
        fds.extend(parked.iter().map(|c| PollFd::readable(&c.stream)));
        let timeout_ms = parked
            .iter()
            .map(|c| deadline(c, &cfg).saturating_duration_since(now))
            .min()
            .map(|d| d.as_millis().min(1000) as i32 + 1)
            .unwrap_or(1000);

        if let Err(e) = poller::wait(&mut fds, timeout_ms) {
            if let Some(log) = cfg.log {
                log(&format!("parking poll error: {e}"));
            }
            thread::sleep(Duration::from_millis(10));
            continue;
        }

        if fds[0].is_ready() {
            while wake_rx.recv(&mut drain).is_ok() {}
        }

        // Hand ready connections to the workers. Walk backwards so swap_remove keeps the
        // remaining indices valid.
        for i in (1..fds.len()).rev() {
            if fds[i].is_ready() {
                let c = parked.swap_remove(i - 1);
                if work_tx.send(c).is_err() {
                    return; // workers gone: server stopping
                }
            }
        }
    }
}
