//! `--control`: a manager controls the machine through the standard input and
//! output. The crate `vblub-control` describes the messages.
//!
//! Three threads share the work: one reads requests, this one runs the machine
//! and answers, and one watches the picture.

use crate::{
    DISC_DRIVE, DISC_PLACE, ShareWriting, check_image,
    clock::Clock,
    describe,
    naps::{Naps, Time},
    open_image,
    own_files::{OwnFiles, Target},
    real_disk::Way,
    room::Room,
    saved::{self, Image},
    screen::{self, Screen},
    speakers::{self, Mute, SoundAnswer, TIME_TO_ANSWER},
    usage::Meter,
    usb_way::{self, PluggedIn},
};
use std::{
    collections::{BTreeSet, VecDeque},
    ffi::OsString,
    fs::File,
    io::{self, Write},
    sync::{
        Arc, Mutex, PoisonError,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use vblub_control::{
    Answer, End, ErrorKind, Event, Line, MAX_NAMED, MAX_STROKES, MachineMessage, MachineState,
    PROTOCOL, Part, Request, RequestMessage, Sandbox, ShareNotice, Stroke, advice::name_way,
    bytes_to_text, orders::HandedOver, parse_request, read_line, text_to_bytes, to_line,
    usb::Speed,
};
use vblub_machine::{Board, Drive, Event as GuestEvent, Keyboard, Machine, PadState, Port};
use vblub_net::SharedNat;
use vblub_share::disk::{Notice, WritingEnd};

const PROGRAM: &str = env!("CARGO_PKG_VERSION");
/// Lines that wait for the machine. More of them wait in the pipe.
const MAX_WAITING: usize = 64;
/// How often the settings memory is written if it changes
const TIME_PER_SAVE: Duration = Duration::from_secs(1);

/// Where all threads write their messages, one line at a time
#[derive(Clone)]
pub struct Output(Arc<Shared>);

struct Shared {
    to: Mutex<Box<dyn Write + Send>>,
    /// Nobody reads any more.
    is_closed: AtomicBool,
}

impl Output {
    pub fn new(to: impl Write + Send + 'static) -> Self {
        Self(Arc::new(Shared {
            to: Mutex::new(Box::new(to)),
            is_closed: AtomicBool::new(false),
        }))
    }

    pub fn write(&self, message: &MachineMessage) {
        let mut to = self.0.to.lock().unwrap_or_else(PoisonError::into_inner);
        let result = to_line(message).and_then(|line| {
            to.write_all(&line)?;
            to.flush()
        });
        if result.is_err() {
            self.0.is_closed.store(true, Ordering::Relaxed);
        }
    }

    pub fn answer(&self, id: u64, answer: Answer) {
        let id = Some(id);
        self.write(&MachineMessage::Answer { id, answer });
    }

    pub fn event(&self, event: Event) {
        self.write(&MachineMessage::Event(event));
    }

    fn is_closed(&self) -> bool {
        self.0.is_closed.load(Ordering::Relaxed)
    }
}

/// Reads lines on a thread of its own, because reading waits for them. The
/// channel closes when the input ends.
fn read_lines(mut from: impl io::BufRead + Send + 'static) -> Receiver<Line> {
    let (sender, receiver) = mpsc::sync_channel(MAX_WAITING);
    thread::spawn(move || {
        while let Ok(line @ (Line::Complete(_) | Line::TooLong)) = read_line(&mut from) {
            if sender.send(line).is_err() {
                break;
            }
        }
    });
    receiver
}

/// The file with the settings memory
struct Settings {
    path: String,
    last_write: Instant,
    /// Writing failed the last time.
    failed: bool,
}

impl Settings {
    /// Writes the settings memory if it changed.
    fn write(&mut self, board: &Board) -> Result<(), String> {
        self.last_write = Instant::now();
        let contents = match board.take_changed_nvram() {
            None if !self.failed => return Ok(()),
            contents => contents.unwrap_or_else(|| board.nvram()),
        };
        let result = saved::replace(&self.path, |file| file.write_all(&contents));
        self.failed = result.is_err();
        result
    }
}

/// What happens after a request
enum Next {
    Continue,
    Quit,
}

struct Controlled {
    machine: Machine,
    naps: Naps,
    images: Vec<Image>,
    own_files: OwnFiles,
    nat: Option<SharedNat>,
    writing_end: Option<WritingEnd>,
    /// The person does not need the versions that only this process has, if the next request
    /// ends it.
    gives_up_versions: bool,
    mute: Option<Mute>,
    handed_over: HandedOver,
    real_disk: Option<Way>,
    room: Room,
    meter: Meter,
    memory: u32,
    settings: Option<Settings>,
    state: MachineState,
    /// The guest is as it was when it was saved.
    is_saved: bool,
    /// When the machine stopped to run
    paused: SystemTime,
    clock: Clock,
    /// The guest's clock goes on while the machine is paused.
    clock_goes_on: bool,
    screen: Screen,
    output: Output,
    /// Devices of this computer
    plugged_in: Vec<PluggedIn>,
    /// Keys that are still to be typed
    typing: VecDeque<Stroke>,
}

/// How to run a machine that is ready
pub struct Setup {
    pub machine: Machine,
    pub images: Vec<Image>,
    pub own_files: OwnFiles,
    /// The network of the machine, if it leads to the internet
    pub nat: Option<SharedNat>,
    /// If the guest should be able to change the shared folder
    pub writing: Option<ShareWriting>,
    /// For the speakers, if the machine uses them
    pub mute: Option<Mute>,
    /// From the process that plays, if there is one
    pub sound_answer: Option<SoundAnswer>,
    /// Files that come with requests
    pub handed_over: HandedOver,
    /// To its real disk, if it has one
    pub real_disk: Option<Way>,
    /// For all images that the guest writes
    pub room: Room,
    pub sandbox: Sandbox,
    /// Watches the drives and the network
    pub meter: Meter,
    /// What does not work, although the machine does
    pub problems: Vec<String>,
    /// Megabytes of RAM
    pub memory: u32,
    /// The file with the settings memory
    pub nvram: Option<String>,
    /// Where the machine saves itself if the manager goes away
    pub save_to: Option<String>,
    /// When the machine stopped to run, if it was restored from a file
    pub paused: Option<SystemTime>,
    pub clock: Clock,
    /// The guest's clock goes on while the machine is paused.
    pub clock_goes_on: bool,
    pub time: Time,
}

/// Runs the machine until the manager ends that, or goes away.
pub fn run(
    setup: Setup,
    input: impl io::BufRead + Send + 'static,
    output: Output,
) -> Result<(), String> {
    let is_restored = setup.paused.is_some();
    let state = if is_restored {
        MachineState::Paused
    } else {
        MachineState::Running
    };
    if !is_restored {
        saved::forget_states(&setup.images).inspect_err(|message| {
            let message = message.clone();
            output.event(Event::Failed { message });
        })?;
    }
    output.event(Event::Ready {
        protocol: PROTOCOL,
        program: PROGRAM.into(),
        state,
        sandbox: setup.sandbox,
    });
    let problems = output.clone();
    let tell = move |message: String| {
        // Whoever shows it to people names a way of its own.
        let here = name_way(&message, Some("with --no-sandbox"));
        eprintln!("vblub: {here}");
        problems.event(Event::Error { message });
    };
    setup.problems.into_iter().for_each(&tell);
    if let Some(answer) = setup.sound_answer {
        speakers::wait_for_answer(answer, TIME_TO_ANSWER, move |reason| {
            tell(format!("the guest is not heard: {reason}"));
        });
    }
    let writing_end = setup.writing.and_then(|writing| {
        let problem = writing.problem;
        output.event(Event::ShareWriting { problem });
        let (notices, output) = (writing.notices, output.clone());
        thread::spawn(move || {
            for told in notices {
                let notice = told.notice.clone();
                if let Notice::Homeless { is_full, .. } = notice {
                    let why = if is_full {
                        NO_ROOM_FOR_OLD
                    } else {
                        NO_PLACE_FOR_OLD
                    };
                    let problem = Some(why.into());
                    output.event(Event::ShareWriting { problem });
                }
                output.event(Event::ShareNotice(share_notice(notice)));
            }
        });
        writing.end
    });
    let screen = Screen::watch(
        setup.machine.board.clone(),
        output.clone(),
        setup.meter.screen(),
    );
    screen.set_moving(state == MachineState::Running);
    let mut controlled = Controlled {
        machine: setup.machine,
        naps: Naps::new(setup.time),
        images: setup.images,
        own_files: setup.own_files,
        nat: setup.nat,
        writing_end,
        gives_up_versions: false,
        mute: setup.mute,
        handed_over: setup.handed_over,
        real_disk: setup.real_disk,
        room: setup.room,
        meter: setup.meter,
        memory: setup.memory,
        settings: setup.nvram.map(|path| Settings {
            path,
            last_write: Instant::now(),
            failed: false,
        }),
        state,
        is_saved: is_restored,
        paused: setup.paused.unwrap_or_else(SystemTime::now),
        clock: setup.clock,
        clock_goes_on: setup.clock_goes_on,
        screen,
        output,
        plugged_in: Vec::new(),
        typing: VecDeque::new(),
    };
    // Setting it up does not count.
    controlled.meter.restart();
    let lines = read_lines(input);
    loop {
        match controlled.run_until_request(&lines) {
            Some(line) => match controlled.answer(&line) {
                Next::Continue => {}
                Next::Quit => return Ok(()),
            },
            None => return controlled.finish_alone(setup.save_to.as_deref()),
        }
    }
}

/// Waits for a line, but not longer than the machine may stand still.
fn wait_for_line(lines: &Receiver<Line>, time: Duration) -> Result<Line, RecvTimeoutError> {
    // Windows ends such waits up to 16 ms late, or 1 ms with `timers::be_exact`. Only
    // `sleep` is more exact there. It is short, so a line does not wait long.
    if cfg!(windows) && !time.is_zero() {
        thread::sleep(time);
        return lines.recv_timeout(Duration::ZERO);
    }
    lines.recv_timeout(time)
}

/// Tests cannot make a disk slow. So writing everything takes as long as the file exists
/// that they name, with this ending; see `stop_for_trial` of the shared folder.
fn be_slow_for_trial() {
    #[cfg(debug_assertions)]
    if let Some(mut file) = std::env::var_os("VBLUB_TRIAL_STOP") {
        file.push("-end");
        while std::path::Path::new(&file).exists() {
            thread::sleep(Duration::from_millis(1));
        }
    }
}

/// Why the guest cannot write any more, although it could
const NO_ROOM_FOR_OLD: &str = "the disk was full when it saved, so a version of yours had no place";
const NO_PLACE_FOR_OLD: &str = "a version of yours could not be written again when it saved";

fn refuse_to_lose(files: &BTreeSet<String>) -> Result<(), (ErrorKind, String)> {
    if files.is_empty() {
        return Ok(());
    }
    let mut lines: Vec<_> = files.iter().take(MAX_NAMED).cloned().collect();
    if files.len() > MAX_NAMED {
        lines.push(format!("/{}", files.len() - MAX_NAMED));
    }
    Err((ErrorKind::OnlyHere, lines.join("\n")))
}

fn share_notice(notice: Notice) -> ShareNotice {
    let text = |name: OsString| name.to_string_lossy().into_owned();
    match notice {
        Notice::Beside { file, guests } => ShareNotice::Beside {
            file: text(file),
            guests: text(guests),
        },
        Notice::OnlyKept { file } => ShareNotice::OnlyKept { file: text(file) },
        Notice::KeptMoved { file } => ShareNotice::KeptMoved { file: text(file) },
        Notice::OldChanged { kept } => ShareNotice::OldChanged {
            kept: text(kept.into()),
        },
        Notice::Returning { file } => ShareNotice::Returning { file: text(file) },
        Notice::Returned { file } => ShareNotice::Returned { file: text(file) },
        Notice::Homeless { file, is_full } => ShareNotice::Homeless {
            file: text(file),
            is_full,
        },
        Notice::Copied { file, copy } => ShareNotice::Copied {
            file: text(file),
            copy: text(copy),
        },
        Notice::CameBack { file, .. } => ShareNotice::CameBack { file: text(file) },
    }
}

impl Controlled {
    /// Runs the machine, if it is on, until there is a line. Returns None if
    /// there will not be any more.
    fn run_until_request(&mut self, lines: &Receiver<Line>) -> Option<Line> {
        loop {
            if self.output.is_closed() {
                return None;
            }
            if self.state != MachineState::Running {
                return lines.recv().ok();
            }
            let mut wait = self.naps.wait(&self.machine, Instant::now());
            if self.machine.wait_for_drives(wait) {
                wait = Duration::ZERO;
            }
            match wait_for_line(lines, wait) {
                Ok(line) => return Some(line),
                Err(RecvTimeoutError::Disconnected) => return None,
                Err(RecvTimeoutError::Timeout) => {}
            }
            self.naps.finish(&mut self.machine, Instant::now());
            self.clock.keep_pace(&self.machine);
            self.type_next();
            self.pull_out(PluggedIn::is_gone);
            if self.is_disk_missing() {
                // Its drive is busy until then.
                self.set_state(MachineState::Paused);
                self.output.event(Event::RealDiskGone);
                continue;
            }
            if let Some(message) = self.room.problem() {
                // Its drive is busy until then, too.
                eprintln!("vblub: {message}");
                self.set_state(MachineState::Paused);
                self.output.event(Event::NoRoom { message });
                continue;
            }
            self.run_machine();
        }
    }

    fn run_machine(&mut self) {
        let mut events = Vec::new();
        let start = Instant::now();
        let result = self
            .machine
            .run(self.naps.share(), |pc, event| events.push((pc, event)));
        self.meter.add_work(start);
        if let Some(usage) = self.meter.report(&mut self.naps) {
            self.output.event(Event::Usage(usage));
        }
        self.send_serial_output();
        let mut restart = false;
        for (pc, event) in events {
            let message = describe(pc, event);
            eprintln!("[{message}]");
            match event {
                GuestEvent::PowerOff => {
                    self.set_state(MachineState::Off);
                    self.write_everything();
                    self.output.event(Event::PoweredOff);
                }
                GuestEvent::Restart => restart = true,
                GuestEvent::ImageFailure => self.output.event(Event::Error { message }),
                _ => self.output.event(Event::UnknownHardware { message }),
            }
        }
        // What the processor does after switching itself off does not count.
        if let Err(stop) = result
            && self.state == MachineState::Running
        {
            let message = format!(
                "the processor stopped: machine check at address {:08x}",
                stop.address
            );
            eprintln!("vblub: {message}\n{:08x?}", self.machine.cpu);
            self.set_state(MachineState::Failed);
            self.write_everything();
            self.output.event(Event::Failed { message });
        } else if restart && self.state == MachineState::Running {
            self.stop_typing();
            self.machine.restart();
            self.output.event(Event::Restarted);
        }
        let is_time = |settings: &Settings| settings.last_write.elapsed() >= TIME_PER_SAVE;
        if self.settings.as_ref().is_some_and(is_time) {
            self.write_settings();
        }
    }

    /// Presses and releases the next key that is to be typed, if the guest took
    /// the last one.
    fn type_next(&mut self) {
        let Some([modifiers, usage]) = self.typing.front().copied() else {
            return;
        };
        let mut is_settled = false;
        self.machine.board.use_keyboard(|keyboard| {
            is_settled = keyboard.is_settled();
            if !is_settled {
                return;
            }
            let held = (0..8).filter(|bit| modifiers >> bit & 1 != 0);
            let held = held.map(|bit| 0xe0 + bit);
            held.clone().for_each(|key| keyboard.set_key(key, true));
            keyboard.set_key(usage, true);
            keyboard.set_key(usage, false);
            held.for_each(|key| keyboard.set_key(key, false));
        });
        if is_settled {
            self.typing.pop_front();
            if self.typing.is_empty() {
                self.output.event(Event::Typed { left: 0 });
            }
        }
    }

    fn stop_typing(&mut self) {
        let left = std::mem::take(&mut self.typing).len();
        if left != 0 {
            self.output.event(Event::Typed { left });
        }
    }

    fn send_serial_output(&self) {
        for (number, port) in (0..).zip([Port::A, Port::B]) {
            let bytes = self.machine.board.take_serial_output(port);
            // A character can need six bytes in JSON.
            for part in bytes.chunks(vblub_control::MAX_LINE / 8) {
                self.output.event(Event::Serial {
                    port: number,
                    text: bytes_to_text(part),
                });
            }
        }
    }

    fn set_state(&mut self, state: MachineState) {
        if self.state == MachineState::Running {
            self.clock.stop(&self.machine);
            self.paused = SystemTime::now();
            self.stop_typing();
        }
        self.state = state;
        if !self.is_on() {
            self.pull_out(|_| true);
        }
        self.is_saved = false;
        self.meter.restart();
        self.naps.restart();
        self.screen.set_moving(state == MachineState::Running);
    }

    fn is_disk_missing(&self) -> bool {
        self.real_disk.as_ref().is_some_and(Way::is_missing)
    }

    /// Lets the drives finish what they do. Refuses if one of them waits for a person,
    /// because then this would wait, too.
    fn finish_drives(&self) -> Result<(), (ErrorKind, String)> {
        const TIME_PER_LOOK: Duration = Duration::from_millis(5);
        while !self.machine.finish_drives(TIME_PER_LOOK) {
            if self.is_disk_missing() {
                let message = "the real disk of the machine is missing";
                return Err((ErrorKind::NotNow, message.into()));
            }
            if let Some(message) = self.room.problem() {
                return Err((ErrorKind::NotNow, message));
            }
        }
        Ok(())
    }

    /// The machine ends. Nothing waits for the real disk or for room any more.
    fn end_waiting(&self) {
        self.hurry(true);
        self.room.hurry();
    }

    /// Nobody waits for the real disk any more: the machine ends, or is saved. Without
    /// this, that would wait, too.
    fn hurry(&self, is_hurried: bool) {
        if let Some(way) = &self.real_disk {
            way.hurry(is_hurried);
        }
    }

    /// The real disk is there again.
    fn take_disk(&mut self, part: Part) -> Result<(), (ErrorKind, String)> {
        // First, or it would be taken for that of a later request.
        let file = self.take_file();
        let refuse = |kind, message: &str| Err((kind, message.to_string()));
        let (Part::RealDisk, Some(way)) = (part, &self.real_disk) else {
            return refuse(ErrorKind::NotNow, "the machine has started already");
        };
        if self.state != MachineState::Paused {
            return refuse(ErrorKind::NotNow, "pause the machine first");
        }
        let file = file.ok_or_else(|| io::Error::other("the open file did not come"));
        file.and_then(|file| way.put_back(file)).map_err(|error| {
            let kind = match error.kind() {
                io::ErrorKind::InvalidData => ErrorKind::Invalid,
                _ => ErrorKind::Failed,
            };
            (kind, format!("the real disk cannot be used: {error}"))
        })
    }

    /// Lets the machine run, or go on.
    fn start(&mut self) -> Result<(), (ErrorKind, String)> {
        if self.state == MachineState::Running {
            return Ok(());
        }
        saved::forget_states(&self.images).map_err(|message| (ErrorKind::Failed, message))?;
        self.hurry(false);
        self.room.try_again();
        if self.clock_goes_on {
            self.clock.go_on(&self.machine, self.paused);
            let seconds = self.paused.elapsed().unwrap_or_default().as_secs();
            if self.state == MachineState::Paused && seconds > 0 {
                self.output.event(Event::StoodStill { seconds });
            }
        }
        self.set_state(MachineState::Running);
        Ok(())
    }

    fn write_settings(&mut self) {
        let Some(settings) = &mut self.settings else {
            return;
        };
        let had_failed = settings.failed;
        if let Err(message) = settings.write(&self.machine.board)
            && !had_failed
        {
            eprintln!("vblub: {message}");
            self.output.event(Event::Error { message });
        }
    }

    /// Puts the settings memory and the images on the disk. That can take minutes.
    fn write_everything(&mut self) {
        be_slow_for_trial();
        self.write_settings();
        if let Err(message) = saved::sync(&self.images) {
            eprintln!("vblub: {message}");
            self.output.event(Event::Error { message });
        }
    }

    fn is_on(&self) -> bool {
        matches!(self.state, MachineState::Running | MachineState::Paused)
    }

    fn save(&mut self, path: &str) -> Result<(), String> {
        self.own_files.check(path, Target::State)?;
        self.write_settings();
        let (paused, ahead) = (self.clock.right_at(self.paused), self.clock.ahead);
        saved::save(&mut self.machine, &self.images, paused, ahead, path)?;
        self.is_saved = true;
        Ok(())
    }

    /// The open file that came with a request
    fn take_file(&self) -> Option<File> {
        let files = self.handed_over.lock();
        files.unwrap_or_else(PoisonError::into_inner).pop_front()
    }

    fn plug_in(&mut self, device: u32, speed: Speed) -> Result<(), (ErrorKind, String)> {
        // First, or it would be taken for that of a later request.
        let way = self.take_file();
        let refuse = |kind, message: &str| Err((kind, message.to_string()));
        if !self.is_on() {
            return refuse(ErrorKind::NotNow, "the machine is off");
        }
        if self.plugged_in.iter().any(|other| other.device == device) {
            return refuse(ErrorKind::Invalid, "it is plugged in already");
        }
        let way = way.ok_or_else(|| io::Error::other("the open socket did not come"));
        let connected = way.and_then(|way| usb_way::connect(way, speed));
        let (handed, is_gone) = connected.map_err(|error| {
            let message = format!("cannot reach the device: {error}");
            (ErrorKind::Failed, message)
        })?;
        let Some(port) = self.machine.board.plug_in(handed) else {
            return refuse(ErrorKind::NotNow, "this machine has no free port for it");
        };
        let device = PluggedIn::new(device, port, is_gone);
        self.plugged_in.push(device);
        self.is_saved = false;
        Ok(())
    }

    /// Pulls out these devices of the computer, which gives them back to it.
    fn pull_out(&mut self, is_meant: impl Fn(&PluggedIn) -> bool) {
        for old in self.plugged_in.extract_if(.., |device| is_meant(device)) {
            self.machine.board.pull_out(old.port);
            self.is_saved = false;
            let device = old.device;
            self.output.event(Event::PulledOut { device });
        }
    }

    /// None takes the disc out.
    fn change_disc(
        &mut self,
        path: Option<&str>,
        is_handed_over: bool,
    ) -> Result<(), (ErrorKind, String)> {
        let failed = |message| (ErrorKind::Failed, message);
        // First, or it would be taken for that of a later request.
        let handed_over = is_handed_over.then(|| self.take_file()).flatten();
        if !self.is_on() {
            let message = "the machine is off; start it with another disc";
            return Err((ErrorKind::NotNow, message.into()));
        }
        // The change waits for all drives.
        self.finish_drives()?;
        let mut image = None;
        let mut drive = Drive::NoDisc;
        if let Some(path) = path {
            self.own_files.check_disc(path).map_err(failed)?;
            let file = match handed_over {
                Some(file) => check_image(file, path, false),
                None if is_handed_over => Err("the open file did not come".into()),
                None => open_image(path, false),
            };
            let file = file.map_err(failed)?;
            let copy = file.try_clone();
            let disc = copy
                .and_then(crate::disc)
                .map_err(|error| failed(format!("cannot use {path}: {error}")))?;
            drive = self.meter.watch_drive(disc);
            image = Some(Image {
                place: DISC_PLACE,
                path: path.into(),
                file,
                number: None,
                known: None,
                below: None,
            });
        }
        let (bus, position) = DISC_DRIVE;
        let is_changed = self.machine.board.change_disc(bus, position, drive);
        if !is_changed.map_err(|error| failed(format!("cannot change the disc: {error}")))? {
            // The bar of the full screen has one line for it.
            let message = "the disc is in use. Eject it inside the machine first. An installer \
                           lets it go by itself when it wants the next one";
            return Err((ErrorKind::NotNow, message.into()));
        }
        // The old one is free now.
        self.images.retain(|image| image.place != DISC_PLACE);
        self.images.extend(image);
        self.own_files.set_disc(path);
        self.is_saved = false;
        Ok(())
    }

    fn answer(&mut self, line: &Line) -> Next {
        let line = match line {
            Line::Complete(line) => line,
            Line::TooLong | Line::End => {
                let answer = Answer::error(ErrorKind::TooLong, "the line is too long");
                self.output
                    .write(&MachineMessage::Answer { id: None, answer });
                return Next::Continue;
            }
        };
        let RequestMessage { id, until, request } = match parse_request(line) {
            Ok(message) => message,
            Err(refusal) => {
                self.output.write(&refusal);
                return Next::Continue;
            }
        };
        let quits = matches!(request, Request::Quit { .. });
        let switches_off = matches!(request, Request::PowerOff);
        let result = match request {
            // The other thread answers these.
            Request::SharePicture { folder } => {
                self.screen.request(screen::Request::Share { id, folder });
                return Next::Continue;
            }
            Request::TakePicture { path } => {
                if let Err(message) = self.own_files.check(&path, Target::Picture) {
                    let answer = Answer::error(ErrorKind::Failed, message);
                    self.output.answer(id, answer);
                    return Next::Continue;
                }
                self.screen.request(screen::Request::Take { id, path });
                return Next::Continue;
            }
            request => self.execute(request, until),
        };
        let next = if quits && result.is_ok() {
            Next::Quit
        } else {
            Next::Continue
        };
        let is_done = result.is_ok();
        let answer = result.unwrap_or_else(|(kind, message)| Answer::Error { kind, message });
        self.output.answer(id, answer);
        if switches_off && is_done {
            // Only now, because it can take longer than the manager waits. That would believe
            // that the machine is still on, and tell the person so.
            self.write_everything();
        }
        next
    }

    fn execute(
        &mut self,
        request: Request,
        until: Option<End>,
    ) -> Result<Answer, (ErrorKind, String)> {
        let refuse = |kind, message: &str| Err((kind, message.to_string()));
        // That was for this request and no later one: the person can have left the machine on.
        let gives_up = std::mem::take(&mut self.gives_up_versions);
        // Trying to write versions back once more would only take time.
        self.check_time(until)?;
        let board = &self.machine.board;
        match request {
            Request::Version => {
                return Ok(Answer::Version {
                    protocol: PROTOCOL,
                    program: PROGRAM.into(),
                });
            }
            Request::Status => {
                let size = board.screen_size().unwrap_or_default();
                return Ok(Answer::Status {
                    state: self.state,
                    memory: self.memory,
                    picture: size.map(|length| length as u32),
                });
            }
            Request::Pause | Request::Resume if !self.is_on() => {
                return refuse(ErrorKind::NotNow, "the machine is off");
            }
            Request::Resume | Request::Reset | Request::Save { .. } if self.is_disk_missing() => {
                return refuse(ErrorKind::NotNow, "the real disk of the machine is missing");
            }
            Request::Pause => {
                if self.state == MachineState::Running {
                    self.set_state(MachineState::Paused);
                }
            }
            Request::Resume => self.start()?,
            Request::Reset => {
                if !self.is_on() {
                    self.start()?;
                }
                self.stop_typing();
                self.machine.restart();
                self.is_saved = false;
            }
            Request::PowerOff => {
                self.check_versions(gives_up, until)?;
                self.end_waiting();
                self.set_state(MachineState::Off);
            }
            Request::Save { path } => {
                if self.state != MachineState::Paused {
                    return refuse(ErrorKind::NotNow, "only a paused machine can be saved");
                }
                self.check_versions(gives_up, until)?;
                // What still waits would be lost.
                self.finish_drives()?;
                // It can go at this moment.
                self.hurry(true);
                let result = self.save(&path);
                self.hurry(false);
                result.map_err(|message| (ErrorKind::Failed, message))?;
            }
            Request::Quit { discard } => {
                if self.is_on() && !self.is_saved && !discard {
                    return refuse(
                        ErrorKind::NotSaved,
                        "the machine is on and would be lost; save it, or set \"discard\"",
                    );
                }
                if !self.is_on() {
                    self.end_share_writing();
                }
                self.check_versions(gives_up, until)?;
                self.end_waiting();
                self.write_everything();
            }
            Request::Type { strokes } => {
                if self.state != MachineState::Running {
                    return refuse(ErrorKind::NotNow, "the machine does not run");
                }
                if !self.typing.is_empty() {
                    return refuse(ErrorKind::NotNow, "other text is being typed");
                }
                if strokes.len() > MAX_STROKES {
                    return refuse(ErrorKind::Invalid, "the text is too long");
                }
                if strokes.is_empty() {
                    self.output.event(Event::Typed { left: 0 });
                }
                self.typing = strokes.into();
            }
            Request::StopTyping => self.stop_typing(),
            Request::Key { usage, pressed } => {
                // Together, they would type something else.
                if pressed {
                    self.stop_typing();
                }
                self.is_saved = false;
                let board = &self.machine.board;
                board.use_keyboard(|keyboard| keyboard.set_key(usage, pressed));
            }
            Request::ReleaseKeys => {
                self.is_saved = false;
                board.use_keyboard(Keyboard::release_all);
            }
            Request::MovePointer { x, y } => {
                self.is_saved = false;
                let mut relative = false;
                board.use_pointer(|pointer| {
                    relative = pointer.is_relative();
                    pointer.move_to(x, y);
                });
                if relative {
                    return refuse(
                        ErrorKind::NotNow,
                        "this guest only knows movements; use \"move-pointer-by\"",
                    );
                }
            }
            Request::MovePointerBy { x, y } => {
                self.is_saved = false;
                let mut relative = false;
                board.use_pointer(|pointer| {
                    relative = pointer.is_relative();
                    pointer.move_by(x.into(), y.into());
                });
                if !relative {
                    return refuse(
                        ErrorKind::NotNow,
                        "this guest knows places; use \"move-pointer\"",
                    );
                }
            }
            Request::PointerButton { button, pressed } => {
                if button > 2 {
                    return refuse(ErrorKind::Invalid, "the buttons are 0, 1 and 2");
                }
                self.is_saved = false;
                board.use_pointer(|pointer| pointer.set_button(button, pressed));
            }
            Request::Scroll { steps } => {
                self.is_saved = false;
                board.use_pointer(|pointer| pointer.scroll(steps));
            }
            Request::Gamepad(pad) => {
                if !pad.is_possible() {
                    return refuse(
                        ErrorKind::Invalid,
                        "the cross has directions from 0 to 7, and there are 12 buttons",
                    );
                }
                let state = PadState {
                    sticks: pad.sticks,
                    cross: pad.cross,
                    buttons: pad.buttons,
                };
                if !board.use_gamepad(|gamepad| gamepad.set(state)) {
                    return refuse(ErrorKind::NotNow, "this machine has no gamepad");
                }
                self.is_saved = false;
            }
            Request::Serial { text } => {
                let Some(bytes) = text_to_bytes(&text) else {
                    return refuse(ErrorKind::Invalid, "characters above U+00FF");
                };
                self.is_saved = false;
                board.send_serial_input(Port::A, &bytes);
            }
            Request::PlugIn { device, speed } => self.plug_in(device, speed)?,
            Request::HandOver { part } => self.take_disk(part)?,
            Request::GoOnWithoutRealDisk => {
                let Some(way) = &self.real_disk else {
                    return refuse(ErrorKind::NotNow, "this machine has no real disk");
                };
                way.give_up();
                self.is_saved = false;
            }
            Request::PullOut { device } => self.pull_out(|old| old.device == device),
            Request::CloseToHome => {
                if let Some(nat) = &self.nat {
                    nat.close_to_home();
                }
            }
            Request::EndShareWriting => {
                self.end_share_writing();
            }
            Request::GiveUpVersions => self.gives_up_versions = true,
            Request::Mute { muted } => {
                let Some(mute) = &self.mute else {
                    return refuse(
                        ErrorKind::NotNow,
                        "this machine does not use the speakers of this computer",
                    );
                };
                mute.set(muted);
            }
            Request::ChangeDisc {
                path,
                is_handed_over,
            } => self.change_disc(path.as_deref(), is_handed_over)?,
            Request::SharePicture { .. } | Request::TakePicture { .. } | Request::Unknown => {
                return refuse(ErrorKind::UnknownRequest, "this request is not known");
            }
        }
        Ok(Answer::Done)
    }

    /// What the guest has asked for before it went off can still wait to be done. Without
    /// this, it could take a version of the person after the last look.
    fn end_share_writing(&self) {
        if let Some(writing) = &self.writing_end {
            writing.end();
        }
    }

    /// The files of which only this process has the version of the person, after it has
    /// tried once more to write them somewhere
    fn only_here(&self) -> BTreeSet<String> {
        self.held_by(WritingEnd::only_here)
    }

    fn held_by(&self, ask: fn(&WritingEnd) -> Vec<OsString>) -> BTreeSet<String> {
        let files = self.writing_end.as_ref().map(ask).unwrap_or_default();
        // Both parts of a file have one name.
        let is_line_end = |sign: char| sign.is_control();
        let name = |file: OsString| file.to_string_lossy().replace(is_line_end, "\u{fffd}");
        files.into_iter().map(name).collect()
    }

    /// The manager has given up a request that comes too late, and the person can have left
    /// the machine on since then.
    fn check_time(&self, until: Option<End>) -> Result<(), (ErrorKind, String)> {
        if !until.is_some_and(End::is_over) {
            return Ok(());
        }
        eprintln!("vblub: a request to end came too late, so nothing happened");
        // Somebody may still listen, and would end a process that holds nothing.
        refuse_to_lose(&self.held_by(WritingEnd::only_here_now))?;
        let message = "the request came too late, so nothing happened";
        Err((ErrorKind::TooLate, message.into()))
    }

    /// To be asked right before the end. It can take time, so it looks at that, too.
    fn check_versions(
        &self,
        gives_up: bool,
        until: Option<End>,
    ) -> Result<(), (ErrorKind, String)> {
        if !gives_up {
            refuse_to_lose(&self.only_here())?;
        }
        self.check_time(until)
    }

    /// Nobody can answer a question any more, and nothing is worth more than the version of
    /// a person. So this process stays until there is room for it, or until the computer
    /// ends it.
    fn wait_for_versions(&self) {
        let mut pause = Duration::from_secs(1);
        let mut is_first = true;
        loop {
            let files = Vec::from_iter(self.only_here());
            if files.is_empty() {
                return;
            }
            if std::mem::take(&mut is_first) {
                eprintln!(
                    "vblub: only this process has a version of {files:?}, and waits for room"
                );
            }
            thread::sleep(pause);
            pause = (pause * 2).min(Duration::from_secs(30));
        }
    }

    /// The manager is gone. Saves the machine if it knows where to.
    fn finish_alone(mut self, save_to: Option<&str>) -> Result<(), String> {
        // Before the machine takes the room
        _ = self.only_here();
        let result = self.save_alone(save_to);
        self.end_share_writing();
        self.wait_for_versions();
        result
    }

    fn save_alone(&mut self, save_to: Option<&str>) -> Result<(), String> {
        // If the real disk or room is missing, the guest gets an error now, which is
        // better than losing all of it.
        self.end_waiting();
        if !self.is_on() {
            self.write_everything();
            return Ok(());
        }
        self.set_state(MachineState::Paused);
        if let Some(path) = save_to {
            let result = self.save(path);
            result.map_err(|error| {
                format!(
                    "the connection ended and the machine is lost, because saving failed: {error}"
                )
            })?;
            eprintln!("vblub: the connection ended; the machine is saved in {path}");
            return Ok(());
        }
        self.write_everything();
        Err("the connection ended and the machine is lost: there was no --save-to".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refusal_with_many_files_fits_into_a_line() {
        let refusal = |count: usize| {
            // As long as a name can be, and each sign takes the most room
            let name = |number| format!("{number:04}{}", "\u{fffd}".repeat(251));
            let files = (0..count).map(name).collect();
            let (kind, message) = refuse_to_lose(&files).unwrap_err();
            let answer = Answer::error(kind, message.clone());
            let line = to_line(&MachineMessage::Answer { id: None, answer }).unwrap();
            assert!(line.len() <= vblub_control::MAX_LINE, "{}", line.len());
            message
        };
        assert_eq!(refusal(MAX_NAMED).lines().count(), MAX_NAMED);
        let many = refusal(2000);
        assert_eq!(many.lines().count(), MAX_NAMED + 1);
        assert_eq!(many.lines().last(), Some("/1950"));
        assert_eq!(refuse_to_lose(&BTreeSet::new()), Ok(()));
    }
}
