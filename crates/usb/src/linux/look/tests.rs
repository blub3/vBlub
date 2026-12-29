use super::{super::tests::Made, *};

fn wanted(made: &Made) -> Wanted {
    let folder = made.0.join("sys/dev/char/189:6").canonicalize().unwrap();
    Wanted {
        bus: 1,
        device: 7,
        vendor: 0x1209,
        product: 9,
        plugged_in: fs::metadata(folder).unwrap().ino(),
    }
}

#[test]
fn only_five_numbers_are_understood() {
    let made = Made::new();
    made.stick();
    let wanted = wanted(&made);
    assert_eq!(wanted.number(), (189, 6));
    assert_eq!(Wanted::read(&wanted.arguments()), Some(wanted));
    let listed = list_in(&made.0, &Ok(vec![]), Kinds::Every).unwrap();
    assert_eq!(Wanted::new(&listed.offered[0]), Some(wanted));
    for bad in [
        "",
        "1",
        "1 2 3 4",
        "1 2 3 4 5 6",
        "0 2 3 4 5",
        "1 0 3 4 5",
        "1 128 3 4 5",
        "1000 2 3 4 5",
        "1 2 65536 4 5",
        "1 2 3 4 x",
        "+1 2 3 4 5",
        "1 2 3 4 -5",
        "1 2 3  5",
        "1 2 3 4 18446744073709551616",
        "1 2 3 4 5\n",
    ] {
        let words: Vec<_> = bad.split(' ').map(String::from).collect();
        assert_eq!(Wanted::read(&words), None, "{bad:?}");
    }
}

#[test]
fn root_finds_what_there_is_to_take() {
    let made = Made::new();
    made.stick();
    let other = made.interface("sys/devices/usb1/1-1", [0xff, 0, 0]);
    let wanted = wanted(&made);
    let target = look(&made.0, wanted, Kinds::Every).unwrap();
    let interface = |number, driver: Option<&str>| Interface {
        number,
        driver: driver.map(Into::into),
    };
    let volume = |name: &str, minor| Volume {
        name: name.into(),
        number: (8, minor),
    };
    let interfaces = vec![interface(0, Some("usb-storage")), interface(1, None)];
    let disks = vec![vec![volume("sdb", 16), volume("sdb1", 17)]];
    assert_eq!(target, Target { interfaces, disks });
    // It needs none of the texts of the device.
    for file in ["manufacturer", "product"] {
        fs::remove_file(made.0.join("sys/devices/usb1/1-1").join(file)).unwrap();
    }
    assert_eq!(look(&made.0, wanted, Kinds::Every), Ok(target));
    made.write(&format!("{other}/bInterfaceNumber"), "100\n");
    assert!(
        look(&made.0, wanted, Kinds::Every)
            .unwrap_err()
            .contains("strange")
    );
}

/// What people have, with the rule of the real helper
#[test]
fn root_lets_ordinary_sticks_and_disks_pass() {
    const PART: &str = "sys/devices/usb1/1-1/1-1:1.0";
    type Change = fn(&Made, &str);
    let changes: [(Change, &[&str]); 5] = [
        (|_, _| (), &["sdb", "sdb1"]),
        (
            |made, disk| {
                made.write(&format!("{disk}/sdb2/dev"), "8:18\n");
                made.write(&format!("{disk}/sdb2/partition"), "2\n");
                fs::create_dir(made.0.join(disk).join("sdb2/holders")).unwrap();
            },
            &["sdb", "sdb1", "sdb2"],
        ),
        // Without a table of partitions
        (
            |made, disk| fs::remove_dir_all(made.0.join(disk).join("sdb1")).unwrap(),
            &["sdb"],
        ),
        // Without a medium
        (|made, disk| made.eject(disk), &["sdb"]),
        (|made, _| made.driver(PART, "uas"), &["sdb", "sdb1"]),
    ];
    for (at, (change, expected)) in changes.into_iter().enumerate() {
        let made = Made::new();
        let disk = made.stick();
        change(&made, &disk);
        let target = look(&made.0, wanted(&made), Kinds::Disks).unwrap();
        assert_eq!(target.interfaces.len(), 1, "{at}");
        let names: Vec<_> = target
            .disks
            .concat()
            .into_iter()
            .map(|one| one.name)
            .collect();
        assert_eq!(names, expected, "{at}");
        assert_eq!(
            list_in(&made.0, &Ok(vec![]), Kinds::Disks)
                .unwrap()
                .offered
                .len(),
            1
        );
    }
}

/// Between two looks of root. Each has to notice it, or the one before the taking would not
/// help.
#[test]
fn root_notices_a_stick_that_becomes_something_else() {
    const DEVICE: &str = "sys/devices/usb1/1-1";
    type Change = fn(&Made, &str);
    let changes: [Change; 6] = [
        |made, _| drop(made.interface(DEVICE, [3, 1, 1])),
        |made, _| made.write(&format!("{DEVICE}/1-1:1.0/bInterfaceClass"), "03\n"),
        |made, _| made.driver(&format!("{DEVICE}/1-1:1.0"), "usbhid"),
        |made, disk| {
            let other = disk.replace("sdb", "sdc").replace("0:0/block", "0:1/block");
            made.write(&format!("{other}/dev"), "8:32\n");
            fs::create_dir(made.0.join(other).join("holders")).unwrap();
        },
        |made, disk| made.eject(disk),
        // Another one with the same place, maker and kind: its folder is a new one.
        |made, _| {
            let (old, new) = (made.0.join(DEVICE), made.0.join("sys/devices/usb1/new"));
            fs::create_dir(&new).unwrap();
            for entry in fs::read_dir(&old).unwrap() {
                let entry = entry.unwrap();
                fs::rename(entry.path(), new.join(entry.file_name())).unwrap();
            }
            fs::rename(&old, made.0.join("old")).unwrap();
            fs::rename(new, old).unwrap();
        },
    ];
    for (at, change) in changes.into_iter().enumerate() {
        let made = Made::new();
        let disk = made.stick();
        let wanted = wanted(&made);
        let first = look(&made.0, wanted, Kinds::Disks);
        assert!(first.is_ok());
        change(&made, &disk);
        let second = look(&made.0, wanted, Kinds::Disks);
        assert_ne!(first, second, "{at}");
    }
}
