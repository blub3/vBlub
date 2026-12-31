//! What was deleted. Only [`Library::empty_trash`] destroys anything for good,
//! and only what somebody saw before.
//!
//! Files in the trash can have other names in the folders of machines, see
//! `layers`. They only free space when the last name goes.

use crate::{
    Entry,
    destroy::destroy,
    library::{Library, cannot, nothing_deleted, read_settings, refuse_link},
    shaders,
};
use std::{
    collections::HashMap,
    fs::{self, Metadata},
    io,
    path::{Path, PathBuf},
    time::SystemTime,
};

/// Something in the trash
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Trashed {
    pub path: PathBuf,
    /// For people
    pub title: String,
    /// When it last changed, in seconds since 1970, if the system knows it
    pub time: Option<u64>,
}

/// The device and number of a file, how many names it has and the space it
/// takes
#[cfg(unix)]
fn identify(metadata: &Metadata) -> Option<((u64, u64), u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let id = (metadata.dev(), metadata.ino());
    Some((id, metadata.nlink(), metadata.blocks() * 512))
}

/// Without this, files that machines still need count, too.
#[cfg(not(unix))]
fn identify(_: &Metadata) -> Option<((u64, u64), u64, u64)> {
    None
}

/// The bytes that a file takes
pub(crate) fn space(metadata: &Metadata) -> u64 {
    identify(metadata).map_or(metadata.len(), |(_, _, bytes)| bytes)
}

/// Calls `action` for each file in a folder, or for the file itself. Links are
/// not followed.
fn for_each_file(path: &Path, action: &mut impl FnMut(&Metadata)) -> io::Result<()> {
    let metadata = path.symlink_metadata()?;
    if metadata.is_dir() {
        for item in fs::read_dir(path)? {
            for_each_file(&item?.path(), action)?;
        }
    } else {
        action(&metadata);
    }
    Ok(())
}

/// How many bytes become free when all of these are gone. On Windows, this is
/// too much if machines still need some of the files.
fn space_of<'a>(paths: impl IntoIterator<Item = &'a Path>) -> Result<u64, String> {
    // How many names of each file are among these
    let mut names: HashMap<(u64, u64), u64> = HashMap::new();
    let mut space = 0;
    for path in paths {
        for_each_file(path, &mut |metadata| match identify(metadata) {
            Some((id, links, bytes)) => {
                let count = names.entry(id).or_default();
                *count += 1;
                if *count == links {
                    space += bytes;
                }
            }
            None => space += metadata.len(),
        })
        .map_err(cannot("read", path))?;
    }
    Ok(space)
}

/// The size of a disk of a machine, and of what is in it. People compare that with the
/// sizes to choose, such as 20 GB, which count 1024 MB as 1 GB. So do Mac OS 9 and Mac OS X
/// up to 10.5 in the machine.
pub fn disk_size(bytes: u64) -> String {
    const MB: u64 = 1 << 20;
    // What would be shown as 1024 MB is 1 GB.
    let megabytes = bytes.div_ceil(MB);
    if megabytes < 1024 {
        return format!("{megabytes} MB");
    }
    let tenths = (bytes as f64 / f64::from(1 << 30) * 10.0).round() as u64;
    match (tenths / 10, tenths % 10) {
        (whole, 0) => format!("{whole} GB"),
        (whole, tenth) => format!("{whole}.{tenth} GB"),
    }
}

/// The size of files for people, as file managers show it
pub fn size(bytes: u64) -> String {
    match bytes {
        0 => "0 MB".into(),
        1..1_000_000_000 => format!("{} MB", bytes.div_ceil(1_000_000)),
        _ => format!("{:.1} GB", bytes as f64 / 1e9),
    }
}

fn title(path: &Path) -> String {
    let file = path.file_name().unwrap_or_default().to_string_lossy();
    // Not where a link leads
    if !path.symlink_metadata().is_ok_and(|it| it.is_dir()) {
        return match file.split_once('.') {
            Some((id, "state")) => format!("{id}, its saved state"),
            Some((id, what)) if what.starts_with("state-") => format!("{id}, its saved state"),
            Some((id, what)) if what.starts_with("layer-") => {
                format!("{id}, a disk that nothing needed")
            }
            Some((id, what)) if what.starts_with("disk2") => {
                format!("{id}, its second hard disk")
            }
            _ => file.into(),
        };
    }
    let name = read_settings(path).map_or_else(|_| file.clone().into(), |settings| settings.name);
    // The folders of machines have no dots in their names.
    match file.split_once('.') {
        None => name,
        Some((_, what)) if what.starts_with("snapshot") => format!("{name}, a deleted snapshot"),
        Some((_, what)) if what.starts_with("before-going-back") => {
            format!("{name}, before it went back to a snapshot")
        }
        Some((id, what)) if what.starts_with("disk2") => format!("{id}, its second hard disk"),
        Some(_) => file.into(),
    }
}

impl Library {
    fn trash_folder(&self) -> PathBuf {
        self.folder.join("trash")
    }

    /// Everything in the trash, the newest first
    pub fn trash(&self) -> Result<Vec<Trashed>, String> {
        let folder = self.trash_folder();
        refuse_link(&folder)?;
        let mut all = Vec::new();
        for item in fs::read_dir(&folder).map_err(cannot("read", &folder))? {
            let item = item.map_err(cannot("read", &folder))?;
            // Systems leave files of their own everywhere, like .DS_Store.
            if item.file_name().to_string_lossy().starts_with('.') {
                continue;
            }
            let path = item.path();
            let time = item.metadata().and_then(|metadata| metadata.modified());
            let time = time.ok().and_then(|time| {
                let since = time.duration_since(SystemTime::UNIX_EPOCH).ok()?;
                Some(since.as_secs())
            });
            all.push(Trashed {
                title: title(&path),
                path,
                time,
            });
        }
        all.sort_by(|a, b| b.time.cmp(&a.time).then_with(|| a.path.cmp(&b.path)));
        Ok(all)
    }

    /// How many bytes become free when these are gone for good. What machines
    /// still need does not count, except on Windows.
    pub fn space_in_trash(&self, items: &[Trashed]) -> Result<u64, String> {
        space_of(items.iter().map(|item| item.path.as_path()))
    }

    /// How much space a machine takes that nothing else shares with it. If it
    /// moves to the trash, this becomes free when the trash is emptied.
    pub fn space_of_machine(&self, entry: &Entry) -> Result<u64, String> {
        space_of([entry.folder.as_path()])
    }

    /// Destroys what is given for good, and nothing that came to the trash since
    /// it was listed.
    pub fn empty_trash(&self, items: &[Trashed]) -> Result<(), String> {
        refuse_link(&self.trash_folder()).map_err(nothing_deleted)?;
        let _library = self.lock()?;
        for item in items {
            let path = &item.path;
            if path.parent() != Some(&self.trash_folder()) || path.file_name().is_none() {
                return Err(format!("{} is not in the trash", path.display()));
            }
            let result = path.symlink_metadata().and_then(|metadata| {
                if metadata.is_dir() {
                    // Before the number is gone. The rest is more important.
                    _ = shaders::forget(path);
                }
                destroy(path)
            });
            match result {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(cannot("remove", path)(error));
                }
                _ => {}
            }
        }
        Ok(())
    }
}

#[test]
fn sizes_are_readable() {
    let disks = [
        0,
        1,
        (1 << 30) - 1,
        1 << 30,
        12_900_000_000,
        13 << 29,
        20 << 30,
    ];
    let expected = ["0 MB", "1 MB", "1 GB", "1 GB", "12 GB", "6.5 GB", "20 GB"];
    assert_eq!(disks.map(disk_size), expected);
    let sizes = [0, 1, 999_000_000, 1_000_000_000, 12_340_000_000].map(size);
    assert_eq!(sizes, ["0 MB", "1 MB", "999 MB", "1.0 GB", "12.3 GB"]);
}

/// Somebody else can have made the library. Its folders may not lead to the files of
/// the person, who would empty the trash without a second thought.
#[cfg(unix)]
#[test]
fn a_trash_that_leads_elsewhere_destroys_nothing() {
    use std::os::unix::fs::symlink;
    let top = std::env::temp_dir().join(format!("vblub-trash-{}", std::process::id()));
    let (own, folder) = (top.join("own"), top.join("library"));
    let (trash, machines) = (folder.join("trash"), folder.join("machines"));
    fs::create_dir_all(own.join("photos")).unwrap();
    fs::write(own.join("letter"), "precious").unwrap();
    fs::write(own.join("photos/one"), "precious").unwrap();
    let is_there = || own.join("letter").exists() && own.join("photos/one").exists();

    fs::create_dir(&folder).unwrap();
    symlink(&own, &trash).unwrap();
    let emptied = Library::open(&folder).and_then(|library| {
        let items = library.trash()?;
        library.empty_trash(&items)
    });
    assert!(is_there(), "the person's files are gone: {emptied:?}");
    assert!(emptied.unwrap_err().contains("is a link"));

    // The link comes later than the library.
    fs::remove_file(&trash).unwrap();
    let library = Library::open(&folder).unwrap();
    fs::remove_dir(&trash).unwrap();
    symlink(&own, &trash).unwrap();
    assert!(library.trash().unwrap_err().contains("is a link"));
    let items = ["letter", "photos"].map(|name| Trashed {
        path: trash.join(name),
        title: name.into(),
        time: None,
    });
    let emptied = library.empty_trash(&items);
    assert!(is_there(), "the person's files are gone: {emptied:?}");
    assert!(emptied.unwrap_err().contains("is a link"));

    // Links in the trash go, and what they lead to stays.
    fs::remove_file(&trash).unwrap();
    fs::create_dir_all(trash.join("machine")).unwrap();
    symlink(&own, trash.join("linked")).unwrap();
    symlink(&own, trash.join("machine/run")).unwrap();
    library.empty_trash(&library.trash().unwrap()).unwrap();
    assert_eq!(library.trash(), Ok(vec![]));
    assert!(is_there());

    // The folder of the machines is no link either.
    fs::remove_dir(&machines).unwrap();
    symlink(&own, &machines).unwrap();
    assert!(Library::open(&folder).is_err_and(|error| error.contains("is a link")));
    // The library itself can be one: the person chose it.
    fs::remove_file(&machines).unwrap();
    symlink(&folder, top.join("chosen")).unwrap();
    assert_eq!(
        Library::open(&top.join("chosen")).unwrap().trash(),
        Ok(vec![])
    );
    fs::remove_dir_all(&top).unwrap();
}
