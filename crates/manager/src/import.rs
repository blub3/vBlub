//! Copies an image of a hard disk that somebody has into a new machine: a raw
//! one, one in Apple's format, or a QCOW2 image. The image itself is only read,
//! and the copy is a raw one.

use crate::{images, library::cannot, trash};
use std::{
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom, Write},
    path::Path,
};
use vblub_disk::{Access, Base, Dmg, Error, Qcow2, Storage};

const SECTOR: u64 = 512;
/// The limit of the partition maps that these systems use
const MAX_SIZE: u64 = 2 << 40;
const STEP: usize = 1 << 20;
/// Holes smaller than this may get filled.
const PIECE: usize = 1 << 16;

/// What an image has, as far as its first and last bytes tell
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskImage {
    /// Bytes
    pub size: u64,
    /// Without them, no system starts from it. A guest can still use the disk.
    pub has_partitions: bool,
}

impl DiskImage {
    /// Fails if a machine cannot have a copy of this image.
    pub fn check(path: &Path) -> Result<Self, String> {
        Ok(open(path)?.1)
    }
}

/// What people have. Everything is only read.
enum Source {
    Raw(File),
    Dmg(Dmg),
    /// Without a base: a file of somebody else must not make us open others.
    Qcow2(Box<Qcow2>),
}

impl Source {
    fn contents(&mut self) -> &mut dyn Base {
        match self {
            Self::Raw(file) => file,
            Self::Dmg(image) => image,
            Self::Qcow2(image) => image.as_mut(),
        }
    }

    fn open(file: File) -> Result<Self, Error> {
        if Dmg::is_one(&file)? {
            return Ok(Self::Dmg(Dmg::open(file)?));
        }
        let mut start = [0; 4];
        file.read_at(0, &mut start)?;
        if start != *b"QFI\xfb" {
            return Ok(Self::Raw(file));
        }
        let image = Qcow2::open(file, Access::Read)?;
        if image.base().is_some() {
            return Err(Error::Unsupported("another image as its base"));
        }
        Ok(Self::Qcow2(Box::new(image.without_base()?)))
    }
}

/// Opens an image so that no machine can change it meanwhile.
fn open(path: &Path) -> Result<(Source, DiskImage), String> {
    let refuse = |reason: &str| Err(format!("{} {reason}", path.display()));
    // Before opening it, which would wait for the other side of a pipe
    let metadata = fs::metadata(path).map_err(cannot("read", path))?;
    if !metadata.is_file() {
        return refuse("is not a file with the image of a disk");
    }
    let file = images::open(path, Access::Read)?;
    images::refuse_saved(path)?;
    let mut source = Source::open(file).map_err(images::unusable(path))?;
    let contents = source.contents();
    let size = contents
        .seek(SeekFrom::End(0))
        .map_err(cannot("read", path))?;
    if size == 0 {
        return refuse("is empty");
    }
    if !size.is_multiple_of(SECTOR) {
        return refuse("is no image of a disk: its size is no multiple of 512 bytes");
    }
    if size > MAX_SIZE && !matches!(source, Source::Raw(_)) {
        return refuse("is the image of a disk with more than 2 TB");
    }
    let contents = source.contents();
    let mut start = Vec::new();
    contents
        .seek(SeekFrom::Start(0))
        .and_then(|_| contents.take(2 * SECTOR).read_to_end(&mut start))
        .map_err(cannot("read", path))?;
    start.resize(2 * SECTOR as usize, 0);
    contents
        .seek(SeekFrom::Start(0))
        .map_err(cannot("read", path))?;
    let sector = SECTOR as usize;
    // Those of Macs, and those of PCs
    let has_partitions =
        start[sector..].starts_with(b"PM") || start[sector - 2..sector] == [0x55, 0xaa];
    Ok((
        source,
        DiskImage {
            size,
            has_partitions,
        },
    ))
}

/// Copies an image to `new`, which must not exist. `go_on` gets how many bytes
/// are done and how many there are, and returns false to cancel. Whoever calls
/// this removes what is left after a failure.
pub(crate) fn copy(
    path: &Path,
    new: &Path,
    go_on: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<(), String> {
    copy_with(path, new, true, go_on)
}

fn copy_with(
    path: &Path,
    new: &Path,
    may_share: bool,
    go_on: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<(), String> {
    let (mut source, DiskImage { size, .. }) = open(path)?;
    if !go_on(0, size) {
        return Err(CANCELLED.into());
    }
    let shared = match &source {
        Source::Raw(file) if may_share => share(file, new),
        _ => None,
    };
    let mut target = match shared {
        Some(copy) => copy,
        None => {
            let options = &mut File::options();
            let target = options.read(true).write(true).create_new(true).open(new);
            let mut target = target.map_err(cannot("create", new))?;
            protect(new).map_err(cannot("create", new))?;
            fill(&mut source, &mut target, may_share, size, go_on, path, new)?;
            target
        }
    };
    let length = target.seek(SeekFrom::End(0)).map_err(cannot("read", new))?;
    if length != size {
        return Err(format!("{} changed while it was copied", path.display()));
    }
    target.sync_all().map_err(cannot("write", new))?;
    go_on(size, size);
    Ok(())
}

/// Copies the contents into an empty file.
fn fill(
    source: &mut Source,
    target: &mut File,
    may_share: bool,
    size: u64,
    go_on: &mut dyn FnMut(u64, u64) -> bool,
    path: &Path,
    new: &Path,
) -> Result<(), String> {
    let needed = match source {
        Source::Raw(file) if may_share && share_into(file, target) => return Ok(()),
        Source::Raw(file) => used(file),
        Source::Dmg(image) => Some(image.used()),
        Source::Qcow2(image) => Some(image.used().map_err(images::unusable(path))?),
    };
    if let (Some(needed), Some(free)) = (needed, new.parent().and_then(free)) {
        refuse_full(needed.min(size), free)?;
    }
    if let Source::Dmg(image) = source {
        // This also compares the checksums.
        let is_complete = image.convert(target, go_on);
        let is_complete =
            is_complete.map_err(|error| format!("cannot copy {}: {error}", path.display()))?;
        return is_complete.then_some(()).ok_or(CANCELLED.into());
    }
    // Windows reserves the whole space here, or fails.
    target.set_len(size).map_err(cannot("make room for", new))?;
    copy_data(source.contents(), target, size, go_on, path, new)
}

const CANCELLED: &str = "cancelled; nothing was created";

fn refuse_full(needed: u64, free: u64) -> Result<(), String> {
    if needed <= free {
        return Ok(());
    }
    Err(format!(
        "the copy of the disk needs {}, but only {} are free",
        trash::size(needed),
        trash::size(free)
    ))
}

/// Leaves out what is zero, so that holes stay holes.
fn copy_data(
    image: &mut dyn Base,
    target: &mut File,
    size: u64,
    go_on: &mut dyn FnMut(u64, u64) -> bool,
    path: &Path,
    new: &Path,
) -> Result<(), String> {
    let mut data = vec![0; STEP];
    let mut done = 0;
    while done < size {
        let count = (size - done).min(STEP as u64) as usize;
        image
            .read_exact(&mut data[..count])
            .map_err(cannot("read", path))?;
        for piece in data[..count].chunks(PIECE) {
            if piece.iter().any(|byte| *byte != 0) {
                target
                    .seek(SeekFrom::Start(done))
                    .and_then(|_| target.write_all(piece))
                    .map_err(cannot("write", new))?;
            }
            done += piece.len() as u64;
        }
        if !go_on(done, size) {
            return Err(CANCELLED.into());
        }
    }
    Ok(())
}

/// The original may be protected, or open to everybody. The copy is for its
/// owner, who can write it.
#[cfg(unix)]
fn protect(new: &Path) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    fs::set_permissions(new, fs::Permissions::from_mode(0o600))
}

#[cfg(not(unix))]
fn protect(_: &Path) -> io::Result<()> {
    Ok(())
}

/// Makes a file that shares its blocks with the image until one of them changes.
/// None if that is not possible here.
#[cfg(target_vendor = "apple")]
fn share(file: &File, new: &Path) -> Option<File> {
    use rustix::fs::{CWD, CloneFlags, fclonefileat};
    fclonefileat(file, CWD, new, CloneFlags::empty()).ok()?;
    let copy = protect(new).and_then(|()| File::options().read(true).write(true).open(new));
    // Whoever copies next needs the name.
    copy.inspect_err(|_| _ = fs::remove_file(new)).ok()
}

#[cfg(not(target_vendor = "apple"))]
fn share(_: &File, _: &Path) -> Option<File> {
    None
}

/// The same for systems that need an empty file first
#[cfg(any(target_os = "linux", target_os = "android"))]
fn share_into(file: &File, target: &File) -> bool {
    rustix::fs::ioctl_ficlone(target, file).is_ok()
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn share_into(_: &File, _: &File) -> bool {
    false
}

/// The bytes that a file needs without its holes
#[cfg(unix)]
pub(crate) fn used(file: &File) -> Option<u64> {
    use std::os::unix::fs::MetadataExt;
    // The unit is always this, whatever the file system uses.
    Some(file.metadata().ok()?.blocks() * 512)
}

#[cfg(not(unix))]
pub(crate) fn used(_: &File) -> Option<u64> {
    None
}

/// The bytes that this user may still write into a folder
#[cfg(unix)]
pub(crate) fn free(folder: &Path) -> Option<u64> {
    let system = rustix::fs::statvfs(folder).ok()?;
    system.f_bavail.checked_mul(system.f_frsize)
}

#[cfg(windows)]
#[allow(unsafe_code, reason = "only the system's interface of C can do it")]
pub(crate) fn free(folder: &Path) -> Option<u64> {
    use std::{os::windows::ffi::OsStrExt, ptr::null_mut};
    use windows_sys::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
    let folder: Vec<u16> = folder.as_os_str().encode_wide().chain([0]).collect();
    let mut free = 0;
    // SAFETY: the name ends with a zero, and Windows writes one number. It leaves out
    // what is asked for with null.
    let is_known =
        unsafe { GetDiskFreeSpaceExW(folder.as_ptr(), &mut free, null_mut(), null_mut()) != 0 };
    is_known.then_some(free)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check_disc;
    use crate::{
        Entry, Library,
        layers::tests::{Folder, change, contents},
        settings::{Disk, Settings},
    };
    use std::path::PathBuf;
    use vblub_disk::{BaseFormat, BaseName};
    use vblub_state::crc32;

    /// Apple's file system keeps no holes below 16 MB.
    const HOLE: usize = 20 << 20;

    #[test]
    fn the_system_says_what_is_free() {
        let folder = Folder::new("import-free");
        fs::create_dir(&folder.0).unwrap();
        assert!(free(&folder.0).unwrap() > 0);
        assert_eq!(free(&folder.0.join("missing")), None);
    }

    fn write(folder: &Folder, name: &str, data: &[u8]) -> PathBuf {
        let path = folder.0.join(name);
        fs::write(&path, data).unwrap();
        path
    }

    /// Something at the start and at the end, and nothing between
    fn example() -> Vec<u8> {
        let mut data = vec![0; HOLE + 1024];
        data[512..514].copy_from_slice(b"PM");
        data[HOLE..].fill(7);
        data
    }

    fn settings(folder: &Folder) -> Settings {
        let firmware = folder.0.join("rom").to_str().unwrap().into();
        Settings::for_tests(firmware, Disk::Fixed)
    }

    fn create(folder: &Folder, image: &Path) -> Result<Entry, String> {
        let library = Library::open(&folder.0).unwrap();
        library.create_from_image(&settings(folder), image, |_, _| true)
    }

    /// What is in the folder with the machines
    fn machines(folder: &Folder) -> usize {
        fs::read_dir(folder.0.join("machines")).unwrap().count()
    }

    #[test]
    fn machines_get_a_copy() {
        let folder = Folder::new("import");
        Library::open(&folder.0).unwrap();
        let image = write(&folder, "image", &example());
        let mut permissions = image.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&image, permissions).unwrap();
        let entry = create(&folder, &image).unwrap();
        assert_eq!(entry.settings.as_ref().unwrap().disk, Disk::Fixed);
        assert!(contents(&entry, Disk::Fixed, false) == example());
        // The guest writes to its own disk only.
        change(&entry, Disk::Fixed, false, 1);
        assert!(fs::read(&image).unwrap() == example());
        assert!(image.metadata().unwrap().permissions().readonly());
    }

    /// As on systems that cannot share blocks
    #[test]
    fn everything_is_copied_but_the_holes() {
        let folder = Folder::new("import-copy");
        Library::open(&folder.0).unwrap();
        let image = write(&folder, "image", &example());
        let new = folder.0.join("new");
        let mut steps = Vec::new();
        copy_with(&image, &new, false, &mut |done, size| {
            assert_eq!(size, HOLE as u64 + 1024);
            steps.push(done);
            true
        })
        .unwrap();
        assert!(fs::read(&new).unwrap() == example());
        assert!(steps.is_sorted() && steps.len() > 5, "{steps:?}");
        assert_eq!(steps.last(), Some(&(HOLE as u64 + 1024)));
        #[cfg(unix)]
        assert!(used(&File::open(&new).unwrap()).unwrap() < HOLE as u64 / 2);
        // Never over something else
        let result = copy_with(&image, &new, false, &mut |_, _| true);
        assert!(result.unwrap_err().contains("cannot create"));
    }

    #[test]
    fn nothing_is_left_after_a_cancel_or_a_failure() {
        let folder = Folder::new("import-cancel");
        let library = Library::open(&folder.0).unwrap();
        let image = write(&folder, "image", &example());
        let result = library.create_from_image(&settings(&folder), &image, |_, _| false);
        assert!(result.unwrap_err().contains("cancelled"));
        assert_eq!(machines(&folder), 0);
        let new = folder.0.join("new");
        let mut count = 0;
        let result = copy_with(&image, &new, false, &mut |_, _| {
            count += 1;
            count < 3
        });
        assert!(result.unwrap_err().contains("cancelled"));
        assert_eq!(count, 3);

        assert!(create(&folder, &folder.0.join("missing")).is_err());
        assert_eq!(machines(&folder), 0);
        assert!(refuse_full(5, 5).is_ok());
        let problem = refuse_full(3_000_000_000, 2_000_000).unwrap_err();
        assert!(problem.contains("3.0 GB") && problem.contains("2 MB"));
    }

    fn qcow2(folder: &Folder, name: &str, data: &[u8]) -> PathBuf {
        let path = write(folder, name, &[]);
        let file = File::options().read(true).write(true).open(&path).unwrap();
        let mut image = Qcow2::create(file, data.len() as u64, 16).unwrap();
        for (n, piece) in data.chunks(PIECE).enumerate() {
            if piece.iter().any(|byte| *byte != 0) {
                image.seek(SeekFrom::Start((n * PIECE) as u64)).unwrap();
                image.write_all(piece).unwrap();
            }
        }
        image.flush().unwrap();
        path
    }

    #[test]
    fn other_formats_become_raw() {
        let folder = Folder::new("import-formats");
        Library::open(&folder.0).unwrap();
        let data = example();
        let start = &data[..64 << 10];
        let mut short = start.to_vec();
        short.resize(HOLE, 0);
        // The names say nothing.
        let packed = crate::dmg::small(start, (HOLE - start.len()) / 512, crc32(start));
        let packed = write(&folder, "packed.raw", &packed);
        let growing = qcow2(&folder, "growing.dmg", &data);
        for (image, expected) in [(&packed, &short), (&growing, &data)] {
            let original = fs::read(image).unwrap();
            let check = DiskImage::check(image).unwrap();
            assert_eq!(check.size, expected.len() as u64);
            assert!(check.has_partitions);
            let entry = create(&folder, image).unwrap();
            assert!(contents(&entry, Disk::Fixed, false) == *expected);
            assert!(fs::read(image).unwrap() == original);
            #[cfg(unix)]
            {
                let copy = File::open(entry.folder.join("disk.img")).unwrap();
                assert!(used(&copy).unwrap() < 4 << 20, "without its holes");
            }

            // Cancelled in the middle
            let library = Library::open(&folder.0).unwrap();
            let before = machines(&folder);
            let mut other = settings(&folder);
            other.name = "Other".into();
            let mut count = 0;
            let result = library.create_from_image(&other, image, |_, _| {
                count += 1;
                count < 2
            });
            assert!(result.unwrap_err().contains("cancelled"));
            assert_eq!((count, machines(&folder)), (2, before));
            fs::remove_dir_all(entry.folder).unwrap();
        }

        // Damage shows only at the end.
        let mut damaged = fs::read(&packed).unwrap();
        damaged[1000] ^= 1;
        let image = write(&folder, "damaged", &damaged);
        let problem = create(&folder, &image).unwrap_err();
        assert!(problem.contains("checksum"), "{problem}");
        assert_eq!(machines(&folder), 0);
    }

    #[test]
    fn images_open_no_other_files() {
        let folder = Folder::new("import-base");
        Library::open(&folder.0).unwrap();
        let base = qcow2(&folder, "base", &[1; 1 << 20]);
        let path = write(&folder, "linked", &[]);
        let file = File::options().read(true).write(true).open(&path).unwrap();
        let name = BaseName::new(base.to_str().unwrap(), BaseFormat::Raw);
        let base = File::open(base).unwrap();
        drop(Qcow2::create_linked(file, &name, Box::new(base), 16).unwrap());
        let problem = create(&folder, &path).unwrap_err();
        assert!(problem.contains("another image as its base"), "{problem}");
        assert!(DiskImage::check(&path).is_err());
        assert_eq!(machines(&folder), 0);
    }

    #[test]
    fn discs_are_checked() {
        let folder = Folder::new("import-discs");
        Library::open(&folder.0).unwrap();
        let good = crate::dmg::small(&[1; 4096], 4, crc32(&[1; 4096]));
        let mut cut = good.clone();
        cut.drain(..4096);
        let check = |data: &[u8]| check_disc(&write(&folder, "disc.iso", data));
        check(&good).unwrap();
        // The drive reads whatever is no image of Apple.
        check(&[1; 3000]).unwrap();
        assert!(check(&cut).is_err());
        let problem = check(&b"encrcdsa".repeat(64)).unwrap_err();
        assert!(problem.contains("encryption"), "{problem}");
        assert!(check_disc(&folder.0.join("missing")).is_err());
        // It is a drive of the computer, or nothing to read from yet.
        check_disc(&folder.0).unwrap();
    }

    #[test]
    fn only_images_that_nobody_uses() {
        let folder = Folder::new("import-refused");
        Library::open(&folder.0).unwrap();
        let mut packed = vec![0; 4096];
        packed[4096 - 512..][..4].copy_from_slice(b"koly");
        let mut qcow2 = vec![0; 700];
        qcow2[..4].copy_from_slice(b"QFI\xfb");
        for (data, reason) in [
            (vec![], "is empty"),
            (vec![1; 1000], "no multiple of 512"),
            (qcow2, "cannot use"),
            (packed, "unknown version"),
            (b"encrcdsa".repeat(64), "encryption"),
        ] {
            let image = write(&folder, "image", &data);
            let problem = create(&folder, &image).unwrap_err();
            assert!(problem.contains(reason), "{problem}");
        }
        let problem = create(&folder, &folder.0).unwrap_err();
        assert!(problem.contains("is not a file"), "{problem}");

        let image = write(&folder, "image", &example());
        let user = images::open(&image, Access::Write).unwrap();
        let problem = create(&folder, &image).unwrap_err();
        assert!(problem.contains("in use"), "{problem}");
        drop(user);
        let saved = write(&folder, "image.saved", b"1");
        let problem = create(&folder, &image).unwrap_err();
        assert!(problem.contains("saved machine"), "{problem}");
        fs::remove_file(saved).unwrap();
        assert_eq!(machines(&folder), 0);

        let has_partitions = |path: &Path| DiskImage::check(path).unwrap().has_partitions;
        assert!(has_partitions(&image));
        assert!(!has_partitions(&write(&folder, "none", &[0; 512])));
        let mut other = [0; 512];
        other[510..].copy_from_slice(&[0x55, 0xaa]);
        assert!(has_partitions(&write(&folder, "other", &other)));
    }
}
