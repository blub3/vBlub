use super::*;
use crate::{Proof, RefusedUsbDevice};
use std::{
    env,
    os::unix::fs::symlink,
    process,
    sync::atomic::{AtomicU32, Ordering},
};

const KEYBOARD: &[u8] = &[
    5, 1, 9, 6, 0xa1, 1, 5, 7, 0x19, 0xe0, 0x29, 0xe7, 0x81, 2, 0xc0,
];
const GAMEPAD: &[u8] = &[5, 1, 9, 5, 0xa1, 1, 9, 0x30, 0x81, 2, 0xc0];
/// Something of its maker
const OTHER: &[u8] = &[6, 0, 0xff, 9, 1, 0xa1, 1, 0xc0];

/// Folders like those of the kernel, with made-up devices
pub struct Made(pub PathBuf);

impl Drop for Made {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

impl Made {
    pub fn new() -> Self {
        static NUMBER: AtomicU32 = AtomicU32::new(0);
        let number = NUMBER.fetch_add(1, Ordering::Relaxed);
        let name = format!("vblub-usb-{}-{number}", process::id());
        let made = Self(env::temp_dir().join(name));
        fs::create_dir_all(made.0.join("sys/bus/usb/devices")).unwrap();
        made.mounts(&[]);
        made
    }

    pub fn write(&self, path: &str, text: impl AsRef<[u8]>) {
        let path = self.0.join(path);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, text).unwrap();
    }

    /// Lines of number, place and source
    pub fn mounts(&self, mounts: &[(&str, &str, &str)]) {
        let lines = mounts.iter().map(|(number, place, source)| {
            format!("36 35 {number} / {place} rw,noatime shared:1 - ext4 {source} rw\n")
        });
        self.write("proc/self/mountinfo", lines.collect::<String>());
    }

    /// A device at this place below the controller. Returns its folder.
    pub fn device(&self, place: &str, removable: &str) -> String {
        let folder = format!("sys/devices/usb1/{place}");
        let name = place.rsplit('/').next().unwrap();
        for (file, text) in [
            ("idVendor", "1209\n"),
            ("idProduct", "0009\n"),
            ("bDeviceClass", "00\n"),
            ("bNumInterfaces", " 0\n"),
            ("busnum", "1\n"),
            ("devnum", "7\n"),
            ("manufacturer", "vBlub\n"),
            ("product", "Made up\n"),
            ("removable", removable),
        ] {
            self.write(&format!("{folder}/{file}"), text);
        }
        let link = self.0.join("sys/bus/usb/devices").join(name);
        symlink(self.0.join(&folder), link).unwrap();
        // The devices of a test have the same number, and the first one gets the link.
        let numbers = self.0.join("sys/dev/char");
        fs::create_dir_all(&numbers).unwrap();
        _ = symlink(self.0.join(&folder), numbers.join("189:6"));
        folder
    }

    /// The next interface, with class, sub-class and protocol
    pub fn interface(&self, device: &str, kind: [u8; 3]) -> String {
        let count = fs::read_to_string(self.0.join(device).join("bNumInterfaces")).unwrap();
        let count: usize = count.trim().parse().unwrap();
        self.write(
            &format!("{device}/bNumInterfaces"),
            format!(" {}\n", count + 1),
        );
        let folder = format!("{device}/{}:1.{count}", device.rsplit('/').next().unwrap());
        let files = [
            "bInterfaceClass",
            "bInterfaceSubClass",
            "bInterfaceProtocol",
        ];
        for (file, value) in files.into_iter().zip(kind) {
            self.write(&format!("{folder}/{file}"), format!("{value:02x}\n"));
        }
        self.write(
            &format!("{folder}/bInterfaceNumber"),
            format!("{count:02x}\n"),
        );
        folder
    }

    /// A stick with one partition. Returns the folder of its disk.
    pub fn stick(&self) -> String {
        let device = self.device("1-1", "removable\n");
        let interface = self.interface(&device, [8, 6, 80]);
        self.driver(&interface, "usb-storage");
        let disk = format!("{interface}/host6/target6:0:0/6:0:0:0/block/sdb");
        self.write(
            &format!("{interface}/host6/target6:0:0/6:0:0:0/type"),
            "0\n",
        );
        self.write(&format!("{disk}/dev"), "8:16\n");
        self.write(&format!("{disk}/size"), "60125184\n");
        self.write(&format!("{disk}/sdb1/dev"), "8:17\n");
        self.write(&format!("{disk}/sdb1/partition"), "1\n");
        for part in ["", "/sdb1"] {
            fs::create_dir(self.0.join(format!("{disk}{part}/holders"))).unwrap();
        }
        disk
    }

    /// The stick of [`Made::stick`] does what a real one did: it has no medium any more.
    pub fn eject(&self, disk: &str) {
        _ = fs::remove_dir_all(self.0.join(disk).join("sdb1"));
        self.write(&format!("{disk}/size"), "0\n");
    }

    /// The kernel names this driver for the interface.
    pub fn driver(&self, interface: &str, name: &str) {
        let link = self.0.join(interface).join("driver");
        _ = fs::remove_file(&link);
        symlink(format!("../../../bus/usb/drivers/{name}"), link).unwrap();
    }

    fn list_with(&self, places: Result<Vec<PathBuf>, String>) -> UsbDevices {
        list_in(&self.0, &places, Kinds::Every).unwrap()
    }

    fn list(&self) -> UsbDevices {
        self.list_with(Ok(vec!["/home/somebody".into()]))
    }

    /// Why the only device is refused, or nothing if it is offered
    fn why(&self) -> Option<String> {
        let mut list = self.list();
        assert_eq!(list.offered.len() + list.refused.len(), 1, "{list:?}");
        list.refused.pop().map(|refused| refused.why)
    }
}

#[test]
fn computers_without_usb_have_no_devices() {
    let made = Made::new();
    assert_eq!(made.list(), UsbDevices::default());
    fs::remove_dir_all(made.0.join("sys")).unwrap();
    assert_eq!(made.list(), UsbDevices::default());
}

#[test]
fn printers_and_sticks_are_offered() {
    let made = Made::new();
    let printer = made.device("1-2", "removable\n");
    made.interface(&printer, [7, 1, 2]);
    made.stick();
    made.write("sys/devices/usb1/1-1/serial", "7A\n");
    made.mounts(&[
        ("8:2", "/", "/dev/sda2"),
        ("8:17", "/media/somebody/My\\040Stick", "/dev/sdb1"),
    ]);
    // The computer's own controller is no device.
    made.write("sys/bus/usb/devices/usb1/idVendor", "1d6b\n");
    let list = made.list();
    assert!(list.refused.is_empty(), "{list:?}");
    let [stick, printer] = &list.offered[..] else {
        panic!("{list:?}")
    };
    assert_eq!(stick.name, "vBlub Made up");
    assert_eq!((stick.vendor, stick.product), (0x1209, 9));
    assert_eq!(stick.serial, UsbSerial::new("7A"));
    assert_eq!(printer.serial, None);
    assert_eq!(stick.location, 0x107);
    let sockets = [stick, printer].map(|one| one.socket.as_deref());
    assert_eq!(sockets, [Some("1-1"), Some("1-2")]);
    assert_eq!(stick.mounted, ["/media/somebody/My Stick"]);
    assert!(printer.mounted.is_empty());
    assert_ne!(stick.plugged_in, printer.plugged_in);
}

/// Nothing else was tried with a real device yet.
#[test]
fn only_sticks_and_disks_are_given_so_far() {
    const UNIT: &str = "sys/devices/usb1/1-1/1-1:1.0/host6/target6:0:0/6:0:0:0";
    const PART: &str = "sys/devices/usb1/1-1/1-1:1.0";
    type Change = fn(&Made);
    let why = |made: &Made| {
        let mut list = list_in(&made.0, &Ok(vec![]), Kinds::Disks).unwrap();
        assert_eq!(list.offered.len() + list.refused.len(), 1, "{list:?}");
        list.refused.pop().map(|refused| refused.why)
    };
    let changes: [(Change, Option<&str>); 9] = [
        (|_| (), None),
        // An ejected stick, and an empty reader with one slot: they look the same.
        (|made| made.eject(&format!("{UNIT}/block/sdb")), None),
        // Another driver for the same kind of disk
        (|made| made.driver(PART, "uas"), None),
        (|made| made.write(&format!("{UNIT}/type"), "5\n"), Some("")),
        (
            |made| fs::remove_file(made.0.join(UNIT).join("type")).unwrap(),
            Some(""),
        ),
        (
            |made| drop(made.interface("sys/devices/usb1/1-1", [0xff, 0, 0])),
            Some(""),
        ),
        (
            |made| made.driver(PART, "ums-realtek"),
            Some("is a reader for cards"),
        ),
        (
            |made| made.write(&format!("{UNIT}/model"), "USB  SD/MMC\n"),
            Some("says that it is a reader"),
        ),
        (
            |made| made.write("sys/devices/usb1/1-1/product", "Card Reader\n"),
            Some("says that it is a reader"),
        ),
    ];
    for (at, (change, expected)) in changes.into_iter().enumerate() {
        let made = Made::new();
        made.stick();
        change(&made);
        // Each would be offered without this rule.
        assert_eq!(made.why(), None, "{at}");
        let why = why(&made);
        assert_eq!(why.is_some(), expected.is_some(), "{at}: {why:?}");
        if let (Some(why), Some(expected)) = (why, expected) {
            assert!(
                why.starts_with(ONLY_DISKS) && why.contains(expected),
                "{at}: {why}"
            );
        }
    }
    // Two slots
    let made = Made::new();
    let disk = made.stick();
    let other = disk.replace("sdb", "sdc").replace("0:0/block", "0:1/block");
    made.write(&format!("{other}/dev"), "8:32\n");
    fs::create_dir(made.0.join(&other).join("holders")).unwrap();
    assert!(why(&made).unwrap().contains("has several"));
    // Other kinds
    for kind in [[7, 1, 2], [0x0b, 0, 0], [6, 1, 1], [0xff, 0, 0]] {
        let made = Made::new();
        let device = made.device("1-1", "removable\n");
        made.interface(&device, kind);
        assert_eq!(made.why(), None);
        assert_eq!(why(&made).as_deref(), Some(ONLY_DISKS), "{kind:?}");
    }
    // The reason why this computer needs something comes first.
    let made = Made::new();
    let keyboard = made.device("1-1", "removable\n");
    made.interface(&keyboard, [3, 1, 1]);
    assert!(why(&made).unwrap().contains("keyboard"));
}

#[test]
fn what_people_and_the_computer_need_is_refused() {
    let cases: [([u8; 3], &str); 9] = [
        ([9, 0, 0], "hub"),
        ([3, 1, 1], "keyboard"),
        ([3, 1, 2], "keyboard"),
        // No description
        ([3, 0, 0], "does not say"),
        ([0xe0, 1, 1], "Bluetooth"),
        ([2, 6, 0], "network"),
        ([2, 13, 0], "network"),
        ([1, 1, 0], "sound"),
        ([14, 1, 0], "sound"),
    ];
    for (kind, expected) in cases {
        let made = Made::new();
        let device = made.device("1-1", "removable\n");
        // One bad part is enough.
        made.interface(&device, [7, 1, 2]);
        made.interface(&device, kind);
        if kind[0] == 9 {
            made.write(&format!("{device}/bDeviceClass"), "09\n");
        }
        let why = made.why().unwrap();
        assert!(why.contains(expected), "{kind:?}: {why}");
    }
    for (file, text, expected) in [
        ("idVendor", "05ac\n", "Apple"),
        ("bDeviceClass", "e0\n", "Bluetooth"),
        ("removable", "fixed\n", "built into"),
        ("removable", "unknown\n", "does not say"),
        ("removable", "", "does not say"),
        ("bNumInterfaces", " 2\n", "strange"),
        ("bNumInterfaces", "\n", "strange"),
        ("idProduct", "12345\n", "strange"),
        ("busnum", "x\n", "strange"),
    ] {
        let made = Made::new();
        let device = made.device("1-1", "removable\n");
        made.interface(&device, [7, 1, 2]);
        assert_eq!(made.why(), None);
        made.write(&format!("{device}/{file}"), text);
        let why = made.why().unwrap();
        assert!(why.contains(expected), "{file}: {why}");
    }
    let made = Made::new();
    made.device("1-1", "removable\n");
    assert!(made.why().unwrap().contains("what it can do"));
}

/// Many network cards and receivers only tell that they are of their maker's kind.
/// What the kernel made from them says more.
#[test]
fn drivers_tell_what_a_device_is() {
    for (part, expected) in [
        ("net/eth1", "network"),
        ("ieee80211/phy0", "network"),
        ("bluetooth/hci0", "network"),
        ("input/input7", "keys"),
        ("drm/card1", "screen"),
        ("graphics/fb1", "screen"),
    ] {
        let made = Made::new();
        let device = made.device("1-1", "removable\n");
        let interface = made.interface(&device, [0xff, 0, 0]);
        assert_eq!(made.why(), None);
        fs::create_dir_all(made.0.join(&interface).join(part)).unwrap();
        let why = made.why().unwrap();
        assert!(why.contains(expected), "{part}: {why}");
    }
}

/// Whoever has a part of it would lose it, and a machine that has it already, too.
#[test]
fn what_a_program_uses_is_refused() {
    let made = Made::new();
    let device = made.device("1-1", "removable\n");
    let parts = [[7, 1, 2], [0xff, 0, 0]].map(|kind| made.interface(&device, kind));
    made.driver(&parts[0], "usblp");
    assert_eq!(made.why(), None);
    made.driver(&parts[1], "usbfs");
    assert_eq!(made.why().as_deref(), Some("another program uses it"));
    let link = made.0.join(&parts[1]).join("driver");
    fs::remove_file(&link).unwrap();
    // No link, so nobody knows what it says.
    fs::write(link, "").unwrap();
    assert!(made.why().unwrap().contains("strange"));
}

/// A trial showed it: the disk stays, but its parts are gone and its size is 0.
#[test]
fn an_ejected_stick_is_empty() {
    let made = Made::new();
    let disk = made.stick();
    let is_empty = || made.list().offered[0].is_empty;
    assert!(!is_empty());
    made.eject(&disk);
    assert!(is_empty());
    // Plugged in again
    made.write(&format!("{disk}/size"), "60125184\n");
    assert!(!is_empty());
    // Nobody knows.
    fs::remove_file(made.0.join(format!("{disk}/size"))).unwrap();
    assert!(!is_empty());

    // A reader with a card in one of its slots
    made.eject(&disk);
    let other = disk.replace("sdb", "sdc").replace("0:0/block", "0:1/block");
    made.write(&format!("{other}/dev"), "8:32\n");
    made.write(&format!("{other}/size"), "1024\n");
    fs::create_dir(made.0.join(format!("{other}/holders"))).unwrap();
    assert!(!is_empty());
    made.write(&format!("{other}/size"), "0\n");
    assert!(is_empty());

    // Not something without a disk
    let made = Made::new();
    let printer = made.device("1-2", "removable\n");
    made.interface(&printer, [7, 1, 2]);
    assert!(!made.list().offered[0].is_empty);
}

/// Its driver was not given back, or is not ready.
#[test]
fn sticks_without_their_disk_are_refused() {
    let made = Made::new();
    let disk = made.stick();
    fs::remove_dir_all(made.0.join(disk)).unwrap();
    assert!(made.why().unwrap().contains("yet"));
    let driver = "sys/devices/usb1/1-1/1-1:1.0/driver";
    fs::remove_file(made.0.join(driver)).unwrap();
    assert!(made.why().unwrap().contains("put it in again"));
}

#[test]
fn only_files_of_disks_are_followed() {
    let made = Made::new();
    let link = made.0.join("link");
    symlink("/dev/null", &link).unwrap();
    assert_eq!(file_of_disk(link.clone()), link);
    let around = Path::new("/dev/..").join(link.strip_prefix("/").unwrap());
    assert_eq!(file_of_disk(around.clone()), around);
    assert_eq!(file_of_disk("/dev/null".into()), Path::new("/dev/null"));
}

#[test]
fn parts_for_people_are_judged_by_their_reports() {
    let both = [GAMEPAD, KEYBOARD].concat();
    for (description, is_offered) in [
        (GAMEPAD, true),
        (OTHER, true),
        (KEYBOARD, false),
        (&both, false),
        (&[], false),
        (&GAMEPAD[..3], false),
    ] {
        let made = Made::new();
        let device = made.device("1-1", "removable\n");
        let interface = made.interface(&device, [3, 0, 0]);
        let report = format!("{interface}/0003:1209:0009.0001");
        made.write(&format!("{report}/report_descriptor"), description);
        // Linux makes these for a gamepad, too.
        fs::create_dir_all(made.0.join(report).join("input/input9")).unwrap();
        assert_eq!(made.why().is_none(), is_offered, "{description:?}");
    }
}

/// Linux takes keys from wherever they are, also from a gamepad. One that has only buttons
/// and sticks can go to a machine.
#[test]
fn only_gamepads_without_keys_are_offered() {
    // A gamepad or a joystick with these items in it
    let with = |kind: u8, items: &[&[u8]]| {
        let start = &[5, 1, 9, kind, 0xa1, 1][..];
        [&[start], items, &[&[0xc0]]].concat().concat()
    };
    const BUTTONS: &[u8] = &[
        5, 9, 0x19, 1, 0x29, 16, 0x15, 0, 0x25, 1, 0x75, 1, 0x95, 16, 0x81, 2,
    ];
    const STICKS: &[u8] = &[
        5, 1, 9, 1, 0xa1, 0, 9, 0x30, 9, 0x31, 9, 0x32, 9, 0x35, 0x75, 8, 0x95, 4, 0x81, 2, 0xc0,
    ];
    const HAT: &[u8] = &[
        5, 1, 9, 0x39, 0x15, 0, 0x25, 7, 0x75, 4, 0x95, 1, 0x81, 0x42,
    ];
    const CROSS: &[u8] = &[5, 1, 0x19, 0x90, 0x29, 0x93, 0x81, 2];
    // What its maker added, its motors (an output), and how full its battery is
    const OF_MAKER: &[u8] = &[6, 0, 0xff, 9, 0x20, 0x95, 6, 0x81, 2, 9, 0x21, 0x91, 2];
    const FULL: &[u8] = &[5, 0x85, 9, 0x65, 0x81, 2];
    let real = with(5, &[STICKS, HAT, BUTTONS, OF_MAKER]);
    let offered = [
        ("a gamepad", real.clone()),
        ("a joystick", with(4, &[BUTTONS, STICKS, HAT])),
        ("a wheel", with(8, &[STICKS, BUTTONS])),
        ("a cross", with(5, &[BUTTONS, CROSS])),
        ("a battery in it", with(5, &[BUTTONS, STICKS, FULL])),
        (
            "many buttons",
            with(4, &[&[5, 9, 0x19, 1, 0x29, 128, 0x81, 2]]),
        ),
        ("a pedal of its maker", OTHER.to_vec()),
    ];
    let letters = [5, 7, 0x19, 4, 0x29, 0x1d, 0x81, 2];
    let refused = [
        ("letters", with(5, &[STICKS, BUTTONS, &letters])),
        ("one letter", with(5, &[&[5, 7, 9, 4, 0x81, 2]])),
        // Each number says its page itself: letters, and volume.
        ("own page", with(5, &[&[5, 9, 0x0b, 4, 0, 7, 0, 0x81, 2]])),
        (
            "own page of a range",
            with(5, &[&[5, 9, 0x1b, 4, 0, 7, 0, 0x2b, 9, 0, 7, 0, 0x81, 2]]),
        ),
        ("volume", with(4, &[BUTTONS, &[5, 12, 9, 0xe9, 0x81, 2]])),
        (
            "numbers",
            with(4, &[&[5, 11, 0x19, 0xb0, 0x29, 0xb9, 0x81, 2]]),
        ),
        ("switch off", with(5, &[&[5, 1, 9, 0x81, 0x81, 2]])),
        (
            "a wide range",
            with(5, &[&[5, 1, 0x19, 0x30, 0x29, 0x90, 0x81, 2]]),
        ),
        // The last number comes first.
        (
            "a turned range",
            with(5, &[&[5, 7, 0x29, 9, 0x19, 4, 0x81, 2]]),
        ),
        (
            "in a second part",
            [real.clone(), KEYBOARD.to_vec()].concat(),
        ),
        ("in a part of its maker", {
            let start = &OTHER[..OTHER.len() - 1];
            [start, &letters, &[0xc0]].concat()
        }),
    ];
    let why = |description: &[u8], keys: &str| {
        let made = Made::new();
        let device = made.device("1-1", "removable\n");
        let interface = made.interface(&device, [3, 0, 0]);
        let report = format!("{interface}/0003:1209:0009.0001");
        made.write(&format!("{report}/report_descriptor"), description);
        made.write(&format!("{report}/input/input9/capabilities/key"), keys);
        made.why()
    };
    const NO_KEYS: &str = "0\n";
    for (name, description) in offered {
        assert_eq!(why(&description, NO_KEYS), None, "{name}");
    }
    for (name, description) in refused {
        let why = why(&description, NO_KEYS).unwrap_or_default();
        assert!(why.contains("keyboard"), "{name}: {why}");
    }
    // What the kernel has made of it. The first line is that of a usual gamepad.
    for (keys, is_offered) in [
        ("7fdb000000000000 0 0 0 0\n", true),
        ("ffff00000000 0 0 0 0\n", true),
        // The cross, and more than 16 buttons of a joystick
        ("f00000000 0 0 0 0 0 0 0 0\n", true),
        ("ffffffffff 0 0 0 0 0 0 0 0 0 0 0\n", true),
        ("ff 0 0 0 0 0 0 0 0 0 0\n", false),
        ("1ffffffffff 0 0 0 0 0 0 0 0 0 0 0\n", false),
        // Letters, volume, and a key with a high number
        ("7f07fc3ff0000\n", false),
        ("7fdb000000000000 0 0 e000000000000 0\n", false),
        ("1 0 0 0 0 0 0\n", false),
        ("nonsense\n", false),
    ] {
        assert_eq!(why(&real, keys).is_none(), is_offered, "{keys}");
    }
}

/// People use these for themselves, but may want them in a machine as well.
#[test]
fn what_people_prove_themselves_with_is_named() {
    const KEY: &[u8] = &[6, 0xd0, 0xf1, 9, 1, 0xa1, 1, 9, 0x20, 0x81, 2, 0xc0];
    for (is_key, is_reader, expected) in [
        (false, false, None),
        (true, false, Some(Proof::Key)),
        (false, true, Some(Proof::CardReader)),
        (true, true, Some(Proof::Key)),
    ] {
        let made = Made::new();
        let device = made.device("1-1", "removable\n");
        made.interface(&device, [7, 1, 2]);
        if is_reader {
            made.interface(&device, [0x0b, 0, 0]);
        }
        if is_key {
            let interface = made.interface(&device, [3, 0, 0]);
            made.write(&format!("{interface}/0003:1/report_descriptor"), KEY);
        }
        assert_eq!(made.list().offered[0].proof, expected);
    }
}

#[test]
fn uses_are_read_from_descriptions() {
    assert_eq!(uses_in(KEYBOARD), [Some((1, 6)), Some((7, 0xe0))]);
    assert_eq!(uses_in(OTHER), [Some((0xff00, 1))]);
    // A page of its own in the use, and the page that is only set later
    assert_eq!(uses_in(&[0x0b, 2, 0, 1, 0, 0xa1, 1]), [Some((1, 2))]);
    assert_eq!(uses_in(&[9, 2, 5, 1, 0xa1, 1]), [Some((1, 2))]);
    // The page is kept and comes back.
    let kept = [5, 1, 0xa4, 5, 12, 0xb4, 9, 6, 0xa1, 1];
    assert_eq!(uses_in(&kept), [Some((1, 6))]);
    // Other collections are only parts.
    assert_eq!(uses_in(&[5, 1, 9, 1, 0xa1, 0]), []);
    for strange in [
        &[0xa1, 1][..],
        &[0xb4],
        &[5],
        &[0xfe, 0, 0],
        &[5, 1, 0x19, 1, 0x29, 9, 0xa1, 1],
    ] {
        assert!(uses_in(strange).contains(&None), "{strange:?}");
    }
    for length in 0..KEYBOARD.len() {
        for byte in 0..=255 {
            let mut bad = KEYBOARD.to_vec();
            bad[length] = byte;
            uses_in(&bad);
            uses_in(&bad[..length]);
        }
    }
}

#[test]
fn devices_in_a_hub_are_where_the_hub_is() {
    for (hub, device, is_offered) in [
        ("removable\n", "unknown\n", true),
        ("fixed\n", "unknown\n", false),
        ("fixed\n", "removable\n", true),
        ("removable\n", "fixed\n", false),
        ("unknown\n", "unknown\n", false),
    ] {
        let made = Made::new();
        let folder = made.device("1-1", hub);
        made.write(&format!("{folder}/bDeviceClass"), "09\n");
        made.interface(&folder, [9, 0, 0]);
        let inner = made.device("1-1/1-1.4", device);
        made.interface(&inner, [7, 1, 2]);
        let list = made.list();
        assert_eq!(list.offered.len(), usize::from(is_offered), "{list:?}");
        // The hub does not have the parts of its devices.
        let is_hub = |one: &RefusedUsbDevice| {
            one.why.contains("hub") || hub == "fixed\n" && one.why.contains("built into")
        };
        assert!(list.refused.iter().any(is_hub), "{list:?}");
    }
}

#[test]
fn disks_that_the_computer_needs_are_refused() {
    let system = ("8:17", "/", "/dev/sdb1");
    let home = ("8:17", "/home", "/dev/sdb1");
    // This kind of file system has a number of its own.
    let other = ("0:41", "/srv", "/dev/sdb1");
    let whole = ("8:16", "/boot/efi", "/dev/sdb");
    for mount in [system, home, other, whole] {
        let made = Made::new();
        made.stick();
        assert_eq!(made.why(), None);
        made.mounts(&[("8:17", "/media/a", "/dev/sdb1"), mount]);
        assert!(made.why().unwrap().contains("needs it for"), "{mount:?}");
    }

    let made = Made::new();
    let disk = made.stick();
    made.mounts(&[("8:17", "/media/a", "/dev/sdb1")]);
    let list = made.list_with(Ok(vec!["/media/a/Machines".into()]));
    assert!(list.refused[0].why.contains("vBlub needs it"));
    // `a` is not the start of `ab`.
    let list = made.list_with(Ok(vec!["/media/ab".into()]));
    assert_eq!(list.offered.len(), 1);
    let list = made.list_with(Err("nobody knows".into()));
    assert!(list.refused[0].why.contains("nobody knows"));

    for (path, text, expected) in [
        (
            "proc/swaps",
            "Filename\n/dev/sdb1 partition 1 0 -2\n",
            "memory",
        ),
        (
            "proc/swaps",
            "Filename\n/media/a/swap file 1 0 -2\n",
            "memory",
        ),
        ("proc/spl/kstat/zfs/tank/state", "ONLINE\n", "ZFS"),
        ("proc/self/mountinfo", "nonsense\n", "nobody understands"),
        (&format!("{disk}/sdb1/holders/dm-0"), "", "another disk"),
        (&format!("{disk}/dev"), "", ""),
    ] {
        let made = Made::new();
        made.stick();
        made.mounts(&[("8:17", "/media/a", "/dev/sdb1")]);
        assert_eq!(made.why(), None);
        if expected.is_empty() {
            fs::remove_file(made.0.join(path)).unwrap();
        } else {
            made.write(path, text);
        }
        assert!(made.why().unwrap().contains(expected), "{path}");
    }
    let made = Made::new();
    made.stick();
    made.write("sys/fs/btrfs/1234/devices/sdb1/dev", "8:17\n");
    assert!(made.why().unwrap().contains("several disks"));
}

/// Nobody may pretend anything by its name.
#[test]
fn names_are_foreign_text() {
    let made = Made::new();
    let device = made.device("1-1", "removable\n");
    made.interface(&device, [7, 1, 2]);
    made.write(&format!("{device}/product"), b"\"; rm $HOME\n\x1b[2J\xff\n");
    let name = &made.list().offered[0].name;
    assert_eq!(name, "vBlub \"; rm $HOME??[2J\u{fffd}");
    for file in ["manufacturer", "product"] {
        fs::remove_file(made.0.join(&device).join(file)).unwrap();
    }
    assert_eq!(made.list().offered[0].name, "");
}

#[test]
fn words_of_the_kernel_are_understood() {
    assert_eq!(plain(b"a\\040b\\134\\011"), b"a b\\\t");
    assert_eq!(plain(b"a\\04"), b"a\\04");
    assert_eq!(plain(b"\\999"), b"\\999");
}

#[test]
fn a_device_describes_what_it_can_do() {
    let made = Made::new();
    made.stick();
    let folder = "sys/devices/usb1/1-1";
    let bytes = crate::description::BYTES;
    made.write(&format!("{folder}/descriptors"), bytes);
    made.write(&format!("{folder}/bConfigurationValue"), "2\n");
    let mut device = made.list().offered.remove(0);
    let description = Description::read(bytes, 2).unwrap();
    assert_eq!(description_in(&made.0, &device), Ok(description));
    for (text, speed) in [
        ("1.5", Speed::Low),
        ("12", Speed::Full),
        ("480", Speed::High),
        ("5000", Speed::Super),
    ] {
        made.write(&format!("{folder}/speed"), format!("{text}\n"));
        assert_eq!(speed_in(&made.0, &device), Ok(speed));
    }
    made.write(&format!("{folder}/speed"), "unknown\n");
    assert!(speed_in(&made.0, &device).is_err());
    // One that has no configuration now
    made.write(&format!("{folder}/bConfigurationValue"), "\n");
    assert!(description_in(&made.0, &device).is_err());
    made.write(&format!("{folder}/bConfigurationValue"), "2\n");
    device.plugged_in += 1;
    let why = description_in(&made.0, &device).unwrap_err();
    assert_eq!(why, "another device is there now");
}
