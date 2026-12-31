//! Changes the files of disks that no machine uses.
//!
//! A layer and its base are in the same folder. The name of a base stands in
//! the image, where a guest or somebody else may have written it, so no other
//! folder is ever looked into.
//!
//! Every function locks what it uses, like a machine that runs, and refuses
//! images that a saved machine may belong to.

use crate::{
    library::{cannot, text},
    run,
};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Component, Path, PathBuf},
};
use vblub_control::files;
use vblub_disk::{Access, Base, BaseFormat, Dmg, Error, Opened, Qcow2, Raw};

/// More layers would be a loop.
const MAX_LAYERS: usize = 100;

pub(crate) fn unusable(path: &Path) -> impl Fn(Error) -> String + '_ {
    move |error| format!("cannot use {}: {error}", path.display())
}

/// Opens an image of a machine for one user who writes, or several who read. Somebody else
/// can have made the folder, so not through a link, which could lead to any file.
pub(crate) fn open(path: &Path, access: Access) -> Result<File, String> {
    let is_writer = access == Access::Write;
    let file = files::open_plain(path, File::options().read(true).write(is_writer));
    lock(file, path, is_writer)
}

/// The same for one that the person chose, which can be a link
pub(crate) fn open_chosen(path: &Path) -> Result<File, String> {
    let file = files::open_file(path, File::options().read(true));
    lock(file, path, false)
}

fn lock(file: io::Result<File>, path: &Path, is_writer: bool) -> Result<File, String> {
    let file = file.map_err(cannot("open", path))?;
    files::lock(&file, &text(path)?, is_writer)?;
    Ok(file)
}

/// Refuses the image of a CD or DVD if it is in a format of Apple that cannot be
/// read. Everything else is a raw image, or a drive of this computer.
pub fn check_disc(path: &Path) -> Result<(), String> {
    let metadata = fs::metadata(path).map_err(cannot("read", path))?;
    if !metadata.is_file() {
        return Ok(());
    }
    // It could become a pipe by now, which would wait for its other side.
    let file = files::open_file(path, File::options().read(true)).map_err(cannot("open", path))?;
    if Dmg::is_one(&file).map_err(unusable(path))? {
        Dmg::open(file).map_err(unusable(path))?;
    }
    Ok(())
}

/// The base of an image and its format
fn base_of(path: &Path, image: &Opened) -> Result<Option<(PathBuf, BaseFormat)>, String> {
    let Some(base) = image.base() else {
        return Ok(None);
    };
    let mut parts = Path::new(&base.name).components();
    match (parts.next(), parts.next()) {
        (Some(Component::Normal(name)), None) if name == OsStr::new(&base.name) => {
            Ok(Some((path.with_file_name(name), base.format.clone())))
        }
        _ => Err(format!(
            "{} is linked to {:?}, which is not in the same folder",
            path.display(),
            base.name
        )),
    }
}

/// Opens a base for reading, with everything below it.
pub(crate) fn open_base(
    path: &Path,
    format: &BaseFormat,
    layers: usize,
) -> Result<Box<dyn Base>, String> {
    let file = open(path, Access::Read)?;
    match format {
        BaseFormat::Raw => {
            let image = Raw::open(file, Access::Read).map_err(unusable(path))?;
            Ok(Box::new(image))
        }
        BaseFormat::Qcow2 => Ok(Box::new(open_layer(path, file, Access::Read, layers)?)),
        BaseFormat::Other(_) | BaseFormat::Missing => {
            Err(format!("the format of {} is not known", path.display()))
        }
    }
}

pub(crate) fn open_layer(
    path: &Path,
    file: File,
    access: Access,
    layers: usize,
) -> Result<Qcow2, String> {
    let image = Qcow2::open(file, access).map_err(unusable(path))?;
    let image = match base_of(path, &image)? {
        None => image.without_base(),
        Some(_) if layers == MAX_LAYERS => {
            return Err(format!("{} has too many layers below it", path.display()));
        }
        Some((base, format)) => image.with_base(open_base(&base, &format, layers + 1)?),
    };
    image.map_err(unusable(path))
}

/// Not even its state in the trash may lose its disk.
pub(crate) fn refuse_saved(path: &Path) -> Result<(), String> {
    // Beside it, too: it can be that of somebody who uses `vblub` alone.
    let beside = PathBuf::from(files::number_file(&text(path)?));
    for number in [run::number_file(path)?, beside] {
        match number.symlink_metadata() {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(cannot("read", &number)(error)),
            Ok(_) => {
                return Err(format!(
                    "a saved machine may belong to {}; start the machine and switch it off first",
                    path.display()
                ));
            }
        }
    }
    Ok(())
}

/// The images below a growing one with their formats, the uppermost first
pub(crate) fn bases(path: &Path) -> Result<Vec<(PathBuf, BaseFormat)>, String> {
    bases_with(path, |path| open(path, Access::Read))
}

/// The same for somebody who only wants to show it. Locks nothing, so that this
/// works while a machine runs, and a machine can start meanwhile.
pub(crate) fn bases_to_show(path: &Path) -> Result<Vec<(PathBuf, BaseFormat)>, String> {
    bases_with(path, open_to_show)
}

/// Locks nothing.
fn open_to_show(path: &Path) -> Result<File, String> {
    files::open_plain(path, File::options().read(true)).map_err(cannot("open", path))
}

fn bases_with(
    path: &Path,
    open: impl Fn(&Path) -> Result<File, String>,
) -> Result<Vec<(PathBuf, BaseFormat)>, String> {
    let mut found: Vec<(PathBuf, BaseFormat)> = Vec::new();
    loop {
        let upper = match found.last() {
            None => path,
            Some((path, BaseFormat::Qcow2)) => path,
            // `vblub` and `open_base` refuse unknown ones.
            Some(_) => break,
        };
        let image = Qcow2::open(open(upper)?, Access::Read);
        let Some(base) = base_of(upper, &image.map_err(unusable(upper))?)? else {
            break;
        };
        if found.len() == MAX_LAYERS {
            return Err(format!("{} has too many layers below it", path.display()));
        }
        found.push(base);
    }
    Ok(found)
}

/// Makes sure that nobody uses a disk and that everything in it is on the host's
/// disk. Returns true if it is linked and still empty, so that the layer below
/// it has its contents already. A disk that became larger has more than that.
pub(crate) fn prepare_freeze(path: &Path, is_growing: bool) -> Result<bool, String> {
    let file = open(path, Access::Write)?;
    file.sync_all().map_err(cannot("write", path))?;
    if !is_growing {
        return Ok(false);
    }
    let image = Qcow2::open(file, Access::Read).map_err(unusable(path))?;
    let Some((base, format)) = base_of(path, &image)?.filter(|_| image.is_empty()) else {
        return Ok(false);
    };
    let size = open_base(&base, &format, 1)?
        .seek(SeekFrom::End(0))
        .map_err(cannot("read", &base))?;
    Ok(image.size() == size)
}

/// The bytes that the guest sees. Locks nothing, so that a machine can start
/// meanwhile.
pub(crate) fn size(path: &Path, is_growing: bool) -> Result<u64, String> {
    let file = open_to_show(path)?;
    if is_growing {
        let image = Qcow2::open(file, Access::Read).map_err(unusable(path))?;
        return Ok(image.size());
    }
    Ok(file.metadata().map_err(cannot("read", path))?.len())
}

/// Adds empty space at the end of a disk.
pub(crate) fn enlarge(path: &Path, is_growing: bool, size: u64) -> Result<(), String> {
    use std::io::Write;
    refuse_saved(path)?;
    let old = self::size(path, is_growing)?;
    if size <= old {
        return Err(format!(
            "a disk can only become larger; this one has {:.1} GB",
            old as f64 / f64::from(1 << 30)
        ));
    }
    let file = open(path, Access::Write)?;
    if is_growing {
        let mut image = open_layer(path, file, Access::Write, 0)?;
        image.enlarge(size).map_err(unusable(path))?;
        return image.flush().map_err(cannot("write", path));
    }
    let mut image = Raw::open(file, Access::Write).map_err(unusable(path))?;
    image.enlarge(size).map_err(unusable(path))?;
    image.flush().map_err(cannot("write", path))
}

/// Copies a disk with everything below it into one new file.
pub(crate) fn copy_whole(path: &Path, new: &Path, is_growing: bool) -> Result<(), String> {
    let file = open(path, Access::Read)?;
    let is_linked = is_growing && !bases(path)?.is_empty();
    if !is_linked {
        // Some systems share the space of such copies until one is changed.
        fs::copy(path, new).map_err(cannot("copy", path))?;
        let new_file = File::options().write(true).open(new);
        let result = new_file.and_then(|new| new.sync_all());
        return result.map_err(cannot("write", new));
    }
    let mut image = open_layer(path, file, Access::Read, 0)?;
    let mut options = File::options();
    let new_file = options.read(true).write(true).create_new(true).open(new);
    let new_file = new_file.map_err(cannot("create", new))?;
    image.copy_whole(new_file).map_err(unusable(path))
}

/// Replaces an image by one with the same contents and without unused space.
/// Returns how many bytes the file had and has.
pub fn compact(path: &Path) -> Result<(u64, u64), String> {
    refuse_saved(path)?;
    let file = open(path, Access::Write)?;
    let size = || path.metadata().map_err(cannot("read", path));
    let old = size()?.len();
    let mut image = open_layer(path, file, Access::Write, 0)?;
    files::replace(&text(path)?, move |new| {
        // The old image is closed when this returns, before it is replaced.
        Ok(image.copy_compact(new.try_clone()?)?)
    })?;
    Ok((old, size()?.len()))
}

/// Copies the contents of the base into a layer, which does not need it any
/// more then. The base stays as it is, so others may use it, too.
pub fn detach(layer: &Path) -> Result<(), String> {
    refuse_saved(layer)?;
    let file = open(layer, Access::Write)?;
    let mut image = open_layer(layer, file, Access::Write, 0)?;
    image.detach().map_err(unusable(layer))
}

/// Refuses a base that another image than `layer` is linked to.
fn refuse_shared(base: &Path, layer: &Path) -> Result<(), String> {
    let same = |one: &Path, other: &Path| -> io::Result<bool> {
        Ok(fs::canonicalize(one)? == fs::canonicalize(other)?)
    };
    let folder = base.parent().unwrap_or(Path::new("."));
    let unreadable = cannot("read", folder);
    for item in fs::read_dir(folder).map_err(&unreadable)? {
        let path = item.map_err(&unreadable)?.path();
        // Windows does not let others read a file that somebody locked.
        let is_lock = path.extension() == Some(OsStr::new("lock"));
        // An image behind a link has its base there, too.
        let is_file = path.symlink_metadata().is_ok_and(|it| it.is_file());
        if is_lock || !is_file || same(&path, layer).map_err(cannot("read", &path))? {
            continue;
        }
        // If it cannot be read, it might be linked.
        let mut file = File::open(&path).map_err(cannot("read", &path))?;
        let mut start = Vec::new();
        file.by_ref()
            .take(4)
            .read_to_end(&mut start)
            .and_then(|_| file.seek(SeekFrom::Start(0)))
            .map_err(cannot("read", &path))?;
        if start != b"QFI\xfb" {
            continue;
        }
        let image = Qcow2::open(file, Access::Read).map_err(unusable(&path))?;
        if let Some((other, _)) = base_of(&path, &image)?
            && same(&other, base).unwrap_or(false)
        {
            return Err(format!(
                "{} is also the base of {}",
                base.display(),
                path.display()
            ));
        }
    }
    Ok(())
}

/// Merges a layer into its base, which then takes the place of the layer. After
/// an interruption, this can be repeated.
///
/// Images in other folders and new layers are not noticed: only whoever
/// manages the folder can make sure that there are none.
pub fn merge(layer: &Path) -> Result<(), String> {
    refuse_saved(layer)?;
    let file = open(layer, Access::Write)?;
    let image = Qcow2::open(file, Access::Read).map_err(unusable(layer))?;
    let (base, format) = base_of(layer, &image)?
        .ok_or_else(|| format!("{} is not linked to another image", layer.display()))?;
    refuse_saved(&base)?;
    refuse_shared(&base, layer)?;
    let file = open(&base, Access::Write)?;
    if format != BaseFormat::Qcow2 {
        // The file of the layer would suddenly have another format.
        return Err(format!(
            "{} is not a growing disk; detach the layer from it instead",
            base.display()
        ));
    }
    let mut target = open_layer(&base, file, Access::Write, 1)?;
    image.merge_into(&mut target).map_err(unusable(&base))?;
    // Windows does not rename open files.
    drop(target);
    files::rename(&base, layer)
        .and_then(|()| files::sync_folder(layer))
        .map_err(cannot("replace", layer))
}
