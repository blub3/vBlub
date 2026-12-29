//! The part that is root for a moment. It gets only numbers, looks for itself whether
//! they mean a device that a machine may have, takes the device, passes the open file on,
//! and becomes the ordinary user for good. Everything before a successful
//! [`System::become_user`] in [`take`] runs as root, and nothing after it.
//!
//! Then it waits, with its own copy of the file, until the manager wants the device back
//! or is gone, whatever became of it. It sends the device nothing but a reset, before this
//! computer gets it back.

use crate::{
    installed::HELPER,
    kernel,
    link::{LONGEST, Link},
    linux::{
        Kinds,
        look::{Interface, Target, Volume, Wanted, look},
    },
};
use rustix::{
    net::{
        AddressFamily, SocketType,
        sockopt::{socket_domain, socket_peercred, socket_type},
    },
    process::geteuid,
};
use std::{
    ffi::OsString,
    fmt::Display,
    fs::OpenOptions,
    os::{
        fd::{AsFd, OwnedFd},
        unix::fs::OpenOptionsExt,
    },
    path::Path,
    time::{Duration, Instant},
};

/// What the helper needs from the computer to take a device. Tests make it up.
pub trait System: Kernel {
    /// The user and the group for whom this process is root, or an error if it is not
    fn caller(&self, link: &Link) -> Result<(u32, u32), String>;
    /// After so many seconds the kernel ends this process. 0: never.
    fn limit(&self, seconds: u32);
    fn now(&self) -> Instant;
    fn look(&self, wanted: Wanted) -> Result<Target, String>;
    fn open(&self, wanted: Wanted) -> Result<OwnedFd, String>;
    /// Opens a disk or a part of it for nobody else, to keep it from being mounted.
    /// Nothing is read from it. `None`: it is in use.
    fn open_alone(&self, volume: &Volume) -> Result<Option<OwnedFd>, String>;
    fn take(&self, file: &OwnedFd, interface: &Interface) -> Result<(), String>;
    fn become_user(&self, user: u32, group: u32) -> Result<(), String>;
}

/// What gives a device back. Whoever has a copy of the open file can do it.
pub trait Kernel {
    /// No error for an interface that nobody took: whoever gives back for a dead helper does
    /// not know how far that came.
    fn release(&self, file: &OwnedFd, interface: u8) -> Result<(), String>;
    /// Ends whatever the device is in the middle of. Nobody has a part of it then.
    fn reset(&self, file: &OwnedFd) -> Result<(), String>;
    /// Asks the kernel to look for a driver again.
    fn connect(&self, file: &OwnedFd, interface: u8) -> Result<(), String>;
}

/// So many seconds it may look and wait for the manager. The kernel ends it after that; nothing is taken yet.
const LONGEST_LOOK: u32 = 10;
/// After this time, it takes no further part and gives the device back. No clock of the kernel
/// may end it then: if the manager is gone as well, nobody would give back.
/// If a single order hangs, only an administrator can kill it, or the kernel answers at last,
/// mostly because the device was unplugged. A clock could not end most of those either.
const LONGEST_TAKING: Duration = Duration::from_secs(10);

// What it says
/// Nothing was taken, or it is given back already. The reason follows.
pub const STOPPED: &str = "Stopped: ";
/// The interfaces that it would take follow, and the file comes along. So the other side can
/// give them back if the helper dies while it takes them. It waits for [`TAKE_IT`] first.
pub const TAKES: &str = "The helper takes the device: ";
pub const IS_USER: &str = "The helper is an ordinary program now.";
pub const IS_BACK: &str = "The device is back.";
/// The reason follows.
pub const NOT_BACK: &str = "The device is not back: ";

/// What it is told: the other side has the file and the list, and still wants the device.
pub const TAKE_IT: &str = "take it";
pub const GIVE_BACK: &str = "give it back";

pub fn main(words: Vec<OsString>) -> bool {
    // Words that are no text are no numbers either.
    let numbers: Vec<_> = words
        .into_iter()
        .map(|word| word.into_string().unwrap_or_default())
        .collect();
    // Whoever started this chose what it inherits.
    if let Err(error) = kernel::forget_the_caller("PKEXEC_UID") {
        eprintln!("vblub-usb: {error}");
        return false;
    }
    let link = match std::io::stdin().as_fd().try_clone_to_owned() {
        Ok(socket) => Link::new(socket),
        Err(_) => return false,
    };
    run(&ThisSystem, &link, &numbers).is_ok()
}

/// An error was told to the other side already, if there is one.
pub fn run(system: &impl System, link: &Link, numbers: &[String]) -> Result<(), String> {
    let taken = take(system, link, numbers);
    let (file, interfaces) = taken.inspect_err(|why| _ = link.say(&format!("{STOPPED}{why}")))?;
    // Root is gone. An order to give back, nonsense and silence for good mean the same.
    _ = link.hear();
    let is_back = give_back_used(system, &file, &interfaces);
    // Before the other side hears it, so that nobody waits for a file that is still open
    drop(file);
    _ = link.say(&match &is_back {
        Ok(()) => IS_BACK.into(),
        Err(why) => format!("{NOT_BACK}{why}"),
    });
    is_back
}

/// The whole time as root
fn take(
    system: &impl System,
    link: &Link,
    numbers: &[String],
) -> Result<(OwnedFd, Vec<Interface>), String> {
    let (user, group) = system.caller(link)?;
    system.limit(LONGEST_LOOK);
    let wanted = Wanted::read(numbers).ok_or("the helper got something else than its numbers")?;
    let target = system.look(wanted)?;
    let list = format!("{TAKES}{}", write(&target.interfaces));
    // Otherwise the manager could not give all of it back if the helper died.
    if list.len() > LONGEST {
        return Err("it has too many parts".into());
    }
    let file = system.open(wanted)?;
    // Again, because the file could have been that of another device
    if system.look(wanted)? != target {
        return Err("it changed while the helper looked".into());
    }
    let disks = hold(system, &target)?;
    // Something may have been mounted just before that. The look after the answer would see it,
    // too, but whoever has the file can do anything with the device, so not even that goes out.
    if system.look(wanted)? != target {
        return Err("it changed while the helper held its disks".into());
    }
    // Nothing is taken before the manager has said that it has the file: whatever ends this
    // process after that, the manager gives back. It says nothing if it is gone or nobody
    // wants the device any more; minutes can lie between the wish and the password.
    _ = link.pass(&list, &file);
    let order = link.hear().map(|message| message.text);
    if order.as_deref() != Some(TAKE_IT) {
        return Err("nobody wants it any more".into());
    }
    // The other side decided how long that took. A disk or a card that appeared meanwhile is not
    // held, so somebody can have mounted it.
    if system.look(wanted)? != target {
        return Err("it changed while the helper waited".into());
    }
    // From here on, it looks at the clock itself.
    system.limit(0);
    let interfaces = target.interfaces;
    let mut parts = interfaces.iter();
    let start = system.now();
    let is_taken = parts.try_for_each(|interface| {
        if system.now().duration_since(start) >= LONGEST_TAKING {
            return Err("it does not answer in time".into());
        }
        system.take(&file, interface)
    });
    // The drivers are off, or the device goes back: nobody needs the disks any more.
    drop(disks);
    if is_taken.is_err() {
        // All of it: a part that failed may have lost its driver. Also if this does not
        // work, the first reason is the one to tell.
        _ = give_back(system, &file, &interfaces);
    }
    // Also after a failure: nothing below needs root.
    let is_user = system.become_user(user, group);
    is_taken?;
    if let Err(why) = is_user {
        _ = give_back(system, &file, &interfaces);
        return Err(format!(
            "the helper did not become an ordinary program: {why}"
        ));
    }
    // If nobody listens, the wait for an order notices it.
    _ = link.say(IS_USER);
    Ok((file, interfaces))
}

/// Opens every disk so that nobody can mount it or a part of it, as long as the files are
/// open. The manual, open(2), says that this fails for a disk that is in use, but not
/// what a whole disk and its parts mean for each other. A trial showed that the whole disk
/// closes its parts. This is right in both cases:
/// - Each part is tried alone first, and closed again. One that is in use is noticed.
/// - Then the whole disk is held, and each part is tried once more. Either it opens, and
///   is held as well, or it does not, because the whole disk is held already.
///
/// If somebody mounted a part between both, the look that follows sees it.
fn hold(system: &impl System, target: &Target) -> Result<Vec<OwnedFd>, String> {
    const IN_USE: &str = "a disk in it is in use";
    let mut files = vec![];
    for disk in &target.disks {
        let (whole, parts) = disk.split_first().ok_or("a disk in it has no name")?;
        for part in parts {
            system.open_alone(part)?.ok_or(IN_USE)?;
        }
        files.push(system.open_alone(whole)?.ok_or(IN_USE)?);
        for part in parts {
            files.extend(system.open_alone(part)?);
        }
    }
    Ok(files)
}

/// Lets go of the interfaces and asks the kernel for the drivers that were there. All of
/// it is tried, and the reasons are told. Only one side may do this: the helper, or the
/// manager if the helper is dead.
///
/// Every interface is let go first, because some drivers want several of them.
pub(crate) fn give_back(
    kernel: &(impl Kernel + ?Sized),
    file: &OwnedFd,
    interfaces: &[Interface],
) -> Result<(), String> {
    give_back_after(kernel, file, interfaces, || ())
}

/// The same after a machine may have used it. A stick that was in the middle of a command
/// waits for the rest of it: in a trial, the kernel's own driver heard nothing for 22
/// seconds, and then did this reset itself.
pub(crate) fn give_back_used(
    kernel: &(impl Kernel + ?Sized),
    file: &OwnedFd,
    interfaces: &[Interface],
) -> Result<(), String> {
    // If it does not work, the driver still can do it.
    give_back_after(kernel, file, interfaces, || _ = kernel.reset(file))
}

fn give_back_after(
    kernel: &(impl Kernel + ?Sized),
    file: &OwnedFd,
    interfaces: &[Interface],
    once_free: impl FnOnce(),
) -> Result<(), String> {
    let mut reasons = vec![];
    for interface in interfaces {
        if let Err(why) = kernel.release(file, interface.number) {
            reasons.push(format!("letting go of {}: {why}", interface.number));
        }
    }
    once_free();
    for interface in interfaces.iter().filter(|one| one.driver.is_some()) {
        if let Err(why) = kernel.connect(file, interface.number) {
            reasons.push(format!("the driver of {}: {why}", interface.number));
        }
    }
    match reasons.is_empty() {
        true => Ok(()),
        false => Err(reasons.join("; ")),
    }
}

/// For example `0 usb-storage, 1 -`
fn write(interfaces: &[Interface]) -> String {
    let one = |one: &Interface| format!("{} {}", one.number, one.driver.as_deref().unwrap_or("-"));
    interfaces.iter().map(one).collect::<Vec<_>>().join(", ")
}

pub(crate) fn read(text: &str) -> Option<Vec<Interface>> {
    let one = |one: &str| {
        let (number, driver) = one.split_once(' ')?;
        Some(Interface {
            number: number.parse().ok()?,
            driver: (driver != "-").then(|| driver.into()),
        })
    };
    text.split(", ").map(one).collect()
}

/// This computer. As root, everything of [`System`]; as the user, only [`Kernel`].
pub struct ThisSystem;

/// Tests use a made-up computer. If one of them comes here by mistake, it ends.
pub(crate) fn not_in_tests() {
    if cfg!(test) {
        panic!("a test wanted to touch this computer");
    }
}

pub(crate) fn short(error: impl Display) -> String {
    error.to_string()
}

impl System for ThisSystem {
    fn caller(&self, link: &Link) -> Result<(u32, u32), String> {
        if !geteuid().is_root() {
            return Err("the helper is not root".into());
        }
        // An administrator may start a copy of it as root, but this is no way for vBlub.
        if std::env::current_exe().ok().as_deref() != Some(Path::new(HELPER)) {
            return Err("this is not the installed helper".into());
        }
        let socket = link.socket();
        let is_link = socket_domain(socket) == Ok(AddressFamily::UNIX)
            && socket_type(socket) == Ok(SocketType::SEQPACKET);
        if !is_link {
            return Err("vBlub did not start the helper".into());
        }
        let user = std::env::var("PKEXEC_UID").ok();
        let user = user.and_then(|user| user.parse::<u32>().ok());
        // The kernel remembers who made the socket.
        let peer = socket_peercred(socket).map_err(short)?;
        let (peer, group) = (peer.uid.as_raw(), peer.gid.as_raw());
        if user != Some(peer) || peer == 0 || group == 0 {
            return Err("the helper does not know whom to become".into());
        }
        Ok((peer, group))
    }

    fn limit(&self, seconds: u32) {
        kernel::limit(seconds);
    }

    fn now(&self) -> Instant {
        Instant::now()
    }

    fn look(&self, wanted: Wanted) -> Result<Target, String> {
        look(Path::new("/"), wanted, Kinds::Disks)
    }

    fn open(&self, wanted: Wanted) -> Result<OwnedFd, String> {
        not_in_tests();
        let Wanted { bus, device, .. } = wanted;
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .custom_flags(libc::O_NOFOLLOW)
            .open(format!("/dev/bus/usb/{bus:03}/{device:03}"));
        let file = file.map_err(|error| format!("opening it: {error}"))?;
        match kernel::is_usb_device(&file, wanted.number()) {
            Ok(true) => Ok(file.into()),
            _ => Err("that is not the file of the device".into()),
        }
    }

    fn open_alone(&self, volume: &Volume) -> Result<Option<OwnedFd>, String> {
        not_in_tests();
        let is_plain = volume.name.bytes().all(|byte| byte.is_ascii_alphanumeric());
        if !is_plain || volume.name.is_empty() {
            return Err("a disk in it has a strange name".into());
        }
        // For reading only, and closed when another program is started
        let open = |more: i32| {
            OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_EXCL | libc::O_NOFOLLOW | more)
                .open(format!("/dev/{}", volume.name))
        };
        let file = match open(0) {
            // An empty reader for cards. Somebody could put a card into it just now.
            Err(error) if error.raw_os_error() == Some(libc::ENOMEDIUM) => open(libc::O_NONBLOCK),
            file => file,
        };
        let file = match file {
            Ok(file) => file,
            Err(error) if error.raw_os_error() == Some(libc::EBUSY) => return Ok(None),
            Err(error) => return Err(format!("opening a disk in it: {error}")),
        };
        match kernel::is_disk(&file, volume.number) {
            Ok(true) => Ok(Some(file.into())),
            _ => Err("that is not the file of a disk in it".into()),
        }
    }

    fn take(&self, file: &OwnedFd, interface: &Interface) -> Result<(), String> {
        let number = interface.number;
        let is_taken = match &interface.driver {
            // The driver of an earlier interface may have had this one, too, and may have
            // let go of both. Then nothing has it, and it can be claimed.
            Some(driver) => kernel::take(file, number, driver)
                .or_else(|first| kernel::claim(file, number).map_err(|_| first)),
            None => kernel::claim(file, number),
        };
        is_taken.map_err(|error| format!("the kernel did not hand it over: {error}"))
    }

    fn become_user(&self, user: u32, group: u32) -> Result<(), String> {
        kernel::become_user(user, group).map_err(short)
    }
}

impl Kernel for ThisSystem {
    fn release(&self, file: &OwnedFd, interface: u8) -> Result<(), String> {
        match kernel::release(file, interface) {
            // Nobody has taken it with this file.
            Err(error) if error.raw_os_error() == Some(libc::EINVAL) => Ok(()),
            result => result.map_err(short),
        }
    }

    fn reset(&self, file: &OwnedFd) -> Result<(), String> {
        kernel::reset(file).map_err(short)
    }

    fn connect(&self, file: &OwnedFd, interface: u8) -> Result<(), String> {
        match kernel::connect(file, interface) {
            // A driver has it already: that of another interface wants both, or it was
            // never taken off.
            Err(error) if error.raw_os_error() == Some(libc::EBUSY) => Ok(()),
            result => result.map_err(short),
        }
    }
}

#[cfg(test)]
pub(crate) mod tests;
