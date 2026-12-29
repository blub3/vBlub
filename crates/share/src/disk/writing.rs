//! What a guest changes in a folder of the host.
//!
//! Nothing of the owner's is removed for good:
//! - The guest never writes into a file of the owner. It writes into a second one, a
//!   draft among the kept files. When the guest closes or flushes it, the two change
//!   places in one step. The old version is then where the draft was, and gets a name of
//!   its own at once, because the owner can be cleaning up there.
//! - A flush does that with an unfinished file, too, as on a real disk. Mac OS 9 flushes
//!   all open files of the volume when one program saves. So if the process ends while a
//!   guest writes, the old version is in place only if nobody has flushed since; else
//!   what was there at the last flush is in place, and the owner's version is kept.
//! - After a flush the file stays open. What the guest writes then goes into a new
//!   draft, never into the file in place. The old version is now the guest's own, so
//!   it is removed when that draft comes to its place: however often a guest saves,
//!   only the owner's version is kept.
//! - If a flush fails, the draft stays the open file, and the next flush tries again.
//! - If the owner has changed the file since the guest saved it, the next draft begins
//!   with what the guest has open, and comes to a place beside the owner's version.
//! - The two parts of a file belong together. If one is closed or flushed while the
//!   other has unfinished writing, it waits. Then both come in one command.
//! - Deleting is moving to the kept files. Nothing is ever moved over something else.
//! - What came out of each step is checked after it. If it is not the expected
//!   file, because the owner was faster, the step is taken back.
//! - A program of the owner that has the old version open goes on writing into it, among
//!   the kept ones. That is not lost, and the owner hears of it, as long as the machine
//!   runs and uses the folder.
//! - Only what the guest itself has made in this run, and nobody has changed since,
//!   is removed. It is moved to the kept files first and checked there.
//!
//! - The owner's old version stays open until it has its name. If somebody cleans up so
//!   fast that it loses the last one, and the command cannot go on, it is written back
//!   to its place, if need be into the room of the guest's version. If that fails, too,
//!   writing ends, and it stays open until that works.
//!
//! So the process can end after any call: each version of the owner is then whole, in its
//! place or among the kept ones. Only if somebody is cleaning up just then, and the disk
//! is full, there is a time in which it must not end.

use super::{
    Disk, Error, Found, Id, Identity, Kind, MAX_CHILDREN, MAX_DEPTH, MAX_NAMES, Metadata,
    NoWriting, Node, Notice, Open, OpenPart, Part, ROOT, Result, Space, calls,
    calls::Place,
    check, check_metadata, double, error,
    kept::{self, Kept, Limits, beside, cost, free_name, is_there, number_of},
    lock, names, open as open_file, refuse_away, space, type_and_creator,
};
use crate::{
    double::{Finder, Head},
    folder::Change,
};
use cap_fs_ext::DirExt;
use cap_std::fs::Dir;
use std::{
    collections::{BTreeMap, VecDeque},
    ffi::{OsStr, OsString},
    fs::File,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::Path,
    sync::{
        Arc, Condvar, Mutex, MutexGuard, TryLockError,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};

/// macOS keeps both parts of a file in one, so they have one draft together.
/// Elsewhere the second part is a file of its own.
const BOTH_IN_ONE: bool = cfg!(target_os = "macos");

/// Names that are remembered because the guest only knows them in short
const MAX_LONG_NAMES: usize = 10_000;

/// Files that a double click can start, or folders that count as a program. The
/// owner may do that later, so a guest neither changes nor makes them. Also files that a
/// program such as Python loads by itself from the folder in which it runs, without a right
/// to be run.
#[rustfmt::skip]
const STARTS: &[&str] = &[
    "action", "afploc", "ahk", "air", "app", "appimage", "appinstaller", "application",
    "appref-ms", "appx", "appxbundle", "bash", "bat", "beam", "bundle", "chm", "cjs", "class",
    "cmd", "com", "command", "cpl", "csh", "deb", "deskthemepack", "desktop", "diagcab", "dll",
    "dylib", "exe", "fileloc", "fish", "flatpak", "flatpakref", "flatpakrepo", "framework",
    "ftploc", "gadget", "hta", "inetloc", "inf", "jar", "jnlp", "js", "jse", "kdelnk", "kext",
    "ksh", "library-ms", "lnk", "lua", "mjs", "mobileconfig", "mpkg", "msc", "msi", "msix",
    "msixbundle", "msp", "msu", "node", "ocx", "osax", "phar", "php", "pif", "pkg", "pl", "plugin",
    "pm", "prefpane", "ps1", "ps1xml", "psc1", "psd1", "psm1", "py", "pyc", "pyd", "pyo", "pyw",
    "pyz", "qlgenerator", "rb", "rbw", "rdp", "reg", "rpm", "run", "saver", "scf", "scpt", "scptd",
    "scr", "sct", "search-ms", "searchconnector-ms", "service", "settingcontent-ms", "sh", "shb",
    "shs", "snap", "so", "tcsh", "terminal", "theme", "themepack", "tool", "url", "vb", "vbe",
    "vbs", "vncloc", "wdgt", "webloc", "website", "wflow", "workflow", "wsc", "wsf", "wsh", "xbap",
    "xll", "xpi", "zsh",
];

/// Node looks for its parts in a folder with this name, and takes files with any ending.
const PARTS: &str = "node_modules";

/// Whether the host starts something with this name
fn starts(name: &OsStr) -> bool {
    let name = name.to_string_lossy().to_lowercase();
    // Windows does not see dots and spaces at the end.
    let name = name.trim_end_matches(['.', ' ']);
    let ending = name.rsplit_once('.').map(|(_, ending)| ending);
    name == PARTS || ending.is_some_and(|ending| STARTS.contains(&ending))
}

/// Git takes a folder with a file of this name and some others for a repository, without
/// any hidden name. The settings in it start programs as soon as somebody asks Git there,
/// and many terminals do that by themselves in each folder. So a guest never makes this
/// one, and without it the others are harmless.
const HEAD: &str = "HEAD";

/// Whether something with this name could make a repository of a folder, also on a disk
/// that takes small and large letters for the same
fn is_head(name: &OsStr) -> bool {
    name.eq_ignore_ascii_case(HEAD)
}

/// Whether the owner has the file here. The disk says which names are the same.
fn has_head(folder: &Dir) -> Result<bool> {
    Ok(look((folder, OsStr::new(HEAD)))?.is_some_and(|there| !there.is_dir()))
}

fn is_repository(folder: &Dir) -> Result<bool> {
    let is_there = |name| is_there(folder, OsStr::new(name));
    // The last one says that the other two are somewhere else.
    Ok(has_head(folder)? && (is_there("objects")? && is_there("refs")? || is_there("commondir")?))
}

/// By what a change shows: the length and both times. A program can set the first
/// time back, but not the second.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp {
    length: u64,
    pub modified: (i64, i64),
    pub changed: (i64, i64),
}

/// A file or folder at one moment
#[derive(Clone, Copy, Debug)]
struct State {
    found: Found,
    stamp: Stamp,
    /// The guest has written it in this run, and as far as anybody can tell nobody has
    /// changed it since.
    is_guests: bool,
    /// The same for certain. Only this may be removed for good.
    is_own: bool,
}

impl State {
    fn has_same_content(&self, other: &Metadata) -> bool {
        let stamp = stamp(other);
        // Moving a file changes the second time, and a folder is only a place.
        let is_same = |one: Stamp| (one.length, one.modified) == (stamp.length, stamp.modified);
        Found::of(other).is_some_and(|other| other.is_same(&self.found))
            && (self.found.is_folder || is_same(self.stamp))
    }

    /// What it counts among the kept
    fn cost(&self) -> u64 {
        match (self.is_own, self.found.is_folder) {
            (true, true) => 0,
            (false, true) => cost(0),
            // One of the guest's own only for some time
            (_, false) => cost(self.stamp.length),
        }
    }
}

pub fn stamp(metadata: &Metadata) -> Stamp {
    use cap_std::fs::MetadataExt;
    let modified = (metadata.mtime(), metadata.mtime_nsec());
    let changed = (metadata.ctime(), metadata.ctime_nsec());
    #[cfg(test)]
    let [modified, changed] = calls::trouble::times(modified, changed);
    Stamp {
        length: metadata.len(),
        modified,
        changed,
    }
}

/// What the guest has made. Folders have no stamp.
struct Own {
    found: Found,
    stamp: Option<Stamp>,
    /// Not after its date was set in place: that can have hidden a change of the owner.
    may_go: bool,
}

/// A second file, in the place where the old version will be kept
struct Draft {
    folder: Dir,
    name: OsString,
    found: Found,
    /// What it takes the place of. None: nothing is there yet.
    base: Option<State>,
    parts: [Option<Open>; 2],
    /// Which parts the guest has written into since it closed or flushed them
    unfinished: [bool; 2],
    /// In front of the resources, if they are a file of their own
    head: Option<Head>,
    /// What it counts among the kept, and what the old version will
    charged: u64,
    promised: u64,
    /// Where the old version is, once this has come to its place
    old: Option<OsString>,
    /// Bytes of holes. They are counted already, and get their place on the disk later.
    holes: u64,
    /// The guest has set the time since it wrote.
    modified: Option<SystemTime>,
    /// When it wrote last
    written: SystemTime,
    /// How it was when it was whole
    sealed: Option<Stamp>,
    /// Once the disk has failed to take it, a second try can say that all is well,
    /// although a part is missing. So this never gets to its place.
    is_doubtful: bool,
    /// It is not where it was made, and can be in the owner's place, where they write into
    /// it. So the guest does not write into it any more.
    is_away: bool,
}

impl Draft {
    fn place(&self) -> Place<'_> {
        (&self.folder, &self.name)
    }

    /// The name of the owner's version that this has replaced, without "._"
    fn owners_version(&self, part: Part) -> Option<OsString> {
        let old = self.old.as_ref()?.as_bytes();
        let start = if part == Part::Resources { 2 } else { 0 };
        let is_owners = self.base.is_some_and(|base| !base.is_own);
        is_owners.then(|| OsStr::from_bytes(&old[start..]).into())
    }

    fn file(&self) -> Result<&File> {
        let open = self.parts.iter().flatten().next();
        open.map(|open| &open.file).ok_or(Error::Broken)
    }

    fn check_home(&self) -> Result<()> {
        (!self.is_away).then_some(()).ok_or(Error::Broken)
    }

    /// The head says how long the resources are.
    fn write_head(&mut self) -> Result<()> {
        self.check_home()?;
        let length = self.parts[Part::Resources as usize].as_ref();
        let length = length.and_then(|open| open.length).unwrap_or(0);
        if let Some(head) = &mut self.head {
            head.set_length(length.try_into().map_err(|_| Error::Full)?);
            let bytes = std::mem::take(&mut head.bytes);
            let written = self
                .file()
                .and_then(|file| calls::write_at(file, 0, &bytes).map_err(error));
            if let Some(head) = &mut self.head {
                head.bytes = bytes;
            }
            written?;
        }
        Ok(())
    }

    /// Everything is written. After this the file is whole on the disk.
    fn seal(&mut self) -> Result<()> {
        if self.is_doubtful {
            return Err(Error::Broken);
        }
        self.sealed = None;
        self.write_head()?;
        // An exact time of our own: any later change by somebody else has another
        // one, also if the system counts in coarse steps.
        // It also hides an earlier one, but nobody else has a reason to write into an
        // unfinished file of the guest among the kept ones.
        let modified = self.modified.unwrap_or_else(SystemTime::now);
        calls::set_modified(self.file()?, modified).map_err(error)?;
        self.sync()?;
        let file = self.file()?;
        self.sealed = Some(stamp(&Metadata::from_file(file).map_err(error)?));
        Ok(())
    }

    fn sync(&mut self) -> Result<()> {
        let result = calls::sync(self.file()?);
        self.is_doubtful |= result.is_err();
        result.map_err(error)
    }
}

/// A file that forks of the guest have open. All see the same content.
struct Live {
    /// None: the owner has taken the place, and this goes on beside it.
    file: Option<Id>,
    parent: Id,
    host: OsString,
    /// The name that the guest has opened. `host` is another one after a conflict.
    opened: OsString,
    /// The guest has deleted it.
    is_gone: bool,
    /// The owner knows that this cannot be saved any more.
    is_told: bool,
    /// What this has brought to its place, for each draft. If something else is there
    /// now, that is the owner's.
    saved: [Option<Found>; 2],
    /// Resources that did not get to their place, among the kept. The next ones take
    /// the place of these.
    lost: Option<(Dir, OsString, State, u64)>,
    /// For the data and the resources, or the first one for both
    drafts: [Option<Draft>; 2],
    /// What is in place, as far as it is open. None: no resources
    parts: [Option<Open>; 2],
    writers: [usize; 2],
    handles: usize,
    /// The names of the last drafts, without "._"
    names: [Option<OsString>; 2],
    /// The same for the last versions of the owner
    versions: [Option<OsString>; 2],
}

/// The name of a part of a file, by the name of the file
fn name_of_part(name: &OsStr, part: Part) -> OsString {
    match part {
        Part::Data => name.into(),
        Part::Resources => beside(name),
    }
}

/// The name that an old version gets among the kept, from that of the file. Two parts of
/// one file belong together there, too: `partner` is the name of the other one.
#[derive(Clone, Copy)]
struct Version<'a> {
    host: &'a OsStr,
    part: Part,
    partner: Option<&'a OsStr>,
}

impl Version<'_> {
    fn name(&self, folder: &Dir) -> Result<OsString> {
        if let Some(partner) = self.partner {
            let name = name_of_part(partner, self.part);
            if !is_there(folder, &name)? {
                return Ok(name);
            }
        }
        Ok(name_of_part(&free_name(folder, self.host)?, self.part))
    }
}

fn unit(part: Part) -> usize {
    if BOTH_IN_ONE { 0 } else { part as usize }
}

impl Live {
    fn open(&mut self, part: Part) -> Option<&mut Open> {
        let draft = self.drafts[unit(part)].as_mut();
        match draft {
            Some(draft) => draft.parts[part as usize].as_mut(),
            None => self.parts[part as usize].as_mut(),
        }
    }

    fn is_unfinished(&self) -> bool {
        let mut drafts = self.drafts.iter().flatten();
        drafts.any(|draft| draft.unfinished.contains(&true))
    }

    fn len(&mut self, part: Part) -> Result<u64> {
        self.open(part).map_or(Ok(0), OpenPart::len)
    }

    fn writers_of(&self, unit: usize) -> usize {
        match BOTH_IN_ONE {
            true => self.writers.iter().sum(),
            false => self.writers[unit],
        }
    }

    /// The name of the file that a draft replaces
    fn name_of(&self, unit: usize) -> OsString {
        if unit == Part::Data as usize {
            self.host.clone()
        } else {
            beside(&self.host)
        }
    }
}

/// An old version that the guest has written itself. Nobody needs it, unless a program
/// of the owner still has it open and writes into it. So it is removed later, if it is
/// unchanged then.
struct Waiting {
    since: Instant,
    /// The number of the folder. Open ones would soon be too many.
    folder: (u64, u64),
    name: OsString,
    found: Found,
    stamp: Stamp,
    /// What it counts among the kept
    cost: u64,
    /// Whether it counts as a new file, too
    is_new: bool,
}

/// An old version of the owner. A program that has the file open goes on writing into
/// this one, and the owner has to hear where that is.
struct Watched {
    since: Instant,
    looked: Instant,
    folder: (u64, u64),
    name: OsString,
    found: Found,
    /// The length and the time that it had in its place
    content: (u64, (i64, i64)),
}

/// More are not watched, only the last ones.
const MAX_WATCHED: usize = 1000;
/// Most programs write again soon, so an old version is looked at less and less often, but
/// at least after this time.
const LOOK_AT_OLD: Duration = Duration::from_secs(10);

impl Watched {
    fn is_due(&self, now: Instant) -> bool {
        let age = now.duration_since(self.since);
        now.duration_since(self.looked) >= (age / 10).min(LOOK_AT_OLD)
    }
}

/// How long the guest's own old versions stay
#[cfg(not(test))]
fn wait() -> Duration {
    Duration::from_secs(600)
}

#[cfg(test)]
use calls::trouble::wait;

/// Tests of other crates run the real program, and nobody can act between two steps of a
/// process from outside. So it stops here while the file that they name exists, with the
/// ending of this place.
#[cfg(all(feature = "trials", debug_assertions))]
fn stop_for_trial(ending: &str) {
    let mut file = std::env::var_os("VBLUB_TRIAL_STOP");
    if let Some(file) = &mut file {
        file.push(ending);
    }
    while file.as_ref().is_some_and(|it| Path::new(it).exists()) {
        thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(not(all(feature = "trials", debug_assertions)))]
fn stop_for_trial(_: &str) {}

pub struct Writing {
    pub kept: Kept,
    /// The oldest ones first
    waiting: VecDeque<Waiting>,
    /// The oldest ones first
    watched: VecDeque<Watched>,
    /// By device and number
    own: BTreeMap<(u64, u64), Own>,
    /// Long names of files that went away, by their folder and the short name
    long_names: BTreeMap<(Id, Vec<u8>), OsString>,
    live: BTreeMap<u64, Live>,
    next: u64,
    notice: Box<dyn Fn(Notice) + Send>,
    /// Versions of the owner that are nowhere but here
    homeless: Vec<Homeless>,
    copies: Arc<OnlyCopies>,
    /// The shared folder once more, for these. Later there could be no room for it.
    root: Dir,
    /// For these, too, see [`Held`]
    spare: Option<Dir>,
}

impl Writing {
    fn state(&self, metadata: &Metadata) -> Result<State> {
        let found = Found::of(metadata).ok_or(Error::Denied)?;
        let stamp = stamp(metadata);
        let own = self.own.get(&key(&found.identity));
        let own =
            own.filter(|own| own.found.is_same(&found) && own.stamp.is_none_or(|own| own == stamp));
        // Otherwise the number can have come again for something of the owner. A file
        // still shows by its stamp whether the guest has written it.
        let is_certain =
            own.is_some_and(|own| own.found.identity.is_certain() && found.identity.is_certain());
        Ok(State {
            found,
            stamp,
            is_guests: own.is_some_and(|own| own.stamp.is_some() || is_certain),
            is_own: own.is_some_and(|own| own.may_go) && is_certain,
        })
    }

    /// Whoever calls this must know that all of the content is the guest's: a stamp
    /// taken now does not show what the owner did before.
    fn add_own(&mut self, metadata: &Metadata) {
        self.note(metadata, true);
    }

    fn note(&mut self, metadata: &Metadata, may_go: bool) {
        let Some(found) = Found::of(metadata) else {
            return;
        };
        let stamp = (!found.is_folder).then(|| stamp(metadata));
        let own = Own {
            found,
            stamp,
            may_go,
        };
        self.own.insert(key(&found.identity), own);
    }

    /// What a draft has brought to a place. Somebody can have written into it since it
    /// was whole; then it is theirs.
    fn add_sealed(&mut self, draft: &Draft) -> Result<Metadata> {
        let now = Metadata::from_file(draft.file()?).map_err(error)?;
        let content = |stamp: Stamp| (stamp.length, stamp.modified);
        if draft.sealed.map(content) == Some(content(stamp(&now))) {
            self.add_own(&now);
        }
        Ok(now)
    }

    /// After a step of ours that changed the second time only
    fn renew(&mut self, before: &State, place: Place) {
        if let Ok(now) = place.0.symlink_metadata(place.1)
            && before.is_guests
            && before.has_same_content(&now)
        {
            self.note(&now, before.is_own);
        }
    }
}

fn key(identity: &Identity) -> (u64, u64) {
    (identity.device, identity.number)
}

fn look((folder, name): Place) -> Result<Option<Metadata>> {
    match folder.symlink_metadata(name).map_err(error) {
        Ok(metadata) => Ok(Some(metadata)),
        Err(Error::NotFound) => Ok(None),
        Err(error) => Err(error),
    }
}

/// Whether it is this file, also if somebody has written into it since
fn is_it(metadata: &Metadata, state: &State) -> bool {
    Found::of(metadata).is_some_and(|found| found.is_same(&state.found))
}

fn is_at(place: Place, state: &State) -> bool {
    matches!(look(place), Ok(Some(there)) if state.has_same_content(&there))
}

/// Whether two names are one file or folder
fn is_same_file(one: Place, other: Place) -> Result<bool> {
    let found = |place| Ok(look(place)?.and_then(|there| Found::of(&there)));
    let (one, other): (Option<Found>, Option<Found>) = (found(one)?, found(other)?);
    Ok(one.is_some_and(|one| other.is_some_and(|other| one.is_same(&other))))
}

/// The steps of one command. Each has a way back, so that it works as a whole or
/// changes nothing. No step and no way back can replace a file.
#[derive(Default)]
struct Steps {
    done: Vec<Step>,
    /// Old versions that came to the kept files
    retired: Vec<Retired>,
    /// The folders among the kept that got an old version
    kept: Vec<Dir>,
    /// The owner's versions that passed the place of a draft
    passing: Vec<Passing>,
}

/// How the guest's version was when it was whole. As soon as somebody has written into it,
/// it is theirs.
#[derive(Clone, Copy)]
struct Guests {
    found: Found,
    stamp: Stamp,
}

impl Guests {
    fn of(metadata: &Metadata) -> Option<Self> {
        let stamp = stamp(metadata);
        Found::of(metadata).map(|found| Self { found, stamp })
    }

    fn is_it(&self, there: &Metadata) -> bool {
        let content = |stamp: Stamp| (stamp.length, stamp.modified);
        Found::of(there).is_some_and(|found| found.is_same(&self.found))
            && content(stamp(there)) == content(self.stamp)
    }

    fn is_at(&self, place: Place) -> Result<bool> {
        Ok(look(place)?.is_some_and(|there| self.is_it(&there)))
    }
}

/// A version of the owner on its way to the kept files
struct Passing {
    /// It, or what was written from it when it had lost its name
    file: File,
    /// Where it was
    place: (Dir, OsString),
    /// Where the guest's version was made, and where it is after `come_back`
    draft: (Dir, OsString),
    /// What takes its place
    guests: Guests,
    /// Whether they have changed places. Before that, only the owner moves it.
    has_left: bool,
    host: OsString,
    part: Part,
    /// [`Notice::Returning`] was said, and nothing after it.
    is_returning: bool,
}

struct Homeless {
    version: Passing,
    /// Otherwise something else is in the way.
    is_full: bool,
}

/// Whether so many bytes fit on the disk and leave something for others, after `gained`
/// ones have become free. Copies on macOS share theirs with the old file.
fn has_room(folder: &Dir, gained: u64, length: u64) -> Result<bool> {
    const MOST: u64 = 16 << 20;
    let space = space(folder)?;
    let for_others = (space.total / 100).min(MOST);
    let needed = length.saturating_add(for_others);
    Ok(cfg!(target_os = "macos") || space.free.saturating_add(gained) >= needed)
}

impl Passing {
    fn is_from(&self, place: Place) -> bool {
        // Both parts of a file have one folder and two names, and a command has one file.
        self.place.1 == place.1
    }

    /// Whether nobody can reach it any more, although nobody wanted that
    fn is_homeless(&self) -> bool {
        self.has_left && self.file.metadata().is_ok_and(|now| now.nlink() == 0)
    }

    /// Before it is written once more: until then only this process has it.
    fn tell_returning(&mut self, notice: &impl Fn(Notice)) {
        if !std::mem::replace(&mut self.is_returning, true) {
            let file = self.host.clone();
            notice(Notice::Returning { file });
        }
    }

    fn tell_returned(&mut self, notice: &impl Fn(Notice)) {
        if std::mem::take(&mut self.is_returning) {
            let file = self.host.clone();
            notice(Notice::Returned { file });
        }
    }

    /// Tries it at once. Somebody can be cleaning up all the time, but a full disk stays
    /// full. None: it is back. Otherwise whether there was no room
    fn come_back_now(&mut self, root: &Dir, kept: &mut Kept) -> Option<bool> {
        const TRIES: usize = 3;
        let mut is_full = false;
        stop_for_trial("-back");
        for _ in 0..TRIES {
            match self.come_back(root, kept) {
                Ok(()) => return None,
                Err(error) => is_full = error == Error::Full,
            }
            if is_full {
                break;
            }
        }
        Some(is_full)
    }

    /// Writes it to its place once more. What is there now goes back among the kept files
    /// if it is the guest's; if it is the owner's, this one goes there. The folder for
    /// that can be gone, too, so it is looked for or made each time.
    fn come_back(&mut self, root: &Dir, kept: &mut Kept) -> Result<()> {
        let folder = kept.once_more(root, &self.draft.0)?;
        let place = (&self.place.0, &*self.place.1);
        if self.guests.is_at(place)? {
            let is_same = number_of(&folder)? == number_of(&self.draft.0)?;
            let name = match is_same && !is_there(&folder, &self.draft.1)? {
                true => self.draft.1.clone(),
                false => self.fresh_name(kept, &folder)?,
            };
            let draft = owned((&folder, &name))?;
            let there = (&draft.0, &*draft.1);
            calls::move_to(place, there).map_err(error)?;
            if !self.guests.is_at(there)? {
                // The owner was faster. If they were it twice, it gets a name among theirs.
                if calls::move_to(there, place).is_err() {
                    self.give_name(there, &folder)?;
                }
                return Err(Error::Broken);
            }
            self.draft = draft;
        }
        match self.write(kept, &folder) {
            Err(Error::Full) => {}
            result => return result,
        }
        // The guest has heard that it could not save, and its draft never gets to a place
        // after this, see `Disk::give_up`. But it only goes if that helps.
        let draft = (&self.draft.0, &*self.draft.1);
        let is_guests = |there: &Metadata| self.guests.is_it(there);
        let there = look(draft)?.filter(is_guests).ok_or(Error::Full)?;
        let length = self.file.metadata().map_err(error)?.len();
        if there.len() == 0 || !has_room(&folder, there.len(), length)? {
            return Err(Error::Full);
        }
        let guests = calls::open_to_empty(draft).map_err(error)?;
        if !is_guests(&Metadata::from_file(&guests).map_err(error)?) {
            return Err(Error::Full);
        }
        calls::set_length(&guests, 0).map_err(error)?;
        calls::sync(&guests).map_err(error)?;
        self.write(kept, &folder)
    }

    /// Nobody has seen this one, so nobody can be removing it.
    fn fresh_name(&self, kept: &mut Kept, folder: &Dir) -> Result<OsString> {
        let name = kept.passing_name(folder, &self.host)?;
        Ok(name_of_part(&name, self.part))
    }

    /// Writes it among the kept files, and moves it from there when it is whole.
    fn write(&self, kept: &mut Kept, folder: &Dir) -> Result<()> {
        let length = self.file.metadata().map_err(error)?.len();
        if !has_room(folder, 0, length)? {
            return Err(Error::Full);
        }
        let name = self.fresh_name(kept, folder)?;
        let fresh = (folder, &*name);
        let new = write_again(&self.file, fresh)?;
        let place = (&self.place.0, &*self.place.1);
        let moved = match calls::move_to(fresh, place).map_err(error) {
            // Something new of the owner is there, or the folder is not.
            Err(Error::Exists | Error::NotFound) => self.give_name(fresh, folder),
            moved => moved,
        };
        if moved.is_err() {
            remove_copy(&new, fresh)?;
            return moved;
        }
        // The content is on the disk. If this fails, once more would not help.
        let _ = calls::sync_folder(place.0);
        let _ = calls::sync_folder(folder);
        Ok(())
    }

    /// Gives something of the owner a name among the old versions.
    fn give_name(&self, from: Place, folder: &Dir) -> Result<()> {
        const TRIES: usize = 100;
        let version = Version {
            host: &self.host,
            part: self.part,
            partner: None,
        };
        for _ in 0..TRIES {
            let name = version.name(folder)?;
            match calls::move_to(from, (folder, &name)).map_err(error) {
                Err(Error::Exists) => {}
                moved => return moved,
            }
        }
        Err(Error::Exists)
    }
}

struct Held {
    all: Vec<HeldVersion>,
    root: Dir,
    kept: Kept,
    /// Only this machine has it, and whoever starts the machine looks into it.
    spare: Option<Dir>,
    notice: Box<dyn Fn(Notice) + Send>,
}

struct HeldVersion {
    version: Passing,
    /// Both parts of a file have the same.
    number: usize,
    /// Its name in the spare folder, once it is there as a whole
    copy: Option<OsString>,
}

impl HeldVersion {
    /// A name with a number in front is whole, any other one is not.
    fn copy_to(&self, spare: &Dir) -> Result<OsString> {
        const UNFINISHED: &str = "new";
        let new = (spare, OsStr::new(UNFINISHED));
        // From a try before, in a folder where nobody else makes anything
        let _ = calls::remove_file(new);
        let old = &self.version.file;
        let metadata = old.metadata().map_err(error)?;
        if !has_room(spare, 0, metadata.len())? {
            return Err(Error::Full);
        }
        let mut name = OsString::from(format!("{} ", self.number));
        name.push(&self.version.host);
        let name = name_of_part(&kept::with_addition(&name, ""), self.version.part);
        let file = calls::create_file(new, 0o600).map_err(error)?;
        let written = calls::copy(old, 0, &file, 0, metadata.len())
            .and_then(|()| {
                #[cfg(target_os = "macos")]
                macos::copy_second(old, &file)?;
                // The date is no reason to lose the rest.
                let _ = metadata
                    .modified()
                    .and_then(|time| calls::set_modified(&file, time));
                calls::sync(&file)?;
                calls::move_to(new, (spare, &name))
            })
            .map_err(error);
        if written.is_err() {
            let _ = calls::remove_file(new);
        }
        written?;
        let _ = calls::sync_folder(spare);
        Ok(name)
    }
}

impl Held {
    fn try_again(&mut self) {
        let Self {
            all,
            root,
            kept,
            spare,
            notice,
        } = self;
        all.retain_mut(|one| {
            let file = one.version.host.clone();
            if one.version.come_back(root, kept).is_ok() {
                let copy = one.copy.take();
                if let (Some(spare), Some(copy)) = (&spare, &copy) {
                    // Whoever started the machine can have taken it already.
                    let _ = calls::remove_file((spare, copy));
                }
                notice(Notice::CameBack { file, copy });
                return false;
            }
            if one.copy.is_none()
                && let Some(spare) = &spare
                && let Ok(copy) = one.copy_to(spare)
            {
                one.copy = Some(copy.clone());
                notice(Notice::Copied { file, copy });
            }
            true
        });
    }
}

/// The versions of the owner that only this process has. It follows what the owner's side
/// hears, so nobody has to wait for the disk to ask.
#[derive(Default)]
pub struct OnlyCopies(Mutex<BTreeMap<OsString, usize>>);

impl OnlyCopies {
    fn follow(&self, notice: &Notice) {
        let mut all = lock(&self.0);
        match notice {
            Notice::Returning { file } => *all.entry(file.clone()).or_default() += 1,
            // It was `Returning` before `Homeless`. A copy in the spare folder is safe.
            Notice::Returned { file }
            | Notice::Copied { file, .. }
            | Notice::CameBack { file, copy: None } => {
                if let Some(count) = all.get_mut(file) {
                    *count -= 1;
                }
                all.retain(|_, count| *count > 0);
            }
            _ => {}
        }
    }

    pub fn names(&self) -> Vec<OsString> {
        lock(&self.0).keys().cloned().collect()
    }
}

/// For everything that a guest does
pub fn lock_for_guest(disk: &Mutex<Disk>) -> MutexGuard<'_, Disk> {
    let mut disk = lock(disk);
    disk.end_if_asked();
    disk
}

/// See [`super::WritingEnd::end`]
pub fn end(disk: &Arc<Mutex<Disk>>, shall_end: &AtomicBool) {
    shall_end.store(true, Ordering::Release);
    match disk.try_lock() {
        Ok(mut disk) => disk.end_if_asked(),
        Err(TryLockError::Poisoned(disk)) => disk.into_inner().end_if_asked(),
        Err(TryLockError::WouldBlock) => {
            // The guest may never come again, and has files open. Without the thread they
            // are closed later, but nobody writes into them.
            let disk = Arc::clone(disk);
            let work = move || lock(&disk).end_if_asked();
            _ = thread::Builder::new().spawn(work);
        }
    }
}

/// See [`super::WritingEnd::only_here`]
pub fn only_here(disk: &Mutex<Disk>, copies: &OnlyCopies) -> Vec<OsString> {
    const PATIENCE: Duration = Duration::from_secs(20);
    let until = Instant::now() + PATIENCE;
    // Whoever has the disk can be writing one of them. The guest may go on afterwards.
    let holding = loop {
        match disk.try_lock() {
            Ok(disk) => break disk.held.clone(),
            Err(TryLockError::Poisoned(disk)) => break disk.into_inner().held.clone(),
            Err(TryLockError::WouldBlock) => {}
        }
        let files = copies.names();
        if !files.is_empty() && Instant::now() >= until {
            return files;
        }
        thread::sleep(Duration::from_millis(1));
    };
    holding.map_or(vec![], |holding| holding.only_here(until))
}

/// What this process still has to bring back, and the thread for that
pub struct Holding {
    held: Mutex<Held>,
    rounds: Mutex<Rounds>,
    changed: Condvar,
    copies: Arc<OnlyCopies>,
}

#[derive(Default)]
struct Rounds {
    /// Somebody wants to know what comes of this one.
    wanted: u64,
    done: u64,
    is_over: bool,
    has_no_thread: bool,
}

impl Holding {
    /// Tries once more, and says what would be lost with this process. A large file can
    /// take longer than somebody waits; then it is only here for now.
    pub fn only_here(&self, until: Instant) -> Vec<OsString> {
        let mut rounds = lock(&self.rounds);
        if rounds.has_no_thread {
            drop(rounds);
            lock(&self.held).try_again();
            return self.copies.names();
        }
        rounds.wanted += 1;
        let wanted = rounds.wanted;
        self.changed.notify_all();
        let time = until.saturating_duration_since(Instant::now());
        let is_open = |rounds: &mut Rounds| rounds.done < wanted && !rounds.is_over;
        let waited = self.changed.wait_timeout_while(rounds, time, is_open);
        drop(waited);
        self.copies.names()
    }

    /// Tries it until it works or the process ends, less and less often.
    fn work(&self) {
        const MILLISECONDS: [u64; 2] = if cfg!(test) { [20, 50] } else { [2000, 30_000] };
        let [mut pause, longest] = MILLISECONDS.map(Duration::from_millis);
        loop {
            let round = lock(&self.rounds).wanted;
            // At once, too: nobody knows how long this process has.
            let is_over = {
                let mut held = lock(&self.held);
                held.try_again();
                held.all.is_empty()
            };
            let mut rounds = lock(&self.rounds);
            (rounds.done, rounds.is_over) = (round, is_over);
            self.changed.notify_all();
            if is_over {
                return;
            }
            let is_quiet = |rounds: &mut Rounds| rounds.wanted == round;
            let waited = self.changed.wait_timeout_while(rounds, pause, is_quiet);
            drop(waited);
            pause = (pause * 2).min(longest);
        }
    }
}

fn hold(writing: Writing) -> Arc<Holding> {
    let mut all: Vec<HeldVersion> = vec![];
    for Homeless { version, is_full } in writing.homeless {
        let file = version.host.clone();
        (writing.notice)(Notice::Homeless { file, is_full });
        let folder = |one: &Passing| number_of(&one.place.0).ok();
        let is_partner = |one: &&HeldVersion| {
            one.version.host == version.host && folder(&one.version) == folder(&version)
        };
        let number = all.iter().find(is_partner).map(|one| one.number);
        let number = number.unwrap_or(all.len() + 1);
        all.push(HeldVersion {
            version,
            number,
            copy: None,
        });
    }
    let holding = Arc::new(Holding {
        held: Mutex::new(Held {
            all,
            root: writing.root,
            kept: writing.kept,
            spare: writing.spare,
            notice: writing.notice,
        }),
        rounds: Mutex::default(),
        changed: Condvar::new(),
        copies: writing.copies,
    });
    let for_thread = holding.clone();
    let builder = thread::Builder::new().name("old versions".into());
    if builder.spawn(move || for_thread.work()).is_err() {
        // Then they are tried once more at the end of the process.
        lock(&holding.rounds).has_no_thread = true;
    }
    holding
}

struct Step {
    is_exchange: bool,
    from: (Dir, OsString),
    to: (Dir, OsString),
    /// If it brings the guest's version to a place: only that goes back from there.
    guests: Option<Guests>,
}

struct Retired {
    folder: Dir,
    name: OsString,
    state: State,
    promised: u64,
}

fn owned((folder, name): Place) -> Result<(Dir, OsString)> {
    Ok((folder.try_clone().map_err(error)?, name.into()))
}

impl Steps {
    fn take(&mut self, is_exchange: bool, from: Place, to: Place) -> Result<()> {
        let step = Step {
            is_exchange,
            from: owned(from)?,
            to: owned(to)?,
            guests: None,
        };
        match is_exchange {
            true => calls::exchange(from, to),
            false => calls::move_to(from, to),
        }
        .map_err(error)?;
        self.done.push(step);
        Ok(())
    }

    /// Brings the guest's version to its place.
    fn bring(&mut self, is_exchange: bool, draft: Place, place: Place) -> Result<()> {
        let guests = look(draft)?.ok_or(Error::NotFound)?;
        self.take(is_exchange, draft, place)?;
        if let Some(step) = self.done.last_mut() {
            step.guests = Guests::of(&guests);
        }
        Ok(())
    }

    /// If the owner has saved something in the place meanwhile, that stays there, and this
    /// fails.
    fn take_back(&mut self) -> Result<()> {
        let Some(step) = self.done.pop() else {
            return Ok(());
        };
        let (from, to) = ((&step.from.0, &*step.from.1), (&step.to.0, &*step.to.1));
        let back = || match step.is_exchange {
            true => calls::exchange(from, to),
            false => calls::move_to(to, from),
        };
        let Some(guests) = step.guests else {
            return back().map_err(error);
        };
        let is_owners = |place| Ok::<_, Error>(look(place)?.is_some_and(|it| !guests.is_it(&it)));
        if !is_owners(to)? {
            match back() {
                Ok(()) if !is_owners(from)? => return Ok(()),
                // They were faster.
                Ok(()) if step.is_exchange => calls::exchange(from, to).map_err(error)?,
                Ok(()) => calls::move_to(from, to).map_err(error)?,
                // Such as because the owner has removed the guest's version
                Err(_) if step.is_exchange => {}
                Err(one) => return Err(error(one)),
            }
        }
        // The version that was in the place before is where the draft was, and gets a name
        // for good. So it does not go back to that of the draft.
        if let Some(passing) = self.passing.iter().find(|one| one.is_from(to)) {
            self.done.pop();
            passing.give_name(from, from.0)?;
        }
        Err(Error::Exists)
    }

    /// A draft takes the place of a file. The answer is where the old version is now: the
    /// guest's own stays in the draft's place, the owner's gets a name for good. None:
    /// that is not the file any more that it was, and everything is as before.
    ///
    /// The owner's version passes the place of the draft, also on its way back. Somebody
    /// can have listed the name of the draft before, to clean up. So the draft first gets
    /// the name `fresh`, which nobody has seen, and its folder is not empty either.
    fn swap(
        &mut self,
        draft: Place,
        fresh: &OsStr,
        place: Place,
        base: &State,
        version: Version,
        writing: &mut Writing,
    ) -> Result<Option<OsString>> {
        let there = look(place)?;
        let is_unchanged = |there: Metadata| {
            base.has_same_content(&there) && (base.found.is_folder || stamp(&there) == base.stamp)
        };
        if !there.is_some_and(is_unchanged) {
            return Ok(None);
        }
        // Whatever happens to its names from now on, this has the owner's version.
        let old = match base.is_own {
            true => None,
            false => Some(open_file(place.0, place.1)?),
        };
        if let Some(old) = &old
            && !is_it(&Metadata::from_file(old).map_err(error)?, base)
        {
            return Ok(None);
        }
        self.kept.push(draft.0.try_clone().map_err(error)?);
        let (first, mut draft) = (draft, draft);
        let has_old = old.is_some();
        if let Some(file) = old {
            let Some(guests) = look(first)?.and_then(|there| Guests::of(&there)) else {
                return Ok(None);
            };
            self.passing.push(Passing {
                file,
                place: owned(place)?,
                draft: owned(first)?,
                guests,
                has_left: false,
                host: version.host.into(),
                part: version.part,
                is_returning: false,
            });
            draft.1 = fresh;
            match self.take(false, first, draft) {
                Err(Error::NotFound) => return Ok(None),
                taken => taken?,
            }
        }
        match self.bring(true, draft, place) {
            Err(Error::NotFound) => {
                if has_old {
                    self.take_back()?;
                }
                return Ok(None);
            }
            taken => taken?,
        }
        if let Some(passing) = self.passing.last_mut().filter(|_| has_old) {
            passing.has_left = true;
            stop_for_trial("");
        }
        // Between the look and the step the owner can have been faster. If nothing is
        // there, somebody has cleaned up.
        if look(draft)?.is_some_and(|there| !base.has_same_content(&there)) {
            let back = self.take_back();
            if has_old {
                // Whoever removes it from its place from now on wants that.
                self.passing.pop();
            }
            back?;
            if has_old {
                self.take_back()?;
            }
            return Ok(None);
        }
        match has_old {
            false => Ok(Some(draft.1.into())),
            true => self.name_version(draft, base, version, writing).map(Some),
        }
    }

    /// Gives the owner's version its name. Until then it has that of the draft, which
    /// somebody can have read before to clean up. If they were faster, it is written once
    /// more.
    fn name_version(
        &mut self,
        draft: Place,
        base: &State,
        version: Version,
        writing: &mut Writing,
    ) -> Result<OsString> {
        const TRIES: usize = 100;
        for _ in 0..TRIES {
            let name = version.name(draft.0)?;
            let place = (draft.0, &*name);
            let name = match calls::move_to(draft, place).map_err(error) {
                // If it is something else, it stays there, and the next try writes.
                Ok(()) if !look(place)?.is_some_and(|there| is_it(&there, base)) => continue,
                // Another machine took the name.
                Err(Error::Exists) => continue,
                Err(Error::NotFound) => self.write_version(draft.0, version, writing)?,
                moved => moved.map(|()| name)?,
            };
            self.done.push(Step {
                is_exchange: false,
                from: owned(draft)?,
                to: owned((draft.0, &name))?,
                guests: None,
            });
            return Ok(name);
        }
        Err(Error::Exists)
    }

    /// Writes it once more, which can take long. It gets its name when it is whole: a part
    /// of it must not look like an old version if this process ends.
    fn write_version(
        &mut self,
        folder: &Dir,
        version: Version,
        writing: &mut Writing,
    ) -> Result<OsString> {
        const TRIES: usize = 100;
        let passing = self.passing.last_mut().ok_or(Error::Broken)?;
        passing.tell_returning(&writing.notice);
        let fresh = passing.fresh_name(&mut writing.kept, folder)?;
        let fresh = (folder, &*fresh);
        let new = write_again(&passing.file, fresh)?;
        let mut result = Err(Error::Exists);
        for _ in 0..TRIES {
            result = version.name(folder).and_then(|name| {
                calls::move_to(fresh, (folder, &name)).map_err(error)?;
                Ok(name)
            });
            if !matches!(result, Err(Error::Exists)) {
                break;
            }
        }
        if result.is_err() {
            // The end of the steps writes it to its place.
            let _ = remove_copy(&new, fresh);
            return result;
        }
        // From now on this is the owner's version.
        passing.file = new;
        passing.tell_returned(&writing.notice);
        result
    }

    /// Brings a draft to its place. False: something else is there, and everything is
    /// as before.
    fn put(
        &mut self,
        draft: &mut Draft,
        fresh: &OsStr,
        place: Place,
        version: Version,
        writing: &mut Writing,
    ) -> Result<bool> {
        let Some(base) = draft.base else {
            return match self.bring(false, draft.place(), place) {
                Err(Error::Exists) => Ok(false),
                taken => taken.map(|()| true),
            };
        };
        draft.old = self.swap(draft.place(), fresh, place, &base, version, writing)?;
        Ok(draft.old.is_some())
    }

    /// Moves something to the kept files. With `expected`, only if it is still that.
    fn retire(
        &mut self,
        root: &Dir,
        writing: &mut Writing,
        place: Place,
        kept: Place,
        (expected, cost): (Option<&State>, Option<u64>),
    ) -> Result<()> {
        let there = look(place)?.ok_or(Error::NotFound)?;
        if expected.is_some_and(|expected| !expected.has_same_content(&there)) {
            return Err(Error::NotFound);
        }
        let state = writing.state(&there)?;
        let promised = cost.unwrap_or(state.cost());
        self.kept.push(kept.0.try_clone().map_err(error)?);
        writing.kept.promise(root, promised)?;
        let moved = self.take(false, place, kept).and_then(|()| {
            if is_at(kept, &state) {
                return Ok(());
            }
            self.take_back()?;
            Err(Error::NotFound)
        });
        if let Err(error) = moved {
            writing.kept.end_promise(promised, false);
            return Err(error);
        }
        let (folder, name) = owned(kept)?;
        self.retired.push(Retired {
            folder,
            name,
            state,
            promised,
        });
        Ok(())
    }

    /// Brings the steps to the disk, or takes them back if one of them or this fails.
    /// The kept files come first: an old version must have its new place there before
    /// it loses the old one.
    fn end(
        mut self,
        root: &Dir,
        writing: &mut Writing,
        result: Result<()>,
        folders: &[&Dir],
    ) -> Result<()> {
        let result = result.and_then(|()| {
            let mut folders = folders.iter();
            folders.try_for_each(|folder| calls::sync_folder(folder).map_err(error))?;
            // After the steps: if the owner moves the kept ones away from now on, the old
            // versions are a part of what they moved.
            let mut kept = self.kept.iter();
            let are_home = kept.all(|folder| writing.kept.is_home(root, folder));
            are_home.then_some(()).ok_or(Error::Broken)
        });
        if result.is_err() {
            while !self.done.is_empty() {
                // What cannot go back is still whole where it is.
                let _ = self.take_back();
            }
            let passing = self.passing.into_iter();
            let (mut homeless, others): (Vec<_>, Vec<_>) = passing.partition(Passing::is_homeless);
            // Somebody has moved the old version away, and it could not be written once
            // more. It is not lost.
            for mut one in others {
                one.tell_returned(&writing.notice);
            }
            // Before the first one is written: whoever wants to end the process has to know.
            for one in &mut homeless {
                one.tell_returning(&writing.notice);
            }
            for mut one in homeless {
                match one.come_back_now(root, &mut writing.kept) {
                    Some(is_full) => writing.homeless.push(Homeless {
                        version: one,
                        is_full,
                    }),
                    None => one.tell_returned(&writing.notice),
                }
            }
        }
        for old in self.retired {
            let came = result.is_ok();
            writing.kept.end_promise(old.promised, came);
            if came {
                writing.settle((&old.folder, &old.name), &old.state, old.promised, false);
            }
        }
        result
    }
}

impl Writing {
    /// Something has come to the kept files, and is counted there with `cost`. If the
    /// guest itself has made it and nobody has changed it, it is not needed.
    fn settle(&mut self, kept: Place, state: &State, cost: u64, is_new: bool) {
        if !state.is_own {
            self.watch(kept, state);
            return;
        }
        self.own.remove(&key(&state.found.identity));
        if state.found.is_folder {
            // The system refuses this if anything is in it.
            if !is_at(kept, state) || calls::remove_folder(kept).is_err() {
                self.kept.came(kept::cost(0));
            }
            return;
        }
        // Otherwise it just stays.
        if let (Ok(Some(there)), Ok(folder)) = (look(kept), number_of(kept.0))
            && state.has_same_content(&there)
        {
            self.waiting.push_back(Waiting {
                since: Instant::now(),
                folder,
                name: kept.1.into(),
                found: state.found,
                stamp: stamp(&there),
                cost,
                is_new,
            });
        }
    }

    fn watch(&mut self, kept: Place, state: &State) {
        let Ok(Some(there)) = look(kept) else { return };
        let (Some(found), Ok(folder)) = (Found::of(&there), number_of(kept.0)) else {
            return;
        };
        if found.is_folder {
            return;
        }
        if self.watched.len() == MAX_WATCHED {
            self.watched.pop_front();
        }
        let now = Instant::now();
        self.watched.push_back(Watched {
            since: now,
            looked: now,
            folder,
            name: kept.1.into(),
            found,
            content: (state.stamp.length, state.stamp.modified),
        });
    }

    /// Tells the owner once which old versions somebody has changed since. What is not
    /// there any more is not watched any more.
    fn look_at_old(&mut self, root: &Dir) {
        let now = Instant::now();
        let Self {
            watched,
            kept,
            notice,
            ..
        } = self;
        watched.retain_mut(|old| {
            if !old.is_due(now) {
                return true;
            }
            old.looked = now;
            let there = kept.again(root, old.folder);
            let there = there.and_then(|folder| look((&folder, &old.name)));
            let Ok(Some(there)) = there else { return false };
            if !Found::of(&there).is_some_and(|there| there.is_same(&old.found)) {
                return false;
            }
            let stamp = stamp(&there);
            let is_unchanged = (stamp.length, stamp.modified) == old.content;
            if !is_unchanged && let Some(kept) = kept.path(old.folder, &old.name) {
                notice(Notice::OldChanged { kept });
            }
            is_unchanged
        });
    }

    /// Removes what has waited for long enough and is still the same. If it is not
    /// there any more, the owner has moved or removed it, and that is not counted here.
    fn clear(&mut self, root: &Dir) {
        self.look_at_old(root);
        while let Some(old) = self
            .waiting
            .pop_front_if(|old| old.since.elapsed() >= wait())
        {
            let Ok(folder) = self.kept.again(root, old.folder) else {
                continue;
            };
            let place = (&folder, &*old.name);
            let is_same = |there: &Metadata| {
                Found::of(there).is_some_and(|there| there.is_same(&old.found))
                    && stamp(there) == old.stamp
            };
            let there = look(place);
            if let Ok(Some(there)) = &there
                && Found::of(there).is_some_and(|there| there.is_same(&old.found))
                && stamp(there).modified != old.stamp.modified
                && let Some(kept) = self.kept.path(old.folder, &old.name)
            {
                (self.notice)(Notice::OldChanged { kept });
            }
            if matches!(there, Ok(Some(there)) if is_same(&there))
                && calls::remove_file(place).is_ok()
            {
                self.kept.shrink(old.cost);
                if old.is_new {
                    self.kept.count_gone();
                }
            }
        }
    }

    /// A draft that does not get to its place stays where it is.
    fn leave(&mut self, mut draft: Draft) {
        let _ = draft.write_head();
        self.kept.end_promise(draft.promised, false);
    }
}

/// The owner's version once more, from the open file, because it has lost its name
fn write_again(old: &File, place: Place) -> Result<File> {
    #[cfg(target_os = "macos")]
    {
        calls::clone_file(old, place).map_err(error)?;
        open_file(place.0, place.1)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let new = calls::create_file(place, 0o600).map_err(error)?;
        stop_for_trial("-back");
        let metadata = old.metadata().map_err(error)?;
        let written = calls::copy(old, 0, &new, 0, metadata.len())
            .map_err(error)
            .and_then(|()| copy_rights(old, &new, true))
            .and_then(|()| {
                let modified = metadata.modified().map_err(error)?;
                calls::set_modified(&new, modified).map_err(error)?;
                calls::sync(&new).map_err(error)
            });
        if let Err(one) = written {
            let _ = remove_copy(&new, place);
            return Err(one);
        }
        Ok(new)
    }
}

/// A copy of the owner's version that did not get to its place. Somebody can have put
/// something else there meanwhile.
fn remove_copy(new: &File, place: Place) -> Result<()> {
    let made = Metadata::from_file(new).map_err(error)?;
    let made = Found::of(&made).ok_or(Error::Broken)?;
    let is_it = |there: Metadata| Found::of(&there).is_some_and(|there| there.is_same(&made));
    if look(place)?.is_some_and(is_it) {
        calls::remove_file(place).map_err(error)?;
    }
    Ok(())
}

/// Linux keeps a list of rights for single persons here (acl(5)).
const RIGHTS_OF_PERSONS: &str = "system.posix_acl_access";

/// Such a list with nobody in it but the owner. The system then removes the list. After
/// the version come the kind, the rights and the number of each entry.
const LIST_FOR_NOBODY: [&[u8]; 4] = [
    &[2, 0, 0, 0],
    &[1, 0, 6, 0, 0xff, 0xff, 0xff, 0xff],
    &[4, 0, 0, 0, 0xff, 0xff, 0xff, 0xff],
    &[0x20, 0, 0, 0, 0xff, 0xff, 0xff, 0xff],
];

fn has_list(file: &File) -> bool {
    let nothing = &mut [0_u8; 0][..];
    // Without room, the answer is the length.
    rustix::fs::fgetxattr(file, RIGHTS_OF_PERSONS, nothing).is_ok()
}

/// Rights of the old file for the new one, never those to run it. `with_attributes`
/// also takes what programs have attached to it.
fn copy_rights(from: &File, to: &File, with_attributes: bool) -> Result<()> {
    let old = from.metadata().map_err(error)?;
    let mut mode = old.mode() & 0o666;
    if has_list(from) && !with_attributes {
        // Then these bits are the most that single persons have, not what the group has.
        mode &= 0o606;
    }
    if has_list(to) {
        // From the folder. The old file did not need to have it.
        let none = LIST_FOR_NOBODY.concat();
        calls::set_attribute(to, OsStr::new(RIGHTS_OF_PERSONS), &none).map_err(error)?;
    }
    if to.metadata().map_err(error)?.gid() != old.gid() && calls::set_group(to, old.gid()).is_err()
    {
        // Another group must not get what was meant for the old one.
        mode &= 0o606;
    }
    calls::set_mode(to, mode).map_err(error)?;
    if with_attributes {
        copy_attributes(from, to)?;
    }
    Ok(())
}

/// The longest list and the longest value that Linux allows
const MAX_ATTRIBUTE: usize = 64 << 10;

fn copy_attributes(from: &File, to: &File) -> Result<()> {
    use rustix::{fs::fgetxattr, fs::flistxattr, io::Errno};
    use std::os::unix::ffi::OsStrExt;
    let mut list = vec![0; MAX_ATTRIBUTE];
    let length = match flistxattr(from, &mut list[..]) {
        Ok(length) => length,
        Err(Errno::OPNOTSUPP) => return Ok(()),
        Err(one) => return Err(error(one.into())),
    };
    let mut value = vec![0; MAX_ATTRIBUTE];
    for name in list[..length].split(|byte| *byte == 0) {
        // The others are the system's own business. The second one gives rights to
        // single persons.
        if !name.starts_with(b"user.") && name != RIGHTS_OF_PERSONS.as_bytes() {
            continue;
        }
        let name = OsStr::from_bytes(name);
        let length = fgetxattr(from, name, &mut value[..]);
        let length = length.map_err(|one| error(one.into()))?;
        calls::set_attribute(to, name, &value[..length]).map_err(error)?;
    }
    Ok(())
}

/// What a new draft gets from the old version. On macOS it is a copy of the whole file,
/// with its rights.
#[cfg_attr(target_os = "macos", expect(dead_code))]
struct Source<'a> {
    old: Option<&'a File>,
    start: u64,
    length: u64,
    head: Option<Head>,
    /// The file whose rights it gets, and whether it is the old version itself
    rights: (&'a File, bool),
}

impl Disk {
    pub(super) fn allow_writing(
        &mut self,
        machine: &str,
        limits: Limits,
        spare: Option<&Path>,
        notice: Box<dyn Fn(Notice) + Send>,
    ) -> std::result::Result<(), NoWriting> {
        let kept = Kept::new(&self.root, machine, limits)?;
        let root = self.root.try_clone().map_err(NoWriting::Failed)?;
        let open = |path| Dir::open_ambient_dir(path, cap_std::ambient_authority());
        let spare = spare.map(open).transpose().map_err(NoWriting::Failed)?;
        let copies = self.copies.clone();
        let notice = Box::new(move |one| {
            copies.follow(&one);
            notice(one);
        });
        self.writing = Some(Writing {
            copies: self.copies.clone(),
            kept,
            waiting: VecDeque::new(),
            watched: VecDeque::new(),
            own: BTreeMap::new(),
            long_names: BTreeMap::new(),
            live: BTreeMap::new(),
            next: 0,
            notice,
            homeless: Vec::new(),
            root,
            spare,
        });
        // Some files show now that did not before.
        for node in self.nodes.values_mut() {
            (node.listing, node.count) = (None, None);
        }
        self.nodes.retain(|id, _| *id == ROOT);
        Ok(())
    }

    fn end_if_asked(&mut self) {
        if self.shall_end.load(Ordering::Acquire) && self.writing.is_some() {
            self.end_writing();
        }
    }

    /// The numbers stay, because the guest has things open. It hears of nothing that it
    /// could do before, only the next call says no.
    fn end_writing(&mut self) {
        self.writing = None;
        for node in self.nodes.values_mut() {
            (node.listing, node.count) = (None, None);
        }
    }

    /// What the owner had is only in this process now, so nothing else may happen here.
    fn hold_homeless(&mut self) {
        if let Some(writing) = self.writing.take() {
            self.held = Some(hold(writing));
        }
        self.end_writing();
    }

    pub(super) fn space_to_write(&self, space: Space) -> Space {
        match &self.writing {
            Some(writing) => writing.kept.space(space),
            None => space,
        }
    }

    fn writing(&mut self) -> Result<&mut Writing> {
        self.writing.as_mut().ok_or(Error::ReadOnly)
    }

    fn live(&mut self, key: u64) -> Result<&mut Live> {
        self.writing()?.live.get_mut(&key).ok_or(Error::Broken)
    }

    /// What is written, but not in its place yet, counts for the guest.
    pub(super) fn with_drafts(&self, id: Id, kind: Kind) -> Kind {
        let live = self.writing.iter().flat_map(|one| one.live.values());
        let mut kind = kind;
        for live in live.filter(|live| live.file == Some(id)) {
            let Kind::File {
                data,
                resources,
                finder,
            } = &mut kind
            else {
                break;
            };
            for draft in live.drafts.iter().flatten() {
                let length = |part| {
                    let open: Option<&Open> = draft.parts[part as usize].as_ref();
                    open.and_then(|open| open.length)
                };
                *data = length(Part::Data).unwrap_or(*data);
                *resources = length(Part::Resources).or(*resources);
                if let Some(head) = &draft.head {
                    *finder = head.finder();
                    if finder[..8] == [0; 8] {
                        finder[..8].copy_from_slice(&type_and_creator(&live.host));
                    }
                }
            }
        }
        kind
    }

    /// What the guest has said about a folder in this run. Mac OS 9 hides its own two
    /// when it makes them. After a restart it would show them, so they stay hidden.
    pub(super) fn finder_of_folder(&self, id: Id) -> Result<Finder> {
        const INVISIBLE: u8 = 0x40;
        let node = self.node(id)?;
        let mut finder = Finder::default();
        if node.parent == ROOT && names::is_for_guests(&node.host) {
            finder[8] = INVISIBLE;
        }
        Ok(node.said.unwrap_or(finder))
    }

    /// When the guest has changed a file whose data are not in their place yet. It must
    /// not hear the old time: it would write that back, and nobody would see later
    /// that the file has changed.
    pub(super) fn modified_draft(&self, id: Id) -> Option<SystemTime> {
        let mut live = self.writing.iter().flat_map(|one| one.live.values());
        let live = live.find(|live| live.file == Some(id))?;
        let draft = live.drafts[unit(Part::Data)].as_ref()?;
        Some(draft.modified.unwrap_or(draft.written))
    }

    /// The host's names from below the shared folder down to a folder
    fn hosts(&self, folder: Id) -> Result<Vec<OsString>> {
        let way = self.way(folder)?;
        way.into_iter()
            .map(|step| Ok(self.node(step)?.host.clone()))
            .collect()
    }

    /// Nothing changes in a folder that is a program, or that Git takes for a repository
    /// or soon could.
    fn refuse_folder(&self, folder: Id) -> Result<()> {
        if starts(&self.node(ROOT)?.host) || self.hosts(folder)?.iter().any(|name| starts(name)) {
            return Err(Error::Denied);
        }
        let last = self.go_to(folder, |folder| match is_repository(folder)? {
            true => Err(Error::Denied),
            false => Ok(()),
        })?;
        (!has_head(&last)?).then_some(()).ok_or(Error::Denied)
    }

    /// Files that stay as they are: those that can be started, those of others or
    /// with several names, and those that the owner has protected.
    fn refuse_locked(&self, metadata: &Metadata, name: &OsStr) -> Result<()> {
        use cap_std::fs::MetadataExt;
        let writing = self.writing.as_ref().ok_or(Error::ReadOnly)?;
        let is_open = metadata.is_file()
            && metadata.mode() & 0o7111 == 0
            && metadata.mode() & 0o200 != 0
            && metadata.uid() == writing.kept.user()
            && metadata.nlink() == 1
            && !starts(name);
        is_open.then_some(()).ok_or(Error::Denied)
    }

    /// A file that may change, its folder and its state
    fn unlocked(&self, id: Id) -> Result<(Dir, State)> {
        let writing = self.writing.as_ref().ok_or(Error::ReadOnly)?;
        if id == ROOT {
            return Err(Error::Denied);
        }
        let node = self.node(id)?;
        self.refuse_folder(node.parent)?;
        let folder = self.folder(node.parent)?;
        let metadata = check(&folder, node)?;
        refuse_away(&folder, &node.host)?;
        if node.found.is_folder {
            if starts(&node.host) {
                return Err(Error::Denied);
            }
        } else {
            self.refuse_locked(&metadata, &node.host)?;
        }
        Ok((folder, writing.state(&metadata)?))
    }

    /// The second part beside a file. Nobody makes anything else with such a name, so
    /// then it is better to leave it.
    fn is_second_there(&self, folder: &Dir, host: &OsStr) -> Result<bool> {
        match look((folder, &beside(host)))? {
            None => Ok(false),
            Some(there) if there.is_file() => Ok(true),
            Some(_) => Err(Error::Denied),
        }
    }

    /// The place among the kept for something in a folder, with a name that is free.
    /// What does not stay there gets a name that never comes again.
    fn kept_place(
        &mut self,
        parent: Id,
        host: &OsStr,
        is_passing: bool,
    ) -> Result<(Dir, OsString)> {
        let way = self.hosts(parent)?;
        let writing = self.writing.as_mut().ok_or(Error::ReadOnly)?;
        let folder = writing.kept.folder(&self.root, &way)?;
        let name = match is_passing {
            true => writing.kept.passing_name(&folder, host)?,
            false => free_name(&folder, host)?,
        };
        Ok((folder, name))
    }

    fn has_draft(&self, id: Id) -> bool {
        let mut live = self.writing.iter().flat_map(|one| one.live.values());
        live.any(|live| live.file == Some(id) && live.drafts.iter().any(Option::is_some))
    }

    /// Who still has it open cannot write any more.
    fn has_gone(&mut self, id: Id) -> Result<()> {
        let live = self.writing()?.live.values_mut();
        live.filter(|live| live.file == Some(id))
            .for_each(|live| live.is_gone = true);
        Ok(())
    }

    fn retire(
        &mut self,
        steps: &mut Steps,
        place: Place,
        kept: Place,
        what: (Option<&State>, Option<u64>),
    ) -> Result<()> {
        let writing = self.writing.as_mut().ok_or(Error::ReadOnly)?;
        steps.retire(&self.root, writing, place, kept, what)
    }

    fn end(&mut self, steps: Steps, result: Result<()>, folders: &[&Dir]) -> Result<()> {
        let writing = self.writing.as_mut().ok_or(Error::ReadOnly)?;
        let result = steps.end(&self.root, writing, result, folders);
        if !writing.homeless.is_empty() {
            self.hold_homeless();
        }
        self.clear();
        result
    }

    /// Looks for the second time at the guest's own old versions.
    pub(super) fn clear(&mut self) {
        if let Some(writing) = &mut self.writing {
            writing.clear(&self.root);
        }
    }

    // Nodes

    fn add_node(&mut self, parent: Id, host: OsString, name: &[u8], found: Found) -> Result<Id> {
        let id = Id(self.next);
        self.next = self.next.checked_add(1).ok_or(Error::Broken)?;
        self.nodes
            .insert(id, Node::new(parent, host, name.into(), found));
        self.show(parent, name, Some(id));
        Ok(id)
    }

    /// Puts something into the list of a folder or takes it out. The list is read again
    /// at the next look, and those that are in it keep their numbers.
    fn show(&mut self, folder: Id, name: &[u8], id: Option<Id>) {
        if let Some(node) = self.nodes.get_mut(&folder) {
            node.count = None;
            if let Some(listing) = &mut node.listing {
                listing.modified = None;
                match id {
                    Some(id) => listing.children.insert(names::key(name), id),
                    None => listing.children.remove(&names::key(name)),
                };
            }
        }
    }

    /// After something has gone from its place
    fn hide(&mut self, id: Id) -> Result<()> {
        let node = self.node(id)?;
        let (parent, host, name) = (node.parent, node.host.clone(), node.name.clone());
        self.show(parent, &name, None);
        // The guest only knows a short name. If it comes back, it is the same file for
        // a person, so it gets the long one again.
        if names::for_host(&name).is_some_and(|plain| plain != host) && !names::is_for_guests(&host)
        {
            let long_names = &mut self.writing()?.long_names;
            if long_names.len() < MAX_LONG_NAMES {
                long_names.insert((parent, names::key(&name)), host);
            }
        }
        Ok(())
    }

    /// The host's name for something new in a folder. `own` has the name already, and
    /// `old` is the host's name that it keeps if the guest does not change it.
    fn new_name(
        &mut self,
        folder: Id,
        name: &[u8],
        own: Option<Id>,
        old: Option<OsString>,
    ) -> Result<OsString> {
        match self.look_up(folder, name) {
            Ok(other) if Some(other) != own => return Err(Error::Exists),
            Ok(_) | Err(Error::NotFound) => {}
            Err(error) => return Err(error),
        }
        let place = self.folder(folder)?;
        let long = self.writing()?.long_names.get(&(folder, names::key(name)));
        let long = long
            .cloned()
            .filter(|long| matches!(is_there(&place, long), Ok(false)));
        let for_guests = names::with_dot(name).filter(|_| folder == ROOT);
        let host = for_guests
            .or(long)
            .or(old)
            .or_else(|| names::for_host(name));
        host.filter(|host| !starts(host) && !is_head(host))
            .ok_or(Error::Denied)
    }

    /// Whether one more fits into a folder
    fn check_room(&self, folder: Id) -> Result<()> {
        let listing = self.node(folder)?.listing.as_ref();
        let count = listing.map_or(0, |listing| listing.children.len());
        if count >= MAX_CHILDREN || self.nodes.len() >= self.max_nodes {
            return Err(Error::Full);
        }
        Ok(())
    }

    // Commands

    pub(super) fn create(&mut self, folder: Id, name: &[u8], is_folder: bool) -> Result<Id> {
        self.writing()?;
        self.refuse_folder(folder)?;
        let host = self.new_name(folder, name, None, None)?;
        self.check_room(folder)?;
        if is_folder && self.way(folder)?.len() >= MAX_DEPTH {
            return Err(Error::Denied);
        }
        let place = self.folder(folder)?;
        let writing = self.writing.as_mut().ok_or(Error::ReadOnly)?;
        writing.kept.check_new(&self.root)?;
        let here = (&place, &*host);
        // Also something that the guest cannot see. Then its second part stays with it.
        if look(here)?.is_some() {
            return Err(Error::Exists);
        }
        let mut steps = Steps::default();
        let kept = self.put_away_second(&mut steps, folder, &place, &host)?;
        let made = self.make(here, is_folder);
        if let Some(kept) = kept {
            let result = made.as_ref().map(|_| ()).map_err(|error| *error);
            if let Err(error) = self.end(steps, result, &[&kept, &place]) {
                if let Ok(metadata) = &made {
                    // It is the guest's own, but the owner can have it open already.
                    let _ = self.take_away(folder, here, metadata);
                }
                return Err(error);
            }
        }
        let metadata = made?;
        let found = Found::of(&metadata).ok_or(Error::Broken)?;
        self.add_node(folder, host, name, found)
    }

    /// Makes an empty file or folder, which is the guest's own.
    fn make(&mut self, here: Place, is_folder: bool) -> Result<Metadata> {
        let metadata = if is_folder {
            calls::create_folder(here, 0o777).map_err(error)?;
            let folder = here.0.open_dir_nofollow(here.1).map_err(error)?;
            folder.dir_metadata()
        } else {
            let file = calls::create_file(here, 0o666).map_err(error)?;
            Metadata::from_file(&file)
        };
        let metadata = metadata.map_err(error)?;
        let writing = self.writing()?;
        writing.kept.count_new();
        if is_folder || metadata.len() == 0 {
            writing.add_own(&metadata);
        }
        Ok(metadata)
    }

    /// Moves something new to the kept files, because its command has failed.
    fn take_away(&mut self, parent: Id, place: Place, metadata: &Metadata) -> Result<()> {
        let state = self.writing()?.state(metadata)?;
        let (kept, name) = self.kept_place(parent, place.1, true)?;
        let mut steps = Steps::default();
        let result = self.retire(&mut steps, place, (&kept, &name), (Some(&state), None));
        self.end(steps, result, &[&kept, place.0])
    }

    /// A second part without a file, from a stop in the middle or from somebody else.
    /// A new file with the name must not get it. The answer is the folder where it is
    /// now, if there was one.
    fn put_away_second(
        &mut self,
        steps: &mut Steps,
        parent: Id,
        folder: &Dir,
        host: &OsStr,
    ) -> Result<Option<Dir>> {
        if !self.is_second_there(folder, host)? {
            return Ok(None);
        }
        let (kept, name) = self.kept_place(parent, host, false)?;
        let (from, to) = (beside(host), beside(&name));
        self.retire(steps, (folder, &from), (&kept, &to), (None, None))?;
        Ok(Some(kept))
    }

    /// Moves something in or between folders of the guest. Some disks take two names that
    /// differ in capitals for the same one; there it goes by the kept files.
    fn change_name(&mut self, steps: &mut Steps, from: Id, one: Place, other: Place) -> Result<()> {
        match steps.take(false, one, other) {
            Err(Error::Exists) if is_same_file(one, other)? => {
                let (kept, between) = self.kept_place(from, one.1, true)?;
                steps.take(false, one, (&kept, &between))?;
                steps.take(false, (&kept, &between), other)
            }
            result => result,
        }
    }

    pub(super) fn delete(&mut self, id: Id) -> Result<()> {
        let (folder, state) = self.unlocked(id)?;
        if self.has_draft(id) {
            return Err(Error::Denied);
        }
        let mut cost = None;
        if state.found.is_folder {
            let inner = self.folder(id)?;
            if !self.read(id, &inner)?.is_empty() {
                return Err(Error::NotEmpty);
            }
            let hidden = cost_of_hidden(&inner)?;
            cost = (!state.is_own).then_some(hidden);
        }
        let node = self.node(id)?;
        let (parent, host) = (node.parent, node.host.clone());
        let has_second = self.is_second_there(&folder, &host)?;
        let (kept, name) = self.kept_place(parent, &host, state.is_own)?;
        let mut steps = Steps::default();
        let mut result = self.retire(
            &mut steps,
            (&folder, &host),
            (&kept, &name),
            (Some(&state), cost),
        );
        if has_second && result.is_ok() {
            let (from, to) = (beside(&host), beside(&name));
            result = self.retire(&mut steps, (&folder, &from), (&kept, &to), (None, None));
        }
        self.end(steps, result, &[&kept, &folder])?;
        self.has_gone(id)?;
        self.hide(id)?;
        self.forget(id);
        Ok(())
    }

    pub(super) fn replace(&mut self, id: Id) -> Result<Id> {
        let (folder, state) = self.unlocked(id)?;
        if state.found.is_folder {
            return Err(Error::WrongKind);
        }
        if self.has_draft(id) {
            return Err(Error::Denied);
        }
        let node = self.node(id)?;
        let (parent, host, guests) = (node.parent, node.host.clone(), node.name.clone());
        let has_second = self.is_second_there(&folder, &host)?;
        let (kept, name) = self.kept_place(parent, &host, true)?;
        let writing = self.writing.as_mut().ok_or(Error::ReadOnly)?;
        writing.kept.check_new(&self.root)?;
        let fresh = writing.kept.passing_name(&kept, &host)?;
        let promised = state.cost();
        writing.kept.promise(&self.root, promised)?;

        let (place, draft) = ((&folder, &*host), (&kept, &*name));
        let new = calls::create_file(draft, 0o600).map_err(error);
        let old = open_file(&folder, &host);
        let mut steps = Steps::default();
        let mut version_name = None;
        let mut result = new.as_ref().map_err(|error| *error).and_then(|new| {
            copy_rights(&old?, new, false)?;
            // It changed only now. The guest can ask again.
            let version = Version {
                host: &host,
                part: Part::Data,
                partner: None,
            };
            version_name = steps.swap(draft, &fresh, place, &state, version, writing)?;
            version_name.is_some().then_some(()).ok_or(Error::Broken)
        });
        let version = version_name.unwrap_or_default();
        if has_second && result.is_ok() {
            let (from, to) = (beside(&host), beside(&version));
            result = self.retire(&mut steps, (&folder, &from), (&kept, &to), (None, None));
        }
        let result = self.end(steps, result, &[&kept, &folder]);
        let writing = self.writing()?;
        writing.kept.end_promise(promised, result.is_ok());
        let new = new?;
        let metadata = Metadata::from_file(&new).map_err(error)?;
        if let Err(error) = result {
            // Empty, and made a moment ago
            let new = writing.state(&metadata)?;
            if new.stamp.length == 0 && is_at(draft, &new) {
                let _ = calls::remove_file(draft);
            }
            return Err(error);
        }
        writing.kept.count_new();
        writing.settle((&kept, &version), &state, promised, false);
        // If something is in it, that is not from the guest.
        if metadata.len() == 0 {
            writing.add_own(&metadata);
        }
        let found = Found::of(&metadata).ok_or(Error::Broken)?;
        self.clear();
        self.has_gone(id)?;
        self.forget(id);
        self.add_node(parent, host, &guests, found)
    }

    pub(super) fn put(&mut self, id: Id, to: Id, name: Option<&[u8]>) -> Result<()> {
        let (from_folder, state) = self.unlocked(id)?;
        if !self.node(to)?.found.is_folder {
            return Err(Error::WrongKind);
        }
        self.refuse_folder(to)?;
        let way = self.way(to)?;
        if way.contains(&id) {
            return Err(Error::Nested);
        }
        let node = self.node(id)?;
        let (from, host, old_name) = (node.parent, node.host.clone(), node.name.clone());
        let name = name.unwrap_or(&old_name).to_vec();
        let old = (name == old_name && !names::is_for_guests(&host)).then(|| host.clone());
        let new = self.new_name(to, &name, Some(id), old)?;
        if (from, &host) == (to, &new) {
            return Ok(());
        }
        if from != to {
            self.check_room(to)?;
            if state.found.is_folder {
                let inner = self.folder(id)?;
                let most = MAX_DEPTH.checked_sub(way.len() + 1).ok_or(Error::Denied)?;
                check_depth(&inner, most, &mut 0)?;
            }
        }
        let to_folder = self.folder(to)?;
        let (one, other) = ((&from_folder, &*host), (&to_folder, &*new));
        // Also something that the guest cannot see. Then its second part stays with it.
        if look(other)?.is_some() && !is_same_file(one, other)? {
            return Err(Error::Exists);
        }
        self.keep_type(id, &host, &new)?;
        let has_second = self.is_second_there(&from_folder, &host)?;
        let (second_from, second_to) = (beside(&host), beside(&new));
        let seconds = ((&from_folder, &*second_from), (&to_folder, &*second_to));

        let mut steps = Steps::default();
        let kept = match has_second && is_same_file(seconds.0, seconds.1)? {
            true => None,
            false => self.put_away_second(&mut steps, to, &to_folder, &new)?,
        };
        let mut result = self.change_name(&mut steps, from, one, other);
        if result.is_ok() && !is_at(other, &state) {
            // The owner was faster: something else had the old name.
            result = Err(Error::NotFound);
        }
        let mut second = None;
        if has_second && result.is_ok() {
            let (one, other) = seconds;
            result = look(one).and_then(|there| {
                second = there.and_then(|there| self.writing.as_ref()?.state(&there).ok());
                self.change_name(&mut steps, from, one, other)
            });
        }
        let folders = kept.iter().chain([&to_folder, &from_folder]);
        self.end(steps, result, &folders.collect::<Vec<_>>())?;

        self.hide(id)?;
        let writing = self.writing()?;
        writing.renew(&state, other);
        if let Some(second) = &second {
            writing.renew(second, (&to_folder, &second_to));
        }
        for live in writing.live.values_mut() {
            if live.file != Some(id) {
                continue;
            }
            (live.parent, live.host, live.opened) = (to, new.clone(), new.clone());
            // Moving has changed the second time of what the drafts replace. If it was
            // another one before that already, the owner has changed the file.
            for (unit, before) in [Some(&state), second.as_ref()].into_iter().enumerate() {
                let name = live.name_of(unit);
                if let Some(Draft {
                    base: Some(base), ..
                }) = &mut live.drafts[unit]
                    && before.is_some_and(|before| before.stamp == base.stamp)
                    && let Ok(Some(now)) = look((&to_folder, &name))
                    && base.has_same_content(&now)
                {
                    base.stamp = stamp(&now);
                }
            }
        }
        let node = self.nodes.get_mut(&id).ok_or(Error::NotFound)?;
        (node.parent, node.host, node.name) = (to, new, name.clone());
        self.show(to, &name, Some(id));
        Ok(())
    }

    /// The guest gave a file the type that its ending has anyway, and so nobody wrote
    /// it down. With another ending it has to be.
    fn keep_type(&mut self, id: Id, old: &OsStr, new: &OsStr) -> Result<()> {
        let said = self.node(id)?.said;
        match said.filter(|said| said[..8] != [0; 8] && !self.has_draft(id)) {
            Some(said)
                if type_and_creator(old) == said[..8] && type_and_creator(new) != said[..8] =>
            {
                let folder = self.folder_of(id)?;
                match self.is_second_there(&folder, old)? {
                    true => Ok(()),
                    false => self.write_finder(id, &said),
                }
            }
            _ => Ok(()),
        }
    }

    pub(super) fn exchange(&mut self, one: Id, other: Id) -> Result<()> {
        let ids = [one, other];
        let mut found = Vec::new();
        for id in ids {
            let (folder, state) = self.unlocked(id)?;
            if state.found.is_folder {
                return Err(Error::WrongKind);
            }
            // The guest can close them first.
            if self.has_draft(id) {
                return Err(Error::Denied);
            }
            let host = self.node(id)?.host.clone();
            let has_second = self.is_second_there(&folder, &host)?;
            found.push((folder, host, state, has_second));
        }
        let [first, second] = &found[..] else {
            return Err(Error::Broken);
        };
        // The resources go with the data, but the type stays with the name. So both get
        // a new second part, before anything moves.
        let mut drafts = [None, None];
        if !BOTH_IN_ONE && (first.3 || second.3) {
            for (at, (own, others)) in [(first, second), (second, first)].into_iter().enumerate() {
                match self.second_with(ids[at], own, others) {
                    Ok(draft) => drafts[at] = draft,
                    Err(error) => {
                        drafts
                            .into_iter()
                            .flatten()
                            .for_each(|draft| self.drop_draft(draft));
                        return Err(error);
                    }
                }
            }
        }

        let mut steps = Steps::default();
        let (here, there) = ((&first.0, &*first.1), (&second.0, &*second.1));
        let mut result = steps.take(true, here, there).and_then(|()| {
            let is_good = is_at(here, &second.2) && is_at(there, &first.2);
            is_good.then_some(()).ok_or(Error::NotFound)
        });
        for ((id, (folder, host, _, has_second)), draft) in ids.iter().zip(&found).zip(&mut drafts)
        {
            if result.is_err() {
                break;
            }
            // Nothing may return early here: the steps have to go back if one fails.
            result = self.exchange_second(&mut steps, *id, (folder, host), *has_second, draft);
        }
        // The kept files that this step changed are in the folders of the drafts, or of
        // what has gone there without one.
        let kept_folders: Result<Vec<Dir>> = (drafts.iter().flatten().map(|draft| &draft.folder))
            .chain(steps.retired.iter().map(|old| &old.folder))
            .map(|folder| folder.try_clone().map_err(error))
            .collect();
        let mut folders = Vec::new();
        match &kept_folders {
            Ok(kept) => folders.extend(kept),
            Err(error) => result = result.and(Err(*error)),
        }
        folders.extend([&first.0, &second.0]);
        if let Err(error) = self.end(steps, result, &folders) {
            drafts
                .into_iter()
                .flatten()
                .for_each(|draft| self.drop_draft(draft));
            return Err(error);
        }
        for draft in drafts.into_iter().flatten() {
            self.placed(&draft)?;
        }
        for id in ids {
            self.forget_second(id)?;
        }
        let writing = self.writing()?;
        writing.renew(&first.2, there);
        writing.renew(&second.2, here);
        for live in writing.live.values_mut() {
            let now = match live.file {
                Some(file) if file == one => (other, second),
                Some(file) if file == other => (one, first),
                _ => continue,
            };
            live.file = Some(now.0);
            live.host = now.1.1.clone();
            live.opened = live.host.clone();
        }
        let parents = [self.node(one)?.parent, self.node(other)?.parent];
        for live in self.writing()?.live.values_mut() {
            match live.file {
                Some(file) if file == one => live.parent = parents[0],
                Some(file) if file == other => live.parent = parents[1],
                _ => {}
            }
        }
        for (id, now) in [(one, second.2.found), (other, first.2.found)] {
            self.nodes.get_mut(&id).ok_or(Error::NotFound)?.found = now;
        }
        Ok(())
    }

    /// The second part of a file is another one by a step of ours.
    fn forget_second(&mut self, id: Id) -> Result<()> {
        if !BOTH_IN_ONE {
            let live = self.writing()?.live.values_mut();
            live.filter(|live| live.file == Some(id))
                .for_each(|live| live.saved[Part::Resources as usize] = None);
        }
        Ok(())
    }

    /// The resources of one of two files that change places
    fn exchange_second(
        &mut self,
        steps: &mut Steps,
        id: Id,
        (folder, host): (&Dir, &OsStr),
        has_second: bool,
        draft: &mut Option<Draft>,
    ) -> Result<()> {
        let its_name = beside(host);
        let place = (folder, &*its_name);
        match draft {
            Some(draft) => {
                let version = Version {
                    host,
                    part: Part::Resources,
                    partner: None,
                };
                let fresh = self.fresh_name(draft, &its_name)?;
                let is_done = steps.put(draft, &fresh, place, version, self.writing()?)?;
                is_done.then_some(()).ok_or(Error::NotFound)
            }
            None if has_second => {
                let parent = self.node(id)?.parent;
                let (kept, name) = self.kept_place(parent, host, false)?;
                self.retire(steps, place, (&kept, &beside(&name)), (None, None))
            }
            None => Ok(()),
        }
    }

    /// A second part for a file with its own type and the resources of another one.
    /// None: there is nothing in it.
    fn second_with(
        &mut self,
        id: Id,
        own: &(Dir, OsString, State, bool),
        others: &(Dir, OsString, State, bool),
    ) -> Result<Option<Draft>> {
        let (folder, host, _, has_second) = own;
        let mut old = match has_second {
            true => Some(open_file(folder, &beside(host))?),
            false => None,
        };
        let head = match &mut old {
            Some(old) => Head::of(old).ok_or(Error::Denied)?,
            None => Head::new(&self.node(id)?.said.unwrap_or_default()),
        };
        let mut resources = None;
        if others.3 {
            let mut file = open_file(&others.0, &beside(&others.1))?;
            let double = double::read(&mut file).ok_or(Error::Denied)?;
            resources = double.resources.map(|place| (file, place));
        }
        let (start, length) = resources.as_ref().map_or((0, 0), |(_, place)| *place);
        if length == 0 && !has_second {
            return Ok(None);
        }
        let base = match &old {
            Some(old) => {
                let metadata = Metadata::from_file(old).map_err(error)?;
                Some(self.writing()?.state(&metadata)?)
            }
            None => None,
        };
        let data = open_file(folder, host)?;
        let source = Source {
            old: resources.as_ref().map(|(file, _)| file),
            start,
            length,
            head: Some(head),
            rights: match &old {
                Some(old) => (old, true),
                None => (&data, false),
            },
        };
        let parent = self.node(id)?.parent;
        let (kept, name) = self.kept_place(parent, host, true)?;
        let mut draft = self.make_draft(kept, beside(&name), Part::Resources, base, source)?;
        match draft.seal() {
            Ok(()) => Ok(Some(draft)),
            Err(error) => {
                self.drop_draft(draft);
                Err(error)
            }
        }
    }

    pub(super) fn change(&mut self, id: Id, change: &Change) -> Result<()> {
        self.writing()?;
        if id == ROOT {
            return Err(Error::Denied);
        }
        let info = self.info(id)?;
        match info.kind {
            Kind::Folder { .. } => {
                if let Some(finder) = change.finder {
                    self.nodes.get_mut(&id).ok_or(Error::NotFound)?.said = Some(finder);
                }
                // Only a folder that the guest has made gets a date.
                let (_, state) = match self.unlocked(id) {
                    Err(Error::Denied) => return Ok(()),
                    found => found?,
                };
                if let Some(modified) = change.modified.filter(|_| state.is_own) {
                    let folder = self.folder(id)?;
                    calls::set_folder_modified(&folder, modified).map_err(error)?;
                    let parent = self.node(id)?.parent;
                    for id in [id, parent] {
                        if let Some(node) = self.nodes.get_mut(&id) {
                            node.count = None;
                            if let Some(listing) = &mut node.listing {
                                listing.modified = None;
                            }
                        }
                    }
                }
            }
            Kind::File { finder: old, .. } => {
                if let Some(new) = change.finder.filter(|new| *new != old) {
                    self.change_finder(id, &old, new)?;
                }
                if let Some(modified) = change.modified {
                    self.change_modified(id, info.modified, modified)?;
                }
            }
        }
        // Nobody can set when a file was made: only macOS moves it back by itself, if the
        // file is older than that.
        Ok(())
    }

    fn change_finder(&mut self, id: Id, old: &Finder, new: Finder) -> Result<()> {
        let folder = self.folder_of(id)?;
        let host = self.node(id)?.host.clone();
        let has_second = match BOTH_IN_ONE {
            true => super::Second::of(&folder, self.node(id)?).finder.is_some(),
            false => self.is_second_there(&folder, &host)?,
        };
        let is_lost = |disk: &mut Self| -> Result<()> {
            // Mac OS 9 says where the icon is for each file of a folder that somebody
            // looks at. That alone is not worth a second part, but if there will be
            // one for another reason, it gets this.
            disk.nodes.get_mut(&id).ok_or(Error::NotFound)?.said = Some(new);
            Ok(())
        };
        if !self.has_draft(id) {
            let is_same_type = new[..8] == old[..8] || new[..8] == [0; 8];
            let is_owners = !BOTH_IN_ONE && has_second && !self.is_second_own(&folder, &host)?;
            // The same holds for one of the owner's: a copy of all resources, and an old
            // version of each, only because somebody has opened a folder.
            if is_same_type && (!has_second || is_owners) {
                return is_lost(self);
            }
            if let Err(error) = self.unlocked(id) {
                return if is_same_type {
                    is_lost(self)
                } else {
                    Err(error)
                };
            }
            // While a guest copies, a file has another type for some time. After that
            // nothing may be left of it.
            let is_plain = new[..8] == [0; 8] || new[..8] == type_and_creator(&host);
            if is_plain && !BOTH_IN_ONE && self.is_second_needless(&folder, &host)? {
                let parent = self.node(id)?.parent;
                let mut steps = Steps::default();
                if let Some(kept) = self.put_away_second(&mut steps, parent, &folder, &host)? {
                    self.end(steps, Ok(()), &[&kept, &folder])?;
                }
                self.forget_second(id)?;
                return is_lost(self);
            }
        }
        self.write_finder(id, &new)
    }

    /// Whether the guest has written the second part in this run
    fn is_second_own(&mut self, folder: &Dir, host: &OsStr) -> Result<bool> {
        match look((folder, &beside(host)))? {
            Some(there) => Ok(self.writing()?.state(&there)?.is_guests),
            None => Ok(false),
        }
    }

    /// Whether a second part has no resources, and only the guest has written it
    fn is_second_needless(&mut self, folder: &Dir, host: &OsStr) -> Result<bool> {
        if !self.is_second_own(folder, host)? {
            return Ok(false);
        }
        let double = double::read(&mut open_file(folder, &beside(host))?);
        Ok(double.is_some_and(|double| double.resources.is_none_or(|(_, length)| length == 0)))
    }

    fn write_finder(&mut self, id: Id, finder: &Finder) -> Result<()> {
        let part = Part::Resources;
        let key = self.enter(id, part, true)?;
        let had_draft = self.live(key)?.drafts[unit(part)].is_some();
        let result = self.draft(key, part, u64::MAX).and_then(|draft| {
            if let Some(head) = &mut draft.head {
                head.set_finder(finder);
                return Ok(());
            }
            let name = OsStr::new("com.apple.FinderInfo");
            calls::set_attribute(draft.file()?, name, finder).map_err(error)
        });
        // Otherwise somebody else is writing it, or it waits for the data.
        let result = match result {
            _ if had_draft => result,
            Ok(()) => self.finish(key, part),
            Err(error) => self.has_failed(key, part, error),
        };
        if let (Ok(()), false, Some(node)) = (result, had_draft, self.nodes.get_mut(&id)) {
            node.said = Some(*finder);
        }
        self.leave(key, part, true);
        result
    }

    fn change_modified(&mut self, id: Id, old: SystemTime, new: SystemTime) -> Result<()> {
        // The guest only knows seconds. What it has heard says nothing new.
        let seconds = |time: SystemTime| {
            let after = time.duration_since(SystemTime::UNIX_EPOCH);
            after.map(|time| Duration::from_secs(time.as_secs()))
        };
        if matches!((seconds(old), seconds(new)), (Ok(old), Ok(new)) if old == new) {
            return Ok(());
        }
        let unit = unit(Part::Data);
        for live in self.writing()?.live.values_mut() {
            if let (true, Some(draft)) = (live.file == Some(id), &mut live.drafts[unit]) {
                draft.modified = Some(new);
                return Ok(());
            }
        }
        // The owner's files keep their dates, like the places of their icons. An error
        // would only disturb.
        let (folder, before) = match self.unlocked(id) {
            Err(Error::Denied) => return Ok(()),
            found => found?,
        };
        if !before.is_guests {
            return Ok(());
        }
        let node = self.node(id)?;
        let host = node.host.clone();
        let file = open_file(&folder, &host)?;
        check_metadata(&Metadata::from_file(&file).map_err(error)?, node)?;
        calls::set_modified(&file, new).map_err(error)?;
        let now = Metadata::from_file(&file).map_err(error)?;
        let is_as_set = now.modified().is_ok_and(|now| now.into_std() == new);
        if is_as_set && now.len() == before.stamp.length {
            // The owner can have written into it a moment ago, and the new time hides
            // that. So from now on it is kept when it goes.
            self.writing()?.note(&now, false);
        }
        Ok(())
    }

    // Open files

    fn enter(&mut self, id: Id, part: Part, writes: bool) -> Result<u64> {
        let node = self.node(id)?;
        if node.found.is_folder {
            return Err(Error::WrongKind);
        }
        let (parent, host) = (node.parent, node.host.clone());
        if writes {
            let (folder, _) = self.unlocked(id)?;
            if part == Part::Resources && self.is_second_there(&folder, &host)? {
                let second = look((&folder, &beside(&host)))?.ok_or(Error::NotFound)?;
                self.refuse_locked(&second, &beside(&host))?;
            }
        }
        let has_draft = |live: &Live| live.drafts[unit(part)].is_some();
        let writing = self.writing()?;
        let mut all = writing.live.iter();
        // A program that writes a file opens its resources by the name, also if the
        // owner has put another file there since. They belong to what it writes.
        let is_followed = |live: &Live| {
            let is_named = (live.parent, &live.opened) == (parent, &host);
            is_named
                && !live.is_gone
                && live.writers[Part::Data as usize] > 0
                && (live.host != live.opened || live.drafts[Part::Data as usize].is_some())
        };
        let same = all.find(|(_, live)| live.file == Some(id));
        let same = same.or_else(|| {
            let is_wanted = writes && part == Part::Resources;
            let mut all = writing.live.iter().filter(|_| is_wanted);
            all.find(|(_, live)| is_followed(live))
        });
        let same = same.map(|(key, live)| {
            let is_other = live.file != Some(id);
            let is_open = is_other && live.parts[part as usize].is_some();
            (*key, has_draft(live) || is_open, live.file)
        });
        let open = match same {
            Some((_, true, _)) => None,
            Some((_, _, Some(file))) if self.nodes.contains_key(&file) => self
                .open_part(file, part)
                .or_else(|_| self.open_part(id, part))?,
            _ => self.open_part(id, part)?,
        };
        let writing = self.writing()?;
        let key = same.map_or(writing.next, |(key, _, _)| key);
        if same.is_none() {
            writing.next += 1;
        }
        let live = writing.live.entry(key).or_insert_with(|| Live {
            file: Some(id),
            parent,
            opened: host.clone(),
            host,
            is_gone: false,
            is_told: false,
            saved: [None, None],
            lost: None,
            drafts: [None, None],
            parts: [None, None],
            writers: [0; 2],
            handles: 0,
            names: [None, None],
            versions: [None, None],
        });
        if live.host == live.opened {
            // The number of what has the name now
            live.file = Some(id);
        }
        if !has_draft(live) && open.is_some() {
            live.parts[part as usize] = open;
        }
        live.handles += 1;
        live.writers[part as usize] += usize::from(writes);
        Ok(key)
    }

    /// A fork of the guest is gone. If it did not finish, nothing comes to its place.
    fn leave(&mut self, key: u64, part: Part, writes: bool) {
        let Ok(live) = self.live(key) else { return };
        live.handles -= 1;
        live.writers[part as usize] -= usize::from(writes);
        let unit = unit(part);
        let is_over = live.writers_of(unit) == 0;
        let draft = live.drafts[unit].take_if(|draft| is_over && draft.unfinished.contains(&true));
        if let (Some(draft), Ok(writing)) = (draft, self.writing()) {
            writing.leave(draft);
        }
        // The other part can have waited for this one. The guest has closed it, so it
        // comes to its place.
        let _ = self.come(key);
        if let Ok(writing) = self.writing()
            && writing.live.get(&key).is_some_and(|live| live.handles == 0)
            && let Some(live) = writing.live.remove(&key)
        {
            let drafts = live.drafts.into_iter().flatten();
            drafts.for_each(|draft| writing.leave(draft));
        }
    }

    /// The owner can have made or changed a second part since the guest opened it. What
    /// the guest writes must not get mixed with that unseen.
    fn look_again(&mut self, key: u64, part: Part) -> Result<()> {
        let live = self.live(key)?;
        // What the guest has saved, it knows.
        let is_known = live.saved[unit(part)].is_some();
        if let (None, Some(file), false) = (&live.drafts[unit(part)], live.file, is_known) {
            let open = self.open_part(file, part)?;
            self.live(key)?.parts[part as usize] = open;
        }
        Ok(())
    }

    /// Whether the owner has put something else to the place of what this has saved
    fn is_taken(&mut self, key: u64, unit: usize) -> Result<bool> {
        let live = self.live(key)?;
        let (parent, name) = (live.parent, live.name_of(unit));
        let Some(saved) = live.saved[unit] else {
            return Ok(false);
        };
        let folder = self.folder(parent)?;
        let Some(there) = look((&folder, &name))? else {
            return Ok(true);
        };
        let is_ours = match self.writing()?.state(&there) {
            Ok(state) => state.is_guests && state.found.is_same(&saved),
            Err(_) => false,
        };
        Ok(!is_ours)
    }

    /// The draft of an open file. If there is none yet, it begins with the first `keep`
    /// bytes of the part.
    fn draft(&mut self, key: u64, part: Part, keep: u64) -> Result<&mut Draft> {
        let unit = unit(part);
        if self.live(key)?.drafts[unit].is_none() {
            let draft = self.begin_draft(key, part, keep)?;
            self.live(key)?.drafts[unit] = Some(draft);
        }
        self.live(key)?.drafts[unit].as_mut().ok_or(Error::Broken)
    }

    fn begin_draft(&mut self, key: u64, part: Part, keep: u64) -> Result<Draft> {
        let live = self.live(key)?;
        if live.is_gone {
            return Err(Error::NotFound);
        }
        let (file, parent, host) = (live.file, live.parent, live.host.clone());
        self.refuse_folder(parent)?;
        if self.is_taken(key, unit(part))? {
            return self.begin_beside(key, part, keep);
        }
        let folder = self.folder(parent)?;
        let data = open_file(&folder, &host)?;
        let metadata = Metadata::from_file(&data).map_err(error)?;
        if let Some(file) = file {
            check_metadata(&metadata, self.node(file)?)?;
        }
        self.refuse_locked(&metadata, &host)?;
        let has_second = self.is_second_there(&folder, &host)?;
        let (kept, name) = self.place_of_draft(key, part)?;
        if BOTH_IN_ONE || part == Part::Data {
            if BOTH_IN_ONE && has_second {
                // Its resources can be there, and they would come back.
                return Err(Error::Denied);
            }
            let base = self.writing()?.state(&metadata)?;
            // If only the resources get shorter, the data come along whole.
            let keep = if part == Part::Data { keep } else { u64::MAX };
            let source = Source {
                old: Some(&data),
                start: 0,
                length: metadata.len().min(keep),
                head: None,
                rights: (&data, true),
            };
            return self.make_draft(kept, name, part, Some(base), source);
        }
        let its_name = beside(&host);
        let mut old = match has_second {
            true => Some(open_file(&folder, &its_name)?),
            false => None,
        };
        let mut place = (0, 0);
        let mut base = None;
        let head = match &mut old {
            Some(old) => {
                let metadata = Metadata::from_file(old).map_err(error)?;
                self.refuse_locked(&metadata, &its_name)?;
                base = Some(self.writing()?.state(&metadata)?);
                let double = double::read(old).ok_or(Error::Denied)?;
                place = double.resources.unwrap_or_default();
                Head::of(old).ok_or(Error::Denied)?
            }
            None => {
                let said = match file {
                    Some(file) => self.node(file)?.said,
                    None => None,
                };
                Head::new(&said.unwrap_or_default())
            }
        };
        let source = Source {
            old: old.as_ref(),
            start: place.0,
            length: place.1.min(keep),
            head: Some(head),
            rights: match &old {
                Some(old) => (old, true),
                None => (&data, false),
            },
        };
        self.make_draft(kept, beside(&name), part, base, source)
    }

    /// Where a new draft lies, and its name without "._"
    fn place_of_draft(&mut self, key: u64, part: Part) -> Result<(Dir, OsString)> {
        let live = self.live(key)?;
        let (parent, host) = (live.parent, live.host.clone());
        let partner = live.names[1 - part as usize].clone();
        let (kept, mut name) = self.kept_place(parent, &host, true)?;
        // Two parts of one file belong together also among the kept ones.
        if let Some(partner) = partner
            && !is_there(&kept, &name_of_part(&partner, part))?
        {
            name = partner;
        }
        self.live(key)?.names[part as usize] = Some(name.clone());
        Ok((kept, name))
    }

    /// A draft of what the guest has saved, after the owner has put something else
    /// there. It begins with what the guest has open, and will not get to that place.
    fn begin_beside(&mut self, key: u64, part: Part, keep: u64) -> Result<Draft> {
        let (kept, name) = self.place_of_draft(key, part)?;
        let live = self.live(key)?;
        let found = live.saved[unit(part)].ok_or(Error::Broken)?;
        let file = live.file;
        // Where both parts are one file, the resources come along with the data.
        let (from, keep) = match part {
            Part::Resources if BOTH_IN_ONE => (Part::Data, u64::MAX),
            part => (part, keep),
        };
        let open = live.parts[from as usize].as_ref();
        let open = open.ok_or(Error::Broken)?;
        let (mut old, start) = (open.file.try_clone().map_err(error)?, open.start);
        // If the owner wrote into the same file, it can be shorter now.
        let there = old.metadata().map_err(error)?.len().saturating_sub(start);
        let length = open.length.unwrap_or(there).min(there).min(keep);
        let has_head = !BOTH_IN_ONE && part == Part::Resources;
        let said = file.and_then(|file| self.node(file).ok()?.said);
        let head = has_head
            .then(|| Head::of(&mut old).unwrap_or_else(|| Head::new(&said.unwrap_or_default())));
        // Nothing is like this, so it never counts as the file in place.
        let none = Stamp {
            length: 0,
            modified: (0, -1),
            changed: (0, -1),
        };
        let base = State {
            found,
            stamp: none,
            is_guests: true,
            is_own: true,
        };
        let source = Source {
            old: Some(&old),
            start,
            length,
            head,
            rights: (&old, true),
        };
        let name = if has_head { beside(&name) } else { name };
        self.make_draft(kept, name, part, Some(base), source)
    }

    /// Makes a second file. If that fails, nothing is left of it.
    fn make_draft(
        &mut self,
        folder: Dir,
        name: OsString,
        part: Part,
        base: Option<State>,
        source: Source,
    ) -> Result<Draft> {
        let Self { root, writing, .. } = self;
        let kept = &mut writing.as_mut().ok_or(Error::ReadOnly)?.kept;
        let head = source.head.as_ref().map_or(0, |head| head.bytes.len()) as u64;
        #[cfg(target_os = "macos")]
        let second = macos::length_of_second(&source)?;
        #[cfg(not(target_os = "macos"))]
        let second = 0;
        let length = head + source.length + second;
        let promised = base.map_or(0, |base| base.cost());
        let charged = cost(length);
        kept.check_new(root)?;
        kept.promise(root, promised)?;
        if let Err(error) = kept.grow(root, charged) {
            kept.end_promise(promised, false);
            return Err(error);
        }
        let place = (&folder, &*name);
        let mut is_made = false;
        let made = kept.write(root, length, length).and_then(|()| {
            #[cfg(target_os = "macos")]
            let parts = macos::make(place, &source, second, &mut is_made)?;
            #[cfg(not(target_os = "macos"))]
            let parts = {
                let mut parts = [None, None];
                parts[part as usize] = Some(Open {
                    file: make(place, &source, &mut is_made)?,
                    start: head,
                    length: Some(source.length),
                });
                parts
            };
            let open = parts.iter().flatten().next().ok_or(Error::Broken)?;
            let metadata = Metadata::from_file(&open.file).map_err(error)?;
            Ok((Found::of(&metadata).ok_or(Error::Broken)?, parts))
        });
        let (found, parts) = match made {
            Ok(made) => made,
            Err(error) => {
                if is_made {
                    let _ = calls::remove_file(place);
                }
                kept.shrink(charged);
                kept.end_promise(promised, false);
                return Err(error);
            }
        };
        // It counts until it is removed, or something else in exchange for it.
        kept.count_new();
        let _ = part;
        Ok(Draft {
            folder,
            name,
            found,
            base,
            parts,
            unfinished: [false; 2],
            head: source.head,
            charged,
            promised,
            old: None,
            holes: 0,
            modified: None,
            written: SystemTime::now(),
            sealed: None,
            is_doubtful: false,
            is_away: false,
        })
    }

    /// Removes a draft that nobody has written into.
    fn drop_draft(&mut self, draft: Draft) {
        let Ok(writing) = self.writing() else { return };
        let there = look(draft.place());
        let is_it = |there: &Metadata| Found::of(there).is_some_and(|it| it.is_same(&draft.found));
        if there.is_ok_and(|there| there.as_ref().is_some_and(is_it))
            && calls::remove_file(draft.place()).is_ok()
        {
            writing.kept.shrink(draft.charged);
            writing.kept.count_gone();
        }
        writing.kept.end_promise(draft.promised, false);
    }

    fn write_at(&mut self, key: u64, part: Part, offset: u64, data: &[u8]) -> Result<()> {
        let count = data.len() as u64;
        let end = offset.checked_add(count).ok_or(Error::Full)?;
        if count == 0 {
            return Ok(());
        }
        self.draft(key, part, u64::MAX)?;
        let Self { root, writing, .. } = self;
        let writing = writing.as_mut().ok_or(Error::ReadOnly)?;
        let live = writing.live.get_mut(&key).ok_or(Error::Broken)?;
        let draft = live.drafts[unit(part)].as_mut().ok_or(Error::Broken)?;
        draft.check_home()?;
        let open = draft.parts[part as usize].as_mut().ok_or(Error::Broken)?;
        let length = open.length.ok_or(Error::Broken)?;
        draft.unfinished[part as usize] = true;
        let growth = end.saturating_sub(length);
        // What is between the end and the offset is a hole, too.
        let hole = offset.saturating_sub(length);
        let counted = count.min(draft.holes);
        writing.kept.grow(root, growth)?;
        let written = writing
            .kept
            .write(root, count - counted + hole, count)
            .and_then(|()| calls::write_at(&open.file, open.start + offset, data).map_err(error));
        if let Err(error) = written {
            // As before. What was there already can have changed, like on any full disk,
            // but only in the draft.
            let _ = calls::set_length(&open.file, open.start + length);
            writing.kept.shrink(growth);
            return Err(error);
        }
        open.length = Some(length.max(end));
        draft.holes = draft.holes - counted + hole;
        draft.charged += growth;
        (draft.modified, draft.written) = (None, SystemTime::now());
        Ok(())
    }

    fn set_len(&mut self, key: u64, part: Part, length: u64) -> Result<()> {
        self.look_again(key, part)?;
        if self.live(key)?.len(part)? == length {
            return Ok(());
        }
        self.draft(key, part, length)?;
        let Self { root, writing, .. } = self;
        let writing = writing.as_mut().ok_or(Error::ReadOnly)?;
        let live = writing.live.get_mut(&key).ok_or(Error::Broken)?;
        let draft = live.drafts[unit(part)].as_mut().ok_or(Error::Broken)?;
        draft.check_home()?;
        let open = draft.parts[part as usize].as_mut().ok_or(Error::Broken)?;
        let old = open.length.ok_or(Error::Broken)?;
        draft.unfinished[part as usize] = true;
        // All of it counts before the file grows, although the disk only needs it when
        // something is written there.
        let growth = length.saturating_sub(old);
        writing.kept.grow(root, growth)?;
        let set = writing
            .kept
            .write(root, growth, growth)
            .and_then(|()| calls::set_length(&open.file, open.start + length).map_err(error));
        if let Err(error) = set {
            writing.kept.shrink(growth);
            return Err(error);
        }
        let shorter = old.saturating_sub(length);
        writing.kept.shrink(shorter);
        draft.charged = draft.charged + growth - shorter;
        draft.holes = (draft.holes + growth).min(length);
        (draft.modified, draft.written) = (None, SystemTime::now());
        open.length = Some(length);
        Ok(())
    }

    /// The guest wants to have saved what it wrote.
    fn flush(&mut self, key: u64, part: Part) -> Result<()> {
        self.finish(key, part)?;
        match &mut self.live(key)?.drafts[unit(part)] {
            // It waits for the other part, but it is on the disk.
            Some(draft) => {
                draft.write_head()?;
                draft.sync()
            }
            None => Ok(()),
        }
    }

    /// The guest has closed or flushed a fork in good order.
    fn finish(&mut self, key: u64, part: Part) -> Result<()> {
        if let Some(draft) = &mut self.live(key)?.drafts[unit(part)] {
            draft.unfinished[part as usize] = false;
        }
        self.come(key)
            .or_else(|error| self.has_failed(key, part, error))
    }

    /// What the guest has heard to have failed must not happen later by itself.
    fn has_failed(&mut self, key: u64, part: Part, error: Error) -> Result<()> {
        if let Some(draft) = &mut self.live(key)?.drafts[unit(part)] {
            draft.unfinished[part as usize] = true;
        }
        Err(error)
    }

    /// A name that a draft gets right before its place, see `Steps::swap`
    fn fresh_name(&mut self, draft: &Draft, host: &OsStr) -> Result<OsString> {
        self.writing()?.kept.passing_name(&draft.folder, host)
    }

    /// Brings the drafts of a file to their places, both in one command, unless the
    /// guest is still writing one of them.
    fn come(&mut self, key: u64) -> Result<()> {
        let live = self.live(key)?;
        if live.is_unfinished() || live.drafts.iter().all(Option::is_none) {
            return Ok(());
        }
        let (file, parent, host) = (live.file, live.parent, live.host.clone());
        let names = [0, 1].map(|unit| live.name_of(unit));
        let mut versions = live.versions.clone();
        let [mut data, mut second] = std::mem::take(&mut live.drafts);
        let mut steps = Steps::default();
        let seal = |draft: &mut Option<Draft>| draft.as_mut().map_or(Ok(()), Draft::seal);
        let ready = seal(&mut data).and_then(|()| seal(&mut second));
        // A draft can have waited for long. Nothing moves if its folder is not there any
        // more, also not for a moment.
        let ready = ready.and_then(|()| self.check_home([&data, &second]));
        // The folder can have become a program or a repository since.
        let ready = ready.and_then(|()| self.refuse_folder(parent));
        let folder = ready.and_then(|()| self.folder(parent));
        let folder = match folder {
            Ok(folder) => folder,
            Err(error) => return self.give_up(key, [data, second], error),
        };
        // Whether each one gets to its place. The data go first.
        let mut come = [true; 2];
        let mut result = Ok(());
        if let Some(draft) = &mut data {
            let version = Version {
                host: &host,
                part: Part::Data,
                partner: versions[1].as_deref(),
            };
            result = self
                .fresh_name(draft, &host)
                .and_then(|fresh| {
                    let place = (&folder, &*names[0]);
                    steps.put(draft, &fresh, place, version, self.writing()?)
                })
                .map(|is| come[0] = is);
            versions[0] = draft.owners_version(Part::Data).or(versions[0].take());
        }
        if result.is_ok() && !come[0] {
            return self.put_beside(key, data, second, &folder);
        }
        if let (Ok(()), Some(draft)) = (result, &mut second) {
            // A second part alone is of no use, and must not come to another file.
            let has_file = data.is_some()
                || match file {
                    Some(file) => self
                        .node(file)
                        .is_ok_and(|node| check(&folder, node).is_ok()),
                    None => is_there(&folder, &host).unwrap_or(false),
                };
            come[1] = has_file;
            if has_file {
                let version = Version {
                    host: &host,
                    part: Part::Resources,
                    partner: versions[0].as_deref(),
                };
                result = self
                    .fresh_name(draft, &names[1])
                    .and_then(|fresh| {
                        let place = (&folder, &*names[1]);
                        steps.put(draft, &fresh, place, version, self.writing()?)
                    })
                    .map(|is| come[1] = is);
                versions[1] = draft.owners_version(Part::Resources).or(versions[1].take());
            }
        }
        let kept = data.as_ref().or(second.as_ref()).map(|draft| &draft.folder);
        let folders: Vec<&Dir> = kept.into_iter().chain([&folder]).collect();
        if let Err(error) = self.end(steps, result, &folders) {
            return self.give_up(key, [data, second], error);
        }
        self.live(key)?.versions = versions;
        if let Some(draft) = data {
            self.placed(&draft)?;
            if let Some(node) = file.and_then(|file| self.nodes.get_mut(&file)) {
                node.found = draft.found;
            }
            self.keep_open(key, 0, draft);
        }
        match second {
            Some(draft) if come[1] => {
                self.placed(&draft)?;
                self.keep_open(key, 1, draft);
                Ok(())
            }
            Some(draft) => self.lose(key, draft, &host),
            None => Ok(()),
        }
    }

    /// Drafts did not get to their places. While the file is open, the guest goes on
    /// with them and can try again. New ones would begin with the old content.
    fn give_up(&mut self, key: u64, drafts: [Option<Draft>; 2], error: Error) -> Result<()> {
        let is_moved = self.check_home([&drafts[0], &drafts[1]]).is_err();
        let live = self.live(key)?;
        live.drafts = drafts;
        for draft in live.drafts.iter_mut().flatten() {
            // It gave its room to the owner's version, see `Passing::come_back`.
            let is_short = |sealed: Stamp| {
                let now = draft.file().ok().and_then(|file| file.metadata().ok());
                now.is_none_or(|now| now.len() < sealed.length)
            };
            draft.is_doubtful |= draft.sealed.is_some_and(is_short);
            // The owner has saved in its place, or its folder is another one now.
            let now = draft.file().ok().and_then(|file| file.metadata().ok());
            let is_it = |there: &Metadata| {
                Found::of(there).is_some_and(|there| there.is_same(&draft.found))
            };
            let is_there = look(draft.place()).is_ok_and(|there| there.as_ref().is_some_and(is_it));
            draft.is_away = !is_there && now.is_some_and(|now| now.nlink() > 0);
        }
        if is_moved && !std::mem::replace(&mut live.is_told, true) {
            let file = live.host.clone();
            (self.writing()?.notice)(Notice::KeptMoved { file });
        }
        Err(error)
    }

    /// Whether the folders in which old versions will be are still among the kept ones
    fn check_home(&self, drafts: [&Option<Draft>; 2]) -> Result<()> {
        let kept = &self.writing.as_ref().ok_or(Error::ReadOnly)?.kept;
        let mut drafts = drafts.into_iter().flatten();
        let is_home =
            |draft: &Draft| draft.base.is_none() || kept.is_home(&self.root, &draft.folder);
        drafts.all(is_home).then_some(()).ok_or(Error::Broken)
    }

    /// Whoever still has the file open now has the draft, which is the file.
    fn keep_open(&mut self, key: u64, unit: usize, draft: Draft) {
        if let Ok(live) = self.live(key) {
            live.saved[unit] = Some(draft.found);
            for (part, open) in draft.parts.into_iter().enumerate() {
                if open.is_some() {
                    live.parts[part] = open;
                }
            }
        }
    }

    /// A draft has come to its place, and the old version to the draft's.
    fn placed(&mut self, draft: &Draft) -> Result<()> {
        let writing = self.writing()?;
        writing.add_sealed(draft)?;
        writing.kept.shrink(draft.charged);
        writing.kept.end_promise(draft.promised, true);
        if let Some(base) = &draft.base {
            let name = draft.old.as_ref().unwrap_or(&draft.name);
            writing.settle((&draft.folder, name), base, draft.promised, true);
        }
        self.clear();
        Ok(())
    }

    /// The owner has changed the resources, and the data are in their place. Nobody
    /// would see others beside them, so the guest's are only kept. If the guest saves
    /// again, the new ones take the place of those.
    fn lose(&mut self, key: u64, draft: Draft, host: &OsStr) -> Result<()> {
        let writing = self.writing()?;
        writing.kept.end_promise(draft.promised, false);
        let now = writing.add_sealed(&draft)?;
        let state = writing.state(&now)?;
        let place = (draft.folder.try_clone().map_err(error)?, draft.name.clone());
        let new = (place.0, place.1, state, draft.charged);
        self.keep_open(key, Part::Resources as usize, draft);
        let old = self.live(key)?.lost.replace(new);
        let writing = self.writing()?;
        match old {
            Some((folder, name, state, charged)) => {
                writing.settle((&folder, &name), &state, charged, true);
                self.clear();
            }
            None => (writing.notice)(Notice::OnlyKept { file: host.into() }),
        }
        Ok(())
    }

    /// The owner has changed, moved or deleted the file since the guest began. The
    /// owner's version stays, and the guest's gets a name of its own, with both parts.
    fn put_beside(
        &mut self,
        key: u64,
        data: Option<Draft>,
        mut second: Option<Draft>,
        folder: &Dir,
    ) -> Result<()> {
        let mut data = data.ok_or(Error::Broken)?;
        let host = self.live(key)?.host.clone();
        let writes_second = second.is_some();
        let guests = match self.place_beside(&data, &mut second, folder, &host) {
            Ok(guests) => guests,
            Err(error) => {
                let second = second.filter(|_| writes_second);
                return self.give_up(key, [Some(data), second], error);
            }
        };
        for draft in [Some(&mut data), second.as_mut()].into_iter().flatten() {
            let promised = std::mem::take(&mut draft.promised);
            draft.base = None;
            self.writing()?.kept.end_promise(promised, false);
            self.placed(draft)?;
        }
        let live = self.live(key)?;
        live.saved = [None, None];
        let parent = live.parent;
        // From now on this is the file that the guest has open.
        (live.file, live.host) = (None, guests.clone());
        if self.update(parent, folder).is_ok() {
            let mut nodes = self.nodes.iter();
            let new = nodes.find(|(_, node)| (node.parent, &node.host) == (parent, &guests));
            let new = new.map(|(id, _)| *id);
            self.live(key)?.file = new;
        }
        self.keep_open(key, 0, data);
        if let Some(second) = second {
            self.keep_open(key, 1, second);
        }
        (self.writing()?.notice)(Notice::Beside { file: host, guests });
        Ok(())
    }

    /// `second` is what the guest has written. If it has not, it is a copy after this:
    /// a file never comes without its resources.
    fn place_beside(
        &mut self,
        draft: &Draft,
        second: &mut Option<Draft>,
        folder: &Dir,
        host: &OsStr,
    ) -> Result<OsString> {
        let there = look(draft.place())?.ok_or(Error::Broken)?;
        if !Found::of(&there).is_some_and(|there| there.is_same(&draft.found)) {
            return Err(Error::Broken);
        }
        let is_copy = !BOTH_IN_ONE && second.is_none() && self.is_second_there(folder, host)?;
        for number in 1..1000 {
            let name = self.writing()?.kept.guests_name(host, number);
            if is_there(folder, &name)? || is_there(folder, &beside(&name))? {
                continue;
            }
            let mut steps = Steps::default();
            if is_copy {
                *second = Some(self.copy_second(draft, folder, host)?);
            }
            let mut result = match second {
                Some(second) => steps.bring(false, second.place(), (folder, &beside(&name))),
                None => Ok(()),
            };
            if result.is_ok() {
                result = steps.bring(false, draft.place(), (folder, &name));
            }
            let result = self.end(steps, result, &[&draft.folder, folder]);
            if result.is_err()
                && is_copy
                && let Some(second) = second.take()
            {
                self.drop_draft(second);
            }
            match result {
                // Somebody took the name a moment ago.
                Err(Error::Exists) => {}
                result => return result.map(|()| name),
            }
        }
        Err(Error::Exists)
    }

    /// The same second part once more
    fn copy_second(&mut self, draft: &Draft, folder: &Dir, host: &OsStr) -> Result<Draft> {
        let old = open_file(folder, &beside(host))?;
        let length = old.metadata().map_err(error)?.len();
        let source = Source {
            old: Some(&old),
            start: 0,
            length,
            head: None,
            rights: (&old, true),
        };
        let kept = draft.folder.try_clone().map_err(error)?;
        let name = beside(&free_name(&kept, &draft.name)?);
        let mut copy = self.make_draft(kept, name, Part::Data, None, source)?;
        match copy.seal() {
            Ok(()) => Ok(copy),
            Err(error) => {
                self.drop_draft(copy);
                Err(error)
            }
        }
    }
}

/// Makes the file of a draft. `is_made` says whether it is there after a failure.
#[cfg(not(target_os = "macos"))]
fn make(place: Place, source: &Source, is_made: &mut bool) -> Result<File> {
    let file = calls::create_file(place, 0o600).map_err(error)?;
    *is_made = true;
    let head = source.head.as_ref().map_or(&[][..], |head| &head.bytes);
    if !head.is_empty() {
        calls::write_at(&file, 0, head).map_err(error)?;
    }
    if let Some(old) = source.old.filter(|_| source.length > 0) {
        let at = head.len() as u64;
        calls::copy(old, source.start, &file, at, source.length).map_err(error)?;
    }
    copy_rights(source.rights.0, &file, source.rights.1)?;
    Ok(file)
}

/// macOS copies a file with everything that belongs to it, without copying its bytes.
/// Written after the documentation; nobody has compiled or run it yet.
#[cfg(target_os = "macos")]
mod macos {
    use super::*;
    use rustix::{
        fs::{Mode, OFlags, fgetxattr, openat},
        io::Errno,
    };

    fn open(place: Place, name: &OsStr, more: OFlags) -> Result<File> {
        let flags = OFlags::RDWR | OFlags::NOFOLLOW | OFlags::CLOEXEC | more;
        let file = openat(place.0, name, flags, Mode::RUSR | Mode::WUSR);
        Ok(file.map_err(|one| error(one.into()))?.into())
    }

    /// The bytes of the resources that a copy will have
    pub fn length_of_second(source: &Source) -> Result<u64> {
        let old = source.old.ok_or(Error::Broken)?;
        // Without room, the answer is the length.
        let nothing = &mut [0_u8; 0][..];
        match fgetxattr(old, "com.apple.ResourceFork", nothing) {
            Ok(length) => Ok(length as u64),
            Err(Errno::NOATTR) => Ok(0),
            Err(one) => Err(error(one.into())),
        }
    }

    /// Gives a copy the resources, too. It can be on another disk, where nothing can be
    /// cloned. Without them it is not whole, so this fails then.
    pub fn copy_second(old: &File, new: &File) -> std::io::Result<()> {
        for name in ["com.apple.FinderInfo", "com.apple.ResourceFork"] {
            let length = match fgetxattr(old, name, &mut [0_u8; 0][..]) {
                Ok(length) => length,
                Err(Errno::NOATTR) => continue,
                Err(one) => return Err(one.into()),
            };
            let mut value = vec![0; length];
            let length = fgetxattr(old, name, &mut value[..])?;
            calls::set_attribute(new, OsStr::new(name), &value[..length])?;
        }
        Ok(())
    }

    /// Makes the file of a draft, and opens both parts. `is_made` says whether it is
    /// there after a failure. `second` is what was counted for the resources.
    pub fn make(
        place: Place,
        source: &Source,
        second: u64,
        is_made: &mut bool,
    ) -> Result<[Option<Open>; 2]> {
        let old = source.old.ok_or(Error::Broken)?;
        calls::clone_file(old, place).map_err(error)?;
        *is_made = true;
        let data = open(place, place.1, OFlags::empty())?;
        let metadata = data.metadata().map_err(error)?;
        // As elsewhere, never those to run it: the guest decides what is in it.
        if metadata.mode() & 0o7111 != 0 {
            calls::set_mode(&data, metadata.mode() & 0o666).map_err(error)?;
        }
        if metadata.len() > source.length {
            calls::set_length(&data, source.length).map_err(error)?;
        }
        let mut name = place.1.to_os_string();
        name.push("/..namedfork/rsrc");
        // Most files have none yet.
        let resources = open(place, &name, OFlags::CREATE)?;
        let is_as_counted = |file: &File, length| -> Result<bool> {
            Ok(file.metadata().map_err(error)?.len() == length)
        };
        // Somebody writes into the old one just now. The guest can try again.
        if !is_as_counted(&data, source.length)? || !is_as_counted(&resources, second)? {
            return Err(Error::Broken);
        }
        let part = |file, length| {
            Some(Open {
                file,
                start: 0,
                length: Some(length),
            })
        };
        Ok([part(data, source.length), part(resources, second)])
    }
}

/// What a folder counts that has nothing in it for the guest. Hidden files go with it,
/// but whole folders of the owner stay where they are.
fn cost_of_hidden(folder: &Dir) -> Result<u64> {
    let mut sum = cost(0);
    for (count, entry) in folder.entries().map_err(error)?.enumerate() {
        let name = entry.map_err(error)?.file_name();
        let there = look((folder, &name))?;
        if count == MAX_NAMES || there.as_ref().is_some_and(Metadata::is_dir) {
            return Err(Error::Denied);
        }
        sum = sum.saturating_add(there.map_or(0, |there| cost(there.len())));
    }
    Ok(sum)
}

/// Whether a folder has at most so many levels of folders in it
fn check_depth(folder: &Dir, most: usize, count: &mut usize) -> Result<()> {
    for entry in folder.entries().map_err(error)? {
        let name = entry.map_err(error)?.file_name();
        *count += 1;
        if *count > MAX_NAMES {
            return Err(Error::Denied);
        }
        if look((folder, &name))?.is_some_and(|there| there.is_dir()) {
            let most = most.checked_sub(1).ok_or(Error::Denied)?;
            check_depth(
                &folder.open_dir_nofollow(&name).map_err(error)?,
                most,
                count,
            )?;
        }
    }
    Ok(())
}

/// Opens a part of a file for the guest.
pub fn open(
    disk: &Arc<Mutex<Disk>>,
    id: Id,
    part: Part,
    writes: bool,
) -> Result<Box<dyn OpenPart>> {
    let live = lock_for_guest(disk).enter(id, part, writes)?;
    Ok(Box::new(Handle {
        disk: disk.clone(),
        live,
        part,
        writes,
    }))
}

struct Handle {
    disk: Arc<Mutex<Disk>>,
    live: u64,
    part: Part,
    writes: bool,
}

impl OpenPart for Handle {
    fn len(&mut self) -> Result<u64> {
        lock_for_guest(&self.disk).live(self.live)?.len(self.part)
    }

    fn read_at(&mut self, offset: u64, room: &mut [u8]) -> Result<usize> {
        let mut disk = lock_for_guest(&self.disk);
        match disk.live(self.live)?.open(self.part) {
            Some(open) => open.read_at(offset, room),
            None => Ok(0),
        }
    }

    fn write_at(&mut self, offset: u64, data: &[u8]) -> Result<()> {
        if !self.writes {
            return Err(Error::ReadOnly);
        }
        lock_for_guest(&self.disk).write_at(self.live, self.part, offset, data)
    }

    fn set_len(&mut self, length: u64) -> Result<()> {
        if !self.writes {
            return Err(Error::ReadOnly);
        }
        lock_for_guest(&self.disk).set_len(self.live, self.part, length)
    }

    fn flush(&mut self) -> Result<()> {
        if self.writes {
            lock_for_guest(&self.disk).flush(self.live, self.part)
        } else {
            Ok(())
        }
    }

    fn finish(self: Box<Self>) -> Result<()> {
        if self.writes {
            lock_for_guest(&self.disk).finish(self.live, self.part)
        } else {
            Ok(())
        }
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        lock_for_guest(&self.disk).leave(self.live, self.part, self.writes);
    }
}

#[cfg(test)]
mod tests;
