//! Real disks of this computer that a machine may get, for example the hard disk
//! of an old Mac on an adapter.
//!
//! The rule is that something unknown is not offered. A disk that is missing in
//! the list is a nuisance, but the wrong one could cost everything on it. Asking for
//! the list opens no disk, not even to read.
//!
//! A machine only reads its real disk. What it writes goes into a layer in its
//! folder, which is thrown away when it is switched off. A machine that is saved
//! needs it again.

#![cfg_attr(not(target_os = "macos"), allow(dead_code))]

mod guard;
#[cfg(target_os = "linux")]
mod linux;
mod macos;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod open;
pub(crate) mod plist;
#[cfg(target_os = "linux")]
mod udisks;
#[cfg(target_os = "macos")]
mod watch;

pub(crate) use guard::{CHANGED, Guard, ThisComputer, Unusable, Wake};
pub use guard::{Computer, DiskEvent, Patience, RealDiskNews, RealDiskState, Watching};

pub(crate) use macos::harmless;

use crate::{
    Entry, Library,
    library::{Claim, cannot},
    settings::ChosenDisk,
};
use std::{
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
};
use vblub_control::{REAL_DISK, files};
use vblub_disk::{Access, BaseFormat, BaseName, DEVICE_CLUSTER_BITS, Device, Qcow2, Raw};

/// Whether machines can get real disks here. On Linux, somebody tried it with one USB
/// stick: Linux did not mount its partition while a machine had the stick, nothing on it
/// changed, and the machine went on after it was pulled out and plugged in again. That was
/// UDisks 2.10.1, and never a hard disk on an adapter.
pub const CAN_READ_REAL_DISKS: bool = cfg!(any(target_os = "macos", target_os = "linux"));

/// What helps with a real disk on the command line, as it stands in messages. A window
/// has buttons for that and can put its own words there.
pub mod real_disk_advice {
    pub const WHY_NOT: &str = "`vblub-manager real-disks --all` says why";
    pub const UNMOUNT: &str = "with `vblub-manager unmount-real-disk NAME`";
    pub const WITHOUT: &str = "use `vblub-manager change NAME --no-real-disk`";
    pub const DISCARD: &str = "only `vblub-manager discard NAME` helps";
}
use real_disk_advice as advice;

/// The size of a sector in bytes, on old disks and for the drives of machines
const SECTOR: u64 = 512;

/// A disk that may be offered
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RealDisk {
    /// What the system calls it now, for example `disk4`. The next disk that is
    /// plugged in can get the same name, so it is only good for showing it.
    pub name: String,
    /// A number that no other disk gets, and this one only until it is pulled out
    pub plugged_in: u64,
    /// Its numbers as a device, which an open file knows, too
    pub device: (u32, u32),
    /// Maker and model. With an adapter, it is often that of the adapter.
    pub model: String,
    pub serial: Option<String>,
    /// In bytes
    pub size: u64,
    /// How it is connected, for people
    pub bus: &'static str,
    /// The names of its partitions
    pub partitions: Vec<String>,
    /// Where this computer uses it. It has to stop that before a machine gets
    /// the disk.
    pub mounted: Vec<String>,
}

/// A disk that is never offered
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refused {
    pub name: String,
    pub model: String,
    pub why: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RealDisks {
    pub offered: Vec<RealDisk>,
    pub refused: Vec<Refused>,
}

impl RealDisks {
    /// The only disk that fits
    fn only(self, chosen: &ChosenDisk) -> Result<RealDisk, String> {
        let mut disks = self.offered.into_iter().filter(|disk| chosen.fits(disk));
        let Some(disk) = disks.next() else {
            return Err(format!(
                "{chosen} is not there, or no machine may get it; {}",
                advice::WHY_NOT
            ));
        };
        if let Some(other) = disks.next() {
            return Err(format!(
                "{} and {} look the same, so nobody knows which one is {chosen}; pull one out",
                disk.name, other.name
            ));
        }
        Ok(disk)
    }
}

impl Library {
    /// The disks of this computer. An error means that nobody can be sure, so
    /// that there are none to offer.
    pub fn real_disks(&self) -> Result<RealDisks, String> {
        self.real_disks_with(None)
    }

    /// Where this computer has mounted the real disk of a machine; empty if nowhere.
    /// It has to leave the disk alone before the machine can start.
    pub fn real_disk_volumes(&self, entry: &Entry) -> Result<Vec<String>, String> {
        Ok(self.real_disk_of(entry)?.mounted)
    }

    /// Unmounts all volumes of the real disk of a machine, but never by force: if a
    /// program uses one, the error names it. The disk stays plugged in and ready. This
    /// can take some seconds.
    pub fn unmount_real_disk(&self, entry: &Entry) -> Result<(), String> {
        let disk = self.real_disk_of(entry)?;
        if disk.mounted.is_empty() {
            return Ok(());
        }
        let result = system::unmount(&disk.name);
        let left = system::places(&disk.name)?;
        match result {
            Err(problem) if !left.is_empty() => Err(format!(
                "{} is still in use, so nothing was forced; close what uses it and try again \
                 ({} says: {problem})",
                left.join(", "),
                system::NAME
            )),
            Ok(()) if !left.is_empty() => Err(format!("{} is mounted again", left.join(", "))),
            _ => Ok(()),
        }
    }

    fn real_disk_of(&self, entry: &Entry) -> Result<RealDisk, String> {
        let settings = entry.settings.as_ref().map_err(String::clone)?;
        let chosen = settings.real_disk.as_ref();
        let chosen = chosen.ok_or_else(|| format!("{} has no real disk", settings.name))?;
        self.real_disks()?.only(chosen)
    }

    /// `opened` is the name of the disk that this program itself has open. macOS
    /// would say otherwise that another program uses it.
    fn real_disks_with(&self, opened: Option<&str>) -> Result<RealDisks, String> {
        system::list(&self.own_places()?, opened)
    }

    /// Files and folders whose disks no machine gets
    pub(crate) fn own_places(&self) -> Result<Vec<PathBuf>, String> {
        let home = std::env::home_dir().filter(|home| home.is_absolute());
        let home = home.ok_or("nobody knows where your own folder is")?;
        let program = std::env::current_exe();
        let program = program.map_err(|error| format!("cannot find this program: {error}"))?;
        let mut places = vec![home, program, std::env::temp_dir(), self.folder().into()];
        for entry in self.list()? {
            let settings = entry.settings.map_err(|error| {
                format!(
                    "nobody knows which disks the machine {} needs: {error}",
                    entry.id
                )
            })?;
            let files = settings.disk_files().map(|file| entry.folder.join(file));
            places.extend(files);
            // Nobody looks at what a stranger names, and their machine gets none of it.
            if !self.is_theirs(&entry.folder) {
                continue;
            }
            places.push(settings.firmware.into());
            let others = [settings.dvd, settings.gpu_rom, settings.shared_folder];
            places.extend(others.into_iter().flatten().map(PathBuf::from));
        }
        Ok(places)
    }
}

/// The layer in the folder of a machine
const LAYER: &str = "real-disk.qcow2";

/// For the process of a machine, which may open neither of them
#[derive(Debug)]
pub(crate) struct OpenDisk {
    /// Only for reading
    pub disk: File,
    pub layer: File,
    /// In bytes
    pub size: u64,
}

impl OpenDisk {
    /// Opens the disk that a machine has, if it has one. The system can ask the
    /// person for a password meanwhile.
    pub fn of(claim: &Claim) -> Result<Option<(Self, Guard)>, String> {
        let Some(chosen) = &claim.settings.real_disk else {
            return Ok(None);
        };
        let library = claim.folder.ancestors().nth(2);
        let library = library.ok_or("the machine is in no library")?;
        let computer = claim.computer.clone();
        let guard = Guard::new(
            computer,
            library,
            chosen,
            &claim.settings.name,
            &claim.patience,
        );
        let guard = guard.map_err(|error| format!("{error}. {}", way_out(claim)))?;
        let disk = guard.held.as_ref().map(|(file, _)| file.try_clone());
        let disk = disk.ok_or("the disk is gone")?;
        let disk = disk.map_err(|error| format!("cannot use {chosen}: {error}"))?;
        Ok(Some((Self::with(claim, chosen, disk)?, guard)))
    }

    fn with(claim: &Claim, chosen: &ChosenDisk, disk: File) -> Result<Self, String> {
        let path = claim.folder.join(LAYER);
        if files::is_there(&claim.state()) {
            // Not through a link, which could lead to any file
            let is_file = path.symlink_metadata().map(|metadata| metadata.is_file());
            let is_file = is_file
                .map_err(|error| format!("{}. {}", cannot("read", &path)(error), way_out(claim)))?;
            if !is_file {
                return Err(format!("{} is not an ordinary file", path.display()));
            }
        } else {
            throw_away(&claim.folder)?;
            create_layer(&path, &disk, chosen.size).map_err(cannot("create", &path))?;
        }
        let layer = File::options().read(true).write(true).open(&path);
        Ok(Self {
            disk,
            layer: layer.map_err(cannot("open", &path))?,
            size: chosen.size,
        })
    }
}

/// For somebody who does not have the disk any more, for example because the machine
/// was moved to another computer
fn way_out(claim: &Claim) -> String {
    if files::is_there(&claim.state()) {
        format!(
            "The saved machine needs this disk; without it, {}, which loses what the machine had \
             not written to its disks",
            advice::DISCARD
        )
    } else {
        format!("To start without this disk, {}", advice::WITHOUT)
    }
}

fn create_layer(path: &Path, disk: &File, size: u64) -> io::Result<()> {
    let device = Device::new(disk.try_clone()?, size, SECTOR as u32)?;
    let base = Box::new(Raw::open(device, Access::Read)?);
    let mut options = File::options();
    let file = options.read(true).write(true).create_new(true).open(path)?;
    let name = BaseName::new(REAL_DISK, BaseFormat::Raw);
    Qcow2::create_linked(file, &name, base, DEVICE_CLUSTER_BITS)?.flush()
}

/// Forgets what a machine wrote to its real disk.
pub(crate) fn throw_away(folder: &Path) -> Result<(), String> {
    let path = folder.join(LAYER);
    match fs::remove_file(&path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(cannot("remove", &path)(error))
        }
        _ => Ok(()),
    }
}

#[cfg(target_os = "macos")]
mod system {
    pub use super::macos::system::{list, places, unmount};
    use super::{ChosenDisk, Patience, RealDisks, Watching, open, watch::Watch};
    use std::fs::File;

    pub const NAME: &str = "macOS";

    pub fn open(
        chosen: &ChosenDisk,
        list: impl FnMut(Option<&str>) -> Result<RealDisks, String>,
        _: &Patience,
    ) -> Result<(File, String), String> {
        open::open_with(chosen, list, open::open_for_reading)
    }

    pub fn watch(size: u64, machine: &str) -> Result<Box<dyn Watching>, String> {
        Ok(Box::new(Watch::new(size, machine)?))
    }
}

#[cfg(target_os = "linux")]
mod system {
    use super::{ChosenDisk, Patience, RealDisks, Watching, linux, open, udisks};
    pub use linux::{places, unmount};
    use std::{
        fs::File,
        path::{Path, PathBuf},
    };

    pub const NAME: &str = "Linux";

    pub fn list(own: &[PathBuf], _: Option<&str>) -> Result<RealDisks, String> {
        linux::list(own)
    }

    pub fn open(
        chosen: &ChosenDisk,
        list: impl FnMut(Option<&str>) -> Result<RealDisks, String>,
        patience: &Patience,
    ) -> Result<(File, String), String> {
        let bus = Path::new(udisks::BUS_OF_SYSTEM);
        open::open_with(chosen, list, |path| udisks::open_at(bus, path, patience))
    }

    /// The name of the machine is for whoever is refused, but here, the kernel refuses.
    pub fn watch(size: u64, _: &str) -> Result<Box<dyn Watching>, String> {
        Ok(Box::new(linux::watch::Watch::new(size)?))
    }
}

#[cfg(not(any(target_os = "macos", target_os = "linux")))]
mod system {
    pub fn list(_: &[std::path::PathBuf], _: Option<&str>) -> Result<super::RealDisks, String> {
        Err(ONLY_THERE.into())
    }

    pub fn open(
        _: &super::ChosenDisk,
        _: impl FnMut(Option<&str>) -> Result<super::RealDisks, String>,
        _: &super::Patience,
    ) -> Result<(std::fs::File, String), String> {
        Err(ONLY_THERE.into())
    }

    pub fn watch(_: u64, _: &str) -> Result<Box<dyn super::Watching>, String> {
        Err(ONLY_THERE.into())
    }

    pub fn places(_: &str) -> Result<Vec<String>, String> {
        Err(ONLY_THERE.into())
    }

    pub fn unmount(_: &str) -> Result<(), String> {
        Err(ONLY_THERE.into())
    }

    pub const NAME: &str = "this computer";
    const ONLY_THERE: &str = "vBlub can only use real disks on macOS so far";
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CloneKind, KnownMachines, PreferencesFile, System,
        settings::{Disk, Settings},
    };
    use std::{env, process};

    /// Before anything asks UDisks, so that no window for a password comes. The disk in
    /// the list is mounted, or it is another one.
    #[cfg(target_os = "linux")]
    #[test]
    fn only_a_free_disk_is_asked_for() {
        const { assert!(CAN_READ_REAL_DISKS) };
        let disk = ChosenDisk {
            model: "Old Disk".into(),
            serial: None,
            size: 1 << 20,
        };
        let mounted = RealDisk {
            // No disk has this name, if this ever goes wrong.
            name: "vblubtest".into(),
            plugged_in: 7,
            device: (8, 16),
            model: disk.model.clone(),
            serial: None,
            size: disk.size,
            bus: "USB",
            partitions: vec![],
            mounted: vec!["/media/me/Old".into()],
        };
        let other = RealDisk {
            size: 1 << 21,
            mounted: vec![],
            ..mounted.clone()
        };
        for (offered, why) in [
            (mounted, "itself, as /media/me/Old"),
            (other, "is not there"),
        ] {
            let list = |_: Option<&str>| {
                Ok(RealDisks {
                    offered: vec![offered.clone()],
                    refused: vec![],
                })
            };
            let error = system::open(&disk, list, &Patience::default()).unwrap_err();
            assert!(error.contains(why), "{error}");
        }
    }

    /// Not even to find out on which disk it is
    #[test]
    fn nobody_looks_for_what_a_stranger_names() {
        let folder = env::temp_dir().join(format!("vblub-own-places-{}", process::id()));
        fs::create_dir(&folder).unwrap();
        fs::write(folder.join("rom"), "rom").unwrap();
        let library = Library::open(&folder.join("library")).unwrap();
        // Complete paths also on Windows
        let of = |owner: &str, name: &str| folder.join(owner).join(name);
        let named = |owner, name| of(owner, name).to_str().unwrap().to_string();
        let theirs = Settings {
            gpu_rom: Some(named("theirs", "card")),
            dvd: Some(named("theirs", "disc")),
            ..Settings::new("Theirs".into(), System::MacOsX, named("theirs", "rom"))
        };
        library.create(&theirs, 1 << 20).unwrap();
        // From now on, machines are told apart, and nobody knows the first one.
        let file = PreferencesFile::in_folder(&folder.join("settings"));
        let library = library.knowing(Some(KnownMachines::beside(&file)));
        let firmware = library.keep_firmware(&folder.join("rom")).unwrap();
        let mine = Settings {
            dvd: Some(named("mine", "disc")),
            ..Settings::new("Mine".into(), System::MacOsX, firmware)
        };
        library.create(&mine, 1 << 20).unwrap();
        let places = library.own_places();
        fs::remove_dir_all(&folder).unwrap();
        let places = places.unwrap();
        assert!(places.contains(&of("mine", "disc")), "{places:?}");
        assert!(places.contains(&library.folder().join("machines/theirs/disk.qcow2")));
        let is_named = |path: &PathBuf| path.starts_with(folder.join("theirs"));
        assert!(!places.iter().any(is_named), "{places:?}");
    }

    /// Its memory knows what was on the disk, and nobody else has the disk.
    #[test]
    fn only_the_machine_itself_has_the_disk() {
        let folder = env::temp_dir().join(format!("vblub-own-disk-{}", process::id()));
        fs::create_dir(&folder).unwrap();
        let firmware = folder.join("firmware");
        fs::write(&firmware, "rom").unwrap();
        let library = Library::open(&folder.join("library")).unwrap();
        let disk = ChosenDisk {
            model: "Old Disk".into(),
            serial: None,
            size: 1 << 20,
        };
        let settings = Settings {
            real_disk: Some(disk),
            ..Settings::for_tests(firmware.to_str().unwrap().into(), Disk::Growing)
        };
        let entry = library.create(&settings, 1 << 20).unwrap();
        library.take_snapshot(&entry, "Off").unwrap();
        for (name, kind) in [("Full", CloneKind::Full), ("Linked", CloneKind::Linked)] {
            let clone = library.clone_machine(&entry, name, kind, false);
            assert_eq!(clone.unwrap().settings.unwrap().real_disk, None);
        }

        let [state, layer] = [crate::run::STATE, LAYER].map(|name| entry.folder.join(name));
        for path in [&state, &layer] {
            fs::write(path, "saved").unwrap();
        }
        let error = library.take_snapshot(&entry, "Saved").unwrap_err();
        assert!(error.contains("Old Disk (2 MB)"), "{error}");
        library.discard_state(&entry).unwrap();
        assert!(!state.exists() && !layer.exists());
        library.take_snapshot(&entry, "Off again").unwrap();

        // Going back to a memory from before the disk takes it away again.
        let now = Settings::clone(entry.settings.as_ref().unwrap());
        let mut then = Settings {
            real_disk: None,
            ..now.clone()
        };
        library.change(&entry, &then).unwrap();
        fs::write(&state, "saved").unwrap();
        library.take_snapshot(&entry, "Before").unwrap();
        library.discard_state(&entry).unwrap();
        library.change(&entry, &now).unwrap();
        fs::write(&layer, "of a run").unwrap();
        library.go_back_unchecked(&entry, "Before", true).unwrap();
        assert!(state.exists());
        then.disk = Disk::Growing;
        let entry = library.find(&then.name).unwrap();
        assert_eq!(entry.settings, Ok(then));
        let claim = library.claim(&entry).unwrap();
        assert!(OpenDisk::of(&claim).unwrap().is_none());
        drop(claim);
        fs::remove_dir_all(folder).unwrap();
    }
}
