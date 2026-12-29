//! The USB devices of Linux, from the files in which the kernel describes them.
//! They are texts that the kernel has already; reading them opens no device.

pub mod look;

use crate::{
    BRAILLE, HID, Interface, KEYS, MORE_KEYS, STORAGE, Seen, TELEPHONE, UsbDevice, UsbDevices,
    UsbSerial, check, description::Description, proof, sort,
};
use std::{
    ffi::OsString,
    fs, io,
    os::unix::{ffi::OsStringExt, fs::MetadataExt},
    path::{Component, Path, PathBuf},
};
use vblub_control::usb::Speed;

/// Where people's disks are mounted. Everywhere else, this computer needs them.
const FOR_PEOPLE: [&str; 3] = ["/media", "/run/media", "/mnt"];

/// Folders below an interface that the kernel makes for network cards and radios
const NETWORKS: [&str; 5] = ["net", "ieee80211", "bluetooth", "wwan", "infiniband"];

/// Folders below an interface that the kernel makes for screens
const SCREENS: [&str; 2] = ["drm", "graphics"];

/// The driver that Linux names while a program has a part of a device
const OF_A_PROGRAM: &str = "usbfs";

/// Which devices a machine may get, of all that nobody here needs
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kinds {
    /// Sticks and disks. Nothing else was tried with a real device yet.
    Disks,
    /// The rules for other kinds are there and tested, but only tests can choose this.
    #[cfg(test)]
    Every,
}

const ONLY_DISKS: &str = "so far, vBlub only gives sticks and disks to a machine";

/// Drivers of Linux that are for nothing but readers for cards
const READERS: [&str; 8] = [
    "ums-alauda",
    "ums-datafab",
    "ums-eneub6250",
    "ums-jumpshot",
    "ums-realtek",
    "ums-sddr09",
    "ums-sddr55",
    "ums-usbat",
];

impl Kinds {
    /// What a device is, without what it calls itself. Every part for files has a disk here
    /// already, maybe without a medium.
    fn check(self, seen: &Seen, parts: &[Part]) -> Result<(), String> {
        if self != Self::Disks {
            return Ok(());
        }
        if seen.interfaces.iter().any(|one| one.class != STORAGE) {
            return Err(ONLY_DISKS.into());
        }
        let is_reader = |part: &Part| {
            let driver = part.driver.as_deref();
            driver.is_some_and(|driver| READERS.contains(&driver))
        };
        if parts.iter().any(is_reader) {
            return Err(format!("{ONLY_DISKS}, and this is a reader for cards"));
        }
        let mut disks = parts.iter().flat_map(|part| &part.disks);
        if disks.clone().count() > 1 {
            return Err(format!(
                "{ONLY_DISKS}, and this has several, as readers for cards do"
            ));
        }
        // The number of the SCSI standard for a disk. A drive for CDs has another one.
        let is_disk = |disk: &PathBuf| text(unit(disk), "type").is_ok_and(|kind| kind == "0");
        match disks.all(is_disk) {
            true => Ok(()),
            false => Err(ONLY_DISKS.into()),
        }
    }

    /// The same with its name, and what its disks call themselves
    fn check_name(self, name: &str, parts: &[Part]) -> Result<(), String> {
        let disks = parts.iter().flat_map(|part| &part.disks);
        let mut names = disks.map(|disk| text(unit(disk), "model").unwrap_or_default());
        let is_reader = |name: &str| {
            let name = name.to_lowercase();
            ["reader", "sd/mmc"].iter().any(|word| name.contains(word))
        };
        if self == Self::Disks && (is_reader(name) || names.any(|name| is_reader(&name))) {
            return Err(format!(
                "{ONLY_DISKS}, and this says that it is a reader for cards"
            ));
        }
        Ok(())
    }
}

/// The folder of what has this disk, which knows more about it
fn unit(disk: &Path) -> &Path {
    disk.parent().and_then(Path::parent).unwrap_or(disk)
}

/// Whoever is there says which `places` this computer needs for vBlub.
pub fn list(places: &Result<Vec<PathBuf>, String>) -> Result<UsbDevices, String> {
    list_in(Path::new("/"), places, Kinds::Disks)
}

/// What the device can do in the configuration that it has now. Its file does not have to
/// be open for that.
pub fn description(device: &UsbDevice) -> Result<Description, String> {
    description_in(Path::new("/"), device)
}

/// The folder of just this device
fn folder_of(root: &Path, device: &UsbDevice) -> Result<PathBuf, String> {
    let wanted = look::Wanted::new(device).ok_or_else(|| strange("place"))?;
    let folder = look::folder(root, wanted)?;
    let is_same = fs::metadata(&folder).is_ok_and(|data| data.ino() == device.plugged_in);
    is_same
        .then_some(folder)
        .ok_or("another device is there now".into())
}

pub fn speed(device: &UsbDevice) -> Result<Speed, String> {
    speed_in(Path::new("/"), device)
}

fn speed_in(root: &Path, device: &UsbDevice) -> Result<Speed, String> {
    // In Mbit/s
    match text(&folder_of(root, device)?, "speed")?.as_str() {
        "1.5" => Ok(Speed::Low),
        "12" => Ok(Speed::Full),
        "480" => Ok(Speed::High),
        "5000" | "10000" | "20000" => Ok(Speed::Super),
        _ => Err(strange("speed")),
    }
}

fn description_in(root: &Path, device: &UsbDevice) -> Result<Description, String> {
    let folder = folder_of(root, device)?;
    let bytes = fs::read(folder.join("descriptors")).map_err(|_| strange("descriptors"))?;
    let number = text(&folder, "bConfigurationValue")?.parse();
    let number = number.map_err(|_| strange("bConfigurationValue"))?;
    let description = Description::read(&bytes, number);
    description.ok_or_else(|| strange("descriptors"))
}

/// Names of devices and disks can be anything.
pub fn harmless(name: &str) -> String {
    let name = name.trim().chars();
    name.map(|c| if c.is_control() { '?' } else { c }).collect()
}

fn strange(what: &str) -> String {
    format!("Linux tells something strange about it ({what})")
}

/// `root` has the folders `sys` and `proc`.
fn list_in(
    root: &Path,
    places: &Result<Vec<PathBuf>, String>,
    kinds: Kinds,
) -> Result<UsbDevices, String> {
    let cannot = |error| format!("cannot ask for USB devices: {error}");
    let entries = match fs::read_dir(root.join("sys/bus/usb/devices")) {
        // A computer without USB
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(UsbDevices::default()),
        entries => entries.map_err(cannot)?,
    };
    let mut names = vec![];
    for entry in entries {
        let entry = entry.map_err(cannot)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        // Interfaces have a colon, and the computer's own controllers this name.
        if !name.contains(':') && !name.starts_with("usb") {
            names.push((name, entry.path()));
        }
    }
    names.sort();
    let devices = names.into_iter().filter_map(|(_, path)| {
        // It is a link. A device that was pulled out just now is no news.
        let folder = path.canonicalize().ok()?;
        let name = ["manufacturer", "product"].map(|part| text(&folder, part).unwrap_or_default());
        let name = harmless(&name.join(" "));
        let device = judge(root, &folder, &name, places, kinds);
        Some((name, location(&folder).ok(), device))
    });
    Ok(sort(devices.collect()))
}

/// What a file says. Names in it can be anything.
fn text(folder: &Path, name: &str) -> Result<String, String> {
    let bytes = fs::read(folder.join(name)).map_err(|_| strange(name))?;
    Ok(String::from_utf8_lossy(&bytes).trim().to_string())
}

fn number(folder: &Path, name: &str, base: u32) -> Result<u32, String> {
    u32::from_str_radix(&text(folder, name)?, base).map_err(|_| strange(name))
}

/// Folders inside of one, without following links, which lead all over the place
fn folders(folder: &Path) -> Result<Vec<PathBuf>, String> {
    let read = || -> io::Result<Vec<PathBuf>> {
        let mut found = vec![];
        for entry in fs::read_dir(folder)? {
            let entry = entry?;
            if entry.file_type()?.is_dir() {
                found.push(entry.path());
            }
        }
        found.sort();
        Ok(found)
    };
    read().map_err(|_| "it was pulled out just now, or Linux does not tell enough".into())
}

fn last(path: &Path) -> &str {
    path.file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("")
}

fn location(folder: &Path) -> Result<u32, String> {
    Ok(number(folder, "busnum", 10)? << 8 | number(folder, "devnum", 10)?)
}

/// What is known of a device without the texts that it says about itself
struct Found {
    seen: Seen,
    parts: Vec<Part>,
}

/// An interface as the kernel has it
struct Part {
    number: u8,
    driver: Option<String>,
    /// Folders of disks in it, which may have no medium
    disks: Vec<PathBuf>,
}

fn judge(
    root: &Path,
    folder: &Path,
    name: &str,
    places: &Result<Vec<PathBuf>, String>,
    kinds: Kinds,
) -> Result<UsbDevice, String> {
    let Found { seen, parts } = find(folder, kinds)?;
    kinds.check_name(name, &parts)?;
    let mut device = seen.device;
    device.name = name.to_string();
    // Its controller, and the way through the hubs
    device.socket = Some(last(folder).to_string());
    // Many devices have none.
    let serial = text(folder, "serial").ok();
    device.serial = serial.and_then(|text| UsbSerial::new(&text));
    let mut disks = parts.iter().flat_map(|part| &part.disks).peekable();
    let has_disk = disks.peek().is_some();
    let mut has_medium = false;
    for disk in disks {
        let mounted = check_disk(root, disk, places).map_err(needs_disk)?;
        device.mounted.extend(mounted);
        has_medium |= text(disk, "size").ok().as_deref() != Some("0");
    }
    device.is_empty = has_disk && !has_medium;
    Ok(device)
}

fn needs_disk(why: String) -> String {
    format!("no machine gets the disk in it: {why}")
}

/// An error if no machine may get it, whatever is on its disks. Root uses this, too, so
/// it reads neither name nor serial number.
fn find(folder: &Path, kinds: Kinds) -> Result<Found, String> {
    let short = |key: &str| u16::try_from(number(folder, key, 16)?).map_err(|_| strange(key));
    let mut seen = Seen {
        device: UsbDevice {
            // The kernel counts everything in these folders and uses no number
            // twice.
            plugged_in: fs::metadata(folder).map_err(|_| strange("folder"))?.ino(),
            name: String::new(),
            vendor: short("idVendor")?,
            product: short("idProduct")?,
            serial: None,
            location: location(folder)?,
            socket: None,
            mounted: vec![],
            keeps_files: false,
            is_empty: false,
            proof: None,
            machine: None,
        },
        class: number(folder, "bDeviceClass", 16)?.into(),
        is_built_in: false,
        interfaces: vec![],
        is_network: false,
    };
    let mut parts = vec![];
    for path in folders(folder)? {
        if last(&path).contains(':') {
            let mut below = vec![];
            visit(&path, &mut below)?;
            let names = below.iter().map(|path| last(path));
            seen.is_network |= names.clone().any(|name| NETWORKS.contains(&name));
            if names.clone().any(|name| SCREENS.contains(&name)) {
                return Err("this computer has a screen on it".into());
            }
            let interface = interface(&path, &below)?;
            if interface.class != HID && names.clone().any(|name| name == "input") {
                return Err("this computer gets keys or movements from it".into());
            }
            seen.interfaces.push(interface);
            let is_disk =
                |path: &PathBuf| path.parent().is_some_and(|parent| last(parent) == "block");
            parts.push(Part {
                number: u8::try_from(number(&path, "bInterfaceNumber", 16)?)
                    .map_err(|_| strange("bInterfaceNumber"))?,
                driver: driver(&path)?,
                disks: below.into_iter().filter(is_disk).collect(),
            });
        }
    }
    // The kernel may still be busy with it.
    let count = text(folder, "bNumInterfaces")?;
    if !seen.interfaces.is_empty() && count.parse() != Ok(seen.interfaces.len()) {
        return Err(strange("bNumInterfaces"));
    }
    seen.is_built_in = is_built_in(folder)? == Some(true);
    check(&seen)?;
    seen.device.proof = proof(&seen.interfaces);
    if is_built_in(folder)?.is_none() {
        return Err("Linux does not say whether it is built into this computer".into());
    }
    let is_of_a_program = |part: &Part| part.driver.as_deref() == Some(OF_A_PROGRAM);
    if parts.iter().any(is_of_a_program) {
        return Err("another program uses it".into());
    }
    for (interface, part) in seen.interfaces.iter().zip(&parts) {
        let keeps_files = interface.class == STORAGE;
        seen.device.keeps_files |= keeps_files;
        match &part.driver {
            _ if !keeps_files && !part.disks.is_empty() => return Err(strange("disk")),
            // Somebody took it and did not give it back.
            None if keeps_files => {
                return Err(
                    "Linux does not use the disk in it; pull it out and put it in \
                            again"
                        .into(),
                );
            }
            Some(_) if keeps_files && part.disks.is_empty() => {
                return Err("Linux does not show the disk in it yet".into());
            }
            _ => {}
        }
    }
    kinds.check(&seen, &parts)?;
    Ok(Found { seen, parts })
}

/// What uses an interface, if anything does
fn driver(interface: &Path) -> Result<Option<String>, String> {
    match fs::read_link(interface.join("driver")) {
        Ok(link) => Ok(Some(last(&link).into())),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(strange("driver")),
    }
}

/// Everything below an interface
fn visit(folder: &Path, found: &mut Vec<PathBuf>) -> Result<(), String> {
    for path in folders(folder)? {
        found.push(path.clone());
        visit(&path, found)?;
    }
    Ok(())
}

/// Nothing if nobody knows. What is plugged into a hub is like the hub, unless
/// the hub knows better.
fn is_built_in(device: &Path) -> Result<Option<bool>, String> {
    let mut next = Some(device);
    while let Some(folder) = next.filter(|folder| folder.join("idVendor").exists()) {
        match text(folder, "removable")?.as_str() {
            "removable" => return Ok(Some(false)),
            "fixed" => return Ok(Some(true)),
            _ => next = folder.parent(),
        }
    }
    Ok(None)
}

fn interface(folder: &Path, below: &[PathBuf]) -> Result<Interface, String> {
    let class = number(folder, "bInterfaceClass", 16)?.into();
    let mut uses = vec![];
    for part in below.iter().filter(|_| class == HID) {
        if let Ok(description) = fs::read(part.join("report_descriptor")) {
            uses.extend(uses_in(&description));
        }
        // What the kernel has made of it. Some drivers know more than the description says.
        if last(part) == "capabilities" && has_keys(&text(part, "key")?)? {
            uses.push(Some((KEYS, 0)));
        }
    }
    Ok(Interface {
        class,
        sub_class: number(folder, "bInterfaceSubClass", 16)?.into(),
        protocol: number(folder, "bInterfaceProtocol", 16)?.into(),
        uses,
    })
}

/// Whether something with buttons has keys of a keyboard among them, from the file in which
/// the kernel lists what can be pressed: numbers in base 16 with 64 bits each (32 on small
/// computers), the highest first.
fn has_keys(text: &str) -> Result<bool, String> {
    // Those of mice, joysticks, gamepads, tablets and wheels; the cross of a gamepad; and
    // more buttons of joysticks. The numbers are from the kernel's public header
    // `linux/input-event-codes.h`. Everything else is a key.
    let is_button = |code| matches!(code, 0x100..=0x15f | 0x220..=0x223 | 0x2c0..=0x2e7);
    for (at, word) in text.split_whitespace().rev().enumerate() {
        let bits = u64::from_str_radix(word, 16).map_err(|_| strange("key"))?;
        let mut codes = (0..64).filter(|bit| bits >> bit & 1 != 0);
        if codes.any(|bit| !is_button(at * usize::BITS as usize + bit)) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// What a device for people is for, from the description of its reports (HID
/// specification 1.11, 6.2.2): the uses of its collections for applications. Keys count
/// wherever they are, because Linux uses them wherever they are, and so does braille. None for
/// what cannot be understood.
fn uses_in(description: &[u8]) -> Vec<Option<(u64, u64)>> {
    const MAIN: u8 = 0;
    const GLOBAL: u8 = 1;
    const LOCAL: u8 = 2;
    const APPLICATION: u32 = 1;
    const INPUT: u8 = 8;
    const COLLECTION: u8 = 10;
    // On the first page, for example what switches this computer off
    const OF_SYSTEM: [(u32, u32); 2] = [(0x80, 0x8f), (0xa0, 0xc8)];
    let key_in = |page: u32, first: u32, last: u32| match page.into() {
        KEYS | TELEPHONE | MORE_KEYS | BRAILLE => Some(first),
        1 => OF_SYSTEM
            .iter()
            .find(|(start, end)| first <= *end && last >= *start)
            .map(|(start, _)| first.max(*start)),
        _ => None,
    };

    let mut found = vec![];
    let (mut page, mut pages) = (0, vec![]);
    // Page if it has one of its own, first and last number
    let mut uses: Vec<(Option<u32>, u32, u32)> = vec![];
    let (mut first, mut last) = (None, None);
    let mut rest = description;
    while let Some((&head, after)) = rest.split_first() {
        let length = [0, 1, 2, 4][usize::from(head & 3)];
        // The other kind of item, which nobody uses, has no fixed length.
        let parts = after.split_at_checked(length).filter(|_| head != 0xfe);
        let Some((data, after)) = parts else {
            found.push(None);
            break;
        };
        rest = after;
        let mut bytes = [0; 4];
        bytes[..length].copy_from_slice(data);
        let value = u32::from_le_bytes(bytes);
        match (head >> 2 & 3, head >> 4) {
            (GLOBAL, 0) => page = value,
            (GLOBAL, 10) => pages.push(page),
            (GLOBAL, 11) => match pages.pop() {
                Some(old) => page = old,
                None => found.push(None),
            },
            // Four bytes have a page of their own. The page that counts for the
            // others is the one at the collection.
            (LOCAL, kind @ 0..=2) => {
                let (own, number) = match length {
                    4 => (Some(value >> 16), value & 0xffff),
                    _ => (None, value),
                };
                match kind {
                    0 => uses.push((own, number, number)),
                    1 => first = Some((own, number)),
                    _ => last = Some(number),
                }
                if let (Some((own, start)), Some(end)) = (first, last) {
                    uses.push((own, start, end));
                    (first, last) = (None, None);
                }
            }
            (MAIN, kind) => {
                if kind == COLLECTION && value == APPLICATION {
                    // It is for one thing.
                    if uses.is_empty() {
                        found.push(None);
                    }
                    found.extend(uses.iter().map(|&(own, first, last)| {
                        (first == last).then(|| (own.unwrap_or(page).into(), first.into()))
                    }));
                } else if kind == INPUT {
                    found.extend(uses.iter().filter_map(|&(own, first, last)| {
                        let page = own.unwrap_or(page);
                        Some(Some((page.into(), key_in(page, first, last)?.into())))
                    }));
                }
                uses.clear();
                (first, last) = (None, None);
            }
            _ => {}
        }
    }
    found
}

/// A disk and its partitions, from its folder in `sys`
fn volumes(disk: &Path) -> Result<Vec<PathBuf>, String> {
    let mut volumes = vec![disk.to_path_buf()];
    let is_partition = |folder: &PathBuf| folder.join("partition").exists();
    volumes.extend(folders(disk)?.into_iter().filter(is_partition));
    Ok(volumes)
}

/// The real file of a disk. Everything outside of `/dev` stays as it is: it is only a
/// text that whoever mounted something chose, and root shall not follow it.
pub fn file_of_disk(path: PathBuf) -> PathBuf {
    let is_plain = |part| matches!(part, Component::RootDir | Component::Normal(_));
    if path.starts_with("/dev") && path.components().all(is_plain) {
        path.canonicalize().unwrap_or(path)
    } else {
        path
    }
}

/// Where this computer uses a disk, given by its folder in `sys`. An error if it needs
/// it.
fn check_disk(
    root: &Path,
    disk: &Path,
    places: &Result<Vec<PathBuf>, String>,
) -> Result<Vec<String>, String> {
    let parts = volumes(disk)?;
    let mut numbers = vec![];
    let mut devices = vec![];
    for part in &parts {
        // Encrypted disks, volumes and disks that work together
        let holders = fs::read_dir(part.join("holders"));
        if holders.map_err(|_| strange("holders"))?.next().is_some() {
            return Err("this computer has made another disk from it".into());
        }
        numbers.push(text(part, "dev")?);
        // Linux writes a slash in a name as this.
        devices.push(PathBuf::from("/dev").join(last(part).replace('!', "/")));
    }

    let mut mounted = vec![];
    let table = fs::read(root.join("proc/self/mountinfo"));
    let table = table.map_err(|error| format!("nobody knows what is mounted: {error}"))?;
    for line in table
        .split(|byte| *byte == b'\n')
        .filter(|line| !line.is_empty())
    {
        let mount = Mount::parse(line).ok_or("nobody understands what is mounted")?;
        // Some kinds of file system have a number of their own.
        let source = file_of_disk(mount.source);
        if numbers.contains(&mount.number) || devices.contains(&source) {
            mounted.push(mount.place);
        }
    }
    let shown = |place: &Path| harmless(&place.to_string_lossy());
    let is_for_people = |place: &&PathBuf| FOR_PEOPLE.iter().any(|start| place.starts_with(start));
    if let Some(place) = mounted.iter().find(|place| !is_for_people(place)) {
        return Err(format!("this computer needs it for {}", shown(place)));
    }
    for place in places.as_ref().map_err(Clone::clone)? {
        let real = place.canonicalize().unwrap_or(place.clone());
        if mounted.iter().any(|mount| real.starts_with(mount)) {
            return Err(format!("vBlub needs it for {}", shown(place)));
        }
    }
    // A file for swapping can be on it, too.
    if let Ok(table) = fs::read_to_string(root.join("proc/swaps")) {
        for file in table
            .lines()
            .skip(1)
            .filter_map(|line| line.split_whitespace().next())
        {
            let file = PathBuf::from(OsString::from_vec(plain(file.as_bytes())));
            let is_on = mounted.iter().any(|mount| file.starts_with(mount));
            if is_on || devices.contains(&file_of_disk(file)) {
                return Err("this computer uses it as memory".into());
            }
        }
    }
    // These two can use disks that are in no other list.
    let is_there = |entry: io::Result<fs::DirEntry>| entry.is_ok_and(|entry| entry.path().is_dir());
    let pools = fs::read_dir(root.join("proc/spl/kstat/zfs"));
    if pools.is_ok_and(|mut pools| pools.any(is_there)) {
        return Err("this computer uses ZFS, which does not say on which disks".into());
    }
    if let Ok(systems) = fs::read_dir(root.join("sys/fs/btrfs")) {
        let mut systems = systems.flatten().map(|entry| entry.path().join("devices"));
        let has_part =
            |devices: PathBuf| parts.iter().any(|part| devices.join(last(part)).exists());
        if systems.any(has_part) && mounted.is_empty() {
            return Err("it belongs to a file system on several disks".into());
        }
    }
    let mounted = mounted.into_iter().map(|place| {
        let text = place.into_os_string().into_string().ok();
        text.filter(|text| harmless(text) == *text)
            .ok_or_else(|| "it is mounted at a place with a strange name".into())
    });
    mounted.collect()
}

/// A place where something is mounted
pub struct Mount {
    /// Of the disk, as in its file `dev`
    pub number: String,
    pub place: PathBuf,
    pub source: PathBuf,
}

impl Mount {
    /// From a line of `/proc/self/mountinfo` (proc(5)): number, parent, disk, folder in
    /// it, place, options, some more, a dash, kind, source, and options
    pub fn parse(line: &[u8]) -> Option<Self> {
        let mut words = line.split(|byte| *byte == b' ');
        let path = |word: &[u8]| PathBuf::from(OsString::from_vec(plain(word)));
        let number = String::from_utf8(words.nth(2)?.to_vec()).ok()?;
        let place = path(words.nth(1)?);
        words.find(|word| *word == b"-")?;
        let source = path(words.nth(1)?);
        Some(Self {
            number,
            place,
            source,
        })
    }
}

/// The kernel writes spaces and the like as a backslash and three digits in base 8.
pub fn plain(word: &[u8]) -> Vec<u8> {
    let mut plain = vec![];
    let mut rest = word;
    while let Some((&byte, after)) = rest.split_first() {
        let digits = after.get(..3).filter(|_| byte == b'\\');
        let digits = digits.and_then(|digits| std::str::from_utf8(digits).ok());
        match digits.and_then(|digits| u8::from_str_radix(digits, 8).ok()) {
            Some(byte) => {
                plain.push(byte);
                rest = &after[3..];
            }
            None => {
                plain.push(byte);
                rest = after;
            }
        }
    }
    plain
}

#[cfg(test)]
pub(crate) mod tests;
