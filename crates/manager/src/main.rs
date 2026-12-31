//! The command line of the manager.

/// Like that of the standard library. But names, paths and messages can come from a guest,
/// or from a machine that somebody else made, so nothing in them changes a terminal.
macro_rules! println {
    ($($text:tt)*) => {
        std::println!("{}", vblub_control::terminal::harmless(&format!($($text)*)))
    };
}

/// As [`println`]
macro_rules! eprintln {
    () => {
        std::eprintln!()
    };
    ($($text:tt)*) => {
        std::eprintln!("{}", vblub_control::terminal::harmless(&format!($($text)*)))
    };
}

use std::{
    collections::BTreeMap,
    env, fs,
    io::{self, BufRead, IsTerminal, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::mpsc::{self, Receiver, RecvTimeoutError},
    thread,
    time::{Duration, Instant},
};
use vblub_control::{Event, MachineState, Usage, advice::name_way, graphics, terminal};
use vblub_manager::{
    ACCEPT_ADVICE, Abilities, Ability, AssistantChoice, AssistantSettings, AssistantSetup,
    AssistantsFile, Automatic, CAN_HAND_OVER, ChosenDisk, CloneKind, Command, Condition,
    Controller, DEFAULT_NETWORK, Disk, DiskImage, Entry, Group, Host, HostNews, KnownMachines,
    Layout, Library, MAX_DISK_SIZE, MacAddress, Network, OPEN_WARNING, Often, Openness, Others,
    OwnAddresses, Preferences, PreferencesFile, Priority, Processor, Quality, REACH_WARNING,
    RealDiskNews, RealDiskState, RealDisks, Report, STATE_IS_USELESS, SerialLog, Settings,
    ShareState, SharedNetwork, Shrunk, Sound, StartFrom, System, ViewerSettings, Want, WentBack,
    api::{MachineInfo, Request},
    assistant_warnings, check_disc, date, disk_size, home_networks, in_words, included_firmware,
    is_about_versions, memory, quoted_name, rate, serve_assistant, size, space_warning, usb_advice,
};

const USAGE: &str = "\
Usage: vblub-manager [--folder FOLDER] [--program FILE] [COMMAND ...]

  --folder FOLDER  where the machines are, instead of the folder in the settings
                   of vBlub
  --program FILE   the program vblub, instead of the one next to this program
  --version        tells which version this is

Commands:
  create NAME [OPTIONS]
  change NAME [--name NEW] [OPTIONS]
  list             all machines, and what those use that run: percent of a
                   processor core of this computer, and data of drives and network;
                   also their speed, in percent of full speed, once it is measured
  show NAME        the settings of a machine
  start NAME [--from-disc] [--in-window]
                   starts a machine, or continues it if it was saved. With
                   --from-disc, it starts from the disc in its drive this once,
                   to repair the system or to install it again; a saved machine
                   cannot. With --in-window, the open window of vBlub does it, and
                   this program does not have to wait
  pause NAME       stops its time
  continue NAME    after `pause`
  pause-all, continue-all
                   all that run
  picture NAME FILE
                   writes the screen into a new file, in the format PPM
  reset NAME       like the reset button: the guest cannot save anything
  save NAME [--lose-versions]
                   saves a machine to disk and ends it; `start` continues it. With
                   --lose-versions, also if only its process still has your version
                   of a file in the shared folder; that is lost then, and also if
                   this computer shuts down before there was room for it
  serial NAME      what the guest sent to its first serial port, as far as it is
                   still known. Only for machines that this program started
  serial NAME TEXT sends a line there
  type NAME TEXT [--german]
  type NAME --file FILE [--german]
                   types a text or the contents of a file with the keyboard of the
                   machine; each line end is the Enter key. The system there must
                   have the US layout, or with --german the German one
  stop-typing NAME
  mute NAME on|off its speakers stay silent (on) until it ends or `off`, and its
                   system plays on without noticing. Only with --sound speakers
  vnc NAME         where programs for VNC (\"viewers\") on this computer find the
                   screen of a machine, and the PASSWORD that they ask for
  vnc NAME on|off [--port PORT] [--only-look|--use] [--us|--german]
                   lets them show the machine and use its keyboard and pointer (off),
                   or with --only-look only show it. --german says that the system
                   there has the German keyboard. Any change counts at once and
                   ends their connections
  vnc NAME --new-password
                   the old one is worth nothing any more
  assistant        for the settings of an AI assistant, which starts this itself: speaks
                   the Model Context Protocol (MCP) over standard input and output, and
                   uses the machines of the open window as far as `assistants` allows.
                   To connect Claude Code, enter this once in a terminal, with the
                   whole path of this program for PATH; after install.py on Linux,
                   that is ~/.local/bin/vblub-manager:
                     claude mcp add --scope user vblub -- PATH assistant
                   In the window, Settings, AI assistants has the line with the
                   path, and what the Claude app needs
  assistants       what AI assistants may do, and with which machines
  assistants on|off [--allow WHAT] [--forbid WHAT]
                   for all machines (off). WHAT is a list such as see,use of:
                     see         look at the screen
                     use         mouse and keyboard
                     power       start and stop, also without saving
                     snapshots   take them and go back to them
                     settings    memory, disks, internet, and the disc in the drive
                     delete      move machines to the trash
                     create      make machines, also copies of those they may use
                     own         do all of this with machines that they made
                     open        open machines to your home network, if
                                 `home-network` allows it
                     empty-trash everything in it is then GONE FOR GOOD
  assistants --machine NAME [on|off] [--allow WHAT] [--forbid WHAT]
                   the first six for one machine (off). Assistants can only do what
                   is allowed in both places. A change counts at once. An assistant
                   that can also run commands on this computer can do everything
                   that you can, whatever is off here
  start-group GROUP  starts its machines in their order; each gets its head
                   start before the next one follows
  save-group GROUP saves those of its machines that run
  shut-down NAME   presses the power button once. The system then asks on its
                   screen whether to shut down; the machine goes off after a yes
                   there. Programs that fill the screen can keep it from asking
  power-off NAME [--lose-versions]
                   like holding the power button: the guest cannot save anything.
                   --lose-versions as with `save`
  discard NAME     moves the saved state of a machine to the trash, so that it
                   starts from its disk
  check-disk NAME [--second]
                   looks for damage on the first or second hard disk of a machine
                   that is off, and tells how much of it is in use. Only reads, and
                   knows only Mac OS Standard and Mac OS Extended
  shrink-disk NAME [--second]
                   makes the file of a growing disk smaller by what the system does
                   not use, for example deleted files, and compares what it uses
                   with the old file, which is then GONE FOR GOOD. Needs room for
                   the new file meanwhile, and a disk on which check-disk finds
                   nothing wrong. What was there at the last snapshot, or when
                   somebody made a linked clone, keeps its space
  compact NAME     the same for all disks without looking at what is on them, so it
                   finds only what the guest filled with zeros, for example with
                   \"Erase Free Space\" of Disk Utility
  add-disk NAME GB [--fixed]
                   gives a machine a second hard disk, which is empty; its file
                   grows as it is filled, or has the full size from the start
  enlarge NAME GB [--second]
                   makes the first or second hard disk of a machine larger,
                   never smaller. The guest finds the new space behind its
                   partitions
  discard-changes NAME on|off
                   when on, everything that changes on the disks from then on is
                   LOST FOR GOOD at each shutdown, also after `power-off` or if
                   the machine crashes. Only `save` keeps it until the machine
                   continues. A disk of fixed size becomes a growing one
  clone NAME NEW [--full] [--keep-address]
                   creates a machine with the disks and settings of one that is
                   off, but without its forwarded ports, those that it reaches,
                   its shared folder, and its disk of this computer.
                   Both share what is on the disks now, which takes almost no
                   space, and neither needs the other. With --full, everything is
                   copied. The system sees a new network card, so set the network
                   up there once. In Mac OS X: System Preferences, Network, select
                   the old card (\"Not Connected\"), click the - button, then
                   Apply. With --keep-address, it is the same card; then use only
                   one of both machines at a time
  template NAME on|off
                   makes a machine a pattern for clones, which cannot start or
                   change, or a machine again
  detach NAME      copies what a machine shares with others into its own disks
  snapshot NAME TITLE
                   keeps the disks and the settings memory of a machine as they
                   are now; at most 50 for each machine. If it is on or saved, its
                   memory is kept, too, with all open programs. A machine that
                   runs stands still for a moment then, and its connections to
                   other computers break
  snapshots NAME   lists them with the space that they take, and which settings
                   were different then
  go-back NAME TITLE
                   gives the machine, which must be off or saved, the disks and
                   the settings memory of a snapshot. What it has now is kept as a
                   snapshot first. With memory, it also gets the hardware and the
                   disc of that time, and `start` continues it exactly there
  automatic-snapshots NAME hour|day|start|off [KEPT]
                   takes snapshots by itself: each hour or day while the machine
                   runs, or at each start. For the first two, it stands still for
                   some seconds and its connections break, as for `snapshot`. Only
                   the last ones stay (5); the oldest are DELETED FOR GOOD, also
                   those from before going back. Those that you took always stay
  delete-snapshot NAME TITLE
                   moves a snapshot to the trash; the disks stay as they are
  remove-disk NAME moves the second hard disk to the trash
  delete NAME [--lose-versions]
                   moves a machine to the trash; with --lose-versions, also if your
                   version of a file in the shared folder is only in its folder
  trash            what is in the trash, and how much space it takes until
                   somebody empties it
  sandbox on|off   whether machines are locked in (on): a guest that breaks out of
                   its machine then reaches only the files of that machine. On
                   Windows, it only cannot start programs: YOUR FILES ARE NOT
                   CLOSED OFF THERE. If sound or 3D pictures fail after an update
                   of your system, try it without. Counts from the next start of
                   each machine
  home-network on|off
                   whether machines may open forwarded ports to your home network
                   at all (off). While it is off, none does, whatever its own
                   --open-to says. Off closes those that are open within seconds,
                   also of machines that the window runs; on counts from the next
                   start of each machine
  empty-trash --forever
                   destroys everything in the trash; nothing else ever does that
  real-disks [--all]
                   the disks at this computer that a machine may read, such as the
                   hard disk of an old Mac on a USB adapter; see --real-disk. Only
                   lists them, and opens none. --all also names the others, and why
                   no machine ever gets them. On macOS and Linux
  accept NAME [--without]
                   for a machine that comes from elsewhere, such as from somebody
                   else. Until this, it starts without everything of yours that
                   its settings name, such as folders, discs and the internet;
                   `show` says what. This gives it these things, and the machine
                   counts as yours, until something else than vBlub lets it name
                   more. With --without, they go out of its settings
  accept --all     gives it to all such machines, for example after the folder of
                   the machines was moved to another disk or computer
  unmount-real-disk NAME
                   unmounts all volumes of the real disk that this machine has, so that
                   it can start. Never by force: if a program uses one, nothing
                   happens. Leave the disk plugged in
  without-real-disk NAME
                   lets a machine go on that stands still because its real disk is
                   missing. Every access of the guest to that disk fails then
  usb-devices [--all]
                   only on Linux: the USB sticks and disks that a machine may get as
                   a whole, and with --all also the other devices and why they stay
                   here. The window hands them over. That needs a helper that an
                   administrator installs once, with usb-helper.sh from the package
                   of vBlub
  help             this text; also with --help after any command
  quit             saves all machines that run

Options of create and change:
  --firmware FILE  ROM contents or ELF file; packages of vBlub contain OpenBIOS for
                   new machines without this option
  --system SYSTEM  mac-os-x, mac-os-9 or other (new machines); for warnings about
                   what does not suit it, and for the clock: only Mac OS 9
                   expects the local time in it
  --memory MB      size of the RAM, 1 to 2048 (new machines: 512)
  --processor KIND 7455 or 7400. New machines for Mac OS 9 have the 7400, because
                   9.1 is older than the 7455, all others the 7455
  --dvd FILE       image of a CD or DVD: a raw one (.iso, .cdr) or Apple's .dmg;
                   --no-dvd removes it. Both also change the disc of a machine
                   that runs, unless the guest uses it
  --boot-args TEXT arguments for the operating system; --no-boot-args leaves them
                   to the guest
  --gpu-rom FILE   ROM of a Mac Radeon, which decides the card: a 9700, or a 9000
                   Pro, the only one of both that Mac OS 9 has a driver for;
                   --no-gpu-rom goes back to the simple graphics card
  --network KIND   isolated: the guest gets an address, but there is nothing to
                   reach (new machines); nat: it also reaches the internet,
                   but neither this computer nor its neighbours, and nobody
                   reaches it; it uses this computer's connection, including
                   a VPN; host: it reaches only the ports of this computer that
                   --reach lists, so none without it, and it finds no names;
                   between: it reaches other machines of this library in
                   the network with the same name, and nothing else; none: no
                   cable is connected
  --network-name NAME
                   after --network between: which one (\"Machines\")
  --network-number NUMBER
                   the machine gets the address 10.0.3.NUMBER there; without it,
                   a free one from 1 to 250
  --quality KIND   of the connection: full (new machines), as fast as this
                   computer allows; dsl, isdn, modem or bad-wifi, as slow as in
                   the time of these systems. The shared folder gets slow, too
  --address IP     only with isolated, nat and host: the address that the machine
                   gets, a private one like 192.168.50.20. The first three numbers
                   are its network. --no-address goes back to the usual one
  --router IP, --name-server IP
                   only after --address, and in the same network: what the machine
                   is told as its router (the address that ends with .1) and for
                   looking up names (the router; up to three times). vBlub answers
                   at all of them
  --reach PORT, --reach PORT:PORT
                   only with host: the machine reaches this TCP port of this
                   computer at its router, which is 10.0.2.2; with two, the machine
                   uses the first one and the second one is ours; once for each,
                   --no-reach removes all. Programs on this computer often ask for
                   no password, so the machine, an old system that nobody repairs,
                   can do with them whatever you can
  --forward PORT:PORT
                   only with nat and host: programs on this computer that connect to the
                   first port of localhost reach the second one of the machine,
                   with TCP; once for each, --no-forwards removes all. Every
                   program and user of this computer reaches it then, and web
                   pages in a browser can try to
  --open-to RANGE  only with nat and --forward: opens these ports to all devices in the
                   network at home, too, for example 192.168.1.0/24; home stands
                   for the one that this computer is in now. In others the ports
                   stay closed. --not-open closes them again. Counts only after
                   `home-network on`
  --share FOLDER   only with isolated, nat and host: the machine can read everything in
                   this folder of this computer, but not change it. Not possible
                   with your home folder itself, folders of the system, and those
                   of vBlub. In Mac OS X: Go, Connect to Server, afp://10.0.2.4;
                   in Mac OS 9: Chooser, AppleShare, Server IP Address, 10.0.2.4;
                   then as a guest. --no-share ends it
  --mac ADDRESS    of the network card, for example 02:12:34:56:78:9a; every new
                   machine gets one of its own. A system on an existing disk
                   knows the card of its old machine: give it that address, or
                   set the network up there once, as after `clone`
  --sound KIND     none (new machines); speakers: what the guest plays is heard on
                   this computer
  --controller KIND
                   what a game controller of this computer does while you use the
                   machine in vBlub's window: none (new machines); keys: its
                   buttons press keys, for every game; gamepad: the machine has a
                   gamepad, for games that know one
  --usb-ports      two more USB ports, for devices of this computer; until
                   --no-usb-ports
  --priority KIND  normal (new machines); low: after the other programs of this
                   computer; lowest: only with what they leave. From the next
                   start of the machine
  --group GROUP    machines that start together; --no-group removes it from there
  --place NUMBER   where it starts in its group, 1 to 99 (1); equal ones follow
                   their names
  --head-start SECONDS
                   how long the next machine of the group waits, 0 to 600 (0)
  --lock           nothing can change, and the machine cannot be deleted, until
                   --unlock
Only of change:
  --real-disk NAME
                   the machine reads a disk of this computer, such as the hard disk
                   of an old Mac on a USB adapter; `real-disks` has the names. The
                   machine finds it as one more hard disk; Mac OS 9 only if a disk
                   program of Mac OS has prepared it. vBlub never writes to
                   it: what the machine changes there is forgotten when it is
                   switched off. Each start needs the same disk, not in use by
                   this computer, and the system can ask for the password of an
                   administrator. This computer itself may write to a disk as soon
                   as you plug it in; if it is your only copy, use an adapter with
                   write protection. Only on macOS and Linux. On Linux, the disk is
                   not back in the file manager by itself afterwards: click on it
                   there. --no-real-disk ends it
Only of create:
  --disk-size GB   size of the hard disk (20); its file grows as it is filled
  --fixed-disk     the file has the full size from the start
  --disk-image FILE
                   the disk is a copy of this image, with the same size: a raw
                   one, Apple's .dmg, or .qcow2 without a base. The image is only
                   read. The copy of a raw one takes almost no space at first
                   where the file system can share it
  --no-disk

Machines run as long as the program that started them: this one, another one, or
the window of vBlub. Commands for a machine that runs reach it in all of them.
Without a command, or while a machine runs that this program started, it reads
further commands from the standard input, one in each line. Names with spaces need
\"quotation marks\". At the end of the input, it saves the machines that it
started.";

/// After these, others should look at the files again.
const CHANGES: [&str; 24] = [
    "accept",
    "shrink-disk",
    "automatic-snapshots",
    "create",
    "change",
    "clone",
    "snapshot",
    "go-back",
    "delete-snapshot",
    "template",
    "detach",
    "enlarge",
    "add-disk",
    "remove-disk",
    "discard-changes",
    "discard",
    "compact",
    "delete",
    "empty-trash",
    "home-network",
    "sandbox",
    "start",
    "vnc",
    "assistants",
];

/// For those who know that versions of their files get lost with a machine
const LOSE_VERSIONS: &str = "--lose-versions";

const DEFAULT_MEMORY: u32 = 512;
const DEFAULT_DISK_SIZE: u64 = 20;
/// How long a message of a machine may wait
const TIME_PER_LOOK: Duration = Duration::from_millis(50);

/// What the host has told about a machine that it has
#[derive(Default)]
struct Machine {
    name: String,
    /// None until it has started
    state: Option<MachineState>,
    /// None until it was measured
    usage: Option<Usage>,
    openness: Option<Openness>,
    /// It can change the files in its shared folder.
    writes: bool,
    /// None if it does not use the speakers
    muted: Option<bool>,
}

struct Manager {
    library: Library,
    folder: PathBuf,
    program: PathBuf,
    /// The settings of vBlub, if there is a usual place for them
    preferences: Option<PreferencesFile>,
    /// By the names of their folders
    machines: BTreeMap<String, Machine>,
    /// Has the machines, so that they never wait for a command here
    host: Host,
    news: Receiver<(String, HostNews)>,
    /// What their first serial ports got
    serial: BTreeMap<String, SerialLog>,
    /// Whether other programs were let in, or that failed
    listens: bool,
}

/// A state for people
fn state_name(state: MachineState) -> &'static str {
    match state {
        MachineState::Running => "running",
        MachineState::Paused => "paused",
        MachineState::Off => "off",
        MachineState::Failed | MachineState::Unknown => "failed",
    }
}

fn report_real_disk(name: &str, news: &RealDiskNews) {
    let what = match news.state {
        RealDiskState::There => "the machine has its real disk",
        RealDiskState::Missing => {
            "its real disk is missing, and it stands still; plug the disk in again, or see \
             `without-real-disk`"
        }
        RealDiskState::Mounted => {
            "this computer uses its real disk, and it stands still; unmount the disk, but leave \
             it plugged in"
        }
        RealDiskState::Opening => "opening its real disk again",
        RealDiskState::Changed => {
            "its real disk has other contents than before, and it stands still; plug in the \
             right one, or see `without-real-disk`"
        }
        RealDiskState::GivenUp => "it goes on without its real disk",
    };
    let message = news.message.as_ref();
    let message = message.map_or(String::new(), |message| format!(" ({message})"));
    println!("{name}: {what}: {}{message}", news.disk);
}

/// What to ask another program for instead. None for what it does not do
fn request_of(command: Command) -> Option<Request> {
    Some(match command {
        Command::Pause => Request::Pause,
        Command::Resume | Command::ResumeForAssistant => Request::Resume,
        Command::Reset => Request::Reset,
        Command::AskToShutDown => Request::ShutDown,
        Command::Save => Request::Suspend,
        Command::PowerOff => Request::PowerOff,
        Command::Serial(text) => Request::Serial { text },
        Command::Snapshot(name) => Request::Snapshot { name },
        Command::StopTyping => Request::StopTyping,
        Command::Mute(muted) => Request::Mute { muted },
        Command::GoOnWithoutRealDisk => Request::GoOnWithoutRealDisk,
        Command::ChangeDisc(path) => Request::ChangeDisc { path },
        // These need more than one answer.
        Command::Type(..) | Command::TakePicture(_) => return None,
        Command::Input(_) | Command::LookAtPreferences => return None,
        // Only for the person at the window that has the machine
        Command::GiveUsb { .. } | Command::TakeUsbBack { .. } => return None,
        Command::GiveUpVersions => return None,
    })
}

/// What follows the name of a command
struct Arguments(std::vec::IntoIter<String>);

impl Arguments {
    fn value(&mut self, of: &str) -> Result<String, String> {
        self.0.next().ok_or_else(|| format!("{of} needs a value"))
    }

    /// The only argument that is left
    fn last(&mut self, of: &str) -> Result<String, String> {
        let value = self.value(of)?;
        self.end()?;
        Ok(value)
    }

    /// Whether the next one is [`LOSE_VERSIONS`]
    fn loses_versions(&mut self) -> bool {
        let is_there = self
            .0
            .as_slice()
            .first()
            .is_some_and(|one| one == LOSE_VERSIONS);
        if is_there {
            self.0.next();
        }
        is_there
    }

    fn end(&mut self) -> Result<(), String> {
        match self.0.next() {
            Some(other) => Err(format!("do not know what {other:?} means here")),
            None => Ok(()),
        }
    }
}

/// Splits a line at its spaces. Backslashes are ordinary characters, because
/// Windows has them in paths.
fn split(line: &str) -> Result<Vec<String>, String> {
    let mut words = Vec::new();
    let mut word: Option<String> = None;
    let mut is_quoted = false;
    for c in line.chars() {
        if c == '"' {
            is_quoted = !is_quoted;
            word.get_or_insert_default();
        } else if c.is_whitespace() && !is_quoted {
            words.extend(word.take());
        } else {
            word.get_or_insert_default().push(c);
        }
    }
    if is_quoted {
        return Err("a quotation mark is missing".into());
    }
    words.extend(word);
    Ok(words)
}

/// In GB
fn parse_disk_size(text: &str) -> Result<u64, String> {
    let size = text.parse().ok();
    size.filter(|size| (1..=MAX_DISK_SIZE).contains(size))
        .ok_or(format!(
            "the size of a disk must be 1 to {MAX_DISK_SIZE} GB"
        ))
}

/// The settings need complete paths, and a wrong one should be noticed now and
/// not when the machine starts.
fn existing_file(path: &str) -> Result<String, String> {
    let cannot_read = |error| format!("cannot read {path}: {error}");
    if !Path::new(path).metadata().map_err(cannot_read)?.is_file() {
        return Err(format!("{path} is not a file"));
    }
    complete_path(path)
}

fn complete_path(path: &str) -> Result<String, String> {
    let absolute = std::path::absolute(path);
    let absolute = absolute.map_err(|error| format!("cannot find {path}: {error}"))?;
    let text = absolute.to_str().map(String::from);
    text.ok_or_else(|| format!("{path} has characters that are not text"))
}

/// Applies an option of both `create` and `change`. Returns false for others.
fn apply(settings: &mut Settings, name: &str, arguments: &mut Arguments) -> Result<bool, String> {
    let mut file = || existing_file(&arguments.value(name)?);
    match name {
        "--firmware" => settings.firmware = file()?,
        "--dvd" => {
            let file = file()?;
            check_disc(Path::new(&file))?;
            settings.dvd = Some(file);
        }
        "--no-dvd" => settings.dvd = None,
        "--gpu-rom" => settings.gpu_rom = Some(file()?),
        "--no-gpu-rom" => settings.gpu_rom = None,
        "--boot-args" => settings.boot_arguments = Some(arguments.value(name)?),
        "--no-boot-args" => settings.boot_arguments = None,
        "--network" => {
            settings.network = match arguments.value(name)?.as_str() {
                "none" => Network::None,
                "isolated" => Network::Isolated,
                "nat" => Network::Nat,
                "between" => Network::Between,
                "host" => Network::Host,
                _ => {
                    return Err("--network must be isolated, nat, host, between or none".into());
                }
            };
            settings.shared_network = match settings.shared_network.take() {
                _ if settings.network != Network::Between => None,
                None => Some(SharedNetwork::new(DEFAULT_NETWORK)),
                old => old,
            };
        }
        "--network-name" | "--network-number" => {
            let value = arguments.value(name)?;
            let network = settings.shared_network.as_mut();
            let network = network.ok_or_else(|| format!("{name} needs --network between"))?;
            if name == "--network-name" {
                network.name = value;
            } else {
                let number = value.parse().ok().filter(|number| *number != 0);
                network.number = number.ok_or("--network-number must be 1 to 250")?;
            }
        }
        "--quality" => {
            let kind = arguments.value(name)?;
            let found = Quality::ALL.into_iter().find(|one| one.name() == kind);
            settings.quality =
                found.ok_or("--quality must be full, dsl, isdn, modem or bad-wifi")?;
        }
        "--address" | "--router" | "--name-server" => {
            let address = arguments.value(name)?.parse();
            let address = address.map_err(|_| format!("{name} must be like 192.168.50.20"))?;
            if name == "--address" {
                settings.addresses = Some(OwnAddresses {
                    machine: address,
                    router: None,
                    name_servers: vec![],
                });
                return Ok(true);
            }
            let own = settings.addresses.as_mut();
            let own = own.ok_or_else(|| format!("{name} needs an --address before it"))?;
            if name == "--router" {
                own.router = Some(address);
            } else {
                own.name_servers.push(address);
            }
        }
        "--no-address" => settings.addresses = None,
        "--reach" => settings.reach.push(arguments.value(name)?.parse()?),
        "--no-reach" => settings.reach.clear(),
        "--forward" => settings.forwards.push(arguments.value(name)?.parse()?),
        "--no-forwards" => settings.forwards.clear(),
        "--open-to" => {
            let network = arguments.value(name)?;
            settings.open_to = Some(if network == "home" {
                let networks = home_networks().map_err(|error| error.to_string())?;
                let near = networks.first();
                near.ok_or("this computer is in no home network now")?
                    .network
            } else {
                network.parse()?
            });
        }
        "--not-open" => settings.open_to = None,
        "--share" => settings.shared_folder = Some(complete_path(&arguments.value(name)?)?),
        "--no-share" => settings.shared_folder = None,
        "--priority" => {
            let kind = arguments.value(name)?;
            let found = Priority::ALL.into_iter().find(|one| one.name() == kind);
            settings.priority = found.ok_or("--priority must be normal, low or lowest")?;
        }
        "--controller" => {
            let kind = arguments.value(name)?;
            let found = Controller::ALL.into_iter().find(|one| one.name() == kind);
            settings.controller = found.ok_or("--controller must be none, keys or gamepad")?;
        }
        "--usb-ports" => settings.usb_ports = true,
        "--no-usb-ports" => settings.usb_ports = false,
        "--sound" => {
            settings.sound = match arguments.value(name)?.as_str() {
                "none" => Sound::None,
                "speakers" => Sound::Speakers,
                _ => return Err("--sound must be none or speakers".into()),
            };
        }
        "--mac" => settings.mac_address = MacAddress::try_from(arguments.value(name)?)?,
        "--memory" => {
            let memory = arguments.value(name)?.parse();
            settings.memory = memory.map_err(|_| "--memory must be 1 to 2048")?;
        }
        "--processor" => {
            let kind = arguments.value(name)?;
            let found = Processor::ALL.into_iter().find(|one| one.name() == kind);
            settings.processor = found.ok_or("--processor must be 7455 or 7400")?;
        }
        "--group" => {
            let name = arguments.value(name)?;
            match &mut settings.group {
                Some(group) => group.name = name,
                none => *none = Some(Group::new(name)),
            }
        }
        "--no-group" => settings.group = None,
        "--lock" => settings.locked = true,
        "--unlock" => settings.locked = false,
        "--system" => {
            let value = arguments.value(name)?;
            let system = System::from_name(&value);
            settings.system = system.ok_or("--system must be mac-os-x, mac-os-9 or other")?;
        }
        "--place" | "--head-start" => {
            let number = arguments.value(name)?.parse();
            let number = number.map_err(|_| format!("{name} needs a number"))?;
            let group = settings.group.as_mut();
            let group = group.ok_or_else(|| format!("{name} needs a --group before it"))?;
            if name == "--place" {
                group.place = number;
            } else {
                group.head_start = number;
            }
        }
        _ => return Ok(false),
    }
    Ok(true)
}

const NOT_ALLOWED: &str = "vBlub opens no machine to your home network. `home-network on` \
                           allows it";

/// Each time that somebody opens ports to a network, or those of this computer to
/// the machine
fn warn_of_opening(old: Option<&Settings>, new: &Settings, may_open: bool) {
    let was_reached = |port| old.is_some_and(|old| old.reach.contains(port));
    if new.reach.iter().any(|port| !was_reached(port)) {
        println!("warning:    {REACH_WARNING}");
    }
    if let Some(network) = new.open_to
        && old.and_then(|old| old.open_to) != Some(network)
    {
        if may_open {
            println!("warning:    The forwarded ports are open to {network}. {OPEN_WARNING}");
        } else {
            println!("The forwarded ports stay closed to {network}: {NOT_ALLOWED}");
        }
    }
}

fn print_settings(
    entry: &Entry,
    condition: &str,
    open_to: &str,
    is_muted: bool,
) -> Result<(), String> {
    let settings = entry.settings.as_ref().map_err(String::clone)?;
    let none = || "-".to_string();
    let place = |file| entry.folder.join(file).display().to_string();
    let disk = settings.disk.file().map(place);
    let second_disk = settings.second_disk.second_file().map(place);
    println!("name:       {}", settings.name);
    println!("state:      {condition}");
    println!("system:     {}", settings.system.label());
    println!("locked:     {}", if settings.locked { "yes" } else { "no" });
    println!("folder:     {}", entry.folder.display());
    println!("firmware:   {}", settings.firmware);
    println!("memory:     {}", memory(settings.memory));
    println!("processor:  {}", settings.processor.name());
    println!("disk:       {}", disk.unwrap_or_else(none));
    println!("disk 2:     {}", second_disk.unwrap_or_else(none));
    let real_disk = settings.real_disk.as_ref().map(ToString::to_string);
    println!("real disk:  {}", real_disk.unwrap_or_else(none));
    println!("network:    {}", settings.network_text());
    println!("quality:    {}", settings.quality.name());
    println!("addresses:  {}", settings.addresses_text());
    println!("reaches:    {}", settings.reach_text());
    println!("forwards:   {}", settings.forwards_text());
    println!("open to:    {open_to}");
    println!(
        "share:      {}",
        settings.shared_folder.clone().unwrap_or_else(none)
    );
    println!("mac:        {}", settings.mac_address);
    let muted = if is_muted { ", muted" } else { "" };
    println!("sound:      {}{muted}", settings.sound.name());
    println!("controller: {}", settings.controller.name());
    println!(
        "usb-ports:  {}",
        if settings.usb_ports { "yes" } else { "no" }
    );
    println!("priority:   {}", settings.priority.name());
    println!("dvd:        {}", settings.dvd.clone().unwrap_or_else(none));
    let arguments = settings.boot_arguments.clone();
    println!("boot-args:  {}", arguments.unwrap_or_else(none));
    println!(
        "gpu-rom:    {}",
        settings.gpu_rom.clone().unwrap_or_else(none)
    );
    let group = settings.group.as_ref().map(|group| {
        let Group {
            name,
            place,
            head_start,
        } = group;
        format!("{name}, place {place}, head start {head_start} seconds")
    });
    println!("group:      {}", group.unwrap_or_else(none));
    Ok(())
}

/// Without the password
fn describe_viewers(viewers: ViewerSettings) -> String {
    if !viewers.is_on {
        return "off".into();
    }
    let what = match viewers.only_looks {
        true => "only looking",
        false => "looking and using",
    };
    let keyboard = viewers.layout.name();
    let port = viewers.port;
    format!("port {port} of this computer, {what}, {keyboard} keyboard")
}

fn yes_or_no(is_so: bool) -> &'static str {
    if is_so { "yes" } else { "no" }
}

fn describe_abilities(abilities: &Abilities) -> String {
    let names: Vec<_> = abilities.iter().map(|ability| ability.name()).collect();
    match names.is_empty() {
        true => "nothing".into(),
        false => names.join(", "),
    }
}

/// The switches that belong to no machine, with their names here
fn other_switches(all: &mut AssistantSettings) -> [(&'static str, &mut bool); 4] {
    [
        ("create", &mut all.creates),
        ("own", &mut all.uses_own),
        ("open", &mut all.opens_machines),
        ("empty-trash", &mut all.empties_trash),
    ]
}

/// Reads `on`, `off`, `--allow` and `--forbid`. `switch` changes what has this name, or
/// says that there is none.
fn read_switches(
    mut options: Arguments,
    is_on: &mut bool,
    mut switch: impl FnMut(&str, bool) -> bool,
) -> Result<(), String> {
    while let Some(option) = options.0.next() {
        match option.as_str() {
            "on" => *is_on = true,
            "off" => *is_on = false,
            "--allow" | "--forbid" => {
                for name in options.value(&option)?.split(',') {
                    if !switch(name, option == "--allow") {
                        return Err(format!("{option} does not know {name:?} here"));
                    }
                }
            }
            _ => return Err(format!("assistants has no option {option}")),
        }
    }
    Ok(())
}

fn switch_ability(abilities: &mut Abilities, name: &str, is_allowed: bool) -> bool {
    let ability = Ability::ALL.into_iter().find(|one| one.name() == name);
    if let Some(ability) = ability {
        if is_allowed {
            abilities.insert(ability);
        } else {
            abilities.remove(&ability);
        }
    }
    ability.is_some()
}

fn still_open(problem: &str) -> String {
    format!(
        "STILL OPEN to your home network, as closing failed ({problem}); `save` ends the \
         machine and closes it"
    )
}

/// What a machine that should be open or closed has answered
fn report_openness(name: &str, openness: &Openness) {
    match openness {
        Openness::Private => {}
        Openness::Open => println!("{name}: open to your home network"),
        Openness::Closed => println!("{name}: closed to your home network"),
        Openness::StillOpen(problem) => {
            eprintln!("{name}: {}", still_open(problem));
        }
    }
}

/// The same as [`Manager::ask`] for a machine that another program has
fn ask_other(others: &mut Others, id: &str, command: Command) -> Result<(), String> {
    match command {
        Command::Type(text, layout) => {
            let name = others.machine(id).map(|one| one.name.clone());
            let left = others.type_text(id, text, layout)?;
            report_typing(&name.unwrap_or_default(), left);
            Ok(())
        }
        Command::TakePicture(path) => others.take_picture(id, &path),
        command => {
            let request = request_of(command);
            others.ask(id, request.ok_or("another program cannot do that")?)
        }
    }
}

/// Shows how much is done if somebody looks.
fn with_progress<T>(what: &str, work: impl FnOnce(&mut dyn FnMut(u64, u64) -> bool) -> T) -> T {
    let shows_progress = io::stderr().is_terminal();
    let mut last = None;
    let result = work(&mut |done, all| {
        let percent = (100.0 * done as f64 / all.max(1) as f64) as u32;
        if shows_progress && last.replace(percent) != Some(percent) {
            eprint!("\r{what}: {percent} %");
        }
        true
    });
    if last.is_some() && shows_progress {
        eprintln!();
    }
    result
}

fn report_typing(name: &str, left: usize) {
    match left {
        0 => println!("{name}: the text was typed"),
        left => println!("{name}: typing stopped with {left} keys left"),
    }
}

impl Manager {
    fn create_from_image(&self, settings: &Settings, image: &Path) -> Result<Entry, String> {
        if !DiskImage::check(image)?.has_partitions {
            eprintln!(
                "{} has no partition table, so the machine may not start from it",
                image.display()
            );
        }
        with_progress("copying the disk", |go_on| {
            self.library.create_from_image(settings, image, go_on)
        })
    }

    fn check_disk(&self, entry: &Entry, is_second: bool) -> Result<(), String> {
        let found = with_progress("looking at the disk", |go_on| {
            self.library.check_disk(entry, is_second, go_on)
        })?;
        let found = found.ok_or("cancelled")?;
        println!("{}. {}", found.condition.title(), found.condition.advice());
        for finding in &found.findings {
            println!("  {finding}");
        }
        let used = match found.used {
            Some(used) => format!("{} used by the machine", disk_size(used)),
            None => "nobody can say how much the machine uses".into(),
        };
        println!(
            "{}, {used}, {} on this computer",
            disk_size(found.size),
            disk_size(found.files)
        );
        if found.can_give_back > 0 {
            println!(
                "shrink-disk can give {} back",
                disk_size(found.can_give_back)
            );
        }
        Ok(())
    }

    fn shrink_disk(&self, entry: &Entry, is_second: bool) -> Result<(), String> {
        let result = with_progress("shrinking the disk", |go_on| {
            self.library.shrink_disk(entry, is_second, go_on)
        })?;
        match result {
            Shrunk::Done { old, new } => println!("{}, before {}", disk_size(new), disk_size(old)),
            Shrunk::Cancelled => return Err("cancelled".into()),
            Shrunk::Refused(condition) => {
                return Err(format!(
                    "nothing was changed, because it is not certain what is empty. {}. {}",
                    condition.title(),
                    condition.advice()
                ));
            }
        }
        Ok(())
    }

    fn create(&self, mut arguments: Arguments) -> Result<(), String> {
        let name = arguments.value("create")?;
        let mut settings = Settings {
            memory: DEFAULT_MEMORY,
            ..Settings::new(name, System::Other, String::new())
        };
        let mut size = None;
        let mut image = None;
        let mut has_processor = false;
        while let Some(name) = arguments.0.next() {
            match name.as_str() {
                "--fixed-disk" => settings.disk = Disk::Fixed,
                "--no-disk" => settings.disk = Disk::None,
                "--disk-size" => {
                    size = Some(parse_disk_size(&arguments.value(&name)?)?);
                }
                "--disk-image" => image = Some(arguments.value(&name)?),
                _ if apply(&mut settings, &name, &mut arguments)? => {
                    has_processor |= name == "--processor";
                }
                _ => return Err(format!("create has no option {name}")),
            }
        }
        if !has_processor {
            settings.processor = settings.system.suggested_processor();
        }
        if settings.firmware.is_empty() {
            let included = included_firmware(&self.program);
            let included = included.ok_or("--firmware is missing")?;
            settings.firmware = self.library.keep_firmware(&included)?;
        }
        let entry = match image {
            None => {
                let size = size.unwrap_or(DEFAULT_DISK_SIZE);
                let free = self.library.free_space();
                let entry = self.library.create(&settings, size << 30)?;
                if settings.disk == Disk::Growing
                    && let Some(warning) = space_warning(size, true, free)
                {
                    eprintln!("{warning}");
                }
                entry
            }
            Some(_) if size.is_some() || settings.disk != Disk::Growing => {
                return Err("--disk-image goes without other options for the disk".into());
            }
            Some(image) => {
                settings.disk = Disk::Fixed;
                self.create_from_image(&settings, Path::new(&image))?
            }
        };
        println!("created {}", entry.folder.display());
        warn_of_opening(None, &settings, self.may_open());
        Ok(())
    }

    fn change(&mut self, mut arguments: Arguments) -> Result<(), String> {
        let entry = self.library.find(&arguments.value("change")?)?;
        let mut settings = entry.settings.clone()?;
        while let Some(name) = arguments.0.next() {
            if name == "--name" {
                settings.name = arguments.value(&name)?;
            } else if name == "--no-real-disk" {
                settings.real_disk = None;
            } else if name == "--real-disk" {
                let disk = self.find_real_disk(&arguments.value(&name)?)?;
                settings.real_disk = Some(disk);
            } else if !apply(&mut settings, &name, &mut arguments)? {
                return Err(format!("change has no option {name}"));
            }
        }
        let mut others = self.others_for(&entry.id);
        let is_elsewhere = others.machine(&entry.id).is_some();
        if is_elsewhere || self.machines.contains_key(&entry.id) {
            let mut old = entry.settings.clone()?;
            old.dvd.clone_from(&settings.dvd);
            if settings != old {
                return Err("while a machine runs, only its disc can change".into());
            }
            let command = Command::ChangeDisc(settings.dvd);
            return match is_elsewhere {
                true => ask_other(&mut others, &entry.id, command),
                false => self.ask(&entry.id, command),
            };
        }
        self.library.change(&entry, &settings)?;
        warn_of_opening(entry.settings.as_ref().ok(), &settings, self.may_open());
        Ok(())
    }

    fn use_viewers(&self, mut arguments: Arguments) -> Result<(), String> {
        let entry = self.library.find(&arguments.value("vnc")?)?;
        let options: Vec<_> = arguments.0.collect();
        if options == ["--new-password"] {
            self.library.renew_viewer_password(&entry)?;
            println!("there is a new password, which `vnc` with only the name shows");
            return Ok(());
        }
        if options == ["off"] {
            // Also if the file with the rest is damaged
            let mut viewers = self.library.viewers(&entry).unwrap_or(ViewerSettings {
                is_on: false,
                port: 0,
                only_looks: false,
                layout: Layout::Us,
            });
            viewers.is_on = false;
            self.library.set_viewers(&entry, &viewers)?;
            println!("no viewer can connect; those that are connected end within a second");
            return Ok(());
        }
        let mut viewers = self.library.viewers(&entry)?;
        if options.is_empty() {
            return self.print_viewers(&entry, viewers);
        }
        let mut options = Arguments(options.into_iter());
        while let Some(option) = options.0.next() {
            match option.as_str() {
                "on" => viewers.is_on = true,
                "off" => viewers.is_on = false,
                "--port" => {
                    let port = options.value(&option)?.parse();
                    viewers.port = port.map_err(|_| "--port must be 1024 to 65535")?;
                }
                "--only-look" => viewers.only_looks = true,
                "--use" => viewers.only_looks = false,
                "--us" => viewers.layout = Layout::Us,
                "--german" => viewers.layout = Layout::German,
                _ => return Err(format!("vnc has no option {option}")),
            }
        }
        self.library.set_viewers(&entry, &viewers)?;
        println!("{}", describe_viewers(viewers));
        println!("`vnc` with only the name shows the address and the password");
        Ok(())
    }

    /// The only place that shows the password
    fn print_viewers(&self, entry: &Entry, viewers: ViewerSettings) -> Result<(), String> {
        let port = viewers.port;
        let is_on = viewers.is_on;
        println!("vnc:        {}", describe_viewers(viewers));
        if !is_on {
            return Ok(());
        }
        if !self.wants_of(entry).is_empty() {
            // Accepting it also makes a new password.
            println!(
                "address:    none: nobody can connect until you accept this machine and then \
                 start it"
            );
            self.print_wants(entry, "until you accept it, the machine starts without");
            return Ok(());
        }
        let password = self.library.viewer_password(entry)?;
        println!("address:    vnc://127.0.0.1:{port}, while the machine runs");
        println!("password:   {}", password.unwrap_or_default());
        println!(
            "Only this computer can connect. VNC encrypts nothing, so come from another one \
             through SSH: `ssh -N -L {port}:127.0.0.1:{port} USER@COMPUTER` there, and then the \
             same address."
        );
        Ok(())
    }

    fn assistants_file(&self) -> Result<AssistantsFile, String> {
        let file = self.preferences.as_ref().map(AssistantsFile::beside);
        Ok(file.ok_or("there is no usual place for the settings of vBlub here")?)
    }

    fn describe_assistants(&self, entry: &Entry) -> String {
        let all = self.assistants_file().and_then(|file| file.read());
        let (all, own) = match (all, self.library.assistants(entry)) {
            (Ok(all), Ok(own)) => (all, own),
            (Err(problem), _) | (_, Err(problem)) => return format!("off: {problem}"),
        };
        let choice = own.choice(&all);
        if !choice.is_on {
            return "off".into();
        }
        let mut text = describe_abilities(&choice.abilities);
        if own.is_made_by_assistant() {
            text += " (an assistant made it)";
        }
        if !all.is_on {
            text += ", but `assistants off` stops all of it";
        } else if !choice.abilities.is_subset(&all.abilities) {
            text += ", but for all machines only ";
            text += &describe_abilities(&all.abilities);
        }
        text
    }

    fn use_assistants(&self, arguments: Arguments) -> Result<(), String> {
        let mut options: Vec<_> = arguments.0.collect();
        let file = self.assistants_file()?;
        if options.first().is_some_and(|option| option == "--machine") {
            let mut options = Arguments(options.split_off(1).into_iter());
            let entry = self.library.find(&options.value("--machine")?)?;
            return self.use_assistants_of(&entry, options, &file);
        }
        if options == ["off"] {
            // Also if the file is damaged
            file.switch_off()?;
            println!("assistants may do nothing; those that are connected end within a second");
            return Ok(());
        }
        let mut all = file.read()?;
        if !options.is_empty() {
            let apply = |all: &mut AssistantSettings| {
                let mut is_on = all.is_on;
                let options = Arguments(options.clone().into_iter());
                let result = read_switches(options, &mut is_on, |name, is_allowed| {
                    for (own, switch) in other_switches(all) {
                        if own == name {
                            *switch = is_allowed;
                            return true;
                        }
                    }
                    switch_ability(&mut all.abilities, name, is_allowed)
                });
                all.is_on = is_on;
                result
            };
            // Before anything of it is changed
            apply(&mut all)?;
            all = file.change(|all| _ = apply(all))?;
        }
        println!("assistants: {}", if all.is_on { "on" } else { "off" });
        println!("all:        {}", describe_abilities(&all.abilities));
        for (name, switch) in other_switches(&mut all) {
            println!("{:<12}{}", format!("{name}:"), yes_or_no(*switch));
        }
        for entry in self.library.list()? {
            println!("{}: {}", entry.id, self.describe_assistants(&entry));
        }
        Ok(())
    }

    fn use_assistants_of(
        &self,
        entry: &Entry,
        options: Arguments,
        file: &AssistantsFile,
    ) -> Result<(), String> {
        let options: Vec<_> = options.0.collect();
        if options == ["off"] {
            // Also if the files are damaged
            let old = self.library.assistants(entry).unwrap_or_default();
            let all = file.read().unwrap_or_default();
            let mut choice = old.choice(&all);
            choice.is_on = false;
            self.library.change_assistants(entry, &choice, &all)?;
        } else if !options.is_empty() {
            let all = file.read()?;
            let mut choice = self.library.assistants(entry)?.choice(&all);
            let AssistantChoice { is_on, abilities } = &mut choice;
            let options = Arguments(options.into_iter());
            read_switches(options, is_on, |name, is_allowed| {
                switch_ability(abilities, name, is_allowed)
            })?;
            self.library.change_assistants(entry, &choice, &all)?;
        }
        println!("assistants: {}", self.describe_assistants(entry));
        let choice = self.library.assistants(entry)?.choice(&file.read()?);
        if choice.is_on && choice.abilities.contains(&Ability::Use) {
            for warning in entry.settings.iter().flat_map(assistant_warnings) {
                println!("warning:    {warning}");
            }
        }
        Ok(())
    }

    fn may_open(&self) -> bool {
        let file = self.preferences.as_ref();
        file.is_some_and(|file| file.allowed().home_network)
    }

    /// Whom a machine is open to, and whether that is so
    fn describe_openness(&self, entry: &Entry, others: &Others) -> Result<String, String> {
        let settings = entry.settings.as_ref().map_err(String::clone)?;
        let network = settings.open_text();
        if settings.open_to.is_none() {
            return Ok(network);
        }
        let own = self.machines.get(&entry.id);
        let own = own.and_then(|machine| machine.openness.as_ref());
        // Before its first state, nobody knows it.
        let other = others.machine(&entry.id).filter(|one| one.state.is_some());
        if let Some(openness) = own.or(other.map(|one| &one.openness)) {
            return Ok(match openness {
                Openness::Private | Openness::Open => network,
                Openness::Closed if self.may_open() => {
                    format!("{network}, but closed until the next start")
                }
                Openness::Closed => format!("{network}, but closed: {NOT_ALLOWED}"),
                Openness::StillOpen(problem) => format!("{network}, {}", still_open(problem)),
            });
        }
        Ok(if self.may_open() {
            network
        } else if self.library.condition(entry)? == Condition::InUse {
            // Only the one that runs it knows what it answered.
            format!("{network}, which is not allowed; the manager that runs it has to close it")
        } else {
            format!("{network}, but closed: {NOT_ALLOWED}")
        })
    }

    fn list_usb_devices(&self, all: bool) -> Result<(), String> {
        // Other systems tell their devices, too, but no machine gets one.
        if !CAN_HAND_OVER {
            return Err("so far, vBlub can give USB devices to a machine only on Linux".into());
        }
        let devices = self.library.usb_devices()?;
        if let Some(advice) = usb_advice() {
            println!("{advice}");
        }
        if devices.offered.is_empty() {
            println!("no USB stick or disk that a machine may get");
        }
        for device in devices.offered {
            let (vendor, product) = (device.vendor, device.product);
            let socket = device
                .socket
                .map(|socket| format!(", at USB socket {socket}"));
            let (name, socket) = (quoted_name(&device.name), socket.unwrap_or_default());
            println!("{vendor:04x}:{product:04x} {name}{socket}");
            for place in device.mounted {
                println!("  this computer uses it: {}", quoted_name(&place));
            }
        }
        if all {
            for device in devices.refused {
                println!("never {}: {}", quoted_name(&device.name), device.why);
            }
        }
        Ok(())
    }

    /// By the name that the system has for it now
    fn find_real_disk(&self, name: &str) -> Result<ChosenDisk, String> {
        let RealDisks { offered, refused } = self.library.real_disks()?;
        if let Some(disk) = refused.iter().find(|disk| disk.name == name) {
            return Err(format!("no machine can get {name}: {}", disk.why));
        }
        let disk = offered.iter().find(|disk| disk.name == name);
        let disk = disk.ok_or_else(|| format!("there is no disk {name}; see `real-disks`"))?;
        Ok(ChosenDisk::new(disk))
    }

    fn list_real_disks(&self, all: bool) -> Result<(), String> {
        let disks = self.library.real_disks()?;
        if disks.offered.is_empty() {
            println!("no disk that a machine may get");
        }
        for disk in disks.offered {
            println!(
                "{}: {}, {} by {}",
                disk.name,
                disk.model,
                size(disk.size),
                disk.bus
            );
            if let Some(serial) = disk.serial {
                println!("  serial number {serial}");
            }
            if !disk.partitions.is_empty() {
                println!("  partitions: {}", disk.partitions.join(", "));
            }
            for place in disk.mounted {
                println!("  this computer uses it: {place}");
            }
        }
        if all {
            for disk in disks.refused {
                println!("never {} ({}): {}", disk.name, disk.model, disk.why);
            }
        }
        Ok(())
    }

    fn allow_home_network(&mut self, is_allowed: bool) -> Result<(), String> {
        let file = self.preferences.as_ref();
        let file = file.ok_or("there is no usual place for the settings of vBlub here")?;
        file.change(|all| all.allowed.home_network = is_allowed)?;
        if is_allowed {
            println!(
                "machines with --open-to are open to your home network from their next start on"
            );
            println!("warning:    {OPEN_WARNING}");
            return Ok(());
        }
        let ids: Vec<_> = self.machines.keys().cloned().collect();
        for id in ids {
            // One that has just ended is closed, too.
            _ = self.ask(&id, Command::LookAtPreferences);
        }
        let mut others = self.others();
        for (name, openness) in others.close_to_home() {
            report_openness(
                &name,
                &match openness {
                    Openness::Open => {
                        Openness::StillOpen("the program that runs it does not answer".into())
                    }
                    openness => openness,
                },
            );
        }
        for problem in &others.problems {
            eprintln!("another program may still have open machines: {problem}");
        }
        println!("no machine opens a port to your home network");
        Ok(())
    }

    fn describe(&self, entry: &Entry, others: &Others) -> Result<String, String> {
        if let Some(state) = self.state(&entry.id) {
            return Ok(state_name(state).into());
        }
        if let Some(machine) = others.machine(&entry.id) {
            let state = machine.state.map_or("starting", state_name);
            return Ok(format!("{state} in another program"));
        }
        Ok(match self.library.condition(entry)? {
            Condition::Off if entry.settings.as_ref().is_ok_and(|own| own.template) => "template",
            Condition::Off => "off",
            Condition::Saved => "saved",
            Condition::InUse => "used by another manager, or still saving itself",
        }
        .into())
    }

    fn list(&self) -> Result<(), String> {
        let others = self.others();
        for entry in self.library.list()? {
            match &entry.settings {
                Ok(settings) => {
                    let state = self.describe(&entry, &others)?;
                    let usage = self.machines.get(&entry.id).and_then(|one| one.usage);
                    let other = others.machine(&entry.id);
                    let usage = usage.or(other.and_then(|one| one.usage));
                    let usage = usage.map(|usage| {
                        let speed = usage.speed.map(|speed| format!(", speed {speed} %"));
                        format!(
                            ", processor {} %, disks {}, network {}{}",
                            usage.processor,
                            rate(usage.disks),
                            rate(usage.network),
                            speed.unwrap_or_default()
                        )
                    });
                    println!("{}: {state}{}", settings.name, usage.unwrap_or_default());
                }
                Err(problem) => println!("{}: {problem}", entry.name()),
            }
        }
        Ok(())
    }

    /// Pauses or continues all that run. A problem with one does not keep
    /// the others.
    fn change_all(&mut self, pause: bool) -> Result<(), String> {
        let state = match pause {
            true => MachineState::Running,
            false => MachineState::Paused,
        };
        let machines = self.machines.iter();
        let machines = machines.filter(|(_, machine)| machine.state == Some(state));
        let machines: Vec<_> = machines
            .map(|(id, machine)| (id.clone(), machine.name.clone()))
            .collect();
        let mut problems = vec![];
        for (id, name) in machines {
            let command = if pause {
                Command::Pause
            } else {
                Command::Resume
            };
            if let Err(problem) = self.ask(&id, command) {
                problems.push(format!("{name}: {problem}"));
            }
        }
        let mut others = self.others();
        let is_meant = |one: &&MachineInfo| {
            one.state == Some(state) && !self.machines.contains_key(&one.machine)
        };
        let machines: Vec<_> = others.machines().filter(is_meant).cloned().collect();
        for machine in machines {
            let request = if pause {
                Request::Pause
            } else {
                Request::Resume
            };
            if let Err(problem) = others.ask(&machine.machine, request) {
                problems.push(format!("{}: {problem}", machine.name));
            }
        }
        match problems.is_empty() {
            true => Ok(()),
            false => Err(problems.join("; ")),
        }
    }

    fn type_text(&mut self, mut arguments: Arguments) -> Result<(), String> {
        let name = arguments.value("type")?;
        let text = match arguments.value(&name)? {
            option if option == "--file" => {
                let path = arguments.value(&option)?;
                fs::read_to_string(&path)
                    .map_err(|error| format!("cannot read {path} as text: {error}"))?
            }
            text => text,
        };
        let layout = match arguments.0.next().as_deref() {
            None => Layout::Us,
            Some("--german") => Layout::German,
            Some(other) => return Err(format!("type has no option {other}")),
        };
        arguments.end()?;
        self.tell(&name, Command::Type(text, layout))
    }

    /// The other programs that have machines now
    fn others(&self) -> Others {
        let program = concat!("vblub-manager ", env!("CARGO_PKG_VERSION"));
        let file = self.preferences.as_ref();
        file.map_or_else(Others::default, |file| {
            Others::find(&file.api_folder(), &self.folder, program)
        })
    }

    /// The same, but nobody is asked if this program has the machine itself.
    fn others_for(&self, id: &str) -> Others {
        match self.machines.contains_key(id) {
            true => Others::default(),
            false => self.others(),
        }
    }

    /// Lets others find this program, before it has its first machine.
    fn listen(&mut self) {
        if let Some(file) = &self.preferences
            && !self.listens
        {
            self.listens = true;
            self.host.use_library(self.folder.clone(), false);
            if let Err(problem) = self.host.listen(file.api_folder())() {
                eprintln!("other programs cannot use the machines of this one: {problem}");
            }
        }
    }

    /// With `save` or `power-off`
    fn end_machine(&mut self, mut arguments: Arguments, command: Command) -> Result<(), String> {
        let name = arguments.value("save and power-off")?;
        let loses = arguments.loses_versions();
        arguments.end()?;
        if loses {
            let entry = self.library.find(&name)?;
            if !self.machines.contains_key(&entry.id) {
                return Err(format!(
                    "{LOSE_VERSIONS} is only for machines of this program; the window of vBlub \
                     asks the same question"
                ));
            }
            self.ask(&entry.id, Command::GiveUpVersions)?;
        }
        let result = self.tell(&name, command);
        result.map_err(|problem| match is_about_versions(&problem) {
            true => format!("{problem}. {LOSE_VERSIONS} ends it anyway"),
            false => problem,
        })
    }

    /// Lets a machine that runs do something, and waits for it.
    fn tell(&mut self, name: &str, command: Command) -> Result<(), String> {
        let entry = self.library.find(name)?;
        self.tell_id(&entry, name, command)
    }

    fn tell_id(&mut self, entry: &Entry, name: &str, command: Command) -> Result<(), String> {
        if self.machines.contains_key(&entry.id) {
            return self.ask(&entry.id, command);
        }
        let mut others = self.others();
        if others.machine(&entry.id).is_some() {
            return ask_other(&mut others, &entry.id, command);
        }
        if self.library.condition(entry)? != Condition::InUse {
            return Err(format!("{name} does not run"));
        }
        let problems: String = others
            .problems
            .iter()
            .map(|text| format!("; {text}"))
            .collect();
        Err(format!(
            "{name} is used by a program that cannot be asked, or is still saving itself{problems}"
        ))
    }

    fn ask(&mut self, id: &str, command: Command) -> Result<(), String> {
        let gone = || Err("the machine does not run any more".into());
        self.ask_if_here(id, command).unwrap_or_else(gone)
    }

    /// None if it had ended before; then its reports have said why.
    fn ask_if_here(&mut self, id: &str, command: Command) -> Option<Result<(), String>> {
        let result = self.host.ask(id, command);
        // What it has reported meanwhile
        self.look_after_machines();
        result
    }

    fn state(&self, id: &str) -> Option<MachineState> {
        self.machines.get(id)?.state
    }

    fn start(&mut self, mut arguments: Arguments) -> Result<(), String> {
        let name = arguments.value("start")?;
        let (mut in_window, mut from) = (false, StartFrom::Usual);
        for option in arguments.0 {
            match option.as_str() {
                "--in-window" => in_window = true,
                "--from-disc" => from = StartFrom::Disc,
                _ => return Err(format!("start has no option {option}")),
            }
        }
        let entry = self.library.find(&name)?;
        if self.machines.contains_key(&entry.id) {
            return Err(format!("{name} runs already"));
        }
        let mut others = self.others();
        if others.machine(&entry.id).is_some() {
            return Err(format!("{name} runs already, in another program"));
        }
        if in_window {
            return others.start(&entry.id, from);
        }
        self.start_entry(entry, from)
    }

    fn known(&self) -> Option<KnownMachines> {
        known_machines(self.preferences.as_ref(), &self.program)
    }

    /// Says what a machine from elsewhere does not get.
    /// What a machine from elsewhere names and does not get. Nothing for one of the person
    fn wants_of(&self, entry: &Entry) -> Vec<Want> {
        let known = self.known();
        known.map_or(vec![], |known| known.wants_of(&self.library, entry))
    }

    fn print_wants(&self, entry: &Entry, what: &str) {
        let wants = self.wants_of(entry);
        if !wants.is_empty() {
            eprintln!("this machine comes from elsewhere; {what}:");
            for want in wants {
                eprintln!("    {want}");
            }
            eprintln!("{ACCEPT_ADVICE}");
        }
    }

    fn accept(&self, mut arguments: Arguments) -> Result<(), String> {
        let name = arguments.value("accept")?;
        let without = match arguments.0.next().as_deref() {
            None => false,
            Some("--without") if name != "--all" => true,
            Some(other) => return Err(format!("accept has no option {other}")),
        };
        arguments.end()?;
        let known = self.known();
        let known = known.ok_or("there is no usual place for the settings of vBlub here")?;
        if name == "--all" {
            let all = known.look(&self.library)?;
            let shown: Vec<_> = all.into_iter().map(|(id, own)| (id, own.wants)).collect();
            known.accept(&self.library, &shown)?;
            println!("{} accepted", count_machines(shown.len()));
            return Ok(());
        }
        let entry = self.library.find(&name)?;
        // If nobody can read them, nobody knows what they name.
        entry.settings.as_ref().map_err(String::clone)?;
        let wants = known.wants_of(&self.library, &entry);
        if wants.is_empty() {
            println!("the machine names nothing that you have to accept");
        } else if !without {
            // Exactly these. If the machine names more in this moment, that is asked again.
            let shown = [(entry.id, wants)];
            known.accept(&self.library, &shown)?;
            println!("from its next start on, the machine has:");
            for want in &shown[0].1 {
                println!("    {want}");
            }
        } else if known.accept_without(&self.library, &entry.id)? {
            println!("the settings of the machine do not name these things any more");
        } else {
            println!(
                "the machine is on or suspended. It does not get these things, and they go out \
                 of its settings once it is off"
            );
        }
        Ok(())
    }

    fn start_entry(&mut self, entry: Entry, from: StartFrom) -> Result<(), String> {
        self.listen();
        self.print_wants(&entry, "it starts without");
        let id = entry.id;
        self.host
            .start_machine(self.folder.clone(), id.clone(), from);
        loop {
            let (from, news) = self.news.recv().map_err(|error| error.to_string())?;
            if from != id {
                self.handle(from, news);
                continue;
            }
            match news {
                HostNews::Refused(problem) => return Err(problem.unwrap_or_default()),
                HostNews::Report(Report::Ended(problem)) => {
                    self.machines.remove(&id);
                    return problem.map_or(Ok(()), Err);
                }
                news => self.handle(from, news),
            }
            // The last thing that a start reports
            let machine = self.machines.get(&id);
            if machine.is_some_and(|machine| machine.openness.is_some()) {
                return Ok(());
            }
        }
    }

    fn serial(&mut self, name: &str, text: Option<String>) -> Result<(), String> {
        if let Some(text) = text {
            return self.tell(name, Command::Serial(format!("{text}\r")));
        }
        let id = self.library.find(name)?.id;
        self.look_after_machines();
        if self.others_for(&id).machine(&id).is_some() {
            return Err(format!(
                "only the program that runs {name} knows what its guest sent"
            ));
        }
        if let Some(log) = self.serial.get(&id) {
            println!("{}", log.text());
        }
        Ok(())
    }

    /// Machines that run already are left alone. The first failure ends it,
    /// because the next machines may need this one.
    fn start_group(&mut self, name: &str) -> Result<(), String> {
        let mut head_start = None;
        for entry in self.library.group(name)? {
            let mut others = self.others_for(&entry.id);
            let other = others.machine(&entry.id);
            let is_elsewhere = other.is_some();
            let state = other.map_or_else(|| self.state(&entry.id), |one| one.state);
            if state == Some(MachineState::Running) {
                continue;
            }
            if let Some(time) = head_start {
                self.wait(time);
            }
            let settings = entry.settings.clone()?;
            let group = settings.group.as_ref();
            head_start = group.map(|group| Duration::from_secs(group.head_start.into()));
            let started = if is_elsewhere {
                others.ask(&entry.id, Request::Resume)
            } else if self.machines.contains_key(&entry.id) {
                self.ask(&entry.id, Command::Resume)
            } else {
                self.start_entry(entry, StartFrom::Usual)
            };
            started.map_err(|message| format!("{}: {message}", settings.name))?;
            println!("{}: running", settings.name);
        }
        Ok(())
    }

    /// The last one that started ends first.
    fn save_group(&mut self, name: &str) -> Result<(), String> {
        for entry in self.library.group(name)?.iter().rev() {
            if let Some(machine) = self.machines.get(&entry.id) {
                let name = machine.name.clone();
                let saved = self.ask(&entry.id, Command::Save);
                saved.map_err(|message| format!("{name}: {message}"))?;
                continue;
            }
            let mut others = self.others();
            if let Some(name) = others.machine(&entry.id).map(|one| one.name.clone()) {
                let saved = others.ask(&entry.id, Request::Suspend);
                saved.map_err(|message| format!("{name}: {message}"))?;
            }
        }
        Ok(())
    }

    /// Meanwhile, says what the machines report.
    fn wait(&mut self, time: Duration) {
        let end = Instant::now() + time;
        loop {
            self.look_after_machines();
            let left = end.saturating_duration_since(Instant::now());
            if left.is_zero() {
                break;
            }
            thread::sleep(left.min(TIME_PER_LOOK));
        }
    }

    fn use_trash(&self, empties: bool) -> Result<(), String> {
        let items = self.library.trash()?;
        for item in &items {
            let time = item.time.map(date).unwrap_or_default();
            println!("{}, last changed: {time}", item.title);
        }
        let space = size(self.library.space_in_trash(&items)?);
        if empties {
            self.library.empty_trash(&items)?;
            println!("destroyed everything in the trash, which freed {space}");
        } else {
            println!("emptying the trash would free {space}");
        }
        Ok(())
    }

    /// Otherwise somebody with a full disk deletes one thing after the other.
    fn print_space_of_trash(&self) -> Result<(), String> {
        let space = self.library.space_in_trash(&self.library.trash()?)?;
        let space = size(space);
        println!("this frees no space before `empty-trash`, which would free {space} now");
        Ok(())
    }

    fn use_snapshot(&mut self, command: &str, entry: &Entry, title: &str) -> Result<(), String> {
        match command {
            "snapshot" => {
                if self.library.condition(entry)? == Condition::InUse {
                    let name = entry.id.clone();
                    return self.tell_id(entry, &name, Command::Snapshot(title.into()));
                }
                self.library.take_snapshot(entry, title)?;
            }
            "delete-snapshot" => {
                let place = self.library.delete_snapshot(entry, title)?;
                println!("moved to {}", place.display());
                self.print_space_of_trash()?;
            }
            _ => {
                if self.library.condition(entry)? == Condition::InUse {
                    return Err(format!(
                        "{} is on; save it or switch it off before it goes back",
                        entry.name()
                    ));
                }
                match self.library.go_back(entry, title, &self.program)? {
                    WentBack::NothingDifferent => println!("nothing was different"),
                    WentBack::Done { kept, only_disks } => {
                        if let Some(kept) = kept {
                            println!("what it had before is the snapshot {kept:?}");
                        }
                        if let Some(problem) = only_disks {
                            println!("only the disks went back, without memory: {problem}");
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Returns false at the command to quit.
    fn execute(&mut self, words: Vec<String>) -> Result<bool, String> {
        let command = words.first().cloned().unwrap_or_default();
        let result = self.execute_alone(words);
        // Also after an error, because a part of it can be done.
        if CHANGES.contains(&&*command) {
            self.others().look_again();
        }
        result
    }

    fn execute_alone(&mut self, words: Vec<String>) -> Result<bool, String> {
        if asks_for_help(&words) {
            println!("{USAGE}");
            return Ok(true);
        }
        let mut arguments = Arguments(words.into_iter());
        let Some(command) = arguments.0.next() else {
            return Ok(true);
        };
        match command.as_str() {
            "create" => self.create(arguments)?,
            "change" => self.change(arguments)?,
            "list" => {
                arguments.end()?;
                self.list()?;
            }
            "quit" => {
                arguments.end()?;
                return Ok(false);
            }
            "show" => {
                let entry = self.library.find(&arguments.last(&command)?)?;
                let others = self.others_for(&entry.id);
                let open_to = self.describe_openness(&entry, &others)?;
                let own = self.machines.get(&entry.id).and_then(|own| own.muted);
                let other = others.machine(&entry.id).and_then(|other| other.muted);
                let is_muted = own.or(other) == Some(true);
                let condition = self.describe(&entry, &others)?;
                print_settings(&entry, &condition, &open_to, is_muted)?;
                let viewers = self.library.viewers(&entry);
                println!(
                    "vnc:        {}",
                    viewers.map_or_else(|it| it, describe_viewers)
                );
                println!("assistants: {}", self.describe_assistants(&entry));
                let machines = self.library.list()?.into_iter();
                let others = machines.filter(|machine| machine.id != entry.id);
                let others: Vec<_> = others.filter_map(|machine| machine.settings.ok()).collect();
                self.print_wants(&entry, "until you accept it, the machine starts without");
                let is_theirs = self.library.is_theirs(&entry.folder);
                for warning in entry.settings?.warnings(&others, is_theirs) {
                    println!("warning:    {}", warning.text);
                }
            }
            "accept" => self.accept(arguments)?,
            "vnc" => self.use_viewers(arguments)?,
            "assistants" => self.use_assistants(arguments)?,
            "start" => self.start(arguments)?,
            "start-group" => self.start_group(&arguments.last(&command)?)?,
            "save-group" => self.save_group(&arguments.last(&command)?)?,
            "pause" => self.tell(&arguments.last(&command)?, Command::Pause)?,
            "continue" => self.tell(&arguments.last(&command)?, Command::Resume)?,
            "pause-all" | "continue-all" => {
                arguments.end()?;
                self.change_all(command == "pause-all")?;
            }
            "picture" => {
                let name = arguments.value(&command)?;
                let file = arguments.last(&name)?;
                self.tell(&name, Command::TakePicture(file.into()))?;
            }
            "shut-down" => self.tell(&arguments.last(&command)?, Command::AskToShutDown)?,
            "reset" => self.tell(&arguments.last(&command)?, Command::Reset)?,
            "serial" => {
                let name = arguments.value(&command)?;
                let text = arguments.0.next();
                arguments.end()?;
                self.serial(&name, text)?;
            }
            "type" => self.type_text(arguments)?,
            "stop-typing" => self.tell(&arguments.last(&command)?, Command::StopTyping)?,
            "mute" => {
                let name = arguments.value(&command)?;
                let muted = match arguments.last(&command)?.as_str() {
                    "on" => true,
                    "off" => false,
                    other => return Err(format!("on or off, not {other:?}")),
                };
                self.tell(&name, Command::Mute(muted))?;
            }
            "unmount-real-disk" => {
                let entry = self.library.find(&arguments.last(&command)?)?;
                self.library.unmount_real_disk(&entry)?;
                println!("this computer leaves the disk alone now; keep it plugged in");
            }
            "without-real-disk" => {
                self.tell(&arguments.last(&command)?, Command::GoOnWithoutRealDisk)?;
            }
            "save" => self.end_machine(arguments, Command::Save)?,
            "power-off" => self.end_machine(arguments, Command::PowerOff)?,
            "compact" => {
                let entry = self.library.find(&arguments.last(&command)?)?;
                let (old, new) = self.library.compact(&entry)?;
                println!(
                    "{} MB, before {} MB",
                    new.div_ceil(1 << 20),
                    old.div_ceil(1 << 20)
                );
            }
            "clone" => {
                let entry = self.library.find(&arguments.value(&command)?)?;
                let name = arguments.value(&command)?;
                let (mut kind, mut keeps_address) = (CloneKind::Linked, false);
                for option in arguments.0 {
                    match option.as_str() {
                        "--full" => kind = CloneKind::Full,
                        "--keep-address" => keeps_address = true,
                        _ => return Err(format!("clone has no option {option}")),
                    }
                }
                let library = &self.library;
                let entry = library.clone_machine(&entry, &name, kind, keeps_address)?;
                println!("created {}", entry.folder.display());
            }
            "automatic-snapshots" => {
                let name = arguments.value(&command)?;
                let often = arguments.value(&command)?;
                let kept = match arguments.0.next() {
                    None => 5,
                    Some(kept) => kept.parse().map_err(|_| format!("{kept:?} is no number"))?,
                };
                arguments.end()?;
                let often = match often.as_str() {
                    "hour" => Some(Often::Hour),
                    "day" => Some(Often::Day),
                    "start" => Some(Often::Start),
                    "off" => None,
                    other => return Err(format!("hour, day, start, or off, not {other:?}")),
                };
                let automatic = often.map(|often| Automatic { often, kept });
                let entry = self.library.find(&name)?;
                self.library.set_automatic(&entry, automatic)?;
            }
            "snapshot" | "go-back" | "delete-snapshot" => {
                let entry = self.library.find(&arguments.value(&command)?)?;
                let title = arguments.last(&command)?;
                self.use_snapshot(&command, &entry, &title)?;
            }
            "snapshots" => {
                let entry = self.library.find(&arguments.last(&command)?)?;
                let settings = entry.settings.clone()?;
                let steps = self.library.history(&entry)?.snapshots;
                for (snapshot, step) in self.library.snapshots(&entry)?.iter().zip(steps) {
                    let disks = size(step.size.disks);
                    let memory = match step.size.memory {
                        Some(memory) => format!(", memory {}", size(memory)),
                        None => ", without memory".into(),
                    };
                    let time = date(snapshot.time);
                    println!("{}: {time}, disks {disks}{memory}", snapshot.name);
                    for line in settings.differences(&snapshot.settings) {
                        println!("    {line}");
                    }
                }
            }
            "template" => {
                let entry = self.library.find(&arguments.value(&command)?)?;
                let template = match arguments.last(&command)?.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => return Err("template must be on or off".into()),
                };
                self.library.set_template(&entry, template)?;
            }
            "detach" => {
                let entry = self.library.find(&arguments.last(&command)?)?;
                self.library.detach(&entry)?;
            }
            "check-disk" | "shrink-disk" => {
                let entry = self.library.find(&arguments.value(&command)?)?;
                let is_second = match arguments.0.next().as_deref() {
                    None => false,
                    Some("--second") => true,
                    Some(other) => return Err(format!("{command} has no option {other}")),
                };
                arguments.end()?;
                if command == "check-disk" {
                    self.check_disk(&entry, is_second)?;
                } else {
                    self.shrink_disk(&entry, is_second)?;
                }
            }
            "enlarge" => {
                let entry = self.library.find(&arguments.value(&command)?)?;
                let size = parse_disk_size(&arguments.value(&command)?)?;
                let is_second = match arguments.0.next().as_deref() {
                    None => false,
                    Some("--second") => true,
                    Some(other) => return Err(format!("enlarge has no option {other}")),
                };
                arguments.end()?;
                self.library.enlarge_disk(&entry, is_second, size << 30)?;
            }
            "discard-changes" => {
                let entry = self.library.find(&arguments.value(&command)?)?;
                let discards = match arguments.last(&command)?.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => return Err("discard-changes must be on or off".into()),
                };
                self.library.set_discards_changes(&entry, discards)?;
                if discards {
                    println!(
                        "from now on, everything that changes is lost for good at each shutdown, \
                         also if the machine crashes; only `save` keeps it"
                    );
                } else {
                    println!("from now on, the machine keeps its changes");
                }
            }
            "add-disk" => {
                let entry = self.library.find(&arguments.value(&command)?)?;
                let size = parse_disk_size(&arguments.value(&command)?)?;
                let disk = match arguments.0.next().as_deref() {
                    None => Disk::Growing,
                    Some("--fixed") => Disk::Fixed,
                    Some(other) => return Err(format!("add-disk has no option {other}")),
                };
                arguments.end()?;
                self.library.add_disk(&entry, disk, size << 30)?;
            }
            "real-disks" | "usb-devices" => {
                let all = match arguments.0.next().as_deref() {
                    None => false,
                    Some("--all") => true,
                    Some(other) => return Err(format!("{command} has no option {other}")),
                };
                arguments.end()?;
                if command == "real-disks" {
                    self.list_real_disks(all)?;
                } else {
                    self.list_usb_devices(all)?;
                }
            }
            "sandbox" => {
                let is_on = match arguments.last(&command)?.as_str() {
                    "on" => true,
                    "off" => false,
                    _ => return Err("sandbox must be on or off".into()),
                };
                let file = self.preferences.as_ref();
                let file = file.ok_or("there is no usual place for the settings of vBlub here")?;
                file.change(|all| all.allowed.no_sandbox = !is_on)?;
                println!("counts from the next start of each machine on");
            }
            "home-network" => match arguments.last(&command)?.as_str() {
                "on" => self.allow_home_network(true)?,
                "off" => self.allow_home_network(false)?,
                _ => return Err("home-network must be on or off".into()),
            },
            "trash" | "empty-trash" => {
                let empties = command == "empty-trash";
                if empties && arguments.value(&command)? != "--forever" {
                    return Err("empty-trash needs --forever, as nothing brings it back".into());
                }
                arguments.end()?;
                self.use_trash(empties)?;
            }
            "discard" | "delete" | "remove-disk" => {
                let name = arguments.value(&command)?;
                let loses = command == "delete" && arguments.loses_versions();
                arguments.end()?;
                let entry = self.library.find(&name)?;
                let place = match command.as_str() {
                    "delete" if loses => self.library.delete_with_rescued(&entry)?,
                    "delete" => self.library.delete(&entry)?,
                    "discard" => self.library.discard_state(&entry)?,
                    _ => self.library.remove_second_disk(&entry)?,
                };
                println!("moved to {}", place.display());
                let settings = entry.settings.as_ref();
                if command == "discard" && settings.is_ok_and(|settings| settings.discards_changes)
                {
                    println!("{STATE_IS_USELESS}");
                }
                self.print_space_of_trash()?;
            }
            _ => return Err(format!("unknown command {command}; `help` lists them")),
        }
        Ok(true)
    }

    /// Says what the machines have reported since the last time.
    fn look_after_machines(&mut self) {
        while let Ok((id, news)) = self.news.try_recv() {
            self.handle(id, news);
        }
    }

    fn handle(&mut self, id: String, news: HostNews) {
        let report = match news {
            HostNews::Begun { name, discarded } => {
                if discarded {
                    println!("{name} was not shut down the last time; its changes were discarded");
                }
                self.serial.remove(&id);
                let machine = Machine {
                    name,
                    ..Machine::default()
                };
                self.machines.insert(id, machine);
                return;
            }
            // This program reads the library whenever it needs it.
            HostNews::Refused(_) | HostNews::LibraryChanged => return,
            HostNews::ResetByOther | HostNews::PoweredOffByOther => {
                let what = match news {
                    HostNews::ResetByOther => "reset it",
                    _ => "switched it off",
                };
                // Its settings may have gone meanwhile, but nobody else has its name.
                let name = self
                    .library
                    .with_id(&id)
                    .ok()
                    .and_then(|own| own.settings.ok());
                println!(
                    "{}: another program {what}",
                    name.map_or(id, |own| own.name)
                );
                return;
            }
            HostNews::Report(report) => report,
        };
        let Some(machine) = self.machines.get_mut(&id) else {
            return;
        };
        let name = &machine.name;
        match report {
            Report::State(state) => {
                machine.state = Some(state);
                if state != MachineState::Running {
                    machine.usage = None;
                }
            }
            Report::Openness(new) => {
                // What was asked for needs no words.
                if machine.openness.is_some() || new != Openness::Open {
                    report_openness(name, &new);
                }
                machine.openness = Some(new);
            }
            Report::Share(ShareState::ReadOnly) => {
                if std::mem::take(&mut machine.writes) {
                    println!("{name}: it can only read its shared folder now");
                }
            }
            Report::Share(ShareState::Writes) => {
                machine.writes = true;
                println!("{name}: it can change the files in its shared folder");
            }
            Report::Share(ShareState::Refused(why)) => {
                println!("{name}: it can only read its shared folder: {why}");
            }
            Report::Share(ShareState::StillWrites(problem)) => {
                println!("{name}: it may still change its shared folder: {problem}");
            }
            Report::Muted(muted) => machine.muted = Some(muted),
            Report::RealDisk(news) => report_real_disk(name, &news),
            // Nothing here gives one to a machine.
            Report::Usb(_) => {}
            Report::Event(event) => match event {
                Event::Usage(usage) => machine.usage = Some(usage),
                Event::Serial { port: 0, text } => self.serial.entry(id).or_default().add(&text),
                Event::PoweredOff => println!("{name}: the guest switched it off"),
                Event::Restarted => println!("{name}: the guest started it again"),
                Event::Typed { left } => report_typing(name, left),
                Event::Error { message }
                | Event::Failed { message }
                | Event::NoRoom { message } => {
                    let file = self.preferences.as_ref();
                    let is_locked_in = !file.is_some_and(|file| file.allowed().no_sandbox);
                    let way = is_locked_in.then_some("with `vblub-manager sandbox off`");
                    let text = name_way(&message, way);
                    eprintln!("{name}: {}", terminal::message(&text));
                    if graphics::known(&message).is_some() && is_locked_in {
                        eprintln!(
                            "If other programs find the card, try it with `vblub-manager sandbox \
                             off`."
                        );
                    }
                }
                _ => {}
            },
            Report::Problem(problem) | Report::UsbRefused(problem) => {
                eprintln!("{name}: {}", terminal::message(&problem));
            }
            Report::OnlyHere(only_here) if only_here.is_unknown => eprintln!(
                "{name}: it is off, but its process does not answer, and could have the only \
                 copy of a version of yours. vBlub keeps asking it. `power-off NAME \
                 --lose-versions` ends it anyway"
            ),
            Report::OnlyHere(only_here) => {
                let what = match only_here.are_returning {
                    true => "It is still being written back.",
                    false => "Make room on the disk.",
                };
                eprintln!(
                    "{name}: it is off, but its process waits: only there is what you had in {}. \
                     {what} `power-off NAME --lose-versions` ends it anyway",
                    terminal::message(&in_words(&only_here.files))
                );
            }
            Report::Ended(problem) => {
                if let Some(problem) = problem {
                    eprintln!("{name}: {}", terminal::message(&problem));
                }
                self.machines.remove(&id);
            }
            Report::Started(_)
            | Report::StillHeld(_)
            | Report::DiscChanged
            | Report::TakingSnapshot => {}
        }
    }

    /// Returns whether all are saved.
    fn save_all(&mut self) -> bool {
        let mut all = true;
        self.look_after_machines();
        let machines = self.machines.iter();
        let machines: Vec<_> = machines
            .map(|(id, machine)| (id.clone(), machine.name.clone()))
            .collect();
        for (id, name) in machines {
            if let Some(Err(message)) = self.ask_if_here(&id, Command::Save) {
                eprintln!("{name}: not saved: {}", terminal::message(&message));
                all = false;
            }
        }
        all
    }

    fn run(&mut self, words: Vec<String>) -> Result<bool, String> {
        if words.is_empty() {
            return Ok(self.read_commands(false));
        }
        self.execute(words)?;
        Ok(self.machines.is_empty() || self.read_commands(true))
    }

    /// Executes commands until the end of the input. With `only_with_machines`,
    /// also ends when no machine runs any more.
    fn read_commands(&mut self, only_with_machines: bool) -> bool {
        let lines = read_input();
        let mut success = true;
        loop {
            self.look_after_machines();
            if only_with_machines && self.machines.is_empty() {
                break;
            }
            let line = match lines.recv_timeout(TIME_PER_LOOK) {
                Ok(line) => line,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
            };
            match split(&line).and_then(|words| self.execute(words)) {
                Ok(true) => println!("ok"),
                Ok(false) => break,
                Err(message) => {
                    eprintln!("{}", terminal::message(&message));
                    success = false;
                }
            }
            _ = io::stdout().flush();
        }
        self.save_all() && success
    }
}

/// Reads on a thread of its own, so that meanwhile others say what machines report.
fn read_input() -> Receiver<String> {
    let (sender, lines) = mpsc::channel();
    thread::spawn(move || {
        for line in io::stdin().lock().lines() {
            let Ok(line) = line else {
                return;
            };
            if sender.send(line).is_err() {
                return;
            }
        }
    });
    lines
}

fn hint_for_people() -> String {
    let setup = env::current_exe().ok();
    let setup = setup.and_then(|path| AssistantSetup::new(&path));
    let line = setup.map_or("claude mcp add --help".into(), |setup| setup.claude_code);
    format!(
        "An AI assistant starts this itself; there is nothing to type here. Control+C ends it.\n\
         To connect Claude Code, enter this in a terminal, once:\n\n    {line}\n"
    )
}

/// `help`, or a command with `--help` instead of what it needs, or beside it
fn asks_for_help(words: &[String]) -> bool {
    let is_help = |word: &String| word == "--help";
    match words {
        [] => false,
        [command, ..] if command == "help" => true,
        [_, first, ..] if is_help(first) || first == "-h" => true,
        // What follows is a text for the machine.
        [command, ..] if command == "type" || command == "serial" => false,
        [_, others @ ..] => others.iter().any(is_help),
    }
}

fn known_machines(file: Option<&PreferencesFile>, program: &Path) -> Option<KnownMachines> {
    file.map(|file| KnownMachines::beside(file).with_program(program))
}

fn count_machines(count: usize) -> String {
    match count {
        1 => "1 machine".into(),
        _ => format!("{count} machines"),
    }
}

fn run() -> Result<bool, String> {
    let words: Result<Vec<_>, _> = env::args_os()
        .skip(1)
        .map(|word| word.into_string())
        .collect();
    let mut words = words
        .map_err(|word| format!("{word:?} has characters that are not text"))?
        .into_iter()
        .peekable();
    let (mut folder, mut program) = (None, None);
    while let Some(name) = words.next_if(|word| word.starts_with('-')) {
        match name.as_str() {
            "--help" | "-h" => {
                println!("{USAGE}");
                return Ok(true);
            }
            "--version" => {
                println!("vblub-manager {}", env!("CARGO_PKG_VERSION"));
                return Ok(true);
            }
            "--folder" => folder = words.next(),
            "--program" => program = words.next(),
            _ => return Err(format!("unknown option {name}\n\n{USAGE}")),
        }
    }
    let words: Vec<_> = words.collect();
    // Before anything is created
    if asks_for_help(&words) {
        println!("{USAGE}");
        return Ok(true);
    }
    // It uses the machines of other programs, and has no library.
    if words == ["assistant"] {
        let file = PreferencesFile::usual();
        let file = file.ok_or("there is no usual place for the settings of vBlub here")?;
        // Somebody tries it by hand, and would only see that nothing happens.
        if io::stdin().is_terminal() {
            eprintln!("{}", hint_for_people());
        }
        serve_assistant(&file, io::stdin(), io::stdout())
            .map_err(|error| format!("the connection with the assistant broke: {error}"))?;
        return Ok(true);
    }
    // The same ones as in the window, also with another folder for the machines
    let file = PreferencesFile::usual();
    let library = match folder {
        Some(folder) => Library::open(Path::new(&folder))?,
        None => {
            let preferences = file
                .as_ref()
                .map(|file| file.read())
                .unwrap_or(Ok(Preferences::default()));
            let preferences = preferences.unwrap_or_else(|problem| {
                eprintln!("vblub-manager: {problem}; using the usual folder for the machines");
                Preferences::default()
            });
            let folder = preferences.library();
            let folder = folder.ok_or("there is no usual place for machines here; use --folder")?;
            Library::open_existing(&folder)?
        }
    };
    let next_to_this = || {
        let path = env::current_exe().map_err(|error| error.to_string())?;
        Ok::<_, String>(path.with_file_name(format!("vblub{}", env::consts::EXE_SUFFIX)))
    };
    let program = match program {
        // Without this, the system would look for a plain name somewhere else.
        Some(path) => std::path::absolute(Path::new(&path)).map_err(|error| error.to_string())?,
        None => next_to_this()?,
    };
    // Before anything else looks at the machines
    let known = known_machines(file.as_ref(), &program);
    if let Some(Err(problem)) = known.as_ref().map(|known| known.begin(&library)) {
        eprintln!("vblub-manager: cannot note which machines are yours: {problem}");
    }
    let library = library.knowing(known);
    let (sender, news) = mpsc::channel();
    let tell = move |id: &str, one| _ = sender.send((id.to_string(), one));
    let mut manager = Manager {
        folder: library.folder().into(),
        library,
        host: Host::start(program.clone(), file.clone(), false, tell),
        news,
        program,
        preferences: file,
        machines: BTreeMap::new(),
        serial: BTreeMap::new(),
        listens: false,
    };
    let result = manager.run(words);
    // Somebody else may have ended the last machine and wait for the answer.
    manager.host.end();
    result
}

fn main() -> ExitCode {
    vblub_control::handles::keep_own();
    vblub_control::handles::allow_many();
    match run() {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(message) => {
            eprintln!("vblub-manager: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn help_is_no_name_and_no_text() {
        for (line, is_help) in [
            ("help", true),
            ("help create", true),
            ("create --help", true),
            ("create -h", true),
            ("create Leopard --memory 512 --help", true),
            ("assistant --help", true),
            ("type --help", true),
            ("", false),
            ("list", false),
            ("create help", false),
            ("create Leopard --boot-args -h", false),
            ("type Leopard --help", false),
            ("serial Leopard --help", false),
        ] {
            assert_eq!(asks_for_help(&split(line).unwrap()), is_help, "{line}");
        }
    }

    /// What the interface shows as a command does the same.
    #[test]
    fn settings_become_commands() {
        let file = std::env::current_exe().unwrap();
        let file = file.to_str().unwrap().to_string();
        let old = Settings {
            name: "Old".into(),
            system: System::Other,
            locked: false,
            template: false,
            discards_changes: false,
            firmware: file.clone(),
            memory: 512,
            processor: Processor::default(),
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
            dvd: None,
            boot_arguments: None,
            gpu_rom: None,
            group: None,
        };
        let new = Settings {
            system: System::MacOs9,
            locked: true,
            memory: 256,
            processor: Processor::Ppc7400,
            network: Network::Nat,
            quality: Quality::Isdn,
            addresses: Some(OwnAddresses {
                machine: [10, 1, 2, 3].into(),
                router: Some([10, 1, 2, 4].into()),
                name_servers: vec![[10, 1, 2, 5].into(), [10, 1, 2, 6].into()],
            }),
            reach: vec!["8000".parse().unwrap(), "8001:80".parse().unwrap()],
            forwards: vec!["8080:80".parse().unwrap(), "2222:22".parse().unwrap()],
            open_to: Some("10.1.0.0/16".parse().unwrap()),
            shared_folder: Some(file.clone()),
            shared_network: None,
            mac_address: MacAddress::random(),
            sound: Sound::Speakers,
            controller: Controller::Gamepad,
            usb_ports: true,
            priority: Priority::Normal,
            dvd: Some(file.clone()),
            boot_arguments: Some("-v x=1".into()),
            gpu_rom: Some(file),
            group: Some(Group {
                place: 3,
                head_start: 4,
                ..Group::new("Daily use")
            }),
            ..old.clone()
        };
        let follow = |words: Vec<String>, mut settings: Settings| {
            let options = words[2..].to_vec();
            let mut arguments = Arguments(options.into_iter());
            while let Some(name) = arguments.0.next() {
                assert!(
                    apply(&mut settings, &name, &mut arguments).unwrap(),
                    "{name}"
                );
            }
            settings
        };
        assert_eq!(new.change_command(&new), ["change", "Old"]);
        assert_eq!(follow(new.change_command(&old), old.clone()), new);
        assert_eq!(follow(old.change_command(&new), new.clone()), old);
        let mut copy = follow(new.create_command(), old);
        copy.mac_address = new.mac_address;
        assert_eq!(copy, new);
    }

    #[test]
    fn lines_are_split_into_words() {
        let words = |line| split(line).unwrap();
        assert_eq!(words(" start  a\tb "), ["start", "a", "b"]);
        assert_eq!(
            words(r#"create "Mac OS 9" --dvd C:\new\"my discs"\9.iso """#),
            ["create", "Mac OS 9", "--dvd", r"C:\new\my discs\9.iso", ""]
        );
        assert!(words("  ").is_empty());
        assert!(split("start \"a").is_err());
    }
}
