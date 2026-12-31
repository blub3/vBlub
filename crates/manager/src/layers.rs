//! Disks in layers. On top is the file that the machine writes. Below it are
//! frozen layers, `layer-` and a random number, which nobody ever writes again.
//!
//! Every machine has all layers that it needs in its own folder. If several
//! machines need the same one, each has a hard link to it: another name for the
//! same file, which takes its space only once and exists until the last name
//! is gone. So no machine depends on the folder of another one.
//!
//! `layers.json` tells what the layers looked like when they were frozen, and
//! which disk is being frozen right now. A manager can be killed between any
//! two steps; the next one that claims the machine finishes or takes back what
//! it finds.
//!
//! Somebody can get the folder of a machine from another person. So names from
//! its files are only used if they are those of layers and disks.

use crate::{
    images,
    library::{Claim, cannot, refuse_link, text},
    run,
    settings::{Disk, Settings},
    snapshots,
    steps::step,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, hash_map::RandomState},
    ffi::OsStr,
    fs::{self, File},
    hash::{BuildHasher, Hasher},
    io::{self, Read, Write},
    path::{Path, PathBuf},
};
use vblub_control::files::{self, Number, Sample};
use vblub_disk::{Access, BaseFormat, BaseName, CLUSTER_BITS, Qcow2};
use vblub_state::crc32;

const LIST: &str = "layers.json";
const VERSION: u32 = 1;
/// More than the longest list needs
const MAX_LIST: u64 = 1 << 20;
const PREFIX: &str = "layer-";
/// The header of a growing image is in there.
const START_BYTES: u64 = 4096;

/// What a layer looked like when it was frozen. Comparing all of it would take
/// minutes at each start.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Record {
    length: u64,
    /// CRC-32 of its first bytes
    start: u32,
}

/// A disk that is being frozen
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Freezing {
    /// The name of its file
    disk: String,
    layer: String,
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct List {
    version: u32,
    layers: BTreeMap<String, Record>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    freezing: Option<Freezing>,
    /// A layer that gets a new file, which is complete
    #[serde(default, skip_serializing_if = "Option::is_none")]
    replacing: Option<String>,
}

/// Whether a name is one that [`freeze`] gives
pub fn is_layer(name: &str) -> bool {
    let number = name.strip_prefix(PREFIX).and_then(|rest| {
        let raw = rest.strip_suffix(".img");
        raw.or_else(|| rest.strip_suffix(".qcow2"))
    });
    let is_digit = |c: u8| c.is_ascii_digit() || (b'a'..=b'f').contains(&c);
    number.is_some_and(|number| number.len() == 16 && number.bytes().all(is_digit))
}

/// Whether a machine has disks with this name, which it writes
pub fn is_disk(name: &str) -> bool {
    is_second_disk(name).is_some()
}

/// Whether the disk with this name is the second one, or None if there is no
/// such disk
fn is_second_disk(name: &str) -> Option<bool> {
    [false, true].into_iter().find(|is_second| {
        let names = [Disk::Growing, Disk::Fixed].map(|disk| disk.file_at(*is_second));
        names.contains(&Some(name))
    })
}

impl List {
    /// The first name that leads somewhere else
    fn wrong_name(&self) -> Option<&str> {
        let freezing = self.freezing.as_ref();
        let layers = self.layers.keys();
        let mut layers = layers
            .chain(freezing.map(|freezing| &freezing.layer))
            .chain(&self.replacing);
        let layer = layers.find(|name| !is_layer(name));
        let disk = freezing.map(|freezing| &freezing.disk);
        let disk = disk.filter(|name| is_second_disk(name).is_none());
        layer.or(disk).map(String::as_str)
    }

    fn read(folder: &Path) -> Result<Self, String> {
        refuse_link(folder)?;
        let path = folder.join(LIST);
        let json = match files::read_plain(&path, MAX_LIST) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: VERSION,
                    layers: BTreeMap::new(),
                    freezing: None,
                    replacing: None,
                });
            }
            result => result.map_err(cannot("read", &path))?,
        };
        let list: Self = serde_json::from_slice(&json)
            .map_err(|error| format!("{} is damaged: {error}", path.display()))?;
        if list.version != VERSION {
            return Err(format!(
                "{} belongs to another version of vBlub (format {})",
                path.display(),
                list.version
            ));
        }
        if let Some(name) = list.wrong_name() {
            let path = path.display();
            return Err(format!("{path} is damaged: impossible name {name:?}"));
        }
        Ok(list)
    }

    fn write(&self, folder: &Path) -> Result<(), String> {
        let mut json = serde_json::to_vec_pretty(self).expect("texts and numbers");
        json.push(b'\n');
        files::replace(&text(&folder.join(LIST))?, |file| file.write_all(&json))
    }
}

fn record(path: &Path) -> Result<Record, String> {
    let mut start = Vec::new();
    // Not through a link, which could lead to any file
    files::open_plain(path, File::options().read(true))
        .and_then(|file| {
            let length = file.metadata()?.len();
            file.take(START_BYTES).read_to_end(&mut start)?;
            Ok(Record {
                length,
                start: crc32(&start),
            })
        })
        .map_err(cannot("read", path))
}

fn protect(path: &Path) -> Result<(), String> {
    let protect = || {
        let metadata = path.symlink_metadata()?;
        // A link could lead to any file of the user.
        if !metadata.is_file() {
            return Err(io::Error::other("it is not a file"));
        }
        let mut permissions = metadata.permissions();
        if !permissions.readonly() {
            permissions.set_readonly(true);
            fs::set_permissions(path, permissions)?;
        }
        Ok(())
    };
    protect().map_err(cannot("protect", path))
}

/// Removes a second name of a file, or a file that was never used.
pub fn remove(path: &Path) -> Result<(), String> {
    match files::remove(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(cannot("remove", path)(error)),
        _ => files::sync_folder(path).map_err(cannot("remove", path)),
    }
}

pub fn link(from: &Path, to: &Path) -> Result<(), String> {
    let metadata = from.symlink_metadata().map_err(cannot("read", from))?;
    if !metadata.is_file() {
        return Err(format!("{} is not an ordinary file", from.display()));
    }
    fs::hard_link(from, to)
        .and_then(|()| files::sync_folder(to))
        .map_err(|error| {
            format!(
                "cannot give {} a second name: {error}. Linked disks need a file system with hard \
                 links, which FAT and exFAT do not have; a full clone works there, too",
                from.display()
            )
        })
}

/// The names of the layers below a disk, the lowest first
pub fn below(folder: &Path, disk: &str) -> Result<Vec<String>, String> {
    below_with(folder, disk, images::bases)
}

/// Also while the machine runs, see [`images::bases_to_show`]
pub fn below_to_show(folder: &Path, disk: &str) -> Result<Vec<String>, String> {
    below_with(folder, disk, images::bases_to_show)
}

fn below_with(
    folder: &Path,
    disk: &str,
    bases: impl Fn(&Path) -> Result<Vec<(PathBuf, BaseFormat)>, String>,
) -> Result<Vec<String>, String> {
    let mut layers = Vec::new();
    if Path::new(disk).extension() == Some(OsStr::new("qcow2")) {
        for (path, _) in bases(&folder.join(disk))? {
            let name = text(Path::new(path.file_name().unwrap_or_default()))?;
            if !is_layer(&name) {
                return Err(format!(
                    "{} is linked to {name:?}, which is not a layer of a machine",
                    folder.join(disk).display()
                ));
            }
            layers.push(name);
        }
    }
    layers.reverse();
    Ok(layers)
}

/// Gives a layer the number of the saved machines that belong to it, or the
/// sample of its file as it is now.
fn number(path: &Path, number: String) -> Result<(), String> {
    let file = files::open_plain(path, File::options().read(true));
    let sample = file.and_then(|file| Sample::take(&file));
    let number = Number {
        number,
        layer: Some(sample.map_err(cannot("read", path))?),
    };
    number.write(&text(&run::number_file(path)?)?)
}

pub(crate) fn read_number(path: &Path) -> Result<Option<String>, String> {
    let number = Number::read(&text(&run::number_file(path)?)?)
        .map_err(cannot("read the number of", path))?;
    Ok(number.map(|number| number.number))
}

pub(crate) fn remove_number(path: &Path) -> Result<(), String> {
    let file = run::number_file(path)?;
    match files::is_there(&file) {
        true => remove(&file),
        false => Ok(()),
    }
}

/// A layer that nothing needs any more, or that has another name
pub fn remove_layer(path: &Path) -> Result<(), String> {
    remove_number(path)?;
    remove(path)
}

/// An empty disk on top of a layer
pub fn create_top(folder: &Path, disk: &str, layer: &str) -> Result<(), String> {
    let is_raw = Path::new(layer).extension() == Some(OsStr::new("img"));
    let format = if is_raw {
        BaseFormat::Raw
    } else {
        BaseFormat::Qcow2
    };
    let base = images::open_base(&folder.join(layer), &format, 1)?;
    let name = BaseName::new(layer, format);
    files::replace(&text(&folder.join(disk))?, |file| {
        let file = file.try_clone()?;
        Qcow2::create_linked(file, &name, base, CLUSTER_BITS)?.flush()
    })
}

/// Freezes a disk, whose contents do not change: they are in a layer afterwards,
/// with an empty growing disk on top. If this fails, [`recover`] has to be called.
///
/// A disk that is still empty stays, so repeated clones add no layers.
///
/// Saved machines that belong to the disk still do so at any moment. The layer
/// gets their number, so they also belong to it.
pub fn freeze(claim: &mut Claim, is_second: bool) -> Result<(), String> {
    let folder = claim.folder.clone();
    let disk = claim.settings.disk_at(is_second);
    let (Some(old), Some(new)) = (disk.file_at(is_second), Disk::Growing.file_at(is_second)) else {
        return Ok(());
    };
    let path = folder.join(old);
    let saved = read_number(&path)?;
    if images::prepare_freeze(&path, disk == Disk::Growing)? {
        // A machine that was saved then knows the number of the layer, or else
        // the disk stands for it.
        if let (Some(saved), Some(layer)) = (saved, below(&folder, old)?.last()) {
            let layer = folder.join(layer);
            if read_number(&layer)?.is_none() {
                number(&layer, saved)?;
            }
        }
        return Ok(());
    }
    let random = RandomState::new().build_hasher().finish();
    let extension = if disk == Disk::Growing {
        "qcow2"
    } else {
        "img"
    };
    let layer = format!("{PREFIX}{random:016x}.{extension}");
    let mut list = List::read(&folder)?;
    list.layers.insert(layer.clone(), record(&path)?);
    list.freezing = Some(Freezing {
        disk: old.into(),
        layer: layer.clone(),
    });
    list.write(&folder)?;
    step()?;
    link(&path, &folder.join(&layer))?;
    step()?;
    if let Some(saved) = saved {
        number(&folder.join(&layer), saved.clone())?;
        step()?;
        if old != new {
            let layer = None;
            let number = Number {
                number: saved,
                layer,
            };
            number.write(&text(&run::number_file(&folder.join(new))?)?)?;
            step()?;
        }
    }
    // Everything below it is on the host's disk by now.
    create_top(&folder, new, &layer)?;
    step()?;
    if old != new {
        let mut settings = claim.settings.clone();
        settings.set_disk_at(is_second, Disk::Growing);
        claim.change(settings)?;
        step()?;
        // Its contents have the name of the layer.
        remove_layer(&path)?;
        step()?;
    }
    protect(&folder.join(&layer))?;
    step()?;
    list.freezing = None;
    list.write(&folder)
}

/// Finishes or takes back what a manager did not finish.
pub fn recover(folder: &Path, settings: &Settings) -> Result<(), String> {
    finish_replacing(folder)?;
    for name in files_of_layers(folder)? {
        // Half of a new file, which can be large, or the number of a layer that
        // is gone
        let layer = name.strip_suffix(".saved");
        if name.ends_with(".new")
            || layer.is_some_and(|layer| !files::is_there(&folder.join(layer)))
        {
            remove(&folder.join(name))?;
        }
    }
    let mut list = List::read(folder)?;
    let Some(Freezing { disk, layer }) = list.freezing.take() else {
        return Ok(());
    };
    let [first, second] = [false, true].map(|is_second| Disk::Growing.file_at(is_second));
    let is_second = is_second_disk(&disk).expect("it was checked");
    let new = if is_second { second } else { first }.expect("it has a file");
    let (old_path, new_path) = (folder.join(&disk), folder.join(new));
    let layer_path = folder.join(&layer);
    let is_linked = files::is_there(&new_path) && below(folder, new)?.last() == Some(&layer);
    if settings.disk_at(is_second) == Disk::Growing && is_linked {
        if disk != new {
            // The only name of the contents must not go.
            layer_path
                .symlink_metadata()
                .map_err(cannot("read", &layer_path))?;
            remove_layer(&old_path)?;
        }
    } else {
        // The disk is still the old one.
        old_path
            .symlink_metadata()
            .map_err(cannot("read", &old_path))?;
        if disk != new {
            remove_number(&new_path)?;
            if is_linked {
                remove(&new_path)?;
            }
        }
        remove(Path::new(&files::new_file(&text(&new_path)?)))?;
        remove_layer(&layer_path)?;
        list.layers.remove(&layer);
    }
    list.write(folder)
}

/// The layers that the disks and snapshots of a machine need
fn needed(folder: &Path, settings: &Settings) -> Result<BTreeSet<String>, String> {
    let mut needed = BTreeSet::new();
    for disk in settings.disk_files() {
        needed.extend(below(folder, disk)?);
    }
    for layer in snapshots::layers_of(folder)? {
        needed.extend(below(folder, &layer)?);
        needed.insert(layer);
    }
    Ok(needed)
}

/// Makes sure that the layers of a machine are as they were frozen, and that
/// nobody changes them by accident.
pub fn check(folder: &Path, settings: &Settings) -> Result<(), String> {
    let list = List::read(folder)?;
    // First, because a changed one may not even be readable.
    for (layer, old) in &list.layers {
        let path = folder.join(layer);
        if files::is_there(&path) && record(&path)? != *old {
            return Err(format!(
                "{} is not as it was when it was frozen. The disk above it does not fit to it any \
                 more, so the machine cannot be used until the old file is back, for example from \
                 a backup",
                path.display()
            ));
        }
    }
    for layer in needed(folder, settings)? {
        let path = folder.join(&layer);
        if !list.layers.contains_key(&layer) {
            return Err(format!("{} is not in {LIST}", path.display()));
        }
        // A manager may have been killed just before it did this.
        protect(&path)?;
    }
    Ok(())
}

fn files_of_layers(folder: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for item in fs::read_dir(folder).map_err(cannot("read", folder))? {
        let name = item.map_err(cannot("read", folder))?.file_name();
        if let Ok(name) = name.into_string()
            && name.starts_with(PREFIX)
        {
            names.push(name);
        }
    }
    Ok(names)
}

/// Layers that nothing in the machine needs
pub fn unused(folder: &Path, settings: &Settings) -> Result<Vec<String>, String> {
    let needed = needed(folder, settings)?;
    let mut names = files_of_layers(folder)?;
    names.retain(|name| is_layer(name) && !needed.contains(name));
    Ok(names)
}

/// Removes layers that nothing in the machine needs and that have another name
/// in `place`.
pub fn remove_shared(folder: &Path, settings: &Settings, place: &Path) -> Result<(), String> {
    let mut unused = unused(folder, settings)?;
    unused.retain(|layer| files::is_there(&place.join(layer)));
    for layer in &unused {
        remove_layer(&folder.join(layer))?;
    }
    forget(folder, &unused)
}

/// Takes layers out that no snapshot has any more, if only one other image is
/// linked to them. That one gets a new file with the contents of both.
pub fn merge_unmarked(folder: &Path, settings: &Settings) -> Result<(), String> {
    'again: loop {
        let marked = snapshots::layers_of(folder)?;
        let mut images: Vec<String> = needed(folder, settings)?.into_iter().collect();
        images.extend(settings.disk_files().map(String::from));
        let mut links = Vec::new();
        for image in images {
            if let Some(lower) = below(folder, &image)?.pop() {
                links.push((image, lower));
            }
        }
        for (upper, lower) in &links {
            let users = links.iter().filter(|(_, other)| other == lower).count();
            // Raw ones are whole disks, and often shared with other machines.
            if users == 1 && !marked.contains(lower) && lower.ends_with(".qcow2") {
                merge(folder, upper, lower)?;
                step()?;
                continue 'again;
            }
        }
        return Ok(());
    }
}

/// Writes `upper` again, so that it does not need `lower` any more.
fn merge(folder: &Path, upper: &str, lower: &str) -> Result<(), String> {
    let path = folder.join(upper);
    let open = |path: &Path| {
        let file = images::open(path, Access::Read)?;
        images::open_layer(path, file, Access::Read, 0)
    };
    let mut image = open(&path)?;
    let mut lower_image = open(&folder.join(lower))?;
    let base = match images::bases(&folder.join(lower))?.into_iter().next() {
        Some((base, format)) => {
            let name = text(Path::new(base.file_name().unwrap_or_default()))?;
            let base = images::open_base(&base, &format, 1)?;
            Some((BaseName::new(name, format), base))
        }
        None => None,
    };
    let new = PathBuf::from(files::new_file(&text(&path)?));
    let file = files::create(&new).map_err(cannot("create", &new))?;
    let copied = image.copy_without(&mut lower_image, base, file);
    if let Err(error) = copied {
        // Half a file is of no use, and may be what filled the disk.
        _ = fs::remove_file(&new);
        return Err(format!("cannot write {}: {error}", new.display()));
    }
    // Windows does not replace open files.
    drop((image, lower_image));
    step()?;
    if upper.starts_with(PREFIX) {
        let mut list = List::read(folder)?;
        list.replacing = Some(upper.into());
        list.write(folder)?;
        step()?;
        return finish_replacing(folder);
    }
    files::rename(&new, &path)
        .and_then(|()| files::sync_folder(&path))
        .map_err(cannot("replace", &path))
}

/// Replaces a layer by its new file, which is complete.
fn finish_replacing(folder: &Path) -> Result<(), String> {
    let mut list = List::read(folder)?;
    if let Some(layer) = list.replacing.take() {
        let path = folder.join(&layer);
        let new = PathBuf::from(files::new_file(&text(&path)?));
        if files::is_there(&new) {
            // Windows does not replace files that can only be read.
            remove(&path)?;
            step()?;
            files::rename(&new, &path)
                .and_then(|()| files::sync_folder(&path))
                .map_err(cannot("replace", &path))?;
            step()?;
        }
        protect(&path)?;
        // The guest sees the same there, so its saved machines still belong to it.
        if let Some(old) = read_number(&path)? {
            number(&path, old)?;
            step()?;
        }
        list.layers.insert(layer, record(&path)?);
        list.write(folder)?;
    }
    Ok(())
}

/// Forgets layers that are gone.
pub fn forget(folder: &Path, layers: &[String]) -> Result<(), String> {
    let mut list = List::read(folder)?;
    list.layers.retain(|name, _| !layers.contains(name));
    list.write(folder)
}

/// Gives a disk in another folder the contents of one that is frozen: the same
/// layers below an empty top.
pub fn share(folder: &Path, disk: &str, other: &Path) -> Result<(), String> {
    let layers = below(folder, disk)?;
    let top = layers.last().ok_or("the disk is not frozen")?;
    share_layers(folder, &layers, other)?;
    create_top(other, disk, top)
}

/// Gives layers names in another folder, too.
pub fn share_layers(folder: &Path, layers: &[String], other: &Path) -> Result<(), String> {
    let known = List::read(folder)?.layers;
    let mut list = List::read(other)?;
    for layer in layers {
        // Two disks can have the same one.
        if list.layers.contains_key(layer) {
            continue;
        }
        link(&folder.join(layer), &other.join(layer))?;
        if let Some(saved) = read_number(&folder.join(layer))? {
            number(&other.join(layer), saved)?;
        }
        if let Some(record) = known.get(layer) {
            list.layers.insert(layer.clone(), record.clone());
        }
    }
    list.write(other)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{library::Library, steps::kill_after};
    use std::{
        env,
        io::{Seek, SeekFrom},
        process,
    };
    use vblub_disk::Raw;

    pub struct Folder(pub PathBuf);

    impl Folder {
        /// The name of a folder that goes away with this
        pub fn new(name: &str) -> Self {
            Self(env::temp_dir().join(format!("vblub-{name}-{}", process::id())))
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    pub const SIZE: u64 = 1 << 20;

    pub fn contents(entry: &crate::Entry, disk: Disk, is_second: bool) -> Vec<u8> {
        let path = entry.folder.join(disk.file_at(is_second).unwrap());
        let mut data = Vec::new();
        if disk == Disk::Fixed {
            let file = File::open(path).unwrap();
            Raw::open(file, Access::Read)
                .unwrap()
                .read_to_end(&mut data)
                .unwrap();
        } else {
            let mut image = images::open_base(&path, &BaseFormat::Qcow2, 0).unwrap();
            image.read_to_end(&mut data).unwrap();
        }
        data
    }

    pub fn change(entry: &crate::Entry, disk: Disk, is_second: bool, byte: u8) {
        let path = entry.folder.join(disk.file_at(is_second).unwrap());
        let file = File::options().read(true).write(true).open(&path).unwrap();
        if disk == Disk::Fixed {
            Raw::open(file, Access::Write)
                .unwrap()
                .write_all(&[byte; 1000])
                .unwrap();
            return;
        }
        let mut image = images::open_layer(&path, file, Access::Write, 0).unwrap();
        image.seek(SeekFrom::Start(u64::from(byte) * 1000)).unwrap();
        image.write_all(&[byte; 1000]).unwrap();
        image.flush().unwrap();
    }

    /// A folder from somebody else must not lead to files outside of it.
    #[test]
    fn strange_names_touch_nothing() {
        let folder = Folder(env::temp_dir().join(format!("vblub-names-{}", process::id())));
        let library = Library::open(&folder.0).unwrap();
        let firmware = folder.0.join("rom").to_str().unwrap().into();
        let settings = Settings::for_tests(firmware, Disk::Growing);
        let entry = library.create(&settings, SIZE).unwrap();
        // Where each of the names would lead
        let victims = [
            folder.0.join("library/machines/x"),
            folder.0.join("machines/x"),
            folder.0.join("machines/layer-0123456789abcdef.img"),
            entry.folder.join("x"),
        ];
        for victim in &victims {
            fs::create_dir_all(victim.parent().unwrap()).unwrap();
            fs::write(victim, "precious").unwrap();
        }
        let absolute = victims[1].to_str().unwrap();
        let good = "layer-0123456789abcdef.qcow2";
        let mut names = vec![
            "../x",
            "..\\x",
            absolute,
            "x",
            "",
            "layer-0123456789abcdef",
            "layer-0123456789ABCDEF.img",
            "layer-0123456789abcde.img",
            "../layer-0123456789abcdef.img",
            "layer-/../../x.img",
            "layer-0123456789abcdef.img/../x",
        ];
        let record = serde_json::json!({ "length": 8, "start": 1 });
        let test = |list: serde_json::Value, name: &str| {
            fs::write(entry.folder.join(LIST), list.to_string()).unwrap();
            let problem = library.claim(&entry).unwrap_err();
            assert!(problem.contains("impossible name"), "{name}: {problem}");
            for victim in &victims {
                assert_eq!(fs::read(victim).unwrap(), b"precious", "{name}");
                assert!(!victim.metadata().unwrap().permissions().readonly());
            }
            assert!(entry.folder.join("disk.qcow2").exists());
        };
        for name in &names {
            let freezing = serde_json::json!({ "disk": "disk.qcow2", "layer": name });
            test(
                serde_json::json!({ "version": 1, "layers": {}, "freezing": freezing }),
                name,
            );
            test(
                serde_json::json!({ "version": 1, "layers": { *name: record } }),
                name,
            );
            test(
                serde_json::json!({ "version": 1, "layers": {}, "replacing": name }),
                name,
            );
        }
        names.extend([good, "machine.json", "disk3.img"]);
        for name in &names {
            let freezing = serde_json::json!({ "disk": name, "layer": good });
            test(
                serde_json::json!({ "version": 1, "layers": {}, "freezing": freezing }),
                name,
            );
        }
        fs::remove_file(entry.folder.join(LIST)).unwrap();
        drop(library.claim(&entry).unwrap());

        // Names in the image itself
        let disk = entry.folder.join("disk.qcow2");
        for name in names
            .iter()
            .filter(|name| !name.is_empty() && **name != good)
        {
            fs::remove_file(&disk).unwrap();
            let mut options = File::options();
            let file = options.read(true).write(true).create_new(true);
            let link = BaseName::new(*name, BaseFormat::Raw);
            let base = Box::new(io::Cursor::new(vec![0; 4096]));
            Qcow2::create_linked(file.open(&disk).unwrap(), &link, base, CLUSTER_BITS).unwrap();
            let problem = library.claim(&entry).unwrap_err();
            assert!(problem.contains("is linked to"), "{name}: {problem}");
            for victim in &victims {
                assert_eq!(fs::read(victim).unwrap(), b"precious", "{name}");
            }
        }
    }

    /// Nor may a layer be a link to such a file.
    #[cfg(unix)]
    #[test]
    fn layers_are_no_links() {
        let folder = Folder(env::temp_dir().join(format!("vblub-links-{}", process::id())));
        let library = Library::open(&folder.0).unwrap();
        let firmware = folder.0.join("rom").to_str().unwrap().into();
        let settings = Settings::for_tests(firmware, Disk::Growing);
        let entry = library.create(&settings, SIZE).unwrap();
        change(&entry, Disk::Growing, false, 7);
        freeze(&mut library.claim(&entry).unwrap(), false).unwrap();
        let layer = &below(&entry.folder, "disk.qcow2").unwrap()[0];
        let layer = entry.folder.join(layer);
        let outside = folder.0.join("outside");
        fs::copy(&layer, &outside).unwrap();
        let mut permissions = outside.metadata().unwrap().permissions();
        std::os::unix::fs::PermissionsExt::set_mode(&mut permissions, 0o600);
        fs::set_permissions(&outside, permissions).unwrap();
        fs::remove_file(&layer).unwrap();
        std::os::unix::fs::symlink(&outside, &layer).unwrap();
        let problem = library.claim(&entry).unwrap_err();
        assert!(problem.contains("it is a link"), "{problem}");
        assert!(!outside.metadata().unwrap().permissions().readonly());
    }

    /// The number that a saved machine on this disk needs now
    pub fn number_of(folder: &Path, disk: &str) -> Option<String> {
        let path = folder.join(disk);
        let is_growing = disk.ends_with(".qcow2");
        if images::prepare_freeze(&path, is_growing).unwrap() {
            let layer = below(folder, disk).unwrap().pop().unwrap();
            if let Some(number) = known_number(&folder.join(layer)) {
                return Some(number);
            }
        }
        read_number(&path).unwrap()
    }

    /// The number of a layer, whose sample has to be right
    pub fn known_number(layer: &Path) -> Option<String> {
        let number = Number::read(run::number_file(layer).unwrap().to_str().unwrap()).unwrap()?;
        let sample = Sample::take(&File::open(layer).unwrap()).unwrap();
        assert_eq!(number.layer, Some(sample));
        Some(number.number)
    }

    pub fn give_number(folder: &Path, disk: &str, number: &str) {
        let number = Number {
            number: number.into(),
            layer: None,
        };
        let path = run::number_file(&folder.join(disk)).unwrap();
        number.write(path.to_str().unwrap()).unwrap();
    }

    /// Wherever a manager is killed, saved machines still belong to the disk.
    #[test]
    fn frozen_disks_keep_their_numbers() {
        for kind in [Disk::Growing, Disk::Fixed] {
            for steps in 0.. {
                let folder = Folder::new(&format!("numbers-{kind:?}-{steps}"));
                let library = Library::open(&folder.0).unwrap();
                let firmware = folder.0.join("rom").to_str().unwrap().into();
                let settings = Settings::for_tests(firmware, kind);
                let entry = library.create(&settings, SIZE).unwrap();
                change(&entry, kind, false, 7);
                give_number(&entry.folder, kind.file().unwrap(), "seven");
                let mut claim = library.claim(&entry).unwrap();
                let result = kill_after(steps, || freeze(&mut claim, false));
                drop(claim);
                let number = |disk: Disk| number_of(&entry.folder, disk.file().unwrap());
                let mut claim = library.claim(&entry).unwrap();
                assert_eq!(number(claim.settings.disk).unwrap(), "seven", "{steps}");
                freeze(&mut claim, false).unwrap();
                assert_eq!(number(Disk::Growing).unwrap(), "seven", "{steps}");
                // Nothing is left of a disk of fixed size.
                assert!(!entry.folder.join("run/disk.img.saved").exists());

                // The machine ran, and was saved again before it wrote anything.
                remove_number(&entry.folder.join("disk.qcow2")).unwrap();
                give_number(&entry.folder, "disk.qcow2", "eight");
                freeze(&mut claim, false).unwrap();
                assert_eq!(number(Disk::Growing).unwrap(), "seven");
                let layer = below(&entry.folder, "disk.qcow2").unwrap().pop().unwrap();
                remove_number(&entry.folder.join(layer)).unwrap();
                freeze(&mut claim, false).unwrap();
                assert_eq!(number(Disk::Growing).unwrap(), "eight");
                if result.is_ok() {
                    assert!(steps >= 5);
                    break;
                }
            }
        }
    }

    /// A manager that is killed at any point leaves the same disk, and the next
    /// one leaves nothing half done.
    #[test]
    fn freezing_can_stop_anywhere() {
        for (kind, is_second) in [
            (Disk::Growing, false),
            (Disk::Fixed, false),
            (Disk::Growing, true),
            (Disk::Fixed, true),
        ] {
            let mut finished = false;
            for steps in 0.. {
                let folder = Folder::new(&format!("freeze-{kind:?}-{is_second}-{steps}"));
                let library = Library::open(&folder.0).unwrap();
                let firmware = folder.0.join("rom").to_str().unwrap().into();
                let first = if is_second { Disk::Growing } else { kind };
                let settings = Settings::for_tests(firmware, first);
                let entry = library.create(&settings, SIZE).unwrap();
                if is_second {
                    library.add_disk(&entry, kind, SIZE).unwrap();
                }
                change(&entry, kind, is_second, 7);
                let before = contents(&entry, kind, is_second);

                let mut claim = library.claim(&entry).unwrap();
                let result = kill_after(steps, || freeze(&mut claim, is_second));
                drop(claim);

                // All of it happens again and again without a change.
                for _ in 0..2 {
                    let claim = library.claim(&entry).unwrap();
                    let now = claim.settings.disk_at(is_second);
                    drop(claim);
                    assert!(contents(&entry, now, is_second) == before);
                    let layers = below(&entry.folder, now.file_at(is_second).unwrap()).unwrap();
                    let files = fs::read_dir(&entry.folder).unwrap();
                    let mut names: Vec<_> = files
                        .map(|file| file.unwrap().file_name().into_string().unwrap())
                        .filter(|name| !name.ends_with(".lock") && name != LIST)
                        .collect();
                    names.sort();
                    let mut expected = vec!["machine.json".to_string(), run::FOLDER.into()];
                    if is_second {
                        expected.push("disk.qcow2".into());
                    }
                    expected.push(now.file_at(is_second).unwrap().into());
                    expected.extend(layers.iter().cloned());
                    expected.sort();
                    assert_eq!(names, expected, "after {steps} steps");
                    for layer in &layers {
                        let layer = entry.folder.join(layer).metadata().unwrap();
                        assert!(layer.permissions().readonly(), "after {steps} steps");
                    }
                    let list = List::read(&entry.folder).unwrap();
                    assert!(list.freezing.is_none());
                    assert_eq!(list.layers.len(), layers.len());
                }
                // Nothing was lost, so nothing had to go to the trash.
                assert_eq!(fs::read_dir(folder.0.join("trash")).unwrap().count(), 0);

                // It still works after that.
                let mut claim = library.claim(&entry).unwrap();
                freeze(&mut claim, is_second).unwrap();
                let layers = || below(&entry.folder, Disk::Growing.file_at(is_second).unwrap());
                assert_eq!(layers().unwrap().len(), 1);
                freeze(&mut claim, is_second).unwrap();
                assert_eq!(layers().unwrap().len(), 1, "it was empty");
                change(&entry, Disk::Growing, is_second, 9);
                let after = contents(&entry, Disk::Growing, is_second);
                freeze(&mut claim, is_second).unwrap();
                assert_eq!(layers().unwrap().len(), 2);
                assert!(contents(&entry, Disk::Growing, is_second) == after);
                assert!(after != before);
                drop(claim);
                drop(library.claim(&entry).unwrap());
                finished = result.is_ok();
                if finished {
                    // As many as there are
                    assert!(steps >= 4);
                    break;
                }
            }
            assert!(finished);
        }
    }
}
