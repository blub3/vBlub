//! The program: runs the machine with its screen in a window and its serial
//! port on the terminal.

/// Like that of the standard library, which would end the program if nobody reads its
/// messages any more. A machine whose manager was killed still has to save itself.
/// Messages can have words of the guest, so nothing in them changes a terminal.
macro_rules! eprintln {
    ($($message:tt)*) => {{
        use std::io::Write as _;
        let message = vblub_control::terminal::harmless(&format!($($message)*));
        _ = writeln!(std::io::stderr(), "{message}");
    }};
}

mod bases;
mod clock;
mod confine;
mod control;
mod naps;
mod own_files;
mod painter;
#[cfg(target_os = "linux")]
mod player;
mod real_disk;
mod room;
mod saved;
mod screen;
mod speakers;
mod timers;
mod usage;
mod usb_way;
mod wav;
mod window;

use clock::{Clock, Zone};
use control::Output;
use naps::{Naps, Time};
use own_files::{OwnFiles, Paths};
use painter::VulkanPainter;
use real_disk::RealDisk;
use room::{Patient, Room};
use saved::Image;
use speakers::{Mute, Silence, Sound, SoundAnswer, TIME_TO_ANSWER};
use std::{
    env, fmt,
    fs::{self, File},
    io::{self, BufReader, IsTerminal, Read, Seek, SeekFrom, Write},
    net::Ipv4Addr,
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread,
    time::{Duration, Instant, SystemTime},
};
use usage::Meter;
use vblub_control::{
    CommandKey, Protection,
    files::{self, MAX_ROM_FILE, Reserved, number_file, number_file_in},
    graphics, orders,
    terminal::SerialText,
};
use vblub_disk::{Access, Dmg, Qcow2, Raw, Storage};
use vblub_machine::{CardRom, Drive, Event, Keyboard, Machine, PVR_7400, PVR_7455, PadState, Port};
use vblub_net::{
    Addresses, Between, HomeNetwork, Isolated, Line, MacAddress, Nat, Network, Quality, SharedNat,
    WithService,
};
use vblub_sandbox::ShaderFolder;
use vblub_share::{
    Server,
    disk::{DiskFolder, Notice, WritingEnd},
};
use wav::WavFile;
use window::MachineStopped;

const USAGE: &str = "\
Usage: vblub --firmware FILE [--memory MB] [--disk FILE] [--dvd FILE]
             [--second-disk FILE] [--second-disk-format FORMAT]
             [--disk-base FILE]... [--second-disk-base FILE]...
             [--processor KIND] [--processors NUMBER] [--processors-run KIND]
             [--trial-radeon-threads]
             [--start-from disc]
             [--nvram FILE] [--boot-args TEXT] [--gpu-rom FILE]
             [--network KIND] [--mac ADDRESS] [--disk-format FORMAT]
             [--address IP [--router IP] [--name-server IP]...]
             [--quality KIND] [--reach PORT[:PORT]]...
             [--share FOLDER [--share-writable NAME]]
             [--sound KIND] [--sound-file FILE] [--gamepad] [--usb-ports]
             [--no-window] [--raw-serial] [--command-key KEY]
             [--real-disk BYTES] [--interpreter] [--restore FILE] [--stop-clock] [--clock ZONE] [--time KIND]
             [--control [--save-to FILE] [--screen-folder FOLDER] [--spare-folder FOLDER]
                        [--no-sandbox] [--shader-cache NUMBER]]

  --firmware FILE  ROM contents or ELF file, for example OpenBIOS
  --memory MB      size of the RAM, 1 to 2048 (default 256)
  --processor KIND 7455 (default) or 7400. The 7400 is for Mac OS 9.1, which is
                   older than the 7455; Leopard is tested with the 7455. A
                   restored machine keeps its own
  --processors NUMBER
                   1 (default) or 2. Two are for tests. A restored machine needs
                   as many as it had. With two, Mac OS X gets the option fn=1,
                   which lets an idle one sleep; an fn= in --boot-args counts
                   instead
  --processors-run KIND
                   how two processors run. turns (default): one after the other,
                   so nothing gets faster, but every run can be the same. This
                   is the safer way. threads: at the same time, each in a thread
                   of its own. This is new: in a long trial, the disk of a guest
                   stopped once, and the cause is not known. It needs
                   --processors 2, and does not go together with --gpu-rom yet,
                   nor with --time steps, because no two runs are the same
  --trial-radeon-threads
                   allows --processors-run threads together with --gpu-rom. Only
                   for trials of vBlub itself, with a disk that may break
  --disk FILE      image of a hard disk, raw or QCOW2; the guest can change it
  --disk-format FORMAT
                   raw or qcow2; without it, the start of the image decides,
                   which the guest of a raw one can write
  --disk-base FILE an image that the hard disk is linked to, which is only read;
                   once for each layer, the lowest one first
  --second-disk FILE, --second-disk-format FORMAT, --second-disk-base FILE
                   the same for a second hard disk; the machine starts from the
                   first one
  --numbers-in FOLDER
                   where the small files are that say which saved machines belong
                   to the disks; without it, they are next to the disks
  --dvd FILE       image of a CD or DVD: a raw one (.iso or .cdr) or Apple's .dmg
  --start-from disc
                   only with --dvd: starts from the disc even if a system is
                   installed, for example to repair it or to install again. If
                   nothing starts from there, the hard disk follows. Counts for
                   the first start: when the guest restarts, the settings memory
                   decides again, unless the C key is held as on a real Mac
  --nvram FILE     keeps the settings memory, for example which drive to start
                   from; created if it does not exist
  --boot-args TEXT arguments for the operating system; \"-v debug=0x8 serial=1\"
                   makes Mac OS X write its messages to the serial port
  --network KIND   isolated (default): the guest gets an address, but there is
                   nothing to reach; nat: it also reaches the internet, but
                   neither this computer nor its neighbours, and nobody reaches
                   it; it uses this computer's connection, including a VPN;
                   host: it reaches only the ports of this computer that --reach
                   lists, so none without it, and it finds no names;
                   between: it reaches the guests of other machines that meet
                   in the same folder, and nothing else; none: no cable is
                   connected
  --network-folder FOLDER, --network-number NUMBER
                   only with between, which needs both: where the machines of
                   this user meet, created if it does not exist, and 1 to 250
                   for the guest's address, 10.0.3.NUMBER
  --forward PORT:PORT
                   only with nat and host: programs on this computer that connect to the
                   first port of localhost reach the second one of the guest,
                   with TCP; can be repeated
  --reach PORT, --reach PORT:PORT
                   only with host: the guest reaches this TCP port of this
                   computer at its router, 10.0.2.2; with two, the guest uses the
                   first one and the second one is ours; can be repeated.
                   Programs that listen on this computer often ask for no
                   password, so the guest, an old system that nobody repairs, can
                   do with them whatever you can. Only what listens on 127.0.0.1
                   is reached, not what listens on ::1 alone
  --open-to RANGE  only with nat and --forward: others in the network at home reach the
                   forwarded ports, too, while this computer is in it; private
                   addresses like 192.168.1.0/24. Whoever is there can use the
                   guest's servers, and nobody repairs old ones any more. The
                   settings of vBlub do not count here, only in its manager
  --address IP     only with isolated, nat and host: the address that the guest gets
                   (default 10.0.2.15), a private one like 192.168.50.20. The
                   first three numbers are its network. With nat, vBlub says
                   so if this computer is in one with the same addresses
  --router IP, --name-server IP
                   only with --address, and in the same network: what the guest
                   is told as its router (default: the address that ends with .1)
                   and for looking up names (default: the router; up to three
                   times). vBlub answers at all of them. A guest that has its
                   address already asks for the new one when it starts
  --quality KIND   of the connection, not with none: full (default), as fast as
                   this computer allows; dsl, 1500 kbit/s to the guest and 256
                   from it; isdn, 64 both ways; modem, 48 and 33.6; bad-wifi,
                   2000 both ways, and 2 of 100 packets get lost. All but the
                   first one also have a delay. The shared folder is behind it, too
  --share FOLDER   only with isolated, nat and host: the guest can read everything in
                   this folder, but not change it. In Mac OS X: Go, Connect to
                   Server, afp://10.0.2.4; in Mac OS 9: Chooser, AppleShare,
                   Server IP Address, 10.0.2.4; then as a guest. Links and
                   hidden files are not shown
  --share-writable NAME
                   only with --control: the guest can change the folder, too. Old
                   versions of the files are kept in its hidden folder .vblub-kept,
                   below this name of the machine. If that is not possible, as on
                   macOS and Windows for now, the guest can only read it, and a
                   message says why
  --mac ADDRESS    of the network card, for example 02:12:34:56:78:9a; should
                   be different for every machine and stay the same
  --sound KIND     none (default); speakers: what the guest plays is heard on
                   this computer
  --sound-file FILE
                   writes what the guest plays to this WAV file, which must not
                   exist, instead of to the speakers
  --gamepad        plugs a gamepad with two sticks into the USB, which the program
                   that controls the machine uses; a restored machine needs it
                   if it had one before
  --usb-ports      two more USB ports, for devices that the program that controls
                   the machine plugs in; a restored machine needs them if it had
                   them before
  --real-disk BYTES
                   only with --control: a third hard disk of this size, which is
                   one of this computer. The program that controls the machine
                   hands it over before the start, together with the file that
                   takes the changes; the disk itself is only read
  --gpu-rom FILE   ROM of a Mac Radeon, which decides the card that the machine gets
                   instead of the simple one: a 9700, or a 9000 Pro, the only one
                   of both that Mac OS 9 has a driver for. Both draw 3D with
                   Vulkan; the variable VBLUB_VULKAN can name the library, for
                   example MoltenVK's
  --no-window      no screen; the firmware uses the serial port instead
  --raw-serial     everything that the guest sends to its serial port reaches this
                   terminal, also what changes the terminal itself, such as
                   colours. Only for a guest that you trust: it can hide lines,
                   and with some terminals change the clipboard. Without it, that
                   is left out; a file or another program always gets everything
  --command-key KEY
                   only with the window: the key of this computer that is Command in
                   the guest. windows (default): the desktop keeps it alone and with
                   some letters, such as S, O and P in Linux Mint. right-control:
                   the desktop keeps it only with Alt and some keys. alt: the left
                   one, and the Windows keys are Option; the desktop keeps Alt with
                   Tab, Space and some F keys. Alt Gr is always Option. On a Mac,
                   \"windows\" is Command itself
  --interpreter    do not translate the guest's code; much slower, for finding
                   faults of the translator
  --restore FILE   continues a saved machine; needs the same memory, drives and
                   graphics card
  --stop-clock     the guest's clock only goes on while the machine runs, and gets
                   behind if this computer is too busy
  --clock ZONE     what the guest's clock shows: \"utc\" (default), universal time,
                   as Mac OS X wants it; \"local\", the time of this computer's
                   zone, for Mac OS 9
  --time KIND      what the time of a guest that works follows: \"host\"
                   (default), the clock of this computer; \"steps\", its
                   instructions, as if they were 1000 million per second, so
                   that every run is the same
  --control        no window; another program controls the machine through the
                   standard input and output, with one JSON object per line.
                   The speed there is 100 percent if the guest has time left, or
                   runs 1000 million instructions per second
                   A restored machine waits for the request to resume
  --save-to FILE   where the machine saves itself if that program goes away
  --screen-folder FOLDER
                   the only place where that program can ask for pictures of the
                   screen, except with --no-sandbox
  --spare-folder FOLDER
                   with --share-writable: versions of your files go there if the guest
                   saved over them and nothing brings them back into the shared folder.
                   Only for this machine
  --no-sandbox     with --control, the process gives away the right to everything
                   that the machine does not need, so that a guest that takes it
                   over does not reach your files. This keeps the right, for
                   finding faults. On Linux, another process plays the sound
                   then. If a Linux is too old, the machine starts without and
                   says so. On Windows, this only keeps it from starting
                   programs: YOUR FILES ARE NOT CLOSED OFF THERE
  --sandbox        the opposite
  --shader-cache NUMBER
                   only counts with a Radeon in the sandbox of macOS, where the
                   machine cannot use the shaders that macOS keeps for all
                   programs: keeps them in a folder with this number, which has 32
                   digits from 0 to f. Without it, each start translates all of
                   them again, which can take minutes

  --version        tells which version this is

Without --control, the machine's serial port is on this terminal. Ctrl-C or
closing the window stops the machine.";

#[derive(Clone, Copy, PartialEq, Eq)]
enum DiskFormat {
    Raw,
    Qcow2,
}

/// Name of the disc drive in saved machines
const DISC_PLACE: &str = "dvd";
/// Its bus and its position there
const DISC_DRIVE: (usize, usize) = (1, 0);

/// How often the settings memory is written if it changes
const TIME_PER_SAVE: Duration = Duration::from_secs(1);

/// Where the guest's network cable leads to
#[derive(Clone, Copy)]
enum Cable {
    None,
    Isolated,
    Nat,
    Host,
    Between,
}

struct Options {
    firmware: String,
    memory: u32,
    /// Its version register
    processor: u32,
    has_second_processor: bool,
    /// Both run at the same time.
    processor_threads: bool,
    /// The Radeon may be there, too.
    is_radeon_trial: bool,
    disk: Option<String>,
    /// None lets the image decide.
    disk_format: Option<DiskFormat>,
    /// What it is linked to, the lowest layer first
    disk_bases: Vec<String>,
    second_disk: Option<String>,
    second_disk_format: Option<DiskFormat>,
    /// The folder for the numbers of the disks
    numbers: Option<String>,
    second_disk_bases: Vec<String>,
    /// The size of a real disk that is handed over
    real_disk: Option<u64>,
    dvd: Option<String>,
    /// Whether this start is from it, whatever the settings memory says
    start_from_disc: bool,
    nvram: Option<String>,
    /// None leaves them as they are in the settings memory.
    boot_arguments: Option<String>,
    network: Cable,
    /// None for the usual ones
    addresses: Option<Addresses>,
    /// None for full speed
    quality: Option<Quality>,
    /// Ports of this computer, and those of the guest that they lead to
    forwards: Vec<(u16, u16)>,
    /// Ports that the guest uses, and those of this computer that they lead to
    reach: Vec<(u16, u16)>,
    /// Who else may use the forwarded ones
    open_to: Option<HomeNetwork>,
    /// Where the machines of a network between them meet, and the last part of
    /// the guest's address there
    meeting: Option<(String, u8)>,
    /// The folder of this computer that the guest can read
    share: Option<String>,
    /// The name of the machine for people, if its guest may change the folder
    share_writer: Option<String>,
    mac_address: Option<MacAddress>,
    /// Whether the guest is heard
    speakers: bool,
    gamepad: bool,
    usb_ports: bool,
    sound_file: Option<String>,
    gpu_rom: Option<String>,
    window: bool,
    command_key: CommandKey,
    interpreter: bool,
    /// Also on a terminal
    raw_serial: bool,
    restore: Option<String>,
    stop_clock: bool,
    zone: Zone,
    time: Time,
    control: bool,
    save_to: Option<String>,
    screen_folder: Option<String>,
    /// Where versions of the user's files go that have no way back into the shared folder
    spare: Option<String>,
    shader_cache: Option<ShaderFolder>,
    sandbox: bool,
}

/// A port of this computer and one of the guest
fn parse_forward(text: &str) -> Option<(u16, u16)> {
    let (here, guest) = text.split_once(':')?;
    let port = |text: &str| text.parse().ok().filter(|port| *port != 0);
    Some((port(here)?, port(guest)?))
}

/// A port that the guest uses and one of this computer, which can be the same
fn parse_reach(text: &str) -> Option<(u16, u16)> {
    if text.contains(':') {
        return parse_forward(text);
    }
    parse_forward(&format!("{text}:{text}"))
}

/// Six hexadecimal numbers with colons between them
fn parse_mac_address(text: &str) -> Option<MacAddress> {
    let mut parts = text.split(':');
    let mut address = [0; 6];
    for byte in &mut address {
        let part = parts.next()?;
        let is_number = part.len() == 2 && part.bytes().all(|byte| byte.is_ascii_hexdigit());
        *byte = is_number.then(|| u8::from_str_radix(part, 16).ok())??;
    }
    parts.next().is_none().then_some(address)
}

fn parse(arguments: impl Iterator<Item = String>) -> Result<Options, String> {
    let (mut firmware, mut memory) = (None, 256);
    let mut processor = PVR_7455;
    let (mut has_second_processor, mut processor_threads) = (false, false);
    let mut is_radeon_trial = false;
    let (mut disk, mut disk_format, mut dvd) = (None, None, None);
    let (mut second_disk, mut second_disk_format) = (None, None);
    let mut numbers: Option<String> = None;
    let (mut disk_bases, mut second_disk_bases) = (Vec::new(), Vec::new());
    let (mut nvram, mut boot_arguments) = (None, None);
    let mut start_from_disc = false;
    let (mut gpu_rom, mut sound_file) = (None, None);
    let (mut window, mut interpreter) = (true, false);
    let mut raw_serial = false;
    let (mut restore, mut control, mut save_to) = (None, false, None);
    let (mut stop_clock, mut speakers) = (false, false);
    let (mut gamepad, mut usb_ports) = (false, false);
    let mut real_disk = None;
    let mut command_key = None;
    let (mut time, mut zone) = (Time::default(), Zone::default());
    let (mut network, mut mac_address) = (Cable::Isolated, None);
    let (mut forwards, mut reach) = (Vec::new(), Vec::new());
    let (mut open_to, mut share, mut share_writer) = (None, None, None);
    let (mut network_folder, mut network_number) = (None, None);
    let mut quality = None;
    let mut shader_cache = None;
    let mut screen_folder = None;
    let mut spare = None;
    let mut sandbox = true;
    let (mut address, mut router, mut name_servers) = (None, None, Vec::new());
    let mut arguments = arguments;
    while let Some(name) = arguments.next() {
        let mut value = || arguments.next().ok_or(format!("{name} needs a value"));
        match name.as_str() {
            "--firmware" => firmware = Some(value()?),
            "--disk" => disk = Some(value()?),
            "--disk-base" => disk_bases.push(value()?),
            "--second-disk" => second_disk = Some(value()?),
            "--numbers-in" => numbers = Some(value()?),
            "--second-disk-base" => second_disk_bases.push(value()?),
            "--disk-format" | "--second-disk-format" => {
                let format = match value()?.as_str() {
                    "raw" => Some(DiskFormat::Raw),
                    "qcow2" => Some(DiskFormat::Qcow2),
                    _ => return Err(format!("{name} must be raw or qcow2")),
                };
                if name == "--disk-format" {
                    disk_format = format;
                } else {
                    second_disk_format = format;
                }
            }
            "--processor" => {
                processor = match value()?.as_str() {
                    "7455" => PVR_7455,
                    "7400" => PVR_7400,
                    _ => return Err("--processor must be 7455 or 7400".into()),
                };
            }
            "--processors" => {
                has_second_processor = match value()?.as_str() {
                    "1" => false,
                    "2" => true,
                    _ => return Err("--processors must be 1 or 2".into()),
                };
            }
            "--processors-run" => {
                processor_threads = match value()?.as_str() {
                    "turns" => false,
                    "threads" => true,
                    _ => return Err("--processors-run must be turns or threads".into()),
                }
            }
            "--trial-radeon-threads" => is_radeon_trial = true,
            "--dvd" => dvd = Some(value()?),
            "--start-from" => match value()?.as_str() {
                "disc" => start_from_disc = true,
                _ => return Err("--start-from must be disc".into()),
            },
            "--no-window" => window = false,
            "--raw-serial" => raw_serial = true,
            "--command-key" => {
                let key = CommandKey::parse(&value()?);
                command_key =
                    Some(key.ok_or("--command-key must be windows, right-control or alt")?);
            }
            "--interpreter" => interpreter = true,
            "--nvram" => nvram = Some(value()?),
            "--boot-args" => boot_arguments = Some(value()?),
            "--gpu-rom" => gpu_rom = Some(value()?),
            "--gamepad" => gamepad = true,
            "--usb-ports" => usb_ports = true,
            "--real-disk" => {
                let size = value()?.parse();
                real_disk = Some(size.map_err(|_| "--real-disk must be a number of bytes")?);
            }
            "--sound-file" => sound_file = Some(value()?),
            "--restore" => restore = Some(value()?),
            "--stop-clock" => stop_clock = true,
            "--clock" => {
                zone = match value()?.as_str() {
                    "utc" => Zone::Utc,
                    "local" => Zone::Local,
                    _ => return Err("--clock must be utc or local".into()),
                }
            }
            "--time" => {
                time = match value()?.as_str() {
                    "steps" => Time::Steps,
                    "host" => Time::Host,
                    _ => return Err("--time must be steps or host".into()),
                }
            }
            "--control" => control = true,
            "--save-to" => save_to = Some(value()?),
            "--screen-folder" => screen_folder = Some(value()?),
            "--spare-folder" => spare = Some(value()?),
            "--shader-cache" => {
                let folder = ShaderFolder::new(&value()?);
                shader_cache = Some(folder.ok_or("--shader-cache must be 32 digits from 0 to f")?);
            }
            "--sandbox" => sandbox = true,
            "--no-sandbox" => sandbox = false,
            "--sound" => {
                speakers = match value()?.as_str() {
                    "none" => false,
                    "speakers" => true,
                    _ => return Err("--sound must be none or speakers".into()),
                };
            }
            "--network" => {
                network = match value()?.as_str() {
                    "none" => Cable::None,
                    "isolated" => Cable::Isolated,
                    "nat" => Cable::Nat,
                    "host" => Cable::Host,
                    "between" => Cable::Between,
                    _ => {
                        return Err("--network must be isolated, nat, host, between or none".into());
                    }
                };
            }
            "--share" => share = Some(value()?),
            "--share-writable" => share_writer = Some(value()?),
            "--network-folder" => network_folder = Some(value()?),
            "--network-number" => {
                let number = value()?.parse().ok();
                let number = number.filter(|number| (1..=250).contains(number));
                network_number = Some(number.ok_or("--network-number must be 1 to 250")?);
            }
            "--forward" => {
                let forward = parse_forward(&value()?);
                forwards.push(forward.ok_or("--forward must be like 8080:80")?);
            }
            "--reach" => {
                let ports = parse_reach(&value()?);
                reach.push(ports.ok_or("--reach must be like 8080 or 8080:80")?);
            }
            "--address" | "--router" | "--name-server" => {
                let ip = value()?.parse::<Ipv4Addr>();
                let ip = ip.map_err(|_| format!("{name} must be like 192.168.50.20"))?;
                match name.as_str() {
                    "--address" => address = Some(ip),
                    "--router" => router = Some(ip),
                    _ => name_servers.push(ip),
                }
            }
            "--quality" => {
                quality = match value()?.as_str() {
                    "full" => None,
                    "dsl" => Some(Quality::Dsl),
                    "isdn" => Some(Quality::Isdn),
                    "modem" => Some(Quality::Modem),
                    "bad-wifi" => Some(Quality::BadWifi),
                    _ => {
                        return Err("--quality must be full, dsl, isdn, modem or bad-wifi".into());
                    }
                };
            }
            "--open-to" => open_to = Some(value()?.parse()?),
            "--mac" => {
                let address = parse_mac_address(&value()?);
                mac_address = Some(address.ok_or("--mac must be like 02:12:34:56:78:9a")?);
            }
            "--memory" => {
                memory = value()?
                    .parse()
                    .ok()
                    .filter(|megabytes| (1..=2048).contains(megabytes))
                    .ok_or("--memory must be 1 to 2048")?;
            }
            _ => return Err(format!("unknown option {name}")),
        }
    }
    if save_to.is_some() && !control {
        return Err("--save-to needs --control".into());
    }
    if command_key.is_some() && (control || !window) {
        return Err("--command-key needs the window".into());
    }
    if real_disk.is_some() && !control {
        return Err("--real-disk needs --control".into());
    }
    if start_from_disc && dvd.is_none() {
        return Err("--start-from disc needs --dvd".into());
    }
    if start_from_disc && restore.is_some() {
        return Err("--start-from cannot be used with --restore, which continues".into());
    }
    if is_radeon_trial && !(processor_threads && gpu_rom.is_some()) {
        let error = "--trial-radeon-threads needs --processors-run threads and --gpu-rom";
        return Err(error.into());
    }
    if processor_threads {
        if !has_second_processor {
            return Err("--processors-run threads needs --processors 2".into());
        }
        if gpu_rom.is_some() && !is_radeon_trial {
            return Err("--processors-run threads cannot be used with --gpu-rom yet".into());
        }
        if time == Time::Steps {
            return Err("--processors-run threads cannot be used with --time steps".into());
        }
    }
    if disk.is_none() && !disk_bases.is_empty()
        || second_disk.is_none() && !second_disk_bases.is_empty()
    {
        return Err("a base needs the disk that is linked to it".into());
    }
    if !forwards.is_empty() && !matches!(network, Cable::Nat | Cable::Host) {
        return Err("--forward needs --network nat or host".into());
    }
    if open_to.is_some() && (forwards.is_empty() || !matches!(network, Cable::Nat)) {
        return Err("--open-to needs --network nat and --forward".into());
    }
    if !reach.is_empty() && !matches!(network, Cable::Host) {
        return Err("--reach needs --network host".into());
    }
    for (at, (guest, here)) in reach.iter().enumerate() {
        if reach[..at].iter().any(|(other, _)| other == guest) {
            return Err(format!("--reach has the guest's port {guest} twice"));
        }
        if forwards.iter().any(|(forwarded, _)| forwarded == here) {
            return Err(format!(
                "--reach {here} leads back to the guest, because of --forward"
            ));
        }
    }
    let has_servers = matches!(network, Cable::Isolated | Cable::Nat | Cable::Host);
    if share.is_some() && !has_servers {
        return Err("--share needs --network isolated, nat or host".into());
    }
    if share_writer.is_some() && !(share.is_some() && control) {
        return Err("--share-writable needs --share and --control".into());
    }
    if address.is_none() && (router.is_some() || !name_servers.is_empty()) {
        return Err("--router and --name-server need --address".into());
    }
    if address.is_some() && !has_servers {
        return Err("--address needs --network isolated, nat or host".into());
    }
    if quality.is_some() && matches!(network, Cable::None) {
        return Err("--quality needs a --network other than none".into());
    }
    let addresses = address.map(|guest| Addresses::new(guest, router, &name_servers));
    let addresses = addresses.transpose()?;
    let is_between = matches!(network, Cable::Between);
    if [network_folder.is_some(), network_number.is_some()] != [is_between; 2] {
        return Err(
            "--network between, --network-folder and --network-number need each other".into(),
        );
    }
    let meeting = network_folder.zip(network_number);
    if speakers && sound_file.is_some() {
        return Err("--sound-file cannot be used with --sound speakers".into());
    }
    Ok(Options {
        firmware: firmware.ok_or("--firmware is missing")?,
        memory,
        processor,
        has_second_processor,
        processor_threads,
        is_radeon_trial,
        disk,
        disk_format,
        disk_bases,
        second_disk,
        second_disk_format,
        numbers,
        second_disk_bases,
        real_disk,
        dvd,
        start_from_disc,
        nvram,
        boot_arguments,
        network,
        addresses,
        quality,
        forwards,
        reach,
        open_to,
        meeting,
        share,
        share_writer,
        mac_address,
        speakers,
        gamepad,
        usb_ports,
        sound_file,
        gpu_rom,
        window,
        command_key: command_key.unwrap_or_default(),
        interpreter,
        raw_serial,
        restore,
        stop_clock,
        zone,
        time,
        control,
        save_to,
        screen_folder,
        spare,
        shader_cache,
        sandbox,
    })
}

/// Opens and locks a drive image.
fn open_image(path: &str, writable: bool) -> Result<File, String> {
    // It would wait for its other side. A drive of the host is fine.
    #[cfg(unix)]
    if fs::metadata(path).is_ok_and(|it| std::os::unix::fs::FileTypeExt::is_fifo(&it.file_type())) {
        return Err(format!("{path} is a pipe, not an image"));
    }
    let mut options = File::options();
    let file = options.read(true).write(writable).open(path);
    let file = file.map_err(|error| format!("cannot open {path}: {error}"))?;
    check_image(file, path, writable)
}

/// Locks a drive image that is open.
fn check_image(mut file: File, path: &str, writable: bool) -> Result<File, String> {
    let unreadable = |error: io::Error| format!("cannot open {path}: {error}");
    // Before reading: Windows does not let others read what is locked.
    saved::lock(&file, path, writable)?;
    let is_dmg = Dmg::is_one(&file).map_err(|error| unreadable(error.into()))?;
    if is_dmg && writable {
        return Err(format!(
            "{path} is a disk image in Apple's format, which can only be read. This makes a \
             machine with a copy of it:\nvblub-manager create NAME --disk-image {path:?}"
        ));
    }
    if file.seek(SeekFrom::End(0)).map_err(unreadable)? < 2048 {
        return Err(format!("{path} is too small for a drive"));
    }
    Ok(file)
}

/// Images in Apple's format are recognized by their contents. Everything else is
/// a raw one, or a drive of the host.
fn disc(file: File) -> io::Result<Drive> {
    if Dmg::is_one(&file)? {
        return Ok(Drive::Disc(Box::new(Dmg::open(file)?)));
    }
    Ok(Drive::Disc(Box::new(file)))
}

/// Without a format, a growing image is recognized by its start, and everything
/// else is a raw one.
fn hard_disk(
    file: Patient<File>,
    format: Option<DiskFormat>,
    bases: &[String],
) -> io::Result<Drive> {
    let mut start = [0; 4];
    file.read_at(0, &mut start)?;
    let guess = if &start == b"QFI\xfb" {
        DiskFormat::Qcow2
    } else {
        DiskFormat::Raw
    };
    if format.unwrap_or(guess) == DiskFormat::Raw {
        if !bases.is_empty() {
            return Err(io::Error::other("a raw image is not linked to another one"));
        }
        // A file alone ignores the flushes of the guest.
        let image = Raw::open(file, Access::Write)?;
        return Ok(Drive::HardDisk(Box::new(image)));
    }
    let image = bases::link(Qcow2::open(file, Access::Write)?, bases)?;
    Ok(Drive::HardDisk(Box::new(image)))
}

/// Reads the terminal on its own thread, because reading waits for input.
fn terminal_input() -> Receiver<Vec<u8>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let mut buffer = [0; 256];
        while let Ok(count @ 1..) = io::stdin().read(&mut buffer) {
            // The guest expects the code of the Return key.
            let bytes = buffer[..count].iter();
            let bytes = bytes.map(|&byte| if byte == b'\n' { b'\r' } else { byte });
            if sender.send(bytes.collect()).is_err() {
                break;
            }
        }
    });
    receiver
}

/// With "0x" before the numbers. The format for that also adds lines, and a
/// comma at the end.
fn hexadecimal(value: &impl fmt::Debug) -> String {
    let text = format!("{value:#x?}");
    let words: Vec<_> = text.split_whitespace().collect();
    let text = words.join(" ").replace(", }", " }");
    text.replace("( ", "(").replace(", )", ")")
}

fn describe(pc: u32, event: Event) -> String {
    let kind = |write| if write { "write to" } else { "read from" };
    match event {
        Event::Unmapped { address, write } => {
            format!("{pc:08x}: {} empty address {address:08x}", kind(write))
        }
        Event::UnknownRegister { address, write } => {
            format!("{pc:08x}: {} unknown register {address:08x}", kind(write))
        }
        Event::UnknownFirmwareItem { key } => {
            format!("{pc:08x}: unknown firmware configuration item {key:#06x}")
        }
        Event::UnknownPowerCommand { command } => {
            format!("{pc:08x}: unknown command {command:#04x} to the power management unit")
        }
        Event::UnknownDriveCommand { command } => {
            format!("{pc:08x}: unknown command {command:#04x} to a drive")
        }
        Event::UnknownDiscCommand { command } => {
            format!("{pc:08x}: unknown command {command:#04x} to the disc drive")
        }
        Event::Graphics(problem) => format!("{pc:08x}: Radeon: {}", hexadecimal(&problem)),
        Event::StartScriptNotUsed => "the settings memory has its own start script, so the \
             system will not find the sound chip or a Radeon"
            .into(),
        Event::ImageFailure => "the image of a drive could not be read or written".into(),
        Event::DiskWaits(wait) => format!("the guest gets no answer from a disk: {wait}"),
        Event::PowerOff => "the guest switched the machine off".into(),
        Event::Restart => "the guest restarts the machine".into(),
    }
}

// Managers go by this, and know nothing else about the machine.
const _: () = assert!(vblub_control::files::NVRAM_BYTES == vblub_machine::NVRAM_BYTES as u64);

/// Fills the settings memory from its file, if that exists already.
fn load_nvram(machine: &Machine, path: &str) -> Result<(), String> {
    match fs::read(path) {
        Ok(contents) => machine
            .board
            .set_nvram(contents)
            .then_some(())
            .ok_or_else(|| format!("{path} does not contain a settings memory")),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(format!("cannot read {path}: {error}")),
    }
}

/// Writes the settings memory to its file if it changed. The old file stays
/// until the new one is complete.
fn save_nvram(machine: &Machine, path: &str) -> Result<(), String> {
    let Some(contents) = machine.board.take_changed_nvram() else {
        return Ok(());
    };
    let new = format!("{path}.new");
    fs::write(&new, contents)
        .and_then(|()| vblub_control::files::rename(new.as_ref(), path.as_ref()))
        .map_err(|error| format!("cannot write {path}: {error}"))
}

/// A machine with everything that belongs to it
struct Built {
    machine: Machine,
    images: Vec<Image>,
    /// When it stopped to run, if it was restored
    paused: Option<SystemTime>,
    clock: Clock,
    own_files: OwnFiles,
    /// The network, if it leads to the internet
    nat: Option<SharedNat>,
    /// If the guest should be able to change the shared folder
    writing: Option<ShareWriting>,
    /// For the speakers, if it uses them
    mute: Option<Mute>,
    sound_answer: Option<SoundAnswer>,
    real_disk: Option<real_disk::Way>,
    /// For all images that the guest writes
    room: Room,
    meter: Meter,
    /// What does not work, although the machine does
    problems: Vec<String>,
    /// Keep other machines away from its files.
    _locks: Vec<Reserved>,
}

/// Lets the guest reach the shared folder in its network, if there is one.
fn connect(
    meter: &Meter,
    network: impl Network + 'static,
    share: Option<Server>,
    options: &Options,
) -> Box<dyn Network> {
    match share {
        Some(server) => {
            let addresses = options.addresses.clone().unwrap_or_default();
            let server = Box::new(server);
            let network = WithService::with(network, vblub_share::PORT, server, &addresses);
            slow_down(meter, network, options.quality)
        }
        None => slow_down(meter, network, options.quality),
    }
}

/// Puts the connection that a person chose between the guest and its network.
fn slow_down(
    meter: &Meter,
    network: impl Network + 'static,
    quality: Option<Quality>,
) -> Box<dyn Network> {
    match quality {
        Some(quality) => Box::new(meter.watch_network(Line::new(network, quality))),
        None => Box::new(meter.watch_network(network)),
    }
}

/// The machine's own files, which the guest must not reach through a shared folder
fn own_files(options: &Options) -> Vec<&Path> {
    let own = [
        &options.disk,
        &options.second_disk,
        &options.nvram,
        &options.save_to,
        &options.restore,
    ];
    let own = own.into_iter().flatten();
    let own = own
        .chain(&options.disk_bases)
        .chain(&options.second_disk_bases);
    own.map(Path::new).collect()
}

/// The shared folder itself, if a guest may see it. The sandbox needs to know that
/// before it closes: whatever it opens stays open, also if the folder is refused later.
fn good_share(options: &Options) -> Option<PathBuf> {
    let path = options.share.as_ref()?;
    DiskFolder::check(Path::new(path), &own_files(options)).ok()
}

/// What becomes of the wish that the guest can change the shared folder
struct ShareWriting {
    /// Why it can only read it
    problem: Option<String>,
    end: Option<WritingEnd>,
    notices: Receiver<Told>,
}

/// So many notices that are only texts wait at most until the manager takes them.
const MAX_NOTICES: usize = 256;

/// The guest cannot use the shared folder while it waits for a notice to be in the pipe. If
/// the manager does not read for so long, it goes on, and the notice waits in the queue.
const TIME_TO_BE_TOLD: Duration = Duration::from_secs(2);

/// A notice on its way to the manager. Whoever waits for it goes on when this is dropped.
struct Told {
    notice: Notice,
    _waiting: Option<SyncSender<()>>,
    /// For one that is only a text: how many of them wait
    texts: Option<Arc<AtomicUsize>>,
}

impl Drop for Told {
    fn drop(&mut self) {
        if let Some(texts) = &self.texts {
            texts.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Takes the notices of the shared folder. Of those that are only texts, some can be lost
/// if nobody reads them. The manager counts the others: they say what only this process
/// has. Before it writes a version back, that is in the pipe, where the manager can still
/// read it if this process is ended a moment later.
fn notices(patience: Duration) -> (impl Fn(Notice) + Send + 'static, Receiver<Told>) {
    let (sender, notices) = mpsc::channel();
    let texts = Arc::new(AtomicUsize::new(0));
    let send = move |notice, _waiting, texts| {
        let told = Told {
            notice,
            _waiting,
            texts,
        };
        sender.send(told).is_ok()
    };
    let tell = move |notice| match notice {
        Notice::Returning { .. } => {
            let (waiting, is_told) = mpsc::sync_channel(0);
            if send(notice, Some(waiting), None) {
                // Nothing is ever sent.
                _ = is_told.recv_timeout(patience);
            }
        }
        Notice::Homeless { .. }
        | Notice::Returned { .. }
        | Notice::Copied { .. }
        | Notice::CameBack { .. } => _ = send(notice, None, None),
        Notice::Beside { .. }
        | Notice::OnlyKept { .. }
        | Notice::KeptMoved { .. }
        | Notice::OldChanged { .. } => {
            let count = texts.fetch_add(1, Ordering::AcqRel);
            if count < MAX_NOTICES {
                send(notice, None, Some(texts.clone()));
            } else {
                texts.fetch_sub(1, Ordering::AcqRel);
            }
        }
    };
    (tell, notices)
}

/// `refusal` says why nobody may write into the folder, whatever the options are.
fn open_share(
    path: &str,
    options: &Options,
    refusal: Option<String>,
) -> Result<(Server, Option<ShareWriting>), String> {
    let own = own_files(options);
    let folder = DiskFolder::open(Path::new(path), &own);
    let mut folder = folder.map_err(|error| error.to_string())?;
    let writing = options.share_writer.as_ref().map(|name| {
        let (tell, notices) = notices(TIME_TO_BE_TOLD);
        let notice = Box::new(tell);
        let result = match refusal {
            Some(reason) => Err(reason),
            None => folder
                .allow_writing(name, options.spare.as_deref().map(Path::new), notice)
                .map_err(|reason| reason.to_string()),
        };
        ShareWriting {
            end: result.is_ok().then(|| folder.writing_end()),
            problem: result.err(),
            notices,
        }
    });
    let server = Server::new(Box::new(folder)).map_err(|error| error.to_string())?;
    Ok((server, writing))
}

impl Options {
    /// The file for the number of a disk
    fn number_of(&self, disk: &str) -> String {
        let folder = self.numbers.as_ref();
        let number = folder.and_then(|folder| number_file_in(folder, disk));
        number.unwrap_or_else(|| number_file(disk))
    }
}

/// `sound` is where the guest is heard, if that is known already. `no_writing` says why
/// the guest cannot change the shared folder. `is_locked_in` is about the sandbox.
fn build(
    options: &Options,
    real_disk: Option<RealDisk>,
    sound: Option<Result<Sound, Silence>>,
    no_writing: Option<String>,
    is_locked_in: bool,
) -> Result<Built, String> {
    let number = |disk: &Option<String>| disk.as_ref().map(|disk| options.number_of(disk));
    let numbers = [&options.disk, &options.second_disk].map(number);
    let own_files = OwnFiles::new(&Paths {
        firmware: Some(&options.firmware),
        disk: options.disk.as_deref(),
        second_disk: options.second_disk.as_deref(),
        number: numbers[0].as_deref(),
        second_number: numbers[1].as_deref(),
        bases: [&options.disk_bases[..], &options.second_disk_bases].concat(),
        dvd: options.dvd.as_deref(),
        nvram: options.nvram.as_deref(),
        gpu_rom: options.gpu_rom.as_deref(),
        restore: options.restore.as_deref(),
        save_to: options.save_to.as_deref(),
        sound_file: options.sound_file.as_deref(),
    })?;
    let replaced = [&options.nvram, &options.save_to].into_iter().flatten();
    let locks = replaced
        .map(|path| saved::reserve(path))
        .collect::<Result<_, _>>()?;
    let firmware = files::read_file(Path::new(&options.firmware), MAX_ROM_FILE)
        .map_err(|error| format!("cannot read {}: {error}", options.firmware))?;
    let ram = options.memory << 20;
    let has_radeon = options.gpu_rom.is_some();
    let machine = if let Some(path) = &options.gpu_rom {
        let rom = files::read_file(Path::new(path), MAX_ROM_FILE)
            .map_err(|error| format!("cannot read {path}: {error}"))?;
        let rom = CardRom::new(rom).map_err(|error| format!("{path}: {error}"))?;
        Machine::with_radeon(ram, &firmware, rom)
    } else {
        Machine::new(ram, &firmware)
    };
    let mut machine = machine.map_err(|error| error.to_string())?;
    machine.cpu.pvr = options.processor;
    if options.has_second_processor {
        let result = machine.add_processor();
        result.map_err(|error| format!("cannot add a processor: {error}"))?;
    }
    if options.processor_threads {
        let result = if options.is_radeon_trial {
            eprintln!("[Trial: the Radeon with threads for the processors. The guest may break]");
            machine.try_threads_with_radeon()
        } else {
            machine.use_threads()
        };
        result.map_err(|error| format!("cannot start a thread for a processor: {error}"))?;
    }
    if let Some(path) = &options.nvram {
        load_nvram(&machine, path)?;
    }
    if let Some(arguments) = &options.boot_arguments
        && !machine.board.set_boot_arguments(arguments)
    {
        return Err("--boot-args is too long".into());
    }
    if let Some(address) = options.mac_address
        && !machine.board.set_mac_address(address)
    {
        return Err("--mac is the address of a group or of nobody".into());
    }
    if options.gamepad {
        machine.board.add_gamepad();
    }
    if options.usb_ports {
        machine.board.add_usb_ports();
    }
    let meter = Meter::new();
    let mut problems = Vec::new();
    let mut shared_nat = None;
    let share = options.share.as_ref().and_then(|path| {
        let share = open_share(path, options, no_writing);
        // The machine is useful without it.
        share
            .map_err(|error| problems.push(format!("{path} cannot be shared: {error}")))
            .ok()
    });
    let (share, writing) = share.unzip();
    let writing = writing.flatten();
    // Nothing is reached wrongly, because private addresses are blocked. The
    // computer may only be on the way, so the machine starts.
    if matches!(options.network, Cable::Nat)
        && let Some(near) = options
            .addresses
            .as_ref()
            .and_then(Addresses::find_neighbour)
    {
        problems.push(format!(
            "the machine's own network has the same addresses as {}, which this computer is in \
             ({}); others are clearer",
            near.network, near.name
        ));
    }
    let addresses = options.addresses.clone().unwrap_or_default();
    let network: Option<Box<dyn Network>> = match options.network {
        Cable::None => None,
        Cable::Isolated => Some(connect(&meter, Isolated::with(&addresses), share, options)),
        Cable::Nat | Cable::Host => {
            let mut nat = match options.network {
                Cable::Host => Nat::to_host(&addresses, &options.reach),
                _ => Nat::with(&addresses),
            };
            for &(here, guest) in &options.forwards {
                if let Err(error) = nat.forward(here, guest) {
                    // The machine is useful without it.
                    problems.push(format!(
                        "port {here} of this computer does not lead to the machine: {error}"
                    ));
                }
            }
            if let Some(network) = options.open_to {
                problems.extend(nat.open_to(network));
            }
            let nat = SharedNat::new(nat);
            shared_nat = Some(nat.clone());
            Some(connect(&meter, nat, share, options))
        }
        Cable::Between => {
            let (folder, number) = options.meeting.as_ref().expect("checked before");
            let network = Between::join(folder.as_ref(), *number).unwrap_or_else(|error| {
                problems.push(format!(
                    "the machine is alone in its network, because it cannot join: {error}"
                ));
                Between::alone(*number)
            });
            Some(slow_down(&meter, network, options.quality))
        }
    };
    if let Some(network) = network {
        machine.board.connect_network(network);
    }
    let mut images = Vec::new();
    // Without a manager, nobody could let the machine go on. Without threads for the
    // drives, all of it would wait.
    let room = Room::new(options.control && options.time == Time::Host);
    let (disc_bus, disc_position) = DISC_DRIVE;
    // The drive is always there, for a disc that may come later.
    let connected = machine
        .board
        .connect(disc_bus, disc_position, Drive::NoDisc);
    connected.map_err(|error| error.to_string())?;
    // Both hard disks are on one cable, as in a Power Mac G4.
    for (at, place, path, format, bases) in [
        (
            (0, 0),
            "disk",
            &options.disk,
            options.disk_format,
            &options.disk_bases[..],
        ),
        (
            (0, 1),
            "second-disk",
            &options.second_disk,
            options.second_disk_format,
            &options.second_disk_bases,
        ),
        (DISC_DRIVE, DISC_PLACE, &options.dvd, None, &[]),
    ] {
        let Some(path) = path else {
            continue;
        };
        let writable = place != DISC_PLACE;
        let file = open_image(path, writable)?;
        let result = file.try_clone().and_then(|file| {
            let drive = if writable {
                hard_disk(room.watch(file, path), format, bases)?
            } else {
                disc(file)?
            };
            let (bus, position) = at;
            machine
                .board
                .connect(bus, position, meter.watch_drive(drive))
        });
        result.map_err(|error| format!("cannot read {path}: {error}"))?;
        images.push(Image {
            place,
            path: path.clone(),
            file,
            number: writable.then(|| options.number_of(path)),
            known: None,
            below: bases.last().cloned(),
        });
    }
    let mut real_disk_way = None;
    if let Some(real_disk) = real_disk {
        let result =
            real_disk
                .open(options.time == Time::Host, &room)
                .and_then(|(disk, own, way)| {
                    real_disk_way = Some(way);
                    images.extend(own);
                    let (bus, position) = real_disk::PLACE;
                    let drive = meter.watch_drive(Drive::HardDisk(Box::new(disk)));
                    machine.board.connect(bus, position, drive)
                });
        result.map_err(|error| format!("cannot use the real disk: {error}"))?;
    }
    if options.start_from_disc {
        machine.board.start_from_disc();
    }
    // With "steps", every run is the same.
    if options.time == Time::Host {
        let threads = machine.use_drive_threads();
        threads.map_err(|error| format!("cannot start a thread for a drive: {error}"))?;
    }
    // With "steps", every run is the same.
    let keeps_pace = options.time == Time::Host && !options.stop_clock;
    let mut clock = Clock::new(options.zone, keeps_pace);
    clock.set(&machine);
    if options.window {
        machine.board.use_screen();
    }
    if !options.interpreter {
        let translator = machine.use_translator();
        if !translator.map_err(|error| format!("cannot get memory for code: {error}"))? {
            eprintln!(
                "This processor lacks AVX2, BMI2, FMA, LZCNT or MOVBE, so everything is interpreted: slow."
            );
        }
    }
    // Before restoring, which replaces the file for the settings memory.
    if let Some(path) = &options.sound_file {
        machine
            .board
            .connect_speaker(Box::new(WavFile::create(path)?));
    }
    let (mut mute, mut sound_answer) = (None, None);
    if options.speakers {
        match sound.unwrap_or_else(speakers::open) {
            Ok(sound) => {
                (mute, sound_answer) = (Some(sound.mute), sound.answer);
                machine.board.connect_speaker(sound.speaker);
            }
            Err(silence) => problems.push(confine::explain(
                format!("the guest is not heard: {}", silence.reason),
                is_locked_in,
                silence.can_be_sandbox,
            )),
        }
    }
    if options.gpu_rom.is_some() {
        let painter = VulkanPainter::new();
        let no_card = match &painter {
            Ok(Some(painter)) => painter.is_processor().then_some(graphics::SLOW),
            Ok(None) => Some(graphics::MISSING),
            Err(_) => None,
        };
        if let Some(text) = no_card.filter(|_| has_radeon) {
            problems.push(text.into());
            // Only here: the window and `vblub-manager` have their own ways without it.
            if is_locked_in {
                eprintln!("[If other programs find the card, try it with --no-sandbox]");
            }
        }
        match painter {
            Ok(Some(painter)) => {
                eprintln!("[The Radeon draws with {}]", painter.device());
                machine.board.set_painter(Box::new(painter));
            }
            Ok(None) => eprintln!("[There is no Vulkan library, or no device for it]"),
            Err(error) if has_radeon => problems.push(confine::explain(
                format!("{}{error}", graphics::BROKEN),
                is_locked_in,
                painter::can_be_sandbox(&error),
            )),
            Err(_) => {}
        }
    }
    let mut paused = None;
    if let Some(path) = &options.restore {
        let restored = saved::restore(machine, &images, path)?;
        machine = restored.0;
        paused = Some(restored.1);
        clock.restored(restored.2);
        // Nobody knows whether its buttons are still held.
        let board = &machine.board;
        board.use_gamepad(|gamepad| gamepad.set(PadState::default()));
        if let Some(path) = &options.nvram {
            // The file may be from another time than the machine.
            let contents = machine.board.nvram();
            saved::replace(path, |file| file.write_all(&contents))?;
        }
    }
    Ok(Built {
        machine,
        images,
        paused,
        clock,
        own_files,
        nat: shared_nat,
        writing,
        mute,
        sound_answer,
        real_disk: real_disk_way,
        room,
        meter,
        problems,
        _locks: locks,
    })
}

/// Runs the machine until it stops or `stop` is set, with its serial port on
/// the terminal. `nvram` is the file for the settings memory.
fn emulate(
    mut machine: Machine,
    images: &[Image],
    nvram: Option<&str>,
    time: Time,
    mut clock: Clock,
    raw_serial: bool,
    stop: &AtomicBool,
) -> Result<(), String> {
    // Not earlier: as long as it does not run, a saved machine is not lost.
    saved::forget_states(images)?;
    let result = emulate_until(&mut machine, nvram, time, &mut clock, raw_serial, stop);
    let saved = nvram.map_or(Ok(()), |path| save_nvram(&machine, path));
    result.and(saved)
}

fn emulate_until(
    machine: &mut Machine,
    nvram: Option<&str>,
    time: Time,
    clock: &mut Clock,
    raw_serial: bool,
    stop: &AtomicBool,
) -> Result<(), String> {
    let input = terminal_input();
    let is_filtered = !raw_serial && io::stdout().is_terminal();
    let mut texts: [SerialText; 2] = Default::default();
    let mut finished = false;
    let mut last_save = Instant::now();
    let mut naps = Naps::new(time);
    while !finished && !stop.load(Ordering::Relaxed) {
        let mut restart = false;
        let result = machine.run(naps.share(), |pc, event| {
            eprintln!("[{}]", describe(pc, event));
            finished |= event == Event::PowerOff;
            restart |= event == Event::Restart;
        });

        let mut output = io::stdout().lock();
        for (port, text) in [Port::A, Port::B].into_iter().zip(&mut texts) {
            let mut bytes = machine.board.take_serial_output(port);
            if is_filtered {
                bytes = text.add(&bytes).into_bytes();
            }
            output
                .write_all(&bytes)
                .and_then(|()| output.flush())
                .map_err(|error| format!("cannot write to the terminal: {error}"))?;
        }
        if let Err(stop) = result {
            return Err(format!(
                "the processor stopped: machine check at address {:08x}\n{:08x?}",
                stop.address, machine.cpu
            ));
        }
        if let Some(path) = nvram
            && last_save.elapsed() >= TIME_PER_SAVE
        {
            save_nvram(machine, path)?;
            last_save = Instant::now();
        }
        if restart {
            machine.restart();
        }
        for bytes in input.try_iter() {
            machine.board.send_serial_input(Port::A, &bytes);
        }
        let wait = naps.wait(machine, Instant::now());
        if !machine.wait_for_drives(wait) {
            thread::sleep(wait);
        }
        naps.finish(machine, Instant::now());
        clock.keep_pace(machine);
    }
    Ok(())
}

fn run_controlled(options: &Options) -> Result<(), String> {
    let output = Output::new(io::stdout());
    let sound = confine::sound(options);
    // Before the sandbox, which does not let anybody ask any more
    let no_writing = confine::no_writing(options);
    let sandbox = confine::confine(options);
    let reason = sandbox.reason.as_deref().unwrap_or("only what it needs");
    eprintln!("[Sandbox: {:?}, {reason}]", sandbox.protection);
    let is_locked_in = sandbox.protection != Protection::None;
    let (input, handed_over) =
        orders::input().map_err(|error| format!("no standard input: {error}"))?;
    let mut input = BufReader::new(input);
    let real_disk = options
        .real_disk
        .map(|size| RealDisk::receive(size, &mut input, &handed_over, &output));
    let built = real_disk
        .transpose()
        .and_then(|real_disk| build(options, real_disk, sound, no_writing, is_locked_in));
    let mut built = built.inspect_err(|message| {
        let message = message.clone();
        output.event(vblub_control::Event::Failed { message });
    })?;
    built
        .problems
        .extend(confine::problem(options.sandbox, &sandbox));
    let setup = control::Setup {
        machine: built.machine,
        images: built.images,
        own_files: built.own_files,
        nat: built.nat,
        writing: built.writing,
        mute: built.mute,
        sound_answer: built.sound_answer,
        handed_over,
        real_disk: built.real_disk,
        room: built.room,
        sandbox,
        meter: built.meter,
        problems: built.problems,
        memory: options.memory,
        nvram: options.nvram.clone(),
        save_to: options.save_to.clone(),
        paused: built.paused,
        clock: built.clock,
        clock_goes_on: !options.stop_clock,
        time: options.time,
    };
    control::run(setup, input, output)
}

fn run(options: &Options) -> Result<(), String> {
    timers::be_exact();
    if options.control {
        return run_controlled(options);
    }
    // Declared first, so that the locks last until the machine is gone.
    let Built {
        machine,
        images,
        paused,
        mut clock,
        sound_answer,
        problems,
        _locks,
        ..
    } = build(options, None, confine::sound(options), None, false)?;
    for problem in problems {
        eprintln!("[{problem}]");
    }
    if let Some(answer) = sound_answer {
        speakers::wait_for_answer(answer, TIME_TO_ANSWER, |reason| {
            eprintln!("[the guest is not heard: {reason}]");
        });
    }
    if let Some(paused) = paused
        && !options.stop_clock
    {
        clock.go_on(&machine, paused);
    }
    // The program that controlled it may have gone away with keys pressed.
    machine.board.use_keyboard(Keyboard::release_all);
    let stop = Arc::new(AtomicBool::new(false));
    if !options.window {
        return emulate(
            machine,
            &images,
            options.nvram.as_deref(),
            options.time,
            clock,
            options.raw_serial,
            &stop,
        );
    }
    let mut thread = None;
    let shown = window::show(machine.board.clone(), options.command_key, |window| {
        let (stop, nvram, time) = (stop.clone(), options.nvram.clone(), options.time);
        let raw_serial = options.raw_serial;
        thread = Some(thread::spawn(move || {
            let result = emulate(
                machine,
                &images,
                nvram.as_deref(),
                time,
                clock,
                raw_serial,
                &stop,
            );
            // Fails only if the window is closed already.
            let _ = window.send_event(MachineStopped);
            result
        }));
    });
    stop.store(true, Ordering::Relaxed);
    if let Some(thread) = thread {
        thread.join().map_err(|_| "the emulator failed")??;
    }
    shown.map_err(|error| format!("cannot show a window: {error}\nTry --no-window."))
}

fn main() -> ExitCode {
    vblub_control::handles::keep_own();
    vblub_control::handles::allow_many();
    let arguments: Vec<_> = env::args().skip(1).collect();
    if arguments.iter().any(|a| a == "--help" || a == "-h") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if arguments == ["--version"] {
        println!("vblub {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    #[cfg(target_os = "linux")]
    if arguments == [player::ARGUMENT] {
        return player::run();
    }
    let options = match parse(arguments.into_iter()) {
        Ok(options) => options,
        Err(message) => {
            eprintln!("vblub: {message}\n\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    match run(&options) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("vblub: {message}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{env, ffi::OsString, process};

    /// Nobody reads, and there are more notices than may wait.
    #[test]
    fn what_only_this_process_has_is_always_told() {
        const PATIENCE: Duration = Duration::from_secs(60);
        let (tell, notices) = notices(PATIENCE);
        let file = || OsString::from("Letter");
        for _ in 0..2 * MAX_NOTICES {
            tell(Notice::OnlyKept { file: file() });
        }
        let is_told = Arc::new(AtomicBool::new(false));
        let teller = thread::spawn({
            let is_told = is_told.clone();
            move || {
                tell(Notice::Returning { file: file() });
                is_told.store(true, Ordering::Release);
                tell(Notice::Returned { file: file() });
                // There is room again.
                tell(Notice::OnlyKept { file: file() });
            }
        });
        // It comes while there is no room for a text.
        thread::sleep(Duration::from_millis(50));
        let next = || notices.recv_timeout(PATIENCE).ok();
        let mut texts = 0;
        let returning = loop {
            let told = next().expect("what the process has was lost");
            match told.notice {
                Notice::OnlyKept { .. } => texts += 1,
                _ => break told,
            }
        };
        assert_eq!(texts, MAX_NOTICES);
        assert_eq!(returning.notice, Notice::Returning { file: file() });
        thread::sleep(Duration::from_millis(50));
        assert!(!is_told.load(Ordering::Acquire), "it did not wait");
        drop(returning);
        let rest: Vec<_> = std::iter::from_fn(next)
            .map(|it| it.notice.clone())
            .collect();
        let returned = Notice::Returned { file: file() };
        assert_eq!(rest, [returned, Notice::OnlyKept { file: file() }]);
        teller.join().unwrap();
    }

    /// The guest's disk is locked while the version is written back.
    #[test]
    fn nobody_waits_for_ever_until_a_notice_is_read() {
        let (tell, notices) = notices(Duration::from_millis(20));
        let all = || {
            let file = || OsString::from("Letter");
            let (one, other) = (file(), file());
            let homeless = Notice::Homeless {
                file: file(),
                is_full: true,
            };
            [
                Notice::Returning { file: one },
                homeless,
                Notice::CameBack {
                    file: other,
                    copy: None,
                },
            ]
        };
        for _ in 0..MAX_NOTICES {
            all().into_iter().for_each(&tell);
        }
        drop(tell);
        let told: Vec<_> = notices.iter().map(|it| it.notice.clone()).collect();
        assert_eq!(told.len(), 3 * MAX_NOTICES);
        assert!(told.chunks(3).all(|three| three == all()));
    }

    /// Reading a locked file fails on Windows, and the message would not say why.
    #[test]
    fn numbers_of_the_card_are_hexadecimal() {
        let problem = vblub_machine::CardProblem::Command { opcode: 0x32 };
        let command = describe(0x1234, Event::Graphics(problem));
        assert_eq!(command, "00001234: Radeon: Command { opcode: 0x32 }");
        assert_eq!(hexadecimal(&Some(0x32)), "Some(0x32)");
    }

    #[test]
    fn images_are_locked_before_they_are_read() {
        let path = env::temp_dir().join(format!("vblub-order-{}", process::id()));
        // Every look at the contents finds something wrong.
        let mut contents = [0; 512];
        contents[..4].copy_from_slice(b"koly");
        fs::write(&path, contents).unwrap();
        let name = path.to_str().unwrap();
        let message = |writable| open_image(name, writable).unwrap_err();
        let [alone, reader, writer] = [None, Some(false), Some(true)].map(|other| {
            let _other = other.map(|exclusive| {
                let mut options = File::options();
                let file = options.read(true).write(true).open(&path).unwrap();
                saved::lock(&file, name, exclusive).unwrap();
                file
            });
            [message(false), message(true)]
        });
        fs::remove_file(&path).unwrap();
        assert!(alone[0].contains("too small"), "{}", alone[0]);
        assert!(alone[1].contains("Apple's format"), "{}", alone[1]);
        assert_eq!(reader[0], alone[0]);
        for text in writer.iter().chain([&reader[1]]) {
            assert!(text.contains("in use"), "{text}");
        }
    }

    /// The guest of a raw disk can write whatever it wants to its start.
    #[test]
    fn known_formats_are_not_guessed() {
        let path = env::temp_dir().join(format!("vblub-format-{}", process::id()));
        let open = |start: &[u8], format| {
            let mut contents = [0; 4096];
            contents[..start.len()].copy_from_slice(start);
            fs::write(&path, contents).unwrap();
            let file = Room::new(false).watch(File::open(&path).unwrap(), "");
            hard_disk(file, format, &[]).is_ok()
        };
        // Not a sound image, so only a raw disk can be opened.
        for (format, works) in [
            (None, false),
            (Some(DiskFormat::Raw), true),
            (Some(DiskFormat::Qcow2), false),
        ] {
            assert_eq!(open(b"QFI\xfb", format), works);
        }
        assert!(open(b"", None));
        assert!(!open(b"", Some(DiskFormat::Qcow2)));
        fs::remove_file(&path).unwrap();
    }

    #[test]
    fn command_key_is_for_the_window() {
        let options = |more: &[&str]| {
            let all = ["--firmware", "rom"].iter().chain(more);
            parse(all.map(|text| text.to_string())).map(|options| options.command_key)
        };
        assert_eq!(options(&[]), Ok(CommandKey::Windows));
        for key in CommandKey::ALL {
            assert_eq!(options(&["--command-key", key.name()]), Ok(key));
            // The help has all of them.
            assert!(USAGE.contains(key.name()));
        }
        let refused = |more: &[&str]| options(more).unwrap_err();
        assert!(refused(&["--command-key", "teapot"]).contains("must be windows"));
        for other in ["--no-window", "--control"] {
            let problem = refused(&["--command-key", "alt", other]);
            assert!(problem.contains("needs the window"), "{problem}");
        }
    }

    #[test]
    fn processors_run_in_turns_or_in_threads() {
        let threads = |arguments: &str| {
            let all = format!("--firmware rom {arguments}");
            let options = parse(all.split_whitespace().map(String::from));
            options.map(|options| options.processor_threads)
        };
        for (arguments, expected) in [
            ("", false),
            ("--processors 2", false),
            ("--processors 2 --processors-run turns", false),
            ("--processors 2 --processors-run threads", true),
            ("--processors-run threads --processors 2 --time host", true),
            ("--processors-run turns --time steps --gpu-rom card", false),
            (
                "--processors 2 --processors-run threads --gpu-rom card --trial-radeon-threads",
                true,
            ),
        ] {
            assert_eq!(threads(arguments), Ok(expected), "{arguments}");
        }
        for (arguments, reason) in [
            ("", "needs --processors 2"),
            ("--processors 1", "needs --processors 2"),
            ("--processors 2 --gpu-rom card", "--gpu-rom"),
            ("--processors 2 --time steps", "--time steps"),
        ] {
            let message = threads(&format!("--processors-run threads {arguments}")).unwrap_err();
            assert!(message.contains(reason), "{arguments}: {message}");
        }
        for arguments in [
            "--processors-run both",
            "--processors-run",
            "--trial-radeon-threads",
            "--processors 2 --processors-run threads --trial-radeon-threads",
            "--processors 2 --gpu-rom card --trial-radeon-threads",
        ] {
            assert!(threads(arguments).is_err(), "{arguments}");
        }
    }

    #[test]
    fn mac_addresses_are_parsed() {
        let address = Some([2, 0x12, 0x34, 0x56, 0x78, 0x9a]);
        assert_eq!(parse_mac_address("02:12:34:56:78:9A"), address);
        for text in [
            "",
            "02:12:34:56:78",
            "02:12:34:56:78:9a:",
            "02:12:34:56:78:9g",
            "2:12:34:56:78:9a",
            "02:12:34:56:78:+a",
            "021234:56:78:9a",
        ] {
            assert_eq!(parse_mac_address(text), None, "{text}");
        }
    }
}
