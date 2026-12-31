//! How machines and managers keep files whole and apart. Both sides have to agree
//! about the names here.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    thread,
    time::{Duration, Instant},
};
use vblub_state::crc32;

/// How long to wait for a lock that may have ended already. While a program starts,
/// it has a copy of every open file of this process, and with it the locks of those
/// that are closed meanwhile: up to 44 ms on a busy computer. [`Reserved`] does not
/// need this, but the locks of images and of managers that were killed do.
const PATIENCE: Duration = Duration::from_millis(500);

/// Exactly so long is the settings memory of a machine.
pub const NVRAM_BYTES: u64 = 0x4000;

/// Bytes of the firmware or the ROM of a card. No card has a larger one, and firmware is
/// much smaller, but the settings of a machine from elsewhere can name a file without an end.
pub const MAX_ROM_FILE: u64 = 16 << 20;

/// Longer than any number with a sample
const MAX_NUMBER: u64 = 128;

/// Pieces of an image that are compared, evenly distributed
const PIECES: u64 = 32;
const PIECE_BYTES: u64 = 4096;

/// The file for the number that saved machines and an image share. It is there
/// as long as a saved machine can belong to the image.
pub fn number_file(image: &str) -> String {
    format!("{image}.saved")
}

/// The same file in another folder, for those who may only write there
pub fn number_file_in(folder: &str, image: &str) -> Option<String> {
    let name = Path::new(image).file_name()?.to_str()?;
    let path = Path::new(folder).join(number_file(name));
    path.to_str().map(String::from)
}

/// What tells one file from another without reading all of it
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sample {
    pub length: u64,
    /// CRC-32 of the pieces
    pub pieces: u32,
}

impl Sample {
    /// Changes the position in the file.
    pub fn take(mut file: &File) -> io::Result<Self> {
        let length = file.metadata()?.len();
        let last = length.saturating_sub(PIECE_BYTES);
        let mut pieces = Vec::new();
        for n in 0..PIECES {
            let position = u128::from(last) * u128::from(n) / u128::from(PIECES - 1);
            file.seek(SeekFrom::Start(position as u64))?;
            file.take(PIECE_BYTES).read_to_end(&mut pieces)?;
        }
        let pieces = crc32(&pieces);
        Ok(Self { length, pieces })
    }
}

/// What the file next to an image contains
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Number {
    /// Random, and in the saved machines that belong to the image. It stands for
    /// what the guest sees there.
    pub number: String,
    /// The image itself, if it is a layer that nobody writes any more. Its file
    /// can be replaced by one with the same contents for the guest; whoever does
    /// that writes the new sample.
    pub layer: Option<Sample>,
}

impl Number {
    /// Reads the file with this name, not that of the image. None if there is none
    pub fn read(path: &str) -> io::Result<Option<Self>> {
        let mut text = String::new();
        match open_plain(Path::new(path), File::options().read(true)) {
            Ok(file) => file.take(MAX_NUMBER).read_to_string(&mut text)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error),
        };
        let mut lines = text.lines();
        let Some(number) = lines.next().filter(|number| !number.is_empty()) else {
            return Ok(None);
        };
        let layer = lines.next().and_then(|line| {
            let (length, pieces) = line.split_once(' ')?;
            Some(Sample {
                length: length.parse().ok()?,
                pieces: u32::from_str_radix(pieces, 16).ok()?,
            })
        });
        let number = number.into();
        Ok(Some(Self { number, layer }))
    }

    pub fn write(&self, path: &str) -> Result<(), String> {
        replace(path, |file| {
            writeln!(file, "{}", self.number)?;
            match &self.layer {
                Some(sample) => writeln!(file, "{} {:08x}", sample.length, sample.pieces),
                None => Ok(()),
            }
        })
    }
}

/// The lock for a file that gets replaced
pub fn lock_file(path: &str) -> String {
    format!("{path}.lock")
}

/// What replaces a file, until it is complete
pub fn new_file(path: &str) -> String {
    format!("{path}.new")
}

/// Makes sure that no other machine changes a file that this one uses. The lock
/// ends with the last copy of `file`.
pub fn lock(file: &File, path: &str, exclusive: bool) -> Result<(), String> {
    lock_within(file, path, exclusive, PATIENCE)
}

fn lock_within(file: &File, path: &str, exclusive: bool, patience: Duration) -> Result<(), String> {
    let start = Instant::now();
    let result = loop {
        let result = if exclusive {
            file.try_lock()
        } else {
            file.try_lock_shared()
        };
        if !matches!(result, Err(TryLockError::WouldBlock)) || start.elapsed() >= patience {
            break result;
        }
        thread::sleep(Duration::from_millis(5));
    };
    match result {
        Ok(()) => Ok(()),
        Err(TryLockError::WouldBlock) => {
            Err(format!("{path} is in use by another machine or program"))
        }
        Err(TryLockError::Error(error)) if error.kind() == io::ErrorKind::Unsupported => {
            // Nobody may be there any more who reads it.
            _ = writeln!(
                io::stderr(),
                "vblub: {path} cannot be locked; do not use it twice at the same time"
            );
            Ok(())
        }
        Err(TryLockError::Error(error)) => Err(format!("cannot lock {path}: {error}")),
    }
}

fn is_link(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.is_symlink())
}

/// Whether there is something with this name, also a link that leads nowhere. Does not look
/// where a link leads: on Windows, that alone can tell another computer who the person is.
pub fn is_there(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Opens a file that a machine's process writes, which may be under the control of
/// its guest. A link could lead to any file of the user, and a pipe would wait for
/// its other side, so both are errors.
pub fn open_plain(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    if is_link(path) {
        return Err(io::Error::other("it is a link, not a file"));
    }
    // It could become a link after the look above.
    let follows_links = false;
    open_only_file(path, options, follows_links)
}

/// The same for a file that the user may have chosen, so a link is fine. Only a pipe or
/// something else that is no file is an error.
pub fn open_file(path: &Path, options: &mut OpenOptions) -> io::Result<File> {
    let follows_links = true;
    open_only_file(path, options, follows_links)
}

#[cfg_attr(not(unix), expect(unused_variables))]
fn open_only_file(path: &Path, options: &mut OpenOptions, follows_links: bool) -> io::Result<File> {
    let no_file = || io::Error::other("it is not an ordinary file");
    #[cfg(unix)]
    {
        use rustix::fs::OFlags;
        let mut flags = OFlags::NONBLOCK;
        flags.set(OFlags::NOFOLLOW, !follows_links);
        std::os::unix::fs::OpenOptionsExt::custom_flags(options, flags.bits() as i32);
    }
    let file = match options.open(path) {
        // For writing, a pipe that nobody reads.
        #[cfg(unix)]
        Err(error) if rustix::io::Errno::from_io_error(&error) == Some(rustix::io::Errno::NXIO) => {
            return Err(no_file());
        }
        file => file?,
    };
    if !file.metadata()?.is_file() {
        return Err(no_file());
    }
    Ok(file)
}

/// Reads all of a file that a machine's process writes, see [`open_plain`]. A longer
/// one than `most` bytes is an error.
pub fn read_plain(path: &Path, most: u64) -> io::Result<Vec<u8>> {
    read_most(open_plain(path, File::options().read(true))?, most)
}

/// The same for a file that the user may have chosen, see [`open_file`]. Somebody else can
/// also have named it, and then it may have no end.
pub fn read_file(path: &Path, most: u64) -> io::Result<Vec<u8>> {
    read_most(open_file(path, File::options().read(true))?, most)
}

fn read_most(file: File, most: u64) -> io::Result<Vec<u8>> {
    let mut contents = Vec::new();
    file.take(most + 1).read_to_end(&mut contents)?;
    if contents.len() as u64 > most {
        let problem = format!("it is longer than {most} bytes");
        return Err(io::Error::other(problem));
    }
    Ok(contents)
}

/// Opens an empty file for writing and reading. Something else in its place, such as
/// a symbolic link or a pipe, is replaced: somebody else can have made the folder,
/// and the link could lead to any file of the user.
pub fn create(path: &Path) -> io::Result<File> {
    if path
        .symlink_metadata()
        .is_ok_and(|metadata| !metadata.is_file())
    {
        fs::remove_file(path)?;
    }
    let mut options = File::options();
    let file = options.read(true).write(true).create(true).truncate(true);
    file.open(path)
}

/// A file that is reserved until this is dropped. Closing it would not be enough: a
/// program that starts at that moment has a copy, which would keep the lock until
/// the program begins. Unlocking ends it for all copies.
#[derive(Debug)]
pub struct Reserved(File);

impl Drop for Reserved {
    fn drop(&mut self) {
        // If this fails, the lock ends with the last copy.
        _ = self.0.unlock();
    }
}

/// Reserves a file that gets replaced, so that a lock on itself would not last.
/// The file for the lock stays, because removing it could hit the lock of
/// another machine.
pub fn reserve(path: &str) -> Result<Reserved, String> {
    reserve_within(path, PATIENCE)
}

/// Like [`reserve`], but for those who only want to know whether somebody has it, and
/// not to wait. For a moment, it can still be that of a process that was killed.
pub fn reserve_at_once(path: &str) -> Result<Reserved, String> {
    reserve_within(path, Duration::ZERO)
}

fn reserve_within(path: &str, patience: Duration) -> Result<Reserved, String> {
    let lock_path = lock_file(path);
    if is_link(Path::new(&lock_path)) {
        return Err(format!("{lock_path} is a link, not a file for a lock"));
    }
    let mut options = File::options();
    let options = options.create(true).truncate(false).write(true);
    let file = open_plain(Path::new(&lock_path), options)
        .map_err(|error| format!("cannot create {lock_path}: {error}"))?;
    lock_within(&file, path, true, patience)?;
    Ok(Reserved(file))
}

/// Windows refuses to move or remove what another program has open. Virus scanners and
/// the search look into each new file, and the process of a machine can have its log
/// open for a moment after its locks are free. So whoever does this waits for them, at
/// most so long.
const PATIENCE_WITH_OTHERS: Duration = Duration::from_secs(2);

/// Whether Windows refuses something because somebody has a file open
fn is_in_use(error: &io::Error) -> bool {
    const ACCESS_DENIED: i32 = 5;
    const SHARING_VIOLATION: i32 = 32;
    let known = [ACCESS_DENIED, SHARING_VIOLATION];
    cfg!(windows)
        && error
            .raw_os_error()
            .is_some_and(|code| known.contains(&code))
}

fn wait_for_others<T>(
    is_in_use: impl Fn(&io::Error) -> bool,
    patience: Duration,
    mut action: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    let start = Instant::now();
    loop {
        match action() {
            Err(error) if is_in_use(&error) && start.elapsed() < patience => {
                thread::sleep(Duration::from_millis(20));
            }
            result => return result,
        }
    }
}

/// Like [`fs::rename`], but waits a little for programs that look at one of the files.
pub fn rename(from: &Path, to: &Path) -> io::Result<()> {
    wait_for_others(is_in_use, PATIENCE_WITH_OTHERS, || fs::rename(from, to))
}

/// The same for [`fs::remove_file`]
pub fn remove(path: &Path) -> io::Result<()> {
    wait_for_others(is_in_use, PATIENCE_WITH_OTHERS, || fs::remove_file(path))
}

/// Replaces a file. Until the new one is complete and on the disk, the old one
/// stays.
pub fn replace(path: &str, write: impl FnOnce(&mut File) -> io::Result<()>) -> Result<(), String> {
    let new = PathBuf::from(new_file(path));
    let result = create(&new).and_then(|mut file| {
        write(&mut file)?;
        file.sync_all()?;
        // Windows does not rename open files.
        drop(file);
        rename(&new, Path::new(path))
    });
    let result = result.inspect_err(|_| {
        // Half a file is of no use, and may be what filled the disk.
        _ = fs::remove_file(&new);
    });
    result
        .and_then(|()| sync_folder(Path::new(path)))
        .map_err(|error| format!("cannot write {path}: {error}"))
}

/// Makes sure that the new name of a file or folder is on the disk.
#[cfg(unix)]
pub fn sync_folder(path: &Path) -> io::Result<()> {
    let folder = path.parent().filter(|path| !path.as_os_str().is_empty());
    File::open(folder.unwrap_or(Path::new(".")))?.sync_all()
}

/// Windows has no way to do this, and does not need it on NTFS.
#[cfg(not(unix))]
pub fn sync_folder(_: &Path) -> io::Result<()> {
    Ok(())
}

#[cfg(test)]
mod waiting {
    use super::*;

    #[test]
    fn others_get_time_to_close_a_file() {
        const PATIENCE: Duration = Duration::from_secs(60);
        let is_busy = |error: &io::Error| error.kind() == io::ErrorKind::ResourceBusy;
        let busy = || io::Error::from(io::ErrorKind::ResourceBusy);
        let mut left = 3;
        let result = wait_for_others(is_busy, PATIENCE, || {
            left -= 1;
            if left == 0 { Ok("done") } else { Err(busy()) }
        });
        assert_eq!((result.unwrap(), left), ("done", 0));

        // Anything else is an error at once, and nobody waits for ever.
        for (kind, patience) in [
            (io::ErrorKind::NotFound, PATIENCE),
            (io::ErrorKind::ResourceBusy, Duration::ZERO),
        ] {
            let mut count = 0;
            let result = wait_for_others(is_busy, patience, || {
                count += 1;
                Err::<(), _>(kind.into())
            });
            assert_eq!((result.unwrap_err().kind(), count), (kind, 1));
        }
    }

    /// As a virus scanner does, which lets nobody move or remove what it reads
    #[cfg(windows)]
    #[test]
    fn files_can_be_replaced_while_somebody_reads_them() {
        use std::os::windows::fs::OpenOptionsExt;
        let name = format!("vblub-scanned-{}", std::process::id());
        let path = std::env::temp_dir().join(name);
        let text = path.to_str().unwrap();
        replace(text, |file| file.write_all(b"old")).unwrap();
        let read = || {
            File::options()
                .read(true)
                .share_mode(1)
                .open(&path)
                .unwrap()
        };
        let reader = read();
        assert!(fs::remove_file(&path).is_err_and(|error| is_in_use(&error)));
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(200));
                drop(reader);
            });
            replace(text, |file| file.write_all(b"new")).unwrap();
        });
        assert_eq!(fs::read(&path).unwrap(), b"new");
        let reader = read();
        thread::scope(|scope| {
            scope.spawn(|| {
                thread::sleep(Duration::from_millis(200));
                drop(reader);
            });
            remove(&path).unwrap();
        });
        assert!(!path.exists());
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::{env, os::unix::fs::symlink, process};

    #[test]
    fn starting_programs_keep_no_locks() {
        use std::sync::atomic::{AtomicBool, Ordering::Relaxed};

        let path = env::temp_dir().join(format!("vblub-blink-{}", process::id()));
        let path = path.to_str().unwrap();
        let is_over = AtomicBool::new(false);
        thread::scope(|scope| {
            scope.spawn(|| {
                while !is_over.load(Relaxed) {
                    process::Command::new("true").output().unwrap();
                }
            });
            let start = Instant::now();
            let mut result = Ok(());
            while result.is_ok() && start.elapsed() < Duration::from_secs(2) {
                // Also for those who do not wait
                result = reserve_at_once(path).map(drop);
            }
            is_over.store(true, Relaxed);
            result.unwrap();
        });
        let reserved = reserve(path).unwrap();
        let start = Instant::now();
        assert!(reserve(path).is_err());
        assert!(start.elapsed() >= PATIENCE);
        assert!(reserve_at_once(path).is_err());
        drop(reserved);
        fs::remove_file(lock_file(path)).unwrap();
    }

    #[test]
    fn only_plain_files_are_opened() {
        let folder = env::temp_dir().join(format!("vblub-files-test-{}", process::id()));
        fs::create_dir(&folder).unwrap();
        let path = |name: &str| folder.join(name);
        let text = |name: &str| path(name).to_str().unwrap().to_string();
        let pipe = |name: &str| {
            let made = process::Command::new("mkfifo").arg(path(name)).status();
            assert!(made.unwrap().success());
        };
        fs::write(path("precious"), "1234").unwrap();
        assert_eq!(read_plain(&path("precious"), 4).unwrap(), b"1234");
        let problem = |name: &str| read_plain(&path(name), 3).unwrap_err();
        assert!(problem("precious").to_string().contains("longer than 3"));
        assert_eq!(problem("nothing").kind(), io::ErrorKind::NotFound);
        assert!(problem("").to_string().contains("not an ordinary file"));

        // None of these may wait.
        for name in ["pipe", "pipe.saved", "pipe.lock", "pipe.new"] {
            pipe(name);
        }
        assert!(problem("pipe").to_string().contains("not an ordinary file"));
        assert!(Number::read(&number_file(&text("pipe"))).is_err());
        assert!(reserve(&text("pipe")).is_err());
        for options in [File::options().read(true), File::options().write(true)] {
            let problem = open_file(&path("pipe"), options).unwrap_err();
            assert!(problem.to_string().contains("not an ordinary file"));
        }
        for name in ["link", "link.saved", "link.lock", "link.new"] {
            symlink(path("precious"), path(name)).unwrap();
        }
        assert!(problem("link").to_string().contains("it is a link"));
        assert_eq!(read_file(&path("link"), 4).unwrap(), b"1234");
        for (name, reason) in [("link", "longer than 3"), ("pipe", "not an ordinary file")] {
            let problem = read_file(&path(name), 3).unwrap_err();
            assert!(problem.to_string().contains(reason), "{problem}");
        }
        assert!(open_file(&path("link"), File::options().read(true)).is_ok());
        assert!(Number::read(&number_file(&text("link"))).is_err());
        assert!(reserve(&text("link")).unwrap_err().contains("is a link"));

        // What gets replaced makes room.
        for name in ["pipe", "link"] {
            replace(&text(name), |file| file.write_all(b"new")).unwrap();
            assert_eq!(read_plain(&path(name), 3).unwrap(), b"new");
        }
        assert_eq!(fs::read(path("precious")).unwrap(), b"1234");
        fs::remove_dir_all(&folder).unwrap();
    }
}
