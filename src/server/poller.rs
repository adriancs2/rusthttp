//! Socket readiness through the operating system, without any crate:
//! `WSAPoll` on Windows (ws2_32, already linked by std) and `poll(2)` on Unix (libc).
//!
//! Both functions take an array of `{ socket, requested events, returned events }` and block
//! until at least one socket is ready or the timeout expires. The two APIs have the same
//! shape, so one small wrapper covers Windows, Linux and macOS.
//!
//! The `unsafe` here is limited to the two FFI calls; everything around them is safe Rust.

use std::io;

#[cfg(windows)]
mod sys {
    use std::io;
    use std::os::windows::io::AsRawSocket;

    /// `WSAPOLLFD`
    #[repr(C)]
    pub struct PollFd {
        fd: usize, // SOCKET (UINT_PTR)
        events: i16,
        revents: i16,
    }

    const POLLRDNORM: i16 = 0x0100; // "readable": data, or a pending close
    const POLLERR: i16 = 0x0001;
    const POLLHUP: i16 = 0x0002;
    const POLLNVAL: i16 = 0x0004;

    #[link(name = "ws2_32")]
    extern "system" {
        fn WSAPoll(fds: *mut PollFd, nfds: u32, timeout: i32) -> i32;
        fn WSAGetLastError() -> i32;
    }

    impl PollFd {
        pub fn readable<S: AsRawSocket>(s: &S) -> Self {
            Self { fd: s.as_raw_socket() as usize, events: POLLRDNORM, revents: 0 }
        }

        pub fn is_ready(&self) -> bool {
            self.revents & (POLLRDNORM | POLLERR | POLLHUP | POLLNVAL) != 0
        }
    }

    pub fn poll(fds: &mut [PollFd], timeout_ms: i32) -> io::Result<usize> {
        // SAFETY: `fds` is a valid, exclusively borrowed array of `WSAPOLLFD` for the whole
        // call, and its length is passed alongside it.
        let r = unsafe { WSAPoll(fds.as_mut_ptr(), fds.len() as u32, timeout_ms) };
        if r < 0 {
            // SAFETY: no preconditions; reads the calling thread's last Winsock error.
            Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }))
        } else {
            Ok(r as usize)
        }
    }
}

#[cfg(unix)]
mod sys {
    use std::io;
    use std::os::raw::{c_int, c_short};
    use std::os::unix::io::AsRawFd;

    /// `struct pollfd`
    #[repr(C)]
    pub struct PollFd {
        fd: c_int,
        events: c_short,
        revents: c_short,
    }

    const POLLIN: c_short = 0x0001;
    const POLLERR: c_short = 0x0008;
    const POLLHUP: c_short = 0x0010;
    const POLLNVAL: c_short = 0x0020;

    #[cfg(any(target_os = "linux", target_os = "android"))]
    type NFds = std::os::raw::c_ulong;
    #[cfg(not(any(target_os = "linux", target_os = "android")))]
    type NFds = std::os::raw::c_uint;

    extern "C" {
        fn poll(fds: *mut PollFd, nfds: NFds, timeout: c_int) -> c_int;
    }

    impl PollFd {
        pub fn readable<S: AsRawFd>(s: &S) -> Self {
            Self { fd: s.as_raw_fd(), events: POLLIN, revents: 0 }
        }

        pub fn is_ready(&self) -> bool {
            self.revents & (POLLIN | POLLERR | POLLHUP | POLLNVAL) != 0
        }
    }

    pub fn poll_fds(fds: &mut [PollFd], timeout_ms: i32) -> io::Result<usize> {
        loop {
            // SAFETY: `fds` is a valid, exclusively borrowed array of `struct pollfd` for the
            // whole call, and its length is passed alongside it.
            let r = unsafe { poll(fds.as_mut_ptr(), fds.len() as NFds, timeout_ms) };
            if r >= 0 {
                return Ok(r as usize);
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        }
    }

    pub use poll_fds as poll;
}

pub use sys::PollFd;

/// Blocks until at least one entry is ready (readable, closed or errored) or `timeout_ms`
/// passes. Returns the number of ready entries; check each with [`PollFd::is_ready`].
pub fn wait(fds: &mut [PollFd], timeout_ms: i32) -> io::Result<usize> {
    if fds.is_empty() {
        // WSAPoll rejects an empty set; sleeping is the equivalent.
        std::thread::sleep(std::time::Duration::from_millis(timeout_ms.max(0) as u64));
        return Ok(0);
    }
    sys::poll(fds, timeout_ms)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn reports_readable_and_idle_sockets() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let mut a_client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (a_server, _) = listener.accept().unwrap();
        let _b_client = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (b_server, _) = listener.accept().unwrap();

        // Nothing sent yet: times out with nothing ready.
        let mut fds = [PollFd::readable(&a_server), PollFd::readable(&b_server)];
        assert_eq!(wait(&mut fds, 50).unwrap(), 0);

        // Data on A only.
        a_client.write_all(b"x").unwrap();
        let mut fds = [PollFd::readable(&a_server), PollFd::readable(&b_server)];
        assert_eq!(wait(&mut fds, 2000).unwrap(), 1);
        assert!(fds[0].is_ready());
        assert!(!fds[1].is_ready());

        // A closed connection also counts as ready (the read then returns 0).
        drop(_b_client);
        let mut fds = [PollFd::readable(&b_server)];
        assert_eq!(wait(&mut fds, 2000).unwrap(), 1);
        assert!(fds[0].is_ready());
    }
}
