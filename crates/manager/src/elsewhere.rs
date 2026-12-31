//! Machines that come from elsewhere. The settings of a machine name folders and files of
//! this computer, and what it reaches. If somebody else made them, the person never agreed
//! to that. So such a machine starts without these things until the person has said once
//! whether it gets them.
//!
//! `known-machines.json`, beside the settings of vBlub, has the machines that count as the
//! person's, each with what the person has agreed to. A machine is known by its folder, and
//! nothing in that folder counts, because whoever sent the machine could have written it.
//! Somebody can also put other files into the folder of a known machine. So each start
//! compares what the settings name then with what was agreed to. If there is more, the
//! machine counts as one from elsewhere again. Changes that the person makes with vBlub
//! bring the list up to date. Whatever fails on the way ends in a question.
//!
//! Nothing here looks at a file or folder that such a machine names, not even whether it is
//! there: on Windows, that alone can send a password to another computer.

use crate::{
    Abilities, ChosenDisk, Entry, Library, Network, PreferencesFile, Settings, assistants,
    folder_number, included_firmware,
    library::{
        Claim, StartFrom, cannot, claim_folder, read_settings, refuse_link, text, write_settings,
    },
    run, snapshots, viewers,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fmt,
    fs::{self, File},
    io::{self, ErrorKind, Read, Write},
    path::{Component, Path, PathBuf},
    time::UNIX_EPOCH,
};
use vblub_control::files;

const FILE: &str = "known-machines.json";
/// Raised with every new field and value
const VERSION: u32 = 3;
/// Only vBlub's own trials wrote these, before the first release. They count like no list,
/// so that nobody is asked about machines that they had all the time. Do not add any others:
/// that would make machines the person's that they never said yes to.
const OF_TRIALS: [u32; 2] = [1, 2];
/// More than so many machines need
const MAX_FILE: u64 = 1 << 22;
/// Above this, those whose folder is gone are left out.
const MANY: usize = 500;
/// Characters of a path that a question shows. Nobody can agree to a longer one.
const MOST_SHOWN: usize = 1000;
/// So many links, one after the other, open nothing on any system.
const MANY_LINKS: usize = 64;

/// What helps on the command line, as it stands in messages. The window has a question
/// with buttons.
pub const ACCEPT_ADVICE: &str =
    "`vblub-manager accept NAME` gives it these things, and with --without it never gets them";

/// Something that the settings of a machine name and that belongs to the person or this
/// computer. The texts can come from a stranger.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Want {
    Folder(String),
    Disc(String),
    /// The guest can read all of it, and it can be any small file.
    Firmware(String),
    RealDisk(ChosenDisk),
    Internet,
    /// The name of a network with other machines
    Machines(String),
    /// Ports of this computer
    Reach(Vec<u16>),
    /// The ROM of a graphics card on another computer, or behind a link that can lead there.
    /// Another one on this computer does no harm: a file that is no such ROM is refused.
    CardRom(String),
    /// Ports of this computer that lead to the machine
    Forwards {
        ports: Vec<u16>,
        /// The home network that may connect. None if only this computer can
        network: Option<String>,
    },
    Viewers {
        port: u16,
        /// They do not only look.
        can_use: bool,
        /// The mark of the password that they need
        password: String,
    },
    /// The mark of the password for viewers, on or off. This is never a question, but one
    /// that the person does not know of is not used when they switch viewers on.
    Password(String),
    /// What they may do with the machine
    Assistants(Abilities),
    /// A link in the folder of all machines, which came with a machine or can have, and
    /// where it leads
    Link {
        from: String,
        to: String,
    },
    /// A path that seems to lead into the folder of a machine, but not by the name that
    /// vBlub has for it. So nobody can tell whether there is a link.
    Unclear(String),
}

impl Want {
    /// Whether somebody who agreed to all of these agreed to this, too
    fn is_within(&self, agreed: &[Self]) -> bool {
        let any = |fits: &dyn Fn(&Self) -> bool| agreed.iter().any(fits);
        match self {
            Self::Reach(ports) => ports
                .iter()
                .all(|port| any(&|one| matches!(one, Self::Reach(other) if other.contains(port)))),
            Self::Forwards { ports, network } => ports.iter().all(|port| {
                any(&|one| match one {
                    Self::Forwards {
                        ports: other,
                        network: open_to,
                    } => other.contains(port) && (network.is_none() || network == open_to),
                    _ => false,
                })
            }),
            Self::Viewers {
                port,
                can_use,
                password,
            } => any(&|one| match one {
                Self::Viewers {
                    port: other,
                    can_use: could_use,
                    password: known,
                } => port == other && password == known && (*could_use || !can_use),
                _ => false,
            }),
            // The person chose it, or it had the right name before their folder got another.
            Self::Unclear(path) => any(&|one| match one {
                Self::Folder(it)
                | Self::Disc(it)
                | Self::Firmware(it)
                | Self::CardRom(it)
                | Self::Unclear(it) => it == path,
                _ => false,
            }),
            Self::Assistants(may) => {
                any(&|one| matches!(one, Self::Assistants(other) if may.is_subset(other)))
            }
            _ => agreed.contains(self),
        }
    }

    /// Why nobody can agree to this: the question cannot show what it is.
    fn problem(&self) -> Option<&'static str> {
        let is_long = |path: &String| tidy(path).chars().count() > MOST_SHOWN;
        let is_too_long = match self {
            Self::Unclear(_) => return Some("it does not name your folder as vBlub does"),
            Self::Folder(path)
            | Self::Disc(path)
            | Self::Firmware(path)
            | Self::CardRom(path)
            | Self::Machines(path) => is_long(path),
            Self::Link { from, to } => is_long(from) || is_long(to),
            _ => false,
        };
        is_too_long.then_some("it is too long")
    }
}

fn are_within(wants: &[Want], agreed: &[Want]) -> bool {
    wants.iter().all(|want| want.is_within(agreed))
}

/// The same path without parts that say nothing. They could hide the others.
fn tidy(path: &str) -> String {
    let is_slash = |c: char| c == '/' || (cfg!(windows) && c == '\\');
    let mut tidy = String::new();
    for part in path.split_inclusive(is_slash) {
        let name = part.trim_end_matches(is_slash);
        // Those at the start have a meaning on Windows.
        let is_start = tidy.chars().all(is_slash);
        if name != "." && (is_start || !name.is_empty()) {
            tidy.push_str(part);
        }
    }
    tidy
}

/// Whether nobody sees this character, or it looks like a space
fn is_hidden(c: char) -> bool {
    c.is_control()
        || (c.is_whitespace() && c != ' ')
        || matches!(
            c,
            '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{115f}' | '\u{1160}'
        )
        || matches!(c, '\u{17b4}' | '\u{17b5}' | '\u{180b}'..='\u{180f}')
        || matches!(c, '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}')
        || matches!(c, '\u{2060}'..='\u{206f}' | '\u{2800}' | '\u{3164}')
        || matches!(c, '\u{fe00}'..='\u{fe0f}' | '\u{feff}' | '\u{ffa0}')
        || matches!(c, '\u{fff0}'..='\u{fffb}' | '\u{1d173}'..='\u{1d17a}')
        || matches!(c, '\u{e0000}'..='\u{e0fff}')
}

/// A text of a stranger, which must not control a terminal, hide what it says, or push
/// everything else away. Of a long one, both ends count.
fn plain(text: &str) -> String {
    let shown = text
        .chars()
        .map(|c| if is_hidden(c) { '\u{fffd}' } else { c });
    let shown: Vec<_> = shown.collect();
    if shown.len() <= MOST_SHOWN {
        return shown.into_iter().collect();
    }
    let (start, end) = (
        &shown[..MOST_SHOWN / 2],
        &shown[shown.len() - MOST_SHOWN / 2..],
    );
    start.iter().chain(&['\u{2026}']).chain(end).collect()
}

fn plain_path(path: &str) -> String {
    plain(&tidy(path))
}

fn ports(ports: &[u16]) -> String {
    let all: Vec<_> = ports.iter().map(u16::to_string).collect();
    format!(
        "{} {}",
        if all.len() == 1 { "port" } else { "ports" },
        all.join(", ")
    )
}

impl fmt::Display for Want {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Folder(path) => write!(f, "Your folder {}", plain_path(path)),
            Self::Disc(path) => write!(f, "The disc {}", plain_path(path)),
            Self::Firmware(path) => write!(f, "The firmware {}", plain_path(path)),
            Self::CardRom(path) => write!(f, "The ROM {}", plain_path(path)),
            Self::RealDisk(disk) => {
                write!(f, "The real disk {}", plain(&disk.to_string()))?;
                match &disk.serial {
                    Some(serial) => write!(f, " with the serial number {}", plain(serial)),
                    None => Ok(()),
                }
            }
            Self::Internet => write!(f, "The internet"),
            Self::Machines(name) => write!(f, "The network {:?} with other machines", plain(name)),
            Self::Reach(all) => write!(f, "Programs on this computer, at {}", ports(all)),
            Self::Forwards {
                ports: all,
                network,
            } => {
                let whose = match network {
                    Some(network) => format!("your home network {}", plain(network)),
                    None => "this computer".into(),
                };
                write!(f, "Connections from {whose}, at {}", ports(all))
            }
            Self::Viewers { port, can_use, .. } => {
                let how = if *can_use {
                    "can also use it"
                } else {
                    "only look"
                };
                write!(f, "VNC viewers that {how}, at port {port}")
            }
            Self::Password(_) => write!(f, "The password for VNC viewers"),
            Self::Assistants(may) if may.is_empty() => write!(f, "AI assistants"),
            Self::Assistants(may) => {
                let may: Vec<_> = may.iter().map(|one| one.label().to_lowercase()).collect();
                write!(f, "AI assistants, for: {}", may.join(", "))
            }
            Self::Link { from, to } => {
                write!(f, "{}, where {} leads", plain_path(to), plain_path(from))
            }
            Self::Unclear(path) => {
                let path = plain_path(path);
                write!(
                    f,
                    "Something else, maybe, because nobody can tell where {path} leads"
                )
            }
        }
    }
}

/// A machine that nobody has decided about, or not completely
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Elsewhere {
    pub wants: Vec<Want>,
    /// What the person agreed to, if the machine was theirs before it named more
    pub agreed: Option<Vec<Want>>,
    /// The person does not want them. They go out of the settings once the machine is off.
    pub is_refused: bool,
}

impl Elsewhere {
    /// What nobody has agreed to yet
    pub fn new_wants(&self) -> impl Iterator<Item = &Want> {
        let agreed = self.agreed.as_deref().unwrap_or_default();
        self.wants.iter().filter(|want| !want.is_within(agreed))
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
enum Answer {
    /// It gets what the person has agreed to.
    Theirs,
    /// It gets nothing of it, and could not lose it yet.
    Without,
}

/// A folder that can be told from every other one
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Known {
    path: String,
    /// Its number on the disk, if the system says it
    #[serde(default, skip_serializing_if = "Option::is_none")]
    number: Option<u64>,
    /// When it was made, in nanoseconds, because numbers come again
    #[serde(default, skip_serializing_if = "Option::is_none")]
    created: Option<u64>,
    /// None if only the disc is known
    #[serde(default, skip_serializing_if = "Option::is_none")]
    answer: Option<Answer>,
    /// The disc that the person put in, while nothing else is decided
    #[serde(default, skip_serializing_if = "Option::is_none")]
    disc: Option<String>,
    /// If it is the person's: what they know that it names
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    agreed: Vec<Want>,
}

impl Known {
    fn new(folder: &Path) -> Result<Self, String> {
        // Nobody follows one, see `Library::list`.
        refuse_link(folder)?;
        let path = fs::canonicalize(folder).map_err(cannot("read", folder))?;
        let metadata = fs::symlink_metadata(&path).map_err(cannot("read", &path))?;
        let created = metadata.created().ok();
        let created = created.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
        let created = created.and_then(|time| u64::try_from(time.as_nanos()).ok());
        Ok(Self {
            path: text(&path)?,
            number: folder_number::of(&path).ok(),
            // Some disks answer with nothing instead of an error.
            created: created.filter(|time| *time != 0),
            answer: None,
            disc: None,
            agreed: vec![],
        })
    }

    fn add<'a>(&mut self, agreed: impl IntoIterator<Item = &'a Want>) {
        for one in agreed {
            if !self.agreed.contains(one) {
                self.agreed.push(one.clone());
            }
        }
    }

    /// A folder keeps its number and time when it is moved on the same disk. Some disks,
    /// like those with FAT, give new numbers each time that they are connected.
    fn is_same(&self, other: &Self) -> bool {
        let is_number = self.number == other.number;
        let is_path = self.path == other.path;
        match (self.created, other.created) {
            (Some(one), Some(two)) => one == two && (is_number || is_path),
            (None, None) => is_path && self.number == other.number,
            _ => false,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct List {
    version: u32,
    machines: Vec<Known>,
}

impl List {
    fn find(&self, folder: &Known) -> Option<&Known> {
        self.machines.iter().find(|known| known.is_same(folder))
    }

    fn put(&mut self, known: Known) {
        self.machines.retain(|old| !old.is_same(&known));
        if self.machines.len() >= MANY {
            self.machines.retain(|old| Path::new(&old.path).exists());
        }
        self.machines.push(known);
    }
}

/// The file with the machines that count as the person's
#[derive(Clone, Debug)]
pub struct KnownMachines {
    path: PathBuf,
    preferences: PreferencesFile,
    /// The firmware of vBlub, for machines that name another file
    firmware: Option<PathBuf>,
}

impl KnownMachines {
    /// The one that belongs to these preferences
    pub fn beside(preferences: &PreferencesFile) -> Self {
        Self {
            path: preferences.api_folder().with_file_name(FILE),
            preferences: preferences.clone(),
            firmware: None,
        }
    }

    /// With the firmware that belongs to `program`, which is `vblub`
    pub fn with_program(mut self, program: &Path) -> Self {
        self.firmware = included_firmware(program);
        self
    }

    /// None if there is no file yet
    fn read(&self) -> Result<Option<List>, String> {
        let mut json = vec![];
        let file = match files::open_plain(&self.path, File::options().read(true)) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            file => file.map_err(cannot("read", &self.path))?,
        };
        file.take(MAX_FILE)
            .read_to_end(&mut json)
            .map_err(cannot("read", &self.path))?;
        /// Others can have other fields.
        #[derive(Deserialize)]
        struct Numbered {
            version: u32,
        }
        let is_of_trials = |list: Numbered| OF_TRIALS.contains(&list.version);
        if serde_json::from_slice(&json).is_ok_and(is_of_trials) {
            return Ok(None);
        }
        let list = serde_json::from_slice(&json).ok();
        let list = list.filter(|list: &List| list.version == VERSION);
        list.map(Some).ok_or_else(|| {
            format!(
                "{} is damaged or from another version of vBlub",
                self.path.display()
            )
        })
    }

    /// Nobody else changes the file until `change` is done. It gets None if there is no
    /// file yet.
    fn change(&self, change: impl FnOnce(Option<List>) -> Option<List>) -> Result<(), String> {
        if let Some(folder) = self.path.parent() {
            fs::create_dir_all(folder).map_err(cannot("create", folder))?;
        }
        let lock = PathBuf::from(files::lock_file(&text(&self.path)?));
        let mut options = File::options();
        let options = options.create(true).truncate(false).write(true);
        let file = files::open_plain(&lock, options).map_err(cannot("create", &lock))?;
        // Nobody holds it for long.
        match file.lock() {
            Err(error) if error.kind() != ErrorKind::Unsupported => {
                return Err(cannot("lock", &lock)(error));
            }
            _ => {}
        }
        let old = self.read();
        let is_damaged = old.is_err();
        // Then nobody is known, which only leads to questions.
        let Some(mut list) = change(old.unwrap_or_else(|_| Some(List::default()))) else {
            return Ok(());
        };
        if is_damaged {
            let folder = self.path.parent().ok_or("the file is in no folder")?;
            let old = crate::library::free_place(folder, format!("{FILE}.old"));
            crate::library::rename(&self.path, &old)?;
        }
        list.version = VERSION;
        let mut json = serde_json::to_vec_pretty(&list).expect("texts and numbers");
        json.push(b'\n');
        if json.len() as u64 >= MAX_FILE {
            return Err("the list of your machines would get too long".into());
        }
        files::replace(&text(&self.path)?, |file| {
            // The marks of passwords are nobody else's business.
            #[cfg(unix)]
            file.set_permissions(std::os::unix::fs::PermissionsExt::from_mode(0o600))?;
            file.write_all(&json)
        })
    }

    /// Notes something about the machine in this folder, and writes nothing if that was
    /// noted already. Has to come after [`KnownMachines::begin`].
    fn note(&self, folder: &Path, note: impl FnOnce(&mut Known)) -> Result<(), String> {
        let new = Known::new(folder)?;
        if let Ok(None) = self.read() {
            return Err("nobody has noted yet which machines are yours".into());
        }
        self.change(|list| {
            let mut list = list?;
            let old = list.find(&new).cloned();
            let is_there = old.as_ref().is_some_and(|old| old.path == new.path);
            let mut known = Known {
                path: new.path.clone(),
                ..old.unwrap_or(new)
            };
            let before = known.clone();
            note(&mut known);
            if is_there && known == before {
                return None;
            }
            list.put(known);
            Some(list)
        })
    }

    /// The machine in this folder is the person's, and may name these things.
    fn add(&self, folder: &Path, agreed: Vec<Want>) -> Result<(), String> {
        self.note(folder, |known| {
            known.answer = Some(Answer::Theirs);
            known.disc = None;
            known.agreed = agreed;
        })
    }

    /// The new machine in `folder` is the person's, and is about to get another place.
    pub(crate) fn add_for(
        &self,
        library: &Library,
        folder: &Path,
        place: &Path,
    ) -> Result<(), String> {
        self.begin(library)?;
        // The folder can be named through links, but not the last part of it.
        let parent = place.parent().ok_or("the machine is in no folder")?;
        let parent = fs::canonicalize(parent).map_err(cannot("read", parent))?;
        let place = text(&parent.join(place.file_name().unwrap_or_default()))?;
        let entry = Entry {
            id: String::new(),
            folder: folder.into(),
            settings: read_settings(folder),
            newer: None,
        };
        let agreed = self.names(library, &entry, None);
        self.note(folder, |known| {
            known.path = place;
            known.answer = Some(Answer::Theirs);
            known.disc = None;
            known.agreed = agreed;
        })
    }

    /// The person puts this disc into the drive while the machine runs, which `write` does.
    pub(crate) fn put_disc(
        &self,
        folder: &Path,
        new: &Settings,
        write: impl FnOnce() -> Result<(), String>,
    ) -> Result<(), String> {
        let Ok((library, entry)) = look_up(folder) else {
            return write();
        };
        if !self.can_keep(&library, &entry) {
            // Otherwise, only a question comes that nobody needs.
            _ = self.note(folder, |known| known.disc.clone_from(&new.dvd));
            return write();
        }
        self.keep(&library, &entry, names_in(&library, new), write)
    }

    fn known(&self, folder: &Path) -> Known {
        Self::known_in(&self.read(), folder)
    }

    /// What is known of the machine in this folder. If nobody can tell, that is nothing.
    fn known_in(list: &Result<Option<List>, String>, folder: &Path) -> Known {
        let nothing = || Known {
            path: String::new(),
            number: None,
            created: None,
            answer: None,
            disc: None,
            agreed: vec![],
        };
        match list {
            Ok(Some(list)) => {
                let folder = Known::new(folder).ok();
                let known = folder.and_then(|folder| list.find(&folder).cloned());
                known.unwrap_or_else(nothing)
            }
            Ok(None) | Err(_) => nothing(),
        }
    }

    /// What the machine names now, and whether that is all within what the person agreed to
    fn judge(&self, library: &Library, entry: &Entry, known: &Known) -> (Vec<Want>, bool) {
        let wants = self.wants(library, entry, known.disc.as_deref());
        let is_theirs = known.answer == Some(Answer::Theirs) && are_within(&wants, &known.agreed);
        (wants, is_theirs)
    }

    /// Whether the machine in this folder gets what its settings name
    pub(crate) fn is_theirs(&self, folder: &Path) -> bool {
        let Ok((library, entry)) = look_up(folder) else {
            return false;
        };
        // If it fails, no machine is known.
        _ = self.begin(&library);
        let known = self.known(folder);
        self.judge(&library, &entry, &known).1
    }

    /// Has to come before anything else with the machines. The first time, all machines in
    /// the usual folder count as the person's, with what they name then: they had them
    /// before vBlub told machines apart. That is the folder that the settings of vBlub name,
    /// or else the one beside them. If nobody ever used it here, its machines came from
    /// elsewhere, too. The same is true for any other folder, such as one on a stick. If the
    /// drive of the usual folder is not connected, its machines are asked about later:
    /// another drive could have its place by then.
    pub fn begin(&self, library: &Library) -> Result<(), String> {
        if !matches!(self.read(), Ok(None)) {
            return Ok(());
        }
        // Asking the system where the usual folder is would lead tests to the machines of
        // whoever runs them.
        let usual = match self.preferences.read()?.machines {
            Some(chosen) => chosen.into(),
            None => self.path.parent().map(PathBuf::from).unwrap_or_default(),
        };
        let was_used = usual.join("machines").is_dir() && usual.join("library.lock").exists();
        let mut machines = vec![];
        if was_used {
            let own;
            let usual = match usual == library.folder() {
                true => library,
                false => {
                    own = Library::open_existing(&usual)?;
                    &own
                }
            };
            for entry in usual.list()? {
                if let Ok(known) = Known::new(&entry.folder) {
                    machines.push(Known {
                        answer: Some(Answer::Theirs),
                        agreed: self.names(usual, &entry, None),
                        ..known
                    });
                }
            }
        }
        // Another program can have been faster.
        self.change(|list| match list {
            Some(_) => None,
            None => Some(List {
                version: VERSION,
                machines,
            }),
        })
    }

    /// Those that nobody has decided about, by their folders. Also finishes what could not
    /// be done while a machine was on.
    pub fn look(&self, library: &Library) -> Result<BTreeMap<String, Elsewhere>, String> {
        self.begin(library)?;
        let mut all = BTreeMap::new();
        let list = self.read();
        for entry in library.list()? {
            let known = Self::known_in(&list, &entry.folder);
            if entry.settings.is_err() {
                continue;
            }
            let is_refused = known.answer == Some(Answer::Without);
            if is_refused && self.take_out(library, &entry, &known) == Ok(true) {
                continue;
            }
            let (wants, is_theirs) = self.judge(library, &entry, &known);
            // The machine can still be on its way here, so its files say nothing yet.
            if !is_theirs && !wants.is_empty() {
                let was_theirs = known.answer == Some(Answer::Theirs);
                let agreed = was_theirs.then_some(known.agreed);
                let elsewhere = Elsewhere {
                    wants,
                    agreed,
                    is_refused,
                };
                all.insert(entry.id, elsewhere);
            }
        }
        Ok(all)
    }

    /// What nobody has agreed to for this machine. Nothing for one of the person
    pub fn wants_of(&self, library: &Library, entry: &Entry) -> Vec<Want> {
        let known = self.known(&entry.folder);
        match self.judge(library, entry, &known) {
            (_, true) => vec![],
            (wants, false) => wants,
        }
    }

    /// Yes: these machines are the person's and get what their settings name, from the next
    /// start on. Each comes with what the question showed. If there is more now, it stays a
    /// question. Whoever made the machine may know the password for its viewers, so there is
    /// a new one, and the machine may only read its shared folder until the next yes for that.
    pub fn accept(&self, library: &Library, shown: &[(String, Vec<Want>)]) -> Result<(), String> {
        self.begin(library)?;
        let mut result = Ok(());
        for (id, shown) in shown {
            // One that cannot be the person's does not keep the others from it.
            result = result.and(self.accept_one(library, id, shown));
        }
        result
    }

    fn accept_one(&self, library: &Library, id: &str, shown: &[Want]) -> Result<(), String> {
        let entry = library.with_id(id)?;
        let known = self.known(&entry.folder);
        let (wants, is_theirs) = self.judge(library, &entry, &known);
        if is_theirs {
            return Ok(());
        }
        let agreed = known.agreed.as_slice();
        let mut new = shown.iter().chain(&wants);
        let unseen = new.find_map(|want| {
            let is_new = !want.is_within(agreed);
            want.problem()
                .filter(|_| is_new)
                .map(|problem| (want, problem))
        });
        if let Some((want, problem)) = unseen {
            return Err(format!(
                "nobody can see where this leads, because {problem}; choose something else in \
                 the settings of the machine: {want}"
            ));
        }
        self.forbid_writing(&entry.folder)?;
        let password = viewers::renew(library, &entry)?;
        let shown: Vec<_> = shown
            .iter()
            .cloned()
            .map(|mut want| {
                if let (Want::Viewers { password, .. }, Some(new)) = (&mut want, &password) {
                    password.clone_from(new);
                }
                want
            })
            .collect();
        let own = known.disc.clone().into_iter().map(Want::Disc);
        let names = self
            .names(library, &entry, known.disc.as_deref())
            .into_iter();
        // What came after the question is not in there.
        let is_own = |one: &Want| match one {
            Want::Firmware(path) => is_kept(library, path),
            Want::Password(mark) => password.as_ref() == Some(mark),
            _ => false,
        };
        let agreed = names.filter(|one| one.is_within(&shown) || is_own(one));
        self.add(&entry.folder, agreed.chain(own).collect())
    }

    /// Takes back that the machine may write into its shared folder.
    fn forbid_writing(&self, folder: &Path) -> Result<(), String> {
        match self.preferences.read()?.has_share_writer(folder) {
            true => self.preferences.forbid_share_writing(folder),
            false => Ok(()),
        }
    }

    /// No: the settings of the machine lose all of it, and then it counts as the person's.
    /// Returns false if that has to wait until the machine is off.
    pub fn accept_without(&self, library: &Library, id: &str) -> Result<bool, String> {
        let entry = library.with_id(id)?;
        let known = self.known(&entry.folder);
        if self.judge(library, &entry, &known).1 {
            return Ok(true);
        }
        // First, so that it counts whatever happens then
        self.note(&entry.folder, |known| {
            known.answer = Some(Answer::Without);
            known.agreed = vec![];
        })?;
        self.take_out(library, &entry, &known)
    }

    /// Returns false if the machine is on or suspended.
    fn take_out(&self, library: &Library, entry: &Entry, known: &Known) -> Result<bool, String> {
        let condition = library.condition(entry)?;
        if condition != crate::Condition::Off {
            return Ok(false);
        }
        let settings = read_settings(&entry.folder)?;
        // Before the lock of the library, which it needs, too
        let firmware = match is_kept(library, &settings.firmware) {
            true => settings.firmware,
            false => library.keep_firmware(self.firmware.as_ref().ok_or(
                "the machine needs its firmware, which is a file of this computer; choose \
                 another one in its settings, and then say that the machine is yours",
            )?)?,
        };
        let _library = library.lock()?;
        let _claim = claim_folder(&entry.folder)?;
        if run::find_state(&entry.folder).is_some() {
            return Ok(false);
        }
        let without = |settings: &Settings| Settings {
            firmware: firmware.clone(),
            ..without(library, settings, known.disc.as_deref())
        };
        snapshots::change_settings(&entry.folder, without)?;
        viewers::forget(&entry.folder)?;
        assistants::forget(&entry.folder)?;
        self.forbid_writing(&entry.folder)?;
        // Not through `change`: a lock is against accidents, and this was asked for.
        let settings = without(&read_settings(&entry.folder)?);
        write_settings(&entry.folder, &settings)?;
        self.add(&entry.folder, names_in(library, &settings))?;
        Ok(true)
    }

    /// What the person agrees to with a machine: what it wants, and two things that are no
    /// question. One is the password for viewers. The other is its firmware in the folder of
    /// all machines: after that folder has another name, it would be a question, because the
    /// settings still have the old name.
    fn names(&self, library: &Library, entry: &Entry, own: Option<&str>) -> Vec<Want> {
        let mut names = self.wants(library, entry, own);
        let snapshots = library.snapshots(entry).unwrap_or_default();
        let settings = entry.settings.iter();
        for settings in settings.chain(snapshots.iter().map(|one| &one.settings)) {
            let firmware = Want::Firmware(settings.firmware.clone());
            if !names.contains(&firmware) {
                names.push(firmware);
            }
        }
        names.extend(viewers::password_mark(&entry.folder).map(Want::Password));
        names
    }

    /// Without the disc `own`
    fn wants(&self, library: &Library, entry: &Entry, own: Option<&str>) -> Vec<Want> {
        let mut wants = vec![];
        let mut add = |new: Vec<Want>| {
            for want in new {
                if !wants.contains(&want) {
                    wants.push(want);
                }
            }
        };
        if let Ok(settings) = &entry.settings {
            add(wants_in(library, settings, own));
        }
        // Going back to one brings its settings, too.
        for snapshot in library.snapshots(entry).unwrap_or_default() {
            add(wants_in(library, &snapshot.settings, own));
        }
        add(viewers::want_if_on(&entry.folder).into_iter().collect());
        let own = library.assistants(entry).ok();
        let allowed = own.and_then(|own| own.is_allowed_anything());
        add(allowed.map(Want::Assistants).into_iter().collect());
        wants
    }

    /// Whether what the person changes in this machine becomes a part of what they agreed
    /// to: it is theirs, or names nothing at all. Otherwise, its question stays open.
    fn can_keep(&self, library: &Library, entry: &Entry) -> bool {
        // Nobody can tell what the others name.
        if read_settings(&entry.folder).is_err() {
            return false;
        }
        let mut known = self.known(&entry.folder);
        for _ in 0..10 {
            let (wants, is_theirs) = self.judge(library, entry, &known);
            if is_theirs || (known.answer.is_none() && wants.is_empty()) {
                return true;
            }
            // Another change can have noted and written something between the two looks.
            let now = self.known(&entry.folder);
            if now == known {
                break;
            }
            known = now;
        }
        false
    }

    /// The person changes a machine with `write`, which can add these things to what it
    /// names. Nobody asks them about that later. If the list cannot be written, somebody
    /// does.
    pub(crate) fn keep<T>(
        &self,
        library: &Library,
        entry: &Entry,
        adds: Vec<Want>,
        write: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        _ = self.begin(library);
        // It can be another one meanwhile.
        let entry = library.entry(entry.id.clone());
        if !self.can_keep(library, &entry) {
            return write();
        }
        let known = self.known(&entry.folder);
        let is_new = known.answer.is_none();
        let mut adds = adds;
        if is_new {
            // It named nothing else. A password for viewers would be from elsewhere.
            let is_own = |one: &Want| matches!(one, Want::Firmware(it) if is_kept(library, it));
            adds.extend(self.names(library, &entry, None).into_iter().filter(is_own));
        }
        if is_new || !adds.iter().all(|one| known.agreed.contains(one)) {
            _ = self.note(&entry.folder, |known| {
                known.answer = Some(Answer::Theirs);
                known.disc = None;
                known.add(&adds);
            });
        }
        let result = write();
        // What the person took away does not count any more, and neither does what could not
        // be written. If this fails, they agreed to it once. Another program can change the
        // same machine at this moment: it has noted something that the machine does not name
        // yet. So whoever takes that out looks again while nobody else can write the list,
        // and whoever has written the machine puts it back.
        let put_right = |known: &mut Known| {
            let entry = library.entry(entry.id.clone());
            if entry.settings.is_err() {
                return;
            }
            let names = self.names(library, &entry, None);
            known.agreed.retain(|one| names.contains(one));
            if result.is_ok() {
                let named = adds.iter().filter(|one| names.contains(one));
                known.add(named);
            }
        };
        _ = self.note(&entry.folder, put_right);
        result
    }

    /// Whether this is all right for the viewers of a machine that runs
    pub(crate) fn has_agreed_to(&self, folder: &Path, want: &Want) -> bool {
        let known = self.known(folder);
        known.answer == Some(Answer::Theirs) && want.is_within(&known.agreed)
    }

    /// The settings for this start, or None for those that the machine has. Fails if a
    /// suspended machine cannot go on without something that nobody has agreed to.
    pub(crate) fn settings_for(&self, claim: &Claim) -> Result<Option<Settings>, String> {
        let (library, entry) = look_up(&claim.folder)?;
        // If it fails, no machine is known.
        _ = self.begin(&library);
        let known = self.known(&claim.folder);
        let entry = Entry {
            settings: Ok(claim.settings.clone()),
            ..entry
        };
        let (_, is_theirs) = self.judge(&library, &entry, &known);
        let drives = saved_drives(&claim.state());
        let had = |place: &str| {
            let drives = drives.as_ref();
            drives.is_none_or(|drives| drives.iter().any(|drive| drive == place))
        };
        let mut settings = claim.settings.clone();
        // It was suspended before the person agreed, and has no such drive.
        if !had(DISC) {
            settings.dvd = None;
        }
        if !had(REAL_DISK) {
            settings.real_disk = None;
        }
        if is_theirs {
            return Ok((settings != claim.settings).then_some(settings));
        }
        // The yes was for the machine that it was. This start has no shared folder anyway,
        // and a later one only after `accept`, which does not go on without this.
        _ = self.forbid_writing(&claim.folder);
        let new = without(&library, &settings, known.disc.as_deref());
        let needs = [
            settings.dvd.as_ref().filter(|_| new.dvd.is_none()).cloned(),
            settings.real_disk.as_ref().map(ToString::to_string),
            settings.gpu_rom.clone().filter(|_| new.gpu_rom.is_none()),
        ];
        let needs: Vec<_> = needs.iter().flatten().map(|one| plain(one)).collect();
        if drives.is_some() && !needs.is_empty() {
            return Err(format!(
                "this machine comes from elsewhere, and it is suspended with {}. It can only go \
                 on with that. {ACCEPT_ADVICE}. Without them, its suspended state has to be \
                 discarded first",
                needs.join(" and ")
            ));
        }
        if claim.starts_from == StartFrom::Disc && new.dvd.is_none() {
            return Err(format!(
                "this machine comes from elsewhere, so it starts without its disc. {ACCEPT_ADVICE}"
            ));
        }
        if is_kept(&library, &new.firmware) {
            return Ok(Some(new));
        }
        let firmware = self.firmware.as_ref().ok_or_else(|| {
            format!(
                "this machine comes from elsewhere and names a file of this computer as its \
                 firmware, {}, which the system in it could read. {ACCEPT_ADVICE}",
                plain(&new.firmware)
            )
        })?;
        let firmware = text(firmware)?;
        Ok(Some(Settings { firmware, ..new }))
    }
}

/// The library and the machine in this folder
fn look_up(folder: &Path) -> Result<(Library, Entry), String> {
    let library = folder.ancestors().nth(2);
    let library = Library::open_existing(library.ok_or("the machine is in no library")?)?;
    let id = folder.file_name().unwrap_or_default().to_string_lossy();
    let entry = library.entry(id.into());
    Ok((library, entry))
}

/// Whether a path leads to another computer, for Windows. Opening it is enough to tell that
/// computer who the person is.
pub(crate) fn is_remote(path: &str) -> bool {
    let path = path.replace('/', r"\");
    // The second is how Windows itself writes paths, with all that the first can have.
    [r"\\", r"\??\"].iter().any(|start| path.starts_with(start))
}

/// As `vblub` calls them in a saved machine
const DISC: &str = "dvd";
const REAL_DISK: &str = "real-disk";

/// Which drives a saved machine had, or None if there is none or nobody can tell. Then
/// `vblub` says what is wrong. The format is described in `saved.rs` there.
fn saved_drives(state: &Path) -> Option<Vec<String>> {
    #[derive(Deserialize)]
    struct Drive {
        place: String,
    }
    #[derive(Deserialize)]
    struct Description {
        drives: Vec<Drive>,
    }
    const MAX_DESCRIPTION: u32 = 1 << 20;
    let read = || -> io::Result<Vec<u8>> {
        let mut file = files::open_plain(state, File::options().read(true))?;
        let mut start = [0; 12];
        file.read_exact(&mut start)?;
        let (magic, length) = start.split_at(8);
        let length = u32::from_le_bytes(length.try_into().expect("four bytes"));
        if magic != b"vBlubSav" || length > MAX_DESCRIPTION {
            return Err(ErrorKind::InvalidData.into());
        }
        let mut description = vec![0; length as usize];
        file.read_exact(&mut description)?;
        Ok(description)
    };
    let description: Description = serde_json::from_slice(&read().ok()?).ok()?;
    Some(
        description
            .drives
            .into_iter()
            .map(|one| one.place)
            .collect(),
    )
}

/// Whether the firmware is a file that vBlub put into the library
fn is_kept(library: &Library, firmware: &str) -> bool {
    let folder = library.folder().join("firmware");
    let path = Path::new(firmware);
    let is_plain = |path: &Path, is_folder: bool| {
        path.symlink_metadata()
            .is_ok_and(|metadata| metadata.is_dir() == is_folder && !metadata.is_symlink())
    };
    // First of all, it has to be there by its name. No other path is looked at.
    path.parent() == Some(&folder)
        && matches!(path.components().next_back(), Some(Component::Normal(_)))
        && is_plain(&folder, true)
        && is_plain(path, false)
}

/// As disks compare names that do not care about capital letters, which most of Windows and
/// macOS do not. Some also leave out what nobody sees.
fn folded(part: &Component) -> String {
    let name = part.as_os_str().to_string_lossy();
    let name: String = name.chars().filter(|c| !is_hidden(*c)).collect();
    name.to_uppercase().to_lowercase()
}

/// How many parts of a path are the folder of all machines, by one of its two names
fn depth_in(library: &Library, path: &Path) -> Option<usize> {
    let is_in = |root: &PathBuf| {
        let mut parts = path.components();
        root.components().all(|own| {
            let part = parts.next();
            part.is_some_and(|part| folded(&part) == folded(&own))
        })
    };
    let real = library.folder().canonicalize().ok();
    let mut roots = [Some(library.folder().to_path_buf()), real]
        .into_iter()
        .flatten();
    let root = roots.find(is_in)?;
    Some(root.components().count())
}

/// Whether a path could lead into the folder of a machine by another name than the one that
/// [`links`] knows, such as over a link of the system, a share or a short name. Does not
/// look, because that could already tell another computer who the person is.
fn is_unclear(library: &Library, path: &str) -> bool {
    // Windows leaves dots and spaces at the end out, and has names for parts of a folder.
    let is_machines = |part: &Component| {
        let name = folded(part);
        let name = name.split(':').next().unwrap_or_default();
        name.trim_end_matches(['.', ' ']) == "machines"
    };
    let parts: Vec<_> = Path::new(path).components().collect();
    let mut plain = PathBuf::new();
    for (n, part) in parts.iter().enumerate() {
        match part {
            Component::ParentDir => _ = plain.pop(),
            part => plain.push(part),
        }
        if depth_in(library, &plain).is_some() {
            return false;
        }
        // There, files have numbers instead of names.
        let is_of_system = cfg!(unix)
            && ["/proc", "/dev/fd", "/.vol"]
                .iter()
                .any(|own| plain == Path::new(own));
        if is_of_system || (is_machines(part) && parts.len() - n > 2) {
            return true;
        }
    }
    false
}

/// The links that a path goes through in the folder of all machines. A stranger can have
/// brought them, and then the path does not say what the machine gets. Others are the
/// person's own. Only looks at the links and not at where they lead.
fn links(library: &Library, path: &str) -> Vec<Want> {
    let depth_in = |path: &Path| depth_in(library, path);
    let mut wants = vec![];
    let mut path = PathBuf::from(path);
    while wants.len() < MANY_LINKS {
        let mut depth = depth_in(&path);
        if depth.is_none() {
            // It can lead there through another folder and back. From there on, only the
            // disk knows what is above a link.
            let mut plain = PathBuf::new();
            for part in path.components() {
                match part {
                    Component::ParentDir if depth.is_none() => _ = plain.pop(),
                    part => plain.push(part),
                }
                depth = depth.or_else(|| depth_in(&plain));
            }
            path = plain;
        }
        let Some(depth) = depth else {
            break;
        };
        let parts: Vec<_> = path.components().collect();
        let mut place: PathBuf = parts[..depth].iter().collect();
        let mut target = None;
        for (n, part) in parts.iter().enumerate().skip(depth) {
            place.push(part);
            if let Ok(to) = place.read_link() {
                let rest: PathBuf = parts[n + 1..].iter().collect();
                place.pop();
                target = Some((place.join(part), place.join(to), rest));
                break;
            }
        }
        let Some((from, to, rest)) = target else {
            break;
        };
        wants.push(Want::Link {
            from: from.display().to_string(),
            to: to.display().to_string(),
        });
        path = match rest.as_os_str().is_empty() {
            true => to,
            false => to.join(rest),
        };
        // From there on, this function would see no more links.
        let next = path.display().to_string();
        if is_unclear(library, &next) {
            wants.push(Want::Unclear(next));
            break;
        }
    }
    wants
}

/// The same with the firmware, wherever it is; see [`KnownMachines::names`]
pub(crate) fn names_in(library: &Library, settings: &Settings) -> Vec<Want> {
    let mut names = wants_in(library, settings, None);
    let firmware = Want::Firmware(settings.firmware.clone());
    if !names.contains(&firmware) {
        names.push(firmware);
    }
    names
}

fn wants_in(library: &Library, settings: &Settings, own_disc: Option<&str>) -> Vec<Want> {
    let mut wants = vec![];
    wants.extend(settings.shared_folder.clone().map(Want::Folder));
    let disc = settings.dvd.clone();
    wants.extend(
        disc.filter(|disc| Some(&**disc) != own_disc)
            .map(Want::Disc),
    );
    let disk = settings.real_disk.as_ref();
    wants.extend(disk.cloned().map(Want::RealDisk));
    match settings.network {
        Network::None | Network::Isolated => {}
        Network::Nat => wants.push(Want::Internet),
        Network::Between => {
            let name = settings.shared_network.as_ref();
            wants.push(Want::Machines(
                name.map_or(String::new(), |it| it.name.clone()),
            ));
        }
        Network::Host if settings.reach.is_empty() => {}
        Network::Host => {
            wants.push(Want::Reach(
                settings.reach.iter().map(|it| it.here).collect(),
            ));
        }
    }
    if !settings.forwards.is_empty() {
        wants.push(Want::Forwards {
            ports: settings.forwards.iter().map(|it| it.here).collect(),
            network: settings.open_to.map(|network| network.to_string()),
        });
    }
    let rom = settings.gpu_rom.clone();
    let rom = rom.filter(|rom| can_be_remote(library, rom));
    wants.extend(rom.map(Want::CardRom));
    if !is_kept(library, &settings.firmware) {
        wants.push(Want::Firmware(settings.firmware.clone()));
    }
    let mut more = vec![];
    for want in &wants {
        if let Want::Folder(path) | Want::Disc(path) | Want::Firmware(path) | Want::CardRom(path) =
            want
        {
            more.extend(links(library, path));
            more.extend(is_unclear(library, path).then(|| Want::Unclear(path.clone())));
        }
    }
    wants.extend(more);
    wants
}

/// Whether a path leads to another computer, or goes through something in the folder of a
/// machine that could lead there
fn can_be_remote(library: &Library, path: &str) -> bool {
    is_remote(path) || is_unclear(library, path) || !links(library, path).is_empty()
}

/// The settings without everything that [`Want`] has, except for the firmware
fn without(library: &Library, settings: &Settings, own_disc: Option<&str>) -> Settings {
    let network = match settings.network {
        Network::None => Network::None,
        _ => Network::Isolated,
    };
    let (disc, rom) = (settings.dvd.clone(), settings.gpu_rom.clone());
    Settings {
        network,
        reach: vec![],
        forwards: vec![],
        open_to: None,
        shared_folder: None,
        shared_network: None,
        real_disk: None,
        dvd: disc.filter(|disc| Some(&**disc) == own_disc),
        gpu_rom: rom.filter(|rom| !can_be_remote(library, rom)),
        ..settings.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread, time::Duration};

    #[test]
    fn texts_of_strangers_are_harmless() {
        let shown = |path: &str| Want::Disc(path.into()).to_string();
        assert_eq!(shown("/a b.iso"), "The disc /a b.iso");
        assert_eq!(shown("/a\n\u{202e}b"), "The disc /a\u{fffd}\u{fffd}b");
        let long = shown(&format!("/start{}end", "x".repeat(60_000)));
        assert!(long.contains("/start") && long.ends_with("end"));
        assert!(long.chars().count() < 1020);
    }

    #[test]
    fn paths_hide_nothing() {
        for (path, expected) in [
            ("/a/./b//c/.", "/a/b/c/"),
            ("/a/../b", "/a/../b"),
            ("//server/share", "//server/share"),
            ("/.hidden/..x/.", "/.hidden/..x/"),
            ("/", "/"),
            ("", ""),
        ] {
            assert_eq!(tidy(path), expected, "{path}");
        }
        let hidden = format!("/games{0}/../documents{0}", "/.".repeat(4000));
        let shown = Want::Folder(hidden).to_string();
        assert_eq!(shown, "Your folder /games/../documents/");
    }

    #[test]
    fn only_more_is_a_question() {
        let forwards = |ports: &[u16], network: Option<&str>| Want::Forwards {
            ports: ports.into(),
            network: network.map(String::from),
        };
        let viewers = |port, can_use, password: &str| Want::Viewers {
            port,
            can_use,
            password: password.into(),
        };
        let home = Some("192.168.1.0/24");
        let may = |all: &[crate::Ability]| Want::Assistants(all.iter().copied().collect());
        let (see, delete) = (crate::Ability::See, crate::Ability::Delete);
        // Two snapshots with different ports
        let agreed = [
            forwards(&[8022], home),
            forwards(&[8080], None),
            Want::Reach(vec![1, 2]),
            may(&[see]),
            viewers(5910, false, "one"),
            viewers(5911, true, "one"),
            Want::Disc("/disc".into()),
        ];
        for one in [
            forwards(&[8022], None),
            forwards(&[8080, 8022], None),
            Want::Reach(vec![2]),
            may(&[]),
            viewers(5910, false, "one"),
            viewers(5911, false, "one"),
            Want::Unclear("/disc".into()),
        ] {
            assert!(one.is_within(&agreed), "{one:?}");
        }
        for one in [
            forwards(&[8080], home),
            forwards(&[8022], Some("10.0.0.0/8")),
            forwards(&[8022, 22], None),
            Want::Reach(vec![1, 3]),
            may(&[see, delete]),
            viewers(5910, true, "one"),
            viewers(5910, false, "two"),
            viewers(5912, false, "one"),
            Want::Unclear("/other".into()),
            Want::Internet,
        ] {
            assert!(!one.is_within(&agreed), "{one:?}");
        }
    }

    /// With paths as Linux and macOS have them
    #[cfg(unix)]
    #[test]
    fn other_names_of_the_library_are_seen() {
        let name = format!("vblub-unclear-{}", std::process::id());
        let folder = std::env::temp_dir().join(name);
        let library = Library::open(&folder).unwrap();
        let own = folder.canonicalize().unwrap();
        let own = own.display();
        let is = |path: &str| is_unclear(&library, path);
        let unclear = [
            "/mnt/other/machines/game/Game.iso".into(),
            "/mnt/other/MACHINE\u{17f}/game/Game.iso".into(),
            "/mnt/other/mach\u{200c}ines/game/Game.iso".into(),
            "/mnt/machines./game/Game.iso".into(),
            format!("/mnt/machines/game/link/../../../..{own}/disc.iso"),
            format!("/mnt/..{own}x/machines/game/Game.iso"),
        ];
        let clear = [
            "/home/me/machines/disc.iso".into(),
            "/home/me/my machines/a/disc.iso".into(),
            "/home/me/disc.iso".into(),
            format!("{own}/machines/game/Game.iso"),
            format!("/mnt/..{own}/machines/game/Game.iso"),
        ];
        let result: Vec<_> = unclear.iter().chain(&clear).map(|path| is(path)).collect();
        let system = ["/proc/self/fd/3", "/dev/fd/3", "/.vol/1/2"].map(is);
        std::fs::remove_dir_all(&folder).unwrap();
        for (path, result) in unclear.iter().chain(&clear).zip(result) {
            assert_eq!(result, unclear.contains(path), "{path}");
        }
        assert_eq!(system, [true; 3]);
    }

    #[test]
    fn paths_to_other_computers_are_seen() {
        for path in [
            r"\\server\share\rom",
            "//server/share/rom",
            r"\/server\rom",
            r"\\?\UNC\server\share\rom",
            r"\??\UNC\server\share\rom",
        ] {
            assert!(is_remote(path), "{path}");
        }
        for path in ["/roms/rom", r"C:\roms\rom", "", "/"] {
            assert!(!is_remote(path), "{path}");
        }
    }

    /// Another change of the same machine has looked at it before this one is written, and
    /// writes the list after that.
    #[test]
    fn a_change_meanwhile_takes_nothing_out() {
        let top = std::env::temp_dir().join(format!("vblub-meanwhile-{}", std::process::id()));
        _ = fs::remove_dir_all(&top);
        fs::create_dir(&top).unwrap();
        fs::write(top.join("rom"), "private").unwrap();
        let library = Library::open(&top.join("own")).unwrap();
        let file = PreferencesFile::in_folder(&top.join("home"));
        let own = text(&top.join("own")).unwrap();
        file.change(|all| all.machines = Some(own)).unwrap();
        let known = KnownMachines::beside(&file);
        known.begin(&library).unwrap();
        let library = library.knowing(Some(known.clone()));
        let firmware = library.keep_firmware(&top.join("rom")).unwrap();
        let settings = |network| Settings {
            network,
            ..Settings::new("Game".into(), crate::System::MacOsX, firmware.clone())
        };
        let entry = library
            .create(&settings(Network::Isolated), 1 << 20)
            .unwrap();
        let new = settings(Network::Nat);

        let (has_list, list_taken) = mpsc::channel();
        let (is_written, written) = mpsc::channel();
        thread::scope(|scope| {
            let list = known.clone();
            let other = move || {
                list.change(|list| {
                    let mut list = list.unwrap();
                    for machine in &mut list.machines {
                        machine.agreed.retain(|one| *one != Want::Internet);
                    }
                    has_list.send(()).unwrap();
                    written.recv().unwrap();
                    thread::sleep(Duration::from_millis(200));
                    Some(list)
                })
            };
            let write = || {
                scope.spawn(move || other().unwrap());
                list_taken.recv().unwrap();
                write_settings(&entry.folder, &new)?;
                is_written.send(()).unwrap();
                Ok(())
            };
            let adds = names_in(&library, &new);
            known.keep(&library, &entry, adds, write).unwrap();
        });
        let entry = library.with_id(&entry.id).unwrap();
        assert_eq!(known.wants_of(&library, &entry), []);
        fs::remove_dir_all(&top).unwrap();
    }
}
