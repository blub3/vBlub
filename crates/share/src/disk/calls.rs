//! All calls to the system that change something in a shared folder. Nothing else
//! in this crate does, so this is the list for whoever checks it, and tests can
//! stop or fail each single one.
//!
//! None of them can replace a file: they make something new, move to where nothing
//! is, or let two change places.

use cap_std::fs::Dir;
use rustix::fs::{
    AtFlags, Gid, Mode, OFlags, RenameFlags, Timespec, Timestamps, XattrFlags, fchmod, fchown,
    fsetxattr, futimens, mkdirat, openat, renameat_with, unlinkat,
};
use std::{
    ffi::OsStr,
    fs::File,
    io::{self, Read, Seek, SeekFrom},
    os::unix::{ffi::OsStrExt, fs::FileExt},
    time::SystemTime,
};

/// One name in an open folder
pub type Place<'a> = (&'a Dir, &'a OsStr);

/// A name must never lead to another folder. Those that come here cannot; this is
/// the last look.
fn check(name: &OsStr) -> io::Result<()> {
    let bytes = name.as_bytes();
    let is_one = !matches!(bytes, b"" | b"." | b"..") && !bytes.contains(&b'/');
    is_one
        .then_some(())
        .ok_or(io::ErrorKind::InvalidInput.into())
}

/// Makes a file that was not there, and never follows a link.
pub fn create_file((folder, name): Place, mode: u32) -> io::Result<File> {
    check(name)?;
    ask_for_room()?;
    let flags = OFlags::RDWR | OFlags::CREATE | OFlags::EXCL | OFlags::NOFOLLOW | OFlags::CLOEXEC;
    let mode = Mode::from_raw_mode(mode as _);
    Ok(openat(folder, name, flags, mode)?.into())
}

/// Makes a copy that was not there, with the resources, attributes and rights. Where
/// two files can change places, macOS can do this.
#[cfg(target_os = "macos")]
pub fn clone_file(from: &File, (folder, name): Place) -> io::Result<()> {
    use rustix::fs::{CloneFlags, fclonefileat};
    check(name)?;
    ask_for_room()?;
    Ok(fclonefileat(from, folder, name, CloneFlags::NOFOLLOW)?)
}

pub fn create_folder((folder, name): Place, mode: u32) -> io::Result<()> {
    check(name)?;
    ask()?;
    Ok(mkdirat(folder, name, Mode::from_raw_mode(mode as _))?)
}

/// Two files or folders change places in one step.
pub fn exchange(one: Place, other: Place) -> io::Result<()> {
    rename(one, other, RenameFlags::EXCHANGE)
}

/// Fails if something is there already.
pub fn move_to(from: Place, to: Place) -> io::Result<()> {
    rename(from, to, RenameFlags::NOREPLACE)
}

fn rename(from: Place, to: Place, how: RenameFlags) -> io::Result<()> {
    check(from.1)?;
    check(to.1)?;
    ask()?;
    Ok(renameat_with(from.0, from.1, to.0, to.1, how)?)
}

/// Removes a file for good. Only for what vBlub or the guest has made in this run,
/// and only from the kept ones, where nobody else changes names. (The exceptions are the
/// empty file that tries the disk at the start, and a version of the owner that did not
/// get back to its place as a whole.)
pub fn remove_file((folder, name): Place) -> io::Result<()> {
    check(name)?;
    ask()?;
    Ok(unlinkat(folder, name, AtFlags::empty())?)
}

/// The system refuses this if anything is in the folder.
pub fn remove_folder((folder, name): Place) -> io::Result<()> {
    check(name)?;
    ask()?;
    Ok(unlinkat(folder, name, AtFlags::REMOVEDIR)?)
}

/// Opens a draft that gives its room to the owner's version. This changes nothing yet.
pub fn open_to_empty((folder, name): Place) -> io::Result<File> {
    check(name)?;
    let flags = OFlags::WRONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
    Ok(openat(folder, name, flags, Mode::empty())?.into())
}

pub fn write_at(file: &File, offset: u64, data: &[u8]) -> io::Result<()> {
    if let Err(error) = ask_for_room() {
        // A disk that gets full takes a part, and so does a process that ends.
        let _ = file.write_all_at(&data[..data.len() / 2], offset);
        return Err(error);
    }
    file.write_all_at(data, offset)
}

pub fn set_length(file: &File, length: u64) -> io::Result<()> {
    ask()?;
    file.set_len(length)
}

/// Copies `length` bytes. A disk that can share them between files does.
pub fn copy(mut from: &File, start: u64, mut to: &File, at: u64, length: u64) -> io::Result<()> {
    let result = ask_for_room();
    let wanted = if result.is_ok() { length } else { length / 2 };
    from.seek(SeekFrom::Start(start))?;
    to.seek(SeekFrom::Start(at))?;
    let copied = io::copy(&mut from.take(wanted), &mut to)?;
    result?;
    // Somebody has cut it off meanwhile.
    let is_whole = copied == length;
    is_whole
        .then_some(())
        .ok_or(io::ErrorKind::UnexpectedEof.into())
}

/// Brings a file to the disk.
pub fn sync(file: &File) -> io::Result<()> {
    ask()?;
    if is_quick() {
        return Ok(());
    }
    file.sync_all()
}

/// Brings the names in a folder to the disk.
pub fn sync_folder(folder: &Dir) -> io::Result<()> {
    ask()?;
    if is_quick() {
        return Ok(());
    }
    reopen(folder)?.sync_all()
}

/// Sets when a folder was changed last.
pub fn set_folder_modified(folder: &Dir, time: SystemTime) -> io::Result<()> {
    set_modified(&reopen(folder)?, time)
}

/// The same folder. The one that is open can be of a kind that can only be passed
/// through.
fn reopen(folder: &Dir) -> io::Result<File> {
    let flags = OFlags::RDONLY | OFlags::DIRECTORY | OFlags::CLOEXEC;
    Ok(openat(folder, ".", flags, Mode::empty())?.into())
}

pub fn set_mode(file: &File, mode: u32) -> io::Result<()> {
    ask()?;
    Ok(fchmod(file, Mode::from_raw_mode(mode as _))?)
}

pub fn set_group(file: &File, group: u32) -> io::Result<()> {
    ask()?;
    Ok(fchown(file, None, Some(Gid::from_raw(group)))?)
}

pub fn set_attribute(file: &File, name: &OsStr, value: &[u8]) -> io::Result<()> {
    ask()?;
    Ok(fsetxattr(file, name, value, XattrFlags::empty())?)
}

/// Sets when a file or folder was changed last.
pub fn set_modified(file: &File, time: SystemTime) -> io::Result<()> {
    ask()?;
    let spec = |seconds: i64, nanoseconds: u32| Timespec {
        tv_sec: seconds as _,
        tv_nsec: nanoseconds as _,
    };
    let time = match time.duration_since(SystemTime::UNIX_EPOCH) {
        Ok(after) => spec(after.as_secs() as i64, after.subsec_nanos()),
        Err(before) => {
            // The part of a second counts forwards also before 1970.
            let before = before.duration();
            match before.subsec_nanos() {
                0 => spec(-(before.as_secs() as i64), 0),
                part => spec(-(before.as_secs() as i64) - 1, 1_000_000_000 - part),
            }
        }
    };
    let times = Timestamps {
        last_access: time,
        last_modification: time,
    };
    Ok(futimens(file, &times)?)
}

#[cfg(not(test))]
fn ask() -> io::Result<()> {
    Ok(())
}

#[cfg(not(test))]
fn ask_for_room() -> io::Result<()> {
    Ok(())
}

#[cfg(not(test))]
fn is_quick() -> bool {
    false
}

#[cfg(test)]
use trouble::{ask, ask_for_room, is_quick};

/// Tests let calls fail here. This holds for one thread.
#[cfg(test)]
pub mod trouble {
    use std::{
        cell::{Cell, RefCell},
        io,
        time::Duration,
    };

    /// What the owner does
    type Act = Box<dyn FnOnce()>;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Trouble {
        Nothing,
        /// So many calls work, and none after them: as if the process had ended.
        StopAfter(usize),
        /// So many calls work, then the disk is full for one.
        FullAfter(usize),
        /// So many calls work, then the disk is full for all that need room.
        FullFrom(usize),
    }

    /// What a disk knows about the times of a file
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    pub enum Disk {
        Good,
        /// FAT: steps of two seconds, and the second time is the first
        Fat,
        /// Steps of two seconds, but an exact second time
        Rough,
        /// Exact, but the second time is the first
        OneTime,
        /// The second time counts whole seconds.
        Seconds,
        /// Somebody else can change files, and this computer hears of it later.
        Network,
    }

    thread_local! {
        static TROUBLE: Cell<Trouble> = const { Cell::new(Trouble::Nothing) };
        static CALLS: Cell<usize> = const { Cell::new(0) };
        static OWNER: RefCell<Option<(usize, Act)>> = const { RefCell::new(None) };
        static QUICK: Cell<bool> = const { Cell::new(false) };
        static NO_BIRTH: Cell<bool> = const { Cell::new(false) };
        static WAIT: Cell<Duration> = const { Cell::new(Duration::ZERO) };
        static DISK: Cell<Disk> = const { Cell::new(Disk::Good) };
    }

    /// Begins to count anew.
    pub fn set(trouble: Trouble) {
        TROUBLE.set(trouble);
        CALLS.set(0);
    }

    /// After so many calls, the owner does something, just before the next one.
    pub fn owner_acts(after: usize, act: Act) {
        set(Trouble::Nothing);
        OWNER.set(Some((after, act)));
    }

    /// Whether the owner did not get to it. Then it does not come any more.
    pub fn owner_waits() -> bool {
        OWNER.take().is_some()
    }

    /// The calls since then
    pub fn calls() -> usize {
        CALLS.get()
    }

    /// Whether a call had trouble since then
    pub fn came() -> bool {
        match TROUBLE.get() {
            Trouble::Nothing => false,
            Trouble::StopAfter(most) | Trouble::FullAfter(most) | Trouble::FullFrom(most) => {
                calls() > most
            }
        }
    }

    /// Nothing waits for the disk: a process that ends loses nothing by that.
    pub fn be_quick() {
        QUICK.set(true);
    }

    pub fn is_quick() -> bool {
        QUICK.get()
    }

    /// The disk does not say when something was made.
    pub fn know_no_birth(is_so: bool) {
        NO_BIRTH.set(is_so);
    }

    pub fn knows_birth() -> bool {
        !NO_BIRTH.get()
    }

    /// How long the guest's own old files stay. Most tests want to see at once what is
    /// left in the end.
    pub fn wait_for(time: Duration) {
        WAIT.set(time);
    }

    pub fn wait() -> Duration {
        WAIT.get()
    }

    pub fn be_on(disk: Disk) {
        DISK.set(disk);
    }

    pub fn disk() -> Disk {
        DISK.get()
    }

    /// The times as such a disk tells them
    pub fn times(modified: (i64, i64), changed: (i64, i64)) -> [(i64, i64); 2] {
        match DISK.get() {
            Disk::Good | Disk::Network => [modified, changed],
            Disk::Fat => [(modified.0 / 2 * 2, 0); 2],
            Disk::Rough => [(modified.0 / 2 * 2, 0), changed],
            Disk::OneTime => [modified; 2],
            Disk::Seconds => [modified, (changed.0, 0)],
        }
    }

    /// The same from within an act: it lets so many calls pass after the one that waits
    /// for it.
    pub fn owner_acts_again(after: usize, act: Act) {
        OWNER.set(Some((CALLS.get() + after, act)));
    }

    pub fn ask_for_room() -> io::Result<()> {
        let before = CALLS.get();
        ask()?;
        match TROUBLE.get() {
            Trouble::FullFrom(most) if before >= most => Err(io::ErrorKind::StorageFull.into()),
            _ => Ok(()),
        }
    }

    pub fn ask() -> io::Result<()> {
        let before = CALLS.get();
        CALLS.set(before + 1);
        let act = OWNER.with_borrow_mut(|owner| owner.take_if(|(after, _)| *after == before));
        if let Some((_, act)) = act {
            act();
        }
        match TROUBLE.get() {
            Trouble::StopAfter(most) if before >= most => Err(io::Error::other("it has ended")),
            Trouble::FullAfter(most) if before == most => Err(io::ErrorKind::StorageFull.into()),
            _ => Ok(()),
        }
    }
}
