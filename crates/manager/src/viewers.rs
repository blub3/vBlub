//! Lets VNC viewers on this computer see and use a machine; see [`vblub_vnc`].
//! Each machine has a file of its own for it, `vnc.json`, which only the user can
//! read, because the password is in it. It is not in the settings: those are copied
//! into clones and snapshots, and this belongs to one machine alone. Without the
//! file, nobody can come.
//!
//! The program that runs a machine looks at the file all the time. So a change
//! counts at once, whoever made it, and it ends all connections.
//!
//! Nothing here is part of the API for other programs, so that nobody can switch it
//! on or read the password there.

use crate::{
    Entry, Input, Layout, Library, Want,
    library::{LOCKED, cannot, read_settings, refuse_link},
    typing,
};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fs::File,
    io::{self, ErrorKind, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender},
    },
    thread,
    time::{Duration, Instant},
};
use vblub_control::{
    files,
    picture::{PictureReader, PictureTarget},
};
use vblub_vnc::{self as vnc, Desk, Hands, News, Password, Place, Screen, Server};

const FILE: &str = "vnc.json";
const VERSION: u32 = 1;
/// More than the file needs
const MAX_FILE: u64 = 1 << 12;
/// Others are only for administrators on some systems.
pub const MIN_VIEWER_PORT: u16 = 1024;
/// Not the usual 5900, where this computer may show its own screen
const FIRST_PORT: u16 = 5910;
/// How soon a change of the file counts
const TIME_PER_LOOK: Duration = Duration::from_millis(500);
/// After the port was not free
const TIME_PER_ATTEMPT: Duration = Duration::from_secs(10);
/// After so many inputs, a viewer waits until the machine has them. Otherwise, one
/// that never stops could fill the memory.
const INPUTS_AT_ONCE: usize = 32;
const PATIENCE: Duration = Duration::from_secs(10);
/// For the first picture. A viewer that comes before it hears of another size, and
/// some never learn the right one.
const TIME_TO_SHOW: Duration = Duration::from_secs(2);

/// How a machine can be seen with VNC
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ViewerSettings {
    pub is_on: bool,
    /// Of 127.0.0.1
    pub port: u16,
    /// Nobody can type or use the pointer.
    pub only_looks: bool,
    /// How the keyboard is set up in the guest
    pub layout: Layout,
}

/// Without `Debug`, because of the password
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case", deny_unknown_fields)]
struct Stored {
    version: u32,
    on: bool,
    port: u16,
    only_looks: bool,
    layout: Layout,
    password: String,
}

impl Stored {
    /// Tells passwords apart without saying them. So short, it also fits to others, but
    /// nobody can find one that fits without seeing this.
    fn mark(&self) -> String {
        const QUESTION: &[u8; 16] = b"Which one is it?";
        let password = Password::parse(&self.password);
        let answer = password.map(|password| password.answer(QUESTION));
        let start = answer.iter().flatten().take(4);
        start.map(|byte| format!("{byte:02x}")).collect()
    }

    fn want(&self) -> Option<Want> {
        self.on.then(|| Want::Viewers {
            port: self.port,
            can_use: !self.only_looks,
            password: self.mark(),
        })
    }

    /// What the person agrees to with this
    fn names(&self) -> Vec<Want> {
        let mark = Want::Password(self.mark());
        self.want().into_iter().chain([mark]).collect()
    }

    fn settings(&self) -> ViewerSettings {
        ViewerSettings {
            is_on: self.on,
            port: self.port,
            only_looks: self.only_looks,
            layout: self.layout,
        }
    }

    /// None if there is no file. No problem says what is in it.
    fn read(folder: &Path) -> Result<Option<Self>, String> {
        refuse_link(folder)?;
        let path = folder.join(FILE);
        let file = match files::open_plain(&path, File::options().read(true)) {
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            file => file.map_err(cannot("read", &path))?,
        };
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let metadata = file.metadata().map_err(cannot("read", &path))?;
            if metadata.mode() & 0o077 != 0 {
                return Err(format!(
                    "others can read {}, so its password is worth nothing; a new one helps",
                    path.display()
                ));
            }
        }
        let mut json = Vec::new();
        file.take(MAX_FILE)
            .read_to_end(&mut json)
            .map_err(cannot("read", &path))?;
        let stored = serde_json::from_slice(&json).ok();
        let stored = stored.filter(|own: &Self| {
            own.version == VERSION
                && own.port >= MIN_VIEWER_PORT
                && Password::parse(&own.password).is_some()
        });
        let problem = || {
            format!(
                "{} is damaged or from another version of vBlub",
                path.display()
            )
        };
        stored.map(Some).ok_or_else(problem)
    }

    fn write(&self, folder: &Path) -> Result<(), String> {
        let path = folder.join(FILE);
        let new = folder.join(format!("{FILE}.new"));
        let write = || {
            // A program that was killed can have left it.
            remove(&new)?;
            let mut options = File::options();
            options.write(true).create_new(true);
            #[cfg(unix)]
            std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
            let mut file = options.open(&new)?;
            file.write_all(&serde_json::to_vec_pretty(self)?)?;
            file.sync_all()?;
            // Windows does not rename open files.
            drop(file);
            files::rename(&new, &path)?;
            files::sync_folder(&path)
        };
        write().map_err(|error| {
            _ = remove(&new);
            cannot("write", &path)(error)
        })
    }
}

fn remove(path: &Path) -> io::Result<()> {
    match files::remove(path) {
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

/// For good, and not into the trash
pub(crate) fn forget(folder: &Path) -> Result<(), String> {
    for name in [FILE.to_string(), format!("{FILE}.new")] {
        let path = folder.join(name);
        remove(&path).map_err(cannot("remove", &path))?;
    }
    Ok(())
}

/// The same as [`Library::renew_viewer_password`], also for a machine that never had one.
/// Returns the mark of the new one.
pub(crate) fn renew(library: &Library, entry: &Entry) -> Result<Option<String>, String> {
    let new = library.renew(entry)?;
    Ok(new.map(|new| new.mark()))
}

/// The viewers that could come, without looking at any other machine. A file that nobody
/// can use lets nobody in.
pub(crate) fn want_if_on(folder: &Path) -> Option<Want> {
    Stored::read(folder).ok()??.want()
}

/// Of the password in the folder, also if viewers are off
pub(crate) fn password_mark(folder: &Path) -> Option<String> {
    Some(Stored::read(folder).ok()??.mark())
}

fn make_up() -> Result<String, String> {
    let password = Password::new();
    let password = password.map_err(|error| format!("cannot make up a password: {error}"))?;
    Ok(password.as_str().into())
}

impl Library {
    /// For a machine that never had any, they are off, with a port that no other
    /// machine has.
    pub fn viewers(&self, entry: &Entry) -> Result<ViewerSettings, String> {
        if let Some(stored) = Stored::read(&entry.folder)? {
            return Ok(stored.settings());
        }
        let others = self.list()?;
        let mut taken = BTreeSet::new();
        for other in others.iter().filter(|other| other.id != entry.id) {
            if let Ok(Some(stored)) = Stored::read(&other.folder) {
                taken.insert(stored.port);
            }
        }
        for settings in others
            .iter()
            .filter_map(|other| other.settings.as_ref().ok())
        {
            taken.extend(settings.forwards.iter().map(|forward| forward.here));
        }
        let port = (FIRST_PORT..=u16::MAX).find(|port| !taken.contains(port));
        Ok(ViewerSettings {
            is_on: false,
            port: port.unwrap_or(FIRST_PORT),
            only_looks: false,
            layout: Layout::default(),
        })
    }

    /// Also while the machine runs. Ends all connections if anything changes.
    /// Switching it off always works.
    pub fn set_viewers(&self, entry: &Entry, new: &ViewerSettings) -> Result<(), String> {
        let _library = self.lock()?;
        refuse_link(&entry.folder)?;
        let old = Stored::read(&entry.folder);
        if !new.is_on && old.is_err() {
            // Nothing of it can be used, and nobody needs it now.
            return forget(&entry.folder);
        }
        let old = old?;
        let old_settings = old.as_ref().map(Stored::settings);
        if old_settings.as_ref() == Some(new) {
            return Ok(());
        }
        let was_only_switched_off = old_settings.clone().is_some_and(|old| {
            let is_on = false;
            ViewerSettings { is_on, ..old } == *new
        });
        if !was_only_switched_off {
            let settings = read_settings(&entry.folder)?;
            if settings.locked && (new.is_on || old_settings.is_some()) {
                return Err(LOCKED.into());
            }
            if settings.template && new.is_on {
                return Err("a template never runs, so there is nothing to see".into());
            }
            if new.port < MIN_VIEWER_PORT {
                return Err(format!(
                    "the port for viewers must be {MIN_VIEWER_PORT} to {}",
                    u16::MAX
                ));
            }
        }
        // Whoever put another file there knows the password in it.
        let password = match old.filter(|old| self.knows(&entry.folder, old)) {
            Some(old) => old.password,
            None => make_up()?,
        };
        let stored = Stored {
            version: VERSION,
            on: new.is_on,
            port: new.port,
            only_looks: new.only_looks,
            layout: new.layout,
            password,
        };
        self.keep(entry, stored.names(), || stored.write(&entry.folder))
    }

    fn knows(&self, folder: &Path, stored: &Stored) -> bool {
        self.has_agreed_to(folder, &Want::Password(stored.mark()))
    }

    /// What viewers ask for. None if they were never switched on. Only for somebody
    /// who wants to see it now; it belongs in no message.
    pub fn viewer_password(&self, entry: &Entry) -> Result<Option<String>, String> {
        Ok(Stored::read(&entry.folder)?.map(|stored| stored.password))
    }

    /// Makes up another password, which ends all connections. Also helps if nobody
    /// can use the file any more; viewers are off then.
    pub fn renew_viewer_password(&self, entry: &Entry) -> Result<(), String> {
        if let Ok(None) = Stored::read(&entry.folder) {
            return Err("viewers were never switched on for the machine".into());
        }
        self.renew(entry).map(drop)
    }

    /// None if there is no password now
    fn renew(&self, entry: &Entry) -> Result<Option<Stored>, String> {
        let _library = self.lock()?;
        refuse_link(&entry.folder)?;
        let Ok(old) = Stored::read(&entry.folder) else {
            forget(&entry.folder)?;
            return Ok(None);
        };
        let Some(old) = old else {
            return Ok(None);
        };
        let password = make_up()?;
        let new = Stored { password, ..old };
        self.keep(entry, new.names(), || new.write(&entry.folder))?;
        Ok(Some(new))
    }
}

/// What the viewers of a machine want from the program that runs it
pub(crate) enum Wish {
    /// To hear where the picture is, now and whenever that changes
    Picture(Box<dyn Fn(&Path) + Send>),
    /// The number of a viewer, which is never used twice, and who waits until the
    /// machine has the input
    Input(u64, Input, Option<Sender<()>>),
    /// For the person
    Problem(String),
}

type Tell = Box<dyn Fn(Wish) + Send + Sync>;

/// The file with the picture, and how many there were
type Picture = Arc<Mutex<(u64, PathBuf)>>;

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // Nobody leaves anything half done in there.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Looks after the viewers of a machine that runs, until this is dropped. That does
/// not wait.
pub(crate) struct Viewers {
    number: u64,
    /// Its end is the end of the thread.
    _end: Sender<()>,
}

impl Viewers {
    /// `tell` gets the number of this, because a wish can still be on its way when
    /// the machine runs again. `is_allowed` says whether the person agreed to these
    /// viewers, because somebody else can change the file while the machine runs.
    pub fn start(
        folder: PathBuf,
        name: String,
        is_allowed: impl Fn(&Want) -> bool + Send + 'static,
        tell: impl Fn(u64, Wish) + Send + Sync + 'static,
    ) -> Self {
        static NUMBERS: AtomicU64 = AtomicU64::new(0);
        let number = NUMBERS.fetch_add(1, Ordering::Relaxed);
        let (sender, end) = mpsc::channel();
        let seat = Seat {
            name,
            tell: Arc::new(Box::new(move |wish| tell(number, wish))),
            picture: Picture::default(),
            has_asked: Arc::default(),
        };
        thread::spawn(move || watch(&folder, &is_allowed, &seat, &end));
        Self {
            number,
            _end: sender,
        }
    }

    /// For a machine that nobody may see
    pub fn none() -> Self {
        Self {
            // No machine gets so far.
            number: u64::MAX,
            _end: mpsc::channel().0,
        }
    }

    pub fn is(&self, number: u64) -> bool {
        self.number == number
    }
}

#[derive(Clone)]
struct Seat {
    name: String,
    tell: Arc<Tell>,
    picture: Picture,
    /// Whether the machine was asked to share its screen
    has_asked: Arc<Mutex<bool>>,
}

fn watch(folder: &Path, is_allowed: &dyn Fn(&Want) -> bool, seat: &Seat, end: &Receiver<()>) {
    let mut server: Option<Server> = None;
    let mut last = Ok(None);
    let mut next_attempt: Option<Instant> = None;
    loop {
        let now = Stored::read(folder).map(|stored| stored.filter(|stored| stored.on));
        let now = now.and_then(|stored| match stored.as_ref().and_then(Stored::want) {
            // After a no, the next look asks again, because a yes can come.
            Some(want) if last.as_ref() != Ok(&stored) && !is_allowed(&want) => {
                Err("something else changed who may come; see the page of the machine".into())
            }
            _ => Ok(stored),
        });
        let is_new = now != last;
        if is_new {
            // First, because the port can be the same. This ends the connections.
            drop(server.take());
            next_attempt = Some(Instant::now());
            if let Err(problem) = &now {
                (seat.tell)(Wish::Problem(format!("viewers cannot come: {problem}")));
            }
            last = now;
        }
        if let (Ok(Some(stored)), Some(_)) =
            (&last, next_attempt.filter(|next| *next <= Instant::now()))
        {
            match open(stored, seat) {
                Ok(open) => {
                    server = Some(open);
                    next_attempt = None;
                }
                Err(problem) => {
                    // It can become free, but nobody has to hear of that twice.
                    if is_new {
                        (seat.tell)(Wish::Problem(problem));
                    }
                    next_attempt = Some(Instant::now() + TIME_PER_ATTEMPT);
                }
            }
        }
        if end.recv_timeout(TIME_PER_LOOK) != Err(RecvTimeoutError::Timeout) {
            return;
        }
    }
}

fn open(stored: &Stored, seat: &Seat) -> Result<Server, String> {
    let port = stored.port;
    let password = Password::parse(&stored.password).ok_or("the password is damaged")?;
    let desk = MachineDesk {
        seat: seat.clone(),
        only_looks: stored.only_looks,
        layout: stored.layout,
    };
    Server::open(port, password, Box::new(desk)).map_err(|error| match error.kind() {
        ErrorKind::AddrInUse => format!(
            "viewers cannot come, because another program uses the port {port}; choose \
             another one, or it opens once the port is free"
        ),
        _ => format!("viewers cannot come: {error}"),
    })
}

struct MachineDesk {
    seat: Seat,
    only_looks: bool,
    layout: Layout,
}

impl Desk for MachineDesk {
    fn sit_down(&self) -> Option<Place> {
        static NUMBERS: AtomicU64 = AtomicU64::new(0);
        // Until somebody looks, the machine does not have to show anything.
        if !std::mem::replace(&mut *lock(&self.seat.has_asked), true) {
            let picture = self.seat.picture.clone();
            (self.seat.tell)(Wish::Picture(Box::new(move |path| {
                let mut picture = lock(&picture);
                *picture = (picture.0 + 1, path.into());
            })));
        }
        let start = Instant::now();
        while lock(&self.seat.picture).0 == 0 && start.elapsed() < TIME_TO_SHOW {
            thread::sleep(Duration::from_millis(10));
        }
        let hands = MachineHands {
            number: NUMBERS.fetch_add(1, Ordering::Relaxed),
            tell: self.seat.tell.clone(),
            held: BTreeSet::new(),
            count: 0,
        };
        let layout = self.layout;
        Some(Place {
            name: self.seat.name.clone(),
            screen: Box::new(MachineScreen {
                picture: self.seat.picture.clone(),
                number: 0,
                reader: None,
            }),
            hands: (!self.only_looks).then(|| Box::new(hands) as _),
            layout: Box::new(move |character| typing::keys_for(character, layout)),
        })
    }

    fn tell(&self, news: News) {
        if news == News::Failed {
            let problem = "the connection of a viewer ended because of a mistake in vBlub";
            (self.seat.tell)(Wish::Problem(problem.into()));
        }
    }
}

struct MachineScreen {
    picture: Picture,
    /// Of the file that the reader has
    number: u64,
    reader: Option<PictureReader>,
}

/// So that no picture is copied twice
struct Target<'a>(&'a mut vnc::Picture);

impl PictureTarget for Target<'_> {
    fn begin(&mut self, width: usize, height: usize) {
        self.0.pixels.clear();
        (self.0.width, self.0.height) = (width, height);
    }

    fn row(&mut self, pixels: impl ExactSizeIterator<Item = u32>) {
        self.0.pixels.extend(pixels);
    }
}

impl Screen for MachineScreen {
    fn look(&mut self, picture: &mut vnc::Picture) -> bool {
        // After a snapshot, another process goes on with another file.
        let (number, path) = lock(&self.picture).clone();
        if number != self.number {
            self.number = number;
            // If it is gone already, the next one is on its way.
            self.reader = PictureReader::open(&path).ok();
        }
        let reader = self.reader.as_mut();
        reader.is_some_and(|reader| reader.read(&mut Target(picture)))
    }
}

struct MachineHands {
    number: u64,
    tell: Arc<Tell>,
    /// What this viewer presses. The other side forgets that when the machine
    /// stands still, but a key can still be on its way then.
    held: BTreeSet<Held>,
    count: usize,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Held {
    Key(u8),
    Button(u8),
}

impl MachineHands {
    fn send(&mut self, input: Input) {
        self.count += 1;
        if !self.count.is_multiple_of(INPUTS_AT_ONCE) {
            (self.tell)(Wish::Input(self.number, input, None));
            return;
        }
        let (sender, done) = mpsc::channel();
        (self.tell)(Wish::Input(self.number, input, Some(sender)));
        // Also ends if nobody takes it.
        _ = done.recv_timeout(PATIENCE);
    }

    fn note(&mut self, held: Held, pressed: bool) {
        if pressed {
            self.held.insert(held);
        } else {
            self.held.remove(&held);
        }
    }

    fn release(&mut self) {
        let pressed = false;
        for held in std::mem::take(&mut self.held) {
            let input = match held {
                Held::Key(usage) => Input::Key { usage, pressed },
                Held::Button(button) => Input::PointerButton { button, pressed },
            };
            (self.tell)(Wish::Input(self.number, input, None));
        }
    }
}

impl Hands for MachineHands {
    fn input(&mut self, input: vnc::Input) {
        let input = match input {
            vnc::Input::Key { usage, pressed } => {
                self.note(Held::Key(usage), pressed);
                Input::Key { usage, pressed }
            }
            vnc::Input::Button { button, pressed } => {
                self.note(Held::Button(button), pressed);
                Input::PointerButton { button, pressed }
            }
            vnc::Input::MovePointer { x, y } => Input::MovePointer { x, y },
            vnc::Input::Scroll { steps } => Input::Scroll { steps },
            vnc::Input::Release => return self.release(),
        };
        self.send(input);
    }
}

impl Drop for MachineHands {
    /// Whatever ended the connection
    fn drop(&mut self) {
        self.release();
    }
}
