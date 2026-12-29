//! USB devices of this computer that a machine may get as a whole: what the system
//! says about them, and which of them nobody here can do without.
//!
//! As for disks, something unknown is not offered. Without its keyboard, nobody
//! could take a device back.
//!
//! On Linux, the program `vblub-usb` takes a device:
//! - [`linux`]: the list. Nothing in it opens a device: the kernel is only asked what is
//!   there. [`linux::look`] is the part of it for root.
//! - [`installed`]: where that program has to be, so that nobody can exchange it.
//! - [`helper`]: the part that is root for a moment, and gives the device back.
//! - [`start`]: how the manager starts it, and its side of what follows.
//! - [`link`]: how both talk to each other, and how the open file changes hands.
//! - [`kernel`]: every `unsafe` of this crate.
//!
//! Then [`data`] carries what a machine and its device say to each other. It is the same
//! for every system; [`usbfs`] is the part for Linux.

#[cfg(unix)]
pub mod data;
pub mod description;
#[cfg(target_os = "linux")]
pub mod helper;
#[cfg(target_os = "linux")]
pub mod installed;
#[cfg(target_os = "linux")]
mod kernel;
#[cfg(target_os = "linux")]
pub mod link;
#[cfg(any(target_os = "linux", all(test, unix)))]
pub mod linux;
#[cfg(target_os = "linux")]
pub mod start;
#[cfg(target_os = "linux")]
pub mod usbfs;

/// A device that may be offered
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbDevice {
    /// A number that no other device gets, and this one only until it is pulled
    /// out
    pub plugged_in: u64,
    /// What the device says about itself, which can be anything
    pub name: String,
    pub vendor: u16,
    pub product: u16,
    pub serial: Option<UsbSerial>,
    /// Where it is, as the system counts: on macOS the way through the hubs, on
    /// Linux 256 times the number of the bus, and its own there
    pub location: u32,
    /// Where it is plugged in, in the words of the system, if they are known
    pub socket: Option<String>,
    /// Where this computer uses disks in it. It has to stop that before a
    /// machine gets the device.
    pub mounted: Vec<String>,
    /// Whether it says that it is a stick, a disk or a reader for cards
    pub keeps_files: bool,
    /// Whether this computer finds no medium in any disk of it: a reader without a card, or a
    /// stick that was ejected. Many sticks have none after that until they lose their power.
    /// False if nobody knows.
    pub is_empty: bool,
    /// Whether people prove with it who they are. A machine that has it can do so, too.
    pub proof: Option<Proof>,
    /// The machine that has it now
    pub machine: Option<String>,
}

/// What people prove with a device, and how
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Proof {
    /// A key for logging in, for example at a website
    Key,
    /// A reader for cards with a chip, for example of a bank or a state
    CardReader,
}

/// What a device says is its number among all of its kind. It says more about
/// people than a name does, so nothing shows or writes it by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct UsbSerial(String);

impl UsbSerial {
    /// None for one that says nothing, as cheap devices have
    pub fn new(text: &str) -> Option<Self> {
        let text = text.trim_matches(|one: char| one.is_whitespace() || one == '\0');
        let says_something = text.chars().any(|one| one != '0');
        says_something.then(|| Self(text.into()))
    }
}

impl std::fmt::Debug for UsbSerial {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("(hidden)")
    }
}

impl UsbDevice {
    /// Whether it is the same one, and has not been anywhere else meanwhile
    pub fn is_still(&self, other: &Self) -> bool {
        let differ = matches!((&self.serial, &other.serial), (Some(one), Some(two)) if one != two);
        self.plugged_in == other.plugged_in
            || self.is_same_model(other) && self.location == other.location && !differ
    }

    /// Whether it is most likely the same one, maybe at another place. The same socket
    /// is one place for USB 3 and another for USB 2. Only its serial number can say
    /// that: two sticks of the same model must not be mixed up.
    pub fn is_like(&self, other: &Self) -> bool {
        let is_same = self.serial.is_some() && self.serial == other.serial;
        self.is_still(other) || self.is_same_model(other) && is_same
    }

    fn is_same_model(&self, other: &Self) -> bool {
        (self.vendor, self.product) == (other.vendor, other.product)
    }
}

/// A device that is never offered
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefusedUsbDevice {
    pub name: String,
    /// As in [`UsbDevice`], or None if the system tells something strange about it
    pub location: Option<u32>,
    pub why: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsbDevices {
    pub offered: Vec<UsbDevice>,
    pub refused: Vec<RefusedUsbDevice>,
}

/// The number that Apple has as a maker of USB devices
pub const APPLE: u64 = 0x05ac;

// Classes of devices and interfaces, from the list of the USB Implementers Forum
pub const SOUND: u64 = 1;
pub const COMMUNICATION: u64 = 2;
pub const HID: u64 = 3;
pub const STORAGE: u64 = 8;
pub const HUB: u64 = 9;
pub const CARDS_WITH_CHIP: u64 = 0x0b;
pub const VIDEO: u64 = 14;
pub const SOUND_AND_VIDEO: u64 = 16;
pub const WIRELESS: u64 = 0xe0;

/// What a system says about a device
pub struct Seen {
    pub device: UsbDevice,
    pub class: u64,
    pub is_built_in: bool,
    pub interfaces: Vec<Interface>,
    /// Whether the system has a network card or a radio in it
    pub is_network: bool,
}

pub struct Interface {
    pub class: u64,
    pub sub_class: u64,
    pub protocol: u64,
    /// Page and number of what somebody can do with it, if it is for people. None
    /// for one that the system does not tell. Linux also tells the keys in it, whatever the
    /// whole says that it is.
    pub uses: Vec<Option<(u64, u64)>>,
}

/// Whether a machine may get the device, apart from disks in it
pub fn check(seen: &Seen) -> Result<(), String> {
    if seen.is_built_in {
        return Err("it is built into this computer".into());
    }
    if u64::from(seen.device.vendor) == APPLE {
        return Err("it is a device of Apple, which this computer may need".into());
    }
    if seen.class == HUB || seen.interfaces.iter().any(|one| one.class == HUB) {
        return Err("it is a hub; the devices in it are here by themselves".into());
    }
    if seen.class == WIRELESS {
        return Err("this computer uses it for Bluetooth or another radio".into());
    }
    if seen.interfaces.is_empty() {
        return Err("this computer does not say what it can do".into());
    }
    for interface in &seen.interfaces {
        match (interface.class, interface.sub_class) {
            (HID, _) => check_input(interface)?,
            (SOUND | VIDEO | SOUND_AND_VIDEO, _) => {
                return Err(
                    "sound and pictures need a kind of transfer that vBlub does not have yet"
                        .into(),
                );
            }
            (WIRELESS, _) => {
                return Err("this computer uses it for Bluetooth or another radio".into());
            }
            // Ethernet, in its three kinds
            (COMMUNICATION, 6 | 12 | 13) => return Err("it is a network card".into()),
            _ => {}
        }
    }
    if seen.is_network {
        return Err("it is a network card".into());
    }
    Ok(())
}

// Pages of what somebody can do with something for people, from the usage tables of the USB
// Implementers Forum
pub(crate) const KEYS: u64 = 7;
pub(crate) const TELEPHONE: u64 = 0x0b;
/// Volume, play and the like, but also arrows and "back"
pub(crate) const MORE_KEYS: u64 = 0x0c;
pub(crate) const BRAILLE: u64 = 0x41;
const POWER: u64 = 0x84;
const BATTERY: u64 = 0x85;
const LOGGING_IN: u64 = 0xf1d0;

/// What people prove with a device that has these parts
pub fn proof(interfaces: &[Interface]) -> Option<Proof> {
    let is_key = |one: &Interface| {
        let mut uses = one.uses.iter().flatten();
        one.class == HID && uses.any(|(page, _)| *page == LOGGING_IN)
    };
    if interfaces.iter().any(is_key) {
        return Some(Proof::Key);
    }
    let is_reader = |one: &Interface| one.class == CARDS_WITH_CHIP;
    interfaces
        .iter()
        .any(is_reader)
        .then_some(Proof::CardReader)
}

/// Whether something for people is nothing that they need here: no keyboard, mouse or
/// trackpad, for example
fn check_input(interface: &Interface) -> Result<(), String> {
    const NEEDED: &str = "it is a keyboard, a mouse or a trackpad, or has a part that is one";
    // The simple protocols for firmware are those of a keyboard and a mouse.
    if interface.protocol != 0 {
        return Err(NEEDED.into());
    }
    if interface.uses.is_empty() {
        return Err("this computer does not say whether it is a keyboard or a mouse".into());
    }
    for one in &interface.uses {
        match one {
            // Joystick, gamepad, controller with several axes
            Some((1, 4 | 5 | 8)) => {}
            Some((BRAILLE, _)) => {
                return Err("somebody may read this computer's screen with it, in braille".into());
            }
            Some((POWER | BATTERY, _)) => {
                return Err("it tells this computer when the power fails".into());
            }
            // The rest of the first page has pointers, keyboards and some of their keys,
            // and 13 trackpads and tablets.
            Some((1 | KEYS | TELEPHONE | MORE_KEYS | 13, _)) | None => return Err(NEEDED.into()),
            Some(_) => {}
        }
    }
    Ok(())
}

/// Sorts the devices with these names and places. The others are those of which the system
/// tells something that nobody understands, and why.
pub fn sort(devices: Vec<(String, Option<u32>, Result<UsbDevice, String>)>) -> UsbDevices {
    let mut sorted = UsbDevices::default();
    for (name, location, device) in devices {
        match device {
            Ok(device) => sorted.offered.push(device),
            Err(why) => sorted.refused.push(RefusedUsbDevice {
                name,
                location,
                why,
            }),
        }
    }
    sorted
}

/// Whoever starts a program in a test has this alone. For a moment, the new process has a
/// copy of every open file, and other tests look whether theirs are closed.
#[cfg(all(test, target_os = "linux"))]
static STARTS: std::sync::RwLock<()> = std::sync::RwLock::new(());

#[cfg(test)]
mod tests {
    use super::*;

    fn stick(plugged_in: u64, location: u32, serial: &str) -> UsbDevice {
        UsbDevice {
            plugged_in,
            name: "Stick".into(),
            vendor: 1,
            product: 2,
            serial: UsbSerial::new(serial),
            location,
            socket: None,
            mounted: vec![],
            keeps_files: true,
            is_empty: false,
            proof: None,
            machine: None,
        }
    }

    #[test]
    fn serial_numbers_stay_hidden() {
        for nothing in ["", " ", "000000", "0\0"] {
            assert_eq!(UsbSerial::new(nothing), None);
        }
        let shown = format!("{:?}", stick(1, 1, "SECRET"));
        assert!(shown.contains("hidden") && !shown.contains("SECRET"));
    }

    #[test]
    fn devices_are_not_mixed_up() {
        let one = stick(1, 10, "A");
        let mut other_model = stick(2, 10, "A");
        other_model.product = 3;
        // Another one, whether it is still the same, and whether it is most likely
        for (other, is_still, is_like) in [
            (stick(1, 11, "B"), true, true),
            (stick(2, 10, "A"), true, true),
            (stick(2, 11, "A"), false, true),
            (stick(2, 10, "B"), false, false),
            (stick(2, 10, ""), true, true),
            (stick(2, 11, ""), false, false),
            (other_model, false, false),
        ] {
            assert_eq!(one.is_still(&other), is_still, "{other:?}");
            assert_eq!(one.is_like(&other), is_like, "{other:?}");
        }
        assert!(!stick(1, 10, "").is_like(&stick(2, 11, "")));
    }
}
