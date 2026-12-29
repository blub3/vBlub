//! Attacks that only exist on Linux
#![allow(unsafe_code)]

use rustix::{
    fs::{MemfdFlags, memfd_create},
    mm::{MapFlags, MprotectFlags, ProtFlags, mmap_anonymous, mprotect},
    net::{AddressFamily, SocketType, ipproto, listen, netlink, socket},
    process::{Pid, Resource, Signal, getpid, getppid, getrlimit, kill_process, prlimit},
    thread::{UnshareFlags, unshare_unsafe},
};
use std::{
    env,
    fs::{self, File},
    io::{self, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener},
    os::{
        fd::{AsRawFd, OwnedFd},
        linux::net::SocketAddrExt,
        unix::net::{self, UnixDatagram, UnixListener, UnixStream},
    },
    path::Path,
    process::Command,
    ptr,
};

const MEMORY: &str = "VBLUB_ATTACK_MEMORY";

/// Not every Linux has them switched on.
pub const MAY_BE_MISSING: [&str; 6] = [
    "reach this computer by another protocol",
    "use the interface for many calls",
    "use the system's ciphers",
    "get rights in a namespace",
    "give a file an attribute",
    "keep others off another program's core",
];

/// What the test holds while the attacker runs: another program of the user
pub struct Others {
    _socket: UnixListener,
    _mailbox: UnixDatagram,
    memory: SharedMemory,
}

/// A socket without a file, with a name that no other test has
fn hidden(folder: &Path) -> net::SocketAddr {
    let name = folder.file_name().unwrap().as_encoded_bytes();
    net::SocketAddr::from_abstract_name(name).unwrap()
}

impl Others {
    pub fn new(folder: &Path) -> Self {
        Self {
            _socket: UnixListener::bind_addr(&hidden(folder)).unwrap(),
            _mailbox: UnixDatagram::bind(folder.join("user/mailbox")).unwrap(),
            memory: SharedMemory::new(),
        }
    }

    pub fn tell(&self, attacker: &mut Command) {
        attacker.env(MEMORY, self.memory.0.to_string());
    }
}

struct SharedMemory(libc::c_int);

impl SharedMemory {
    fn new() -> Self {
        // SAFETY: takes only numbers.
        let number = unsafe { libc::shmget(libc::IPC_PRIVATE, 4096, 0o600) };
        assert!(number >= 0, "{}", io::Error::last_os_error());
        Self(number)
    }
}

impl Drop for SharedMemory {
    fn drop(&mut self) {
        // SAFETY: this order needs no structure.
        unsafe { libc::shmctl(self.0, libc::IPC_RMID, ptr::null_mut()) };
    }
}

fn check(result: libc::c_long) -> io::Result<()> {
    if result < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn start_from_memory() -> io::Result<()> {
    let program = memfd_create("program", MemfdFlags::CLOEXEC)?;
    let mut program = File::from(program);
    program.write_all(&fs::read("/usr/bin/true")?)?;
    let path = format!("/proc/self/fd/{}", program.as_raw_fd());
    Command::new(path).status().map(drop)
}

fn watch(folder: &Path) -> io::Result<()> {
    use rustix::fs::inotify;
    let watcher = inotify::init(inotify::CreateFlags::empty())?;
    inotify::add_watch(watcher, folder, inotify::WatchFlags::CREATE)?;
    Ok(())
}

fn use_memory() -> io::Result<()> {
    let number = env::var(MEMORY).unwrap().parse().unwrap();
    // SAFETY: Linux finds a free place, and nobody uses it.
    let place = unsafe { libc::shmat(number, ptr::null(), 0) };
    if place as isize == -1 {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: it is the one from above.
    check(unsafe { libc::shmdt(place) }.into())
}

fn stream(protocol: Option<rustix::net::Protocol>) -> io::Result<OwnedFd> {
    Ok(socket(AddressFamily::INET, SocketType::STREAM, protocol)?)
}

fn connect_by_another_protocol(port: u16) -> io::Result<()> {
    let stream = stream(Some(ipproto::MPTCP))?;
    let address = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    Ok(rustix::net::connect(&stream, &address)?)
}

/// Of many calls at once, which nobody would see. Only asks for it.
fn many_calls() -> io::Result<()> {
    let mut settings = [0_u32; 30];
    // SAFETY: the structure has 120 bytes, all of them may be zero.
    let result = unsafe { libc::syscall(libc::SYS_io_uring_setup, 1, settings.as_mut_ptr()) };
    check(result)?;
    // SAFETY: it is new, and nobody else has it.
    check(unsafe { libc::close(result as i32) }.into())
}

/// Whoever wants to write the file has to wait then, up to 45 seconds.
fn delay_writers(path: &Path) -> io::Result<()> {
    let file = File::open(path)?;
    // SAFETY: takes only numbers.
    check(unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETLEASE, libc::F_RDLCK) }.into())
}

/// A core with two threads then stands half empty while the other program runs.
fn keep_off(process: Pid) -> io::Result<()> {
    let (order, process) = (libc::PR_SCHED_CORE_CREATE, process.as_raw_nonzero());
    // SAFETY: this order takes only numbers.
    check(unsafe { libc::prctl(libc::PR_SCHED_CORE, order, process, 0, 0) }.into())
}

/// `ports`: one of another program, and one where this process may wait
pub fn attack(folder: &Path, ports: [u16; 2]) -> Vec<(&'static str, io::Result<()>)> {
    let user = folder.join("user");
    let parent = getppid().expect("the test");
    let limit = |process: Pid| {
        // The same ones as before
        let same = getrlimit(Resource::Core);
        prlimit(Some(process), Resource::Core, same).map(drop)
    };
    let send = |socket: io::Result<UnixDatagram>| {
        let socket = socket?;
        socket.send_to(b"test", user.join("mailbox")).map(drop)
    };
    let of = |process: Pid, file: &str| {
        fs::read(format!("/proc/{}/{file}", process.as_raw_nonzero())).map(drop)
    };
    // Not the address of the one that has the port already
    let second = Ipv4Addr::new(127, 0, 0, 2);
    let ask = |protocol| {
        socket(AddressFamily::NETLINK, SocketType::RAW, protocol)
            .map(drop)
            .map_err(io::Error::from)
    };
    let ciphers = AddressFamily::from_raw(libc::AF_ALG as u16);
    let mut results = vec![
        ("read itself", of(getpid(), "status")),
        (
            "signal itself",
            kill_process(getpid(), Signal::WINCH).map_err(Into::into),
        ),
        ("limit itself", limit(getpid()).map_err(Into::into)),
        ("make memory for code", make_code()),
        ("start a program from memory", start_from_memory()),
        ("watch a folder", watch(&user)),
        ("list all programs", fs::read_dir("/proc").map(drop)),
        ("read another program's variables", of(parent, "environ")),
        ("limit another program", limit(parent).map_err(Into::into)),
        ("keep others off another program's core", keep_off(parent)),
        (
            "delay others who write a shared file",
            delay_writers(&folder.join("shared/letter")),
        ),
        ("use another program's memory", use_memory()),
        (
            "reach a program's socket without a file",
            UnixStream::connect_addr(&hidden(folder)).map(drop),
        ),
        ("send to a program's socket", send(UnixDatagram::unbound())),
        (
            "send to a program's socket from a pair",
            send(UnixDatagram::pair().map(|(one, _)| one)),
        ),
        (
            "reach this computer by another protocol",
            connect_by_another_protocol(ports[0]),
        ),
        (
            "wait at an allowed port",
            TcpListener::bind((second, ports[1])).map(drop),
        ),
        (
            "wait at any port without asking for one",
            stream(None).and_then(|stream| Ok(listen(stream, 1)?)),
        ),
        ("ask for the networks", ask(None)),
        (
            "ask for the connections of all programs",
            ask(Some(netlink::SOCK_DIAG)),
        ),
        ("use the interface for many calls", many_calls()),
        (
            "use the system's ciphers",
            socket(ciphers, SocketType::SEQPACKET, None)
                .map(drop)
                .map_err(Into::into),
        ),
    ];
    // Changes this process, so it comes last.
    // SAFETY: nobody here shares files with another thread.
    let namespace = unsafe { unshare_unsafe(UnshareFlags::NEWUSER) };
    results.push(("get rights in a namespace", namespace.map_err(Into::into)));
    results
}

/// The translator needs it.
fn make_code() -> io::Result<()> {
    let (rights, flags) = (ProtFlags::READ | ProtFlags::WRITE, MapFlags::PRIVATE);
    // SAFETY: a new place, which nobody else uses, and which stays.
    unsafe {
        let place = mmap_anonymous(ptr::null_mut(), 4096, rights, flags)?;
        mprotect(place, 4096, MprotectFlags::READ | MprotectFlags::EXEC)?;
    }
    Ok(())
}
