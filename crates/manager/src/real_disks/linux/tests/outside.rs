//! Disks that this computer uses without a mount or a holder that says so. All of them
//! are made up.

use super::*;

fn stick() -> Made {
    let made = Made::new();
    made.usb('b');
    assert_eq!(made.offers(), ["sdb"]);
    made
}

/// `losetup /dev/loop0 /dev/sdb1`: the kernel names no holder, only the file behind it.
fn behind_a_loop() -> Made {
    let made = stick();
    made.disk("virtual", "loop0", 7, 0);
    let file = "sys/devices/virtual/block/loop0/loop/backing_file";
    made.write(file, "/dev/sdb1\n");
    made
}

#[test]
fn a_disk_behind_a_mounted_loop_is_in_use() {
    let made = behind_a_loop();
    made.mounts(&[("7:0", "/home", "/dev/loop0")]);
    assert!(made.offers().is_empty(), "it is offered as free");
}

#[test]
fn a_disk_behind_a_loop_can_be_memory() {
    let made = behind_a_loop();
    let swaps = "Filename Type Size Used Priority\n/dev/loop0 partition 8 0 -2\n";
    made.write("proc/swaps", swaps);
    assert!(made.offers().is_empty(), "it is offered as free");
}

/// A service or a container has mounted it, or somebody took it out of the list with
/// `umount --lazy`. The kernel still has a folder for each file system that it uses.
#[test]
fn a_disk_that_is_mounted_for_others_is_in_use() {
    for kind in ["ext4", "xfs", "f2fs"] {
        let made = stick();
        made.write(&format!("sys/fs/{kind}/sdb1/x"), "");
        assert!(made.offers().is_empty(), "{kind}: it is offered as free");
    }
}

/// The same for a btrfs on one disk, here with a source that is not there any more
#[test]
fn a_btrfs_with_an_unknown_source_is_in_use() {
    let made = Made::new();
    let disk = made.usb('b');
    let part = format!("sys/devices/{disk}/sdb1");
    made.link_in("sys/fs/btrfs/1234/devices", "sdb1", &part);
    made.mounts(&[("0:50", "/home", "/dev/vblub-gone")]);
    let is_offered = made.list().is_ok_and(|disks| !disks.offered.is_empty());
    assert!(!is_offered, "it is offered as free");
}

/// A part of the RAID, volume group or pool of this computer that nothing uses at this
/// moment. No holder says so, but udev has looked at it, and everybody may read that.
#[test]
fn a_part_of_something_larger_is_not_offered() {
    for kind in ["LVM2_member", "linux_raid_member", "zfs_member"] {
        let made = stick();
        made.write("run/udev/data/b8:17", format!("E:ID_FS_TYPE={kind}\n"));
        assert!(made.offers().is_empty(), "{kind}: it is offered as free");
    }
}

/// What must stay right: the disks inside, however they are named or connected
#[test]
fn a_disk_inside_is_not_offered_under_any_name() {
    let made = Made::new();
    for (n, (bus, device)) in [
        ("pci", "pci0000:00/0000:03:00.0/ata1/host1/1:0:0:0"),
        ("platform", "platform/host9/session1/9:0:0:1"),
        ("virtio", "pci0000:00/0000:04:00.0/virtio1"),
        ("nvme", "pci0000:00/0000:05:00.0/nvme/nvme1"),
        ("vmbus", "acpi/vmbus/host4/4:0:0:0"),
    ]
    .into_iter()
    .enumerate()
    {
        made.write(&format!("sys/bus/{bus}/x"), "");
        made.write(&format!("sys/devices/{device}/type"), "0\n");
        made.link(&format!("{device}/subsystem"), &format!("sys/bus/{bus}"));
        let name = format!("sdx{n}");
        made.disk(device, &name, 65, n as u32 * 16);
        // With this it says that it can be pulled out, as many adapters do.
        made.write(
            &format!("sys/devices/{device}/block/{name}/removable"),
            "1\n",
        );
        assert!(made.why(&name).contains("inside of this computer"), "{bus}");
    }
    assert!(made.offers().is_empty());
}
