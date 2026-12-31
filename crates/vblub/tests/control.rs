//! Controls the real program through its standard input and output.

#[path = "../../disk/tests/support/dmg.rs"]
mod dmg;
mod programs;

use programs::{compile_busy, compile_firmware};
use std::{
    fs::{self, File},
    io::{BufReader, Cursor, Read, Seek, SeekFrom, Write},
    net::{Ipv4Addr, TcpListener},
    path::{Path, PathBuf},
    process::{self, Child, Command, ExitStatus, Stdio},
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc::{self, Receiver},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use vblub_control::files::{Number, Sample, number_file};
use vblub_control::{
    Answer, End, ErrorKind, Event, Line, MAX_LINE, MAX_STROKES, MachineMessage, MachineState,
    PROTOCOL, Pad, Protection, Request, RequestMessage,
    orders::{CAN_HAND_OVER, Orders},
    parse_machine_message,
    picture::{PictureReader, SharedPicture},
    read_line, to_line,
};
use vblub_disk::{Access, BaseFormat, BaseName, CLUSTER_BITS, Qcow2, Raw};
use vblub_machine::{Drive, Machine, PVR_7400, Port};
use vblub_net::{HomeNetwork, Isolated, home_networks};

/// Much more than anything here takes, also on a busy computer
const PATIENCE: Duration = Duration::from_secs(120);

/// A folder that goes away with this
struct Folder(PathBuf);

impl Folder {
    fn new() -> Self {
        static COUNT: AtomicU32 = AtomicU32::new(0);
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let name = format!("control-{}-{count}", process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        // Of an older process with the same number, which was stopped
        _ = fs::remove_dir_all(&path);
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn file(&self, name: &str) -> String {
        self.0.join(name).to_str().unwrap().into()
    }

    /// Files that the program shares pictures with
    fn shared_pictures(&self) -> usize {
        let files = fs::read_dir(&self.0).unwrap();
        let names = files.map(|file| file.unwrap().file_name());
        names
            .filter(|name| name.to_str().unwrap().ends_with(".picture"))
            .count()
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}

struct Manager {
    process: Child,
    input: Option<Orders>,
    messages: Receiver<MachineMessage>,
    next_id: u64,
    events: Vec<Event>,
    /// Everything from the serial ports
    output: String,
}

impl Manager {
    fn start(arguments: &[&str]) -> Self {
        Self::start_with(arguments, |_| {})
    }

    fn start_with(arguments: &[&str], prepare: impl FnOnce(&mut Command)) -> Self {
        let mut command = Command::new(env!("CARGO_BIN_EXE_vblub"));
        prepare(&mut command);
        let mut input = Orders::prepare(&mut command).unwrap();
        // All folders of these tests are in there.
        let mut process = command
            .args(["--control", "--memory", "1", "--time", "steps"])
            .args(["--screen-folder", env!("CARGO_TARGET_TMPDIR")])
            .args(arguments)
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut from = BufReader::new(process.stdout.take().unwrap());
        let (sender, messages) = mpsc::channel();
        thread::spawn(move || {
            while let Ok(Line::Complete(line)) = read_line(&mut from) {
                // Nothing else may come this way.
                let message = parse_machine_message(&line);
                let message = message.unwrap_or_else(|error| {
                    panic!("{error}: {}", String::from_utf8_lossy(&line));
                });
                _ = sender.send(message);
            }
        });
        input.connect(&mut process);
        Self {
            input: Some(input),
            process,
            messages,
            next_id: 1,
            events: Vec::new(),
            output: String::new(),
        }
    }

    fn start_ready(arguments: &[&str], expected: MachineState) -> Self {
        let mut manager = Self::start(arguments);
        let event = manager.wait_for(|event| matches!(event, Event::Ready { .. }));
        let Event::Ready {
            protocol, state, ..
        } = event
        else {
            unreachable!();
        };
        assert_eq!((protocol, state), (PROTOCOL, expected));
        assert!(manager.events.is_empty(), "{:?}", manager.events);
        manager
    }

    fn write(&mut self, line: &[u8]) {
        self.input.as_mut().unwrap().send(line).unwrap();
    }

    /// The next message, None at the end. Keeps events.
    fn receive(&mut self) -> Option<MachineMessage> {
        let message = match self.messages.recv_timeout(PATIENCE) {
            Err(mpsc::RecvTimeoutError::Timeout) => panic!("nothing came in time"),
            message => message.ok()?,
        };
        if let MachineMessage::Event(event) = &message {
            if let Event::Serial { text, port } = event {
                assert_eq!(*port, 0);
                self.output += text;
            } else {
                self.events.push(event.clone());
            }
        }
        Some(message)
    }

    /// The answer to something that is not a proper request
    fn receive_answer(&mut self) -> (Option<u64>, Answer) {
        loop {
            match self.receive().expect("the program ended") {
                MachineMessage::Answer { id, answer } => return (id, answer),
                MachineMessage::Event(_) => {}
            }
        }
    }

    fn request(&mut self, request: Request) -> Answer {
        self.request_until(None, request)
    }

    fn request_until(&mut self, until: Option<End>, request: Request) -> Answer {
        let id = self.next_id;
        self.next_id += 1;
        let line = to_line(&RequestMessage { id, until, request }).unwrap();
        self.write(&line);
        let (answered, answer) = self.receive_answer();
        assert_eq!(answered, Some(id));
        answer
    }

    /// Sends an open file with it.
    fn request_with(&mut self, request: Request, file: &File) -> Answer {
        let id = self.next_id;
        self.next_id += 1;
        let line = to_line(&RequestMessage {
            id,
            until: None,
            request,
        })
        .unwrap();
        let input = self.input.as_mut().unwrap();
        input.send_with(&line, file).unwrap();
        let (answered, answer) = self.receive_answer();
        assert_eq!(answered, Some(id));
        answer
    }

    /// Puts a disc into the drive that the machine could not open itself.
    fn hand_over(&mut self, path: &str) -> Answer {
        let request = Request::ChangeDisc {
            path: Some(path.into()),
            is_handed_over: true,
        };
        self.request_with(request, &File::open(path).unwrap())
    }

    fn expect_done(&mut self, request: Request) {
        assert_eq!(self.request(request), Answer::Done);
    }

    fn expect_error(&mut self, request: Request, expected: ErrorKind) -> String {
        match self.request(request) {
            Answer::Error { kind, message } if kind == expected => message,
            other => panic!("{other:?}"),
        }
    }

    /// Takes the first event of a kind, which may have come already.
    fn wait_for(&mut self, is_it: impl Fn(&Event) -> bool) -> Event {
        loop {
            if let Some(place) = self.events.iter().position(&is_it) {
                return self.events.remove(place);
            }
            if self.receive().is_none() {
                panic!("the program ended after {:?}", self.events);
            }
        }
    }

    fn wait_for_output(&mut self, is_enough: impl Fn(&str) -> bool) {
        while !is_enough(&self.output) {
            assert!(self.receive().is_some(), "ended after {}", self.output);
        }
    }

    fn send_text(&mut self, text: &str) {
        self.expect_done(Request::Serial { text: text.into() });
    }

    /// Lets the firmware of the machine's tests read the clock, once.
    fn clock(&mut self) -> u32 {
        let start = self.output.len();
        self.send_text("hello\r");
        // Version, clock, and the start of the next number
        let start = start + "HELLO0000000c ".len();
        self.wait_for_output(|text| text.len() > start + 8);
        u32::from_str_radix(&self.output[start..start + 8], 16).unwrap()
    }

    fn state(&mut self) -> MachineState {
        match self.request(Request::Status) {
            Answer::Status {
                state, memory: 1, ..
            } => state,
            other => panic!("{other:?}"),
        }
    }

    fn wait_for_exit(&mut self) -> ExitStatus {
        while self.receive().is_some() {}
        let start = Instant::now();
        loop {
            if let Some(status) = self.process.try_wait().unwrap() {
                return status;
            }
            assert!(start.elapsed() < PATIENCE, "it does not end");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn close(&mut self) -> ExitStatus {
        self.input = None;
        self.wait_for_exit()
    }

    fn quit(&mut self, discard: bool) {
        self.expect_done(Request::Quit { discard });
        assert!(self.wait_for_exit().success());
    }
}

impl Drop for Manager {
    fn drop(&mut self) {
        _ = self.process.kill();
        _ = self.process.wait();
    }
}

fn pattern(bytes: usize) -> Vec<u8> {
    (0..bytes).map(|at| (at ^ (at / 512 * 7)) as u8).collect()
}

/// The machine inside of a saved file, with a copy of its disk
fn load(saved: &[u8], firmware: &[u8], disk: Vec<u8>, disc: Vec<u8>) -> Machine {
    let length = u32::from_le_bytes(saved[8..12].try_into().unwrap()) as usize;
    let machine = Machine::new(1 << 20, firmware).unwrap();
    let drives = [
        Drive::HardDisk(Box::new(Cursor::new(disk))),
        Drive::Disc(Box::new(Cursor::new(disc))),
    ];
    for (bus, drive) in drives.into_iter().enumerate() {
        machine.board.connect(bus, 0, drive).unwrap();
    }
    machine.board.connect_network(Box::new(Isolated::new()));
    machine.restore(&mut &saved[12 + length..]).unwrap()
}

/// Nobody is left who reads what the machine says, in both ways.
#[test]
fn killed_managers_lose_no_machine() {
    for option in ["--no-sandbox", "--sandbox"] {
        let folder = Folder::new();
        let [firmware, disk, state] = ["elf", "disk", "state"].map(|name| folder.file(name));
        fs::write(&firmware, compile_busy().elf()).unwrap();
        fs::write(&disk, pattern(512_000)).unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_vblub"));
        let mut input = Orders::prepare(&mut command).unwrap();
        command.args(["--control", "--memory", "1", "--firmware", &firmware]);
        command.args(["--disk", &disk, "--save-to", &state, option]);
        let command = command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut process = command.spawn().unwrap();
        input.connect(&mut process);
        let mut output = BufReader::new(process.stdout.take().unwrap());
        let sandbox = loop {
            let Ok(Line::Complete(line)) = read_line(&mut output) else {
                panic!("it ended");
            };
            let message = parse_machine_message(&line).unwrap();
            if let MachineMessage::Event(Event::Ready { sandbox, .. }) = message {
                break sandbox;
            }
        };
        if option == "--no-sandbox" {
            assert_eq!(sandbox.protection, Protection::None);
        } else if cfg!(target_os = "macos") {
            assert_eq!(sandbox.protection, Protection::Full);
        }
        // All at once, as when the manager is killed
        drop((output, process.stderr.take(), input));
        let start = Instant::now();
        let status = loop {
            if let Some(status) = process.try_wait().unwrap() {
                break status;
            }
            if start.elapsed() > PATIENCE {
                _ = process.kill();
                panic!("it did not end");
            }
            thread::sleep(Duration::from_millis(10));
        };
        assert!(status.success(), "{option}: {status}");
        // It is complete.
        let restore = [
            "--firmware",
            &firmware,
            "--disk",
            &disk,
            "--restore",
            &state,
        ];
        let mut manager = Manager::start_ready(&restore, MachineState::Paused);
        manager.quit(true);
    }
}

/// The sandbox also has to know the other folder.
#[test]
fn numbers_of_disks_can_be_elsewhere() {
    let folder = Folder::new();
    let [firmware, disk, run] = ["elf", "disk", "run"].map(|name| folder.file(name));
    let state = folder.file("run/state");
    fs::create_dir(&run).unwrap();
    fs::write(&firmware, compile_busy().elf()).unwrap();
    fs::write(&disk, pattern(512_000)).unwrap();
    let options = [
        "--firmware",
        &firmware,
        "--disk",
        &disk,
        "--numbers-in",
        &run,
        "--save-to",
        &state,
    ];
    let mut manager = Manager::start_ready(&options, MachineState::Running);
    assert!(manager.close().success());
    let number = Path::new(&run).join("disk.saved");
    assert!(number.exists() && !Path::new(&number_file(&disk)).exists());

    let restore = [&options[..], &["--restore", &state]].concat();
    let mut manager = Manager::start_ready(&restore, MachineState::Paused);
    assert!(number.exists());
    manager.expect_done(Request::Resume);
    // The state does not belong to the disk any more.
    assert!(!number.exists());
    manager.quit(true);
    let mut refused = Manager::start(&restore);
    let event = refused.wait_for(|event| matches!(event, Event::Failed { .. }));
    let Event::Failed { message } = event else {
        unreachable!();
    };
    assert!(message.contains("is not as it was"), "{message}");
}

#[test]
fn orders_that_come_too_late_change_nothing() {
    let folder = Folder::new();
    let [firmware, state] = ["elf", "state"].map(|name| folder.file(name));
    fs::write(&firmware, compile_busy().elf()).unwrap();
    let options = ["--firmware", &firmware];
    let mut manager = Manager::start_ready(&options, MachineState::Running);
    let [past, future] = [0, 60].map(|time| Some(End::after(Duration::from_secs(time))));
    let mut expect_late = |state, request| {
        match manager.request_until(past, request) {
            Answer::Error {
                kind: ErrorKind::TooLate,
                ..
            } => {}
            other => panic!("{other:?}"),
        }
        assert_eq!(manager.state(), state);
    };
    expect_late(MachineState::Running, Request::PowerOff);
    expect_late(MachineState::Running, Request::Quit { discard: true });
    let save = Request::Save {
        path: state.clone(),
    };
    expect_late(MachineState::Running, save);
    assert!(!Path::new(&state).exists());
    let answer = manager.request_until(future, Request::PowerOff);
    assert_eq!(answer, Answer::Done);
    assert_eq!(manager.state(), MachineState::Off);
    let answer = manager.request_until(future, Request::Quit { discard: false });
    assert_eq!(answer, Answer::Done);
    assert!(manager.wait_for_exit().success());
}

#[test]
fn saved_machine_continues_in_new_processes() {
    let folder = Folder::new();
    let [firmware, disk, disc, nvram, first, second, last] =
        ["elf", "disk", "disc", "nvram", "first", "second", "last"].map(|name| folder.file(name));
    let program = compile_busy();
    fs::write(&firmware, program.elf()).unwrap();
    fs::write(&disk, pattern(512_000)).unwrap();
    fs::write(&disc, pattern(204_800)).unwrap();
    // Somebody else can have made the folder, with a link to any file of the person.
    #[cfg(unix)]
    let precious = {
        let precious = folder.file("precious");
        fs::write(&precious, b"precious").unwrap();
        std::os::unix::fs::symlink(&precious, format!("{nvram}.new")).unwrap();
        precious
    };
    let options = [
        "--firmware",
        &firmware,
        "--disk",
        &disk,
        "--dvd",
        &disc,
        "--nvram",
        &nvram,
        "--save-to",
        &last,
        "--stop-clock",
    ];
    let lines = |text: &str| text.lines().count();

    // Restored without this option, the machine keeps its processor.
    let first_start = [&options[..], &["--processor", "7400"]].concat();
    let mut manager = Manager::start_ready(&first_start, MachineState::Running);
    manager.wait_for_output(|text| lines(text) > 5);
    let save = |path: &str| Request::Save { path: path.into() };
    manager.expect_error(save(&first), ErrorKind::NotNow);
    manager.expect_done(Request::Pause);
    manager.expect_done(Request::Pause);
    assert_eq!(manager.state(), MachineState::Paused);
    manager.expect_error(Request::Quit { discard: false }, ErrorKind::NotSaved);
    let nowhere = folder.file("missing/file");
    manager.expect_error(save(&nowhere), ErrorKind::Failed);
    manager.expect_done(save(&first));
    // Killed, not ended
    drop(manager);
    let saved = fs::read(&first).unwrap();
    let copy = fs::read(&disk).unwrap();
    assert!(copy != pattern(512_000));
    assert_eq!(fs::read(&nvram).unwrap().len(), 0x4000);
    #[cfg(unix)]
    assert_eq!(fs::read(&precious).unwrap(), b"precious");

    let restore = [&options[..], &["--restore", &first]].concat();
    let mut manager = Manager::start_ready(&restore, MachineState::Paused);
    manager.expect_done(save(&second));
    assert!(fs::read(&second).unwrap() == saved);
    manager.expect_done(Request::Resume);
    manager.wait_for_output(|text| lines(text) > 5);
    // The manager goes away, and the machine saves itself.
    assert!(manager.close().success());
    let mut output = manager.output.clone();

    // The disk is not as it was for the first file, although only samples are
    // compared.
    let mut refused = Manager::start(&restore);
    let event = refused.wait_for(|event| matches!(event, Event::Failed { .. }));
    let Event::Failed { message } = event else {
        unreachable!();
    };
    assert!(message.contains("is not as it was"), "{message}");
    assert!(!refused.wait_for_exit().success());

    let restore = [&options[..], &["--restore", &last]].concat();
    let mut manager = Manager::start_ready(&restore, MachineState::Paused);
    manager.expect_done(Request::Resume);
    manager.wait_for_output(|text| lines(text) > 5);
    manager.quit(true);
    output += &manager.output;

    // All of it is what the machine does without interruption.
    let mut machine = load(&saved, program.elf(), copy, pattern(204_800));
    assert_eq!(machine.cpu.pvr, PVR_7400);
    let mut expected = String::new();
    while expected.len() < output.len() {
        machine.run(100_000, |_, _| {}).unwrap();
        let bytes = machine.board.take_serial_output(Port::A);
        expected += std::str::from_utf8(&bytes).unwrap();
    }
    assert_eq!(output, expected[..output.len()]);
}

#[test]
fn discs_are_changed() {
    let folder = Folder::new();
    let [firmware, nvram, first, second, state, picture] =
        ["elf", "nvram", "first", "second", "state", "picture"].map(|name| folder.file(name));
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    fs::write(&first, pattern(8192)).unwrap();
    fs::write(&second, pattern(4096)).unwrap();
    let options = ["--firmware", &firmware, "--nvram", &nvram];
    let mut manager = Manager::start_ready(&options, MachineState::Running);
    let change = |path: Option<&str>| Request::ChangeDisc {
        path: path.map(String::from),
        is_handed_over: false,
    };
    let take = |path: &str| Request::TakePicture { path: path.into() };
    manager.expect_done(change(Some(&first)));
    manager.expect_done(change(Some(&second)));
    let missing = folder.file("missing");
    manager.expect_error(change(Some(&missing)), ErrorKind::Failed);
    let message = manager.expect_error(change(Some(&nvram)), ErrorKind::Failed);
    assert!(message.contains("settings memory"), "{message}");
    // The one in the drive is protected, the other one is free.
    let message = manager.expect_error(take(&second), ErrorKind::Failed);
    assert!(message.contains("the DVD"), "{message}");
    File::options()
        .write(true)
        .open(&first)
        .unwrap()
        .lock()
        .unwrap();
    manager.wait_for(|event| matches!(event, Event::PictureSize { .. }));
    assert!(matches!(
        manager.request(take(&picture)),
        Answer::PictureTaken { .. }
    ));

    manager.expect_done(Request::Pause);
    manager.expect_done(Request::Save {
        path: state.clone(),
    });
    manager.quit(false);
    let restore = [&options[..], &["--restore", &state]].concat();
    let mut refused = Manager::start(&restore);
    refused.wait_for(|event| matches!(event, Event::Failed { .. }));
    let restore = [&restore[..], &["--dvd", &second]].concat();
    let mut manager = Manager::start_ready(&restore, MachineState::Paused);
    manager.expect_done(change(None));
    manager.expect_error(Request::Quit { discard: false }, ErrorKind::NotSaved);
    manager.expect_done(Request::PowerOff);
    manager.expect_error(change(Some(&second)), ErrorKind::NotNow);
    manager.quit(false);
}

/// The machine reaches its own files, and nothing beside them.
#[test]
fn machines_are_locked_in() {
    lock_in(&[]);
}

/// The second processor gets its thread inside, and works after a restore, too.
#[test]
fn machines_with_threads_are_locked_in() {
    let threads = ["--processors", "2", "--processors-run", "threads"];
    lock_in(&[&threads[..], &["--time", "host"]].concat());
}

fn lock_in(processors: &[&str]) {
    let folder = Folder::new();
    // As the manager has them: what gets replaced is in a folder of its own.
    let [run, nvram, state, screen] =
        ["run", "run/nvram", "run/state", "run/screen"].map(|name| folder.file(name));
    let [firmware, disk, disc, other] =
        ["elf", "disk", "disc.iso", "other"].map(|name| folder.file(name));
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    for path in [&disk, &disc, &other] {
        fs::write(path, pattern(8192)).unwrap();
    }
    fs::create_dir(&run).unwrap();
    fs::create_dir(&screen).unwrap();
    let options = [
        "--firmware",
        &firmware,
        "--disk",
        &disk,
        "--nvram",
        &nvram,
        "--numbers-in",
        &run,
        "--save-to",
        &state,
        "--screen-folder",
        &screen,
        "--sandbox",
    ];
    let start = |more: &[&str], expected| {
        let mut manager = Manager::start(&[&options[..], processors, more].concat());
        let event = manager.wait_for(|event| matches!(event, Event::Ready { .. }));
        let Event::Ready { state, sandbox, .. } = event else {
            unreachable!();
        };
        assert_eq!(state, expected);
        (manager, sandbox)
    };
    let (mut manager, sandbox) = start(&[], MachineState::Running);
    println!("{sandbox:?}");
    let is_full = sandbox.protection == Protection::Full;
    assert_eq!(sandbox.reason.is_none(), is_full);
    // Some versions of Linux have no Landlock, or an old one.
    assert!(is_full || !cfg!(target_os = "macos"));
    // Windows only keeps it from starting programs.
    let is_closed = sandbox.protection != Protection::None && !cfg!(windows);
    let change = |path: &str| Request::ChangeDisc {
        path: Some(path.into()),
        is_handed_over: false,
    };
    let take = |path| Request::TakePicture { path };
    // Before that, there is no picture.
    let has_size = |event: &Event| matches!(event, Event::PictureSize { width, .. } if *width > 0);
    manager.wait_for(has_size);
    if is_closed {
        manager.expect_error(change(&disc), ErrorKind::Failed);
        manager.expect_error(take(folder.file("picture")), ErrorKind::Failed);
        manager.expect_done(Request::Pause);
        let path = folder.file("elsewhere");
        manager.expect_error(Request::Save { path }, ErrorKind::Failed);
        manager.expect_done(Request::Resume);
    }
    if CAN_HAND_OVER {
        // One that is refused is not mistaken for the next one.
        fs::write(folder.file("small"), "small").unwrap();
        let refused = manager.hand_over(&folder.file("small"));
        assert!(matches!(refused, Answer::Error { .. }), "{refused:?}");
        assert_eq!(manager.hand_over(&other), Answer::Done);
        assert_eq!(manager.hand_over(&disc), Answer::Done);
    } else {
        manager.expect_done(change(&disc));
    }
    let picture = Path::new(&screen).join("now.ppm");
    let answer = manager.request(take(picture.to_str().unwrap().into()));
    assert!(matches!(answer, Answer::PictureTaken { .. }), "{answer:?}");
    let share = Request::SharePicture {
        folder: screen.clone(),
    };
    let answer = manager.request(share);
    assert!(matches!(answer, Answer::PictureShared { .. }), "{answer:?}");
    // Twice: the second one replaces the files of the first one.
    for _ in 0..2 {
        manager.expect_done(Request::Pause);
        let path = state.clone();
        manager.expect_done(Request::Save { path });
        manager.expect_done(Request::Resume);
    }
    manager.expect_done(Request::Pause);
    let path = state.clone();
    manager.expect_done(Request::Save { path });
    manager.quit(false);

    let restore = ["--dvd", &disc, "--restore", &state];
    let (mut manager, _) = start(&restore, MachineState::Paused);
    manager.expect_done(Request::Resume);
    manager.expect_done(Request::Pause);
    let path = state.clone();
    manager.expect_done(Request::Save { path });
    manager.quit(false);
    let without = [&restore[..], &["--no-sandbox"]].concat();
    let (mut manager, sandbox) = start(&without, MachineState::Paused);
    assert_eq!(sandbox.protection, Protection::None);
    assert!(sandbox.reason.unwrap().contains("switched off"));
    let answer = manager.request(take(folder.file("picture")));
    assert!(matches!(answer, Answer::PictureTaken { .. }), "{answer:?}");
    manager.quit(true);
}

#[test]
fn images_of_apple_are_discs() {
    let folder = Folder::new();
    let [firmware, disc, other, secret, first, state] =
        ["elf", "disc.iso", "other", "secret.dmg", "first", "state"].map(|name| folder.file(name));
    let program = compile_busy();
    fs::write(&firmware, program.elf()).unwrap();
    let disk = folder.file("disk");
    fs::write(&disk, pattern(512_000)).unwrap();
    // The guest compares what it reads with what the machine does without all
    // this.
    let contents = pattern(204_800);
    let image = |data: &[u8]| dmg::small(data, 0, vblub_state::crc32(data));
    fs::write(&disc, image(&contents)).unwrap();
    fs::write(&other, image(&pattern(8192))).unwrap();
    fs::write(&secret, b"encrcdsa".repeat(512)).unwrap();
    let options = [
        "--firmware",
        &firmware,
        "--disk",
        &disk,
        "--dvd",
        &disc,
        "--stop-clock",
    ];
    let lines = |text: &str| text.lines().count();
    let save = |path: &str| Request::Save { path: path.into() };
    let change = |path: &str| Request::ChangeDisc {
        path: Some(path.into()),
        is_handed_over: false,
    };
    let mut manager = Manager::start_ready(&options, MachineState::Running);
    manager.wait_for_output(|text| lines(text) > 5);
    manager.expect_done(Request::Pause);
    manager.expect_done(save(&first));
    manager.quit(false);
    // On Windows, nobody can read the disk while the machine has it.
    let (saved, copy) = (fs::read(&first).unwrap(), fs::read(&disk).unwrap());

    let restore = [&options[..], &["--restore", &first]].concat();
    let mut manager = Manager::start_ready(&restore, MachineState::Paused);
    manager.expect_done(Request::Resume);
    manager.wait_for_output(|text| lines(text) > 5);
    let mut machine = load(&saved, program.elf(), copy, contents);
    let mut expected = String::new();
    while expected.len() < manager.output.len() {
        machine.run(100_000, |_, _| {}).unwrap();
        let bytes = machine.board.take_serial_output(Port::A);
        expected += std::str::from_utf8(&bytes).unwrap();
    }
    assert_eq!(manager.output, expected[..manager.output.len()]);

    manager.expect_done(Request::Pause);
    let message = manager.expect_error(change(&secret), ErrorKind::Failed);
    assert!(message.contains("encryption"), "{message}");
    manager.expect_done(change(&other));
    manager.expect_done(save(&state));
    manager.quit(false);
    // The machine knows the disc by the file.
    let restore = [&options[..], &["--restore", &state]].concat();
    let mut refused = Manager::start(&restore);
    refused.wait_for(|event| matches!(event, Event::Failed { .. }));
    let restore = [&options[..4], &["--dvd", &other, "--restore", &state]].concat();
    Manager::start_ready(&restore, MachineState::Paused).quit(true);

    let mut refused = Manager::start(&["--firmware", &firmware, "--disk", &disc]);
    let event = refused.wait_for(|event| matches!(event, Event::Failed { .. }));
    assert!(matches!(event, Event::Failed { message } if message.contains("--disk-image")));
}

#[test]
fn both_disks_belong_to_a_saved_machine() {
    let folder = Folder::new();
    let [firmware, disk, second, state] =
        ["elf", "disk", "second", "state"].map(|name| folder.file(name));
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    for path in [&disk, &second] {
        fs::write(path, pattern(8192)).unwrap();
    }
    let options = [
        "--firmware",
        &firmware,
        "--disk",
        &disk,
        "--second-disk",
        &second,
        "--second-disk-format",
        "raw",
    ];
    let mut manager = Manager::start_ready(&options, MachineState::Running);
    manager.expect_done(Request::Pause);
    manager.expect_done(Request::Save {
        path: state.clone(),
    });
    manager.quit(false);
    for path in [&disk, &second] {
        assert!(Path::new(&format!("{path}.saved")).exists());
    }
    let restore = [&options[..], &["--restore", &state]].concat();
    // Without the second one, or with another
    let mut refused = Manager::start(&[&restore[..4], &restore[8..]].concat());
    refused.wait_for(|event| matches!(event, Event::Failed { .. }));
    let mut manager = Manager::start_ready(&restore, MachineState::Paused);
    manager.expect_done(Request::Resume);
    // The state does not belong to them any more.
    for path in [&disk, &second] {
        assert!(!Path::new(&format!("{path}.saved")).exists());
    }
    manager.quit(true);
}

/// Opens a disk that lies on `middle`, which lies on the raw `lowest`.
fn open_layers(top: &str, middle: &str, lowest: &str) -> Qcow2 {
    let open = |path: &str| Qcow2::open(File::open(path).unwrap(), Access::Read).unwrap();
    let lowest = Raw::open(File::open(lowest).unwrap(), Access::Read).unwrap();
    let middle = open(middle).with_base(Box::new(lowest)).unwrap();
    open(top).with_base(Box::new(middle)).unwrap()
}

/// Both use the same two files below their disks, each through its own names.
#[test]
fn machines_share_layers_at_the_same_time() {
    let folder = Folder::new();
    let [firmware, disc] = ["elf", "disc"].map(|name| folder.file(name));
    let program = compile_busy();
    fs::write(&firmware, program.elf()).unwrap();
    fs::write(&disc, pattern(204_800)).unwrap();
    let machines = ["a", "b"].map(|machine| {
        fs::create_dir(folder.file(machine)).unwrap();
        ["lowest.img", "middle.qcow2", "disk.qcow2", "state"]
            .map(|name| folder.file(&format!("{machine}/{name}")))
    });
    let create = |path: &str| {
        let mut options = File::options();
        let file = options.read(true).write(true).create_new(true);
        file.open(path).unwrap()
    };
    let read = |path: &str| File::open(path).unwrap();
    let [lowest, middle, ..] = &machines[0];
    fs::write(lowest, pattern(512_000)).unwrap();
    let base = Raw::open(read(lowest), Access::Read).unwrap();
    let name = BaseName::new("lowest.img", BaseFormat::Raw);
    let layer = Qcow2::create_linked(create(middle), &name, Box::new(base), CLUSTER_BITS);
    let mut layer = layer.unwrap();
    layer.seek(SeekFrom::Start(100_000)).unwrap();
    layer.write_all(&[7; 100_000]).unwrap();
    layer.flush().unwrap();
    drop(layer);
    let contents = [lowest, middle].map(|path| fs::read(path).unwrap());
    for (own, shared) in machines[1].iter().zip([lowest, middle]) {
        fs::hard_link(shared, own).unwrap();
    }
    for path in machines.iter().flat_map(|files| &files[..2]) {
        let mut permissions = fs::metadata(path).unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(path, permissions).unwrap();
    }
    for [lowest, middle, disk, _] in &machines {
        let base = Raw::open(read(lowest), Access::Read).unwrap();
        let base = Qcow2::open(read(middle), Access::Read)
            .unwrap()
            .with_base(Box::new(base));
        let name = BaseName::new("middle.qcow2", BaseFormat::Qcow2);
        Qcow2::create_linked(create(disk), &name, Box::new(base.unwrap()), CLUSTER_BITS).unwrap();
    }

    let common = ["--firmware", &firmware, "--dvd", &disc, "--stop-clock"];
    let options = machines.each_ref().map(|[lowest, middle, disk, _]| {
        let layers = ["--disk-base", lowest, "--disk-base", middle, "--disk", disk];
        [&common[..], &layers].concat()
    });
    let mut running = options
        .each_ref()
        .map(|options| Manager::start_ready(options, MachineState::Running));
    let is_enough = |text: &str| text.lines().count() > 5;
    for manager in &mut running {
        manager.wait_for_output(is_enough);
    }
    for (manager, [lowest, _, _, state]) in running.iter_mut().zip(&machines) {
        manager.expect_done(Request::Pause);
        let path = lowest.clone();
        let message = manager.expect_error(Request::Save { path }, ErrorKind::Failed);
        assert!(message.contains("would destroy"), "{message}");
        let path = state.clone();
        manager.expect_done(Request::Save { path });
    }
    drop(running);

    for ([lowest, middle, disk, state], options) in machines.iter().zip(&options) {
        let mut copy = Vec::new();
        let mut layers = open_layers(disk, middle, lowest);
        layers.read_to_end(&mut copy).unwrap();
        drop(layers);
        assert_eq!(copy.len(), 512_000);
        let restore = [&options[..], &["--restore", state]].concat();
        let mut manager = Manager::start_ready(&restore, MachineState::Paused);
        manager.expect_done(Request::Resume);
        manager.wait_for_output(is_enough);
        manager.quit(true);
        // It continues like one whose disk is a single file.
        let saved = fs::read(state).unwrap();
        let mut machine = load(&saved, program.elf(), copy, pattern(204_800));
        let mut expected = String::new();
        while expected.len() < manager.output.len() {
            machine.run(100_000, |_, _| {}).unwrap();
            let bytes = machine.board.take_serial_output(Port::A);
            expected += std::str::from_utf8(&bytes).unwrap();
        }
        assert_eq!(manager.output, expected[..manager.output.len()]);
        let now = [lowest, middle].map(|path| fs::read(path).unwrap());
        assert!(now == contents);
    }

    // Only what the images name is accepted, and all of it.
    let [lowest, middle, disk, _] = &machines[0];
    for (bases, expected) in [
        (vec![], "linked to another one that is missing"),
        (vec![middle], "linked to another one that is missing"),
        (vec![lowest], "it is linked to \"middle.qcow2\""),
        (vec![middle, lowest], "it is linked to \"middle.qcow2\""),
        (vec![lowest, lowest, middle], "is not linked to another one"),
    ] {
        let bases = bases.iter().flat_map(|path| ["--disk-base", path]);
        let options: Vec<_> = common.into_iter().chain(bases).collect();
        let mut manager = Manager::start(&[&options[..], &["--disk", disk]].concat());
        let event = manager.wait_for(|_| true);
        let Event::Failed { message } = event else {
            panic!("{event:?}");
        };
        assert!(message.contains(expected), "{message}");
    }
}

/// The same state again and again, after its disk was frozen
#[test]
fn machines_go_back_to_frozen_disks() {
    let folder = Folder::new();
    let [firmware, disc, disk, layer, state] =
        ["elf", "disc", "disk.qcow2", "layer.img", "state"].map(|name| folder.file(name));
    let program = compile_busy();
    fs::write(&firmware, program.elf()).unwrap();
    fs::write(&disc, pattern(204_800)).unwrap();
    fs::write(&disk, pattern(512_000)).unwrap();
    let options = [
        "--firmware",
        &firmware,
        "--dvd",
        &disc,
        "--stop-clock",
        "--disk",
        &disk,
    ];
    let is_enough = |text: &str| text.lines().count() > 5;
    let mut manager = Manager::start_ready(&options, MachineState::Running);
    manager.wait_for_output(is_enough);
    manager.expect_done(Request::Pause);
    let path = state.clone();
    manager.expect_done(Request::Save { path });
    manager.quit(false);

    fs::rename(&disk, &layer).unwrap();
    let mut number = Number::read(&number_file(&disk)).unwrap().unwrap();
    number.layer = Some(Sample::take(&File::open(&layer).unwrap()).unwrap());
    number.write(&number_file(&layer)).unwrap();
    let contents = fs::read(&layer).unwrap();
    let saved = fs::read(&state).unwrap();
    let restore = [&options[..], &["--disk-base", &layer, "--restore", &state]].concat();
    for _ in 0..2 {
        let mut create = File::options();
        let create = create.read(true).write(true).create(true).truncate(true);
        let base = Raw::open(File::open(&layer).unwrap(), Access::Read).unwrap();
        let name = BaseName::new("layer.img", BaseFormat::Raw);
        let top = create.open(&disk).unwrap();
        Qcow2::create_linked(top, &name, Box::new(base), CLUSTER_BITS).unwrap();

        let mut manager = Manager::start_ready(&restore, MachineState::Paused);
        manager.expect_done(Request::Resume);
        manager.wait_for_output(is_enough);
        manager.quit(true);
        let mut machine = load(&saved, program.elf(), contents.clone(), pattern(204_800));
        let mut expected = String::new();
        while expected.len() < manager.output.len() {
            machine.run(100_000, |_, _| {}).unwrap();
            let bytes = machine.board.take_serial_output(Port::A);
            expected += std::str::from_utf8(&bytes).unwrap();
        }
        assert_eq!(manager.output, expected[..manager.output.len()]);
        assert!(fs::read(&layer).unwrap() == contents);

        // The guest wrote to the disk since then.
        let mut refused = Manager::start(&restore);
        let event = refused.wait_for(|event| matches!(event, Event::Failed { .. }));
        let Event::Failed { message } = event else {
            panic!("{event:?}");
        };
        assert!(message.contains("not as it was"), "{message}");
    }
}

#[test]
fn guest_and_picture_are_reported() {
    let folder = Folder::new();
    let firmware = folder.file("elf");
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let mut manager = Manager::start_ready(&["--firmware", &firmware], MachineState::Running);
    let size = |width, height| Event::PictureSize { width, height };
    manager.wait_for(|event| *event == size(64, 48));

    let path = folder.0.to_str().unwrap().to_string();
    let share = Request::SharePicture { folder: path };
    let Answer::PictureShared { path } = manager.request(share.clone()) else {
        panic!("not shared");
    };
    let mut reader = PictureReader::open(Path::new(&path)).unwrap();
    let mut picture = SharedPicture::default();
    let mut wait_for_picture = |width: usize, height: usize, colour: u32| {
        let start = Instant::now();
        let is_it = |picture: &SharedPicture| {
            (picture.width, picture.height) == (width, height)
                && picture.pixels.iter().all(|pixel| *pixel == colour)
        };
        while !is_it(&picture) {
            assert!(start.elapsed() < PATIENCE, "no {width}x{height} {colour:x}");
            reader.read(&mut picture);
            thread::sleep(Duration::from_millis(1));
        }
    };
    wait_for_picture(64, 48, 0x10_2030);
    manager.send_text("c");
    wait_for_picture(64, 48, 0x11_2131);
    manager.send_text("s");
    manager.wait_for(|event| *event == size(80, 60));
    wait_for_picture(80, 60, 0x11_2131);

    let picture = folder.file("picture.ppm");
    let take = Request::TakePicture {
        path: picture.clone(),
    };
    let (width, height) = (80, 60);
    let taken = Answer::PictureTaken { width, height };
    assert_eq!(manager.request(take.clone()), taken);
    let expected = [&b"P6\n80 60\n255\n"[..], &[0x11, 0x21, 0x31].repeat(4800)].concat();
    assert!(fs::read(&picture).unwrap() == expected);

    let input = [
        Request::Key {
            usage: 4,
            pressed: true,
        },
        Request::ReleaseKeys,
        Request::MovePointer { x: 100, y: 65535 },
        Request::PointerButton {
            button: 2,
            pressed: true,
        },
        Request::Scroll { steps: -128 },
    ];
    input
        .into_iter()
        .for_each(|request| manager.expect_done(request));
    let button = Request::PointerButton {
        button: 9,
        pressed: true,
    };
    manager.expect_error(button, ErrorKind::Invalid);
    // This guest did not choose a mouse without a place.
    manager.expect_error(Request::MovePointerBy { x: 1, y: -1 }, ErrorKind::NotNow);
    let text = "€".to_string();
    manager.expect_error(Request::Serial { text }, ErrorKind::Invalid);

    manager.send_text("u");
    manager.wait_for(|event| matches!(event, Event::UnknownHardware { .. }));
    // Restarted, it starts with the first picture again.
    manager.send_text("r");
    manager.wait_for(|event| *event == Event::Restarted);
    wait_for_picture(64, 48, 0x10_2030);
    for _ in 0..2 {
        manager.send_text("o");
        manager.wait_for(|event| *event == Event::PoweredOff);
        assert_eq!(manager.state(), MachineState::Off);
        manager.expect_error(Request::Resume, ErrorKind::NotNow);
        manager.expect_done(Request::Reset);
    }
    manager.send_text("x");
    manager.wait_for(|event| matches!(event, Event::Failed { .. }));
    assert_eq!(manager.state(), MachineState::Failed);

    // A second file replaces the first.
    let answer = manager.request(share);
    assert!(matches!(answer, Answer::PictureShared { .. }), "{answer:?}");
    if cfg!(unix) {
        assert_eq!(folder.shared_pictures(), 1);
    }
    let missing = Request::SharePicture {
        folder: folder.file("missing"),
    };
    manager.expect_error(missing, ErrorKind::Failed);
    manager.expect_done(Request::Reset);
    manager.expect_done(Request::PowerOff);
    assert_eq!(manager.state(), MachineState::Off);
    // Nothing is left that could be lost.
    manager.quit(false);
    if cfg!(unix) {
        assert_eq!(folder.shared_pictures(), 0);
    }
}

/// This firmware sleeps until something happens.
#[test]
fn sleeping_guest_wakes_up() {
    let folder = Folder::new();
    let firmware = folder.file("elf");
    let program = compile_firmware("../machine/tests/guest/firmware.rs");
    fs::write(&firmware, program.elf()).unwrap();
    for time in ["steps", "host"] {
        let options = ["--firmware", &firmware, "--time", time];
        let mut manager = Manager::start_ready(&options, MachineState::Running);
        manager.wait_for_output(|text| text.contains("QEMU"));
        manager.send_text("hello\r");
        manager.wait_for_output(|text| text.contains("HELLO0000000c "));
        // It keeps up, as it has nothing to do.
        manager.wait_for(|event| matches!(event, Event::Usage(usage) if usage.speed == Some(100)));
        for text in ["a", "b", "!"] {
            // It may still be measuring its clocks.
            thread::sleep(Duration::from_millis(100));
            let before = manager.output.len();
            manager.send_text(text);
            manager.wait_for_output(|output| output.len() > before);
        }
        manager.wait_for_output(|text| text.ends_with("bc\""));
        // It switches itself off after the next second.
        manager.wait_for(|event| *event == Event::PoweredOff);
        assert_eq!(manager.state(), MachineState::Off);
        assert!(manager.close().success());
    }
}

#[test]
fn unusable_input_does_no_harm() {
    let folder = Folder::new();
    let firmware = folder.file("elf");
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let options = ["--firmware", &firmware];
    let mut manager = Manager::start_ready(&options, MachineState::Running);
    let long = [&vec![b'['; 3 * MAX_LINE][..], b"\n"].concat();
    for (line, id, kind) in [
        (&b"\n"[..], None, ErrorKind::Malformed),
        (b"\0\xff\xfe{\n", None, ErrorKind::Malformed),
        (&long, None, ErrorKind::TooLong),
        (
            b"{\"id\":5,\"request\":\"dance\"}\n",
            Some(5),
            ErrorKind::UnknownRequest,
        ),
        (
            b"{\"id\":6,\"request\":\"save\"}\n",
            Some(6),
            ErrorKind::Invalid,
        ),
    ] {
        manager.write(line);
        let (answered, answer) = manager.receive_answer();
        assert_eq!(answered, id);
        let Answer::Error { kind: actual, .. } = answer else {
            panic!("{answer:?}");
        };
        assert_eq!(actual, kind);
    }
    let answer = manager.request(Request::Version);
    assert!(matches!(
        answer,
        Answer::Version {
            protocol: PROTOCOL,
            ..
        }
    ));
    // The last line is not complete, so it must not count.
    manager.write(b"{\"id\":7,\"request\":\"quit\",\"discard\":true}");
    // Without a file to save to, the guest is lost, and that is an error.
    assert!(!manager.close().success());
}

#[test]
fn only_a_machine_with_a_gamepad_takes_it() {
    let folder = Folder::new();
    let [firmware, state] = ["elf", "state"].map(|name| folder.file(name));
    fs::write(&firmware, compile_busy().elf()).unwrap();
    let options = ["--firmware", &firmware, "--stop-clock"];
    let pad = |cross, buttons| {
        Request::Gamepad(Pad {
            sticks: [0, 255, 128, 128],
            cross,
            buttons,
        })
    };
    let mut without = Manager::start_ready(&options, MachineState::Running);
    without.expect_error(pad(None, 0), ErrorKind::NotNow);
    without.expect_done(Request::Quit { discard: true });

    let options = [&options[..], &["--gamepad"]].concat();
    let mut with = Manager::start_ready(&options, MachineState::Running);
    with.expect_done(pad(Some(7), 0xfff));
    with.expect_error(pad(Some(8), 0), ErrorKind::Invalid);
    with.expect_error(pad(None, 0x1000), ErrorKind::Invalid);
    with.expect_done(Request::Pause);
    with.expect_done(Request::Save {
        path: state.clone(),
    });
    with.expect_done(Request::Quit { discard: false });

    let restore = [&options[..], &["--restore", &state]].concat();
    let mut again = Manager::start_ready(&restore, MachineState::Paused);
    again.expect_done(pad(None, 1));
    again.expect_done(Request::Quit { discard: true });
    // Without one, the guest would lose it while it uses it.
    let restore: Vec<_> = restore
        .into_iter()
        .filter(|option| *option != "--gamepad")
        .collect();
    let mut different = Manager::start(&restore);
    let event = different.wait_for(|_| true);
    let Event::Failed { message } = event else {
        panic!("{event:?}");
    };
    assert!(message.contains("gamepad"), "{message}");
}

/// The disk is a file here. Whoever hands it over looks at what it is.
#[cfg(unix)]
#[test]
fn a_real_disk_is_there_from_the_start() {
    use vblub_control::{Part, REAL_DISK};
    use vblub_disk::DEVICE_CLUSTER_BITS;

    const SIZE: u64 = 1 << 20;
    let folder = Folder::new();
    let [firmware, disk, layer, state] =
        ["elf", "disk", "layer", "state"].map(|name| folder.file(name));
    fs::write(&firmware, compile_busy().elf()).unwrap();
    fs::write(&disk, vec![7; SIZE as usize]).unwrap();
    let base = Raw::open(File::open(&disk).unwrap(), Access::Read).unwrap();
    let name = BaseName::new(REAL_DISK, BaseFormat::Raw);
    let mut options = File::options();
    let options = options.read(true).write(true).create(true).truncate(true);
    let file = options.open(&layer).unwrap();
    let created = Qcow2::create_linked(file, &name, Box::new(base), DEVICE_CLUSTER_BITS);
    created.unwrap().flush().unwrap();

    let size = SIZE.to_string();
    let options = ["--firmware", &firmware, "--stop-clock"];
    let options = [&options[..], &["--real-disk", &size, "--save-to", &state]].concat();
    let hand_over = |manager: &mut Manager| {
        for (part, path) in [(Part::RealDiskLayer, &layer), (Part::RealDisk, &disk)] {
            let mut options = File::options();
            let options = options.read(true).write(part == Part::RealDiskLayer);
            let file = options.open(path).unwrap();
            let request = Request::HandOver { part };
            assert_eq!(manager.request_with(request, &file), Answer::Done);
        }
    };
    let start = |options: &[&str]| {
        let mut manager = Manager::start(options);
        let answer = manager.request(Request::Status);
        assert!(matches!(answer, Answer::Error { kind, .. } if kind == ErrorKind::NotNow));
        hand_over(&mut manager);
        manager
    };
    let mut manager = start(&options);
    manager.wait_for(|event| matches!(event, Event::Ready { .. }));
    let file = File::open(&disk).unwrap();
    let request = Request::HandOver {
        part: Part::RealDisk,
    };
    let answer = manager.request_with(request, &file);
    assert!(matches!(answer, Answer::Error { kind, .. } if kind == ErrorKind::NotNow));
    manager.expect_done(Request::Pause);
    // It was pulled out and is back, or another one.
    let other = folder.file("other");
    fs::write(&other, vec![8; SIZE as usize]).unwrap();
    for (path, expected) in [
        (&disk, None),
        (&other, Some(ErrorKind::Invalid)),
        (&disk, None),
    ] {
        let request = Request::HandOver {
            part: Part::RealDisk,
        };
        let answer = manager.request_with(request, &File::open(path).unwrap());
        let kind = match answer {
            Answer::Error { kind, .. } => Some(kind),
            _ => None,
        };
        assert_eq!(kind, expected);
    }
    manager.expect_done(Request::Resume);
    manager.expect_done(Request::Pause);
    let path = state.clone();
    manager.expect_done(Request::Save { path });
    manager.expect_done(Request::Quit { discard: false });
    drop(manager);
    // Nobody could write there from a sandbox.
    assert!(!Path::new(&format!("{layer}.saved")).exists());

    let restored = [&options[..], &["--restore", &state]].concat();
    let mut manager = start(&restored);
    manager.wait_for(|event| {
        let paused = MachineState::Paused;
        matches!(event, Event::Ready { state, .. } if *state == paused)
    });
    manager.expect_done(Request::GoOnWithoutRealDisk);
    manager.expect_done(Request::Resume);
    manager.expect_done(Request::Quit { discard: true });
    drop(manager);

    // Another computer used the disk.
    let mut file = File::options().write(true).open(&disk).unwrap();
    file.seek(SeekFrom::Start(1026)).unwrap();
    file.write_all(&[8]).unwrap();
    let mut manager = start(&restored);
    let failed = manager.wait_for(|event| matches!(event, Event::Failed { .. }));
    assert!(format!("{failed:?}").contains("the real disk is not as it was"));

    // The manager goes away first.
    let mut manager = Manager::start(&options);
    manager.input = None;
    let failed = manager.wait_for(|event| matches!(event, Event::Failed { .. }));
    assert!(format!("{failed:?}").contains("nobody handed over"));
}

/// A small volume in this folder, until it goes away
#[cfg(target_os = "macos")]
struct Volume(String);

#[cfg(target_os = "macos")]
impl Volume {
    fn new(folder: &Folder) -> Self {
        let run = |arguments: &[&str]| {
            let output = Command::new("hdiutil").args(arguments).output().unwrap();
            assert!(output.status.success(), "{output:?}");
        };
        let [image, volume] = ["small.dmg", "volume"].map(|name| folder.file(name));
        let kind = ["-size", "8m", "-fs", "HFS+", "-layout", "NONE"];
        run(&[&["create", "-volname", "vBlub test"], &kind[..], &[&image]].concat());
        run(&["attach", &image, "-nobrowse", "-mountpoint", &volume]);
        Self(volume)
    }
}

#[cfg(target_os = "macos")]
impl Drop for Volume {
    fn drop(&mut self) {
        let mut command = Command::new("hdiutil");
        _ = command.args(["detach", "-force", &self.0]).output();
    }
}

#[cfg(target_os = "macos")]
#[test]
fn full_volumes_pause_the_machine() {
    let folder = Folder::new();
    let volume = Volume::new(&folder);
    pause_on_full_volume(&volume.0);
}

/// Everybody may mount a volume in a space of their own, except where the system does
/// not allow that either.
#[cfg(target_os = "linux")]
#[test]
fn full_volumes_pause_the_machine() {
    const INSIDE: &str = "VBLUB_TEST_SMALL_VOLUME";
    if let Ok(volume) = std::env::var(INSIDE) {
        return pause_on_full_volume(&volume);
    }
    let folder = Folder::new();
    let mount = r#"mount -t tmpfs -o size=4m none "$0""#;
    let inside = |script: &str| {
        let mut command = Command::new("unshare");
        command.args(["-rm", "sh", "-c", script, folder.0.to_str().unwrap()]);
        command
    };
    if !inside(mount).status().is_ok_and(|status| status.success()) {
        eprintln!("skipped: no volume can be mounted here");
        return;
    }
    let mut again = inside(&format!(r#"{mount} && exec "$@""#));
    again.arg(std::env::current_exe().unwrap());
    again.args(["--exact", "full_volumes_pause_the_machine", "--nocapture"]);
    let status = again.env(INSIDE, &folder.0).status().unwrap();
    assert!(status.success());
}

/// `volume` is a small one.
#[cfg(unix)]
fn pause_on_full_volume(volume: &str) {
    let folder = Folder::new();
    let [firmware, state] = ["elf", "state"].map(|name| folder.file(name));
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let [disk, filler] = ["disk", "filler"].map(|name| format!("{volume}/{name}"));
    let file = File::create_new(&disk).unwrap();
    let mut image = Qcow2::create(file, 32 << 20, CLUSTER_BITS).unwrap();
    image.flush().unwrap();
    drop(image);
    let fill = || {
        let mut file = File::options().create(true).append(true).open(&filler);
        let file = file.as_mut().unwrap();
        for bytes in [1 << 16, 1 << 12, 512] {
            while file.write_all(&vec![1; bytes]).is_ok() {}
        }
    };
    let make_room = || fs::remove_file(&filler).unwrap();

    let options = ["--time", "host", "--firmware", &firmware];
    let options = [&options[..], &["--disk", &disk, "--save-to", &state]].concat();
    let mut manager = Manager::start_ready(&options, MachineState::Running);
    let done = |manager: &Manager| manager.output.replace('.', "");
    let mut written = 0;
    let write = |manager: &mut Manager, written: &mut usize| {
        manager.send_text("w");
        *written += 1;
        let expected = "w".repeat(*written);
        manager.wait_for_output(|text| text.replace('.', "") == expected);
    };
    write(&mut manager, &mut written);
    // Writes until there is no room. The volume can have some left for a while.
    let run_out = |manager: &mut Manager, written: &mut usize| {
        fill();
        for _ in 0..40 {
            manager.send_text("w");
            *written += 1;
            loop {
                let is_full = |event: &Event| matches!(event, Event::NoRoom { .. });
                if let Some(at) = manager.events.iter().position(is_full) {
                    let Event::NoRoom { message } = manager.events.remove(at) else {
                        unreachable!();
                    };
                    assert!(message.contains(&disk), "{message}");
                    assert!(message.contains("Make room"), "{message}");
                    assert_eq!(done(manager), "w".repeat(*written - 1));
                    return;
                }
                if done(manager).len() == *written {
                    break;
                }
                manager.receive().expect("the program ended");
            }
        }
        panic!("the volume is never full");
    };
    run_out(&mut manager, &mut written);
    let path = state.clone();
    let message = manager.expect_error(Request::Save { path }, ErrorKind::NotNow);
    assert!(message.contains(&disk), "{message}");
    let change = Request::ChangeDisc {
        path: None,
        is_handed_over: false,
    };
    manager.expect_error(change, ErrorKind::NotNow);
    // Still full
    manager.expect_done(Request::Resume);
    manager.wait_for(|event| matches!(event, Event::NoRoom { .. }));
    make_room();
    manager.expect_done(Request::Resume);
    // The guest only waited longer.
    let expected = "w".repeat(written);
    manager.wait_for_output(|text| text.replace('.', "") == expected);
    write(&mut manager, &mut written);
    manager.expect_done(Request::Pause);
    let path = state.clone();
    manager.expect_done(Request::Save { path });
    manager.expect_done(Request::Resume);

    // Nothing waits for room at the end.
    run_out(&mut manager, &mut written);
    manager.expect_done(Request::PowerOff);
    manager.quit(false);
    let check = |written: usize| {
        let image = Qcow2::open(File::open(&disk).unwrap(), Access::Read).unwrap();
        let mut image = image.without_base().unwrap();
        assert!(image.check().unwrap().is_sound());
        for n in 0..written as u64 {
            let mut sector = [0; 512];
            image.seek(SeekFrom::Start(n * 128 * 512)).unwrap();
            image.read_exact(&mut sector).unwrap();
            assert_eq!(sector, [b'w'; 512], "sector {n}");
        }
    };
    check(written - 1);

    make_room();
    let mut manager = Manager::start_ready(&options, MachineState::Running);
    run_out(&mut manager, &mut 0);
    // Whether it can still save itself depends on the room that is left.
    manager.close();
    check(written - 1);
}

/// Without its contents, the file is like a disk that was pulled out.
#[cfg(unix)]
#[test]
fn a_real_disk_comes_back() {
    use vblub_control::{Part, REAL_DISK};
    use vblub_disk::DEVICE_CLUSTER_BITS;

    const SIZE: usize = 1 << 20;
    let folder = Folder::new();
    let [firmware, disk, other, layer, state] =
        ["elf", "disk", "other", "layer", "state"].map(|name| folder.file(name));
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    fs::write(&disk, vec![b'k'; SIZE]).unwrap();
    fs::write(&other, vec![b'o'; SIZE]).unwrap();
    let base = Raw::open(File::open(&disk).unwrap(), Access::Read).unwrap();
    let name = BaseName::new(REAL_DISK, BaseFormat::Raw);
    let mut options = File::options();
    let options = options.read(true).write(true).create(true).truncate(true);
    let file = options.open(&layer).unwrap();
    let created = Qcow2::create_linked(file, &name, Box::new(base), DEVICE_CLUSTER_BITS);
    created.unwrap().flush().unwrap();

    let hand_over = |manager: &mut Manager, part, path: &str| {
        let mut options = File::options();
        let options = options.read(true).write(part == Part::RealDiskLayer);
        let file = options.open(path).unwrap();
        manager.request_with(Request::HandOver { part }, &file)
    };
    let size = SIZE.to_string();
    // Only with this, the drives have their own threads.
    let time = ["--time", "host"];
    let options = [&time[..], &["--firmware", &firmware, "--real-disk", &size]].concat();
    let mut manager = Manager::start(&options);
    let answer = hand_over(&mut manager, Part::RealDiskLayer, &layer);
    assert_eq!(answer, Answer::Done);
    let answer = hand_over(&mut manager, Part::RealDisk, &disk);
    assert_eq!(answer, Answer::Done);
    let read = |manager: &mut Manager| manager.send_text("d");
    // All letters from the disk until now
    let says = |manager: &mut Manager, letters: &str| {
        manager.wait_for_output(|text| text.replace('.', "") == letters);
    };
    let is_refused = |answer, expected| match answer {
        Answer::Error { kind, .. } => kind == expected,
        _ => false,
    };
    read(&mut manager);
    says(&mut manager, "k");

    let pull_out = |manager: &mut Manager| {
        fs::write(&disk, "").unwrap();
        read(manager);
        manager.wait_for(|event| matches!(event, Event::RealDiskGone));
    };
    pull_out(&mut manager);
    let path = state.clone();
    for request in [Request::Resume, Request::Reset, Request::Save { path }] {
        assert!(is_refused(manager.request(request), ErrorKind::NotNow));
    }
    let answer = hand_over(&mut manager, Part::RealDisk, &other);
    assert!(is_refused(answer, ErrorKind::Invalid));
    assert!(is_refused(
        manager.request(Request::Resume),
        ErrorKind::NotNow
    ));
    fs::write(&disk, vec![b'k'; SIZE]).unwrap();
    let answer = hand_over(&mut manager, Part::RealDisk, &disk);
    assert_eq!(answer, Answer::Done);
    manager.expect_done(Request::Resume);
    // The guest only waited longer.
    says(&mut manager, "kk");

    pull_out(&mut manager);
    manager.expect_done(Request::GoOnWithoutRealDisk);
    manager.expect_done(Request::Resume);
    says(&mut manager, "kke");
    read(&mut manager);
    says(&mut manager, "kkee");
    manager.quit(true);

    // Without threads for the drives, nobody could wait, so the guest gets the error.
    fs::write(&disk, vec![b'k'; SIZE]).unwrap();
    let mut manager = Manager::start(&options[time.len()..]);
    hand_over(&mut manager, Part::RealDiskLayer, &layer);
    hand_over(&mut manager, Part::RealDisk, &disk);
    read(&mut manager);
    says(&mut manager, "k");
    fs::write(&disk, "").unwrap();
    read(&mut manager);
    says(&mut manager, "ke");
    manager.quit(true);

    // Nothing waits for the disk at the end.
    for ends_alone in [false, true] {
        fs::write(&disk, vec![b'k'; SIZE]).unwrap();
        let options = [&options[..], &["--save-to", &state]].concat();
        let mut manager = Manager::start(&options);
        hand_over(&mut manager, Part::RealDiskLayer, &layer);
        hand_over(&mut manager, Part::RealDisk, &disk);
        manager.wait_for(|event| matches!(event, Event::Ready { .. }));
        pull_out(&mut manager);
        if ends_alone {
            manager.close();

            assert!(Path::new(&state).exists());
        } else {
            manager.expect_done(Request::PowerOff);
            manager.quit(false);
        }
    }
}

#[cfg(unix)]
#[test]
fn devices_come_and_go() {
    use std::os::{fd::OwnedFd, unix::net::UnixStream};
    use vblub_control::usb::Speed;

    let folder = Folder::new();
    let [firmware, state] = ["elf", "state"].map(|name| folder.file(name));
    fs::write(&firmware, compile_busy().elf()).unwrap();
    let options = ["--firmware", &firmware, "--stop-clock"];
    let plug_in = |manager: &mut Manager, device| {
        let (here, there) = UnixStream::pair().unwrap();
        here.set_read_timeout(Some(PATIENCE)).unwrap();
        let request = Request::PlugIn {
            device,
            speed: Speed::High,
        };
        let file = File::from(OwnedFd::from(there));
        (here, manager.request_with(request, &file))
    };
    let is_closed = |mut way: UnixStream| way.read(&mut [0]).is_ok_and(|count| count == 0);
    let refused = |answer, expected| match answer {
        Answer::Error { kind, .. } => kind == expected,
        _ => false,
    };
    let is_out = |number| move |event: &Event| matches!(event, Event::PulledOut { device } if *device == number);

    let mut without = Manager::start_ready(&options, MachineState::Running);
    let (way, answer) = plug_in(&mut without, 1);
    assert!(refused(answer, ErrorKind::NotNow) && is_closed(way));
    without.expect_done(Request::Quit { discard: true });

    let options = [&options[..], &["--usb-ports"]].concat();
    let mut with = Manager::start_ready(&options, MachineState::Running);
    let (first, answer) = plug_in(&mut with, 1);
    assert_eq!(answer, Answer::Done);
    let (again, answer) = plug_in(&mut with, 1);
    assert!(refused(answer, ErrorKind::Invalid) && is_closed(again));
    let (second, answer) = plug_in(&mut with, 2);
    assert_eq!(answer, Answer::Done);
    let (third, answer) = plug_in(&mut with, 3);
    assert!(refused(answer, ErrorKind::NotNow) && is_closed(third));

    // The device goes away by itself, and its port is free again.
    drop(first);
    with.wait_for(is_out(1));
    let (third, answer) = plug_in(&mut with, 3);
    assert_eq!(answer, Answer::Done);
    with.expect_done(Request::PullOut { device: 2 });
    with.wait_for(is_out(2));
    assert!(is_closed(second));
    with.expect_done(Request::PullOut { device: 2 });

    // A saved machine has lost it, but this one keeps it.
    with.expect_done(Request::Pause);
    let path = state.clone();
    with.expect_done(Request::Save { path });
    with.expect_done(Request::Resume);
    with.expect_done(Request::PowerOff);
    with.wait_for(is_out(3));
    assert!(is_closed(third));
    let (late, answer) = plug_in(&mut with, 4);
    assert!(refused(answer, ErrorKind::NotNow) && is_closed(late));
    with.expect_done(Request::Quit { discard: false });

    let restore = [&options[..], &["--restore", &state]].concat();
    let mut again = Manager::start_ready(&restore, MachineState::Paused);
    let (way, answer) = plug_in(&mut again, 1);
    assert_eq!(answer, Answer::Done);
    // If the machine is gone, the device goes back.
    again.process.kill().unwrap();
    assert!(is_closed(way));
    // Without the ports, the guest would lose a controller that it uses.
    let restore: Vec<_> = restore
        .into_iter()
        .filter(|option| *option != "--usb-ports")
        .collect();
    let mut different = Manager::start(&restore);
    let event = different.wait_for(|_| true);
    assert!(matches!(event, Event::Failed { .. }), "{event:?}");
}

#[test]
fn problems_at_the_start_are_reported() {
    let folder = Folder::new();
    let [firmware, state] = ["elf", "state"].map(|name| folder.file(name));
    fs::write(&firmware, [0; 4]).unwrap();
    File::create(&state).unwrap().set_len(5000).unwrap();
    let missing = folder.file("missing");
    for (arguments, part) in [
        (vec!["--firmware", &missing], "cannot read"),
        (
            vec!["--firmware", &firmware, "--restore", &missing],
            "cannot read",
        ),
        (
            vec!["--firmware", &firmware, "--restore", &state],
            "does not contain a saved machine",
        ),
    ] {
        let mut manager = Manager::start(&arguments);
        let event = manager.wait_for(|_| true);
        let Event::Failed { message } = event else {
            panic!("{event:?}");
        };
        assert!(message.contains(part), "{message}");
        assert!(!manager.wait_for_exit().success());
    }
}

/// A ROM of a Radeon with nothing but its header
#[cfg(target_os = "linux")]
fn write_rom(path: &str, device: u16) {
    let mut rom = vec![0; 0x2_0000];
    rom[..2].copy_from_slice(&[0x55, 0xaa]);
    rom[0x18..0x24].copy_from_slice(b"\x1c\0\0\0PCIR\x02\x10\0\0");
    rom[0x22..0x24].copy_from_slice(&device.to_le_bytes());
    fs::write(path, rom).unwrap();
}

/// A machine from elsewhere can name any file as the ROM of its card, without a question.
#[cfg(target_os = "linux")]
#[test]
fn files_without_an_end_are_no_roms() {
    let folder = Folder::new();
    let good = folder.file("elf");
    fs::write(&good, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let large = folder.file("large");
    // It has holes only.
    fs::File::create(&large).unwrap().set_len(17 << 20).unwrap();
    let pipe = folder.file("pipe");
    assert!(
        Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success()
    );
    let (rom, disc) = ("--gpu-rom", "--dvd");
    for (firmware, option, file, reason) in [
        (&good, rom, &*large, "is longer than"),
        (&good, rom, &pipe, "not an ordinary file"),
        (&good, rom, "/dev/zero", "not an ordinary file"),
        (&large, rom, &good, "is longer than"),
        (&pipe, rom, &good, "not an ordinary file"),
        (&good, disc, &pipe, "is a pipe"),
    ] {
        let mut command = Command::new(env!("CARGO_BIN_EXE_vblub"));
        command.args(["--no-window", "--memory", "1", "--firmware", firmware]);
        command.args([option, file]);
        let command = command.stdin(Stdio::null()).stderr(Stdio::piped());
        let mut process = command.spawn().unwrap();
        let start = Instant::now();
        while process.try_wait().unwrap().is_none() {
            if start.elapsed() > PATIENCE {
                process.kill().unwrap();
            }
            thread::sleep(Duration::from_millis(5));
        }
        let output = process.wait_with_output().unwrap();
        let text = String::from_utf8_lossy(&output.stderr);
        assert!(text.contains(reason), "{firmware} {file}: {text}");
    }
}

/// Nobody reads the log, so the window has to say it. Vulkan's own variable says which
/// drivers there are.
#[cfg(target_os = "linux")]
#[test]
fn a_radeon_without_3d_is_reported() {
    use vblub_control::{advice::may_be_sandbox, graphics};

    let folder = Folder::new();
    let firmware = folder.file("elf");
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let rom = folder.file("card.rom");
    let start_with = |option: &str, name: &str, value: &str| {
        let arguments = ["--firmware", &firmware, "--gpu-rom", &rom, option];
        let mut manager = Manager::start_with(&arguments, |command| {
            command.env(name, value);
            command.env_remove("VK_ICD_FILENAMES");
        });
        manager.wait_for(|event| matches!(event, Event::Ready { .. }));
        // All that it reports at the start comes before this answer.
        manager.expect_done(Request::Pause);
        let events = manager.events.iter().filter_map(|event| match event {
            Event::Error { message } => Some(message.clone()),
            _ => None,
        });
        let problems = events.collect::<Vec<_>>();
        manager.quit(true);
        problems
    };
    let start = |driver: &str| start_with("--sandbox", "VK_DRIVER_FILES", driver);
    // The 9000 and the 9700, which is left there for the rest
    for device in [0x4966, 0x4e44] {
        write_rom(&rom, device);
        // The window knows exactly these texts again.
        assert_eq!(start("/nowhere.json"), [graphics::MISSING]);
    }
    // Mesa's driver that draws with the processor
    let mesa = "/usr/share/vulkan/icd.d/lvp_icd.json";
    if Path::new(mesa).exists() {
        assert_eq!(start(mesa), [graphics::SLOW]);
    }

    // A library that is none. The machine says whether the sandbox can be the reason, but
    // not how to switch it off: each program that shows it has another way.
    let start = |option| {
        let problems = start_with(option, "VBLUB_VULKAN", &firmware);
        let [problem] = problems.try_into().unwrap();
        problem
    };
    let problem = start("--no-sandbox");
    assert!(problem.starts_with(graphics::BROKEN), "{problem}");
    assert_eq!(start("--sandbox"), may_be_sandbox(&problem));
}

/// The firmware does not use the keyboard, so nothing is typed for it.
#[test]
fn typing_waits_for_the_guest_and_ends_with_it() {
    let folder = Folder::new();
    let firmware = folder.file("elf");
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let mut manager = Manager::start(&["--firmware", &firmware]);
    let text = |count| Request::Type {
        strokes: vec![[2, 4]; count],
    };
    let refused = |answer| {
        let Answer::Error { kind, .. } = answer else {
            panic!("{answer:?}");
        };
        kind
    };
    let typed = |event: &Event| matches!(event, Event::Typed { .. });
    let a = |pressed| Request::Key { usage: 4, pressed };
    for end in [Request::StopTyping, a(true), Request::Reset, Request::Pause] {
        assert_eq!(manager.request(text(3)), Answer::Done);
        assert_eq!(refused(manager.request(text(1))), ErrorKind::NotNow);
        assert_eq!(manager.request(a(false)), Answer::Done);
        assert_eq!(manager.request(end), Answer::Done);
        assert_eq!(manager.wait_for(typed), Event::Typed { left: 3 });
    }
    assert_eq!(refused(manager.request(text(1))), ErrorKind::NotNow);
    assert_eq!(manager.request(Request::Resume), Answer::Done);
    let too_long = manager.request(text(MAX_STROKES + 1));
    assert_eq!(refused(too_long), ErrorKind::Invalid);
    assert_eq!(manager.request(text(0)), Answer::Done);
    assert_eq!(manager.wait_for(typed), Event::Typed { left: 0 });
    manager.close();
}

/// The program says whether the guest can write, also with its sandbox.
#[cfg(unix)]
#[test]
fn a_shared_folder_can_be_writable() {
    use std::os::unix::fs::PermissionsExt;
    let folder = Folder::new();
    let firmware = folder.file("elf");
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    // The folder of the tests can be in a hidden one, which nobody can share.
    let place = std::env::temp_dir().join(format!("vblub-writable-{}", std::process::id()));
    fs::create_dir(&place).unwrap();
    let share = place.to_str().unwrap();
    let common = ["--firmware", &firmware, "--share", share];
    let is_it = |event: &Event| matches!(event, Event::ShareWriting { .. });
    let kept = place.join(".vblub-kept");

    // Without the option, nobody speaks of it, and nothing is made there.
    let mut manager = Manager::start(&common);
    assert_eq!(manager.request(Request::EndShareWriting), Answer::Done);
    assert!(!manager.events.iter().any(is_it) && !kept.exists());
    manager.close();

    let options = [&common[..], &["--share-writable", "A Mac"]].concat();
    let mut manager = Manager::start(&options);
    let event = manager.wait_for(is_it);
    let is_tried = cfg!(target_os = "linux");
    let is_possible = is_tried && vblub_sandbox::can_change_below().is_ok();
    let Event::ShareWriting { problem } = event else {
        unreachable!();
    };
    assert_eq!(problem.is_none(), is_possible, "{problem:?}");
    for _ in 0..2 {
        assert_eq!(manager.request(Request::EndShareWriting), Answer::Done);
    }
    manager.close();

    // Others could read the old versions there.
    fs::create_dir_all(&kept).unwrap();
    fs::set_permissions(&kept, fs::Permissions::from_mode(0o755)).unwrap();
    let mut manager = Manager::start(&options);
    let Event::ShareWriting { problem } = manager.wait_for(is_it) else {
        unreachable!();
    };
    let expected = match (is_tried, is_possible) {
        (false, _) => "not tried",
        (true, false) => "sandbox",
        (true, true) => "others",
    };
    assert!(problem.unwrap().contains(expected));
    manager.close();
    fs::remove_dir_all(&place).unwrap();
}

/// Nobody ends the process with the only version of a file by accident.
#[cfg(target_os = "linux")]
#[test]
fn the_process_keeps_the_last_version() {
    use programs::held::{GUESTS, OWNERS, Place, forbid, wait_until};
    use vblub_control::ShareNotice;
    let run = |name: &str, end: &dyn Fn(Manager, &Place, &Path, Request)| {
        let folder = Folder::new();
        let Some(place) = Place::new(name) else {
            return;
        };
        let [spare, state] = ["spare", "state"].map(|name| folder.file(name));
        fs::create_dir(&spare).unwrap();
        forbid(spare.as_ref(), true);
        let options = [
            ["--firmware", place.firmware.to_str().unwrap()],
            ["--network", "isolated"],
            ["--share", place.shared.to_str().unwrap()],
            ["--share-writable", "A Mac"],
            ["--spare-folder", &spare],
            ["--save-to", &state],
        ];
        let (variable, value) = place.variable();
        let mut manager = Manager::start_with(&options.concat(), |command| {
            command.env(variable, value);
        });
        place.lose_version();
        manager.wait_for(|event| {
            let is_letter = |file: &str| file == "Letter";
            matches!(event, Event::ShareNotice(ShareNotice::Homeless { file, .. }) if is_letter(file))
        });
        // The guest heard that it could not save, and can only read from now on.
        manager.wait_for_output(|text| text.contains("saved ffff"));
        end(
            manager,
            &place,
            spare.as_ref(),
            Request::Save { path: state },
        );
        forbid(spare.as_ref(), false);
    };
    let copy_in = |spare: &Path| fs::read_to_string(spare.join("1 Letter"));

    run("refused", &|mut manager, place, spare, save| {
        let quit = Request::Quit { discard: true };
        manager.expect_done(Request::Pause);
        for request in [&quit, &save, &Request::PowerOff, &quit] {
            let files = manager.expect_error(request.clone(), ErrorKind::OnlyHere);
            assert_eq!(files, "Letter");
        }
        // Also an order that comes too late says why the process must not end.
        let past = Some(End::after(Duration::ZERO));
        match manager.request_until(past, Request::PowerOff) {
            Answer::Error {
                kind: ErrorKind::OnlyHere,
                message,
            } => assert_eq!(message, "Letter"),
            other => panic!("{other:?}"),
        }
        // A machine that is off is no exception, and one that goes on neither.
        assert_eq!(manager.state(), MachineState::Paused);
        manager.expect_done(Request::Resume);
        assert_eq!((copy_in(spare).ok(), place.letter()), (None, GUESTS.into()));
        // As soon as there is a place, nobody has to say anything.
        forbid(spare, false);
        manager.expect_done(Request::PowerOff);
        let is_copy = |event: &Event| matches!(event, Event::ShareNotice(ShareNotice::Copied { copy, .. }) if copy == "1 Letter");
        manager.wait_for(is_copy);
        assert_eq!(copy_in(spare).unwrap(), OWNERS);
        manager.quit(false);
    });
    run("back", &|mut manager, place, spare, save| {
        manager.expect_done(Request::Pause);
        manager.expect_error(save.clone(), ErrorKind::OnlyHere);
        place.forbid(false);
        manager.expect_done(save);
        assert_eq!(place.letter(), OWNERS);
        assert!(copy_in(spare).is_err());
        manager.quit(false);
    });
    run("given-up", &|mut manager, place, _, _| {
        manager.expect_error(Request::PowerOff, ErrorKind::OnlyHere);
        // It counts only for the next request, whatever that is.
        manager.expect_done(Request::GiveUpVersions);
        manager.expect_done(Request::EndShareWriting);
        manager.expect_error(Request::PowerOff, ErrorKind::OnlyHere);
        manager.expect_done(Request::GiveUpVersions);
        manager.expect_done(Request::PowerOff);
        manager.expect_error(Request::Quit { discard: false }, ErrorKind::OnlyHere);
        manager.expect_done(Request::GiveUpVersions);
        manager.quit(false);
        assert_eq!(place.letter(), GUESTS);
    });
    // The connection ends, so nobody can answer.
    run("alone", &|mut manager, _, spare, save| {
        let Request::Save { path: state } = save else {
            unreachable!();
        };
        manager.input = None;
        wait_until(|| Path::new(&state).exists());
        thread::sleep(Duration::from_millis(1500));
        assert!(manager.process.try_wait().unwrap().is_none());
        assert!(copy_in(spare).is_err());
        forbid(spare, false);
        assert!(manager.wait_for_exit().success());
        assert_eq!(copy_in(spare).unwrap(), OWNERS);
    });
}

#[test]
fn a_taken_port_is_only_a_notice() {
    let folder = Folder::new();
    let firmware = folder.file("elf");
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let taken = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let port = taken.local_addr().unwrap().port();
    let forward = format!("{port}:80");
    let common = ["--firmware", &firmware, "--forward", &forward];
    let mut manager = Manager::start(&[&common[..], &["--network", "nat"]].concat());
    let event = manager.wait_for(|event| matches!(event, Event::Error { .. }));
    let Event::Error { message } = event else {
        unreachable!();
    };
    assert!(message.contains(&format!("port {port} ")), "{message}");
    // It came after the event that the machine is ready.
    assert_eq!(manager.request(Request::Pause), Answer::Done);
    manager.close();
    // Neither is it a problem to be away from home. This must not open a port to
    // a real network, so it takes one that this computer is not in.
    let networks = home_networks().unwrap();
    let is_foreign = |own: &String| {
        let network: HomeNetwork = own.parse().unwrap();
        networks
            .iter()
            .all(|near| !network.contains(near.own) && near.network != network)
    };
    let mut candidates = (0..=255).map(|number| format!("10.{number}.254.0/30"));
    let foreign = candidates.find(is_foreign).unwrap();
    let nat = ["--network", "nat", "--forward", "50080:80"];
    let options = [&common[..2], &nat, &["--open-to", &foreign]].concat();
    let mut manager = Manager::start(&options);
    manager
        .wait_for(|event| matches!(event, Event::Error { message } if message.contains(&foreign)));
    // Closing them works in any state, and also if they are closed.
    let is_done = |manager: &mut Manager| {
        assert_eq!(manager.request(Request::CloseToHome), Answer::Done);
    };
    is_done(&mut manager);
    assert_eq!(manager.request(Request::Pause), Answer::Done);
    is_done(&mut manager);
    assert_eq!(manager.request(Request::PowerOff), Answer::Done);
    is_done(&mut manager);
    manager.close();
    let mut without_network = Manager::start(&common[..2]);
    is_done(&mut without_network);
    // Without speakers, there is nothing to mute.
    without_network.expect_error(Request::Mute { muted: true }, ErrorKind::NotNow);
    without_network.close();
    // Without the network, open to nothing that is forwarded, or to the internet
    let nat = ["--firmware", &firmware, "--network", "nat"];
    for wrong in [
        common.to_vec(),
        [&nat[..], &["--open-to", "192.168.1.0/24"]].concat(),
        [&nat[..], &common[2..], &["--open-to", "0.0.0.0/0"]].concat(),
    ] {
        assert!(!Manager::start(&wrong).wait_for_exit().success());
    }
}

#[test]
fn addresses_and_quality_of_the_network_are_checked() {
    let folder = Folder::new();
    let firmware = folder.file("elf");
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let start = |options: &str| {
        let options: Vec<_> = options.split(' ').collect();
        Manager::start(&[&["--firmware", &firmware], &options[..]].concat())
    };
    for right in [
        "--address 192.168.50.20 --quality modem",
        "--quality full --network none",
        "--network host",
        "--network host --reach 8080 --reach 80:8080 --forward 50081:80 --address 10.9.8.7",
        "--address 10.9.8.7 --router 10.9.8.1 --name-server 10.9.8.1 --name-server 10.9.8.2",
    ] {
        start(right).close();
    }
    for wrong in [
        "--address 8.8.8.8",
        "--address 192.168.50",
        "--router 192.168.50.1",
        "--address 10.9.8.7 --router 10.9.9.1",
        "--network none --address 192.168.50.20",
        "--network none --quality isdn",
        "--quality fast",
        // Ports of this computer only on purpose, and none that leads back
        "--reach 8080",
        "--network nat --reach 8080",
        "--network host --reach 0",
        "--network host --reach 8080:",
        "--network host --reach all",
        "--network host --reach 80:8080 --reach 80:8081",
        "--network host --reach 80:50081 --forward 50081:80",
        "--network host --forward 50081:80 --open-to 192.168.1.0/24",
    ] {
        assert!(!start(wrong).wait_for_exit().success(), "{wrong}");
    }
    // Only a notice, and only if there is a way out: this computer may be on the
    // way.
    if let Some(near) = home_networks().unwrap().first() {
        let [a, b, c, _] = near.own.octets();
        let own = format!("--address {a}.{b}.{c}.77 --router {a}.{b}.{c}.78");
        start(&own).close();
        let mut manager = start(&format!("--network nat {own}"));
        manager.wait_for(
            |event| matches!(event, Event::Error { message } if message.contains("same addresses")),
        );
        assert_eq!(manager.request(Request::Pause), Answer::Done);
        manager.close();
    }
}

#[test]
fn machines_meet_in_a_folder() {
    let folder = Folder::new();
    let [firmware, meeting] = ["elf", "meeting"].map(|name| folder.file(name));
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let start = |meeting: &str, number| {
        let mut manager = Manager::start(&[
            "--firmware",
            &firmware,
            "--network",
            "between",
            "--network-folder",
            meeting,
            "--network-number",
            number,
        ]);
        manager.wait_for(|event| matches!(event, Event::Ready { .. }));
        manager
    };
    let doors = || {
        let files = fs::read_dir(&meeting).unwrap();
        let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
        names.filter(|name| name.ends_with(".alive")).count()
    };
    let mut one = start(&meeting, "1");
    let mut two = start(&meeting, "2");
    assert_eq!(doors(), 2);
    one.close();
    two.close();

    // Where nobody can meet, the machine runs alone and says so.
    let mut manager = start(&firmware, "1");
    let event = manager.wait_for(|event| matches!(event, Event::Error { .. }));
    let Event::Error { message } = event else {
        unreachable!();
    };
    assert!(message.contains("alone in its network"), "{message}");
    manager.close();
    for arguments in [
        &["--network", "between"][..],
        &["--network-folder", &meeting, "--network-number", "1"],
        &["--network-number", "1"],
    ] {
        let mut manager = Manager::start(&[&["--firmware", &firmware], arguments].concat());
        assert!(!manager.wait_for_exit().success());
    }
}

#[test]
fn files_are_not_used_twice() {
    let folder = Folder::new();
    let [firmware, disk, disc, nvram, state] =
        ["elf", "disk", "disc", "nvram", "state"].map(|name| folder.file(name));
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    fs::write(&disk, pattern(51_200)).unwrap();
    fs::write(&disc, pattern(51_200)).unwrap();
    let common = ["--firmware", &firmware, "--dvd", &disc];
    let start = |arguments: &[&str]| Manager::start(&[&common, arguments].concat());
    let first = ["--disk", &disk, "--nvram", &nvram, "--save-to", &state];
    let is_ready = |event: &Event| matches!(event, Event::Ready { .. });
    let mut running = start(&first);
    running.wait_for(is_ready);
    for (name, path) in [
        ("--disk", &disk),
        ("--nvram", &nvram),
        ("--save-to", &state),
    ] {
        let mut second = start(&[name, path]);
        let event = second.wait_for(|_| true);
        let Event::Failed { message } = event else {
            panic!("{event:?}");
        };
        assert!(
            message.contains(path) && message.contains("in use"),
            "{message}"
        );
    }
    // Both read the disc.
    let mut second = start(&[]);
    second.wait_for(is_ready);
    // A killed process leaves no lock.
    drop(running);
    start(&first).wait_for(is_ready);
}

/// The clock that the firmware prints after "hello", from a machine that was
/// saved an hour ago
fn clock_after_an_hour(arguments: &[&str]) -> u32 {
    let folder = Folder::new();
    let [firmware, state] = ["elf", "state"].map(|name| folder.file(name));
    let program = compile_firmware("../machine/tests/guest/firmware.rs");
    fs::write(&firmware, program.elf()).unwrap();
    let mut manager = Manager::start_ready(&["--firmware", &firmware], MachineState::Running);
    manager.wait_for_output(|text| text.contains("QEMU\n"));
    manager.expect_done(Request::Pause);
    let path = state.clone();
    manager.expect_done(Request::Save { path });
    manager.quit(false);

    let mut saved = fs::read(&state).unwrap();
    let name = b"\"paused\":";
    let place = saved.windows(name.len()).position(|part| part == name);
    let place = place.unwrap() + name.len();
    let digits = &mut saved[place..place + 10];
    let paused: u64 = std::str::from_utf8(digits).unwrap().parse().unwrap();
    digits.copy_from_slice((paused - 3600).to_string().as_bytes());
    fs::write(&state, saved).unwrap();

    let options = ["--firmware", &firmware, "--restore", &state];
    let options = [&options[..], arguments].concat();
    let mut manager = Manager::start_ready(&options, MachineState::Paused);
    manager.expect_done(Request::Resume);
    if arguments.is_empty() {
        let event = manager.wait_for(|event| matches!(event, Event::StoodStill { .. }));
        let Event::StoodStill { seconds } = event else {
            unreachable!();
        };
        assert!((3600..4200).contains(&seconds), "{seconds}");
    }
    manager.clock()
}

#[test]
fn clock_goes_on_while_the_machine_is_saved() {
    let start = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs();
    let since_start = |clock: u32| clock.wrapping_sub((start + 2_082_844_800) as u32);
    let stopped = since_start(clock_after_an_hour(&["--stop-clock"]));
    assert!(stopped < 600, "{stopped}");
    let went_on = since_start(clock_after_an_hour(&[]));
    assert!((3600..4200).contains(&went_on), "{went_on}");
}

/// How many seconds the guest's clock is behind that of this computer, before
/// and after it was read, if the program could not run for 6 seconds
#[cfg(unix)]
fn behind_after_a_stop(arguments: &[&str]) -> [i64; 2] {
    const FROM_1904_TO_1970: i64 = 2_082_844_800;
    let folder = Folder::new();
    let firmware = folder.file("elf");
    let program = compile_firmware("../machine/tests/guest/firmware.rs");
    fs::write(&firmware, program.elf()).unwrap();
    let options = [&["--firmware", &firmware, "--time", "host"], arguments].concat();
    let mut manager = Manager::start_ready(&options, MachineState::Running);
    manager.wait_for_output(|text| text.contains("QEMU\n"));
    let id = manager.process.id().to_string();
    for (signal, seconds) in [("-STOP", 6), ("-CONT", 0)] {
        let status = Command::new("kill").args([signal, &id]).status();
        assert!(status.unwrap().success());
        thread::sleep(Duration::from_secs(seconds));
    }
    let now = || SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs() as i64;
    let before = now();
    let clock = i64::from(manager.clock());
    [before, now()].map(|time| time + FROM_1904_TO_1970 - clock)
}

#[cfg(unix)]
#[test]
fn clock_keeps_pace_with_this_computer() {
    let [before, after] = behind_after_a_stop(&[]);
    assert!(before <= 1 && after >= -1, "{before} {after}");
    let [_, after] = behind_after_a_stop(&["--stop-clock"]);
    assert!(after >= 5, "{after}");
}

/// Also if the machine had universal time when it was saved
#[cfg(unix)]
#[test]
fn clock_can_show_the_local_time() {
    let date = Command::new("date").arg("+%z").output().unwrap();
    // Like +0130
    let zone: i32 = String::from_utf8(date.stdout)
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    let ahead = (zone / 100 * 60 + zone % 100) * 60;
    let start = SystemTime::UNIX_EPOCH.elapsed().unwrap().as_secs();
    let clock = clock_after_an_hour(&["--clock", "local"]);
    let since_start = clock.wrapping_sub((start + 2_082_844_800) as u32) as i32;
    assert!(
        (3600..4200).contains(&(since_start - ahead)),
        "{since_start} with {ahead}"
    );
}

/// Wrong paths must not cost the guest its disk.
#[test]
fn own_files_are_never_replaced() {
    let folder = Folder::new();
    let [firmware, disk, disc, nvram, state] =
        ["elf", "disk", "disc", "nvram", "state"].map(|name| folder.file(name));
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    fs::write(&disk, pattern(51_200)).unwrap();
    fs::write(&disc, pattern(20_480)).unwrap();
    let contents = [&firmware, &disk, &disc].map(|path| fs::read(path).unwrap());
    let assert_unchanged = || {
        let now = [&firmware, &disk, &disc].map(|path| fs::read(path).unwrap());
        assert!(now == contents);
    };
    let common = ["--firmware", &firmware, "--disk", &disk, "--dvd", &disc];
    let dotted = folder.file("./disk");
    for option in ["--nvram", "--save-to"] {
        for path in [&disk, &dotted, &disc, &firmware] {
            let mut manager = Manager::start(&[&common[..], &[option, path]].concat());
            let event = manager.wait_for(|_| true);
            let Event::Failed { message } = event else {
                panic!("{event:?}");
            };
            assert!(message.contains("are the same file"), "{message}");
            assert!(!manager.wait_for_exit().success());
        }
    }
    assert_unchanged();
    // Refused before anything was written, also locks
    assert_eq!(fs::read_dir(&folder.0).unwrap().count(), 3);

    let options = [&common[..], &["--nvram", &nvram, "--save-to", &state]].concat();
    let mut manager = Manager::start_ready(&options, MachineState::Running);
    manager.wait_for(|event| matches!(event, Event::PictureSize { .. }));
    manager.expect_done(Request::Pause);
    let mut wrong = vec![dotted, folder.file("disk.saved"), folder.file("nvram.lock")];
    wrong.extend([&firmware, &disk, &disc, &nvram].map(String::from));
    if cfg!(any(windows, target_os = "macos")) {
        wrong.push(folder.file("DISK"));
    }
    #[cfg(unix)]
    {
        let link = folder.file("link");
        std::os::unix::fs::symlink(&disk, &link).unwrap();
        wrong.push(link);
        // The temporary file would be a link to the disk.
        std::os::unix::fs::symlink(&disk, folder.file("trap.new")).unwrap();
        wrong.push(folder.file("trap"));
    }
    for path in wrong {
        let requests = [
            Request::Save { path: path.clone() },
            Request::TakePicture { path },
        ];
        for request in requests {
            let message = manager.expect_error(request, ErrorKind::Failed);
            assert!(message.contains("would destroy"), "{message}");
        }
    }
    manager.expect_done(Request::Save {
        path: state.clone(),
    });
    manager.quit(false);
    // Not earlier: Windows does not let others read the disk while it is locked.
    // Whatever replaced a file would still be there.
    assert_unchanged();

    // The state it came from may be replaced by a newer one.
    let options = [&options[..], &["--restore", &state]].concat();
    let mut manager = Manager::start_ready(&options, MachineState::Paused);
    manager.expect_done(Request::Save { path: state });
    manager.quit(false);
}

#[test]
fn machines_are_locked_in_without_being_told() {
    let folder = Folder::new();
    let firmware = folder.file("elf");
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let mut manager = Manager::start(&["--firmware", &firmware]);
    let event = manager.wait_for(|event| matches!(event, Event::Ready { .. }));
    let Event::Ready { sandbox, .. } = event else {
        unreachable!();
    };
    // If a Linux is too old, the reason is another one.
    let is_off = sandbox.reason.as_deref() == Some("it was switched off");
    assert!(!is_off, "{sandbox:?}");
    if cfg!(windows) {
        assert_eq!(sandbox.protection, Protection::Part);
        assert!(sandbox.reason.unwrap().contains("still reach your files"));
    }
}

/// Processes of this machine that only play its sound
#[cfg(target_os = "linux")]
fn players(machine: u32) -> Vec<PathBuf> {
    let mut players = Vec::new();
    for process in fs::read_dir("/proc").unwrap() {
        let process = process.unwrap().path();
        let read = |name| fs::read(process.join(name)).unwrap_or_default();
        let status = String::from_utf8_lossy(&read("status")).into_owned();
        let is_child = status.contains(&format!("\nPPid:\t{machine}\n"));
        if is_child && read("cmdline").ends_with(b"\0--only-play-sound\0") {
            players.push(process);
        }
    }
    players
}

/// ALSA opens a pipe here that nobody reads, which takes forever. PipeWire does the same
/// to its programs while a part of it is missing.
#[test]
#[cfg(target_os = "linux")]
fn machines_start_if_the_sound_system_does_not_answer() {
    let folder = Folder::new();
    let [firmware, settings, pipe] = ["elf", "alsa.conf", "heard"].map(|name| folder.file(name));
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    let devices = format!(
        "pcm.default {{ type file file \"{pipe}\" format raw slave.pcm nowhere }}\n\
         pcm.nowhere.type null\n"
    );
    fs::write(&settings, devices).unwrap();
    let is_told = |event: &Event, reason: &str| match event {
        Event::Error { message } => {
            let reason_there = message.strip_prefix("the guest is not heard: ");
            assert!(reason_there.unwrap().starts_with(reason), "{message}");
            // The process that plays is not in it.
            assert!(!message.contains("sandbox"), "{message}");
            true
        }
        _ => false,
    };
    for option in ["--sandbox", "--no-sandbox"] {
        let options = ["--firmware", &firmware, "--sound", "speakers", option];
        let start = |settings: &str| {
            let mut manager = Manager::start_with(&options, |command| {
                command.env("ALSA_CONFIG_PATH", settings);
            });
            manager.wait_for(|event| matches!(event, Event::Ready { .. }));
            assert_eq!(manager.state(), MachineState::Running);
            manager
        };
        // One without any device says so.
        let mut manager = start("/dev/null");
        manager.wait_for(|event| is_told(event, "this computer has no speakers that work. "));
        manager.quit(true);

        let mut manager = start(&settings);
        let players = players(manager.process.id());
        assert_eq!(players.len(), 1, "{option}");
        // Once is enough for the time that this takes.
        if option == "--no-sandbox" {
            let reason = "the sound system of this computer does not answer";
            manager.wait_for(|event| is_told(event, reason));
        }
        manager.quit(true);
        let start = Instant::now();
        while players[0].exists() {
            assert!(start.elapsed() < PATIENCE, "the other process stays");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Another process plays, because no machine in the sandbox reaches the speakers. Nobody hears this test: ALSA knows no device here, and writes into a pipe.
#[test]
#[cfg(target_os = "linux")]
fn machines_are_heard_with_and_without_the_sandbox() {
    let folder = Folder::new();
    let [firmware, settings, pipe] = ["elf", "alsa.conf", "heard"].map(|name| folder.file(name));
    fs::write(&firmware, compile_firmware("tests/guest/screen.rs").elf()).unwrap();
    let made = Command::new("mkfifo").arg(&pipe).status().unwrap();
    assert!(made.success());
    let devices = format!(
        "pcm.default {{ type plug slave {{ pcm written format S16_LE channels 2 }} }}\n\
         pcm.written {{ type file file \"{pipe}\" format raw slave.pcm nowhere }}\n\
         pcm.nowhere.type null\n"
    );
    fs::write(&settings, devices).unwrap();
    // For writing, too, so that it never ends
    let mut heard = File::options().read(true).write(true).open(&pipe).unwrap();
    let (sender, sounds) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = [0; 1 << 16];
        loop {
            heard.read_exact(&mut bytes).unwrap();
            let (frames, _) = bytes.as_chunks::<4>();
            let is_heard = frames.contains(&[0, 0x20, 0, 0xe0]);
            // Everything else is silence, or leads from it to the sound.
            if sender.send(is_heard).is_err() {
                return;
            }
        }
    });
    let hear = || {
        // What came before is old.
        while sounds.try_recv().is_ok() {}
        let start = Instant::now();
        while !sounds.recv_timeout(PATIENCE).expect("the speakers run") {
            assert!(start.elapsed() < PATIENCE, "nothing is heard");
        }
    };
    let hear_nothing = || {
        let (start, mut last) = (Instant::now(), Instant::now());
        while last.elapsed() < Duration::from_millis(500) {
            if sounds.recv_timeout(PATIENCE).expect("the speakers run") {
                last = Instant::now();
            }
            assert!(start.elapsed() < PATIENCE, "it is still heard");
        }
    };
    for option in ["--sandbox", "--no-sandbox"] {
        let options = ["--firmware", &firmware, "--sound", "speakers", option];
        let mut manager = Manager::start_with(&options, |command| {
            command.env("ALSA_CONFIG_PATH", &settings);
        });
        let event = manager.wait_for(|event| matches!(event, Event::Ready { .. }));
        let Event::Ready { sandbox, .. } = event else {
            unreachable!();
        };
        println!("{sandbox:?}");
        let players = players(manager.process.id());
        assert_eq!(players.len(), 1, "{option}");
        manager.send_text("p");
        hear();
        manager.expect_done(Request::Mute { muted: true });
        hear_nothing();
        manager.expect_done(Request::Mute { muted: false });
        hear();
        // However it ends, the other one goes, too.
        manager.process.kill().unwrap();
        manager.wait_for_exit();
        let start = Instant::now();
        while players.iter().any(|player| player.exists()) {
            assert!(start.elapsed() < PATIENCE, "the other process stays");
            thread::sleep(Duration::from_millis(5));
        }
    }
}

/// Reads what a machine without another program sends to its serial port, until the end
/// of the text of the guest.
#[cfg(target_os = "linux")]
fn serial_text(mut command: Command) -> Vec<u8> {
    let command = command.stdin(Stdio::piped()).stdout(Stdio::piped());
    let mut process = command.stderr(Stdio::null()).spawn().unwrap();
    let mut output = process.stdout.take().unwrap();
    let (mut text, mut byte) = (vec![], [0]);
    while !text.ends_with(b"end") && output.read(&mut byte).unwrap() == 1 {
        text.push(byte[0]);
    }
    process.kill().unwrap();
    process.wait().unwrap();
    text
}

#[cfg(target_os = "linux")]
#[test]
fn guests_do_not_control_the_terminal() {
    let folder = Folder::new();
    let firmware = folder.file("elf");
    fs::write(&firmware, compile_firmware("tests/guest/terminal.rs").elf()).unwrap();
    let words = [env!("CARGO_BIN_EXE_vblub"), "--no-window", "--memory", "1"];
    let words = [&words[..], &["--firmware", &firmware]].concat();
    let raw = b"one\x1b]0;title\x07\x1b[31mtwo\x1b[2J\xc2\x9b2Jthree \xc3\xbc \xff\nend";

    // Programs that read it get everything.
    let mut command = Command::new(words[0]);
    command.args(&words[1..]);
    assert_eq!(serial_text(command), raw);

    // `script` has a terminal for it, which writes the ends of lines in its own way.
    let number = folder.file("number");
    let on_terminal = |more: &str| {
        let line = words.iter().map(|word| format!("'{word}'"));
        let line = line.collect::<Vec<_>>().join(" ");
        let line = format!("echo $$ > '{number}'; exec {line}{more}");
        let mut command = Command::new("script");
        command.args(["--quiet", "--return", "--command", &line, "/dev/null"]);
        let text = serial_text(command);
        // Ending `script` does not end the machine if hanging up is ignored, as below `nohup`.
        let machine = fs::read_to_string(&number).unwrap();
        _ = Command::new("kill")
            .args(["-KILL", machine.trim()])
            .status();
        String::from_utf8_lossy(&text).replace("\r\n", "\n")
    };
    if Command::new("script").arg("--version").output().is_err() {
        eprintln!("skipped, because there is no program `script`");
        return;
    }
    let harmless = "one0;titletwo2Jthree \u{fc} \u{fffd}\nend";
    assert_eq!(on_terminal(""), harmless);
    // Whoever wants it gets it there, too.
    let raw = String::from_utf8_lossy(raw);
    assert_eq!(on_terminal(" --raw-serial"), raw);
}
