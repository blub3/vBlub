//! A folder of the host's disk.
//!
//! Three rules keep the guest inside of it:
//! - The guest says numbers and names that it got from here. Only names that the
//!   host itself told are opened.
//! - Every step opens one name in a folder that is already open, and never
//!   follows a link. So nothing changes when somebody moves the folders above.
//! - What a number means is a certain file, not a name. When something else has
//!   taken its place, the number means nothing any more.
//!
//! It is read-only until somebody calls [`DiskFolder::allow_writing`]. The rules for
//! that are in `writing.rs`.

#[cfg(unix)]
use crate::folder::Change;
use crate::{
    double::{self, Finder},
    folder::{
        ABOVE_ROOT, Entry, Error, Folder, Id, Info, Kind, OpenPart, Part, ROOT, Result, Space,
    },
    names,
};
use cap_fs_ext::{DirExt, FollowSymlinks, MetadataExt, OpenOptionsFollowExt, OpenOptionsSyncExt};
use cap_std::{
    ambient_authority,
    fs::{Dir, Metadata, OpenOptions},
};
#[cfg(unix)]
use std::sync::atomic::AtomicBool;
use std::{
    collections::BTreeMap,
    ffi::{OsStr, OsString},
    fs::{self, File},
    io::{self, Read, Seek, SeekFrom},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard, PoisonError},
    time::{Duration, SystemTime},
};

#[cfg(unix)]
mod calls;
#[cfg(unix)]
mod kept;
#[cfg(unix)]
mod writing;

/// Files and folders that one folder shows
const MAX_CHILDREN: usize = 10_000;
/// Names that are read for that, with the hidden ones
const MAX_NAMES: usize = 100_000;
/// Folders inside of each other
const MAX_DEPTH: usize = 32;
/// Files and folders that have a number at the same time
const MAX_NODES: usize = 100_000;

/// A folder that changed so shortly before it was read can have changed again
/// without a new time: some systems count in steps of two seconds.
const SETTLED: Duration = Duration::from_secs(2);

/// Type and creator of files with these endings, so that old Macs open them
/// with a double click
#[rustfmt::skip]
const TYPES: [(&str, &[u8; 8]); 19] = [
    ("aif", b"AIFFTVOD"), ("aiff", b"AIFFTVOD"), ("gif", b"GIFfogle"), ("hqx", b"TEXTSITx"),
    ("htm", b"TEXTMSIE"), ("html", b"TEXTMSIE"), ("img", b"rohdddsk"), ("jpeg", b"JPEGogle"),
    ("jpg", b"JPEGogle"), ("mov", b"MooVTVOD"), ("mp3", b"MPG3TVOD"), ("pdf", b"PDF CARO"),
    ("png", b"PNGfogle"), ("sit", b"SIT!SITx"), ("smi", b"APPLoneb"), ("tif", b"TIFFogle"),
    ("tiff", b"TIFFogle"), ("txt", b"TEXTttxt"), ("zip", b"ZIP SITx"),
];
/// What Mac OS 9 shows as a plain document
const UNKNOWN: [u8; 8] = *b"????????";

/// The system's own folders. Nobody means to share them.
#[cfg(target_os = "macos")]
const SYSTEM: &[&str] = &[
    "/Library",
    "/System",
    "/bin",
    "/dev",
    "/private/etc",
    "/sbin",
    "/usr",
];
#[cfg(all(unix, not(target_os = "macos")))]
const SYSTEM: &[&str] = &[
    "/bin", "/boot", "/dev", "/etc", "/lib", "/lib64", "/proc", "/sbin", "/sys", "/usr",
];
#[cfg(not(unix))]
const SYSTEM: &[&str] = &[
    "C:\\Program Files",
    "C:\\Program Files (x86)",
    "C:\\ProgramData",
    "C:\\Windows",
];

/// Folders in somebody's home that belong to programs, in small letters
#[cfg(target_os = "macos")]
const PRIVATE: &[&str] = &["library"];
#[cfg(windows)]
const PRIVATE: &[&str] = &["appdata"];
/// Their names start with a dot.
#[cfg(not(any(target_os = "macos", windows)))]
const PRIVATE: &[&str] = &[];

/// Which file something is, whatever its name
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Identity {
    device: u64,
    number: u64,
    /// Linux gives the number of a deleted file to a new one, but not its time.
    /// Elsewhere numbers stay unique, and macOS lets programs change the time.
    created: Option<SystemTime>,
}

impl Identity {
    fn of(metadata: &Metadata) -> Self {
        let created = metadata
            .created()
            .ok()
            .filter(|_| cfg!(target_os = "linux"));
        #[cfg(all(test, unix))]
        let created = created.filter(|_| calls::trouble::knows_birth());
        Self {
            device: metadata.dev(),
            number: metadata.ino(),
            created: created.map(|time| time.into_std()),
        }
    }

    fn is_same(&self, other: &Self) -> bool {
        // Not every way to ask knows the time.
        let times = self.created.zip(other.created);
        (self.device, self.number) == (other.device, other.number)
            && times.is_none_or(|(one, other)| one == other)
    }

    /// Whether nothing else can ever have the same one. Not every disk knows the time.
    #[cfg(unix)]
    fn is_certain(&self) -> bool {
        cfg!(target_os = "macos") || self.created.is_some()
    }
}

/// What the guest may see. Links, pipes and devices are not here.
#[derive(Clone, Copy, Debug)]
struct Found {
    is_folder: bool,
    identity: Identity,
}

impl Found {
    fn of(metadata: &Metadata) -> Option<Self> {
        let is_folder = metadata.is_dir();
        (is_folder || metadata.is_file()).then(|| Self {
            is_folder,
            identity: Identity::of(metadata),
        })
    }

    fn is_same(&self, other: &Self) -> bool {
        self.is_folder == other.is_folder && self.identity.is_same(&other.identity)
    }
}

/// What a folder has in it, and when the folder had changed last
struct Listing {
    modified: Option<SystemTime>,
    /// By the names' keys
    children: BTreeMap<Vec<u8>, Id>,
}

struct Node {
    parent: Id,
    /// The host's name for it
    host: OsString,
    /// The guest's
    name: Vec<u8>,
    found: Found,
    listing: Option<Listing>,
    /// How many children it had, and when it had changed last
    count: Option<(SystemTime, usize)>,
    /// What the guest said about flags and places, and nobody keeps for good
    #[cfg(unix)]
    said: Option<Finder>,
}

impl Node {
    fn new(parent: Id, host: OsString, name: Vec<u8>, found: Found) -> Self {
        Self {
            parent,
            host,
            name,
            found,
            listing: None,
            count: None,
            #[cfg(unix)]
            said: None,
        }
    }
}

/// Files that are open for writing need the folder when they are closed.
pub struct DiskFolder(Arc<Mutex<Disk>>);

struct Disk {
    root: Dir,
    nodes: BTreeMap<Id, Node>,
    next: u32,
    max_nodes: usize,
    /// None: read-only
    #[cfg(unix)]
    writing: Option<writing::Writing>,
    /// Versions of the owner that did not get back to their place
    #[cfg(unix)]
    held: Option<Arc<writing::Holding>>,
    #[cfg(unix)]
    copies: Arc<writing::OnlyCopies>,
    /// Whoever comes next to the disk has to end the guest's writing first.
    #[cfg(unix)]
    shall_end: Arc<AtomicBool>,
}

/// Why a guest cannot write into a folder
#[derive(Debug)]
pub enum NoWriting {
    /// Two files cannot change places there in one step, or a change of a file does not
    /// show for certain, such as on FAT and on network disks, or this system cannot do
    /// it at all. Then nothing would protect the owner's files.
    Unsafe,
    /// The folder for old versions has something else in its place, or far too much
    /// in it.
    NoKeeping,
    /// Others on this computer can open the folder for old versions, or have made it.
    NotPrivate,
    Failed(io::Error),
}

impl std::fmt::Display for NoWriting {
    fn fmt(&self, to: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Unsafe => to.write_str(
                "this disk or system cannot exchange two files in one step, or does not show \
                 every change of a file at once, so your files would not be safe",
            ),
            Self::NoKeeping => {
                to.write_str("old versions of your files cannot be kept in its folder .vblub-kept")
            }
            Self::NotPrivate => to.write_str(
                "others on this computer can open its folder .vblub-kept, where old versions of \
                 your files would be kept",
            ),
            Self::Failed(error) => error.fmt(to),
        }
    }
}

impl std::error::Error for NoWriting {}

/// What the owner should hear, because the guest cannot learn it. Names of the host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// Somebody changed a file while the guest wrote it. The owner's version stayed,
    /// and the guest's is beside it with this name.
    Beside { file: OsString, guests: OsString },
    /// The same, but the guest's version is only among the kept files.
    OnlyKept { file: OsString },
    /// The folder for old versions was moved away while the guest wrote this file. The
    /// owner's version stayed, and the guest heard that it could not save. What it wrote
    /// went with that folder.
    KeptMoved { file: OsString },
    /// Somebody has changed an old version after it was put away, such as a program that
    /// had the file open. What it writes is only there. The path is from the shared
    /// folder on.
    OldChanged { kept: PathBuf },
    /// Somebody cleaned up the old versions while the guest saved this file, and the
    /// owner's version is being written again, which can take long. Until then only this
    /// process has it. Nothing to tell the owner yet: [`Notice::Returned`] or
    /// [`Notice::Homeless`] follows.
    Returning { file: OsString },
    /// That worked.
    Returned { file: OsString },
    /// Somebody cleaned up the old versions while the guest saved this file, and the
    /// owner's version could not be written again. Only this process has it now. It goes on
    /// trying, and the guest can only read from now on.
    Homeless {
        file: OsString,
        /// There was no room. Otherwise something else was in the way.
        is_full: bool,
    },
    /// It has no way back yet, but is in the spare folder now, with this name.
    Copied { file: OsString, copy: OsString },
    /// It is back in its place. The one in the spare folder is not needed any more.
    CameBack {
        file: OsString,
        copy: Option<OsString>,
    },
}

/// What is in the folder for old versions
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct KeptFiles {
    pub files: usize,
    /// As the limit counts them: small files and folders need some room, too
    pub bytes: u64,
}

/// Why guests cannot write on this system, whatever its sandbox allows: nobody has tried it
/// there. This is the only list. The program and the page ask here; the tests of
/// [`DiskFolder::allow_writing`] do not, so that they can run there before.
pub fn untried_writing() -> Option<&'static str> {
    untried_writing_on(std::env::consts::OS)
}

/// The same for a system with a name of [`std::env::consts::OS`]
pub fn untried_writing_on(system: &str) -> Option<&'static str> {
    match system {
        "linux" => None,
        "macos" => Some("vBlub was not tried enough on macOS yet to let it change your files"),
        "windows" => Some("vBlub was not tried enough on Windows yet to let it change your files"),
        _ => Some("vBlub was not tried enough on this system yet to let it change your files"),
    }
}

/// The most of [`KeptFiles::bytes`]
pub const MAX_KEPT: u64 = 10_000_000_000;

/// Why a folder cannot be shared
#[derive(Debug)]
pub enum Refusal {
    /// It would show too much: a whole disk, somebody's whole home, a folder of
    /// the system or of other programs, a hidden one, or one of vBlub's own.
    TooMuch,
    NotAFolder,
    Failed(io::Error),
}

impl std::fmt::Display for Refusal {
    fn fmt(&self, to: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::TooMuch => to.write_str(
                "it holds more than a guest should see: choose a folder of its own for this",
            ),
            Self::NotAFolder => to.write_str("it is not a folder"),
            Self::Failed(error) => error.fmt(to),
        }
    }
}

impl std::error::Error for Refusal {}

/// For comparing: most systems take names that differ in capitals for the same.
fn fold(path: &Path) -> PathBuf {
    if cfg!(target_os = "linux") {
        path.into()
    } else {
        path.to_string_lossy().to_lowercase().into()
    }
}

/// Whether a guest may see a folder. `own` are vBlub's folders: neither they nor
/// what is around them can be shared. All paths are without links.
fn may_share(folder: &Path, home: Option<&Path>, own: &[PathBuf]) -> bool {
    let folder = &fold(folder);
    let home = home.map(fold);
    let is_in = |system: &&str| {
        // Some are links themselves, and Windows writes such paths differently.
        let real = fs::canonicalize(system).unwrap_or_default();
        let real = Some(fold(&real)).filter(|real| real.parent().is_some());
        folder.starts_with(fold(Path::new(system)))
            || real.is_some_and(|system| folder.starts_with(system))
    };
    let is_system = || SYSTEM.iter().any(is_in);
    let holds_home = || home.as_ref().is_some_and(|home| home.starts_with(folder));
    // Programs keep passwords and keys there.
    let is_private = || {
        let below = home
            .as_ref()
            .and_then(|home| folder.strip_prefix(home).ok());
        below.is_some_and(|below| PRIVATE.iter().any(|name| below.starts_with(name)))
    };
    // Neither is a folder shared that would not be shown inside of another.
    let is_hidden = || folder.iter().any(names::is_hidden);
    let touches = |own: &PathBuf| {
        let own = fold(own);
        own.starts_with(folder) || folder.starts_with(own)
    };
    folder.parent().is_some()
        && !is_system()
        && !holds_home()
        && !is_private()
        && !is_hidden()
        && !own.iter().any(touches)
}

impl DiskFolder {
    /// Whether a guest may see a folder. The answer is its path without links. `own` are
    /// the folders of vBlub itself, with its disks and settings.
    pub fn check(path: &Path, own: &[&Path]) -> std::result::Result<PathBuf, Refusal> {
        let path = fs::canonicalize(path).map_err(Refusal::Failed)?;
        // What does not exist holds nothing.
        let real = |path: &Path| fs::canonicalize(path).ok();
        let own: Vec<_> = own.iter().copied().filter_map(real).collect();
        let home = std::env::home_dir().and_then(|home| real(&home));
        if !may_share(&path, home.as_deref(), &own) {
            return Err(Refusal::TooMuch);
        }
        if !path.is_dir() {
            return Err(Refusal::NotAFolder);
        }
        Ok(path)
    }

    /// Opens a folder after [`Self::check`].
    pub fn open(path: &Path, own: &[&Path]) -> std::result::Result<Self, Refusal> {
        let path = Self::check(path, own)?;
        let root = Dir::open_ambient_dir(&path, ambient_authority()).map_err(Refusal::Failed)?;
        let metadata = root.dir_metadata().map_err(Refusal::Failed)?;
        let host = path.file_name().unwrap_or_default().to_owned();
        let found = Found::of(&metadata).ok_or(Refusal::NotAFolder)?;
        let name = names::volume_name(&host);
        let node = Node::new(ABOVE_ROOT, host, name, found);
        Ok(Self(Arc::new(Mutex::new(Disk {
            root,
            nodes: BTreeMap::from([(ROOT, node)]),
            // The numbers up to 16 are for the system.
            next: 17,
            max_nodes: MAX_NODES,
            #[cfg(unix)]
            writing: None,
            #[cfg(unix)]
            held: None,
            #[cfg(unix)]
            copies: Arc::default(),
            #[cfg(unix)]
            shall_end: Arc::default(),
        }))))
    }

    /// Lets the guest write, if the disk can do what protects the owner's files.
    /// `machine` is its name for people. `spare` is a folder that belongs to it alone, for
    /// versions of the owner that have no way back. `notice` must not take time.
    pub fn allow_writing(
        &mut self,
        machine: &str,
        spare: Option<&Path>,
        notice: Box<dyn Fn(Notice) + Send>,
    ) -> std::result::Result<(), NoWriting> {
        #[cfg(unix)]
        return self
            .disk()
            .allow_writing(machine, kept::LIMITS, spare, notice);
        #[cfg(not(unix))]
        {
            let _ = (machine, spare, notice);
            Err(NoWriting::Unsafe)
        }
    }

    /// What the guest's writing has left among the old versions
    pub fn kept_files(&self) -> Result<KeptFiles> {
        #[cfg(unix)]
        return kept::look(&self.disk().root);
        #[cfg(not(unix))]
        Ok(KeptFiles::default())
    }

    /// Removes all old versions for good. Only if no guest writes there now.
    pub fn empty_kept_files(&self) -> Result<()> {
        #[cfg(unix)]
        return kept::empty(&self.disk().root);
        #[cfg(not(unix))]
        Ok(())
    }

    /// For ending that from another thread, once the server has the folder
    pub fn writing_end(&self) -> WritingEnd {
        #[cfg(unix)]
        let disk = lock(&self.0);
        WritingEnd {
            disk: Arc::clone(&self.0),
            #[cfg(unix)]
            copies: disk.copies.clone(),
            #[cfg(unix)]
            shall_end: disk.shall_end.clone(),
        }
    }

    fn disk(&self) -> MutexGuard<'_, Disk> {
        #[cfg(unix)]
        {
            let mut disk = writing::lock_for_guest(&self.0);
            disk.clear();
            disk
        }
        #[cfg(not(unix))]
        lock(&self.0)
    }
}

/// Ends [`DiskFolder::allow_writing`]
pub struct WritingEnd {
    #[cfg_attr(not(unix), expect(dead_code, reason = "nothing is written there"))]
    disk: Arc<Mutex<Disk>>,
    #[cfg(unix)]
    copies: Arc<writing::OnlyCopies>,
    #[cfg(unix)]
    shall_end: Arc<AtomicBool>,
}

impl WritingEnd {
    /// From now on, the guest can only read. What it is doing at this moment still comes to
    /// its end, for which nobody waits here: a large file can take long. What it has
    /// written and not saved stays among the kept files.
    pub fn end(&self) {
        #[cfg(unix)]
        writing::end(&self.disk, &self.shall_end);
    }

    /// The files of which only this process has the owner's version at this moment. Nobody
    /// tries anything for that, so it takes no time.
    pub fn only_here_now(&self) -> Vec<OsString> {
        #[cfg(unix)]
        {
            self.copies.names()
        }
        #[cfg(not(unix))]
        vec![]
    }

    /// The files of which only this process has the owner's version. To be asked before it
    /// ends: it tries once more to write them back, or at least to the spare folder. If that
    /// takes longer than about 20 seconds, it goes on, and they are among the answer. So
    /// whoever asks gets it before giving up, and nothing that waits for it comes later.
    pub fn only_here(&self) -> Vec<OsString> {
        #[cfg(unix)]
        {
            writing::only_here(&self.disk, &self.copies)
        }
        #[cfg(not(unix))]
        vec![]
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Disk {
    fn node(&self, id: Id) -> Result<&Node> {
        self.nodes.get(&id).ok_or(Error::NotFound)
    }

    /// The numbers from below the shared folder down to `id`
    fn way(&self, id: Id) -> Result<Vec<Id>> {
        let mut way = Vec::new();
        let mut at = id;
        while at != ROOT {
            way.push(at);
            at = self.node(at)?.parent;
        }
        way.reverse();
        Ok(way)
    }

    /// Opens a folder, from the shared one on, step by step.
    fn folder(&self, id: Id) -> Result<Dir> {
        self.go_to(id, |_| Ok(()))
    }

    /// The same, with a look at each folder on the way, also the first and the last one
    fn go_to(&self, id: Id, look: impl Fn(&Dir) -> Result<()>) -> Result<Dir> {
        if !self.node(id)?.found.is_folder {
            return Err(Error::WrongKind);
        }
        let mut folder = self.root.try_clone().map_err(error)?;
        look(&folder)?;
        for step in self.way(id)? {
            let node = self.node(step)?;
            refuse_away(&folder, &node.host)?;
            let next = folder.open_dir_nofollow(&node.host).map_err(error)?;
            // Only what is open cannot be exchanged any more.
            check_metadata(&next.dir_metadata().map_err(error)?, node)?;
            if !is_same_disk(&folder, &next)? {
                return Err(Error::NotFound);
            }
            look(&next)?;
            folder = next;
        }
        Ok(folder)
    }

    /// The folder in which a file or folder is
    fn folder_of(&self, id: Id) -> Result<Dir> {
        self.folder(self.node(id)?.parent)
    }

    /// What a folder shows, by the host's names. Better nothing than a part that
    /// looks like the whole.
    fn read(&self, id: Id, folder: &Dir) -> Result<Vec<(OsString, Found)>> {
        let may_go_deeper = self.way(id)?.len() < MAX_DEPTH;
        let own = folder.try_clone().map_err(error)?.into_std_file();
        if is_away(&own.metadata().map_err(error)?) {
            return Err(Error::Denied);
        }
        let own_mount = mount(folder, OsStr::new(""));
        let mut all = Vec::new();
        for (count, entry) in folder.entries().map_err(error)?.enumerate() {
            if count == MAX_NAMES {
                return Err(Error::Denied);
            }
            let entry = entry.map_err(error)?;
            let name = entry.file_name();
            if names::is_hidden(&name) && !self.is_for_guests(id, &name) {
                continue;
            }
            // It can be gone by now.
            let (Ok(metadata), Ok(marks)) = (folder.symlink_metadata(&name), marks(folder, &name))
            else {
                continue;
            };
            let Some(found) = Found::of(&metadata) else {
                continue;
            };
            // Another disk inside of the folder is not a part of it.
            let is_here = found.identity.device == self.nodes[&ROOT].found.identity.device
                && (own_mount.is_none() || mount(folder, &name) == own_mount);
            if !is_here || marks & HIDDEN != 0 || self.is_kept(&found) {
                continue;
            }
            if all.len() == MAX_CHILDREN || found.is_folder && !may_go_deeper {
                return Err(Error::Denied);
            }
            all.push((name, found));
        }
        Ok(all)
    }

    /// Reads a folder and gives numbers and names to what is in it. Files that
    /// were there before keep their numbers.
    fn update(&mut self, id: Id, folder: &Dir) -> Result<()> {
        let modified = settled_time(folder);
        let found = self.read(id, folder)?;
        let old = self
            .nodes
            .get_mut(&id)
            .ok_or(Error::NotFound)?
            .listing
            .take();
        let mut old: BTreeMap<OsString, Id> = old
            .into_iter()
            .flat_map(|listing| listing.children.into_values())
            .filter_map(|child| Some((self.nodes.get(&child)?.host.clone(), child)))
            .collect();
        let found: BTreeMap<OsString, Found> = found.into_iter().collect();
        // Some have another name for the guest. A file that has it already goes first.
        let shown = |host: &OsString| match self.is_for_guests(id, host) {
            true => names::without_dot(host),
            false => host.clone(),
        };
        let mut hosts = BTreeMap::new();
        for host in found.keys() {
            let shown = shown(host);
            if shown == *host || !found.contains_key(&shown) {
                hosts.insert(shown, host.clone());
            }
        }
        let named = names::for_guest(hosts.keys().cloned());
        let mut children = BTreeMap::new();
        let mut new = Vec::new();
        for (key, (name, shown)) in named {
            let host = hosts[&shown].clone();
            let found = found[&host];
            let same = old.get(&host).copied().filter(|child| {
                let node = self.nodes.get(child);
                node.is_some_and(|node| node.found.is_same(&found))
            });
            if let Some(child) = same {
                old.remove(&host);
                self.nodes.get_mut(&child).expect("it was there").name = name;
                children.insert(key, child);
            } else {
                new.push((key, name, host, found));
            }
        }
        for gone in old.into_values() {
            self.forget(gone);
        }
        let is_full = self.nodes.len() + new.len() > self.max_nodes;
        for (key, name, host, found) in new {
            if is_full {
                break;
            }
            let child = Id(self.next);
            // After four billions nothing gets a number, rather than an old one.
            self.next = self.next.checked_add(1).ok_or(Error::Broken)?;
            self.nodes.insert(child, Node::new(id, host, name, found));
            children.insert(key, child);
        }
        let node = self.nodes.get_mut(&id).ok_or(Error::NotFound)?;
        node.listing = Some(Listing {
            // An incomplete one is read again each time.
            modified: modified.filter(|_| !is_full),
            children,
        });
        // Better no list than one that looks complete.
        if is_full { Err(Error::Denied) } else { Ok(()) }
    }

    /// Whether it is one of the folders that guests make for themselves
    fn is_for_guests(&self, _parent: Id, _host: &OsStr) -> bool {
        #[cfg(unix)]
        let is = self.writing.is_some() && _parent == ROOT && names::is_for_guests(_host);
        #[cfg(not(unix))]
        let is = false;
        is
    }

    /// Whether it is the folder for old versions, whatever its name is by now
    fn is_kept(&self, _found: &Found) -> bool {
        #[cfg(unix)]
        let is = self
            .writing
            .as_ref()
            .is_some_and(|writing| writing.kept.is_it(_found));
        #[cfg(not(unix))]
        let is = false;
        is
    }

    /// Takes away a number and those of everything below.
    fn forget(&mut self, id: Id) {
        let mut all = vec![id];
        while let Some(id) = all.pop() {
            let listing = self.nodes.remove(&id).and_then(|node| node.listing);
            all.extend(
                listing
                    .into_iter()
                    .flat_map(|one| one.children.into_values()),
            );
        }
    }

    /// How many files and folders a folder has. This gives them no numbers:
    /// otherwise one look at a folder would number everything two steps down.
    fn count(&mut self, id: Id) -> Result<usize> {
        let folder = self.folder(id)?;
        let modified = settled_time(&folder);
        if let (Some(modified), Some((then, count))) = (modified, self.node(id)?.count)
            && then == modified
        {
            return Ok(count);
        }
        let count = self.read(id, &folder)?.len();
        let node = self.nodes.get_mut(&id).ok_or(Error::NotFound)?;
        node.count = modified.map(|modified| (modified, count));
        Ok(count)
    }
}

/// The time of the last change, if a further one would be seen by it
fn settled_time(folder: &Dir) -> Option<SystemTime> {
    let modified = folder.dir_metadata().ok()?.modified().ok()?.into_std();
    let age = SystemTime::now().duration_since(modified).ok()?;
    (age > SETTLED).then_some(modified)
}

/// Whether a name still means the file that it meant when its folder was read
fn check(folder: &Dir, node: &Node) -> Result<Metadata> {
    let metadata = folder.symlink_metadata(&node.host).map_err(error)?;
    check_metadata(&metadata, node)?;
    let own_mount = mount(folder, OsStr::new(""));
    if own_mount.is_some() && mount(folder, &node.host) != own_mount {
        return Err(Error::NotFound);
    }
    Ok(metadata)
}

/// Which mount a name in a folder belongs to, or with an empty name what is open. A
/// folder of the same disk can be mounted inside of the shared one, and has the same
/// device. None: the system does not tell it.
#[cfg(target_os = "linux")]
fn mount(at: impl std::os::fd::AsFd, name: &OsStr) -> Option<u64> {
    use rustix::fs::{AtFlags, StatxFlags, statx};
    let flags = AtFlags::SYMLINK_NOFOLLOW | AtFlags::NO_AUTOMOUNT | AtFlags::EMPTY_PATH;
    let status = statx(at, name, flags, StatxFlags::MNT_ID).ok()?;
    let is_known = status.stx_mask & StatxFlags::MNT_ID.bits() != 0;
    is_known.then_some(status.stx_mnt_id)
}

#[cfg(not(target_os = "linux"))]
fn mount<T>(_: T, _: &OsStr) -> Option<u64> {
    None
}

/// Whether nothing is mounted between a folder and one in it. Both are open, so
/// nothing can change that.
fn is_same_disk(folder: &Dir, inner: &Dir) -> Result<bool> {
    let nothing = OsStr::new("");
    Ok(
        own_device(folder)? == own_device(inner)?
            && mount(folder, nothing) == mount(inner, nothing),
    )
}

fn check_metadata(metadata: &Metadata, node: &Node) -> Result<()> {
    let found = Found::of(metadata).ok_or(Error::NotFound)?;
    if found.is_same(&node.found) {
        Ok(())
    } else {
        Err(Error::NotFound)
    }
}

fn error(error: io::Error) -> Error {
    match error.kind() {
        // No file can have a name that is too long, such as with "._" in front.
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory | io::ErrorKind::InvalidFilename => {
            Error::NotFound
        }
        io::ErrorKind::PermissionDenied | io::ErrorKind::ReadOnlyFilesystem => Error::Denied,
        io::ErrorKind::AlreadyExists => Error::Exists,
        io::ErrorKind::DirectoryNotEmpty => Error::NotEmpty,
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded | io::ErrorKind::FileTooLarge => {
            Error::Full
        }
        _ => Error::Broken,
    }
}

// What the host marks a file with. The second one: its content is only at a
// service like iCloud or OneDrive. To read it would wait until it is loaded, and
// Leopard reads files only to draw their icons.
#[cfg(target_os = "macos")]
mod mark {
    /// `UF_HIDDEN` of chflags(2)
    pub const HIDDEN: u32 = 0x8000;
    /// `SF_DATALESS`. Only the system can set it; tests use `UF_OPAQUE`.
    pub const AWAY: u32 = if cfg!(test) { 0x4000_0008 } else { 0x4000_0000 };
}
/// Attributes of a file: hidden; offline, or loaded when it is opened or read
#[cfg(windows)]
mod mark {
    pub const HIDDEN: u32 = 2;
    pub const AWAY: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
}
#[cfg(not(any(target_os = "macos", windows)))]
mod mark {
    pub const HIDDEN: u32 = 1;
    pub const AWAY: u32 = 2;
}
use mark::{AWAY, HIDDEN};

/// The marks of a file by its name, without opening it
#[cfg(target_os = "macos")]
fn marks(folder: &Dir, name: &OsStr) -> Result<u32> {
    use rustix::fs::{AtFlags, statat};
    let status = statat(folder, name, AtFlags::SYMLINK_NOFOLLOW);
    Ok(status.map_err(|one| error(one.into()))?.st_flags)
}

#[cfg(windows)]
fn marks(folder: &Dir, name: &OsStr) -> Result<u32> {
    use cap_std::fs::MetadataExt;
    Ok(folder
        .symlink_metadata(name)
        .map_err(error)?
        .file_attributes())
}

#[cfg(not(any(target_os = "macos", windows)))]
fn marks(_: &Dir, _: &OsStr) -> Result<u32> {
    Ok(0)
}

/// The same for an open file
fn is_away(_metadata: &fs::Metadata) -> bool {
    #[cfg(target_os = "macos")]
    let marks = std::os::macos::fs::MetadataExt::st_flags(_metadata);
    #[cfg(windows)]
    let marks = std::os::windows::fs::MetadataExt::file_attributes(_metadata);
    #[cfg(not(any(target_os = "macos", windows)))]
    let marks = 0;
    marks & AWAY != 0
}

fn refuse_away(folder: &Dir, name: &OsStr) -> Result<()> {
    if marks(folder, name)? & AWAY == 0 {
        Ok(())
    } else {
        Err(Error::Denied)
    }
}

#[cfg(unix)]
fn space(folder: &Dir) -> Result<Space> {
    let system = rustix::fs::fstatvfs(folder).map_err(|_| Error::Broken)?;
    Ok(Space {
        free: system.f_bavail.saturating_mul(system.f_frsize),
        total: system.f_blocks.saturating_mul(system.f_frsize),
    })
}

/// Unknown. The guest cannot write, so it only looks at this.
#[cfg(not(unix))]
fn space(_: &Dir) -> Result<Space> {
    Ok(Space {
        free: 0,
        total: 1 << 31,
    })
}

/// For files that no Mac has written
fn type_and_creator(name: &OsStr) -> [u8; 8] {
    let ending = Path::new(name).extension().map(OsStr::to_ascii_lowercase);
    let known = TYPES
        .iter()
        .find(|(one, _)| ending.as_deref() == Some(OsStr::new(one)));
    known.map_or(UNKNOWN, |(_, known)| **known)
}

/// What a file of the Mac has besides its data
struct Second {
    finder: Option<Finder>,
    /// None if it has none
    resources: Result<Option<Open>>,
}

impl Second {
    /// `file` was checked a moment ago.
    fn of(folder: &Dir, file: &Node) -> Self {
        if let Err(error) = refuse_away(folder, &file.host) {
            return Self {
                finder: None,
                resources: Err(error),
            };
        }
        #[cfg(target_os = "macos")]
        let own = macos::second(folder, file);
        #[cfg(not(target_os = "macos"))]
        let own = Self {
            finder: None,
            resources: Ok(None),
        };
        if own.finder.is_some() && !matches!(own.resources, Ok(None)) {
            return own;
        }
        let beside = beside(folder, &file.host);
        Self {
            finder: own.finder.or(beside.finder),
            resources: match own.resources {
                Ok(None) => beside.resources,
                own => own,
            },
        }
    }
}

/// What is in the file `._name`. The Mac writes such files on disks that cannot store
/// it in another way. If it is damaged, nobody knows what was lost.
fn beside(folder: &Dir, name: &OsStr) -> Second {
    let failed = |error| Second {
        finder: None,
        resources: Err(error),
    };
    let mut its_name = OsString::from("._");
    its_name.push(name);
    let mut file = match open(folder, &its_name) {
        Ok(file) => file,
        Err(Error::NotFound) => {
            return Second {
                finder: None,
                resources: Ok(None),
            };
        }
        Err(error) => return failed(error),
    };
    let Some(found) = double::read(&mut file) else {
        return failed(Error::Broken);
    };
    let resources = found.resources.map(|(start, length)| Open {
        file,
        start,
        length: Some(length),
    });
    Second {
        finder: found.finder,
        resources: Ok(resources),
    }
}

/// Opens a file for reading, and nothing else that can have the name.
fn open(folder: &Dir, name: &OsStr) -> Result<File> {
    // Opening a device can already do something, so look first.
    let metadata = folder.symlink_metadata(name).map_err(error)?;
    if !metadata.is_file() || metadata.dev() != own_device(folder)? {
        return Err(Error::Denied);
    }
    refuse_away(folder, name)?;
    let mut options = OpenOptions::new();
    // A pipe that takes the place now must not hold up anybody.
    options.read(true).follow(FollowSymlinks::No).nonblock(true);
    let file = folder.open_with(name, &options).map_err(error)?;
    let nothing = OsStr::new("");
    if !file.metadata().map_err(error)?.is_file() || mount(&file, nothing) != mount(folder, nothing)
    {
        return Err(Error::Denied);
    }
    Ok(file.into_std())
}

fn own_device(folder: &Dir) -> Result<u64> {
    Ok(folder.dir_metadata().map_err(error)?.dev())
}

/// macOS keeps both with the file itself.
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use rustix::{
        fs::{Mode, OFlags, fgetxattr, openat},
        io::Errno,
    };

    pub fn second(folder: &Dir, node: &Node) -> Second {
        Second {
            finder: finder(folder, node),
            resources: resources(folder, node),
        }
    }

    fn open(folder: &Dir, node: &Node, name: &OsStr) -> Result<Option<File>> {
        let flags = OFlags::RDONLY | OFlags::NOFOLLOW | OFlags::NONBLOCK | OFlags::CLOEXEC;
        let file = match openat(folder, name, flags, Mode::empty()) {
            Ok(file) => File::from(file),
            Err(Errno::NOENT) => return Ok(None),
            Err(one) => return Err(error(one.into())),
        };
        // The name can have led elsewhere meanwhile. Both parts have the same number.
        let metadata = Metadata::from_file(&file).map_err(error)?;
        check_metadata(&metadata, node)?;
        Ok(Some(file))
    }

    /// Without it, the ending of the name says what it is.
    fn finder(folder: &Dir, node: &Node) -> Option<Finder> {
        let file = open(folder, node, &node.host).ok()??;
        let mut finder = Finder::default();
        let length = fgetxattr(file, "com.apple.FinderInfo", &mut finder).ok()?;
        (length == finder.len()).then_some(finder)
    }

    fn resources(folder: &Dir, node: &Node) -> Result<Option<Open>> {
        let mut name = node.host.clone();
        name.push("/..namedfork/rsrc");
        let file = open(folder, node, &name)?;
        Ok(file.map(|file| Open {
            file,
            start: 0,
            length: None,
        }))
    }
}

impl Disk {
    fn info(&mut self, id: Id) -> Result<Info> {
        let folder = match id {
            ROOT => self.folder(ROOT)?,
            _ => self.folder_of(id)?,
        };
        let metadata = match id {
            ROOT => folder.dir_metadata().map_err(error)?,
            _ => check(&folder, self.node(id)?)?,
        };
        let kind = if metadata.is_dir() {
            Kind::Folder {
                children: match self.count(id) {
                    Err(Error::Denied) => None,
                    count => Some(count?),
                },
                #[cfg(unix)]
                finder: self.finder_of_folder(id)?,
                #[cfg(not(unix))]
                finder: [0; 32],
            }
        } else {
            let node = self.node(id)?;
            let second = Second::of(&folder, node);
            let resources = second
                .resources
                .and_then(|resources| resources.map_or(Ok(0), |mut resources| resources.len()));
            #[cfg(unix)]
            let finder = second.finder.or(node.said);
            #[cfg(not(unix))]
            let finder = second.finder;
            let mut finder = finder.unwrap_or_default();
            if finder[..8] == [0; 8] {
                finder[..8].copy_from_slice(&type_and_creator(&node.host));
            }
            Kind::File {
                data: metadata.len(),
                resources: resources.ok(),
                finder,
            }
        };
        #[cfg(unix)]
        let kind = self.with_drafts(id, kind);
        let modified = metadata.modified().map_err(error)?.into_std();
        // Not every file system knows it.
        let created = metadata.created().map_or(modified, |time| time.into_std());
        #[cfg(unix)]
        let modified = self.modified_draft(id).unwrap_or(modified);
        let node = self.node(id)?;
        Ok(Info {
            id,
            parent: node.parent,
            name: node.name.clone(),
            kind,
            created,
            modified,
        })
    }

    fn look_up(&mut self, id: Id, name: &[u8]) -> Result<Id> {
        let folder = self.folder(id)?;
        // Guests often look for files that are not there. That must be quick.
        let modified = settled_time(&folder);
        let listing = self.node(id)?.listing.as_ref();
        let then = listing.and_then(|listing| listing.modified);
        if modified.is_none() || then != modified {
            self.update(id, &folder)?;
        }
        let listing = self.node(id)?.listing.as_ref();
        let child = listing.and_then(|listing| listing.children.get(&names::key(name)));
        child.copied().ok_or(Error::NotFound)
    }

    fn list(&mut self, id: Id) -> Result<Vec<Entry>> {
        let folder = self.folder(id)?;
        self.update(id, &folder)?;
        let listing = self.node(id)?.listing.as_ref().ok_or(Error::NotFound)?;
        let entry = |child: &Id| {
            Ok(Entry {
                id: *child,
                is_folder: self.node(*child)?.found.is_folder,
            })
        };
        listing.children.values().map(entry).collect()
    }

    /// Opens a part for reading. None if a file has no resources.
    fn open_part(&self, id: Id, part: Part) -> Result<Option<Open>> {
        let node = self.node(id)?;
        if node.found.is_folder {
            return Err(Error::WrongKind);
        }
        let folder = self.folder_of(id)?;
        check(&folder, node)?;
        refuse_away(&folder, &node.host)?;
        if part == Part::Resources {
            return Second::of(&folder, node).resources;
        }
        let file = open(&folder, &node.host)?;
        check_metadata(&Metadata::from_file(&file).map_err(error)?, node)?;
        Ok(Some(Open {
            file,
            start: 0,
            length: None,
        }))
    }
}

impl Folder for DiskFolder {
    fn info(&mut self, id: Id) -> Result<Info> {
        self.disk().info(id)
    }

    fn look_up(&mut self, folder: Id, name: &[u8]) -> Result<Id> {
        self.disk().look_up(folder, name)
    }

    fn list(&mut self, folder: Id) -> Result<Vec<Entry>> {
        self.disk().list(folder)
    }

    fn open(&mut self, file: Id, part: Part) -> Result<Box<dyn OpenPart>> {
        #[cfg(unix)]
        if self.may_write() {
            return writing::open(&self.0, file, part, false);
        }
        Ok(match self.disk().open_part(file, part)? {
            Some(open) => Box::new(open),
            None => Box::new(Nothing),
        })
    }

    fn space(&mut self) -> Result<Space> {
        let disk = self.disk();
        let space = space(&disk.root)?;
        #[cfg(unix)]
        let space = disk.space_to_write(space);
        Ok(space)
    }

    #[cfg(unix)]
    fn may_write(&self) -> bool {
        self.disk().writing.is_some()
    }

    #[cfg(unix)]
    fn create(&mut self, folder: Id, name: &[u8], is_folder: bool) -> Result<Id> {
        self.disk().create(folder, name, is_folder)
    }

    #[cfg(unix)]
    fn replace(&mut self, file: Id) -> Result<Id> {
        self.disk().replace(file)
    }

    #[cfg(unix)]
    fn delete(&mut self, id: Id) -> Result<()> {
        self.disk().delete(id)
    }

    #[cfg(unix)]
    fn put(&mut self, id: Id, folder: Id, name: Option<&[u8]>) -> Result<()> {
        self.disk().put(id, folder, name)
    }

    #[cfg(unix)]
    fn exchange(&mut self, one: Id, other: Id) -> Result<()> {
        self.disk().exchange(one, other)
    }

    #[cfg(unix)]
    fn change(&mut self, id: Id, change: &Change) -> Result<()> {
        self.disk().change(id, change)
    }

    #[cfg(unix)]
    fn open_to_write(&mut self, file: Id, part: Part) -> Result<Box<dyn OpenPart>> {
        if !self.may_write() {
            return Err(Error::ReadOnly);
        }
        writing::open(&self.0, file, part, true)
    }
}

struct Open {
    file: File,
    /// Where the part is in it, and how long if not until the end
    start: u64,
    length: Option<u64>,
}

impl OpenPart for Open {
    fn len(&mut self) -> Result<u64> {
        match self.length {
            Some(length) => Ok(length),
            None => Ok(self.file.metadata().map_err(error)?.len()),
        }
    }

    fn read_at(&mut self, offset: u64, room: &mut [u8]) -> Result<usize> {
        let metadata = self.file.metadata().map_err(error)?;
        let rest = self.length.unwrap_or(metadata.len()).saturating_sub(offset);
        if rest == 0 {
            return Ok(0);
        }
        // The service can take the content away at any time.
        if is_away(&metadata) {
            return Err(Error::Denied);
        }
        self.file
            .seek(SeekFrom::Start(self.start + offset))
            .map_err(error)?;
        let most = usize::try_from(rest).map_or(room.len(), |rest| rest.min(room.len()));
        let room = &mut room[..most];
        let mut length = 0;
        while length < room.len() {
            match self.file.read(&mut room[length..]) {
                // Somebody has cut it off meanwhile.
                Ok(0) if self.length.is_some() => return Err(Error::Broken),
                Ok(0) => break,
                Ok(more) => length += more,
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(one) => return Err(error(one)),
            }
        }
        Ok(length)
    }
}

/// The resources of a file that has none
struct Nothing;

impl OpenPart for Nothing {
    fn len(&mut self) -> Result<u64> {
        Ok(0)
    }

    fn read_at(&mut self, _: u64, _: &mut [u8]) -> Result<usize> {
        Ok(0)
    }
}

#[cfg(test)]
mod tests;
