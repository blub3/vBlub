//! What macOS tells about its disks. Everything here only asks the system: no
//! disk is opened.
//!
//! `ioreg` shows each drive with everything that hangs below it: the disk, its
//! partitions, and the volumes that macOS made out of them, which have numbers
//! of their own.

use super::{RealDisk, RealDisks, Refused, plist::Value};
use std::collections::HashMap;

/// How a disk can be connected so that it is certainly no part of this computer
const BUSES: [&str; 3] = ["USB", "FireWire", "Secure Digital"];

/// What may hang below a drive. Whatever else comes, such as a RAID, an
/// encrypted volume or something that Apple invents next year, makes parts of
/// it into something that nobody here understands.
const KNOWN: [&str; 6] = [
    "IOBlockStorageDriver",
    "IOMedia",
    "IOMediaBSDClient",
    "IOApplePartitionScheme",
    "IOGUIDPartitionScheme",
    "IOFDiskPartitionScheme",
];

/// Kinds of partitions that are parts of something larger or belong to today's
/// Macs, by their names in Apple's old partition map and by their numbers in the
/// new one: RAID, CoreStorage, APFS
const NEVER: [&str; 11] = [
    "Apple_RAID",
    "Apple_CoreStorage",
    "Apple_APFS",
    "Apple_KernelCoreDump",
    "52414944-0000-11AA-AA11-00306543ECAC",
    "52414944-5F4F-11AA-AA11-00306543ECAC",
    "53746F72-6167-11AA-AA11-00306543ECAC",
    "7C3457EF-0000-11AA-AA11-00306543ECAC",
    "EF57347C-0000-11AA-AA11-00306543ECAC",
    "41504653-0000-11AA-AA11-00306543ECAC",
    "69646961-6700-11AA-AA11-00306543ECAC",
];

/// A file system that is in use, and where
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Mount {
    pub source: String,
    pub place: String,
}

/// The number of a whole disk, and what follows it: `disk4s1` is 4 and `s1`.
fn number_of(name: &str) -> Option<(u32, &str)> {
    let rest = name.strip_prefix("disk")?;
    let digits = rest.len() - rest.trim_start_matches(|c: char| c.is_ascii_digit()).len();
    Some((rest[..digits].parse().ok()?, &rest[digits..]))
}

/// The disk or volume that a file system comes from. Networks have none.
fn disk_of(source: &str) -> Option<&str> {
    let name = source.strip_prefix("/dev/")?;
    number_of(name).map(|_| name)
}

fn children(node: &Value) -> &[Value] {
    match node.get("IORegistryEntryChildren") {
        Some(Value::List(children)) => children,
        _ => &[],
    }
}

/// Calls `see` with everything below a drive, but not with the drive.
fn visit<'a>(node: &'a Value, see: &mut dyn FnMut(&'a Value)) {
    for child in children(node) {
        see(child);
        visit(child, see);
    }
}

/// Sorts the drives of `ioreg -a -r -l -c IOBlockStorageDevice`. `own` are the
/// sources of file systems with something that vBlub or the person needs, and
/// `opened` is the name of the disk that this program itself has open.
///
/// An error means that the whole list is not to be trusted.
pub fn sort(
    tree: &Value,
    mounts: &[Mount],
    own: &[String],
    opened: Option<&str>,
) -> Result<RealDisks, String> {
    let Value::List(drives) = tree else {
        return Err("the list of disks has another form than usual".into());
    };
    let mut drive_of = HashMap::new();
    for (n, drive) in drives.iter().enumerate() {
        let mut is_unique = true;
        visit(drive, &mut |node| {
            if let Some(name) = node.text("BSD Name") {
                is_unique &= drive_of.insert(name, n).is_none();
            }
        });
        if !is_unique {
            return Err("two disks have the same name".into());
        }
    }
    let find = |source: &str| match disk_of(source) {
        None => Ok(None),
        Some(name) => match drive_of.get(name) {
            Some(drive) => Ok(Some(*drive)),
            None => Err(format!("{name} is in use, but not in the list of disks")),
        },
    };
    // Whoever does not find this one has not understood the list.
    let root = mounts.iter().filter(|mount| mount.place == "/");
    let sources: Vec<_> = root.map(|mount| mount.source.as_str()).collect();
    let found = match sources[..] {
        [source] => find(source)?,
        _ => None,
    };
    let Some(started_from) = found else {
        return Err("nobody knows which disk this computer started from".into());
    };
    let mut is_own = vec![false; drives.len()];
    for source in own {
        match find(source)? {
            Some(drive) => is_own[drive] = true,
            None if source.starts_with("/dev/") => {
                return Err(format!("nobody knows which disk {source} is"));
            }
            None => {}
        }
    }
    let mut mounted = vec![vec![]; drives.len()];
    for mount in mounts {
        if let Some(drive) = find(&mount.source)? {
            mounted[drive].push(mount);
        }
    }

    let mut disks = RealDisks::default();
    for (n, drive) in drives.iter().enumerate() {
        let judgement = if n == started_from {
            Err("this computer started from it".into())
        } else if is_own[n] {
            Err("files of vBlub, of its machines or of your own folder are on it".into())
        } else {
            judge(drive, &mounted[n], opened)
        };
        match judgement {
            Ok(disk) => disks.offered.push(disk),
            Err(why) => disks.refused.push(Refused {
                name: first_name(drive),
                model: model(drive),
                why,
            }),
        }
    }
    Ok(disks)
}

/// Anybody can give names to disks, also some that would confuse a terminal.
pub fn harmless(name: &str) -> String {
    let name = name.trim().chars();
    name.map(|c| if c.is_control() { '?' } else { c }).collect()
}

fn model(drive: &Value) -> String {
    let about = drive.get("Device Characteristics");
    let part = |key| about.and_then(|about| about.text(key)).unwrap_or("").trim();
    let name = [part("Vendor Name"), part("Product Name")].join(" ");
    harmless(&name)
}

fn first_name(drive: &Value) -> String {
    let mut first = None;
    visit(drive, &mut |node| {
        first = first.or(node.text("BSD Name"));
    });
    harmless(first.unwrap_or(""))
}

/// Whether a drive holds a disk that a machine may get. Each thing has to be as
/// expected: what is missing or unknown is a no.
fn judge(drive: &Value, mounts: &[&Mount], opened: Option<&str>) -> Result<RealDisk, String> {
    let connection = drive.get("Protocol Characteristics");
    let connection = |key| connection.and_then(|connection| connection.text(key));
    match connection("Physical Interconnect Location") {
        Some("External") => {}
        Some("Internal") => return Err("it is inside of this computer".into()),
        Some("File") => return Err("it is an image, not a real disk".into()),
        _ => return Err("macOS does not say whether it is inside of this computer".into()),
    }
    let bus = connection("Physical Interconnect").unwrap_or("nothing known");
    let Some(bus) = BUSES.into_iter().find(|known| *known == bus) else {
        return Err(format!(
            "it is connected by {bus}, not by {}",
            BUSES.join(", ")
        ));
    };
    if drive.text("device-type") != Some("Generic") {
        return Err("it is no hard disk, stick or card".into());
    }

    let mut unknown = None;
    let mut media = vec![];
    visit(drive, &mut |node| match node.text("IOObjectClass") {
        Some("IOMedia") => media.push(node),
        Some(class) if KNOWN.contains(&class) => {}
        class => unknown = unknown.or(Some(class.unwrap_or("something without a name"))),
    });
    if let Some(class) = unknown {
        return Err(match class {
            _ if class.contains("APFS") => "it has the format of today's Macs (APFS)".into(),
            _ => format!("macOS uses it for something unknown here ({class})"),
        });
    }
    let Some((disk, partitions)) = media.split_first() else {
        return Err("no disk or card is in it".into());
    };
    let strange = |what: &str| format!("macOS tells something strange about it ({what})");
    let name = disk.text("BSD Name").unwrap_or("");
    let Some((number, "")) = number_of(name) else {
        return Err(strange("name"));
    };
    if disk.truth("Whole") != Some(true) {
        return Err(strange("a part without its disk"));
    }
    for part in partitions {
        let of_disk = part.text("BSD Name").and_then(number_of);
        let fits = of_disk.is_some_and(|(whole, rest)| whole == number && rest.starts_with('s'));
        if part.truth("Whole") != Some(false) || !fits {
            return Err(strange("a second disk in it"));
        }
    }
    for one in &media {
        let (Some(kind), Some(hint)) = (one.text("Content"), one.text("Content Hint")) else {
            return Err(strange("kind"));
        };
        let is_never = |kind: &str| {
            let kind = kind.to_ascii_lowercase();
            NEVER
                .iter()
                .any(|never| kind.starts_with(&never.to_ascii_lowercase()))
        };
        if is_never(kind) || is_never(hint) {
            return Err("a part of it belongs to a larger disk or to a Mac of today".into());
        }
        let name = one.text("BSD Name");
        let is_mounted = mounts.iter().any(|mount| disk_of(&mount.source) == name);
        let is_open = one.truth("Open").ok_or_else(|| strange("use"))?;
        let is_whole = one.truth("Leaf").ok_or_else(|| strange("parts"))?;
        let is_part = |node: &Value| node.text("IOObjectClass") != Some("IOMediaBSDClient");
        if is_whole == children(one).iter().any(is_part) {
            return Err(strange("parts"));
        }
        // A disk with partitions is always open, by their list.
        if is_open && is_whole && !is_mounted && name != opened {
            return Err("another program uses it".into());
        }
    }
    // Everything that a person connects appears there.
    for mount in mounts {
        let volume = mount.place.strip_prefix("/Volumes/");
        if !volume.is_some_and(|name| !name.is_empty() && !name.contains('/')) {
            return Err(format!("this computer needs it as {}", mount.place));
        }
    }
    let sector = disk.number("Preferred Block Size");
    if sector != Some(super::SECTOR) {
        return Err("its sectors do not have 512 bytes, as those of old Macs do".into());
    }
    let size = disk.number("Size").unwrap_or(0);
    if size == 0 || !size.is_multiple_of(super::SECTOR) {
        return Err(strange("size"));
    }
    let id = disk
        .number("IORegistryEntryID")
        .ok_or_else(|| strange("number"))?;
    let number = |key| u32::try_from(disk.number(key)?).ok();
    let device = number("BSD Major").zip(number("BSD Minor"));
    let device = device.ok_or_else(|| strange("device"))?;
    let about = drive.get("Device Characteristics");
    let serial = about.and_then(|about| about.text("Serial Number"));
    let serial = serial.map(harmless).filter(|serial| !serial.is_empty());
    let label = |node: &&Value| {
        node.text("IORegistryEntryName")
            .map_or(String::new(), harmless)
    };
    Ok(RealDisk {
        name: name.to_string(),
        plugged_in: id,
        device,
        model: model(drive),
        serial,
        size,
        bus,
        partitions: partitions.iter().map(label).collect(),
        mounted: mounts.iter().map(|mount| harmless(&mount.place)).collect(),
    })
}

#[cfg(target_os = "macos")]
pub mod system {
    use super::{Mount, disk_of, harmless, sort};
    use crate::real_disks::{RealDisks, plist};
    use std::{
        ffi::c_char,
        io,
        path::{Path, PathBuf},
        process::Command,
    };

    /// Where a whole disk and its partitions are mounted
    pub fn places(name: &str) -> Result<Vec<String>, String> {
        let mounts = mounts()?;
        let mounts = mounts.iter().filter(|mount| {
            let part = disk_of(&mount.source).and_then(|part| part.strip_prefix(name));
            part.is_some_and(|rest| rest.is_empty() || rest.starts_with('s'))
        });
        Ok(mounts.map(|mount| harmless(&mount.place)).collect())
    }

    /// Unmounts all volumes of a disk. macOS refuses that while a program uses one.
    pub fn unmount(name: &str) -> Result<(), String> {
        let mut command = Command::new("/usr/sbin/diskutil");
        let output = command.args(["unmountDisk", name]).output();
        let output = output.map_err(|error| format!("cannot run diskutil: {error}"))?;
        if output.status.success() {
            return Ok(());
        }
        let texts = [output.stdout, output.stderr].concat();
        let text = String::from_utf8_lossy(&texts);
        Err(harmless(
            &text.split_whitespace().collect::<Vec<_>>().join(" "),
        ))
    }

    pub fn list(own: &[PathBuf], opened: Option<&str>) -> Result<RealDisks, String> {
        list_with(own, opened, |_| ())
    }

    /// `change` is for tests, where images take the place of real disks.
    pub(crate) fn list_with(
        own: &[PathBuf],
        opened: Option<&str>,
        change: impl Fn(&mut plist::Value),
    ) -> Result<RealDisks, String> {
        // Disks come and go meanwhile. Both lists have to be of the same time.
        for _ in 0..5 {
            let before = mounts()?;
            let own: Result<Vec<_>, _> = own.iter().map(|place| source_of(place)).collect();
            let own = own?;
            let mut tree = tree()?;
            change(&mut tree);
            if mounts()? == before {
                return sort(&tree, &before, &own, opened);
            }
        }
        Err("the disks of this computer change all the time".into())
    }

    fn tree() -> Result<plist::Value, String> {
        // With its path, so that no other program can take its place
        let mut command = Command::new("/usr/sbin/ioreg");
        let output = command.args(["-a", "-r", "-l", "-c", "IOBlockStorageDevice"]);
        let output = output.output();
        let output = output.map_err(|error| format!("cannot ask for the disks: {error}"))?;
        // Names are in it that anybody can give to a disk.
        let text = String::from_utf8_lossy(&output.stdout);
        plist::parse(&text)
            .filter(|_| output.status.success())
            .ok_or_else(|| "the list of disks cannot be read".into())
    }

    fn text(characters: &[c_char]) -> String {
        let bytes = characters.iter().map(|character| *character as u8);
        let bytes: Vec<_> = bytes.take_while(|byte| *byte != 0).collect();
        String::from_utf8_lossy(&bytes).into_owned()
    }

    /// The source of the file system that a place is on, or would be
    fn source_of(place: &Path) -> Result<String, String> {
        for place in place.ancestors() {
            match rustix::fs::statfs(place) {
                Ok(system) => return Ok(text(&system.f_mntfromname)),
                Err(rustix::io::Errno::NOENT | rustix::io::Errno::NOTDIR) => {}
                Err(error) => {
                    return Err(format!(
                        "nobody knows on which disk {} is: {error}",
                        place.display()
                    ));
                }
            }
        }
        Err(format!("{} is nowhere", place.display()))
    }

    #[allow(unsafe_code, reason = "only the system's interface of C knows it")]
    fn mounts() -> Result<Vec<Mount>, String> {
        let mut systems: Vec<libc::statfs> = Vec::new();
        loop {
            let room = systems.capacity() + 64;
            systems.reserve_exact(room);
            let bytes = systems.capacity() * size_of::<libc::statfs>();
            // SAFETY: The function writes at most so many bytes to the reserved
            // space, and returns how many entries it has filled.
            let count = unsafe {
                libc::getfsstat(systems.as_mut_ptr(), bytes as libc::c_int, libc::MNT_NOWAIT)
            };
            let Ok(count) = usize::try_from(count) else {
                let error = io::Error::last_os_error();
                return Err(format!("cannot ask for the volumes: {error}"));
            };
            // If it is full, some may be missing.
            if count < systems.capacity() {
                // SAFETY: So many are filled, see above.
                unsafe { systems.set_len(count) };
                let mount = |system: &libc::statfs| Mount {
                    source: text(&system.f_mntfromname),
                    place: text(&system.f_mntonname),
                };
                return Ok(systems.iter().map(mount).collect());
            }
        }
    }
}

#[cfg(test)]
mod tests;
