//! Compares with Apple's own program, if this computer has it.

mod support;

use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::Command,
    thread::sleep,
    time::Duration,
};
use support::{Folder, Random, open, read, read_all, write};
use vblub_disk::{
    Access, BaseFormat, BaseName, Copied, CopyNext, DEVICE_CLUSTER_BITS, Device, Dmg, Memory,
    Qcow2, Raw, VolumeKind, VolumeState, look,
};

#[test]
fn apple_agrees() {
    if Command::new("hdiutil").arg("help").output().is_err() {
        eprintln!("skipped: hdiutil is not installed");
        return;
    }
    let folder = Folder::new("hdiutil");
    let path = |name: &str| folder.path().join(name);
    // Noise, text and zeros, in pieces of many sizes
    let mut random = Random::new(11);
    let mut model = vec![];
    while model.len() < 5 << 20 {
        let count = random.below(300_000);
        match random.below(4) {
            0 => model.extend(random.bytes(count)),
            1 => model.resize(model.len() + 3 * count, 0),
            2 => model.extend(b"She sells sea shells. ".iter().cycle().take(count)),
            _ => model.extend((0..count).map(|_| b"PowerPC"[random.below(7)])),
        }
    }
    model.resize(model.len().next_multiple_of(512), 1);
    fs::write(path("model.img"), &model).unwrap();

    let convert = |format: &str| {
        let name = format!("{format}.dmg");
        let mut command = Command::new("hdiutil");
        command.args(["convert", "model.img", "-quiet", "-format", format, "-o"]);
        let output = command.arg(&name).current_dir(folder.path()).output();
        let output = output.unwrap();
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{format}: {text}");
        Dmg::open(File::open(path(&name)).unwrap())
    };
    for format in ["UDRO", "UDZO", "UDBZ", "UDCO"] {
        let mut image = convert(format).unwrap();
        assert!(read_all(&mut image) == model, "{format}");
        let raw = path("raw.img");
        let target = File::create(&raw).unwrap();
        assert!(image.convert(&target, &mut |_, _| true).unwrap());
        assert!(fs::read(&raw).unwrap() == model, "{format}");
    }
    for (format, name) in [("ULFO", "LZFSE"), ("ULMO", "LZMA")] {
        let error = convert(format).map(|_| ()).unwrap_err().to_string();
        assert!(error.contains(name), "{error}");
    }
}

/// Volumes that Apple's program fills with files have no damage.
#[test]
fn volumes_of_apple_are_whole() {
    if Command::new("hdiutil").arg("help").output().is_err() {
        eprintln!("skipped: hdiutil is not installed");
        return;
    }
    let folder = Folder::new("volumes");
    let files = folder.path().join("files");
    fs::create_dir(&files).unwrap();
    let mut random = Random::new(12);
    // Letters whose order is only in Apple's table, and whose case does not count
    let names = [
        "Zeta", "zebra", "ähre", "Übung", "straße", "日本", "_x", "[y", "~z",
    ];
    for n in 0..600 {
        let name = names[n % names.len()];
        let place = files.join(format!("{}/{}", n % 7, n % 3));
        fs::create_dir_all(&place).unwrap();
        let count = random.below(20_000);
        fs::write(place.join(format!("{name} {n}")), random.bytes(count)).unwrap();
    }
    fs::hard_link(files.join("0/0/Zeta 0"), files.join("a link")).unwrap();
    let attribute = "x".repeat(3000);
    for (name, value) in [("one", "short"), ("two", &attribute)] {
        let mut command = Command::new("xattr");
        command
            .args(["-w", name, value])
            .arg(files.join("0/0/Zeta 0"));
        assert!(command.status().unwrap().success());
    }
    for system in ["HFS+", "Journaled HFS+", "Case-sensitive Journaled HFS+"] {
        let mut command = Command::new("hdiutil");
        command.args(["create", "-quiet", "-ov", "-layout", "SPUD"]);
        command.args(["-format", "UDTO", "-volname", "Größe", "-fs", system]);
        command.arg("-srcfolder").arg(&files).arg("made.cdr");
        let output = command.current_dir(folder.path()).output().unwrap();
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{system}: {text}");
        let file = File::open(folder.path().join("made.cdr")).unwrap();
        let mut disk = Raw::open(file, Access::Read).unwrap();
        let contents = look(&mut disk, &mut |_, _| true).unwrap().unwrap();
        assert_eq!(contents.report.findings, [], "{system}");
        let volume = &contents.volumes[0];
        assert_eq!(volume.kind, VolumeKind::HfsPlus);
        assert_eq!(volume.state, VolumeState::Clean, "{system}");
        // Apple's name has its dots as letters of their own.
        assert!(volume.name.starts_with("Gro"), "{}", volume.name);
        assert!(!contents.empty().is_empty());
    }
}

/// An image of this test that macOS shows as a disk
struct Attached {
    image: PathBuf,
    disk: String,
}

impl Attached {
    fn new(image: &Path) -> Self {
        let image = image.canonicalize().unwrap();
        let mut command = Command::new("hdiutil");
        command.args(["attach", "-nomount", "-readonly"]);
        command.args(["-imagekey", "diskimage-class=CRawDiskImage"]);
        let output = command.arg(&image).output().unwrap();
        assert!(output.status.success(), "{output:?}");
        let text = String::from_utf8(output.stdout).unwrap();
        let disk = text.split_whitespace().next().unwrap().to_string();
        Self { image, disk }
    }

    /// Whether macOS says that this disk is our image. Everything else on this
    /// computer is nobody's business here, not even for reading.
    ///
    /// While others attach and detach images, the list lacks some at times.
    fn is_ours(&self) -> bool {
        (0..40).any(|n| {
            sleep(Duration::from_millis(if n == 0 { 0 } else { 250 }));
            self.is_listed()
        })
    }

    fn is_listed(&self) -> bool {
        let output = Command::new("hdiutil").arg("info").output().unwrap();
        let text = String::from_utf8(output.stdout).unwrap();
        let has_disk = |part: &str| {
            let mut lines = part.lines();
            lines.any(|line| line.split_whitespace().next() == Some(self.disk.as_str()))
        };
        let has_image = |part: &str| {
            let mut lines = part.lines().filter(|line| line.starts_with("image-path"));
            let path = lines.next().and_then(|line| line.split_once(": "));
            path.is_some_and(|(_, path)| Path::new(path) == self.image)
        };
        let number = self.disk.strip_prefix("/dev/disk");
        number.is_some_and(|number| number.parse::<u32>().is_ok())
            && text
                .split("================================================")
                .any(|part| has_image(part) && has_disk(part))
    }

    /// The disk without the cache of macOS, only for reading
    fn open(&self) -> File {
        assert!(self.is_ours() && self.is_ours(), "{}", self.disk);
        File::open(self.disk.replace("/dev/disk", "/dev/rdisk")).unwrap()
    }
}

impl Drop for Attached {
    fn drop(&mut self) {
        for _ in 0..10 {
            let mut command = Command::new("hdiutil");
            command.args(["detach", "-quiet", &self.disk]);
            if !self.is_ours() || command.status().is_ok_and(|status| status.success()) {
                return;
            }
        }
        eprintln!("{} is still attached", self.disk);
    }
}

/// A disk of macOS only knows whole sectors, and does not tell its size.
#[test]
fn disks_are_read_like_files() {
    if Command::new("hdiutil").arg("help").output().is_err() {
        eprintln!("skipped: hdiutil is not installed");
        return;
    }
    let folder = Folder::new("device");
    let mut random = Random::new(13);
    let model = random.bytes((3 << 20) + 512);
    let path = folder.path().join("disk.img");
    fs::write(&path, &model).unwrap();
    let attached = Attached::new(&path);
    let file = attached.open();
    assert_eq!(file.metadata().unwrap().len(), 0);
    let device = Device::new(file, model.len() as u64, 512).unwrap();
    let copy = Memory::default();
    let copied = device.copy(copy.clone(), &mut |_| CopyNext::GoOn).unwrap();
    assert_eq!(copied, Some(Copied::default()));
    assert!(read_all(&mut open(&copy, Access::Read, None)) == model);
    let mut disk = Raw::open(device, Access::Read).unwrap();
    for _ in 0..300 {
        let position = random.below(model.len());
        let count = random.below(150_000).min(model.len() - position);
        assert!(read(&mut disk, position, count) == model[position..position + count]);
    }

    // What a machine writes goes into the layer.
    let name = BaseName::new("disk", BaseFormat::Raw);
    let layer = Memory::default();
    let mut layer =
        Qcow2::create_linked(layer, &name, Box::new(disk), DEVICE_CLUSTER_BITS).unwrap();
    let mut changed = model.clone();
    for _ in 0..300 {
        let position = random.below(model.len() / 512) * 512;
        let count = 512.min(model.len() - position);
        write(&mut layer, position, &[7; 512][..count]).unwrap();
        changed[position..position + count].fill(7);
    }
    assert!(read_all(&mut layer) == changed);
    drop(layer);
    drop(attached);
    assert!(fs::read(&path).unwrap() == model);
}
