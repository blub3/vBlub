//! Decides what other programs of the user may do. Every request of theirs comes here
//! before anything happens, and nothing else decides about it: the host only takes
//! what is [`Permitted`], and only this file can make that.
//!
//! It runs on the thread that reads from the program, because it reads files and
//! waits for the list of what assistants did. The host must not wait for a disk.
//!
//! Whoever gives assistants more rights here has to look at every request that names
//! a file. An assistant could put any file of the user before a guest that it
//! controls, and read it there. So assistants name no paths at all, and hear of none.

use super::{
    Abilities, Ability, AssistantSettings, AssistantsFile, MachineAssistants, Ticket, What,
    log::{self, Deed, Log},
    read,
};
use crate::{
    Entry, KnownMachines, Library, PreferencesFile, StartFrom,
    api::{
        Answer, Caller, Change, KnownDisc, KnownMachine, KnownSettings, KnownSnapshot, New,
        Request, RequestMessage,
    },
    discs, images,
    library::{is_link, read_settings, refuse_link, text},
    snapshots,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    env, fs,
    path::{Component, Path, PathBuf},
    sync::{Mutex, MutexGuard, PoisonError},
    time::SystemTime,
};
use vblub_control::{ErrorKind, MAX_LINE, to_line};
use vblub_mcp::plain;

type Refused = (ErrorKind, String);

const MAX_PROGRAM: usize = 60;
/// What is left of a long text, in bytes. It can come from a machine's process, and
/// whoever looks through it has other things to do.
const MAX_TEXT: usize = 1 << 10;
/// Machines that one connection can come to. All of them are looked at all the time.
const MAX_USED: usize = 256;

/// What assistants may do with the machines that they may use at all, by the names of
/// their folders
pub(crate) type May = BTreeMap<String, Abilities>;

/// What an assistant may do now
pub(crate) enum Look {
    /// Everything is off, or it is gone.
    Nothing,
    /// With the machines that it used. Those that it may not use any more have None.
    Machines(BTreeMap<String, Option<Abilities>>),
}

impl Look {
    pub fn is_nothing(&self) -> bool {
        matches!(self, Self::Nothing)
    }

    /// None if nobody has looked at this machine. The assistant can have come to it
    /// only a moment ago.
    pub fn at(&self, machine: &str) -> Option<Option<&Abilities>> {
        match self {
            Self::Nothing => Some(None),
            Self::Machines(all) => Some(all.get(machine)?.as_ref()),
        }
    }
}

/// A program that has said hello
pub(crate) struct Visitor {
    pub caller: Caller,
    /// What it calls itself
    program: String,
    /// The machines that it was allowed something with
    used: Mutex<BTreeSet<String>>,
}

/// An assistant that said something, also if everything was refused
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Heard {
    /// What its program calls itself
    pub program: String,
    /// In seconds since 1970
    pub time: u64,
}

/// A request that may be done now
pub(crate) struct Permitted {
    message: RequestMessage,
    /// The machines that the caller may know of. None for a person, who may know all.
    may: Option<May>,
    /// Where the switches of the machine were
    library: Option<PathBuf>,
    ticket: Option<Ticket>,
    /// If it needs only files
    answer: Option<Answer>,
    extras: Extras,
}

/// What only this side of the request knows
#[derive(Default)]
pub(crate) struct Extras {
    /// The path for [`Request::InsertDisc`] and [`Request::CreateMachine`]
    pub disc: Option<String>,
    /// Whether [`Request::ChangeSettings`] may open ports to the network at home
    pub opens: bool,
    /// What [`AssistantSettings::uses_own`] can allow at most with the machine that an
    /// assistant makes
    pub made: Option<Abilities>,
}

impl Permitted {
    pub fn id(&self) -> u64 {
        self.message.id
    }

    pub fn machine(&self) -> Option<&str> {
        self.message.machine.as_deref()
    }

    /// Which switch it needs, besides those for everything and for the machine
    pub fn needs(&self) -> Option<Ability> {
        match need_of(&self.message.request, self.machine()) {
            Need::Quietly(ability) | Need::Noted(ability, _) => Some(ability),
            Need::Nothing | Need::Machine | Need::Program(..) | Need::Never(_) => None,
        }
    }

    /// Whether it was decided for the machines in this folder
    pub fn is_for(&self, library: Option<&Path>) -> bool {
        self.may.is_none() || self.library.as_deref() == library
    }

    pub fn take_ticket(&mut self) -> Option<Ticket> {
        self.ticket.take()
    }

    /// If there is nothing left to do
    pub fn take_answer(&mut self) -> Option<Answer> {
        self.answer.take()
    }

    pub fn into_parts(self) -> (RequestMessage, Option<May>, Extras) {
        (self.message, self.may, self.extras)
    }
}

/// What a request of an assistant needs, besides the switch for all of it
enum Need {
    /// Not even a machine
    Nothing,
    /// That assistants may use the machine
    Machine,
    /// This, too, and nobody has to hear of it
    Quietly(Ability),
    /// Its line in the list comes first.
    Noted(Ability, Deed),
    /// A switch that is not about one machine. If the request names one, assistants have
    /// to be allowed to use it. Its line in the list comes first, too.
    Program(Switch, Deed),
    Never(&'static str),
}

#[derive(Clone, Copy)]
enum Switch {
    Create,
    /// With the internet or a disc, which "Settings and discs" is about
    CreateWithMore,
    EmptyTrash,
}

impl Switch {
    fn check(self, all: &AssistantSettings) -> Result<(), String> {
        let label = match self {
            Self::Create | Self::CreateWithMore if !all.creates => "Create machines",
            Self::EmptyTrash if !all.empties_trash => "Empty the trash",
            Self::CreateWithMore if !all.abilities.contains(&Ability::Settings) => {
                Ability::Settings.label()
            }
            _ => return Ok(()),
        };
        Err(format!(
            "{label:?} is off; the person can change that in the settings of vBlub, under \"AI \
             assistants\""
        ))
    }
}

/// Without a pattern for "the rest", so that whoever adds a request has to decide.
fn need_of(request: &Request, machine: Option<&str>) -> Need {
    match request {
        Request::Hello { .. } | Request::Machines | Request::AllMachines => Need::Nothing,
        Request::Follow if machine.is_some() => Need::Machine,
        Request::Follow => Need::Never("assistants have to say which machine they follow"),
        Request::Start { from } => Need::Noted(
            Ability::Power,
            match from {
                StartFrom::Usual => Deed::Start,
                StartFrom::Disc => Deed::StartFromDisc,
            },
        ),
        Request::Pause => Need::Noted(Ability::Power, Deed::Pause),
        Request::Resume => Need::Noted(Ability::Power, Deed::Resume),
        Request::Reset => Need::Noted(Ability::Power, Deed::Reset),
        Request::ShutDown => Need::Noted(Ability::Power, Deed::ShutDown),
        Request::Suspend => Need::Noted(Ability::Power, Deed::Suspend),
        Request::PowerOff => Need::Noted(Ability::Power, Deed::PowerOff),
        Request::Snapshot { .. } => Need::Noted(Ability::Snapshots, Deed::Snapshot),
        Request::GoBack { .. } => Need::Noted(Ability::Snapshots, Deed::GoBack),
        // What is in the answer depends on the switches; see `description`.
        Request::Describe => Need::Machine,
        Request::ChangeSettings(_) => Need::Noted(Ability::Settings, Deed::ChangeSettings),
        Request::Discs => Need::Noted(Ability::Settings, Deed::ListDiscs),
        Request::InsertDisc { name: Some(_) } => Need::Noted(Ability::Settings, Deed::InsertDisc),
        Request::InsertDisc { name: None } => Need::Noted(Ability::Settings, Deed::EmptyDrive),
        Request::CreateMachine(new) => Need::Program(
            match new.internet || new.disc.is_some() {
                true => Switch::CreateWithMore,
                false => Switch::Create,
            },
            Deed::CreateMachine,
        ),
        Request::CopyMachine { .. } => Need::Program(Switch::Create, Deed::CopyMachine),
        Request::DeleteMachine => Need::Noted(Ability::Delete, Deed::DeleteMachine),
        Request::EmptyTrash { .. } => Need::Program(Switch::EmptyTrash, Deed::EmptyTrash),
        Request::Key { .. }
        | Request::MovePointer { .. }
        | Request::MovePointerBy { .. }
        | Request::PointerButton { .. }
        | Request::Scroll { .. } => Need::Noted(Ability::Use, Deed::Use),
        Request::Type { .. } => Need::Noted(Ability::Use, Deed::Type),
        Request::ReleaseKeys | Request::StopTyping => Need::Quietly(Ability::Use),
        Request::Picture => Need::Noted(Ability::See, Deed::See),
        Request::ChangeDisc { path: None } => Need::Noted(Ability::Settings, Deed::EmptyDrive),
        Request::ChangeDisc { path: Some(_) } => Need::Never("assistants cannot name files"),
        Request::Serial { .. } => Need::Never("assistants cannot use the serial port"),
        // It is about the loudspeakers of this computer, not about the machine.
        Request::Mute { .. } => Need::Never("only the person switches the sound on and off"),
        // It cannot be taken back, and what is on the disk is the person's.
        Request::GoOnWithoutRealDisk => {
            Need::Never("only the person decides about the real disk of a machine")
        }
        Request::LookAgain => Need::Never("assistants cannot say that something changed"),
        Request::Unknown => Need::Never("this version does not know the request"),
    }
}

/// Why nobody comes in or does anything
const ALL_OFF: &str = "AI assistants may not use vBlub; the person can change that in the \
     settings of vBlub, under \"AI assistants\"";

pub(crate) struct Gate {
    /// Without a place for them, nothing is allowed.
    file: Option<AssistantsFile>,
    /// Where the folder of discs is, and what machines may do at all
    preferences: Option<PreferencesFile>,
    /// Which machines are the person's
    known: Option<KnownMachines>,
    log: Option<Log>,
    /// Where the machines are
    library: Mutex<Option<PathBuf>>,
    /// Only in memory. It is a sign for the person who connects an assistant, not a
    /// part of the list.
    heard: Mutex<Option<Heard>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nobody leaves anything half done in there.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The folder of a machine, if the name can be one of a machine. Nobody follows a link
/// there, see [`Library::list`].
fn folder_of(library: &Path, machine: &str) -> Option<PathBuf> {
    let mut parts = Path::new(machine).components();
    let is_name = matches!(parts.next(), Some(Component::Normal(name)) if name == machine);
    let is_machine = is_name && parts.next().is_none() && !machine.starts_with('.');
    let folder = is_machine.then(|| library.join("machines").join(machine));
    folder.filter(|folder| !is_link(folder))
}

/// None if assistants may not use the machine at all, and also if nobody can tell
pub(super) fn abilities(
    all: &AssistantSettings,
    known: Option<&KnownMachines>,
    folder: &Path,
) -> Option<Abilities> {
    refuse_link(folder).ok()?;
    // Many disks do not care about capital letters. Only the name in the list counts,
    // or one machine would have many names.
    let real = folder.canonicalize().ok()?;
    if real.file_name() != folder.file_name() {
        return None;
    }
    let own: MachineAssistants = read(&folder.join(super::FILE)).ok()??;
    // Somebody else could have allowed it.
    if known.is_some_and(|known| !known.is_theirs(folder)) {
        return None;
    }
    let choice = own.choice(all);
    let abilities = choice.abilities.intersection(&all.abilities);
    (all.is_on && choice.is_on).then(|| abilities.copied().collect())
}

/// Whether the switches are enough for something, or why not
fn judge(
    need: &Need,
    all: &AssistantSettings,
    machine: Option<&str>,
    rights: Option<&Abilities>,
) -> Result<(), String> {
    if let Need::Program(switch, _) = need {
        switch.check(all)?;
        if machine.is_none() {
            return Ok(());
        }
    }
    let ability = match (need, rights) {
        (Need::Nothing, _) | (Need::Machine | Need::Program(..), Some(_)) => return Ok(()),
        (Need::Never(why), _) => return Err((*why).to_string()),
        // Also for one that is not there, so that nobody learns of the others.
        (_, None) => {
            let name = plain(machine.unwrap_or_default(), MAX_PROGRAM);
            return Err(format!(
                "there is no machine with the id {name:?} that assistants may use; the list of \
                 machines has the ids. The person can allow a machine on its page, under \"AI \
                 assistants\""
            ));
        }
        (Need::Quietly(ability) | Need::Noted(ability, _), Some(rights)) => {
            if rights.contains(ability) {
                return Ok(());
            }
            ability
        }
    };
    let label = ability.label();
    Err(if all.abilities.contains(ability) {
        format!(
            "{label:?} is off for this machine; the person can change that on its page, under \
             \"AI assistants\""
        )
    } else {
        format!(
            "{label:?} is off for all machines; the person can change that in the settings of \
             vBlub, under \"AI assistants\""
        )
    })
}

fn failed(problem: String) -> Refused {
    (ErrorKind::Failed, problem)
}

/// All machines, or those that an assistant may use, who has these switches
fn all_known(
    all: Option<&AssistantSettings>,
    known: Option<&KnownMachines>,
    library: &Library,
) -> Result<Answer, String> {
    let (mut machines, mut others) = (vec![], 0);
    let entries = library.list()?;
    let conditions = library.conditions(&entries)?;
    for (entry, condition) in entries.into_iter().zip(conditions) {
        let may = match all {
            Some(all) => abilities(all, known, &entry.folder),
            None => Some(Abilities::new()),
        };
        if let (Some(may), Ok(settings)) = (may, &entry.settings) {
            machines.push(KnownMachine {
                machine: entry.id,
                name: settings.name.clone(),
                system: settings.system,
                condition,
                template: settings.template,
                may,
            });
        } else {
            others += 1;
        }
    }
    Ok(Answer::AllMachines { machines, others })
}

/// A machine, as far as somebody with these rights may know it. None may know all.
fn description(
    library: &Library,
    machine: &str,
    rights: Option<&Abilities>,
) -> Result<Answer, String> {
    let may = |ability| rights.is_none_or(|rights| rights.contains(&ability));
    let entry = library.with_id(machine)?;
    let settings = may(Ability::Settings).then(|| {
        let settings = entry.settings.clone()?;
        let [disk, second_disk] = library.disk_sizes(&entry);
        let disc = settings.dvd.as_deref().map(Path::new);
        // The folder has the name of the user in it.
        let disc = disc.and_then(|disc| disc.file_name()?.to_str());
        Ok::<_, String>(KnownSettings {
            system: settings.system,
            locked: settings.locked,
            memory: settings.memory,
            processor: settings.processor,
            network: settings.network,
            open: settings.open_to.is_some(),
            disk,
            second_disk,
            disc: disc.map(String::from),
            name: settings.name,
            forwards: settings.forwards,
        })
    });
    let snapshots = may(Ability::Snapshots).then(|| {
        let all = library.snapshots(&entry)?.into_iter();
        let known = all.map(|one| KnownSnapshot {
            name: one.name,
            time: one.time,
            has_memory: one.has_memory,
            is_automatic: one.is_automatic,
        });
        Ok::<_, String>(known.collect())
    });
    Ok(Answer::Description {
        settings: settings.transpose()?,
        snapshots: snapshots.transpose()?,
    })
}

/// What an assistant can get with its copy of a machine that it has these rights for. The
/// copy has the same disks, so whoever may not look at the one may not look at the other.
fn most_for_copy(rights: &Abilities) -> Abilities {
    let shows = [Ability::See, Ability::Use, Ability::Settings];
    let all = Ability::ALL.into_iter();
    all.filter(|one| !shows.contains(one) || rights.contains(one))
        .collect()
}

/// As many as fit into one line
fn some_discs(mut discs: Vec<KnownDisc>) -> Answer {
    let mut bytes = 0;
    let fitting = discs.iter().take_while(|disc| {
        bytes += to_line(disc).map_or(MAX_LINE, |line| line.len());
        bytes <= MAX_LINE / 2
    });
    let fitting = fitting.count();
    let others = discs.split_off(fitting).len();
    Answer::Discs { discs, others }
}

/// Leaves places for snapshots to the person.
fn check_places(request: &Request, folder: Option<&Path>) -> Result<(), Refused> {
    match (request, folder) {
        // Going back keeps what is there now as one.
        (Request::Snapshot { .. } | Request::GoBack { .. }, Some(folder)) => {
            snapshots::check_for_assistant(folder).map_err(|problem| (ErrorKind::Failed, problem))
        }
        _ => Ok(()),
    }
}

/// Without any path, and without the names of the files, which are private as well. A
/// path in quotes ends with them. Of any other, nobody can tell where it ends, so only
/// a reason after the last colon stays.
fn without_paths(text: &str, folders: &[&str]) -> String {
    let mut result = String::new();
    let mut rest = text;
    while let Some(start) = path_in(rest, folders) {
        let (before, path) = rest.split_at(start);
        result += before;
        result += "(a file)";
        rest = match before.ends_with('"') {
            true => &path[end_of_quote(path)..],
            false => reason_after(path),
        };
    }
    result + rest
}

/// Where the first quote is that is not a part of the text in quotes
fn end_of_quote(text: &str) -> usize {
    let mut is_escaped = false;
    let end = text.char_indices().find(|(_, c)| {
        let is_end = *c == '"' && !is_escaped;
        is_escaped = *c == '\\' && !is_escaped;
        is_end
    });
    end.map_or(text.len(), |(at, _)| at)
}

/// ": gone" of "/a/b: gone". With something like a path in it, the colon can be in the
/// name of a folder.
fn reason_after(path: &str) -> &str {
    let reason = path.rfind(": ").map_or("", |at| &path[at..]);
    if reason.contains(['/', '\\', '"']) {
        return "";
    }
    reason
}

/// The beginning of a text, not longer than this many bytes
fn beginning(text: &str, most: usize) -> &str {
    &text[..text.floor_char_boundary(most)]
}

/// Where the first one begins: "/x", "\\\\x" or "C:\\x" at the beginning of a word, or
/// one of these folders anywhere
fn path_in(text: &str, folders: &[&str]) -> Option<usize> {
    let known = folders.iter().filter_map(|folder| text.find(folder));
    let mut before = ' ';
    let other = text.char_indices().find_map(|(at, c)| {
        let is_first = !before.is_alphanumeric() && !matches!(before, ')' | '/' | '.');
        before = c;
        let rest = &text[at..];
        let mut next = rest.chars().skip(1);
        let is_path = match c {
            '/' | '\\' => next.next().is_some_and(|next| !next.is_whitespace()),
            _ => c.is_ascii_alphabetic() && rest[1..].starts_with(":\\"),
        };
        (is_first && is_path).then_some(at)
    });
    known.chain(other).min()
}

impl Gate {
    pub fn new(preferences: Option<&PreferencesFile>) -> Self {
        let file = preferences.map(AssistantsFile::beside);
        Self {
            log: file.as_ref().map(Log::start),
            file,
            preferences: preferences.cloned(),
            known: preferences.map(KnownMachines::beside),
            library: Mutex::default(),
            heard: Mutex::default(),
        }
    }

    pub fn use_library(&self, library: PathBuf) {
        *lock(&self.library) = Some(library);
    }

    /// All switches as they are at this moment. None if everything is off
    fn settings(&self) -> Option<AssistantSettings> {
        let all = self.file.as_ref()?.read().ok()?;
        all.is_on.then_some(all)
    }

    /// Whether somebody may come in, who says to be this program
    pub fn greet(&self, caller: Caller, program: &str) -> Result<Visitor, String> {
        let program = plain(program, MAX_PROGRAM);
        let nameless = program.is_empty();
        let visitor = Visitor {
            caller,
            program: if nameless { "No name".into() } else { program },
            used: Mutex::default(),
        };
        // Before the switches: whoever connects one wants to see this most when it is
        // refused.
        self.hear(&visitor);
        match caller {
            Caller::Assistant if self.settings().is_none() => Err(ALL_OFF.into()),
            Caller::Person | Caller::Assistant => Ok(visitor),
        }
    }

    fn abilities(&self, all: &AssistantSettings, folder: &Path) -> Option<Abilities> {
        abilities(all, self.known.as_ref(), folder)
    }

    fn hear(&self, visitor: &Visitor) {
        if visitor.caller == Caller::Assistant {
            let time = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
            *lock(&self.heard) = Some(Heard {
                program: visitor.program.clone(),
                time: time.as_secs(),
            });
        }
    }

    /// The last assistant that said something here
    pub fn last_heard(&self) -> Option<Heard> {
        lock(&self.heard).clone()
    }

    /// What an assistant may still do with the machines that it used
    pub fn look(&self, visitor: &Visitor) -> Look {
        // Those that it comes to meanwhile are for the next time.
        let used = lock(&visitor.used).clone();
        let Some(all) = self.settings() else {
            return Look::Nothing;
        };
        let library = lock(&self.library).clone();
        let look = |machine: &str| self.abilities(&all, &folder_of(library.as_ref()?, machine)?);
        let rights = used.into_iter().map(|machine| {
            let now = look(&machine);
            (machine, now)
        });
        Look::Machines(rights.collect())
    }

    /// The path of an image that somebody chose by its name
    fn disc(&self, name: &str, library: Option<&Path>) -> Result<String, String> {
        let path = discs::place(&self.discs_folder()?, library, name)?;
        images::check_disc(&path)?;
        text(&path)
    }

    /// With its memory, a snapshot brings back the disc of its time, which the person can
    /// have taken out since then. An assistant gets it only if it could put it into the
    /// drive itself.
    fn check_old_disc(
        &self,
        entry: &Entry,
        snapshot: &str,
        rights: Option<&Abilities>,
        library: Option<&Path>,
    ) -> Result<(), Refused> {
        let now = entry
            .settings
            .as_ref()
            .map_err(|text| failed(text.clone()))?;
        let snapshot = snapshots::named(&entry.folder, snapshot).map_err(failed)?;
        let Some(disc) = snapshot.settings_after(now).dvd else {
            return Ok(());
        };
        if now.dvd.as_ref() == Some(&disc) {
            return Ok(());
        }
        let refuse = |reason: String| Err((ErrorKind::NotAllowed, reason));
        if !rights.is_some_and(|rights| rights.contains(&Ability::Settings)) {
            return refuse(format!(
                "this snapshot puts another disc into the drive, and {:?} is off for this \
                 machine; the person can go back to it",
                Ability::Settings.label()
            ));
        }
        let name = Path::new(&disc).file_name().and_then(|name| name.to_str());
        let known = name.and_then(|name| self.disc(name, library).ok());
        let real = |path: &str| fs::canonicalize(path).ok();
        // A file with the same name can be in another folder.
        if known.is_some_and(|known| real(&known).is_some_and(|file| Some(file) == real(&disc))) {
            return Ok(());
        }
        refuse(
            "this snapshot puts a disc into the drive that is not in the folder of discs and \
             ROMs, so only the person can go back to it"
                .into(),
        )
    }

    fn discs_folder(&self) -> Result<PathBuf, String> {
        let preferences = self.preferences.as_ref().map(PreferencesFile::read);
        let folder = preferences.transpose()?.and_then(|all| all.files);
        folder.map(PathBuf::from).ok_or_else(|| {
            "the person has not chosen a folder of discs and ROMs; they can do that in the settings \
             of vBlub"
                .into()
        })
    }

    /// Whether ports may be opened to the network at home: both switches for that are on.
    fn opens(&self, all: &AssistantSettings) -> bool {
        let preferences = self.preferences.as_ref().map(PreferencesFile::read);
        let may = preferences.is_some_and(|all| all.is_ok_and(|all| all.allowed.home_network));
        all.opens_machines && may
    }

    /// The answer, if the files are enough for it, and what the host needs from them
    /// otherwise. Without `all`, a person asks.
    fn prepare(
        &self,
        message: &RequestMessage,
        all: Option<&AssistantSettings>,
        rights: Option<&Abilities>,
        library: Option<&Path>,
    ) -> Result<(Option<Answer>, Extras), Refused> {
        let mut extras = Extras::default();
        let open = || {
            let none = || (ErrorKind::NotNow, "there are no machines yet".to_string());
            Library::open_existing(library.ok_or_else(none)?).map_err(failed)
        };
        let unreadable = |_| failed("the machines cannot be read".into());
        let answer = match &message.request {
            Request::AllMachines => {
                let library = open().map_err(|(kind, text)| match kind {
                    ErrorKind::Failed => unreadable(text),
                    kind => (kind, text),
                })?;
                Some(all_known(all, self.known.as_ref(), &library).map_err(unreadable)?)
            }
            Request::Describe => {
                let machine = message.machine.as_deref().unwrap_or_default();
                // Nobody has rights without the machine, but an empty set is nothing at all.
                let none = Abilities::new();
                let rights = all.map(|_| rights.unwrap_or(&none));
                Some(description(&open()?, machine, rights).map_err(failed)?)
            }
            Request::Discs => {
                let discs = discs::find(&self.discs_folder().map_err(failed)?, library);
                Some(some_discs(discs.map_err(failed)?))
            }
            Request::InsertDisc { name: Some(name) } => {
                extras.disc = Some(self.disc(name, library).map_err(failed)?);
                None
            }
            Request::CreateMachine(new) => {
                let disc = new.disc.as_ref().map(|name| self.disc(name, library));
                extras.disc = disc.transpose().map_err(failed)?;
                extras.made = all.map(|_| Ability::ALL.into());
                None
            }
            Request::CopyMachine { .. } => {
                let none = Abilities::new();
                extras.made = all.map(|_| most_for_copy(rights.unwrap_or(&none)));
                None
            }
            Request::ChangeSettings(_) => {
                extras.opens = all.is_none_or(|all| self.opens(all));
                None
            }
            Request::GoBack { snapshot } if all.is_some() => {
                let machine = message.machine.as_deref().unwrap_or_default();
                let entry = open()?.with_id(machine).map_err(failed)?;
                self.check_old_disc(&entry, snapshot, rights, library)?;
                None
            }
            _ => None,
        };
        Ok((answer, extras))
    }

    /// Decides again about a request of an assistant that had to wait. It is in the
    /// list already.
    pub fn renew(&self, permitted: Permitted) -> Result<Permitted, Refused> {
        let not_allowed = |reason: String| (ErrorKind::NotAllowed, reason);
        let all = self.settings().ok_or_else(|| not_allowed(ALL_OFF.into()))?;
        let Permitted {
            message, library, ..
        } = permitted;
        let machine = message.machine.as_deref();
        let folder = library.as_deref().zip(machine);
        let folder = folder.and_then(|(library, machine)| folder_of(library, machine));
        let rights = folder
            .as_ref()
            .and_then(|folder| self.abilities(&all, folder));
        let need = need_of(&message.request, machine);
        judge(&need, &all, machine, rights.as_ref()).map_err(not_allowed)?;
        check_places(&message.request, folder.as_deref())?;
        let (answer, extras) =
            self.prepare(&message, Some(&all), rights.as_ref(), library.as_deref())?;
        Ok(Permitted {
            answer,
            extras,
            may: Some(self.may_know(&all, &message, rights, library.as_deref())),
            ticket: None,
            message,
            library,
        })
    }

    /// The machines that the answer to a request can be about
    fn may_know(
        &self,
        all: &AssistantSettings,
        message: &RequestMessage,
        rights: Option<Abilities>,
        library: Option<&Path>,
    ) -> May {
        match (&message.machine, rights) {
            (Some(machine), Some(rights)) => May::from([(machine.clone(), rights)]),
            _ if matches!(message.request, Request::Machines) => self.all_machines(all, library),
            _ => May::new(),
        }
    }

    /// Everything that assistants may know of
    fn all_machines(&self, all: &AssistantSettings, library: Option<&Path>) -> May {
        let items = library.and_then(|library| fs::read_dir(library.join("machines")).ok());
        let names = items.into_iter().flatten().filter_map(|item| {
            let name = item.ok()?.file_name().into_string().ok()?;
            Some((folder_of(library?, &name)?, name))
        });
        let rights = names.filter_map(|(folder, name)| Some((name, self.abilities(all, &folder)?)));
        rights.collect()
    }

    /// Whether a request may be done now. What an assistant does is in the list
    /// afterwards.
    pub fn decide(&self, visitor: &Visitor, message: RequestMessage) -> Result<Permitted, Refused> {
        self.hear(visitor);
        match visitor.caller {
            // They can do the same with the files of the machines.
            Caller::Person => {
                let library = lock(&self.library).clone();
                let (answer, extras) = self.prepare(&message, None, None, library.as_deref())?;
                Ok(Permitted {
                    answer,
                    extras,
                    message,
                    may: None,
                    library: None,
                    ticket: None,
                })
            }
            Caller::Assistant => self.decide_for_assistant(visitor, message),
        }
    }

    fn decide_for_assistant(
        &self,
        visitor: &Visitor,
        mut message: RequestMessage,
    ) -> Result<Permitted, Refused> {
        // The person reads these.
        if let Request::Snapshot { name }
        | Request::CreateMachine(New { name, .. })
        | Request::CopyMachine { name }
        | Request::ChangeSettings(Change {
            name: Some(name), ..
        }) = &mut message.request
        {
            *name = log::title(name);
        }
        let not_allowed = |reason: String| (ErrorKind::NotAllowed, reason);
        let all = self.settings().ok_or_else(|| not_allowed(ALL_OFF.into()))?;
        let library = lock(&self.library).clone();
        let machine = message.machine.as_deref();
        let folder = library.as_deref().zip(machine);
        let folder = folder.and_then(|(library, machine)| folder_of(library, machine));
        let need = need_of(&message.request, machine);
        let rights = folder
            .as_ref()
            .and_then(|folder| self.abilities(&all, folder));
        let result = judge(&need, &all, machine, rights.as_ref());
        let deed = match need {
            Need::Noted(_, deed) | Need::Program(_, deed) => Some(deed),
            Need::Never(_) => Some(Deed::Forbidden),
            Need::Nothing | Need::Machine | Need::Quietly(_) => None,
        };
        let what = deed.map(|deed| {
            let settings = folder.as_ref().map(|folder| read_settings(folder).ok());
            // Only names that are there. Others would be a text of the assistant.
            let is_there = folder.as_ref().is_some_and(|folder| folder.is_dir());
            let machine = machine.filter(|_| is_there).unwrap_or_default();
            let name = settings.flatten().map(|settings| settings.name);
            let about = match &message.request {
                Request::Snapshot { name }
                | Request::GoBack { snapshot: name }
                | Request::CreateMachine(New { name, .. })
                | Request::CopyMachine { name }
                | Request::InsertDisc { name: Some(name) } => Some(log::title(name)),
                Request::EmptyTrash { count: 1 } => Some("1 thing".into()),
                Request::EmptyTrash { count } => Some(format!("{count} things")),
                Request::ChangeSettings(change) => Some(log::changes(change)),
                _ => None,
            };
            What {
                program: visitor.program.clone(),
                machine: machine.into(),
                name: name.unwrap_or_else(|| machine.into()),
                deed,
                about,
                refused: None,
            }
        });
        let log = self
            .log
            .as_ref()
            .ok_or_else(|| not_allowed(ALL_OFF.into()))?;
        if let Err(reason) = result {
            if let Some(what) = what {
                let refused = Some(match rights {
                    None if machine.is_some() && !matches!(need, Need::Never(_)) => {
                        "Assistants may not use this machine".into()
                    }
                    _ => reason.clone(),
                });
                // Not the title, which nobody will see anywhere.
                let about = None;
                log.refuse(What {
                    refused,
                    about,
                    ..what
                });
            }
            return Err(not_allowed(reason));
        }
        if let (Some(machine), Some(_)) = (machine, &rights) {
            let mut used = lock(&visitor.used);
            if used.len() >= MAX_USED && !used.contains(machine) {
                let reason = "these are too many machines for one connection";
                return Err((ErrorKind::NotNow, reason.into()));
            }
            used.insert(machine.into());
        }
        check_places(&message.request, folder.as_deref())?;
        let Some(what) = what else {
            let (answer, extras) =
                self.prepare(&message, Some(&all), rights.as_ref(), library.as_deref())?;
            let may = self.may_know(&all, &message, rights, library.as_deref());
            return Ok(Permitted {
                answer,
                extras,
                ticket: None,
                message,
                may: Some(may),
                library,
            });
        };
        let may = self.may_know(&all, &message, rights, library.as_deref());
        let ticket = log.begin(what).map_err(not_allowed)?;
        // The disk can have been slow, and the person can have switched it off meanwhile.
        let again = self.renew(Permitted {
            answer: None,
            extras: Extras::default(),
            ticket: None,
            message,
            may: Some(may),
            library,
        });
        match again {
            Ok(permitted) => Ok(Permitted {
                ticket: Some(ticket),
                ..permitted
            }),
            Err(refusal) => {
                ticket.end(false);
                Err(refusal)
            }
        }
    }

    /// Texts for people can have paths in them, and those have the name of the user and
    /// of files. Everything that an assistant is refused goes through this.
    pub fn without_paths(&self, text: &str) -> String {
        let library = lock(&self.library).clone();
        let folders = [library, env::home_dir()];
        let folders = folders
            .iter()
            .flatten()
            .filter_map(|folder| folder.to_str());
        // "/" is everywhere.
        let folders: Vec<_> = folders.filter(|folder| folder.len() > 1).collect();
        without_paths(beginning(text, MAX_TEXT), &folders)
    }

    /// For the end of the program
    pub fn finish(&self) {
        if let Some(log) = &self.log {
            log.finish();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The name in the log would come from wherever it leads.
    #[cfg(unix)]
    #[test]
    fn links_are_no_machines() {
        let library = std::env::temp_dir().join(format!("vblub-gate-{}", std::process::id()));
        let machines = library.join("machines");
        fs::create_dir_all(machines.join("real")).unwrap();
        std::os::unix::fs::symlink("real", machines.join("link")).unwrap();
        let found = ["real", "link", "../machines", ".real"].map(|name| folder_of(&library, name));
        fs::remove_dir_all(&library).unwrap();
        assert_eq!(found, [Some(machines.join("real")), None, None, None]);
    }

    #[test]
    fn paths_leave_texts() {
        let without = |text: &str| without_paths(text, &["/Users/me"]);
        let same = [
            "",
            "no path",
            "2 / 3",
            "80 KB/s",
            "see_screen shows it",
            "yes/no",
            "\u{e4}/b",
        ];
        for text in same {
            assert_eq!(without(text), text);
        }
        for (text, expected) in [
            (
                "cannot read /Volumes/My Disc/a.iso: gone",
                "cannot read (a file): gone",
            ),
            ("\"/tmp/x y\" and /b", "\"(a file)\" and (a file)"),
            (
                r#""/tmp/x \" y" and "/b, c""#,
                r#""(a file)" and "(a file)""#,
            ),
            (
                "cannot open C:\\Users\\Me\\x: gone",
                "cannot open (a file): gone",
            ),
            ("\\\\server\\x is a link", "(a file)"),
            // Everything of a name goes, whatever is in it.
            (
                "cannot open /Users/me/Letter, to the lawyer; 2: gone",
                "cannot open (a file): gone",
            ),
            ("/Users/me/Letter: old: gone", "(a file): gone"),
            ("/Users/me/Letter: old/b.iso", "(a file)"),
            ("/Users/me/a\nb is in use", "(a file)"),
            ("file=x/Users/me/a", "file=x(a file)"),
        ] {
            assert_eq!(without(text), expected);
        }
    }

    #[test]
    fn long_texts_are_cut() {
        assert_eq!(beginning("a\u{e4}", 2), "a");
        assert_eq!(beginning("a\u{e4}", 3), "a\u{e4}");
        let gate = Gate::new(None);
        let long = gate.without_paths(&"\u{e4}x".repeat(MAX_TEXT));
        assert_eq!(long.len(), MAX_TEXT - 1);
    }
}
