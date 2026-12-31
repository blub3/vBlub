//! Does what the views want. Everything that takes time happens on other
//! threads, which send news.

use crate::{
    model::{
        Action, AssistantSwitch, DiskInUse, FileFor, Job, JobKind, LastVersions, Machine,
        MachineChange, Model, Moment, Page, Power, Preference, Screen, Secret, Share,
        ShareQuestion, SnapshotUse, Status, Tab, Told, Trash, UsbQuestion,
    },
    report,
    shortcut::Listening,
    shot, views,
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use vblub_control::{Event, MachineState, advice::name_way, graphics, picture::PictureReader};
use vblub_manager::{
    AssistantDeed, AssistantSettings, AssistantSetup, AssistantsFile, CardRom, CloneKind, Command,
    Disk, DiskCheck, DiskImage, Entry, HistoryStep, Host, HostNews, Input, KeptFiles,
    KnownMachines, Library, Openness, Preferences, PreferencesFile, RealDiskState, RealDisks,
    Report, STATE_IS_USELESS, Settings, Shrunk, StartFrom, UsbAdvice, UsbDevices, WentBack,
    card_of, check_disc, check_share, date_for_files, disk_size, find_roms, home_networks,
    included_firmware, proposed_share, size, strokes, usb_advice,
};

/// How often to look whether a machine that others use is free
const TIME_PER_LOOK: Duration = Duration::from_secs(1);
/// How often to look what assistants did
const TIME_PER_DEEDS: Duration = Duration::from_secs(2);
/// Between two points of the graphs
const TIME_PER_POINT: Duration = Duration::from_secs(1);

/// Nobody sees a dialog and closes it in less time.
const LEAST_DIALOG: Duration = Duration::from_millis(400);
const OTHER_FOLDER: &str =
    "another folder is shared now, so this is another question: please answer it again";
const NO_DIALOG: &str = "If no dialog opened, this desktop has none for files. The package zenity \
                         brings one. vblub-manager needs none: `vblub-manager --help` shows how to \
                         choose files with it.";

pub enum News {
    /// The number says which look this was. At the end are the bytes that are free for
    /// more.
    Machines(
        u64,
        Result<Vec<Machine>, String>,
        Result<Trash, String>,
        Option<u64>,
    ),
    Host(String, HostNews),
    /// A yes for writing into a shared folder was given or taken back.
    ShareAllowed(Result<(), String>),
    /// Something else of a shared folder is different now.
    ShareChanged(Result<(), String>),
    KeptFiles(String, Result<KeptFiles, String>),
    /// Whether other programs can find this one now
    Listens(Result<(), String>),
    /// All machines that run are being saved, and no other one begins.
    SavingAll,
    Created(Result<Entry, String>, bool),
    /// A change of a machine is done; what to say about it
    Changed(String, Result<String, String>),
    /// A disk came or went, which leaves unsaved changes alone.
    DiskChanged(Result<String, String>),
    /// The switches for assistants, and what they did
    Assistants(
        Result<AssistantSettings, String>,
        Result<Vec<AssistantDeed>, String>,
    ),
    /// A change of these switches is done; whether it was one of a machine
    AssistantsChanged(Result<(), String>, bool),
    /// Who may see a machine with VNC
    ViewersChanged(Result<String, String>),
    /// The number says which wish this answers; None if the machine never had one.
    Password(u64, String, Result<Option<Secret>, String>),
    /// The machine has its disks again.
    Cloned(String, Result<Entry, String>),
    SnapshotsChanged(String, Result<String, String>),
    /// Of a machine that is on. None if it had ended before
    SnapshotTaken(String, String, Option<Result<(), String>>),
    /// Where the picture of a screen is
    PictureSaved(String, Result<PathBuf, String>),
    /// How much of a job with this number is done, and how much there is
    JobGoes(u64, u64, u64),
    JobEnded(u64, Result<JobEnd, String>),
    /// None if nothing was chosen
    File(FileFor, Option<PathBuf>),
    /// A dialog for files ended at once, so there was most likely none.
    NoDialog,
    /// The image of a disc or the shared folder that was chosen on this page, and why it cannot be used
    Disc(FileFor, Page, String, Result<(), String>),
    /// What is in the image of a hard disk with this path
    Checked(String, Result<DiskImage, String>),
    /// How many bytes of the disk of a new machine are copied, and of how many
    Copied(u64, u64),
    /// The settings of vBlub changed; what to say about it
    Preferences(Result<(Preferences, String), String>),
    /// Nobody changed them here, but maybe somewhere else.
    SamePreferences(Result<Preferences, String>),
    /// What is in this folder of somebody
    Roms(Option<String>, Vec<CardRom>),
    /// The ROM that somebody chose, or None if it is none
    Rom(Option<CardRom>),
    /// The disks of this computer
    RealDisks(Result<RealDisks, String>),
    /// Which look it was, for [`Model::end_usb_look`]
    UsbDevices(u64, Result<UsbDevices, String>, Option<UsbAdvice>),
    /// Where this computer uses the disk of a machine that is about to start
    DiskPlaces(String, StartFrom, Result<Vec<String>, String>),
    DiskEjected(Result<(), String>),
    /// The same for a machine that stands still
    DiskEjectedAgain(String, Result<(), String>),
    /// Whether a folder or a web page could be shown
    Opened(Result<(), String>),
    /// This computer, for a report
    Computer(String),
    ReportSaved(Result<(), String>),
}

pub enum JobEnd {
    /// None if somebody cancelled it
    Checked(Option<DiskCheck>),
    Shrunk(Shrunk),
}

/// Sends news and wakes the window up.
#[derive(Clone)]
pub struct Messenger {
    sender: Sender<News>,
    wake: Arc<dyn Fn() + Send + Sync>,
}

impl Messenger {
    pub fn send(&self, news: News) {
        // Fails only when the program ends.
        _ = self.sender.send(news);
        (self.wake)();
    }
}

/// A group whose machines start one after the other
struct GroupStart {
    name: String,
    waiting: VecDeque<String>,
    /// The machine that starts now, and how long the next one waits after that
    current: Option<(String, Duration)>,
    /// When the next one starts
    next_at: Instant,
}

/// What is known of a machine that the host has
struct Running {
    state: MachineState,
    picture: Option<PictureReader>,
}

/// Where everything is
pub struct Places {
    /// If somebody said which folder of machines to use this time
    pub folder: Option<PathBuf>,
    /// The program `vblub`
    pub program: PathBuf,
    /// None if this computer has no usual place for it
    pub preferences: Option<PreferencesFile>,
    /// Where other programs of the user, such as the command line, find this one
    pub api: Option<PathBuf>,
}

/// Returns the new settings of vBlub and what to say about them.
type Change = dyn FnOnce(Option<PreferencesFile>) -> News + Send;

pub struct App {
    pub model: Model,
    preferences: Option<PreferencesFile>,
    /// Which machines are the person's
    known: Option<KnownMachines>,
    /// What comes after the change that is being written, in the order of the clicks
    changes: VecDeque<Box<Change>>,
    is_changing: bool,
    folder: PathBuf,
    /// The program `vblub`
    program: PathBuf,
    host: Host,
    /// How often the host has not said yet that it saves all
    asked_to_save: usize,
    messenger: Messenger,
    news: Receiver<News>,
    /// Between the wish to start and the first process, and while their disks
    /// are copied or replaced
    claiming: BTreeSet<String>,
    /// Whether to stop copying the disk of a new machine
    cancels: Arc<AtomicBool>,
    /// The same for the jobs, by their numbers
    jobs: BTreeMap<u64, Arc<AtomicBool>>,
    last_job: u64,
    running: BTreeMap<String, Running>,
    /// Those that have started since the folder was read. That can have changed before, so
    /// only the next look says whether they run without something.
    begun: BTreeSet<String>,
    /// Machines that get a reset. If they were paused, they go on for that first.
    resetting: BTreeSet<String>,
    /// How machines should end that were asked to: suspended or switched off
    wanted: BTreeMap<String, Power>,
    starts: Vec<GroupStart>,
    looks: u64,
    last_look: Instant,
    last_point: Instant,
    last_deeds: Instant,
    /// When the networks of this computer were looked at
    last_home: Option<Instant>,
    /// The window has to open this dialog, which macOS allows only there.
    pub wanted_file: Option<FileFor>,
    /// The machine that gets the disc of the dialog, whatever page is open at its end
    disc_for: Option<String>,
}

fn look(
    folder: &Path,
    file: Option<&PreferencesFile>,
    known: Option<&KnownMachines>,
) -> Result<Vec<Machine>, String> {
    let library = Library::open_existing(folder)?.knowing(known.cloned());
    // First, because the rest leaves traces in a library that nobody has used yet. If it
    // fails, any machine can be somebody else's, and all start without what they name.
    let elsewhere = known.map(|known| known.look(&library)).transpose();
    let unsure = elsewhere.as_ref().err().cloned();
    let mut elsewhere = elsewhere.ok().flatten().unwrap_or_default();
    let machines = library.list()?.into_iter().map(|entry| {
        if entry.is_link() {
            return Ok(Machine::new(entry, Status::Damaged, false));
        }
        let status = match &entry.settings {
            Err(_) if entry.newer.is_some() => Status::Newer,
            Err(_) => Status::Damaged,
            Ok(settings) => match Status::from_condition(library.condition(&entry)?) {
                Status::Off if settings.template => Status::Template,
                status => status,
            },
        };
        let snapshots = library.snapshots(&entry);
        let known = snapshots.and_then(|known| Ok((known, library.history(&entry)?)));
        let now = known
            .as_ref()
            .map_or_else(|_| HistoryStep::default(), |(_, all)| all.now);
        let snapshots = known.map(|(snapshots, history)| {
            let steps = history.snapshots.into_iter();
            let moments = snapshots
                .into_iter()
                .zip(steps)
                .map(|(snapshot, step)| Moment {
                    is_automatic: snapshot.is_automatic,
                    before: step.before,
                    size: step.size,
                    time: snapshot.time,
                    differences: match &entry.settings {
                        Ok(now) if snapshot.has_memory => {
                            now.differences(&snapshot.settings_after(now))
                        }
                        Ok(now) => now.differences(&snapshot.settings),
                        Err(_) => vec![],
                    },
                    name: snapshot.name,
                });
            moments.collect()
        });
        let elsewhere = elsewhere.remove(&entry.id);
        let is_theirs = elsewhere.is_none() && unsure.is_none();
        let has_rom = |settings: &Settings| settings.gpu_rom.is_some();
        let has_rom = entry.settings.as_ref().is_ok_and(has_rom);
        let shows_rom = is_theirs && has_rom && library.is_theirs(&entry.folder);
        Ok(Machine {
            snapshots,
            now,
            automatic: library.automatic(&entry),
            viewers: library.viewers(&entry),
            assistants: library.assistants(&entry),
            share: share(&entry, file, is_theirs),
            disk_sizes: library.disk_sizes(&entry),
            elsewhere,
            unsure: unsure.clone(),
            ..Machine::new(entry, status, shows_rom)
        })
    });
    machines.collect()
}

/// What the page of a machine says about writing into its shared folder. If nobody has said
/// that the machine is theirs, nobody looks for that folder: on Windows, that alone can tell
/// another computer who the person is.
fn share(entry: &Entry, file: Option<&PreferencesFile>, is_theirs: bool) -> Share {
    let settings = entry.settings.as_ref().ok().filter(|_| is_theirs);
    let folder = settings.and_then(|settings| settings.shared_folder.as_ref());
    Share {
        notices: entry.share_notices(),
        writing: folder
            .zip(file)
            .map(|(folder, file)| file.share_writing(&entry.folder, Path::new(folder))),
        real_folder: folder.and_then(|folder| fs::canonicalize(folder).ok()),
        has_assistant: folder.is_some()
            && file.is_some_and(|file| file.has_assistant(&entry.folder)),
        rescued: entry.rescued(),
    }
}

/// How to start the program for assistants, which is beside `vblub`
fn setup(program: &Path) -> Result<AssistantSetup, String> {
    let name = format!("vblub-manager{}", env::consts::EXE_SUFFIX);
    let path = program.with_file_name(name);
    if !path.is_file() {
        return Err(format!("{} is missing", path.display()));
    }
    let unusual = || format!("{} has characters that are not text", path.display());
    AssistantSetup::new(&path).ok_or_else(unusual)
}

fn look_into_trash(folder: &Path) -> Result<Trash, String> {
    let library = Library::open_existing(folder)?;
    let items = library.trash()?;
    let space = library.space_in_trash(&items)?;
    Ok(Trash { items, space })
}

fn assistants_file(file: Option<PreferencesFile>) -> Result<AssistantsFile, String> {
    let file = file.as_ref().map(AssistantsFile::beside);
    file.ok_or("this computer has no usual place for settings".into())
}

/// Says that nothing is free yet. Otherwise somebody with a full disk deletes
/// one thing after the other.
fn moved_to_trash(library: &Library, what: &str) -> Result<String, String> {
    let space = size(library.space_in_trash(&library.trash()?)?);
    Ok(format!(
        "{what} to the trash. This frees no space until somebody empties the trash, which has \
         {space} now."
    ))
}

/// The machines that allow this now
fn ids<'a>(machines: impl IntoIterator<Item = &'a Machine>, power: Power) -> Vec<String> {
    let possible = machines.into_iter().filter(|m| m.status.allows(power));
    possible.map(|machine| machine.id.clone()).collect()
}

impl News {
    /// After a dialog for files that was there for some time. On Linux, one that cannot
    /// open looks like one where somebody chose nothing.
    pub fn after_dialog(purpose: FileFor, path: Option<PathBuf>, time: Duration) -> Self {
        if cfg!(target_os = "linux") && path.is_none() && time < LEAST_DIALOG {
            Self::NoDialog
        } else {
            Self::File(purpose, path)
        }
    }
}

impl App {
    /// `wake` is called on any thread when there is something for
    /// [`App::handle_news`].
    pub fn new(places: Places, wake: impl Fn() + Send + Sync + 'static) -> Self {
        let Places {
            folder: given,
            program,
            preferences: file,
            api,
        } = places;
        let (sender, news) = mpsc::channel();
        let mut model = Model::default();
        let known = file.as_ref().map(PreferencesFile::read);
        match known.unwrap_or(Ok(Preferences::default())) {
            Ok(preferences) => model.preferences = preferences,
            Err(problem) => model.preferences_problem = Some(problem),
        }
        let own = model.preferences.library();
        model.is_library_given = given.is_some();
        if let Some(folder) = given.as_ref().filter(|given| own.as_ref() != Some(given)) {
            model.folder = Some(folder.display().to_string());
        }
        // Without a folder, reading it says what is wrong.
        let folder = given.or(own).unwrap_or_default();
        model.library = folder.display().to_string();
        let proposed = proposed_share();
        model.proposed_share = proposed.and_then(|path| path.to_str().map(String::from));
        let included = included_firmware(&program);
        model.included_firmware = included.and_then(|path| Some(path.to_str()?.into()));
        model.new.included_firmware = model.included_firmware.clone();
        model.assistant_setup = setup(&program);
        let messenger = Messenger {
            sender,
            wake: Arc::new(wake),
        };
        let to_window = messenger.clone();
        let tell = move |id: &str, news| to_window.send(News::Host(id.into(), news));
        let host = Host::start(program.clone(), file.clone(), true, tell);
        let known = file.as_ref().map(KnownMachines::beside);
        let known = known.map(|known| known.with_program(&program));
        let mut app = Self {
            model,
            known,
            preferences: file,
            changes: VecDeque::new(),
            is_changing: false,
            folder,
            program,
            host,
            asked_to_save: 0,
            messenger,
            news,
            claiming: BTreeSet::new(),
            cancels: Arc::default(),
            jobs: BTreeMap::new(),
            last_job: 0,
            running: BTreeMap::new(),
            begun: BTreeSet::new(),
            resetting: BTreeSet::new(),
            wanted: BTreeMap::new(),
            starts: Vec::new(),
            looks: 0,
            last_look: Instant::now(),
            last_point: Instant::now(),
            last_deeds: Instant::now(),
            last_home: None,
            wanted_file: None,
            disc_for: None,
        };
        app.host.use_library(app.folder.clone(), true);
        if let Some(api) = api {
            let listen = app.host.listen(api);
            app.work(move |_| News::Listens(listen()));
        }
        app.look();
        app.look_for_roms();
        app
    }

    pub fn messenger(&self) -> Messenger {
        self.messenger.clone()
    }

    /// Works on another thread, which opens the library for itself.
    fn work(&self, job: impl FnOnce(&Path) -> News + Send + 'static) {
        let messenger = self.messenger();
        let folder = self.folder.clone();
        thread::spawn(move || messenger.send(job(&folder)));
    }

    /// Reads the folder again. Other programs can change it, too.
    pub fn look(&mut self) {
        self.looks += 1;
        self.last_look = Instant::now();
        let number = self.looks;
        let (file, known) = (self.preferences.clone(), self.known.clone());
        self.work(move |folder| {
            let machines = look(folder, file.as_ref(), known.as_ref());
            let free = Library::open_existing(folder).ok();
            let free = free.and_then(|library| library.free_space());
            News::Machines(number, machines, look_into_trash(folder), free)
        });
    }

    /// Looks into the folder of discs and ROMs.
    fn look_for_roms(&self) {
        let files = self.model.preferences.files.clone();
        self.work(move |_| {
            let roms = files.as_ref().map(|folder| find_roms(Path::new(folder)));
            News::Roms(files, roms.unwrap_or_default())
        });
    }

    /// Does what somebody answered about machines from elsewhere.
    fn answer(
        &self,
        job: impl FnOnce(&Library, &KnownMachines) -> Result<&'static str, String> + Send + 'static,
    ) {
        let known = self.known.clone();
        self.work(move |folder| {
            let known = known.ok_or("this computer has no usual place for settings");
            let result = known.map_err(String::from).and_then(|known| {
                let library = Library::open_existing(folder)?;
                job(&library, &known).map(String::from)
            });
            News::DiskChanged(result)
        });
    }

    /// Changes the file with the settings of vBlub.
    fn change_preferences(
        &mut self,
        change: impl FnOnce(&PreferencesFile) -> Result<(Preferences, String), String> + Send + 'static,
    ) {
        self.queue_change(move |file| {
            let file = file.ok_or("this computer has no usual place for settings");
            News::Preferences(file.map_err(String::from).and_then(|file| change(&file)))
        });
    }

    /// Reads the file again, because the command line can change it, too.
    fn read_preferences(&mut self) {
        self.queue_change(|file| {
            let known = file.map(|file| file.read());
            News::SamePreferences(known.unwrap_or(Ok(Preferences::default())))
        });
    }

    /// What assistants may do and did, which others change, too
    fn read_assistants(&mut self) {
        self.last_deeds = Instant::now();
        self.queue_change(|file| {
            let file = assistants_file(file);
            let all = file.as_ref().map_err(String::clone);
            let deeds = file.as_ref().map_err(String::clone);
            News::Assistants(
                all.and_then(|file| file.read()),
                deeds.and_then(|file| file.deeds()),
            )
        });
    }

    /// Changes what assistants may do.
    fn change_assistants(
        &mut self,
        change: impl FnOnce(&AssistantsFile) -> Result<(), String> + Send + 'static,
    ) {
        self.queue_change(move |file| {
            let result = assistants_file(file).and_then(|file| change(&file));
            News::AssistantsChanged(result, false)
        });
    }

    /// Changes whether a machine may write. `change` gets the folders of the machine and
    /// of its files.
    fn change_share(
        &mut self,
        id: String,
        change: impl FnOnce(&PreferencesFile, &Path, &Path) -> Result<(), String> + Send + 'static,
    ) {
        let library = self.folder.clone();
        self.queue_change(move |file| {
            let change = || {
                let file = file.ok_or("this computer has no usual place for settings")?;
                let entry = Library::open_existing(&library)?.find(&id)?;
                let settings = entry.settings?;
                let folder = settings.shared_folder.ok_or("it has no shared folder")?;
                change(&file, &entry.folder, Path::new(&folder))
            };
            News::ShareAllowed(change())
        });
    }

    /// In the order of the clicks
    fn queue_change(
        &mut self,
        change: impl FnOnce(Option<PreferencesFile>) -> News + Send + 'static,
    ) {
        self.changes.push_back(Box::new(change));
        if !self.is_changing {
            self.start_next_change();
        }
    }

    fn start_next_change(&mut self) {
        let next = self.changes.pop_front();
        self.is_changing = next.is_some();
        let Some(change) = next else {
            return;
        };
        let file = self.preferences.clone();
        self.work(move |_| change(file));
    }

    /// Looks into another folder for machines, or into the usual one. Everything
    /// stays where it is.
    fn change_library(&mut self, chosen: Option<PathBuf>) {
        if let Some(obstacle) = self.model.folder_obstacle() {
            return self.model.complain(obstacle);
        }
        self.change_preferences(move |file| {
            let place = chosen.map(|folder| Library::place_in(&folder));
            let place = place.filter(|place| Library::usual_folder().as_ref() != Some(place));
            let own = place
                .map(|place| {
                    Library::open(&place)?;
                    let text = place.to_str().map(String::from);
                    text.ok_or_else(|| {
                        format!("{} has characters that are not text", place.display())
                    })
                })
                .transpose()?;
            let preferences = file.change(|all| all.machines = own)?;
            let text = "vBlub looks into another folder now. The machines of the old one are \
                        still there.";
            Ok((preferences, text.into()))
        });
    }

    fn take_preferences(&mut self, preferences: Preferences) {
        let old = std::mem::replace(&mut self.model.preferences, preferences);
        self.model.preferences_problem = None;
        if old.files != self.model.preferences.files {
            self.look_for_roms();
        }
        let library = self.model.preferences.library();
        let library = library.filter(|new| *new != self.folder && !self.model.is_library_given);
        let Some(library) = library else {
            return;
        };
        // Something can have started since somebody chose the folder.
        let is_busy = !self.running.is_empty() || !self.claiming.is_empty();
        if is_busy || self.model.folder_obstacle().is_some() {
            let text = "Something has started meanwhile, so vBlub only looks into the other folder \
                        after its next start.";
            return self.model.tell(text);
        }
        self.model.change_library(library.display().to_string());
        self.host.use_library(library.clone(), true);
        self.folder = library;
        self.look();
    }

    /// When to call [`App::go_on`] next, if that is necessary
    pub fn next_time(&self) -> Option<Instant> {
        let starts = self.starts.iter();
        let next = starts.filter(|start| start.current.is_none());
        let next = next.map(|start| start.next_at);
        let next = next.chain(self.next_look()).chain(self.next_point());
        let next = next.chain(self.next_deeds());
        next.chain(self.model.next_usb_look()).min()
    }

    /// While somebody can see what assistants do
    fn next_deeds(&self) -> Option<Instant> {
        views::shows_assistants(&self.model).then_some(self.last_deeds + TIME_PER_DEEDS)
    }

    /// Does what is due by now. Returns whether something changed.
    pub fn go_on(&mut self) -> bool {
        let now = Instant::now();
        if self
            .last_home
            .is_none_or(|last| now >= last + TIME_PER_LOOK)
        {
            self.last_home = Some(now);
            self.model.home = home_networks().unwrap_or_default();
        }
        if self.next_look().is_some_and(|time| time <= now) {
            self.look();
        }
        let has_point = self.next_point().is_some_and(|time| time <= now);
        if has_point {
            self.last_point = now;
            self.model.remember_usage();
        }
        if self.model.next_usb_look().is_some_and(|time| time <= now) {
            self.look_for_usb();
        }
        if self.next_deeds().is_some_and(|time| time <= now) {
            self.read_assistants();
        }
        self.start_next(now) || has_point && self.model.page == Page::Running
    }

    fn next_point(&self) -> Option<Instant> {
        let mut machines = self.model.machines().iter();
        let any = machines.any(|machine| machine.status == Status::Running);
        any.then_some(self.last_point + TIME_PER_POINT)
    }

    fn next_look(&self) -> Option<Instant> {
        let in_use =
            |machine: &Machine| machine.status == Status::InUse && !self.is_ours(&machine.id);
        let is_waiting = self.model.machines().iter().any(in_use);
        is_waiting.then_some(self.last_look + TIME_PER_LOOK)
    }

    fn is_ours(&self, id: &str) -> bool {
        self.claiming.contains(id) || self.running.contains_key(id)
    }

    pub fn act(&mut self, action: Action) {
        match action {
            Action::Open(page) => {
                if page == Page::New {
                    self.look_for_roms();
                }
                // Somebody can have replaced its folder, and then its page has a question.
                if matches!(page, Page::Machine(_)) {
                    self.look();
                }
                self.model.open(page);
                self.read_preferences();
                self.read_assistants();
            }
            Action::OpenSettings(id) => {
                self.model.open(Page::Machine(id));
                self.model.tab = Tab::Settings;
            }
            Action::Show(tab) => {
                self.model.cancel_question();
                self.model.tab = tab;
                if tab == Tab::Assistants {
                    self.read_assistants();
                }
            }
            Action::ShowProgram(tab) => {
                self.model.open(Page::Settings);
                self.model.program_tab = tab;
                self.read_assistants();
            }
            Action::OpenAssistants(id) => {
                self.model.open(Page::Machine(id));
                self.model.tab = Tab::Assistants;
                self.read_assistants();
            }
            Action::SetAssistants(change) => self.change_assistants(move |file| {
                if change.switch == AssistantSwitch::All && !change.is_on {
                    // This one works whatever happened to the file.
                    return file.switch_off();
                }
                file.change(|all| change.apply(all)).map(|_| ())
            }),
            Action::SetMachineAssistants(id, change) => {
                let folder = self.folder.clone();
                let known = self.known.clone();
                self.queue_change(move |file| {
                    let set = || {
                        let library = Library::open_existing(&folder)?.knowing(known);
                        let entry = library.with_id(&id)?;
                        let all = assistants_file(file).and_then(|file| file.read());
                        let own = library.assistants(&entry);
                        let (all, own) = if change == MachineChange::All(false) {
                            // Also if nobody can read one of the files
                            (all.unwrap_or_default(), own.unwrap_or_default())
                        } else {
                            (all?, own?)
                        };
                        let mut choice = own.choice(&all);
                        change.apply(&mut choice);
                        library.change_assistants(&entry, &choice, &all)
                    };
                    News::AssistantsChanged(set(), true)
                });
            }
            Action::ForgetAssistants => self.change_assistants(AssistantsFile::switch_off),
            Action::ShowAllDeeds(shows) => self.model.shows_all_deeds = shows,
            Action::AskForgetDeeds => {
                self.model.cancel_question();
                self.model.sure_deeds = true;
            }
            Action::ForgetDeeds => {
                if std::mem::take(&mut self.model.sure_deeds) {
                    self.change_assistants(AssistantsFile::forget_deeds);
                }
            }
            Action::UseScreen(id) => self.model.use_screen(&id),
            Action::EnterFullScreen(id) => self.model.enter_full_screen(&id),
            Action::LeaveFullScreen => {
                self.model.cancel_question();
                self.model.leave_full_screen();
            }
            Action::ShowInFullScreen(menu) => {
                self.model.cancel_question();
                if let Some(full) = &mut self.model.full_screen {
                    full.menu = menu;
                }
            }
            Action::FillWith(id) => {
                let status = self.model.machine(&id).map(|machine| machine.status);
                if status.is_some_and(Status::is_on) {
                    self.model.fill_with(&id);
                } else if status.is_some_and(|status| status.allows(Power::Start)) {
                    self.model.fill_when_running(&id);
                    self.act(Action::Power(id, Power::Start));
                }
            }
            Action::SavePicture(id) => self.save_picture(id),
            Action::ShowSerial(shows) => self.model.shows_serial = shows,
            Action::SendSerial(id) => {
                let console = self.model.consoles.entry(id.clone()).or_default();
                let line = std::mem::take(&mut console.line) + "\r";
                self.host.send(&id, Command::Serial(line));
            }
            // The window knows the clipboard and calls `type_text`.
            Action::TypeClipboard(_) => {}
            Action::TypeLines => {
                if let Some((id, text)) = self.model.sure_text.take() {
                    self.send_text(id, text);
                }
            }
            Action::Mute(id, muted) => self.host.send(&id, Command::Mute(muted)),
            Action::StopTyping(id) => self.host.send(&id, Command::StopTyping),
            Action::CloseNotice => self.model.notice = None,
            // It is still starting until it says that it has ended.
            Action::DoNotStart(id) => self.host.send(&id, Command::PowerOff),
            Action::GoOnWithoutDisk(id) => self.host.send(&id, Command::GoOnWithoutRealDisk),
            Action::EjectAndGoOn(id) => self.eject_again(id),
            Action::EjectAndStart => self.eject(),
            Action::KeepDisk => self.model.disk_in_use = None,
            Action::CloseClock(id) => _ = self.model.slow_clocks.remove(&id),
            Action::CloseNoCard(id) => self.model.forget_no_card(&id),
            Action::CancelQuestion => self.model.cancel_question(),
            Action::KeepVersions(id) => {
                self.model.last_versions.retain(|one| one.machine != id);
            }
            Action::LoseVersions(id) => self.lose_versions(&id),
            Action::AskForVersions(id) => {
                if let Some(held) = self.model.holding.get(&id).cloned() {
                    self.model.ask_for_versions(LastVersions {
                        machine: id,
                        files: held.files,
                        are_returning: held.are_returning,
                        is_unknown: held.is_unknown,
                        power: Power::Off,
                        closes: false,
                    });
                }
            }
            Action::SetTemplate(id, template) => self.set_template(id, template),
            Action::Clone {
                id,
                name,
                kind,
                keeps_address,
            } => self.clone_machine(id, name, kind, keeps_address),
            Action::TakeSnapshot(id, name)
                if self.model.machine(&id).is_some_and(|it| it.status.is_on()) =>
            {
                self.take_snapshot_of_running(id, name.trim().into());
            }
            Action::TakeSnapshot(id, name) => {
                self.use_disks(
                    id,
                    &[Status::Off, Status::Suspended],
                    move |library, entry| {
                        library.take_snapshot(entry, name.trim())?;
                        Ok(format!("Took the snapshot “{}”", name.trim()))
                    },
                );
            }
            Action::CheckDisk(id, is_second) => self.start_job(JobKind::Check, id, is_second),
            Action::AskShrinking(id, is_second) => {
                self.model.cancel_question();
                self.model.sure_shrinking = Some((id, is_second));
            }
            Action::ShrinkDisk(id, is_second) => {
                let asked = self.model.sure_shrinking.take();
                if asked.is_some_and(|asked| asked == (id.clone(), is_second)) {
                    self.start_job(JobKind::Shrink, id, is_second);
                }
            }
            Action::CancelJob(number) => {
                if let Some(cancels) = self.jobs.get(&number) {
                    cancels.store(true, Ordering::Relaxed);
                }
                let mut jobs = self.model.jobs.iter_mut();
                if let Some(job) = jobs.find(|job| job.number == number) {
                    job.is_cancelled = true;
                }
            }
            Action::CloseJob(number) => {
                let is_open = |job: &Job| job.number != number || job.result.is_none();
                self.model.jobs.retain(is_open);
            }
            Action::AcceptMachines(shown) => self.answer(move |library, known| {
                known.accept(library, &shown)?;
                Ok(match shown.len() {
                    1 => "From its next start on, the machine has what its settings name",
                    _ => "From their next start on, the machines have what their settings name",
                })
            }),
            Action::LeaveOut(id) => self.answer(move |library, known| {
                Ok(match known.accept_without(library, &id)? {
                    true => "The settings of the machine do not name these things any more",
                    false => {
                        "The machine does not get these things. They go out of its settings once \
                         it is off."
                    }
                })
            }),
            Action::SetViewers(id, new) => {
                self.model.hide_password();
                let known = self.known.clone();
                self.work(move |folder| {
                    let library = Library::open(folder);
                    let library = library.map(|library| library.knowing(known));
                    let result = library.and_then(|library| {
                        let entry = library.with_id(&id)?;
                        library.set_viewers(&entry, &new)?;
                        let name = entry.settings.map_or(id, |settings| settings.name);
                        Ok(if new.is_on {
                            format!("Viewers can see {name} at port {}, while it runs", new.port)
                        } else {
                            format!("No viewer can see {name}")
                        })
                    });
                    News::ViewersChanged(result)
                });
            }
            Action::ShowPassword(id) => {
                let wish = self.model.wish_password();
                self.work(move |folder| {
                    let password = Library::open_existing(folder)
                        .and_then(|library| library.viewer_password(&library.with_id(&id)?));
                    News::Password(wish, id, password.map(|known| known.map(Secret)))
                });
            }
            Action::HidePassword => self.model.hide_password(),
            Action::RenewPassword(id) => {
                self.model.hide_password();
                let known = self.known.clone();
                self.work(move |folder| {
                    let result = Library::open(folder).and_then(|library| {
                        let library = library.knowing(known);
                        library.renew_viewer_password(&library.with_id(&id)?)?;
                        Ok(
                            "There is a new password for viewers. The old one is worth nothing now"
                                .into(),
                        )
                    });
                    News::ViewersChanged(result)
                });
            }
            Action::EnlargeDisk(id, is_second, size) => self.work(move |folder| {
                let result = Library::open_existing(folder).and_then(|library| {
                    library.enlarge_disk(&library.with_id(&id)?, is_second, size << 30)?;
                    Ok(format!(
                        "The disk has {size} GB now. The system finds the new space behind its \
                         partitions, for example with Disk Utility."
                    ))
                });
                News::DiskChanged(result)
            }),
            Action::AskDiscarding(id) => {
                self.model.cancel_question();
                self.model.sure_discarding = Some(id);
            }
            Action::SetDiscarding(id, discards) => {
                let asked = self.model.sure_discarding.take();
                if discards && asked.as_ref() != Some(&id) {
                    return;
                }
                self.use_disks(id, &[Status::Off], move |library, entry| {
                    library.set_discards_changes(entry, discards)?;
                    Ok(if discards {
                        "From now on, everything that changes is lost for good at each shutdown"
                    } else {
                        "From now on, the machine keeps its changes"
                    }
                    .into())
                });
            }
            Action::SetAutomatic(id, automatic) => self.work(move |folder| {
                let library = Library::open_existing(folder);
                let result = library.and_then(|library| {
                    library.set_automatic(&library.with_id(&id)?, automatic)?;
                    Ok(match automatic {
                        None => "The machine takes no more snapshots by itself",
                        Some(_) => "The machine takes snapshots by itself",
                    }
                    .into())
                });
                News::DiskChanged(result)
            }),
            Action::AskSnapshot(id, name, purpose) => {
                self.model.cancel_question();
                self.model.sure_snapshot = Some((id, name, purpose));
            }
            Action::UseSnapshot(id, name, purpose) => {
                let wish = (id.clone(), name.clone(), purpose);
                if self.model.sure_snapshot.take() == Some(wish) {
                    self.use_snapshot(id, name, purpose);
                }
            }
            Action::AskShare(id, question) => {
                self.model.cancel_question();
                self.model.share_question = Some((id, question));
            }
            Action::AllowShareWriting {
                id,
                folder: asked,
                with_assistant,
            } => {
                let wish = (id.clone(), ShareQuestion::Write(asked.clone()));
                if self.model.share_question.take() == Some(wish) {
                    self.change_share(id, move |file, machine, folder| {
                        if folder != Path::new(&asked) {
                            return Err(OTHER_FOLDER.into());
                        }
                        // An assistant can have come since the question.
                        if !with_assistant && file.has_assistant(machine) {
                            return Err("an assistant can use this machine now, too, so this is \
                                        another question: please answer it again"
                                .into());
                        }
                        file.allow_share_writing(machine, folder, with_assistant)
                    });
                }
            }
            Action::ForbidShareWriting(id) => {
                self.change_share(id, |file, machine, _| file.forbid_share_writing(machine));
            }
            Action::CountKept(folder) => {
                self.model.kept_files = Some((folder.clone(), None));
                self.work(move |_| {
                    let kept = vblub_manager::kept_files(Path::new(&folder));
                    News::KeptFiles(folder, kept)
                });
            }
            Action::EmptyKept(id, asked) => {
                let wish = (id.clone(), ShareQuestion::Empty(asked.clone()));
                if self.model.share_question.take() == Some(wish) {
                    self.model.kept_files = None;
                    let known = self.known.clone();
                    self.work(move |folder| {
                        let empty = || {
                            let library = Library::open_existing(folder)?.knowing(known);
                            let entry = library.find(&id)?;
                            let settings = entry.settings.as_ref().map_err(Clone::clone)?;
                            if settings.shared_folder.as_ref() != Some(&asked) {
                                return Err(OTHER_FOLDER.into());
                            }
                            library.empty_kept_files(&entry)?;
                            Ok("Removed the old versions".into())
                        };
                        News::DiskChanged(empty())
                    });
                }
            }
            Action::SeenShareNotices(id, seen) => self.work(move |folder| {
                let forget = || {
                    let library = Library::open_existing(folder)?;
                    library.find(&id)?.forget_share_notices(&seen)
                };
                News::ShareChanged(forget())
            }),
            Action::AskEmptyTrash => {
                self.model.cancel_question();
                self.model.sure_trash = self.model.trash.clone().ok();
            }
            Action::EmptyTrash => {
                if let Some(trash) = self.model.sure_trash.take() {
                    self.work(move |folder| {
                        let result = Library::open_existing(folder)
                            .and_then(|library| library.empty_trash(&trash.items))
                            .map(|()| "Destroyed what was in the trash".into());
                        News::DiskChanged(result)
                    });
                }
            }
            Action::Prefer(preference) => self.change_preferences(move |file| {
                let preferences = file.change(|all| match preference {
                    Preference::AsksBeforeClosing(asks) => all.asks_before_closing = asks,
                    Preference::ShowsSpeed(shows) => all.shows_speed = shows,
                    Preference::HomeNetwork(may) => all.allowed.home_network = may,
                    Preference::NoSandbox(may) => all.allowed.no_sandbox = may,
                    Preference::Shortcuts(own) => all.shortcuts = own.write(),
                    Preference::CommandKey(key) => all.command_key = key,
                    Preference::TakesWholeKeyboard(takes) => all.takes_whole_keyboard = takes,
                    Preference::FoldsGraphs(folds) => all.folds_graphs = folds,
                })?;
                Ok((preferences, String::new()))
            }),
            Action::ListenForKeys(purpose) => {
                self.model.listening = Some(Listening::new(purpose));
            }
            Action::StopListening => self.model.listening = None,
            Action::UseUsualFolder => self.change_library(None),
            Action::OpenFolder(folder) => {
                self.work(move |_| News::Opened(report::open_folder(&folder)));
            }
            Action::OpenWebPage(page) => {
                self.work(move |_| News::Opened(report::open_web_page(page)));
            }
            Action::ForgetFiles => self.change_preferences(|file| {
                Ok((file.change(|all| all.files = None)?, String::new()))
            }),
            Action::StartPreferencesAgain => self.change_preferences(|file| {
                let old = file.start_again()?;
                let text = format!("The old file is {} now.", old.display());
                Ok((Preferences::default(), text))
            }),
            Action::MakeReport => {
                self.work(|_| News::Computer(report::describe_computer()));
            }
            Action::Close => {
                self.model.cancel_question();
                self.close();
            }
            Action::CancelCopying => self.cancels.store(true, Ordering::Relaxed),
            Action::ChooseFile(purpose) => {
                if purpose == FileFor::OtherDisc {
                    let machine = self.model.machine_for_disc();
                    self.disc_for = machine.map(|machine| machine.id.clone());
                }
                self.wanted_file = Some(purpose);
            }
            Action::DiscardChanges => {
                if let Page::Machine(id) = &self.model.page {
                    self.model.drafts.remove(id);
                }
            }
            Action::LookForDisks => {
                self.model.looks_for_disks = true;
                let known = self.known.clone();
                self.work(move |folder| {
                    let library = Library::open_existing(folder);
                    let library = library.map(|library| library.knowing(known));
                    News::RealDisks(library.and_then(|library| library.real_disks()))
                });
            }
            Action::LookForUsb => self.look_for_usb(),
            // The desktop can open a stick, or lose it, at any time.
            Action::AskUsb(machine, device, true) => {
                self.model.wish_usb(machine, device.plugged_in);
                self.look_for_usb();
            }
            Action::AskUsb(machine, device, false) => {
                self.model.cancel_question();
                self.model.sure_usb = Some(UsbQuestion {
                    machine,
                    device,
                    gives: false,
                });
            }
            Action::GiveUsb(id, plugged_in) => {
                let asked = self.model.sure_usb.take();
                let is_it = |asked: &UsbQuestion| {
                    asked.gives && asked.machine == id && asked.device.plugged_in == plugged_in
                };
                if let Some(asked) = asked.filter(is_it) {
                    let device = asked.device;
                    let give = Command::GiveUsb {
                        plugged_in,
                        ejects: device.mounted,
                        is_empty: device.is_empty,
                    };
                    self.host.send(&id, give);
                }
            }
            Action::TakeUsbBack(id, plugged_in) => {
                self.model.sure_usb = None;
                self.host.send(&id, Command::TakeUsbBack { plugged_in });
            }
            Action::CloseUsb(id, plugged_in) => {
                if let Some(known) = self.model.usb.get_mut(&id) {
                    known.retain(|news| news.device.plugged_in != plugged_in);
                }
            }
            Action::SaveSettings => match self.model.changed_settings() {
                Ok(None) => {}
                Ok(Some((id, settings))) => self.change(id, settings),
                Err(problem) => self.model.complain(problem),
            },
            Action::Lock(id, locked) => {
                let machine = self.model.machine(&id);
                if let Some(Ok(settings)) = machine.map(|machine| machine.settings.clone()) {
                    self.change(id, Settings { locked, ..settings });
                }
            }
            Action::AddDisk(id, size) => self.work(move |folder| {
                let result = Library::open_existing(folder).and_then(|library| {
                    let entry = library.with_id(&id)?;
                    library.add_disk(&entry, Disk::Growing, size << 30)?;
                    Ok("Added a second hard disk, which is empty".into())
                });
                News::DiskChanged(result)
            }),
            Action::ChangeDisc(id, disc) => self.host.send(&id, Command::ChangeDisc(disc)),
            Action::StartGroup(name) => self.start_group(&name),
            Action::StopStarting(name) => self.stop_starting(&name),
            Action::SuspendGroup(name) => {
                self.stop_starting(&name);
                let ids = ids(self.model.group(&name), Power::Suspend);
                let pulls_out = |id: &&String| self.model.pulls_out_usb(id, Power::Suspend);
                if let Some(id) = ids.iter().find(pulls_out) {
                    let name = self.model.machine(id).map_or(&**id, Machine::name);
                    let text = format!(
                        "Suspended nothing, because {name} has a USB device of this computer. \
                         Suspend it by itself, or take the device back first."
                    );
                    self.model.complain(text);
                } else {
                    self.switch_all(ids, Power::Suspend);
                }
            }
            Action::ShowTable(is_table) => self.model.is_table = is_table,
            Action::PauseAll => {
                self.starts.clear();
                self.model.starting.clear();
                let ids = ids(self.model.machines(), Power::Pause);
                self.switch_all(ids, Power::Pause);
            }
            Action::Create { start } => self.create(start),
            Action::Power(id, power) => {
                if !self.model.is_closing && self.model.confirm(&id, power) {
                    let machine = self.model.machine(&id);
                    let rescued = machine.and_then(|machine| machine.share.rescued.as_ref());
                    if let (Power::Delete, Some((_, files))) = (power, rescued) {
                        let files = files.clone();
                        return self.model.ask_for_versions(LastVersions {
                            machine: id,
                            files,
                            are_returning: false,
                            is_unknown: false,
                            power,
                            closes: false,
                        });
                    }
                    let starts = matches!(power, Power::Start | Power::StartFromDisc);
                    if starts && self.model.page == Page::Machine(id.clone()) {
                        self.model.tab = Tab::Screen;
                    }
                    self.switch(id, power);
                }
            }
        }
    }

    /// The person has read what is lost then.
    fn lose_versions(&mut self, id: &str) {
        let mut all = self.model.last_versions.iter();
        let Some(place) = all.position(|one| one.machine == id) else {
            return;
        };
        let question = self.model.last_versions.remove(place);
        let id = question.machine;
        if question.power == Power::Delete {
            return self.throw_away(id, Power::Delete, true);
        }
        self.host.send(&id, Command::GiveUpVersions);
        if question.is_unknown {
            // One that does not answer cannot be saved.
            self.switch(id, Power::Off);
            if question.closes {
                self.close();
            }
        } else if question.closes {
            self.close();
        } else {
            self.switch(id, question.power);
        }
    }

    fn set_template(&self, id: String, template: bool) {
        let known = self.known.clone();
        self.work(move |folder| {
            let result = Library::open_existing(folder).and_then(|library| {
                let library = library.knowing(known);
                let entry = library.with_id(&id)?;
                library.set_template(&entry, template)?;
                let name = entry.settings.map_or(entry.id, |settings| settings.name);
                Ok(if template {
                    format!("{name} is a template now. It is on the page for new machines.")
                } else {
                    format!("{name} is a machine again")
                })
            });
            News::Changed(id, result)
        });
    }

    /// Nothing else may use the disks of a machine for as long as this works.
    /// Returns false if that is not possible now.
    fn begin(&mut self, id: &str, possible: &[Status]) -> bool {
        let machine = self.model.machine(id);
        let is_possible = machine.is_some_and(|machine| possible.contains(&machine.status));
        if !is_possible || self.model.is_closing {
            return false;
        }
        self.claiming.insert(id.into());
        self.model.set_status(id, Status::Busy);
        true
    }

    fn use_disks(
        &mut self,
        id: String,
        possible: &[Status],
        job: impl FnOnce(&Library, &Entry) -> Result<String, String> + Send + 'static,
    ) {
        if self.begin(&id, possible) {
            let known = self.known.clone();
            self.work(move |folder| {
                let library = Library::open_existing(folder);
                let library = library.map(|library| library.knowing(known));
                let result = library.and_then(|library| job(&library, &library.with_id(&id)?));
                News::SnapshotsChanged(id, result)
            });
        }
    }

    fn start_job(&mut self, kind: JobKind, id: String, is_second: bool) {
        /// Between two pictures of the progress
        const TIME: Duration = Duration::from_millis(200);
        if !self.begin(&id, &[Status::Off]) {
            return;
        }
        self.last_job += 1;
        let number = self.last_job;
        let disk = (id.clone(), is_second);
        let machine = self.model.machine(&id).map_or(&*id, Machine::name).into();
        // The last word about this disk is the new one.
        self.model.jobs.retain(|job| job.disk != disk);
        self.model.jobs.push(Job {
            number,
            kind,
            disk,
            machine,
            done: 0,
            all: 0,
            is_cancelled: false,
            result: None,
        });
        let cancels = Arc::<AtomicBool>::default();
        self.jobs.insert(number, cancels.clone());
        let messenger = self.messenger();
        self.work(move |folder| {
            let mut last = None;
            let mut go_on = |done, all| {
                let now = Instant::now();
                if last.is_none_or(|last| now - last >= TIME) {
                    last = Some(now);
                    messenger.send(News::JobGoes(number, done, all));
                }
                !cancels.load(Ordering::Relaxed)
            };
            let result = Library::open_existing(folder).and_then(|library| {
                let entry = library.with_id(&id)?;
                Ok(match kind {
                    JobKind::Check => {
                        JobEnd::Checked(library.check_disk(&entry, is_second, &mut go_on)?)
                    }
                    JobKind::Shrink => {
                        JobEnd::Shrunk(library.shrink_disk(&entry, is_second, &mut go_on)?)
                    }
                })
            });
            News::JobEnded(number, result)
        });
    }

    fn end_job(&mut self, number: u64, result: Result<JobEnd, String>) {
        self.jobs.remove(&number);
        let jobs = &mut self.model.jobs;
        let Some(at) = jobs.iter().position(|job| job.number == number) else {
            return;
        };
        let disk = jobs[at].disk.clone();
        let text = match result {
            Ok(JobEnd::Checked(Some(found))) => {
                let text = found.condition.title();
                self.model.checks.insert(disk.clone(), found);
                Ok(text)
            }
            Ok(JobEnd::Shrunk(Shrunk::Done { old, new })) => {
                if let Some(found) = self.model.checks.get_mut(&disk) {
                    found.files = found.files.saturating_sub(old - new);
                    found.can_give_back = 0;
                }
                Ok(format!("{} given back", disk_size(old - new)))
            }
            Ok(JobEnd::Shrunk(Shrunk::Refused(condition))) => {
                // What was known is wrong.
                self.model.checks.remove(&disk);
                Err(format!("Nothing was changed. {}", condition.title()))
            }
            Ok(JobEnd::Checked(None) | JobEnd::Shrunk(Shrunk::Cancelled)) => {
                jobs.remove(at);
                self.free(&disk.0);
                return;
            }
            Err(problem) => Err(problem),
        };
        self.model.jobs[at].result = Some(text);
        self.free(&disk.0);
    }

    /// Others can use the machine again.
    fn free(&mut self, id: &str) {
        self.claiming.remove(id);
        self.model.set_status(id, Status::Off);
        self.look();
    }

    fn take_snapshot_of_running(&mut self, id: String, name: String) {
        if self.model.is_closing || !self.running.contains_key(&id) {
            return;
        }
        self.model.set_status(&id, Status::TakingSnapshot);
        let wait = self.host.begin_to_ask(&id, Command::Snapshot(name.clone()));
        self.work(move |_| News::SnapshotTaken(id, name, wait()));
    }

    /// Into the folder for pictures of this person
    fn save_picture(&self, id: String) {
        static COUNT: AtomicU64 = AtomicU64::new(0);
        let Some(machine) = self.model.machine(&id) else {
            return;
        };
        let name = machine.name().to_string();
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let raw = format!(".picture-{}-{count}.ppm", std::process::id());
        let raw = self.folder.join(raw);
        let wait = self
            .host
            .begin_to_ask(&id, Command::TakePicture(raw.clone()));
        self.work(move |_| {
            let taken = wait().unwrap_or_else(|| Err("the machine is not on any more".into()));
            let time = SystemTime::UNIX_EPOCH.elapsed().unwrap_or_default();
            let time = date_for_files(time.as_secs());
            let result = taken.and_then(|()| {
                let folder = shot::folder().ok_or("nobody knows your home folder")?;
                shot::save(&folder, &name, &time, &raw)
            });
            _ = fs::remove_file(&raw);
            News::PictureSaved(id, result)
        });
    }

    fn use_snapshot(&mut self, id: String, name: String, purpose: SnapshotUse) {
        if purpose == SnapshotUse::GoBack {
            // The machine then stood still since the snapshot.
            self.model.slow_clocks.remove(&id);
        }
        let program = self.program.clone();
        let possible = match purpose {
            SnapshotUse::GoBack => &[Status::Off, Status::Suspended][..],
            SnapshotUse::Delete => &[Status::Off],
        };
        self.use_disks(id, possible, move |library, entry| match purpose {
            SnapshotUse::GoBack => Ok(match library.go_back(entry, &name, &program)? {
                WentBack::NothingDifferent => format!("Nothing was different from {name}"),
                WentBack::Done { kept, only_disks } => {
                    let kept = kept
                        .map(|kept| format!(". What was there before is the snapshot “{kept}”"));
                    let only_disks = only_disks.map(|problem| {
                        format!(". Only the disks went back, without memory: {problem}")
                    });
                    let [kept, only_disks] = [kept, only_disks].map(Option::unwrap_or_default);
                    format!("Went back to {name}{kept}{only_disks}")
                }
            }),
            SnapshotUse::Delete => {
                library.delete_snapshot(entry, &name)?;
                moved_to_trash(library, &format!("Moved the snapshot {name}"))
            }
        });
    }

    fn clone_machine(&mut self, id: String, name: String, kind: CloneKind, keeps_address: bool) {
        let status = self.model.machine(&id).map(|machine| machine.status);
        let needed = match status {
            Some(status @ (Status::Off | Status::Template)) => status,
            _ => return,
        };
        if self.begin(&id, &[needed]) {
            let known = self.known.clone();
            self.work(move |folder| {
                let library = Library::open_existing(folder);
                let library = library.map(|library| library.knowing(known));
                let result = library.and_then(|library| {
                    library.clone_machine(&library.with_id(&id)?, name.trim(), kind, keeps_address)
                });
                News::Cloned(id, result)
            });
        }
    }

    fn switch_all(&mut self, ids: Vec<String>, power: Power) {
        if self.model.is_closing {
            return;
        }
        for id in ids {
            self.switch(id, power);
        }
    }

    fn start_group(&mut self, name: &str) {
        let name = name.to_lowercase();
        if self.model.is_closing || self.model.starting.contains(&name) {
            return;
        }
        let machines = self.model.group(&name).into_iter();
        self.starts.push(GroupStart {
            waiting: machines.map(|machine| machine.id.clone()).collect(),
            name: name.clone(),
            current: None,
            next_at: Instant::now(),
        });
        self.model.starting.insert(name);
        self.start_next(Instant::now());
    }

    fn stop_starting(&mut self, name: &str) {
        let name = name.to_lowercase();
        self.starts.retain(|start| start.name != name);
        self.model.starting.remove(&name);
    }

    /// Goes on with the groups that start. Machines that run already are left
    /// alone. The first failure ends a group, because the next machines may need
    /// this one.
    fn start_next(&mut self, now: Instant) -> bool {
        let mut any = false;
        for mut start in std::mem::take(&mut self.starts) {
            let is_done = loop {
                if let Some((id, head_start)) = &start.current {
                    let status = self.model.machine(id).map(|machine| machine.status);
                    if status == Some(Status::Running) {
                        start.next_at = now + *head_start;
                        start.current = None;
                    } else if self.is_ours(id) {
                        break false;
                    } else {
                        // Its own message says why.
                        break true;
                    }
                }
                let Some(id) = start.waiting.front().cloned() else {
                    break true;
                };
                let machine = self.model.machine(&id);
                let Some(machine) = machine.filter(|m| m.status != Status::Running) else {
                    start.waiting.pop_front();
                    continue;
                };
                if now < start.next_at {
                    break false;
                }
                any = true;
                start.waiting.pop_front();
                let settings = machine.settings.as_ref().ok();
                let group = settings.and_then(|settings| settings.group.as_ref());
                let seconds = group.map_or(0, |group| group.head_start);
                start.current = Some((id.clone(), Duration::from_secs(seconds.into())));
                match machine.status {
                    Status::Starting => {}
                    Status::Paused => self.switch(id, Power::Resume),
                    status if status.allows(Power::Start) => {
                        self.start(id, StartFrom::Usual);
                    }
                    status => {
                        let problem = format!("cannot start now: {}", status.label());
                        self.complain(&id, &problem);
                        break true;
                    }
                }
            };
            if is_done {
                any = true;
                self.model.starting.remove(&start.name);
            } else {
                self.starts.push(start);
            }
        }
        any
    }

    fn change(&self, id: String, settings: Settings) {
        let known = self.known.clone();
        self.work(move |folder| {
            let library = Library::open_existing(folder);
            let library = library.map(|library| library.knowing(known));
            let result = library.and_then(|library| {
                library.change(&library.with_id(&id)?, &settings)?;
                Ok(format!("Saved the settings of {}", settings.name))
            });
            News::Changed(id, result)
        });
    }

    fn create(&mut self, start: bool) {
        if self.model.creating.is_some() {
            return;
        }
        let new = &self.model.new;
        let is_included = new.firmware.is_none();
        let known = self.known.clone();
        let prepare = move |folder: &Path, settings: &mut Settings| {
            let library = Library::open_existing(folder)?.knowing(known);
            if is_included {
                settings.firmware = library.keep_firmware(Path::new(&settings.firmware))?;
            }
            Ok::<_, String>(library)
        };
        let choice = new
            .settings()
            .and_then(|own| Ok((own, new.image_to_copy()?)));
        match choice {
            Err(problem) => self.model.complain(problem),
            Ok((settings, Some(image))) => {
                self.model.creating = Some(settings.name.clone());
                self.model.copying = Some((0, 0));
                self.create_from_image(settings, image, start, prepare);
            }
            Ok((mut settings, None)) => {
                self.model.creating = Some(settings.name.clone());
                let size = self.model.new.disk_size << 30;
                self.work(move |folder| {
                    let result = prepare(folder, &mut settings)
                        .and_then(|library| library.create(&settings, size));
                    News::Created(result, start)
                });
            }
        }
    }

    fn create_from_image(
        &mut self,
        mut settings: Settings,
        image: String,
        start: bool,
        prepare: impl FnOnce(&Path, &mut Settings) -> Result<Library, String> + Send + 'static,
    ) {
        /// Between two pictures of the progress
        const TIME: Duration = Duration::from_millis(200);
        self.cancels = Arc::default();
        let cancels = self.cancels.clone();
        let messenger = self.messenger();
        self.work(move |folder| {
            let mut last = None;
            let go_on = |done, size| {
                let now = Instant::now();
                if last.is_none_or(|last| now - last >= TIME) {
                    last = Some(now);
                    messenger.send(News::Copied(done, size));
                }
                !cancels.load(Ordering::Relaxed)
            };
            let result = prepare(folder, &mut settings)
                .and_then(|library| library.create_from_image(&settings, Path::new(&image), go_on));
            News::Created(result, start)
        });
    }

    fn switch(&mut self, id: String, power: Power) {
        let command = match power {
            Power::Start => return self.start(id, StartFrom::Usual),
            Power::StartFromDisc => return self.start(id, StartFrom::Disc),
            Power::DiscardState | Power::RemoveDisk | Power::Delete => {
                return self.throw_away(id, power, false);
            }
            Power::Pause => Command::Pause,
            Power::Resume => Command::Resume,
            Power::Reset => {
                self.model.slow_clocks.remove(&id);
                self.resetting.insert(id.clone());
                Command::Reset
            }
            Power::ShutDown => {
                if let Some(machine) = self.model.machine(&id) {
                    let text = format!(
                        "Asked {} to shut down. If it asks back, answer on its screen.",
                        machine.name()
                    );
                    self.model.tell_state(&id, Told::ShutsDown, text);
                }
                Command::AskToShutDown
            }
            Power::Suspend => {
                self.model.set_status(&id, Status::Suspending);
                self.wanted.insert(id.clone(), power);
                Command::Save
            }
            Power::Off => {
                self.model.set_status(&id, Status::SwitchingOff);
                self.wanted.insert(id.clone(), power);
                Command::PowerOff
            }
        };
        self.host.send(&id, command);
    }

    /// `with_rescued`: also versions of the person that are only in its folder
    fn throw_away(&self, id: String, power: Power, with_rescued: bool) {
        self.work(move |folder| {
            let result = Library::open_existing(folder).and_then(|library| {
                let entry = library.with_id(&id)?;
                let name = entry.settings.as_ref();
                let name = name.map_or(&entry.id, |settings| &settings.name);
                let what = match power {
                    Power::Delete => {
                        match with_rescued {
                            true => library.delete_with_rescued(&entry)?,
                            false => library.delete(&entry)?,
                        };
                        format!("Moved {name}")
                    }
                    Power::RemoveDisk => {
                        library.remove_second_disk(&entry)?;
                        format!("Moved the second hard disk of {name}")
                    }
                    _ => {
                        library.discard_state(&entry)?;
                        format!("Moved the saved state of {name}")
                    }
                };
                let mut text = moved_to_trash(&library, &what)?;
                let settings = entry.settings.as_ref();
                if power == Power::DiscardState
                    && settings.is_ok_and(|settings| settings.discards_changes)
                {
                    text += " ";
                    text += STATE_IS_USELESS;
                }
                Ok(text)
            });
            if power == Power::RemoveDisk {
                News::DiskChanged(result)
            } else {
                News::Changed(id, result)
            }
        });
    }

    fn start(&mut self, id: String, from: StartFrom) {
        self.claiming.insert(id.clone());
        // One from elsewhere starts without the disk, so nobody has to eject it.
        let machine = self.model.machine(&id).filter(|own| own.is_theirs());
        let settings = machine.and_then(|machine| machine.settings.as_ref().ok());
        let has_disk = settings.is_some_and(|settings| settings.real_disk.is_some());
        self.model.set_status(&id, Status::Starting);
        if !has_disk || !self.model.has_real_disks {
            self.host.start_machine(self.folder.clone(), id, from);
            return;
        }
        // An older question is not up to date any more.
        self.model.disk_in_use = None;
        self.work(move |folder| {
            let places = Library::open_existing(folder)
                .and_then(|library| library.real_disk_volumes(&library.with_id(&id)?));
            News::DiskPlaces(id, from, places)
        });
    }

    fn look_for_usb(&mut self) {
        let look = self.model.begin_usb_look();
        let known = self.known.clone();
        self.work(move |folder| {
            let library = Library::open_existing(folder);
            let library = library.map(|library| library.knowing(known));
            let devices = library.and_then(|library| library.usb_devices());
            News::UsbDevices(look, devices, usb_advice())
        });
    }

    fn eject(&mut self) {
        let Some(question) = self.model.disk_in_use.as_mut() else {
            return;
        };
        if std::mem::replace(&mut question.is_ejecting, true) {
            return;
        }
        let id = question.machine.clone();
        self.work(move |folder| {
            let result = Library::open_existing(folder)
                .and_then(|library| library.unmount_real_disk(&library.with_id(&id)?));
            News::DiskEjected(result)
        });
    }

    fn eject_again(&mut self, id: String) {
        if !self.model.ejecting.insert(id.clone()) {
            return;
        }
        self.work(move |folder| {
            let result = Library::open_existing(folder)
                .and_then(|library| library.unmount_real_disk(&library.with_id(&id)?));
            News::DiskEjectedAgain(id, result)
        });
    }

    /// Takes in everything that happened. Returns whether there was anything.
    pub fn handle_news(&mut self) -> bool {
        let mut any = false;
        while let Ok(news) = self.news.try_recv() {
            any = true;
            self.handle(news);
            // After each, so that no state in between gets lost
            self.start_next(Instant::now());
        }
        any
    }

    /// A machine that has just started can be without what its settings name.
    fn tell_what_is_missing(&mut self, id: &str) {
        let Some(machine) = self.model.machine(id) else {
            return;
        };
        let name = machine.name();
        let text = if machine.unsure.is_some() {
            format!(
                "vBlub cannot tell whether {name} is yours, so it runs without the things of \
                 yours that its settings name."
            )
        } else if machine.elsewhere.is_some() {
            format!(
                "{name} comes from elsewhere and runs without what its settings name. Its page \
                 asks whether it gets that."
            )
        } else {
            return;
        };
        self.model.tell(text);
    }

    fn handle(&mut self, news: News) {
        match news {
            // An older look than the last one can be wrong by now.
            News::Machines(number, ..) if number != self.looks => {}
            News::Machines(_, Ok(mut machines), trash, free) => {
                self.model.library_problem = None;
                self.model.free_space = free;
                self.model.trash = trash;
                for machine in &mut machines {
                    if self.is_ours(&machine.id)
                        && let Some(known) = self.model.machine(&machine.id)
                    {
                        machine.status = known.status;
                    }
                }
                self.model.set_machines(machines);
                for id in std::mem::take(&mut self.begun) {
                    self.tell_what_is_missing(&id);
                }
            }
            News::Machines(_, Err(problem), ..) => {
                self.model.machines.get_or_insert_default();
                self.model.library_problem = Some(problem);
            }
            News::Host(id, HostNews::Begun { name, discarded }) => {
                self.claiming.remove(&id);
                self.model
                    .end_states(&id, &[Told::Off, Told::ShutsDown, Told::ClosedToHome]);
                if discarded {
                    self.model.tell(format!(
                        "{name} was not shut down the last time. Its changes were discarded, as \
                         its settings say."
                    ));
                }
                let running = Running {
                    state: MachineState::Unknown,
                    picture: None,
                };
                self.running.insert(id.clone(), running);
                self.begun.insert(id);
                self.look();
            }
            News::Host(id, HostNews::Refused(problem)) => {
                self.claiming.remove(&id);
                if let Some(problem) = problem {
                    self.complain(&id, &problem);
                    self.look();
                }
            }
            News::Host(id, HostNews::Report(report)) => self.handle_report(&id, report),
            News::Host(id, HostNews::ResetByOther) => {
                let name = self.model.machine(&id).map_or(&*id, Machine::name);
                let text = format!("Another program reset {name}");
                self.model.slow_clocks.remove(&id);
                self.model.tell(text);
            }
            News::Host(id, HostNews::PoweredOffByOther) => {
                let name = self.model.machine(&id).map_or(&*id, Machine::name);
                let text = format!("Another program switched {name} off");
                self.model.tell_state(&id, Told::Off, text);
            }
            News::Host(_, HostNews::LibraryChanged) => {
                self.look();
                self.read_preferences();
            }
            News::Listens(Ok(())) => {}
            News::Listens(Err(problem)) => self.model.tell(format!(
                "Other programs, such as vblub-manager, cannot use the machines of this window: \
                 {problem}"
            )),
            News::SavingAll => self.asked_to_save -= 1,
            News::Created(result, start) => {
                self.model.creating = None;
                let was_copying = self.model.copying.take().is_some();
                match result {
                    // Somebody wanted that.
                    Err(text) if was_copying && self.cancels.load(Ordering::Relaxed) => {
                        self.model.tell(text);
                    }
                    Err(problem) => self.model.complain(problem),
                    Ok(entry) => {
                        let id = entry.id.clone();
                        let mut machines = self.model.machines().to_vec();
                        machines.retain(|machine| machine.id != id);
                        machines.push(Machine::new(entry, Status::Off, true));
                        self.model.set_machines(machines);
                        if self.model.page == Page::New {
                            self.model.open(Page::Machine(id.clone()));
                        }
                        if start && !self.model.is_closing {
                            self.start(id, StartFrom::Usual);
                        }
                        self.look();
                    }
                }
            }
            News::Changed(id, result) => {
                match result {
                    Ok(text) => {
                        self.model.drafts.remove(&id);
                        self.model.tell(text);
                    }
                    Err(problem) => self.model.complain(problem),
                }
                self.look();
            }
            News::JobGoes(number, done, all) => {
                let mut jobs = self.model.jobs.iter_mut();
                if let Some(job) = jobs.find(|job| job.number == number) {
                    (job.done, job.all) = (done, all);
                }
            }
            News::JobEnded(number, result) => self.end_job(number, result),
            News::Assistants(all, deeds) => {
                self.model.assistants = all;
                self.model.deeds = deeds;
                self.model.last_heard = self.host.last_heard();
                self.start_next_change();
            }
            News::AssistantsChanged(result, is_machine) => {
                if let Err(problem) = result {
                    self.model.complain(problem);
                }
                self.start_next_change();
                self.read_assistants();
                if is_machine {
                    self.look();
                }
            }
            News::ShareAllowed(result) => {
                if let Err(problem) = result {
                    self.model.complain(problem);
                }
                self.start_next_change();
                // Running machines ask for it again by themselves.
                self.read_preferences();
                self.look();
            }
            News::ShareChanged(result) => {
                if let Err(problem) = result {
                    self.model.complain(problem);
                }
                self.look();
            }
            News::KeptFiles(folder, kept) => {
                // Otherwise somebody looks at another one meanwhile.
                if let Some((of, count)) = &mut self.model.kept_files
                    && *of == folder
                {
                    *count = Some(kept);
                }
            }
            News::ViewersChanged(result) => {
                // Somebody can have wished to see it before the new one was there.
                self.model.hide_password();
                match result {
                    Ok(text) => self.model.tell(text),
                    Err(problem) => self.model.complain(problem),
                }
                self.look();
            }
            News::Password(wish, id, Ok(Some(password))) => {
                self.model.take_password(wish, id, password);
            }
            News::Password(_, _, Ok(None)) => self.look(),
            News::Password(_, _, Err(problem)) => self.model.complain(problem),
            News::DiskChanged(result) => {
                self.model.checks.clear();
                match result {
                    Ok(text) => self.model.tell(text),
                    Err(problem) => self.model.complain(problem),
                }
                self.look();
            }
            News::Cloned(id, result) => {
                self.claiming.remove(&id);
                match result {
                    Ok(entry) => {
                        self.model.tell(format!(
                            "Made “{}”",
                            entry.settings.as_ref().map_or(&entry.id, |own| &own.name)
                        ));
                        let clone = entry.id.clone();
                        let mut machines = self.model.machines().to_vec();
                        let shows_rom = self.model.machine(&id).is_some_and(|it| it.shows_rom);
                        machines.retain(|machine| machine.id != clone);
                        machines.push(Machine::new(entry, Status::Off, shows_rom));
                        self.model.set_machines(machines);
                        // Somebody else may have opened another page meanwhile.
                        if self.model.page == Page::Machine(id) {
                            self.model.open(Page::Machine(clone));
                        }
                    }
                    Err(problem) => self.complain(&id, &problem),
                }
                self.look();
            }
            News::SnapshotsChanged(id, result) => {
                self.claiming.remove(&id);
                self.model.checks.retain(|(machine, _), _| *machine != id);
                match result {
                    Ok(text) => {
                        self.model.snapshot_name = None;
                        self.model.tell(text);
                    }
                    Err(problem) => self.complain(&id, &problem),
                }
                self.look();
            }
            News::SnapshotTaken(id, name, result) => {
                // Otherwise it ended, and said why.
                if let Some(running) = self.running.get(&id) {
                    if !self.model.is_closing {
                        self.model
                            .set_status(&id, Status::from_state(running.state));
                    }
                    match result {
                        Some(Ok(())) => {
                            self.model.snapshot_name = None;
                            self.model.tell(format!("Took the snapshot “{name}”"));
                        }
                        Some(Err(problem)) => self.complain(&id, &problem),
                        None => {}
                    }
                }
                self.look();
            }
            News::PictureSaved(id, result) => match result {
                Ok(path) => {
                    let text = format!("Saved the picture as {}", path.display());
                    self.model.tell(text);
                }
                Err(problem) => self.complain(&id, &problem),
            },
            News::Checked(path, check) => {
                // Somebody may have chosen another one meanwhile.
                if let Some(image) = &mut self.model.new.image
                    && image.path == path
                {
                    image.check = Some(check);
                }
            }
            News::Copied(done, size) => {
                if let Some(copying) = &mut self.model.copying {
                    *copying = (done, size);
                }
            }
            News::Preferences(result) => {
                match result {
                    Ok((preferences, text)) => {
                        if !text.is_empty() {
                            self.model.tell(text);
                        }
                        self.take_preferences(preferences);
                    }
                    Err(problem) => {
                        self.model.complain(problem);
                        self.read_preferences();
                    }
                }
                self.start_next_change();
            }
            News::SamePreferences(result) => {
                match result {
                    Ok(same) => {
                        let has_problem = self.model.preferences_problem.is_some();
                        if has_problem || same != self.model.preferences {
                            self.take_preferences(same);
                        }
                    }
                    // Like at the start, but the machines stay where they are.
                    Err(problem) => {
                        self.model.preferences = Preferences::default();
                        self.model.preferences_problem = Some(problem);
                    }
                }
                self.start_next_change();
            }
            News::Roms(folder, roms) => {
                // An older look can end after the last one.
                if folder == self.model.preferences.files {
                    self.model.new.roms = roms;
                }
            }
            News::RealDisks(disks) => {
                self.model.looks_for_disks = false;
                self.model.real_disks = Some(disks);
            }
            News::UsbDevices(look, devices, advice) => {
                self.model.end_usb_look(look, devices, advice);
            }
            News::DiskPlaces(id, from, Ok(volumes)) if !volumes.is_empty() => {
                self.claiming.remove(&id);
                self.model.disk_in_use = Some(DiskInUse {
                    machine: id,
                    from,
                    volumes,
                    is_ejecting: false,
                });
                // It is not starting any more.
                self.look();
            }
            // If the disk is missing, the start says so, and what helps.
            News::DiskPlaces(id, from, _) => {
                if self.model.is_closing {
                    self.claiming.remove(&id);
                    self.look();
                } else {
                    self.host.start_machine(self.folder.clone(), id, from);
                }
            }
            News::DiskEjected(result) => {
                let Some(question) = &mut self.model.disk_in_use else {
                    return;
                };
                question.is_ejecting = false;
                match result {
                    Err(problem) => self.model.complain(problem),
                    Ok(()) => {
                        let (id, from) = (question.machine.clone(), question.from);
                        self.model.disk_in_use = None;
                        let machine = self.model.machine(&id);
                        let can_start = machine.is_some_and(|it| it.status.allows(Power::Start));
                        if can_start && !self.model.is_closing {
                            self.start(id, from);
                        }
                    }
                }
            }
            News::DiskEjectedAgain(id, result) => {
                self.model.ejecting.remove(&id);
                match result {
                    Err(problem) => self.complain(&id, &problem),
                    // It can have noticed that by itself, and then this changes nothing.
                    Ok(()) if self.model.disk_trouble(&id).is_some() => {
                        self.host.send(&id, Command::Resume);
                    }
                    Ok(()) => {}
                }
            }
            News::Rom(Some(rom)) => {
                self.model.new.card = rom.card;
                self.model.new.own_rom = Some(rom);
            }
            News::Rom(None) => {
                let text = "This is not the ROM of a Radeon 9700 or 9000 Pro for Macs.";
                self.model.complain(text);
            }
            News::Computer(computer) => {
                self.model.open(Page::Report);
                self.model.report = Some(report::write(&self.model, &computer));
            }
            News::ReportSaved(Ok(())) => {
                self.model
                    .tell("Saved the report. vBlub sends it to nobody.");
            }
            News::ReportSaved(Err(problem)) => self.model.complain(problem),
            News::Opened(result) => {
                if let Err(problem) = result {
                    self.model.complain(problem);
                }
            }
            News::Disc(_, _, _, Err(problem)) => self.model.complain(problem),
            News::Disc(purpose, page, path, Ok(())) => {
                // On another page, it would go to another machine.
                if self.model.page == page {
                    self.model.choose_file(purpose, path);
                }
            }
            News::File(_, None) => {}
            News::NoDialog => self.model.complain(NO_DIALOG),
            News::File(FileFor::Machines, Some(folder)) => self.change_library(Some(folder)),
            News::File(FileFor::Report, Some(path)) => {
                let text = self.model.report.clone().unwrap_or_default();
                self.work(move |_| {
                    let result = std::fs::write(&path, text);
                    News::ReportSaved(
                        result.map_err(|error| format!("cannot write {}: {error}", path.display())),
                    )
                });
            }
            News::File(purpose, Some(path)) => match path.to_str() {
                Some(path) if purpose == FileFor::OtherDisc => {
                    if let Some(id) = self.disc_for.take() {
                        self.act(Action::ChangeDisc(id, Some(path.into())));
                    }
                }
                Some(path) if matches!(purpose, FileFor::NewDvd | FileFor::Dvd) => {
                    let (path, page) = (path.to_string(), self.model.page.clone());
                    self.work(move |_| {
                        let check = check_disc(Path::new(&path));
                        News::Disc(purpose, page, path, check)
                    });
                }
                Some(path) if purpose == FileFor::Shared => {
                    let (path, page) = (path.to_string(), self.model.page.clone());
                    self.work(move |library| {
                        let check = check_share(Path::new(&path), library);
                        News::Disc(purpose, page, path, check)
                    });
                }
                Some(path) if purpose == FileFor::Files => {
                    let path = path.to_string();
                    self.change_preferences(|file| {
                        Ok((file.change(|all| all.files = Some(path))?, String::new()))
                    });
                }
                Some(path) if purpose == FileFor::NewGpuRom => {
                    let path = path.to_string();
                    self.work(move |_| {
                        let card = card_of(Path::new(&path));
                        News::Rom(card.map(|card| CardRom { path, card }))
                    });
                }
                Some(path) => {
                    self.model.choose_file(purpose, path.into());
                    if purpose == FileFor::NewDisk {
                        let path = path.to_string();
                        self.work(move |_| {
                            let check = DiskImage::check(Path::new(&path));
                            News::Checked(path, check)
                        });
                    }
                }
                None => {
                    let text = format!("{} has characters that are not text", path.display());
                    self.model.complain(text);
                }
            },
        }
    }

    /// Types a text into a machine, or asks first if it has several lines.
    pub fn type_text(&mut self, id: String, text: Option<String>) {
        self.model.cancel_question();
        let Some(text) = text.filter(|text| !text.is_empty()) else {
            self.model.complain("There is no text in the clipboard");
            return;
        };
        if let Err(problem) = strokes(&text, self.model.layout) {
            self.complain(&id, &problem);
        } else if text.contains(['\n', '\r']) {
            self.model.sure_text = Some((id, text));
        } else {
            self.send_text(id, text);
        }
    }

    fn send_text(&mut self, id: String, text: String) {
        if let Some(running) = self.running.get(&id)
            && running.state == MachineState::Running
        {
            let layout = self.model.layout;
            self.host.send(&id, Command::Type(text, layout));
            self.model.typing.insert(id);
        }
    }

    /// With the name of the machine, because several can run
    fn complain(&mut self, id: &str, problem: &str) {
        let name = self.model.machine(id).map_or(id, Machine::name);
        let text = format!("{name}: {problem}");
        self.model.complain(text);
    }

    fn handle_report(&mut self, id: &str, report: Report) {
        match report {
            Report::Started(picture) => {
                // Its new process looks for a card again.
                self.model.forget_no_card(id);
                if let Some(running) = self.running.get_mut(id) {
                    running.picture = picture;
                    // The next report says what it does now.
                    let machine = self.model.machine(id);
                    if machine.is_some_and(|it| it.status == Status::TakingSnapshot) {
                        self.model.set_status(id, Status::Starting);
                        self.look();
                    }
                    self.model.screens.insert(id.into(), Screen::default());
                }
            }
            Report::Event(Event::PointerKind { relative }) => {
                if let Some(screen) = self.model.screens.get_mut(id) {
                    screen.is_relative = relative;
                }
            }
            Report::Event(Event::StoodStill { seconds }) if !self.resetting.contains(id) => {
                *self.model.slow_clocks.entry(id.into()).or_default() += seconds;
            }
            Report::Event(Event::Restarted) => _ = self.model.slow_clocks.remove(id),
            Report::State(state) => {
                self.resetting.remove(id);
                if let Some(running) = self.running.get_mut(id) {
                    running.state = state;
                }
                // It ends and starts for that, which means nothing.
                let known = self.model.machine(id).map(|machine| machine.status);
                if known != Some(Status::TakingSnapshot) {
                    self.model.set_status(id, Status::from_state(state));
                }
                if matches!(state, MachineState::Running | MachineState::Paused) {
                    self.model.holding.remove(id);
                }
                if state != MachineState::Running {
                    self.model.usage.remove(id);
                }
            }
            Report::Openness(new) => {
                let is_closed = new == Openness::Closed;
                let old = self.model.openness.insert(id.into(), new);
                let was_open = !matches!(old, None | Some(Openness::Private | Openness::Closed));
                if was_open && is_closed {
                    let name = self.model.machine(id).map_or(id, Machine::name);
                    let text = format!("{name} is closed to your home network now");
                    self.model.tell_state(id, Told::ClosedToHome, text);
                } else if !is_closed {
                    self.model.end_states(id, &[Told::ClosedToHome]);
                }
                self.read_preferences();
            }
            Report::Share(state) => _ = self.model.share_states.insert(id.into(), state),
            Report::Muted(muted) => _ = self.model.muted.insert(id.into(), muted),
            Report::Event(Event::Usage(usage)) => {
                self.model.usage.insert(id.into(), usage);
            }
            // The second port has no place in the interface.
            Report::Event(Event::Serial { port: 0, text }) => {
                let console = self.model.consoles.entry(id.into()).or_default();
                console.log.add(&text);
            }
            Report::Event(
                Event::Error { message } | Event::Failed { message } | Event::NoRoom { message },
            ) => {
                let Some(text) = graphics::known(&message) else {
                    let text = name_way(&message, self.model.way_without_sandbox(&message));
                    return self.complain(id, &text);
                };
                self.model.no_cards.insert(id.into(), text);
                let text = self.model.no_card(id).unwrap_or(message);
                self.complain(id, &text);
                if let Some(notice) = &mut self.model.notice {
                    notice.state = Some((id.into(), Told::NoCard));
                }
            }
            Report::Event(Event::PoweredOff) => {
                let name = self.model.machine(id).map_or(id, Machine::name);
                let text = format!("{name} was switched off by its system");
                self.model.tell_state(id, Told::Off, text);
            }
            Report::Event(Event::Typed { left }) => {
                self.model.typing.remove(id);
                if left != 0 {
                    let name = self.model.machine(id).map_or(id, Machine::name);
                    let text = format!("Typing into {name} stopped before the end of the text");
                    self.model.tell(text);
                }
            }
            Report::Event(_) => {}
            Report::RealDisk(mut news) => {
                // Where it is mounted stays as it is.
                if news.state == RealDiskState::Missing {
                    news.message = news
                        .message
                        .as_deref()
                        .map(crate::views::disk_words::for_window);
                }
                self.model.real_disk_news.insert(id.into(), news);
            }
            Report::Usb(news) => {
                self.model.tell_of_usb(id, news);
                self.look_for_usb();
            }
            Report::UsbRefused(problem) => {
                self.complain(id, &problem);
                self.look_for_usb();
            }
            Report::DiscChanged => {
                let name = self.model.machine(id).map_or(id, Machine::name);
                let text = format!("Changed the disc of {name}");
                self.model.tell(text);
                self.look();
            }
            Report::TakingSnapshot => self.model.set_status(id, Status::TakingSnapshot),
            // The words of the question change, or it can end now, whatever was asked.
            Report::StillHeld(held) if held.files.is_empty() => {
                self.model.last_versions.retain(|one| one.machine != id);
            }
            Report::StillHeld(held) => {
                let mut questions = self.model.last_versions.iter_mut();
                if let Some(question) = questions.find(|one| one.machine == id) {
                    question.files = held.files.clone();
                    question.are_returning = held.are_returning;
                    question.is_unknown = held.is_unknown;
                }
                if let Some(holding) = self.model.holding.get_mut(id) {
                    *holding = held;
                }
            }
            Report::OnlyHere(only_here) => {
                let state = self.running.get(id).map(|running| running.state);
                let is_on = matches!(state, Some(MachineState::Running | MachineState::Paused));
                if let Some(state) = state {
                    self.model.set_status(id, Status::from_state(state));
                }
                if !is_on {
                    self.model.holding.insert(id.into(), only_here.clone());
                }
                let closes = std::mem::take(&mut self.model.is_closing);
                if closes {
                    self.host.go_on();
                }
                let wanted = self.wanted.remove(id);
                self.model.ask_for_versions(LastVersions {
                    machine: id.into(),
                    files: only_here.files,
                    are_returning: only_here.are_returning,
                    is_unknown: only_here.is_unknown,
                    power: match closes {
                        true => Power::Suspend,
                        false => wanted.filter(|_| is_on).unwrap_or(Power::Off),
                    },
                    closes,
                });
            }
            Report::Problem(problem) => {
                // Of a snapshot that nobody asked for
                let machine = self.model.machine(id);
                if machine.is_some_and(|it| it.status == Status::TakingSnapshot)
                    && let Some(running) = self.running.get(id)
                {
                    self.model.set_status(id, Status::from_state(running.state));
                }
                // Maybe it was the text.
                self.model.typing.remove(id);
                self.complain(id, &problem);
                // It may never get to run.
                let is_it = |start: &GroupStart| matches!(&start.current, Some((current, _)) if current == id);
                if let Some(start) = self.starts.iter().find(|start| is_it(start)) {
                    let name = start.name.clone();
                    self.stop_starting(&name);
                }
                // It goes on, so nothing can be closed now.
                self.model.is_closing = false;
                self.host.go_on();
                if let Some(running) = self.running.get(id) {
                    self.model.set_status(id, Status::from_state(running.state));
                }
            }
            Report::Ended(problem) => {
                self.running.remove(id);
                self.model.end_states(id, &[Told::ShutsDown]);
                self.wanted.remove(id);
                self.model.forget(id);
                if let Some(problem) = problem {
                    self.complain(id, &problem);
                }
                self.look();
            }
        }
    }

    /// Has no effect if the machine is not on.
    pub fn send_input(&self, id: &str, input: Input) {
        self.host.send(id, Command::Input(input));
    }

    /// The picture of a machine that has one
    pub fn picture(&mut self, id: &str) -> Option<&mut PictureReader> {
        self.running.get_mut(id)?.picture.as_mut()
    }

    /// What the window does if somebody closes it
    pub fn ask_to_close(&mut self) {
        let has_machines = !self.running.is_empty();
        let mut ids = self.running.keys();
        let asks = self.model.preferences.asks_before_closing
            || ids.any(|id| self.model.used_usb_ports(id) > 0);
        if asks && has_machines && !self.model.is_closing {
            self.model.cancel_question();
            self.model.asks_to_close = true;
            // The answer comes from outside of its screen.
            self.model.keyboard = None;
        } else {
            self.close();
        }
    }

    /// Saves all machines before the program ends.
    pub fn close(&mut self) {
        if self.model.is_closing {
            return;
        }
        self.model.is_closing = true;
        self.model.asks_to_close = false;
        self.cancels.store(true, Ordering::Relaxed);
        for cancels in self.jobs.values() {
            cancels.store(true, Ordering::Relaxed);
        }
        self.starts.clear();
        self.model.starting.clear();
        for id in self.running.keys() {
            self.wanted.insert(id.clone(), Power::Suspend);
            self.model.set_status(id, Status::Suspending);
        }
        self.asked_to_save += 1;
        let messenger = self.messenger();
        self.host.save_all(move || messenger.send(News::SavingAll));
    }

    /// For the end of the program: whoever let a machine do something at last still
    /// gets the answer.
    pub fn end(self) {
        self.host.end();
    }

    pub fn may_end(&self) -> bool {
        // A copy or a job that was cancelled removes what there is of it.
        let has_machines = self.asked_to_save != 0 || !self.running.is_empty();
        let has_jobs = self.model.copying.is_some() || !self.jobs.is_empty();
        self.model.is_closing && !has_machines && !has_jobs
    }
}
