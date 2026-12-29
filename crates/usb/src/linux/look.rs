//! Root's own look at one device, right before it takes it. The list of the manager uses
//! the same rules, but root believes nothing of what it is told: it gets five numbers,
//! and asks the kernel. It reads no name and no serial number.

use super::*;

/// What root is told: which device is meant
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Wanted {
    pub bus: u16,
    /// Its number there, another one each time that something is plugged in
    pub device: u16,
    pub vendor: u16,
    pub product: u16,
    /// As in [`UsbDevice`]
    pub plugged_in: u64,
}

impl Wanted {
    /// None if the place is none of Linux
    pub fn new(device: &UsbDevice) -> Option<Self> {
        let wanted = Self {
            bus: u16::try_from(device.location >> 8).ok()?,
            device: u16::try_from(device.location & 0xff).ok()?,
            vendor: device.vendor,
            product: device.product,
            plugged_in: device.plugged_in,
        };
        wanted.is_place().then_some(wanted)
    }

    pub fn arguments(self) -> [String; 5] {
        let numbers = [self.bus, self.device, self.vendor, self.product].map(u64::from);
        let [bus, device, vendor, product] = numbers;
        [bus, device, vendor, product, self.plugged_in].map(|number| number.to_string())
    }

    /// Exactly five numbers, and nothing else
    pub fn read(arguments: &[String]) -> Option<Self> {
        let is_number = |one: &String| one.bytes().all(|byte| byte.is_ascii_digit());
        let [bus, device, vendor, product, plugged_in] = arguments else {
            return None;
        };
        if !arguments.iter().all(is_number) {
            return None;
        }
        let wanted = Self {
            bus: bus.parse().ok()?,
            device: device.parse().ok()?,
            vendor: vendor.parse().ok()?,
            product: product.parse().ok()?,
            plugged_in: plugged_in.parse().ok()?,
        };
        wanted.is_place().then_some(wanted)
    }

    fn is_place(self) -> bool {
        (1..=999).contains(&self.bus) && (1..=127).contains(&self.device)
    }

    /// The number of its file in the kernel: major 189, and 128 devices for each bus
    pub fn number(self) -> (u32, u32) {
        let minor = (u32::from(self.bus) - 1) * 128 + u32::from(self.device) - 1;
        (189, minor)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Interface {
    pub number: u8,
    pub driver: Option<String>,
}

/// A disk, or a part of one
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    /// Of the kernel, for example `sdb1`
    pub name: String,
    /// Its major and minor number in the kernel
    pub number: (u32, u32),
}

/// What there is to take
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Target {
    pub interfaces: Vec<Interface>,
    /// In each, the first one is the disk itself.
    pub disks: Vec<Vec<Volume>>,
}

/// The folder in which the kernel describes the device with this number
pub(super) fn folder(root: &Path, wanted: Wanted) -> Result<PathBuf, String> {
    let (major, minor) = wanted.number();
    let link = root.join(format!("sys/dev/char/{major}:{minor}"));
    let folder = link.canonicalize();
    folder.map_err(|_| "it is not there any more".into())
}

/// An error if it is another device, or one that no machine gets, or if anything of it is
/// mounted, wherever that is. `root` has the folders `sys` and `proc`.
pub fn look(root: &Path, wanted: Wanted, kinds: Kinds) -> Result<Target, String> {
    let folder = folder(root, wanted)?;
    let Found { seen, parts } = find(&folder, kinds)?;
    let is_same = seen.device.plugged_in == wanted.plugged_in
        && seen.device.location == u32::from(wanted.bus) << 8 | u32::from(wanted.device)
        && (seen.device.vendor, seen.device.product) == (wanted.vendor, wanted.product);
    if !is_same {
        return Err("another device is there now".into());
    }
    let mut disks = vec![];
    for disk in parts.iter().flat_map(|part| &part.disks) {
        // The places that vBlub needs are none of root's business: whatever is mounted
        // is refused.
        if !check_disk(root, disk, &Ok(vec![]))
            .map_err(needs_disk)?
            .is_empty()
        {
            return Err("the disk in it is mounted again".into());
        }
        let volumes = volumes(disk)?;
        disks.push(
            volumes
                .iter()
                .map(|path| volume(path))
                .collect::<Result<_, _>>()?,
        );
    }
    let interface = |part: Part| Interface {
        number: part.number,
        driver: part.driver,
    };
    Ok(Target {
        interfaces: parts.into_iter().map(interface).collect(),
        disks,
    })
}

fn volume(folder: &Path) -> Result<Volume, String> {
    let number = text(folder, "dev")?;
    let number = number.split_once(':');
    let number = number.and_then(|(major, minor)| Some((major.parse().ok()?, minor.parse().ok()?)));
    Ok(Volume {
        name: last(folder).into(),
        number: number.ok_or_else(|| strange("dev"))?,
    })
}

#[cfg(test)]
mod tests;
