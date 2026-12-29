//! Opens the real disk that somebody chose, and only that one.
//!
//! Names like `disk4` go to the next disk that is plugged in, and somebody can
//! change disks while the system asks for a password. So an open disk only counts
//! if the system still lists the same disk afterwards, and says that it is the one
//! that is open. Nothing here can write to it, and nothing that comes from whoever
//! opened it is believed.

use super::{RealDisk, RealDisks, SECTOR, real_disk_advice};
use crate::settings::ChosenDisk;
use rustix::fs::{Dev, OFlags, fcntl_getfl, major, minor};
use std::{fs::File, io, os::unix::fs::MetadataExt};

/// What a disk says of itself once it is open
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Size {
    /// In bytes
    disk: u64,
    sector: u64,
    /// The number of this plugging-in, on systems that know it from the open file
    plugged_in: Option<u64>,
}

/// Its numbers as a device, if it is of the kind that a disk has
type Numbers = Option<(u32, u32)>;

/// How to ask an open file. Tests have no disk to ask.
struct Questions {
    device: fn(&File) -> io::Result<Numbers>,
    size: fn(&File) -> io::Result<Size>,
}

/// `list` returns the disks that may be offered, and gets the name of the one that is
/// open here, if there is one. `open` opens a path for reading. Also returns the name
/// of the disk.
pub fn open_with(
    chosen: &ChosenDisk,
    list: impl FnMut(Option<&str>) -> Result<RealDisks, String>,
    open: impl FnOnce(&str) -> io::Result<File>,
) -> Result<(File, String), String> {
    let device = |file: &File| {
        let metadata = file.metadata()?;
        let device = metadata.rdev() as Dev;
        let is_disk = system::is_disk(&metadata.file_type());
        Ok(is_disk.then(|| (major(device), minor(device))))
    };
    let size = system::size_of;
    open_and_ask(chosen, list, open, &Questions { device, size })
}

fn open_and_ask(
    chosen: &ChosenDisk,
    mut list: impl FnMut(Option<&str>) -> Result<RealDisks, String>,
    open: impl FnOnce(&str) -> io::Result<File>,
    questions: &Questions,
) -> Result<(File, String), String> {
    let disk = find(chosen, list(None)?)?;
    let path = system::path(&disk.name);
    let file = open(&path).map_err(|error| format!("cannot open {chosen}: {error}"))?;
    let failed = |error: io::Error| format!("cannot ask for what is open: {error}");
    if (questions.device)(&file).map_err(failed)? != Some(disk.device) {
        return Err(format!("{path} is not {chosen} any more; start again"));
    }
    let flags = fcntl_getfl(&file).map_err(|error| failed(error.into()))?;
    if flags & OFlags::RWMODE != OFlags::RDONLY {
        return Err(format!("{chosen} was not only opened for reading"));
    }
    // The number of its plugging-in is that of this disk alone.
    let again = || format!("{chosen} was plugged in again meanwhile; start again");
    if find(chosen, list(Some(&disk.name))?)? != disk {
        return Err(again());
    }
    let size = (questions.size)(&file).map_err(failed)?;
    if size
        .plugged_in
        .is_some_and(|number| number != disk.plugged_in)
    {
        return Err(again());
    }
    if (size.disk, size.sector) != (disk.size, SECTOR) {
        return Err(format!("{chosen} has another size than the system says"));
    }
    Ok((file, disk.name))
}

/// The only disk that fits, if this computer does not use it itself
fn find(chosen: &ChosenDisk, disks: RealDisks) -> Result<RealDisk, String> {
    let disk = disks.only(chosen)?;
    if !disk.mounted.is_empty() {
        return Err(format!(
            "this computer uses {chosen} itself, as {}. Leave it plugged in and unmount it \
             first, {}{}",
            disk.mounted.join(", "),
            system::PROGRAM,
            real_disk_advice::UNMOUNT,
        ));
    }
    Ok(disk)
}

#[cfg(target_os = "macos")]
mod system {
    use super::{Size, io};
    use std::{
        fs::{File, FileType},
        os::{fd::AsRawFd, unix::fs::FileTypeExt},
    };

    /// Where people unmount disks
    pub const PROGRAM: &str = "in Disk Utility or ";

    /// This one reads whole sectors, as the machine wants them. The other one goes
    /// through the memory of the system in larger pieces.
    pub fn path(name: &str) -> String {
        format!("/dev/r{name}")
    }

    pub fn is_disk(kind: &FileType) -> bool {
        kind.is_char_device()
    }

    #[allow(unsafe_code, reason = "only the system's interface of C knows it")]
    pub fn size_of(file: &File) -> io::Result<Size> {
        // From <sys/disk.h>: DKIOCGETBLOCKSIZE and DKIOCGETBLOCKCOUNT
        const SECTOR_SIZE: libc::c_ulong = 0x4004_6418;
        const SECTORS: libc::c_ulong = 0x4008_6419;
        let (mut size, mut count) = (0u32, 0u64);
        // SAFETY: The first one writes 32 bits and the second one 64, as their numbers
        // say, too.
        let results = unsafe {
            [
                libc::ioctl(file.as_raw_fd(), SECTOR_SIZE, &raw mut size),
                libc::ioctl(file.as_raw_fd(), SECTORS, &raw mut count),
            ]
        };
        if results != [0, 0] {
            return Err(io::Error::last_os_error());
        }
        let disk = count.checked_mul(size.into());
        Ok(Size {
            disk: disk.ok_or_else(|| io::Error::other("an impossible size"))?,
            sector: size.into(),
            plugged_in: None,
        })
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::{Size, io};
    use std::{
        fs::{File, FileType},
        os::{fd::AsRawFd, unix::fs::FileTypeExt},
    };

    pub const PROGRAM: &str = "";

    pub fn path(name: &str) -> String {
        format!("/dev/{name}")
    }

    pub fn is_disk(kind: &FileType) -> bool {
        kind.is_block_device()
    }

    #[allow(unsafe_code, reason = "only the system's interface of C knows it")]
    pub fn size_of(file: &File) -> io::Result<Size> {
        // From <linux/fs.h>: BLKGETSIZE64 and BLKGETDISKSEQ, which the library lacks.
        // The number of the first one says `size_t`, but it always writes 64 bits.
        const BYTES: libc::Ioctl = libc::_IOR::<usize>(0x12, 114);
        const DISKSEQ: libc::Ioctl = libc::_IOR::<u64>(0x12, 128);
        let (mut disk, mut plugged_in) = (0u64, 0u64);
        let mut sector: libc::c_int = 0;
        // SAFETY: The first and the last one write 64 bits, and the second one an `int`.
        let results = unsafe {
            [
                libc::ioctl(file.as_raw_fd(), BYTES, &raw mut disk),
                libc::ioctl(file.as_raw_fd(), libc::BLKSSZGET as _, &raw mut sector),
                libc::ioctl(file.as_raw_fd(), DISKSEQ, &raw mut plugged_in),
            ]
        };
        if results != [0; 3] {
            return Err(io::Error::last_os_error());
        }
        Ok(Size {
            disk,
            sector: u64::try_from(sector).unwrap_or(0),
            plugged_in: Some(plugged_in),
        })
    }
}

/// Opens it with the rights that this program has. Without them, macOS asks the
/// person for the password of an administrator, in its own window.
#[cfg(all(target_os = "macos", not(test)))]
pub fn open_for_reading(path: &str) -> io::Result<File> {
    match File::open(path) {
        Err(error) if error.kind() == io::ErrorKind::PermissionDenied => ask(path),
        result => result,
    }
}

/// Tests never ask for rights.
#[cfg(all(target_os = "macos", test))]
pub fn open_for_reading(path: &str) -> io::Result<File> {
    File::open(path)
}

/// `authopen` is a part of macOS. It opens this one path, and the right that it
/// asks for is only one to read. vBlub does not see the password.
#[cfg(all(target_os = "macos", not(test)))]
fn ask(path: &str) -> io::Result<File> {
    use std::{
        os::{fd::OwnedFd, unix::net::UnixStream},
        process::{Command, Stdio},
    };
    let (way, other) = UnixStream::pair()?;
    // With its path, so that no other program can take its place
    let mut command = Command::new("/usr/libexec/authopen");
    command.args(["-stdoutpipe", "-o", "0", path]);
    let command = command.stdin(Stdio::null()).stderr(Stdio::null());
    let mut process = command.stdout(OwnedFd::from(other)).spawn()?;
    // Otherwise this program holds the other end, and waits forever.
    command.stdout(Stdio::null());
    let file = vblub_control::orders::receive_file(way);
    let status = process.wait()?;
    file?
        .filter(|_| status.success())
        .ok_or_else(|| io::Error::other("macOS did not allow it, or nobody gave the password"))
}

#[cfg(all(test, target_os = "macos"))]
mod tests;

#[cfg(all(test, target_os = "linux"))]
mod linux_tests;
