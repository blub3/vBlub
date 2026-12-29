//! What Linux tells about its disks, in the files of the kernel below `/sys` and
//! `/proc`, and in those of udev. Reading them opens no disk.
//!
//! What this computer uses hangs on a disk in many ways: a partition, an encrypted
//! volume, a volume group, a RAID, or several of them on top of each other. So each
//! thing in use is followed down to the disks that it really lies on. A disk is only
//! offered if nothing leads to it, or only what the desktop mounts for people.

pub mod watch;

use super::{RealDisk, RealDisks, Refused, SECTOR};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    fs, io,
    os::unix::{ffi::OsStringExt, fs::FileTypeExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
};
use vblub_usb::linux::{Mount, file_of_disk, harmless, plain};

/// Where the desktop mounts what a person plugs in. This computer needs everything
/// that is mounted anywhere else.
const FOR_PEOPLE: [&str; 2] = ["/media", "/run/media"];

/// What udev calls something that only makes sense together with other disks, besides
/// all that ends with `_member`
const PARTS_OF_MORE: [&str; 4] = ["bcache", "ceph_bluestore", "DM_snapshot_cow", "drbd"];

/// So deep, disks can lie on top of each other. Only a circle has more.
const DEEP: usize = 16;

pub fn list(own: &[PathBuf]) -> Result<RealDisks, String> {
    list_in(Path::new("/"), own)
}

/// Where a disk and everything on it is mounted now
pub fn places(name: &str) -> Result<Vec<String>, String> {
    places_in(Path::new("/"), name)
}

pub fn places_in(root: &Path, name: &str) -> Result<Vec<String>, String> {
    Sys::new(root)?.places(name)
}

/// Unmounts everything on a disk, but never by force and without asking for a password.
/// Linux refuses it while a program uses a file there.
pub fn unmount(name: &str) -> Result<(), String> {
    unmount_in(Path::new("/"), name, &mut |part| {
        // With its path, so that no other program can take its place
        let mut command = Command::new("/usr/bin/udisksctl");
        command.args(["unmount", "--no-user-interaction", "--block-device"]);
        let output = command.arg(format!("/dev/{part}")).env("LC_ALL", "C");
        let output = output.stdin(Stdio::null()).output();
        let output = output.map_err(|error| format!("cannot start udisksctl: {error}"))?;
        let text = String::from_utf8_lossy(&output.stderr);
        let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
        output.status.success().then_some(()).ok_or(harmless(&text))
    })
}

/// `one` unmounts a single disk or partition, once.
fn unmount_in(
    root: &Path,
    name: &str,
    one: &mut dyn FnMut(&str) -> Result<(), String>,
) -> Result<(), String> {
    let sys = Sys::new(root)?;
    let disk = sys.block(name).ok_or("the disk is not there any more")?;
    let mut result = Ok(());
    // What was mounted last may lie on what was there before.
    for mount in sys.mounts()?.iter().rev() {
        if let Some(block) = sys.block_with(mount)
            && (block == disk || block.parent() == Some(&disk))
        {
            // The others are tried, too, so that at most the busy ones are left.
            result = result.and(one(&last(&block)));
        }
    }
    result
}

/// The files and disks in the table of what Linux uses as memory
fn swap_files(table: &[u8]) -> impl Iterator<Item = &[u8]> {
    let lines = table.split(|byte| *byte == b'\n').skip(1);
    let files = lines.filter_map(|line| line.split(|byte| byte.is_ascii_whitespace()).next());
    files.filter(|file| !file.is_empty())
}

/// `root` has the folders `sys` and `proc`. An error means that the whole list is not to
/// be trusted.
pub fn list_in(root: &Path, own: &[PathBuf]) -> Result<RealDisks, String> {
    let sys = Sys::new(root)?;
    // Disks come and go meanwhile. Everything has to be of the same time.
    for _ in 0..5 {
        let before = sys.now()?;
        let disks = sys.list(own);
        if sys.now()? == before {
            return disks;
        }
    }
    Err("the disks of this computer change all the time".into())
}

fn strange(what: &str) -> String {
    format!("Linux tells something strange about it ({what})")
}

fn shown(place: &Path) -> String {
    harmless(&place.to_string_lossy())
}

/// What a file says. Names in it can be anything.
fn text(folder: &Path, name: &str) -> Result<String, String> {
    let bytes = fs::read(folder.join(name)).map_err(|_| strange(name))?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

fn number(folder: &Path, name: &str) -> Result<u64, String> {
    text(folder, name)?.parse().map_err(|_| strange(name))
}

/// Several files as one name. It is only for people, so none of them has to be there.
fn name(folder: &Path, files: &[&str]) -> String {
    let parts = files
        .iter()
        .map(|file| text(folder, file).unwrap_or_default());
    harmless(&parts.collect::<Vec<_>>().join(" "))
}

/// The number of a disk or partition, as in its file `dev`
fn device(text: &str) -> Option<(u32, u32)> {
    let (major, minor) = text.split_once(':')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

fn last(path: &Path) -> String {
    let name = path.file_name().unwrap_or_default();
    name.to_string_lossy().into_owned()
}

/// The real places of everything in a folder, sorted. None if it is not there
fn entries(folder: &Path) -> io::Result<Option<Vec<PathBuf>>> {
    let entries = match fs::read_dir(folder) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        entries => entries?,
    };
    let mut found = vec![];
    for entry in entries {
        found.push(entry?.path().canonicalize()?);
    }
    found.sort();
    Ok(Some(found))
}

/// What hangs on what, in the files of the kernel
struct Sys {
    /// Without links in it
    root: PathBuf,
}

/// Folders of whole disks
type Disks = BTreeSet<PathBuf>;

impl Sys {
    fn new(root: &Path) -> Result<Self, String> {
        let root = root.canonicalize();
        let root = root.map_err(|error| format!("cannot ask for the disks: {error}"))?;
        Ok(Self { root })
    }

    /// Something that changes with the disks and what is mounted
    fn now(&self) -> Result<Vec<Vec<u8>>, String> {
        let read = |path: &str| fs::read(self.root.join(path)).unwrap_or_default();
        let mut now = vec![read("proc/self/mountinfo")];
        // Not how much of them is in use, which can change all the time
        now.extend(swap_files(&read("proc/swaps")).map(<[u8]>::to_vec));
        for disk in self.whole()? {
            now.push(disk.to_string_lossy().into_owned().into());
            now.push(text(&disk, "diskseq").unwrap_or_default().into());
        }
        Ok(now)
    }

    /// All that Linux calls a disk, also made-up ones
    fn whole(&self) -> Result<Vec<PathBuf>, String> {
        let disks = entries(&self.root.join("sys/block"));
        let disks = disks.map_err(|error| format!("cannot ask for the disks: {error}"))?;
        disks.ok_or_else(|| "Linux does not tell which disks there are".into())
    }

    /// The folder of a disk or partition with this name. Linux writes a slash in it
    /// as an exclamation mark.
    fn block(&self, name: &str) -> Option<PathBuf> {
        let name = name.replace('/', "!");
        let folder = self.root.join("sys/class/block").join(name);
        folder.canonicalize().ok()
    }

    /// That of a path below `/dev`
    fn block_of(&self, path: &Path) -> Option<PathBuf> {
        let path = file_of_disk(path.into());
        self.block(path.strip_prefix("/dev").ok()?.to_str()?)
    }

    fn mounts(&self) -> Result<Vec<Mount>, String> {
        let table = fs::read(self.root.join("proc/self/mountinfo"));
        let table = table.map_err(|error| format!("nobody knows what is mounted: {error}"))?;
        let lines = table.split(|byte| *byte == b'\n');
        let mounts = lines.filter(|line| !line.is_empty()).map(Mount::parse);
        let mounts: Option<Vec<_>> = mounts.collect();
        mounts.ok_or_else(|| "nobody understands what is mounted".into())
    }

    /// Where a disk and everything on it is mounted
    fn places(&self, name: &str) -> Result<Vec<String>, String> {
        let disk = self.block(name).ok_or("the disk is not there any more")?;
        let mut places = vec![];
        for mount in self.mounts()? {
            if self.disks_of(&mount)?.contains(&disk) {
                places.push(shown(&mount.place));
            }
        }
        Ok(places)
    }

    /// The disk, partition or volume that is mounted there. None if nobody finds one; see
    /// [`Self::disks_of`]
    fn block_with(&self, mount: &Mount) -> Option<PathBuf> {
        // Some kinds of file system have a number of their own, and only the source
        // tells where they are.
        if mount.number.starts_with("0:") {
            self.block_of(&mount.source)
        } else {
            let numbers = self.root.join("sys/dev/block");
            numbers.join(&mount.number).canonicalize().ok()
        }
    }

    /// The disks that something mounted lies on. None for networks and for what is only in
    /// memory, and for a disk with a number of its own that is pulled out already
    fn disks_of(&self, mount: &Mount) -> Result<Disks, String> {
        let mut disks = Disks::new();
        self.go_below(mount, DEEP, &mut disks)?;
        Ok(disks)
    }

    fn go_below(&self, mount: &Mount, deep: usize, disks: &mut Disks) -> Result<(), String> {
        if let Some(block) = self.block_with(mount) {
            return self.go_down(&block, deep, disks);
        }
        if !mount.number.starts_with("0:") {
            return Ok(());
        }
        // The bcachefs names all of its disks at once.
        let source = mount.source.to_string_lossy();
        let unknown = |path| format!("nobody knows what {} is", shown(path));
        if source.contains(":/dev/") {
            for path in source.split(':').map(Path::new) {
                let block = self.block_of(path).ok_or_else(|| unknown(path))?;
                self.go_down(&block, deep, disks)?;
            }
        } else if mount.source.starts_with("/dev") {
            // Such as `/dev/fuse`, which is there, but no disk
            let kind = fs::metadata(&mount.source).map(|metadata| metadata.file_type());
            if !kind.is_ok_and(|kind| !kind.is_block_device()) {
                return Err(unknown(&mount.source));
            }
        }
        Ok(())
    }

    /// The disks that a disk, partition or volume really lies on
    fn down(&self, block: &Path) -> Result<Disks, String> {
        let mut disks = Disks::new();
        self.go_down(block, DEEP, &mut disks)?;
        Ok(disks)
    }

    fn go_down(&self, block: &Path, deep: usize, disks: &mut Disks) -> Result<(), String> {
        let unknown = |_| format!("nobody knows what {} is made of", last(block));
        if deep == 0 {
            return Err(format!("nobody knows what {} is made of", last(block)));
        }
        // A file system that lies on several disks at once
        for part in [block.to_path_buf()]
            .into_iter()
            .chain(self.brothers(block)?)
        {
            let below = entries(&part.join("slaves")).map_err(unknown)?;
            let below = below.unwrap_or_default();
            for part in &below {
                self.go_down(part, deep - 1, disks)?;
            }
            if below.is_empty() {
                let is_part = part.join("partition").exists();
                let whole = part.parent().filter(|_| is_part).unwrap_or(&part);
                match file_behind(whole).map_err(unknown)? {
                    Some(file) => self.go_behind(&file, deep - 1, disks)?,
                    None => _ = disks.insert(whole.into()),
                }
            }
        }
        Ok(())
    }

    /// The disks with the file behind a loop device, which can be a disk itself. The kernel
    /// names nothing of that as its holder.
    fn go_behind(&self, file: &Path, deep: usize, disks: &mut Disks) -> Result<(), String> {
        if let Some(block) = self.block_of(file) {
            return self.go_down(&block, deep, disks);
        }
        let mounts = self.mounts()?;
        let (real, mount) = mount_with(file, &mounts)?;
        // The name of a disk that is gone. But files can be in `/dev/shm`.
        let is_in_memory = mount.place.starts_with("/dev") && mount.place != Path::new("/dev");
        if file.starts_with("/dev") && !is_in_memory {
            return Err(format!("nobody knows what {} is", shown(file)));
        }
        let before = disks.len();
        self.go_below(mount, deep, disks)?;
        if disks.len() == before && mount.source.starts_with("/dev") {
            return Err(format!("nobody knows on which disk {} is", shown(&real)));
        }
        Ok(())
    }

    /// The disks from which this computer has made others with a loop device, also if
    /// nobody uses those now
    fn looped(&self) -> Result<Disks, String> {
        let unknown = |_| "nobody knows what is behind a loop device".to_string();
        let mut disks = Disks::new();
        for disk in self.whole()? {
            if let Some(file) = file_behind(&disk).map_err(unknown)? {
                self.go_behind(&file, DEEP, &mut disks)?;
            }
        }
        Ok(disks)
    }

    /// Whether the kernel has a file system of this disk or partition in use, whoever has
    /// mounted it: another user, a service or a container. Some kinds have a folder with
    /// this name. Of the others, such as FAT and HFS+, nobody can say it.
    fn is_active(&self, part: &Path) -> Result<bool, String> {
        let unknown = |_| "nobody knows which file systems are in use".to_string();
        for kinds in ["sys/fs", "proc/fs"] {
            let kinds = match fs::read_dir(self.root.join(kinds)) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
                kinds => kinds.map_err(unknown)?,
            };
            for kind in kinds {
                let kind = kind.map_err(unknown)?.path();
                if kind.join(part.file_name().unwrap_or_default()).exists() {
                    return Ok(true);
                }
            }
        }
        let all = self.btrfs().map_err(unknown)?;
        Ok(all.iter().flatten().any(|disk| disk == part))
    }

    /// What udev has found on a disk or partition. Nothing if it has not looked yet, or if
    /// there is no udev
    fn contents(&self, part: &Path) -> Result<Option<String>, String> {
        let file = format!("run/udev/data/b{}", text(part, "dev")?);
        let about = match fs::read(self.root.join(file)) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            about => about.map_err(|_| "nobody knows what udev has found on it")?,
        };
        let about = String::from_utf8_lossy(&about);
        let kind = about
            .lines()
            .find_map(|line| line.strip_prefix("E:ID_FS_TYPE="));
        Ok(kind.map(harmless))
    }

    /// The other disks and partitions of the same btrfs, which tells only one of them
    /// when it is mounted
    fn brothers(&self, block: &Path) -> Result<Vec<PathBuf>, String> {
        let all = self.btrfs();
        let all = all.map_err(|_| "nobody knows on which disks btrfs is".to_string())?;
        let own = all
            .into_iter()
            .filter(|disks| disks.iter().any(|disk| disk == block));
        Ok(own.flatten().filter(|disk| disk != block).collect())
    }

    /// The disks and partitions of each btrfs that is in use
    fn btrfs(&self) -> io::Result<Vec<Vec<PathBuf>>> {
        let systems = match fs::read_dir(self.root.join("sys/fs/btrfs")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
            systems => systems?,
        };
        systems
            .map(|system| Ok(entries(&system?.path().join("devices"))?.unwrap_or_default()))
            .collect()
    }

    /// The disks that this computer started from. Whoever does not find them has not
    /// understood the list.
    fn started_from(&self, mounts: &[Mount]) -> Result<Disks, String> {
        let unknown = || "nobody knows which disk this computer started from".to_string();
        let mut disks = Disks::new();
        for mount in mounts.iter().filter(|mount| mount.place == Path::new("/")) {
            let found = self.disks_of(mount)?;
            if found.is_empty() {
                return Err(unknown());
            }
            disks.extend(found);
        }
        if disks.is_empty() || disks.iter().any(|disk| self.is_made_up(disk)) {
            return Err(unknown());
        }
        Ok(disks)
    }

    /// Whether Linux has made it out of something else
    fn is_made_up(&self, disk: &Path) -> bool {
        let rest = disk.strip_prefix(self.root.join("sys/devices/virtual"));
        // It puts disks with several ways to them there, although they are real.
        rest.is_ok_and(|rest| !rest.starts_with("nvme-subsystem"))
    }

    /// The disks that a file or folder is on, or would be
    fn disks_with(&self, place: &Path, mounts: &[Mount]) -> Result<Disks, String> {
        let (real, mount) = mount_with(place, mounts)?;
        let disks = self.disks_of(mount)?;
        if disks.is_empty() && mount.source.starts_with("/dev") {
            return Err(format!("nobody knows on which disk {} is", shown(&real)));
        }
        Ok(disks)
    }

    /// The disks with memory that Linux has put away
    fn swapped_to(&self, mounts: &[Mount]) -> Result<Disks, String> {
        let unknown = "nobody knows which disks this computer uses as memory";
        let table = match fs::read(self.root.join("proc/swaps")) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Disks::new()),
            table => table.map_err(|_| unknown)?,
        };
        let mut disks = Disks::new();
        for file in swap_files(&table) {
            let file = PathBuf::from(OsString::from_vec(plain(file)));
            disks.extend(if file.starts_with("/dev") {
                self.down(&self.block_of(&file).ok_or(unknown)?)?
            } else {
                self.disks_with(&file, mounts)?
            });
        }
        Ok(disks)
    }

    fn uses_zfs(&self) -> bool {
        let is_there =
            |entry: io::Result<fs::DirEntry>| entry.is_ok_and(|entry| entry.path().is_dir());
        let pools = fs::read_dir(self.root.join("proc/spl/kstat/zfs"));
        pools.is_ok_and(|mut pools| pools.any(is_there))
    }

    fn list(&self, own: &[PathBuf]) -> Result<RealDisks, String> {
        let mounts = self.mounts()?;
        let started_from = self.started_from(&mounts)?;
        let swapped_to = self.swapped_to(&mounts)?;
        let looped = self.looped()?;
        let mut is_own = Disks::new();
        for place in own {
            is_own.extend(self.disks_with(place, &mounts)?);
        }
        let mut used = vec![];
        for mount in &mounts {
            used.push((self.disks_of(mount)?, mount));
        }
        let uses_zfs = self.uses_zfs();

        let mut disks = RealDisks::default();
        for disk in self.whole()? {
            // Linux keeps some places for images free, which are no news.
            if self.is_made_up(&disk) && number(&disk, "size") == Ok(0) {
                continue;
            }
            let places = used.iter().filter(|(disks, _)| disks.contains(&disk));
            let places: Vec<_> = places.map(|(_, mount)| mount.place.as_path()).collect();
            // These two first: whatever else is said of the disk, it is out.
            let judgement = if started_from.contains(&disk) {
                Err("this computer started from it".into())
            } else if swapped_to.contains(&disk) {
                Err("this computer uses it as memory".into())
            } else if uses_zfs {
                Err("this computer uses ZFS, which does not say on which disks".into())
            } else if is_own.contains(&disk) {
                Err("files of vBlub, of its machines or of your own folder are on it".into())
            } else if looped.contains(&disk) {
                Err("this computer has made another disk from it, or from a file on it".into())
            } else {
                self.judge(&disk, &places, &mounts)
            };
            match judgement {
                Ok(disk) => disks.offered.push(disk),
                Err(why) => disks.refused.push(Refused {
                    name: harmless(&last(&disk)),
                    model: model(&disk),
                    why,
                }),
            }
        }
        Ok(disks)
    }

    /// Whether a machine may get a disk. Each thing has to be as expected: what is
    /// missing or unknown is a no.
    fn judge(&self, disk: &Path, places: &[&Path], mounts: &[Mount]) -> Result<RealDisk, String> {
        if self.is_made_up(disk) {
            return Err("it is made of files, of memory or of other disks".into());
        }
        let (bus, plugged) = connection(disk)?;
        match text(disk, "device/type")?.as_str() {
            // Disks, and those that know only a part of the orders
            "0" | "14" if bus != CARD => {}
            "SD" if bus == CARD => {}
            _ => return Err("it is no hard disk, stick or card".into()),
        }
        let name = last(disk);
        // Whoever opens it finds it below `/dev` by this name.
        if !name.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return Err(strange("name"));
        }
        // Older ones cannot say it.
        if text(disk, "hidden").is_ok_and(|hidden| hidden != "0") {
            return Err(strange("hidden"));
        }
        // Linux counts in these, whatever the disk has.
        let size = number(disk, "size")?.checked_mul(512);
        let size = size.ok_or_else(|| strange("size"))?;
        if size == 0 {
            return Err("no disk or card is in it".into());
        }
        if number(disk, "queue/logical_block_size")? != SECTOR {
            return Err("its sectors do not have 512 bytes, as those of old Macs do".into());
        }

        let mut parts = vec![];
        for entry in fs::read_dir(disk).map_err(|_| strange("partitions"))? {
            let path = entry.map_err(|_| strange("partitions"))?.path();
            if path.join("partition").exists() {
                parts.push((number(&path, "partition")?, path));
            }
        }
        parts.sort();
        let parts = parts.into_iter().map(|(_, path)| path);
        let parts: Vec<_> = parts.collect();
        for part in parts.iter().map(PathBuf::as_path).chain([disk]) {
            let holders = entries(&part.join("holders")).map_err(|_| strange("holders"))?;
            if !holders.ok_or_else(|| strange("holders"))?.is_empty() {
                return Err("this computer has made another disk from it".into());
            }
            if !self.brothers(part)?.is_empty() {
                return Err("it belongs to a file system on several disks".into());
            }
            let kind = self.contents(part)?.unwrap_or_default();
            if kind.ends_with("_member") || PARTS_OF_MORE.contains(&&*kind) {
                return Err(format!("it is only a part of something larger ({kind})"));
            }
            let is_own = |mount| self.block_with(mount).is_some_and(|block| block == part);
            if self.is_active(part)? && !mounts.iter().any(is_own) {
                return Err("another program of this computer has mounted it for itself".into());
            }
        }
        let mut mounted = vec![];
        for place in places {
            // The folder itself is not a place for people.
            let is_for_people =
                |start: &&str| place.starts_with(start) && *place != Path::new(start);
            if !FOR_PEOPLE.iter().any(is_for_people) {
                return Err(format!("this computer needs it as {}", shown(place)));
            }
            mounted.push(shown(place));
        }
        let device = device(&text(disk, "dev")?).ok_or_else(|| strange("dev"))?;
        let serial = plugged.join("serial");
        let serial = fs::read(serial).ok();
        let serial = serial.map(|text| harmless(&String::from_utf8_lossy(&text)));
        Ok(RealDisk {
            name,
            // Linux counts everything that is plugged in or put into a reader.
            plugged_in: number(disk, "diskseq")?,
            device,
            model: model(disk),
            serial: serial.filter(|serial| !serial.is_empty()),
            size,
            bus,
            partitions: parts.iter().map(|part| label(part)).collect(),
            mounted,
        })
    }
}

/// The file or disk behind a loop device. None if this is no such device, or a free one
fn file_behind(block: &Path) -> io::Result<Option<PathBuf>> {
    match fs::read(block.join("loop/backing_file")) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        file => {
            let mut file = file?;
            file.pop_if(|last| *last == b'\n');
            Ok(Some(OsString::from_vec(file).into()))
        }
    }
}

/// Where a file or folder really is, or would be, and what is mounted there
fn mount_with<'a>(place: &Path, mounts: &'a [Mount]) -> Result<(PathBuf, &'a Mount), String> {
    let unknown = || format!("nobody knows on which disk {} is", shown(place));
    // What is not there yet comes into the folder that is.
    let mut real = Err(io::ErrorKind::NotFound.into());
    for place in place.ancestors() {
        real = place.canonicalize();
        let is_missing = |error: &io::Error| {
            matches!(
                error.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            )
        };
        if !real.as_ref().is_err_and(is_missing) {
            break;
        }
    }
    let real = real.map_err(|_| unknown())?;
    // The last one of the same place covers the others.
    let around = mounts.iter().filter(|mount| real.starts_with(&mount.place));
    let mount = around.max_by_key(|mount| mount.place.components().count());
    Ok((real, mount.ok_or_else(unknown)?))
}

const CARD: &str = "Secure Digital";

/// How a disk is connected, if that is certainly no part of this computer, and the
/// folder of what is plugged in: the adapter or the card
fn connection(disk: &Path) -> Result<(&'static str, PathBuf), String> {
    let device = disk.join("device").canonicalize();
    let device = device.map_err(|_| strange("device"))?;
    for folder in device.ancestors() {
        let kind = fs::read_link(folder.join("subsystem"));
        let kind = kind.map(|link| last(&link)).unwrap_or_default();
        match kind.as_str() {
            // The disk itself, and folders that only sort it
            "" | "scsi" => {}
            "usb" => {
                let plugged = folder
                    .ancestors()
                    .find(|path| path.join("idVendor").exists());
                let plugged = plugged.ok_or_else(|| strange("USB"))?;
                return match is_built_in(plugged)? {
                    Some(false) => Ok(("USB", plugged.into())),
                    Some(true) => Err("it is inside of this computer".into()),
                    None => Err("Linux does not say whether it is inside of this computer".into()),
                };
            }
            "firewire" => return Ok(("FireWire", folder.into())),
            "mmc" => return Ok((CARD, folder.into())),
            _ => return Err("it is inside of this computer, or connected like one that is".into()),
        }
    }
    Err("Linux does not say how it is connected".into())
}

/// Nothing if nobody knows. What is plugged into a hub is like the hub, unless the hub
/// knows better.
fn is_built_in(plugged: &Path) -> Result<Option<bool>, String> {
    for folder in plugged.ancestors() {
        if !folder.join("idVendor").exists() {
            break;
        }
        match text(folder, "removable")?.as_str() {
            "removable" => return Ok(Some(false)),
            "fixed" => return Ok(Some(true)),
            _ => {}
        }
    }
    Ok(None)
}

/// Maker and model, or the name of a card
fn model(disk: &Path) -> String {
    let device = disk.join("device");
    match name(&device, &["vendor", "model"]) {
        none if none.is_empty() => name(&device, &["name"]),
        name => name,
    }
}

/// The name that somebody gave to a partition, or that of Linux
fn label(part: &Path) -> String {
    let about = text(part, "uevent").unwrap_or_default();
    let label = about
        .lines()
        .find_map(|line| line.strip_prefix("PARTNAME="));
    let label = label.map(harmless).filter(|label| !label.is_empty());
    label.unwrap_or_else(|| harmless(&last(part)))
}

#[cfg(test)]
pub mod tests;
