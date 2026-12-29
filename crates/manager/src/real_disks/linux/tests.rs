mod outside;

use super::*;
use std::{
    env,
    os::unix::fs::symlink,
    process,
    sync::atomic::{AtomicU32, Ordering},
};

const USB: &str = "pci0000:00/usb2/2-4";

/// Folders like those of the kernel, with made-up disks
pub struct Made(pub PathBuf);

impl Drop for Made {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

impl Made {
    /// A computer that started from the second partition of its only disk
    pub fn new() -> Self {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let name = format!("vblub-linux-disks-{}-{number}", process::id());
        let folder = env::temp_dir().canonicalize().unwrap().join(name);
        let made = Self(folder);
        made.write("sys/bus/pci/x", "");
        let nvme = "pci0000:00/0000:01:00.0/nvme/nvme0";
        made.write(&format!("sys/devices/{nvme}/model"), "Inner Disk\n");
        made.link(&format!("{nvme}/../../subsystem"), "sys/bus/pci");
        let disk = made.disk(nvme, "nvme0n1", 259, 0);
        // No two disks have the same.
        made.write(&format!("sys/devices/{disk}/diskseq"), "1\n");
        made.part(&disk, "nvme0n1p1", 1);
        made.part(&disk, "nvme0n1p2", 2);
        made.mounts(&[]);
        made
    }

    pub fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// `from` is below `sys/devices`.
    fn link(&self, from: &str, to: &str) {
        self.link_in("sys/devices", from, to);
    }

    fn link_in(&self, folder: &str, from: &str, to: &str) {
        let from = self.0.join(folder).join(from);
        fs::create_dir_all(from.parent().unwrap()).unwrap();
        symlink(self.0.join(to), from).unwrap();
    }

    /// A whole disk below its device, both below `sys/devices`. Returns its folder.
    fn disk(&self, device: &str, name: &str, major: u32, minor: u32) -> String {
        let folder = format!("{device}/block/{name}");
        for (file, text) in [
            ("size", "2048\n"),
            ("diskseq", "7\n"),
            ("queue/logical_block_size", "512\n"),
        ] {
            self.write(&format!("sys/devices/{folder}/{file}"), text);
        }
        if !device.starts_with("virtual") {
            self.link(
                &format!("{folder}/device"),
                &format!("sys/devices/{device}"),
            );
        }
        self.link_in("sys/block", name, &format!("sys/devices/{folder}"));
        self.block(&folder, name, major, minor);
        folder
    }

    fn part(&self, disk: &str, name: &str, minor: u32) {
        let folder = format!("{disk}/{name}");
        self.write(
            &format!("sys/devices/{folder}/partition"),
            format!("{minor}\n"),
        );
        let major = fs::read_to_string(self.0.join("sys/devices").join(disk).join("dev"));
        let major = device(major.unwrap().trim()).unwrap().0;
        self.block(&folder, name, major, minor);
    }

    fn block(&self, folder: &str, name: &str, major: u32, minor: u32) {
        let at = format!("sys/devices/{folder}");
        self.write(&format!("{at}/dev"), format!("{major}:{minor}\n"));
        for empty in ["holders", "slaves"] {
            fs::create_dir_all(self.0.join(&at).join(empty)).unwrap();
        }
        self.link_in("sys/class/block", name, &at);
        self.link_in("sys/dev/block", &format!("{major}:{minor}"), &at);
    }

    /// A volume on top of others, as LUKS, LVM and RAID make it
    fn on_top(&self, name: &str, minor: u32, below: &[&str]) {
        let upper = self.disk(&format!("virtual/{name}"), name, 253, minor);
        for part in below {
            let lower = Sys::new(&self.0).unwrap().block(part).unwrap();
            symlink(
                &lower,
                self.0.join(format!("sys/devices/{upper}/slaves/{part}")),
            )
            .unwrap();
            let upper = self.0.join("sys/devices").join(&upper);
            symlink(upper, lower.join("holders").join(name)).unwrap();
        }
    }

    /// Lines of number, place and source, besides `/`
    pub fn mounts(&self, mounts: &[(&str, &str, &str)]) {
        let root = [("259:2", "/", "/dev/nvme0n1p2")];
        self.only_mounts(&[&root, mounts].concat());
    }

    fn only_mounts(&self, mounts: &[(&str, &str, &str)]) {
        let lines = mounts.iter().map(|(number, place, source)| {
            format!("36 35 {number} / {place} rw,noatime shared:1 - ext4 {source} rw\n")
        });
        self.write("proc/self/mountinfo", lines.collect::<String>());
    }

    /// A USB disk with this last letter. Returns its folder.
    pub fn usb(&self, letter: char) -> String {
        let minor = (u32::from(letter) - u32::from('a')) * 16;
        let plugged = format!("{USB}{letter}");
        for (file, text) in [
            ("idVendor", "1209\n"),
            ("removable", "removable\n"),
            ("serial", "Made up\n"),
        ] {
            self.write(&format!("sys/devices/{plugged}/{file}"), text);
        }
        self.write("sys/bus/usb/x", "");
        self.write("sys/bus/scsi/x", "");
        let part = format!("{plugged}/2-4:1.0");
        self.link(&format!("{part}/subsystem"), "sys/bus/usb");
        self.link(&format!("{plugged}/subsystem"), "sys/bus/usb");
        let device = format!("{part}/host6/6:0:0:0");
        self.link(&format!("{device}/subsystem"), "sys/bus/scsi");
        for (file, text) in [
            ("vendor", "Old     \n"),
            ("model", "Disk\n"),
            ("type", "0\n"),
        ] {
            self.write(&format!("sys/devices/{device}/{file}"), text);
        }
        let name = format!("sd{letter}");
        let disk = self.disk(&device, &name, 8, minor);
        self.part(&disk, &format!("{name}1"), minor + 1);
        disk
    }

    /// The opposite of [`Made::usb`]
    pub fn pull_out(&self, letter: char) {
        let minor = (u32::from(letter) - u32::from('a')) * 16;
        let sys = self.0.join("sys");
        fs::remove_file(sys.join(format!("block/sd{letter}"))).unwrap();
        for part in ["", "1"] {
            fs::remove_file(sys.join(format!("class/block/sd{letter}{part}"))).unwrap();
        }
        for minor in [minor, minor + 1] {
            fs::remove_file(sys.join(format!("dev/block/8:{minor}"))).unwrap();
        }
        fs::remove_dir_all(sys.join(format!("devices/{USB}{letter}"))).unwrap();
    }

    fn list(&self) -> Result<RealDisks, String> {
        list_in(&self.0, &[])
    }

    /// Why this disk is not offered. Only its own folder says so.
    fn why(&self, name: &str) -> String {
        let disks = self.list().unwrap();
        assert!(
            disks.offered.iter().all(|disk| disk.name != name),
            "{disks:?}"
        );
        let refused = disks.refused.into_iter().find(|disk| disk.name == name);
        refused.unwrap().why
    }

    fn offers(&self) -> Vec<String> {
        let disks = self.list().unwrap().offered;
        disks.into_iter().map(|disk| disk.name).collect()
    }
}

#[test]
fn a_stick_is_offered_with_what_is_known_of_it() {
    let made = Made::new();
    let disk = made.usb('b');
    made.part(&disk, "sdb2", 18);
    let about = "DEVTYPE=partition\nPARTNAME=Macintosh HD\n";
    made.write(&format!("sys/devices/{disk}/sdb2/uevent"), about);
    let place = r"/media/me/Old\040Files";
    made.mounts(&[("8:18", place, "/dev/sdb2"), ("0:44", "/proc", "proc")]);
    let disks = made.list().unwrap();
    let expected = RealDisk {
        name: "sdb".into(),
        plugged_in: 7,
        device: (8, 16),
        model: "Old Disk".into(),
        serial: Some("Made up".into()),
        size: 1 << 20,
        bus: "USB",
        partitions: vec!["sdb1".into(), "Macintosh HD".into()],
        mounted: vec!["/media/me/Old Files".into()],
    };
    assert_eq!(disks.offered, [expected]);
    let [inner] = &disks.refused[..] else {
        panic!("{disks:?}");
    };
    assert_eq!((&*inner.name, &*inner.model), ("nvme0n1", "Inner Disk"));
    assert!(inner.why.contains("started from it"), "{}", inner.why);
    assert_eq!(places_in(&made.0, "sdb").unwrap(), ["/media/me/Old Files"]);
    assert!(places_in(&made.0, "sdc").is_err());
}

#[test]
fn a_card_is_offered_but_not_what_is_soldered_in() {
    let made = Made::new();
    for (n, kind) in ["SD", "MMC"].into_iter().enumerate() {
        let device = format!("pci0000:00/mmc_host/mmc{n}/mmc{n}:0001");
        made.write("sys/bus/mmc/x", "");
        made.write(&format!("sys/devices/{device}/type"), kind);
        made.write(&format!("sys/devices/{device}/name"), "CARD\n");
        made.link(&format!("{device}/subsystem"), "sys/bus/mmc");
        made.disk(&device, &format!("mmcblk{n}"), 179, n as u32 * 8);
    }
    let card = &made.list().unwrap().offered[..];
    assert!(matches!(card, [card] if card.name == "mmcblk0" && card.model == "CARD"));
    assert!(made.why("mmcblk1").contains("no hard disk"));
}

/// However deep it lies, and also on a disk that would be offered otherwise
#[test]
fn the_disk_of_the_system_is_never_offered() {
    let made = Made::new();
    made.usb('b');
    made.usb('c');
    made.usb('d');
    assert_eq!(made.offers(), ["sdb", "sdc", "sdd"]);
    // Linux was installed on a stick.
    made.only_mounts(&[("8:17", "/", "/dev/sdb1")]);
    assert_eq!(made.offers(), ["sdc", "sdd"]);
    assert!(made.why("sdb").contains("started from it"));
    // Encrypted, and below that a RAID
    made.on_top("md0", 0, &["sdb1", "sdc1"]);
    made.on_top("dm-0", 1, &["md0"]);
    made.on_top("dm-1", 2, &["dm-0"]);
    made.only_mounts(&[("253:2", "/", "/dev/mapper/root")]);
    assert_eq!(made.offers(), ["sdd"]);
    for name in ["sdb", "sdc"] {
        assert!(made.why(name).contains("started from it"));
    }
}

#[test]
fn a_btrfs_leads_to_all_of_its_disks() {
    let made = Made::new();
    let devices = "sys/fs/btrfs/1234/devices";
    made.write("sys/fs/btrfs/features/x", "");
    for letter in ['b', 'c'] {
        let disk = made.usb(letter);
        let part = format!("sd{letter}1");
        made.link_in(devices, &part, &format!("sys/devices/{disk}/{part}"));
    }
    made.usb('d');
    assert!(made.why("sdc").contains("several disks"));
    made.only_mounts(&[("0:33", "/", "/dev/sdb1")]);
    assert_eq!(made.offers(), ["sdd"]);
    assert!(made.why("sdc").contains("started from it"));
}

/// A list that does not have the disk of the system for sure is no list.
#[test]
fn without_the_disk_of_the_system_there_is_no_list() {
    let made = Made::new();
    made.usb('b');
    for root in [
        &[][..],
        // A system from a DVD, a network and ZFS
        &[("0:33", "/", "overlay")],
        &[("0:33", "/", "server:/folder")],
        &[("0:33", "/", "pool/root")],
        &[("8:99", "/", "/dev/sdz1")],
        // One of two is unknown.
        &[("259:2", "/", "/dev/nvme0n1p2"), ("0:33", "/", "overlay")],
    ] {
        made.only_mounts(root);
        let error = made.list().unwrap_err();
        assert!(error.contains("started from"), "{error}");
    }
    // A volume that is made of nothing, and one that is made of itself
    made.on_top("dm-0", 0, &[]);
    made.only_mounts(&[("253:0", "/", "/dev/dm-0")]);
    assert!(made.list().unwrap_err().contains("started from"));
    made.on_top("dm-1", 1, &["dm-0"]);
    let [lower, upper] = ["dm-0", "dm-1"].map(|name| {
        let folder = format!("sys/devices/virtual/{name}/block/{name}");
        made.0.join(folder)
    });
    symlink(upper, lower.join("slaves/dm-1")).unwrap();
    assert!(made.list().unwrap_err().contains("made of"));
    // Lines that nobody understands, or no lines
    made.write("proc/self/mountinfo", "36 35 259:2\n");
    assert!(made.list().is_err());
    fs::remove_file(made.0.join("proc/self/mountinfo")).unwrap();
    assert!(made.list().is_err());
}

#[test]
fn disks_in_use_are_not_offered() {
    let made = Made::new();
    let disk = made.usb('b');
    for place in [
        "/boot",
        "/mnt/disk",
        "/mnt",
        "/media",
        "/mediathek/x",
        "/home",
    ] {
        made.mounts(&[("8:17", place, "/dev/sdb1")]);
        assert_eq!(
            made.why("sdb"),
            format!("this computer needs it as {place}")
        );
    }
    // Once for people and once not
    let twice = [("8:17", "/run/media/me/x", "x"), ("8:17", "/srv", "x")];
    made.mounts(&twice);
    assert!(made.why("sdb").contains("/srv"));
    made.mounts(&twice[..1]);
    assert_eq!(made.offers(), ["sdb"]);
    // Some kinds of file system only tell their source.
    made.mounts(&[("0:50", "/srv", "/dev/sdb1")]);
    assert!(made.why("sdb").contains("/srv"));
    made.usb('c');
    made.mounts(&[("0:50", "/srv", "/dev/sdc1:/dev/sdb1")]);
    assert!(made.why("sdb").contains("/srv") && made.why("sdc").contains("/srv"));
    made.pull_out('c');
    assert!(made.list().unwrap_err().contains("nobody knows"));
    made.mounts(&[]);

    let head = "Filename Type Size Used Priority\n";
    made.write("proc/swaps", format!("{head}/dev/sdb1 partition 8 0 -2\n"));
    assert!(made.why("sdb").contains("as memory"));
    made.write("proc/swaps", format!("{head}/dev/sdx1 partition 8 0 -2\n"));
    assert!(made.list().unwrap_err().contains("as memory"));
    made.write("proc/swaps", head);
    assert_eq!(made.offers(), ["sdb"]);

    fs::create_dir_all(made.0.join("proc/spl/kstat/zfs/pool")).unwrap();
    assert!(made.why("sdb").contains("ZFS"));
    fs::remove_dir_all(made.0.join("proc/spl")).unwrap();

    made.on_top("dm-0", 0, &["sdb1"]);
    assert!(made.why("sdb").contains("made another disk"));
    assert!(made.why("dm-0").contains("made of"));
    fs::remove_dir_all(made.0.join(format!("sys/devices/{disk}/sdb1/holders"))).unwrap();
    assert!(made.why("sdb").contains("holders"));
}

/// Otherwise, no disk could be used while the computer is short of memory.
#[test]
fn memory_that_is_put_away_changes_no_disk() {
    let made = Made::new();
    made.usb('b');
    let sys = Sys::new(&made.0).unwrap();
    let now = |areas: &str| {
        let head = "Filename Type Size Used Priority\n";
        made.write("proc/swaps", format!("{head}{areas}"));
        sys.now().unwrap()
    };
    let before = now("/swapfile file 2097148 2066744 -1\n");
    assert_eq!(now("/swapfile file 2097148 2066748 -1\n"), before);
    let another = "/swapfile file 2097148 2066748 -1\n/dev/sdb1 partition 8 0 -2\n";
    assert_ne!(now(another), before);
    assert_ne!(now(""), before);
}

/// Of a loop device, also if nobody has mounted it
#[test]
fn what_is_behind_a_loop_is_found() {
    let made = Made::new();
    made.usb('b');
    let folder = made.0.join("stick");
    fs::create_dir(&folder).unwrap();
    let on_stick = ("8:17", folder.to_str().unwrap(), "/dev/sdb1");
    let image = made.disk("virtual", "loop0", 7, 0);
    made.part(&image, "loop0p1", 1);
    let behind = |file: &str| {
        let place = "sys/devices/virtual/block/loop0/loop/backing_file";
        made.write(place, format!("{file}\n"));
    };
    // A free one
    assert_eq!(made.offers(), ["sdb"]);
    behind("/dev/sdb1");
    assert!(made.why("sdb").contains("made another disk"));
    // What is mounted from it is on the stick, too.
    for number in ["7:0", "7:1"] {
        made.mounts(&[(number, "/media/me/x", "/dev/loop0")]);
        assert_eq!(places_in(&made.0, "sdb").unwrap(), ["/media/me/x"]);
    }
    // An image on the stick, and one that somebody has deleted meanwhile
    for file in ["image.iso", "gone.iso (deleted)"] {
        behind(folder.join(file).to_str().unwrap());
        made.mounts(&[on_stick]);
        assert!(made.why("sdb").contains("a file on it"));
        made.mounts(&[]);
        assert_eq!(made.offers(), ["sdb"], "it is on the inner disk");
    }
    // Only in memory
    behind("/dev/shm/image");
    made.mounts(&[("0:30", "/dev/shm", "tmpfs"), ("0:7", "/dev", "udev")]);
    assert_eq!(made.offers(), ["sdb"]);
    // A disk that is gone, but the loop is still there
    behind("/dev/sdz1 (deleted)");
    assert!(made.list().unwrap_err().contains("nobody knows what"));
    // The folder with its file is covered by what is in the file.
    behind(folder.join("image").to_str().unwrap());
    made.mounts(&[("7:0", folder.to_str().unwrap(), "/dev/loop0")]);
    assert!(made.list().unwrap_err().contains("made of"));
}

/// What says that others use a disk does not hide one that only the desktop has mounted.
#[test]
fn what_the_desktop_has_mounted_stays_offered() {
    let made = Made::new();
    let disk = made.usb('b');
    made.write("sys/fs/ext4/sdb1/x", "");
    made.write("sys/fs/ext4/features/x", "");
    assert!(made.why("sdb").contains("another program"));
    made.mounts(&[("8:17", "/media/me/x", "/dev/sdb1")]);
    assert_eq!(made.offers(), ["sdb"]);
    fs::remove_dir_all(made.0.join("sys/fs/ext4")).unwrap();
    let part = format!("sys/devices/{disk}/sdb1");
    made.link_in("sys/fs/btrfs/1234/devices", "sdb1", &part);
    made.mounts(&[("0:50", "/media/me/x", "/dev/sdb1")]);
    assert_eq!(made.offers(), ["sdb"]);
    made.mounts(&[]);
    assert!(made.why("sdb").contains("another program"));
    fs::remove_dir_all(made.0.join("sys/fs/btrfs")).unwrap();
    // NTFS has its folder elsewhere.
    made.write("proc/fs/ntfs3/sdb1/x", "");
    assert!(made.why("sdb").contains("another program"));
    fs::remove_dir_all(made.0.join("proc/fs")).unwrap();
    // A source below `/dev` that is no disk, as programs that show files have it
    made.mounts(&[("0:51", "/home/me/x", "/dev/null")]);
    assert_eq!(made.offers(), ["sdb"]);
    // A disk with a number that is pulled out, but still mounted
    made.mounts(&[("8:33", "/media/me/y", "/dev/sdc1")]);
    assert_eq!(made.offers(), ["sdb"]);
    for (kind, is_offered) in [("hfsplus", true), ("crypto_LUKS", true), ("bcache", false)] {
        made.write("run/udev/data/b8:17", format!("I:1\nE:ID_FS_TYPE={kind}\n"));
        assert_eq!(made.offers().len(), usize::from(is_offered), "{kind}");
    }
}

#[test]
fn a_disk_with_own_files_is_not_offered() {
    let made = Made::new();
    made.usb('b');
    let own = made.0.join("own");
    fs::create_dir(&own).unwrap();
    // It is not there yet, but would be on that disk.
    let place = [own.join("library/disk.img")];
    made.mounts(&[("8:17", own.to_str().unwrap(), "/dev/sdb1")]);
    let disks = list_in(&made.0, &place).unwrap();
    let why = disks.refused.iter().find(|disk| disk.name == "sdb");
    assert!(why.unwrap().why.contains("files of vBlub"), "{disks:?}");
    // Below `/`, which is another disk
    made.mounts(&[]);
    assert_eq!(list_in(&made.0, &place).unwrap().offered.len(), 1);
    // A disk that Linux does not know
    made.mounts(&[("0:50", own.to_str().unwrap(), "/dev/sdz1")]);
    assert!(
        list_in(&made.0, &place)
            .unwrap_err()
            .contains("nobody knows")
    );
}

#[test]
fn what_is_missing_or_unknown_is_a_no() {
    for (file, text, why) in [
        ("size", "0\n", "no disk or card"),
        ("size", "many\n", "size"),
        ("queue/logical_block_size", "4096\n", "512 bytes"),
        ("queue/logical_block_size", "", "logical_block_size"),
        ("diskseq", "", "diskseq"),
        ("hidden", "1\n", "hidden"),
        ("dev", "8\n", "dev"),
        ("device/type", "5\n", "no hard disk"),
        ("device/type", "SD\n", "no hard disk"),
    ] {
        let made = Made::new();
        let disk = made.usb('b');
        made.write(&format!("sys/devices/{disk}/{file}"), text);
        assert!(made.why("sdb").contains(why), "{file}: {}", made.why("sdb"));
    }
    for (removable, why) in [
        ("fixed\n", "inside of this computer"),
        ("unknown\n", "does not say"),
        ("", "does not say"),
    ] {
        let made = Made::new();
        made.usb('b');
        made.write(&format!("sys/devices/{USB}b/removable"), removable);
        assert!(made.why("sdb").contains(why), "{removable}");
    }
    // Behind the same connector as the disks inside
    let made = Made::new();
    let sata = "pci0000:00/0000:01:00.0/ata2/host1/1:0:0:0";
    made.write(&format!("sys/devices/{sata}/type"), "0\n");
    made.disk(sata, "sda", 8, 0);
    assert!(made.why("sda").contains("inside of this computer"));
    // An older Linux without the number
    let disk = made.usb('b');
    fs::remove_file(made.0.join(format!("sys/devices/{disk}/diskseq"))).unwrap();
    assert!(made.why("sdb").contains("diskseq"));
}

#[test]
fn names_cannot_confuse_a_terminal() {
    let made = Made::new();
    let disk = made.usb('b');
    made.write(
        &format!("sys/devices/{disk}/device/model"),
        b"\x1b[2J\xff\n",
    );
    made.write(&format!("sys/devices/{USB}b/serial"), "  \n");
    let disks = made.list().unwrap().offered;
    assert_eq!(disks[0].model, "Old ?[2J\u{fffd}");
    assert_eq!(disks[0].serial, None);
}

/// Two of a kind are both in the list, and nobody can choose between them.
#[test]
fn two_that_look_the_same_cannot_be_chosen() {
    let made = Made::new();
    made.usb('b');
    made.usb('c');
    let disks = made.list().unwrap();
    let chosen = crate::settings::ChosenDisk::new(&disks.offered[0]);
    assert!(disks.only(&chosen).unwrap_err().contains("look the same"));
}

/// On the computer that runs the tests, whatever it has. No disk is opened.
#[test]
fn this_computer_never_offers_its_own_disk() {
    let Ok(disks) = list(&[]) else {
        // For example in a container, which does not know its disk
        return;
    };
    assert!(
        disks
            .refused
            .iter()
            .any(|disk| disk.why.contains("started from it"))
    );
}

#[test]
fn everything_on_a_disk_is_unmounted() {
    let made = Made::new();
    let disk = made.usb('b');
    made.part(&disk, "sdb2", 18);
    made.usb('c');
    made.mounts(&[
        ("8:17", "/media/me/a", "/dev/sdb1"),
        ("8:33", "/media/me/c", "/dev/sdc1"),
        ("8:18", "/media/me/a/b", "/dev/sdb2"),
    ]);
    let mut asked = vec![];
    // The first one is busy, and the other one is tried nevertheless.
    let result = unmount_in(&made.0, "sdb", &mut |part| {
        asked.push(part.to_string());
        Err(format!("{part} is busy"))
    });
    assert_eq!(asked, ["sdb2", "sdb1"]);
    assert_eq!(result, Err("sdb2 is busy".into()));
    assert!(unmount_in(&made.0, "sdx", &mut |_| panic!()).is_err());
    assert_eq!(unmount_in(&made.0, "nvme0n1p1", &mut |_| panic!()), Ok(()));
}
