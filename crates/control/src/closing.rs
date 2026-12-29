//! Connections that one thread ends while others wait for them.
//!
//! On most systems, shutting a socket down ends every read and write that waits for it. On
//! Windows, it only ends those that begin later, and the others go on waiting until the
//! other end does something, which can be never. So whoever ends a connection there also
//! has to end these waits.

use std::{
    io::{self, Read, Write},
    net::{Shutdown, TcpStream},
    ops::Deref,
};

/// A socket that waits when it reads and writes
#[cfg(not(windows))]
pub trait Socket {
    fn shut_down(&self, how: Shutdown) -> io::Result<()>;
}

/// A socket that waits when it reads and writes
#[cfg(windows)]
pub trait Socket: std::os::windows::io::AsRawSocket {
    fn shut_down(&self, how: Shutdown) -> io::Result<()>;
}

impl Socket for TcpStream {
    fn shut_down(&self, how: Shutdown) -> io::Result<()> {
        self.shutdown(how)
    }
}

impl Socket for socket2::Socket {
    fn shut_down(&self, how: Shutdown) -> io::Result<()> {
        self.shutdown(how)
    }
}

/// Windows takes one write of any size into its own memory, if there is any room at all.
/// So somebody who reads nothing would cost as much as the longest message, and it would
/// look as if they had got it. In pieces, only the first ones fit.
#[cfg(windows)]
const PIECE: usize = 64 << 10;

/// All threads have to use the same one of these. Shutting the socket itself down ends
/// nobody's wait on Windows.
#[derive(Debug)]
pub struct Closable<S> {
    socket: S,
    #[cfg(windows)]
    waits: waits::Waits,
}

impl<S: Socket> Closable<S> {
    pub fn new(socket: S) -> Self {
        Self {
            socket,
            #[cfg(windows)]
            waits: waits::Waits::default(),
        }
    }

    /// Ends the connection for both sides, and every read and write that waits. Reading
    /// returns nothing from then on.
    pub fn close(&self) {
        // Fails if the other end is gone already.
        _ = self.socket.shut_down(Shutdown::Both);
        #[cfg(windows)]
        self.waits.end_all(&self.socket);
    }

    /// Tells the other end that nothing more comes, and ends every write that waits. Here,
    /// it can still be read, with one exception: if a write did wait, Windows can end the
    /// whole connection with it. That only happens to somebody who did not read.
    pub fn finish(&self) {
        _ = self.socket.shut_down(Shutdown::Write);
        #[cfg(windows)]
        self.waits.end_writes(&self.socket);
    }
}

/// For the limits in time and all else that a socket has
impl<S> Deref for Closable<S> {
    type Target = S;

    fn deref(&self) -> &S {
        &self.socket
    }
}

impl<S> Read for &Closable<S>
where
    for<'a> &'a S: Read,
{
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        #[cfg(windows)]
        return self
            .waits
            .reads
            .during(|| (&self.socket).read(to))
            .unwrap_or(Ok(0));
        #[cfg(not(windows))]
        (&self.socket).read(to)
    }
}

impl<S> Write for &Closable<S>
where
    for<'a> &'a S: Write,
{
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        #[cfg(windows)]
        return self
            .waits
            .writes
            .during(|| (&self.socket).write(&from[..from.len().min(PIECE)]))
            .unwrap_or_else(|| Err(io::ErrorKind::BrokenPipe.into()));
        #[cfg(not(windows))]
        (&self.socket).write(from)
    }

    fn flush(&mut self) -> io::Result<()> {
        // Sockets keep nothing back.
        Ok(())
    }
}

#[cfg(windows)]
mod waits {
    use super::{Socket, io};
    use std::{
        ptr::null,
        sync::atomic::{AtomicBool, AtomicUsize, Ordering},
        thread,
        time::{Duration, Instant},
    };
    use windows_sys::Win32::System::IO::CancelIoEx;

    /// It takes a moment. After this time, something else is wrong, and nobody should hang.
    pub const PATIENCE: Duration = Duration::from_secs(2);

    /// Reading, or writing
    #[derive(Debug, Default)]
    pub struct Way {
        is_closed: AtomicBool,
        /// Calls that wait now, or are about to
        count: AtomicUsize,
    }

    impl Way {
        /// None if this way was closed before the end of it, unless it went well.
        pub fn during<T>(&self, work: impl FnOnce() -> io::Result<T>) -> Option<io::Result<T>> {
            // In this order: either this sees that it is closed, or `end` sees this.
            self.count.fetch_add(1, Ordering::SeqCst);
            let is_closed = || self.is_closed.load(Ordering::SeqCst);
            let result = (!is_closed()).then(work);
            self.count.fetch_sub(1, Ordering::SeqCst);
            result.filter(|result| result.is_ok() || !is_closed())
        }
    }

    #[derive(Debug, Default)]
    pub struct Waits {
        pub reads: Way,
        pub writes: Way,
    }

    impl Waits {
        pub fn end_all(&self, socket: &impl Socket) {
            end(socket, &[&self.reads, &self.writes]);
        }

        /// A read that waits meanwhile can end with an error that asks for another try.
        pub fn end_writes(&self, socket: &impl Socket) {
            end(socket, &[&self.writes]);
        }
    }

    /// The socket has to be shut down already.
    #[allow(unsafe_code, reason = "only the system's interface of C can do it")]
    fn end(socket: &impl Socket, ways: &[&Way]) {
        for way in ways {
            way.is_closed.store(true, Ordering::SeqCst);
        }
        let is_used = || ways.iter().any(|way| way.count.load(Ordering::SeqCst) != 0);
        let until = Instant::now() + PATIENCE;
        // Again and again, because a call can be between its look and its wait.
        while is_used() && Instant::now() < until {
            // SAFETY: the socket is open for as long as it is borrowed. Null stands for
            // everything that waits for it, and whoever waits keeps the memory until the
            // system is done with it, also if it was cancelled.
            unsafe { CancelIoEx(socket.as_raw_socket() as _, null()) };
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// For the other end of a connection that reads nothing: writes until nothing fits any
/// more, so that the next write has to wait. The connection must not wait meanwhile.
/// Returns how many bytes did fit.
#[cfg(test)]
pub fn fill(mut connection: impl Write) -> usize {
    let mut count = 0;
    // The system can move something on a little later, and has room again then.
    for _ in 0..10 {
        loop {
            match connection.write(&[0; 32 << 10]) {
                Ok(length) => count += length,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                Err(error) => panic!("{error}"),
            }
        }
        std::thread::sleep(std::time::Duration::from_millis(5));
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        net::TcpListener,
        sync::mpsc,
        thread,
        time::{Duration, Instant},
    };

    /// Nothing here should take as long.
    const LONG: Duration = Duration::from_secs(5);

    /// The other end, which says nothing, and ours
    fn connect(listener: &TcpListener) -> (TcpStream, Closable<TcpStream>) {
        let other = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let own = listener.accept().unwrap().0;
        // Only so that a test fails, and does not hang, if nothing ends a wait
        own.set_read_timeout(Some(2 * LONG)).unwrap();
        own.set_write_timeout(Some(2 * LONG)).unwrap();
        (other, Closable::new(own))
    }

    /// Does the first one on another thread, and the second one after so many steps.
    fn meanwhile<T: Send>(steps: u64, wait: impl FnOnce() -> T + Send, end: impl FnOnce()) -> T {
        thread::scope(|scope| {
            let (sender, begins) = mpsc::channel();
            let waiting = scope.spawn(move || {
                sender.send(()).unwrap();
                wait()
            });
            begins.recv().unwrap();
            thread::sleep(Duration::from_micros(steps * 100));
            let start = Instant::now();
            end();
            let result = waiting.join().unwrap();
            assert!(start.elapsed() < LONG);
            result
        })
    }

    #[test]
    fn reads_end_whenever_they_begin() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        for round in 0..200 {
            let (_other, own) = connect(&listener);
            // Sometimes before it, sometimes in the middle, sometimes later
            let read = meanwhile(round % 20, || (&own).read(&mut [0]), || own.close());
            assert_eq!(read.unwrap(), 0);
            assert_eq!((&own).read(&mut [0]).unwrap(), 0);
            assert!((&own).write(&[0]).is_err());
        }
    }

    #[test]
    fn writes_end_whenever_they_begin() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        // The system can find more room after a while, but never as much.
        let much = vec![0; 64 << 20];
        for round in 0..20 {
            let (other, own) = connect(&listener);
            own.set_nonblocking(true).unwrap();
            fill(&own);
            own.set_nonblocking(false).unwrap();
            let write = || (&own).write_all(&much);
            let end = || {
                if round % 2 == 0 {
                    own.close()
                } else {
                    own.finish()
                }
            };
            assert!(meanwhile(round * 20, write, end).is_err());
            if round % 2 == 1 {
                // The other direction is still there, or the connection has ended.
                let sent = (&other).write_all(b"x");
                let mut byte = [0];
                match sent.and_then(|()| (&own).read_exact(&mut byte)) {
                    Ok(()) => assert_eq!(&byte, b"x"),
                    Err(error) => {
                        let kinds = [
                            io::ErrorKind::ConnectionAborted,
                            io::ErrorKind::ConnectionReset,
                        ];
                        assert!(cfg!(windows) && kinds.contains(&error.kind()), "{error}");
                    }
                }
            }
        }
    }
}
