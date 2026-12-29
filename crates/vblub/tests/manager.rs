//! Runs a machine of the manager with the real program.

#[cfg(target_os = "linux")]
#[path = "manager/held.rs"]
mod held;
mod programs;
#[cfg(unix)]
#[path = "manager/usb.rs"]
mod usb;

use programs::compile_busy;
use std::{
    fs::{self, File},
    io::{Cursor, Read, Write},
    path::{Path, PathBuf},
    process,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};
use vblub_control::{Event, picture::SharedPicture};
use vblub_disk::{Access, Qcow2};
use vblub_machine::{Drive, Machine, Port};
use vblub_manager::{
    Automatic, Command, Condition, Controller, Disk, Entry, Input, Library, MacAddress, Network,
    Often, OwnAddresses, Priority, Processor, Quality, Report, Running, Settings, Sound, System,
    WentBack, Worker,
};
use vblub_net::Isolated;

const PATIENCE: Duration = Duration::from_secs(120);
const DISK_BYTES: usize = 1 << 20;

struct Folder(PathBuf);

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

/// The program with the kind of time that makes every run the same. The manager
/// has no setting for that, so a script adds it.
#[cfg(unix)]
fn repeatable_vblub(folder: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = folder.join("vblub");
    let vblub = env!("CARGO_BIN_EXE_vblub");
    let script = format!("#!/bin/sh\nexec '{vblub}' --time steps \"$@\"\n");
    fs::write(&path, script).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    path
}

#[cfg(not(unix))]
fn repeatable_vblub(_: &Path) -> PathBuf {
    env!("CARGO_BIN_EXE_vblub").into()
}

fn read_output(running: &mut Running, output: &mut String) {
    for event in running.events().unwrap() {
        match event {
            Event::Serial { text, .. } => *output += &text,
            // Going back can take longer than a second.
            Event::Ready { .. }
            | Event::PictureSize { .. }
            | Event::UnknownHardware { .. }
            | Event::StoodStill { .. } => {}
            event => panic!("{event:?}"),
        }
    }
}

/// Lets the guest write some lines about its drives.
fn run(running: &mut Running, output: &mut String) {
    let start = Instant::now();
    let lines = output.lines().count();
    while output.lines().count() < lines + 5 {
        assert!(start.elapsed() < PATIENCE, "the guest does nothing");
        thread::sleep(Duration::from_millis(5));
        read_output(running, output);
    }
}

/// The contents of a disk that no machine uses at the moment
fn read_disk(entry: &Entry) -> Vec<u8> {
    let image = File::open(entry.folder.join("disk.qcow2")).unwrap();
    let image = Qcow2::open(image, Access::Read).unwrap();
    let mut image = image.without_base().unwrap();
    assert!(image.check().unwrap().is_sound());
    let mut contents = Vec::new();
    image.read_to_end(&mut contents).unwrap();
    contents
}

/// What a saved machine writes when it goes on in this process
fn continue_alone(
    saved: &[u8],
    firmware: &[u8],
    [disk, disc]: [Vec<u8>; 2],
    seconds: u32,
    length: usize,
) -> String {
    let start = 12 + u32::from_le_bytes(saved[8..12].try_into().unwrap()) as usize;
    let machine = Machine::new(1 << 20, firmware).unwrap();
    let disk = Drive::HardDisk(Box::new(Cursor::new(disk)));
    let disc = Drive::Disc(Box::new(Cursor::new(disc)));
    machine.board.connect(0, 0, disk).unwrap();
    machine.board.connect(1, 0, disc).unwrap();
    machine.board.connect_network(Box::new(Isolated::new()));
    let mut machine = machine.restore(&mut &saved[start..]).unwrap();
    machine.board.advance_clock(seconds);
    let mut output = String::new();
    while output.len() < length {
        machine.run(100_000, |_, _| {}).unwrap();
        let bytes = machine.board.take_serial_output(Port::A);
        output += std::str::from_utf8(&bytes).unwrap();
    }
    output.truncate(length);
    output
}

fn text(path: &Path) -> String {
    path.to_str().unwrap().into()
}

fn settings(firmware: &Path, disc: &Path) -> Settings {
    Settings {
        name: "Busy".into(),
        system: System::Other,
        locked: false,
        template: false,
        discards_changes: false,
        firmware: text(firmware),
        memory: 1,
        disk: Disk::Growing,
        second_disk: Disk::None,
        real_disk: None,
        network: Network::Isolated,
        quality: Quality::Full,
        addresses: None,
        reach: vec![],
        forwards: vec![],
        open_to: None,
        shared_folder: None,
        shared_network: None,
        mac_address: MacAddress::random(),
        sound: Sound::None,
        controller: Controller::None,
        usb_ports: false,
        priority: Priority::Normal,
        processor: Processor::default(),
        dvd: Some(text(disc)),
        boot_arguments: None,
        gpu_rom: None,
        group: None,
    }
}

/// A machine that runs gets snapshots, and goes back to them again and again.
#[test]
fn machine_of_the_manager_goes_back() {
    let name = format!("snapshots-{}", process::id());
    let folder = Folder(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name));
    _ = fs::remove_dir_all(&folder.0);
    fs::create_dir(&folder.0).unwrap();
    let [firmware, disc] = ["elf", "disc"].map(|name| folder.0.join(name));
    let program = compile_busy();
    fs::write(&firmware, program.elf()).unwrap();
    let disc_contents: Vec<u8> = (0..204_800).map(|at| (at / 512 * 7) as u8).collect();
    fs::write(&disc, &disc_contents).unwrap();
    let library = Library::open(&folder.0.join("library")).unwrap();
    let library = library.knowing(None);
    let vblub = repeatable_vblub(&folder.0);
    let entry = library
        .create(&settings(&firmware, &disc), DISK_BYTES as u64)
        .unwrap();

    let (sender, reports) = mpsc::channel();
    let report = move |report| _ = sender.send(report);
    let claim = library.claim(&entry).unwrap();
    let worker = Worker::start(claim, vblub.clone(), None, false, report);
    let run_on = || {
        let mut lines = 0;
        while lines < 5 {
            match reports.recv_timeout(PATIENCE).unwrap() {
                Report::Event(Event::Serial { text, .. }) => lines += text.lines().count(),
                Report::Problem(problem) => panic!("{problem}"),
                Report::Ended(end) => panic!("{end:?}"),
                _ => {}
            }
        }
    };
    for name in ["One", "Two", "Three"] {
        run_on();
        worker.send(Command::Snapshot(name.into()));
        while !matches!(reports.recv_timeout(PATIENCE).unwrap(), Report::Started(_)) {}
    }
    run_on();
    worker.send(Command::PowerOff);
    while !matches!(reports.recv_timeout(PATIENCE).unwrap(), Report::Ended(None)) {}

    let went_back = |name: &str| {
        let went = library.go_back(&entry, name, &vblub).unwrap();
        let WentBack::Done { only_disks, .. } = went else {
            panic!("{went:?}");
        };
        only_disks
    };
    let continues = || {
        let claim = library.claim(&entry).unwrap();
        let mut running = Running::start(claim, &vblub, None).unwrap();
        run(&mut running, &mut String::new());
        running.power_off().unwrap();
    };
    // Each deletion merges layers that others need.
    for deleted in [None, Some("Two"), Some("One")] {
        if let Some(name) = deleted {
            library.delete_snapshot(&entry, name).unwrap();
        }
        for snapshot in library.snapshots(&entry).unwrap() {
            if ["One", "Two", "Three"].contains(&&*snapshot.name) {
                assert_eq!(went_back(&snapshot.name), None, "without {deleted:?}");
                assert_eq!(library.condition(&entry), Ok(Condition::Saved));
                continues();
            }
        }
    }

    // Not while the machine is saved, because that would change its disks.
    assert_eq!(went_back("Three"), None);
    assert!(library.delete_snapshot(&entry, "Three").is_err());
    continues();

    // Automatic ones go while the machine is saved, and their layers merge.
    let automatic = Automatic {
        often: Often::Start,
        kept: 1,
    };
    library.set_automatic(&entry, Some(automatic)).unwrap();
    for _ in 0..3 {
        let (sender, reports) = mpsc::channel();
        let report = move |report| _ = sender.send(report);
        let claim = library.claim(&entry).unwrap();
        let worker = Worker::start(claim, vblub.clone(), None, false, report);
        let mut lines = 0;
        while lines < 5 {
            match reports.recv_timeout(PATIENCE).unwrap() {
                Report::Event(Event::Serial { text, .. }) => lines += text.lines().count(),
                Report::Problem(problem) => panic!("{problem}"),
                Report::Ended(end) => panic!("{end:?}"),
                _ => {}
            }
        }
        worker.send(Command::Save);
        while !matches!(reports.recv_timeout(PATIENCE).unwrap(), Report::Ended(None)) {}
    }
    library.set_automatic(&entry, None).unwrap();
    let snapshots = library.snapshots(&entry).unwrap();
    let known: Vec<_> = snapshots.iter().map(|one| &*one.name).collect();
    assert_eq!(known, ["Three", "Automatic 3"]);
    continues();
    for name in ["Three", "Automatic 3"] {
        assert_eq!(went_back(name), None);
        continues();
    }

    // Without the disc of that time, it could not go on there.
    fs::rename(&disc, folder.0.join("away")).unwrap();
    let problem = went_back("Three").unwrap();
    assert!(problem.contains("disc"), "{problem}");
    assert_eq!(library.condition(&entry), Ok(Condition::Off));
    fs::rename(folder.0.join("away"), &disc).unwrap();
    assert_eq!(went_back("Three"), None);
    continues();
}

/// Earlier versions wrote "tiger" or "leopard" for Mac OS X. The file stays as it is.
#[test]
fn a_machine_that_an_earlier_version_saved_continues() {
    let name = format!("earlier-{}", process::id());
    let folder = Folder(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name));
    _ = fs::remove_dir_all(&folder.0);
    fs::create_dir(&folder.0).unwrap();
    let [firmware, disc] = ["elf", "disc"].map(|name| folder.0.join(name));
    fs::write(&firmware, compile_busy().elf()).unwrap();
    fs::write(&disc, vec![0; 204_800]).unwrap();
    let settings = Settings {
        system: System::MacOsX,
        ..settings(&firmware, &disc)
    };
    let library = Library::open(&folder.0.join("library")).unwrap();
    let vblub = repeatable_vblub(&folder.0);
    let entry = library.create(&settings, DISK_BYTES as u64).unwrap();
    let path = entry.folder.join("machine.json");
    let new = fs::read_to_string(&path).unwrap();
    assert!(new.contains("\"mac-os-x\"") && new.contains("\"version\": 21,"));
    let old = new.replace("mac-os-x", "tiger").replace(": 21,", ": 19,");
    fs::write(&path, &old).unwrap();
    for _ in 0..2 {
        let entry = library.find("Busy").unwrap();
        let claim = library.claim(&entry).unwrap();
        let mut running = Running::start(claim, &vblub, None).unwrap();
        run(&mut running, &mut String::new());
        running.save().unwrap();
        drop(running);
        assert_eq!(library.condition(&entry), Ok(Condition::Saved));
        assert_eq!(fs::read_to_string(&path).unwrap(), old);
    }
}

/// The guest reads and writes a growing disk, and must not notice that it
/// changes from one process to another.
#[test]
fn machine_of_the_manager_continues() {
    let name = format!("real-{}", process::id());
    let folder = Folder(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name));
    _ = fs::remove_dir_all(&folder.0);
    fs::create_dir(&folder.0).unwrap();
    let [firmware, disc] = ["elf", "disc"].map(|name| folder.0.join(name));
    let program = compile_busy();
    fs::write(&firmware, program.elf()).unwrap();
    let disc_contents: Vec<u8> = (0..204_800).map(|at| (at / 512 * 7) as u8).collect();
    fs::write(&disc, &disc_contents).unwrap();
    let settings = settings(&firmware, &disc);
    let library = Library::open(&folder.0.join("library")).unwrap();
    let vblub = repeatable_vblub(&folder.0);
    let start = |library: &Library, entry: &Entry| {
        Running::start(library.claim(entry).unwrap(), &vblub, None).unwrap()
    };
    let entry = library.create(&settings, DISK_BYTES as u64).unwrap();
    // The guest only changes what is there.
    let old: Vec<u8> = (0..DISK_BYTES)
        .map(|at| (at ^ (at / 512 * 7)) as u8)
        .collect();
    let mut options = File::options();
    let image = options
        .read(true)
        .write(true)
        .open(entry.folder.join("disk.qcow2"));
    let image = Qcow2::open(image.unwrap(), Access::Write).unwrap();
    let mut image = image.without_base().unwrap();
    image.write_all(&old).unwrap();
    image.flush().unwrap();
    drop(image);

    let mut running = start(&library, &entry);
    run(&mut running, &mut String::new());
    running.save().unwrap();
    drop(running);
    for _ in 0..2 {
        assert_eq!(library.condition(&entry), Ok(Condition::Saved));
        let saved = fs::read(entry.folder.join("run/state")).unwrap();
        let disk = read_disk(&entry);
        let mut running = start(&library, &entry);
        let mut output = String::new();
        run(&mut running, &mut output);
        running.save().unwrap();
        read_output(&mut running, &mut output);
        // The same without the manager, on an ordinary disk. The clock went on
        // in between, for as long as this computer took.
        let is_same = !cfg!(unix)
            || (0..=PATIENCE.as_secs() as u32).any(|seconds| {
                let drives = [disk.clone(), disc_contents.clone()];
                output == continue_alone(&saved, program.elf(), drives, seconds, output.len())
            });
        assert!(is_same, "{output}");
    }

    // A manager that is killed closes the connection in the same way.
    let mut running = start(&library, &entry);
    run(&mut running, &mut String::new());
    drop(running);
    let gone = Instant::now();
    while library.condition(&entry) != Ok(Condition::Saved) {
        assert!(gone.elapsed() < PATIENCE, "the machine did not save itself");
        thread::sleep(Duration::from_millis(10));
    }
    let mut running = start(&library, &entry);
    let mut screen = running.share_picture().unwrap();
    let mut picture = SharedPicture::default();
    // This guest never switches it on.
    assert!(screen.read(&mut picture) && picture.width == 0);
    drop(screen);
    running.reset().unwrap();
    running.send_input(Input::ReleaseKeys).unwrap();
    run(&mut running, &mut String::new());
    let disc_of = |entry: &Entry| {
        let entry = library.find(&entry.id).unwrap();
        entry.settings.unwrap().dvd
    };
    let other = text(&folder.0.join("other"));
    fs::write(&other, &disc_contents).unwrap();
    for disc in [Some(other), None] {
        running.change_disc(disc.clone()).unwrap();
        assert_eq!(disc_of(&entry), disc);
    }
    assert!(running.change_disc(Some(text(&folder.0))).is_err());
    assert_eq!(disc_of(&entry), None);
    running.power_off().unwrap();
    assert!(!entry.folder.join("run/screen").exists());
    drop(running);

    let contents = read_disk(&entry);
    assert!(contents != old && contents.len() == old.len());
    assert!(fs::read(folder.0.join("disc")).unwrap() == disc_contents);
}

/// A place for folders to share. A copy of this repository can be in a hidden folder,
/// and Windows has its temporary files among those of programs: neither can be shared.
fn place_to_share() -> PathBuf {
    if cfg!(windows) {
        env!("CARGO_TARGET_TMPDIR").into()
    } else {
        std::env::temp_dir()
    }
}

/// `vblub` takes everything that the manager can say about a network.
#[test]
fn machine_has_its_network() {
    let name = format!("networks-{}", process::id());
    let folder = Folder(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name));
    _ = fs::remove_dir_all(&folder.0);
    fs::create_dir(&folder.0).unwrap();
    let [firmware, disc] = ["elf", "disc"].map(|name| folder.0.join(name));
    fs::write(&firmware, compile_busy().elf()).unwrap();
    fs::write(&disc, vec![0; 204_800]).unwrap();
    let library = Library::open(&folder.0.join("library")).unwrap();
    let own = OwnAddresses {
        machine: [192, 168, 50, 20].into(),
        router: Some([192, 168, 50, 254].into()),
        name_servers: vec![[192, 168, 50, 7].into(), [192, 168, 50, 8].into()],
    };
    for quality in Quality::ALL {
        for network in [Network::Isolated, Network::Host] {
            let reach = match network {
                // Nothing connects to them.
                Network::Host => vec!["8000".parse().unwrap(), "80:8080".parse().unwrap()],
                _ => vec![],
            };
            let settings = Settings {
                name: format!("{} {}", network.name(), quality.name()),
                network,
                quality,
                addresses: Some(own.clone()),
                reach,
                ..settings(&firmware, &disc)
            };
            let entry = library.create(&settings, DISK_BYTES as u64).unwrap();
            let vblub = Path::new(env!("CARGO_BIN_EXE_vblub"));
            let start = || Running::start(library.claim(&entry).unwrap(), vblub, None).unwrap();
            let mut running = start();
            run(&mut running, &mut String::new());
            running.power_off().unwrap();
        }
    }
}

/// `vblub` takes what the manager says about a shared folder. A saved machine goes
/// on, also if the folder is gone.
#[test]
fn machine_shares_a_folder() {
    let name = format!("shares-{}", process::id());
    let folder = Folder(Path::new(env!("CARGO_TARGET_TMPDIR")).join(name));
    _ = fs::remove_dir_all(&folder.0);
    fs::create_dir(&folder.0).unwrap();
    let [firmware, disc] = ["elf", "disc"].map(|name| folder.0.join(name));
    let shared = Folder(place_to_share().join(format!("vblub-shares-{}", process::id())));
    fs::write(&firmware, compile_busy().elf()).unwrap();
    fs::write(&disc, vec![0; 204_800]).unwrap();
    fs::create_dir(&shared.0).unwrap();
    let settings = Settings {
        shared_folder: Some(text(&shared.0)),
        ..settings(&firmware, &disc)
    };
    let library = Library::open(&folder.0.join("library")).unwrap();
    let entry = library.create(&settings, DISK_BYTES as u64).unwrap();
    let vblub = Path::new(env!("CARGO_BIN_EXE_vblub"));
    let start = || Running::start(library.claim(&entry).unwrap(), vblub, None).unwrap();
    // It would say if it could not share the folder, and this would fail.
    for _ in 0..2 {
        let mut running = start();
        run(&mut running, &mut String::new());
        running.save().unwrap();
    }
    fs::remove_dir(&shared.0).unwrap();
    let mut running = start();
    let events = running.events().unwrap();
    let is_problem = |event: &Event| matches!(event, Event::Error { message } if message.contains("cannot be shared"));
    assert!(events.iter().any(is_problem), "{events:?}");
    run(&mut running, &mut String::new());
    running.power_off().unwrap();
}
