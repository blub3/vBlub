//! The folder with all machines:
//!
//! ```text
//! library.lock          held while something below is created or moved
//! machines/mac-os-9/    one folder for each machine:
//!     machine.json      its settings
//!     machine.json.lock held by the manager that runs or changes it
//!     run/              what the machine itself replaces; see `run`:
//!         nvram         the settings memory of the guest
//!         state         the saved machine, if it was saved
//!         disk.qcow2.saved
//!                       which saved machines belong to the disk
//!         screen/       its picture while it runs
//!     state-start       the saved machine while a process continues it
//!     disk.qcow2        or disk.img
//!     disk2.qcow2       the second one, if there is one
//!     layer-….qcow2     what is below the disks after a clone; see `layers`
//!     layers.json       what these files have to look like
//!     snapshots.json    the snapshots, with nvram-1 and so on; see `snapshots`
//!     kept.json         what a machine goes back to at each shutdown, with
//!                       nvram-kept; see `discard`
//!     real-disk.qcow2   what a machine changed on a disk of this computer, until
//!                       it is switched off; see `real_disks`
//!     usb.json          the USB devices of this computer that it has while it runs
//!     assistants.json   what AI assistants may do with it; see `assistants`
//!     vnc.json          how viewers see it, and their password; see `viewers`
//!     log.txt           messages of the last run
//! trash/                what was deleted
//! ```
//!
//! The manager can be killed at any moment. So a new machine gets its folder
//! under another name first, files are replaced as a whole, and everything that
//! must not happen twice is behind a lock, which ends with its process.

use crate::{
    Abilities, assistants,
    destroy::destroy,
    discard,
    elsewhere::{self, KnownMachines, Want},
    images, import, layers,
    real_disks::{self, Computer, Patience, ThisComputer},
    run::{self, NVRAM, STATE},
    settings::{self, Disk, MAX_NUMBER, MacAddress, Settings, SharedNetwork},
    share, snapshots,
    usb_devices::{ThisUsbComputer, UsbComputer},
    viewers,
};
use serde::{Deserialize, Serialize};
use std::{
    ffi::OsStr,
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
};
use vblub_control::files::{self, MAX_ROM_FILE, Reserved};
use vblub_disk::{CLUSTER_BITS, Qcow2, Raw};

const SETTINGS: &str = "machine.json";
pub(crate) const LOCKED: &str = "the settings of the machine are locked; unlock them first";
const TEMPLATE: &str = "it is a template, which only clones are made of; make it a machine first";
pub(crate) const DISCARDS: &str =
    "the machine discards its changes at each shutdown; switch that off first";
/// Starts the names of folders that are not complete
const UNFINISHED: &str = ".new";
/// More than any settings need
const MAX_SETTINGS: u64 = 1 << 16;

/// Protects against two managers that create or move machines
pub(crate) struct LibraryLock(#[expect(dead_code, reason = "only held")] File);

pub struct Library {
    pub(crate) folder: PathBuf,
    /// Which machines are the person's, for those who make or change some
    known: Option<KnownMachines>,
    /// Whether [`Library::knowing`] was called, also with nothing
    is_told: bool,
}

/// A machine as it was when somebody looked
#[derive(Clone, Debug)]
pub struct Entry {
    /// The name of its folder, which never changes
    pub id: String,
    pub folder: PathBuf,
    /// Or what is wrong with them
    pub settings: Result<Settings, String>,
    /// Its name, if a newer version of vBlub wrote its settings, so that this one cannot
    /// read them
    pub newer: Option<String>,
}

impl Entry {
    /// For people
    pub fn name(&self) -> &str {
        let newer = self.newer.as_ref().unwrap_or(&self.id);
        self.settings.as_ref().map_or(newer, |known| &known.name)
    }

    /// Whether its folder is only a link. Then nobody can use the machine, and nobody may
    /// look at anything in it: that would be where the link leads.
    pub fn is_link(&self) -> bool {
        is_link(&self.folder)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Condition {
    Off,
    /// It continues where it was saved.
    Saved,
    /// This or another manager runs it, or it is still saving itself.
    InUse,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloneKind {
    /// Both machines share what is on the disks now, which takes almost no
    /// space. Neither needs the other one.
    Linked,
    /// Everything is copied.
    Full,
}

/// What a machine starts from, for one start
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum StartFrom {
    /// As its settings memory says
    #[default]
    Usual,
    /// Whatever that says. If nothing on it starts, the hard disk follows.
    Disc,
}

impl StartFrom {
    pub(crate) fn is_usual(&self) -> bool {
        *self == Self::Usual
    }
}

/// The right to use a machine, until this is dropped
#[derive(Debug)]
pub struct Claim {
    pub folder: PathBuf,
    pub settings: Settings,
    /// It discards its changes, and there were some of a run that ended without
    /// that, for example because the manager was killed.
    pub discarded: bool,
    pub(crate) starts_from: StartFrom,
    /// Nobody may come to it from outside before the person has said that it is theirs.
    pub(crate) is_theirs: bool,
    /// Knows whether it still is
    pub(crate) known: Option<KnownMachines>,
    /// An assistant starts the machine.
    pub(crate) is_for_assistant: bool,
    /// Has the real disks
    pub(crate) computer: Arc<dyn Computer>,
    /// Of whoever starts it
    pub(crate) patience: Patience,
    pub(crate) usb: Arc<dyn UsbComputer>,
    _lock: Reserved,
}

impl Claim {
    /// A path in the folder, as `vblub` takes it
    pub(crate) fn file(&self, name: &str) -> Result<String, String> {
        text(&self.folder.join(name))
    }

    /// Changes the settings of a machine that runs.
    pub(crate) fn change(&mut self, settings: Settings) -> Result<(), String> {
        write_settings(&self.folder, &settings)?;
        self.settings = settings;
        Ok(())
    }

    /// For tests, which have no real disks
    #[doc(hidden)]
    pub fn with_computer(mut self, computer: Arc<dyn Computer>) -> Self {
        self.computer = computer;
        self
    }

    /// The same for USB devices
    #[doc(hidden)]
    pub fn with_usb_computer(mut self, computer: Arc<dyn UsbComputer>) -> Self {
        self.usb = computer;
        self
    }

    pub(crate) fn state(&self) -> PathBuf {
        self.folder.join(STATE)
    }

    /// Where the next start is from. Refuses the disc if it cannot be.
    pub fn start_from(mut self, from: StartFrom) -> Result<Self, String> {
        if from == StartFrom::Disc {
            if files::is_there(&self.state()) {
                return Err(
                    "a saved machine continues where it was; to start from the disc, let \
                            it continue and shut it down, or discard its saved state"
                        .into(),
                );
            }
            if self.settings.dvd.is_none() {
                return Err("there is no disc in the drive to start from".into());
            }
        }
        self.starts_from = from;
        Ok(self)
    }
}

pub(crate) fn text(path: &Path) -> Result<String, String> {
    let path_text = path.to_str().map(String::from);
    path_text.ok_or_else(|| format!("{} has characters that are not text", path.display()))
}

/// The library must be locked.
pub(crate) fn condition_of(entry: &Entry) -> Condition {
    if is_link(&entry.folder) {
        // Nobody can use it, and what it leads to is none of ours.
        Condition::Off
    } else if lock_folder(&entry.folder, files::reserve_at_once).is_err() {
        Condition::InUse
    } else if run::find_state(&entry.folder).is_some() {
        Condition::Saved
    } else {
        Condition::Off
    }
}

pub(crate) fn cannot<'a>(what: &'a str, path: &'a Path) -> impl Fn(io::Error) -> String + 'a {
    move |error| {
        let hint = match error.kind() {
            io::ErrorKind::FileTooLarge => "; on a disk with FAT, no file can have 4 GB or more",
            _ => "",
        };
        format!("cannot {what} {}: {error}{hint}", path.display())
    }
}

/// Creates a folder that only the user can open: files in it, like disks, are as
/// readable as any new file. One that is there stays as it is, because somebody may have
/// opened it for others.
fn create_own(folder: &Path) -> io::Result<()> {
    #[cfg_attr(not(unix), expect(unused_mut))]
    let mut builder = fs::DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    match builder.create(folder) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists || !folder.is_dir() => {
            Err(error)
        }
        _ => Ok(()),
    }
}

/// Refuses a folder of the library that leads elsewhere. Somebody else can have made the
/// library, and what vBlub moves and destroys there would be other files of the person.
/// The library itself may be a link, because the person chose it.
pub(crate) fn refuse_link(folder: &Path) -> Result<(), String> {
    if is_link(folder) {
        return Err(format!(
            "{} is a link; the folder itself must be there",
            folder.display()
        ));
    }
    Ok(())
}

/// On Windows, this includes what is called a junction there.
pub(crate) fn is_link(path: &Path) -> bool {
    path.symlink_metadata()
        .is_ok_and(|metadata| metadata.is_symlink())
}

/// For those who were asked to delete something
pub(crate) fn nothing_deleted(problem: String) -> String {
    format!("{problem}. Nothing was deleted")
}

#[cfg(unix)]
fn is_of_another_user(folder: &Path) -> bool {
    use std::os::unix::fs::MetadataExt;
    let metadata = folder.metadata();
    metadata.is_ok_and(|folder| !vblub_control::local::is_own(folder.uid()))
}

#[cfg(not(unix))]
fn is_of_another_user(_: &Path) -> bool {
    false
}

/// What to know before a disk of so many GB is created, if less is free
pub fn space_warning(size: u64, is_growing: bool, free: Option<u64>) -> Option<String> {
    let free = free.filter(|free| *free < size << 30)? >> 30;
    let result = if is_growing {
        "The machine cannot fill the disk completely"
    } else {
        "That is not enough"
    };
    Some(format!(
        "Only {free} GB are free where the machines are. {result}."
    ))
}

/// Moves a file or folder to a name that must be free. On Windows, this waits a little
/// for programs that have something in it open.
pub(crate) fn rename(from: &Path, to: &Path) -> Result<(), String> {
    files::rename(from, to).map_err(cannot("move", from))?;
    for path in [from, to] {
        files::sync_folder(path).map_err(cannot("move", from))?;
    }
    Ok(())
}

/// A name for a folder that all systems accept
fn id_for(name: &str) -> String {
    let mut id = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            id.push(c.to_ascii_lowercase());
        } else if !id.is_empty() && !id.ends_with('-') {
            id.push('-');
        }
    }
    id.truncate(40);
    let id = id.trim_end_matches('-');
    // Windows keeps these names for devices.
    let is_device = matches!(id, "con" | "prn" | "aux" | "nul")
        || id.len() == 4 && (id.starts_with("com") || id.starts_with("lpt"));
    if id.is_empty() || is_device {
        return format!("machine-{id}").trim_end_matches('-').into();
    }
    id.into()
}

/// `id`, or with a number if that is taken
pub(crate) fn free_place(folder: &Path, id: impl AsRef<OsStr>) -> PathBuf {
    let id = id.as_ref();
    let numbered = (2..).map(|n| {
        let mut name = id.to_os_string();
        name.push(format!("-{n}"));
        name
    });
    let mut names = std::iter::once(id.to_os_string()).chain(numbered);
    names
        .find_map(|name| {
            let path = folder.join(name);
            // Also takes a link that leads nowhere for something.
            path.symlink_metadata().is_err().then_some(path)
        })
        .expect("there are always more numbers")
}

/// Of a new or a larger disk, in GB. 2 TB is the limit of the partition maps that these
/// systems use.
pub const MAX_DISK_SIZE: u64 = 2048;

fn create_disk(folder: &Path, name: &str, disk: Disk, size: u64) -> Result<(), String> {
    let path = folder.join(name);
    let mut options = File::options();
    let file = options.read(true).write(true).create_new(true).open(&path);
    let file = file.map_err(cannot("create", &path))?;
    let result = if disk == Disk::Growing {
        Qcow2::create(file, size, CLUSTER_BITS).map(|mut disk| disk.flush())
    } else {
        Raw::create_reserved(file, size).map(|mut disk| disk.flush())
    };
    result
        .map_err(io::Error::from)
        .flatten()
        .map_err(cannot("create", &path))
}

pub(crate) fn read_settings(folder: &Path) -> Result<Settings, String> {
    refuse_link(folder)?;
    let path = folder.join(SETTINGS);
    let json = files::read_plain(&path, MAX_SETTINGS).map_err(cannot("read", &path))?;
    if let Some((version, _)) = settings::of_newer(&json) {
        return Err(settings::is_from_newer("this machine", version));
    }
    Settings::from_json(&json).map_err(|problem| format!("{} {problem}", path.display()))
}

/// See [`Entry::newer`]
fn name_in_newer(folder: &Path) -> Option<String> {
    let json = files::read_plain(&folder.join(SETTINGS), MAX_SETTINGS).ok()?;
    let (_, name) = settings::of_newer(&json)?;
    let id = || folder.file_name().unwrap_or_default().to_string_lossy();
    Some(name.unwrap_or_else(|| id().into()))
}

/// The format of settings that can be read
pub(crate) fn settings_version(folder: &Path) -> Result<u32, String> {
    #[derive(Deserialize)]
    struct Version {
        version: u32,
    }
    let path = folder.join(SETTINGS);
    let json = files::read_plain(&path, MAX_SETTINGS).map_err(cannot("read", &path))?;
    let version: Version = serde_json::from_slice(&json)
        .map_err(|error| format!("{} is damaged: {error}", path.display()))?;
    Ok(version.version)
}

pub(crate) fn write_settings(folder: &Path, settings: &Settings) -> Result<(), String> {
    let path = text(&folder.join(SETTINGS))?;
    files::replace(&path, |file| file.write_all(&settings.to_json()))
}

/// The OpenBIOS of a package, which has it beside `program`, the program `vblub`
pub fn included_firmware(program: &Path) -> Option<PathBuf> {
    let path = std::path::absolute(program).ok()?;
    let path = path.with_file_name("openbios-ppc");
    path.is_file().then_some(path)
}

/// The path of a file of vBlub that other programs may keep in their settings. The
/// installer of the Linux package gives each version a folder of its own, which a
/// later one removes, and beside them a link `current` to the one that counts.
pub fn lasting_path(file: &Path) -> PathBuf {
    let through_link = || {
        let folder = file.parent()?;
        let current = folder.with_file_name("current");
        let is_same = fs::canonicalize(&current).ok()? == fs::canonicalize(folder).ok()?;
        is_same.then_some(current.join(file.file_name()?))
    };
    through_link().unwrap_or_else(|| file.into())
}

pub(crate) fn refuse_state(claim: Claim) -> Result<Claim, String> {
    if files::is_there(&claim.state()) {
        return Err(
            "the machine is saved and can only continue with its disks as they are; \
             start it and switch it off first"
                .into(),
        );
    }
    Ok(claim)
}

/// Gives a new machine what is on the disks of another one.
fn copy_contents(claim: &Claim, folder: &Path, kind: CloneKind) -> Result<(), String> {
    for is_second in [false, true] {
        let disk = claim.settings.disk_at(is_second);
        let Some(file) = disk.file_at(is_second) else {
            continue;
        };
        if kind == CloneKind::Linked {
            layers::share(&claim.folder, file, folder)?;
        } else {
            let (old, new) = (claim.folder.join(file), folder.join(file));
            images::copy_whole(&old, &new, disk == Disk::Growing)?;
        }
    }
    let nvram = claim.folder.join(NVRAM);
    match snapshots::read_nvram(&nvram)? {
        Some(contents) => files::replace(&text(&folder.join(NVRAM))?, |file| {
            file.write_all(&contents)
        }),
        None => Ok(()),
    }
}

/// Fails if a manager uses the machine, or if one died and the machine is still
/// saving itself. Its files are where this version has them then.
pub(crate) fn claim_folder(folder: &Path) -> Result<Reserved, String> {
    let lock = lock_folder(folder, files::reserve)?;
    run::update(folder)?;
    Ok(lock)
}

/// The same for those who change no file in it
fn lock_folder(
    folder: &Path,
    reserve: fn(&str) -> Result<Reserved, String>,
) -> Result<Reserved, String> {
    refuse_link(folder)?;
    let settings = folder.join(SETTINGS);
    // Otherwise the lock would be the first file of a machine that is gone.
    settings
        .symlink_metadata()
        .map_err(cannot("read", &settings))?;
    let lock = reserve(&text(&settings)?)?;
    run::check_unused(folder, reserve)?;
    Ok(lock)
}

impl Library {
    /// The usual place for the machines of a user
    pub fn usual_folder() -> Option<PathBuf> {
        let variable = |name| std::env::var_os(name).map(PathBuf::from);
        let home = || variable("HOME");
        let folder = if cfg!(windows) {
            // Not the folder that follows the user to other computers: disks
            // are large.
            variable("LOCALAPPDATA")?.join("vBlub")
        } else if cfg!(target_os = "macos") {
            home()?.join("Library/Application Support/vBlub")
        } else {
            variable("XDG_DATA_HOME")
                .filter(|path| path.is_absolute())
                .or_else(|| Some(home()?.join(".local/share")))?
                .join("vblub")
        };
        folder.is_absolute().then_some(folder)
    }

    /// Where the machines are, or will be, if somebody chooses this folder for them.
    /// In one with other things, they get a folder of their own.
    pub fn place_in(folder: &Path) -> PathBuf {
        let is_library = |folder: &Path| folder.join("machines").is_dir();
        // The folder inside of a library
        if folder.file_name().is_some_and(|name| name == "machines")
            && let Some(library) = folder.parent().filter(|above| above.join("trash").is_dir())
        {
            return library.into();
        }
        // Systems leave hidden files of their own.
        let is_hidden = |entry: io::Result<fs::DirEntry>| {
            entry.is_ok_and(|entry| entry.file_name().to_string_lossy().starts_with('.'))
        };
        let is_empty = || fs::read_dir(folder).is_ok_and(|mut entries| entries.all(is_hidden));
        if is_library(folder) || is_empty() {
            return folder.into();
        }
        folder.join("vBlub")
    }

    /// Like [`Library::open`], but only if the folder is there. Otherwise a drive
    /// that is not connected would look like a library without machines.
    pub fn open_existing(folder: &Path) -> Result<Self, String> {
        if !folder.is_dir() && Self::usual_folder().as_deref() != Some(folder) {
            return Err(format!(
                "the folder of the machines, {}, is not there; maybe its drive is not connected",
                folder.display()
            ));
        }
        Self::open(folder)
    }

    /// Creates what is missing.
    pub fn open(folder: &Path) -> Result<Self, String> {
        let folder = std::path::absolute(folder).map_err(cannot("find", folder))?;
        fs::create_dir_all(&folder).map_err(cannot("create", &folder))?;
        let library = Self {
            folder,
            known: None,
            is_told: false,
        };
        // Deleted machines are still there, too.
        for name in ["machines", "trash"] {
            let path = library.folder.join(name);
            create_own(&path).map_err(library.cannot("create", &path))?;
            refuse_link(&path)?;
        }
        Ok(library)
    }

    /// What is made or changed with this library is the person's. None if this computer has
    /// no place for settings; then all machines are.
    pub fn knowing(self, known: Option<KnownMachines>) -> Self {
        Self {
            known,
            is_told: true,
            ..self
        }
    }

    /// Which machines are the person's, for those who let `vblub` open what a machine names.
    /// Fails if somebody forgot [`Library::knowing`], because that would allow everything.
    pub(crate) fn known(&self) -> Result<Option<&KnownMachines>, String> {
        match self.is_told {
            true => Ok(self.known.as_ref()),
            false => Err("nobody has said which machines are the person's".into()),
        }
    }

    /// Whether a machine may use what its settings name, and whether anybody may look there
    pub fn is_theirs(&self, folder: &Path) -> bool {
        let known = self.known.as_ref();
        known.is_none_or(|known| known.is_theirs(folder))
    }

    /// Whether the person agreed to this for the machine in this folder
    pub(crate) fn has_agreed_to(&self, folder: &Path, want: &Want) -> bool {
        self.known.as_ref().is_none_or(|known| {
            // If it fails, no machine is known.
            _ = known.begin(self);
            known.has_agreed_to(folder, want)
        })
    }

    /// Every change of a machine that could add something from this computer to it has to go
    /// through this: `write` makes the change, and `adds` is what comes with it.
    pub(crate) fn keep<T>(
        &self,
        entry: &Entry,
        adds: Vec<Want>,
        write: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        match &self.known {
            Some(known) => known.keep(self, entry, adds, write),
            None => write(),
        }
    }

    /// Also says if the reason is that all of this belongs to somebody else.
    fn cannot<'a>(&'a self, what: &'a str, path: &'a Path) -> impl Fn(io::Error) -> String + 'a {
        move |error| {
            let is_refused = error.kind() == io::ErrorKind::PermissionDenied;
            if is_refused && is_of_another_user(&self.folder) {
                return format!(
                    "the folder of the machines, {}, belongs to another user of this computer; \
                     choose one of your own",
                    self.folder.display()
                );
            }
            cannot(what, path)(error)
        }
    }

    /// The bytes that are free for machines, if this system says it
    pub fn free_space(&self) -> Option<u64> {
        import::free(&self.folder)
    }

    fn machines(&self) -> PathBuf {
        self.folder.join("machines")
    }

    /// Also makes sure that both folders are those of the library, for everybody who
    /// moves or deletes something in them.
    pub(crate) fn lock(&self) -> Result<LibraryLock, String> {
        self.refuse_links()?;
        let path = self.folder.join("library.lock");
        let mut options = File::options();
        let options = options.create(true).truncate(false).write(true);
        let file = files::open_plain(&path, options).map_err(self.cannot("create", &path))?;
        // Nobody holds it for long.
        match file.lock() {
            Err(error) if error.kind() != io::ErrorKind::Unsupported => {
                Err(cannot("lock", &path)(error))
            }
            _ => Ok(LibraryLock(file)),
        }
    }

    /// They can have changed since the library was opened.
    fn refuse_links(&self) -> Result<(), String> {
        refuse_link(&self.machines())?;
        refuse_link(&self.folder.join("trash"))
    }

    pub(crate) fn entry(&self, id: String) -> Entry {
        let folder = self.machines().join(&id);
        let settings = read_settings(&folder);
        // Nobody follows a link, see `read_settings`.
        let newer = settings.is_err() && refuse_link(&folder).is_ok();
        Entry {
            id,
            newer: newer.then(|| name_in_newer(&folder)).flatten(),
            folder,
            settings,
        }
    }

    /// All machines, also those with damaged settings and links, which nobody can
    /// use, in the order of their folders
    pub fn list(&self) -> Result<Vec<Entry>, String> {
        let folder = self.machines();
        let mut entries = Vec::new();
        for item in fs::read_dir(&folder).map_err(self.cannot("read", &folder))? {
            let item = item.map_err(cannot("read", &folder))?;
            // Systems leave files of their own everywhere, like .DS_Store.
            let name = item.file_name().into_string();
            if let Ok(id) = name
                && !id.starts_with('.')
                && (is_link(&item.path()) || item.path().is_dir())
            {
                entries.push(self.entry(id));
            }
        }
        entries.sort_by(|a, b| a.id.cmp(&b.id));
        Ok(entries)
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Finds a machine by the name of its folder.
    pub fn with_id(&self, id: &str) -> Result<Entry, String> {
        let mut entries = self.list()?.into_iter();
        let entry = entries.find(|entry| entry.id == id);
        entry.ok_or_else(|| format!("the machine {id} is gone"))
    }

    /// Finds a machine by its name or the name of its folder.
    pub fn find(&self, name: &str) -> Result<Entry, String> {
        let entries = self.list()?;
        let named = |entry: &&Entry| {
            let is_known = entry.settings.is_ok() || entry.newer.is_some();
            is_known && entry.name().to_lowercase() == name.to_lowercase()
        };
        let mut found = entries.iter().filter(named);
        match (found.next(), found.next()) {
            (Some(entry), None) => Ok(entry.clone()),
            (Some(one), Some(other)) => Err(format!(
                "several machines have the name {name:?}; use the names of their folders: {}, {}",
                one.id, other.id
            )),
            _ => {
                let entry = entries.into_iter().find(|entry| entry.id == name);
                entry.ok_or_else(|| format!("there is no machine {name:?}"))
            }
        }
    }

    /// The machines of a group in the order in which they start
    pub fn group(&self, name: &str) -> Result<Vec<Entry>, String> {
        let mut entries = self.list()?;
        entries.retain(
            |entry| matches!(&entry.settings, Ok(own) if !own.template && own.is_in_group(name)),
        );
        entries.sort_by_key(|entry| entry.settings.as_ref().ok().map(Settings::start_order));
        if entries.is_empty() {
            return Err(format!("there is no group {name:?}"));
        }
        Ok(entries)
    }

    /// Whether another machine has the name already
    fn check_name(&self, name: &str, own_id: Option<&str>) -> Result<(), String> {
        for entry in self.list()? {
            let is_taken = entry.id == name.to_lowercase()
                || matches!(&entry.settings, Ok(other)
                    if other.name.to_lowercase() == name.to_lowercase());
            if is_taken && Some(entry.id.as_str()) != own_id {
                return Err(format!("there is already a machine {name:?}"));
            }
        }
        Ok(())
    }

    /// Creates a machine that was never started. `disk_size` is in bytes.
    pub fn create(&self, settings: &Settings, disk_size: u64) -> Result<Entry, String> {
        self.create_empty(settings, disk_size, None)
    }

    /// The same for an assistant that may do this with it at most, if `made` is there
    pub(crate) fn create_empty(
        &self,
        settings: &Settings,
        disk_size: u64,
        made: Option<&Abilities>,
    ) -> Result<Entry, String> {
        self.create_with(settings, made, |folder| match settings.disk.file() {
            Some(file) => create_disk(folder, file, settings.disk, disk_size),
            None => Ok(()),
        })
    }

    /// Creates a machine whose disk is a copy of an image: a raw one, one in
    /// Apple's format, or a QCOW2 image without a base. The image is only read.
    /// `go_on` gets now and then how many bytes are copied and how many there are;
    /// if it returns false, nothing is created.
    pub fn create_from_image(
        &self,
        settings: &Settings,
        image: &Path,
        mut go_on: impl FnMut(u64, u64) -> bool,
    ) -> Result<Entry, String> {
        let file = settings
            .disk
            .file()
            .filter(|_| settings.disk == Disk::Fixed);
        let file = file.ok_or("the copy of an image is a disk of fixed size")?;
        self.create_with(settings, None, |folder| {
            import::copy(image, &folder.join(file), &mut go_on)
        })
    }

    /// Copies a firmware into the library, unless it is there, and returns the
    /// path of the copy. A machine with the file of a package would lose its
    /// firmware when a newer package replaces that one.
    pub fn keep_firmware(&self, file: &Path) -> Result<String, String> {
        let contents = files::read_file(file, MAX_ROM_FILE).map_err(cannot("read", file))?;
        let name = file.file_name().unwrap_or_default().to_string_lossy();
        let folder = self.folder.join("firmware");
        let _library = self.lock()?;
        fs::create_dir_all(&folder).map_err(cannot("create", &folder))?;
        // Other machines go on with other versions.
        for number in 1.. {
            let own = folder.join(match number {
                1 => name.to_string(),
                _ => format!("{name}-{number}"),
            });
            match files::read_file(&own, MAX_ROM_FILE) {
                Ok(known) if known == contents => return text(&own),
                Ok(_) => {}
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    let own = text(&own)?;
                    files::replace(&own, |file| file.write_all(&contents))?;
                    return Ok(own);
                }
                Err(error) => return Err(cannot("read", &own)(error)),
            }
        }
        unreachable!("there are enough numbers");
    }

    fn create_with(
        &self,
        settings: &Settings,
        made: Option<&Abilities>,
        create_disk: impl FnOnce(&Path) -> Result<(), String>,
    ) -> Result<Entry, String> {
        settings.check()?;
        if made.is_some() {
            self.check_room_for_assistant()?;
        }
        if settings.second_disk != Disk::None {
            return Err("a second disk can only be added later".into());
        }
        self.check_name(&settings.name, None)?;
        self.prepare_share(settings, None)?;
        let mut settings = settings.clone();
        self.choose_number(&mut settings, None)?;
        let (folder, lock) = self.create_unfinished()?;
        // Without the lock of the library, because a large disk takes long
        let result = create_disk(&folder)
            .and_then(|()| write_settings(&folder, &settings))
            .and_then(|()| self.finish(&folder, lock, &settings.name, made, true));
        result.inspect_err(|_| _ = destroy(&folder))
    }

    /// Only for a new one: others can be missing for now, and each start checks them.
    fn prepare_share(&self, new: &Settings, old: Option<&Settings>) -> Result<(), String> {
        match &new.shared_folder {
            Some(folder) if old.is_none_or(|old| old.shared_folder != new.shared_folder) => {
                let proposed = share::proposed_share();
                share::prepare(Path::new(folder), &self.folder, proposed.as_deref())
            }
            _ => Ok(()),
        }
    }

    /// Gives a machine a number in its network if it has none. `id` is None for a
    /// new one.
    fn choose_number(&self, settings: &mut Settings, id: Option<&str>) -> Result<(), String> {
        let Some(own) = &mut settings.shared_network else {
            return Ok(());
        };
        if own.number != 0 {
            return Ok(());
        }
        let others = self.list()?.into_iter();
        let others = others.filter(|other| Some(&*other.id) != id);
        let others: Vec<_> = others
            .filter_map(|other| other.settings.ok()?.shared_network)
            .collect();
        let find = |is_near: &dyn Fn(&SharedNetwork) -> bool| {
            let is_free = |number: &u8| {
                let has = |other: &SharedNetwork| other.number == *number && is_near(other);
                !others.iter().any(has)
            };
            (1..=MAX_NUMBER).find(is_free)
        };
        // Free everywhere, so that it can also change to another network
        let number = find(&|_| true).or_else(|| find(&|other| own.is_same(other)));
        own.number = number.unwrap_or(1);
        Ok(())
    }

    /// Puts the complete folder of a new machine in its place.
    fn finish(
        &self,
        folder: &Path,
        lock: Reserved,
        name: &str,
        made: Option<&Abilities>,
        is_theirs: bool,
    ) -> Result<Entry, String> {
        let _library = self.lock()?;
        self.check_name(name, None)?;
        if let Some(made) = made {
            // Again, because several can be made at the same time.
            self.check_room_for_assistant()?;
            // Before anybody sees the machine. Without the mark, it would not count.
            assistants::mark(folder, made)?;
        }
        // Windows does not move folders with open files.
        drop(lock);
        let place = free_place(&self.machines(), id_for(name));
        if let Some(known) = self.known.as_ref().filter(|_| is_theirs) {
            // Otherwise, there is a question that nobody needs, but also a machine.
            _ = known.add_for(self, folder, &place);
        }
        rename(folder, &place)?;
        let id = place.file_name().unwrap_or_default().to_string_lossy();
        Ok(self.entry(id.into()))
    }

    /// Creates a machine with the disks and settings that another one has now.
    /// It gets no forwarded ports, reaches none of this computer, is open to no
    /// network and belongs to no group.
    ///
    /// Its network card gets another address, unless `keeps_address`. Systems see
    /// a new card then, and somebody has to set the network up there. But machines
    /// with the same address disturb each other in one network.
    ///
    /// A linked clone freezes the disks of the other machine; one of fixed size
    /// becomes a growing one.
    pub fn clone_machine(
        &self,
        entry: &Entry,
        name: &str,
        kind: CloneKind,
        keeps_address: bool,
    ) -> Result<Entry, String> {
        self.clone_for(entry, name, kind, keeps_address, None)
    }

    /// The same for an assistant that may do this with it at most, if `made` is there
    pub(crate) fn clone_for(
        &self,
        entry: &Entry,
        name: &str,
        kind: CloneKind,
        keeps_address: bool,
        made: Option<&Abilities>,
    ) -> Result<Entry, String> {
        if made.is_some() {
            self.check_room_for_assistant()?;
        }
        let mut claim = refuse_state(self.claim_any(entry)?)?;
        // What the other one names is in the copy, too.
        let is_theirs = self.is_theirs(&entry.folder);
        let new_address = (!keeps_address).then(MacAddress::random);
        let new_settings = |old: &Settings| Settings {
            name: name.into(),
            locked: false,
            template: false,
            discards_changes: false,
            mac_address: new_address.unwrap_or(old.mac_address),
            // A port leads to one machine, and so does a number.
            forwards: vec![],
            reach: vec![],
            open_to: None,
            // Whoever makes a copy may not think of these.
            real_disk: None,
            shared_folder: None,
            shared_network: old
                .shared_network
                .as_ref()
                .map(|network| SharedNetwork::new(&*network.name)),
            group: None,
            ..old.clone()
        };
        new_settings(&claim.settings).check()?;
        self.check_name(name, None)?;
        if kind == CloneKind::Linked {
            let disks = [claim.settings.disk, claim.settings.second_disk];
            if claim.settings.locked && disks.contains(&Disk::Fixed) {
                return Err(LOCKED.into());
            }
            for is_second in [false, true] {
                self.freeze(entry, &mut claim, is_second)?;
            }
        }
        let mut settings = new_settings(&claim.settings);
        self.choose_number(&mut settings, None)?;
        let (folder, lock) = self.create_unfinished()?;
        // Without the lock of the library, because copying takes long
        let result = copy_contents(&claim, &folder, kind)
            .and_then(|()| write_settings(&folder, &settings))
            .and_then(|()| self.finish(&folder, lock, name, made, is_theirs));
        result.inspect_err(|_| _ = destroy(&folder))
    }

    pub(crate) fn freeze(
        &self,
        entry: &Entry,
        claim: &mut Claim,
        is_second: bool,
    ) -> Result<(), String> {
        if claim.settings.disk_at(is_second) == Disk::Fixed
            && let Some(file) = Disk::Growing.file_at(is_second)
            && files::is_there(&entry.folder.join(file))
        {
            // The disk needs the name now. Only a manager that was killed while
            // it removed another disk can have left this.
            self.trash_disk(entry, file)?;
        }
        layers::freeze(claim, is_second).map_err(|problem| {
            match layers::recover(&claim.folder, &claim.settings) {
                Ok(()) => problem,
                Err(other) => format!("{problem}; {other}"),
            }
        })
    }

    /// Copies everything that a machine shares with others into its own disks.
    pub fn detach(&self, entry: &Entry) -> Result<(), String> {
        let claim = self.claim_disks(entry)?;
        let mut is_linked = false;
        for disk in claim.settings.disk_files() {
            if !layers::below(&entry.folder, disk)?.is_empty() {
                is_linked = true;
                images::detach(&entry.folder.join(disk))?;
            }
        }
        if !is_linked {
            return Err("the disks of the machine are not linked to anything".into());
        }
        let library = self.lock()?;
        self.trash_unused_layers(&library, &entry.id, &claim.folder, &claim.settings)
    }

    /// Moves layers to the trash that no disk of the machine needs any more.
    fn trash_unused_layers(
        &self,
        _: &LibraryLock,
        id: &str,
        folder: &Path,
        settings: &Settings,
    ) -> Result<(), String> {
        let unused = layers::unused(folder, settings)?;
        if unused.is_empty() {
            return Ok(());
        }
        for layer in &unused {
            let place = free_place(&self.folder.join("trash"), format!("{id}.{layer}"));
            layers::remove_number(&folder.join(layer))?;
            rename(&folder.join(layer), &place)?;
        }
        layers::forget(folder, &unused)
    }

    /// A folder for a new machine, and the lock that says that somebody still
    /// works on it
    fn create_unfinished(&self) -> Result<(PathBuf, Reserved), String> {
        let _library = self.lock()?;
        let folder = self.machines();
        for item in fs::read_dir(&folder).map_err(cannot("read", &folder))? {
            let path = item.map_err(cannot("read", &folder))?.path();
            let name = path.file_name().unwrap_or_default();
            if name.to_string_lossy().starts_with(UNFINISHED)
                && !is_link(&path)
                && files::reserve_at_once(&text(&path.join(SETTINGS))?).is_ok()
            {
                // Its manager was killed. No guest ever used what is there.
                destroy(&path).map_err(cannot("remove", &path))?;
            }
        }
        let folder = free_place(&folder, UNFINISHED);
        fs::create_dir(&folder).map_err(cannot("create", &folder))?;
        let lock = files::reserve(&text(&folder.join(SETTINGS))?)?;
        run::create(&folder)?;
        Ok((folder, lock))
    }

    pub fn condition(&self, entry: &Entry) -> Result<Condition, String> {
        let _library = self.lock()?;
        Ok(condition_of(entry))
    }

    /// Of many at once, which costs others less time
    pub(crate) fn conditions(&self, entries: &[Entry]) -> Result<Vec<Condition>, String> {
        let _library = self.lock()?;
        Ok(entries.iter().map(condition_of).collect())
    }

    /// The right to run a machine. Fails while anybody else has it, and for
    /// templates.
    pub fn claim(&self, entry: &Entry) -> Result<Claim, String> {
        let claim = self.claim_any(entry)?;
        if claim.settings.template {
            return Err(TEMPLATE.into());
        }
        Ok(claim)
    }

    /// Also for templates
    fn claim_any(&self, entry: &Entry) -> Result<Claim, String> {
        let library = self.lock()?;
        let lock = claim_folder(&entry.folder)?;
        // Not those of the entry, which can be old
        let settings = read_settings(&entry.folder)?;
        for disk in settings.disk_files() {
            let path = entry.folder.join(disk);
            // The guest would write into whatever file it leads to.
            if path.symlink_metadata().is_ok_and(|disk| disk.is_symlink()) {
                return Err(format!(
                    "{} is a link; the disk itself must be there",
                    path.display()
                ));
            }
            // A manager that was killed can have left half of a compact copy,
            // which can be large.
            let half = PathBuf::from(files::new_file(&text(&entry.folder.join(disk))?));
            match files::remove(&half) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(cannot("remove", &half)(error));
                }
                _ => {}
            }
        }
        layers::recover(&entry.folder, &settings)?;
        let settings = self.finish_going_back(&library, entry, settings)?;
        snapshots::clean(&entry.folder)?;
        layers::check(&entry.folder, &settings)?;
        let discarded = discard::discard(&entry.folder, &settings)?;
        self.trash_unused_layers(&library, &entry.id, &entry.folder, &settings)?;
        Ok(Claim {
            folder: entry.folder.clone(),
            settings,
            discarded,
            starts_from: StartFrom::Usual,
            is_theirs: self.is_theirs(&entry.folder),
            known: self.known.clone(),
            is_for_assistant: false,
            computer: Arc::new(ThisComputer {
                known: self.known.clone(),
            }),
            patience: Patience::default(),
            usb: Arc::new(ThisUsbComputer::new()),
            _lock: lock,
        })
    }

    /// Changes the settings of a machine that is off. A saved one can only get
    /// another name, group, system and lock, because it could not continue
    /// otherwise. Locked settings can change together with the lock.
    pub fn change(&self, entry: &Entry, new: &Settings) -> Result<(), String> {
        self.change_from(entry, None, new)
    }

    /// The same. With the settings `before`, it fails if they are others meanwhile.
    pub(crate) fn change_from(
        &self,
        entry: &Entry,
        before: Option<&Settings>,
        new: &Settings,
    ) -> Result<(), String> {
        new.check()?;
        let adds = elsewhere::names_in(self, new);
        self.keep(entry, adds, || self.change_now(entry, before, new))
    }

    fn change_now(
        &self,
        entry: &Entry,
        before: Option<&Settings>,
        new: &Settings,
    ) -> Result<(), String> {
        self.prepare_share(new, entry.settings.as_ref().ok())?;
        let _library = self.lock()?;
        let mut new = new.clone();
        self.choose_number(&mut new, Some(&entry.id))?;
        let new = &new;
        let _claim = claim_folder(&entry.folder)?;
        let old = read_settings(&entry.folder)?;
        if before.is_some_and(|before| *before != old) {
            return Err("somebody else has just changed the settings; look at them again".into());
        }
        if (new.disk, new.second_disk) != (old.disk, old.second_disk) {
            return Err("the disks cannot be changed in this way".into());
        }
        if new.discards_changes != old.discards_changes {
            return Err("whether changes are discarded cannot be changed in this way".into());
        }
        if old.locked && new.locked && *new != old {
            return Err(LOCKED.into());
        }
        if old.template && new.template && *new != old {
            return Err(TEMPLATE.into());
        }
        let renamed = Settings {
            name: new.name.clone(),
            system: new.system,
            locked: new.locked,
            group: new.group.clone(),
            ..old
        };
        if *new != renamed && files::is_there(&entry.folder.join(STATE)) {
            return Err(
                "the machine is saved and can only continue with the settings that it has; \
                 start it and switch it off first"
                    .into(),
            );
        }
        self.check_name(&new.name, Some(&entry.id))?;
        write_settings(&entry.folder, new)
    }

    /// Makes a template of a machine, or a machine again. A template belongs to
    /// no group.
    pub fn set_template(&self, entry: &Entry, template: bool) -> Result<(), String> {
        let mut settings = read_settings(&entry.folder)?;
        if template {
            settings.group = None;
        }
        let was_template = std::mem::replace(&mut settings.template, template);
        // What assistants may do with one is not meant for the other. First, because
        // nobody may use it with the wrong ones if the rest fails.
        if template != was_template {
            assistants::forget(&entry.folder)?;
        }
        self.change(entry, &settings)?;
        // It never runs, and clones do not get it.
        if template {
            viewers::forget(&entry.folder)?;
        }
        Ok(())
    }

    /// The right to change the disks of a machine
    pub(crate) fn claim_disks(&self, entry: &Entry) -> Result<Claim, String> {
        let claim = refuse_state(self.claim(entry)?)?;
        if claim.settings.discards_changes {
            return Err(DISCARDS.into());
        }
        Ok(claim)
    }

    /// Makes the files of growing disks as small as possible. Returns how many
    /// bytes they had and have.
    pub fn compact(&self, entry: &Entry) -> Result<(u64, u64), String> {
        let claim = self.claim_disks(entry)?;
        let disks = [claim.settings.disk, claim.settings.second_disk];
        if disks == [Disk::None; 2] {
            return Err("the machine has no disk".into());
        }
        if !disks.contains(&Disk::Growing) {
            return Err("a disk of fixed size always takes all of its space".into());
        }
        let [first, second] = disks.map(|disk| disk == Disk::Growing);
        let files = [
            first.then(|| Disk::Growing.file()),
            second.then(|| Disk::Growing.second_file()),
        ];
        let mut sum = (0, 0);
        for file in files.into_iter().flatten().flatten() {
            let (old, new) = images::compact(&entry.folder.join(file))?;
            sum = (sum.0 + old, sum.1 + new);
        }
        Ok(sum)
    }

    /// Adds empty space at the end of a disk. Snapshots keep the old size.
    /// `size` is in bytes.
    pub fn enlarge_disk(&self, entry: &Entry, is_second: bool, size: u64) -> Result<(), String> {
        let claim = self.claim_disks(entry)?;
        if claim.settings.locked {
            return Err(LOCKED.into());
        }
        let disk = claim.settings.disk_at(is_second);
        let file = disk.file_at(is_second);
        let file = file.ok_or("the machine does not have this disk")?;
        images::enlarge(&claim.folder.join(file), disk == Disk::Growing, size)
    }

    /// The bytes that the guest sees on both disks, as far as somebody can read
    /// them now
    pub fn disk_sizes(&self, entry: &Entry) -> [Option<u64>; 2] {
        [false, true].map(|is_second| {
            let disk = entry.settings.as_ref().ok()?.disk_at(is_second);
            let path = entry.folder.join(disk.file_at(is_second)?);
            images::size(&path, disk == Disk::Growing).ok()
        })
    }

    /// Gives a machine an empty hard disk, the second one if it has a first one.
    /// `size` is in bytes.
    pub fn add_disk(&self, entry: &Entry, disk: Disk, size: u64) -> Result<(), String> {
        let mut claim = self.claim_disks(entry)?;
        let mut settings = claim.settings.clone();
        if settings.locked {
            return Err(LOCKED.into());
        }
        let file = if settings.disk == Disk::None {
            settings.disk = disk;
            disk.file()
        } else if settings.second_disk == Disk::None {
            settings.second_disk = disk;
            disk.second_file()
        } else {
            return Err("the machine has two hard disks already".into());
        };
        let file = file.ok_or("a new disk must be growing or fixed")?;
        // A manager that was killed can have left one that was never used, or
        // one that was just removed.
        if files::is_there(&entry.folder.join(file)) {
            self.trash_disk(entry, file)?;
        }
        create_disk(&entry.folder, file, disk, size)
            .inspect_err(|_| _ = fs::remove_file(entry.folder.join(file)))?;
        claim.change(settings)
    }

    /// Moves the second hard disk to the trash. Returns its new place.
    pub fn remove_second_disk(&self, entry: &Entry) -> Result<PathBuf, String> {
        let mut claim = self.claim_disks(entry)?;
        if claim.settings.locked {
            return Err(LOCKED.into());
        }
        let file = claim.settings.second_disk.second_file();
        let file = file.ok_or("the machine has no second hard disk")?;
        // First, because the machine could not start without the file.
        claim.change(Settings {
            second_disk: Disk::None,
            ..claim.settings.clone()
        })?;
        self.trash_disk(entry, file)
    }

    /// With all layers that the disk needs, because it is worth nothing without
    /// them
    fn trash_disk(&self, entry: &Entry, file: &str) -> Result<PathBuf, String> {
        let library = self.lock()?;
        let trash = self.folder.join("trash");
        let old = entry.folder.join(file);
        // What a killed manager left may not even be an image.
        let layers = layers::below(&entry.folder, file).unwrap_or_default();
        if layers.is_empty() {
            let place = free_place(&trash, format!("{}.{file}", entry.id));
            rename(&old, &place)?;
            return Ok(place);
        }
        let name = file.split('.').next().unwrap_or(file);
        let place = free_place(&trash, format!("{}.{name}", entry.id));
        fs::create_dir(&place).map_err(cannot("create", &place))?;
        layers::share_layers(&entry.folder, &layers, &place)?;
        rename(&old, &place.join(file))?;
        // They have a name in the trash now.
        let settings = read_settings(&entry.folder)?;
        layers::remove_shared(&entry.folder, &settings, &place)?;
        drop(library);
        Ok(place)
    }

    /// Only for the message: locking the library and the machine refuses it, too.
    fn refuse_to_delete_elsewhere(&self, entry: &Entry) -> Result<(), String> {
        self.refuse_links()
            .and_then(|()| refuse_link(&entry.folder))
            .map_err(nothing_deleted)
    }

    /// Moves a machine to the trash. Returns its new place. Refuses it if versions of the
    /// owner's files are only there, see [`Entry::rescued`].
    pub fn delete(&self, entry: &Entry) -> Result<PathBuf, String> {
        self.move_to_trash(entry, Entry::refuse_with_rescued)
    }

    /// The same if the person knows that
    pub fn delete_with_rescued(&self, entry: &Entry) -> Result<PathBuf, String> {
        self.move_to_trash(entry, |_| Ok(()))
    }

    fn move_to_trash(
        &self,
        entry: &Entry,
        check: impl Fn(&Entry) -> Result<(), String>,
    ) -> Result<PathBuf, String> {
        self.refuse_to_delete_elsewhere(entry)?;
        let _library = self.lock()?;
        // Also works if the settings are damaged. Windows does not move folders
        // with open files, but nobody can start the machine without the lock of
        // the library.
        let trash = self.folder.join("trash");
        drop(lock_folder(&entry.folder, files::reserve)?);
        // Now no process can put anything there any more.
        check(entry)?;
        if read_settings(&entry.folder).is_ok_and(|settings| settings.locked) {
            return Err(LOCKED.into());
        }
        // The trash gets no password, and what comes back is off for assistants.
        viewers::forget(&entry.folder)?;
        assistants::forget(&entry.folder)?;
        let place = free_place(&trash, &entry.id);
        rename(&entry.folder, &place)?;
        Ok(place)
    }

    /// Moves the saved state to the trash, so that the machine starts from its
    /// disk. Returns the new place.
    pub fn discard_state(&self, entry: &Entry) -> Result<PathBuf, String> {
        self.refuse_to_delete_elsewhere(entry)?;
        let _library = self.lock()?;
        let _claim = claim_folder(&entry.folder)?;
        let state = entry.folder.join(STATE);
        if !files::is_there(&state) {
            return Err("the machine is not saved".into());
        }
        let place = free_place(&self.folder.join("trash"), format!("{}.state", entry.id));
        rename(&state, &place)?;
        // Nothing else needs it, and the next start would replace it.
        real_disks::throw_away(&entry.folder)?;
        Ok(place)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Whoever kept it waited for ever, or filled the memory.
    #[cfg(unix)]
    #[test]
    fn firmware_without_an_end_is_not_kept() {
        let name = format!("vblub-firmware-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        fs::create_dir(&folder).unwrap();
        let library = Library::open(&folder.join("library")).unwrap();
        let [large, pipe] = ["large", "pipe"].map(|name| folder.join(name));
        let file = File::create(&large).unwrap();
        file.set_len(MAX_ROM_FILE + 1).unwrap();
        let made = std::process::Command::new("mkfifo").arg(&pipe).status();
        assert!(made.unwrap().success());
        let (answer, answers) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for file in [large, pipe] {
                answer.send(library.keep_firmware(&file)).unwrap();
            }
        });
        let patience = std::time::Duration::from_secs(20);
        let [large, pipe] = [(); 2].map(|()| answers.recv_timeout(patience));
        fs::remove_dir_all(&folder).unwrap();
        assert!(large.unwrap().unwrap_err().contains("is longer than"));
        assert!(pipe.unwrap().unwrap_err().contains("not an ordinary file"));
    }

    #[test]
    fn less_space_than_the_disk_is_told() {
        let told = |size, is_growing, free| space_warning(size, is_growing, free);
        assert_eq!(told(40, true, None), None);
        assert_eq!(told(40, true, Some(40 << 30)), None);
        let warning = told(40, true, Some((40 << 30) - 1)).unwrap();
        assert!(warning.starts_with("Only 39 GB are free") && warning.contains("cannot fill"));
        let warning = told(MAX_DISK_SIZE, false, Some(0)).unwrap();
        assert!(warning.starts_with("Only 0 GB are free") && warning.contains("not enough"));
    }

    #[test]
    #[cfg(unix)]
    fn reasons_say_more_than_the_system() {
        use std::io::ErrorKind::{FileTooLarge, NotFound, PermissionDenied};
        let text = |kind: io::ErrorKind| cannot("create", Path::new("/x"))(kind.into());
        assert!(text(FileTooLarge).contains("FAT") && !text(NotFound).contains("FAT"));

        // This folder belongs to the administrator.
        let library = |folder| Library {
            folder,
            known: None,
            is_told: false,
        };
        let other = library("/".into());
        let text = |library: &Library, kind: io::ErrorKind| {
            library.cannot("read", Path::new("/machines"))(kind.into())
        };
        let is_other = is_of_another_user(&other.folder);
        assert_eq!(is_other, !vblub_control::local::is_own(0));
        let is_told = |text: String| text.contains("belongs to another user");
        assert_eq!(is_told(text(&other, PermissionDenied)), is_other);
        assert!(!is_told(text(&other, NotFound)));
        let folder = std::env::current_exe().unwrap().parent().unwrap().into();
        assert!(!is_told(text(&library(folder), PermissionDenied)));
    }
}
