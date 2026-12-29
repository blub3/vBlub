use super::*;
use crate::{
    Library,
    real_disks::{OpenDisk, macos::system::list_with, plist::Value},
    settings::{Disk, Settings},
};
use std::{
    cell::Cell,
    env, fs,
    io::{Read, Write},
    path::{Path, PathBuf},
    process::{self, Command},
    thread::sleep,
    time::Duration,
};
use vblub_control::REAL_DISK;
use vblub_disk::{Access, Device, Qcow2, Raw};

/// `/dev/null`, which is a device, but no disk
fn null() -> RealDisk {
    let device = File::open("/dev/null").unwrap().metadata().unwrap().rdev() as Dev;
    RealDisk {
        name: "disk4".into(),
        plugged_in: 7,
        device: (major(device), minor(device)),
        model: "Old Disk".into(),
        serial: None,
        size: 1 << 20,
        bus: "USB",
        partitions: vec![],
        mounted: vec![],
    }
}

fn disks(offered: Vec<RealDisk>) -> Result<RealDisks, String> {
    let refused = vec![];
    Ok(RealDisks { offered, refused })
}

/// The first and the second list, and what is opened, lead to this error.
fn refused(first: Vec<RealDisk>, second: Vec<RealDisk>, open: fn() -> io::Result<File>) -> String {
    let is_first = Cell::new(true);
    let list = |_: Option<&str>| {
        disks(match is_first.replace(false) {
            true => first.clone(),
            false => second.clone(),
        })
    };
    let open = |path: &str| {
        assert_eq!(path, "/dev/rdisk4");
        open()
    };
    open_with(&ChosenDisk::new(&null()), list, open).unwrap_err()
}

#[test]
fn only_the_chosen_disk_is_opened() {
    let never = || panic!("nothing may be opened");
    let other = RealDisk {
        name: "disk5".into(),
        plugged_in: 8,
        ..null()
    };
    let error = refused(vec![null(), other.clone()], vec![], never);
    assert!(error.contains("look the same"), "{error}");
    let larger = RealDisk {
        size: 2 << 20,
        ..null()
    };
    let named = RealDisk {
        serial: Some("1".into()),
        ..null()
    };
    let error = refused(vec![larger, named], vec![], never);
    assert!(error.contains("is not there"), "{error}");
    let mounted = RealDisk {
        mounted: vec!["/Volumes/Old".into()],
        ..null()
    };
    let error = refused(vec![mounted.clone()], vec![], never);
    assert!(error.contains("uses Old Disk (2 MB) itself"), "{error}");

    let device = || File::open("/dev/null");
    let error = refused(vec![null()], vec![], || {
        Err(io::Error::other("no password"))
    });
    assert!(error.contains("no password"), "{error}");
    // Neither a file nor another device
    let file = || File::open(env::current_exe().unwrap());
    for open in [file, || File::open("/dev/zero")] {
        let error = refused(vec![null()], vec![null()], open);
        assert!(error.contains("any more"), "{error}");
    }
    let writable = || File::options().read(true).write(true).open("/dev/null");
    let error = refused(vec![null()], vec![null()], writable);
    assert!(error.contains("only opened for reading"), "{error}");
    let again = RealDisk {
        plugged_in: 9,
        ..null()
    };
    let error = refused(vec![null()], vec![again], device);
    assert!(error.contains("plugged in again"), "{error}");
    let error = refused(vec![null()], vec![], device);
    assert!(error.contains("is not there"), "{error}");
    let error = refused(vec![null()], vec![mounted], device);
    assert!(error.contains("itself"), "{error}");
    let error = refused(vec![null()], vec![null()], device);
    assert!(error.contains("cannot ask"), "{error}");
}

/// A folder that goes away with this
struct Folder(PathBuf);

impl Folder {
    fn new(name: &str) -> Self {
        let path = env::temp_dir().join(format!("vblub-{name}-{}", process::id()));
        fs::create_dir(&path).unwrap();
        Self(path.canonicalize().unwrap())
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

/// An image of this test that macOS shows as a disk
struct Attached {
    image: PathBuf,
    /// Like `disk9`
    name: String,
}

impl Attached {
    fn new(image: PathBuf) -> Self {
        let mut command = Command::new("hdiutil");
        command.args(["attach", "-nomount", "-readonly"]);
        command.args(["-imagekey", "diskimage-class=CRawDiskImage"]);
        let output = command.arg(&image).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        let path = text.split_whitespace().next().unwrap();
        let name = path.strip_prefix("/dev/").unwrap().into();
        Self { image, name }
    }

    /// Whether macOS says that this disk is our image. While others attach and
    /// detach images, its list lacks some at times.
    fn is_ours(&self) -> bool {
        (0..40).any(|n| {
            sleep(Duration::from_millis(if n == 0 { 0 } else { 250 }));
            self.is_listed()
        })
    }

    fn is_listed(&self) -> bool {
        let output = Command::new("hdiutil").arg("info").output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let path = format!("/dev/{}", self.name);
        text.split("================================================")
            .any(|part| {
                let mut images = part.lines().filter(|line| line.starts_with("image-path"));
                let image = images.next().and_then(|line| line.split_once(": "));
                image.is_some_and(|(_, image)| Path::new(image) == self.image)
                    && part
                        .lines()
                        .any(|line| line.split_whitespace().next() == Some(&path))
            })
    }

    /// The real list, in which this image looks like a disk on an adapter
    fn list(&self, opened: Option<&str>) -> Result<RealDisks, String> {
        list_with(&[], opened, |tree| {
            let Value::List(drives) = tree else {
                return;
            };
            for drive in drives.iter_mut().filter(|drive| has(drive, &self.name)) {
                let Value::Dictionary(values) = drive else {
                    continue;
                };
                let words = |text: &str| Value::Text(text.into());
                let connection = [
                    ("Physical Interconnect".into(), words("USB")),
                    ("Physical Interconnect Location".into(), words("External")),
                ];
                let connection = Value::Dictionary(connection.into());
                values.insert("Protocol Characteristics".into(), connection);
                values.insert("device-type".into(), words("Generic"));
            }
        })
    }

    fn chosen(&self) -> ChosenDisk {
        let disks = self.list(None).unwrap();
        let is_ours = |disk: &&RealDisk| disk.name == self.name;
        let disk = disks.offered.iter().find(is_ours);
        ChosenDisk::new(disk.unwrap_or_else(|| panic!("{disks:?}")))
    }

    fn open(&self, path: &str) -> io::Result<File> {
        assert_eq!(path, format!("/dev/r{}", self.name));
        // Everything else on this computer is nobody's business here.
        assert!(self.is_ours() && self.is_ours(), "{path}");
        open_for_reading(path)
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        for _ in 0..10 {
            let mut command = Command::new("hdiutil");
            command.args(["detach", "-quiet", &format!("/dev/{}", self.name)]);
            if !self.is_ours() || command.status().is_ok_and(|status| status.success()) {
                return;
            }
        }
        eprintln!("{} is still attached", self.name);
    }
}

fn has(node: &Value, name: &str) -> bool {
    let below = match node.get("IORegistryEntryChildren") {
        Some(Value::List(below)) => &below[..],
        _ => &[],
    };
    node.text("BSD Name") == Some(name) || below.iter().any(|node| has(node, name))
}

#[test]
fn a_disk_is_opened_and_gets_a_layer() {
    let folder = Folder::new("open-disk");
    let model: Vec<_> = (0..3 << 20).map(|n| (n % 253) as u8).collect();
    let image = |name: &str, size: usize| {
        let path = folder.0.join(name);
        fs::write(&path, &model[..size]).unwrap();
        path
    };
    let attached = Attached::new(image("disk.img", model.len()));
    let chosen = attached.chosen();
    assert_eq!(chosen.size, model.len() as u64);

    // Somebody changes the disks after the first look.
    let other = Attached::new(image("other.img", 2 << 20));
    let result = open_with(
        &chosen,
        |opened| attached.list(opened),
        |_| other.open(&format!("/dev/r{}", other.name)),
    );
    assert!(result.unwrap_err().contains("any more"));
    drop(other);

    let (file, name) = open_with(
        &chosen,
        |opened| attached.list(opened),
        |path| attached.open(path),
    )
    .unwrap();
    assert_eq!(name, attached.name);
    assert!((&file).write_all(&[0; 512]).is_err());

    let library = Library::open(&folder.0.join("library")).unwrap();
    let firmware = image("firmware", 4).to_str().unwrap().into();
    let settings = Settings {
        real_disk: Some(chosen.clone()),
        ..Settings::for_tests(firmware, Disk::None)
    };
    let entry = library.create(&settings, 0).unwrap();
    let claim = library.claim(&entry).unwrap();
    let again = || OpenDisk::with(&claim, &chosen, file.try_clone().unwrap());
    let guest = |open: OpenDisk| {
        let layer = Qcow2::open(open.layer, Access::Write).unwrap();
        assert_eq!(layer.base().unwrap().name, REAL_DISK);
        let device = Device::new(open.disk, open.size, 512).unwrap();
        let base = Raw::open(device, Access::Read).unwrap();
        layer.with_base(Box::new(base)).unwrap()
    };
    let contents = |mut disk: Qcow2| {
        let mut data = vec![];
        disk.read_to_end(&mut data).unwrap();
        data
    };
    let mut disk = guest(again().unwrap());
    disk.write_all(b"changed").unwrap();
    disk.flush().unwrap();
    drop(disk);
    // A machine that is saved goes on with it, and the next start does not.
    fs::write(claim.state(), "saved").unwrap();
    assert!(contents(guest(again().unwrap())).starts_with(b"changed"));
    fs::remove_file(claim.state()).unwrap();
    assert!(contents(guest(again().unwrap())) == model);
    let layer = claim.folder.join("real-disk.qcow2");
    fs::write(claim.state(), "saved").unwrap();
    fs::remove_file(&layer).unwrap();
    std::os::unix::fs::symlink(folder.0.join("disk.img"), &layer).unwrap();
    assert!(again().unwrap_err().contains("not an ordinary file"));
    crate::real_disks::throw_away(&claim.folder).unwrap();
    assert!(layer.symlink_metadata().is_err());
    drop((file, attached));
    assert!(fs::read(folder.0.join("disk.img")).unwrap() == model);
}

/// Tries it with an image that has a volume, never with a disk of this computer.
#[test]
fn this_computer_leaves_the_disk_alone() {
    use crate::real_disks::{DiskEvent, Watching, macos::system, watch::Watch};

    let folder = Folder::new("watch-disk");
    let image = folder.0.join("volume.cdr");
    // An odd size, which no disk of this computer has
    let sectors = 4099 + u64::from(process::id());
    let mut command = Command::new("hdiutil");
    command.args(["create", "-quiet", "-layout", "NONE", "-fs", "HFS+"]);
    command.args(["-volname", "vBlub watch", "-sectors", &sectors.to_string()]);
    let output = command.arg(folder.0.join("volume.dmg")).output().unwrap();
    assert!(output.status.success(), "{output:?}");
    fs::rename(folder.0.join("volume.dmg"), &image).unwrap();
    let size = image.metadata().unwrap().len() / 512 * 512;

    let wait_for = |watch: &Watch, wanted: DiskEvent| {
        for _ in 0..600 {
            if watch.take().contains(&wanted) {
                return;
            }
            sleep(Duration::from_millis(50));
        }
        panic!("no {wanted:?}");
    };
    let mount = |attached: &Attached| {
        assert!(attached.is_ours());
        let place = folder.0.join("place");
        _ = fs::create_dir(&place);
        let mut command = Command::new("diskutil");
        command.args(["mount", "readOnly", "-mountPoint"]);
        let output = command.arg(place).arg(&attached.name).output().unwrap();
        let text = [output.stdout, output.stderr].concat();
        (output.status.success(), String::from_utf8(text).unwrap())
    };
    let attached = Attached::new(image.clone());
    let watch = Watch::new(size, "Tiger").unwrap();
    // Those of the start
    wait_for(&watch, DiskEvent::Came);
    let (is_mounted, text) = mount(&attached);
    assert!(!is_mounted && text.contains("waits for a disk"), "{text}");
    watch.protect(&attached.name);
    let (is_mounted, text) = mount(&attached);
    assert!(!is_mounted && text.contains("\"Tiger\""), "{text}");
    assert!(system::places(&attached.name).unwrap().is_empty());

    // Others stay as they are.
    watch.protect("disk99999");
    let (is_mounted, text) = mount(&attached);
    assert!(is_mounted, "{text}");
    watch.protect(&attached.name);
    assert_eq!(system::places(&attached.name).unwrap().len(), 1);
    assert!(attached.is_ours());
    system::unmount(&attached.name).unwrap();
    wait_for(&watch, DiskEvent::Unmounted);
    assert!(system::places(&attached.name).unwrap().is_empty());

    // It comes back while nobody has looked at the news.
    drop(attached);
    let attached = Attached::new(image);
    wait_for(&watch, DiskEvent::Came);
    assert!(!mount(&attached).0);
    drop(watch);
    assert!(mount(&attached).0);
    // A program uses the volume.
    let busy = File::open(folder.0.join("place")).unwrap();
    let mut user = Command::new("sleep");
    let user = user.arg("60").current_dir(folder.0.join("place")).spawn();
    let result = system::unmount(&attached.name);
    let mut user = user.unwrap();
    user.kill().unwrap();
    user.wait().unwrap();
    drop(busy);
    assert!(result.is_err());
    assert_eq!(system::places(&attached.name).unwrap().len(), 1);
    system::unmount(&attached.name).unwrap();

    // `mount` asks nobody.
    let watch = Watch::new(size, "Tiger").unwrap();
    watch.protect(&attached.name);
    let mut command = Command::new("mount");
    command.args(["-t", "hfs", "-r", &format!("/dev/{}", attached.name)]);
    let place = folder.0.join("place");
    assert!(attached.is_ours());
    fs::create_dir_all(&place).unwrap();
    assert!(command.arg(&place).status().unwrap().success());
    wait_for(&watch, DiskEvent::Mounted);
    assert_eq!(system::places(&attached.name).unwrap().len(), 1);
    system::unmount(&attached.name).unwrap();
    wait_for(&watch, DiskEvent::Unmounted);
}
