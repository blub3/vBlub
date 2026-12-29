//! Connections between programs of the same user on this computer.
//!
//! Whoever runs machines waits for others at a [`Listener`]; they find it with
//! [`connect`]. Both name the same folder, and its rights decide who can take
//! part: only the user, besides administrators. Nobody has to prove anything in
//! a message. For every listener there are two files:
//!
//! ```text
//! 7c01a9f2.sock     where it can be reached
//! 7c01a9f2.alive    locked for as long as its program lives
//! ```
//!
//! These are Unix sockets, also on Windows. Nothing outside of this module knows
//! that, so another system can get something else.
//!
//! # What the checks cannot do
//!
//! The system finds a socket by its path, so somebody could exchange the folder
//! after it was checked. That takes the right to write into the folder around
//! it, which is refused if everybody has it. A member of a group that may write
//! there is left, and whoever may exchange the folders further up. The second
//! check, after the socket is there, finds what was exchanged and not put back.
//! Even in the moment between both, others cannot connect to our socket, because
//! it only lets its owner write; and on Linux, both ends ask the system who the
//! other one is. On Windows, only the rights that the folder inherits count.

use crate::{closing::Closable, files};
use socket2::{Domain, SockAddr, Socket, Type};
use std::{
    fs::{self, File, TryLockError},
    hash::{BuildHasher, RandomState},
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

/// Held while listeners come, and while those that crashed are removed
const LOCK: &str = "lock";
const SOCKET: &str = "sock";
const ALIVE: &str = "alive";
/// Those who may wait until [`Listener::accept`] takes them
const MAX_CALLING: i32 = 16;
/// Nothing on the way can take time.
const TIME_TO_CONNECT: Duration = Duration::from_secs(2);

/// What tells one folder from another in the same place
#[cfg(unix)]
type Identity = (u64, u64);
/// When it was created. The number of the folder is only in the unstable library.
#[cfg(windows)]
type Identity = u64;

/// Whether this is the number of the user of this program
#[cfg(unix)]
pub fn is_own(user: u32) -> bool {
    user == rustix::process::geteuid().as_raw()
}

/// Whether only the user can open the folder. Looks at the folder itself, and not
/// at what a link in its place leads to.
fn check(folder: &Path) -> Result<Identity, String> {
    let name = folder.display();
    let cannot = |error: io::Error| format!("cannot look at {name}: {error}");
    let metadata = fs::symlink_metadata(folder).map_err(cannot)?;
    // On Windows, this includes junctions.
    if metadata.is_symlink() {
        return Err(format!("{name} is a link to somewhere else"));
    }
    if !metadata.is_dir() {
        return Err(format!("{name} is not a folder"));
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if !is_own(metadata.uid()) {
            return Err(format!("{name} belongs to another user"));
        }
        if metadata.mode() & 0o077 != 0 {
            return Err(format!("other users have rights for {name}"));
        }
        // The user may have a link there. Where it leads counts.
        let around = folder.parent().ok_or("a folder in no other one")?;
        let mode = fs::metadata(around).map_err(cannot)?.mode();
        // In a folder like /tmp, everybody can write, but only exchange their own.
        if mode & 0o002 != 0 && mode & 0o1000 == 0 {
            return Err(format!("every user can exchange {name}"));
        }
        Ok((metadata.dev(), metadata.ino()))
    }
    #[cfg(windows)]
    Ok(std::os::windows::fs::MetadataExt::creation_time(&metadata))
}

/// Whether it is still the folder that was checked
fn check_again(folder: &Path, known: Identity) -> Result<(), String> {
    if check(folder)? == known {
        Ok(())
    } else {
        Err(format!("somebody exchanged {}", folder.display()))
    }
}

fn create_folder(folder: &Path) -> io::Result<()> {
    if let Some(around) = folder.parent() {
        fs::create_dir_all(around)?;
    }
    #[cfg_attr(not(unix), expect(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(folder) {
        // `check` says whether it is a good one.
        Err(error) if error.kind() == ErrorKind::AlreadyExists => Ok(()),
        result => result,
    }
}

/// Waits for the others who want to change something in the folder.
fn reserve(folder: &Path) -> io::Result<File> {
    let file = files::create(&folder.join(LOCK))?;
    match file.lock() {
        Err(error) if error.kind() != ErrorKind::Unsupported => Err(error),
        _ => Ok(file),
    }
}

/// The files in the folder with this ending
fn find(folder: &Path, ending: &str) -> io::Result<Vec<PathBuf>> {
    let mut found = vec![];
    for entry in fs::read_dir(folder)? {
        let path = entry?.path();
        if path.extension().is_some_and(|own| own == ending) {
            found.push(path);
        }
    }
    found.sort_unstable();
    Ok(found)
}

/// Removes what programs left that crashed. To be called with the lock
fn clean(folder: &Path) -> io::Result<()> {
    for alive in find(folder, ALIVE)? {
        let Ok(file) = File::options().write(true).open(&alive) else {
            continue;
        };
        // Without locks in this file system, nobody can tell.
        if file.try_lock().is_ok() {
            // First, because Windows does not remove files that are open.
            drop(file);
            _ = fs::remove_file(alive.with_extension(SOCKET));
            _ = fs::remove_file(alive);
        }
    }
    Ok(())
}

fn new_socket() -> io::Result<Socket> {
    // The processes of machines do not inherit it.
    Socket::new(Domain::UNIX, Type::STREAM, None)
}

fn address(path: &Path) -> Result<SockAddr, String> {
    SockAddr::unix(path).map_err(|_| {
        let path = path.display();
        format!("the path {path} is too long for connections between programs")
    })
}

/// The two files of a listener. They go away with it.
struct Files {
    alive: Option<File>,
    socket: PathBuf,
}

impl Files {
    fn new(folder: &Path) -> io::Result<Self> {
        loop {
            let number = RandomState::new().hash_one(0) as u32;
            let socket = folder.join(format!("{number:08x}.{SOCKET}"));
            let mut options = File::options();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let alive = match options.open(socket.with_extension(ALIVE)) {
                Err(error) if error.kind() == ErrorKind::AlreadyExists => continue,
                file => file?,
            };
            let files = Self {
                alive: Some(alive),
                socket,
            };
            let lock = files.alive.as_ref().map(File::try_lock);
            return match lock {
                Some(Err(TryLockError::Error(error))) if error.kind() != ErrorKind::Unsupported => {
                    Err(error)
                }
                _ => Ok(files),
            };
        }
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        // The next one who comes removes what stays.
        _ = fs::remove_file(&self.socket);
        self.alive = None;
        _ = fs::remove_file(self.socket.with_extension(ALIVE));
    }
}

/// Whether the other end is a program of the user, or of the system itself.
/// Elsewhere, the rights of the folder have to do.
fn is_friend(socket: &Socket) -> bool {
    #[cfg(target_os = "linux")]
    return rustix::net::sockopt::socket_peercred(socket)
        .is_ok_and(|other| other.uid.is_root() || is_own(other.uid.as_raw()));
    #[cfg(not(target_os = "linux"))]
    {
        _ = socket;
        true
    }
}

/// Where other programs of the user come in
pub struct Listener {
    socket: Socket,
    is_closed: Arc<AtomicBool>,
    files: Files,
}

/// Ends the wait of a [`Listener`] on another thread.
#[derive(Clone)]
pub struct Closer {
    is_closed: Arc<AtomicBool>,
    socket: PathBuf,
}

impl Listener {
    /// Waits for others in this folder from now on. Creates it if necessary, but
    /// refuses one that others can open.
    pub fn open(folder: &Path) -> Result<Self, String> {
        Self::open_with(folder, || ())
    }

    /// Does something before the last check, for tests.
    fn open_with(folder: &Path, meanwhile: impl FnOnce()) -> Result<Self, String> {
        let cannot = |error: io::Error| format!("cannot use {}: {error}", folder.display());
        // Before anything is created. All names have the same length.
        address(&folder.join(format!("00000000.{SOCKET}")))?;
        create_folder(folder).map_err(cannot)?;
        let known = check(folder)?;
        let _lock = reserve(folder).map_err(cannot)?;
        // Nothing gets removed in a folder that somebody else chose.
        check_again(folder, known)?;
        meanwhile();
        clean(folder).map_err(cannot)?;
        let files = Files::new(folder).map_err(cannot)?;
        let socket = new_socket().map_err(cannot)?;
        socket.bind(&address(&files.socket)?).map_err(cannot)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Nobody can connect before `listen`.
            let own = fs::Permissions::from_mode(0o600);
            fs::set_permissions(&files.socket, own).map_err(cannot)?;
        }
        check_again(folder, known)?;
        socket.listen(MAX_CALLING).map_err(cannot)?;
        Ok(Self {
            socket,
            is_closed: Arc::default(),
            files,
        })
    }

    pub fn closer(&self) -> Closer {
        Closer {
            is_closed: self.is_closed.clone(),
            socket: self.files.socket.clone(),
        }
    }

    /// Waits for the next one. None once a [`Closer`] was used. After an error,
    /// for example because too many files are open, others can still come.
    pub fn accept(&self) -> io::Result<Option<Connection>> {
        loop {
            let result = self.socket.accept();
            if self.is_closed.load(Ordering::SeqCst) {
                return Ok(None);
            }
            match result {
                Ok((socket, _)) if is_friend(&socket) => return Ok(Some(Connection::new(socket))),
                Ok(_) => {}
                Err(error) => match error.kind() {
                    // Somebody was gone again before it was their turn.
                    ErrorKind::Interrupted | ErrorKind::ConnectionAborted => {}
                    _ => return Err(error),
                },
            }
        }
    }
}

impl Closer {
    /// The wait goes on if somebody deleted the file of the socket, so nobody
    /// should depend on its end.
    pub fn close(&self) {
        self.is_closed.store(true, Ordering::SeqCst);
        // Somebody has to come for the wait to end. If others wait already, it
        // ends with them.
        _ = connect_to(&self.socket);
    }
}

fn connect_to(path: &Path) -> io::Result<Connection> {
    let address = SockAddr::unix(path)?;
    let socket = new_socket()?;
    socket.connect_timeout(&address, TIME_TO_CONNECT)?;
    // Linux does not say with the first call that too many others wait. macOS fails
    // here if the other side has answered and left already.
    #[cfg(target_os = "linux")]
    socket.peer_addr()?;
    if !is_friend(&socket) {
        let text = "it belongs to another user";
        return Err(io::Error::new(ErrorKind::PermissionDenied, text));
    }
    Ok(Connection::new(socket))
}

/// Somebody who was found, or why there is no connection with them
pub struct Found {
    /// The same one for as long as they live
    pub name: String,
    pub connection: Result<Connection, String>,
}

/// Connects with all who wait in this folder. Nobody does if it does not exist.
pub fn connect(folder: &Path) -> Result<Vec<Found>, String> {
    let is_missing = |error: io::Error| error.kind() == ErrorKind::NotFound;
    if fs::symlink_metadata(folder).is_err_and(is_missing) {
        return Ok(vec![]);
    }
    let known = check(folder)?;
    let sockets = find(folder, SOCKET);
    let sockets = sockets.map_err(|error| format!("cannot read {}: {error}", folder.display()))?;
    let mut all = vec![];
    for path in sockets {
        let connection = match connect_to(&path) {
            // It crashed, or has just ended.
            Err(error)
                if matches!(
                    error.kind(),
                    ErrorKind::ConnectionRefused | ErrorKind::NotFound
                ) =>
            {
                continue;
            }
            result => {
                result.map_err(|error| format!("cannot connect with {}: {error}", path.display()))
            }
        };
        let name = path.file_stem().unwrap_or_default();
        all.push(Found {
            name: name.to_string_lossy().into(),
            connection,
        });
    }
    // Before anybody says something to them
    check_again(folder, known)?;
    Ok(all)
}

/// What a [`Connection`] reads and writes with
#[cfg(not(windows))]
type Stream = Socket;
#[cfg(windows)]
type Stream = awake::Awake;

/// Bytes in both directions, in their order. Reading returns 0 once the other end
/// is gone. Nothing keeps the other side from sending nonsense.
///
/// A clone is the same connection, so that one thread can read while another writes. It
/// ends with the last one. All of them share one handle of the system: Windows can give
/// a second one to every program that starts meanwhile, and the other end would only
/// hear of the end when that program is gone, too.
#[derive(Clone, Debug)]
pub struct Connection(Arc<Closable<Stream>>);

impl Connection {
    fn new(socket: Socket) -> Self {
        #[cfg(windows)]
        let socket = awake::Awake::new(socket);
        Self(Arc::new(Closable::new(socket)))
    }

    /// How long one read may wait. None is forever.
    pub fn set_read_timeout(&self, time: Option<Duration>) -> io::Result<()> {
        self.0.set_read_timeout(time)
    }

    /// The same for one write, if the other end does not read
    pub fn set_write_timeout(&self, time: Option<Duration>) -> io::Result<()> {
        self.0.set_write_timeout(time)
    }

    /// Tells the other end that nothing more comes. Here, it can still be read.
    ///
    /// Whoever sends something last should do this, and read until the other end is gone,
    /// too, before the connection is closed. If something was not read when it closes,
    /// Windows throws away what the other end has not read yet.
    pub fn finish(&self) {
        self.0.finish();
    }

    /// Ends it for both sides and for all clones, also for those that wait.
    pub fn close(&self) {
        self.0.close();
    }
}

impl Read for Connection {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        (&*self.0).read(to)
    }
}

impl Write for Connection {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        (&*self.0).write(from)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(windows)]
mod awake;
#[cfg(test)]
mod tests;
