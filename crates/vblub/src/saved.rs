//! Files with a saved machine.
//!
//! A file is `vBlubSav`, the length of the description (32 bits,
//! little-endian), the description in JSON, and what `Machine::save` writes. The
//! description tells which contents the drives had, because the machine cannot
//! continue with others.
//!
//! For that, saving puts a random number into the state and into a small file
//! next to the image of the hard disk, or in the folder that somebody gave for
//! these. The file goes away before a machine runs
//! with the image, whether it writes or not. So the number is only there while
//! the image is as it was when the state was saved. Whoever copies or renames
//! an image together with its states has to do the same with that file.
//!
//! An image can also be frozen: it becomes a layer that nobody writes any more,
//! with an empty image on top. As long as that is empty, the guest sees what it
//! saw before, so the states of the layer fit. Whoever freezes an image gives
//! the layer its number, which stays there together with a sample of the layer.
//! If layers are merged, a layer gets another file with the same contents for
//! the guest: the number stays, and the sample becomes that of the new file. So
//! the number tells which layer it is, and the sample whether its file is the
//! right one. This program never writes next to a layer.

use serde::{Deserialize, Serialize};
use std::{
    collections::hash_map::RandomState,
    fs::File,
    hash::{BuildHasher, Hasher},
    io::{self, Read, Write},
    path::Path,
    time::{Duration, SystemTime},
};
use vblub_control::files::remove;
use vblub_control::files::sync_folder;
use vblub_control::files::{Number, Sample};
pub use vblub_control::files::{lock, lock_file, new_file, number_file, replace, reserve};
use vblub_disk::{Access, BaseFormat, Qcow2};
use vblub_machine::Machine;

const MAGIC: [u8; 8] = *b"vBlubSav";
const VERSION: u32 = 1;
/// More than any description needs
const MAX_DESCRIPTION: u32 = 1 << 20;

/// The image of a drive, which the machine uses at the same time
pub struct Image {
    /// Where it is connected
    pub place: &'static str,
    pub path: String,
    pub file: File,
    /// The file for its number, if it is writable. One that was handed over has none:
    /// it belongs to a single saved machine, and its manager throws it away.
    pub number: Option<String>,
    /// Size and sample of something that is no file, from the start
    pub known: Option<(u64, u32)>,
    /// The one that it is linked to
    pub below: Option<String>,
}

/// What tells one state of an image from another without reading all of it
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Fingerprint {
    place: String,
    length: u64,
    /// The number next to the image; none if it is only read
    number: Option<String>,
    /// CRC-32 of the pieces
    samples: u32,
}

/// A layer directly below an image that has nothing of its own
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Layer {
    place: String,
    number: String,
}

#[derive(Serialize, Deserialize)]
struct Description {
    version: u32,
    /// When the machine stopped to run, in seconds since 1970
    paused: u64,
    /// How many seconds its clock was ahead of universal time. Earlier versions
    /// had only that.
    #[serde(default)]
    ahead: i32,
    drives: Vec<Fingerprint>,
    /// The layers below those that were empty. Earlier versions had none.
    #[serde(default)]
    below: Vec<Layer>,
}

fn fingerprint(image: &Image) -> io::Result<Fingerprint> {
    if let Some((length, samples)) = image.known {
        return Ok(Fingerprint {
            place: image.place.into(),
            length,
            number: None,
            samples,
        });
    }
    // It shares its position with the file of the machine, which sets that
    // before every access and does not run now.
    let sample = Sample::take(&image.file)?;
    Ok(Fingerprint {
        place: image.place.into(),
        length: sample.length,
        number: match &image.number {
            Some(path) => Number::read(path)?.map(|number| number.number),
            None => None,
        },
        samples: sample.pieces,
    })
}

/// None if the image has something of its own, or if it is not certain which
/// layer is below it
fn layer_below(image: &Image) -> io::Result<Option<Layer>> {
    let Some(path) = &image.below else {
        return Ok(None);
    };
    let Some(Number {
        number,
        layer: Some(sample),
    }) = Number::read(&number_file(path))?
    else {
        return Ok(None);
    };
    let top = Qcow2::open(image.file.try_clone()?, Access::Read)?;
    let file = File::open(path)?;
    let size = match top.base().map(|base| &base.format) {
        Some(BaseFormat::Raw) => file.metadata()?.len(),
        Some(BaseFormat::Qcow2) => Qcow2::open(file.try_clone()?, Access::Read)?.size(),
        _ => return Ok(None),
    };
    // One that became larger shows the guest more than the layer.
    let is_empty = top.is_empty() && top.size() == size;
    let is_known = is_empty && Sample::take(&file)? == sample;
    Ok(is_known.then(|| Layer {
        place: image.place.into(),
        number,
    }))
}

/// Gives the images numbers. One that did not change since it got its number
/// keeps that, so that several states can belong to it.
fn number_images(images: &[Image]) -> Result<(), String> {
    for path in images.iter().filter_map(|image| image.number.as_ref()) {
        let old = Number::read(path);
        if old
            .map_err(|error| format!("cannot read {path}: {error}"))?
            .is_some()
        {
            continue;
        }
        // The standard library starts each of these with random numbers.
        let random = || RandomState::new().build_hasher().finish();
        let number = Number {
            number: format!("{:016x}{:016x}", random(), random()),
            layer: None,
        };
        number.write(path)?;
    }
    Ok(())
}

/// Has to be called each time before a machine starts to run: no state belongs
/// to the images any more.
pub fn forget_states(images: &[Image]) -> Result<(), String> {
    for path in images.iter().filter_map(|image| image.number.as_ref()) {
        let path = Path::new(path);
        match remove(path) {
            Ok(()) => sync_folder(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error),
        }
        .map_err(|error| format!("cannot remove {}: {error}", path.display()))?;
    }
    Ok(())
}

fn unreadable(image: &Image) -> impl Fn(io::Error) -> String + '_ {
    move |error| format!("cannot read {}: {error}", image.path)
}

fn fingerprints(images: &[Image]) -> Result<Vec<Fingerprint>, String> {
    let all = images
        .iter()
        .map(|image| fingerprint(image).map_err(unreadable(image)));
    all.collect()
}

/// Makes sure that everything the guest wrote survives a failure of the
/// computer.
pub fn sync(images: &[Image]) -> Result<(), String> {
    for image in images.iter().filter(|image| image.number.is_some()) {
        let result = image.file.sync_all();
        result.map_err(|error| format!("cannot write {}: {error}", image.path))?;
    }
    Ok(())
}

/// Saves a machine that does not run since `paused`. `images` are those of its
/// drives, and `ahead` is that of its clock.
pub fn save(
    machine: &mut Machine,
    images: &[Image],
    paused: SystemTime,
    ahead: i32,
    path: &str,
) -> Result<(), String> {
    // A drive can still be writing what the guest wanted before the pause.
    let flushed = machine.flush_drives();
    flushed.map_err(|error| format!("cannot write the images of the drives: {error}"))?;
    sync(images)?;
    number_images(images)?;
    let paused = paused.duration_since(SystemTime::UNIX_EPOCH);
    // The nearest second, or clocks would get ahead with each saving
    let paused = paused.unwrap_or_default() + Duration::from_millis(500);
    let description = Description {
        version: VERSION,
        paused: paused.as_secs(),
        ahead,
        drives: fingerprints(images)?,
        // A machine must not be lost because of this.
        below: images
            .iter()
            .filter_map(|image| layer_below(image).ok().flatten())
            .collect(),
    };
    let description = serde_json::to_vec(&description).map_err(|error| error.to_string())?;
    replace(path, |file| {
        file.write_all(&MAGIC)?;
        file.write_all(&(description.len() as u32).to_le_bytes())?;
        file.write_all(&description)?;
        machine.save(file)
    })
}

/// Turns a new machine into the saved one, if its drives are still the same.
/// Also returns when that stopped to run, and how far its clock was ahead.
pub fn restore(
    machine: Machine,
    images: &[Image],
    path: &str,
) -> Result<(Machine, SystemTime, i32), String> {
    let unreadable = |error: io::Error| format!("cannot read {path}: {error}");
    let mut file = File::open(path).map_err(unreadable)?;
    let description = read_description(&mut file)
        .map_err(unreadable)?
        .map_err(|problem| format!("{path} {problem}"))?;
    compare(&description, images)?;
    let machine = machine
        .restore(&mut file)
        .map_err(|error| format!("cannot restore {path}: {error}"))?;
    if file.read(&mut [0]).map_err(unreadable)? != 0 {
        return Err(format!("{path} is longer than expected"));
    }
    let paused = SystemTime::UNIX_EPOCH.checked_add(Duration::from_secs(description.paused));
    let paused = paused.unwrap_or_else(SystemTime::now);
    Ok((machine, paused, description.ahead))
}

/// The outer error is one of the computer, the inner one of the file.
fn read_description(file: &mut impl Read) -> io::Result<Result<Description, String>> {
    let mut start = Vec::new();
    file.take(MAGIC.len() as u64 + 4).read_to_end(&mut start)?;
    let Some((magic, length)) = start.split_first_chunk() else {
        return Ok(Err("does not contain a saved machine".into()));
    };
    if *magic != MAGIC {
        return Ok(Err("does not contain a saved machine".into()));
    }
    let length = length.try_into().map_or(u32::MAX, u32::from_le_bytes);
    let mut description = Vec::new();
    file.take(length.min(MAX_DESCRIPTION).into())
        .read_to_end(&mut description)?;
    // Only the version is certain to be there in every version.
    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }
    match serde_json::from_slice(&description) {
        Ok(Version { version: VERSION }) => {}
        Ok(Version { version }) => {
            return Ok(Err(format!(
                "was saved by another version of vBlub (format {version})"
            )));
        }
        Err(_) => return Ok(Err("is damaged".into())),
    }
    Ok(serde_json::from_slice(&description).map_err(|_| "is damaged".into()))
}

/// Explains the first difference.
fn compare(description: &Description, images: &[Image]) -> Result<(), String> {
    let saved = &description.drives;
    let now = fingerprints(images)?;
    if let Some(missing) = saved
        .iter()
        .find(|saved| now.iter().all(|now| now.place != saved.place))
    {
        return Err(format!(
            "the saved machine had a drive that this one lacks: {}",
            missing.place
        ));
    }
    for (now, image) in now.iter().zip(images) {
        let Some(saved) = saved.iter().find(|saved| saved.place == now.place) else {
            return Err(format!(
                "the saved machine did not have the drive {}",
                now.place
            ));
        };
        let difference = if saved.length != now.length {
            "it has another size"
        } else if saved.samples != now.samples {
            "it has other contents"
        } else if image.number.is_some() && (now.number.is_none() || saved.number != now.number) {
            "a machine ran with it since then, or it was copied without the file .saved next to it"
        } else {
            continue;
        };
        // It was frozen since then, or lies on the same layer as it did.
        if let Some(layer) = layer_below(image).map_err(unreadable(image))?
            && (saved.number.as_ref() == Some(&layer.number) || description.below.contains(&layer))
        {
            continue;
        }
        return Err(format!(
            "{} is not as it was when the machine was saved: {difference}. Continuing would \
             damage the guest's files",
            image.path
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        env, fs,
        io::{Seek, SeekFrom},
        path::PathBuf,
        process, slice,
    };
    use vblub_disk::{Base, BaseName, CLUSTER_BITS, Raw};
    use vblub_machine::Drive;

    /// A folder that goes away with this
    struct Folder(PathBuf);

    impl Folder {
        fn new(name: &str) -> Self {
            let path = env::temp_dir().join(format!("vblub-{name}-{}", process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }

        fn file(&self, name: &str) -> String {
            self.0.join(name).to_str().unwrap().into()
        }
    }

    impl Drop for Folder {
        fn drop(&mut self) {
            _ = fs::remove_dir_all(&self.0);
        }
    }

    fn new_machine(disk: Option<&str>) -> (Machine, Vec<Image>) {
        let machine = Machine::new(1 << 20, &[0; 4]).unwrap();
        let images = disk.into_iter().map(|path| {
            let file = File::options().read(true).write(true).open(path).unwrap();
            let drive = Drive::HardDisk(Box::new(file.try_clone().unwrap()));
            machine.board.connect(0, 0, drive).unwrap();
            Image {
                place: "disk",
                path: path.into(),
                file,
                number: Some(number_file(path)),
                known: None,
                below: None,
            }
        });
        let images = images.collect();
        (machine, images)
    }

    fn restored(disk: Option<&str>, path: &str) -> Result<(), String> {
        let (machine, images) = new_machine(disk);
        restore(machine, &images, path).map(|_| ())
    }

    #[test]
    fn states_belong_to_their_images() {
        let folder = Folder::new("images");
        let (disk, saved) = (folder.file("disk"), folder.file("state"));
        fs::write(&disk, vec![7; 1 << 20]).unwrap();
        let (mut machine, images) = new_machine(Some(&disk));
        save(&mut machine, &images, SystemTime::now(), 0, &saved).unwrap();
        assert!(!Path::new(&format!("{saved}.new")).exists());
        assert_eq!(restored(Some(&disk), &saved), Ok(()));
        let refused = |disk: Option<&str>, part: &str| {
            let message = restored(disk, &saved).unwrap_err();
            assert!(message.contains(part), "{message}");
        };
        refused(None, "a drive that this one lacks: disk");

        let file = File::options().write(true).open(&disk).unwrap();
        let change = |at: u64, data: &[u8]| {
            let mut file = &file;
            file.seek(SeekFrom::Start(at)).unwrap();
            file.write_all(data).unwrap();
        };
        change((1 << 20) - 1, &[8]);
        refused(Some(&disk), "other contents");
        // The time of the change does not matter.
        change((1 << 20) - 1, &[7]);
        assert_eq!(restored(Some(&disk), &saved), Ok(()));
        // A second state of the same moment, and copies
        let second = folder.file("second");
        save(&mut machine, &images, SystemTime::now(), -3600, &second).unwrap();
        assert_eq!(restored(Some(&disk), &saved), Ok(()));
        let (new, images) = new_machine(Some(&disk));
        assert_eq!(restore(new, &images, &second).unwrap().2, -3600);
        let copy = folder.file("copy");
        fs::copy(&disk, &copy).unwrap();
        refused(Some(&copy), "a machine ran with it");
        fs::copy(number_file(&disk), number_file(&copy)).unwrap();
        assert_eq!(restored(Some(&copy), &saved), Ok(()));
        // The pieces that are compared did not change, but the machine ran.
        forget_states(&images).unwrap();
        forget_states(&images).unwrap();
        change(5000, &[9]);
        refused(Some(&disk), "a machine ran with it");
        save(&mut machine, &images, SystemTime::now(), 0, &second).unwrap();
        refused(Some(&disk), "a machine ran with it");
        assert_eq!(restored(Some(&disk), &second), Ok(()));
        change(1 << 20, &[7]);
        refused(Some(&disk), "another size");
    }

    /// A new empty image on top of a layer, instead of the old one
    fn put_on(top: &str, layer: &str) -> Image {
        let read = || File::open(layer).unwrap();
        let is_raw = layer.ends_with(".img");
        let (format, base): (_, Box<dyn Base>) = if is_raw {
            let image = Raw::open(read(), Access::Read).unwrap();
            (BaseFormat::Raw, Box::new(image))
        } else {
            let image = Qcow2::open(read(), Access::Read).unwrap();
            (BaseFormat::Qcow2, Box::new(image.without_base().unwrap()))
        };
        let mut options = File::options();
        let options = options.read(true).write(true).create(true).truncate(true);
        let file = options.open(top).unwrap();
        let name = Path::new(layer).file_name().unwrap().to_str().unwrap();
        let name = BaseName::new(name, format);
        Qcow2::create_linked(file.try_clone().unwrap(), &name, base, CLUSTER_BITS).unwrap();
        Image {
            place: "disk",
            path: top.into(),
            file,
            number: Some(number_file(top)),
            known: None,
            below: Some(layer.into()),
        }
    }

    /// Lets something change the image as a machine would.
    fn change(image: &Image, change: impl FnOnce(&mut Qcow2)) {
        let layer = image.below.as_ref().unwrap();
        let base = File::open(layer).unwrap();
        let base: Box<dyn Base> = if layer.ends_with(".img") {
            Box::new(Raw::open(base, Access::Read).unwrap())
        } else {
            let base = Qcow2::open(base, Access::Read).unwrap();
            Box::new(base.without_base().unwrap())
        };
        let top = Qcow2::open(image.file.try_clone().unwrap(), Access::Write);
        let mut top = top.unwrap().with_base(base).unwrap();
        change(&mut top);
        top.flush().unwrap();
    }

    #[test]
    fn states_belong_to_frozen_images() {
        for extension in ["img", "qcow2"] {
            let folder = Folder::new(&format!("frozen-{extension}"));
            let names = ["disk", "state", "second", "third"].map(|name| folder.file(name));
            let [disk, state, second, third] = &names;
            let [layer, other] =
                ["layer", "other"].map(|name| folder.file(&format!("{name}.{extension}")));
            if extension == "img" {
                fs::write(disk, vec![7; 1 << 20]).unwrap();
            } else {
                let mut options = File::options();
                let options = options.read(true).write(true).create_new(true);
                let file = options.open(disk).unwrap();
                let mut image = Qcow2::create(file, 1 << 20, CLUSTER_BITS).unwrap();
                image.write_all(&[7; 5000]).unwrap();
                image.flush().unwrap();
            }
            let new = || new_machine(None).0;
            let restored = |image: &Image, state: &str| {
                restore(new(), slice::from_ref(image), state).map(|_| ())
            };
            let refused = |image: &Image, state: &str, part: &str| {
                let message = restored(image, state).unwrap_err();
                assert!(message.contains(part), "{message}");
            };
            let save = |image: &Image, state: &str| {
                let images = slice::from_ref(image);
                saved_at(images, state);
            };
            let (_, images) = new_machine(Some(disk));
            saved_at(&images, state);
            drop(images);

            // Whoever freezes it takes the number along.
            let number = Number::read(&number_file(disk)).unwrap().unwrap();
            fs::rename(disk, &layer).unwrap();
            let top = put_on(disk, &layer);
            refused(&top, state, "another size");
            number.write(&number_file(&layer)).unwrap();
            refused(&top, state, "another size");
            let give = |layer: &str, number: &str| {
                let sample = Sample::take(&File::open(layer).unwrap()).unwrap();
                let number = Number {
                    number: number.into(),
                    layer: Some(sample),
                };
                number.write(&number_file(layer)).unwrap();
            };
            give(&layer, &number.number);
            assert_eq!(restored(&top, state), Ok(()));
            // A machine that ran and wrote nothing still has the same disk.
            forget_states(slice::from_ref(&top)).unwrap();
            assert_eq!(restored(&top, state), Ok(()));

            // Saved while there is nothing on top of the layer
            save(&top, second);
            assert_eq!(restored(&top, second), Ok(()));
            let top = put_on(disk, &layer);
            forget_states(slice::from_ref(&top)).unwrap();
            assert_eq!(restored(&top, second), Ok(()));
            // Without a number, a layer cannot be told from others.
            fs::rename(number_file(&layer), folder.file("number")).unwrap();
            for state in [state, second] {
                assert!(restored(&top, state).is_err());
            }
            save(&top, third);
            assert_eq!(restored(&top, third), Ok(()));
            fs::rename(folder.file("number"), number_file(&layer)).unwrap();
            assert_eq!(restored(&top, third), Ok(()));
            let new_top = put_on(disk, &layer);
            forget_states(slice::from_ref(&new_top)).unwrap();
            assert!(restored(&new_top, third).is_err());

            // Another layer with the same contents, which can differ in what
            // is not compared
            fs::copy(&layer, &other).unwrap();
            give(&other, "0123456789abcdef");
            for state in [state, second] {
                assert!(restored(&put_on(disk, &other), state).is_err());
            }
            // The right number, but the layer changed.
            fs::copy(number_file(&layer), number_file(&other)).unwrap();
            assert_eq!(restored(&put_on(disk, &other), state), Ok(()));
            let mut file = File::options().append(true).open(&other).unwrap();
            file.write_all(&[7; 512]).unwrap();
            drop(file);
            assert!(restored(&put_on(disk, &other), state).is_err());
            // Whoever says that the guest sees the same is believed.
            if extension == "qcow2" {
                give(&other, &number.number);
                for state in [state, second] {
                    assert_eq!(restored(&put_on(disk, &other), state), Ok(()));
                }
            }

            // The guest wrote something, even if it is what was there before.
            let top = put_on(disk, &layer);
            change(&top, |image| image.write_all(&[7; 512]).unwrap());
            for state in [state, second] {
                assert!(restored(&top, state).is_err());
            }
            let top = put_on(disk, &layer);
            change(&top, |image| image.enlarge(2 << 20).unwrap());
            for state in [state, second] {
                assert!(restored(&top, state).is_err());
            }
            // Going back again, as often as somebody wants
            let top = put_on(disk, &layer);
            for state in [state, second] {
                assert_eq!(restored(&top, state), Ok(()));
            }
        }
    }

    fn saved_at(images: &[Image], state: &str) {
        let mut machine = new_machine(None).0;
        save(&mut machine, images, SystemTime::now(), 0, state).unwrap();
    }

    /// Earlier versions did not write what is below an empty image.
    #[test]
    fn older_descriptions_are_known() {
        let old = r#"{"version":1,"paused":5,"drives":[]}"#;
        let old: Description = serde_json::from_str(old).unwrap();
        assert!(old.below.is_empty() && old.ahead == 0);
    }

    #[test]
    fn files_are_used_once() {
        let folder = Folder::new("locks");
        let path = folder.file("image");
        fs::write(&path, "image").unwrap();
        let open = |writable| {
            let mut options = File::options();
            options.read(true).write(writable).open(&path).unwrap()
        };
        let one = open(true);
        lock(&one, &path, true).unwrap();
        // The machine has a copy, and the lock lasts as long as that.
        let copy = one.try_clone().unwrap();
        drop(one);
        for exclusive in [false, true] {
            let message = lock(&open(true), &path, exclusive).unwrap_err();
            assert!(message.contains("in use"), "{message}");
        }
        drop(copy);
        let readers = [open(false), open(false)];
        for reader in &readers {
            lock(reader, &path, false).unwrap();
        }
        assert!(lock(&open(true), &path, true).is_err());
        drop(readers);
        lock(&open(true), &path, true).unwrap();

        let reserved = reserve(&path).unwrap();
        replace(&path, |file| file.write_all(b"new")).unwrap();
        assert!(reserve(&path).is_err());
        drop(reserved);
        reserve(&path).unwrap();
    }

    #[test]
    fn unusable_files_are_refused() {
        let folder = Folder::new("unusable");
        let path = folder.file("state");
        let (mut machine, images) = new_machine(None);
        save(&mut machine, &images, SystemTime::now(), 0, &path).unwrap();
        let good = fs::read(&path).unwrap();
        let refused = |contents: &[u8], part: &str| {
            fs::write(&path, contents).unwrap();
            let message = restored(None, &path).unwrap_err();
            assert!(message.contains(part), "{message}");
        };
        refused(b"", "does not contain");
        refused(&good[..10], "damaged");
        refused(&good[..30], "damaged");
        refused(&good[..good.len() - 1], "ends too early");
        refused(&[&good[..], &[0]].concat(), "longer");
        for (at, part) in [(0, "does not contain"), (9, "damaged"), (13, "damaged")] {
            let mut altered = good.clone();
            altered[at] ^= 0x40;
            refused(&altered, part);
        }
        let place = good
            .windows(9)
            .position(|part| part == b"version\":")
            .unwrap()
            + 9;
        let mut newer = good.clone();
        newer[place] = b'9';
        refused(&newer, "another version of vBlub (format 9)");
        assert_eq!(
            fs::write(&path, &good)
                .map(|()| restored(None, &path))
                .unwrap(),
            Ok(())
        );
    }

    #[test]
    fn old_files_survive_failures() {
        let folder = Folder::new("failures");
        let path = folder.file("state");
        replace(&path, |file| file.write_all(b"old")).unwrap();
        let error = replace(&path, |file| {
            file.write_all(b"half")?;
            Err(io::ErrorKind::StorageFull.into())
        });
        assert!(error.unwrap_err().contains(&path));
        assert_eq!(fs::read(&path).unwrap(), b"old");
        assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 1);
        replace(&path, |file| file.write_all(b"new")).unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"new");
    }
}
