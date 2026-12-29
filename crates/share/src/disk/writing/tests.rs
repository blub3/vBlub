//! Tests of writing. An "owner" works in the folder with the usual calls
//! of the system, a "guest" with those of [`Folder`]. All contents check themselves,
//! so that half of one is always seen.

mod outside;

use super::*;
use crate::{
    disk::{
        DiskFolder,
        calls::trouble::{self, Trouble},
        kept::LIMITS,
    },
    folder::Folder,
    session::Session,
};
use std::{
    collections::BTreeSet,
    env, fs,
    io::Write,
    os::unix::fs::{PermissionsExt, symlink},
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
    thread,
    time::Instant,
};

#[cfg(target_os = "macos")]
mod macos;

const KEPT: &str = ".vblub-kept";

/// A number, the length, and bytes that follow from the number
fn content(number: u32, length: usize) -> Vec<u8> {
    let mut all = [number, length as u32].map(u32::to_be_bytes).concat();
    let mut state = number.wrapping_mul(0x9e37_79b9) | 1;
    while all.len() < length {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        all.push(state as u8);
    }
    all
}

/// The number, if this is all of a content
fn number_of(bytes: &[u8]) -> Option<u32> {
    let number = u32::from_be_bytes(*bytes.first_chunk()?);
    (content(number, bytes.len()) == bytes).then_some(number)
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum What {
    Whole(u32),
    /// Nothing, such as a new file or a second part with a type only
    Empty,
    Damaged,
}

fn what_is_in(path: &Path) -> What {
    let is_second = path
        .file_name()
        .unwrap()
        .as_encoded_bytes()
        .starts_with(b"._");
    let bytes = fs::read(path).unwrap();
    let bytes = if is_second {
        let double = double::read(&mut File::open(path).unwrap());
        let Some(double) = double else {
            return What::Damaged;
        };
        let (start, length) = double.resources.unwrap_or_default();
        bytes[start as usize..(start + length) as usize].to_vec()
    } else {
        bytes
    };
    match number_of(&bytes) {
        _ if bytes.is_empty() => What::Empty,
        Some(number) => What::Whole(number),
        None => What::Damaged,
    }
}

/// All files below a folder and what is in them, but not what links lead to
fn files(folder: &Path) -> BTreeMap<PathBuf, What> {
    let mut all = BTreeMap::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        for entry in fs::read_dir(next).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                folders.push(entry.path());
            } else if kind.is_file() {
                let what = what_is_in(&entry.path());
                all.insert(entry.path().strip_prefix(folder).unwrap().into(), what);
            }
        }
    }
    all
}

fn is_kept(path: &Path) -> bool {
    path.starts_with(KEPT)
}

static NEXT: AtomicUsize = AtomicUsize::new(0);

struct Play {
    path: PathBuf,
    folder: DiskFolder,
    notices: Arc<Mutex<Vec<Notice>>>,
}

impl Drop for Play {
    fn drop(&mut self) {
        trouble::set(Trouble::Nothing);
        let _ = fs::remove_dir_all(&self.path);
    }
}

impl Play {
    fn new(make: impl FnOnce(&Path)) -> Self {
        Self::with(LIMITS, make)
    }

    /// `outside` is beside the shared folder.
    fn with(limits: Limits, make: impl FnOnce(&Path)) -> Self {
        trouble::be_quick();
        trouble::set(Trouble::Nothing);
        trouble::wait_for(Duration::ZERO);
        let number = NEXT.fetch_add(1, Ordering::Relaxed);
        let name = format!("vblub-writing-{}-{number}", process::id());
        let path = env::temp_dir().join(name);
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(path.join("outside")).unwrap();
        fs::write(path.join("outside/file"), content(1, 100)).unwrap();
        let shared = path.join("Shared");
        fs::create_dir(&shared).unwrap();
        make(&shared);
        let (folder, notices) = open(&shared, limits, None);
        Self {
            path,
            folder,
            notices,
        }
    }

    fn shared(&self) -> PathBuf {
        self.path.join("Shared")
    }

    /// As after a new start of the machine
    fn restart(&mut self) {
        trouble::set(Trouble::Nothing);
        (self.folder, self.notices) = open(&self.shared(), LIMITS, None);
    }

    fn id(&mut self, way: &str) -> Id {
        self.find(way).unwrap()
    }

    fn find(&mut self, way: &str) -> Result<Id> {
        let mut id = ROOT;
        for name in way.split('/').filter(|name| !name.is_empty()) {
            id = self.folder.look_up(id, name.as_bytes())?;
        }
        Ok(id)
    }

    /// Writes a part in two pieces, as the first and only one who has it open.
    fn write(&mut self, id: Id, part: Part, data: &[u8]) -> Result<()> {
        let mut open = self.folder.open_to_write(id, part)?;
        open.set_len(0)?;
        let half = data.len() / 2;
        open.write_at(0, &data[..half])?;
        open.write_at(half as u64, &data[half..])?;
        open.finish()
    }

    fn read(&mut self, id: Id, part: Part) -> Result<Vec<u8>> {
        let mut open = self.folder.open(id, part)?;
        read_all(&mut *open)
    }

    /// What is in place, and what is kept
    fn both(&self) -> [BTreeMap<PathBuf, What>; 2] {
        let (kept, place) = files(&self.shared())
            .into_iter()
            .partition(|(path, _)| is_kept(path));
        [place, kept]
    }

    fn kept_numbers(&self) -> Vec<u32> {
        let [_, kept] = self.both();
        let number = |what| match what {
            What::Whole(number) => Some(number),
            _ => None,
        };
        let mut numbers: Vec<_> = kept.into_values().filter_map(number).collect();
        numbers.sort();
        numbers
    }

    fn type_of(&mut self, id: Id) -> [u8; 8] {
        *finder_of(&self.folder.info(id).unwrap().kind)
            .first_chunk()
            .unwrap()
    }
}

fn finder_of(kind: &Kind) -> Finder {
    match kind {
        Kind::File { finder, .. } | Kind::Folder { finder, .. } => *finder,
    }
}

fn read_all(open: &mut dyn OpenPart) -> Result<Vec<u8>> {
    let mut all = vec![0; open.len()? as usize + 10];
    let length = open.read_at(0, &mut all)?;
    all.truncate(length);
    Ok(all)
}

/// `spare` is the folder for versions that have no way back.
fn open(
    shared: &Path,
    limits: Limits,
    spare: Option<&Path>,
) -> (DiskFolder, Arc<Mutex<Vec<Notice>>>) {
    let folder = DiskFolder::open(shared, &[]).unwrap();
    let notices = Arc::new(Mutex::new(Vec::new()));
    let list = notices.clone();
    let notice = Box::new(move |notice| list.lock().unwrap().push(notice));
    let allowed = folder.disk().allow_writing("One", limits, spare, notice);
    allowed.unwrap();
    (folder, notices)
}

fn finder(kind: &[u8; 8], place: u8) -> Finder {
    let mut finder = [0; 32];
    finder[..8].copy_from_slice(kind);
    finder[10..14].fill(place);
    finder
}

fn with_finder(finder: Finder) -> Change {
    Change {
        finder: Some(finder),
        ..Change::default()
    }
}

/// A file `._name` as another Mac writes it
fn second(number: u32, length: usize) -> Vec<u8> {
    let resources = content(number, length);
    let finder = finder(b"APPLvBlu", 1);
    double::tests::write(&[(9, &finder), (2, &resources)])
}

fn set_mode(path: &Path, mode: u32) {
    fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
}

struct Random(u32);

impl Random {
    fn below(&mut self, below: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        (self.0 >> 8) as usize % below
    }

    fn one_of<T: Clone>(&mut self, all: &[T]) -> Option<T> {
        (!all.is_empty()).then(|| all[self.below(all.len())].clone())
    }
}

/// A fork that the guest has open for some steps
struct Fork {
    file: Id,
    part: Part,
    open: Box<dyn OpenPart>,
    data: Vec<u8>,
    at: usize,
}

const FOLDERS: [&str; 3] = ["Letters", "Old", "Letters/Inner"];
const NAMES: [&str; 6] = [
    "Text.txt",
    "Note",
    "TEXT.TXT",
    "Program",
    "Rechnung.pdf",
    "A long name that no old Mac can show.txt",
];

/// Random steps of a guest and of an owner, and what must not get lost
struct Story {
    random: Random,
    /// Contents that the owner wrote and has not removed
    owners: BTreeSet<u32>,
    next: u32,
    forks: Vec<Fork>,
    good: usize,
}

impl Story {
    fn new(seed: u32) -> Self {
        Self {
            random: Random(seed.wrapping_mul(0x9e37_79b9) | 1),
            owners: BTreeSet::new(),
            next: 100 + seed % 1000 * 100_000,
            forks: Vec::new(),
            good: 0,
        }
    }

    fn new_content(&mut self) -> (u32, Vec<u8>) {
        self.next += 1;
        let length = 8 + self.random.below(3000);
        (self.next, content(self.next, length))
    }

    /// All that the guest can see
    fn seen(play: &mut Play) -> (Vec<Id>, Vec<Id>) {
        let (mut files, mut folders, mut next) = (vec![], vec![ROOT], 0);
        while let Some(folder) = folders.get(next).copied() {
            next += 1;
            for entry in play.folder.list(folder).unwrap_or_default() {
                match entry.is_folder {
                    true => folders.push(entry.id),
                    false => files.push(entry.id),
                }
            }
        }
        (files, folders)
    }

    /// One step of the guest. Errors are fine, but nothing may get lost.
    fn guest(&mut self, play: &mut Play) {
        let (files, folders) = Self::seen(play);
        let folder = self.random.one_of(&folders).unwrap();
        let is_open = |id| self.forks.iter().any(|fork| fork.file == id);
        let closed: Vec<_> = files.iter().copied().filter(|id| !is_open(*id)).collect();
        let file = self.random.one_of(&files);
        let free = self.random.one_of(&closed);
        let name = self.random.one_of(&NAMES).unwrap();
        let name = match names::for_host(name.as_bytes()) {
            Some(_) => name.as_bytes().to_vec(),
            // The short one, as the guest knows it
            None => {
                let all = names::for_guest([OsString::from(name)]);
                all.into_values().next().unwrap().0
            }
        };
        let result = match self.random.below(16) {
            0 => {
                let is_folder = self.random.below(4) == 0;
                play.folder.create(folder, &name, is_folder).map(|_| ())
            }
            1..=4 => {
                // Both parts at once, and closed at different moments
                let part = [Part::Data, Part::Resources][self.random.below(2)];
                let Some(file) = file else { return };
                if self.forks.len() > 4
                    || self
                        .forks
                        .iter()
                        .any(|fork| (fork.file, fork.part) == (file, part))
                {
                    return;
                }
                let (_, data) = self.new_content();
                play.folder.open_to_write(file, part).map(|open| {
                    let at = 0;
                    // After a conflict, one open file has had two numbers. Two that write
                    // the same part at once would make a mix of both, and that is right.
                    let disk = play.folder.disk();
                    let mut live = disk.writing.as_ref().unwrap().live.values();
                    let is_twice = live.any(|live| live.writers[part as usize] > 1);
                    drop(disk);
                    if is_twice {
                        return;
                    }
                    self.forks.push(Fork {
                        file,
                        part,
                        open,
                        data,
                        at,
                    });
                })
            }
            5..=9 => {
                if self.forks.is_empty() {
                    return;
                }
                let at = self.random.below(self.forks.len());
                self.go_on(at)
            }
            10 => free.map_or(Ok(()), |id| play.folder.delete(id)),
            11 => {
                let empty = self.random.one_of(&folders).filter(|id| *id != ROOT);
                empty.map_or(Ok(()), |id| play.folder.delete(id))
            }
            12 => free.map_or(Ok(()), |id| play.folder.replace(id).map(|_| ())),
            13 => {
                let id = match self.random.below(4) {
                    0 => self.random.one_of(&folders).filter(|id| *id != ROOT),
                    _ => file,
                };
                let name = (self.random.below(2) == 0).then_some(&name[..]);
                id.map_or(Ok(()), |id| play.folder.put(id, folder, name))
            }
            14 => {
                let kind = [b"TEXTttxt", b"APPLvBlu", b"\0\0\0\0\0\0\0\0"][self.random.below(3)];
                let time = SystemTime::now() - Duration::from_secs(self.random.below(99) as u64);
                let change = Change {
                    finder: Some(finder(kind, self.random.below(3) as u8)),
                    created: Some(time),
                    modified: (self.random.below(2) == 0).then_some(time),
                };
                file.map_or(Ok(()), |id| play.folder.change(id, &change))
            }
            _ => {
                let other = self.random.one_of(&closed);
                match free.zip(other).filter(|(one, other)| one != other) {
                    Some((one, other)) => play.folder.exchange(one, other),
                    None => return,
                }
            }
        };
        self.good += usize::from(result.is_ok());
    }

    /// Writes the next piece into an open fork, closes it, or leaves it.
    fn go_on(&mut self, at: usize) -> Result<()> {
        let fork = &mut self.forks[at];
        if fork.at == fork.data.len() {
            if self.random.below(3) > 0 {
                return self.forks.swap_remove(at).open.finish();
            }
            // Saved, and the program goes on with the open file.
            let result = fork.open.flush();
            let (_, data) = self.new_content();
            let fork = &mut self.forks[at];
            (fork.data, fork.at) = (data, 0);
            return result;
        }
        if self.random.below(12) == 0 {
            // The connection ends.
            self.forks.swap_remove(at);
            return Ok(());
        }
        if fork.at == 0 {
            // All at once, as Mac OS 9 does it, or from nothing
            let length = [0, fork.data.len()][self.random.below(2)];
            fork.open.set_len(length as u64)?;
        }
        let end = fork.data.len().min(fork.at + 1 + self.random.below(2000));
        fork.open
            .write_at(fork.at as u64, &fork.data[fork.at..end])?;
        fork.at = end;
        Ok(())
    }

    /// The owner takes something away or writes over it.
    fn forget(&mut self, path: &Path) {
        if path.is_file()
            && let What::Whole(number) = what_is_in(path)
        {
            self.owners.remove(&number);
        }
    }

    fn owner(&mut self, play: &Play) {
        let shared = play.shared();
        let folder = match self.random.below(4) {
            0 => shared.clone(),
            at => shared.join(FOLDERS[at - 1]),
        };
        let path = folder.join(self.random.one_of(&NAMES).unwrap());
        let is_file = fs::symlink_metadata(&path).is_ok_and(|there| there.is_file());
        let is_free = fs::symlink_metadata(&path).is_err();
        let (number, data) = self.new_content();
        let name = path.file_name().unwrap();
        match self.random.below(11) {
            0 | 1 => drop(fs::create_dir_all(&folder)),
            2..=4 if is_free && folder.is_dir() => {
                fs::write(&path, data).unwrap();
                self.owners.insert(number);
            }
            // Into the same file
            2 | 3 if is_file => {
                self.forget(&path);
                fs::write(&path, data).unwrap();
                self.owners.insert(number);
            }
            // The same length, and with the old time: only the second time shows it.
            4 if is_file => {
                let old = fs::metadata(&path).unwrap();
                if old.len() >= 8 {
                    self.forget(&path);
                    fs::write(&path, content(number, old.len() as usize)).unwrap();
                    let file = File::options().write(true).open(&path).unwrap();
                    file.set_modified(old.modified().unwrap()).unwrap();
                    self.owners.insert(number);
                }
            }
            // As programs save: a new file takes the place
            5 if is_file => {
                self.forget(&path);
                let new = play.path.join("new");
                fs::write(&new, data).unwrap();
                fs::rename(new, &path).unwrap();
                self.owners.insert(number);
            }
            6 if is_file => {
                self.forget(&path);
                fs::remove_file(&path).unwrap();
            }
            7 if is_file => {
                let other = folder.join(self.random.one_of(&NAMES).unwrap());
                if fs::symlink_metadata(&other).is_err() {
                    fs::rename(&path, other).unwrap();
                }
            }
            8 if is_file => {
                let second = path.with_file_name(beside(name));
                if second.is_file() {
                    self.forget(&second);
                }
                fs::write(second, super::tests::second(number, data.len())).unwrap();
                self.owners.insert(number);
            }
            9 if folder.is_dir() && folder != shared => {
                let other = shared.join(self.random.one_of(&FOLDERS).unwrap());
                if fs::symlink_metadata(&other).is_err() && !other.starts_with(&folder) {
                    let _ = fs::rename(&folder, other);
                }
            }
            10 if is_free && folder.is_dir() => {
                fs::write(folder.join(".hidden"), data).unwrap();
                // Each one replaces the one before.
                self.owners.insert(number);
                let name = folder.join(format!(".hidden {number}"));
                fs::rename(folder.join(".hidden"), name).unwrap();
            }
            _ => {}
        }
    }

    /// The rule above all others
    fn check(&self, play: &Play, when: &str) {
        let all = files(&play.shared());
        let whole: BTreeSet<u32> = all
            .values()
            .filter_map(|what| match what {
                What::Whole(number) => Some(*number),
                _ => None,
            })
            .collect();
        let lost: Vec<_> = self.owners.difference(&whole).collect();
        assert!(lost.is_empty(), "lost {when}: {lost:?} in {all:#?}");
        // What is in place is never half of a file.
        for (path, what) in all.iter().filter(|(path, _)| !is_kept(path)) {
            assert_ne!(*what, What::Damaged, "{when}: {path:?}");
        }
        assert_eq!(files(&play.path.join("outside")).len(), 1);
    }
}

/// The guest and the owner take turns at random.
#[test]
fn nothing_gets_lost_in_random_steps() {
    let (mut good, mut steps, mut notices, mut kept) = (0, 0, 0, 0);
    for seed in 0..60 {
        let mut play = Play::new(|_| ());
        trouble::wait_for(Duration::from_millis(seed as u64 % 3 * 4));
        let mut story = Story::new(seed);
        for step in 0..200 {
            match story.random.below(5) {
                0 | 1 => story.owner(&play),
                _ => {
                    story.guest(&mut play);
                    steps += 1;
                }
            }
            story.check(&play, &format!("in seed {seed} at step {step}"));
        }
        story.forks.clear();
        story.check(&play, &format!("after seed {seed}"));
        good += story.good;
        notices += play.notices.lock().unwrap().len();

        // What was counted is what is there, with the folders on the way.
        let mut disk = play.folder.disk();
        let disk = &mut *disk;
        let writing = disk.writing.as_mut().unwrap();
        let (counted, promised) = writing.kept.used();
        assert_eq!(promised, 0, "seed {seed}");
        writing.kept.look_at_once(&disk.root).unwrap();
        let (used, _) = writing.kept.used();
        assert_eq!(counted, used, "seed {seed}");
        kept += used;
    }
    println!("{good} of {steps} steps worked, {notices} conflicts, {kept} bytes kept");
    // Otherwise it would try nothing.
    assert!(good > steps / 2 && notices > 20 && kept > 100_000);
}

fn count_folders(folder: &Path) -> usize {
    let entries = fs::read_dir(folder)
        .unwrap()
        .map(std::result::Result::unwrap);
    let folders = entries.filter(|entry| entry.file_type().unwrap().is_dir());
    folders.map(|entry| 1 + count_folders(&entry.path())).sum()
}

/// Runs the same story again and again, and lets a call fail, each time a later one.
fn tell(seed: u32, trouble: impl Fn(usize) -> Trouble, ends: bool) -> usize {
    let mut at = 0;
    loop {
        let mut play = Play::new(|_| ());
        let mut story = Story::new(seed);
        // Something has to be there.
        for _ in 0..25 {
            story.owner(&play);
        }
        trouble::set(trouble(at));
        for _ in 0..30 {
            if ends && trouble::came() {
                break;
            }
            if story.random.below(5) == 0 {
                story.owner(&play);
            } else {
                story.guest(&mut play);
            }
            story.check(&play, &format!("in seed {seed} with {:?}", trouble(at)));
        }
        let came = trouble::came();
        story.forks.clear();
        story.check(&play, &format!("after seed {seed} with {:?}", trouble(at)));
        if ends {
            // The machine starts again, and goes on.
            play.restart();
            for _ in 0..8 {
                story.guest(&mut play);
                story.check(&play, &format!("again, seed {seed}, {:?}", trouble(at)));
            }
        }
        if !came {
            return at;
        }
        at += 1;
    }
}

/// Random steps end after each single call.
#[test]
fn nothing_gets_lost_when_it_stops_anywhere() {
    let calls: usize = (100..112)
        .map(|seed| tell(seed, Trouble::StopAfter, true))
        .sum();
    println!("stopped after {calls} different calls");
    assert!(calls > 500);
}

/// The disk is full at each single call.
#[test]
fn nothing_gets_lost_when_the_disk_is_full() {
    let calls: usize = (200..212)
        .map(|seed| tell(seed, Trouble::FullAfter, false))
        .sum();
    println!("full at {calls} different calls");
    assert!(calls > 500);
}

/// One command of a guest on a folder that is always the same
struct Command {
    name: &'static str,
    run: fn(&mut Play) -> Result<()>,
}

const OLD: u32 = 10;
const OLD_SECOND: u32 = 11;
const OTHER: u32 = 12;
const NEW: u32 = 20;
const NEW_SECOND: u32 = 21;

fn sample(shared: &Path) {
    fs::create_dir_all(shared.join("Letters/Empty")).unwrap();
    fs::write(shared.join("Letters/Text.txt"), content(OLD, 1000)).unwrap();
    fs::write(shared.join("Letters/._Text.txt"), second(OLD_SECOND, 900)).unwrap();
    fs::write(shared.join("Letters/Other"), content(OTHER, 800)).unwrap();
}

#[rustfmt::skip]
const COMMANDS: &[Command] = &[
    Command { name: "write", run: |play| {
        let id = play.id("Letters/Text.txt");
        play.write(id, Part::Data, &content(NEW, 1500))
    }},
    Command { name: "write into the old one", run: |play| {
        // The first bytes stay.
        let id = play.id("Letters/Text.txt");
        let mut open = play.folder.open_to_write(id, Part::Data)?;
        open.write_at(990, &content(OLD, 1000)[990..])?;
        open.finish()
    }},
    Command { name: "save twice", run: |play| {
        let id = play.id("Letters/Text.txt");
        let mut open = play.folder.open_to_write(id, Part::Data)?;
        for number in [NEW + 5, NEW] {
            open.set_len(0)?;
            open.write_at(0, &content(number, 1500))?;
            open.flush()?;
        }
        open.finish()
    }},
    Command { name: "save both parts", run: |play| {
        let id = play.id("Letters/Text.txt");
        let mut data = play.folder.open_to_write(id, Part::Data)?;
        data.set_len(0)?;
        data.write_at(0, &content(NEW, 1500))?;
        play.write(id, Part::Resources, &content(NEW_SECOND, 1500))?;
        data.flush()
    }},
    Command { name: "write resources", run: |play| {
        let id = play.id("Letters/Text.txt");
        play.write(id, Part::Resources, &content(NEW_SECOND, 1500))
    }},
    Command { name: "write first resources", run: |play| {
        let id = play.id("Letters/Other");
        play.write(id, Part::Resources, &content(NEW_SECOND, 1500))
    }},
    Command { name: "create", run: |play| {
        let folder = play.id("Letters");
        play.folder.create(folder, b"New", false).map(|_| ())
    }},
    Command { name: "create a folder", run: |play| {
        let folder = play.id("Letters");
        play.folder.create(folder, b"New", true).map(|_| ())
    }},
    Command { name: "replace", run: |play| {
        let id = play.id("Letters/Text.txt");
        play.folder.replace(id).map(|_| ())
    }},
    Command { name: "delete", run: |play| {
        let id = play.id("Letters/Text.txt");
        play.folder.delete(id)
    }},
    Command { name: "delete a folder", run: |play| {
        let id = play.id("Letters/Empty");
        play.folder.delete(id)
    }},
    Command { name: "rename", run: |play| {
        let (id, folder) = (play.id("Letters/Text.txt"), play.id("Letters"));
        play.folder.put(id, folder, Some(b"New"))
    }},
    Command { name: "move", run: |play| {
        let id = play.id("Letters/Text.txt");
        play.folder.put(id, ROOT, None)
    }},
    Command { name: "exchange", run: |play| {
        let (one, other) = (play.id("Letters/Text.txt"), play.id("Letters/Other"));
        play.folder.exchange(one, other)
    }},
    Command { name: "set the type", run: |play| {
        let id = play.id("Letters/Text.txt");
        play.folder.change(id, &with_finder(finder(b"NEW NEW ", 3)))
    }},
];

/// Everything in place, with types and folders
fn view(play: &Play) -> BTreeMap<PathBuf, (What, Option<Finder>)> {
    let [place, _] = play.both();
    let with_type = |(path, what): (PathBuf, What)| {
        let is_second = path
            .file_name()
            .unwrap()
            .as_encoded_bytes()
            .starts_with(b"._");
        let finder = is_second.then(|| {
            let mut file = File::open(play.shared().join(&path)).unwrap();
            double::read(&mut file).unwrap().finder.unwrap()
        });
        (path, (what, finder))
    };
    let mut all: BTreeMap<_, _> = place.into_iter().map(with_type).collect();
    for path in ["Letters", "Letters/Empty", "Letters/New"] {
        if play.shared().join(path).is_dir() {
            all.insert(path.into(), (What::Empty, None));
        }
    }
    all
}

/// If the disk is full at any call, a command does nothing at all, and works the next
/// time. "Replace" is one of them: the old file stays where it was.
#[test]
fn a_command_works_as_a_whole_or_not_at_all() {
    // What saves more than once is more than one command.
    for Command { name, run } in COMMANDS.iter().filter(|one| !one.name.starts_with("save ")) {
        let mut after = None;
        let mut at = 0;
        loop {
            let mut play = Play::new(sample);
            let before = view(&play);
            trouble::set(if after.is_none() {
                Trouble::Nothing
            } else {
                Trouble::FullAfter(at)
            });
            let result = run(&mut play);
            let came = trouble::came();
            trouble::set(Trouble::Nothing);
            let Some(after) = &after else {
                assert_eq!(result, Ok(()), "{name}");
                assert!(
                    *name == "write into the old one" || view(&play) != before,
                    "{name}"
                );
                after = Some(view(&play));
                continue;
            };
            if !came {
                break;
            }
            match result {
                // Only cleaning up has failed.
                Ok(()) => assert_eq!(view(&play), *after, "{name} at {at}"),
                Err(error) => {
                    assert_eq!(error, Error::Full, "{name} at {at}");
                    assert_eq!(view(&play), before, "{name} at {at}");
                    assert_eq!(run(&mut play), Ok(()), "{name} again at {at}");
                    assert_eq!(view(&play), *after, "{name} again at {at}");
                }
            }
            at += 1;
        }
        println!("{name}: {at} calls");
        assert!(at > 0);
    }
}

/// The program ends at each single call of each command.
#[test]
fn a_stop_leaves_the_old_or_the_new() {
    for Command { name, run } in COMMANDS {
        let mut at = 0;
        let mut stages = Vec::new();
        loop {
            let mut play = Play::new(sample);
            trouble::set(Trouble::StopAfter(at));
            let _ = run(&mut play);
            let came = trouble::came();
            let [place, kept] = play.both();
            let is = |all: &BTreeMap<PathBuf, What>, number| {
                all.values().any(|what| *what == What::Whole(number))
            };
            for number in [OLD, OLD_SECOND, OTHER] {
                let is_there = is(&place, number) || is(&kept, number);
                assert!(is_there, "{name} at {at}: {number}, {place:?}, {kept:?}");
            }
            for (path, what) in &place {
                assert_ne!(*what, What::Damaged, "{name} at {at}: {path:?}");
            }
            if *name == "write" {
                let there = &place[Path::new("Letters/Text.txt")];
                let stage = match there {
                    What::Whole(OLD) if is(&kept, NEW) => "old, new whole",
                    What::Whole(OLD) => "old, new unfinished",
                    What::Whole(NEW) if is(&kept, OLD) => "new, old whole",
                    other => panic!("{at}: {other:?}, {kept:?}"),
                };
                if stages.last() != Some(&stage) {
                    stages.push(stage);
                }
            }
            // The next run finds a folder that works.
            play.restart();
            let (seen, _) = Story::seen(&mut play);
            for id in seen {
                for part in [Part::Data, Part::Resources] {
                    let read = play.read(id, part);
                    assert!(read.is_ok(), "{name} at {at}: {read:?}");
                }
            }
            if !came {
                break;
            }
            at += 1;
        }
        if *name == "write" {
            // In this order, and never back
            let expected = ["old, new unfinished", "old, new whole", "new, old whole"];
            assert_eq!(stages, expected);
        }
    }
}

const CHILD: &str = "VBLUB_SHARE_CHILD";

/// Not a test by itself: the process that is killed
#[test]
fn a_guest_that_works_until_it_is_killed() {
    let Ok(shared) = env::var(CHILD) else { return };
    let (shared, seed) = shared.rsplit_once('|').unwrap();
    trouble::be_quick();
    let (folder, notices) = open(Path::new(shared), LIMITS, None);
    let path = Path::new(shared).parent().unwrap().into();
    let mut play = Play {
        path,
        folder,
        notices,
    };
    let mut story = Story::new(seed.parse().unwrap());
    // If nobody kills it, it ends by itself. Then it must not remove the folder.
    let start = Instant::now();
    fs::write(play.path.join("ready"), "").unwrap();
    while start.elapsed() < Duration::from_secs(20) {
        story.guest(&mut play);
    }
    std::mem::forget(play);
}

/// With a real process: it is killed at some moment, while the
/// owner goes on.
#[test]
fn a_process_that_is_killed_loses_nothing() {
    let mut works = 0;
    for round in 0..200 {
        // On a busy computer, a guest does little until it is killed.
        if round >= 25 && works > 100 {
            break;
        }
        let mut play = Play::new(|_| ());
        let mut story = Story::new(500 + round);
        for _ in 0..40 {
            story.owner(&play);
        }
        let name = "disk::writing::tests::a_guest_that_works_until_it_is_killed";
        let shared = format!("{}|{}", play.shared().display(), 700 + round);
        let mut child = process::Command::new(env::current_exe().unwrap())
            .args(["--exact", name])
            .env(CHILD, shared)
            .stdout(process::Stdio::null())
            .spawn()
            .unwrap();
        let start = Instant::now();
        while !play.path.join("ready").exists() {
            assert!(start.elapsed() < Duration::from_secs(60));
            thread::sleep(Duration::from_millis(1));
        }
        // New files with names of their own come in at the same time.
        let end = Instant::now() + Duration::from_millis(5 + story.random.below(80) as u64);
        while Instant::now() < end {
            let (number, data) = story.new_content();
            let new = play.path.join("new");
            fs::write(&new, data).unwrap();
            fs::rename(new, play.shared().join(format!("Owner {number}.txt"))).unwrap();
            story.owners.insert(number);
            thread::sleep(Duration::from_millis(2));
        }
        child.kill().unwrap();
        child.wait().unwrap();
        story.check(&play, &format!("in round {round}"));
        works += play.kept_numbers().len();
        play.restart();
        for _ in 0..10 {
            story.guest(&mut play);
        }
        story.forks.clear();
        story.check(&play, &format!("after round {round}"));
    }
    println!("{works} files were kept");
    assert!(works > 100);
}

/// Runs `swap` again and again in another thread while `work` works.
/// `work` says how many commands worked so far. On a busy computer it can take longer
/// until some did in spite of the other side.
fn race(swap: impl Fn() + Sync, mut work: impl FnMut() -> usize) {
    let ended = AtomicBool::new(false);
    let start = Instant::now();
    let limit = Duration::from_secs(20);
    thread::scope(|scope| {
        scope.spawn(|| {
            while !ended.load(Ordering::Relaxed) && start.elapsed() < limit {
                swap();
            }
        });
        let mut good = 0;
        let mut took = Duration::ZERO;
        while took < Duration::from_millis(1500) || good <= 20 && took < Duration::from_secs(60) {
            good = work();
            took = start.elapsed();
        }
        ended.store(true, Ordering::Relaxed);
    });
}

/// Names, lengths, contents, rights and times of everything in a folder
fn exactly(folder: &Path) -> Vec<(PathBuf, u64, Vec<u8>, u32, SystemTime)> {
    let mut all = Vec::new();
    let mut folders = vec![folder.to_path_buf()];
    while let Some(next) = folders.pop() {
        for entry in fs::read_dir(next).unwrap().map(std::result::Result::unwrap) {
            let metadata = entry.metadata().unwrap();
            let bytes = match metadata.is_dir() {
                true => Vec::new(),
                false => fs::read(entry.path()).unwrap(),
            };
            let time = metadata.modified().unwrap();
            all.push((entry.path(), metadata.len(), bytes, metadata.mode(), time));
            if metadata.is_dir() {
                folders.push(entry.path());
            }
        }
    }
    all.sort();
    all
}

/// A folder on the way is a link that leads out for some of the
/// time. With `moves`, it is also the folder outside itself for some. Whoever looks for
/// the name then finds that one, because the owner has put it there, but the numbers
/// that the guest has mean the old one.
fn swap_the_way(moves: bool) {
    let mut play = Play::new(|shared| {
        fs::create_dir_all(shared.join("way/inner")).unwrap();
        for name in ["way/Text.txt", "way/Note", "way/inner/Text.txt"] {
            fs::write(shared.join(name), content(30, 500)).unwrap();
        }
    });
    let outside = play.path.join("outside");
    fs::create_dir(outside.join("inner")).unwrap();
    // The same names, so that nothing fails only because a name is missing
    for name in ["Text.txt", "Note", "inner/Text.txt", "Program"] {
        fs::write(outside.join(name), content(1, 500)).unwrap();
    }
    fs::write(outside.join("._Text.txt"), second(1, 500)).unwrap();
    let before = exactly(&outside);
    let ids = ["way", "way/inner"].map(|way| play.id(way));
    let [place, moved] = ["way", "moved"].map(|name| play.shared().join(name));
    let [kept, kept_moved] = [KEPT, "kept"].map(|name| play.shared().join(name));
    let swap = || {
        fs::rename(&place, &moved).unwrap();
        symlink(&outside, &place).unwrap();
        thread::yield_now();
        fs::remove_file(&place).unwrap();
        if moves {
            fs::rename(&outside, &place).unwrap();
            thread::yield_now();
            fs::rename(&place, &outside).unwrap();
        }
        fs::rename(&moved, &place).unwrap();
        // Some commands should get through.
        thread::sleep(Duration::from_micros(300));
        // The folder for old versions, too. A guest can make a new one meanwhile.
        if fs::rename(&kept, &kept_moved).is_ok() {
            if symlink(&outside, &kept).is_ok() {
                thread::yield_now();
                fs::remove_file(&kept).unwrap();
            }
            if fs::rename(&kept_moved, &kept).is_err() {
                let number = NEXT.fetch_add(1, Ordering::Relaxed);
                let other = kept_moved.with_file_name(format!(".kept {number}"));
                fs::rename(&kept_moved, other).unwrap();
            }
        }
    };
    let mut random = Random(900);
    let (mut good, mut steps) = (0, 0);
    race(swap, || {
        let ids = match moves {
            true => ids.map(Some),
            false => ["way", "way/inner"].map(|way| play.find(way).ok()),
        };
        if !moves {
            // Old versions never show, whatever name their folder has by now.
            for entry in play.folder.list(ROOT).unwrap_or_default() {
                if let Ok(info) = play.folder.info(entry.id) {
                    assert_ne!(info.name, b"kept");
                }
            }
        }
        for id in ids.into_iter().flatten() {
            steps += 1;
            let name = random.one_of(&NAMES[..5]).unwrap().as_bytes();
            if let Ok(file) = play.folder.create(id, name, false) {
                good += usize::from(play.write(file, Part::Data, &content(31, 400)).is_ok());
            } else if let Ok(file) = play.folder.look_up(id, name) {
                let _ = play.write(file, Part::Resources, &content(32, 400));
                let _ = play.folder.put(file, id, Some(b"Other name"));
                good += usize::from(play.folder.delete(file).is_ok());
            }
        }
        good
    });
    println!("{good} of {steps} worked");
    assert!(good > 20, "{good} of {steps}");
    let after = exactly(&outside);
    let names = |all: &[(PathBuf, u64, Vec<u8>, u32, SystemTime)]| {
        all.iter()
            .map(|one| (one.0.clone(), one.1))
            .collect::<Vec<_>>()
    };
    assert_eq!(names(&after), names(&before));
    assert!(after == before);
}

#[test]
fn a_link_on_the_way_never_leads_a_writer_out() {
    swap_the_way(false);
}

#[test]
fn a_folder_that_takes_the_place_is_not_written() {
    swap_the_way(true);
}

/// The same with a single file: a link to a secret, another file of the owner, and a
/// folder take its place.
#[test]
fn a_file_that_is_swapped_is_not_overwritten() {
    let mut play = Play::new(|shared| {
        fs::write(shared.join("Text.txt"), content(40, 500)).unwrap();
        fs::write(shared.join(".other"), content(41, 500)).unwrap();
    });
    let before = exactly(&play.path.join("outside"));
    let shared = play.shared();
    let link = shared.join(".link");
    symlink(play.path.join("outside/file"), &link).unwrap();
    let folder = Dir::open_ambient_dir(&shared, cap_std::ambient_authority()).unwrap();
    let swap = || {
        // In one step, so nothing is ever lost by this side
        for name in [".link", ".other", ".link", ".other"] {
            let names = (OsStr::new("Text.txt"), OsStr::new(name));
            let _ = calls::exchange((&folder, names.0), (&folder, names.1));
            // Some commands should get through.
            thread::sleep(Duration::from_micros(150));
        }
    };
    let mut number = 1000;
    let mut owners = vec![40, 41];
    let mut good = 0;
    race(swap, || {
        number += 1;
        let Ok(id) = play.find("Text.txt") else {
            // If nothing is there any more, the owner puts something new there.
            let new = play.path.join("new");
            fs::write(&new, content(number, 500)).unwrap();
            let from = Dir::open_ambient_dir(&play.path, cap_std::ambient_authority()).unwrap();
            let (from, to) = (
                (&from, OsStr::new("new")),
                (&folder, OsStr::new("Text.txt")),
            );
            if calls::move_to(from, to).is_ok() {
                owners.push(number);
            } else {
                // The link is there. It would stay if the other side has ended.
                let other = (&folder, OsStr::new(".other"));
                let _ = calls::exchange(to, other);
            }
            return good;
        };
        good += usize::from(match number % 4 {
            0 => play.folder.delete(id).is_ok(),
            1 => play.folder.replace(id).is_ok(),
            2 => play.folder.put(id, ROOT, Some(b"Moved")).is_ok(),
            _ => play.write(id, Part::Data, &content(number, 500)).is_ok(),
        });
        if let Ok(id) = play.find("Moved") {
            let _ = play.folder.put(id, ROOT, Some(b"Text.txt"));
        }
        good
    });
    println!("{good} worked");
    assert!(good > 20);
    assert!(exactly(&play.path.join("outside")) == before);
    let all = files(&shared);
    println!("{} files of the owner", owners.len());
    let whole: BTreeSet<_> = all.values().map(|what| format!("{what:?}")).collect();
    for number in owners {
        let is_there = whole.contains(&format!("{:?}", What::Whole(number)));
        assert!(is_there, "{number} is lost");
    }
}

/// The owner's files in place, without second parts and folders
fn place(play: &Play) -> Vec<String> {
    let [place, _] = play.both();
    let paths = place.into_keys();
    paths.map(|path| path.to_str().unwrap().into()).collect()
}

/// Where files are kept, without the folder that has the day
fn kept(play: &Play) -> Vec<String> {
    let [_, kept] = play.both();
    let without_day = |path: PathBuf| {
        let mut steps = path.iter().skip(1);
        let day = steps.next().unwrap().to_str().unwrap();
        assert!(day.starts_with("20") && day.ends_with(" One"), "{day}");
        let rest: PathBuf = steps.collect();
        rest.to_str().unwrap().into()
    };
    kept.into_keys().map(without_day).collect()
}

#[test]
fn old_versions_are_kept_where_they_were() {
    let mut play = Play::new(sample);
    let id = play.id("Letters/Text.txt");
    let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
    // Opened is not changed.
    assert_eq!((open.len(), open.set_len(1000)), (Ok(1000), Ok(())));
    open.write_at(5, b"").unwrap();
    assert_eq!(kept(&play), [""; 0]);
    open.set_len(0).unwrap();
    open.write_at(0, &content(NEW, 600)).unwrap();
    // The guest sees it at once, also where it is open already. The owner does not.
    let info = play.folder.info(id).unwrap();
    assert!(matches!(
        info.kind,
        Kind::File {
            data: 600,
            resources: Some(900),
            ..
        }
    ));
    assert_eq!(play.read(id, Part::Data), Ok(content(NEW, 600)));
    let file = play.shared().join("Letters/Text.txt");
    assert_eq!(what_is_in(&file), What::Whole(OLD));
    assert_eq!(kept(&play), ["Letters/Text (from One, 1).txt"]);
    open.finish().unwrap();
    assert_eq!(kept(&play), ["Letters/Text.txt"]);
    assert_eq!(what_is_in(&file), What::Whole(NEW));
    assert_eq!(play.kept_numbers(), [OLD]);
    // The number stays, and the list has it once.
    assert_eq!(play.id("Letters/Text.txt"), id);
    assert_eq!(play.read(id, Part::Data), Ok(content(NEW, 600)));

    // What the guest wrote itself needs no copy.
    for number in 1..4 {
        let data = content(NEW + number, 700);
        play.write(id, Part::Data, &data).unwrap();
        assert_eq!(play.kept_numbers(), [OLD]);
    }
    // But after a new start it is the owner's, and so it is after a change.
    play.restart();
    let id = play.id("Letters/Text.txt");
    play.write(id, Part::Data, &content(30, 700)).unwrap();
    assert_eq!(play.kept_numbers(), [OLD, NEW + 3]);
    fs::write(&file, content(31, 700)).unwrap();
    play.write(id, Part::Data, &content(32, 700)).unwrap();
    assert_eq!(play.kept_numbers(), [OLD, NEW + 3, 31]);
    let names = [
        "Letters/Text 2.txt",
        "Letters/Text 3.txt",
        "Letters/Text.txt",
    ];
    assert_eq!(kept(&play), names);

    // Deleting keeps both parts under one name, and the folder after them.
    play.folder.delete(id).unwrap();
    assert_eq!(play.kept_numbers(), [OLD, OLD_SECOND, NEW + 3, 31]);
    assert_eq!(play.find("Letters/Text.txt"), Err(Error::NotFound));
    assert_eq!(play.folder.info(id), Err(Error::NotFound));
    let letters = play.id("Letters");
    assert_eq!(play.folder.delete(letters), Err(Error::NotEmpty));
    for way in ["Letters/Other", "Letters/Empty", "Letters"] {
        let id = play.id(way);
        play.folder.delete(id).unwrap();
    }
    assert_eq!(place(&play), [""; 0]);
    assert!(play.kept_numbers().contains(&OTHER));
}

/// TextEdit and the Finder of Leopard: a new file in a folder of its own, the old one
/// is deleted, the new one takes its name.
#[test]
fn saving_like_textedit_keeps_the_old_version_and_the_long_name() {
    let long = "Rechnung für die Wohnung in der langen Straße.txt";
    let mut play = Play::new(|shared| {
        fs::write(shared.join(long), content(OLD, 500)).unwrap();
    });
    for round in 0..3 {
        let list = play.folder.list(ROOT).unwrap();
        assert_eq!(list.len(), 1);
        let old = list[0].id;
        let short = play.folder.info(old).unwrap().name;
        assert!(short.contains(&b'#'));
        let saving = b"(A Document Being Saved)";
        let folder = play.folder.create(ROOT, saving, true).unwrap();
        let new = play.folder.create(folder, &short, false).unwrap();
        let number = NEW + round;
        play.write(new, Part::Data, &content(number, 600)).unwrap();
        play.folder.delete(old).unwrap();
        play.folder.put(new, ROOT, None).unwrap();
        play.folder.delete(folder).unwrap();
        assert_eq!(place(&play), [long]);
        let file = play.shared().join(long);
        assert_eq!(what_is_in(&file), What::Whole(number));
        assert_eq!(play.folder.info(new).unwrap().name, short);
        // One old version, however often the guest saves
        assert_eq!(play.kept_numbers(), [OLD]);
    }
    // The other way: the old one is renamed first.
    let id = play.folder.list(ROOT).unwrap()[0].id;
    let short = play.folder.info(id).unwrap().name;
    play.folder.put(id, ROOT, Some(b"Backup")).unwrap();
    let new = play.folder.create(ROOT, &short, false).unwrap();
    assert_eq!(place(&play), ["Backup", long]);
    // A move without a new name does not cut it.
    let folder = play.folder.create(ROOT, b"Folder", true).unwrap();
    play.folder.put(new, folder, Some(&short)).unwrap();
    assert_eq!(place(&play)[1], format!("Folder/{long}"));
}

/// Both parts are open at once and close one after the other.
#[test]
fn both_parts_are_written_at_once() {
    let mut play = Play::new(sample);
    for (way, had_second) in [("Letters/Text.txt", true), ("Letters/Other", false)] {
        let id = play.id(way);
        let [mut data, mut resources] =
            [Part::Data, Part::Resources].map(|part| play.folder.open_to_write(id, part).unwrap());
        let numbers = [40, 41].map(|number| number + u32::from(had_second) * 10);
        resources.set_len(0).unwrap();
        data.set_len(0).unwrap();
        data.write_at(0, &content(numbers[0], 700)).unwrap();
        resources.set_len(5000).unwrap();
        resources.write_at(0, &content(numbers[1], 800)).unwrap();
        // It waits for the resources: no old ones lie beside new data.
        data.finish().unwrap();
        resources.set_len(800).unwrap();
        let file = play.shared().join(way);
        let old = if had_second { OLD } else { OTHER };
        assert_eq!(what_is_in(&file), What::Whole(old));
        assert_eq!(play.read(id, Part::Data), Ok(content(numbers[0], 700)));
        let second = file.with_file_name(beside(file.file_name().unwrap()));
        assert_eq!(second.exists(), had_second);
        resources.finish().unwrap();
        assert_eq!(what_is_in(&file), What::Whole(numbers[0]));
        assert_eq!(what_is_in(&second), What::Whole(numbers[1]));
        assert_eq!(play.read(id, Part::Resources), Ok(content(numbers[1], 800)));
        if had_second {
            // What the Finder knew is still there.
            assert_eq!(&play.type_of(id), b"APPLvBlu");
        }
    }
    // Old versions of both have one name.
    assert_eq!(play.kept_numbers(), [OLD, OLD_SECOND, OTHER]);
    let names = ["Letters/._Text.txt", "Letters/Other", "Letters/Text.txt"];
    assert_eq!(kept(&play), names);
}

#[test]
fn what_is_not_closed_does_not_count() {
    let mut play = Play::new(sample);
    let id = play.id("Letters/Text.txt");
    let mut one = play.folder.open_to_write(id, Part::Data).unwrap();
    let mut two = play.folder.open_to_write(id, Part::Data).unwrap();
    one.set_len(0).unwrap();
    one.write_at(0, &content(NEW, 400)[..300]).unwrap();
    drop(one);
    // Somebody still writes it.
    two.write_at(300, &content(NEW, 400)[300..]).unwrap();
    assert_eq!(play.read(id, Part::Data), Ok(content(NEW, 400)));
    drop(two);
    assert_eq!(play.read(id, Part::Data), Ok(content(OLD, 1000)));
    assert_eq!(play.kept_numbers(), [NEW]);

    // The first one that closes it saves both, and the other one goes on.
    let mut one = play.folder.open_to_write(id, Part::Data).unwrap();
    let mut two = play.folder.open_to_write(id, Part::Data).unwrap();
    let new = content(NEW + 1, 300);
    one.set_len(0).unwrap();
    one.write_at(0, &new[..100]).unwrap();
    two.write_at(100, &new[100..]).unwrap();
    one.finish().unwrap();
    assert_eq!(read_all(&mut *two), Ok(new.clone()));
    two.write_at(0, b"lost").unwrap();
    drop(two);
    assert_eq!(play.read(id, Part::Data), Ok(new));
}

/// What the owner does with a file
type Owner = fn(&Path);

#[test]
fn if_both_change_a_file_both_versions_stay() {
    let change: [(&str, Owner); 5] = [
        ("written", |file| {
            fs::write(file, content(50, 1000)).unwrap()
        }),
        ("written with the old time", |file| {
            let old = fs::metadata(file).unwrap().modified().unwrap();
            fs::write(file, content(50, 1000)).unwrap();
            let file = File::options().write(true).open(file).unwrap();
            file.set_modified(old).unwrap();
        }),
        ("replaced", |file| {
            let new = file.with_file_name(".new");
            fs::write(&new, content(50, 1000)).unwrap();
            fs::rename(new, file).unwrap();
        }),
        ("deleted", |file| fs::remove_file(file).unwrap()),
        ("a folder", |file| {
            fs::remove_file(file).unwrap();
            fs::create_dir(file).unwrap();
            fs::write(file.join("inside"), content(50, 1000)).unwrap();
        }),
    ];
    for (name, change) in change {
        let mut play = Play::new(sample);
        let id = play.id("Letters/Text.txt");
        let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
        open.set_len(0).unwrap();
        open.write_at(0, &content(NEW, 600)).unwrap();
        let file = play.shared().join("Letters/Text.txt");
        change(&file);
        let owners = files(&play.shared().join("Letters"));
        open.finish().unwrap();
        let mut both = files(&play.shared().join("Letters"));
        let guests = both.remove(Path::new("Text (from One).txt"));
        assert_eq!(guests, Some(What::Whole(NEW)), "{name}");
        // Its resources came with it.
        let second = both.remove(Path::new("._Text (from One).txt"));
        assert_eq!(second, Some(What::Whole(OLD_SECOND)), "{name}");
        assert_eq!(both, owners, "{name}");
        let notice = Notice::Beside {
            file: "Text.txt".into(),
            guests: "Text (from One).txt".into(),
        };
        assert_eq!(*play.notices.lock().unwrap(), [notice]);
        let id = play.id("Letters/Text (from One).txt");
        assert_eq!(play.read(id, Part::Data), Ok(content(NEW, 600)));
        assert_eq!(play.kept_numbers(), [0; 0], "{name}");
    }

    // Twice, and with resources that the guest writes at the same time
    let mut play = Play::new(sample);
    fs::write(
        play.shared().join("Letters/Text (from One).txt"),
        content(60, 100),
    )
    .unwrap();
    let id = play.id("Letters/Text.txt");
    let [mut data, mut resources] =
        [Part::Data, Part::Resources].map(|part| play.folder.open_to_write(id, part).unwrap());
    for (open, number) in [(&mut data, NEW), (&mut resources, NEW_SECOND)] {
        open.set_len(0).unwrap();
        open.write_at(0, &content(number, 600)).unwrap();
    }
    fs::write(play.shared().join("Letters/Text.txt"), content(50, 1000)).unwrap();
    data.finish().unwrap();
    resources.finish().unwrap();
    let all = files(&play.shared().join("Letters"));
    let is = |name: &str, number| assert_eq!(all[Path::new(name)], What::Whole(number), "{name}");
    is("Text.txt", 50);
    is("._Text.txt", OLD_SECOND);
    is("Text (from One) 2.txt", NEW);
    is("._Text (from One) 2.txt", NEW_SECOND);

    // Only the resources: nobody would see them beside the file.
    let id = play.id("Letters/Text.txt");
    let mut open = play.folder.open_to_write(id, Part::Resources).unwrap();
    open.set_len(0).unwrap();
    open.write_at(0, &content(70, 600)).unwrap();
    fs::write(play.shared().join("Letters/._Text.txt"), second(71, 600)).unwrap();
    open.finish().unwrap();
    let second = play.shared().join("Letters/._Text.txt");
    assert_eq!(what_is_in(&second), What::Whole(71));
    assert_eq!(play.kept_numbers(), [70]);
    let notice = Notice::OnlyKept {
        file: "Text.txt".into(),
    };
    assert_eq!(play.notices.lock().unwrap().last(), Some(&notice));
}

/// A guest goes on with a file whose folder the owner has moved meanwhile.
#[test]
fn writing_can_end_at_any_time() {
    let mut play = Play::new(|shared| fs::write(shared.join("Old"), content(1, 100)).unwrap());
    let shared = play.shared();
    let folder = &mut play.folder;
    let end = folder.writing_end();
    let old = folder.look_up(ROOT, b"Old").unwrap();
    let mut saved = folder.open_to_write(old, Part::Data).unwrap();
    saved.set_len(0).unwrap();
    saved.write_at(0, &content(2, 200)).unwrap();
    saved.finish().unwrap();
    let old = folder.look_up(ROOT, b"Old").unwrap();
    let mut open = folder.open_to_write(old, Part::Data).unwrap();
    open.write_at(0, &content(3, 300)).unwrap();
    end.end();
    end.end();
    assert!(!folder.may_write());
    assert_eq!(open.write_at(0, b"more"), Err(Error::ReadOnly));
    assert!(open.finish().is_err());
    assert!(folder.create(ROOT, b"New", false).is_err());
    assert!(folder.delete(old).is_err());
    // It can still read, by the same number, what it saved before.
    let mut read = folder.open(old, Part::Data).unwrap();
    assert_eq!(read_all(&mut *read).unwrap(), content(2, 200));
    assert_eq!(what_is_in(&shared.join("Old")), What::Whole(2));
    // Both the version of the owner and what was not saved are kept.
    let all: Vec<_> = files(&shared.join(KEPT)).into_values().collect();
    assert!(all.contains(&What::Whole(1)), "{all:?}");
    assert!(all.contains(&What::Whole(3)), "{all:?}");
}

/// Whoever takes the permission away does not wait until a large file is written.
#[test]
fn the_end_of_writing_does_not_wait_for_the_disk() {
    for comes_again in [false, true] {
        let mut play = Play::new(|shared| fs::write(shared.join("Old"), content(1, 100)).unwrap());
        let folder = &mut play.folder;
        let end = folder.writing_end();
        let old = folder.look_up(ROOT, b"Old").unwrap();
        let mut open = folder.open_to_write(old, Part::Data).unwrap();
        // As if it was writing
        let disk = folder.0.clone();
        let busy = lock(&disk);
        end.end();
        assert!(busy.writing.is_some());
        drop(busy);
        if comes_again {
            // At once, so mostly before the thread
            assert_eq!(open.write_at(0, b"more"), Err(Error::ReadOnly));
            assert!(folder.delete(old).is_err());
        } else {
            let begin = Instant::now();
            while lock(&disk).writing.is_some() {
                assert!(begin.elapsed() < Duration::from_secs(60));
                thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

#[test]
fn the_owner_sees_and_empties_the_old_versions() {
    let mut play = Play::new(|shared| fs::write(shared.join("Old"), content(1, 5000)).unwrap());
    let shared = play.shared();
    let folder = &mut play.folder;
    let reader = DiskFolder::open(&shared, &[]).unwrap();
    assert_eq!(reader.kept_files(), Ok(crate::disk::KeptFiles::default()));
    reader.empty_kept_files().unwrap();
    let old = folder.look_up(ROOT, b"Old").unwrap();
    folder.delete(old).unwrap();
    let kept = reader.kept_files().unwrap();
    assert_eq!(kept.files, 1);
    assert!((9096..30_000).contains(&kept.bytes), "{kept:?}");
    // A link in there leads nowhere.
    let outside = shared.with_file_name("outside");
    fs::write(outside.join("Mine"), "mine").unwrap();
    symlink(&outside, shared.join(KEPT).join("link")).unwrap();
    // Others can open it, so it may not be ours.
    set_mode(&shared.join(KEPT), 0o755);
    assert_eq!(reader.empty_kept_files(), Err(Error::Denied));
    set_mode(&shared.join(KEPT), 0o700);
    reader.empty_kept_files().unwrap();
    assert!(!shared.join(KEPT).exists() && outside.join("Mine").exists());
    // Something else in its place
    symlink(&outside, shared.join(KEPT)).unwrap();
    assert!(reader.kept_files().is_err() && reader.empty_kept_files().is_err());
    assert!(outside.join("Mine").exists());
}

#[test]
fn a_guest_that_loses_its_folder_leaves_what_it_wrote() {
    let mut play = Play::new(sample);
    let id = play.id("Letters/Text.txt");
    let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
    open.set_len(0).unwrap();
    open.write_at(0, &content(NEW, 600)).unwrap();
    let shared = play.shared();
    fs::rename(shared.join("Letters"), shared.join("Elsewhere")).unwrap();
    assert_eq!(open.finish(), Err(Error::NotFound));
    assert_eq!(play.kept_numbers(), [NEW]);
    assert_eq!(
        what_is_in(&shared.join("Elsewhere/Text.txt")),
        What::Whole(OLD)
    );
}

#[test]
fn files_that_can_be_started_are_locked() {
    let mut play = Play::new(|shared| {
        for name in [
            "run me",
            "Start.desktop",
            "x.EXE",
            "two names",
            "mine",
            "plain",
            "protected",
        ] {
            fs::write(shared.join(name), content(OLD, 100)).unwrap();
        }
        set_mode(&shared.join("run me"), 0o755);
        set_mode(&shared.join("protected"), 0o444);
        fs::hard_link(shared.join("two names"), shared.join(".other name")).unwrap();
        fs::create_dir_all(shared.join("Tool.app/Contents")).unwrap();
        fs::write(shared.join("Tool.app/Contents/Info"), content(OLD, 100)).unwrap();
        fs::create_dir(shared.join("Folder")).unwrap();
    });
    let before = exactly(&play.shared());
    let folder = play.id("Folder");
    let denied = Err(Error::Denied);
    for name in [
        "run me",
        "Start.desktop",
        "x.EXE",
        "two names",
        "protected",
        "Tool.app/Contents/Info",
    ] {
        let id = play.id(name);
        for part in [Part::Data, Part::Resources] {
            assert_eq!(
                play.folder.open_to_write(id, part).err(),
                Some(Error::Denied),
                "{name}"
            );
            assert!(play.read(id, part).is_ok());
        }
        assert_eq!(play.folder.delete(id), denied, "{name}");
        assert_eq!(play.folder.replace(id), Err(Error::Denied), "{name}");
        assert_eq!(play.folder.put(id, folder, None), denied, "{name}");
        assert_eq!(play.folder.put(id, ROOT, Some(b"New")), denied, "{name}");
        let plain = play.id("plain");
        assert_eq!(play.folder.exchange(id, plain), denied, "{name}");
        assert_eq!(play.folder.exchange(plain, id), denied, "{name}");
        let time = SystemTime::UNIX_EPOCH;
        let old = Change {
            modified: Some(time),
            ..Change::default()
        };
        // Its date stays as it is.
        assert_eq!(play.folder.change(id, &old), Ok(()), "{name}");
        assert_eq!(
            play.folder.change(id, &with_finder(finder(b"APPLnew ", 0))),
            denied
        );
        // Mac OS 9 says that for every file it shows. An error would only disturb.
        let mut place = play.type_of(id).to_vec();
        place.resize(32, 5);
        let place = with_finder(place.try_into().unwrap());
        assert_eq!(play.folder.change(id, &place), Ok(()));
    }
    let program = play.id("Tool.app");
    let inner = play.id("Tool.app/Contents");
    assert_eq!(play.folder.create(inner, b"New", false), Err(Error::Denied));
    assert_eq!(play.folder.put(inner, ROOT, None), denied);
    assert_eq!(play.folder.put(program, ROOT, Some(b"Tool")), denied);
    let plain = play.id("plain");
    assert_eq!(play.folder.put(plain, inner, None), denied);
    // No new names of that kind either, also not hidden behind dots and spaces
    for name in [
        "a.desktop",
        "a.Command",
        "a.lnk",
        "a.exe. .",
        "a.url ",
        "More.app",
        "b.jar",
    ] {
        for is_folder in [false, true] {
            let made = play.folder.create(ROOT, name.as_bytes(), is_folder);
            assert_eq!(made, Err(Error::Denied), "{name}");
        }
        assert_eq!(
            play.folder.put(plain, ROOT, Some(name.as_bytes())),
            denied,
            "{name}"
        );
        assert_eq!(
            play.folder.put(folder, ROOT, Some(name.as_bytes())),
            denied,
            "{name}"
        );
    }
    let without_kept = |all: Vec<(PathBuf, u64, Vec<u8>, u32, SystemTime)>| {
        let shown = |one: &(PathBuf, u64, Vec<u8>, u32, SystemTime)| {
            !one.0.to_str().unwrap().contains(KEPT)
        };
        all.into_iter().filter(shown).collect::<Vec<_>>()
    };
    assert!(without_kept(exactly(&play.shared())) == without_kept(before));

    // New files cannot be started, whatever the old one's rights
    set_mode(&play.shared().join("plain"), 0o640);
    play.write(plain, Part::Data, &content(NEW, 100)).unwrap();
    let mode = |name: &str| {
        fs::metadata(play.path.join("Shared").join(name))
            .unwrap()
            .mode()
    };
    assert_eq!(mode("plain") & 0o7777, 0o640);
    let new = play.folder.create(ROOT, b"New", false).unwrap();
    play.write(new, Part::Data, &content(NEW, 100)).unwrap();
    let mode = |name: &str| {
        fs::metadata(play.path.join("Shared").join(name))
            .unwrap()
            .mode()
    };
    assert_eq!(mode("New") & 0o7111, 0);
    assert_eq!(mode(KEPT) & 0o777, 0o700);
    // The owner locks a file that the guest is writing.
    let mut open = play.folder.open_to_write(plain, Part::Data).unwrap();
    open.set_len(0).unwrap();
    set_mode(&play.shared().join("plain"), 0o755);
    open.finish().unwrap();
    assert_eq!(what_is_in(&play.shared().join("plain")), What::Whole(NEW));
}

/// Four names make a repository of a folder for Git, and its settings start programs.
#[test]
fn a_guest_never_completes_or_changes_a_repository() {
    let head = "ref: refs/heads/main\n";
    let mut play = Play::new(|shared| {
        for way in [
            "Whole/objects",
            "Whole/refs",
            "Whole/hooks/deep",
            "Elsewhere/hooks",
            "Half/refs",
            "Half/Notes",
            "HEAD/Inner",
            "Free/objects",
        ] {
            fs::create_dir_all(shared.join(way)).unwrap();
        }
        for way in ["Whole/HEAD", "Elsewhere/HEAD", "Half/HEAD"] {
            fs::write(shared.join(way), head).unwrap();
        }
        fs::write(shared.join("Elsewhere/commondir"), "/somewhere").unwrap();
        for way in [
            "Whole/config",
            "Whole/hooks/deep/Text",
            "Half/config",
            "Half/Notes/Text",
            "Free/config",
            "Free/Other",
        ] {
            fs::write(shared.join(way), content(OLD, 100)).unwrap();
        }
        fs::create_dir(shared.join("Link")).unwrap();
        symlink("refs/heads/main", shared.join("Link/HEAD")).unwrap();
    });
    let before = files(&play.shared());
    let denied = Err(Error::Denied);
    let free = play.id("Free");
    let [config, objects] = ["Free/config", "Free/objects"].map(|way| play.id(way));
    for name in ["HEAD", "head", "Head"] {
        for folder in ["Free", "Free/objects"] {
            let folder = play.id(folder);
            for is_folder in [false, true] {
                let made = play.folder.create(folder, name.as_bytes(), is_folder);
                assert_eq!(made, Err(Error::Denied), "{name}");
            }
        }
        for id in [config, objects] {
            assert_eq!(play.folder.put(id, free, Some(name.as_bytes())), denied);
        }
    }
    for way in [
        "Whole",
        "Whole/hooks",
        "Whole/hooks/deep",
        "Elsewhere",
        "Elsewhere/hooks",
        "Half",
        "Link",
    ] {
        let folder = play.id(way);
        for name in ["objects", "New"] {
            for is_folder in [false, true] {
                let made = play.folder.create(folder, name.as_bytes(), is_folder);
                assert!(matches!(made, Err(Error::Denied | Error::Exists)), "{way}");
            }
        }
        assert_eq!(
            play.folder.put(config, folder, Some(b"commondir")),
            denied,
            "{way}"
        );
        assert_eq!(play.folder.put(objects, folder, None), denied, "{way}");
    }
    for way in [
        "Whole/config",
        "Whole/HEAD",
        "Whole/hooks/deep/Text",
        "Half/config",
        "Half/HEAD",
    ] {
        let id = play.id(way);
        let opened = play.folder.open_to_write(id, Part::Data);
        assert_eq!(opened.err(), Some(Error::Denied), "{way}");
        assert_eq!(play.folder.delete(id), denied, "{way}");
        assert_eq!(play.folder.replace(id), Err(Error::Denied), "{way}");
        assert_eq!(play.folder.put(id, free, None), denied, "{way}");
        assert_eq!(play.folder.exchange(id, config), denied, "{way}");
        assert_eq!(play.folder.exchange(config, id), denied, "{way}");
    }
    assert!(files(&play.shared()) == before);

    // What cannot become one stays free: below a half one, and with a folder HEAD.
    fs::create_dir_all(play.shared().join("Notes/HEAD")).unwrap();
    let notes = play.id("Notes");
    play.folder.create(notes, b"objects", true).unwrap();
    for way in ["Half/Notes", "HEAD", "HEAD/Inner", "Free"] {
        let folder = play.id(way);
        play.folder.create(folder, b"New", false).unwrap();
    }
    // The owner makes one while the guest writes.
    let mut open = play.folder.open_to_write(config, Part::Data).unwrap();
    open.set_len(0).unwrap();
    open.write_at(0, &content(NEW, 100)).unwrap();
    fs::write(play.shared().join("Free/HEAD"), head).unwrap();
    assert_eq!(open.finish(), denied);
    assert_eq!(
        what_is_in(&play.shared().join("Free/config")),
        What::Whole(OLD)
    );
}

#[test]
fn attributes_and_times_come_along() {
    let mut play = Play::new(sample);
    let file = play.shared().join("Letters/Text.txt");
    let set = |name: &str, value: &[u8]| {
        rustix::fs::setxattr(&file, name, value, rustix::fs::XattrFlags::empty())
    };
    // Not every disk has them.
    let has_attributes = set("user.test", b"value").is_ok();
    let id = play.id("Letters/Text.txt");
    let time = SystemTime::UNIX_EPOCH + Duration::from_secs(900_000_000);
    let old = Change {
        modified: Some(time),
        ..Change::default()
    };
    let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
    open.set_len(0).unwrap();
    // A date before the last change of the content does not count.
    play.folder.change(id, &old).unwrap();
    open.write_at(0, &content(NEW, 600)).unwrap();
    open.finish().unwrap();
    let now = fs::metadata(&file).unwrap().modified().unwrap();
    assert!(now.elapsed().unwrap() < Duration::from_secs(60));
    if has_attributes {
        let mut value = [0; 5];
        rustix::fs::getxattr(&file, "user.test", &mut value).unwrap();
        assert_eq!(&value, b"value");
    }
    // Mac OS 9 writes back what it has heard. That is not the old time, and does not
    // hide the change.
    play.folder.change(id, &old).unwrap();
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), time);
    let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
    open.write_at(0, &content(NEW, 600)).unwrap();
    let heard = play.folder.info(id).unwrap().modified;
    assert!(heard.elapsed().unwrap() < Duration::from_secs(60));
    let same = Change {
        modified: Some(heard),
        ..Change::default()
    };
    play.folder.change(id, &same).unwrap();
    open.finish().unwrap();
    let now = fs::metadata(&file).unwrap().modified().unwrap();
    assert!(now >= heard);
    // After it, open or closed, it does.
    let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
    open.write_at(0, &content(NEW, 600)).unwrap();
    play.folder.change(id, &old).unwrap();
    open.finish().unwrap();
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), time);
    let time = SystemTime::UNIX_EPOCH - Duration::from_millis(1500);
    let old = Change {
        modified: Some(time),
        ..Change::default()
    };
    play.folder.change(id, &old).unwrap();
    assert_eq!(fs::metadata(&file).unwrap().modified().unwrap(), time);
    // After a date nobody can say for certain that all of it is still the guest's.
    play.folder.delete(id).unwrap();
    assert_eq!(play.kept_numbers(), [OLD, OLD_SECOND, NEW, NEW]);

    // A folder of the guest gets a date, and one of the owner keeps its own.
    let new = play.folder.create(ROOT, b"New", true).unwrap();
    let letters = play.id("Letters");
    let before = fs::metadata(play.shared().join("Letters"))
        .unwrap()
        .modified();
    for id in [new, letters] {
        play.folder.change(id, &old).unwrap();
    }
    let modified = |name| {
        fs::metadata(play.path.join("Shared").join(name))
            .unwrap()
            .modified()
    };
    assert_eq!(modified("New").unwrap(), time);
    assert_eq!(modified("Letters").unwrap(), before.unwrap());
}

/// What Mac OS 9 does with each file that it shows, and when it copies
#[test]
fn places_of_icons_are_forgotten_but_types_are_kept() {
    let mut play = Play::new(sample);
    let names = |play: &Play| {
        place(play)
            .into_iter()
            .filter(|name| name.contains("._"))
            .count()
    };
    let before = exactly(&play.shared().join("Letters"));
    let other = play.id("Letters/Other");
    let program = play.id("Letters/Text.txt");
    for (id, kind) in [(other, b"????????"), (program, b"APPLvBlu")] {
        assert_eq!(&play.type_of(id), kind);
        play.folder
            .change(id, &with_finder(finder(kind, 9)))
            .unwrap();
    }
    let folder = play.id("Letters");
    let place_of_folder = finder(&[0; 8], 4);
    play.folder
        .change(folder, &with_finder(place_of_folder))
        .unwrap();
    assert_eq!(
        finder_of(&play.folder.info(folder).unwrap().kind),
        place_of_folder
    );
    assert!(exactly(&play.shared().join("Letters")) == before);
    assert_eq!(play.kept_numbers(), [0; 0]);
    // It lasts as long as the machine runs, and comes along if there is a second part.
    assert_eq!(
        finder_of(&play.folder.info(other).unwrap().kind),
        finder(b"????????", 9)
    );
    play.write(other, Part::Resources, &content(NEW_SECOND, 100))
        .unwrap();
    assert_eq!(
        finder_of(&play.folder.info(other).unwrap().kind),
        finder(b"????????", 9)
    );

    // A type of its own is written down, and the owner's old second part is kept.
    play.folder
        .change(program, &with_finder(finder(b"TEXTttxt", 2)))
        .unwrap();
    assert_eq!(
        finder_of(&play.folder.info(program).unwrap().kind),
        finder(b"TEXTttxt", 2)
    );
    assert_eq!(
        play.read(program, Part::Resources),
        Ok(content(OLD_SECOND, 900))
    );
    assert_eq!(play.kept_numbers(), [OLD_SECOND]);
    play.restart();
    let program = play.id("Letters/Text.txt");
    assert_eq!(&play.type_of(program), b"TEXTttxt");

    // As Leopard copies: a type for unfinished files, then the right one. Nothing is
    // left beside a file that needs nothing.
    let before = names(&play);
    let new = play.folder.create(ROOT, b"New.txt", false).unwrap();
    play.folder
        .change(new, &with_finder(finder(b"brokMACS", 0)))
        .unwrap();
    assert_eq!(
        (names(&play), &play.type_of(new)),
        (before + 1, b"brokMACS")
    );
    play.write(new, Part::Data, &content(NEW, 100)).unwrap();
    play.folder
        .change(new, &with_finder(finder(b"TEXTttxt", 0)))
        .unwrap();
    assert_eq!((names(&play), &play.type_of(new)), (before, b"TEXTttxt"));
    // With another ending the type would be lost, so then it is written down.
    play.folder.put(new, ROOT, Some(b"New")).unwrap();
    assert_eq!(
        (names(&play), &play.type_of(new)),
        (before + 1, b"TEXTttxt")
    );
    play.restart();
    let new = play.id("New");
    assert_eq!(&play.type_of(new), b"TEXTttxt");
    // The type stays with the name when two files change their contents.
    let program = play.id("Letters/Text.txt");
    let other = play.id("Letters/Other");
    play.folder
        .change(program, &with_finder(finder(b"APPLone ", 2)))
        .unwrap();
    play.folder.exchange(program, other).unwrap();
    assert_eq!(&play.type_of(program), b"APPLone ");
    assert_eq!(play.read(program, Part::Data), Ok(content(OTHER, 800)));
    assert_eq!(
        play.read(program, Part::Resources),
        Ok(content(NEW_SECOND, 100))
    );
    assert_eq!(play.read(other, Part::Data), Ok(content(OLD, 1000)));
    assert_eq!(
        play.read(other, Part::Resources),
        Ok(content(OLD_SECOND, 900))
    );
}

/// Mac OS 9 makes them when it mounts a volume.
#[test]
fn folders_of_mac_os_9_are_hidden_from_the_owner() {
    let mut play = Play::new(|_| ());
    let names = [&b"TheVolumeSettingsFolder"[..], b"Network Trash Folder"];
    for name in names {
        assert_eq!(play.folder.look_up(ROOT, name), Err(Error::NotFound));
        let id = play.folder.create(ROOT, name, true).unwrap();
        assert_eq!(play.folder.look_up(ROOT, name), Ok(id));
        assert_eq!(play.folder.info(id).unwrap().name, name);
        assert_eq!(play.folder.create(ROOT, name, true), Err(Error::Exists));
        let inside = play.folder.create(id, b"Trash Can #2", true).unwrap();
        let file = play.folder.create(inside, b"Text", false).unwrap();
        play.write(file, Part::Data, &content(NEW, 100)).unwrap();
    }
    assert_eq!(play.folder.list(ROOT).unwrap().len(), 2);
    let on_host: BTreeSet<_> = fs::read_dir(play.shared())
        .unwrap()
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .collect();
    let hidden = [KEPT, ".TheVolumeSettingsFolder", ".Network Trash Folder"];
    assert_eq!(on_host, hidden.map(String::from).into());
    // They are found again. Only here do they have another name.
    play.restart();
    let trash = play.id("network trash folder");
    // And they are invisible, as Mac OS 9 has made them.
    let mut hidden = [0; 32];
    hidden[8] = 0x40;
    assert_eq!(finder_of(&play.folder.info(trash).unwrap().kind), hidden);
    let inner = play.folder.create(trash, names[1], true).unwrap();
    assert!(
        play.shared()
            .join(".Network Trash Folder/Network Trash Folder")
            .is_dir()
    );
    play.folder.delete(inner).unwrap();
    // One of the owner with this name goes first.
    let owners = play.shared().join("Network Trash Folder");
    fs::create_dir(&owners).unwrap();
    fs::write(owners.join("Mine"), "").unwrap();
    assert!(play.find("Network Trash Folder/Mine").is_ok());
    assert_eq!(play.folder.list(ROOT).unwrap().len(), 2);
}

#[test]
fn names_come_through_the_filter() {
    let mut play = Play::new(|shared| {
        fs::write(shared.join("Größe"), "").unwrap();
        symlink("../outside/file", shared.join("link")).unwrap();
        fs::write(shared.join(".secret"), "").unwrap();
    });
    let file = play.id("Gr\u{f6}\u{df}e".replace("Größe", "").as_str());
    assert_eq!(file, ROOT);
    let file = play.folder.list(ROOT).unwrap()[0].id;
    for name in [
        &b".."[..],
        b".",
        b"",
        b".x",
        b".vblub-kept",
        b".VBLUB-KEPT",
        b"a:b",
        b"a\0",
        b"a\x7f",
    ] {
        assert_eq!(
            play.folder.create(ROOT, name, false),
            Err(Error::Denied),
            "{name:?}"
        );
        assert_eq!(
            play.folder.create(ROOT, name, true),
            Err(Error::Denied),
            "{name:?}"
        );
        assert_eq!(
            play.folder.put(file, ROOT, Some(name)),
            Err(Error::Denied),
            "{name:?}"
        );
    }
    // A slash of the Mac is a colon here, and never a way.
    let id = play.folder.create(ROOT, b"../outside/new", false);
    assert_eq!(id, Err(Error::Denied));
    let id = play.folder.create(ROOT, b"a/../../outside", false).unwrap();
    let slash = if cfg!(target_os = "macos") {
        ":"
    } else {
        "\u{f02f}"
    };
    assert!(
        play.shared()
            .join("a/../../outside".replace('/', slash))
            .is_file()
    );
    play.folder.delete(id).unwrap();
    // The return in the name of the icon of a folder
    play.folder.create(ROOT, b"Icon\r", false).unwrap();
    assert!(play.shared().join("Icon\u{f00d}").is_file());
    // Capitals alone make no other name, and no second file.
    assert_eq!(
        play.folder.create(ROOT, b"icon\r", false),
        Err(Error::Exists)
    );
    assert_eq!(
        play.folder.create(ROOT, b"GR\x85\xa7E", false),
        Err(Error::Exists)
    );
    play.folder.put(file, ROOT, Some(b"GR\x85SSE")).unwrap();
    play.folder.put(file, ROOT, Some(b"gr\x9asse")).unwrap();
    assert!(play.shared().join("grösse").is_file());
    // What the guest does not see is still not replaced.
    assert_eq!(play.folder.create(ROOT, b"link", false), Err(Error::Exists));
    assert_eq!(
        play.folder.put(file, ROOT, Some(b"link")),
        Err(Error::Exists)
    );
    assert!(
        fs::symlink_metadata(play.shared().join("link"))
            .unwrap()
            .is_symlink()
    );
}

#[test]
fn folders_move_and_go_by_the_rules() {
    let mut play = Play::new(|shared| {
        fs::create_dir_all(shared.join("A/B/C")).unwrap();
        fs::write(shared.join("A/B/C/file"), content(OLD, 100)).unwrap();
        fs::create_dir_all(shared.join("Hidden")).unwrap();
        fs::write(shared.join("Hidden/.DS_Store"), content(OTHER, 100)).unwrap();
        fs::create_dir_all(shared.join("Project/.git")).unwrap();
        fs::write(shared.join("Project/.git/config"), content(NEW, 100)).unwrap();
    });
    let [a, b, c, file] = ["A", "A/B", "A/B/C", "A/B/C/file"].map(|way| play.id(way));
    for to in [a, b, c] {
        assert_eq!(play.folder.put(a, to, None), Err(Error::Nested));
    }
    assert_eq!(play.folder.put(a, file, None), Err(Error::WrongKind));
    play.folder.put(c, ROOT, Some(b"New")).unwrap();
    assert_eq!(play.id("New/file"), file);
    assert_eq!(play.read(file, Part::Data), Ok(content(OLD, 100)));
    for bad in [ROOT, file] {
        assert!(play.folder.create(bad, b"New", true).is_err());
    }
    assert_eq!(play.folder.delete(ROOT), Err(Error::Denied));
    assert_eq!(play.folder.put(ROOT, a, None), Err(Error::Denied));
    // What the guest cannot see is not lost with a folder that looks empty to it.
    let hidden = play.id("Hidden");
    play.folder.delete(hidden).unwrap();
    assert_eq!(play.kept_numbers(), [OTHER]);
    // And whole folders of the owner stay.
    let project = play.id("Project");
    assert_eq!(play.folder.delete(project), Err(Error::Denied));
    assert!(play.shared().join("Project/.git/config").is_file());

    // Not deeper than the guest can see, also not in two halves
    let mut deep = play.folder.create(ROOT, b"0", true).unwrap();
    for _ in 1..MAX_DEPTH {
        deep = play.folder.create(deep, b"d", true).unwrap();
    }
    assert_eq!(play.folder.create(deep, b"d", true), Err(Error::Denied));
    assert_eq!(play.folder.put(a, deep, None), Err(Error::Denied));
    let above = play.folder.info(deep).unwrap().parent;
    assert_eq!(play.folder.put(a, above, None), Err(Error::Denied));
    play.folder.delete(b).unwrap();
    play.folder.put(a, above, None).unwrap();
}

#[test]
fn limits_hold_for_writing() {
    const MB: u64 = 1 << 20;
    let limits = Limits {
        kept: 8 * MB,
        written: 20 * MB,
        free: 1 << 30,
        created: 9,
    };
    let big = |number| content(number, 3 << 20);
    let mut play = Play::with(limits, |shared| {
        for (name, number) in [("a", 10), ("b", 11), ("c", 12)] {
            fs::write(shared.join(name), content(number, 3 << 20)).unwrap();
        }
    });
    let free = |play: &mut Play| play.folder.space().unwrap().free;
    assert!((7 * MB..=8 * MB).contains(&free(&mut play)));
    let [a, b, c] = ["a", "b", "c"].map(|way| play.id(way));
    play.folder.delete(a).unwrap();
    play.folder.delete(b).unwrap();
    // Full: nothing old goes away for the third one, and it stays where it is.
    for _ in 0..2 {
        assert_eq!(play.folder.delete(c), Err(Error::Full));
        assert_eq!(play.folder.replace(c), Err(Error::Full));
        assert_eq!(play.write(c, Part::Data, &big(20)), Err(Error::Full));
        assert_eq!(play.read(c, Part::Data), Ok(big(12)));
    }
    assert_eq!(play.kept_numbers(), [10, 11]);
    assert!(free(&mut play) < 2 * MB);

    // The owner empties the folder. That is seen, but not at once.
    fs::remove_dir_all(play.shared().join(KEPT)).unwrap();
    assert_eq!(play.folder.delete(c), Err(Error::Full));
    {
        let mut disk = play.folder.disk();
        let disk = &mut *disk;
        let kept = &mut disk.writing.as_mut().unwrap().kept;
        kept.look_at_once(&disk.root).unwrap();
    }
    // A length alone counts, before the file has it. 2 GB are one command.
    let new = play.folder.create(ROOT, b"new", false).unwrap();
    let mut open = play.folder.open_to_write(new, Part::Data).unwrap();
    for length in [i32::MAX as u64, 9 * MB, u64::MAX] {
        assert_eq!(open.set_len(length), Err(Error::Full));
        assert_eq!(open.write_at(length - 1, b"a"), Err(Error::Full));
    }
    assert_eq!(open.len(), Ok(0));
    open.set_len(6 * MB).unwrap();
    assert!(free(&mut play) < 2 * MB);
    assert_eq!(open.set_len(9 * MB), Err(Error::Full));
    // Shorter gives it back, and writing into the hole does not count twice.
    open.set_len(3 * MB).unwrap();
    open.write_at(0, &big(21)).unwrap();
    assert_eq!(open.set_len(9 * MB), Err(Error::Full));
    open.finish().unwrap();
    assert_eq!(play.read(new, Part::Data), Ok(big(21)));

    // Everything together: 6 MB of length are counted by now.
    let mut open = play.folder.open_to_write(new, Part::Data).unwrap();
    let mut written = 0;
    let error = loop {
        match open.write_at(0, &big(22)) {
            Ok(()) => written += 3,
            Err(error) => break error,
        }
    };
    // 3 MB are the copy of the old content.
    assert_eq!((error, written), (Error::Full, 9));
    drop(open);
    // Files and folders of one run. There are five by now: the one that nobody has
    // finished, "new", and three folders for the kept ones.
    for number in 0..4 {
        play.folder
            .create(ROOT, &[b'0' + number], number % 2 == 0)
            .unwrap();
    }
    assert_eq!(play.folder.create(ROOT, b"9", false), Err(Error::Full));

    // The disk itself
    let limits = Limits {
        free: 1 << 60,
        ..LIMITS
    };
    let mut play = Play::with(limits, |shared| fs::write(shared.join("a"), "a").unwrap());
    assert_eq!(free(&mut play), 0);
    let a = play.id("a");
    assert_eq!(play.write(a, Part::Data, b"new"), Err(Error::Full));
    assert_eq!(play.folder.create(ROOT, b"new", false), Err(Error::Full));
    // Keeping it would need a new folder.
    assert_eq!(play.folder.delete(a), Err(Error::Full));
    assert_eq!(play.read(a, Part::Data), Ok(b"a".to_vec()));
}

#[test]
fn a_disk_that_cannot_exchange_files_stays_read_only() {
    let allow = |play: &Play| {
        let folder = DiskFolder::open(&play.shared(), &[]).unwrap();
        let allowed = folder
            .disk()
            .allow_writing("One", LIMITS, None, Box::new(|_| ()));
        (folder, allowed)
    };
    let play = Play::new(sample);
    trouble::set(Trouble::Nothing);
    allow(&play).1.unwrap();
    let calls = trouble::calls();
    assert!(calls > 5);
    for at in 0..calls {
        trouble::set(Trouble::StopAfter(at));
        let (mut folder, allowed) = allow(&play);
        trouble::set(Trouble::Nothing);
        // The last ones only clean up.
        assert_eq!(allowed.is_err(), at < calls - 2, "{at}");
        assert_eq!(folder.may_write(), allowed.is_ok());
        if allowed.is_err() {
            assert_eq!(folder.create(ROOT, b"New", false), Err(Error::ReadOnly));
            assert_eq!(folder.delete(Id(17)), Err(Error::ReadOnly));
        }
    }
    // Something else has the name of the folder for old versions.
    for make in [
        |path: &Path| symlink("../outside", path).unwrap(),
        |path: &Path| fs::write(path, "").unwrap(),
    ] {
        fs::remove_dir_all(play.shared().join(KEPT)).unwrap();
        make(&play.shared().join(KEPT));
        assert!(matches!(allow(&play).1, Err(NoWriting::NoKeeping)));
        fs::remove_file(play.shared().join(KEPT)).unwrap();
        fs::create_dir(play.shared().join(KEPT)).unwrap();
    }
    assert_eq!(files(&play.path.join("outside")).len(), 1);
}

/// Without [`DiskFolder::allow_writing`] nothing writes, and there is no such folder.
#[test]
fn a_shared_folder_is_read_only_at_first() {
    let play = Play::new(sample);
    fs::remove_dir_all(play.shared().join(KEPT)).unwrap();
    let mut folder = DiskFolder::open(&play.shared(), &[]).unwrap();
    let before = exactly(&play.shared());
    assert!(!folder.may_write());
    let letters = folder.look_up(ROOT, b"Letters").unwrap();
    let file = folder.look_up(letters, b"Text.txt").unwrap();
    let other = folder.look_up(letters, b"Other").unwrap();
    let read_only = Err(Error::ReadOnly);
    assert_eq!(folder.create(ROOT, b"New", true), Err(Error::ReadOnly));
    assert_eq!(folder.replace(file), Err(Error::ReadOnly));
    assert_eq!(folder.delete(file), read_only);
    assert_eq!(folder.put(file, ROOT, None), read_only);
    assert_eq!(folder.exchange(file, other), read_only);
    let change = with_finder(finder(b"APPLnew ", 1));
    assert_eq!(folder.change(file, &change), read_only);
    let open = folder.open_to_write(file, Part::Data);
    assert_eq!(open.err(), Some(Error::ReadOnly));
    let mut open = folder.open(file, Part::Data).unwrap();
    assert_eq!(open.write_at(0, b"a"), read_only);
    assert_eq!(open.set_len(0), read_only);
    assert!(exactly(&play.shared()) == before);
}

/// The owner changes a file just before each single call of a command. Whatever the
/// command does then, the owner's new version is in its place at the end: a guest never
/// puts something over it or takes it away unseen.
#[test]
fn an_owner_that_is_faster_at_any_moment_keeps_the_place() {
    let acts: [(&str, Owner); 2] = [
        ("writes", |file| fs::write(file, content(50, 900)).unwrap()),
        ("replaces", |file| {
            let new = file.with_file_name(".new");
            fs::write(&new, content(50, 1000)).unwrap();
            fs::rename(new, file).unwrap();
        }),
    ];
    let files_of_it = [("Letters/Text.txt", OLD), ("Letters/Other", OTHER)];
    let mut conflicts = 0;
    for Command { name, run } in COMMANDS {
        for (act_name, act) in acts {
            for (way, old) in files_of_it {
                let mut at = 0;
                loop {
                    let mut play = Play::new(sample);
                    let file = play.shared().join(way);
                    let place = file.clone();
                    let acts = move || {
                        // One command moves the whole folder.
                        if place.parent().unwrap().exists() {
                            act(&place);
                        }
                    };
                    trouble::owner_acts(at, Box::new(acts));
                    let result = run(&mut play);
                    if trouble::owner_waits() {
                        break;
                    }
                    let what = format!("{name}, {way}, the owner {act_name} at {at}: {result:?}");
                    if file.parent().unwrap().exists() {
                        assert!(file.exists(), "{what}");
                        assert_eq!(what_is_in(&file), What::Whole(50), "{what}");
                    }
                    // The owner has overwritten one version by their own hand: the old one,
                    // or the other one if the two have changed places already. The rest is
                    // in place or kept.
                    let by_hand = |number| {
                        number == old || *name == "exchange" && [OLD, OTHER].contains(&number)
                    };
                    let rest = [OLD, OLD_SECOND, OTHER].into_iter();
                    for number in rest.filter(|number| !by_hand(*number)) {
                        let is = |all: &BTreeMap<PathBuf, What>| {
                            all.values().any(|what| *what == What::Whole(number))
                        };
                        assert!(play.both().iter().any(is), "{number} is lost: {what}");
                    }
                    conflicts += usize::from(!play.notices.lock().unwrap().is_empty());
                    at += 1;
                }
                assert!(at > 0);
            }
        }
    }
    println!("{conflicts} times beside it");
    assert!(conflicts > 0);
}

/// Somebody cleans up what the guest has among the kept, just before each single call of
/// a command, and then the disk is full once. The owner's versions can be under those
/// names for a moment. They must not go.
#[test]
fn cleaning_up_at_any_moment_removes_nothing_of_the_owner() {
    let stamp = |path: &Path| {
        let data = fs::metadata(path).unwrap();
        (data.mode(), data.modified().unwrap())
    };
    fn passing(shared: &Path) -> Vec<PathBuf> {
        let mut all: Vec<_> = files(shared).into_keys().collect();
        all.retain(|path| is_kept(path) && path.to_str().unwrap().contains(" (from One, "));
        all.into_iter().map(|path| shared.join(path)).collect()
    }
    let mut written_again = 0;
    for Command { name, run } in COMMANDS {
        for full_after in [None, Some(0), Some(1), Some(2), Some(3), Some(4)] {
            let mut at = 0;
            loop {
                let mut play = Play::new(sample);
                let shared = play.shared();
                let text = shared.join("Letters/Text.txt");
                set_mode(&text, 0o640);
                let before = stamp(&text);
                let is_removed = Arc::new(AtomicBool::new(false));
                let removed = is_removed.clone();
                let acts = move || {
                    for path in passing(&shared) {
                        let owners = [OLD, OLD_SECOND, OTHER].map(What::Whole);
                        if owners.contains(&what_is_in(&path)) {
                            removed.store(true, Ordering::Relaxed);
                        }
                        fs::remove_file(path).unwrap();
                    }
                    if let Some(after) = full_after {
                        trouble::set(Trouble::FullAfter(after));
                    }
                };
                trouble::owner_acts(at, Box::new(acts));
                let result = run(&mut play);
                if trouble::owner_waits() {
                    break;
                }
                // Then the version has to be written, and there is no room for it.
                let is_too_much = full_after.is_some();
                let is_removed = is_removed.load(Ordering::Relaxed);
                written_again += usize::from(is_removed);
                // Its rights and its date are the old ones, also if it was written again.
                for (path, what) in &play.both()[1] {
                    let is_passing = path.to_str().unwrap().contains(" (from One, ");
                    if *what == What::Whole(OLD) && !is_passing {
                        assert_eq!(
                            stamp(&play.shared().join(path)),
                            before,
                            "{path:?} {name} at {at} {full_after:?} {is_removed}"
                        );
                    }
                }
                for number in [OLD, OLD_SECOND, OTHER] {
                    let is = |all: &BTreeMap<PathBuf, What>| {
                        all.values().any(|what| *what == What::Whole(number))
                    };
                    assert!(
                        play.both().iter().any(is) || is_removed && is_too_much,
                        "{number} is lost: {name} at {at}, full after {full_after:?}: {result:?}"
                    );
                }
                at += 1;
            }
        }
    }
    println!("{written_again} times written again");
    assert!(written_again > 5);
}

/// Folders among the kept that others can open are left alone, at each step of the way.
#[test]
fn old_versions_go_only_where_nobody_else_looks() {
    let modes = |play: &Play| {
        let mut all = BTreeMap::new();
        let mut folders = vec![play.shared().join(KEPT)];
        while let Some(folder) = folders.pop() {
            all.insert(
                folder.clone(),
                fs::metadata(&folder).unwrap().mode() & 0o777,
            );
            let inner = fs::read_dir(&folder)
                .unwrap()
                .map(|entry| entry.unwrap().path());
            folders.extend(inner.filter(|path| path.is_dir()));
        }
        all
    };
    for mode in [0o770, 0o750, 0o705, 0o701, 0o710] {
        let mut play = Play::new(sample);
        let id = play.id("Letters/Text.txt");
        play.write(id, Part::Data, &content(NEW, 100)).unwrap();
        let [letters, day] = {
            let old = modes(&play)
                .into_keys()
                .find(|path| path.ends_with("Letters"));
            let old = old.unwrap();
            [old.clone(), old.parent().unwrap().to_path_buf()]
        };
        for (at, folder) in [letters, day].into_iter().enumerate() {
            set_mode(&folder, mode);
            fs::write(
                play.shared().join("Letters/Text.txt"),
                content(40 + at as u32, 100),
            )
            .unwrap();
            play.write(id, Part::Data, &content(NEW, 100)).unwrap();
            let [_, kept] = play.both();
            let number = What::Whole(40 + at as u32);
            let path = kept
                .into_iter()
                .find(|(_, what)| *what == number)
                .unwrap()
                .0;
            assert!(
                !play.shared().join(path).starts_with(&folder),
                "{mode:o} {at}"
            );
        }
        // The one for all: nothing is written, and also not after a new start.
        set_mode(&play.shared().join(KEPT), mode);
        fs::write(play.shared().join("Letters/Text.txt"), content(50, 100)).unwrap();
        assert!(play.write(id, Part::Data, &content(NEW, 100)).is_err());
        assert_eq!(
            what_is_in(&play.shared().join("Letters/Text.txt")),
            What::Whole(50)
        );
        let mut again = DiskFolder::open(&play.shared(), &[]).unwrap();
        let result = again.allow_writing("One", None, Box::new(|_| {}));
        assert!(matches!(result, Err(NoWriting::NotPrivate)), "{mode:o}");
    }
}

/// A list of rights that new files get from their folder does not come to a file that had
/// none.
#[test]
fn a_folder_gives_no_new_rights_to_an_old_file() {
    use rustix::fs::{XattrFlags, getxattr, setxattr};
    let mut list = 2_u32.to_le_bytes().to_vec();
    let nobody = u32::MAX;
    for (kind, rights, who) in [
        (1_u16, 7_u16, nobody),
        (2, 7, 65534),
        (4, 7, nobody),
        (0x10, 7, nobody),
        (0x20, 0, nobody),
    ] {
        list.extend(kind.to_le_bytes());
        list.extend(rights.to_le_bytes());
        list.extend(who.to_le_bytes());
    }
    let is_possible = AtomicBool::new(true);
    let mut play = Play::new(|shared| {
        fs::write(shared.join("Note"), content(OLD, 100)).unwrap();
        fs::write(shared.join("Other"), content(OTHER, 100)).unwrap();
        set_mode(&shared.join("Note"), 0o660);
        set_mode(&shared.join("Other"), 0o660);
        let set = setxattr(
            shared,
            "system.posix_acl_default",
            &list,
            XattrFlags::empty(),
        );
        is_possible.store(set.is_ok(), Ordering::Relaxed);
    });
    if !is_possible.into_inner() {
        eprintln!("this disk has no such rights");
        return;
    }
    let note = play.id("Note");
    play.write(note, Part::Data, &content(NEW, 100)).unwrap();
    let other = play.id("Other");
    let other = play.folder.replace(other).unwrap();
    play.write(other, Part::Data, &content(NEW, 100)).unwrap();
    for name in ["Note", "Other"] {
        let path = play.shared().join(name);
        assert_eq!(what_is_in(&path), What::Whole(NEW));
        let has = getxattr(&path, RIGHTS_OF_PERSONS, &mut [0_u8; 100][..]);
        assert!(has.is_err(), "{name}");
        assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o660, "{name}");
    }
}

/// Whoever writes into an old version is told where it is, once, and nobody else.
#[test]
fn changes_of_old_versions_are_told_once() {
    let mut play = Play::new(sample);
    let path = play.shared().join("Letters/Text.txt");
    let append = |path: &Path| fs::OpenOptions::new().append(true).open(path).unwrap();
    let [mut first, mut deleted] = [append(&path), append(&play.shared().join("Letters/Other"))];
    let id = play.id("Letters/Text.txt");
    play.write(id, Part::Data, &content(NEW, 100)).unwrap();
    let other = play.id("Letters/Other");
    play.folder.delete(other).unwrap();
    for _ in 0..5 {
        play.folder.info(id).unwrap();
        thread::sleep(Duration::from_millis(2));
    }
    assert!(play.notices.lock().unwrap().is_empty());
    first.write_all(b"more").unwrap();
    deleted.write_all(b"more").unwrap();
    // The guest's own old version, which waits
    trouble::wait_for(Duration::from_secs(1000));
    let mut own = append(&path);
    play.write(id, Part::Data, &content(NEW + 1, 100)).unwrap();
    own.write_all(b"more").unwrap();
    trouble::wait_for(Duration::ZERO);
    for _ in 0..50 {
        play.folder.info(id).unwrap();
        thread::sleep(Duration::from_millis(2));
    }
    let mut told = vec![];
    for notice in play.notices.lock().unwrap().iter() {
        let Notice::OldChanged { kept } = notice else {
            panic!("{notice:?}")
        };
        let text = fs::read(play.shared().join(kept)).unwrap();
        assert!(text.ends_with(b"more"), "{kept:?}");
        told.push(kept.file_name().unwrap().to_str().unwrap().to_owned());
    }
    told.sort();
    assert_eq!(told, ["Other", "Text (from One, 3).txt", "Text.txt"]);
}

/// The owner deletes a file, and its resources stay behind. A new file with the same
/// name, or one that gets it, is not theirs.
#[test]
fn resources_without_a_file_do_not_come_to_a_new_one() {
    for renames in [false, true] {
        let mut play = Play::new(sample);
        let folder = play.id("Letters");
        let other = play.id("Letters/Other");
        fs::remove_file(play.shared().join("Letters/Text.txt")).unwrap();
        let name = b"Text.txt";
        let id = match renames {
            true => play.folder.put(other, folder, Some(name)).map(|()| other),
            false => play.folder.create(folder, name, false),
        };
        let id = id.unwrap();
        assert_eq!(play.read(id, Part::Resources), Ok(Vec::new()));
        assert_eq!(play.kept_numbers(), [OLD_SECOND]);
    }
}

/// Writes and saves, but leaves it open.
fn save(open: &mut Box<dyn OpenPart>, number: u32) -> Result<()> {
    open.set_len(0)?;
    open.write_at(0, &content(number, 600))?;
    open.flush()
}

/// SimpleText keeps the text open until the window closes.
#[test]
fn saving_is_enough_and_keeps_one_old_version() {
    let mut play = Play::new(sample);
    let file = play.shared().join("Letters/Text.txt");
    let second = play.shared().join("Letters/._Text.txt");
    let id = play.id("Letters/Text.txt");
    let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
    let number_of_file = |file: &Path| fs::metadata(file).unwrap().ino();
    let owners = number_of_file(&file);
    // Nothing is written, so nothing happens.
    open.flush().unwrap();
    assert_eq!(number_of_file(&file), owners);
    for number in NEW..NEW + 4 {
        open.set_len(0).unwrap();
        open.write_at(0, &content(number, 600)).unwrap();
        // The styles are closed at once, and wait for the text.
        let before = what_is_in(&file);
        play.write(id, Part::Resources, &content(number + 100, 500))
            .unwrap();
        let change = with_finder(finder(b"TEXTttxt", 3));
        play.folder.change(id, &change).unwrap();
        assert_eq!(what_is_in(&file), before);
        assert_ne!(what_is_in(&second), What::Whole(number + 100));
        assert_eq!(
            play.read(id, Part::Resources),
            Ok(content(number + 100, 500))
        );
        open.flush().unwrap();
        assert_eq!(what_is_in(&file), What::Whole(number));
        assert_eq!(what_is_in(&second), What::Whole(number + 100));
        assert_eq!(play.kept_numbers(), [OLD, OLD_SECOND]);
        assert_eq!(read_all(&mut *open), Ok(content(number, 600)));
        let saved = number_of_file(&file);
        open.flush().unwrap();
        assert_eq!(number_of_file(&file), saved);
    }
    // What follows a save does not touch what is in place.
    let number = NEW + 3;
    open.write_at(0, b"not saved").unwrap();
    assert_eq!(what_is_in(&file), What::Whole(number));
    drop(open);
    assert_eq!(what_is_in(&file), What::Whole(number));
    assert_eq!(play.type_of(id), *b"TEXTttxt");
    assert_eq!(play.notices.lock().unwrap().len(), 0);
}

/// What was closed counts, also if the guest is gone before the other part is.
#[test]
fn a_closed_part_does_not_wait_forever() {
    let mut play = Play::new(sample);
    let id = play.id("Letters/Text.txt");
    let mut open = play.folder.open_to_write(id, Part::Resources).unwrap();
    open.write_at(0, b"half").unwrap();
    play.write(id, Part::Data, &content(NEW, 600)).unwrap();
    let file = play.shared().join("Letters/Text.txt");
    assert_eq!(what_is_in(&file), What::Whole(OLD));
    drop(open);
    assert_eq!(what_is_in(&file), What::Whole(NEW));
    let second = play.shared().join("Letters/._Text.txt");
    assert_eq!(what_is_in(&second), What::Whole(OLD_SECOND));
}

#[test]
fn a_change_between_two_saves_is_a_conflict() {
    let acts: [(&str, Owner); 4] = [
        ("writes", |file| fs::write(file, content(50, 900)).unwrap()),
        ("writes less", |file| {
            fs::write(file, content(50, 9)).unwrap()
        }),
        ("replaces", |file| {
            let new = file.with_file_name(".new");
            fs::write(&new, content(50, 600)).unwrap();
            fs::rename(new, file).unwrap();
        }),
        ("deletes", |file| fs::remove_file(file).unwrap()),
    ];
    for (name, act) in acts {
        for looks in [false, true] {
            let mut play = Play::new(sample);
            let letters = play.shared().join("Letters");
            let id = play.id("Letters/Text.txt");
            let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
            save(&mut open, NEW).unwrap();
            act(&letters.join("Text.txt"));
            let owners = files(&letters);
            for number in [NEW + 1, NEW + 2, NEW + 3] {
                if looks {
                    let _ = play.find("Letters/Text.txt");
                }
                open.set_len(0).unwrap();
                open.write_at(0, &content(number, 600)).unwrap();
                // By its name, as SimpleText opens it each time
                let id = play.find("Letters/Text.txt");
                let has_styles = id.is_ok();
                if let Ok(id) = id {
                    play.write(id, Part::Resources, &content(number + 100, 500))
                        .unwrap();
                }
                open.flush().unwrap();
                let mut all = files(&letters);
                let mut guests = |name: &str| all.remove(Path::new(name));
                let what = format!("the owner {name}, {looks}, {number}");
                let is_new = Some(What::Whole(number));
                assert_eq!(guests("Text (from One).txt"), is_new, "{what}");
                let styles = if has_styles { number + 100 } else { OLD_SECOND };
                let is_new = Some(What::Whole(styles));
                assert_eq!(guests("._Text (from One).txt"), is_new, "{what}");
                assert_eq!(all, owners, "{what}");
                assert_eq!(play.kept_numbers(), [OLD], "{what}");
            }
            open.finish().unwrap();
            assert_eq!(play.notices.lock().unwrap().len(), 1, "{name}");
        }
    }
}

/// Only the resources are in conflict, again and again.
#[test]
fn lost_resources_are_kept_once() {
    let mut play = Play::new(sample);
    let id = play.id("Letters/Text.txt");
    let mut open = play.folder.open_to_write(id, Part::Resources).unwrap();
    save(&mut open, NEW).unwrap();
    let second = play.shared().join("Letters/._Text.txt");
    fs::write(&second, self::second(60, 700)).unwrap();
    for number in [NEW + 1, NEW + 2, NEW + 3] {
        save(&mut open, number).unwrap();
        assert_eq!(read_all(&mut *open), Ok(content(number, 600)));
        assert_eq!(what_is_in(&second), What::Whole(60));
        assert_eq!(play.kept_numbers(), [OLD_SECOND, number]);
    }
    assert_eq!(play.notices.lock().unwrap().len(), 1);
}

/// A program that goes on with a file which it has deleted does not bring it back.
#[test]
fn a_deleted_file_does_not_come_back() {
    let mut play = Play::new(sample);
    let id = play.id("Letters/Text.txt");
    let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
    save(&mut open, NEW).unwrap();
    play.folder.delete(id).unwrap();
    assert_eq!(save(&mut open, NEW + 1), Err(Error::NotFound));
    assert_eq!(play.find("Letters/Text.txt"), Err(Error::NotFound));
}

/// The owner changes a file that the guest is writing, and hides it: the same length and
/// the old time. Then the guest renames it. The change still counts.
#[test]
fn a_hidden_change_before_a_rename_is_noticed() {
    let mut play = Play::new(|_| ());
    let id = play.folder.create(ROOT, b"Text", false).unwrap();
    play.write(id, Part::Data, &content(NEW, 600)).unwrap();
    let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
    open.set_len(0).unwrap();
    open.write_at(0, &content(NEW + 1, 600)).unwrap();
    let file = play.shared().join("Text");
    let old = fs::metadata(&file).unwrap().modified().unwrap();
    fs::write(&file, content(50, 600)).unwrap();
    let there = File::options().write(true).open(&file).unwrap();
    there.set_modified(old).unwrap();
    play.folder.put(id, ROOT, Some(b"New")).unwrap();
    open.finish().unwrap();
    let is = |name: &str| what_is_in(&play.shared().join(name));
    assert_eq!(is("New"), What::Whole(50));
    assert_eq!(is("New (from One)"), What::Whole(NEW + 1));
}

/// After a save that failed, the program goes on, and saves again. Old and new content
/// never get mixed.
#[test]
fn a_failed_save_can_be_tried_again() {
    let expected = |number| {
        let mut all = content(number, 600);
        all[100..110].fill(7);
        all
    };
    let (mut failed, mut saved, mut doubtful) = (0, 0, 0);
    for at in 0.. {
        let mut play = Play::new(sample);
        let id = play.id("Letters/Text.txt");
        let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
        save(&mut open, NEW).unwrap();
        open.set_len(0).unwrap();
        open.write_at(0, &content(NEW + 1, 600)).unwrap();
        trouble::set(Trouble::FullAfter(at));
        let result = open.flush();
        let came = trouble::came();
        trouble::set(Trouble::Nothing);
        assert!(result.is_ok() || came);
        failed += usize::from(result.is_err());
        open.write_at(100, &[7; 10]).unwrap();
        assert_eq!(read_all(&mut *open), Ok(expected(NEW + 1)), "{at}");
        let again = open.flush();
        drop(open);
        let letters = play.shared().join("Letters");
        let mut all = vec![fs::read(letters.join("Text.txt")).unwrap()];
        all.extend(fs::read(letters.join("Text (from One).txt")));
        if again.is_ok() {
            saved += 1;
            assert!(all.contains(&expected(NEW + 1)), "{at}");
        } else {
            doubtful += 1;
        }
        let whole = [content(NEW, 600), content(NEW + 1, 600), expected(NEW + 1)];
        assert!(all.iter().all(|one| whole.contains(one)), "{at}");
        assert!(play.kept_numbers().contains(&OLD), "{at}");
        if !came {
            break;
        }
    }
    println!("{failed} failed, {saved} worked then");
    assert!(failed > 3 && saved > 3);
    // If the disk could not take the content, no second try may say that it has.
    assert_eq!(doubtful, 1);
}

/// The owner adds resources after the guest has opened them. To the guest they are still
/// empty, but emptying them has to work.
#[test]
fn resources_that_came_later_are_emptied_too() {
    let mut play = Play::new(sample);
    let id = play.id("Letters/Other");
    let mut open = play.folder.open_to_write(id, Part::Resources).unwrap();
    let second = play.shared().join("Letters/._Other");
    fs::write(&second, self::second(60, 700)).unwrap();
    open.set_len(0).unwrap();
    open.write_at(0, &content(NEW, 100)).unwrap();
    open.finish().unwrap();
    assert_eq!(what_is_in(&second), What::Whole(NEW));
    assert_eq!(play.kept_numbers(), [60]);
}

fn with_date(modified: SystemTime) -> Change {
    Change {
        modified: Some(modified),
        ..Change::default()
    }
}

/// Seconds after 1970 that no file here has by itself
fn date(seconds: u64) -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000 + seconds)
}

/// The owner writes into the same file, with the same length.
fn write_into(path: &Path, content: &[u8]) {
    use std::os::unix::fs::FileExt;
    let file = File::options().write(true).open(path).unwrap();
    file.write_all_at(content, 0).unwrap();
}

/// A new time hides that somebody has changed the file a moment before. So after that
/// nothing removes it for good, whatever the guest does next.
#[test]
fn a_date_hides_no_change() {
    let ways: [fn(&mut Play, Id); 5] = [
        |play, id| play.folder.delete(id).unwrap(),
        |play, id| assert!(play.folder.replace(id).is_ok()),
        |play, id| play.write(id, Part::Data, &content(NEW, 300)).unwrap(),
        |play, id| {
            play.folder.put(id, ROOT, Some(b"New")).unwrap();
            play.folder.delete(id).unwrap();
        },
        |play, id| {
            play.folder.put(id, ROOT, Some(b"New")).unwrap();
            play.folder.change(id, &with_date(date(2))).unwrap();
            play.folder.delete(id).unwrap();
        },
    ];
    for (number, way) in ways.iter().enumerate() {
        let mut moments = 0;
        for at in 0.. {
            let mut play = Play::new(|_| ());
            let id = play.folder.create(ROOT, b"Note", false).unwrap();
            play.write(id, Part::Data, &content(60, 300)).unwrap();
            let path = play.shared().join("Note");
            trouble::owner_acts(at, Box::new(move || write_into(&path, &content(61, 300))));
            play.folder.change(id, &with_date(date(1))).unwrap();
            if trouble::owner_waits() {
                break;
            }
            moments += 1;
            way(&mut play, id);
            let [place, kept] = play.both();
            let mut all = place.values().chain(kept.values());
            let is_there = all.any(|what| *what == What::Whole(61));
            assert!(is_there, "way {number} at {at}: {place:?}, {kept:?}");
        }
        assert!(moments > 0);
    }
}

/// A program sets a date between two saves. That is no conflict with the owner.
#[test]
fn dates_between_saves_are_no_conflict() {
    let mut play = Play::new(sample);
    let id = play.id("Letters/Text.txt");
    let path = play.shared().join("Letters/Text.txt");
    let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
    for number in 0..3 {
        save(&mut open, NEW + number).unwrap();
        play.folder
            .change(id, &with_date(date(number.into())))
            .unwrap();
        let now = fs::metadata(&path).unwrap().modified().unwrap();
        assert_eq!(now, date(number.into()));
        assert_eq!(what_is_in(&path), What::Whole(NEW + number));
    }
    assert!(play.notices.lock().unwrap().is_empty());
    assert!(play.kept_numbers().contains(&OLD));
}

/// The date of an owner's file stays, and nobody hears an error. What the guest has
/// saved gets one, also twice.
#[test]
fn dates_of_the_owners_files_stay() {
    let mut play = Play::new(|shared| {
        for name in ["Photo", "Run me"] {
            fs::write(shared.join(name), content(OLD, 500)).unwrap();
        }
        set_mode(&shared.join("Run me"), 0o755);
    });
    let modified = |play: &Play, name: &str| {
        let metadata = fs::metadata(play.shared().join(name)).unwrap();
        metadata.modified().unwrap()
    };
    for name in ["Photo", "Run me"] {
        let before = modified(&play, name);
        let id = play.id(name);
        assert_eq!(play.folder.change(id, &with_date(date(1))), Ok(()));
        assert_eq!(modified(&play, name), before);
        assert_eq!(play.folder.info(id).unwrap().modified, before);
    }
    let id = play.id("Photo");
    play.write(id, Part::Data, &content(NEW, 500)).unwrap();
    for seconds in [2, 3] {
        play.folder.change(id, &with_date(date(seconds))).unwrap();
        assert_eq!(modified(&play, "Photo"), date(seconds));
    }
    // It is the owner's again after a change.
    fs::write(play.shared().join("Photo"), content(OLD + 1, 400)).unwrap();
    let before = modified(&play, "Photo");
    play.folder.change(id, &with_date(date(4))).unwrap();
    assert_eq!(modified(&play, "Photo"), before);
}

/// Somebody looks for lost resources among the kept files and writes into them, while
/// the guest goes on to save.
#[test]
fn lost_resources_that_somebody_changed_stay() {
    let mut moments = 0;
    // Three calls make the file whole. Before that it is only something unfinished.
    for at in 3.. {
        let mut play = Play::new(sample);
        let id = play.id("Letters/Text.txt");
        let mut open = play.folder.open_to_write(id, Part::Resources).unwrap();
        open.set_len(0).unwrap();
        open.write_at(0, &content(NEW, 600)).unwrap();
        let second = play.shared().join("Letters/._Text.txt");
        fs::write(&second, self::second(60, 700)).unwrap();
        let kept = play.shared().join(KEPT);
        trouble::owner_acts(
            at,
            Box::new(move || {
                let is_it = |path: &PathBuf| what_is_in(&kept.join(path)) == What::Whole(NEW);
                let all = files(&kept).into_keys();
                for path in all.filter(is_it) {
                    let path = kept.join(path);
                    let bytes = fs::read(&path).unwrap();
                    let start = bytes.len() - 600;
                    let new = [&bytes[..start], &content(61, 600)].concat();
                    write_into(&path, &new);
                }
            }),
        );
        let _ = open.flush();
        let is_over = trouble::owner_waits();
        let was_there = play.kept_numbers().contains(&61);
        let _ = save(&mut open, NEW + 1);
        let _ = save(&mut open, NEW + 2);
        drop(open);
        if was_there {
            moments += 1;
            let [place, kept] = play.both();
            let mut all = place.values().chain(kept.values());
            let is_there = all.any(|what| *what == What::Whole(61));
            assert!(is_there, "{at}: {place:?}, {kept:?}");
        }
        if is_over {
            break;
        }
    }
    assert!(moments > 0);
}

/// The folders on the way to a kept file count, and have the limits of all new things.
#[test]
fn folders_of_kept_files_have_limits() {
    let deep = "F/1/2/3/4/5/6/7/8/9";
    let make = |shared: &Path| {
        fs::create_dir_all(shared.join(deep)).unwrap();
        fs::write(shared.join(deep).join("x"), "owner").unwrap();
    };
    let folders = |play: &Play| count_folders(&play.shared().join(KEPT));
    for (limits, most) in [
        (Limits { kept: 0, ..LIMITS }, 0),
        (
            Limits {
                free: u64::MAX / 2,
                ..LIMITS
            },
            0,
        ),
        (
            Limits {
                created: 0,
                ..LIMITS
            },
            0,
        ),
        (
            Limits {
                created: 40,
                ..LIMITS
            },
            40,
        ),
        (
            Limits {
                kept: cost(0) * 50,
                ..LIMITS
            },
            50,
        ),
    ] {
        let mut play = Play::with(limits, make);
        let x = play.id(&format!("{deep}/x"));
        let f = play.id("F");
        let before = folders(&play);
        for round in 0..20 {
            // Each time, the way has a new name.
            let name = format!("F{round}");
            play.folder.put(f, ROOT, Some(name.as_bytes())).unwrap();
            let mut open = play.folder.open_to_write(x, Part::Data).unwrap();
            let _ = open.write_at(0, b"y");
        }
        let made = folders(&play) - before;
        assert!(made <= most, "{limits:?}: {made}");
        assert!(made >= most / 2, "{limits:?}: {made}");
        let path = play.shared().join(format!("F19{}/x", &deep[1..]));
        assert_eq!(fs::read(path).unwrap(), b"owner");
    }
}

/// What a guest never closes stays, so it counts as one more.
#[test]
fn unfinished_files_count_as_new() {
    let limits = Limits {
        created: 20,
        ..LIMITS
    };
    let mut play = Play::with(limits, |_| ());
    let id = play.folder.create(ROOT, b"x", false).unwrap();
    // One that comes to its place takes that of the one before, and is not one more.
    for number in 0..50 {
        play.write(id, Part::Data, &content(number, 50)).unwrap();
    }
    let mut result = Ok(());
    for _ in 0..50 {
        let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
        result = open.write_at(0, b"y");
    }
    assert_eq!(result, Err(Error::Full));
    let [_, kept] = play.both();
    assert!((10..20).contains(&kept.len()), "{}", kept.len());
    assert_eq!(play.read(id, Part::Data), Ok(content(49, 50)));
}

/// Something of the owner has the number of something that the guest has made.
#[test]
fn a_number_that_comes_again_is_not_the_guests() {
    let mut play = Play::new(|shared| {
        fs::write(shared.join("mine"), content(OLD, 100)).unwrap();
        fs::write(shared.join("other"), content(OTHER, 100)).unwrap();
    });
    // What was noted for a folder that is gone
    for (name, knows) in [("mine", false), ("other", true)] {
        let metadata = fs::symlink_metadata(play.shared().join(name)).unwrap();
        let identity = Identity {
            device: metadata.dev(),
            number: metadata.ino(),
            created: metadata.created().ok().filter(|_| knows),
        };
        let own = Own {
            found: Found {
                is_folder: true,
                identity,
            },
            stamp: None,
            may_go: true,
        };
        let mut disk = play.folder.disk();
        let writing = disk.writing.as_mut().unwrap();
        writing.own.insert(key(&identity), own);
        drop(disk);
        let id = play.id(name);
        play.folder.delete(id).unwrap();
    }
    assert_eq!(play.kept_numbers(), [OLD, OTHER]);
}

/// On a disk that does not say when something was made, nothing is ever removed, and
/// everything else works as always.
#[test]
fn without_times_of_making_everything_is_kept() {
    trouble::know_no_birth(true);
    let mut play = Play::new(sample);
    let id = play.id("Letters/Text.txt");
    let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
    for number in 0..3 {
        save(&mut open, NEW + number).unwrap();
    }
    drop(open);
    play.folder.change(id, &with_date(date(1))).unwrap();
    let path = play.shared().join("Letters/Text.txt");
    assert_eq!(fs::metadata(path).unwrap().modified().unwrap(), date(1));
    let folder = play.folder.create(ROOT, b"New", true).unwrap();
    play.folder.delete(folder).unwrap();
    play.folder.delete(id).unwrap();
    let kept = play.kept_numbers();
    for number in [OLD, NEW, NEW + 1, NEW + 2] {
        assert!(kept.contains(&number), "{kept:?}");
    }
    assert!(
        self::kept(&play).iter().any(|name| name.ends_with("New")) || {
            // `kept` shows files only.
            let kept = play.shared().join(KEPT);
            let day = fs::read_dir(kept).unwrap().next().unwrap().unwrap();
            day.path().join("New").is_dir()
        }
    );
    assert!(play.notices.lock().unwrap().is_empty());
    trouble::know_no_birth(false);
}

#[test]
fn endings_of_programs_are_known() {
    for name in [
        "a.flatpak",
        "a.msix",
        "a.js",
        "a.MSIXBUNDLE",
        "a.appx",
        "a.chm",
        "a.settingcontent-ms",
        "a.pyc",
        "a.kdelnk",
        "a.xpi",
    ] {
        assert!(starts(OsStr::new(name)), "{name}");
    }
    // Old Macs exchange these, and they start nothing.
    for name in [
        "a.dmg", "a.img", "a.smi", "a.sit", "a.bin", "a.hqx", "js", "a.json",
    ] {
        assert!(!starts(OsStr::new(name)), "{name}");
    }
}

#[cfg(target_os = "linux")]
const MOUNTER: &str = "VBLUB_SHARE_MOUNTER";

/// Another folder and another file of the same disk are mounted in the shared one. The
/// guest sees neither. Only a process with a world of its own can mount something, so
/// this test starts itself there.
#[test]
#[cfg(target_os = "linux")]
fn a_mount_from_the_same_disk_is_not_a_part_of_it() {
    if env::var_os(MOUNTER).is_none() {
        let mut trial = process::Command::new("unshare");
        let can = trial.args(["-Urm", "true"]).output();
        if !can.is_ok_and(|output| output.status.success()) {
            println!("not tried: this computer lets nobody mount");
            return;
        }
        let name = "disk::writing::tests::a_mount_from_the_same_disk_is_not_a_part_of_it";
        let output = process::Command::new("unshare")
            .arg("-Urm")
            .arg(env::current_exe().unwrap())
            .args(["--exact", name, "--nocapture"])
            .env(MOUNTER, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        let error = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "{text}{error}");
        assert!(text.contains("it was mounted"), "{text}{error}");
        return;
    }
    let mount = |from: &Path, to: &Path| {
        let mut command = process::Command::new("mount");
        let status = command.arg("--bind").arg(from).arg(to).status();
        assert!(status.unwrap().success());
    };
    let mut play = Play::new(|shared| {
        fs::create_dir_all(shared.join("Folder/Later")).unwrap();
        for name in ["Mounted", "Folder/Mounted"] {
            fs::create_dir(shared.join(name)).unwrap();
            mount(&shared.join("../outside"), &shared.join(name));
        }
        for name in ["One", "Plain", "Late"] {
            fs::write(shared.join(name), content(OLD, 100)).unwrap();
        }
        mount(&shared.join("../outside/file"), &shared.join("One"));
    });
    println!("it was mounted");
    for name in ["Mounted", "Folder/Mounted", "One"] {
        assert_eq!(play.find(name), Err(Error::NotFound), "{name}");
    }
    let plain = play.id("Plain");
    assert_eq!(play.read(plain, Part::Data), Ok(content(OLD, 100)));

    // The guest knows these already when they are covered.
    let (late, later) = (play.id("Late"), play.id("Folder/Later"));
    let mut open = play.folder.open_to_write(late, Part::Data).unwrap();
    let shared = play.shared();
    mount(&shared.join("../outside/file"), &shared.join("Late"));
    mount(&shared.join("../outside"), &shared.join("Folder/Later"));
    let date = with_date(date(1));
    assert!(play.read(late, Part::Data).is_err());
    assert!(play.folder.change(late, &date).is_err());
    assert!(save(&mut open, NEW).is_err());
    drop(open);
    assert!(play.folder.delete(late).is_err());
    assert!(play.folder.list(later).is_err());
    assert!(play.folder.create(later, b"New", false).is_err());
    assert!(play.folder.put(plain, later, None).is_err());

    // Also if what is mounted is the same once more
    let (twice, folder) = (
        play.folder.create(ROOT, b"Twice", false).unwrap(),
        play.id("Folder"),
    );
    for name in ["Twice", "Folder"] {
        mount(&shared.join(name), &shared.join(name));
    }
    assert!(play.folder.info(twice).is_err());
    assert!(play.folder.create(folder, b"New", false).is_err());

    // Beside a file, and in the way to the kept ones
    fs::write(shared.join("._Plain"), second(60, 100)).unwrap();
    fs::write(shared.join("../outside/second"), second(61, 100)).unwrap();
    mount(&shared.join("../outside/second"), &shared.join("._Plain"));
    assert!(play.read(plain, Part::Resources).is_err());
    play.folder.create(ROOT, b"Mine", false).unwrap();
    mount(&shared.join("../outside"), &shared.join(KEPT));
    assert!(play.write(plain, Part::Data, &content(NEW, 100)).is_err());

    let outside = files(&play.path.join("outside"));
    assert_eq!(outside.len(), 2, "{outside:?}");
    assert_eq!(what_is_in(&play.path.join("outside/file")), What::Whole(1));
}

/// Commands of a session as a guest sends them, most of them with names and numbers that
/// it has seen, and some with wrong ones, while the owner swaps a folder for a link that
/// leads outside. Whatever comes, nothing outside changes, and no content of the owner
/// is gone.
#[test]
fn random_sessions_stay_inside() {
    let names: [&[u8]; 20] = [
        b"a",
        b"A",
        b"Text.txt",
        b"Sub",
        b"Inner",
        b"b",
        b"New",
        b"New folder",
        b"..",
        b".hidden",
        b".vblub-kept",
        b"._a",
        b"x.desktop",
        b"x.command.",
        b"Icon\r",
        b"a/b",
        b"\x01",
        b"\xff\xfe",
        b"Network Trash Folder",
        b"0123456789012345678901234567890",
    ];
    let text = |out: &mut Vec<u8>, text: &[u8]| {
        out.push(text.len() as u8);
        out.extend(text);
    };
    let exactly_there = |path: &Path| -> Vec<_> {
        let one = |name: PathBuf| {
            let there = fs::metadata(path.join(&name)).unwrap();
            let bytes = fs::read(path.join(&name)).unwrap();
            (name, bytes, there.modified().unwrap(), there.mode())
        };
        files(path).into_keys().map(one).collect()
    };
    let (mut good, mut all, mut by_command) = (0, 0, BTreeMap::new());
    for seed in 1..=14 {
        let mut play = Play::new(|shared| {
            fs::create_dir_all(shared.join("Sub/Inner")).unwrap();
            let names = ["a", "Text.txt", "Sub/a", "Sub/Inner/b", ".hidden", "t.sh"];
            for (at, name) in names.iter().enumerate() {
                fs::write(shared.join(name), content(1000 + at as u32, 400)).unwrap();
            }
            fs::write(shared.join("._a"), second(1100, 300)).unwrap();
            symlink("../outside", shared.join("Link")).unwrap();
            symlink("../outside/file", shared.join("File link")).unwrap();
            let outside = shared.join("../outside");
            fs::create_dir(outside.join("Inner")).unwrap();
            fs::write(outside.join("a"), content(2, 100)).unwrap();
            fs::write(outside.join("Inner/b"), content(3, 100)).unwrap();
        });
        let outside = play.path.join("outside");
        let before = exactly_there(&outside);
        let is_over = Arc::new(AtomicBool::new(false));
        let (over, shared) = (is_over.clone(), play.shared());
        let owner = thread::spawn(move || {
            // The guest can give the name to a file of the owner at any moment. So this
            // never replaces or removes one, or the test itself would have lost it.
            let rename = |from: &Path, to: &Path| {
                use rustix::fs::{CWD, RenameFlags, renameat_with};
                renameat_with(CWD, from, CWD, to, RenameFlags::NOREPLACE)
            };
            let (sub, away) = (shared.join("Sub"), shared.join(".away"));
            for round in 0.. {
                if over.load(Ordering::Relaxed) {
                    break;
                }
                if rename(&sub, &away).is_ok() {
                    let is_linked = symlink("../outside", &sub).is_ok();
                    thread::yield_now();
                    let link = shared.join(format!(".link {round}"));
                    if is_linked && rename(&sub, &link).is_ok() {
                        if fs::symlink_metadata(&link).unwrap().is_symlink() {
                            fs::remove_file(&link).unwrap();
                        } else {
                            println!("a file came in place of the link");
                        }
                    }
                }
                let _ = rename(&away, &sub);
                thread::sleep(Duration::from_micros(1000));
            }
        });
        let mut random = Random(u32::wrapping_mul(seed, 0x9e37_79b9) | 1);
        let mut session = Session::default();
        // What the guest has seen: the open forks, and numbers with their names
        let mut forks: Vec<u16> = Vec::new();
        let mut seen: Vec<(u32, u32, Vec<u8>)> = Vec::new();
        for round in 0..1500 {
            if !session.is_logged_in() || random.below(300) == 0 {
                let mut login = vec![18];
                text(&mut login, b"AFP2.2");
                text(&mut login, b"No User Authent");
                let _ = session.answer(&mut play.folder, &login);
                let mut volume = vec![24, 0, 0, 32];
                text(&mut volume, b"Shared");
                let _ = session.answer(&mut play.folder, &volume);
                forks.clear();
            }
            if round % 10 == 0 {
                let (files, folders) = Story::seen(&mut play);
                let ids = files.into_iter().chain(folders);
                let info = ids.filter_map(|id| play.folder.info(id).ok());
                seen = info
                    .map(|info| (info.parent.0, info.id.0, info.name))
                    .collect();
            }
            // The folder and the name of something that is there, or of something new
            let is_wild = random.below(8) == 0;
            let place = |random: &mut Random, is_new: bool| -> (u32, Vec<u8>) {
                let one = random.one_of(&seen).unwrap_or((2, 17, b"a".to_vec()));
                let name = random.one_of(&names).unwrap().to_vec();
                match (is_wild, is_new) {
                    (true, _) => (1 + random.below(40) as u32, name),
                    (false, true) => (one.0.max(2), name),
                    (false, false) => (one.0, one.2),
                }
            };
            let path = |out: &mut Vec<u8>, name: &[u8]| {
                out.push(2);
                text(out, name);
            };
            let commands = [
                4, 6, 7, 7, 8, 9, 10, 11, 14, 23, 23, 26, 26, 26, 26, 27, 28, 29, 30, 30, 31, 33,
                33, 33, 34, 35, 42,
            ];
            let command: u8 = commands[random.below(commands.len())];
            let fork = random.one_of(&forks).filter(|_| !is_wild);
            let fork = fork.unwrap_or(1 + random.below(20) as u16);
            // Both halves of a file count as one or the other for some commands.
            let flag = [0, 0x80][usize::from(matches!(command, 7 | 26) && random.below(3) == 0)];
            let mut request = vec![command, flag];
            let is_new = matches!(command, 6 | 7);
            let (folder, name) = place(&mut random, is_new);
            let count = random.below(600) as u32;
            let offset = [0, 5, 300, if is_wild { 0xffff_fff8 } else { 70_000 }][random.below(4)];
            match command {
                10 => request.extend([0, 1]),
                4 | 11 | 14 | 27 | 31 | 33 => {
                    request.extend(fork.to_be_bytes());
                    match command {
                        14 => request.extend([2, 0]),
                        27 => {
                            request.extend([offset, count].map(u32::to_be_bytes).concat());
                            request.extend([0, 0]);
                        }
                        31 => {
                            request.extend([[2, 0], [4, 0]][random.below(2)]);
                            request.extend(offset.to_be_bytes());
                        }
                        33 => {
                            request.extend([offset, count].map(u32::to_be_bytes).concat());
                            request.resize(request.len() + count as usize, 0x5a);
                        }
                        _ => {}
                    }
                }
                _ => {
                    request.extend([0, 1]);
                    request.extend(folder.to_be_bytes());
                    let (other, new) = (place(&mut random, false), place(&mut random, true));
                    match command {
                        9 => {
                            request.extend([7, 0xff, 0x0f, 0xff, 0, 50, 0, 1, 16, 0]);
                            // What is in a folder, by its number alone
                            path(&mut request, if is_wild { &name } else { b"" });
                        }
                        23 | 42 => {
                            request.extend(other.0.to_be_bytes());
                            path(&mut request, &name);
                            if command == 42 {
                                path(&mut request, &other.1);
                            } else {
                                path(&mut request, b"");
                                path(&mut request, &new.1);
                            }
                        }
                        26 => {
                            request.extend([0, 0, 0, [1, 2, 3, 3][random.below(4)]]);
                            path(&mut request, &name);
                        }
                        28 => {
                            path(&mut request, &name);
                            path(&mut request, &new.1);
                        }
                        29 | 30 | 35 => {
                            // Three dates, the last one of the backup, and the icon
                            request.extend([0, 0x2c]);
                            path(&mut request, &name);
                            if request.len() % 2 == 1 {
                                request.push(0);
                            }
                            request.extend([random.below(120) as u8; 40]);
                        }
                        34 => {
                            request.extend([7, 0xff, 0x0f, 0xff]);
                            path(&mut request, &name);
                        }
                        _ => path(&mut request, &name),
                    }
                }
            }
            if random.below(20) == 0 {
                let at = random.below(request.len());
                request[at] = random.below(256) as u8;
            }
            if random.below(50) == 0 {
                request.truncate(random.below(request.len()));
            }
            let answer = session.answer(&mut play.folder, &request);
            all += 1;
            let sums = by_command.entry(command).or_insert((0, 0));
            sums.1 += 1;
            if let Ok(answer) = answer {
                good += 1;
                sums.0 += 1;
                match (command, answer.get(2..4)) {
                    (26, Some(fork)) => forks.push(u16::from_be_bytes([fork[0], fork[1]])),
                    (4, _) => forks.retain(|one| *one != fork),
                    _ => {}
                }
            }
        }
        is_over.store(true, Ordering::Relaxed);
        owner.join().unwrap();
        drop(session);
        assert!(exactly_there(&outside) == before, "seed {seed}");
        let shared = play.shared();
        let whole = files(&shared);
        let bytes: BTreeSet<_> = whole
            .keys()
            .map(|at| fs::read(shared.join(at)).unwrap())
            .collect();
        for at in 0..6 {
            assert!(
                bytes.contains(&content(1000 + at, 400)),
                "{at}, seed {seed}"
            );
        }
        assert!(bytes.contains(&second(1100, 300)), "seed {seed}");
        for path in whole.keys().filter(|path| *path != Path::new("t.sh")) {
            let mode = fs::metadata(shared.join(path)).unwrap().mode();
            assert_eq!(mode & 0o7111, 0, "{path:?}, seed {seed}");
            assert!(!starts(path.file_name().unwrap()), "{path:?}, seed {seed}");
        }
    }
    println!("{good} of {all} commands worked: {by_command:?}");
    assert!(good > all / 3);
}

/// All proof that nobody has changed a file lies in its two times. A disk that does not
/// tell them exactly, or not at once, is only read.
#[test]
fn a_disk_without_exact_times_stays_read_only() {
    use trouble::Disk;
    let play = Play::new(sample);
    for (disk, is_good) in [
        (Disk::Good, true),
        (Disk::Fat, false),
        (Disk::Rough, false),
        (Disk::OneTime, false),
        (Disk::Seconds, false),
        (Disk::Network, false),
    ] {
        let mut folder = DiskFolder::open(&play.shared(), &[]).unwrap();
        trouble::be_on(disk);
        let allowed = folder
            .disk()
            .allow_writing("One", LIMITS, None, Box::new(|_| ()));
        trouble::be_on(Disk::Good);
        assert_eq!(allowed.is_ok(), is_good, "{disk:?}");
        assert_eq!(folder.may_write(), is_good, "{disk:?}");
        if !is_good {
            assert!(matches!(allowed, Err(NoWriting::Unsafe)), "{allowed:?}");
            let letters = folder.look_up(ROOT, b"Letters").unwrap();
            assert!(folder.look_up(letters, b"Text.txt").is_ok());
        }
    }
}

/// The owner puts the folder for old versions into the trash, or only the one of the day,
/// while the guest has a file open. Then no old version may follow it there: it would be
/// gone when somebody empties the trash.
#[test]
fn no_old_version_goes_out_with_the_kept_folder() {
    type Way = fn(&mut Play, Id, &mut Box<dyn OpenPart>) -> Result<()>;
    let ways: [(&str, Way); 4] = [
        ("save", |_, _, open| open.flush()),
        ("delete", |play, _, _| {
            let id = play.id("Letters/Other");
            play.folder.delete(id)
        }),
        ("replace", |play, _, _| {
            let id = play.id("Letters/Other");
            play.folder.replace(id).map(|_| ())
        }),
        ("exchange", |play, _, _| {
            fs::write(play.shared().join("Plain"), content(61, 90)).unwrap();
            let (one, other) = (play.id("Plain"), play.id("Letters/Styled"));
            play.folder.exchange(one, other)
        }),
    ];
    for (name, way) in ways {
        // The whole folder, or the one of the day, or that and there is a new one
        for (only_day, is_new) in [(false, false), (true, false), (true, true)] {
            // Before the command, and then before each of its calls
            for at in (0..).map(|at: usize| at.checked_sub(1)) {
                let mut play = Play::new(|shared| {
                    sample(shared);
                    fs::write(shared.join("Letters/Styled"), content(62, 80)).unwrap();
                    fs::write(shared.join("Letters/._Styled"), second(63, 80)).unwrap();
                });
                let id = play.id("Letters/Text.txt");
                let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
                open.set_len(0).unwrap();
                open.write_at(0, &content(NEW, 600)).unwrap();
                let (shared, trash) = (play.shared(), play.path.join("outside/trash"));
                let act = move || {
                    let kept = shared.join(KEPT);
                    let day = fs::read_dir(&kept).unwrap().next().unwrap().unwrap().path();
                    fs::rename(if only_day { &day } else { &kept }, trash).unwrap();
                    if is_new {
                        fs::create_dir_all(day.join("Letters")).unwrap();
                    }
                };
                match at {
                    None => act(),
                    Some(at) => trouble::owner_acts(at, Box::new(act)),
                }
                let result = way(&mut play, id, &mut open);
                let is_over = at.is_some() && trouble::owner_waits();
                let [place, kept] = play.both();
                for number in [OLD, OLD_SECOND, OTHER, 62, 63] {
                    let mut all = place.values().chain(kept.values());
                    let is_there = all.any(|what| *what == What::Whole(number));
                    assert!(
                        is_there,
                        "{name} at {at:?}: {number}, {result:?}, {place:?}"
                    );
                }
                if name == "save" && !is_over {
                    // The guest hears it, and so does the owner.
                    assert!(result.is_err(), "{at:?}");
                    let text = OsString::from("Text.txt");
                    let expected = Notice::KeptMoved { file: text };
                    assert_eq!(*play.notices.lock().unwrap(), [expected], "{at:?}");
                    // A new start works again.
                    drop(open);
                    play.write(id, Part::Data, &content(NEW, 600)).unwrap();
                    assert!(play.kept_numbers().contains(&OLD));
                }
                if is_over {
                    break;
                }
            }
        }
    }
}

/// A program of the owner has a file open that the guest has made. It writes into it after
/// the guest has saved, deleted or replaced it.
#[test]
fn what_the_owner_has_open_is_not_removed_at_once() {
    type Way = fn(&mut Play, Id, &mut Box<dyn OpenPart>);
    let ways: [Way; 4] = [
        |_, _, open| save(open, NEW + 1).unwrap(),
        |play, id, _| play.folder.delete(id).unwrap(),
        |play, id, _| assert!(play.folder.replace(id).is_ok()),
        |play, id, _| {
            let other = play.folder.create(ROOT, b"Other", false).unwrap();
            play.write(other, Part::Data, &content(OTHER, 90)).unwrap();
            play.folder.exchange(id, other).unwrap();
            play.folder.delete(id).unwrap();
            play.folder.delete(other).unwrap();
        },
    ];
    for (number, way) in ways.iter().enumerate() {
        for writes in [false, true] {
            let mut play = Play::new(|_| ());
            trouble::wait_for(Duration::from_secs(600));
            let id = play.folder.create(ROOT, b"Note", false).unwrap();
            let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
            save(&mut open, NEW).unwrap();
            let path = play.shared().join("Note");
            let owner = File::options().write(true).open(path).unwrap();
            way(&mut play, id, &mut open);
            assert!(play.kept_numbers().contains(&NEW), "way {number}");
            if writes {
                use std::os::unix::fs::FileExt;
                owner.write_all_at(&content(60, 600), 0).unwrap();
            }
            drop(owner);
            // Later, with any command
            trouble::wait_for(Duration::ZERO);
            play.folder.space().unwrap();
            let expected = if writes { vec![60] } else { vec![] };
            assert_eq!(play.kept_numbers(), expected, "way {number}");
        }
    }
}

/// What waits for the second look has the limits of everything else that is kept.
#[test]
fn files_that_wait_count() {
    let long = Duration::from_secs(600);
    let size = cost(100_000);
    for limits in [
        Limits {
            kept: 10 * size,
            ..LIMITS
        },
        Limits {
            created: 10,
            ..LIMITS
        },
    ] {
        let mut play = Play::with(limits, |_| ());
        trouble::wait_for(long);
        let id = play.folder.create(ROOT, b"Note", false).unwrap();
        let mut saves = 0;
        let last = |number| content(number, 100_000);
        let error = loop {
            match play.write(id, Part::Data, &last(saves)) {
                Ok(()) => saves += 1,
                Err(error) => break error,
            }
            assert!(saves < 100, "{limits:?}");
        };
        assert_eq!(error, Error::Full);
        assert!((5..10).contains(&saves), "{limits:?}: {saves}");
        assert_eq!(play.read(id, Part::Data), Ok(last(saves - 1)));
        // After their time there is room again, and what was counted is what is there.
        trouble::wait_for(Duration::ZERO);
        for number in 100..150 {
            play.write(id, Part::Data, &last(number)).unwrap();
        }
        let mut disk = play.folder.disk();
        let Disk { root, writing, .. } = &mut *disk;
        let kept = &mut writing.as_mut().unwrap().kept;
        let counted = kept.used();
        kept.look_at_once(root).unwrap();
        assert_eq!(kept.used(), counted);
    }
}

/// The owner has a link, which the guest cannot see, and a second part beside it. A
/// command that cannot work must not move that.
#[test]
fn a_second_part_stays_with_what_the_guest_cannot_see() {
    let mut play = Play::new(|shared| {
        symlink("../outside/file", shared.join("Photo")).unwrap();
        fs::write(shared.join("._Photo"), second(OLD_SECOND, 100)).unwrap();
        fs::write(shared.join("Other"), content(OTHER, 100)).unwrap();
        fs::write(shared.join("._Other"), second(13, 100)).unwrap();
    });
    // Its second time shows that it did not move for a moment, either.
    let all = |play: &Play| {
        let there = fs::metadata(play.shared().join("._Photo")).unwrap();
        (play.both(), there.ctime(), there.ctime_nsec())
    };
    let before = all(&play);
    let other = play.id("Other");
    thread::sleep(Duration::from_millis(20));
    for is_folder in [false, true] {
        let made = play.folder.create(ROOT, b"Photo", is_folder);
        assert_eq!(made, Err(Error::Exists));
        assert_eq!(all(&play), before);
    }
    let moved = play.folder.put(other, ROOT, Some(b"Photo"));
    assert_eq!(moved, Err(Error::Exists));
    assert_eq!(all(&play), before);
}

/// If a new name has a second part of somebody else, it goes to the kept files. That is
/// a step of the command: if a later one fails, or the owner is faster, it goes back.
#[test]
fn a_second_part_goes_back_if_the_command_fails() {
    type Way = fn(&mut Play) -> Result<()>;
    let ways: [(&str, Way); 3] = [
        ("file", |play| {
            play.folder.create(ROOT, b"Photo", false).map(|_| ())
        }),
        ("folder", |play| {
            play.folder.create(ROOT, b"Photo", true).map(|_| ())
        }),
        ("put", |play| {
            let other = play.id("Other");
            play.folder.put(other, ROOT, Some(b"Photo"))
        }),
    ];
    for (name, way) in ways {
        for is_owner in [false, true] {
            let mut failed = 0;
            for at in 0.. {
                let mut play = Play::new(|shared| {
                    fs::write(shared.join("._Photo"), second(OLD_SECOND, 100)).unwrap();
                    fs::write(shared.join("Other"), content(OTHER, 100)).unwrap();
                    fs::write(shared.join("._Other"), second(13, 100)).unwrap();
                });
                let [before, _] = play.both();
                let photo = play.shared().join("Photo");
                if is_owner {
                    let photo = photo.clone();
                    let act = move || drop(File::create_new(photo));
                    trouble::owner_acts(at, Box::new(act));
                } else {
                    trouble::set(Trouble::FullAfter(at));
                }
                let result = way(&mut play);
                let is_over = is_owner && trouble::owner_waits();
                trouble::set(Trouble::Nothing);
                let [mut place, kept] = play.both();
                if is_over || result.is_ok() {
                    if !is_owner || is_over {
                        assert_eq!(result, Ok(()), "{name} {at}");
                        assert!(kept.values().any(|what| *what == What::Whole(OLD_SECOND)));
                        break;
                    }
                    continue;
                }
                failed += 1;
                if is_owner {
                    assert!(place.remove(Path::new("Photo")).is_some(), "{name} {at}");
                }
                assert_eq!(place, before, "{name} {at} {is_owner} {result:?}");
                assert!(!photo.is_dir(), "{name} {at}");
            }
            assert!(failed > 0, "{name} {is_owner}");
        }
    }
}

#[cfg(target_os = "linux")]
const FOLDED: &str = "VBLUB_FOLDED_DISK";

/// Not a test, but the process for the one below.
#[test]
#[cfg(target_os = "linux")]
fn capitals_on_a_folded_disk() {
    if env::var_os(FOLDED).is_none() {
        return;
    }
    let mut play = Play::new(|shared| {
        let mut command = process::Command::new("chattr");
        assert!(command.arg("+F").arg(shared).status().unwrap().success());
        fs::write(shared.join("photo"), content(OLD, 100)).unwrap();
        fs::write(shared.join("._photo"), second(OLD_SECOND, 100)).unwrap();
        fs::create_dir(shared.join("folder")).unwrap();
    });
    assert!(play.shared().join("PHOTO").exists());
    let id = play.id("photo");
    play.folder.put(id, ROOT, Some(b"Photo")).unwrap();
    let folder = play.id("folder");
    play.folder.put(folder, ROOT, Some(b"Folder")).unwrap();
    let [place, kept] = play.both();
    let names: Vec<_> = place.keys().map(|path| path.to_str().unwrap()).collect();
    assert_eq!(names, ["._Photo", "Photo"]);
    assert!(play.shared().join("Folder").is_dir());
    assert_eq!(kept.len(), 0, "{kept:?}");
    // Still one file, with both of its parts
    play.write(id, Part::Resources, &content(NEW, 100)).unwrap();
    assert_eq!(play.read(id, Part::Data), Ok(content(OLD, 100)));
    assert_eq!(play.read(id, Part::Resources), Ok(content(NEW, 100)));
}

/// Some disks take names that differ in capitals for the same. Linux can make one in
/// memory, in a process that has its own view of all disks.
#[test]
#[cfg(target_os = "linux")]
fn only_the_capitals_of_a_name_change() {
    let place = env::temp_dir().join(format!("vblub-folded-{}", process::id()));
    fs::create_dir_all(&place).unwrap();
    let run = |script: &str| {
        let mut command = process::Command::new("unshare");
        command.args(["-Urm", "sh", "-c", script, "sh"]);
        command.arg(&place).arg(env::current_exe().unwrap());
        command.env("TMPDIR", &place).env(FOLDED, "1").output()
    };
    let mount = "mount -t tmpfs -o casefold tmpfs \"$1\" && chattr +F \"$1\"";
    let is_possible = run(mount).is_ok_and(|output| output.status.success());
    let name = "disk::writing::tests::capitals_on_a_folded_disk";
    let script = format!("mount -t tmpfs -o casefold tmpfs \"$1\" && \"$2\" --exact {name}");
    let output = is_possible.then(|| run(&script).unwrap());
    fs::remove_dir(&place).unwrap();
    match output {
        Some(output) => {
            let text = String::from_utf8_lossy(&output.stdout);
            assert!(output.status.success(), "{text}");
            assert!(text.contains("1 passed"), "{text}");
        }
        None => println!("not possible here"),
    }
}

/// One program saves, and Mac OS 9 flushes all open files, also the one that another
/// program is still writing. Then somebody pulls the plug. As on a real disk, half of
/// the new file is in place; but here the owner's version is kept.
#[test]
fn a_flush_brings_an_unfinished_file_and_keeps_the_old_one() {
    let mut play = Play::new(sample);
    let id = play.id("Letters/Text.txt");
    let mut open = play.folder.open_to_write(id, Part::Data).unwrap();
    let new = content(NEW, 600);
    open.set_len(0).unwrap();
    open.write_at(0, &new[..300]).unwrap();
    // Without a flush, the old one stays in place.
    let text = play.shared().join("Letters/Text.txt");
    assert_eq!(fs::read(&text).unwrap(), content(OLD, 1000));
    open.flush().unwrap();
    open.write_at(300, &new[300..500]).unwrap();
    trouble::set(Trouble::StopAfter(0));
    drop(open);
    play.restart();
    assert_eq!(fs::read(&text).unwrap(), new[..300]);
    assert!(play.kept_numbers().contains(&OLD));
}
