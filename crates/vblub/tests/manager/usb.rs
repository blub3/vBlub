//! USB devices that go to a machine and come back. They are made up, and so is what
//! the system does with them. Everything between that and the guest is real.

use super::*;
use std::{
    net::Shutdown,
    os::{fd::OwnedFd, unix::net::UnixStream},
    sync::{Arc, Mutex, mpsc::Receiver},
};
use vblub_control::usb::Speed;
use vblub_manager::{
    Cancel, HeldUsb, RefusedUsbDevice, TakenUsb, Times, UsbComputer, UsbDevice, UsbDevices,
    UsbFailure, UsbState,
};

const LOCATION: u32 = 0x1410_0000;

#[derive(Clone, Copy, Default, PartialEq)]
enum Password {
    #[default]
    Right,
    Wrong,
    /// Somebody closes the window.
    Declined,
    /// Nobody types anything.
    Never,
}

#[derive(Default)]
struct State {
    devices: Vec<UsbDevice>,
    refused: Vec<RefusedUsbDevice>,
    /// A program uses the disk at this place.
    busy: Option<String>,
    /// This place is there again as soon as it was ejected.
    comes_again: bool,
    /// The device has no medium any more as soon as nobody uses its last place.
    ejects_itself: bool,
    password: Password,
    does_not_mount: bool,
    /// The end of each way that the device is at
    ways: Vec<(u64, UnixStream)>,
    /// What was asked for
    log: Vec<String>,
    next: u64,
}

#[derive(Clone, Default)]
struct Fake(Arc<Mutex<State>>);

impl std::fmt::Debug for Fake {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Fake")
    }
}

impl Fake {
    fn change<T>(&self, change: impl FnOnce(&mut State) -> T) -> T {
        change(&mut self.0.lock().unwrap())
    }

    fn plug_in(&self, name: &str, mounted: &[&str]) -> u64 {
        self.change(|state| {
            state.next += 1;
            state.devices.push(UsbDevice {
                plugged_in: state.next,
                name: name.into(),
                vendor: 0x1209,
                product: name.len() as u16,
                serial: None,
                location: LOCATION,
                socket: None,
                mounted: mounted.iter().map(|&place| place.into()).collect(),
                keeps_files: !mounted.is_empty(),
                is_empty: false,
                proof: None,
                machine: None,
            });
            state.next
        })
    }

    /// Somebody ejects it, for example in the file manager or in the machine. It has no
    /// medium until it is plugged in again.
    fn lose_medium(&self, number: u64) {
        self.change(|state| {
            let mut devices = state.devices.iter_mut();
            let device = devices.find(|device| device.plugged_in == number).unwrap();
            device.mounted.clear();
            device.is_empty = true;
        });
    }

    /// Somebody pulls it out of this computer.
    fn pull_out(&self, number: u64) {
        self.change(|state| {
            state.devices.retain(|device| device.plugged_in != number);
            for (_, way) in state.ways.extract_if(.., |(given, _)| *given == number) {
                way.shutdown(Shutdown::Both).unwrap();
            }
        });
    }

    fn log(&self) -> Vec<String> {
        self.change(|state| std::mem::take(&mut state.log))
    }
}

impl UsbComputer for Fake {
    fn check(&self) -> Result<(), String> {
        Ok(())
    }

    fn list(&self, _: &Library) -> Result<UsbDevices, String> {
        let both = |state: &mut State| (state.devices.clone(), state.refused.clone());
        let (offered, refused) = self.change(both);
        Ok(UsbDevices { offered, refused })
    }

    fn eject(&self, place: &str) -> Result<(), String> {
        self.change(|state| {
            state.log.push(format!("eject {place}"));
            if state.busy.as_deref() == Some(place) {
                return Err("a program uses it".into());
            }
            if !state.comes_again {
                for device in &mut state.devices {
                    device.mounted.retain(|other| other != place);
                    device.is_empty |= state.ejects_itself && device.mounted.is_empty();
                }
            }
            Ok(())
        })
    }

    fn mount_again(&self, device: &UsbDevice) -> Result<(), String> {
        self.change(|state| {
            state.log.push(format!("mount {}", device.name));
            if state.does_not_mount {
                return Err("it is damaged".into());
            }
            let mut devices = state.devices.iter_mut();
            let here = devices.find(|one| one.plugged_in == device.plugged_in);
            let here = here.ok_or("it is gone")?;
            if !here.is_empty {
                here.mounted = device.mounted.clone();
            }
            Ok(())
        })
    }

    fn take(
        &self,
        device: &UsbDevice,
        machine: &str,
        cancel: &Cancel,
    ) -> Result<TakenUsb, UsbFailure> {
        let password = self.change(|state| {
            state
                .log
                .push(format!("take {} for {machine}", device.name));
            state.password
        });
        let failure = |why: &str| {
            Err(UsbFailure {
                why: why.into(),
                is_here: true,
                is_declined: password == Password::Declined,
            })
        };
        match password {
            Password::Right => {}
            Password::Wrong => return failure("the password was wrong"),
            Password::Declined => return failure("the window for the password was closed"),
            Password::Never => {
                while !cancel.is_cancelled() {
                    thread::sleep(Duration::from_millis(1));
                }
                return failure("the window was closed");
            }
        }
        let (here, there) = UnixStream::pair().unwrap();
        self.change(|state| state.ways.push((device.plugged_in, here)));
        Ok(TakenUsb {
            way: File::from(OwnedFd::from(there)),
            speed: Speed::Full,
            held: Box::new(Held(self.clone(), device.plugged_in)),
        })
    }
}

#[derive(Debug)]
struct Held(Fake, u64);

impl HeldUsb for Held {
    fn give_back(self: Box<Self>) -> Result<Option<UsbDevice>, String> {
        Ok(self.0.change(|state| {
            state.ways.retain(|(number, _)| *number != self.1);
            state.next += 1;
            let next = state.next;
            let mut devices = state.devices.iter_mut();
            let device = devices.find(|device| device.plugged_in == self.1)?;
            device.plugged_in = next;
            Some(device.clone())
        }))
    }
}

struct Try {
    /// None once somebody has closed it
    worker: Option<Worker>,
    reports: Receiver<Report>,
    computer: Fake,
    library: Library,
    entry: Entry,
    folder: Folder,
}

fn start(library: &Library, entry: &Entry, computer: &Fake) -> (Worker, Receiver<Report>) {
    let (sender, reports) = mpsc::channel();
    let claim = library.claim(entry).unwrap();
    let claim = claim.with_usb_computer(Arc::new(computer.clone()));
    let times = Times {
        look: Duration::from_millis(5),
        first: Duration::ZERO,
        ..Times::default()
    };
    let report = move |report| _ = sender.send(report);
    let program = env!("CARGO_BIN_EXE_vblub").into();
    let worker = Worker::start_with_times(claim, program, None, false, times, report);
    (worker, reports)
}

fn device_news(report: &Report) -> Option<(u64, UsbState)> {
    match report {
        Report::Usb(news) => {
            assert_eq!(news.device.machine.is_some(), news.state.is_given());
            Some((news.device.plugged_in, news.state.clone()))
        }
        _ => None,
    }
}

impl Try {
    fn new(name: &str, usb_ports: bool) -> Self {
        let folder = Folder(
            Path::new(env!("CARGO_TARGET_TMPDIR")).join(format!("usb-{name}-{}", process::id())),
        );
        _ = fs::remove_dir_all(&folder.0);
        fs::create_dir(&folder.0).unwrap();
        let [firmware, disc] = ["elf", "disc"].map(|name| folder.0.join(name));
        fs::write(&firmware, compile_busy().elf()).unwrap();
        fs::write(&disc, vec![7; 204_800]).unwrap();
        let library = Library::open(&folder.0.join("library")).unwrap();
        let settings = Settings {
            usb_ports,
            ..settings(&firmware, &disc)
        };
        let entry = library.create(&settings, DISK_BYTES as u64).unwrap();
        let computer = Fake::default();
        let (worker, reports) = start(&library, &entry, &computer);
        Self {
            worker: Some(worker),
            reports,
            computer,
            library,
            entry,
            folder,
        }
    }

    fn send(&self, command: Command) {
        self.worker.as_ref().unwrap().send(command);
    }

    #[track_caller]
    fn wait<T>(&self, choose: impl Fn(&Report) -> Option<T>) -> T {
        loop {
            let report = self.reports.recv_timeout(PATIENCE).unwrap();
            if let Some(found) = choose(&report) {
                return found;
            }
            match report {
                Report::Problem(problem) | Report::UsbRefused(problem) => panic!("{problem}"),
                Report::Ended(end) => panic!("it ended: {end:?}"),
                _ => {}
            }
        }
    }

    #[track_caller]
    fn expect(&self, number: u64, states: &[UsbState]) {
        for state in states {
            assert_eq!(self.wait(device_news), (number, state.clone()));
        }
    }

    #[track_caller]
    fn expect_refusal(&self, text: &str) {
        let problem = self.wait(|report| match report {
            Report::UsbRefused(problem) => Some(problem.clone()),
            _ => None,
        });
        assert!(problem.contains(text), "{problem}");
    }

    #[track_caller]
    fn expect_problem(&self, text: &str) {
        let problem = self.wait(|report| match report {
            Report::Problem(problem) => Some(problem.clone()),
            _ => None,
        });
        assert!(problem.contains(text), "{problem}");
    }

    /// The device has another number then.
    #[track_caller]
    fn expect_back(&self) -> u64 {
        let (number, state) = self.wait(device_news);
        assert_eq!(state, UsbState::GivenBack);
        number
    }

    #[track_caller]
    fn expect_failure(&self, text: &str) {
        match self.wait(device_news).1 {
            UsbState::Failed { why, is_here } => assert!(is_here && why.contains(text), "{why}"),
            state => panic!("{state:?}"),
        }
    }

    fn give(&self, plugged_in: u64, ejects: &[&str]) {
        self.give_as(plugged_in, ejects, false);
    }

    /// The question said that it is empty, or that it is not.
    fn give_as(&self, plugged_in: u64, ejects: &[&str], is_empty: bool) {
        let ejects = ejects.iter().map(|&place| place.into()).collect();
        self.send(Command::GiveUsb {
            plugged_in,
            ejects,
            is_empty,
        });
    }

    fn take_back(&self, plugged_in: u64) {
        self.send(Command::TakeUsbBack { plugged_in });
    }

    /// Which machine has which device, as any vBlub sees it
    fn machines(&self) -> Vec<(String, Option<String>)> {
        let library = Library::open(&self.folder.0.join("library")).unwrap();
        let devices = library.usb_devices_with(&self.computer).unwrap();
        let devices = devices.offered.into_iter();
        devices.map(|one| (one.name, one.machine)).collect()
    }
}

impl Drop for Try {
    /// Nobody may use the folder any more when it goes.
    fn drop(&mut self) {
        self.send(Command::PowerOff);
        while self
            .reports
            .recv_timeout(PATIENCE)
            .is_ok_and(|report| !matches!(report, Report::Ended(_)))
        {}
    }
}

const GIVEN: [UsbState; 3] = [
    UsbState::Ejecting,
    UsbState::AsksPassword,
    UsbState::InMachine,
];

#[test]
fn devices_go_to_one_machine_and_come_back() {
    let one = Try::new("back", true);
    let stick = one.computer.plug_in("Stick", &["/Volumes/Stick"]);
    // Nobody has agreed to that.
    one.give(stick, &["/Volumes/Other"]);
    one.expect_refusal("Press the switch again");
    assert_eq!(one.computer.log(), [""; 0]);
    one.give(stick + 10, &[]);
    one.expect_refusal("not there any more");

    let places = ["/Volumes/Stick", "/Volumes/Gone"];
    one.give(stick, &places);
    one.expect(stick, &GIVEN);
    assert_eq!(
        one.computer.log(),
        ["eject /Volumes/Stick", "take Stick for Busy"]
    );
    let has = |machine: Option<&String>| [("Stick".to_string(), machine.cloned())];
    assert_eq!(one.machines(), has(Some(&one.entry.id)));
    // The system may call it strange now. Another one with its name stays.
    let refused = |location| RefusedUsbDevice {
        name: "Stick".into(),
        location,
        why: "it is strange".into(),
    };
    let others = [refused(Some(1)), refused(None)];
    let devices = one.computer.change(|state| {
        state.refused = [&others[..], &[refused(Some(LOCATION))]].concat();
        std::mem::take(&mut state.devices)
    });
    let list = one.library.usb_devices_with(&one.computer).unwrap();
    assert_eq!(list.refused, others);
    assert_eq!(one.machines(), has(Some(&one.entry.id)));
    one.computer.change(|state| {
        state.devices = devices;
        state.refused.clear();
    });
    one.give(stick, &places);
    one.expect_problem("already");

    // Nobody else gets it.
    let other = one.library.create(
        &Settings {
            name: "Other".into(),
            ..one.entry.settings.clone().unwrap()
        },
        DISK_BYTES as u64,
    );
    let (worker, reports) = start(&one.library, &other.unwrap(), &one.computer);
    let ejects = vec![];
    let plugged_in = stick;
    worker.send(Command::GiveUsb {
        plugged_in,
        ejects,
        is_empty: false,
    });
    let problem = loop {
        match reports.recv_timeout(PATIENCE).unwrap() {
            Report::UsbRefused(problem) => break problem,
            Report::Usb(news) => panic!("{news:?}"),
            _ => {}
        }
    };
    assert!(
        problem.contains("a machine has “Stick” already"),
        "{problem}"
    );
    worker.send(Command::PowerOff);
    while !matches!(reports.recv_timeout(PATIENCE).unwrap(), Report::Ended(None)) {}

    // The end of the process would pull it out.
    one.send(Command::Snapshot("One".into()));
    one.expect_problem("take it back first");
    one.take_back(stick);
    one.expect(stick, &[UsbState::GivingBack]);
    let again = one.expect_back();
    assert_ne!(again, stick);
    assert_eq!(one.machines(), has(None));
    one.take_back(stick);
    one.expect_problem("does not have");
    one.send(Command::Snapshot("One".into()));
    one.wait(|report| matches!(report, Report::Started(_)).then_some(()));
    // Also after that
    one.give(again, &[]);
    one.expect(again, &GIVEN);
}

/// The desktop opens a stick some seconds after it is there.
#[test]
fn a_stick_can_be_given_a_second_time() {
    let one = Try::new("second", true);
    let stick = one.computer.plug_in("Stick", &["/A"]);
    one.give(stick, &["/A"]);
    one.expect(stick, &GIVEN);
    one.take_back(stick);
    one.expect(stick, &[UsbState::GivingBack]);
    let stick = one.expect_back();
    let places = || {
        let list = one.library.usb_devices_with(&one.computer).unwrap();
        list.offered[0].mounted.clone()
    };
    let seen = places();
    assert_eq!(seen, [""; 0]);
    one.computer
        .change(|state| state.devices[0].mounted = vec!["/A".into()]);
    one.computer.log();
    // Somebody answers a question that was asked before that.
    one.give(stick, &[]);
    one.expect_refusal("has opened “Stick” only now, at “/A”");
    assert_eq!(one.computer.log(), [""; 0]);
    assert_eq!(one.machines(), [("Stick".to_string(), None)]);
    // And then one that is up to date
    let seen = places();
    one.give(
        stick,
        &seen.iter().map(|place| &**place).collect::<Vec<_>>(),
    );
    one.expect(stick, &GIVEN);
}

/// The machine would get a stick without anything on it, and nobody would know why.
#[test]
fn an_ejected_stick_is_noticed() {
    let one = Try::new("ejected", true);
    let stick = one.computer.plug_in("Stick", &["/A"]);
    // The question showed its files, and somebody ejected them before the answer.
    one.computer.lose_medium(stick);
    one.give(stick, &["/A"]);
    one.expect_refusal("it is empty now");
    // The same if the desktop had not opened it
    one.give(stick, &[]);
    one.expect_refusal("it is empty now");
    // Nobody was asked for a password.
    assert_eq!(one.computer.log(), [""; 0]);
    assert_eq!(one.machines(), [("Stick".to_string(), None)]);
    // It loses its medium only because vBlub unmounts it.
    let other = one.computer.plug_in("Other", &["/A", "/B"]);
    one.computer.change(|state| state.ejects_itself = true);
    one.give(other, &["/A", "/B"]);
    one.expect(other, &GIVEN[..1]);
    one.expect_failure("it is empty now");
    // Nobody was asked for a password this time either.
    assert_eq!(one.computer.log(), ["eject /A", "eject /B", "mount Other"]);
    one.computer.change(|state| state.ejects_itself = false);
    one.computer.pull_out(other);
    // The question said that it is empty, as a reader for cards can be. Meanwhile, somebody
    // puts a card into it, which the desktop does not open.
    let set_empty = |is_empty| {
        one.computer
            .change(|state| state.devices[0].is_empty = is_empty);
    };
    set_empty(false);
    one.give_as(stick, &[], true);
    one.expect_refusal("it is not empty any more");
    assert_eq!(one.computer.log(), [""; 0]);
    set_empty(true);
    one.give_as(stick, &[], true);
    one.expect(stick, &GIVEN);
    one.take_back(stick);
    one.expect(stick, &[UsbState::GivingBack]);
    one.expect_back();

    // The machine ejects it.
    let stick = one.computer.plug_in("Third", &["/B"]);
    one.give(stick, &["/B"]);
    one.expect(stick, &GIVEN);
    one.computer.lose_medium(stick);
    one.take_back(stick);
    let is_empty = one.wait(|report| match report {
        Report::Usb(news) if news.state == UsbState::GivenBack => Some(news.device.is_empty),
        _ => None,
    });
    assert!(is_empty);
}

#[test]
fn devices_stay_here_if_something_goes_wrong() {
    let one = Try::new("wrong", true);
    let change = |change: &dyn Fn(&mut State)| one.computer.change(|state| change(state));
    let stick = one.computer.plug_in("Stick", &["/A", "/B"]);
    let give = || one.give(stick, &["/A", "/B"]);
    let [ejecting, asks, _] = &GIVEN;
    let ejecting = std::slice::from_ref(ejecting);
    change(&|state| state.busy = Some("/B".into()));
    give();
    one.expect(stick, ejecting);
    one.expect_failure("“/B” cannot be ejected: a program uses it");
    // The first one is there again.
    let mounted = || {
        one.computer
            .change(|state| state.devices[0].mounted.clone())
    };
    assert_eq!(mounted(), ["/A", "/B"]);
    let expected = ["eject /A", "eject /B", "mount Stick"];
    assert_eq!(one.computer.log(), expected);
    change(&|state| (state.busy, state.comes_again) = (None, true));
    give();
    one.expect(stick, ejecting);
    one.expect_failure("uses it again, at “/A”, “/B”");
    change(&|state| (state.comes_again, state.password) = (false, Password::Wrong));
    give();
    one.expect(stick, &[ejecting[0].clone(), asks.clone()]);
    one.expect_failure("password was wrong");
    assert_eq!(mounted(), ["/A", "/B"]);
    assert_eq!(one.machines(), [("Stick".to_string(), None)]);

    // Nothing failed if somebody does not want to.
    change(&|state| state.password = Password::Declined);
    give();
    let no = [ejecting[0].clone(), asks.clone(), UsbState::NoPassword];
    one.expect(stick, &no);
    assert_eq!(mounted(), ["/A", "/B"]);
    assert_eq!(one.machines(), [("Stick".to_string(), None)]);

    change(&|state| state.password = Password::Never);
    give();
    one.expect(stick, &[ejecting[0].clone(), asks.clone()]);
    one.take_back(stick);
    assert_eq!(one.expect_back(), stick);
    assert_eq!(mounted(), ["/A", "/B"]);
    // Whoever cancels has to hear of it, too.
    change(&|state| state.does_not_mount = true);
    give();
    one.expect(stick, &[ejecting[0].clone(), asks.clone()]);
    one.take_back(stick);
    one.expect_failure("it is damaged. Pull it out and plug it in again");

    // Somebody pulls it out while the machine has it.
    change(&|state| state.password = Password::Right);
    give();
    one.expect(stick, &GIVEN);
    one.computer.pull_out(stick);
    one.expect(stick, &[UsbState::PulledOut]);
    assert_eq!(one.machines(), []);

    // There is room for two.
    let numbers = ["A", "B", "C"].map(|name| one.computer.plug_in(name, &[]));
    for number in &numbers[..2] {
        one.give(*number, &[]);
        one.expect(*number, &GIVEN);
    }
    one.give(numbers[2], &[]);
    one.expect_problem("both USB ports");
    one.take_back(numbers[0]);
    one.expect(numbers[0], &[UsbState::GivingBack]);
    one.expect_back();
    one.give(numbers[2], &[]);
    one.expect(numbers[2], &GIVEN);
}

/// However a machine ends, this computer has its device again before others hear of
/// that.
#[test]
fn devices_come_back_at_every_end() {
    let mut one = Try::new("end", true);
    let mut stick = one.computer.plug_in("Stick", &[]);
    for end in ["off", "save", "killed", "asks", "closed"] {
        if end == "asks" {
            one.computer
                .change(|state| state.password = Password::Never);
        }
        one.give(stick, &[]);
        let count = if end == "asks" { 2 } else { 3 };
        one.expect(stick, &GIVEN[..count]);
        match end {
            "save" => one.send(Command::Save),
            "killed" => {
                let folder = one.entry.folder.to_str().unwrap();
                let mut kill = process::Command::new("pkill");
                // Only the process with this folder in its arguments
                let status = kill.args(["-KILL", "-f", &format!("vblub --control.*{folder}/")]);
                assert!(status.status().unwrap().success());
            }
            "closed" => one.worker = None,
            _ => one.send(Command::PowerOff),
        }
        if end != "asks" {
            one.expect(stick, &[UsbState::GivingBack]);
        }
        stick = one.expect_back();
        let problem = one.wait(|report| match report {
            Report::Ended(problem) => Some(problem.clone()),
            _ => None,
        });
        assert_eq!(problem.is_some(), end == "killed", "{end}: {problem:?}");
        assert_eq!(one.machines(), [("Stick".to_string(), None)]);
        one.computer
            .change(|state| state.password = Password::Right);
        // A machine that saves itself needs a moment.
        let start_time = Instant::now();
        while one.library.condition(&one.entry) == Ok(Condition::InUse) {
            assert!(start_time.elapsed() < PATIENCE);
            thread::sleep(Duration::from_millis(5));
        }
        let (worker, reports) = start(&one.library, &one.entry, &one.computer);
        (one.worker, one.reports) = (Some(worker), reports);
    }

    let without = Try::new("no-ports", false);
    let stick = without.computer.plug_in("Stick", &[]);
    without.give(stick, &[]);
    without.expect_problem("has no ports");
}

#[test]
fn automatic_snapshots_wait_for_devices() {
    let one = Try::new("automatic", true);
    let stick = one.computer.plug_in("Stick", &[]);
    one.give(stick, &[]);
    one.expect(stick, &GIVEN);
    let automatic = Automatic {
        often: Often::Hour,
        kept: 3,
    };
    one.library
        .set_automatic(&one.entry, Some(automatic))
        .unwrap();
    let count = || one.library.snapshots(&one.entry).unwrap().len();
    // Many looks later
    thread::sleep(Duration::from_millis(300));
    assert_eq!(count(), 0);
    one.take_back(stick);
    one.expect(stick, &[UsbState::GivingBack]);
    one.expect_back();
    one.wait(|report| matches!(report, Report::Started(_)).then_some(()));
    assert_eq!(count(), 1);
    thread::sleep(Duration::from_millis(300));
    assert_eq!(count(), 1);
}
