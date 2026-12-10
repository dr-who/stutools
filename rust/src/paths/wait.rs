//! Waits on the sockets of several paths at once, so the pool hears from whichever path has something to say.
//! Waiting on one path alone stalls the others: an iSCSI write on another path cannot be sent its data until the
//! pool reads that path's R2T, and a target that serves the LUN in order then holds every path behind it.

use std::{io, time::Duration};

/// A path's socket, as the OS names it.
#[cfg(unix)]
pub type Socket = std::os::fd::RawFd;
#[cfg(windows)]
pub type Socket = std::os::windows::io::RawSocket;
#[cfg(not(any(unix, windows)))]
pub type Socket = i32;

/// The socket of `stream`, to wait on.
pub fn socket_of(stream: &std::net::TcpStream) -> Option<Socket> {
    #[cfg(unix)]
    {
        use std::os::fd::AsRawFd;
        Some(stream.as_raw_fd())
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        Some(stream.as_raw_socket())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = stream;
        None
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "freebsd"))]
mod sys {
    use super::{Duration, Socket, io};
    pub type Entry = libc::pollfd;

    pub fn entry(socket: Socket) -> Entry {
        libc::pollfd {
            fd: socket,
            events: libc::POLLIN,
            revents: 0,
        }
    }

    pub fn ready(e: &Entry) -> bool {
        e.revents & (libc::POLLIN | libc::POLLERR | libc::POLLHUP | libc::POLLNVAL) != 0
    }

    pub fn wait(entries: &mut [Entry], wait: Duration) -> io::Result<usize> {
        let ms = super::millis(wait);
        // SAFETY: `entries` is a valid, writable array of `entries.len()` pollfd structures.
        let n = unsafe { libc::poll(entries.as_mut_ptr(), entries.len() as libc::nfds_t, ms) };
        if n < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(n as usize)
    }
}

#[cfg(windows)]
mod sys {
    use super::{Duration, Socket, io};

    /// WSAPOLLFD.
    #[repr(C)]
    #[derive(Clone, Copy)]
    pub struct Entry {
        fd: usize,
        events: i16,
        revents: i16,
    }
    const POLLRDNORM: i16 = 0x0100;
    const POLLERR: i16 = 0x0001;
    const POLLHUP: i16 = 0x0002;
    const POLLNVAL: i16 = 0x0004;

    #[link(name = "ws2_32")]
    unsafe extern "system" {
        fn WSAPoll(fds: *mut Entry, count: u32, timeout: i32) -> i32;
        fn WSAGetLastError() -> i32;
    }

    pub fn entry(socket: Socket) -> Entry {
        Entry {
            fd: socket as usize,
            events: POLLRDNORM,
            revents: 0,
        }
    }

    pub fn ready(e: &Entry) -> bool {
        e.revents & (POLLRDNORM | POLLERR | POLLHUP | POLLNVAL) != 0
    }

    pub fn wait(entries: &mut [Entry], wait: Duration) -> io::Result<usize> {
        let ms = super::millis(wait);
        // SAFETY: `entries` is a valid, writable array of `entries.len()` WSAPOLLFD structures.
        let n = unsafe { WSAPoll(entries.as_mut_ptr(), entries.len() as u32, ms) };
        if n < 0 {
            // SAFETY: no arguments; reads the calling thread's last Winsock error.
            return Err(io::Error::from_raw_os_error(unsafe { WSAGetLastError() }));
        }
        Ok(n as usize)
    }
}

#[cfg(not(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    windows
)))]
mod sys {
    use super::{Duration, Socket, io};
    #[derive(Clone, Copy)]
    pub struct Entry;
    pub fn entry(_: Socket) -> Entry {
        Entry
    }
    pub fn ready(_: &Entry) -> bool {
        false
    }
    pub fn wait(_: &mut [Entry], _: Duration) -> io::Result<usize> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// Whether this platform can wait on several sockets at once; without it, the pool waits on one path at a time.
pub const SUPPORTED: bool = cfg!(any(
    target_os = "linux",
    target_os = "macos",
    target_os = "freebsd",
    windows
));

/// A wait, rounded up to whole milliseconds: a wait cut short would spin.
fn millis(wait: Duration) -> i32 {
    wait.as_micros().div_ceil(1000).min(i32::MAX as u128) as i32
}

/// The sockets of the paths with commands in flight, and which path each belongs to. Its storage is made once,
/// for every path, so a wait never allocates.
pub struct Watch {
    entries: Vec<sys::Entry>,
    paths: Vec<usize>,
}

impl Watch {
    pub fn with_capacity(paths: usize) -> Self {
        Self {
            entries: Vec::with_capacity(paths),
            paths: Vec::with_capacity(paths),
        }
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.paths.clear();
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn add(&mut self, path: usize, socket: Socket) {
        self.entries.push(sys::entry(socket));
        self.paths.push(path);
    }

    /// Waits up to `wait` for any socket to have data, an error or a hang-up (a read then reports the last two).
    /// Returns the first ready path at or after `from` in path order, wrapping, so no path is starved; None when
    /// the wait passed, or a signal interrupted it.
    pub fn wait(&mut self, wait: Duration, from: usize) -> io::Result<Option<usize>> {
        match sys::wait(&mut self.entries, wait) {
            Ok(0) => return Ok(None),
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::Interrupted => return Ok(None),
            Err(e) => return Err(e),
        }
        let ready = |i: &usize| sys::ready(&self.entries[*i]);
        let n = self.entries.len();
        Ok((0..n)
            .filter(ready)
            .map(|i| self.paths[i])
            .min_by_key(|&p| (p < from, p)))
    }
}

#[cfg(all(
    test,
    any(
        target_os = "linux",
        target_os = "macos",
        target_os = "freebsd",
        windows
    )
))]
mod tests {
    use super::*;
    use std::io::Write;
    use std::net::{TcpListener, TcpStream};

    #[test]
    fn the_path_with_data_is_the_one_returned() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let quiet = TcpStream::connect(addr).unwrap();
        let (_quiet_peer, _) = listener.accept().unwrap();
        let busy = TcpStream::connect(addr).unwrap();
        let (mut busy_peer, _) = listener.accept().unwrap();
        let mut watch = Watch::with_capacity(2);
        watch.add(0, socket_of(&quiet).unwrap());
        watch.add(1, socket_of(&busy).unwrap());
        assert_eq!(watch.wait(Duration::from_millis(20), 0).unwrap(), None);
        busy_peer.write_all(b"x").unwrap();
        watch.clear();
        watch.add(0, socket_of(&quiet).unwrap());
        watch.add(1, socket_of(&busy).unwrap());
        assert_eq!(watch.wait(Duration::from_secs(5), 0).unwrap(), Some(1));
    }

    #[test]
    fn ready_paths_are_taken_in_turn_from_the_cursor() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let mut streams = Vec::new();
        for _ in 0..3 {
            let s = TcpStream::connect(addr).unwrap();
            let (mut peer, _) = listener.accept().unwrap();
            peer.write_all(b"x").unwrap();
            // Block until the byte has arrived, so every socket is readable before the waits below.
            s.peek(&mut [0u8; 1]).unwrap();
            streams.push((s, peer));
        }
        let mut watch = Watch::with_capacity(3);
        for from in [0, 1, 2, 3] {
            watch.clear();
            for (i, (s, _)) in streams.iter().enumerate() {
                watch.add(i, socket_of(s).unwrap());
            }
            let got = watch.wait(Duration::from_secs(5), from).unwrap();
            assert_eq!(got, Some(if from >= 3 { 0 } else { from }));
        }
    }
}
