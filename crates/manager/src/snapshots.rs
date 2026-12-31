//! Snapshots. `snapshots.json` lists them, with the layer that each disk had on
//! top and the settings of that time; `nvram-` and the number of the snapshot is
//! the settings memory of the guest. If the machine was saved, the snapshot has
//! its memory, too: `state-` and the number is another name of the saved
//! machine, which nobody ever writes into. A machine that runs is saved for that
//! and goes on afterwards.
//!
//! Going back first keeps what the machine has now as another snapshot. What
//! deleting takes away becomes a complete machine in the trash.
//!
//! A manager can be killed between any two steps. `unfinished` and `going-back`
//! tell the next one what it has to take back or to finish.

use crate::{
    Running, automatic, images, layers,
    library::{
        Claim, DISCARDS, Entry, LOCKED, Library, LibraryLock, cannot, free_place, refuse_link,
        rename, text, write_settings,
    },
    run::{self, NVRAM, STATE},
    settings::{self, Controller, Disk, MAX_NAME, Network, Quality, Settings, check_name},
    shaders, size,
    steps::step,
    trash::space,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    time::SystemTime,
};
use vblub_control::files;

const LIST: &str = "snapshots.json";
/// Of lists without anything new, so that earlier versions can read them
const FIRST_VERSION: u32 = 1;
/// With memory
const WITH_MEMORY: u32 = 2;
/// With one that came from another one than its disks say, or with settings that earlier
/// versions cannot read; see [`Settings::are_usual`]
const VERSION: u32 = 3;
/// In place of the number of a snapshot that is gone; they begin with 1
const GONE: u32 = 0;
/// More than the longest list needs
const MAX_LIST: u64 = 1 << 22;
/// Every one can be a layer more, and reading gets slower with them.
pub(crate) const MAX_SNAPSHOTS: usize = 50;
/// Of them, those that only the person and automatic ones can take
const MAX_BY_ASSISTANTS: usize = MAX_SNAPSHOTS - 10;
/// What a saved machine can need besides its RAM, in megabytes: the memory of the
/// graphics card, and some room for everything else on this computer
const ROOM: u32 = 512;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
pub struct Snapshot {
    number: u32,
    pub name: String,
    /// When it was taken, in seconds since 1970
    pub time: u64,
    /// The layers with the contents of both disks
    disks: [Option<String>; 2],
    /// Those of that time. Going back leaves the settings as they are, except
    /// for which disks there are.
    pub settings: Settings,
    /// The machine was saved, and goes on exactly there.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub has_memory: bool,
    /// Nobody asked for it, so it can go by itself; see [`crate::Automatic`]
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub is_automatic: bool,
    /// The number of the one that it came from, if its disks say something else: several
    /// can have the same contents
    #[serde(default, skip_serializing_if = "Option::is_none")]
    from: Option<u32>,
}

/// How much space a snapshot takes, in bytes
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SnapshotSize {
    /// What the disks have that no older snapshot has
    pub disks: u64,
    pub memory: Option<u64>,
}

impl SnapshotSize {
    pub fn total(self) -> u64 {
        self.disks + self.memory.unwrap_or(0)
    }
}

/// Where a snapshot came from, or what a machine has now
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HistoryStep {
    /// The place of the snapshot that it was made from, always an earlier one. None
    /// if that is gone.
    pub before: Option<usize>,
    /// Without what earlier ones have already
    pub size: SnapshotSize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct History {
    /// In the order of [`Library::snapshots`]
    pub snapshots: Vec<HistoryStep>,
    pub now: HistoryStep,
}

/// What going back did
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WentBack {
    NothingDifferent,
    Done {
        /// The snapshot of what there was before; None if there was one already
        kept: Option<String>,
        /// Why the memory of the snapshot cannot be used, so that only the disks
        /// went back
        only_disks: Option<String>,
    },
}

impl Snapshot {
    /// What a machine with these settings has after going back to the memory of this
    /// one. Without memory, only its disks can become others.
    pub fn settings_after(&self, now: &Settings) -> Settings {
        if self.has_memory {
            settings_for_memory(&self.settings, now)
        } else {
            now.clone()
        }
    }

    fn state(&self) -> String {
        format!("state-{}", self.number)
    }

    fn nvram(&self) -> String {
        format!("nvram-{}", self.number)
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct List {
    version: u32,
    snapshots: Vec<Snapshot>,
    /// The number of one that the machine is going back to right now
    #[serde(default, skip_serializing_if = "Option::is_none")]
    going_back: Option<u32>,
    /// The number of one that is just being taken or deleted. Unless it is
    /// among them, its files belong to nothing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    unfinished: Option<u32>,
    /// As in a snapshot, for what the machine has now
    #[serde(default, skip_serializing_if = "Option::is_none")]
    now_from: Option<u32>,
}

/// The layers of both disks each, the lowest first, and the file itself. Also while the
/// machine runs.
type Chains = [Vec<String>; 2];

fn chains(folder: &Path, files: &[Option<String>; 2]) -> Result<Chains, String> {
    let mut chains = [vec![], vec![]];
    for (chain, file) in chains.iter_mut().zip(files) {
        let Some(file) = file else {
            continue;
        };
        *chain = match layers::below_to_show(folder, file) {
            // Windows lets nobody read the disk of a machine that runs. All
            // others are still worth showing.
            Err(_) if !layers::is_layer(file) => vec![],
            layers => layers?,
        };
        chain.push(file.clone());
    }
    Ok(chains)
}

/// The files of the disks that a machine has now
fn files_now(settings: &Settings) -> [Option<String>; 2] {
    [false, true].map(|is_second| {
        let file = settings.disk_at(is_second).file_at(is_second);
        file.map(String::from)
    })
}

/// The place of the last one whose contents are below these disks
fn guess(chains: &Chains, earlier: &[Snapshot]) -> Option<usize> {
    // A disk that one of them did not have yet says nothing.
    let is_before = |snapshot: &Snapshot| {
        let disks = snapshot.disks.iter().zip(chains);
        let mut disks = disks.filter(|(_, chain)| !chain.is_empty());
        let mut is_any = false;
        let is_all = disks.all(|(layer, chain)| {
            is_any |= layer.is_some();
            layer.as_ref().is_none_or(|layer| chain.contains(layer))
        });
        is_all && is_any
    };
    earlier.iter().rposition(is_before)
}

/// The place of the one that something came from
fn origin(from: Option<u32>, chains: &Chains, earlier: &[Snapshot]) -> Option<usize> {
    match from {
        Some(number) => earlier.iter().position(|one| one.number == number),
        None => guess(chains, earlier),
    }
}

/// What has to be kept so that [`origin`] finds this place
fn note_origin(place: Option<usize>, chains: &Chains, earlier: &[Snapshot]) -> Option<u32> {
    let is_known = guess(chains, earlier) == place;
    (!is_known).then(|| place.map_or(GONE, |at| earlier[at].number))
}

impl List {
    fn read(folder: &Path) -> Result<Self, String> {
        refuse_link(folder)?;
        let path = folder.join(LIST);
        let json = match files::read_plain(&path, MAX_LIST) {
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                return Ok(Self {
                    version: FIRST_VERSION,
                    snapshots: Vec::new(),
                    going_back: None,
                    unfinished: None,
                    now_from: None,
                });
            }
            json => json.map_err(cannot("read", &path))?,
        };
        let damaged = |error| format!("{} is damaged: {error}", path.display());
        // The number comes first: the rest may look different in others.
        #[derive(Deserialize)]
        struct Numbered {
            version: u32,
        }
        let Numbered { version } = serde_json::from_slice(&json).map_err(damaged)?;
        if version > VERSION {
            let what = "the list of snapshots of this machine";
            return Err(settings::is_from_newer(what, version));
        }
        if version < FIRST_VERSION {
            return Err(format!("{} is damaged: format {version}", path.display()));
        }
        let list: Self = serde_json::from_slice(&json).map_err(damaged)?;
        // The folder can come from somebody else, see `layers`.
        let mut layers = list
            .snapshots
            .iter()
            .flat_map(|snapshot| &snapshot.disks)
            .flatten();
        if let Some(name) = layers.find(|name| !layers::is_layer(name)) {
            let path = path.display();
            return Err(format!("{path} is damaged: impossible name {name:?}"));
        }
        Ok(list)
    }

    fn write(&mut self, folder: &Path) -> Result<(), String> {
        let is_new = self.unfinished.is_some() || {
            let mut snapshots = self.snapshots.iter();
            snapshots.any(|one| one.has_memory || one.is_automatic)
        };
        let mut origins = self.snapshots.iter().map(|one| one.from);
        let has_origins = self.now_from.is_some() || origins.any(|from| from.is_some());
        let mut settings = self.snapshots.iter().map(|one| &one.settings);
        self.version = if has_origins || settings.any(|settings| !settings.are_usual()) {
            VERSION
        } else if is_new {
            WITH_MEMORY
        } else {
            FIRST_VERSION
        };
        let mut json = serde_json::to_vec_pretty(&*self).expect("texts and numbers");
        json.push(b'\n');
        files::replace(&text(&folder.join(LIST))?, |file| file.write_all(&json))
    }

    /// Takes one out. Those that came from it belong to the one before it then. The caller
    /// writes the list.
    fn remove(&mut self, folder: &Path, settings: &Settings, at: usize) -> Result<u32, String> {
        let mut all = Vec::new();
        for (n, one) in self.snapshots.iter().enumerate() {
            let chains = chains(folder, &one.disks)?;
            all.push((origin(one.from, &chains, &self.snapshots[..n]), chains));
        }
        let now = chains(folder, &files_now(settings))?;
        all.push((origin(self.now_from, &now, &self.snapshots), now));
        let (before, _) = all.remove(at);
        let removed = self.snapshots.remove(at);
        for (n, (place, chains)) in all.iter().enumerate() {
            let place = match *place {
                Some(place) if place == at => before,
                place => place.map(|place| place - usize::from(place > at)),
            };
            let from = note_origin(place, chains, &self.snapshots[..n]);
            match self.snapshots.get_mut(n) {
                Some(one) => one.from = from,
                None => self.now_from = from,
            }
        }
        Ok(removed.number)
    }

    fn find(&self, name: &str) -> Result<usize, String> {
        let found = self.snapshots.iter().position(|snapshot| {
            // As for machines
            snapshot.name.to_lowercase() == name.to_lowercase()
        });
        found.ok_or_else(|| format!("there is no snapshot {name:?}"))
    }
}

/// Changes the settings that going back to a snapshot brings.
pub(crate) fn change_settings(
    folder: &Path,
    change: impl Fn(&Settings) -> Settings,
) -> Result<(), String> {
    let mut list = List::read(folder)?;
    if list.snapshots.is_empty() {
        return Ok(());
    }
    for snapshot in &mut list.snapshots {
        snapshot.settings = change(&snapshot.settings);
    }
    list.write(folder)
}

/// The layers that the snapshots of a machine need, without those below them
pub fn layers_of(folder: &Path) -> Result<Vec<String>, String> {
    let snapshots = List::read(folder)?.snapshots.into_iter();
    Ok(snapshots
        .flat_map(|snapshot| snapshot.disks)
        .flatten()
        .collect())
}

/// Settings memory. The machine's process writes it, so it is only taken if it can
/// be what it should.
pub(crate) fn read_nvram(path: &Path) -> Result<Option<Vec<u8>>, String> {
    match files::read_plain(path, files::NVRAM_BYTES) {
        Ok(contents) => Ok(Some(contents)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(cannot("read", path)(error)),
    }
}

/// Whether a disk has exactly the contents of a layer
pub(crate) fn is_at(folder: &Path, disk: &str, layer: &str) -> Result<bool, String> {
    let path = folder.join(disk);
    Ok(files::is_there(&path)
        && layers::below(folder, disk)?.last().map(String::as_str) == Some(layer)
        && images::prepare_freeze(&path, true)?)
}

/// Whether two files are names of the same saved machine. It takes long to
/// compare all of them, and each one is written at its own time.
fn is_same_state(one: &Path, other: &Path) -> bool {
    let look = |path: &Path| {
        let metadata = path.symlink_metadata().ok()?;
        Some((metadata.len(), metadata.modified().ok()?))
    };
    look(one).is_some_and(|one| Some(one) == look(other))
}

/// Removes what a manager left that was killed while it took or deleted a
/// snapshot.
pub(crate) fn clean(folder: &Path) -> Result<(), String> {
    let mut list = List::read(folder)?;
    let Some(number) = list.unfinished.take() else {
        return Ok(());
    };
    step()?;
    if list.snapshots.iter().all(|one| one.number != number) {
        for name in ["state", "nvram"] {
            let path = folder.join(format!("{name}-{number}"));
            if files::is_there(&path) {
                layers::remove(&path)?;
            }
        }
    }
    list.write(folder)
}

/// Refuses a new snapshot in time, before the machine is saved for it.
fn check_new(claim: &Claim, name: &str) -> Result<List, String> {
    let settings = &claim.settings;
    if settings.discards_changes {
        return Err(DISCARDS.into());
    }
    let disks = [settings.disk, settings.second_disk];
    if disks == [Disk::None; 2] {
        return Err("the machine has no disk".into());
    }
    check_name(name, "a snapshot")?;
    let list = List::read(&claim.folder)?;
    if list.find(name).is_ok() {
        return Err(format!("there is already a snapshot {name:?}"));
    }
    if list.snapshots.len() >= MAX_SNAPSHOTS {
        return Err(format!(
            "a machine can have {MAX_SNAPSHOTS} snapshots; delete one first"
        ));
    }
    if settings.locked && disks.contains(&Disk::Fixed) {
        return Err(LOCKED.into());
    }
    Ok(list)
}

fn check_space(memory: u32, free: Option<u64>) -> Result<(), String> {
    let needed = u64::from(memory + ROOM) << 20;
    match free.filter(|free| *free < needed) {
        Some(free) => Err(format!(
            "a snapshot with the memory of this machine can need up to {}, and only {} are free",
            size(needed),
            size(free)
        )),
        // Not every system says it.
        None => Ok(()),
    }
}

/// The guest remembers what is on the disk, and that can be anything later.
fn check_memory(settings: &Settings) -> Result<(), String> {
    match &settings.real_disk {
        Some(disk) => Err(format!(
            "the machine reads {disk} of this computer, so a snapshot cannot have its memory; \
             shut the machine down first"
        )),
        None => Ok(()),
    }
}

/// Whether an assistant may take one more of the machine in this folder
pub(crate) fn check_for_assistant(folder: &Path) -> Result<(), String> {
    if list(folder)?.len() < MAX_BY_ASSISTANTS {
        return Ok(());
    }
    Err(format!(
        "the machine has {MAX_BY_ASSISTANTS} snapshots or more, and the last places are for the \
         person; ask them to delete some"
    ))
}

/// Whether a machine that runs could get this snapshot
pub(crate) fn check_with_memory(claim: &Claim, name: &str) -> Result<(), String> {
    check_new(claim, name)?;
    check_memory(&claim.settings)?;
    let free = crate::import::free(&claim.folder);
    check_space(claim.settings.memory, free)
}

/// Keeps what a machine has that is off or saved. A disk of fixed size becomes a
/// growing one. A saved machine is still saved then, at any moment.
pub(crate) fn take(claim: &mut Claim, name: &str, is_automatic: bool) -> Result<Snapshot, String> {
    clean(&claim.folder)?;
    let list = check_new(claim, name)?;
    if files::is_there(&claim.state()) {
        check_memory(&claim.settings)?;
    }
    // What is left of it if this fails is of no use.
    take_checked(claim, name, is_automatic, list).inspect_err(|_| _ = clean(&claim.folder))
}

fn take_checked(
    claim: &mut Claim,
    name: &str,
    is_automatic: bool,
    mut list: List,
) -> Result<Snapshot, String> {
    let folder = claim.folder.clone();
    let library = folder
        .ancestors()
        .nth(2)
        .ok_or("the machine is in no library")?;
    let library = Library::open_existing(library)?;
    let entry = Entry {
        id: folder
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into(),
        folder: folder.clone(),
        settings: Ok(claim.settings.clone()),
        newer: None,
    };
    let numbers = list.snapshots.iter().map(|snapshot| snapshot.number);
    let now = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
    let mut snapshot = Snapshot {
        number: numbers.max().unwrap_or(0) + 1,
        name: name.into(),
        time: now.as_secs(),
        disks: [None, None],
        settings: claim.settings.clone(),
        has_memory: files::is_there(&claim.state()),
        is_automatic,
        from: None,
    };
    let now = chains(&folder, &files_now(&claim.settings))?;
    let before = origin(list.now_from, &now, &list.snapshots);
    list.unfinished = Some(snapshot.number);
    list.write(&folder)?;
    step()?;
    if snapshot.has_memory {
        layers::link(&claim.state(), &folder.join(snapshot.state()))?;
        step()?;
    }
    for (is_second, layer) in [false, true].into_iter().zip(&mut snapshot.disks) {
        library.freeze(&entry, claim, is_second)?;
        if let Some(file) = claim.settings.disk_at(is_second).file_at(is_second) {
            *layer = layers::below(&folder, file)?.pop();
        }
    }
    snapshot.settings = claim.settings.clone();
    step()?;
    if let Some(contents) = read_nvram(&folder.join(NVRAM))? {
        let path = text(&folder.join(snapshot.nvram()))?;
        files::replace(&path, |file| file.write_all(&contents))?;
        step()?;
    }
    let own = chains(&folder, &snapshot.disks)?;
    snapshot.from = note_origin(before, &own, &list.snapshots);
    list.snapshots.push(snapshot.clone());
    // The machine comes from this one now, which is the last.
    list.now_from = None;
    list.unfinished = None;
    list.write(&folder)?;
    Ok(snapshot)
}

pub(crate) fn list(folder: &Path) -> Result<Vec<Snapshot>, String> {
    Ok(List::read(folder)?.snapshots)
}

/// The one that going back to this name takes
pub(crate) fn named(folder: &Path, name: &str) -> Result<Snapshot, String> {
    let mut list = List::read(folder)?;
    let at = list.find(name)?;
    Ok(list.snapshots.swap_remove(at))
}

/// When the machine got the last one that nobody asked for. Not the latest time: one
/// from when the clock was wrong would count until that time comes.
pub(crate) fn last_automatic(folder: &Path) -> Result<Option<u64>, String> {
    let snapshots = list(folder)?;
    let last = snapshots.iter().rfind(|one| one.is_automatic);
    Ok(last.map(|one| one.time))
}

/// Removes the oldest automatic ones for good, until so many are left. For a machine
/// whose disks are frozen in the newest snapshot. It can be saved: its memory
/// belongs to that one, whose contents stay the same.
pub(crate) fn remove_automatic(claim: &Claim, kept: usize) -> Result<(), String> {
    let folder = &claim.folder;
    loop {
        let mut list = List::read(folder)?;
        let automatic = list.snapshots.iter().filter(|one| one.is_automatic);
        if automatic.count() <= kept {
            break;
        }
        let mut snapshots = list.snapshots.iter();
        let at = snapshots.position(|one| one.is_automatic);
        let at = at.expect("there are too many");
        list.unfinished = Some(list.remove(folder, &claim.settings, at)?);
        list.write(folder)?;
        step()?;
        clean(folder)?;
        step()?;
    }
    // If this fails, the machine works as before, and the next time tries it again.
    layers::merge_unmarked(folder, &claim.settings)?;
    // Branches on which nothing is any more
    let unused = layers::unused(folder, &claim.settings)?;
    for layer in &unused {
        layers::remove_layer(&folder.join(layer))?;
        step()?;
    }
    if unused.is_empty() {
        return Ok(());
    }
    layers::forget(folder, &unused)
}

/// Whether a machine has exactly what is in a snapshot
fn is_in(claim: &Claim, snapshot: &Snapshot) -> Result<bool, String> {
    let folder = &claim.folder;
    for (is_second, layer) in [false, true].into_iter().zip(&snapshot.disks) {
        let is_same = match (claim.settings.disk_at(is_second), layer) {
            (Disk::None, None) => true,
            (Disk::Growing, Some(layer)) => {
                let file = Disk::Growing.file_at(is_second).expect("it has a file");
                is_at(folder, file, layer)?
            }
            _ => false,
        };
        if !is_same {
            return Ok(false);
        }
    }
    let nvram = [NVRAM.into(), snapshot.nvram()].map(|name| read_nvram(&folder.join(name)));
    let [now, then] = nvram;
    let state = claim.state();
    Ok(now? == then?
        && if snapshot.has_memory {
            is_same_state(&state, &folder.join(snapshot.state()))
        } else {
            !files::is_there(&state)
        })
}

/// The settings for the memory of a snapshot. The machine has to be the one of
/// that time. But what somebody closed since then stays closed, and what has
/// nothing to do with the memory stays as it is now.
fn settings_for_memory(then: &Settings, now: &Settings) -> Settings {
    let mut new = Settings {
        name: now.name.clone(),
        group: now.group.clone(),
        locked: now.locked,
        template: now.template,
        discards_changes: now.discards_changes,
        // Its contents are in the memory.
        firmware: now.firmware.clone(),
        sound: now.sound,
        controller: now.controller,
        priority: now.priority,
        network: now.network,
        quality: now.quality,
        reach: now.reach.clone(),
        forwards: now.forwards.clone(),
        open_to: now.open_to,
        shared_folder: now.shared_folder.clone(),
        shared_network: now.shared_network.clone(),
        // There is no memory of a machine that had one.
        real_disk: None,
        ..then.clone()
    };
    // The guest knows whether it has a gamepad.
    if [then, now]
        .iter()
        .any(|one| one.controller == Controller::Gamepad)
    {
        new.controller = then.controller;
    }
    // All networks are the same to the guest, but not whether there is one.
    if (then.network == Network::None) != (now.network == Network::None) {
        // The guest finds a card, but it leads nowhere until somebody wants that.
        new.network = match then.network {
            Network::None => Network::None,
            _ => Network::Isolated,
        };
        new.shared_network = None;
        new.reach = vec![];
        new.forwards = vec![];
        new.open_to = None;
        new.shared_folder = None;
    }
    // The guest still uses the addresses of that time, if it had any from here.
    if !then.network.can_share() {
        new.addresses = now.addresses.clone();
    }
    if !new.network.can_share() {
        new.addresses = None;
    }
    if new.network == Network::None {
        new.quality = Quality::Full;
    }
    new
}

impl Library {
    /// From the oldest to the newest
    pub fn snapshots(&self, entry: &Entry) -> Result<Vec<Snapshot>, String> {
        Ok(List::read(&entry.folder)?.snapshots)
    }

    /// Where the snapshots came from and what they take, and the same for what the
    /// machine has now. Also of a machine that runs.
    pub fn history(&self, entry: &Entry) -> Result<History, String> {
        let folder = &entry.folder;
        let List {
            snapshots: list,
            now_from,
            ..
        } = List::read(folder)?;
        let mut counted = BTreeSet::new();
        let space_of = |name: &str| {
            let path = folder.join(name);
            path.symlink_metadata()
                .map(|file| space(&file))
                .map_err(cannot("read", &path))
        };
        type Origin<'a> = (Option<u32>, &'a [Snapshot]);
        let mut step = |files, (from, earlier): Origin, state: Option<&str>| {
            let mut disks = 0;
            let chains = chains(folder, files)?;
            for file in chains.iter().flatten() {
                if counted.insert(file.clone()) {
                    disks += space_of(file)?;
                }
            }
            let size = SnapshotSize {
                disks,
                memory: state.map(space_of).transpose()?,
            };
            Ok::<_, String>(HistoryStep {
                before: origin(from, &chains, earlier),
                size,
            })
        };
        let mut snapshots = Vec::new();
        for (at, snapshot) in list.iter().enumerate() {
            let state = snapshot.has_memory.then(|| snapshot.state());
            let origin = (snapshot.from, &list[..at]);
            snapshots.push(step(&snapshot.disks, origin, state.as_deref())?);
        }
        let settings = entry.settings.as_ref().ok();
        let files = settings.map_or([None, None], files_now);
        // Nobody has claimed it, so its files can be those of an older version.
        let state_name = run::find_state(folder);
        let mut now = step(&files, (now_from, &list), state_name)?;
        let is_kept = |one: &Snapshot| {
            let state = state_name.map(|name| folder.join(name));
            state.is_some_and(|state| is_same_state(&state, &folder.join(one.state())))
        };
        if let Some(memory) = &mut now.size.memory
            && list.iter().any(is_kept)
        {
            *memory = 0;
        }
        Ok(History { snapshots, now })
    }

    /// Keeps the disks and the settings memory of a machine that does not run, and
    /// its memory if it is saved. A disk of fixed size becomes a growing one.
    pub fn take_snapshot(&self, entry: &Entry, name: &str) -> Result<Snapshot, String> {
        automatic::check_other_name(name)?;
        take(&mut self.claim(entry)?, name, false)
    }

    /// Gives a machine that does not run the disks and the settings memory of a
    /// snapshot, and its memory if it has it; then the machine is saved. What it
    /// has now is kept as a snapshot first.
    ///
    /// `program` is `vblub`, which finds out whether it can use the memory. It opens what the
    /// machine names, so [`Library::knowing`] has to come first.
    pub fn go_back(&self, entry: &Entry, name: &str, program: &Path) -> Result<WentBack, String> {
        self.go_back_for(entry, name, program, true)
    }

    /// The same. What it has now can also be kept until somebody deletes it.
    pub(crate) fn go_back_for(
        &self,
        entry: &Entry,
        name: &str,
        program: &Path,
        is_automatic: bool,
    ) -> Result<WentBack, String> {
        // Before anything changes
        let known = self.known()?;
        let went_back = self.go_back_unchecked(entry, name, is_automatic)?;
        let Some((has_memory, settings, kept)) = went_back else {
            return Ok(WentBack::NothingDifferent);
        };
        let mut only_disks = None;
        if has_memory && let Err(problem) = Running::check(self.claim(entry)?, program, known) {
            let mut claim = self.claim(entry)?;
            // The snapshot still has it.
            layers::remove(&claim.state())?;
            let mut settings = settings;
            for is_second in [false, true] {
                settings.set_disk_at(is_second, claim.settings.disk_at(is_second));
            }
            claim.change(settings)?;
            only_disks = Some(problem);
        }
        Ok(WentBack::Done { kept, only_disks })
    }

    /// Returns whether the snapshot has memory, the settings before, and the name
    /// of the snapshot that keeps everything else; None if nothing was different.
    pub(crate) fn go_back_unchecked(
        &self,
        entry: &Entry,
        name: &str,
        is_automatic: bool,
    ) -> Result<Option<(bool, Settings, Option<String>)>, String> {
        let folder = &entry.folder;
        let mut claim = self.claim(entry)?;
        if claim.settings.locked {
            return Err(LOCKED.into());
        }
        if claim.settings.discards_changes {
            return Err(DISCARDS.into());
        }
        let mut list = List::read(folder)?;
        let at = list.find(name)?;
        let snapshot = list.snapshots[at].clone();
        if snapshot.has_memory {
            // The list can come from somebody else. With impossible settings, nobody could
            // open the machine again.
            let new = settings_for_memory(&snapshot.settings, &claim.settings);
            new.check()
                .map_err(|problem| format!("the snapshot {name:?} is damaged: {problem}"))?;
        }
        if is_in(&claim, &snapshot)? {
            // It can still have come from another one with the same contents.
            let now = chains(folder, &files_now(&claim.settings))?;
            if origin(list.now_from, &now, &list.snapshots) != Some(at) {
                list.now_from = note_origin(Some(at), &now, &list.snapshots);
                list.write(folder)?;
            }
            return Ok(None);
        }
        let mut is_kept = claim.settings.disk == Disk::None
            && claim.settings.second_disk == Disk::None
            && !files::is_there(&claim.state());
        for other in &list.snapshots {
            is_kept = is_kept || is_in(&claim, other)?;
        }
        let kept = if is_kept {
            None
        } else {
            let start = format!("Before going back to {}", snapshot.name);
            let numbered = (2..).map(|n| format!(" {n}"));
            let mut ends = std::iter::once(String::new()).chain(numbered);
            let name = ends.find_map(|end| {
                let length = MAX_NAME - end.len();
                let start: String = start.chars().take(length).collect();
                let name = format!("{}{end}", start.trim_end());
                list.find(&name).is_err().then_some(name)
            });
            let name = name.expect("there are always more numbers");
            take(&mut claim, &name, is_automatic)?;
            step()?;
            Some(name)
        };
        let settings = claim.settings.clone();
        let mut list = List::read(folder)?;
        list.going_back = Some(snapshot.number);
        list.write(folder)?;
        step()?;
        let library = self.lock()?;
        self.finish_going_back(&library, entry, settings.clone())?;
        Ok(Some((snapshot.has_memory, settings, kept)))
    }

    /// Goes back to a snapshot if the machine is on its way there; every step
    /// can happen again. Returns the settings, which can be others then.
    ///
    /// What the machine has should be in a snapshot. If it is not, it moves to
    /// the trash.
    pub(crate) fn finish_going_back(
        &self,
        library: &LibraryLock,
        entry: &Entry,
        old: Settings,
    ) -> Result<Settings, String> {
        let folder = &entry.folder;
        let mut list = List::read(folder)?;
        let Some(number) = list.going_back else {
            return Ok(old);
        };
        let mut snapshots = list.snapshots.iter();
        let at = snapshots.position(|snapshot| snapshot.number == number);
        let at = at.ok_or_else(|| {
            format!(
                "{} is damaged: a snapshot is missing",
                folder.join(LIST).display()
            )
        })?;
        let snapshot = &list.snapshots[at];
        shaders::forget(folder)?;

        // First, because it does not belong to other disks.
        let state = folder.join(STATE);
        let state_then = folder.join(snapshot.state());
        if !(snapshot.has_memory && is_same_state(&state, &state_then)) && files::is_there(&state) {
            let mut others = list.snapshots.iter();
            if others.any(|other| is_same_state(&state, &folder.join(other.state()))) {
                layers::remove(&state)?;
            } else {
                self.trash_leftover(library, entry, STATE)?;
            }
            step()?;
        }
        let mut new = old.clone();
        if snapshot.has_memory {
            new = settings_for_memory(&snapshot.settings, &old);
        }
        for (is_second, layer) in [false, true].into_iter().zip(&snapshot.disks) {
            let disk = layer.as_ref().map_or(Disk::None, |_| Disk::Growing);
            new.set_disk_at(is_second, disk);
            for disk in [Disk::Growing, Disk::Fixed] {
                let file = disk.file_at(is_second).expect("it has a file");
                let path = folder.join(file);
                let layer = layer.as_ref().filter(|_| disk == Disk::Growing);
                if files::is_there(&path) {
                    if let Some(layer) = layer
                        && is_at(folder, file, layer)?
                    {
                        continue;
                    }
                    let is_empty = disk == Disk::Growing && images::prepare_freeze(&path, true)?;
                    if !is_empty {
                        self.trash_leftover(library, entry, file)?;
                    } else if layer.is_none() {
                        layers::remove(&path)?;
                    }
                }
                if let Some(layer) = layer {
                    layers::create_top(folder, file, layer)?;
                }
                layers::remove_number(&path)?;
                step()?;
            }
        }
        let path = folder.join(NVRAM);
        match read_nvram(&folder.join(snapshot.nvram()))? {
            Some(contents) => files::replace(&text(&path)?, |file| file.write_all(&contents))?,
            None => layers::remove(&path)?,
        }
        step()?;
        write_settings(folder, &new)?;
        step()?;
        if snapshot.has_memory && !files::is_there(&state) {
            layers::link(&state_then, &state)?;
            step()?;
        }
        let now = chains(folder, &files_now(&new))?;
        list.now_from = note_origin(Some(at), &now, &list.snapshots);
        list.going_back = None;
        list.write(folder)?;
        Ok(new)
    }

    fn create_in_trash(&self, _: &LibraryLock, name: &str) -> Result<PathBuf, String> {
        let place = free_place(&self.folder.join("trash"), name);
        fs::create_dir(&place).map_err(cannot("create", &place))?;
        run::create(&place)?;
        Ok(place)
    }

    fn trash_leftover(&self, _: &LibraryLock, entry: &Entry, file: &str) -> Result<(), String> {
        let path = entry.folder.join(file);
        if !files::is_there(&path) {
            return Ok(());
        }
        let file = path.file_name().unwrap_or_default().to_string_lossy();
        let place = free_place(&self.folder.join("trash"), format!("{}.{file}", entry.id));
        rename(&path, &place)
    }

    /// Removes a snapshot from a machine, whose disks stay as they are. The
    /// snapshot becomes a machine in the trash, whose place is returned; with
    /// memory, that machine is saved.
    pub fn delete_snapshot(&self, entry: &Entry, name: &str) -> Result<PathBuf, String> {
        let claim = self.claim_disks(entry)?;
        if claim.settings.locked {
            return Err(LOCKED.into());
        }
        let folder = &entry.folder;
        for disk in claim.settings.disk_files() {
            // Their files are replaced by others.
            images::refuse_saved(&folder.join(disk))?;
        }
        let mut list = List::read(folder)?;
        let at = list.find(name)?;
        let snapshot = &list.snapshots[at];
        let library = self.lock()?;
        let place = self.create_in_trash(&library, &format!("{}.snapshot", entry.id))?;
        for (is_second, layer) in [false, true].into_iter().zip(&snapshot.disks) {
            let growing = Disk::Growing.file_at(is_second).expect("it has a file");
            if let Some(layer) = layer {
                let mut needed = layers::below(folder, layer)?;
                needed.push(layer.clone());
                layers::share_layers(folder, &needed, &place)?;
                layers::create_top(&place, growing, layer)?;
            }
        }
        let nvram = folder.join(snapshot.nvram());
        let contents = read_nvram(&nvram)?;
        if snapshot.has_memory {
            layers::link(&folder.join(snapshot.state()), &place.join(STATE))?;
        }
        complete(&place, &snapshot.settings, contents.as_deref())?;
        drop(library);
        step()?;
        list.unfinished = Some(list.remove(folder, &claim.settings, at)?);
        list.write(folder)?;
        step()?;
        clean(folder)?;
        step()?;
        // Without the lock of the library, because it takes long. If it fails,
        // the machine works as before, and the next time tries it again.
        layers::merge_unmarked(folder, &claim.settings)?;
        layers::remove_shared(folder, &claim.settings, &place)?;
        Ok(place)
    }
}

/// Makes a machine of a folder with disks.
fn complete(place: &Path, settings: &Settings, nvram: Option<&[u8]>) -> Result<(), String> {
    if let Some(contents) = nvram {
        files::replace(&text(&place.join(NVRAM))?, |file| file.write_all(contents))?;
    }
    write_settings(place, settings)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        layers::tests::{Folder, SIZE, change, contents, give_number, known_number, number_of},
        settings,
        steps::kill_after,
    };

    /// Makes a file that an earlier version could have written.
    fn make_old(path: &Path, name: &str, versions: [u32; 2]) -> Vec<u8> {
        let [new, old] = versions.map(|version| format!("\"version\": {version},"));
        let json = fs::read_to_string(path).unwrap();
        assert!(
            json.contains(&new) && json.contains("\"mac-os-x\""),
            "{json}"
        );
        let name = format!("\"{name}\"");
        let json = json.replace(&new, &old).replace("\"mac-os-x\"", &name);
        fs::write(path, &json).unwrap();
        json.into_bytes()
    }

    #[test]
    fn files_with_the_systems_of_earlier_versions_stay_until_something_changes() {
        let folder = Folder::new("old-systems");
        let library = Library::open(&folder.0).unwrap();
        let firmware = folder.0.join("rom").to_str().unwrap().into();
        let mut settings = Settings::for_tests(firmware, Disk::Growing);
        let entry = library.create(&settings, SIZE).unwrap();
        let version = || List::read(&entry.folder).unwrap().version;
        library.take_snapshot(&entry, "Other").unwrap();
        assert_eq!(version(), FIRST_VERSION);
        settings.system = crate::System::MacOsX;
        library.change(&entry, &settings).unwrap();
        library.take_snapshot(&entry, "Mac OS X").unwrap();
        assert_eq!(version(), VERSION);

        let [list, own] = [LIST, "machine.json"].map(|name| entry.folder.join(name));
        let usual = [settings::VERSION, settings::USUAL_VERSION];
        let old_list = make_old(&list, "leopard", [VERSION, FIRST_VERSION]);
        let old = make_old(&own, "tiger", usual);
        let entry = library.find("Test").unwrap();
        assert_eq!(entry.settings, Ok(settings.clone()));
        let systems = |entry| -> Vec<_> {
            let snapshots = library.snapshots(entry).unwrap().into_iter();
            snapshots.map(|one| one.settings.system).collect()
        };
        let both = [crate::System::Other, crate::System::MacOsX];
        assert_eq!(systems(&entry), both);
        assert!(fs::read(&list).unwrap() == old_list && fs::read(&own).unwrap() == old);

        // Going back and more of them work, and write what this version writes.
        library.take_snapshot(&entry, "New").unwrap();
        assert_eq!(version(), VERSION);
        library.go_back_unchecked(&entry, "Mac OS X", true).unwrap();
        assert!(systems(&entry).starts_with(&both));
        library.delete_snapshot(&entry, "Mac OS X").unwrap();
        library.delete_snapshot(&entry, "New").unwrap();
        assert_eq!(version(), FIRST_VERSION);

        // Templates
        library.set_template(&entry, true).unwrap();
        let old = make_old(&own, "leopard", usual);
        let entry = library.find("Test").unwrap();
        assert!(entry.settings.as_ref().unwrap().template);
        let kind = crate::CloneKind::Full;
        let clone = library.clone_machine(&entry, "Clone", kind, false).unwrap();
        assert_eq!(clone.settings.unwrap().system, crate::System::MacOsX);
        assert!(fs::read(&own).unwrap() == old);
    }

    #[test]
    fn enlarged_disks_keep_their_size() {
        let folder = Folder::new("enlarge");
        let library = Library::open(&folder.0).unwrap();
        let firmware = folder.0.join("rom").to_str().unwrap().into();
        let settings = Settings::for_tests(firmware, Disk::Fixed);
        let entry = library.create(&settings, SIZE).unwrap();
        library.add_disk(&entry, Disk::Growing, SIZE).unwrap();
        change(&entry, Disk::Fixed, false, 1);
        change(&entry, Disk::Growing, true, 2);
        let sizes = || library.disk_sizes(&library.find("Test").unwrap());
        assert_eq!(sizes(), [Some(SIZE); 2]);
        library.enlarge_disk(&entry, false, SIZE + 512).unwrap();
        assert_eq!(sizes(), [Some(SIZE + 512), Some(SIZE)]);

        library.take_snapshot(&entry, "small").unwrap();
        let old = state(&entry.folder);
        for is_second in [false, true] {
            library.enlarge_disk(&entry, is_second, 2 * SIZE).unwrap();
            let problem = library.enlarge_disk(&entry, is_second, SIZE).unwrap_err();
            assert!(problem.contains("only become larger"), "{problem}");
        }
        assert_eq!(sizes(), [Some(2 * SIZE); 2]);
        let new = state(&entry.folder);
        for (old, new) in old.disks.iter().flatten().zip(new.disks.iter().flatten()) {
            let (start, end) = new.split_at(old.len());
            assert!(start == old && end.iter().all(|byte| *byte == 0));
        }
        // The disks are still empty, but larger than what is below them.
        library.take_snapshot(&entry, "large").unwrap();
        let clone = library
            .clone_machine(&entry, "Clone", crate::CloneKind::Linked, false)
            .unwrap();
        assert_eq!(library.disk_sizes(&clone), [Some(2 * SIZE); 2]);
        library.go_back_unchecked(&entry, "small", true).unwrap();
        assert!(state(&entry.folder) == old);
        library.go_back_unchecked(&entry, "large", true).unwrap();
        assert!(state(&entry.folder) == new);
    }

    /// Everything that a machine and its snapshots consist of
    #[derive(PartialEq)]
    struct State {
        disks: [Option<Vec<u8>>; 2],
        nvram: Option<Vec<u8>>,
        memory: Option<Vec<u8>>,
    }

    fn state(folder: &Path) -> State {
        let settings = crate::library::read_settings(folder).unwrap();
        let entry = Entry {
            id: "test".into(),
            folder: folder.into(),
            settings: Ok(settings.clone()),
            newer: None,
        };
        State {
            disks: [false, true].map(|is_second| {
                let disk = settings.disk_at(is_second);
                (disk != Disk::None).then(|| contents(&entry, disk, is_second))
            }),
            nvram: read_nvram(&folder.join(NVRAM)).unwrap(),
            memory: fs::read(folder.join(STATE)).ok(),
        }
    }

    fn state_of(folder: &Path, snapshot: &Snapshot) -> State {
        State {
            disks: snapshot.disks.each_ref().map(|layer| {
                let path = folder.join(layer.as_ref()?);
                let format = if path.extension() == Some("img".as_ref()) {
                    vblub_disk::BaseFormat::Raw
                } else {
                    vblub_disk::BaseFormat::Qcow2
                };
                let mut data = Vec::new();
                let mut image = images::open_base(&path, &format, 0).unwrap();
                image.read_to_end(&mut data).unwrap();
                Some(data)
            }),
            nvram: read_nvram(&folder.join(snapshot.nvram())).unwrap(),
            memory: fs::read(folder.join(snapshot.state())).ok(),
        }
    }

    /// A machine with three snapshots: one with a disk, one with two, and one
    /// after the first disk changed. Then everything changed again.
    fn example(folder: &Folder) -> (Library, Entry, Vec<State>) {
        let library = Library::open(&folder.0).unwrap();
        let firmware = folder.0.join("rom").to_str().unwrap().into();
        let settings = Settings::for_tests(firmware, Disk::Fixed);
        let entry = library.create(&settings, SIZE).unwrap();
        let nvram = entry.folder.join(NVRAM);
        let mut states = Vec::new();
        let mut note = || {
            states.push(state(&entry.folder));
            _ = fs::remove_file(entry.folder.join(STATE));
        };
        // The machine was saved then, and ran afterwards.
        let take = |name: &str, disk: &str| {
            give_number(&entry.folder, disk, name);
            fs::write(entry.folder.join(STATE), format!("memory {name}")).unwrap();
            let snapshot = library.take_snapshot(&entry, name).unwrap();
            assert!(snapshot.has_memory);
            for disk in ["disk.img", "disk.qcow2"] {
                layers::remove_number(&entry.folder.join(disk)).unwrap();
            }
        };
        change(&entry, Disk::Fixed, false, 1);
        take("one", "disk.img");
        note();
        library.add_disk(&entry, Disk::Fixed, SIZE).unwrap();
        change(&entry, Disk::Growing, false, 2);
        change(&entry, Disk::Fixed, true, 3);
        fs::write(&nvram, "two").unwrap();
        take("two", "disk.qcow2");
        note();
        change(&entry, Disk::Growing, false, 4);
        fs::write(&nvram, "three").unwrap();
        take("three", "disk.qcow2");
        note();
        change(&entry, Disk::Growing, false, 5);
        change(&entry, Disk::Growing, true, 6);
        fs::write(&nvram, "now").unwrap();
        states.push(state(&entry.folder));
        (library, entry, states)
    }

    fn trash(folder: &Folder) -> Vec<PathBuf> {
        let files = fs::read_dir(folder.0.join("trash")).unwrap();
        files.map(|file| file.unwrap().path()).collect()
    }

    /// A process that its guest took over can leave anything there.
    #[test]
    fn only_settings_memory_is_copied() {
        let folder = Folder::new("snapshots-nvram");
        let (library, entry, _) = example(&folder);
        let nvram = entry.folder.join(NVRAM);
        let precious = folder.0.join("precious");
        fs::write(&precious, "precious").unwrap();
        let refused = |what: &str| {
            let count = library.snapshots(&entry).unwrap().len();
            let clone = |kind| {
                library
                    .clone_machine(&entry, "Clone", kind, false)
                    .map(|_| ())
            };
            for result in [
                library.take_snapshot(&entry, "new").map(|_| ()),
                clone(crate::CloneKind::Linked),
                clone(crate::CloneKind::Full),
                crate::Running::start(library.claim(&entry).unwrap(), &precious, None).map(|_| ()),
            ] {
                let message = result.unwrap_err();
                assert!(message.contains(nvram.to_str().unwrap()), "{message}");
                assert!(message.contains(what), "{message}");
            }
            assert_eq!(library.snapshots(&entry).unwrap().len(), count);
            assert_eq!(library.list().unwrap().len(), 1);
            fs::remove_file(&nvram).unwrap();
        };
        fs::write(&nvram, vec![0; files::NVRAM_BYTES as usize + 1]).unwrap();
        refused("longer than 16384 bytes");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&precious, &nvram).unwrap();
            refused("it is a link");
            let made = std::process::Command::new("mkfifo").arg(&nvram).status();
            assert!(made.unwrap().success());
            refused("it is not an ordinary file");
            // Nor does a saved machine lead somewhere else.
            let state = entry.folder.join(STATE);
            std::os::unix::fs::symlink(&precious, &state).unwrap();
            let message = library.take_snapshot(&entry, "new").unwrap_err();
            assert!(
                message.contains("state is not an ordinary file"),
                "{message}"
            );
            fs::remove_file(&state).unwrap();
        }
        fs::write(&nvram, vec![7; files::NVRAM_BYTES as usize]).unwrap();
        library.take_snapshot(&entry, "new").unwrap();
        assert_eq!(fs::read(&precious).unwrap(), b"precious");
    }

    /// The machine and what is left of its snapshots are sound, and nothing is
    /// half done.
    #[track_caller]
    fn assert_sound(library: &Library, entry: &Entry, states: &[State]) {
        drop(library.claim(entry).unwrap());
        let list = List::read(&entry.folder).unwrap();
        assert!(list.going_back.is_none());
        for snapshot in &list.snapshots {
            let expected = &states[snapshot.number as usize - 1];
            assert!(state_of(&entry.folder, snapshot) == *expected);
            // Its saved machine still belongs to it, whatever was merged.
            let layer = entry.folder.join(snapshot.disks[0].as_ref().unwrap());
            if ["one", "two", "three"].contains(&&*snapshot.name) {
                assert_eq!(known_number(&layer).as_ref(), Some(&snapshot.name));
            }
        }
        let settings = crate::library::read_settings(&entry.folder).unwrap();
        assert!(layers::unused(&entry.folder, &settings).unwrap().is_empty());
        for item in fs::read_dir(&entry.folder).unwrap() {
            let name = item.unwrap().file_name().into_string().unwrap();
            assert!(!name.ends_with(".new"), "{name}");
            if let Some(layer) = name.strip_suffix(".saved") {
                assert!(entry.folder.join(layer).exists(), "{name}");
            }
        }
    }

    /// As if it was saved with what it has now
    fn save_now(entry: &Entry, states: &mut Vec<State>) {
        give_number(&entry.folder, "disk.qcow2", "now");
        fs::write(entry.folder.join(STATE), "memory now, longer").unwrap();
        states.pop();
        states.push(state(&entry.folder));
    }

    #[test]
    fn going_back_can_stop_anywhere() {
        // To each snapshot from the last state, of a machine that is off or saved
        for (target, is_saved) in (0..3).flat_map(|n| [(n, false), (n, true)]) {
            for steps in 0.. {
                let folder = Folder::new(&format!("back-{target}-{is_saved}-{steps}"));
                let (library, entry, mut states) = example(&folder);
                if is_saved {
                    save_now(&entry, &mut states);
                }
                let name = ["one", "two", "three"][target];
                let result = kill_after(steps, || library.go_back_unchecked(&entry, name, true));
                assert_sound(&library, &entry, &states);
                // It is as before, or all of it went back. Then a snapshot keeps
                // what there was; that is checked above.
                let now = state(&entry.folder);
                let is_back = now == states[target];
                assert!(is_back || now == states[3], "{steps}");
                if is_back {
                    assert_eq!(library.snapshots(&entry).unwrap().len(), 4);
                }
                assert!(trash(&folder).is_empty());
                if is_saved || is_back {
                    let number = number_of(&entry.folder, "disk.qcow2").unwrap();
                    assert_eq!(number, if is_back { name } else { "now" });
                }
                let Ok(result) = result else {
                    continue;
                };
                assert!(is_back && steps >= 10);
                let kept = format!("Before going back to {name}");
                let (has_memory, _, new) = result.unwrap();
                assert!(has_memory && new.as_ref() == Some(&kept));
                // Nothing is different now.
                assert_eq!(library.go_back_unchecked(&entry, name, true), Ok(None));
                // To everything that there is, and nothing new has to be kept.
                for (name, expected) in ["one", "two", "three", &kept].iter().zip(&states) {
                    if let Some((_, _, kept)) =
                        library.go_back_unchecked(&entry, name, true).unwrap()
                    {
                        assert_eq!(kept, None);
                    }
                    assert!(state(&entry.folder) == *expected);
                }
                assert_sound(&library, &entry, &states);
                assert!(trash(&folder).is_empty());
                break;
            }
        }
    }

    /// Three snapshots with memory: without the middle or the oldest one, the
    /// machine still goes back to each that is left.
    #[test]
    fn snapshots_outlive_each_other() {
        for deleted in [&["two"][..], &["one"], &["two", "one"], &["one", "two"]] {
            let folder = Folder::new(&format!("outlive-{}", deleted.join("-")));
            let (library, entry, states) = example(&folder);
            for name in deleted {
                library.delete_snapshot(&entry, name).unwrap();
            }
            for (name, expected) in ["one", "two", "three"].iter().zip(&states) {
                if deleted.contains(name) {
                    continue;
                }
                library
                    .go_back_unchecked(&entry, name, true)
                    .unwrap()
                    .unwrap();
                assert!(state(&entry.folder) == *expected);
                let number = number_of(&entry.folder, "disk.qcow2");
                assert_eq!(number.as_deref(), Some(*name));
            }
            // Those in the trash have their memory, too.
            for place in trash(&folder) {
                assert!(states[..3].contains(&state(&place)));
                let number = number_of(&place, "disk.qcow2").unwrap();
                assert!(deleted.contains(&&*number));
            }
        }
    }

    /// Without any snapshot, nothing is left of them but the disks of fixed
    /// size, whether they had memory or not.
    #[test]
    fn deleted_snapshots_leave_no_layers() {
        let folder = Folder::new("all-deleted");
        let (library, entry, states) = example(&folder);
        for name in ["two", "one", "three"] {
            library.delete_snapshot(&entry, name).unwrap();
        }
        assert!(state(&entry.folder) == states[3]);
        for disk in ["disk.qcow2", "disk2.qcow2"] {
            let below = layers::below(&entry.folder, disk).unwrap();
            assert!(below.len() == 1 && below[0].ends_with(".img"), "{below:?}");
        }
        let files = fs::read_dir(&entry.folder).unwrap();
        let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
        let is_left = |name: &String| name.starts_with("state-") || name.starts_with("nvram-");
        assert_eq!(names.filter(is_left).count(), 0);
        assert_eq!(library.snapshots(&entry), Ok(vec![]));
    }

    /// Whatever makes the disks smaller or independent leaves the memory of the
    /// snapshots usable.
    #[test]
    fn other_work_leaves_snapshots_alone() {
        let folder = Folder::new("other-work");
        let (library, entry, states) = example(&folder);
        library.compact(&entry).unwrap();
        library.detach(&entry).unwrap();
        for kind in [crate::CloneKind::Linked, crate::CloneKind::Full] {
            let name = format!("{kind:?}");
            library.clone_machine(&entry, &name, kind, false).unwrap();
        }
        // The clone froze the disks again, but changed nothing.
        assert!(state(&entry.folder) == states[3]);
        for (name, expected) in ["one", "two", "three"].iter().zip(&states) {
            library
                .go_back_unchecked(&entry, name, true)
                .unwrap()
                .unwrap();
            assert!(state(&entry.folder) == *expected);
            let number = number_of(&entry.folder, "disk.qcow2");
            assert_eq!(number.as_deref(), Some(*name));
            // A saved machine needs its disks as they are.
            assert!(library.compact(&entry).is_err() && library.detach(&entry).is_err());
        }
    }

    #[test]
    fn history_knows_where_all_came_from() {
        let folder = Folder::new("history");
        let (library, entry, _) = example(&folder);
        let history = || {
            let entry = library.with_id(&entry.id).unwrap();
            let history = library.history(&entry).unwrap();
            let before: Vec<_> = history.snapshots.iter().map(|one| one.before).collect();
            (before, history.now.before, history)
        };
        let (before, now, all) = history();
        assert_eq!((&before[..], now), (&[None, Some(0), Some(1)][..], Some(2)));
        // The same while the machine runs, which locks its disks
        let disk = entry.folder.join("disk.qcow2");
        let running = images::open(&disk, vblub_disk::Access::Write).unwrap();
        let (while_running, now, _) = history();
        assert_eq!(while_running, before);
        assert_eq!(now, if cfg!(windows) { None } else { Some(2) });
        drop(running);
        for step in &all.snapshots {
            assert!(step.size.disks > 0 && step.size.memory.is_some_and(|size| size > 0));
        }
        assert!(all.now.size.disks > 0 && all.now.size.memory.is_none());
        library.take_snapshot(&entry, "four").unwrap();
        library.take_snapshot(&entry, "five").unwrap();
        let (before, now, all) = history();
        assert_eq!((before[3], before[4], now), (Some(2), Some(3), Some(4)));
        // Nothing changed since the one before it.
        assert_eq!(all.snapshots[4].size, SnapshotSize::default());
        // Back to the first one, a branch begins there.
        library.go_back_unchecked(&entry, "one", true).unwrap();
        let (_, now, all) = history();
        assert_eq!((now, all.now.size.memory), (Some(0), Some(0)));
        library.take_snapshot(&entry, "branch").unwrap();
        let (before, now, _) = history();
        assert_eq!((before[5], now), (Some(0), Some(5)));
        // As if it ran and was switched off since
        fs::remove_file(entry.folder.join(STATE)).unwrap();
        // Those after a deleted one belong to the one before it.
        library.delete_snapshot(&entry, "two").unwrap();
        let (before, ..) = history();
        assert_eq!(before, [None, Some(0), Some(1), Some(2), Some(0)]);
        library.delete_snapshot(&entry, "one").unwrap();
        let (before, now, _) = history();
        assert_eq!(before, [None, Some(0), Some(1), None]);
        assert_eq!(now, Some(3));
    }

    /// Several with the same disks say nothing about which one the machine came from.
    #[test]
    fn a_branch_begins_where_the_person_went_back_to() {
        let folder = Folder::new("branches");
        let (library, entry, _) = example(&folder);
        let origins = || {
            let entry = library.with_id(&entry.id).unwrap();
            let history = library.history(&entry).unwrap();
            let snapshots = library.snapshots(&entry).unwrap().into_iter();
            let mut names: Vec<_> = snapshots.map(|one| one.name).collect();
            names.push("now".into());
            let steps = history.snapshots.iter().chain([&history.now]);
            let origins = names.iter().zip(steps).map(|(name, step)| {
                let before = step.before.map_or("-", |at| &*names[at]);
                format!("{name}<{before}")
            });
            origins.collect::<Vec<_>>().join(" ")
        };
        let version = || List::read(&entry.folder).unwrap().version;
        for name in ["one", "two", "three"] {
            library.delete_snapshot(&entry, name).unwrap();
        }
        let nvram = |contents: &str| fs::write(entry.folder.join(NVRAM), contents).unwrap();
        // Only the settings memory differs, and between "a" and "b" nothing.
        library.take_snapshot(&entry, "a").unwrap();
        library.take_snapshot(&entry, "b").unwrap();
        nvram("c");
        library.take_snapshot(&entry, "c").unwrap();
        assert_eq!(origins(), "a<- b<a c<b now<c");
        assert_eq!(version(), FIRST_VERSION);
        library.go_back_unchecked(&entry, "a", true).unwrap();
        assert_eq!(origins(), "a<- b<a c<b now<a");
        assert_eq!(version(), VERSION);
        // Nothing is different, but the person chose it.
        let same = library.go_back_unchecked(&entry, "b", true).unwrap();
        assert!(same.is_none());
        assert_eq!(origins(), "a<- b<a c<b now<b");
        library.go_back_unchecked(&entry, "a", true).unwrap();
        library.take_snapshot(&entry, "d").unwrap();
        assert_eq!(origins(), "a<- b<a c<b d<a now<d");
        // The guest writes, so the disk of the next one is another.
        library.go_back_unchecked(&entry, "b", true).unwrap();
        change(&entry, Disk::Growing, false, 9);
        library.take_snapshot(&entry, "e").unwrap();
        assert_eq!(origins(), "a<- b<a c<b d<a e<b now<e");
        library.go_back_unchecked(&entry, "c", true).unwrap();
        assert_eq!(origins(), "a<- b<a c<b d<a e<b now<c");

        // Those of a deleted one belong to the one before it, or to none.
        library.delete_snapshot(&entry, "b").unwrap();
        assert_eq!(origins(), "a<- c<a d<a e<a now<c");
        library.delete_snapshot(&entry, "a").unwrap();
        assert_eq!(origins(), "c<- d<- e<- now<c");
        // Its number comes again, and is another one.
        library.delete_snapshot(&entry, "e").unwrap();
        library.take_snapshot(&entry, "f").unwrap();
        assert_eq!(origins(), "c<- d<- f<c now<f");
        library.delete_snapshot(&entry, "d").unwrap();
        assert_eq!(origins(), "c<- f<c now<f");
        assert_eq!(version(), FIRST_VERSION);
    }

    /// Whatever was kept before is where it was after going back, wherever that ends.
    #[test]
    fn going_back_can_stop_anywhere_and_keeps_the_branch() {
        for steps in 0.. {
            let folder = Folder::new(&format!("branch-{steps}"));
            let (library, entry, _) = example(&folder);
            library.take_snapshot(&entry, "four").unwrap();
            fs::write(entry.folder.join(NVRAM), "five").unwrap();
            library.take_snapshot(&entry, "five").unwrap();
            let result = kill_after(steps, || library.go_back_unchecked(&entry, "four", true));
            let is_back = !matches!(library.claim(&entry).map(|claim| {
                read_nvram(&claim.folder.join(NVRAM)).unwrap()
            }), Ok(Some(nvram)) if nvram == b"five");
            let history = library.history(&library.with_id(&entry.id).unwrap());
            let expected = if is_back { 3 } else { 4 };
            assert_eq!(history.unwrap().now.before, Some(expected), "{steps}");
            if result.is_ok() {
                assert!(is_back && steps > 2);
                break;
            }
        }
    }

    #[test]
    fn automatic_ones_make_room() {
        let automatic = crate::Automatic {
            often: crate::Often::Hour,
            kept: 2,
        };
        // "one" and "two" were automatic, "three" was not.
        let mark = |entry: &Entry| {
            let mut list = List::read(&entry.folder).unwrap();
            for one in &mut list.snapshots[..2] {
                one.is_automatic = true;
            }
            list.write(&entry.folder).unwrap();
        };
        for steps in 0.. {
            let folder = Folder::new(&format!("automatic-{steps}"));
            let (library, entry, mut states) = example(&folder);
            mark(&entry);
            // It is saved, as a machine that runs is then.
            save_now(&entry, &mut states);
            let mut claim = library.claim(&entry).unwrap();
            let result = kill_after(steps, || crate::automatic::take(&mut claim, automatic));
            drop(claim);
            drop(library.claim(&entry).unwrap());
            assert!(state(&entry.folder) == states[3], "{steps}");
            let numbers = |entry: &Entry| {
                let snapshots = library.snapshots(entry).unwrap();
                snapshots.iter().map(|one| one.number).collect::<Vec<_>>()
            };
            let left = numbers(&entry);
            // Those that are there are whole, and the one of somebody always is.
            assert!(left.contains(&3), "{left:?}");
            for snapshot in library.snapshots(&entry).unwrap() {
                let expected = &states[snapshot.number as usize - 1];
                assert!(state_of(&entry.folder, &snapshot) == *expected);
            }
            if result.is_err() {
                continue;
            }
            assert!(steps > 12);
            assert_eq!(left, [2, 3, 4]);
            assert!(!entry.folder.join("state-1").exists());
            // Not even in the trash
            assert!(trash(&folder).is_empty());
            // The next one takes the second away, whose layer merges.
            let mut claim = library.claim(&entry).unwrap();
            crate::automatic::take(&mut claim, automatic).unwrap();
            drop(claim);
            assert_eq!(numbers(&entry), [3, 4, 5]);
            for (name, expected) in [("three", &states[2]), ("Automatic 1", &states[3])] {
                library
                    .go_back_unchecked(&entry, name, true)
                    .unwrap()
                    .unwrap();
                assert!(state(&entry.folder) == *expected);
            }
            break;
        }
    }

    #[test]
    fn automatic_ones_leave_a_place_free() {
        let folder = Folder::new("automatic-room");
        let (library, entry, _) = example(&folder);
        let fill = |count: usize, is_automatic: bool| {
            let mut list = List::read(&entry.folder).unwrap();
            let last = list.snapshots.last().unwrap().clone();
            while list.snapshots.len() < count {
                let number = list.snapshots.len() as u32 + 1;
                list.snapshots.push(Snapshot {
                    number,
                    name: format!("more {number}"),
                    has_memory: false,
                    is_automatic,
                    ..last.clone()
                });
            }
            list.write(&entry.folder).unwrap();
        };
        let kept = |kept| crate::Automatic {
            often: crate::Often::Day,
            kept,
        };
        let check = |kept| {
            let claim = library.claim(&entry).unwrap();
            crate::automatic::check_room(&claim, kept)
        };
        fill(48, false);
        assert_eq!(check(kept(1)), Ok("Automatic 1".into()));
        // Somebody could take any number in older versions.
        let mut list = List::read(&entry.folder).unwrap();
        let old = std::mem::replace(
            &mut list.snapshots[0].name,
            format!("Automatic {}", u32::MAX),
        );
        list.snapshots[1].name = "Automatic 1".into();
        list.write(&entry.folder).unwrap();
        assert_eq!(check(kept(1)), Ok("Automatic 2".into()));
        list.snapshots[0].name = old;
        list.snapshots[1].name = "Something".into();
        list.write(&entry.folder).unwrap();
        fill(49, true);
        // Another one would take its place.
        assert!(check(kept(1)).is_ok());
        assert!(check(kept(2)).unwrap_err().contains("49 snapshots"));
    }

    #[test]
    fn space_is_looked_at_before() {
        let (enough, too_little) = (Some(1536 << 20), Some((1536 << 20) - 1));
        assert_eq!(check_space(1024, enough), Ok(()));
        assert_eq!(check_space(1024, None), Ok(()));
        let problem = check_space(1024, too_little).unwrap_err();
        assert!(
            problem.contains("up to 1.6 GB, and only 1.6 GB"),
            "{problem}"
        );
    }

    /// What somebody closed since then stays closed.
    #[test]
    fn memory_opens_nothing() {
        let complete = |name| {
            let start = if cfg!(windows) { "C:\\" } else { "/" };
            format!("{start}{name}")
        };
        let then = Settings {
            memory: 512,
            network: Network::Nat,
            quality: Quality::Modem,
            addresses: Some(crate::OwnAddresses {
                machine: [10, 1, 2, 3].into(),
                router: None,
                name_servers: vec![],
            }),
            forwards: vec!["2222:22".parse().unwrap()],
            open_to: Some("192.168.1.0/24".parse().unwrap()),
            shared_folder: Some(complete("then")),
            dvd: Some(complete("disc")),
            ..Settings::for_tests(complete("then"), Disk::Growing)
        };
        let now = Settings {
            name: "Now".into(),
            network: Network::Isolated,
            ..Settings::for_tests(complete("now"), Disk::Growing)
        };
        let new = settings_for_memory(&then, &now);
        let expected = Settings {
            memory: 512,
            dvd: then.dvd.clone(),
            addresses: then.addresses.clone(),
            mac_address: then.mac_address,
            ..now.clone()
        };
        assert_eq!(new, expected);
        assert_eq!(settings_for_memory(&then, &new), new);
        // Also a list of ports of this computer
        let open = Settings {
            network: Network::Host,
            reach: vec!["8080".parse().unwrap()],
            ..now.clone()
        };
        let new = settings_for_memory(&open, &now);
        assert_eq!((new.network, new.reach), (Network::Isolated, vec![]));
        assert_eq!(settings_for_memory(&now, &open).reach, open.reach);
        let without = Settings {
            network: Network::None,
            ..now
        };
        let new = settings_for_memory(&then, &without);
        assert_eq!((new.network, new.check()), (Network::Isolated, Ok(())));
        assert!(new.forwards.is_empty() && new.open_to.is_none() && new.shared_folder.is_none());
        // The other way round, all of it goes, because the guest had no card.
        let new = settings_for_memory(&without, &then);
        assert_eq!((new.network, new.check()), (Network::None, Ok(())));
        assert!(new.forwards.is_empty() && new.open_to.is_none() && new.shared_folder.is_none());
    }

    /// The machine stays as it is, and can be opened.
    #[test]
    fn impossible_settings_of_a_snapshot_change_nothing() {
        let folder = Folder::new("snapshots-impossible");
        let (library, entry, _) = example(&folder);
        let good = List::read(&entry.folder).unwrap();
        assert!(good.snapshots[0].name == "one" && good.snapshots[0].has_memory);
        let before = crate::library::read_settings(&entry.folder).unwrap();
        for spoil in [
            |settings: &mut Settings| settings.memory = 0,
            |settings: &mut Settings| settings.gpu_rom = Some("not/complete".into()),
        ] {
            let mut list = List::read(&entry.folder).unwrap();
            list.snapshots = good.snapshots.clone();
            spoil(&mut list.snapshots[0].settings);
            list.write(&entry.folder).unwrap();
            let problem = library.go_back_unchecked(&entry, "one", true).unwrap_err();
            assert!(problem.contains("\"one\" is damaged"), "{problem}");
            let now = crate::library::read_settings(&entry.folder).unwrap();
            assert_eq!(now, before);
        }
        let mut list = good;
        list.write(&entry.folder).unwrap();
        library.go_back_unchecked(&entry, "one", true).unwrap();
    }

    #[test]
    fn deleting_can_stop_anywhere() {
        for target in 0..3 {
            for steps in 0.. {
                let folder = Folder::new(&format!("delete-{target}-{steps}"));
                let (library, entry, states) = example(&folder);
                let name = ["one", "two", "three"][target];
                let result = kill_after(steps, || library.delete_snapshot(&entry, name));
                assert_sound(&library, &entry, &states);
                assert!(state(&entry.folder) == states[3]);
                if let Ok(place) = result {
                    assert!(state(&place) == states[target]);
                    assert!(state(&place).memory.is_some());
                    let layer = layers::below(&place, "disk.qcow2").unwrap().pop();
                    let number = known_number(&place.join(layer.unwrap()));
                    assert_eq!(number.as_deref(), Some(name));
                    assert!(steps >= 2);
                    // The others can go, too, and then nothing is left of them
                    // but the disks of fixed size.
                    for name in ["one", "two", "three"] {
                        _ = library.delete_snapshot(&entry, name);
                        assert_sound(&library, &entry, &states);
                        assert!(state(&entry.folder) == states[3]);
                    }
                    for (disk, layers) in [("disk.qcow2", 1), ("disk2.qcow2", 1)] {
                        let below = layers::below(&entry.folder, disk).unwrap();
                        assert_eq!(below.len(), layers, "{below:?}");
                        assert!(below[0].ends_with(".img"));
                    }
                    assert!(library.snapshots(&entry).unwrap().is_empty());
                    break;
                }
            }
        }
    }

    #[test]
    fn taking_can_stop_anywhere() {
        for steps in 0.. {
            let folder = Folder::new(&format!("take-{steps}"));
            let (library, entry, mut states) = example(&folder);
            save_now(&entry, &mut states);
            let result = kill_after(steps, || library.take_snapshot(&entry, "four"));
            // Whenever it ends, the machine can go on.
            drop(library.claim(&entry).unwrap());
            assert_eq!(number_of(&entry.folder, "disk.qcow2").unwrap(), "now");
            states.push(state(&entry.folder));
            assert!(states[3] == states[4]);
            assert_sound(&library, &entry, &states);
            assert_eq!(trash(&folder).len(), 0);
            if result.is_ok() {
                assert_eq!(library.snapshots(&entry).unwrap().len(), 4);
                break;
            }
            library.take_snapshot(&entry, "four").unwrap();
            assert_sound(&library, &entry, &states);
        }
    }

    /// A folder from somebody else must not lead to files outside of it.
    #[test]
    fn strange_names_touch_nothing() {
        let folder = Folder::new("snapshot-names");
        let (library, entry, _) = example(&folder);
        let victim = folder.0.join("machines/x");
        fs::write(&victim, "precious").unwrap();
        let path = entry.folder.join(LIST);
        let good = fs::read_to_string(&path).unwrap();
        for name in ["../x", "..\\x", victim.to_str().unwrap(), "x", ""] {
            for going_back in [None, Some(1)] {
                let mut list: List = serde_json::from_str(&good).unwrap();
                list.snapshots[0].disks[1] = Some(name.into());
                list.going_back = going_back;
                list.write(&entry.folder).unwrap();
                for problem in [
                    library.claim(&entry).map(|_| ()).unwrap_err(),
                    library
                        .go_back_unchecked(&entry, "one", true)
                        .map(|_| ())
                        .unwrap_err(),
                    library
                        .delete_snapshot(&entry, "one")
                        .map(|_| ())
                        .unwrap_err(),
                ] {
                    assert!(problem.contains("impossible name"), "{name}: {problem}");
                }
                assert_eq!(fs::read(&victim).unwrap(), b"precious");
                assert!(!victim.metadata().unwrap().permissions().readonly());
            }
        }
        assert!(trash(&folder).is_empty());
        fs::write(&path, good).unwrap();
        drop(library.claim(&entry).unwrap());
    }

    #[test]
    fn snapshots_are_refused_in_time() {
        let folder = Folder::new("refused");
        let (library, entry, states) = example(&folder);
        let refused = |result: Result<Snapshot, String>, part: &str| {
            let message = result.unwrap_err();
            assert!(message.contains(part), "{message}");
        };
        refused(library.take_snapshot(&entry, "TWO"), "already a snapshot");
        refused(library.take_snapshot(&entry, " x"), "spaces");
        assert!(library.go_back_unchecked(&entry, "four", true).is_err());
        let state_file = entry.folder.join(STATE);
        fs::write(&state_file, "saved").unwrap();
        assert!(library.delete_snapshot(&entry, "one").is_err());
        fs::remove_file(&state_file).unwrap();
        let settings = crate::library::read_settings(&entry.folder).unwrap();
        let locked = Settings {
            locked: true,
            ..settings
        };
        library.change(&entry, &locked).unwrap();
        let back = library.go_back_unchecked(&entry, "one", true);
        assert_eq!(back, Err(LOCKED.into()));
        assert_eq!(library.delete_snapshot(&entry, "one"), Err(LOCKED.into()));
        assert_sound(&library, &entry, &states);
        // Nothing changes by taking one.
        for number in 3..MAX_SNAPSHOTS {
            library.take_snapshot(&entry, &format!("{number}")).unwrap();
        }
        refused(library.take_snapshot(&entry, "last"), "50 snapshots");
        let disk = layers::below(&entry.folder, "disk.qcow2").unwrap();
        assert_eq!(disk.len(), 4, "empty disks add no layers");
    }
}
