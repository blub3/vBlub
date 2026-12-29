//! The way of the requests: a pipe or, where the system has that, a socket. An
//! open file can go through a socket together with a request. A machine in a
//! sandbox can use it, although it could not open it itself.

use std::{
    fs::File,
    io::{self, Read, Write},
    process::{Child, Command},
};

#[cfg(unix)]
use {
    rustix::{
        cmsg_space,
        net::{
            RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
            SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
        },
    },
    std::{
        io::{IoSlice, IoSliceMut},
        mem::MaybeUninit,
        os::{
            fd::{AsFd, OwnedFd},
            unix::net::UnixStream,
        },
        process::Stdio,
    },
};

/// Whether open files can go with requests
pub const CAN_HAND_OVER: bool = cfg!(unix);

/// Files that came with requests, the oldest one first
pub type HandedOver = std::sync::Arc<std::sync::Mutex<std::collections::VecDeque<File>>>;

/// The side of the manager. The machine notices when this goes away.
#[derive(Debug)]
pub struct Orders {
    #[cfg(unix)]
    way: UnixStream,
    #[cfg(not(unix))]
    way: Option<std::process::ChildStdin>,
}

impl Orders {
    /// Makes this the standard input of a program that starts next. The machine
    /// notices the end of this only after `command` is gone, too.
    pub fn prepare(command: &mut Command) -> io::Result<Self> {
        #[cfg(unix)]
        {
            let (way, other) = UnixStream::pair()?;
            command.stdin(Stdio::from(OwnedFd::from(other)));
            Ok(Self { way })
        }
        #[cfg(not(unix))]
        {
            command.stdin(std::process::Stdio::piped());
            Ok(Self { way: None })
        }
    }

    /// Has to be called when the program has started.
    #[cfg_attr(unix, expect(unused_variables))]
    pub fn connect(&mut self, process: &mut Child) {
        #[cfg(not(unix))]
        {
            self.way = process.stdin.take();
        }
    }

    pub fn send(&mut self, line: &[u8]) -> io::Result<()> {
        #[cfg(unix)]
        return self.way.write_all(line);
        #[cfg(not(unix))]
        {
            let way = self.way.as_mut();
            way.ok_or(io::ErrorKind::NotConnected)?.write_all(line)
        }
    }

    /// Sends an open file together with a request. The position in it belongs to
    /// both sides from then on.
    pub fn send_with(&mut self, line: &[u8], file: &File) -> io::Result<()> {
        #[cfg(unix)]
        {
            let files = [file.as_fd()];
            let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(1))];
            let mut message = SendAncillaryBuffer::new(&mut space);
            if !message.push(SendAncillaryMessage::ScmRights(&files)) {
                return Err(io::Error::other("no space for a file"));
            }
            // It goes with the first byte, whatever becomes of the others.
            let parts = [IoSlice::new(line)];
            let count = loop {
                match sendmsg(&self.way, &parts, &mut message, SendFlags::empty()) {
                    Err(rustix::io::Errno::INTR) => {}
                    result => break result?,
                }
            };
            self.way.write_all(&line[count..])
        }
        #[cfg(not(unix))]
        {
            _ = (line, file);
            Err(io::ErrorKind::Unsupported.into())
        }
    }
}

/// The open file that another program sends through a socket, together with at least
/// one byte. None if it ends without that.
#[cfg(unix)]
pub fn receive_file(way: UnixStream) -> io::Result<Option<File>> {
    let mut socket = Socket {
        input: way.into(),
        files: HandedOver::default(),
    };
    loop {
        let count = match socket.read(&mut [0; 256]) {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        let mut files = socket
            .files
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let file = files.pop_front();
        if let Some(file) = &file {
            // Programs that start later must not get it.
            rustix::io::fcntl_setfd(file, rustix::io::FdFlags::CLOEXEC)?;
        }
        if file.is_some() || count == 0 {
            return Ok(file);
        }
    }
}

/// The side of the machine: its standard input, and the files that come there
pub fn input() -> io::Result<(Box<dyn Read + Send>, HandedOver)> {
    let files = HandedOver::default();
    #[cfg(unix)]
    {
        // Somebody else may have started it with a pipe or a terminal.
        let input = io::stdin().as_fd().try_clone_to_owned()?;
        if rustix::net::sockopt::socket_type(&input).is_ok() {
            let socket = Socket {
                input,
                files: files.clone(),
            };
            return Ok((Box::new(socket), files));
        }
    }
    Ok((Box::new(io::stdin()), files))
}

#[cfg(unix)]
struct Socket {
    input: OwnedFd,
    files: HandedOver,
}

#[cfg(unix)]
impl Read for Socket {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        // More than one can only come from a manager of another version.
        let mut space = [MaybeUninit::uninit(); cmsg_space!(ScmRights(4))];
        let mut message = RecvAncillaryBuffer::new(&mut space);
        let mut parts = [IoSliceMut::new(buffer)];
        let received = recvmsg(&self.input, &mut parts, &mut message, RecvFlags::empty())?;
        for message in message.drain() {
            if let RecvAncillaryMessage::ScmRights(files) = message {
                let mut waiting = self.files.lock().unwrap_or_else(|error| error.into_inner());
                waiting.extend(files.map(File::from));
            }
        }
        Ok(received.bytes)
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{env, fs, io::BufRead, io::BufReader, process};

    #[test]
    fn files_come_with_their_line() {
        let folder = env::temp_dir().join(format!("vblub-orders-{}", process::id()));
        fs::create_dir(&folder).unwrap();
        let (way, other) = UnixStream::pair().unwrap();
        let mut orders = Orders { way };
        let files = HandedOver::default();
        let mut input = BufReader::new(Socket {
            input: other.into(),
            files: files.clone(),
        });
        // Longer than what fits into the socket
        let long = [&[b'x'; 300_000][..], b"\n"].concat();
        let sender = std::thread::spawn(move || {
            orders.send(b"first\n").unwrap();
            for name in ["one", "two"] {
                let path = folder.join(name);
                fs::write(&path, name).unwrap();
                orders
                    .send_with(&long, &File::open(&path).unwrap())
                    .unwrap();
            }
            fs::remove_dir_all(folder).unwrap();
        });
        let mut line = String::new();
        input.read_line(&mut line).unwrap();
        assert_eq!(line, "first\n");
        for name in ["one", "two"] {
            line.clear();
            input.read_line(&mut line).unwrap();
            assert_eq!(line.len(), 300_001);
            let mut file = files.lock().unwrap().pop_front().unwrap();
            let mut contents = String::new();
            // It is deleted already, but still open.
            file.read_to_string(&mut contents).unwrap();
            assert_eq!(contents, name);
        }
        sender.join().unwrap();
        line.clear();
        assert_eq!(input.read_line(&mut line).unwrap(), 0);
    }

    #[test]
    fn a_file_comes_alone() {
        let send = |file: Option<&File>| {
            let (way, other) = UnixStream::pair().unwrap();
            let mut orders = Orders { way };
            orders.send(b"some words").unwrap();
            if let Some(file) = file {
                orders.send_with(b"!", file).unwrap();
            }
            drop(orders);
            receive_file(other).unwrap()
        };
        assert!(send(None).is_none());
        let own = File::open(env::current_exe().unwrap()).unwrap();
        let size = |file: &File| file.metadata().unwrap().len();
        assert_eq!(size(&send(Some(&own)).unwrap()), size(&own));
    }
}
