//! USB devices of this computer that a machine may get as a whole.
//!
//! As for disks, something unknown is not offered. Without its keyboard, nobody
//! could take a device back. Nothing here opens a device: the system is only
//! asked what is there.

mod give;
#[cfg(target_os = "linux")]
mod linux;
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
mod macos;

pub use give::{Cancel, HeldUsb, TakenUsb, UsbComputer, UsbFailure};
pub(crate) use give::{ThisUsbComputer, UsbGuard, UsbReport};

use crate::Library;
pub use vblub_usb::{Proof, RefusedUsbDevice, UsbDevice, UsbDevices, UsbSerial};

/// Whether vBlub can hand over a device on this system. Otherwise, nothing may
/// offer it to people.
pub const CAN_HAND_OVER: bool = cfg!(target_os = "linux");

#[cfg_attr(target_os = "linux", allow(dead_code))]
const NOT_HERE: &str = "so far, vBlub can give USB devices to a machine only on Linux";

/// What somebody has to do before a machine can get any device
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbAdvice {
    /// For people, in whole sentences
    pub text: String,
    /// What they enter in a terminal. vBlub never does that itself.
    pub command: Option<String>,
}

impl std::fmt::Display for UsbAdvice {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        let command = self
            .command
            .iter()
            .map(|command| format!("\n    {command}"));
        write!(f, "{}{}", self.text, command.collect::<String>())
    }
}

/// None if nothing is missing. On macOS, that is always so.
pub fn usb_advice() -> Option<UsbAdvice> {
    #[cfg(target_os = "linux")]
    if CAN_HAND_OVER {
        return linux::advice();
    }
    None
}

/// How it is about a device that a machine got or shall get
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbNews {
    pub device: UsbDevice,
    pub state: UsbState,
}

/// Whether `new`, which was not there before, is most likely `old` after a reset: the system
/// can find a device as a new one then, with another number and even on another bus. The
/// same socket has another name there, but the serial number stays.
fn is_back_as(old: &UsbDevice, new: &UsbDevice) -> bool {
    let is_same_model = (old.vendor, old.product) == (new.vendor, new.product);
    is_same_model
        && match (&old.serial, &new.serial) {
            (Some(old), Some(new)) => old == new,
            _ => old.socket.is_some() && old.socket == new.socket,
        }
}

impl UsbNews {
    /// Which of the news is about the device that these say is back, if it came back as a
    /// new one
    pub fn find_returned(&self, news: &[Self]) -> Option<usize> {
        let is_it =
            |one: &Self| one.state == UsbState::GivingBack && is_back_as(&one.device, &self.device);
        let is_back = self.state == UsbState::GivenBack;
        news.iter().position(is_it).filter(|_| is_back)
    }

    /// Which of the news is about this device, if that is sure. `listed` are all
    /// devices of this computer: some makers give the same serial number to all.
    pub fn find(news: &[Self], device: &UsbDevice, listed: &[UsbDevice]) -> Option<usize> {
        let still = news.iter().position(|one| one.device.is_still(device));
        still.or_else(|| {
            // What a machine has cannot be plugged in elsewhere.
            let is_like = |one: &Self| !one.state.is_given() && one.device.is_like(device);
            let mut found = (0..news.len()).filter(|&at| is_like(&news[at]));
            let only = found.next().filter(|_| found.next().is_none())?;
            let mut others = listed.iter().filter(|other| !other.is_still(device));
            (!others.any(|other| news[only].device.is_like(other))).then_some(only)
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UsbState {
    /// This computer stops using the disks in it.
    Ejecting,
    /// The system asks for the password of an administrator.
    AsksPassword,
    InMachine,
    GivingBack,
    /// This computer has it again, and has said so itself.
    GivenBack,
    /// Somebody pulled it out while the machine had it.
    PulledOut,
    /// Somebody closed the window for the password. This computer has it, and nothing failed.
    NoPassword,
    Failed {
        /// For people
        why: String,
        /// Whether this computer has it. Otherwise somebody has to plug it in again.
        is_here: bool,
    },
}

impl UsbState {
    /// Whether the machine has the device, or is about to get it or to lose it. It
    /// gets no snapshot meanwhile: its process ends for that, which pulls it out.
    pub fn is_given(&self) -> bool {
        matches!(
            self,
            Self::Ejecting | Self::AsksPassword | Self::InMachine | Self::GivingBack
        )
    }
}

impl Library {
    /// For tests, which have no real devices
    #[doc(hidden)]
    pub fn usb_devices_with(&self, computer: &dyn UsbComputer) -> Result<UsbDevices, String> {
        let devices = computer.list(self)?;
        let _lock = self.lock()?;
        give::name_machines(self, devices)
    }

    /// The USB devices of this computer. An error means that nobody can be sure,
    /// so that there are none to offer.
    pub fn usb_devices(&self) -> Result<UsbDevices, String> {
        self.usb_devices_with(&ThisUsbComputer::new())
    }
}

#[cfg(target_os = "macos")]
use macos::system;

#[cfg(target_os = "linux")]
mod system {
    use vblub_usb::UsbDevices;

    pub fn list(library: &crate::Library) -> Result<UsbDevices, String> {
        vblub_usb::linux::list(&library.own_places())
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod system {
    pub fn list(_: &crate::Library) -> Result<super::UsbDevices, String> {
        Err(super::NOT_HERE.into())
    }
}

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
    fn news_find_their_device() {
        let news = |device: &UsbDevice, state| UsbNews {
            device: device.clone(),
            state,
        };
        let old = stick(1, 10, "A");
        let again = stick(2, 11, "A");
        let find = |news: &[UsbNews], listed: &[UsbDevice]| UsbNews::find(news, &again, listed);
        let gone = [news(&old, UsbState::PulledOut)];
        assert_eq!(find(&gone, std::slice::from_ref(&again)), Some(0));
        // A machine has that one, so this is another with the same number.
        let given = [news(&old, UsbState::InMachine)];
        assert_eq!(find(&given, &[old.clone(), again.clone()]), None);
        // Two came back, or two are gone.
        assert_eq!(find(&gone, &[again.clone(), stick(3, 12, "A")]), None);
        let two = [
            gone[0].clone(),
            news(&stick(4, 13, "A"), UsbState::PulledOut),
        ];
        assert_eq!(find(&two, std::slice::from_ref(&again)), None);
        // Its place says it, whatever else is there.
        let both = [given[0].clone(), news(&again, UsbState::GivenBack)];
        assert_eq!(find(&both, &[old, again.clone()]), Some(1));
    }
}
