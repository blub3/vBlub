use super::*;
use crate::real_disks::plist::parse;

const HFS: &str = "48465300-0000-11AA-AA11-00306543ECAC";

/// A number for each entry, as in the registry
fn entry(class: &str, name: &str, values: &[(&str, Value)], below: Vec<Value>) -> Value {
    let mut entry: std::collections::BTreeMap<_, _> = values
        .iter()
        .map(|(key, value)| (key.to_string(), value.clone()))
        .collect();
    entry.insert("IOObjectClass".into(), words(class));
    entry.insert("IORegistryEntryName".into(), words(name));
    entry.insert("IORegistryEntryChildren".into(), Value::List(below));
    Value::Dictionary(entry)
}

fn words(text: &str) -> Value {
    Value::Text(text.into())
}

fn part(name: &str, kind: &str, below: Vec<Value>) -> Value {
    media(name, kind, false, 512, below)
}

fn media(name: &str, kind: &str, whole: bool, sector: u64, below: Vec<Value>) -> Value {
    let values = [
        ("BSD Name", words(name)),
        ("Content", words(kind)),
        ("Content Hint", words(kind)),
        ("Whole", Value::Truth(whole)),
        ("Leaf", Value::Truth(below.is_empty())),
        ("Open", Value::Truth(!below.is_empty())),
        ("Preferred Block Size", Value::Number(sector)),
        ("Size", Value::Number(40 << 30)),
        ("IORegistryEntryID", Value::Number(1000)),
        ("BSD Major", Value::Number(1)),
        ("BSD Minor", Value::Number(9)),
    ];
    entry("IOMedia", &format!("Name of {name}"), &values, below)
}

fn drive(bus: &str, place: &str, below: Vec<Value>) -> Value {
    let list = |values: &[(&str, &str)]| {
        let values = values.iter();
        Value::Dictionary(
            values
                .map(|(key, value)| (key.to_string(), words(value)))
                .collect(),
        )
    };
    let connection = [
        ("Physical Interconnect", bus),
        ("Physical Interconnect Location", place),
    ];
    let about = [
        ("Vendor Name", "Old "),
        ("Product Name", " Disk"),
        ("Serial Number", " 123 "),
    ];
    let values = [
        ("device-type", words("Generic")),
        ("Protocol Characteristics", list(&connection)),
        ("Device Characteristics", list(&about)),
    ];
    let below = vec![entry("IOBlockStorageDriver", "", &[], below)];
    entry("IOBlockStorageServices", "", &values, below)
}

/// A disk of an old Mac, on a USB adapter
fn old_disk() -> Value {
    let map = part("disk4s1", "Apple_partition_map", vec![]);
    let volume = part("disk4s2", "Apple_HFS", vec![]);
    let scheme = entry("IOApplePartitionScheme", "", &[], vec![map, volume]);
    drive(
        "USB",
        "External",
        vec![media("disk4", "", true, 512, vec![scheme])],
    )
}

/// The disk of this computer
fn inner_disk() -> Value {
    let volume = |name| entry("AppleAPFSVolume", "", &[("BSD Name", words(name))], vec![]);
    let volumes = vec![volume("disk1s1"), volume("disk1s5")];
    let container = entry(
        "AppleAPFSMedia",
        "",
        &[("BSD Name", words("disk1"))],
        volumes,
    );
    let part = part(
        "disk0s2",
        "7C3457EF-0000-11AA-AA11-00306543ECAC",
        vec![container],
    );
    let scheme = entry("IOGUIDPartitionScheme", "", &[], vec![part]);
    let disk = media("disk0", "GUID_partition_scheme", true, 4096, vec![scheme]);
    drive("PCI-Express", "Internal", vec![disk])
}

fn mount(source: &str, place: &str) -> Mount {
    Mount {
        source: source.into(),
        place: place.into(),
    }
}

fn root() -> Vec<Mount> {
    vec![
        mount("/dev/disk1s1", "/"),
        mount("devfs", "/dev"),
        mount("/dev/disk1s5", "/System/Volumes/Data"),
        mount("map auto_home", "/System/Volumes/Data/home"),
        mount("//somebody@server/files", "/Volumes/files"),
    ]
}

/// Sorts this computer's disk and another one.
fn with(other: Value, more: &[Mount], own: &[&str]) -> Result<RealDisks, String> {
    let mounts = [&root()[..], more].concat();
    let own: Vec<_> = own.iter().map(|source| source.to_string()).collect();
    sort(&Value::List(vec![inner_disk(), other]), &mounts, &own, None)
}

/// Why the other disk is refused
fn refusal(other: Value, more: &[Mount], own: &[&str]) -> String {
    let disks = with(other, more, own).unwrap();
    assert_eq!(disks.offered, []);
    assert_eq!(disks.refused.len(), 2);
    disks.refused[1].why.clone()
}

/// Changes the first entry for which `is_it` says so.
fn change(node: &mut Value, class: &str, key: &str, value: Option<Value>) -> bool {
    let Value::Dictionary(values) = node else {
        return false;
    };
    if values.get("IOObjectClass") == Some(&words(class)) {
        match value {
            Some(value) => values.insert(key.into(), value),
            None => values.remove(key),
        };
        return true;
    }
    let Some(Value::List(below)) = values.get_mut("IORegistryEntryChildren") else {
        return false;
    };
    below
        .iter_mut()
        .any(|child| change(child, class, key, value.clone()))
}

#[test]
fn old_disks_are_offered() {
    let own = ["/dev/disk1s5", "/dev/disk1s1", "//somebody@server/files"];
    let disks = with(old_disk(), &[], &own).unwrap();
    let expected = RealDisk {
        name: "disk4".into(),
        device: (1, 9),
        plugged_in: 1000,
        model: "Old Disk".into(),
        serial: Some("123".into()),
        size: 40 << 30,
        bus: "USB",
        partitions: vec!["Name of disk4s1".into(), "Name of disk4s2".into()],
        mounted: vec![],
    };
    assert_eq!(disks.offered, [expected]);
    assert_eq!(disks.refused.len(), 1);
    assert!(disks.refused[0].why.contains("started from it"));

    // In use, but only as something that a person has plugged in
    let volume = mount("/dev/disk4s2", "/Volumes/Macintosh HD");
    let disks = with(old_disk(), &[volume], &own).unwrap();
    assert_eq!(disks.offered[0].mounted, ["/Volumes/Macintosh HD"]);

    // Without partitions, with the other maps, on other buses
    let plain = media("disk4", "", true, 512, vec![]);
    for bus in BUSES {
        let disks = with(drive(bus, "External", vec![plain.clone()]), &[], &[]).unwrap();
        assert_eq!(disks.offered[0].bus, bus);
    }
    for (scheme, kind) in [
        ("IOGUIDPartitionScheme", HFS),
        ("IOFDiskPartitionScheme", "DOS_FAT_32"),
    ] {
        let scheme = entry(scheme, "", &[], vec![part("disk4s1", kind, vec![])]);
        let disk = media("disk4", "", true, 512, vec![scheme]);
        let disks = with(drive("USB", "External", vec![disk]), &[], &[]).unwrap();
        assert_eq!(disks.offered.len(), 1);
    }
}

#[test]
fn disks_with_own_files_are_refused() {
    for source in ["/dev/disk4s2", "/dev/disk4", "/dev/disk4s1"] {
        let why = refusal(old_disk(), &[], &[source]);
        assert!(why.contains("files of vBlub"), "{why}");
    }
    for place in [
        "/Users",
        "/System/Volumes/VM",
        "/private/var/vm",
        "/Volumes",
        "/Volumes/",
        "/Volumes/a/b",
        "/VolumesX",
        "/opt",
        "",
    ] {
        let why = refusal(old_disk(), &[mount("/dev/disk4s2", place)], &[]);
        assert!(why.contains("this computer needs it"), "{place}: {why}");
        // Another volume in the usual place does not help.
        let both = [
            mount("/dev/disk4s1", "/Volumes/Old"),
            mount("/dev/disk4s2", place),
        ];
        refusal(old_disk(), &both, &[]);
    }
}

#[test]
fn computers_that_start_from_outside_keep_their_disk() {
    let mounts = [mount("/dev/disk4s2", "/")];
    let drives = Value::List(vec![inner_disk(), old_disk()]);
    let disks = sort(&drives, &mounts, &[], None).unwrap();
    assert_eq!(disks.offered, []);
    assert!(disks.refused[0].why.contains("inside"));
    assert!(disks.refused[1].why.contains("started from it"));
}

#[test]
fn unknown_connections_are_refused() {
    let disk = || vec![media("disk4", "", true, 512, vec![])];
    for bus in [
        "PCI-Express",
        "SATA",
        "Thunderbolt",
        "Virtual Interface",
        "Apple Fabric",
        "Fibre Channel Interface",
        "usb",
        "USB ",
        "",
    ] {
        refusal(drive(bus, "External", disk()), &[], &[]);
    }
    for place in [
        "Internal",
        "File",
        "Internal/External",
        "RAM",
        "external",
        "",
    ] {
        refusal(drive("USB", place, disk()), &[], &[]);
    }
    for key in ["Protocol Characteristics", "device-type"] {
        let mut other = old_disk();
        assert!(change(&mut other, "IOBlockStorageServices", key, None));
        refusal(other, &[], &[]);
    }
    for kind in ["CD", "DVD", "BD", "Unknown"] {
        let mut other = old_disk();
        let kind = Some(words(kind));
        change(&mut other, "IOBlockStorageServices", "device-type", kind);
        refusal(other, &[], &[]);
    }
}

/// macOS says of a disk without partitions that somebody has it open.
#[test]
fn only_this_program_may_have_it_open() {
    let mut disk = drive(
        "USB",
        "External",
        vec![media("disk4", "", true, 512, vec![])],
    );
    change(&mut disk, "IOMedia", "Open", Some(Value::Truth(true)));
    let drives = Value::List(vec![inner_disk(), disk]);
    let offered = |opened| sort(&drives, &root(), &[], opened).unwrap().offered.len();
    assert_eq!([None, Some("disk5"), Some("disk4")].map(offered), [0, 0, 1]);
}

#[test]
fn disks_with_something_unknown_are_refused() {
    let with_below = |below| {
        let part = part("disk4s2", "Apple_HFS", vec![below]);
        let scheme = entry("IOApplePartitionScheme", "", &[], vec![part]);
        let disk = media("disk4", "", true, 512, vec![scheme]);
        refusal(drive("USB", "External", vec![disk]), &[], &[])
    };
    for class in [
        "AppleRAIDMember",
        "CoreStoragePhysical",
        "IOAppleLabelScheme",
        "InventedNextYear",
        "iomedia",
        "",
    ] {
        assert!(with_below(entry(class, "", &[], vec![])).contains("unknown"));
    }
    let why = with_below(entry("AppleAPFSContainerScheme", "", &[], vec![]));
    assert!(why.contains("APFS"));
    assert!(with_below(Value::Other).contains("without a name"));

    // Also if macOS has not made anything out of it
    for kind in NEVER {
        for kind in [
            kind.to_string(),
            kind.to_lowercase(),
            format!("{kind}_Offline"),
        ] {
            let part = part("disk4s2", &kind, vec![]);
            let scheme = entry("IOGUIDPartitionScheme", "", &[], vec![part]);
            let disk = media("disk4", "", true, 512, vec![scheme]);
            let why = refusal(drive("USB", "External", vec![disk]), &[], &[]);
            assert!(why.contains("larger disk"), "{kind}: {why}");
        }
    }
}

#[test]
fn strange_disks_are_refused() {
    let number = |number| Some(Value::Number(number));
    for (key, value) in [
        ("BSD Name", None),
        ("BSD Name", Some(words(""))),
        ("BSD Name", Some(words("disk"))),
        ("BSD Name", Some(words("disk4s9"))),
        ("BSD Name", Some(words("disk-4"))),
        ("BSD Name", Some(words("disk99999999999"))),
        ("BSD Name", Some(words("../disk4"))),
        // Its parts belong to disk 4.
        ("BSD Name", Some(words("disk5"))),
        ("Whole", None),
        ("Whole", Some(Value::Truth(false))),
        ("Whole", Some(words("Yes"))),
        ("Open", None),
        ("Leaf", None),
        ("Preferred Block Size", None),
        ("Preferred Block Size", number(0)),
        ("Preferred Block Size", number(520)),
        ("Preferred Block Size", number(2048)),
        ("Preferred Block Size", number(4096)),
        ("Size", None),
        ("Size", number(0)),
        ("Size", number(1000)),
        ("Size", Some(Value::Other)),
        ("IORegistryEntryID", None),
    ] {
        let mut other = old_disk();
        assert!(change(&mut other, "IOMedia", key, value.clone()));
        let why = refusal(other, &[], &[]);
        assert!(!why.is_empty(), "{key} {value:?}");
    }
    assert!(refusal(drive("USB", "External", vec![]), &[], &[]).contains("no disk or card"));
    let two = ["disk4", "disk5"].map(|name| media(name, "", true, 512, vec![]));
    refusal(drive("USB", "External", two.to_vec()), &[], &[]);

    // Open without a place: a program or another machine has it.
    let mut used = drive(
        "USB",
        "External",
        vec![media("disk4", "", true, 512, vec![])],
    );
    change(&mut used, "IOMedia", "Open", Some(Value::Truth(true)));
    assert!(refusal(used.clone(), &[], &[]).contains("another program"));
    let volume = mount("/dev/disk4", "/Volumes/Old");
    assert_eq!(with(used, &[volume], &[]).unwrap().offered.len(), 1);
}

#[test]
fn lists_that_do_not_fit_together_are_refused() {
    // Not in the list, although something is there
    for lost in ["/dev/disk9", "/dev/disk9s1", "/dev/disk40s2"] {
        assert!(with(old_disk(), &[mount(lost, "/Volumes/Lost")], &[]).is_err());
        assert!(with(old_disk(), &[], &[lost]).is_err());
    }
    assert!(with(old_disk(), &[], &["/dev/something"]).is_err());
    let twice = Value::List(vec![inner_disk(), old_disk(), old_disk()]);
    assert!(sort(&twice, &root(), &[], None).is_err());
    let good = Value::List(vec![inner_disk(), old_disk()]);
    assert!(sort(&good, &root(), &[], None).is_ok());
    for mounts in [
        vec![],
        vec![mount("/dev/disk4s2", "/Volumes/Old")],
        vec![mount("server:/root", "/")],
        vec![mount("/dev/disk1s1", "/"), mount("/dev/disk4s2", "/")],
    ] {
        assert!(sort(&good, &mounts, &[], None).is_err(), "{mounts:?}");
    }
    for tree in [Value::Other, words("disk4"), Value::List(vec![])] {
        assert!(sort(&tree, &root(), &[], None).is_err());
    }
    // Something that is no drive at all
    let strange = Value::List(vec![inner_disk(), Value::Other, words("x")]);
    let disks = sort(&strange, &root(), &[], None).unwrap();
    assert_eq!((disks.offered.len(), disks.refused.len()), (0, 3));
}

/// Takes one value after the other out of the disk that is offered. It may only
/// stay if nothing depends on that value.
#[test]
fn nothing_may_be_missing() {
    fn without(node: &Value, n: &mut usize, found: &mut String) -> Value {
        match node {
            Value::Dictionary(values) => {
                let mut left = std::collections::BTreeMap::new();
                for (key, value) in values {
                    let is_it = *n == 0;
                    *n = n.wrapping_sub(1);
                    if is_it {
                        *found = key.clone();
                    } else {
                        left.insert(key.clone(), without(value, n, found));
                    }
                }
                Value::Dictionary(left)
            }
            Value::List(values) => Value::List(
                values
                    .iter()
                    .map(|value| without(value, n, found))
                    .collect(),
            ),
            _ => node.clone(),
        }
    }
    const HARMLESS: [&str; 9] = [
        "Vendor Name",
        "Product Name",
        "Serial Number",
        "Device Characteristics",
        "IORegistryEntryName",
        // Of the partitions, and for those nobody asks
        "IORegistryEntryID",
        "Size",
        "BSD Major",
        "BSD Minor",
    ];
    let mut offered = 0;
    for at in 0.. {
        let (mut n, mut key) = (at, String::new());
        let other = without(&old_disk(), &mut n, &mut key);
        if key.is_empty() {
            assert!(at > 40, "{at}");
            break;
        }
        // `ioreg` was only asked for drives.
        let is_drives = other.get("IOObjectClass").is_none();
        let Ok(disks) = with(other, &[], &[]) else {
            continue;
        };
        let Some(disk) = disks.offered.first() else {
            continue;
        };
        offered += 1;
        let is_known = HARMLESS.contains(&key.as_str())
            // Only that of the disk counts.
            || key == "Preferred Block Size"
            || is_drives
            // An empty end of the list, or no partitions
            || key == "IORegistryEntryChildren";
        assert!(is_known, "{key}");
        assert_eq!((disk.size, disk.plugged_in), (40 << 30, 1000), "{key}");
        assert_eq!(disk.device, (1, 9), "{key}");
    }
    assert!(offered > 0);
}

/// What macOS says of a MacBook with its own disk and four images. Whatever differs from
/// Mac to Mac is made up.
#[test]
fn a_macbook_offers_nothing() {
    let tree = parse(include_str!("macbook.plist")).unwrap();
    let mut mounts = root();
    mounts[0].source = "/dev/disk1s1s1".into();
    mounts.extend([
        mount("/dev/disk1s4", "/System/Volumes/VM"),
        mount("/dev/disk3s1", "/Library/Made-up"),
        mount("/dev/disk8", "/Volumes/Made-up DVD"),
    ]);
    let disks = sort(&tree, &mounts, &["/dev/disk1s5".into()], None).unwrap();
    assert_eq!(disks.offered, []);
    let refused: Vec<_> = disks.refused.iter().map(|one| one.name.as_str()).collect();
    assert_eq!(refused, ["disk0", "disk2", "disk4", "disk6", "disk8"]);
    assert_eq!(disks.refused[0].model, "APPLE SSD MADE-UP");
    assert!(
        disks.refused[1..]
            .iter()
            .all(|one| one.why.contains("image"))
    );
}

/// Asks this computer, whatever is connected to it. No disk is opened.
#[cfg(target_os = "macos")]
#[test]
fn this_computer_keeps_its_own_disks() {
    let here = std::env::current_exe().unwrap();
    let disks = system::list(&[here, "/no/such/place".into()], None).unwrap();
    let own = disks
        .refused
        .iter()
        .any(|one| one.why.contains("started from it"));
    assert!(own, "{disks:?}");
}
