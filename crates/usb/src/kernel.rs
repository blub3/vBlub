//! Every `unsafe` of this crate: the kernel's orders for an open USB device, and the
//! way from root to the ordinary user. Numbers and forms are from the kernel's public
//! header `linux/usbdevice_fs.h`.
#![allow(unsafe_code)]

use libc::{c_int, c_uint, c_void};
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    mem::size_of,
    os::fd::{AsRawFd, OwnedFd},
    ptr,
};

const NONE: u32 = 0;
const WRITE: u32 = 1;
const READ: u32 = 2;

/// As the macros of the header put it together
const fn order(way: u32, number: u32, size: usize) -> u32 {
    way << 30 | (size as u32) << 16 | (b'U' as u32) << 8 | number
}

const SET_INTERFACE: u32 = order(READ, 4, size_of::<[c_uint; 2]>());
const SUBMIT: u32 = order(READ, 10, size_of::<Transfer>());
const DISCARD: u32 = order(NONE, 11, 0);
const REAP_NOW: u32 = order(WRITE, 13, size_of::<*mut c_void>());
const CLAIM: u32 = order(READ, 15, size_of::<c_uint>());
const RELEASE: u32 = order(READ, 16, size_of::<c_uint>());
const FOR_INTERFACE: u32 = order(READ | WRITE, 18, size_of::<ForInterface>());
const RESET: u32 = order(NONE, 20, 0);
const CLEAR_HALT: u32 = order(READ, 21, size_of::<c_uint>());
const CONNECT: u32 = order(NONE, 23, 0);
const DISCONNECT_CLAIM: u32 = order(READ, 27, size_of::<DisconnectClaim>());

#[repr(C)]
struct ForInterface {
    interface: c_int,
    order: c_int,
    data: *mut c_void,
}

/// Do it only if this driver has the interface.
const IF_DRIVER: c_uint = 1;

#[repr(C)]
struct DisconnectClaim {
    interface: c_uint,
    flags: c_uint,
    driver: [u8; 256],
}

/// `struct usbdevfs_urb` without the list at its end, which only sound and video need
#[repr(C)]
struct Transfer {
    kind: u8,
    line: u8,
    status: c_int,
    flags: c_uint,
    buffer: *mut c_void,
    length: c_int,
    done: c_int,
    start: c_int,
    packets: c_int,
    errors: c_int,
    signal: c_uint,
    context: *mut c_void,
}

/// # Safety
/// `data` is what this order needs, and stays valid as long as the kernel uses it.
unsafe fn give(file: &OwnedFd, order: u32, data: *mut c_void) -> io::Result<c_int> {
    // SAFETY: The file is open, and the caller vouches for the rest.
    match unsafe { libc::ioctl(file.as_raw_fd(), order as _, data) } {
        -1 => Err(io::Error::last_os_error()),
        answer => Ok(answer),
    }
}

/// Takes the driver off and claims the interface, both or nothing.
pub fn take(file: &OwnedFd, interface: u8, driver: &str) -> io::Result<()> {
    let mut data = DisconnectClaim {
        interface: interface.into(),
        flags: IF_DRIVER,
        driver: [0; 256],
    };
    // With at least one zero at the end
    let name = data.driver[..255].get_mut(..driver.len());
    name.ok_or(io::ErrorKind::InvalidInput)?
        .copy_from_slice(driver.as_bytes());
    // SAFETY: `data` has the form that the header wants, and outlives the call.
    unsafe { give(file, DISCONNECT_CLAIM, (&raw mut data).cast()) }.map(drop)
}

/// Claims an interface that nothing uses. It takes nothing off: if a driver has it, this
/// fails.
pub fn claim(file: &OwnedFd, interface: u8) -> io::Result<()> {
    let mut number = c_uint::from(interface);
    // SAFETY: The order reads one number, which outlives the call.
    unsafe { give(file, CLAIM, (&raw mut number).cast()) }.map(drop)
}

pub fn release(file: &OwnedFd, interface: u8) -> io::Result<()> {
    let mut number = c_uint::from(interface);
    // SAFETY: The order reads one number, which outlives the call.
    unsafe { give(file, RELEASE, (&raw mut number).cast()) }.map(drop)
}

/// Asks the kernel to look for a driver again.
pub fn connect(file: &OwnedFd, interface: u8) -> io::Result<()> {
    let mut data = ForInterface {
        interface: interface.into(),
        order: CONNECT as c_int,
        data: ptr::null_mut(),
    };
    // SAFETY: `data` outlives the call, and CONNECT has no data of its own.
    unsafe { give(file, FOR_INTERFACE, (&raw mut data).cast()) }.map(drop)
}

/// The device begins anew, as after plugging it in, but keeps its place and its power. If it
/// says something else about itself then, the kernel lets it go and finds it as a new one.
pub fn reset(file: &OwnedFd) -> io::Result<()> {
    // SAFETY: The order has no data.
    unsafe { give(file, RESET, ptr::null_mut()) }.map(drop)
}

pub fn choose_setting(file: &OwnedFd, interface: u8, setting: u8) -> io::Result<()> {
    let mut data = [c_uint::from(interface), c_uint::from(setting)];
    // SAFETY: The order reads these two numbers, which outlive the call.
    unsafe { give(file, SET_INTERFACE, data.as_mut_ptr().cast()) }.map(drop)
}

pub fn clear(file: &OwnedFd, line: u8) -> io::Result<()> {
    let mut number = c_uint::from(line);
    // SAFETY: The order reads one number, which outlives the call.
    unsafe { give(file, CLEAR_HALT, (&raw mut number).cast()) }.map(drop)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransferKind {
    Interrupt = 1,
    Request = 2,
    Bulk = 3,
}

/// A transfer that is over
#[derive(Debug)]
pub struct Ended {
    pub number: u32,
    pub kind: TransferKind,
    /// 0, or a negative number of an error
    pub status: i32,
    /// So many bytes went over, for a request without its first 8.
    pub done: usize,
    pub bytes: Vec<u8>,
}

/// A transfer on its way. The kernel has its address, so it does not move.
struct Flight {
    transfer: Transfer,
    bytes: Vec<u8>,
    kind: TransferKind,
}

/// How an order gets to the kernel. Tests put something else there.
type Give = unsafe fn(&OwnedFd, u32, *mut c_void) -> io::Result<c_int>;

/// The transfers of one device that are under way.
///
/// Only one process may send transfers with a file, although several can have a copy of
/// it: one that has ended is written into the memory of the process that asks, at the
/// address that the process that sent it gave. The helper has a copy, but no code that
/// sends or asks.
///
/// From the sending until the kernel hands it back, a transfer is not touched here. One
/// that the kernel never hands back is given up for good, also when this is dropped:
/// better some lost bytes than bytes written somewhere else.
pub struct Transfers {
    file: OwnedFd,
    under_way: BTreeMap<u32, *mut Flight>,
    give: Give,
}

impl Transfers {
    pub fn new(file: OwnedFd) -> Self {
        Self {
            file,
            under_way: BTreeMap::new(),
            give,
        }
    }

    pub fn file(&self) -> &OwnedFd {
        &self.file
    }

    /// Sends the bytes or fills them, whatever the line is for. `number` is only for
    /// this side; no two under way may have the same.
    pub fn send(
        &mut self,
        number: u32,
        line: u8,
        kind: TransferKind,
        bytes: Vec<u8>,
    ) -> io::Result<()> {
        let length = c_int::try_from(bytes.len()).map_err(|_| io::ErrorKind::InvalidInput)?;
        if self.under_way.contains_key(&number) {
            return Err(io::ErrorKind::AlreadyExists.into());
        }
        let transfer = Transfer {
            kind: kind as u8,
            line,
            status: 0,
            flags: 0,
            buffer: ptr::null_mut(),
            length,
            done: 0,
            start: 0,
            packets: 0,
            errors: 0,
            signal: 0,
            context: ptr::null_mut(),
        };
        let mut flight = Box::new(Flight {
            transfer,
            bytes,
            kind,
        });
        flight.transfer.buffer = flight.bytes.as_mut_ptr().cast();
        let flight = Box::into_raw(flight);
        // SAFETY: `flight` is valid. It has the form that the header wants, `length` is
        // the size of its bytes, and both stay until the kernel hands it back.
        let is_sent =
            unsafe { (self.give)(&self.file, SUBMIT, (&raw mut (*flight).transfer).cast()) };
        if let Err(error) = is_sent {
            // SAFETY: The kernel refused it, so it has no use for it, and nobody else
            // knows it.
            drop(unsafe { Box::from_raw(flight) });
            return Err(error);
        }
        self.under_way.insert(number, flight);
        Ok(())
    }

    /// Takes one back. The kernel hands it back like any other.
    pub fn discard(&mut self, number: u32) {
        if let Some(&flight) = self.under_way.get(&number) {
            // SAFETY: It is still in its place. If it has just ended, this fails, and
            // that does not matter.
            _ = unsafe { (self.give)(&self.file, DISCARD, (&raw mut (*flight).transfer).cast()) };
        }
    }

    /// The next one that has ended. `WouldBlock`: none has.
    pub fn reap(&mut self) -> io::Result<Ended> {
        let mut reaped: *mut c_void = ptr::null_mut();
        // SAFETY: The order writes one address there. It also writes into the transfer
        // that has ended, and all of this process are still in their place.
        unsafe { (self.give)(&self.file, REAP_NOW, (&raw mut reaped).cast()) }?;
        let is_it = |flight: *mut Flight| {
            // SAFETY: Only the address is taken, and every flight here is valid.
            let transfer = unsafe { &raw mut (*flight).transfer };
            transfer.cast() == reaped
        };
        let mut under_way = self.under_way.iter();
        let number = under_way.find_map(|(number, flight)| is_it(*flight).then_some(*number));
        let number = number.ok_or_else(|| io::Error::other("a transfer that nobody sent"))?;
        let flight = self
            .under_way
            .remove(&number)
            .ok_or(io::ErrorKind::NotFound)?;
        // SAFETY: The kernel handed it back, so it does not use it any more, and it was
        // in the list only once.
        let flight = *unsafe { Box::from_raw(flight) };
        Ok(Ended {
            number,
            kind: flight.kind,
            status: flight.transfer.status,
            done: usize::try_from(flight.transfer.done).unwrap_or(0),
            bytes: flight.bytes,
        })
    }
}

/// Gets rid of what a process has from the one that started it: open files other than its
/// input, the environment except for one variable, the folder, what it does with signals,
/// and all that could end it at a moment that the other one chose: its clocks, and the limit
/// for its computing time. The process must have one thread only.
///
/// The signals of terminals and of a session that ends do nothing any more, also later: the
/// helper gives its device back when the other end of its socket is gone, and must not end
/// before. The signal of [`limit`] works, also if the caller did not want that.
pub fn forget_the_caller(kept: &str) -> io::Result<()> {
    let is_done = |answer: c_int| match answer {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    };
    let nothing = File::options().read(true).write(true).open("/dev/null")?;
    for output in [1, 2] {
        // SAFETY: It takes two numbers. Nothing here owns the file with the second one.
        if unsafe { libc::dup2(nothing.as_raw_fd(), output) } != output {
            return Err(io::Error::last_os_error());
        }
    }
    drop(nothing);
    // SAFETY: No file is open here but the first three, so nothing loses one of its own.
    is_done(unsafe { libc::close_range(3, c_uint::MAX, 0) })?;

    let value = std::env::var_os(kept);
    // SAFETY: There is no other thread that could read the environment.
    is_done(unsafe { libc::clearenv() })?;
    if let Some(value) = value {
        // SAFETY: As above
        unsafe { std::env::set_var(kept, value) };
    }
    std::env::set_current_dir("/")?;

    // They go on when a process starts another program.
    for clock in [libc::ITIMER_REAL, libc::ITIMER_VIRTUAL, libc::ITIMER_PROF] {
        // SAFETY: These are numbers, for which zeros are valid. They mean: never.
        let never = unsafe { std::mem::zeroed::<libc::itimerval>() };
        // SAFETY: It reads `never`, which outlives the call, and wants to tell nothing.
        is_done(unsafe { libc::setitimer(clock, &never, ptr::null_mut()) })?;
    }
    let no_limit = libc::rlimit {
        rlim_cur: libc::RLIM_INFINITY,
        rlim_max: libc::RLIM_INFINITY,
    };
    // SAFETY: It reads `no_limit`, which outlives the call.
    is_done(unsafe { libc::setrlimit(libc::RLIMIT_CPU, &no_limit) })?;

    let ignored = [
        libc::SIGHUP,
        libc::SIGINT,
        libc::SIGQUIT,
        libc::SIGTERM,
        libc::SIGTSTP,
        libc::SIGTTIN,
        libc::SIGTTOU,
    ];
    let ignored = ignored.map(|signal| (signal, libc::SIG_IGN));
    for (signal, what) in ignored.into_iter().chain([(libc::SIGALRM, libc::SIG_DFL)]) {
        // SAFETY: Both are ways of the system itself, no function of this program.
        if unsafe { libc::signal(signal, what) } == libc::SIG_ERR {
            return Err(io::Error::last_os_error());
        }
    }
    // SAFETY: A set of signals is numbers, for which zeros are valid.
    let mut none = unsafe { std::mem::zeroed::<libc::sigset_t>() };
    // SAFETY: It writes the set, which outlives this and the next call.
    is_done(unsafe { libc::sigemptyset(&mut none) })?;
    // SAFETY: It reads the set, and wants to tell nothing.
    is_done(unsafe { libc::sigprocmask(libc::SIG_SETMASK, &none, ptr::null_mut()) })
}

/// The kernel ends this process after so many seconds, whatever it does then. 0: never.
pub fn limit(seconds: u32) {
    // SAFETY: It only touches this process.
    unsafe { libc::alarm(seconds) };
}

/// For good: there is no way back to root, not even through a program that makes others
/// root. The process must have one thread only.
pub fn become_user(user: u32, group: u32) -> io::Result<()> {
    let is_done = |answer: c_int| match answer {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    };
    // SAFETY: `group` lives longer than the call, and it is one group.
    is_done(unsafe { libc::setgroups(1, &group) })?;
    // SAFETY: This and the next only take numbers.
    is_done(unsafe { libc::setresgid(group, group, group) })?;
    // SAFETY: As above
    is_done(unsafe { libc::setresuid(user, user, user) })?;
    // SAFETY: As above
    is_done(unsafe { libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) })?;
    let (mut users, mut groups) = ([0; 3], [0; 3]);
    let [a, b, c] = &mut users;
    // SAFETY: It writes three numbers, which outlive the call.
    is_done(unsafe { libc::getresuid(a, b, c) })?;
    let [a, b, c] = &mut groups;
    // SAFETY: As above
    is_done(unsafe { libc::getresgid(a, b, c) })?;
    // SAFETY: It only takes a number, and it must fail.
    let is_root_again = unsafe { libc::setresuid(0, 0, 0) } == 0;
    if is_root_again || users != [user; 3] || groups != [group; 3] {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    Ok(())
}

/// Whether the file is the USB device with these numbers
pub fn is_usb_device(file: &File, (major, minor): (u32, u32)) -> io::Result<bool> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let data = file.metadata()?;
    Ok(data.file_type().is_char_device() && data.rdev() == libc::makedev(major, minor))
}

/// Whether the file is the disk, or the part of one, with these numbers
pub fn is_disk(file: &File, (major, minor): (u32, u32)) -> io::Result<bool> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let data = file.metadata()?;
    Ok(data.file_type().is_block_device() && data.rdev() == libc::makedev(major, minor))
}

/// The numbers that a C program prints with the header of the kernel
#[test]
#[cfg(target_pointer_width = "64")]
fn orders_are_those_of_the_header() {
    let orders = [
        (SET_INTERFACE, 0x8008_5504),
        (SUBMIT, 0x8038_550a),
        (DISCARD, 0x550b),
        (REAP_NOW, 0x4008_550d),
        (CLAIM, 0x8004_550f),
        (RELEASE, 0x8004_5510),
        (FOR_INTERFACE, 0xc010_5512),
        (RESET, 0x5514),
        (CLEAR_HALT, 0x8004_5515),
        (CONNECT, 0x5517),
        (DISCONNECT_CLAIM, 0x8108_551b),
    ];
    for (ours, theirs) in orders {
        assert_eq!(ours, theirs, "{ours:#x}");
    }
}

/// `/dev/null` understands none of the orders, and nobody here is root.
#[test]
fn refusals_are_errors() {
    let file = File::options().read(true).write(true).open("/dev/null");
    let file = file.unwrap();
    assert!(is_usb_device(&file, (1, 3)).unwrap());
    assert!(!is_usb_device(&file, (189, 0)).unwrap());
    // The right number, but no disk
    assert!(!is_disk(&file, (1, 3)).unwrap());
    let file = OwnedFd::from(file);
    let results = [
        take(&file, 0, "usb-storage"),
        take(&file, 0, &"x".repeat(256)),
        claim(&file, 0),
        release(&file, 0),
        connect(&file, 0),
        reset(&file),
        choose_setting(&file, 0, 0),
        clear(&file, 1),
    ];
    for (at, result) in results.into_iter().enumerate() {
        assert!(result.is_err(), "{at}");
    }
    let mut transfers = Transfers::new(file);
    let is_sent = transfers.send(1, 0x81, TransferKind::Bulk, vec![0; 8]);
    assert!(is_sent.is_err() && transfers.under_way.is_empty());
    transfers.discard(1);
    assert!(transfers.reap().is_err());
    if !rustix::process::geteuid().is_root() {
        assert!(become_user(1, 1).is_err());
    }
}

/// A made-up kernel in place of `give`. It keeps the addresses, ends the transfers in
/// another order than they came, and writes where the real one would.
#[test]
fn many_transfers_are_under_way() {
    use std::cell::RefCell;
    thread_local! {
        static SENT: RefCell<Vec<*mut Transfer>> = const { RefCell::new(vec![]) };
    }
    unsafe fn made_up(_: &OwnedFd, order: u32, data: *mut c_void) -> io::Result<c_int> {
        let transfer: *mut Transfer = data.cast();
        SENT.with_borrow_mut(|sent| {
            match order {
                SUBMIT => sent.push(transfer),
                // SAFETY: Only those that are still in their place come here.
                DISCARD => unsafe { (*transfer).status = -libc::ENOENT },
                REAP_NOW => {
                    let transfer = sent.pop().ok_or(io::ErrorKind::WouldBlock)?;
                    // SAFETY: It was sent and not handed back, so it is in its place,
                    // and its buffer is as long as it says.
                    unsafe {
                        let bytes: *mut u8 = (*transfer).buffer.cast();
                        let length = (*transfer).length as usize;
                        if (*transfer).line & 0x80 != 0 && length > 0 {
                            bytes.write_bytes((*transfer).line, length);
                        }
                        (*transfer).done = length as c_int / 2;
                        data.cast::<*mut c_void>().write(transfer.cast());
                    }
                }
                _ => return Err(io::ErrorKind::Unsupported.into()),
            }
            Ok(0)
        })
    }
    let mut transfers = Transfers::new(File::open("/dev/null").unwrap().into());
    transfers.give = made_up;
    for number in 0..32 {
        let line = 0x80 | (number % 15 + 1) as u8;
        let bytes = vec![0; number as usize * 10];
        let is_sent = transfers.send(number, line, TransferKind::Bulk, bytes);
        is_sent.unwrap();
    }
    let twice = transfers.send(3, 1, TransferKind::Bulk, vec![]);
    assert_eq!(twice.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
    transfers.discard(7);
    transfers.discard(99);
    for number in (0..32).rev() {
        let ended = transfers.reap().unwrap();
        assert_eq!((ended.number, ended.kind), (number, TransferKind::Bulk));
        assert_eq!(ended.status, if number == 7 { -libc::ENOENT } else { 0 });
        assert_eq!(ended.done, number as usize * 5);
        let line = 0x80 | (number % 15 + 1) as u8;
        assert_eq!(ended.bytes, vec![line; number as usize * 10]);
    }
    let error = transfers.reap().unwrap_err();
    assert_eq!(error.kind(), io::ErrorKind::WouldBlock);
}
