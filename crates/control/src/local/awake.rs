//! Local sockets of Windows, whose readers do not sleep for ever.
//!
//! If the other end goes in the moment in which somebody begins to read, Windows sometimes
//! wakes nobody: on Windows 10, in about 1 of 200 connections. The end is not lost,
//! because the next read finds it at once. So nobody waits for long here without looking
//! again.
//!
//! A limit in time of the socket itself would not do. When it is over, Windows cancels the
//! read, and in about 1 of 10,000 cases, it says that the read still goes on (error 997).
//! Nobody could wait for the end of that read, and it could write into memory that is
//! already used for something else. So no read begins here before there is something.

use crate::closing;
use socket2::Socket;
use std::{
    io::{self, ErrorKind, Read, Write},
    net::Shutdown,
    ops::Deref,
    os::windows::io::{AsRawSocket, RawSocket},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};
use windows_sys::Win32::Networking::WinSock::{POLLRDNORM, WSAPOLLFD, WSAPoll};

/// How late somebody hears of what did not wake them
const SLICE: Duration = Duration::from_millis(100);

/// Only one thread may read.
#[derive(Debug)]
pub struct Awake {
    socket: Socket,
    /// How long a read may wait. The socket does not know it.
    limit: Mutex<Option<Duration>>,
}

impl Awake {
    pub fn new(socket: Socket) -> Self {
        Self {
            socket,
            limit: Mutex::default(),
        }
    }

    /// Counts for the reads that begin later.
    pub fn set_read_timeout(&self, time: Option<Duration>) -> io::Result<()> {
        *self.limit.lock().unwrap_or_else(PoisonError::into_inner) = time;
        Ok(())
    }

    /// Waits until there is something to read, or the end. Takes nothing away, and leaves
    /// the connection as it is when the time is over.
    fn wait(&self) -> io::Result<()> {
        let limit = *self.limit.lock().unwrap_or_else(PoisonError::into_inner);
        let until = limit.and_then(|limit| Instant::now().checked_add(limit));
        loop {
            let left = until.map(|until| until.saturating_duration_since(Instant::now()));
            if self.has_news(left.map_or(SLICE, |left| left.min(SLICE)))? {
                return Ok(());
            }
            if left.is_some_and(|left| left.is_zero()) {
                return Err(ErrorKind::TimedOut.into());
            }
        }
    }

    /// Whether a read would not have to wait, at the latest after this time
    #[allow(unsafe_code, reason = "only the system's interface of C can do it")]
    fn has_news(&self, time: Duration) -> io::Result<bool> {
        let mut wanted = WSAPOLLFD {
            fd: self.socket.as_raw_socket() as _,
            events: POLLRDNORM,
            revents: 0,
        };
        // Not too early. It is never more than a slice.
        let time = time.as_micros().div_ceil(1000) as i32;
        // SAFETY: there is one of them, and it is only used until this returns. The socket
        // is open for as long as it is borrowed.
        match unsafe { WSAPoll(&raw mut wanted, 1, time) } {
            0 => Ok(false),
            // An error of the connection, too: the read says which one.
            1.. => Ok(true),
            _ => Err(io::Error::last_os_error()),
        }
    }
}

impl Read for &Awake {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        self.wait()?;
        // Does not wait any more.
        (&self.socket).read(to)
    }
}

impl Write for &Awake {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        (&self.socket).write(from)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// For all that has nothing to do with reading
impl Deref for Awake {
    type Target = Socket;

    fn deref(&self) -> &Socket {
        &self.socket
    }
}

impl AsRawSocket for Awake {
    fn as_raw_socket(&self) -> RawSocket {
        self.socket.as_raw_socket()
    }
}

impl closing::Socket for Awake {
    fn shut_down(&self, how: Shutdown) -> io::Result<()> {
        self.socket.shutdown(how)
    }
}

/// With TCP, so that they also run where Windows' programs do without its local sockets.
/// Those are in the tests of the module around this one.
#[cfg(test)]
mod tests {
    use super::*;
    use crate::closing::Closable;
    use std::{
        net::{TcpListener, TcpStream},
        thread,
    };

    fn connect() -> (TcpStream, Closable<Awake>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let other = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let own = listener.accept().unwrap().0;
        (other, Closable::new(Awake::new(own.into())))
    }

    #[test]
    fn a_read_lasts_longer_than_a_slice() {
        let (mut other, own) = connect();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(SLICE * 5 / 2);
                other.write_all(b"late").unwrap();
                thread::sleep(SLICE * 5 / 2);
                drop(other);
            });
            let mut text = String::new();
            (&own).read_to_string(&mut text).unwrap();
            assert_eq!(text, "late");
        });
    }

    #[test]
    fn a_read_can_be_ended_in_every_slice() {
        let (_other, own) = connect();
        thread::scope(|scope| {
            let reading = scope.spawn(|| (&own).read(&mut [0]));
            thread::sleep(SLICE * 3 / 2);
            let start = Instant::now();
            own.close();
            assert_eq!(reading.join().unwrap().unwrap(), 0);
            // The system may be busy, but nobody waits for the other end.
            assert!(start.elapsed() < Duration::from_secs(5));
            println!("ended after {:?}", start.elapsed());
        });
    }
}
