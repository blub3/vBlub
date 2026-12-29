//! Where the owner's old versions go, and how much a guest may write.
//!
//! They lie in the shared folder itself, because files can change places only on
//! the same disk: `.vblub-kept/DATE MACHINE/Letters/Text.txt`. Nothing of the owner's is
//! ever cleaned up here. The files that a guest is still writing are in the same place, so
//! that one step can turn the new version into the old one. They have names of their own,
//! such as `Text (from MACHINE, 3).txt`, and the old version leaves that name at once:
//! the owner can clean up at any time, and `rm` or a file manager removes by names that
//! it has read before.

use super::{
    Error, Found, KeptFiles, MAX_KEPT, NoWriting, Result, Space, calls, error, is_same_disk, space,
    writing::stamp,
};
use cap_fs_ext::DirExt;
use cap_std::fs::Dir;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::File,
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::PathBuf,
    time::{Duration, Instant, SystemTime},
};

/// How much a guest may write, in one place
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// Bytes in the folder for old versions, over all runs
    pub kept: u64,
    /// Bytes that one run of a machine writes
    pub written: u64,
    /// Bytes that stay free on the disk
    pub free: u64,
    /// Files and folders that one run makes
    pub created: usize,
}

pub const LIMITS: Limits = Limits {
    kept: MAX_KEPT,
    written: 20 << 30,
    free: 5 << 30,
    created: 100_000,
};

const NAME: &str = ".vblub-kept";
/// Only the owner looks into it, whoever may read the shared folder.
const MODE: u32 = 0o700;
/// What an empty file or a folder counts, so that many of them count, too
const EACH: u64 = 4096;
/// More than this is not counted at the start; then nobody writes.
const MAX_COUNTED: usize = 1_000_000;
const MAX_COUNTED_DEPTH: usize = 100;
/// The owner can have emptied it. If it is full, look again, but not all the time.
const LOOK_AGAIN: Duration = Duration::from_secs(10);
/// The longest name that is made here: less than disks allow, with room for "._"
const MAX_HOST_NAME: usize = 240;
/// So many old versions of one file, each with a number
const MAX_VERSIONS: usize = 10_000;

/// What a file counts among the kept
pub fn cost(length: u64) -> u64 {
    length.saturating_add(EACH)
}

pub struct Kept {
    /// The folder itself, so that the guest does not see it under another name. More
    /// than one if the owner has moved it and there is a new one.
    found: Vec<Found>,
    /// Where each folder is that was made or used in there, by its device and number
    ways: BTreeMap<(u64, u64), Vec<OsString>>,
    /// The machine's name, as a part of a file's name
    machine: String,
    limits: Limits,
    /// What is in there now, with the files that the guest is writing
    used: u64,
    /// What comes in when files that are being written are finished
    promised: u64,
    written: u64,
    created: usize,
    looked: Instant,
    /// How many names were given to files of the guest
    given: usize,
    /// Who runs vBlub, as the owner of what it makes
    user: u32,
}

/// Something without the characters that part folders or hide a file
fn plain_name(name: &str) -> String {
    let good = |one: char| match one {
        '/' | ':' | '\\' => '-',
        one if one.is_control() => '-',
        one => one,
    };
    let name: String = name.chars().map(good).collect();
    let name = name.trim_matches([' ', '.']);
    let name = &name[..name.floor_char_boundary(60)];
    match name.trim_end_matches([' ', '.']) {
        "" => "a machine".into(),
        name => name.into(),
    }
}

/// The day in Greenwich as year-month-day. Dates of the calendar repeat after 400
/// years, which begin in March here, so that the odd day is the last one.
fn date(time: SystemTime) -> String {
    let seconds = time.duration_since(SystemTime::UNIX_EPOCH);
    let days = seconds.map_or(0, |time| time.as_secs() / 86_400) + 719_468;
    let (era, day) = (days / 146_097, days % 146_097);
    let year = (day - day / 1460 + day / 36_524 - day / 146_096) / 365;
    let day = day - (365 * year + year / 4 - year / 100);
    let month = (5 * day + 2) / 153;
    let day = day - (153 * month + 2) / 5 + 1;
    let month = if month < 10 { month + 3 } else { month - 9 };
    let year = era * 400 + year + u64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}")
}

/// Puts something behind a name, but before its ending, and makes it short enough.
pub fn with_addition(name: &OsStr, addition: &str) -> OsString {
    let bytes = name.as_bytes();
    let dot = bytes.iter().rposition(|byte| *byte == b'.');
    let dot = dot.filter(|dot| *dot > 0 && bytes.len() - dot <= 20);
    let (start, ending) = bytes.split_at(dot.unwrap_or(bytes.len()));
    let most = MAX_HOST_NAME - ending.len() - addition.len().min(200);
    let start = match std::str::from_utf8(start) {
        Ok(start) => &start.as_bytes()[..start.floor_char_boundary(most)],
        Err(_) => &start[..start.len().min(most)],
    };
    OsString::from_vec([start, addition.as_bytes(), ending].concat())
}

/// The name of the second part of a file
pub fn beside(name: &OsStr) -> OsString {
    let mut beside = OsString::from("._");
    beside.push(name);
    beside
}

pub fn is_there(folder: &Dir, name: &OsStr) -> Result<bool> {
    match folder.symlink_metadata(name).map_err(error) {
        Ok(_) => Ok(true),
        Err(Error::NotFound) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Its device and number
pub fn number_of(folder: &Dir) -> Result<(u64, u64)> {
    use cap_fs_ext::MetadataExt;
    let metadata = folder.dir_metadata().map_err(error)?;
    Ok((metadata.dev(), metadata.ino()))
}

/// Makes a folder where nothing is. False: somebody was faster.
fn make(folder: &Dir, name: &OsStr) -> Result<bool> {
    match calls::create_folder((folder, name), MODE).map_err(error) {
        // Whatever is written below must not get lost with it.
        Ok(()) => calls::sync_folder(folder).map_err(error).map(|()| true),
        Err(Error::Exists) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Goes into a folder. None: something else is there.
fn enter(folder: &Dir, name: &OsStr) -> Result<Option<Dir>> {
    let metadata = folder.symlink_metadata(name).map_err(error)?;
    if !metadata.is_dir() {
        return Ok(None);
    }
    let inner = folder.open_dir_nofollow(name).map_err(error)?;
    Ok(is_same_disk(folder, &inner)?.then_some(inner))
}

/// Whether only the own user can open it. Somebody else on this computer can have made it
/// before, to read the old versions later. The bits of the group also show whether there
/// are rights for single persons.
fn is_private(folder: &Dir, user: u32) -> Result<bool> {
    use cap_std::fs::MetadataExt;
    let metadata = folder.dir_metadata().map_err(error)?;
    Ok(metadata.uid() == user && metadata.mode() & 0o077 == 0)
}

#[derive(Default)]
struct Count {
    all: usize,
    files: usize,
}

/// Counts everything in a folder.
fn measure(folder: &Dir, count: &mut Count, depth: usize) -> Result<u64> {
    let mut sum = 0_u64;
    for entry in folder.entries().map_err(error)? {
        let name = entry.map_err(error)?.file_name();
        count.all += 1;
        if count.all > MAX_COUNTED || depth > MAX_COUNTED_DEPTH {
            return Err(Error::Full);
        }
        // The owner can empty it at the same time.
        let metadata = match folder.symlink_metadata(&name).map_err(error) {
            Err(Error::NotFound) => continue,
            metadata => metadata?,
        };
        let inner = if metadata.is_dir() {
            let inner = folder.open_dir_nofollow(&name).map_err(error)?;
            measure(&inner, count, depth + 1)?
        } else {
            count.files += 1;
            metadata.len()
        };
        sum = sum.saturating_add(cost(inner));
    }
    Ok(sum)
}

/// What is kept in a shared folder, for the owner, whether a guest writes or not. Nothing
/// if there is no such folder.
pub fn look(root: &Dir) -> Result<KeptFiles> {
    let name = OsStr::new(NAME);
    if !is_there(root, name)? {
        return Ok(KeptFiles::default());
    }
    let mut count = Count::default();
    let folder = enter(root, name)?.ok_or(Error::WrongKind)?;
    let bytes = measure(&folder, &mut count, 0)?;
    let files = count.files;
    Ok(KeptFiles { files, bytes })
}

/// Removes them for good. Something of somebody else in this place stays.
pub fn empty(root: &Dir) -> Result<()> {
    let name = OsStr::new(NAME);
    if !is_there(root, name)? {
        return Ok(());
    }
    let folder = enter(root, name)?.ok_or(Error::WrongKind)?;
    if !is_private(&folder, rustix::process::geteuid().as_raw())? {
        return Err(Error::Denied);
    }
    // It follows no links.
    root.remove_dir_all(name).map_err(error)
}

impl Kept {
    /// Opens or makes the folder in `root`, and tries what everything relies on.
    pub fn new(root: &Dir, machine: &str, limits: Limits) -> std::result::Result<Self, NoWriting> {
        let failed = |error| match error {
            Error::Denied => NoWriting::Failed(std::io::ErrorKind::PermissionDenied.into()),
            Error::Full => NoWriting::Failed(std::io::ErrorKind::StorageFull.into()),
            _ => NoWriting::Failed(std::io::Error::other("the disk has a fault")),
        };
        let name = OsStr::new(NAME);
        if !is_there(root, name).map_err(failed)? {
            make(root, name).map_err(failed)?;
        }
        let folder = enter(root, name).map_err(failed)?;
        let folder = folder.ok_or(NoWriting::NoKeeping)?;
        let metadata = folder.dir_metadata().map_err(NoWriting::Failed)?;
        let found = Found::of(&metadata).ok_or(NoWriting::NoKeeping)?;
        let user = try_disk(root, &folder)?;
        if !is_private(&folder, user).map_err(failed)? {
            return Err(NoWriting::NotPrivate);
        }
        let used = measure(&folder, &mut Count::default(), 0).map_err(|_| NoWriting::NoKeeping)?;
        Ok(Self {
            found: vec![found],
            ways: BTreeMap::new(),
            machine: plain_name(machine),
            limits,
            used,
            promised: 0,
            written: 0,
            created: 0,
            looked: Instant::now(),
            given: 0,
            user,
        })
    }

    pub fn user(&self) -> u32 {
        self.user
    }

    pub fn is_it(&self, found: &Found) -> bool {
        self.found.iter().any(|kept| kept.is_same(found))
    }

    /// The name for the guest's version when the owner has changed the file, too
    pub fn guests_name(&self, name: &OsStr, number: usize) -> OsString {
        let machine = &self.machine;
        let addition = match number {
            1 => format!(" (from {machine})"),
            number => format!(" (from {machine}) {number}"),
        };
        with_addition(name, &addition)
    }

    /// A name among the kept for what the guest itself writes. Nothing gets it a second
    /// time in this run, and the owner's versions never stay under one: whoever has
    /// listed it and removes it later removes nothing else.
    pub fn passing_name(&mut self, folder: &Dir, name: &OsStr) -> Result<OsString> {
        for _ in 0..MAX_VERSIONS {
            self.given += 1;
            let addition = format!(" (from {}, {})", self.machine, self.given);
            let name = with_addition(name, &addition);
            if is_free(folder, &name)? {
                return Ok(name);
            }
        }
        Err(Error::Full)
    }

    /// The folder in which something is kept that was in `way`. It goes there step
    /// by step from the shared one each time, and never through a link.
    pub fn folder(&mut self, root: &Dir, way: &[OsString]) -> Result<Dir> {
        let kept = self.go_into(root, root, OsStr::new(NAME))?;
        let kept = kept.ok_or(Error::Broken)?;
        let found = Found::of(&kept.dir_metadata().map_err(error)?).ok_or(Error::Broken)?;
        if !self.is_it(&found) {
            self.found.push(found);
        }
        let day = format!("{} {}", date(SystemTime::now()), self.machine);
        let mut folder = kept;
        let mut names_there = Vec::new();
        for step in std::iter::once(&OsString::from(day)).chain(way) {
            // A file can have the name since the folder was a file, or somebody else made it.
            let mut names = (1..=MAX_VERSIONS).map(|number| version(step, number));
            folder = loop {
                let name = names.next().ok_or(Error::Broken)?;
                if let Some(next) = self.go_into(root, &folder, &name)? {
                    names_there.push(name);
                    break next;
                }
            };
        }
        self.ways.insert(number_of(&folder)?, names_there);
        Ok(folder)
    }

    /// Whether a folder from [`Self::folder`] is still where it was. It stays open when
    /// the owner moves it away, and an old version must not follow it, such as into the
    /// trash.
    pub fn is_home(&self, root: &Dir, folder: &Dir) -> bool {
        // It is open, so no other one can have its number.
        let there = number_of(folder).and_then(|number| self.again(root, number));
        there.is_ok()
    }

    /// The path from the shared folder to something in a folder from [`Self::folder`]
    pub fn path(&self, folder: (u64, u64), name: &OsStr) -> Option<PathBuf> {
        let mut path = PathBuf::from(NAME);
        path.extend(self.ways.get(&folder)?);
        path.push(name);
        Some(path)
    }

    /// Goes once more to a folder from [`Self::folder`], if it is still there.
    pub fn again(&self, root: &Dir, number: (u64, u64)) -> Result<Dir> {
        let way = self.ways.get(&number).ok_or(Error::NotFound)?;
        let mut there = enter(root, OsStr::new(NAME))?.ok_or(Error::NotFound)?;
        for name in way {
            there = enter(&there, name)?.ok_or(Error::NotFound)?;
        }
        let is_it = number_of(&there)? == number;
        is_it.then_some(there).ok_or(Error::NotFound)
    }

    /// A folder from [`Self::folder`] for a version of the owner, or a new one if somebody
    /// has removed it or moved it away. No limit of the guest holds for that.
    pub fn once_more(&mut self, root: &Dir, folder: &Dir) -> Result<Dir> {
        const NONE: Limits = Limits {
            kept: u64::MAX,
            written: u64::MAX,
            free: 0,
            created: usize::MAX,
        };
        let number = number_of(folder)?;
        if let Ok(there) = self.again(root, number) {
            return Ok(there);
        }
        // The first one is the day.
        let way = self.ways.get(&number).and_then(|way| way.get(1..));
        let way = way.ok_or(Error::Broken)?.to_vec();
        let limits = std::mem::replace(&mut self.limits, NONE);
        let made = self.folder(root, &way);
        self.limits = limits;
        made
    }

    /// Goes into a folder of the kept ones, which is made if nothing is there. A guest
    /// can give the way to a file new names without end, so each folder counts like a
    /// file. None: something else is there, or others can open it.
    fn go_into(&mut self, root: &Dir, folder: &Dir, name: &OsStr) -> Result<Option<Dir>> {
        if !is_there(folder, name)? {
            self.check_new(root)?;
            self.grow(root, cost(0))?;
            match make(folder, name) {
                Ok(true) => self.count_new(),
                Ok(false) => self.shrink(cost(0)),
                Err(error) => {
                    self.shrink(cost(0));
                    return Err(error);
                }
            }
        }
        let inner = enter(folder, name)?;
        let is_good = inner.as_ref().map(|inner| is_private(inner, self.user));
        Ok(inner.filter(|_| matches!(is_good, Some(Ok(true)))))
    }

    /// The room that is left for the guest
    pub fn space(&self, disk: Space) -> Space {
        let kept = self.used.saturating_add(self.promised);
        let free = disk.free.saturating_sub(self.limits.free);
        let free = free
            .min(self.limits.written.saturating_sub(self.written))
            .min(self.limits.kept.saturating_sub(kept));
        Space { free, ..disk }
    }

    /// Counts bytes that will be among the kept ones. If there is no room, nothing old
    /// goes away for it.
    fn take(&mut self, root: &Dir, bytes: u64) -> Result<()> {
        let fits = |kept: &Self| {
            let sum = kept.used.saturating_add(kept.promised);
            sum.saturating_add(bytes) <= kept.limits.kept
        };
        if !fits(self) && self.looked.elapsed() >= LOOK_AGAIN {
            self.look_again(root)?;
        }
        fits(self).then_some(()).ok_or(Error::Full)
    }

    fn look_again(&mut self, root: &Dir) -> Result<()> {
        self.looked = Instant::now();
        let name = OsStr::new(NAME);
        self.used = match is_there(root, name)? {
            true => measure(
                &enter(root, name)?.ok_or(Error::Broken)?,
                &mut Count::default(),
                0,
            )?,
            false => 0,
        };
        Ok(())
    }

    /// An old version will come here.
    pub fn promise(&mut self, root: &Dir, bytes: u64) -> Result<()> {
        self.take(root, bytes)?;
        self.promised += bytes;
        Ok(())
    }

    /// It came, or it will not come.
    pub fn end_promise(&mut self, bytes: u64, came: bool) {
        self.promised = self.promised.saturating_sub(bytes);
        if came {
            self.used = self.used.saturating_add(bytes);
        }
    }

    /// Something among the kept grows.
    pub fn grow(&mut self, root: &Dir, bytes: u64) -> Result<()> {
        self.take(root, bytes)?;
        self.used += bytes;
        Ok(())
    }

    /// Something stays there that should have been removed.
    pub fn came(&mut self, bytes: u64) {
        self.used = self.used.saturating_add(bytes);
    }

    /// Something there got shorter, or went to its place.
    pub fn shrink(&mut self, bytes: u64) {
        self.used = self.used.saturating_sub(bytes);
    }

    /// Counts bytes that the guest writes. `disk` are those that need room on the
    /// disk now.
    pub fn write(&mut self, root: &Dir, bytes: u64, disk: u64) -> Result<()> {
        let written = self.written.saturating_add(bytes);
        let needed = self.limits.free.saturating_add(disk);
        if written > self.limits.written || space(root)?.free < needed {
            return Err(Error::Full);
        }
        self.written = written;
        Ok(())
    }

    /// Whether the guest may make one more file or folder
    pub fn check_new(&mut self, root: &Dir) -> Result<()> {
        if self.created >= self.limits.created {
            return Err(Error::Full);
        }
        self.write(root, 0, EACH)
    }

    pub fn count_new(&mut self) {
        self.created += 1;
    }

    /// Something that was counted as new is removed, or something else for it.
    pub fn count_gone(&mut self) {
        self.created = self.created.saturating_sub(1);
    }

    #[cfg(test)]
    pub fn used(&self) -> (u64, u64) {
        (self.used, self.promised)
    }

    #[cfg(test)]
    pub fn look_at_once(&mut self, root: &Dir) -> Result<()> {
        self.look_again(root)
    }
}

/// The name with a number, but the first one stays as it is.
fn version(name: &OsStr, number: usize) -> OsString {
    match number {
        1 => name.into(),
        number => with_addition(name, &format!(" {number}")),
    }
}

fn is_free(folder: &Dir, name: &OsStr) -> Result<bool> {
    Ok(!is_there(folder, name)? && !is_there(folder, &beside(name))?)
}

/// A name that is free for both parts of a file
pub fn free_name(folder: &Dir, name: &OsStr) -> Result<OsString> {
    for number in 1..=MAX_VERSIONS {
        let name = version(name, number);
        if is_free(folder, &name)? {
            return Ok(name);
        }
    }
    Err(Error::Full)
}

/// Disks of this computer of which is known that every change of a file shows at once.
/// The other computer of a network disk can change files, and this one hears of it some
/// seconds later. Nothing that is tried here would show that.
#[cfg(target_os = "linux")]
fn is_known(folder: &Dir) -> bool {
    /// Btrfs, ext2 to ext4, XFS, F2FS, bcachefs, ZFS, tmpfs
    const KNOWN: [u32; 7] = [
        0x9123_683e,
        0xef53,
        0x5846_5342,
        0xf2f5_2010,
        0xca45_1a4e,
        0x2fc1_2fc1,
        0x0102_1994,
    ];
    #[cfg(test)]
    if calls::trouble::disk() == calls::trouble::Disk::Network {
        return false;
    }
    let system = rustix::fs::fstatfs(folder);
    system.is_ok_and(|system| KNOWN.contains(&(system.f_type as u32)))
}

/// Written after the documentation; nobody has compiled or run it yet.
#[cfg(target_os = "macos")]
fn is_known(folder: &Dir) -> bool {
    #[cfg(test)]
    if calls::trouble::disk() == calls::trouble::Disk::Network {
        return false;
    }
    let system = rustix::fs::fstatfs(folder);
    let name = system.map(|system| system.f_fstypename.map(|one| one as u8));
    name.is_ok_and(|name| name.starts_with(b"apfs\0"))
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn is_known(_: &Dir) -> bool {
    false
}

/// Whether a disk keeps exact times, and moves the second one also when a program sets
/// the first one back. Everything that is removed for good relies on that.
fn has_exact_times(file: &File) -> std::io::Result<bool> {
    // Linux can count in steps of some milliseconds. Three moves in this time are too many
    // for a disk that counts seconds.
    // Not a limit of time: on a busy computer, each try can take long.
    const TRIES: u32 = 300;
    let exact = SystemTime::UNIX_EPOCH + Duration::new(1_000_000_001, 123_456_789);
    let (mut last, mut moves) = (None, 0);
    for _ in 0..TRIES {
        calls::set_modified(file, exact)?;
        let now = stamp(&cap_std::fs::Metadata::from_file(file)?);
        if now.modified != (1_000_000_001, 123_456_789) {
            return Ok(false);
        }
        // A disk that counts whole seconds never has another part of one.
        if last.is_none_or(|last: (i64, i64)| now.changed > last && now.changed.1 != last.1) {
            (last, moves) = (Some(now.changed), moves + 1);
        }
        if moves == 4 {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(1));
    }
    Ok(false)
}

/// Whether files can change places here in one step, also between two folders, whether
/// moving never replaces one, and whether every change of a file shows. Some disks do
/// not know it, and others say yes without doing it. The answer is the user to whom new
/// files belong.
fn try_disk(root: &Dir, folder: &Dir) -> std::result::Result<u32, NoWriting> {
    if !is_known(root) {
        return Err(NoWriting::Unsafe);
    }
    let name = |number| OsString::from(format!(".vblub-test-{}-{number}", std::process::id()));
    let find = |start| {
        let mut names = (start..start + 1000).map(name);
        let free = |name: &OsString| {
            matches!(is_there(root, name), Ok(false)) && matches!(is_there(folder, name), Ok(false))
        };
        names.find(free).ok_or(NoWriting::NoKeeping)
    };
    let (one, other) = (find(0)?, find(1000)?);
    let (here, there) = ((root, &*one), (folder, &*other));
    let first = calls::create_file(here, 0o600).map_err(NoWriting::Failed)?;
    let second = calls::create_file(there, 0o600);
    let tried = second.and_then(|second| {
        let is = |place: calls::Place, file: &std::fs::File| -> std::io::Result<bool> {
            let there = place.0.symlink_metadata(place.1)?;
            let metadata = cap_std::fs::Metadata::from_file(file)?;
            let number = |metadata| cap_fs_ext::MetadataExt::ino(metadata);
            Ok(number(&there) == number(&metadata))
        };
        if !has_exact_times(&first)? {
            return Ok(None);
        }
        calls::sync(&first)?;
        calls::exchange(here, there)?;
        let changed = is(here, &second)? && is(there, &first)?;
        let replaced = calls::move_to(here, there).is_ok();
        calls::sync_folder(root)?;
        calls::sync_folder(folder)?;
        let user = std::os::unix::fs::MetadataExt::uid(&first.metadata()?);
        Ok((changed && !replaced).then_some(user))
    });
    // Both are ours and empty: the names were free, and nobody else makes such ones.
    let _ = calls::remove_file(here);
    let _ = calls::remove_file(there);
    match tried {
        Ok(Some(user)) => Ok(user),
        Ok(None) => Err(NoWriting::Unsafe),
        Err(error) if error.kind() == std::io::ErrorKind::StorageFull => {
            Err(NoWriting::Failed(error))
        }
        Err(_) => Err(NoWriting::Unsafe),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn days_have_their_dates() {
        let at = |days: u64| date(SystemTime::UNIX_EPOCH + Duration::from_secs(days * 86_400));
        for (days, date) in [
            (0, "1970-01-01"),
            (58, "1970-02-28"),
            (59, "1970-03-01"),
            (789, "1972-02-29"),
            (11_016, "2000-02-29"),
            (11_017, "2000-03-01"),
            (20_814, "2026-12-27"),
            (20_818, "2026-12-31"),
            (20_819, "2027-01-01"),
        ] {
            assert_eq!(at(days), date);
        }
    }

    #[test]
    fn additions_stand_before_the_ending() {
        let with = |name: &str, addition| with_addition(OsStr::new(name), addition);
        assert_eq!(with("Text.txt", " 2"), "Text 2.txt");
        assert_eq!(with("Text", " 2"), "Text 2");
        assert_eq!(with(".x", " 2"), ".x 2");
        assert_eq!(
            with("a. A sentence that goes on", " 2"),
            "a. A sentence that goes on 2"
        );
        let long = "ü".repeat(127) + ".txt";
        let short = with(&long, " (from One)").into_string().unwrap();
        assert!(short.len() <= MAX_HOST_NAME && short.ends_with("ü (from One).txt"));
    }

    #[test]
    fn machines_give_harmless_names() {
        for (name, plain) in [
            ("One", "One"),
            ("../../etc", "-..-etc"),
            (" .hidden\n", "hidden-"),
            ("a/b:c\\d", "a-b-c-d"),
            ("..", "a machine"),
            ("", "a machine"),
        ] {
            assert_eq!(plain_name(name), plain);
        }
        assert!(plain_name(&"ü".repeat(200)).len() <= 60);
    }
}
