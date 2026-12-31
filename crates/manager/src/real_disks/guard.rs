//! The real disk of a machine that is on: whether it is still there, and whether
//! this computer leaves it alone. [`crate::Running`] acts on that.

use super::{Library, RealDisks, system};
use crate::{KnownMachines, settings::ChosenDisk};
use serde::{Deserialize, Serialize};
use std::{
    fmt,
    fs::File,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, TryRecvError},
    },
    thread,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RealDiskState {
    /// The machine uses it.
    There,
    /// It is pulled out. The machine is paused, as in the next three states.
    Missing,
    /// This computer has mounted it, although vBlub refuses that, or because it was faster
    /// than vBlub when the disk came back.
    Mounted,
    /// It is back, or one that looks like it. The system may be asking for the password.
    Opening,
    /// A disk is there, but its contents are not those that the guest knows.
    Changed,
    /// The machine goes on without it, and every access fails.
    GivenUp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RealDiskNews {
    pub state: RealDiskState,
    /// Its name and size. The disk says what its name is, so this is foreign text.
    pub disk: String,
    /// For people
    pub message: Option<String>,
}

/// Something that happened to the disk
#[doc(hidden)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiskEvent {
    /// It is pulled out, or the one that came instead.
    Gone,
    /// This computer uses it itself, whatever was refused.
    Mounted,
    Unmounted,
    /// While the disk is missing, one of its size was plugged in.
    Came,
}

/// Keeps this computer from mounting the disk until it is dropped.
#[doc(hidden)]
pub trait Watching: Send + fmt::Debug {
    /// Protects the disk with this name, such as `disk4`, until it is pulled out.
    /// Before and after that, it does so for all disks of the same size.
    fn protect(&self, name: &str);
    /// The disk is a wrong one. The right one can come, once this one is gone.
    fn wait(&self);
    /// Called on another thread after each event
    fn set_wake(&self, wake: Box<dyn Fn() + Send>);
    fn take(&self) -> Vec<DiskEvent>;
}

/// Whether somebody still waits for a disk that is just being opened. The system may
/// show a window for a password, and nobody may be there to answer it.
#[doc(hidden)]
#[derive(Clone)]
pub struct Patience(Arc<dyn Fn() -> bool + Send + Sync>);

impl Patience {
    pub(crate) fn new(waits: impl Fn() -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(waits))
    }

    /// Asked again and again
    pub fn is_over(&self) -> bool {
        !self.0()
    }
}

/// Somebody waits all the time.
impl Default for Patience {
    fn default() -> Self {
        Self::new(|| true)
    }
}

impl fmt::Debug for Patience {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Patience").finish_non_exhaustive()
    }
}

/// Somebody waits until this is dropped.
#[derive(Debug, Default)]
struct Waiting(Arc<AtomicBool>);

impl Waiting {
    fn patience(&self) -> Patience {
        let is_over = self.0.clone();
        Patience::new(move || !is_over.load(Ordering::Relaxed))
    }
}

impl Drop for Waiting {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

/// What machines need from this computer for their real disks. Tests make one up.
#[doc(hidden)]
pub trait Computer: Send + Sync + fmt::Debug {
    fn watch(&self, size: u64, machine: &str) -> Result<Box<dyn Watching>, String>;
    /// Opens it for reading, and says what its name is now. The system can ask the
    /// person for a password meanwhile. `held` is the name of the disk that the
    /// machine still has open. It ends soon once `patience` is over; on macOS, only the
    /// person can end the question.
    fn open(
        &self,
        library: &Path,
        chosen: &ChosenDisk,
        held: Option<&str>,
        patience: &Patience,
    ) -> Result<(File, String), String>;
    /// Where the disk with this name is mounted
    fn places(&self, name: &str) -> Result<Vec<String>, String>;
    /// The same for the chosen one, whatever its name is now
    fn mounted(&self, library: &Path, chosen: &ChosenDisk) -> Result<Vec<String>, String>;
}

#[derive(Debug)]
pub(crate) struct ThisComputer {
    /// As in the library whose machine needs the disk
    pub known: Option<KnownMachines>,
}

impl ThisComputer {
    fn library(&self, folder: &Path) -> Result<Library, String> {
        Ok(Library::open_existing(folder)?.knowing(self.known.clone()))
    }
}

impl Computer for ThisComputer {
    fn watch(&self, size: u64, machine: &str) -> Result<Box<dyn Watching>, String> {
        system::watch(size, machine)
    }

    fn open(
        &self,
        library: &Path,
        chosen: &ChosenDisk,
        held: Option<&str>,
        patience: &Patience,
    ) -> Result<(File, String), String> {
        let library = self.library(library)?;
        let list = |opened: Option<&str>| -> Result<RealDisks, String> {
            library.real_disks_with(opened.or(held))
        };
        system::open(chosen, list, patience)
    }

    fn places(&self, name: &str) -> Result<Vec<String>, String> {
        system::places(name)
    }

    fn mounted(&self, library: &Path, chosen: &ChosenDisk) -> Result<Vec<String>, String> {
        let disks = self.library(library)?.real_disks()?;
        Ok(disks.only(chosen)?.mounted)
    }
}

/// What somebody can do about a disk that has changed
pub(crate) const CHANGED: &str = "going on with it would damage the guest's files. Go on without \
                                  the disk, or switch the machine off, unless you have the disk \
                                  with the old contents";

/// So long, the system may need for all parts of a disk that was just plugged in.
const SETTLING: Duration = Duration::from_secs(1);

type Opened = Result<(File, String), Unusable>;

/// Why the disk cannot be used now
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Unusable {
    /// This computer uses it itself, here. Nobody was asked for a password.
    Mounted(String),
    /// For people
    Other(String),
}

#[derive(Debug)]
pub(crate) struct Guard {
    computer: Arc<dyn Computer>,
    library: PathBuf,
    chosen: ChosenDisk,
    pub watch: Box<dyn Watching>,
    /// The disk as the machine has it. None once it is pulled out
    pub held: Option<(File, String)>,
    pub news: RealDiskNews,
    /// This computer has seen that somebody pulled a disk out, and no disk was opened
    /// since then, which can ask for a password. The process of the machine says that its disk is gone,
    /// too, but a guest could have taken it over, and it must not make the system ask again
    /// and again.
    may_ask: bool,
    /// The machine ran before it was paused because of the disk.
    pub goes_on: bool,
    /// While it was being opened, this computer stopped using it.
    pub was_unmounted: bool,
    opening: Option<(Receiver<Opened>, Waiting)>,
}

impl Guard {
    /// Opens the disk. From before that on, this computer does not mount it.
    pub fn new(
        computer: Arc<dyn Computer>,
        library: &Path,
        chosen: &ChosenDisk,
        machine: &str,
        patience: &Patience,
    ) -> Result<Self, String> {
        let watch = computer.watch(chosen.size, machine)?;
        let (file, name) = computer.open(library, chosen, None, patience)?;
        watch.protect(&name);
        let news = RealDiskNews {
            state: RealDiskState::There,
            disk: chosen.to_string(),
            message: None,
        };
        Ok(Self {
            computer,
            library: library.into(),
            chosen: chosen.clone(),
            watch,
            held: Some((file, name)),
            news,
            may_ask: false,
            goes_on: false,
            was_unmounted: false,
            opening: None,
        })
    }

    /// The machine must stand still.
    pub fn is_in_trouble(&self) -> bool {
        !matches!(
            self.news.state,
            RealDiskState::There | RealDiskState::GivenUp
        )
    }

    /// Why nothing is possible now
    pub fn trouble(&self) -> String {
        let disk = &self.news.disk;
        let first = match self.news.state {
            RealDiskState::There | RealDiskState::GivenUp => String::new(),
            RealDiskState::Missing => {
                format!("the machine stands still, because {disk} is not there")
            }
            RealDiskState::Mounted => {
                format!("the machine stands still, because this computer uses {disk} itself")
            }
            RealDiskState::Opening => format!("{disk} is just being opened"),
            RealDiskState::Changed => {
                format!("the machine stands still, because {disk} has other contents than before")
            }
        };
        match &self.news.message {
            Some(message) if !first.is_empty() => format!("{first}: {message}"),
            _ => first,
        }
    }

    pub fn set(&mut self, state: RealDiskState, message: Option<String>) {
        self.news.state = state;
        self.news.message = message;
    }

    /// Only for what this computer has seen
    pub fn gone(&mut self) {
        self.held = None;
        self.may_ask = true;
        if self.news.state != RealDiskState::Opening {
            self.set(RealDiskState::Missing, None);
        }
    }

    /// The one that came is mounted. Once it is not any more, it may be opened without
    /// anybody having asked for it. That can have happened already.
    pub fn wait_for_unmounting(&mut self, places: String, wake: Wake) {
        self.may_ask = true;
        self.set(RealDiskState::Mounted, Some(places));
        if self.was_unmounted {
            self.open_by_itself(wake);
        }
    }

    /// Opens the one that came, without anybody having asked for it.
    pub fn open_by_itself(&mut self, wake: Wake) {
        if std::mem::take(&mut self.may_ask) {
            self.open(wake);
        }
    }

    /// Where this computer uses the disk itself. Not knowing it counts, too.
    pub fn places(&self) -> Option<String> {
        let (_, name) = self.held.as_ref()?;
        match self.computer.places(name) {
            Ok(places) if places.is_empty() => None,
            Ok(places) => Some(places.join(", ")),
            Err(problem) => Some(problem),
        }
    }

    /// Opens the disk again, on another thread, because that can wait for a person. If
    /// one waits already, it gives up.
    pub fn open(&mut self, wake: Wake) {
        let (sender, opening) = mpsc::channel();
        let waiting = Waiting::default();
        let patience = waiting.patience();
        let computer = self.computer.clone();
        let (library, chosen) = (self.library.clone(), self.chosen.clone());
        let held = self.held.as_ref().map(|(_, name)| name.clone());
        thread::spawn(move || {
            thread::sleep(SETTLING);
            let mounted = || match computer.mounted(&library, &chosen) {
                Ok(places) if !places.is_empty() => Some(Unusable::Mounted(places.join(", "))),
                _ => None,
            };
            // First, because nobody can tell from a refusal whether it was unmounted since
            // then.
            let opened = match mounted() {
                Some(mounted) => Err(mounted),
                None => computer
                    .open(&library, &chosen, held.as_deref(), &patience)
                    .map_err(|problem| mounted().unwrap_or(Unusable::Other(problem))),
            };
            _ = sender.send(opened);
            wake.call();
        });
        self.opening = Some((opening, waiting));
        self.was_unmounted = false;
        self.set(RealDiskState::Opening, None);
    }

    /// What became of that, once
    pub fn take_opened(&mut self) -> Option<Opened> {
        let result = match self.opening.as_ref()?.0.try_recv() {
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => Err(Unusable::Other("opening it failed".into())),
            Ok(result) => result,
        };
        self.opening = None;
        Some(result)
    }

    /// Nobody needs the disk any more.
    pub fn give_up(&mut self) {
        self.held = None;
        self.opening = None;
        self.set(RealDiskState::GivenUp, None);
    }
}

/// Tells somebody that there is something new. All clones do the same.
#[derive(Clone)]
pub(crate) struct Wake(Arc<Mutex<dyn Fn() + Send>>);

impl Wake {
    pub fn new(wake: impl Fn() + Send + 'static) -> Self {
        Self(Arc::new(Mutex::new(wake)))
    }

    pub fn call(&self) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)();
    }
}

impl fmt::Debug for Wake {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Wake").finish_non_exhaustive()
    }
}
