//! Real disks that are only made up: files in the place of devices, and a computer
//! that says what the test wants.

use super::*;
use std::{
    fs::File,
    sync::{Arc, Mutex},
};
use vblub_manager::{
    ChosenDisk, Computer, DiskEvent, KnownMachines, Patience, RealDiskState, Watching,
};

#[derive(Default)]
struct State {
    events: Vec<DiskEvent>,
    wake: Option<Box<dyn Fn() + Send>>,
    /// Where the disk is mounted
    places: Vec<String>,
    /// It is unmounted right after somebody has asked where it is mounted.
    is_unmounted_then: bool,
    /// Why it cannot be opened
    problem: Option<String>,
    /// How often it was opened
    opened: u32,
    /// What this computer must not mount. None while it waits for a disk
    protected: Option<String>,
    is_watched: bool,
    /// The window for the password stays open.
    nobody_answers: bool,
    /// How often somebody stopped waiting for it
    given_up: u32,
}

#[derive(Clone, Default)]
pub struct Fake(Arc<Mutex<State>>, PathBuf);

impl std::fmt::Debug for Fake {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Fake")
    }
}

impl Fake {
    /// The file is what is on the disk.
    pub fn new(path: PathBuf) -> Self {
        fs::write(&path, vec![7; 1 << 20]).unwrap();
        Self(Arc::default(), path)
    }

    pub fn happens(&self, event: DiskEvent) {
        let mut state = self.0.lock().unwrap();
        if event == DiskEvent::Gone {
            state.protected = None;
        }
        state.events.push(event);
        state.wake.as_ref().unwrap()();
    }

    pub fn fails(&self, problem: &str) {
        self.change(|state| state.problem = Some(problem.into()));
    }

    pub fn opened(&self) -> u32 {
        self.look(|state| state.opened)
    }

    fn change(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.0.lock().unwrap());
    }

    fn look<T>(&self, look: impl FnOnce(&State) -> T) -> T {
        look(&self.0.lock().unwrap())
    }
}

impl Computer for Fake {
    fn watch(&self, size: u64, machine: &str) -> Result<Box<dyn Watching>, String> {
        assert!(size == 1 << 20 && ["Test", "One"].contains(&machine));
        self.change(|state| state.is_watched = true);
        Ok(Box::new(self.clone()))
    }

    fn open(
        &self,
        _: &Path,
        chosen: &ChosenDisk,
        _: Option<&str>,
        patience: &Patience,
    ) -> Result<(File, String), String> {
        assert_eq!(chosen.model, "Old Disk");
        let mut state = self.0.lock().unwrap();
        assert!(state.is_watched);
        state.opened += 1;
        if state.nobody_answers {
            drop(state);
            while !patience.is_over() {
                thread::sleep(Duration::from_millis(1));
            }
            self.change(|state| state.given_up += 1);
            return Err("given up".into());
        }
        match &state.problem {
            _ if !state.places.is_empty() => Err("this computer uses it".into()),
            Some(problem) => Err(problem.clone()),
            None => Ok((
                File::open(&self.1).unwrap(),
                format!("disk{}", state.opened),
            )),
        }
    }

    fn places(&self, _: &str) -> Result<Vec<String>, String> {
        Ok(self.look(|state| state.places.clone()))
    }

    fn mounted(&self, _: &Path, _: &ChosenDisk) -> Result<Vec<String>, String> {
        let places = self.places("");
        if self.look(|state| state.is_unmounted_then && !state.places.is_empty()) {
            self.change(|state| state.places.clear());
            self.happens(DiskEvent::Unmounted);
        }
        places
    }
}

impl Watching for Fake {
    fn protect(&self, name: &str) {
        self.change(|state| state.protected = Some(name.into()));
    }

    fn wait(&self) {
        self.change(|state| state.protected = None);
    }

    fn set_wake(&self, wake: Box<dyn Fn() + Send>) {
        self.change(|state| state.wake = Some(wake));
    }

    fn take(&self) -> Vec<DiskEvent> {
        let mut state = self.0.lock().unwrap();
        mem::take(&mut state.events)
    }
}

pub fn chosen() -> ChosenDisk {
    ChosenDisk {
        model: "Old Disk".into(),
        serial: None,
        size: 1 << 20,
    }
}

/// A machine with a made-up disk
struct Try {
    folder: Folder,
    library: Library,
    entry: Entry,
    disk: Fake,
}

impl Try {
    fn new(name: &str) -> Self {
        let folder = Folder::new(name);
        let disk = Fake::new(folder.0.join("disk"));
        let library = folder.library();
        let settings = Settings {
            real_disk: Some(chosen()),
            ..folder.settings("Test", "")
        };
        let entry = library.create(&settings, 0).unwrap();
        Self {
            folder,
            library,
            entry,
            disk,
        }
    }

    fn start(&self) -> (Worker, Receiver<Report>) {
        let (sender, reports) = mpsc::channel();
        let claim = self.library.claim(&self.entry).unwrap();
        let claim = claim.with_computer(Arc::new(self.disk.clone()));
        let program = env::current_exe().unwrap();
        let report = move |report| _ = sender.send(report);
        let worker = Worker::start(claim, program, None, false, report);
        (worker, reports)
    }

    fn is_wrong(&self, is_wrong: bool) {
        let text = if is_wrong { "wrong disk" } else { "" };
        let settings = self.entry.settings.as_ref().unwrap();
        assert!(Path::new(&settings.firmware).starts_with(&self.folder.0));
        fs::write(&settings.firmware, text).unwrap();
    }
}

/// Waits for this state, and returns what is said about it.
#[track_caller]
fn wait_for_disk(reports: &Receiver<Report>, wanted: RealDiskState) -> Option<String> {
    wait_for(reports, |report| match report {
        Report::RealDisk(news) if news.state == wanted => {
            assert_eq!(news.disk, "Old Disk (2 MB)");
            Some(news.message)
        }
        _ => None,
    })
}

#[track_caller]
fn wait_for_problem(reports: &Receiver<Report>, part: &str) {
    let problem = wait_for(reports, |report| match report {
        Report::Problem(problem) => Some(problem),
        _ => None,
    });
    assert!(problem.contains(part), "{problem}");
}

/// Waits until it has done everything that was sent, by something that it refuses.
fn wait_until_done(worker: &Worker, reports: &Receiver<Report>) {
    worker.send(WorkerCommand::Mute(true));
    wait_for_problem(reports, "speakers");
}

/// Before the person has said yes, nobody even opens the disk.
pub fn machines_from_elsewhere_get_no_real_disk() {
    let folder = Folder::new("disk-elsewhere");
    let disk = Fake::new(folder.0.join("disk"));
    let library = folder.library();
    let file = PreferencesFile::in_folder(&folder.0.join("own"));
    allow(&file);
    let path = Some(folder.0.join("library").to_str().unwrap().into());
    file.change(|all| all.machines = path).unwrap();
    let known = KnownMachines::beside(&file);
    known.begin(&library).unwrap();
    let settings = folder.settings("Test", "");
    let firmware = Path::new(&settings.firmware);
    let firmware = library.keep_firmware(firmware).unwrap();
    // It has no other disk that it could start from.
    let settings = Settings {
        real_disk: Some(chosen()),
        firmware,
        ..settings
    };
    let entry = library.create(&settings, 0).unwrap();
    for opened in [0, 1] {
        let claim = library.claim(&entry).unwrap();
        let claim = claim.with_computer(Arc::new(disk.clone()));
        let program = env::current_exe().unwrap();
        let mut running = Running::start(claim, &program, Some(file.clone())).unwrap();
        assert_eq!(disk.opened(), opened);
        let log = log_of(&entry);
        assert_eq!(log.contains("--real-disk"), opened == 1, "{log}");
        running.power_off().unwrap();
        let now = library.with_id(&entry.id).unwrap().settings.unwrap();
        assert_eq!(now.real_disk, Some(chosen()));
        known
            .accept(
                &library,
                &[(entry.id.clone(), known.wants_of(&library, &entry))],
            )
            .unwrap();
    }
}

/// A guest that has taken over its process says again and again that the disk is gone.
pub fn guests_never_ask_for_the_password() {
    let this = Try::new("disk-asks");
    let disk = &this.disk;
    let (worker, reports) = this.start();
    wait_for_disk(&reports, RealDiskState::There);
    let opened = || disk.look(|state| state.opened);
    let (usage, pressed) = (0xfd, true);
    let lies = WorkerCommand::Input(Input::Key { usage, pressed });
    worker.send(lies.clone());
    wait_for_disk(&reports, RealDiskState::Missing);
    // Some disk of the same size comes, but the own one has never gone.
    for _ in 0..3 {
        disk.happens(DiskEvent::Came);
        wait_until_done(&worker, &reports);
    }
    assert_eq!(opened(), 1);
    // Linux lets nobody open a disk twice, so the one that is still open is used again.
    let times = |n| if cfg!(target_os = "linux") { 1 } else { n };
    // A person asks, and it lies about the contents, too.
    this.is_wrong(true);
    for n in 2..4 {
        worker.send(WorkerCommand::Resume);
        // Where nothing is opened again, the second answer is no news.
        if n == 2 || times(n) == n {
            wait_for_disk(&reports, RealDiskState::Changed);
        }
        disk.happens(DiskEvent::Came);
        wait_until_done(&worker, &reports);
        worker.send(WorkerCommand::Save);
        wait_for_problem(&reports, "other contents");
        assert_eq!(opened(), times(n));
    }
    this.is_wrong(false);
    worker.send(WorkerCommand::Resume);
    wait_for_disk(&reports, RealDiskState::There);
    worker.send(lies);
    wait_for_disk(&reports, RealDiskState::Missing);
    disk.happens(DiskEvent::Came);
    wait_until_done(&worker, &reports);
    assert_eq!(opened(), times(4));
    // It really goes and comes back, which counts once.
    disk.happens(DiskEvent::Gone);
    disk.happens(DiskEvent::Came);
    wait_for_disk(&reports, RealDiskState::There);
    assert_eq!(opened(), times(4) + 1);
    worker.send(WorkerCommand::PowerOff);
    wait_for(&reports, |report| {
        matches!(report, Report::Ended(None)).then_some(())
    });
}

/// The system asks for a password, and nobody is there. The machine must not hold its
/// folder for ever, and vBlub must be able to end.
pub fn nobody_has_to_wait_for_a_password() {
    let this = Try::new("disk-waits");
    let disk = &this.disk;
    let given_up = || disk.look(|state| state.given_up);
    disk.change(|state| state.nobody_answers = true);
    for (n, end) in [
        Some(WorkerCommand::PowerOff),
        Some(WorkerCommand::Save),
        // vBlub is closed.
        None,
    ]
    .into_iter()
    .enumerate()
    {
        let (worker, reports) = this.start();
        let times = n as u32 + 1;
        wait_until(|| disk.opened() == times);
        // Others do not end it.
        worker.send(WorkerCommand::Pause);
        assert!(reports.recv_timeout(Duration::from_millis(50)).is_err());
        assert_eq!(given_up(), times - 1);
        match end {
            Some(end) => worker.send(end),
            None => drop(worker),
        }
        // It never began, and nobody has to hear of a problem.
        let first = reports.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(matches!(first, Report::Ended(None)));
        assert_eq!(given_up(), times);
        assert!(!this.entry.folder.join("real-disk.qcow2").exists());
    }

    // The same while the machine runs, and its disk comes back.
    disk.change(|state| state.nobody_answers = false);
    let (worker, reports) = this.start();
    wait_for_disk(&reports, RealDiskState::There);
    disk.change(|state| state.nobody_answers = true);
    disk.happens(DiskEvent::Gone);
    disk.happens(DiskEvent::Came);
    wait_until(|| disk.opened() == 5);
    // Pulled out again, and plugged in again: there is never a second question.
    disk.happens(DiskEvent::Gone);
    disk.happens(DiskEvent::Came);
    wait_until_done(&worker, &reports);
    assert_eq!((disk.opened(), given_up()), (5, 3));
    worker.send(WorkerCommand::GoOnWithoutRealDisk);
    wait_for_disk(&reports, RealDiskState::GivenUp);
    wait_until(|| given_up() == 4);
    worker.send(WorkerCommand::PowerOff);
    wait_for(&reports, |report| {
        matches!(report, Report::Ended(None)).then_some(())
    });
}

pub fn real_disks_come_and_go() {
    let this = Try::new("disk-back");
    let disk = &this.disk;
    let (worker, reports) = this.start();
    wait_for_disk(&reports, RealDiskState::There);
    let protected = || disk.look(|state| state.protected.clone());
    assert_eq!(protected().as_deref(), Some("disk1"));

    // The guest notices it first, or this computer does.
    for by_guest in [true, false] {
        if by_guest {
            let (usage, pressed) = (0xfd, true);
            worker.send(WorkerCommand::Input(Input::Key { usage, pressed }));
            wait_for_state(&reports, MachineState::Paused);
        }
        disk.happens(DiskEvent::Gone);
        if !by_guest {
            wait_for_state(&reports, MachineState::Paused);
        }
        wait_for_disk(&reports, RealDiskState::Missing);
        for command in [
            WorkerCommand::Save,
            WorkerCommand::Reset,
            WorkerCommand::Snapshot("One".into()),
        ] {
            worker.send(command);
            wait_for_problem(&reports, "is not there");
        }

        this.is_wrong(true);
        disk.happens(DiskEvent::Came);
        wait_for_disk(&reports, RealDiskState::Opening);
        let message = wait_for_disk(&reports, RealDiskState::Changed).unwrap();
        assert!(message.contains("without the disk") && message.contains("switch the machine off"));
        assert_eq!(protected(), None);
        worker.send(WorkerCommand::Save);
        wait_for_problem(&reports, "other contents");

        // Nobody gives the password.
        this.is_wrong(false);
        disk.happens(DiskEvent::Gone);
        wait_for_disk(&reports, RealDiskState::Missing);
        disk.change(|state| state.problem = Some("no password".into()));
        disk.happens(DiskEvent::Came);
        let message = wait_for_disk(&reports, RealDiskState::Missing);
        assert_eq!(message.as_deref(), Some("no password"));
        disk.change(|state| state.problem = None);
        // Nobody asks again by itself.
        let opened = disk.look(|state| state.opened);
        disk.happens(DiskEvent::Came);
        wait_until_done(&worker, &reports);
        assert_eq!(disk.look(|state| state.opened), opened);
        worker.send(WorkerCommand::Resume);
        wait_for_disk(&reports, RealDiskState::There);
        assert!(protected().is_some());
        let times = 1 + usize::from(!by_guest);
        wait_until(|| log_of(&this.entry).matches("goes on\n").count() == times);
    }

    // This computer mounts it although it must not.
    let mount = |places: &[&str], event| {
        let places = places.iter().map(ToString::to_string).collect();
        disk.change(|state| state.places = places);
        disk.happens(event);
    };
    let opened = disk.look(|state| state.opened);
    mount(&["/Volumes/Old"], DiskEvent::Mounted);
    let message = wait_for_disk(&reports, RealDiskState::Mounted);
    assert_eq!(message.as_deref(), Some("/Volumes/Old"));
    // Somebody pauses it, so it stays so.
    worker.send(WorkerCommand::Pause);
    wait_until_done(&worker, &reports);
    mount(&[], DiskEvent::Unmounted);
    wait_for_disk(&reports, RealDiskState::There);
    assert_eq!(disk.look(|state| state.opened), opened);
    worker.send(WorkerCommand::Resume);
    wait_for_state(&reports, MachineState::Running);

    // Nobody has noticed that it is mounted.
    disk.change(|state| state.places = vec!["/Volumes/Old".into()]);
    worker.send(WorkerCommand::Save);
    let message = wait_for_disk(&reports, RealDiskState::Mounted);
    assert!(message.is_some());
    disk.change(|state| state.places.clear());
    worker.send(WorkerCommand::Resume);
    wait_for_disk(&reports, RealDiskState::There);
    worker.send(WorkerCommand::Save);
    wait_for(&reports, |report| {
        matches!(report, Report::Ended(None)).then_some(())
    });
    assert!(this.entry.folder.join("run/state").exists());
}

/// The desktop mounts a disk that is plugged in before vBlub can open it.
pub fn real_disks_that_are_mounted_first() {
    let this = Try::new("disk-faster");
    let disk = &this.disk;
    let (worker, reports) = this.start();
    wait_for_disk(&reports, RealDiskState::There);
    let is_mounted = |is_mounted: bool| {
        let places = is_mounted.then(|| "/media/me/Old".to_string());
        disk.change(|state| state.places = places.into_iter().collect());
    };
    // It is unmounted, which is seen, or a person has to say so.
    for (n, is_seen) in [true, false].into_iter().enumerate() {
        disk.happens(DiskEvent::Gone);
        wait_for_disk(&reports, RealDiskState::Missing);
        is_mounted(true);
        disk.happens(DiskEvent::Came);
        let message = wait_for_disk(&reports, RealDiskState::Mounted);
        assert_eq!(message.as_deref(), Some("/media/me/Old"));
        worker.send(WorkerCommand::Save);
        wait_for_problem(&reports, "this computer uses");
        // Too early
        worker.send(WorkerCommand::Resume);
        wait_for_disk(&reports, RealDiskState::Opening);
        wait_for_disk(&reports, RealDiskState::Mounted);
        is_mounted(false);
        if is_seen {
            disk.happens(DiskEvent::Unmounted);
        } else {
            worker.send(WorkerCommand::Resume);
        }
        wait_for_disk(&reports, RealDiskState::There);
        // Nobody tries to open it while it is mounted.
        assert_eq!(disk.opened(), 1 + (n as u32 + 1));
        wait_until(|| log_of(&this.entry).matches("goes on\n").count() == n + 1);
    }

    // Once it was opened, nobody is asked again by itself.
    disk.happens(DiskEvent::Gone);
    disk.fails("no password");
    is_mounted(true);
    disk.happens(DiskEvent::Came);
    wait_for_disk(&reports, RealDiskState::Mounted);
    is_mounted(false);
    disk.happens(DiskEvent::Unmounted);
    let message = wait_for(&reports, |report| match report {
        Report::RealDisk(news) if news.message.as_deref() == Some("no password") => news.message,
        _ => None,
    });
    assert_eq!(message, "no password");
    let opened = disk.opened();
    disk.happens(DiskEvent::Unmounted);
    wait_until_done(&worker, &reports);
    assert_eq!(disk.opened(), opened);
    worker.send(WorkerCommand::PowerOff);
    wait_for(&reports, |report| {
        matches!(report, Report::Ended(None)).then_some(())
    });
}

/// Whoever unmounts it while vBlub looks at it needs no click after that.
pub fn real_disks_that_are_unmounted_meanwhile() {
    let this = Try::new("disk-meanwhile");
    let disk = &this.disk;
    let (worker, reports) = this.start();
    wait_for_disk(&reports, RealDiskState::There);
    disk.change(|state| state.is_unmounted_then = true);
    let comes_back = || {
        disk.happens(DiskEvent::Gone);
        wait_for_disk(&reports, RealDiskState::Missing);
        disk.change(|state| state.places = vec!["/media/me/Old".into()]);
        disk.happens(DiskEvent::Came);
    };
    comes_back();
    wait_for_disk(&reports, RealDiskState::There);
    assert_eq!(disk.opened(), 2);
    wait_until(|| log_of(&this.entry).matches("goes on\n").count() == 1);

    // Whoever gives no password is not asked again.
    disk.fails("no password");
    comes_back();
    let message = wait_for(&reports, |report| match report {
        Report::RealDisk(news) if news.state == RealDiskState::Missing => news.message,
        _ => None,
    });
    assert_eq!(message, "no password");
    for event in [DiskEvent::Mounted, DiskEvent::Unmounted] {
        disk.happens(event);
    }
    wait_until_done(&worker, &reports);
    assert_eq!(disk.opened(), 3);
    worker.send(WorkerCommand::PowerOff);
    wait_for(&reports, |report| {
        matches!(report, Report::Ended(None)).then_some(())
    });
}

pub fn real_disks_that_do_not_come_back() {
    let this = Try::new("disk-gone");
    let disk = &this.disk;
    let (worker, reports) = this.start();
    wait_for_disk(&reports, RealDiskState::There);
    worker.send(WorkerCommand::GoOnWithoutRealDisk);
    wait_for_problem(&reports, "nothing is wrong");
    disk.happens(DiskEvent::Gone);
    wait_for_disk(&reports, RealDiskState::Missing);
    worker.send(WorkerCommand::GoOnWithoutRealDisk);
    wait_for_disk(&reports, RealDiskState::GivenUp);
    wait_until(|| log_of(&this.entry).contains("goes on\n"));
    let log = log_of(&this.entry);
    let places = ["without the disk\n", "goes on\n"].map(|part| log.find(part));
    assert!(places[0].is_some() && places[0] < places[1], "{log}");
    disk.happens(DiskEvent::Came);
    for command in [WorkerCommand::Save, WorkerCommand::Snapshot("One".into())] {
        worker.send(command);
        wait_for_problem(&reports, "without its real disk");
    }
    worker.send(WorkerCommand::Pause);
    wait_for_state(&reports, MachineState::Paused);
    worker.send(WorkerCommand::PowerOff);
    wait_for(&reports, |report| {
        matches!(report, Report::Ended(None)).then_some(())
    });

    // Switching it off always works.
    let (worker, reports) = this.start();
    wait_for_disk(&reports, RealDiskState::There);
    disk.happens(DiskEvent::Gone);
    wait_for_disk(&reports, RealDiskState::Missing);
    worker.send(WorkerCommand::PowerOff);
    wait_for(&reports, |report| {
        matches!(report, Report::Ended(None)).then_some(())
    });
}
