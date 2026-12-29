//! Keeps several machines and runs each in a process of its own.
//!
//! [`Library`] is the folder with the machines, [`Running`] one that runs,
//! [`Worker`] one that runs on its own thread, and [`Host`] holds all that run in
//! this program. The command line and the interface are built on these. Errors are
//! texts for people.

mod advice;
pub mod api;
mod assistants;
mod automatic;
mod client;
mod date;
mod destroy;
mod discard;
mod discs;
mod disks;
mod elsewhere;
mod flow;
mod folder_number;
mod host;
pub mod images;
mod import;
mod layers;
mod library;
mod others;
mod preferences;
mod real_disks;
mod rescued;
mod roms;
mod run;
mod running;
mod serial;
mod settings;
mod shaders;
mod share;
mod share_notices;
mod share_writing;
mod snapshots;
mod steps;
mod trash;
mod typing;
mod viewers;
mod worker;

pub use advice::{Fix, Graphics, OPEN_WARNING, REACH_WARNING, Warning, shell_line};
pub use assistants::{
    Abilities, Ability, AssistantChoice, AssistantDeed, AssistantSettings, AssistantSetup,
    AssistantsFile, Deed, Heard, MachineAssistants, assistant_warnings, serve_assistant,
};
pub use automatic::{Automatic, MAX_KEPT, Often, Times};
pub use date::{date, date_for_files};
pub use discard::STATE_IS_USELESS;
pub use disks::{DiskCheck, DiskCondition, Shrunk};
pub use elsewhere::{ACCEPT_ADVICE, Elsewhere, KnownMachines, Want};
pub use host::{Host, HostNews};
pub use images::check_disc;
pub use import::DiskImage;
pub use library::{
    Claim, CloneKind, Condition, Entry, Library, MAX_DISK_SIZE, StartFrom, included_firmware,
    lasting_path, space_warning,
};
pub use others::Others;
pub use preferences::{Allowed, Preferences, PreferencesFile, Shortcuts};
pub use real_disks::{
    CAN_READ_REAL_DISKS, RealDisk, RealDiskNews, RealDiskState, RealDisks, Refused,
    real_disk_advice,
};
#[doc(hidden)]
pub use real_disks::{Computer, DiskEvent, Patience, Watching};
pub use rescued::{OnlyHere, in_words, is_about_versions};
pub use roms::{CardRom, card_of, find_roms};
pub use running::{Openness, Running, ShareState};
pub use serial::SerialLog;
pub use settings::{
    ChosenDisk, Controller, DEFAULT_NETWORK, Disk, Forward, Group, MAX_FORWARDS, MAX_HEAD_START,
    MAX_NUMBER, MAX_PLACE, MacAddress, Network, OwnAddresses, Priority, Processor, Quality, Reach,
    Settings, SharedNetwork, Sound, System, memory,
};
pub use share::{check_share, kept_files, proposed_share};
pub use share_notices::{UnseenNotice, quoted_name, quoted_names, shown_name};
pub use share_writing::{ShareWriter, ShareWriting};
pub use snapshots::{History, HistoryStep, Snapshot, SnapshotSize, WentBack};
pub use trash::{Trashed, disk_size, size};
pub use typing::{Layout, strokes};
pub use usb_devices::{
    CAN_HAND_OVER, Proof, RefusedUsbDevice, UsbAdvice, UsbDevice, UsbDevices, UsbNews, UsbSerial,
    UsbState, usb_advice,
};
#[doc(hidden)]
pub use usb_devices::{Cancel, HeldUsb, TakenUsb, UsbComputer, UsbFailure};
pub use vblub_net::{HomeNetwork, Near, home_networks};
pub use vblub_share::disk::{
    KeptFiles, MAX_KEPT as MAX_OLD_VERSIONS, untried_writing, untried_writing_on,
};
pub use viewers::{MIN_VIEWER_PORT, ViewerSettings};
pub use worker::{Command, Input, Report, Worker};

#[cfg(test)]
#[path = "../../disk/tests/support/dmg.rs"]
mod dmg;
mod usb_devices;
#[cfg(test)]
#[expect(dead_code, reason = "tests of `vblub_disk` need more of it")]
#[path = "../../disk/tests/support/volumes.rs"]
mod volumes;

/// Bytes per second for people
pub fn rate(bytes: u64) -> String {
    match bytes {
        0 => "0 KB/s".into(),
        1..1_000_000 => format!("{} KB/s", bytes.div_ceil(1000)),
        _ => format!("{:.1} MB/s", bytes as f64 / 1e6),
    }
}

#[test]
fn rates_are_readable() {
    let rates = [0, 1, 999_000, 1_000_000, 12_340_000].map(rate);
    assert_eq!(
        rates,
        ["0 KB/s", "1 KB/s", "999 KB/s", "1.0 MB/s", "12.3 MB/s"]
    );
}
