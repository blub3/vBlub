//! A machine that runs in its own process.

use crate::{
    discard,
    elsewhere::KnownMachines,
    flow::{Events, LogEnd, Pace, Process, Sending, Unsent, keep_log},
    layers,
    library::{self, Claim, LOCKED, StartFrom, cannot},
    preferences::PreferencesFile,
    real_disks::{self, DiskEvent, Guard, OpenDisk, RealDiskNews, RealDiskState, Unusable, Wake},
    rescued::{self, OnlyHere},
    run::{self, NVRAM, SCREEN, START, STATE},
    settings::{Controller, Priority, Quality, Settings, Sound, System},
    shaders, share, share_notices,
    share_writing::ShareWriting,
    snapshots,
    typing::{Layout, strokes},
    usb_devices::{UsbGuard, UsbReport},
    worker::Input,
};
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, DirBuilder, File},
    io::{self, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, TryRecvError},
    },
    thread,
    time::{Duration, Instant},
};
use vblub_control::{
    Answer, End, ErrorKind, Event, Line, MAX_LINE, MachineMessage, MachineState, PROTOCOL, Part,
    Request, RequestMessage, Usage, files,
    orders::{CAN_HAND_OVER, Orders},
    parse_machine_message,
    picture::PictureReader,
    read_line, to_line,
    usb::Speed,
};

/// For requests that need no work
const PATIENCE: Duration = Duration::from_secs(60);
/// For those that read or write all of the memory, also on slow disks
const LONG_PATIENCE: Duration = Duration::from_secs(600);

/// For switching off a process that holds a version of a file. It first tries to write that
/// once more: 2 GB, the most that a shared file can have, take 20 seconds at 100 MB a second.
/// It answers after 20 seconds in any case, so this is for one that hangs. Then the person is
/// asked, and nothing is lost.
const HELD_PATIENCE: Duration = Duration::from_secs(30);

/// An order to end does not count any more this long before nobody waits for its answer:
/// what the process begins in the last moment has to be heard. The process answers after 20
/// seconds that it still holds something, so [`HELD_PATIENCE`] has room for both.
const TIME_TO_BE_HEARD: Duration = Duration::from_secs(5);

/// Whoever hears no answer to these decides again, and the machine must not end later.
fn may_come_too_late(request: &Request) -> bool {
    matches!(
        request,
        Request::PowerOff | Request::Save { .. } | Request::Quit { .. } | Request::GiveUpVersions
    )
}

/// For a process that did not answer the last time
const SHORT_PATIENCE: Duration = Duration::from_secs(5);

/// For one that did not answer the last time, and whose versions the person gives up
const GIVEN_UP_PATIENCE: Duration = Duration::from_secs(2);

/// So many notices wait at most until they are written.
const MAX_NOTICES: usize = 50;
/// To close ports. Whoever waits for it believes that they are closed.
const CLOSE_PATIENCE: Duration = Duration::from_secs(10);
/// How often to look whether machines may still do what they do
const TIME_PER_LOOK: Duration = Duration::from_secs(2);

/// Whether the network at home reaches the forwarded ports of a machine. This is
/// what its process was told and has answered, not what somebody wants.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Openness {
    /// The settings of the machine do not ask for it.
    #[default]
    Private,
    /// They do, but nothing is open, because vBlub does not allow it or did not
    /// when the machine started.
    Closed,
    Open,
    /// It is not allowed any more, but closing failed, for this reason.
    StillOpen(String),
}

/// Whether the guest can change the files in the shared folder. As with [`Openness`],
/// this is what its process has answered.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ShareState {
    /// It has no shared folder, or nobody wants it to write there.
    #[default]
    ReadOnly,
    /// Somebody wants it, but it can only read, for this reason.
    Refused(String),
    Writes,
    /// It may not any more, but ending it failed, for this reason.
    StillWrites(String),
}

/// What is on a screen at one moment
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Picture {
    pub width: u32,
    pub height: u32,
    /// Red, green and blue of each pixel, row by row from the top
    pub pixels: Vec<u8>,
}

impl Picture {
    /// Reads the format PPM, as `vblub` writes it.
    fn from_ppm(data: &[u8]) -> Option<Self> {
        let mut parts = data.splitn(4, |&byte| byte == b'\n');
        let (kind, size, most, pixels) =
            (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
        let (width, height) = std::str::from_utf8(size).ok()?.split_once(' ')?;
        let (width, height) = (width.parse().ok()?, height.parse().ok()?);
        let bytes = usize::checked_mul(width, height)?.checked_mul(3)?;
        (kind == b"P6" && most == b"255" && pixels.len() == bytes).then(|| Self {
            width: width as u32,
            height: height as u32,
            pixels: pixels.into(),
        })
    }
}

/// The folder for the picture of the screen, which only the user can open
/// More than the pixels of any screen
pub(crate) const MAX_PICTURE: u64 = 32 << 20;

/// Dropping it closes the connection. The machine then saves itself, and
/// cannot be claimed until that is done. What it says from then on is in log.txt only
/// as long as the program of the manager runs.
#[derive(Debug)]
pub struct Running {
    claim: Claim,
    process: Process,
    /// None once the connection is closed
    input: Option<Sending>,
    /// It has not answered in time, and nothing since then.
    is_silent: bool,
    /// Nobody is willing to wait longer.
    most_patience: Duration,
    /// None without a real disk
    real_disk: Option<Guard>,
    /// The machine paused itself, because it cannot read its real disk. Whether it
    /// goes on once it can
    has_lost_disk: Option<bool>,
    /// None without ports for them
    usb: Option<UsbGuard>,
    /// Numbers of USB devices that the machine does not have any more
    pulled_out: Vec<u32>,
    wake: Wake,
    /// Something that a person did has not reached the machine.
    has_lost_input: bool,
    messages: Receiver<io::Result<MachineMessage>>,
    next_id: u64,
    state: MachineState,
    /// None until it was measured
    usage: Option<Usage>,
    events: Events,
    /// Whether somebody was told that there is something new
    is_woken: Arc<AtomicBool>,
    log: Option<LogEnd>,
    /// Says what machines may do. Without it, nothing is allowed.
    preferences: Option<PreferencesFile>,
    openness: Openness,
    share: ShareState,
    /// For the person, not written yet
    share_notices: Vec<String>,
    held: rescued::Held,
    /// See [`Running::only_here`]
    only_here: OnlyHere,
    /// It could write into the shared folder once. That counts until its end, also if it
    /// may not any more: what the guest asked for before can still be going on.
    has_written: bool,
    gives_up_versions: bool,
    /// When some were written the last time
    last_notices: Option<Instant>,
    /// None if it does not use the speakers
    is_muted: Option<bool>,
    last_look: Instant,
    shared_picture: Option<PathBuf>,
}

/// The process gets no Ctrl-C from the terminal of the manager. Otherwise it
/// would end before it could save the machine.
#[cfg_attr(unix, expect(unused_variables))]
fn detach(command: &mut Command, priority: Priority) {
    #[cfg(unix)]
    std::os::unix::process::CommandExt::process_group(command, 0);
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x200;
        const BELOW_NORMAL_PRIORITY_CLASS: u32 = 0x4000;
        const IDLE_PRIORITY_CLASS: u32 = 0x40;
        // Otherwise, each machine opens an empty terminal beside the window of vBlub.
        // Without that of the manager, it also goes on when somebody closes this one,
        // and saves itself.
        const CREATE_NO_WINDOW: u32 = 0x800_0000;
        let class = match priority {
            Priority::Normal => 0,
            Priority::Low => BELOW_NORMAL_PRIORITY_CLASS,
            Priority::Lowest => IDLE_PRIORITY_CLASS,
        };
        let flags = CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW | class;
        std::os::windows::process::CommandExt::creation_flags(command, flags);
    }
}

/// The program, which gets its priority from `nice` where that exists: a process
/// has to have it before it starts threads.
#[cfg_attr(windows, expect(unused_variables))]
fn command(program: &Path, priority: Priority) -> Command {
    #[cfg(unix)]
    if priority != Priority::Normal {
        let steps = if priority == Priority::Low {
            "10"
        } else {
            "19"
        };
        // It becomes the program, so the process stays the same.
        let mut command = Command::new("nice");
        command.args(["-n", steps]).arg(program);
        return command;
    }
    Command::new(program)
}

/// So many messages wait at most. If there are more, the process waits.
const MAX_WAITING: usize = 256;
/// Bytes of messages in a second, on average. Nothing that a machine does needs as
/// much, and everybody who gets them can keep up with it.
const MESSAGE_PACE: u32 = 8 << 20;
/// What the shortest message costs
const LEAST_MESSAGE: usize = 256;

/// Calls `wake` after a message and at the end, but not again before `is_woken` is
/// false.
fn read_messages(
    process: &mut Child,
    is_woken: Arc<AtomicBool>,
    wake: impl Fn() + Send + 'static,
) -> Receiver<io::Result<MachineMessage>> {
    let (sender, messages) = mpsc::sync_channel(MAX_WAITING);
    let wake = move || {
        if !is_woken.swap(true, Ordering::AcqRel) {
            wake();
        }
    };
    let output = process.stdout.take().expect("it is a pipe");
    thread::spawn(move || {
        let mut output = BufReader::new(output);
        let mut pace = Pace::new(MESSAGE_PACE, MESSAGE_PACE);
        loop {
            let mut is_last = false;
            let message = match read_line(&mut output) {
                Ok(Line::Complete(line)) => {
                    pace.wait(line.len().max(LEAST_MESSAGE));
                    parse_machine_message(&line)
                }
                Ok(Line::TooLong) => {
                    pace.wait(MAX_LINE);
                    Err(io::Error::other("a message is too long"))
                }
                Ok(Line::End) => break,
                Err(error) => {
                    is_last = true;
                    Err(error)
                }
            };
            // After one that nobody can read, the next one can be good.
            if sender.send(message).is_err() || is_last {
                break;
            }
            wake();
        }
        // First, so that whoever wakes up notices the end
        drop(sender);
        wake();
    });
    messages
}

fn may_open(preferences: Option<&PreferencesFile>) -> bool {
    preferences.is_some_and(|file| file.allowed().home_network)
}

fn may_do_everything(preferences: Option<&PreferencesFile>) -> bool {
    preferences.is_some_and(|file| file.allowed().no_sandbox)
}

fn create_screen(claim: &Claim) -> Result<(), String> {
    let folder = claim.folder.join(SCREEN);
    #[cfg_attr(not(unix), expect(unused_mut))]
    let mut builder = DirBuilder::new();
    #[cfg(unix)]
    std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
    // Windows can keep the old one while its picture is still used. The process would write
    // to wherever a link leads.
    let is_there = || folder.symlink_metadata().is_ok_and(|it| it.is_dir());
    if cfg!(windows) && is_there() {
        return Ok(());
    }
    builder.create(&folder).map_err(cannot("create", &folder))
}

/// Windows keeps it while the picture is still used. Then the next start of the
/// machine removes it.
fn remove_screen(claim: &Claim) {
    _ = fs::remove_dir_all(claim.folder.join(SCREEN));
}

/// Opens the image of a disc. Something else than a file must not make the
/// manager wait.
fn open_disc(path: &str) -> Result<File, String> {
    let mut options = File::options();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::custom_flags(
        &mut options,
        rustix::fs::OFlags::NONBLOCK.bits() as i32,
    );
    options
        .read(true)
        .open(path)
        .map_err(cannot("open", Path::new(path)))
}

impl Running {
    /// Starts a machine, or continues it if it was saved. `program` is `vblub`.
    /// `preferences` say what machines may do; without them, nothing of it.
    pub fn start(
        claim: Claim,
        program: &Path,
        preferences: Option<PreferencesFile>,
    ) -> Result<Self, String> {
        Self::start_with(claim, program, preferences, || ())
    }

    /// Calls `wake` on another thread whenever [`Running::events`] could return
    /// something new.
    pub fn start_with(
        claim: Claim,
        program: &Path,
        preferences: Option<PreferencesFile>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let is_saved = files::is_there(&claim.state());
        let mut running = Self::start_as_saved(claim, program, preferences, wake)?;
        if is_saved {
            running.resume()?;
        }
        Ok(running)
    }

    /// Finds out whether a saved machine could continue. It does not, but its files are
    /// opened, so `known` counts as for a start.
    pub(crate) fn check(
        claim: Claim,
        program: &Path,
        known: Option<&KnownMachines>,
    ) -> Result<(), String> {
        let known = known.map(|known| known.clone().with_program(program));
        let mut running = Self::start_known(claim, program, None, known, || ())?;
        // The file still has it.
        running.request(Request::Quit { discard: true }, PATIENCE)?;
        running.end();
        Ok(())
    }

    /// A machine that was saved stands still then.
    pub(crate) fn start_as_saved(
        claim: Claim,
        program: &Path,
        preferences: Option<PreferencesFile>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        let known = preferences.as_ref().map(KnownMachines::beside);
        let known = known.map(|known| known.with_program(program));
        Self::start_known(claim, program, preferences, known, wake)
    }

    fn start_known(
        claim: Claim,
        program: &Path,
        preferences: Option<PreferencesFile>,
        known: Option<KnownMachines>,
        wake: impl Fn() + Send + 'static,
    ) -> Result<Self, String> {
        // A machine from elsewhere starts without what nobody has agreed to.
        let own = known.map(|known| known.settings_for(&claim)).transpose()?;
        let own = own.flatten();
        let settings = own.as_ref().unwrap_or(&claim.settings);
        // The process would take the contents of whatever file this leads to.
        snapshots::read_nvram(&claim.folder.join(NVRAM))?;
        // First, because the system can ask for a password, and nothing is there yet
        // that would have to go away. It also looks whether the machine is saved.
        let has_disk = settings.real_disk.is_some();
        let real_disk = has_disk.then(|| OpenDisk::of(&claim)).transpose()?;
        let (real_disk, guard) = real_disk.flatten().unzip();
        let wake = Wake::new(wake);
        if let Some(guard) = &guard {
            let wake = wake.clone();
            guard.watch.set_wake(Box::new(move || wake.call()));
        }
        let has_ports = claim.settings.usb_ports;
        let usb = has_ports.then(|| {
            let (computer, name) = (claim.usb.clone(), &claim.settings.name);
            UsbGuard::new(computer, &claim.folder, name, wake.clone())
        });
        let usb = usb.transpose()?;
        // Of a process that was alone at its end
        let collected = rescued::collect(&claim.folder);
        let state = claim.file(STATE)?;
        let saved = run::take_state(&claim.folder)?;
        let mut command = command(program, settings.priority);
        command.args(["--control", "--firmware", &settings.firmware]);
        command.args(["--memory", &settings.memory.to_string()]);
        command.args(["--processor", settings.processor.name()]);
        command.args(["--nvram", &claim.file(NVRAM)?, "--save-to", &state]);
        command.args(["--numbers-in", &claim.file(run::FOLDER)?]);
        if let Some(file) = settings.disk.file() {
            command.args(["--disk", &claim.file(file)?]);
            command.args(["--disk-format", settings.disk.format()]);
            for layer in layers::below(&claim.folder, file)? {
                command.args(["--disk-base", &claim.file(&layer)?]);
            }
        }
        if let Some(file) = settings.second_disk.second_file() {
            command.args(["--second-disk", &claim.file(file)?]);
            command.args(["--second-disk-format", settings.second_disk.format()]);
            for layer in layers::below(&claim.folder, file)? {
                command.args(["--second-disk-base", &claim.file(&layer)?]);
            }
        }
        if let Some(disk) = &real_disk {
            command.args(["--real-disk", &disk.size.to_string()]);
        }
        command.args(["--network", settings.network.name()]);
        if settings.quality != Quality::Full {
            command.args(["--quality", settings.quality.name()]);
        }
        if let Some(own) = &settings.addresses {
            command.args(["--address", &own.machine.to_string()]);
            let router = own.router.iter().map(|router| ("--router", router));
            let servers = own.name_servers.iter();
            for (option, address) in router.chain(servers.map(|one| ("--name-server", one))) {
                command.args([option, &address.to_string()]);
            }
        }
        for reach in &settings.reach {
            command.args(["--reach", &reach.to_string()]);
        }
        let mut events = Events::default();
        if let Err(message) = collected {
            events.add(Event::Error { message });
        }
        let mut share_state = ShareState::ReadOnly;
        if let Some(folder) = &settings.shared_folder {
            // Beside the folder of the machines, and where they may be usually
            let library = claim.folder.ancestors().nth(2);
            let other = preferences
                .as_ref()
                .and_then(|file| file.read().ok()?.library());
            let own: Vec<_> = library.into_iter().chain(other.as_deref()).collect();
            // The machine is more important than the folder.
            match share::find(Path::new(folder), &own).and_then(|folder| library::text(&folder)) {
                Ok(folder) => {
                    command.args(["--share", &folder]);
                    let writing = preferences.as_ref().map(|file| {
                        // Whoever may write is in the preferences, and nowhere else.
                        file.share_writing(&claim.folder, Path::new(&folder))
                    });
                    let writing = writing.unwrap_or(ShareWriting::Off);
                    if writing == ShareWriting::On {
                        command.args(["--share-writable", &settings.name]);
                        // Without it, only the process keeps what has no way back.
                        match rescued::create(&claim.folder).and_then(|it| library::text(&it)) {
                            Ok(spare) => _ = command.args(["--spare-folder", &spare]),
                            Err(message) => events.add(Event::Error { message }),
                        }
                    }
                    share_state = writing
                        .problem()
                        .map_or(ShareState::ReadOnly, |why| ShareState::Refused(why.into()));
                }
                Err(message) => events.add(Event::Error { message }),
            }
        }
        if let Some(network) = &settings.shared_network {
            // Beside the folder of the machines
            let library = claim.folder.parent().and_then(Path::parent);
            let library = library.ok_or("the machine is in no library")?;
            let folder = library.join("networks").join(network.folder());
            command.arg("--network-folder").arg(folder);
            command.args(["--network-number", &network.number.to_string()]);
        }
        for forward in &settings.forwards {
            command.args(["--forward", &forward.to_string()]);
        }
        // The only place that opens ports to the network at home
        let mut openness = Openness::Private;
        if let Some(network) = settings.open_to {
            openness = Openness::Closed;
            if may_open(preferences.as_ref()) {
                openness = Openness::Open;
                command.args(["--open-to", &network.to_string()]);
            }
        }
        command.args(["--mac", &settings.mac_address.to_string()]);
        command.args(["--sound", settings.sound.name()]);
        if settings.controller == Controller::Gamepad {
            command.arg("--gamepad");
        }
        if settings.usb_ports {
            command.arg("--usb-ports");
        }
        if settings.system == System::MacOs9 {
            // It keeps the local time in the machine's clock.
            command.args(["--clock", "local"]);
        }
        for (name, value) in [
            ("--dvd", &settings.dvd),
            ("--boot-args", &settings.boot_arguments),
            ("--gpu-rom", &settings.gpu_rom),
        ] {
            if let Some(value) = value {
                command.args([name, value]);
            }
        }
        // Without a number, the machine is only slower at its start.
        if cfg!(target_os = "macos")
            && settings.gpu_rom.is_some()
            && let Ok(number) = shaders::number(&claim.folder)
        {
            command.args(["--shader-cache", &number]);
        }
        if claim.starts_from == StartFrom::Disc {
            command.args(["--start-from", "disc"]);
        }
        if let Some(saved) = saved {
            command.args(["--restore", &claim.file(saved)?]);
        }
        // Whoever takes over the process could only create files there, no links.
        remove_screen(&claim);
        create_screen(&claim)?;
        command.args(["--screen-folder", &claim.file(SCREEN)?]);
        if may_do_everything(preferences.as_ref()) {
            command.arg("--no-sandbox");
        }
        let log_path = claim.folder.join("log.txt");
        // That of the last run can still get its end.
        _ = fs::remove_file(&log_path);
        let log = files::create(&log_path)
            .map_err(|error| format!("cannot create {}: {error}", log_path.display()))?;
        let mut input = Orders::prepare(&mut command)
            .map_err(|error| format!("cannot connect to a new process: {error}"))?;
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        detach(&mut command, settings.priority);
        let cannot_start = |error| format!("cannot start {}: {error}", program.display());
        // On macOS, the process of a program that is not there keeps the locks for
        // a moment after this has failed, so nobody could claim the machine then.
        program.metadata().map_err(cannot_start)?;
        let mut process = command.spawn().map_err(cannot_start)?;
        input.connect(&mut process);
        let is_woken: Arc<AtomicBool> = Arc::default();
        let messages = process.stderr.take();
        let is_muted = (settings.sound == Sound::Speakers).then_some(false);
        let mut running = Self {
            claim,
            messages: read_messages(&mut process, Arc::clone(&is_woken), {
                let wake = wake.clone();
                move || wake.call()
            }),
            real_disk: guard,
            has_lost_disk: None,
            usb,
            pulled_out: vec![],
            wake,
            is_woken,
            log: messages.map(|messages| keep_log(messages, log)),
            input: Some(Sending::new(input)),
            is_silent: false,
            most_patience: LONG_PATIENCE,
            has_lost_input: false,
            process: Process::new(process),
            next_id: 1,
            state: MachineState::Unknown,
            usage: None,
            events,
            preferences,
            openness,
            share: share_state,
            share_notices: vec![],
            held: rescued::Held::default(),
            only_here: OnlyHere::default(),
            has_written: false,
            gives_up_versions: false,
            last_notices: None,
            is_muted,
            last_look: Instant::now(),
            shared_picture: None,
        };
        if let Some(OpenDisk { disk, layer, .. }) = real_disk {
            for (part, file) in [(Part::RealDisk, disk), (Part::RealDiskLayer, layer)] {
                let deadline = running.deadline(LONG_PATIENCE);
                // If the process has ended, it says why.
                _ = running.send(Request::HandOver { part }, Some(file), deadline);
            }
        }
        if let Err(problem) = running.wait_until_ready() {
            if running.is_silent {
                // It has not begun with anything that could get lost.
                running.process.kill();
                running.end();
            }
            return Err(problem);
        }
        // Somebody can have forbidden it meanwhile.
        running.look_at_preferences();
        Ok(running)
    }

    fn wait_until_ready(&mut self) -> Result<(), String> {
        let deadline = self.deadline(LONG_PATIENCE);
        loop {
            match self.receive(deadline)? {
                MachineMessage::Event(Event::Ready { protocol, .. }) => {
                    if protocol != PROTOCOL {
                        return Err(format!(
                            "this vblub has another version (protocol {protocol}, not {PROTOCOL})"
                        ));
                    }
                    return Ok(());
                }
                MachineMessage::Event(Event::Failed { message }) => {
                    // So that its files are free when this returns
                    self.end();
                    return Err(message);
                }
                _ => {}
            }
        }
    }

    /// Fails if the process ended or nothing comes in time.
    fn receive(&mut self, deadline: Instant) -> Result<MachineMessage, String> {
        let time = deadline.saturating_duration_since(Instant::now());
        // One that never stops to talk has no more time than others.
        if time.is_zero() {
            return Err(self.silent());
        }
        match self.messages.recv_timeout(time) {
            Ok(message) => self.take(message),
            Err(RecvTimeoutError::Timeout) => Err(self.silent()),
            Err(RecvTimeoutError::Disconnected) => Err(self.ended()),
        }
    }

    fn silent(&mut self) -> String {
        self.is_silent = true;
        "the machine's process does not answer; switching the machine off ends it".into()
    }

    /// Notes what a message says about the state.
    fn take(&mut self, message: io::Result<MachineMessage>) -> Result<MachineMessage, String> {
        let message = match message {
            Ok(message) => message,
            Err(error) => {
                let message = format!("the machine's process sent something wrong: {error}");
                if self.has_written || !self.held.names().is_empty() {
                    // No reason to end it: it can have a version of the person. If this was
                    // an answer, it is as if none had come, and then somebody is asked.
                    MachineMessage::Event(Event::Error { message })
                } else {
                    self.input = None;
                    // Nothing more counts that it says.
                    self.messages = mpsc::sync_channel(1).1;
                    return Err(message);
                }
            }
        };
        if let MachineMessage::Event(event) = &message {
            match event {
                Event::Ready { state, .. } => self.state = *state,
                Event::PoweredOff => self.state = MachineState::Off,
                Event::Failed { .. } => self.state = MachineState::Failed,
                Event::Usage(usage) => self.usage = Some(*usage),
                Event::NoRoom { .. } => {
                    self.state = MachineState::Paused;
                    self.usage = None;
                }
                Event::ShareWriting { problem } => {
                    self.has_written |= problem.is_none();
                    self.share = match problem {
                        None => ShareState::Writes,
                        Some(problem) => ShareState::Refused(problem.clone()),
                    }
                }
                Event::ShareNotice(notice) => {
                    self.held.follow(notice);
                    // A process that somebody took over could send any number.
                    if self.share_notices.len() < MAX_NOTICES {
                        self.share_notices.extend(share_notices::describe(notice));
                    }
                    self.write_share_notices(false);
                }
                Event::PulledOut { device } => self.pulled_out.push(*device),
                Event::RealDiskGone => {
                    self.has_lost_disk = Some(true);
                    self.state = MachineState::Paused;
                    self.usage = None;
                }
                _ => {}
            }
            self.events.add(event.clone());
        } else {
            self.is_silent = false;
        }
        Ok(message)
    }

    /// Not more often than each second, unless it is the last time
    fn write_share_notices(&mut self, is_last: bool) {
        let is_soon = |last: Instant| last.elapsed() < Duration::from_secs(1);
        if self.share_notices.is_empty() || !is_last && self.last_notices.is_some_and(is_soon) {
            return;
        }
        self.last_notices = Some(Instant::now());
        let new = std::mem::take(&mut self.share_notices);
        if let Err(message) = share_notices::add(&self.claim.folder, new) {
            self.events.add(Event::Error { message });
        }
    }

    fn ended(&mut self) -> String {
        self.input = None;
        self.state = MachineState::Failed;
        self.write_share_notices(true);
        self.finish_log();
        format!(
            "the machine's process ended; its messages are in {}",
            self.claim.folder.join("log.txt").display()
        )
    }

    /// Waits less if waiting was in vain before.
    fn deadline(&self, patience: Duration) -> Instant {
        let most = if self.is_silent {
            SHORT_PATIENCE
        } else {
            LONG_PATIENCE
        };
        Instant::now() + patience.min(most).min(self.most_patience)
    }

    fn holds(&self) -> bool {
        !self.held.names().is_empty() && !self.gives_up_versions
    }

    /// For requests that end the process. It gets its time to write a version back also if
    /// it did not answer before.
    fn deadline_of_end(&self, patience: Duration) -> Instant {
        let held = HELD_PATIENCE.min(patience).min(self.most_patience);
        let deadline = self.deadline(patience);
        if self.holds() {
            deadline.max(Instant::now() + held)
        } else {
            deadline
        }
    }

    /// For tests, which cannot wait for minutes
    #[doc(hidden)]
    pub fn limit_patience(&mut self, most: Duration) {
        self.most_patience = most;
    }

    /// The next one that the process gets
    fn line(&mut self, request: Request, until: Option<End>) -> Result<Vec<u8>, String> {
        let id = self.next_id;
        self.next_id += 1;
        to_line(&RequestMessage { id, until, request }).map_err(|error| error.to_string())
    }

    /// Hands over an open file, too. Returns the number that the answer will have.
    fn send(
        &mut self,
        request: Request,
        file: Option<File>,
        deadline: Instant,
    ) -> Result<u64, String> {
        let id = self.next_id;
        let until = may_come_too_late(&request).then(|| {
            let time = deadline.saturating_duration_since(Instant::now());
            End::after(time - TIME_TO_BE_HEARD.min(time / 6))
        });
        let line = self.line(request, until)?;
        let mut order = (line, file);
        loop {
            let input = self.input.as_ref().ok_or("the machine's process ended")?;
            match input.send(order) {
                Ok(()) => return Ok(id),
                Err(Unsent::Closed) => return Err(self.ended()),
                Err(Unsent::NoRoom(again)) => order = again,
            }
            // It could be waiting itself, until somebody reads what it says.
            let soon = Instant::now() + Duration::from_millis(5);
            match self.messages.recv_timeout(Duration::from_millis(5)) {
                Ok(message) => _ = self.take(message)?,
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => return Err(self.ended()),
            }
            if soon > deadline {
                return Err(self.silent());
            }
        }
    }

    fn request(&mut self, request: Request, patience: Duration) -> Result<Answer, String> {
        self.request_with(request, None, patience)
    }

    /// Also hands over an open file.
    fn request_with(
        &mut self,
        request: Request,
        file: Option<File>,
        patience: Duration,
    ) -> Result<Answer, String> {
        let answer = self.ask(request, file, patience)?;
        self.understand(answer)
    }

    fn understand(&mut self, answer: Answer) -> Result<Answer, String> {
        match answer {
            Answer::Error {
                kind: ErrorKind::OnlyHere,
                message,
            } => {
                self.only_here = OnlyHere {
                    files: rescued::files_of(&message),
                    // It answers also while it is still writing.
                    are_returning: self.held.are_returning(),
                    is_unknown: false,
                };
                Err(rescued::only_here(&self.only_here))
            }
            Answer::Error { message, .. } => Err(message),
            answer => Ok(answer),
        }
    }

    /// The answer can be an error.
    fn ask(
        &mut self,
        request: Request,
        file: Option<File>,
        patience: Duration,
    ) -> Result<Answer, String> {
        let deadline = if may_come_too_late(&request) {
            self.deadline_of_end(patience)
        } else {
            self.deadline(patience)
        };
        let id = self.send(request, file, deadline)?;
        loop {
            if let MachineMessage::Answer {
                id: Some(answered),
                answer,
            } = self.receive(deadline)?
                && answered == id
            {
                return Ok(answer);
            }
        }
    }

    pub fn name(&self) -> &str {
        &self.claim.settings.name
    }

    pub fn folder(&self) -> &Path {
        &self.claim.folder
    }

    /// As far as the messages say that were read until now
    pub fn state(&self) -> MachineState {
        self.state
    }

    /// How much it used a moment ago; None if it does not run, or not long enough
    pub fn usage(&self) -> Option<Usage> {
        self.usage.filter(|_| self.state == MachineState::Running)
    }

    /// Reads what came without waiting, and returns the events since the last
    /// call. Has to be called often: the machine stands still while its messages
    /// find no room.
    pub fn events(&mut self) -> Result<Vec<Event>, String> {
        // Before the first look, so that somebody hears of what comes after it
        self.is_woken.store(false, Ordering::Release);
        // Not more than could wait by then, or this might never end. One more says
        // whether there will be others.
        for _ in 0..=MAX_WAITING {
            if self.input.is_none() {
                break;
            }
            match self.messages.try_recv() {
                Ok(message) => _ = self.take(message)?,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Err(self.ended()),
            }
        }
        self.follow_real_disk();
        self.follow_usb();
        Ok(self.events.take())
    }

    fn follow_usb(&mut self) {
        let pulled_out = std::mem::take(&mut self.pulled_out);
        if let Some(mut usb) = self.usb.take() {
            usb.follow(&pulled_out, self);
            self.usb = Some(usb);
        }
    }

    /// Hands a USB device over; see [`crate::Command::GiveUsb`].
    pub(crate) fn give_usb(
        &mut self,
        plugged_in: u64,
        ejects: Vec<String>,
        is_empty: bool,
    ) -> Result<(), String> {
        if !matches!(self.state, MachineState::Running | MachineState::Paused) {
            return Err("the machine is off".into());
        }
        let usb = self.usb.as_mut();
        let usb = usb.ok_or(
            "the machine has no ports for USB devices of this computer; its settings can add              them for the next start",
        )?;
        usb.give(plugged_in, ejects, is_empty)
    }

    pub(crate) fn take_usb_back(&mut self, plugged_in: u64) -> Result<(), String> {
        let mut usb = self.usb.take();
        let result = match &mut usb {
            Some(usb) => usb.take_back(plugged_in, self),
            None => Err("the machine does not have this USB device".into()),
        };
        self.usb = usb;
        result
    }

    /// For a machine that ends: waits until this computer has its USB devices again.
    pub(crate) fn give_usb_back(&mut self) {
        if let Some(mut usb) = self.usb.take() {
            usb.give_all_back(self);
            self.usb = Some(usb);
        }
    }

    /// Whether it has a USB device of this computer, or is about to get or lose it
    pub(crate) fn has_usb(&self) -> bool {
        self.usb.as_ref().is_some_and(UsbGuard::is_used)
    }

    pub(crate) fn usb_reports(&mut self) -> Vec<UsbReport> {
        let usb = self.usb.as_mut();
        usb.map(UsbGuard::take_reports).unwrap_or_default()
    }

    /// `way` leads to the device.
    pub(crate) fn plug_in(&mut self, device: u32, speed: Speed, way: File) -> Result<(), String> {
        let request = Request::PlugIn { device, speed };
        self.request_with(request, Some(way), PATIENCE).map(drop)
    }

    pub(crate) fn pull_out(&mut self, device: u32) -> Result<(), String> {
        self.request(Request::PullOut { device }, PATIENCE)
            .map(drop)
    }

    /// How its real disk is, if it has one. [`Running::events`] looks after it.
    pub fn real_disk(&self) -> Option<&RealDiskNews> {
        self.real_disk.as_ref().map(|guard| &guard.news)
    }

    /// The machine stands still, because something is wrong with its real disk.
    pub fn has_disk_trouble(&self) -> bool {
        self.real_disk.as_ref().is_some_and(Guard::is_in_trouble)
    }

    /// Whether nobody knows yet if the machine can go on
    pub(crate) fn is_opening_real_disk(&self) -> bool {
        self.real_disk()
            .is_some_and(|news| news.state == RealDiskState::Opening)
    }

    /// Why the machine stands still, if its real disk is to blame
    pub(crate) fn check_real_disk(&self) -> Result<(), String> {
        match &self.real_disk {
            Some(guard) if guard.is_in_trouble() => Err(guard.trouble()),
            _ => Ok(()),
        }
    }

    /// The saved machine would need the disk again, with the contents that it had, and
    /// its guest has seen errors since then.
    fn check_can_save(&self) -> Result<(), String> {
        self.check_real_disk()?;
        if self.real_disk().map(|news| news.state) == Some(RealDiskState::GivenUp) {
            return Err(
                "the machine goes on without its real disk, so it cannot be saved; shut it down \
                 in the guest, or switch it off"
                    .into(),
            );
        }
        Ok(())
    }

    /// Acts on what happened to the real disk.
    fn follow_real_disk(&mut self) {
        let Some(mut guard) = self.real_disk.take() else {
            return;
        };
        if let Some(goes_on) = self.has_lost_disk.take()
            && guard.news.state == RealDiskState::There
        {
            guard.goes_on = goes_on;
            guard.set(RealDiskState::Missing, None);
        }
        for event in guard.watch.take() {
            match (event, guard.news.state) {
                (DiskEvent::Gone, RealDiskState::There | RealDiskState::Mounted) => {
                    self.stand_still(&mut guard);
                    guard.gone();
                }
                (DiskEvent::Gone, state) if state != RealDiskState::GivenUp => guard.gone(),
                (DiskEvent::Mounted, RealDiskState::There) => {
                    // It could be over already.
                    if let Some(places) = guard.places() {
                        self.stand_still(&mut guard);
                        guard.set(RealDiskState::Mounted, Some(places));
                    }
                }
                (DiskEvent::Unmounted, RealDiskState::Mounted) if guard.held.is_some() => {
                    self.look_at_mounts(&mut guard);
                }
                // It was mounted before the machine could get it.
                (DiskEvent::Unmounted, RealDiskState::Mounted) => {
                    guard.open_by_itself(self.wake.clone());
                }
                // What is being opened may be refused, because it was still mounted.
                (DiskEvent::Mounted | DiskEvent::Unmounted, RealDiskState::Opening) => {
                    guard.was_unmounted = event == DiskEvent::Unmounted;
                }
                (DiskEvent::Came, RealDiskState::Missing | RealDiskState::Changed) => {
                    guard.open_by_itself(self.wake.clone());
                }
                _ => {}
            }
        }
        match guard.take_opened() {
            None => {}
            Some(Ok((file, name))) => {
                guard.watch.protect(&name);
                guard.held = Some((file, name));
                self.put_back(&mut guard);
            }
            Some(Err(Unusable::Mounted(places))) => {
                guard.wait_for_unmounting(places, self.wake.clone());
            }
            Some(Err(Unusable::Other(problem))) => {
                guard.set(RealDiskState::Missing, Some(problem));
            }
        }
        self.real_disk = Some(guard);
    }

    /// Whatever the machine does next with the disk could go wrong.
    fn stand_still(&mut self, guard: &mut Guard) {
        if self.state == MachineState::Running {
            guard.goes_on = true;
            // If this fails, the process is gone, or nobody can do anything.
            _ = self.halt();
        } else if !guard.is_in_trouble() {
            guard.goes_on = false;
        }
    }

    fn look_at_mounts(&mut self, guard: &mut Guard) {
        match guard.places() {
            Some(places) => guard.set(RealDiskState::Mounted, Some(places)),
            None => self.put_back(guard),
        }
    }

    /// Lets the machine look whether this is still the disk that it knows, and go on
    /// with it.
    fn put_back(&mut self, guard: &mut Guard) {
        let Some((file, _)) = &guard.held else {
            return guard.set(RealDiskState::Missing, None);
        };
        let part = Part::RealDisk;
        let result = file.try_clone().map_err(|error| error.to_string());
        let result =
            result.and_then(|file| self.ask(Request::HandOver { part }, Some(file), LONG_PATIENCE));
        let (state, problem) = match result {
            Ok(Answer::Error {
                kind: ErrorKind::Invalid,
                ..
            }) => (
                RealDiskState::Changed,
                Some(real_disks::CHANGED.to_string()),
            ),
            Ok(Answer::Error { message, .. }) | Err(message) => {
                (RealDiskState::Missing, Some(message))
            }
            Ok(_) => {
                guard.set(RealDiskState::There, None);
                if std::mem::take(&mut guard.goes_on)
                    && let Err(message) = self.go_on()
                {
                    self.events.add(Event::Error { message });
                }
                return;
            }
        };
        guard.set(state, problem);
        guard.watch.wait();
    }

    /// Looks once more whether the real disk can be used, and lets the machine go on
    /// then. While [`Running::real_disk`] is [`RealDiskState::Opening`], that is
    /// still to come.
    pub fn look_for_real_disk(&mut self) {
        let Some(mut guard) = self.real_disk.take() else {
            return;
        };
        if guard.is_in_trouble() {
            guard.goes_on = true;
        }
        let held = guard.held.as_ref().map(|(_, name)| name.clone());
        match (guard.news.state, held) {
            (RealDiskState::Mounted, Some(_)) => self.look_at_mounts(&mut guard),
            // Linux opens it for one user alone, and that is still this program. It would
            // refuse a second time.
            (RealDiskState::Missing | RealDiskState::Changed, Some(name))
                if cfg!(target_os = "linux") =>
            {
                guard.watch.protect(&name);
                self.put_back(&mut guard);
            }
            (RealDiskState::Missing | RealDiskState::Changed | RealDiskState::Mounted, _) => {
                guard.open(self.wake.clone());
            }
            (RealDiskState::There | RealDiskState::Opening | RealDiskState::GivenUp, _) => {}
        }
        self.real_disk = Some(guard);
    }

    /// The real disk does not come back, and every access of the guest to it fails from
    /// now on. The machine goes on if it ran before.
    pub fn go_on_without_real_disk(&mut self) -> Result<(), String> {
        let guard = self.real_disk.as_ref().ok_or("it has no real disk")?;
        if !guard.is_in_trouble() {
            return Err("nothing is wrong with its real disk".into());
        }
        self.request(Request::GoOnWithoutRealDisk, PATIENCE)?;
        let mut goes_on = false;
        if let Some(guard) = &mut self.real_disk {
            guard.give_up();
            goes_on = std::mem::take(&mut guard.goes_on);
        }
        if goes_on { self.go_on() } else { Ok(()) }
    }

    pub fn openness(&self) -> &Openness {
        &self.openness
    }

    /// When to call [`Running::follow_preferences`] again, if at all
    pub fn next_look(&self) -> Option<Instant> {
        (self.is_open() || self.writes()).then_some(self.last_look + TIME_PER_LOOK)
    }

    fn is_open(&self) -> bool {
        matches!(self.openness, Openness::Open | Openness::StillOpen(_))
    }

    fn writes(&self) -> bool {
        matches!(self.share, ShareState::Writes | ShareState::StillWrites(_))
    }

    pub fn share_state(&self) -> &ShareState {
        &self.share
    }

    /// Closes the ports to the network at home if that is not allowed any more, and
    /// ends writing into the shared folder likewise. To be called often: it does
    /// something only every few seconds. Returns whether [`Running::openness`] or
    /// [`Running::share_state`] is another one now.
    pub fn follow_preferences(&mut self) -> bool {
        self.next_look().is_some_and(|next| next <= Instant::now()) && self.look_at_preferences()
    }

    /// The same without waiting for the next time
    pub fn look_at_preferences(&mut self) -> bool {
        let is_other = self.is_open() && self.look_at_openness();
        let writes_otherwise = self.writes() && self.look_at_share();
        self.write_share_notices(false);
        self.last_look = Instant::now();
        is_other || writes_otherwise
    }

    /// Whether the guest may still write into its shared folder
    fn look_at_share(&mut self) -> bool {
        let folder = self.claim.settings.shared_folder.as_ref();
        let file = self.preferences.as_ref();
        let writing = folder
            .zip(file)
            .map(|(folder, file)| file.share_writing(&self.claim.folder, Path::new(folder)));
        let writing = writing.unwrap_or(ShareWriting::Off);
        let new = if writing == ShareWriting::On {
            ShareState::Writes
        } else {
            match self.request(Request::EndShareWriting, CLOSE_PATIENCE) {
                Err(problem) if self.input.is_some() => ShareState::StillWrites(problem),
                // Without the process, nobody writes either.
                _ => writing
                    .problem()
                    .map_or(ShareState::ReadOnly, |why| ShareState::Refused(why.into())),
            }
        };
        let is_new = new != self.share;
        self.share = new;
        is_new
    }

    fn look_at_openness(&mut self) -> bool {
        let new = if may_open(self.preferences.as_ref()) {
            Openness::Open
        } else {
            match self.request(Request::CloseToHome, CLOSE_PATIENCE) {
                Ok(_) => Openness::Closed,
                // Without the process, nothing is open either.
                Err(_) if self.input.is_none() => Openness::Closed,
                Err(problem) => Openness::StillOpen(problem),
            }
        };
        let is_new = new != self.openness;
        self.openness = new;
        is_new
    }

    /// Whether the speakers stay silent, which counts until the process ends. None
    /// for a machine that does not use them.
    pub fn is_muted(&self) -> Option<bool> {
        self.is_muted
    }

    /// The guest does not notice it.
    pub fn mute(&mut self, muted: bool) -> Result<(), String> {
        if self.is_muted.is_none() {
            return Err(
                "the machine does not use the speakers, so there is nothing to mute".into(),
            );
        }
        self.request(Request::Mute { muted }, PATIENCE)?;
        self.is_muted = Some(muted);
        Ok(())
    }

    pub fn pause(&mut self) -> Result<(), String> {
        // While its disk is in trouble, it stands still already.
        if self.state == MachineState::Running || !self.has_disk_trouble() {
            self.halt()?;
        }
        // It stays so, whatever becomes of the real disk.
        if let Some(goes_on) = &mut self.has_lost_disk {
            *goes_on = false;
        }
        if let Some(guard) = &mut self.real_disk {
            guard.goes_on = false;
        }
        Ok(())
    }

    fn halt(&mut self) -> Result<(), String> {
        self.request(Request::Pause, PATIENCE)?;
        self.state = MachineState::Paused;
        self.usage = None;
        Ok(())
    }

    /// Fails while something is wrong with its real disk; see
    /// [`Running::look_for_real_disk`].
    pub fn resume(&mut self) -> Result<(), String> {
        self.check_real_disk()?;
        self.go_on()
    }

    fn go_on(&mut self) -> Result<(), String> {
        self.request(Request::Resume, PATIENCE)?;
        self.has_gone_on()
    }

    /// Like the reset button, which also starts a paused machine: what the guest
    /// has not written to its disk is lost.
    pub fn reset(&mut self) -> Result<(), String> {
        self.check_real_disk()?;
        if self.state == MachineState::Paused {
            self.resume()?;
        }
        self.request(Request::Reset, PATIENCE)?;
        self.has_gone_on()
    }

    fn has_gone_on(&mut self) -> Result<(), String> {
        self.state = MachineState::Running;
        // The disk goes on from here, so the file does not belong to it any
        // more. If this manager is killed before it removes it, that which the
        // machine saves counts.
        for name in [START, STATE] {
            match files::remove(&self.claim.folder.join(name)) {
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(format!("cannot remove the old saved machine: {error}"));
                }
                _ => {}
            }
        }
        Ok(())
    }

    /// Does not wait for the machine to take it. If the machine does not run, it
    /// has no effect.
    pub fn send_input(&mut self, input: Input) -> Result<(), String> {
        if self.state != MachineState::Running {
            return Ok(());
        }
        // The guest would believe that a key is held for ever.
        let release = self.has_lost_input.then_some(Request::ReleaseKeys);
        let request = match input {
            Input::Key { usage, pressed } => Request::Key { usage, pressed },
            Input::ReleaseKeys => Request::ReleaseKeys,
            Input::MovePointer { x, y } => Request::MovePointer { x, y },
            Input::MovePointerBy { x, y } => Request::MovePointerBy { x, y },
            Input::PointerButton { button, pressed } => Request::PointerButton { button, pressed },
            Input::Scroll { steps } => Request::Scroll { steps },
            Input::Gamepad(pad) => Request::Gamepad(pad),
        };
        for request in release.into_iter().chain([request]) {
            let line = self.line(request, None)?;
            let input = self.input.as_ref().ok_or("the machine's process ended")?;
            match input.send((line, None)) {
                Ok(()) => self.has_lost_input = false,
                Err(Unsent::Closed) => return Err(self.ended()),
                // Nobody wants to hear that for each movement of the mouse.
                Err(Unsent::NoRoom(_)) if self.has_lost_input => return Ok(()),
                Err(Unsent::NoRoom(_)) => {
                    self.has_lost_input = true;
                    return Err(
                        "the machine's process takes no keys and no mouse at the moment".into(),
                    );
                }
            }
        }
        Ok(())
    }

    /// Presses the power button of the keyboard once. The system may then ask on its
    /// screen whether to shut down; nobody answers that for the user.
    pub fn ask_to_shut_down(&mut self) -> Result<(), String> {
        /// "Keyboard Power" in the USB usage tables
        const POWER: u8 = 0x66;
        if self.state != MachineState::Running {
            return Err("the machine does not run".into());
        }
        // The guest gets both, however slow it is.
        for pressed in [true, false] {
            let usage = POWER;
            self.request(Request::Key { usage, pressed }, PATIENCE)?;
        }
        Ok(())
    }

    /// Sends characters to the first serial port, each up to U+00FF as one byte.
    /// Only waits if the machine is far behind with taking them.
    pub fn send_serial(&mut self, text: &str) -> Result<(), String> {
        if self.state != MachineState::Running {
            return Err("the machine does not run".into());
        }
        let characters: Vec<char> = text.chars().collect();
        if let Some(other) = characters.iter().find(|c| u32::from(**c) > 0xff) {
            return Err(format!("the serial port has no character {other}"));
        }
        // One can need six bytes in JSON.
        for part in characters.chunks(MAX_LINE / 8) {
            let text = part.iter().collect();
            self.send(Request::Serial { text }, None, self.deadline(PATIENCE))?;
        }
        Ok(())
    }

    /// Types a text with the keyboard that is set up in the guest. That goes on
    /// until [`Event::Typed`] comes.
    pub fn type_text(&mut self, text: &str, layout: Layout) -> Result<(), String> {
        let strokes = strokes(text, layout)?;
        self.request(Request::Type { strokes }, PATIENCE)?;
        Ok(())
    }

    pub fn stop_typing(&mut self) -> Result<(), String> {
        self.request(Request::StopTyping, PATIENCE)?;
        Ok(())
    }

    /// Puts another disc into the drive, or takes it out. Fails if the guest has
    /// locked the drive. The next start finds the same disc.
    pub fn change_disc(&mut self, disc: Option<String>) -> Result<(), String> {
        let old = &self.claim.settings;
        if old.locked {
            return Err(LOCKED.into());
        }
        let new = Settings {
            dvd: disc.clone(),
            ..old.clone()
        };
        new.check()?;
        // The machine may only open the files that it started with.
        let file = disc.as_deref().filter(|_| CAN_HAND_OVER).map(open_disc);
        let file = file.transpose()?;
        let request = Request::ChangeDisc {
            path: disc,
            is_handed_over: file.is_some(),
        };
        self.request_with(request, file, PATIENCE)?;
        let known = self.preferences.as_ref().map(KnownMachines::beside);
        let Some(known) = known else {
            return self.claim.change(new);
        };
        let folder = self.claim.folder.clone();
        known.put_disc(&folder, &new, || self.claim.change(new.clone()))
    }

    /// Lets the machine show its screen in a file, which goes away with it.
    pub fn share_picture(&mut self) -> Result<PictureReader, String> {
        let folder = self.claim.file(SCREEN)?;
        let request = Request::SharePicture {
            folder: folder.clone(),
        };
        match self.request(request, PATIENCE)? {
            Answer::PictureShared { path } => {
                let path = Path::new(&path);
                if path.parent() != Some(Path::new(&folder)) {
                    return Err("the machine's process shares a wrong file".into());
                }
                let reader = PictureReader::open(path).map_err(cannot("read", path))?;
                self.shared_picture = Some(path.into());
                Ok(reader)
            }
            _ => Err("the machine's process does not share its screen".into()),
        }
    }

    /// For more readers, once [`Running::share_picture`] has worked
    pub(crate) fn shared_picture(&self) -> Option<&Path> {
        self.shared_picture.as_deref()
    }

    /// Writes the screen as it is now into a new file, in the format PPM.
    pub fn take_picture(&mut self, path: &Path) -> Result<(), String> {
        let path = std::path::absolute(path).map_err(cannot("find", path))?;
        let exists = || format!("{} is there already", path.display());
        if files::is_there(&path) {
            return Err(exists());
        }
        let data = self.take_ppm()?;
        let file = File::create_new(&path);
        let mut file = file.map_err(|error| match error.kind() {
            io::ErrorKind::AlreadyExists => exists(),
            _ => cannot("create", &path)(error),
        })?;
        file.write_all(&data).map_err(|error| {
            _ = fs::remove_file(&path);
            cannot("write", &path)(error)
        })
    }

    /// The screen as it is now
    pub(crate) fn picture(&mut self) -> Result<Picture, String> {
        let data = self.take_ppm()?;
        Picture::from_ppm(&data).ok_or_else(|| "the machine sent a damaged picture".into())
    }

    /// The machine may only write into its own folder for this.
    fn take_ppm(&mut self) -> Result<Vec<u8>, String> {
        let path = self.claim.folder.join(SCREEN).join("now.ppm");
        _ = fs::remove_file(&path);
        let request = Request::TakePicture {
            path: library::text(&path)?,
        };
        let result = self
            .request(request, PATIENCE)
            .and_then(|_| files::read_plain(&path, MAX_PICTURE).map_err(cannot("read", &path)));
        _ = fs::remove_file(&path);
        result
    }

    /// The files of the person that made [`Running::power_off`] or [`Running::save`] fail
    /// just now: nobody but the process has their version, so it still runs. Or it does
    /// not answer, and nobody knows. Nothing after any other end of these.
    pub fn only_here(&self) -> &OnlyHere {
        &self.only_here
    }

    /// Whether it did not answer the last time
    pub(crate) fn is_silent(&self) -> bool {
        self.is_silent
    }

    /// What only the process has now, as far as the messages say that were read
    pub(crate) fn held(&self) -> OnlyHere {
        OnlyHere {
            files: self.held.names(),
            are_returning: self.held.are_returning(),
            is_unknown: false,
        }
    }

    /// What could be lost with a process that does not answer
    fn held_in_silence(&mut self) -> OnlyHere {
        // It can have said just now that it holds something.
        for _ in 0..MAX_WAITING {
            let Ok(message) = self.messages.try_recv() else {
                break;
            };
            _ = self.take(message);
        }
        let held = self.held();
        // Before it notices that it holds something, it cannot say so.
        match held.is_nothing() && self.has_written {
            true => OnlyHere::UNKNOWN,
            false => held,
        }
    }

    /// The person knows that and wants to lose them. Counts for the next call of these.
    pub fn give_up_versions(&mut self) {
        self.gives_up_versions = true;
    }

    fn ask_to_end(&mut self, request: Request, patience: Duration) -> Result<Answer, String> {
        if self.gives_up_versions {
            // Only now, or the process would remember it after a save that never got there.
            let most = match self.is_silent {
                true => GIVEN_UP_PATIENCE,
                false => PATIENCE,
            };
            let result = self.request(Request::GiveUpVersions, patience.min(most));
            // One that does not answer is not asked again.
            if self.is_silent {
                result?;
            }
        }
        self.ask(request, None, patience)
    }

    /// For requests that end the process. If it holds something, its silence is no reason to
    /// end it, but one to ask.
    fn request_end(&mut self, request: Request, patience: Duration) -> Result<(), String> {
        self.only_here = OnlyHere::default();
        let is_too_late = |answer: &Result<Answer, String>| {
            let kind = ErrorKind::TooLate;
            matches!(answer, Ok(Answer::Error { kind: it, .. }) if *it == kind)
        };
        let mut answer = self.ask_to_end(request.clone(), patience);
        if is_too_late(&answer) {
            // It stood still and is awake again. It can be about to notice that it holds
            // something, so this is no silence. But only once, or it would never end.
            answer = self.ask_to_end(request, patience);
        }
        // One that is always too late is no better than one that is silent.
        self.is_silent |= is_too_late(&answer);
        let is_silent = answer.is_err() || self.is_silent;
        let result = answer.and_then(|answer| self.understand(answer));
        let result = result.map(|_| ());
        if result.is_ok() || self.input.is_none() {
            return result;
        }
        if self.gives_up_versions {
            self.only_here = OnlyHere::default();
        } else if is_silent {
            self.only_here = self.held_in_silence();
        } else if self.only_here.is_nothing() {
            self.only_here = self.held();
        }
        match self.only_here.is_nothing() {
            true => result,
            false => Err(rescued::only_here(&self.only_here)),
        }
    }

    /// Like holding the power button. The process ends, too, whether it wants to or
    /// not: its guest could have taken it over. Only versions of the person's files can
    /// keep it, see [`Running::only_here`].
    pub fn power_off(&mut self) -> Result<(), String> {
        self.only_here = OnlyHere::default();
        if self.input.is_none() {
            self.end();
            return Ok(());
        }
        let patience = if self.holds() {
            HELD_PATIENCE
        } else {
            PATIENCE
        };
        if self.state != MachineState::Off {
            let result = self.request_end(Request::PowerOff, patience);
            if !self.only_here.is_nothing() {
                return result;
            }
            self.state = MachineState::Off;
            if result.is_err() {
                self.process.kill();
                self.end();
                return Ok(());
            }
        }
        // It has just said that it holds nothing, but what the guest asked for before can
        // still wait, and is only over after this.
        self.quit(patience, false)
    }

    /// Writes the machine to its folder and ends the process. If that fails, the
    /// machine goes on. One that is off already has nothing to save.
    pub fn save(&mut self) -> Result<(), String> {
        if self.state == MachineState::Off {
            return self.power_off();
        }
        let mut result = self.save_and_end();
        if result.is_err() && self.state == MachineState::Off {
            // Its guest has switched it off just before it was asked.
            return self.power_off();
        }
        // It can have been silent before it was asked to save.
        let is_silent = result.is_err() && self.is_silent && self.input.is_some();
        if is_silent && self.only_here.is_nothing() && !self.gives_up_versions {
            self.only_here = self.held_in_silence();
        }
        if result.is_err() && !self.only_here.is_nothing() {
            result = Err(rescued::only_here(&self.only_here));
        }
        self.gives_up_versions = false;
        result
    }

    fn save_and_end(&mut self) -> Result<(), String> {
        self.only_here = OnlyHere::default();
        self.follow_real_disk();
        self.check_can_save()?;
        // What macOS wrote to the disk would not fit to what is saved, and nobody
        // has to have noticed it yet.
        if let Some(mut guard) = self.real_disk.take() {
            if guard.news.state == RealDiskState::There
                && let Some(places) = guard.places()
            {
                self.stand_still(&mut guard);
                guard.set(RealDiskState::Mounted, Some(places));
            }
            self.real_disk = Some(guard);
        }
        self.check_real_disk()?;
        let was_running = self.state == MachineState::Running;
        if was_running && let Err(message) = self.pause() {
            if self.is_silent && self.input.is_some() {
                // The order to pause still waits there, and one to go on waits behind it. It
                // stays on, so nobody has to wait for the answer.
                let soon = Instant::now() + Duration::from_secs(1);
                _ = self.send(Request::Resume, None, soon);
            }
            return Err(message);
        }
        let path = self.claim.file(STATE)?;
        if let Err(message) = self.request_end(Request::Save { path }, LONG_PATIENCE) {
            if was_running && self.input.is_some() {
                self.resume_after_save()?;
            }
            return Err(message);
        }
        // Here silence says little: it may be ending, and what is saved is all there is.
        let holds = !self.held.names().is_empty();
        let patience = if holds { LONG_PATIENCE } else { PATIENCE };
        if let Err(message) = self.quit(patience, true) {
            // It goes on, so what is saved would not fit to its disks.
            let state = self.claim.state();
            files::remove(&state).map_err(cannot("remove", &state))?;
            if was_running {
                self.resume_after_save()?;
            }
            return Err(message);
        }
        Ok(())
    }

    fn resume_after_save(&mut self) -> Result<(), String> {
        let result = self.resume();
        if result.is_err() && self.is_silent && self.input.is_some() {
            // The order waits there, so it goes on as soon as it is awake.
            return self.has_gone_on();
        }
        result
    }

    /// Whether the machine could get a snapshot with this name now
    pub(crate) fn check_snapshot(&self, name: &str) -> Result<(), String> {
        if self.has_usb() {
            return Err("the machine has a USB device of this computer; take it back first".into());
        }
        self.check_can_save()?;
        snapshots::check_with_memory(&self.claim, name)
    }

    pub(crate) fn claim(&self) -> &Claim {
        &self.claim
    }

    /// For a machine whose process has ended
    pub(crate) fn into_claim(self) -> Claim {
        self.claim
    }

    /// For a machine that is off or saved, so nothing gets lost with the process.
    fn quit(&mut self, patience: Duration, is_saved: bool) -> Result<(), String> {
        let result = self.request_end(Request::Quit { discard: false }, patience);
        // One that has just saved itself is only asked about if it has said that it holds
        // something: its guest stands still, and what it was doing is saved, too.
        if self.only_here.is_unknown && is_saved {
            self.only_here = OnlyHere::default();
        }
        if !self.only_here.is_nothing() {
            // The guest saved in the last moment.
            return result;
        }
        if result.is_err() {
            self.process.kill();
        }
        self.end();
        Ok(())
    }

    /// Afterwards, everything that a process said that has ended is in the file.
    fn finish_log(&self) {
        if let Some(log) = &self.log {
            log.wait();
        }
    }

    /// Waits for the end of the process, which has nothing left to do.
    fn end(&mut self) {
        self.input = None;
        let deadline = self.deadline(PATIENCE);
        while !self.process.has_ended() {
            // It could not end if it had to wait for somebody to read these.
            while self.messages.try_recv().is_ok() {}
            if Instant::now() > deadline {
                self.process.kill();
                break;
            }
            thread::sleep(Duration::from_millis(5));
        }
        // Only now, this computer may use it.
        self.real_disk = None;
        if let Err(message) = rescued::collect(&self.claim.folder) {
            self.events.add(Event::Error { message });
        }
        self.write_share_notices(true);
        self.finish_log();
        remove_screen(&self.claim);
        // If this fails, the next claim does it.
        _ = run::return_state(&self.claim.folder);
        if !files::is_there(&self.claim.state()) {
            _ = real_disks::throw_away(&self.claim.folder);
        }
        // Has no effect on a machine that was saved.
        discard::discard_after_run(&self.claim);
    }
}
