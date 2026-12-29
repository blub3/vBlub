//! A network between machines of this computer, and with nothing else.
//!
//! Each machine is a process of its own and has a connection to each other one,
//! over TCP on 127.0.0.1. There is nobody in the middle who could fail.
//!
//! They meet in a folder that only the user can read. Each has two files there,
//! named after the port where it listens: one that it locks for as long as it
//! lives, and one with a secret that others have to know.

use crate::{
    MAX_FRAME_BYTES, MacAddress, Network,
    gateway::{self, Reply, Side},
    isolated::{restore_frames, save_frames},
    nat,
    packet::Ethernet,
};
use std::{
    collections::VecDeque,
    fs::{self, File, OpenOptions, TryLockError},
    hint::black_box,
    io::{self, ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddrV4, TcpListener, TcpStream},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use vblub_state::{Reader, State, StateError, Writer};

/// Machines in one network
pub const MAX_MEMBERS: usize = 16;
/// Frames that wait for the guest, or for another machine
const MAX_WAITING: usize = 256;
/// Visitors who did not tell the secret yet, and the time that they have
const MAX_STRANGERS: usize = 4;
const TIME_FOR_SECRET: Duration = Duration::from_secs(1);
/// Nothing on the way can take time.
const TIME_TO_CONNECT: Duration = Duration::from_millis(200);
const HEADER: usize = 14;

type Secret = [u8; 32];

/// The guest's end of a network with other machines. Its address is 10.0.3.x.
/// What others send is no more trusted than what the guest does.
pub struct Between {
    side: Side,
    /// None if this machine could not join
    door: Option<Door>,
    others: Vec<Other>,
    /// Frames for the guest
    waiting: VecDeque<Vec<u8>>,
    /// When to look at the sockets again
    next: Option<Duration>,
    /// When something came or went last
    moved: Duration,
}

/// Where others come in
struct Door {
    listener: TcpListener,
    secret: Secret,
    strangers: Vec<Stranger>,
    /// Held until the machine ends
    _files: Files,
}

struct Stranger {
    stream: TcpStream,
    /// What they said until now
    said: Vec<u8>,
    since: Instant,
}

/// The two files of a member. They go away with it.
struct Files {
    /// Its lock says that the member lives.
    alive: Option<File>,
    folder: PathBuf,
    port: u16,
}

impl Files {
    fn new(folder: &Path, port: u16, secret: &Secret) -> io::Result<Self> {
        let alive = create(&alive_file(folder, port), false)?;
        // Some file systems have no locks. Whether somebody answers has to do.
        if let Err(TryLockError::Error(error)) = alive.try_lock()
            && error.kind() != ErrorKind::Unsupported
        {
            return Err(error);
        }
        let files = Self {
            alive: Some(alive),
            folder: folder.into(),
            port,
        };
        create(&secret_file(folder, port), true)?.write_all(secret)?;
        Ok(files)
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        // The next one who joins removes what stays.
        _ = fs::remove_file(secret_file(&self.folder, self.port));
        self.alive = None;
        _ = fs::remove_file(alive_file(&self.folder, self.port));
    }
}

fn alive_file(folder: &Path, port: u16) -> PathBuf {
    folder.join(format!("{port}.alive"))
}

fn secret_file(folder: &Path, port: u16) -> PathBuf {
    folder.join(format!("{port}.secret"))
}

/// Creates a file that only the user can read, or opens it and maybe empties
/// it. On Windows, who can read it depends on the rights of its folder.
fn create(path: &Path, empty: bool) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(empty);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(path)
}

/// The folder where machines meet, for this user alone
pub fn create_folder(path: &Path) -> io::Result<()> {
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    builder.create(path)
}

/// Another machine
struct Other {
    stream: TcpStream,
    /// The card that its last frame came from
    card: Option<MacAddress>,
    /// Bytes that are not a whole frame yet
    received: Vec<u8>,
    /// Frames with their lengths, and how much of the first one is gone
    unsent: VecDeque<Vec<u8>>,
    sent: usize,
}

impl Other {
    fn new(stream: TcpStream) -> io::Result<Self> {
        stream.set_nonblocking(true)?;
        stream.set_nodelay(true)?;
        Ok(Self {
            stream,
            card: None,
            received: Vec::new(),
            unsent: VecDeque::new(),
            sent: 0,
        })
    }

    /// If the other machine is paused or slow, frames get lost.
    fn send(&mut self, frame: &[u8]) {
        if self.unsent.len() < MAX_WAITING {
            let length = frame.len() as u16;
            self.unsent
                .push_back([&length.to_be_bytes(), frame].concat());
        }
    }

    /// An error means that the other machine is gone.
    fn flush(&mut self) -> io::Result<()> {
        while let Some(frame) = self.unsent.front() {
            match self.stream.write(&frame[self.sent..]) {
                Ok(0) => return Err(ErrorKind::WriteZero.into()),
                Ok(count) => self.sent += count,
                Err(error) if error.kind() == ErrorKind::WouldBlock => break,
                Err(error) if error.kind() == ErrorKind::Interrupted => continue,
                Err(error) => return Err(error),
            }
            if self.sent == frame.len() {
                self.unsent.pop_front();
                self.sent = 0;
            }
        }
        Ok(())
    }

    /// Takes the frames that came until `waiting` is full.
    fn receive(&mut self, waiting: &mut VecDeque<Vec<u8>>) -> io::Result<()> {
        let mut data = [0; 4096];
        loop {
            while let Some((length, rest)) = self.received.split_first_chunk() {
                let length = usize::from(u16::from_be_bytes(*length));
                if !(HEADER..=MAX_FRAME_BYTES).contains(&length) {
                    return Err(ErrorKind::InvalidData.into());
                }
                if waiting.len() >= MAX_WAITING {
                    return Ok(());
                }
                let Some(frame) = rest.get(..length) else {
                    break;
                };
                if let Some(parsed) = Ethernet::parse(frame)
                    // Only we are the server of our guest.
                    && parsed.from != gateway::GATEWAY_MAC
                    // A group sends nothing.
                    && parsed.from[0] & 1 == 0
                {
                    self.card = Some(parsed.from);
                    waiting.push_back(frame.to_vec());
                }
                self.received.drain(..2 + length);
            }
            match self.stream.read(&mut data) {
                Ok(0) => return Err(ErrorKind::UnexpectedEof.into()),
                Ok(count) => self.received.extend(&data[..count]),
                Err(error) if error.kind() == ErrorKind::WouldBlock => return Ok(()),
                Err(error) if error.kind() == ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
    }
}

impl Between {
    /// A network where nobody else is. The guest is 10.0.3.`number`.
    pub fn alone(number: u8) -> Self {
        Self {
            side: Side {
                gateway: [10, 0, 3, 254],
                guest: [10, 0, 3, number],
                is_router: false,
                name_servers: vec![],
            },
            door: None,
            others: Vec::new(),
            waiting: VecDeque::new(),
            next: None,
            moved: Duration::ZERO,
        }
    }

    /// Joins the network that meets in `folder`, or begins it. Waits only for
    /// others who join at the same moment.
    pub fn join(folder: &Path, number: u8) -> io::Result<Self> {
        create_folder(folder)?;
        // One after the other, so that each pair gets exactly one connection
        let meeting = create(&folder.join("meeting.lock"), false)?;
        match meeting.lock() {
            Err(error) if error.kind() != ErrorKind::Unsupported => return Err(error),
            _ => {}
        }
        let mut network = Self::alone(number);
        for item in fs::read_dir(folder)? {
            let name = item?.file_name();
            let port = name.to_str().and_then(|name| name.strip_suffix(".alive"));
            let Some(port) = port.and_then(|port| port.parse().ok()) else {
                continue;
            };
            // Who does not answer is not there any more, or just leaves.
            if let Some(other) = visit(folder, port) {
                network.others.push(other);
            }
        }
        if network.others.len() >= MAX_MEMBERS {
            return Err(io::Error::other(format!(
                "it already has {MAX_MEMBERS} machines"
            )));
        }
        let mut secret = Secret::default();
        getrandom::fill(&mut secret).map_err(|error| io::Error::other(error.to_string()))?;
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        listener.set_nonblocking(true)?;
        let port = listener.local_addr()?.port();
        network.door = Some(Door {
            listener,
            secret,
            strangers: Vec::new(),
            _files: Files::new(folder, port, &secret)?,
        });
        network.next = Some(Duration::ZERO);
        Ok(network)
    }

    fn work(&mut self, now: Duration) {
        let before = self.waiting.len();
        if let Some(door) = &mut self.door {
            door.receive(&mut self.others);
        }
        self.others.retain_mut(|other| {
            let result = other.flush();
            result
                .and_then(|()| other.receive(&mut self.waiting))
                .is_ok()
        });
        if self.waiting.len() > before {
            self.moved = now;
        }
        self.next = Some(nat::next_look(now, self.moved));
    }
}

/// Connects to the member that listens at `port`.
fn visit(folder: &Path, port: u16) -> Option<Other> {
    let alive = File::open(alive_file(folder, port)).ok()?;
    if alive.try_lock_shared().is_ok() {
        // Its process ended without removing them.
        drop(alive);
        _ = fs::remove_file(secret_file(folder, port));
        _ = fs::remove_file(alive_file(folder, port));
        return None;
    }
    let secret: Secret = fs::read(secret_file(folder, port)).ok()?.try_into().ok()?;
    let address = SocketAddrV4::new(Ipv4Addr::LOCALHOST, port).into();
    let mut stream = TcpStream::connect_timeout(&address, TIME_TO_CONNECT).ok()?;
    stream.write_all(&secret).ok()?;
    Other::new(stream).ok()
}

impl Door {
    /// Lets in who knows the secret.
    fn receive(&mut self, others: &mut Vec<Other>) {
        while self.strangers.len() < MAX_STRANGERS
            && let Ok((stream, _)) = self.listener.accept()
        {
            if stream.set_nonblocking(true).is_ok() {
                self.strangers.push(Stranger {
                    stream,
                    said: Vec::new(),
                    since: Instant::now(),
                });
            }
        }
        for mut stranger in std::mem::take(&mut self.strangers) {
            let mut data = Secret::default();
            let missing = data.len() - stranger.said.len();
            match stranger.stream.read(&mut data[..missing]) {
                Ok(0) => continue,
                Ok(count) => stranger.said.extend(&data[..count]),
                Err(error) if is_harmless(&error) => {}
                Err(_) => continue,
            }
            if stranger.said.len() < data.len() {
                if stranger.since.elapsed() < TIME_FOR_SECRET {
                    self.strangers.push(stranger);
                }
            } else if is_equal(&stranger.said, &self.secret)
                && others.len() + 1 < MAX_MEMBERS
                && let Ok(other) = Other::new(stranger.stream)
            {
                others.push(other);
            }
        }
    }
}

fn is_harmless(error: &io::Error) -> bool {
    matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::Interrupted)
}

/// Takes as long wherever the difference is, so that nobody learns the secret
/// byte by byte.
fn is_equal(one: &[u8], two: &Secret) -> bool {
    let differences = one.iter().zip(two).fold(0, |all, (a, b)| all | (a ^ b));
    one.len() == two.len() && black_box(differences) == 0
}

impl Network for Between {
    fn send(&mut self, frame: &[u8], now: Duration) {
        if frame.len() > MAX_FRAME_BYTES {
            return;
        }
        let Some(parsed) = Ethernet::parse(frame) else {
            return;
        };
        if let Some(Reply::Frame(answer)) = gateway::answer(frame, &self.side) {
            if self.waiting.len() < MAX_WAITING {
                self.waiting.push_back(answer);
            }
            return;
        }
        // Each guest has a server of its own.
        if parsed.to == gateway::GATEWAY_MAC || gateway::is_for_dhcp_server(&parsed) {
            return;
        }
        let is_known = |other: &Other| other.card == Some(parsed.to);
        let for_all = !self.others.iter().any(is_known);
        self.others.retain_mut(|other| {
            if for_all || is_known(other) {
                other.send(frame);
            }
            other.flush().is_ok()
        });
        if self.door.is_some() {
            self.next = Some(self.next.unwrap_or(now).min(nat::next_look(now, now)));
            self.moved = now;
        }
    }

    fn receive(&mut self, now: Duration) -> Option<Vec<u8>> {
        if self.waiting.is_empty() && self.next.is_some_and(|next| next <= now) {
            self.work(now);
        }
        self.waiting.pop_front()
    }

    fn next_event(&self) -> Option<Duration> {
        if self.waiting.is_empty() {
            self.next
        } else {
            Some(Duration::ZERO)
        }
    }
}

/// A machine leaves the network when its process ends and joins again when it
/// continues, so only frames are saved.
impl State for Between {
    fn save(&self, to: &mut Writer) {
        save_frames(self.waiting.iter(), to);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.waiting = restore_frames(from)?;
        self.next = self.door.is_some().then_some(Duration::ZERO);
        self.moved = Duration::ZERO;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
