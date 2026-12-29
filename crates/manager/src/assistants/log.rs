//! What assistants did, for the person: one line of JSON for each beginning, and one
//! with how it ended. A thread of its own writes them, so that nobody else waits for
//! the disk, except the assistant itself: nothing happens before its line is there.
//!
//! ```text
//! {"id":"18c-7-1","time":1766750400,"program":"Claude","machine":"tiger","name":"Tiger","deed":"see"}
//! {"id":"18c-7-1","until":1766750450,"done":14,"failed":0,"unknown":0}
//! ```
//!
//! Never in it: what somebody typed or how long that was, keys, positions, pictures,
//! paths. The same deed at the same machine again within a minute is no new line, but
//! counted. After a crash, a count can be too low, or a second line missing; then the
//! end is unknown.

use super::{AssistantsFile, remove, replace, reserve};
use crate::{api::Change, library::cannot};
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::File,
    io::{self, ErrorKind, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use vblub_control::files;
use vblub_mcp::plain;

const FILE: &str = "assistants-log.jsonl";
/// About 7000 lines
const MAX_BYTES: usize = 1 << 20;
/// What stays when there are more
const KEPT_BYTES: usize = MAX_BYTES / 4 * 3;
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const KEPT_DAYS: u32 = 90;
/// How long the same deed again is no new line
const SAME: Duration = Duration::from_secs(60);
const MAX_SAME: Duration = Duration::from_secs(10 * 60);
/// In a minute. Otherwise, somebody could push out what they did before.
const MAX_NEW: usize = 60;
const HOUR: Duration = Duration::from_secs(60 * 60);
/// In an hour, about 300 lines. Titles can be long, and with this, lines of what was done
/// stay for 12 hours at least, whatever assistants do.
const MAX_HOUR_BYTES: usize = KEPT_BYTES / 12;
/// The same as [`MAX_NEW`] for what was refused, which costs an assistant nothing. Its
/// bytes do not count, because it goes first when the list is too long.
const MAX_REFUSED: usize = 10;
/// Refusals that nobody has written yet. Whoever is refused more than that waits.
const MAX_WAITING: usize = 64;
/// How often to look for counts to write
const LOOK: Duration = Duration::from_secs(1);
const TIME_TO_FINISH: Duration = Duration::from_secs(2);
const MAX_TITLE: usize = 80;
/// Of the settings that somebody changed at once. Enough for all of them
const MAX_CHANGES: usize = 500;

/// What the list says that somebody did
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Deed {
    See,
    Use,
    Type,
    Start,
    StartFromDisc,
    Pause,
    Resume,
    Reset,
    ShutDown,
    Suspend,
    PowerOff,
    Snapshot,
    GoBack,
    ChangeSettings,
    ListDiscs,
    InsertDisc,
    EmptyDrive,
    CreateMachine,
    CopyMachine,
    DeleteMachine,
    EmptyTrash,
    /// Something that no switch allows
    Forbidden,
    /// There were too many refusals for a line for each.
    MoreRefused,
    /// Of a newer version
    #[serde(other, skip_serializing)]
    Unknown,
}

impl Deed {
    pub fn label(self) -> &'static str {
        match self {
            Self::See => "Looked at the screen",
            Self::Use => "Used mouse and keyboard",
            Self::Type => "Typed text",
            Self::Start => "Started the machine",
            Self::StartFromDisc => "Started the machine from its disc",
            Self::Pause => "Paused the machine",
            Self::Resume => "Let the machine continue",
            Self::Reset => "Reset the machine",
            Self::ShutDown => "Pressed the power button",
            Self::Suspend => "Suspended the machine to disk",
            Self::PowerOff => "Switched the machine off",
            Self::Snapshot => "Took a snapshot",
            Self::GoBack => "Went back to a snapshot",
            Self::ChangeSettings => "Changed settings",
            Self::ListDiscs => "Looked which discs there are",
            Self::InsertDisc => "Put a disc into the drive",
            Self::EmptyDrive => "Took the disc out",
            Self::CreateMachine => "Created a machine",
            Self::CopyMachine => "Copied the machine",
            Self::DeleteMachine => "Moved the machine to the trash",
            Self::EmptyTrash => "Emptied the trash",
            Self::Forbidden => "Asked for something that assistants never may do",
            Self::MoreRefused => "Asked for more that was refused",
            Self::Unknown => "Did something that this version does not know",
        }
    }
}

/// Who did what. Two that are the same can share a line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct What {
    /// What the program calls itself
    pub program: String,
    /// The name of its folder. Empty if there is no such machine
    pub machine: String,
    pub name: String,
    pub deed: Deed,
    /// The title of a snapshot, the name of a disc or a new machine, which settings, or
    /// how much was in the trash
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub about: Option<String>,
    /// Why it was not done
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub refused: Option<String>,
}

#[derive(Serialize, Deserialize)]
struct Beginning {
    id: String,
    time: u64,
    #[serde(flatten)]
    what: What,
}

#[derive(Serialize, Deserialize)]
struct End {
    id: String,
    until: u64,
    #[serde(flatten)]
    counts: Counts,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Counts {
    done: u32,
    /// Or refused
    failed: u32,
    unknown: u32,
}

/// One entry of the list
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssistantDeed {
    /// Seconds since 1970, as [`crate::date`] takes them
    pub time: u64,
    /// When it happened the last time, as far as that is known
    pub until: Option<u64>,
    /// What the program calls itself
    pub program: String,
    /// The name of its folder. Empty if there is no such machine
    pub machine: String,
    /// As the machine was called then
    pub name: String,
    pub deed: Deed,
    /// The title of a snapshot, the name of a disc or a new machine, which settings, or
    /// how much was in the trash
    pub about: Option<String>,
    /// Why it was not done
    pub refused: Option<String>,
    pub done: u32,
    pub failed: u32,
    /// They began, and their end is unknown, or still to come.
    pub unknown: u32,
}

fn now() -> u64 {
    let time = SystemTime::now().duration_since(UNIX_EPOCH);
    time.unwrap_or_default().as_secs()
}

enum Order {
    Begin(What, Sender<Result<u64, String>>),
    /// With somebody who waits for it if there are too many
    Refuse(What, Option<Sender<()>>),
    /// Whether it was done, if anybody knows
    End(u64, Option<bool>),
    Finish(Sender<()>),
}

/// Writes the list until it is dropped.
pub(crate) struct Log {
    orders: Sender<Order>,
    /// How many refusals are not in the list yet
    refusals: Arc<AtomicUsize>,
}

/// Something in the list that has begun. Dropped without [`Ticket::end`], its end is
/// unknown.
pub(crate) struct Ticket {
    number: u64,
    log: Option<Sender<Order>>,
}

impl Ticket {
    /// Does not wait for the disk.
    pub fn end(mut self, is_done: bool) {
        self.tell(Some(is_done));
    }

    fn tell(&mut self, is_done: Option<bool>) {
        if let Some(log) = self.log.take() {
            _ = log.send(Order::End(self.number, is_done));
        }
    }
}

impl Drop for Ticket {
    fn drop(&mut self) {
        self.tell(None);
    }
}

impl Log {
    pub fn start(file: &AssistantsFile) -> Self {
        let (sender, orders) = mpsc::channel();
        let writer = Writer::new(file);
        let refusals = writer.refusals.clone();
        // Without the thread, nothing can begin, which is right.
        _ = thread::Builder::new()
            .name("assistants log".into())
            .spawn(move || writer.run(&orders));
        Self {
            orders: sender,
            refusals,
        }
    }

    /// Waits until it is in the list. What cannot be there must not happen.
    pub fn begin(&self, what: What) -> Result<Ticket, String> {
        let (sender, answer) = mpsc::channel();
        _ = self.orders.send(Order::Begin(what, sender));
        let number = answer.recv().unwrap_or_else(|_| Err(CANNOT.into()))?;
        let log = Some(self.orders.clone());
        Ok(Ticket { number, log })
    }

    /// Nothing happens, so nobody has to know whether it worked. Waits only if many
    /// others come first: a slow disk must not make this program larger and larger.
    pub fn refuse(&self, what: What) {
        let is_late = self.refusals.fetch_add(1, Ordering::Relaxed) >= MAX_WAITING;
        let (sender, end) = mpsc::channel();
        _ = self
            .orders
            .send(Order::Refuse(what, is_late.then_some(sender)));
        // Without a sender, this is over at once.
        _ = end.recv();
    }

    /// For the end of the program: writes what is left.
    pub fn finish(&self) {
        let (sender, end) = mpsc::channel();
        _ = self.orders.send(Order::Finish(sender));
        _ = end.recv_timeout(TIME_TO_FINISH);
    }
}

const CANNOT: &str = "the list of what assistants did cannot be written, so they may do nothing";

/// Something in the list that can still change
struct Entry {
    number: u64,
    /// Where its line begins in the file
    place: u64,
    what: What,
    begun: Instant,
    /// The last time
    again: Instant,
    /// How many have not ended
    open: u32,
    counts: Counts,
    until: u64,
    has_end: bool,
    /// The counts are not on the disk.
    is_new: bool,
    /// Its line is not in the file any more.
    is_gone: bool,
}

struct Writer {
    /// See [`Log`]
    refusals: Arc<AtomicUsize>,
    path: PathBuf,
    /// Two programs can write at the same time, and their numbers must differ.
    run: String,
    last: u64,
    entries: Vec<Entry>,
    /// When the last ones were added
    new: VecDeque<Instant>,
    refused: VecDeque<Instant>,
    /// How many bytes of lines were added when, without those of what was refused
    written: VecDeque<(Instant, usize)>,
    /// Whether these have what was in the file before, too
    knows_file: bool,
    trimmed: Option<Instant>,
}

impl Writer {
    fn new(file: &AssistantsFile) -> Self {
        Self {
            refusals: Arc::default(),
            path: log_of(file),
            run: format!("{:x}-{:x}", now(), process::id()),
            last: 0,
            entries: vec![],
            new: VecDeque::new(),
            refused: VecDeque::new(),
            written: VecDeque::new(),
            knows_file: false,
            trimmed: None,
        }
    }

    fn run(mut self, orders: &Receiver<Order>) {
        loop {
            let order = if self.entries.is_empty() {
                orders.recv().map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                orders.recv_timeout(LOOK)
            };
            match order {
                Ok(Order::Begin(what, answer)) => {
                    let number = self.begin(what);
                    // Whoever is gone meanwhile does nothing more.
                    if let Err(mpsc::SendError(Ok(number))) = answer.send(number) {
                        self.end(number, None);
                    }
                }
                // Whoever waits for it goes on when the sender is dropped.
                Ok(Order::Refuse(what, _waits)) => {
                    if let Ok(number) = self.begin(what) {
                        self.end(number, Some(false));
                    }
                    self.refusals.fetch_sub(1, Ordering::Relaxed);
                }
                Ok(Order::End(number, is_done)) => self.end(number, is_done),
                Ok(Order::Finish(sender)) => {
                    self.finish();
                    _ = sender.send(());
                }
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return self.finish(),
            }
            self.close_old();
        }
    }

    fn begin(&mut self, what: What) -> Result<u64, String> {
        let now = Instant::now();
        if !self.knows_file {
            self.look_into_file(now)?;
        }
        let is_same = |entry: &Entry| entry.takes_more(now) && entry.what == what;
        if let Some(at) = self.entries.iter().position(is_same) {
            let id = self.id(self.entries[at].number);
            let entry = &mut self.entries[at];
            if has_line(&self.path, entry.place, &id) {
                entry.again = now;
                entry.open += 1;
                return Ok(entry.number);
            }
            // The person has emptied the list, or it became shorter.
            entry.is_gone = true;
        }
        let is_refused = what.refused.is_some();
        let (new, max) = match is_refused {
            true => (&mut self.refused, MAX_REFUSED),
            false => (&mut self.new, MAX_NEW),
        };
        new.retain(|time| now.duration_since(*time) < SAME);
        if new.len() >= max && what.deed != Deed::MoreRefused {
            if !is_refused {
                return Err("assistants did too many different things in the last minute".into());
            }
            // Always the same, so that it is one line, whoever asks for whatever.
            return self.begin(What {
                program: "AI assistants".into(),
                machine: String::new(),
                name: String::new(),
                deed: Deed::MoreRefused,
                about: None,
                refused: Some("These were too many for a line for each".into()),
            });
        }
        if !is_refused && !self.has_room(now) {
            return Err(
                "assistants did too many different things in the last hour for the list of it"
                    .into(),
            );
        }
        self.trim_if_needed();
        self.last += 1;
        let beginning = Beginning {
            id: self.id(self.last),
            time: self::now(),
            what: what.clone(),
        };
        let (place, bytes) = append(&self.path, &beginning).map_err(|_| CANNOT)?;
        if is_refused {
            self.refused.push_back(now);
        } else {
            self.new.push_back(now);
            self.written.push_back((now, bytes));
        }
        self.entries.push(Entry {
            number: self.last,
            place,
            what,
            begun: now,
            again: now,
            open: 1,
            counts: Counts::default(),
            until: beginning.time,
            has_end: false,
            is_new: false,
            is_gone: false,
        });
        Ok(self.last)
    }

    /// Counts what is there from the last hour. Otherwise, the limits would begin again
    /// with every start of the program.
    fn look_into_file(&mut self, now: Instant) -> Result<(), String> {
        let all = contents(&self.path).map_err(|_| CANNOT)?;
        let today = self::now();
        // If the clock was changed, or this computer has just started: as if it were new.
        let when = |time: u64| {
            let age = Duration::from_secs(today.saturating_sub(time));
            (age < HOUR).then(|| now.checked_sub(age).unwrap_or(now))
        };
        let mut refused = BTreeSet::new();
        for line in all.split_inclusive(|byte| *byte == b'\n') {
            let time = if let Ok(Beginning { id, time, what }) = serde_json::from_slice(line) {
                if what.refused.is_some() {
                    refused.insert(id);
                    continue;
                }
                self.new.extend(when(time));
                time
            } else if let Ok(End { id, until, .. }) = serde_json::from_slice(line)
                && !refused.contains(&id)
            {
                until
            } else {
                continue;
            };
            self.written
                .extend(when(time).map(|time| (time, line.len())));
        }
        self.knows_file = true;
        Ok(())
    }

    /// Whether a new line may come. Its end always may.
    fn has_room(&mut self, now: Instant) -> bool {
        self.written
            .retain(|(time, _)| now.duration_since(*time) < HOUR);
        let bytes: usize = self.written.iter().map(|(_, bytes)| bytes).sum();
        bytes < MAX_HOUR_BYTES
    }

    fn id(&self, number: u64) -> String {
        format!("{}-{number:x}", self.run)
    }

    fn end(&mut self, number: u64, is_done: Option<bool>) {
        let entry = self.entries.iter_mut().find(|entry| entry.number == number);
        let Some(entry) = entry else {
            return;
        };
        entry.open -= 1;
        // Until then, the list says that nothing of it was done.
        let is_first_success = is_done == Some(true) && entry.counts.done == 0;
        *match is_done {
            Some(true) => &mut entry.counts.done,
            Some(false) => &mut entry.counts.failed,
            None => &mut entry.counts.unknown,
        } += 1;
        entry.until = now();
        entry.is_new = true;
        // These ends are on the disk at once, and the others when no more come.
        if !entry.has_end || is_first_success {
            self.write_ends(|entry| entry.number == number);
        }
    }

    fn write_ends(&mut self, which: impl Fn(&Entry) -> bool) {
        for at in 0..self.entries.len() {
            let entry = &self.entries[at];
            if !entry.is_new || !which(entry) {
                continue;
            }
            let end = End {
                id: self.id(entry.number),
                until: entry.until,
                counts: entry.counts,
            };
            // Otherwise, it is tried again, and if that never works, the end is unknown.
            if let Ok((_, bytes)) = append(&self.path, &end) {
                let entry = &mut self.entries[at];
                if entry.what.refused.is_none() {
                    self.written.push_back((Instant::now(), bytes));
                }
                entry.has_end = true;
                entry.is_new = false;
            }
        }
    }

    fn close_old(&mut self) {
        let now = Instant::now();
        let is_over = move |entry: &Entry| entry.open == 0 && !entry.takes_more(now);
        self.write_ends(is_over);
        self.entries.retain(|entry| !is_over(entry));
    }

    fn finish(&mut self) {
        for entry in &mut self.entries {
            // Without any other end, the missing line says the same.
            entry.counts.unknown += std::mem::take(&mut entry.open);
            entry.is_new |= entry.has_end;
        }
        self.write_ends(|_| true);
        self.entries.clear();
    }

    /// If this fails, the list is only longer than necessary for now.
    fn trim_if_needed(&mut self) {
        let is_long = || {
            let size = self.path.metadata().map(|metadata| metadata.len());
            size.is_ok_and(|size| size > MAX_BYTES as u64)
        };
        if self.trimmed.is_none_or(|time| time.elapsed() > DAY) || is_long() {
            self.trimmed = Some(Instant::now());
            _ = trim(&self.path, now());
        }
    }
}

impl Entry {
    fn takes_more(&self, now: Instant) -> bool {
        !self.is_gone
            && now.duration_since(self.again) < SAME
            && now.duration_since(self.begun) < MAX_SAME
    }
}

/// Whether a line is still where it was written, in a file that can be written
fn has_line(path: &Path, place: u64, id: &str) -> bool {
    // As every beginning begins
    let expected = format!("{{\"id\":\"{id}\",\"time\":");
    let mut found = vec![0; expected.len()];
    let mut read = || {
        let mut file = files::open_plain(path, File::options().read(true).write(true))?;
        file.seek(SeekFrom::Start(place))?;
        file.read_exact(&mut found)
    };
    read().is_ok_and(|()| found == expected.as_bytes())
}

/// Returns where the line begins, and how long it is.
fn append(path: &Path, value: &impl Serialize) -> Result<(u64, usize), String> {
    let mut line = serde_json::to_vec(value).expect("texts and numbers");
    line.push(b'\n');
    let _lock = reserve(path)?;
    let mut options = File::options();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut write = || {
        let mut file = files::open_plain(path, &mut options)?;
        let end = file.seek(SeekFrom::End(0))?;
        let mut place = end;
        if end > 2 * MAX_BYTES as u64 {
            return Err(io::Error::other("it is too long, and did not get shorter"));
        }
        let result = (|| {
            if end != 0 {
                // Of a program that was killed
                file.seek(SeekFrom::End(-1))?;
                let mut last = [0];
                file.read_exact(&mut last)?;
                if last != *b"\n" {
                    line.insert(0, b'\n');
                    place += 1;
                }
            }
            file.write_all(&line)?;
            file.flush()
        })();
        // Half a line helps nobody, and the disk may be full.
        result.inspect_err(|_| _ = file.set_len(end))?;
        Ok((place, line.len()))
    };
    write().map_err(cannot("write", path))
}

/// All of it. Longer files are only read to a limit.
fn contents(path: &Path) -> Result<Vec<u8>, String> {
    let mut all = Vec::new();
    let file = match files::open_plain(path, File::options().read(true)) {
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(all),
        file => file.map_err(cannot("read", path))?,
    };
    let result = file.take(3 * MAX_BYTES as u64).read_to_end(&mut all);
    result.map_err(cannot("read", path))?;
    Ok(all)
}

/// Removes lines that are too old or too many. What was refused goes first.
fn trim(path: &Path, now: u64) -> Result<(), String> {
    #[derive(Deserialize)]
    struct Known {
        #[serde(default)]
        id: String,
        #[serde(alias = "until")]
        time: u64,
        refused: Option<String>,
    }
    let _lock = reserve(path)?;
    let all = contents(path)?;
    let oldest = now.saturating_sub((DAY * KEPT_DAYS).as_secs());
    let mut lines: Vec<_> = all
        .split_inclusive(|byte| *byte == b'\n')
        .filter_map(|line| Some((line, serde_json::from_slice::<Known>(line).ok()?)))
        .filter(|(_, known)| known.time >= oldest)
        .collect();
    let mut size: usize = lines.iter().map(|(line, _)| line.len()).sum();
    if size > MAX_BYTES {
        let refused = lines.iter().filter(|(_, known)| known.refused.is_some());
        let refused: BTreeSet<_> = refused.map(|(_, known)| known.id.clone()).collect();
        for goes_first in [true, false] {
            // With both of its lines, also if the second one is much later
            let mut gone = BTreeSet::new();
            for (line, known) in &lines {
                if size > KEPT_BYTES && (!goes_first || refused.contains(&known.id)) {
                    gone.insert(known.id.clone());
                }
                if gone.contains(&known.id) {
                    size -= line.len();
                }
            }
            lines.retain(|(_, known)| !gone.contains(&known.id));
        }
    }
    if size == all.len() {
        return Ok(());
    }
    let lines: Vec<_> = lines.into_iter().map(|(line, _)| line).collect();
    replace(path, &lines.concat())
}

fn log_of(file: &AssistantsFile) -> PathBuf {
    file.path.with_file_name(FILE)
}

impl AssistantsFile {
    /// What assistants did, the newest first. Lines that nobody understands are
    /// missing.
    pub fn deeds(&self) -> Result<Vec<AssistantDeed>, String> {
        let all = contents(&log_of(self))?;
        let mut deeds: Vec<AssistantDeed> = vec![];
        let mut places = BTreeMap::new();
        for line in all.split(|byte| *byte == b'\n') {
            if let Ok(Beginning { id, time, what }) = serde_json::from_slice(line) {
                places.insert(id, deeds.len());
                let is_refused = what.refused.is_some();
                deeds.push(AssistantDeed {
                    time,
                    until: None,
                    program: what.program,
                    machine: what.machine,
                    name: what.name,
                    deed: what.deed,
                    about: what.about,
                    refused: what.refused,
                    done: 0,
                    failed: is_refused.into(),
                    unknown: (!is_refused).into(),
                });
            } else if let Ok(End { id, until, counts }) = serde_json::from_slice(line)
                && let Some(place) = places.get(&id)
            {
                // The last one counts. Each has everything of those before it.
                let deed = &mut deeds[*place];
                deed.until = Some(until);
                deed.done = counts.done;
                deed.failed = counts.failed;
                deed.unknown = counts.unknown;
            }
        }
        deeds.reverse();
        Ok(deeds)
    }

    /// Only for the person
    pub fn forget_deeds(&self) -> Result<(), String> {
        let path = log_of(self);
        let _lock = reserve(&path)?;
        remove(&path).map_err(cannot("remove", &path))
    }
}

/// The title of something that an assistant chose, for the list
pub(super) fn title(text: &str) -> String {
    plain(text, MAX_TITLE)
}

/// The settings that somebody wants to change, for the list
pub(super) fn changes(change: &Change) -> String {
    plain(&change.to_string(), MAX_CHANGES)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::PreferencesFile;

    struct Place(PathBuf, AssistantsFile);

    impl Place {
        fn new(name: &str) -> Self {
            let folder = std::env::temp_dir().join(format!("vb-log-{name}-{}", process::id()));
            // Of an older process with the same number
            _ = std::fs::remove_dir_all(&folder);
            std::fs::create_dir(&folder).unwrap();
            let file = AssistantsFile::beside(&PreferencesFile::in_folder(&folder));
            Self(folder, file)
        }
    }

    impl Drop for Place {
        fn drop(&mut self) {
            _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn what(deed: Deed) -> What {
        What {
            program: "Test".into(),
            machine: "one".into(),
            name: "One".into(),
            deed,
            about: None,
            refused: None,
        }
    }

    fn counts(deed: &AssistantDeed) -> [u32; 3] {
        [deed.done, deed.failed, deed.unknown]
    }

    #[test]
    fn deeds_have_their_ends() {
        let place = Place::new("ends");
        let log = Log::start(&place.1);
        let see = log.begin(what(Deed::See)).unwrap();
        // It is there before it happens.
        let deeds = place.1.deeds().unwrap();
        assert_eq!((deeds.len(), counts(&deeds[0])), (1, [0, 0, 1]));
        assert_eq!(deeds[0].until, None);
        see.end(true);
        for is_done in [true, false, true] {
            log.begin(what(Deed::See)).unwrap().end(is_done);
        }
        drop(log.begin(what(Deed::Type)).unwrap());
        let start = log.begin(what(Deed::Start)).unwrap();
        for _ in 0..2 {
            log.refuse(What {
                refused: Some("why".into()),
                ..what(Deed::PowerOff)
            });
        }
        log.finish();
        let deeds = place.1.deeds().unwrap();
        let found: Vec<_> = deeds.iter().map(|one| (one.deed, counts(one))).collect();
        let expected = [
            (Deed::PowerOff, [0, 2, 0]),
            (Deed::Start, [0, 0, 1]),
            (Deed::Type, [0, 0, 1]),
            (Deed::See, [3, 1, 0]),
        ];
        assert_eq!(found, expected);
        // Too late, but no problem
        start.end(true);
        log.finish();
        assert_eq!(place.1.deeds().unwrap(), deeds);
        place.1.forget_deeds().unwrap();
        assert!(place.1.deeds().unwrap().is_empty());
    }

    #[test]
    fn nothing_begins_without_a_line() {
        let place = Place::new("without");
        let path = log_of(&place.1);
        std::fs::create_dir(&path).unwrap();
        let log = Log::start(&place.1);
        let problem = log.begin(what(Deed::See)).err().unwrap();
        assert!(problem.starts_with("the list of what assistants did cannot be written"));
        std::fs::remove_dir(&path).unwrap();
        assert!(log.begin(what(Deed::See)).is_ok());

        // Nobody pushes out the others by doing many different things.
        let different = |number: usize| What {
            about: Some(number.to_string()),
            ..what(Deed::Snapshot)
        };
        for number in 1..MAX_NEW {
            log.begin(different(number)).unwrap();
        }
        assert!(log.begin(different(MAX_NEW)).is_err());
        log.begin(different(1)).unwrap();
    }

    /// Not even with the longest titles, and slowly enough for the limit of a minute
    #[test]
    fn long_titles_push_nothing_out() {
        let place = Place::new("long");
        let mut writer = Writer::new(&place.1);
        let begin = |writer: &mut Writer, number: usize| {
            writer.new.clear();
            let about = title(&format!("{number} {}", "\u{1f34e}".repeat(MAX_TITLE)));
            let number = writer.begin(What {
                about: Some(about),
                ..what(Deed::Snapshot)
            })?;
            writer.end(number, Some(true));
            Ok::<_, String>(())
        };
        let mut count = 0;
        let problem = loop {
            assert!(count < 1000);
            match begin(&mut writer, count) {
                Ok(()) => count += 1,
                Err(problem) => break problem,
            }
        };
        assert!(problem.contains("in the last hour"), "{problem}");
        assert!(count > 60, "{count}");
        // The ends count as well.
        let size = contents(&writer.path).unwrap().len();
        assert!((MAX_HOUR_BYTES..MAX_HOUR_BYTES + 1000).contains(&size));
        // Refusals still have their lines, and take no room.
        let refused = Some("why".into());
        writer
            .begin(What {
                refused,
                ..what(Deed::Reset)
            })
            .unwrap();
        // The same again needs no new line.
        begin(&mut writer, 0).unwrap();
        assert!(!writer.has_room(Instant::now()));

        // Another program goes on where this one was.
        let mut second = Writer::new(&place.1);
        let problem = second.begin(what(Deed::Pause)).unwrap_err();
        assert!(problem.contains("in the last minute"), "{problem}");
        let problem = begin(&mut second, count).unwrap_err();
        assert!(problem.contains("in the last hour"), "{problem}");
        let bytes = |writer: &Writer| writer.written.iter().map(|(_, bytes)| bytes).sum::<usize>();
        assert_eq!(bytes(&second), bytes(&writer));
        // Last, because it forgets the lines
        assert!(writer.has_room(Instant::now() + HOUR));
    }

    #[test]
    fn a_new_writer_counts_only_what_is_new_and_was_done() {
        let place = Place::new("second");
        let line = |id: &str, age: u64, refused: Option<&str>| {
            let beginning = Beginning {
                id: id.into(),
                time: now() - age,
                what: What {
                    refused: refused.map(String::from),
                    ..what(Deed::See)
                },
            };
            append(&log_of(&place.1), &beginning).unwrap().1
        };
        let end = |id: &str| {
            let end = End {
                id: id.into(),
                until: now(),
                counts: Counts::default(),
            };
            append(&log_of(&place.1), &end).unwrap().1
        };
        line("old", 2 * 60 * 60, None);
        line("refused", 1, Some("why"));
        end("refused");
        let expected = [line("a", 30 * 60, None), line("b", 1, None), end("b")];
        let mut writer = Writer::new(&place.1);
        writer.look_into_file(Instant::now()).unwrap();
        let written: Vec<_> = writer.written.iter().map(|(_, bytes)| *bytes).collect();
        assert_eq!(written, expected);
        // Only one of them is of the last minute.
        writer.begin(what(Deed::Use)).unwrap();
        assert_eq!(writer.new.len(), 2);
    }

    /// Nobody may read for a minute that a machine was not deleted, if it was.
    #[test]
    fn success_after_failure_is_there_at_once() {
        let place = Place::new("success");
        let mut writer = Writer::new(&place.1);
        let mut again = |is_done| {
            let number = writer.begin(what(Deed::DeleteMachine)).unwrap();
            writer.end(number, Some(is_done));
            let deeds = place.1.deeds().unwrap();
            assert_eq!(deeds.len(), 1);
            (deeds[0].done, deeds[0].failed)
        };
        assert_eq!(again(false), (0, 1));
        assert_eq!(again(true), (1, 1));
        // The rest can wait.
        assert_eq!(again(true), (1, 1));
    }

    #[test]
    fn repeats_need_their_line_too() {
        let place = Place::new("repeats");
        let path = log_of(&place.1);
        let log = Log::start(&place.1);
        log.begin(what(Deed::See)).unwrap().end(true);
        log.finish();
        log.begin(what(Deed::See)).unwrap().end(true);
        // The person empties the list. What comes then is in it again.
        place.1.forget_deeds().unwrap();
        log.begin(what(Deed::See)).unwrap().end(true);
        let deeds = place.1.deeds().unwrap();
        assert_eq!((deeds.len(), deeds[0].deed), (1, Deed::See));
        // Another file in its place, however long
        std::fs::write(&path, "x\n".repeat(1000)).unwrap();
        log.begin(what(Deed::See)).unwrap().end(true);
        assert_eq!(place.1.deeds().unwrap().len(), 1);
        // It cannot be written any more. First, the thread writes what it still has.
        log.finish();
        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert!(log.begin(what(Deed::See)).is_err());
        std::fs::remove_dir(&path).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            log.begin(what(Deed::See)).unwrap().end(true);
            let set = |mode| std::fs::set_permissions(&path, PermissionsExt::from_mode(mode));
            set(0o400).unwrap();
            assert!(log.begin(what(Deed::See)).is_err());
            set(0o600).unwrap();
        }
    }

    #[test]
    fn refusals_push_nothing_out() {
        let place = Place::new("refusals");
        let log = Log::start(&place.1);
        let refused = |number: usize| What {
            machine: String::new(),
            name: String::new(),
            program: format!("Test {number}"),
            refused: Some("why".into()),
            ..what(Deed::Reset)
        };
        for number in 0..500 {
            log.refuse(refused(number));
        }
        // What is allowed has a budget of its own.
        for number in 0..MAX_NEW {
            let program = format!("Test {number}");
            log.begin(What {
                program,
                ..what(Deed::See)
            })
            .unwrap();
        }
        log.finish();
        let deeds = place.1.deeds().unwrap();
        let count = |deed: Deed| deeds.iter().filter(|one| one.deed == deed).count();
        assert_eq!(
            (count(Deed::Reset), count(Deed::See)),
            (MAX_REFUSED, MAX_NEW)
        );
        // It says that there were more, and how many.
        assert_eq!(count(Deed::MoreRefused), 1);
        let more = deeds
            .iter()
            .find(|one| one.deed == Deed::MoreRefused)
            .unwrap();
        assert_eq!(counts(more), [0, 500 - MAX_REFUSED as u32, 0]);

        // If the file is too long, they go first, even if they are newer.
        let path = log_of(&place.1);
        let line = |id: usize, refused: Option<&str>| {
            let refused = refused.map(String::from);
            let what = What {
                refused,
                ..what(Deed::See)
            };
            let (id, time) = (id.to_string(), 200 * DAY.as_secs());
            let counts = Counts::default();
            let end = End {
                id: id.clone(),
                until: time,
                counts,
            };
            let beginning = serde_json::to_string(&Beginning { id, time, what }).unwrap();
            format!("{beginning}\n{}\n", serde_json::to_string(&end).unwrap())
        };
        let done: String = (0..2000).map(|id| line(id, None)).collect();
        let refused: String = (2000..8000).map(|id| line(id, Some("why"))).collect();
        assert!(done.len() < KEPT_BYTES && done.len() + refused.len() > MAX_BYTES);
        std::fs::write(&path, done + &refused).unwrap();
        trim(&path, 200 * DAY.as_secs()).unwrap();
        let deeds = place.1.deeds().unwrap();
        assert_eq!(
            deeds.iter().filter(|one| one.refused.is_none()).count(),
            2000
        );
        assert!(deeds.len() > 2000 && contents(&path).unwrap().len() <= KEPT_BYTES);
        assert!(deeds.iter().all(|one| one.until.is_some()));
    }

    #[test]
    fn refusals_wait_for_a_slow_disk() {
        let place = Place::new("slow");
        let log = Log::start(&place.1);
        let refused = || What {
            refused: Some("no".into()),
            ..what(Deed::Use)
        };
        let lock = reserve(&log_of(&place.1)).unwrap();
        for _ in 0..MAX_WAITING {
            log.refuse(refused());
        }
        thread::scope(|scope| {
            let one_more = scope.spawn(|| log.refuse(refused()));
            thread::sleep(Duration::from_millis(300));
            assert!(!one_more.is_finished());
            drop(lock);
        });
        log.finish();
        let deeds = place.1.deeds().unwrap();
        assert_eq!(deeds.iter().map(|one| one.failed).sum::<u32>(), 65);
    }

    #[test]
    fn half_lines_and_old_ones_are_no_problem() {
        let place = Place::new("lines");
        let path = log_of(&place.1);
        let line = |time: u64, id: &str| {
            let what = what(Deed::See);
            let id = id.into();
            serde_json::to_string(&Beginning { id, time, what }).unwrap()
        };
        let now = 200 * DAY.as_secs();
        let old = line(100 * DAY.as_secs(), "a");
        let new = line(150 * DAY.as_secs(), "b");
        std::fs::write(&path, format!("{old}\n{new}\n{{\"id\":")).unwrap();
        append(&path, &what(Deed::Use)).unwrap();
        assert_eq!(place.1.deeds().unwrap().len(), 2);
        trim(&path, now).unwrap();
        assert_eq!(contents(&path).unwrap(), format!("{new}\n").as_bytes());

        let numbers = 0..MAX_BYTES / new.len();
        let many: String = numbers
            .map(|id| line(150 * DAY.as_secs(), &id.to_string()) + "\n")
            .collect();
        std::fs::write(&path, format!("{many}{}\n", line(now, "last"))).unwrap();
        trim(&path, now).unwrap();
        let left = contents(&path).unwrap();
        assert!((KEPT_BYTES / 2..=KEPT_BYTES).contains(&left.len()));
        assert_eq!(place.1.deeds().unwrap()[0].time, now);

        // A newer version can know more.
        let newer = new
            .replace("\"see\"", "\"dream\"")
            .replace("\"b\"", "\"c\"");
        std::fs::write(&path, newer).unwrap();
        assert_eq!(place.1.deeds().unwrap()[0].deed, Deed::Unknown);
    }
}
