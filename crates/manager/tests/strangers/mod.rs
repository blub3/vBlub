//! What a machine from elsewhere gets when it starts. `elsewhere.rs` has the rest.

use super::*;
use vblub_manager::{KnownMachines, Want};

struct Gift {
    folder: Folder,
    library: Library,
    file: PreferencesFile,
    known: KnownMachines,
    entry: Entry,
}

impl Gift {
    /// A machine that somebody else made, which names everything
    fn new(name: &str, faults: &str) -> Self {
        let folder = Folder::new(name);
        let library = folder.library();
        let file = PreferencesFile::in_folder(&folder.0.join("own"));
        allow(&file);
        let path = Some(folder.0.join("library").to_str().unwrap().into());
        file.change(|all| all.machines = path).unwrap();
        let known = KnownMachines::beside(&file);
        known.begin(&library).unwrap();
        let shared = folder.0.join("shared");
        fs::create_dir(&shared).unwrap();
        let settings = folder.settings("Gift", faults);
        // Otherwise, it is a file of the person, too.
        let firmware = library
            .keep_firmware(Path::new(&settings.firmware))
            .unwrap();
        let settings = Settings {
            firmware,
            network: Network::Nat,
            forwards: vec!["50081:80".parse().unwrap()],
            open_to: Some("10.1.2.0/24".parse().unwrap()),
            shared_folder: Some(shared.to_str().unwrap().into()),
            dvd: Some(folder.0.join("disc.iso").to_str().unwrap().into()),
            ..settings
        };
        let entry = library.create(&settings, 0).unwrap();
        Self {
            folder,
            library,
            file,
            known,
            entry,
        }
    }

    fn start(&self) -> Result<Running, String> {
        let claim = self.library.claim(&self.entry).unwrap();
        let program = env::current_exe().unwrap();
        Running::start(claim, &program, Some(self.file.clone()))
    }

    fn accept(&self) {
        let id = self.entry.id.clone();
        let shown = self.known.wants_of(&self.library, &self.entry);
        self.known.accept(&self.library, &[(id, shown)]).unwrap();
    }

    fn settings(&self) -> Settings {
        let entry = self.library.with_id(&self.entry.id).unwrap();
        entry.settings.unwrap()
    }
}

/// What the settings name
const PARTS: [&str; 4] = ["--share", "--dvd", "--forward", "--open-to"];

pub fn machines_from_elsewhere_start_without() {
    let gift = Gift::new("gift", "");
    let before = gift.settings();
    let mut running = gift.start().unwrap();
    let log = log_of(&gift.entry);
    assert!(log.contains(r#""--network", "isolated""#), "{log}");
    for part in PARTS {
        assert!(!log.contains(part), "{part}: {log}");
    }
    assert_eq!(*running.openness(), Openness::Private);
    // A yes counts from the next start on.
    gift.accept();
    running.power_off().unwrap();
    drop(running);
    assert_eq!(gift.settings(), before);

    let mut running = gift.start().unwrap();
    let log = log_of(&gift.entry);
    assert!(log.contains(r#""--network", "nat""#), "{log}");
    for part in PARTS {
        assert!(log.contains(part), "{part}: {log}");
    }
    assert_eq!(*running.openness(), Openness::Open);
    running.power_off().unwrap();
}

/// The guest can read its firmware, so it must not be any file of the person.
pub fn firmware_from_elsewhere_is_not_read() {
    let gift = Gift::new("firmware", "");
    let secret = gift.folder.0.join("secret");
    fs::write(&secret, "private").unwrap();
    let settings = Settings {
        firmware: secret.to_str().unwrap().into(),
        ..gift.settings()
    };
    gift.library.change(&gift.entry, &settings).unwrap();
    // The stand-in brings no firmware that could be used instead.
    assert_refused(
        gift.start(),
        "names a file of this computer as its firmware",
    );
    assert!(!gift.entry.folder.join("log.txt").exists());
}

/// A state as `vblub` writes it, as far as the manager reads it
fn suspend(entry: &Entry, drives: &[&str]) {
    let drives: Vec<_> = drives
        .iter()
        .map(|it| format!(r#"{{"place":"{it}"}}"#))
        .collect();
    let text = format!(r#"{{"version":1,"drives":[{}]}}"#, drives.join(","));
    let mut state = b"vBlubSav".to_vec();
    state.extend((text.len() as u32).to_le_bytes());
    state.extend(text.bytes());
    fs::write(entry.folder.join("run/state"), state).unwrap();
}

pub fn suspended_machines_from_elsewhere_wait_for_an_answer() {
    // The stand-in ends before it reads the state, which is none of its own.
    let gift = Gift::new("suspended", "cannot start");
    suspend(&gift.entry, &["disk", "dvd"]);
    let state = fs::read(gift.entry.folder.join("run/state")).unwrap();
    assert_refused(gift.start(), "disc.iso");
    assert_eq!(
        fs::read(gift.entry.folder.join("run/state")).unwrap(),
        state
    );

    // One that never had the disc goes on without it, also after a yes.
    suspend(&gift.entry, &["disk"]);
    assert_refused(gift.start(), "the stand-in cannot start");
    gift.accept();
    assert_refused(gift.start(), "the stand-in cannot start");
    suspend(&gift.entry, &["disk", "dvd"]);
    assert_refused(gift.start(), "the stand-in cannot start");
}

/// The machine stands still while `vblub` tries the memory of a snapshot, but its disc would
/// be opened, and its real disk, too.
pub fn going_back_gives_nothing_to_machines_from_elsewhere() {
    let gift = Gift::new("snapshot", "");
    let program = env::current_exe().unwrap();
    let library = gift.folder.library().knowing(Some(gift.known.clone()));
    let state = gift.entry.folder.join("run/state");
    library
        .add_disk(&gift.entry, Disk::Growing, 1 << 20)
        .unwrap();
    suspend(&gift.entry, &["disk", "dvd"]);
    library.take_snapshot(&gift.entry, "Theirs").unwrap();
    // Whoever forgets to say whose the machines are gets a no.
    let careless = Library::open_existing(library.folder()).unwrap();
    let refused = careless.go_back(&gift.entry, "Theirs", &program);
    assert_refused(refused, "which machines are the person's");
    let go_back = || {
        fs::remove_file(&state).unwrap();
        match library.go_back(&gift.entry, "Theirs", &program).unwrap() {
            WentBack::Done { only_disks, .. } => only_disks,
            other => panic!("{other:?}"),
        }
    };
    let problem = go_back();
    assert!(!gift.entry.folder.join("log.txt").exists());
    let problem = problem.unwrap();
    assert!(problem.contains("comes from elsewhere"), "{problem}");
    assert!(problem.contains("disc.iso"), "{problem}");
    assert!(!state.exists());

    // The snapshot still has it after a yes. The stand-in cannot use it, but gets the disc.
    gift.accept();
    fs::write(&state, "").unwrap();
    go_back();
    assert!(log_of(&gift.entry).contains("--dvd"));
}

/// What the person puts into the drive is theirs, but nothing else is.
pub fn own_discs_stay_in_machines_from_elsewhere() {
    let gift = Gift::new("own-disc", "changes discs");
    let disc = gift.folder.0.join("own.iso");
    fs::write(&disc, "disc").unwrap();
    let disc = disc.to_str().unwrap().to_string();
    let mut running = gift.start().unwrap();
    running.change_disc(Some(disc.clone())).unwrap();
    running.power_off().unwrap();
    drop(running);
    let entry = gift.library.with_id(&gift.entry.id).unwrap();
    let wants = gift.known.wants_of(&gift.library, &entry);
    assert!(
        wants.contains(&Want::Internet) && wants.len() == 3,
        "{wants:?}"
    );

    let mut running = gift.start().unwrap();
    let log = log_of(&gift.entry);
    assert!(log.contains("own.iso") && !log.contains("--share"), "{log}");
    running.power_off().unwrap();
    drop(running);

    let id = &gift.entry.id;
    assert_eq!(gift.known.accept_without(&gift.library, id), Ok(true));
    assert_eq!(gift.settings().dvd, Some(disc));
}

/// Viewers come to a machine of the person, and not to one from elsewhere.
pub fn viewers_wait_for_an_answer() {
    let gift = Gift::new("viewers-wait", "");
    let port = {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.local_addr().unwrap().port()
    };
    let viewers = vblub_manager::ViewerSettings {
        is_on: true,
        port,
        ..gift.library.viewers(&gift.entry).unwrap()
    };
    gift.library.set_viewers(&gift.entry, &viewers).unwrap();
    let id = gift.entry.id.clone();
    let folder = gift.folder.0.join("library");
    let run = |is_theirs: bool| {
        let (sender, news) = mpsc::channel();
        let tell = move |_: &str, one| _ = sender.send(one);
        let program = env::current_exe().unwrap();
        let host = Host::start(program, Some(gift.file.clone()), false, tell);
        host.start_machine(folder.clone(), id.clone(), Default::default());
        while !matches!(
            news.recv_timeout(PATIENCE).unwrap(),
            HostNews::Report(Report::State(MachineState::Running))
        ) {}
        let connects = || std::net::TcpStream::connect(("127.0.0.1", port)).is_ok();
        if is_theirs {
            wait_until(connects);
        } else {
            // Longer than the time between two looks
            thread::sleep(Duration::from_millis(1500));
            assert!(!connects());
        }
        host.ask(&id, WorkerCommand::PowerOff).unwrap().unwrap();
        host.end();
    };
    run(false);
    gift.accept();
    run(true);
}
