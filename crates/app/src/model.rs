//! What the interface knows, and what is possible at the moment. Nothing here
//! draws or waits.

use crate::{
    full::{FullScreen, Menu},
    shortcut::{Listening, Purpose, Shortcuts},
};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fmt,
    net::Ipv4Addr,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use vblub_control::{CommandKey, MachineState, Usage, graphics};
use vblub_input::Area;
use vblub_manager::{
    Abilities, Ability, AssistantChoice, AssistantDeed, AssistantSettings, AssistantSetup,
    Automatic, CardRom, ChosenDisk, CloneKind, Condition, Controller, Disk, DiskCheck, DiskImage,
    Elsewhere, Entry, Forward, Graphics, Group, Heard, HistoryStep, KeptFiles, Layout, MacAddress,
    MachineAssistants, Near, Network, OnlyHere, Openness, OwnAddresses, Preferences, Priority,
    Processor, Quality, Reach, RealDiskNews, RealDiskState, RealDisks, SerialLog, Settings,
    ShareState, ShareWriting, SharedNetwork, SnapshotSize, Sound, StartFrom, System, Trashed,
    UnseenNotice, ViewerSettings, Want, Warning, memory, shell_line,
};
use vblub_manager::{
    CAN_HAND_OVER, CAN_READ_REAL_DISKS, UsbAdvice, UsbDevice, UsbDevices, UsbNews, UsbState,
};

pub const MEMORY_SIZES: [u32; 4] = [256, 512, 1024, 2048];
/// Seconds that the graphs show
pub const HISTORY: usize = 120;
/// Seconds that the graph of the speed has room for
pub const SPEED_SECONDS: usize = 60;
/// Percent from which on a machine keeps up. Below 100, or it would flicker.
pub const FULL_SPEED: u8 = 95;
/// Gigabytes
pub const DISK_SIZES: [u64; 4] = [10, 20, 40, 80];
/// A desktop needs about 2 seconds to open a stick, and longer for a large disk.
const TIME_TO_OPEN: Duration = Duration::from_secs(10);
const LARGER_SIZES: [u64; 7] = [20, 40, 80, 120, 250, 500, 1000];

/// Some sizes in GB above this one in bytes
pub fn larger_sizes(now: u64) -> Vec<u64> {
    let larger = LARGER_SIZES.into_iter().filter(|size| size << 30 > now);
    larger.take(4).collect()
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    /// The settings cannot be read.
    Damaged,
    /// The same, because a newer version of vBlub wrote them. Nothing is wrong with them.
    Newer,
    Off,
    /// Only a pattern for clones
    Template,
    Suspended,
    /// This program copies or replaces its disks.
    Busy,
    /// Another program runs it, or it is still saving itself.
    InUse,
    Starting,
    Running,
    Paused,
    Suspending,
    SwitchingOff,
    /// It ends and goes on for a snapshot with its memory.
    TakingSnapshot,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Damaged => "Damaged",
            Self::Newer => "From a newer vBlub",
            Self::Off => "Off",
            Self::Template => "Template",
            Self::Busy => "Working on its disks…",
            Self::Suspended => "Suspended",
            Self::InUse => "In use elsewhere",
            Self::Starting => "Starting…",
            Self::Running => "Running",
            Self::Paused => "Paused",
            Self::Suspending => "Suspending…",
            Self::SwitchingOff => "Switching off…",
            Self::TakingSnapshot => "Taking a snapshot…",
        }
    }

    /// It has a process and takes commands.
    pub fn is_on(self) -> bool {
        matches!(self, Self::Running | Self::Paused)
    }

    /// Its page has a screen: it has a process, or gets or had one a moment ago.
    pub fn has_screen(self) -> bool {
        let is_moving = matches!(
            self,
            Self::Starting | Self::Suspending | Self::SwitchingOff | Self::TakingSnapshot
        );
        self.is_on() || is_moving
    }

    /// What the most important button does
    pub fn main_power(self) -> Option<Power> {
        match self {
            Self::Off | Self::Suspended => Some(Power::Start),
            Self::Running => Some(Power::Pause),
            Self::Paused => Some(Power::Resume),
            _ => None,
        }
    }

    pub fn allows(self, power: Power) -> bool {
        match power {
            Power::Start => matches!(self, Self::Off | Self::Suspended),
            Power::Pause | Power::ShutDown => self == Self::Running,
            Power::Resume => self == Self::Paused,
            Power::Suspend | Power::Reset | Power::Off => self.is_on(),
            Power::DiscardState => self == Self::Suspended,
            Power::RemoveDisk | Power::StartFromDisc => self == Self::Off,
            Power::Delete => {
                let is_still = matches!(self, Self::Off | Self::Template | Self::Suspended);
                is_still || matches!(self, Self::Damaged | Self::Newer)
            }
        }
    }

    pub fn from_condition(condition: Condition) -> Self {
        match condition {
            Condition::Off => Self::Off,
            Condition::Saved => Self::Suspended,
            Condition::InUse => Self::InUse,
        }
    }

    pub fn from_state(state: MachineState) -> Self {
        match state {
            MachineState::Running => Self::Running,
            MachineState::Paused => Self::Paused,
            // The process ends next.
            MachineState::Off | MachineState::Failed | MachineState::Unknown => Self::SwitchingOff,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Power {
    /// Also continues a suspended machine.
    Start,
    /// Only this once, and only with a disc in the drive
    StartFromDisc,
    Pause,
    Resume,
    Suspend,
    /// Only asks the system.
    ShutDown,
    Reset,
    Off,
    DiscardState,
    /// The second hard disk
    RemoveDisk,
    Delete,
}

impl Power {
    /// What the button says, and what it says before a loss
    pub fn label(self, status: Status) -> &'static str {
        match self {
            Self::Start if status == Status::Suspended => "Resume",
            Self::Start => "Start",
            Self::StartFromDisc => "Start from the disc",
            Self::Pause => "Pause",
            Self::Resume => "Resume",
            Self::Suspend => "Suspend to disk",
            Self::ShutDown => "Shut down…",
            Self::Reset => "Reset",
            Self::Off => "Force off",
            Self::DiscardState => "Discard saved state",
            Self::RemoveDisk => "Move this disk to trash",
            Self::Delete => "Move to trash",
        }
    }

    /// The question before something is lost
    pub fn question(self) -> Option<&'static str> {
        match self {
            Self::Off => Some("Really force off?"),
            Self::Reset => Some("Really reset?"),
            Self::DiscardState => Some("Really discard?"),
            Self::RemoveDisk => Some("Really move this disk?"),
            Self::Delete => Some("Really move to trash?"),
            _ => None,
        }
    }
}

/// Whether a machine kept up, in percent
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pace {
    /// 100 is full speed.
    pub speed: u8,
    /// How much it had to do, if that is known
    pub busy: Option<u8>,
}

impl Pace {
    /// The only place where these numbers come in. None if nothing measured them.
    fn new(usage: &Usage) -> Option<Self> {
        let speed = usage.speed?.min(100);
        let busy = usage.busy.map(|busy| busy.min(100));
        Some(Self { speed, busy })
    }
}

/// A snapshot of a machine
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Moment {
    pub name: String,
    /// Seconds since 1970
    pub time: u64,
    /// The settings that were different then; with memory, only those that going back
    /// changes
    pub differences: Vec<String>,
    pub is_automatic: bool,
    /// The place of the snapshot that it was made from
    pub before: Option<usize>,
    pub size: SnapshotSize,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SnapshotUse {
    GoBack,
    Delete,
}

impl SnapshotUse {
    pub fn is_possible(self, machine: &Machine) -> bool {
        let discards = machine.settings.as_ref();
        if discards.is_ok_and(|settings| settings.discards_changes) {
            return false;
        }
        match self {
            Self::GoBack => matches!(machine.status, Status::Off | Status::Suspended),
            Self::Delete => machine.status == Status::Off,
        }
    }

    /// Whether the machine can get another snapshot now
    pub fn is_new_possible(machine: &Machine) -> bool {
        let settings = machine.settings.as_ref();
        let discards = settings.is_ok_and(|settings| settings.discards_changes);
        Self::GoBack.is_possible(machine) || machine.status.is_on() && !discards
    }
}

/// What deleting left, which still takes space
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Trash {
    pub items: Vec<Trashed>,
    /// Bytes that emptying it would free
    pub space: u64,
}

#[derive(Clone, Debug)]
pub struct Machine {
    pub id: String,
    /// The text says what is wrong with them.
    pub settings: Result<Settings, String>,
    /// Its name if [`Machine::status`] is [`Status::Newer`]
    pub newer: Option<String>,
    pub status: Status,
    pub folder: String,
    pub graphics: Graphics,
    /// The bytes that the guest sees on both disks, if they are known
    pub disk_sizes: [Option<u64>; 2],
    /// The oldest first; the text says why they cannot be read.
    pub snapshots: Result<Vec<Moment>, String>,
    /// What it has now
    pub now: HistoryStep,
    /// What the person allows assistants; the text says why nobody can tell, and
    /// that nothing is allowed.
    pub assistants: Result<MachineAssistants, String>,
    /// How viewers see it, without the password; the text says why nobody can.
    pub viewers: Result<ViewerSettings, String>,
    /// Snapshots that it gets by itself; the text says why that is not known.
    pub automatic: Result<Option<Automatic>, String>,
    /// What it does not get, because nobody has said yet that the machine is theirs
    pub elsewhere: Option<Elsewhere>,
    /// Why nobody can tell now which machines are the person's. Then none counts as theirs.
    pub unsure: Option<String>,
    /// Whether anybody may look into the ROM of its card. One on this computer is no
    /// question, so this can also be false for a machine that has none.
    pub shows_rom: bool,
    pub share: Share,
}

/// Before something that somebody could regret. The answer counts only for this folder:
/// another program can change the settings meanwhile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ShareQuestion {
    /// To let the machine change the files
    Write(String),
    /// To remove the old versions
    Empty(String),
}

/// A question: something would take the last versions of the person's files along.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LastVersions {
    pub machine: String,
    pub files: Vec<String>,
    /// They are still being written back.
    pub are_returning: bool,
    /// The machine does not answer, so nobody knows whether it has one.
    pub is_unknown: bool,
    /// To suspend, to switch off or to delete it
    pub power: Power,
    /// The window goes on closing after that.
    pub closes: bool,
}

/// What the page says about writing into the shared folder
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Share {
    /// What nobody has seen yet, the oldest first
    pub notices: Vec<UnseenNotice>,
    /// Whether there is a yes for the folder of the settings. None without a folder
    pub writing: Option<ShareWriting>,
    /// That folder without links, to compare it with those of other machines
    pub real_folder: Option<PathBuf>,
    /// An assistant can control the machine, so the question is for both together.
    pub has_assistant: bool,
    /// Versions of the person that are only in the folder of the machine, and where
    pub rescued: Option<(PathBuf, Vec<String>)>,
}

impl Machine {
    pub fn new(entry: Entry, status: Status, shows_rom: bool) -> Self {
        let settings = entry.settings.as_ref();
        let graphics = settings.map(|settings| settings.graphics(shows_rom));
        Self {
            id: entry.id,
            graphics: graphics.unwrap_or(Graphics::Simple),
            settings: entry.settings,
            newer: entry.newer,
            status,
            folder: entry.folder.display().to_string(),
            disk_sizes: [None; 2],
            snapshots: Ok(vec![]),
            now: HistoryStep::default(),
            automatic: Ok(None),
            viewers: Err("not known yet".into()),
            assistants: Ok(MachineAssistants::default()),
            share: Share::default(),
            elsewhere: None,
            unsure: None,
            shows_rom,
        }
    }

    /// Whether this program may look at the files and folders that its settings name
    pub fn is_theirs(&self) -> bool {
        self.elsewhere.is_none() && self.unsure.is_none()
    }

    pub fn name(&self) -> &str {
        let newer = self.newer.as_ref().unwrap_or(&self.id);
        self.settings.as_ref().map_or(newer, |known| &known.name)
    }

    /// What it runs, if that is known
    pub fn system(&self) -> Option<&'static str> {
        let system = self.settings.as_ref().ok()?.system;
        (system != System::Other).then(|| system.label())
    }

    /// One line about its hardware
    pub fn hardware(&self) -> String {
        let Ok(settings) = &self.settings else {
            let is_newer = self.status == Status::Newer;
            let why = if is_newer {
                "Only a newer version of vBlub can use it"
            } else {
                "The settings cannot be read"
            };
            return why.into();
        };
        let discards = if settings.discards_changes {
            ", discards changes"
        } else {
            ""
        };
        format!(
            "G4 {}, {}, {}{discards}",
            settings.processor.name(),
            memory(settings.memory),
            self.graphics.label()
        )
    }

    /// Both in one line
    pub fn summary(&self) -> String {
        let hardware = self.hardware();
        match self.system() {
            Some(system) => format!("{system}, {hardware}"),
            None => hardware,
        }
    }

    pub fn suggested_snapshot_name(&self) -> String {
        let known = self.snapshots.as_deref().unwrap_or_default();
        let is_free = |name: &String| {
            let name = name.to_lowercase();
            !known.iter().any(|one| one.name.to_lowercase() == name)
        };
        (known.len() + 1..)
            .map(|n| format!("Snapshot {n}"))
            .find(is_free)
            .expect("there are always more numbers")
    }

    pub fn editable(&self) -> Editable {
        let is_locked = self.settings.as_ref().is_ok_and(|known| known.locked);
        match self.status {
            Status::Template => Editable::Template,
            Status::Off | Status::Suspended if is_locked => Editable::Locked,
            Status::Off => Editable::All,
            Status::Suspended => Editable::Name,
            Status::Running | Status::Paused if !is_locked => Editable::Disc,
            _ => Editable::Nothing,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Editable {
    All,
    /// Also the group and the system. A saved machine only continues with the
    /// hardware that it had.
    Name,
    /// The disc in the drive, at once
    Disc,
    /// Until somebody unlocks them
    Locked,
    /// Until it is a machine again
    Template,
    Nothing,
}

impl Editable {
    pub fn explanation(self) -> Option<&'static str> {
        match self {
            Self::All => None,
            Self::Name => Some(
                "This machine is suspended, so only its name, system and group can change. To change more, \
                 resume it and shut it down, or discard its saved state.",
            ),
            Self::Disc => {
                Some("Settings can change while the machine is off. Only the disc can change now.")
            }
            Self::Locked => Some("The settings are locked against accidents."),
            Self::Template => {
                Some("This is a template: new machines are made of it, and it stays as it is.")
            }
            Self::Nothing => Some("Settings can change while the machine is off."),
        }
    }
}

fn port(text: &str) -> Result<u16, String> {
    let port = text.trim().parse();
    port.map_err(|_| format!("{text:?} is not a port, which is a number up to 65535"))
}

/// Settings as somebody edits them, which are not always possible ones
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Draft {
    pub name: String,
    pub system: System,
    pub firmware: String,
    pub memory: u32,
    pub processor: Processor,
    pub network: Network,
    pub quality: Quality,
    /// Whether the machine gets these, as somebody wrote them. The name servers
    /// have spaces between them.
    pub has_addresses: bool,
    pub address: String,
    pub router: String,
    pub name_servers: String,
    /// The port that the machine uses and the one of this computer each
    pub reach: Vec<[String; 2]>,
    /// A port of this computer and one of the machine each, as somebody wrote
    /// them. They wait here while there is another network.
    pub forwards: Vec<[String; 2]>,
    /// Whether others may use them, too, and in which network
    pub is_open: bool,
    pub open_to: String,
    /// Somebody wants to choose the network.
    pub edits_network: bool,
    /// Whether the machine can read this folder. It waits here while there is
    /// another network, or while it is switched off.
    pub shares: bool,
    pub shared_folder: String,
    /// The name of the one between machines, and the number there; see
    /// [`SharedNetwork`]
    pub shared_network: String,
    pub network_number: u8,
    pub mac_address: String,
    pub sound: Sound,
    pub controller: Controller,
    pub usb_ports: bool,
    pub priority: Priority,
    pub real_disk: Option<ChosenDisk>,
    pub dvd: Option<String>,
    pub passes_boot_arguments: bool,
    pub boot_arguments: String,
    pub gpu_rom: Option<String>,
    /// Empty if it is in none
    pub group: String,
    pub place: u32,
    pub head_start: u32,
}

impl Draft {
    pub fn new(settings: &Settings) -> Self {
        let group = settings.group.clone().unwrap_or_else(|| Group::new(""));
        let shared = settings.shared_network.as_ref();
        let own = settings.addresses.as_ref();
        Self {
            name: settings.name.clone(),
            system: settings.system,
            firmware: settings.firmware.clone(),
            memory: settings.memory,
            processor: settings.processor,
            network: settings.network,
            quality: settings.quality,
            has_addresses: own.is_some(),
            address: own.map_or(String::new(), |own| own.machine.to_string()),
            router: own
                .and_then(|own| own.router)
                .map_or(String::new(), |router| router.to_string()),
            name_servers: own.map_or(String::new(), |own| {
                let servers = own.name_servers.iter().map(ToString::to_string);
                servers.collect::<Vec<_>>().join(" ")
            }),
            reach: settings
                .reach
                .iter()
                .map(|reach| [reach.machine, reach.here].map(|port| port.to_string()))
                .collect(),
            forwards: settings
                .forwards
                .iter()
                .map(|forward| [forward.here, forward.machine].map(|port| port.to_string()))
                .collect(),
            is_open: settings.open_to.is_some(),
            open_to: settings
                .open_to
                .map_or(String::new(), |network| network.to_string()),
            edits_network: false,
            shares: settings.shared_folder.is_some(),
            shared_folder: settings.shared_folder.clone().unwrap_or_default(),
            shared_network: shared.map_or(String::new(), |shared| shared.name.clone()),
            network_number: shared.map_or(0, |shared| shared.number),
            mac_address: settings.mac_address.to_string(),
            sound: settings.sound,
            controller: settings.controller,
            usb_ports: settings.usb_ports,
            priority: settings.priority,
            real_disk: settings.real_disk.clone(),
            dvd: settings.dvd.clone(),
            passes_boot_arguments: settings.boot_arguments.is_some(),
            boot_arguments: settings.boot_arguments.clone().unwrap_or_default(),
            gpu_rom: settings.gpu_rom.clone(),
            group: group.name,
            place: group.place,
            head_start: group.head_start,
        }
    }

    /// The same changes after the settings became others than those that it was made from.
    /// Whatever nobody has changed here follows the new ones. Otherwise the old ones would
    /// look like a change, and saving them would undo the new ones.
    fn follow(self, old: &Settings, new: &Settings) -> Self {
        let (was, now) = (Self::new(old), Self::new(new));
        // Does not compile without all of them.
        macro_rules! follow {
            ($($field:ident),* $(,)?) => {
                Self {
                    $($field: match self.$field == was.$field {
                        true => now.$field,
                        false => self.$field,
                    },)*
                }
            };
        }
        follow!(
            name,
            system,
            firmware,
            memory,
            processor,
            network,
            quality,
            has_addresses,
            address,
            router,
            name_servers,
            reach,
            forwards,
            is_open,
            open_to,
            edits_network,
            shares,
            shared_folder,
            shared_network,
            network_number,
            mac_address,
            sound,
            controller,
            usb_ports,
            priority,
            real_disk,
            dvd,
            passes_boot_arguments,
            boot_arguments,
            gpu_rom,
            group,
            place,
            head_start
        )
    }

    /// The new settings of a machine that had `old`
    pub fn settings(&self, old: &Settings) -> Result<Settings, String> {
        let arguments = self.boot_arguments.trim().to_string();
        let shared_folder = self.shared_folder();
        if shared_folder == Some("") {
            return Err("choose the shared folder first".into());
        }
        let settings = Settings {
            name: self.name.trim().into(),
            system: self.system,
            locked: old.locked,
            template: old.template,
            discards_changes: old.discards_changes,
            firmware: self.firmware.clone(),
            memory: self.memory,
            processor: self.processor,
            disk: old.disk,
            second_disk: old.second_disk,
            real_disk: self.real_disk.clone(),
            network: self.network,
            quality: self.quality(),
            addresses: self.addresses()?,
            reach: self.reach()?,
            forwards: self.forwards()?,
            open_to: self.open_to().map(str::parse).transpose()?,
            shared_folder: shared_folder.map(String::from),
            shared_network: (self.network == Network::Between).then(|| SharedNetwork {
                name: self.shared_network.trim().into(),
                number: self.network_number,
            }),
            mac_address: MacAddress::try_from(self.mac_address.trim().to_string())?,
            sound: self.sound,
            controller: self.controller,
            usb_ports: self.usb_ports,
            priority: self.priority,
            dvd: self.dvd.clone(),
            boot_arguments: self.passes_boot_arguments.then_some(arguments),
            gpu_rom: self.gpu_rom.clone(),
            group: self.group(),
        };
        settings.check()?;
        Ok(settings)
    }

    /// The network that the forwarded ports are open to, as somebody wrote it
    fn open_to(&self) -> Option<&str> {
        let is_open = self.is_open && self.network == Network::Nat && !self.forwards.is_empty();
        is_open.then(|| self.open_to.trim())
    }

    fn shared_folder(&self) -> Option<&str> {
        (self.shares && self.network.can_share()).then_some(&*self.shared_folder)
    }

    /// Opens the ports to the first of these networks, or closes them.
    pub fn set_open(&mut self, is_open: bool, home: &[Near]) {
        self.is_open = is_open;
        self.edits_network = false;
        if let (true, Some(near)) = (is_open, home.first()) {
            self.open_to = near.network.to_string();
        }
    }

    /// Without a cable, there is none.
    fn quality(&self) -> Quality {
        match self.network {
            Network::None => Quality::Full,
            _ => self.quality,
        }
    }

    pub fn addresses(&self) -> Result<Option<OwnAddresses>, String> {
        if !self.has_addresses || !self.network.can_share() {
            return Ok(None);
        }
        let parse = |text: &str| {
            let address = text.trim().parse();
            address.map_err(|_| format!("{text:?} is not an address like 192.168.50.20"))
        };
        let is_separator = |c: char| c.is_whitespace() || c == ',';
        let servers = self.name_servers.split(is_separator);
        let servers = servers.filter(|text| !text.is_empty()).map(parse);
        let router = Some(self.router.trim()).filter(|text| !text.is_empty());
        Ok(Some(OwnAddresses {
            machine: parse(&self.address)?,
            router: router.map(parse).transpose()?,
            name_servers: servers.collect::<Result<_, _>>()?,
        }))
    }

    /// Where the machine finds the ports of this computer
    pub fn router(&self) -> Ipv4Addr {
        let own = self.addresses().ok().flatten();
        let own = own.map(|own| {
            let [a, b, c, _] = own.machine.octets();
            own.router.unwrap_or(Ipv4Addr::new(a, b, c, 1))
        });
        own.unwrap_or(Ipv4Addr::new(10, 0, 2, 2))
    }

    fn reach(&self) -> Result<Vec<Reach>, String> {
        if self.network != Network::Host {
            return Ok(vec![]);
        }
        let reach = self.reach.iter().map(|[machine, here]| {
            Ok(Reach {
                here: port(here)?,
                machine: port(machine)?,
            })
        });
        reach.collect()
    }

    fn forwards(&self) -> Result<Vec<Forward>, String> {
        if !self.network.can_forward() {
            return Ok(vec![]);
        }
        let forwards = self.forwards.iter().map(|[here, machine]| {
            Ok(Forward {
                here: port(here)?,
                machine: port(machine)?,
            })
        });
        forwards.collect()
    }

    /// Adds a port of this computer that is free here, for a web server.
    pub fn add_forward(&mut self) {
        let is_free = |port: &String| self.forwards.iter().all(|[here, _]| here != port);
        let mut ports = (8080..).map(|port: u16| port.to_string());
        if let Some(here) = ports.find(is_free) {
            self.forwards.push([here, "80".into()]);
        }
    }

    fn group(&self) -> Option<Group> {
        let name = self.group.trim();
        (!name.is_empty()).then(|| Group {
            name: name.into(),
            place: self.place,
            head_start: self.head_start,
        })
    }

    /// How many settings differ
    pub fn changes(&self, settings: &Settings) -> usize {
        let old = Self::new(settings);
        let (group, old_group) = (self.group(), &settings.group);
        let differs = |value: fn(&Group) -> u32| match (&group, old_group) {
            (Some(new), Some(old)) => value(new) != value(old),
            _ => false,
        };
        [
            self.name != old.name,
            self.system != old.system,
            self.firmware != old.firmware,
            self.memory != old.memory,
            self.processor != old.processor,
            self.network != old.network,
            self.quality() != old.quality,
            self.addresses() != old.addresses(),
            self.network == Network::Host && self.reach != old.reach,
            self.network.can_forward() && self.forwards != old.forwards,
            self.open_to() != old.open_to(),
            self.shared_folder() != old.shared_folder(),
            self.network == Network::Between && self.shared_network != old.shared_network,
            self.network == Network::Between && self.network_number != old.network_number,
            self.mac_address != old.mac_address,
            self.sound != old.sound,
            self.controller != old.controller,
            self.usb_ports != old.usb_ports,
            self.priority != old.priority,
            self.real_disk != old.real_disk,
            self.dvd != old.dvd,
            (self.passes_boot_arguments, &self.boot_arguments)
                != (old.passes_boot_arguments, &old.boot_arguments),
            self.gpu_rom != old.gpu_rom,
            self.group.trim() != old.group,
            differs(|group| group.place),
            differs(|group| group.head_start),
        ]
        .into_iter()
        .filter(|is_different| *is_different)
        .count()
    }
}

/// What the page for a new machine says about a system
pub fn about_system(system: System) -> &'static str {
    match system {
        System::MacOsX => "Versions 10.2 to 10.5",
        System::MacOs9 => "Versions 9.1 and 9.2",
        System::Other => "Starts at the firmware prompt",
    }
}

/// Why a new machine for it gets its processor
pub fn why_this_processor(system: System) -> &'static str {
    match system {
        System::MacOsX => "The faster one suits it.",
        System::MacOs9 => "Mac OS 9 starts with the 7400 in every version.",
        System::Other => "The faster one, until you say otherwise.",
    }
}

fn suggested_name(system: System) -> &'static str {
    match system {
        System::Other => "Machine",
        _ => system.label(),
    }
}

/// The disk of a new machine
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NewDisk {
    Growing,
    Fixed,
    /// A copy of an image that somebody has
    Copy,
    None,
}

/// An image that somebody chose
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChosenImage {
    pub path: String,
    /// None until somebody looked into it
    pub check: Option<Result<DiskImage, String>>,
}

/// The page for a new machine
#[derive(Clone, Debug)]
pub struct NewMachine {
    /// See [`Model::included_firmware`]
    pub included_firmware: Option<String>,
    pub system: System,
    pub name: String,
    /// If somebody chose one
    pub firmware: Option<String>,
    pub memory: u32,
    pub processor: Processor,
    pub disk: NewDisk,
    /// Gigabytes
    pub disk_size: u64,
    pub image: Option<ChosenImage>,
    /// Of the network card that the system in the image knows; empty for a new one
    pub old_address: String,
    pub sound: Sound,
    pub dvd: Option<String>,
    pub card: Graphics,
    /// What the folder of discs and ROMs has
    pub roms: Vec<CardRom>,
    /// The one that somebody chose
    pub own_rom: Option<CardRom>,
    /// The page has the choices for memory, disk and sound.
    pub shows_details: bool,
}

impl NewMachine {
    fn new(machines: &[Machine], included_firmware: Option<String>, roms: Vec<CardRom>) -> Self {
        // Without a package, most people have one file for all machines.
        let own = machines.iter().rev().filter(|machine| machine.is_theirs());
        let known = own.filter_map(|m| m.settings.as_ref().ok()).next();
        let known = known.filter(|_| included_firmware.is_none());
        let mut new = Self {
            included_firmware,
            system: System::MacOsX,
            name: String::new(),
            firmware: known.map(|settings| settings.firmware.clone()),
            memory: 0,
            processor: Processor::default(),
            disk: NewDisk::Growing,
            disk_size: DISK_SIZES[1],
            image: None,
            old_address: String::new(),
            sound: Sound::None,
            dvd: None,
            card: Graphics::Simple,
            roms,
            own_rom: None,
            shows_details: false,
        };
        new.choose(System::MacOsX, machines);
        new
    }

    /// Takes over what suits the system. A name that somebody typed stays.
    pub fn choose(&mut self, system: System, machines: &[Machine]) {
        let suggested = free_name(suggested_name(self.system), machines);
        if self.name.is_empty() || self.name == suggested {
            self.name = free_name(suggested_name(system), machines);
        }
        self.system = system;
        self.memory = system.suggested_memory();
        self.disk_size = system.suggested_disk().into();
        self.processor = system.suggested_processor();
    }

    /// The ROM for a card, if there is one
    pub fn rom(&self, card: Graphics) -> Option<&str> {
        let mut roms = self.own_rom.iter().chain(&self.roms);
        let rom = roms.find(|rom| rom.card == card);
        rom.map(|rom| rom.path.as_str())
    }

    /// Memory and disk in a few words
    pub fn size(&self) -> String {
        let memory = memory(self.memory);
        match self.disk {
            NewDisk::Growing | NewDisk::Fixed => format!("{memory} and {} GB", self.disk_size),
            NewDisk::Copy => format!("{memory} and an existing disk"),
            NewDisk::None => format!("{memory}, no disk"),
        }
    }

    /// An empty disk has nothing to start from.
    pub fn lacks_install_disc(&self) -> bool {
        self.dvd.is_none() && self.system != System::Other && self.disk != NewDisk::Copy
    }

    /// The image that the disk becomes a copy of
    pub fn image_to_copy(&self) -> Result<Option<String>, String> {
        if self.disk != NewDisk::Copy {
            return Ok(None);
        }
        let image = self.image.as_ref();
        let image = image.ok_or("choose the image of a hard disk first")?;
        match &image.check {
            Some(Err(problem)) => Err(problem.clone()),
            // Copying checks it again.
            _ => Ok(Some(image.path.clone())),
        }
    }

    pub fn settings(&self) -> Result<Settings, String> {
        let mac_address = match self.old_address.trim() {
            address if self.disk == NewDisk::Copy && !address.is_empty() => {
                MacAddress::try_from(address.to_string())?
            }
            _ => MacAddress::random(),
        };
        let firmware = self.firmware.as_ref().or(self.included_firmware.as_ref());
        let gpu_rom = match (self.card, self.rom(self.card)) {
            (Graphics::Simple, _) => None,
            (_, Some(rom)) => Some(rom.into()),
            (card, None) => {
                return Err(format!("choose the ROM of the {} first", card.label()));
            }
        };
        let settings = Settings {
            name: self.name.trim().into(),
            system: self.system,
            locked: false,
            template: false,
            discards_changes: false,
            firmware: firmware.ok_or("choose a firmware first")?.clone(),
            memory: self.memory,
            processor: self.processor,
            disk: match self.disk {
                NewDisk::Growing => Disk::Growing,
                NewDisk::Fixed | NewDisk::Copy => Disk::Fixed,
                NewDisk::None => Disk::None,
            },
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
            mac_address,
            sound: self.sound,
            controller: Controller::None,
            usb_ports: false,
            priority: Priority::Normal,
            dvd: self.dvd.clone(),
            boot_arguments: None,
            gpu_rom,
            group: None,
        };
        settings.check()?;
        Ok(settings)
    }
}

fn free_name(name: &str, machines: &[Machine]) -> String {
    let is_free = |name: &String| {
        let name = name.to_lowercase();
        !machines.iter().any(|m| m.name().to_lowercase() == name)
    };
    std::iter::once(name.to_string())
        .chain((2..).map(|n| format!("{name} {n}")))
        .find(is_free)
        .expect("there are always more numbers")
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Page {
    All,
    /// Those that run, side by side
    Running,
    New,
    Trash,
    /// Of vBlub as a whole
    Settings,
    Licences,
    Report,
    /// By its folder
    Machine(String),
}

/// The sides of the page of a machine; only one that is on has a screen
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tab {
    Screen,
    Settings,
    /// Snapshots and clones
    Copies,
    /// What AI assistants may do with it
    Assistants,
}

/// The sides of the settings of vBlub
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramTab {
    General,
    Assistants,
    About,
}

/// The only pages that vBlub can open in the browser, and only on a click
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WebPage {
    Author,
    AuthorOnGitHub,
    Issues,
}

impl WebPage {
    pub fn address(self) -> &'static str {
        match self {
            Self::Author => "https://blub3.com",
            Self::AuthorOnGitHub => "https://github.com/blub3",
            Self::Issues => "https://github.com/blub3/vBlub/issues",
        }
    }
}

/// A switch of [`AssistantSettings`]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssistantSwitch {
    All,
    Ability(Ability),
    Create,
    UseOwn,
    OpenMachines,
    EmptyTrash,
}

/// Only one switch: the command line can have changed others meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AssistantChange {
    pub switch: AssistantSwitch,
    pub is_on: bool,
}

impl AssistantChange {
    pub fn apply(self, all: &mut AssistantSettings) {
        let is_on = self.is_on;
        match self.switch {
            AssistantSwitch::All => all.is_on = is_on,
            AssistantSwitch::Ability(ability) => switch(&mut all.abilities, ability, is_on),
            AssistantSwitch::Create => all.creates = is_on,
            AssistantSwitch::UseOwn => all.uses_own = is_on,
            AssistantSwitch::OpenMachines => all.opens_machines = is_on,
            AssistantSwitch::EmptyTrash => all.empties_trash = is_on,
        }
    }
}

/// The same for one machine
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MachineChange {
    All(bool),
    Ability(Ability, bool),
    /// Exactly these
    Abilities(Abilities),
}

impl MachineChange {
    pub fn apply(self, choice: &mut AssistantChoice) {
        match self {
            Self::All(is_on) => choice.is_on = is_on,
            Self::Ability(ability, is_on) => switch(&mut choice.abilities, ability, is_on),
            Self::Abilities(abilities) => choice.abilities = abilities,
        }
    }
}

fn switch(abilities: &mut Abilities, ability: Ability, is_on: bool) {
    if is_on {
        abilities.insert(ability);
    } else {
        abilities.remove(&ability);
    }
}

/// The screen of a machine that has a process
#[derive(Clone, Debug, Default)]
pub struct Screen {
    /// The guest only understands how far its mouse moves.
    pub is_relative: bool,
    /// None if it is off
    pub picture: Option<ScreenPicture>,
}

#[derive(Clone, Copy, Debug)]
pub struct ScreenPicture {
    /// The number that egui has for it
    pub texture: u64,
    /// Width and height
    pub size: [usize; 2],
}

/// The first serial port of a machine
#[derive(Clone, Debug, Default)]
pub struct Console {
    pub log: SerialLog,
    /// What is being typed
    pub line: String,
}

/// Where a view has drawn a screen, in pixels of the window
#[derive(Clone, Debug)]
pub struct Shown {
    pub id: String,
    pub origin: [f64; 2],
    /// The picture, from `origin`
    pub area: Area,
    /// The mouse is over it, and nothing is between them.
    pub is_hovered: bool,
}

/// Machines with the same group, as they start
pub struct Members<'a> {
    /// None for those in no group
    pub name: Option<&'a str>,
    pub machines: Vec<&'a Machine>,
}

/// The files that people choose
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FileFor {
    NewFirmware,
    NewDvd,
    /// To copy it
    NewDisk,
    Firmware,
    Dvd,
    GpuRom,
    /// The one that a machine can read
    Shared,
    /// For the drive of a machine that is on
    OtherDisc,
    NewGpuRom,
    /// Where to save it
    Report,
    /// These two are folders.
    Machines,
    Files,
}

/// A setting of vBlub as a whole
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Preference {
    AsksBeforeClosing(bool),
    ShowsSpeed(bool),
    /// Whether machines may open ports to the network at home at all
    HomeNetwork(bool),
    /// Whether machines run without the sandbox
    NoSandbox(bool),
    Shortcuts(Shortcuts),
    CommandKey(CommandKey),
    /// Whether machines get all keys
    TakesWholeKeyboard(bool),
    /// Hides the graphs in full screen.
    FoldsGraphs(bool),
}

/// The texts on the page with licences
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Licence {
    #[default]
    Own,
    /// The fonts, and what else is in this program
    Parts,
    OpenBios,
    /// Every crate that is in the programs
    Crates,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JobKind {
    Check,
    Shrink,
}

/// Something that takes long and that the pages do not wait for
#[derive(Clone, Debug)]
pub struct Job {
    pub number: u64,
    pub kind: JobKind,
    /// A machine, and whether it is about its second disk
    pub disk: (String, bool),
    /// The name of the machine
    pub machine: String,
    pub done: u64,
    pub all: u64,
    /// Somebody does not want it any more, but it has not ended yet.
    pub is_cancelled: bool,
    /// None until it ends. Then somebody has to close it.
    pub result: Option<Result<String, String>>,
}

impl Job {
    pub fn what(&self) -> String {
        let verb = match self.kind {
            JobKind::Check => "Checking",
            JobKind::Shrink => "Shrinking",
        };
        let disk = if self.disk.1 { "second disk" } else { "disk" };
        format!("{verb} the {disk} of {}", self.machine)
    }

    pub fn percent(&self) -> u32 {
        (100.0 * self.done as f64 / self.all.max(1) as f64) as u32
    }
}

/// This computer uses the real disk of a machine that somebody wants to start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiskInUse {
    pub machine: String,
    pub from: StartFrom,
    /// Where it is mounted
    pub volumes: Vec<String>,
    pub is_ejecting: bool,
}

/// What became of the files of a device that is back
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedUsb {
    /// The desktop has time until then.
    Waits(Instant),
    /// It has not opened them.
    Stays,
}

/// Somebody wants to give a USB device to a machine, or to take it back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UsbQuestion {
    pub machine: String,
    /// As somebody saw it
    pub device: UsbDevice,
    pub gives: bool,
}

/// Never shows by accident what is in it
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(pub String);

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("Secret")
    }
}

/// What somebody wants. The views return these and do nothing themselves.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    Open(Page),
    /// The settings of a machine, also if it has a screen
    OpenSettings(String),
    Show(Tab),
    /// Chooses a machine whose screen is shown, and gives it the keyboard.
    UseScreen(String),
    /// Fills the display with a machine that runs.
    EnterFullScreen(String),
    LeaveFullScreen,
    /// Opens a menu of its bar, or closes it.
    ShowInFullScreen(Option<Menu>),
    /// To another machine in full screen, which starts first if it is not on
    FillWith(String),
    /// Of a screen, as a file
    SavePicture(String),
    ShowSerial(bool),
    /// Sends what was typed below the serial console of this machine.
    SendSerial(String),
    /// Types what is in the clipboard into this machine. The window reads it.
    TypeClipboard(String),
    /// After a question, because the text has several lines
    TypeLines,
    StopTyping(String),
    /// Makes the speakers silent for this machine, or not. It does not notice.
    Mute(String, bool),
    Power(String, Power),
    /// These have the name of a group.
    StartGroup(String),
    StopStarting(String),
    SuspendGroup(String),
    PauseAll,
    /// All machines as a table, or as cards
    ShowTable(bool),
    Create {
        start: bool,
    },
    SaveSettings,
    /// Lists the disks of this computer that a machine may get.
    LookForDisks,
    LookForUsb,
    /// Only asks. True means giving it to the machine.
    AskUsb(String, UsbDevice, bool),
    /// These have a machine, and the number of a device.
    GiveUsb(String, u64),
    TakeUsbBack(String, u64),
    /// Somebody has read what happened to it.
    CloseUsb(String, u64),
    /// Locks or unlocks the settings of a machine.
    Lock(String, bool),
    /// Makes the first or second hard disk so many GB large.
    EnlargeDisk(String, bool, u64),
    /// These have a machine, and whether it is about its second disk.
    CheckDisk(String, bool),
    /// Only asks. The next one does it.
    AskShrinking(String, bool),
    ShrinkDisk(String, bool),
    /// These have the number of a job.
    CancelJob(u64),
    /// Somebody has read that the clock may be slow.
    CloseClock(String),
    /// Somebody has read that a machine finds no graphics card.
    CloseNoCard(String),
    ShowProgram(ProgramTab),
    /// The side for assistants of the page of a machine
    OpenAssistants(String),
    /// These count at once.
    SetAssistants(AssistantChange),
    SetMachineAssistants(String, MachineChange),
    /// Nobody can read the file with the switches. Without it, everything is off.
    ForgetAssistants,
    ShowAllDeeds(bool),
    AskForgetDeeds,
    ForgetDeeds,
    /// While the system asks for the password for the disk of a machine that starts
    DoNotStart(String),
    /// Every access of the machine to its real disk fails from now on.
    GoOnWithoutDisk(String),
    /// Unmounts the disk that this computer mounted while the machine waited for it.
    EjectAndGoOn(String),
    /// Takes the disk of the machine that waits for it from this computer, and
    /// starts the machine.
    EjectAndStart,
    /// Does not start it.
    KeepDisk,
    /// These machines from elsewhere are the person's and get what their settings name.
    AcceptMachines(Vec<(String, Vec<Want>)>),
    /// Takes all of that out of the settings of a machine from elsewhere.
    LeaveOut(String),
    /// Who may see the machine with VNC. Counts at once
    SetViewers(String, ViewerSettings),
    ShowPassword(String),
    HidePassword,
    RenewPassword(String),
    CloseJob(u64),
    /// Only asks. The next one does it.
    AskDiscarding(String),
    SetDiscarding(String, bool),
    /// Gives a machine a second hard disk of this many GB.
    AddDisk(String, u64),
    /// Puts another disc into the drive of a machine that is on, or takes it out.
    ChangeDisc(String, Option<String>),
    DiscardChanges,
    ChooseFile(FileFor),
    /// In the program for files of this system
    OpenFolder(String),
    /// In the browser
    OpenWebPage(WebPage),
    CancelCopying,
    CloseNotice,
    SetTemplate(String, bool),
    /// Makes a machine of another one or of a template.
    Clone {
        id: String,
        name: String,
        kind: CloneKind,
        keeps_address: bool,
    },
    /// With the name of the snapshot
    TakeSnapshot(String, String),
    /// Only asks. The same with [`Action::UseSnapshot`] does it.
    AskSnapshot(String, String, SnapshotUse),
    UseSnapshot(String, String, SnapshotUse),
    SetAutomatic(String, Option<Automatic>),
    /// Only asks, and remembers what is in the trash now.
    AskEmptyTrash,
    EmptyTrash,
    AskShare(String, ShareQuestion),
    /// After the question. `with_assistant` if it was about both together.
    AllowShareWriting {
        id: String,
        folder: String,
        with_assistant: bool,
    },
    ForbidShareWriting(String),
    /// The old versions in this folder
    CountKept(String),
    /// Of this machine, in this shared folder, for good
    EmptyKept(String, String),
    SeenShareNotices(String, Vec<UnseenNotice>),
    /// Answers no.
    CancelQuestion,
    /// The answers to [`LastVersions`] of a machine
    KeepVersions(String),
    LoseVersions(String),
    /// Asks once more, for one of [`Model::holding`].
    AskForVersions(String),
    Prefer(Preference),
    /// Waits for the keys that somebody wants to use for this.
    ListenForKeys(Purpose),
    StopListening,
    /// The usual one for the machines
    UseUsualFolder,
    ForgetFiles,
    /// Puts a file with settings aside that cannot be used.
    StartPreferencesAgain,
    /// Writes a report, which nobody saves yet.
    MakeReport,
    /// Answers whether to suspend all machines and to end.
    Close,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub text: String,
    pub is_problem: bool,
    /// The machine whose state it tells. It goes when that is over.
    pub state: Option<(String, Told)>,
}

/// A state of a machine that a notice tells
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Told {
    /// Until it starts again
    Off,
    /// Until it is off
    ShutsDown,
    /// Until it starts again or is open
    ClosedToHome,
    /// Until it ends, or somebody sees its page, which says the same
    NoCard,
}

pub struct Model {
    /// None until the folder was read
    pub machines: Option<Vec<Machine>>,
    pub page: Page,
    pub tab: Tab,
    pub screens: BTreeMap<String, Screen>,
    /// What the machines use that run, once it was measured
    pub usage: BTreeMap<String, Usage>,
    /// The use in each second, the last one at the end
    pub history: BTreeMap<String, VecDeque<Usage>>,
    /// The same for the speed
    pub speeds: BTreeMap<String, Vec<Option<Pace>>>,
    /// Whether any machine told its speed since the program started
    pub measures_speed: bool,
    /// What the machines that run have answered, whatever the settings say
    pub openness: BTreeMap<String, Openness>,
    /// Whether running ones can change their shared folder
    pub share_states: BTreeMap<String, ShareState>,
    /// Why no machine can do that on this system
    pub untried_writing: Option<&'static str>,
    /// What the page of this machine asks at the moment
    pub share_question: Option<(String, ShareQuestion)>,
    /// Machines that did not end, and one question for each. They wait for an answer, and
    /// no other action takes them away.
    pub last_versions: Vec<LastVersions>,
    /// Machines that are off, but whose process still has the person's version of these
    pub holding: BTreeMap<String, OnlyHere>,
    /// The old versions in this shared folder; None until they are counted
    pub kept_files: Option<(String, Option<Result<KeptFiles, String>>)>,
    /// Whether the speakers stay silent, of those machines that run and use them
    pub muted: BTreeMap<String, bool>,
    pub consoles: BTreeMap<String, Console>,
    pub shows_serial: bool,
    /// The one of the running machines that the page tells more about
    pub chosen: Option<String>,
    /// The page with all machines is a table, without pictures.
    pub is_table: bool,
    /// One machine fills the display.
    pub full_screen: Option<FullScreen>,
    /// Set by the view
    pub shown: Vec<Shown>,
    /// The machine that gets what is typed
    pub keyboard: Option<String>,
    /// It also has the mouse, which does not leave its screen.
    pub has_mouse: bool,
    /// A path to the one beside `vblub`, which new machines get a copy of
    pub included_firmware: Option<String>,
    /// The networks at home that this computer is in now
    pub home: Vec<Near>,
    /// Whether vBlub can use the disks of this computer; tests change it.
    pub has_real_disks: bool,
    /// Those that were there when somebody looked last
    pub real_disks: Option<Result<RealDisks, String>>,
    pub looks_for_disks: bool,
    /// How it is about the real disks of machines that are on
    pub real_disk_news: BTreeMap<String, RealDiskNews>,
    /// Machines whose disk is just being unmounted, so that they can go on
    pub ejecting: BTreeSet<String>,
    /// A question, which waits for an answer
    pub disk_in_use: Option<DiskInUse>,
    /// Whether vBlub can hand over USB devices of this computer
    pub has_usb: bool,
    /// Those that were there when somebody looked last
    pub usb_devices: Option<Result<UsbDevices, String>>,
    /// What has to be done before any machine can get one, as of the same moment
    pub usb_advice: Option<UsbAdvice>,
    pub looks_for_usb: bool,
    /// Counts the looks. Only the answer to the last one counts.
    pub usb_looks: u64,
    /// The machine that somebody wants to give the device with this number to. The question
    /// opens with the answer to the next look.
    pub wished_usb: Option<(String, u64)>,
    /// How it is about those that machines got or shall get
    pub usb: BTreeMap<String, Vec<UsbNews>>,
    pub sure_usb: Option<UsbQuestion>,
    /// Devices that are back from a machine, by their numbers, and that this computer had open
    /// before. Most desktops open them again by themselves.
    pub closed_usb: BTreeMap<u64, ClosedUsb>,
    /// The folder that machines can read if somebody chooses no other one
    pub proposed_share: Option<String>,
    /// The machine for which somebody chose which steps are shown, and whether
    /// they are those for Mac OS 9
    pub share_steps: Option<(String, bool)>,
    pub new: NewMachine,
    /// Unsaved changes by machine
    pub drafts: BTreeMap<String, Draft>,
    /// The groups whose machines start one after the other now, in small letters
    pub starting: BTreeSet<String>,
    /// Settings to look for
    pub query: String,
    /// Also the settings that few people need
    pub shows_everything: bool,
    /// GB of a second hard disk that somebody may add
    pub second_disk_size: u64,
    /// The folder that the command line needs to be told, because this program was
    /// told, too
    pub folder: Option<String>,
    /// Where the machines are
    pub library: String,
    /// Somebody started this program with that folder.
    pub is_library_given: bool,
    /// Why they cannot be read
    pub library_problem: Option<String>,
    pub preferences: Preferences,
    /// Why they are not those of the file
    pub preferences_problem: Option<String>,
    /// Somebody chooses keys now.
    pub listening: Option<Listening>,
    /// Whether vBlub could take the whole keyboard: only on X11. On Wayland, the desktop
    /// decides about its keys.
    pub can_take_keyboard: bool,
    /// The graphics card that draws the window, for the report
    pub host_graphics: Option<String>,
    /// All that it could be, also of a laptop with two of them
    pub all_graphics: Vec<String>,
    /// The window finds a real card in the way that machines look for one.
    pub has_card: bool,
    /// The machines that find none, with a text of [`vblub_control::graphics`]
    pub no_cards: BTreeMap<String, &'static str>,
    /// What gets saved, exactly as somebody sees it
    pub report: Option<String>,
    pub licence: Licence,
    /// A question that the next press answers
    pub sure: Option<(String, Power)>,
    /// The same for snapshots, with their names
    pub sure_snapshot: Option<(String, String, SnapshotUse)>,
    /// The machine that somebody wants to lose its changes at each shutdown
    pub sure_discarding: Option<String>,
    /// The disk that somebody wants to be written again without what is empty
    pub sure_shrinking: Option<(String, bool)>,
    pub program_tab: ProgramTab,
    /// The switches for assistants; the text says why nobody can tell, and that
    /// nothing is allowed.
    pub assistants: Result<AssistantSettings, String>,
    /// What an assistant has to start
    pub assistant_setup: Result<AssistantSetup, String>,
    /// What assistants did, the newest first
    pub deeds: Result<Vec<AssistantDeed>, String>,
    /// Who was here last since vBlub was opened, also if everything was refused
    pub last_heard: Option<Heard>,
    pub shows_all_deeds: bool,
    /// Somebody has to say yes before the list is emptied.
    pub sure_deeds: bool,
    /// The password for the viewers of a machine, while somebody wants to see it
    pub password: Option<(String, Secret)>,
    /// Counts the wishes to see or hide it, so that an answer to an older one is known
    pub password_wish: u64,
    /// Whether a view draws it. Otherwise it is forgotten.
    pub shows_password: bool,
    /// The port for the viewers of a machine, as somebody wrote it
    pub viewer_port: Option<(String, String)>,
    /// What is known of disks that nobody has used since
    pub checks: BTreeMap<(String, bool), DiskCheck>,
    /// The ones that work now or that nobody has closed yet, the oldest first
    pub jobs: Vec<Job>,
    /// GB that somebody wants for both disks
    pub larger_sizes: [Option<u64>; 2],
    /// What gets destroyed after a yes. Somebody has seen all of it.
    pub sure_trash: Option<Trash>,
    pub trash: Result<Trash, String>,
    /// Bytes for new machines, if this system says it
    pub free_space: Option<u64>,
    /// A text with several lines, and the machine that may get it
    pub sure_text: Option<(String, String)>,
    /// Somebody closes the window, and wants to be asked.
    pub asks_to_close: bool,
    /// For how many seconds machines stood still since somebody last heard of it
    pub slow_clocks: BTreeMap<String, u64>,
    /// The machines into which text is typed now
    pub typing: BTreeSet<String>,
    /// The keyboard that is set up in the guests
    pub layout: Layout,
    /// The names that somebody typed instead of the suggested ones
    pub clone_name: Option<String>,
    pub snapshot_name: Option<String>,
    /// The one whose buttons are shown
    pub chosen_snapshot: Option<String>,
    pub clone_kind: CloneKind,
    /// Of its network card
    pub clone_keeps_address: bool,
    pub notice: Option<Notice>,
    /// The name of a machine that is being created
    pub creating: Option<String>,
    /// How many bytes of its disk are copied, and how many there are
    pub copying: Option<(u64, u64)>,
    /// The program waits for all machines to be saved and then ends.
    pub is_closing: bool,
}

impl Default for Model {
    fn default() -> Self {
        Self {
            machines: None,
            page: Page::All,
            tab: Tab::Screen,
            screens: BTreeMap::new(),
            usage: BTreeMap::new(),
            history: BTreeMap::new(),
            speeds: BTreeMap::new(),
            measures_speed: false,
            openness: BTreeMap::new(),
            share_states: BTreeMap::new(),
            untried_writing: vblub_manager::untried_writing(),
            share_question: None,
            last_versions: vec![],
            holding: BTreeMap::new(),
            kept_files: None,
            muted: BTreeMap::new(),
            consoles: BTreeMap::new(),
            shows_serial: true,
            chosen: None,
            is_table: false,
            full_screen: None,
            shown: vec![],
            keyboard: None,
            has_mouse: false,
            included_firmware: None,
            home: vec![],
            has_real_disks: CAN_READ_REAL_DISKS,
            real_disks: None,
            looks_for_disks: false,
            real_disk_news: BTreeMap::new(),
            ejecting: BTreeSet::new(),
            disk_in_use: None,
            has_usb: CAN_HAND_OVER,
            usb_devices: None,
            usb_advice: None,
            looks_for_usb: false,
            usb_looks: 0,
            wished_usb: None,
            usb: BTreeMap::new(),
            sure_usb: None,
            closed_usb: BTreeMap::new(),
            proposed_share: None,
            share_steps: None,
            new: NewMachine::new(&[], None, vec![]),
            drafts: BTreeMap::new(),
            starting: BTreeSet::new(),
            query: String::new(),
            shows_everything: false,
            second_disk_size: DISK_SIZES[1],
            folder: None,
            library: String::new(),
            is_library_given: false,
            library_problem: None,
            preferences: Preferences::default(),
            preferences_problem: None,
            listening: None,
            can_take_keyboard: false,
            host_graphics: None,
            all_graphics: vec![],
            has_card: false,
            no_cards: BTreeMap::new(),
            report: None,
            licence: Licence::default(),
            sure: None,
            sure_snapshot: None,
            sure_discarding: None,
            sure_shrinking: None,
            program_tab: ProgramTab::General,
            assistants: Ok(AssistantSettings::default()),
            assistant_setup: Err("vblub-manager is missing".into()),
            deeds: Ok(vec![]),
            last_heard: None,
            shows_all_deeds: false,
            sure_deeds: false,
            password: None,
            password_wish: 0,
            shows_password: false,
            viewer_port: None,
            checks: BTreeMap::new(),
            jobs: vec![],
            larger_sizes: [None; 2],
            sure_trash: None,
            trash: Ok(Trash::default()),
            free_space: None,
            sure_text: None,
            asks_to_close: false,
            slow_clocks: BTreeMap::new(),
            typing: BTreeSet::new(),
            layout: Layout::Us,
            clone_name: None,
            snapshot_name: None,
            chosen_snapshot: None,
            clone_kind: CloneKind::Linked,
            clone_keeps_address: false,
            notice: None,
            creating: None,
            copying: None,
            is_closing: false,
        }
    }
}

impl Model {
    /// Macs have the key itself, so there is nothing to choose.
    pub fn command_key(&self) -> CommandKey {
        match cfg!(target_os = "macos") {
            true => CommandKey::default(),
            false => self.preferences.command_key,
        }
    }

    /// Whether the machine that has the keyboard also gets the keys of the desktop
    pub fn takes_whole_keyboard(&self) -> bool {
        self.can_take_keyboard && self.preferences.takes_whole_keyboard
    }

    pub fn machines(&self) -> &[Machine] {
        self.machines.as_deref().unwrap_or_default()
    }

    /// The names of other machines that may write into the shared folder of this one, or
    /// into one inside or around it
    pub fn others_that_write(&self, machine: &Machine) -> Vec<&str> {
        let Some(own) = &machine.share.real_folder else {
            return vec![];
        };
        let touches = |other: &PathBuf| other.starts_with(own) || own.starts_with(other);
        let others = self.machines.iter().flatten().filter(|other| {
            other.id != machine.id
                && other.share.writing == Some(ShareWriting::On)
                && other.share.real_folder.as_ref().is_some_and(touches)
        });
        others
            .filter_map(|other| Some(other.settings.as_ref().ok()?.name.as_str()))
            .collect()
    }

    pub fn machine(&self, id: &str) -> Option<&Machine> {
        self.machines().iter().find(|machine| machine.id == id)
    }

    /// They are only on the page for new machines.
    pub fn templates(&self) -> impl Iterator<Item = &Machine> {
        let is_template = |machine: &&Machine| {
            let settings = machine.settings.as_ref();
            settings.is_ok_and(|settings| settings.template)
        };
        self.machines().iter().filter(is_template)
    }

    /// The names of the networks between machines, once each
    pub fn network_names(&self) -> Vec<String> {
        let settings = self.machines().iter();
        let settings = settings.filter_map(|machine| machine.settings.as_ref().ok());
        let mut names: Vec<String> = Vec::new();
        for network in settings.filter_map(|settings| settings.shared_network.as_ref()) {
            let is_same = |name: &String| name.to_lowercase() == network.name.to_lowercase();
            if !names.iter().any(is_same) {
                names.push(network.name.clone());
            }
        }
        names.sort_by_key(|name| name.to_lowercase());
        names
    }

    pub fn suggested_clone_name(&self, machine: &Machine) -> String {
        let is_template = machine.status == Status::Template;
        let suffix = if is_template { "" } else { " copy" };
        free_name(&format!("{}{suffix}", machine.name()), self.machines())
    }

    /// All machines by their groups. Those without one come last. Templates are
    /// not among them.
    pub fn groups(&self) -> Vec<Members<'_>> {
        let mut groups = BTreeMap::<String, Members>::new();
        let mut others = Vec::new();
        for machine in self.machines() {
            let settings = machine.settings.as_ref().ok();
            if settings.is_some_and(|settings| settings.template) {
                continue;
            }
            let Some(group) = settings.and_then(|settings| settings.group.as_ref()) else {
                others.push(machine);
                continue;
            };
            let members = groups.entry(group.name.to_lowercase());
            let members = members.or_insert_with(|| Members {
                name: Some(&group.name),
                machines: Vec::new(),
            });
            members.machines.push(machine);
        }
        let mut groups: Vec<_> = groups.into_values().collect();
        for group in &mut groups {
            let order = |m: &&Machine| m.settings.as_ref().ok().map(Settings::start_order);
            group.machines.sort_by_key(order);
        }
        if !others.is_empty() {
            groups.push(Members {
                name: None,
                machines: others,
            });
        }
        groups
    }

    /// The machines of a group as they start
    pub fn group(&self, name: &str) -> Vec<&Machine> {
        let is_it = |group: &Members| {
            let own = group.name.map(str::to_lowercase);
            own.is_some_and(|own| own == name.to_lowercase())
        };
        let group = self.groups().into_iter().find(is_it);
        group.map(|group| group.machines).unwrap_or_default()
    }

    /// The one whose page is open
    pub fn selected(&self) -> Option<&Machine> {
        match &self.page {
            Page::Machine(id) => self.machine(id),
            _ => None,
        }
    }

    /// The machine that gets a disc from the open page
    pub fn machine_for_disc(&self) -> Option<&Machine> {
        match (&self.full_screen, &self.page) {
            (Some(full), _) => self.machine(&full.id),
            (None, Page::Running) => self.chosen(),
            (None, _) => self.selected(),
        }
    }

    /// Where the dialog for a file starts. Without a folder for discs, one for a disc
    /// starts where the present disc is: the next one is often next to it.
    pub fn folder_for(&self, purpose: FileFor) -> Option<PathBuf> {
        let chosen = match purpose {
            FileFor::Report | FileFor::Shared => None,
            FileFor::Machines => Some(&self.library),
            _ => self.preferences.files.as_ref(),
        };
        let disc = || {
            let machine = match purpose {
                FileFor::OtherDisc => self.machine_for_disc(),
                FileFor::Dvd => self.selected(),
                _ => None,
            }?;
            let draft = self.drafts.get(&machine.id).map(|draft| &draft.dvd);
            let draft = draft.filter(|_| purpose == FileFor::Dvd);
            let settings = machine.settings.as_ref().ok();
            let saved = settings.map(|settings| &settings.dvd);
            // The draft can have it from the settings, and those from a stranger.
            let is_seen = |disc: &&Option<String>| machine.is_theirs() || Some(*disc) != saved;
            let disc = draft.or(saved).filter(is_seen)?;
            Path::new(disc.as_ref()?).parent()
        };
        let chosen = chosen.map(Path::new).filter(|folder| folder.is_dir());
        let folder = chosen.or_else(|| disc().filter(|folder| folder.is_dir()));
        folder.map(Path::to_path_buf)
    }

    /// The machine whose screen the open page shows
    pub fn visible_screen(&self) -> Option<&str> {
        let machine = self.selected()?;
        let is_visible = self.tab == Tab::Screen && machine.status.has_screen();
        is_visible.then_some(&machine.id)
    }

    /// The machines that the page of the running ones shows
    pub fn running(&self) -> impl Iterator<Item = &Machine> {
        let machines = self.machines().iter();
        machines.filter(|machine| machine.status.has_screen())
    }

    /// The running machine that was chosen, or else the first one
    pub fn chosen(&self) -> Option<&Machine> {
        let is_chosen = |machine: &&Machine| self.chosen.as_ref() == Some(&machine.id);
        let chosen = self.running().find(is_chosen);
        chosen.or_else(|| self.running().next())
    }

    /// The machines whose screens on the open page take keyboard and mouse
    pub fn usable_screens(&self) -> Vec<String> {
        if let Some(full) = &self.full_screen {
            return vec![full.id.clone()];
        }
        match self.page {
            Page::Running => self.running().map(|machine| machine.id.clone()).collect(),
            _ => self
                .visible_screen()
                .map(String::from)
                .into_iter()
                .collect(),
        }
    }

    /// All machines whose pictures the open page shows, in full screen also those
    /// in the menu of machines
    pub fn visible_screens(&self) -> Vec<String> {
        if let Some(full) = &self.full_screen {
            let mut ids = vec![full.id.clone()];
            if full.menu == Some(Menu::Machines) {
                let others = self.running().filter(|machine| machine.id != full.id);
                ids.extend(others.map(|machine| machine.id.clone()));
            }
            return ids;
        }
        match self.page {
            Page::All if self.is_table => vec![],
            Page::All => self.running().map(|machine| machine.id.clone()).collect(),
            _ => self.usable_screens(),
        }
    }

    pub fn is_running(&self, id: &str) -> bool {
        let machine = self.machine(id);
        machine.is_some_and(|machine| machine.status == Status::Running)
    }

    /// Has no effect on machines whose screen cannot be used now.
    pub fn use_screen(&mut self, id: &str) {
        if self.usable_screens().iter().any(|usable| usable == id) {
            self.chosen = Some(id.into());
            if self.is_running(id) {
                self.keyboard = Some(id.into());
            }
        }
    }

    /// Remembers what the machines use now. The time of paused ones stands still.
    pub fn remember_usage(&mut self) {
        let running = self.machines.iter().flatten();
        for machine in running.filter(|machine| machine.status == Status::Running) {
            let usage = self.usage.get(&machine.id).copied();
            let history = self.history.entry(machine.id.clone()).or_default();
            if history.len() == HISTORY {
                history.pop_front();
            }
            history.push_back(usage.unwrap_or_default());

            let pace = usage.as_ref().and_then(Pace::new);
            self.measures_speed |= pace.is_some();
            let speeds = self.speeds.entry(machine.id.clone()).or_default();
            if speeds.len() == SPEED_SECONDS {
                // Not one by one, or the whole graph would move all the time.
                speeds.drain(..SPEED_SECONDS / 6);
            }
            speeds.push(pace);
        }
    }

    /// How a machine kept up in the last seconds, or None if that is not known now.
    /// Single values would make the words flicker.
    pub fn pace(&self, id: &str) -> Option<Pace> {
        const SECONDS: usize = 5;
        let speeds = self.speeds.get(id)?;
        (*speeds.last()?)?;
        let last = &speeds[speeds.len().saturating_sub(SECONDS)..];
        let mean = |values: Vec<u8>| {
            let sum: usize = values.iter().copied().map(usize::from).sum();
            let count = values.len();
            (count > 0).then(|| ((sum + count / 2) / count) as u8)
        };
        let known = || last.iter().flatten();
        Some(Pace {
            speed: mean(known().map(|pace| pace.speed).collect())?,
            busy: mean(known().filter_map(|pace| pace.busy).collect()),
        })
    }

    /// Forgets what only machines with a process have.
    pub fn forget(&mut self, id: &str) {
        self.screens.remove(id);
        self.usage.remove(id);
        self.history.remove(id);
        self.speeds.remove(id);
        self.openness.remove(id);
        self.share_states.remove(id);
        self.holding.remove(id);
        self.last_versions.retain(|one| one.machine != id);
        self.muted.remove(id);
        self.real_disk_news.remove(id);
        self.ejecting.remove(id);
        self.usb.remove(id);
        self.forget_no_card(id);
        if self
            .sure_usb
            .as_ref()
            .is_some_and(|asked| asked.machine == id)
        {
            self.sure_usb = None;
        }
        if self.wished_usb.as_ref().is_some_and(|(of, _)| of == id) {
            self.wished_usb = None;
        }
        self.consoles.remove(id);
        self.typing.remove(id);
    }

    /// The machine stands still until something is done about its real disk.
    pub fn disk_trouble(&self, id: &str) -> Option<&RealDiskNews> {
        let news = self.real_disk_news.get(id)?;
        let is_fine = matches!(news.state, RealDiskState::There | RealDiskState::GivenUp);
        (!is_fine).then_some(news)
    }

    /// Without its real disk, a machine can only be shut down or switched off: a saved
    /// one would need the disk again, with the contents that it had.
    pub fn can_save(&self, id: &str) -> bool {
        let news = self.real_disk_news.get(id);
        news.is_none_or(|news| news.state == RealDiskState::There)
    }

    /// A snapshot ends the process of the machine for a moment, and that would pull out
    /// its USB devices.
    pub fn can_take_snapshot(&self, id: &str) -> bool {
        self.can_save(id) && self.used_usb_ports(id) == 0
    }

    pub fn used_usb_ports(&self, id: &str) -> usize {
        let news = self.usb.get(id).into_iter().flatten();
        news.filter(|news| news.state.is_given()).count()
    }

    pub fn tell_of_usb(&mut self, id: &str, news: UsbNews) {
        let listed = self.usb_devices.iter().flatten();
        let listed = listed.map(|devices| &devices.offered[..]).next();
        let known = self.usb.entry(id.into()).or_default();
        let old = UsbNews::find(known, &news.device, listed.unwrap_or(&[]));
        let old = old.or_else(|| news.find_returned(known));
        // The last news had it as it was before it went away.
        let was_open = old.is_some_and(|old| !known[old].device.mounted.is_empty());
        let is_closed = news.device.mounted.is_empty() && !news.device.is_empty;
        let number = news.device.plugged_in;
        if news.state == UsbState::GivenBack && was_open && is_closed {
            let end = Instant::now() + TIME_TO_OPEN;
            self.closed_usb.insert(number, ClosedUsb::Waits(end));
        } else {
            self.closed_usb.remove(&number);
        }
        match old {
            Some(old) => known[old] = news,
            None => known.push(news),
        }
    }

    /// Somebody pressed the switch of a device. A look has to begin now: the one that this
    /// computer showed can be old, and an open question never changes.
    pub fn wish_usb(&mut self, machine: String, plugged_in: u64) {
        self.cancel_question();
        self.wished_usb = Some((machine, plugged_in));
    }

    /// When to look whether the desktop has opened what is back
    pub fn next_usb_look(&self) -> Option<Instant> {
        let times = self.closed_usb.values().filter_map(|closed| match closed {
            ClosedUsb::Waits(end) => Some(*end),
            ClosedUsb::Stays => None,
        });
        times.min().filter(|_| !self.looks_for_usb)
    }

    /// Returns the number of the look, for [`Model::end_usb_look`].
    pub fn begin_usb_look(&mut self) -> u64 {
        self.looks_for_usb = true;
        self.usb_looks += 1;
        self.usb_looks
    }

    /// Forgets the answer to an older look, which can come after that to a newer one.
    pub fn end_usb_look(
        &mut self,
        look: u64,
        devices: Result<UsbDevices, String>,
        advice: Option<UsbAdvice>,
    ) {
        if look != self.usb_looks {
            return;
        }
        self.usb_advice = advice;
        self.set_usb_devices(devices);
        let Some((machine, plugged_in)) = self.wished_usb.take() else {
            return;
        };
        let offered = self.usb_devices.iter().flatten();
        let mut offered = offered.flat_map(|devices| &devices.offered);
        let device = offered.find(|one| one.plugged_in == plugged_in && one.machine.is_none());
        match device.filter(|_| self.usb_advice.is_none()) {
            Some(device) => {
                self.sure_usb = Some(UsbQuestion {
                    machine,
                    device: device.clone(),
                    gives: true,
                });
            }
            None => self.tell_usb_changed(),
        }
    }

    /// There is no question about a device, or no longer. If the page itself says why, that is
    /// enough.
    fn tell_usb_changed(&mut self) {
        if self.usb_advice.is_none() && matches!(self.usb_devices, Some(Ok(_))) {
            self.tell(
                "The USB device is not there any more, or it has changed. Look at the list, and \
                 press its switch again.",
            );
        }
    }

    /// An answer may only be about what somebody saw.
    pub fn set_usb_devices(&mut self, devices: Result<UsbDevices, String>) {
        self.looks_for_usb = false;
        let offered = devices.as_ref().map_or(&[][..], |devices| &devices.offered);
        let is_possible = self.usb_advice.is_none();
        let is_gone =
            |asked: &UsbQuestion| asked.gives && !(is_possible && offered.contains(&asked.device));
        let is_gone = self.sure_usb.as_ref().is_some_and(is_gone);
        self.usb_devices = Some(devices);
        self.judge_closed_usb();
        if is_gone {
            self.sure_usb = None;
            self.tell_usb_changed();
        }
    }

    fn judge_closed_usb(&mut self) {
        let now = Instant::now();
        let listed = self.usb_devices.iter().flatten();
        let listed: Vec<_> = listed.flat_map(|devices| &devices.offered).collect();
        self.closed_usb.retain(|number, closed| {
            let device = listed.iter().find(|one| one.plugged_in == *number);
            let is_closed = device.is_some_and(|one| one.mounted.is_empty() && !one.is_empty);
            if matches!(closed, ClosedUsb::Waits(end) if *end <= now) {
                *closed = ClosedUsb::Stays;
            }
            is_closed
        });
    }

    /// Whether this can be done with a machine now
    pub fn allows(&self, machine: &Machine, power: Power) -> bool {
        let id = &machine.id;
        let has_disk = match power {
            Power::Suspend => self.can_save(id),
            Power::Reset => self.disk_trouble(id).is_none(),
            _ => true,
        };
        has_disk && machine.status.allows(power) && !self.is_closing
    }

    /// The machines that run and answered so, also while they are suspended
    pub fn with_openness(&self, wanted: fn(&Openness) -> bool) -> Vec<&Machine> {
        let is_so = |machine: &&Machine| self.openness.get(&machine.id).is_some_and(wanted);
        self.machines().iter().filter(is_so).collect()
    }

    pub fn is_relative(&self, id: &str) -> bool {
        self.screens
            .get(id)
            .is_some_and(|screen| screen.is_relative)
    }

    pub fn set_status(&mut self, id: &str, status: Status) {
        let machines = self.machines.iter_mut().flatten();
        for machine in machines.filter(|machine| machine.id == id) {
            machine.status = status;
        }
        self.forget_checks();
        self.forget_clocks();
    }

    /// Of machines that read their clock again when they start
    fn forget_clocks(&mut self) {
        let mut clocks = std::mem::take(&mut self.slow_clocks);
        clocks.retain(|id, _| {
            let machine = self.machine(id);
            machine.is_some_and(|it| !matches!(it.status, Status::Off | Status::Template))
        });
        self.slow_clocks = clocks;
    }

    /// What to say if the system of a machine shows an old time, because it stood
    /// still for long. Mac OS X only looks at the clock when it starts or wakes up.
    /// It can have the right time from a server on the internet, too.
    pub fn slow_clock(&self, machine: &Machine) -> Option<String> {
        const HOUR: u64 = 3600;
        let system = machine.settings.as_ref().ok()?.system;
        let seconds = *self.slow_clocks.get(&machine.id)?;
        if seconds < HOUR || machine.status != Status::Running || system != System::MacOsX {
            return None;
        }
        let hours = (seconds + HOUR / 2) / HOUR;
        let time = match hours {
            1 => "an hour".into(),
            2..48 => format!("{hours} hours"),
            _ => format!("{} days", (hours + 12) / 24),
        };
        Some(format!(
            "The clock in the machine may be about {time} slow. To set it right, choose Sleep in \
             its Apple menu, then press a key."
        ))
    }

    /// What to say if the Radeon of a machine finds no graphics card
    pub fn no_card(&self, id: &str) -> Option<String> {
        let mut text = self.no_cards.get(id)?.to_string();
        // Otherwise the sandbox is no reason, and people would only lose it.
        if self.has_card && !self.preferences.allowed.no_sandbox {
            text += " If that does not help, try it without Protection in the settings of vBlub.";
        }
        Some(text)
    }

    /// How to try a machine without the sandbox, for [`name_way`](vblub_control::advice::name_way).
    /// None if that is no use: it is off already, or the window finds no graphics card either.
    pub fn way_without_sandbox(&self, message: &str) -> Option<&'static str> {
        let is_reason = self.has_card || !message.starts_with(graphics::BROKEN);
        (is_reason && !self.preferences.allowed.no_sandbox)
            .then_some("without Protection in the settings of vBlub")
    }

    pub fn forget_no_card(&mut self, id: &str) {
        self.no_cards.remove(id);
        self.end_states(id, &[Told::NoCard]);
    }

    /// The page of a machine says it for longer than a notice, so once is enough.
    pub fn end_told_on_page(&mut self) {
        if let Page::Machine(id) = &self.page
            && self.no_cards.contains_key(id)
        {
            self.end_states(&id.clone(), &[Told::NoCard]);
        }
    }

    /// Of disks that somebody uses or that are gone
    fn forget_checks(&mut self) {
        let mut checks = std::mem::take(&mut self.checks);
        checks.retain(|(id, _), _| {
            let machine = self.machine(id);
            machine.is_some_and(|it| matches!(it.status, Status::Off | Status::Busy))
        });
        self.checks = checks;
    }

    /// Takes over what is in the folder now.
    pub fn set_machines(&mut self, mut machines: Vec<Machine>) {
        machines.sort_by_key(|machine| machine.name().to_lowercase());
        let settings_of = |all: &[Machine], id: &str| {
            let machine = all.iter().find(|machine| machine.id == id)?;
            machine.settings.clone().ok()
        };
        for (id, draft) in std::mem::take(&mut self.drafts) {
            let draft = match (
                settings_of(self.machines(), &id),
                settings_of(&machines, &id),
            ) {
                (Some(old), Some(new)) if old != new => draft.follow(&old, &new),
                _ => draft,
            };
            self.drafts.insert(id, draft);
        }
        self.machines = Some(machines);
        self.forget_checks();
        self.forget_clocks();
        let is_there = |id: &str| self.machine(id).is_some();
        let page_is_gone = matches!(&self.page, Page::Machine(id) if !is_there(id));
        let gone: Vec<_> = self
            .drafts
            .keys()
            .filter(|id| !is_there(id))
            .cloned()
            .collect();
        for id in gone {
            self.drafts.remove(&id);
        }
        if page_is_gone {
            self.page = Page::All;
        }
    }

    pub fn open(&mut self, page: Page) {
        if page == Page::New && self.page != Page::New {
            let roms = std::mem::take(&mut self.new.roms);
            let included = self.included_firmware.clone();
            self.new = NewMachine::new(self.machines(), included, roms);
        }
        self.cancel_question();
        self.clone_name = None;
        self.snapshot_name = None;
        self.chosen_snapshot = None;
        self.larger_sizes = [None; 2];
        self.clone_kind = CloneKind::Linked;
        self.clone_keeps_address = false;
        self.query.clear();
        // The page looks again.
        self.usb_devices = None;
        self.kept_files = None;
        self.tab = Tab::Screen;
        self.page = page;
    }

    /// Returns the number of the wish, for [`Model::take_password`].
    pub fn wish_password(&mut self) -> u64 {
        self.password_wish += 1;
        self.password_wish
    }

    /// Also if somebody still reads it
    pub fn hide_password(&mut self) {
        self.password_wish += 1;
        self.password = None;
    }

    /// Unless somebody hid or replaced it since the wish: then it would stay on the
    /// screen, or be the old one, which is worth nothing any more.
    pub fn take_password(&mut self, wish: u64, id: String, password: Secret) {
        if wish == self.password_wish {
            self.password = Some((id, password));
        }
    }

    /// Also remembers that a view draws it
    pub fn shown_password(&mut self, id: &str) -> Option<&str> {
        self.shows_password = true;
        let known = self.password.as_ref();
        known.filter(|(of, _)| of == id).map(|(_, own)| &*own.0)
    }

    pub fn cancel_question(&mut self) {
        self.sure = None;
        self.sure_snapshot = None;
        self.sure_discarding = None;
        self.sure_shrinking = None;
        self.sure_usb = None;
        self.wished_usb = None;
        self.sure_trash = None;
        self.share_question = None;
        self.sure_deeds = false;
        self.sure_text = None;
        self.asks_to_close = false;
        self.listening = None;
    }

    /// Asks before the last versions of some files get lost.
    pub fn ask_for_versions(&mut self, question: LastVersions) {
        self.last_versions
            .retain(|one| one.machine != question.machine);
        self.last_versions.push(question);
        // The answer comes from outside of its screen.
        self.keyboard = None;
    }

    /// Whether the pages show how machines keep up
    pub fn shows_speed(&self) -> bool {
        self.measures_speed && self.preferences.shows_speed
    }

    /// Why vBlub cannot look into another folder for machines now
    pub fn folder_obstacle(&self) -> Option<String> {
        if self.is_library_given {
            return Some("This time, vBlub was started with this folder.".into());
        }
        let machines = self.machines().iter();
        let is_busy = |m: &&Machine| m.status.has_screen() || m.status == Status::Busy;
        let busy: Vec<_> = machines.filter(is_busy).map(Machine::name).collect();
        if !busy.is_empty() {
            let names = busy.join(", ");
            return Some(format!("Not possible while machines run: {names}."));
        }
        if self.creating.is_some() {
            return Some("Not possible while a machine is being created.".into());
        }
        let unsaved = self.drafts.iter().find_map(|(id, draft)| {
            let machine = self.machine(id)?;
            let settings = machine.settings.as_ref().ok()?;
            (draft.changes(settings) > 0).then(|| machine.name())
        });
        unsaved.map(|name| format!("Save or discard your changes of {name} first."))
    }

    /// Forgets all that belongs to the machines of one folder.
    pub fn change_library(&mut self, library: String) {
        self.library = library;
        self.machines = None;
        self.library_problem = None;
        self.trash = Ok(Trash::default());
        self.drafts.clear();
        self.chosen = None;
        self.keyboard = None;
        self.cancel_question();
    }

    /// The question on a button that was pressed once
    pub fn power_question(&self, id: &str, power: Power) -> Option<&'static str> {
        match power {
            Power::Suspend if self.pulls_out_usb(id, power) => Some("Suspend anyway?"),
            _ => power.question(),
        }
    }

    /// For a machine that has a USB device of this computer, this is like pulling it
    /// out. A system that shuts down lets go of it before.
    pub fn pulls_out_usb(&self, id: &str, power: Power) -> bool {
        matches!(power, Power::Suspend | Power::Off) && self.used_usb_ports(id) > 0
    }

    /// Whether to do it now. If something would be lost, it is asked first.
    pub fn confirm(&mut self, id: &str, power: Power) -> bool {
        let Some(machine) = self.machine(id) else {
            return false;
        };
        if !machine.status.allows(power) {
            // It changed since the button was drawn.
            return false;
        }
        let wish = (id.to_string(), power);
        if self.power_question(id, power).is_some() && self.sure.as_ref() != Some(&wish) {
            self.sure = Some(wish);
            return false;
        }
        self.sure = None;
        true
    }

    pub fn tell(&mut self, text: impl Into<String>) {
        self.notice = Some(Notice {
            text: text.into(),
            is_problem: false,
            state: None,
        });
    }

    /// For a text that is wrong as soon as this state of the machine is over
    pub fn tell_state(&mut self, id: &str, state: Told, text: impl Into<String>) {
        self.tell(text);
        if let Some(notice) = &mut self.notice {
            notice.state = Some((id.into(), state));
        }
    }

    /// To be called when these states of the machine are over
    pub fn end_states(&mut self, id: &str, over: &[Told]) {
        let is_over = |(machine, state): &(String, Told)| machine == id && over.contains(state);
        self.notice
            .take_if(|notice| notice.state.as_ref().is_some_and(is_over));
    }

    pub fn complain(&mut self, text: impl Into<String>) {
        self.notice = Some(Notice {
            text: crate::views::disk_words::for_window(&text.into()),
            is_problem: true,
            state: None,
        });
    }

    /// The settings to save, if they are possible
    pub fn changed_settings(&self) -> Result<Option<(String, Settings)>, String> {
        let Some(machine) = self.selected() else {
            return Ok(None);
        };
        let (Some(draft), Ok(old)) = (self.drafts.get(&machine.id), &machine.settings) else {
            return Ok(None);
        };
        Ok(Some((machine.id.clone(), draft.settings(old)?)))
    }

    /// What probably does not work with these settings of a machine
    pub fn warnings(&self, id: &str, settings: &Settings) -> Vec<Warning> {
        let others = self.machines().iter().filter(|machine| machine.id != id);
        let others = others.filter_map(|machine| machine.settings.as_ref().ok());
        let shows_rom = |machine: &Machine| machine.shows_rom;
        settings.warnings(others, self.machine(id).is_none_or(shows_rom))
    }

    /// The command that saves these settings, or makes another machine like
    /// this if nothing changed
    pub fn command(&self, old: &Settings, new: &Settings) -> String {
        let words = if old == new {
            new.create_command()
        } else {
            let mut words = new.change_command(old);
            if new.real_disk != old.real_disk {
                words.extend(self.real_disk_option(new));
            }
            words
        };
        let folder = self.folder.iter().flat_map(|folder| ["--folder", folder]);
        let words = words.iter().map(String::as_str);
        shell_line(["vblub-manager"].into_iter().chain(folder).chain(words))
    }

    /// With the name that the disk has only now. The settings do not know it.
    fn real_disk_option(&self, new: &Settings) -> Vec<String> {
        let Some(chosen) = &new.real_disk else {
            return vec!["--no-real-disk".into()];
        };
        let disks = self.real_disks.iter().flatten();
        let disk = disks
            .flat_map(|disks| &disks.offered)
            .find(|disk| chosen.fits(disk));
        disk.map_or(vec![], |disk| vec!["--real-disk".into(), disk.name.clone()])
    }

    pub fn choose_file(&mut self, purpose: FileFor, path: String) {
        let place = match purpose {
            FileFor::NewFirmware => &mut self.new.firmware,
            FileFor::NewDvd => &mut self.new.dvd,
            FileFor::NewDisk => {
                self.new.image = Some(ChosenImage { path, check: None });
                return;
            }
            // It is not a setting that waits to be saved.
            FileFor::OtherDisc
            | FileFor::NewGpuRom
            | FileFor::Report
            | FileFor::Machines
            | FileFor::Files => return,
            FileFor::Firmware | FileFor::Dvd | FileFor::GpuRom | FileFor::Shared => {
                let Page::Machine(id) = &self.page else {
                    return;
                };
                let Some(draft) = self.drafts.get_mut(id) else {
                    return;
                };
                match purpose {
                    FileFor::Shared => {
                        draft.shares = true;
                        draft.shared_folder = path;
                        return;
                    }
                    FileFor::Dvd => &mut draft.dvd,
                    FileFor::GpuRom => &mut draft.gpu_rom,
                    _ => {
                        draft.firmware = path;
                        return;
                    }
                }
            }
        };
        *place = Some(path);
    }

    /// How many cores of the host the machines keep busy
    pub fn cores_in_use(&self) -> f32 {
        let usage = self.usage.values();
        let percent = usage.map(|usage| u32::from(usage.processor) + u32::from(usage.screen));
        percent.sum::<u32>() as f32 / 100.0
    }

    /// Megabytes that machines have at the moment
    pub fn memory_in_use(&self) -> u32 {
        let on = self.machines().iter().filter(|m| m.status.is_on());
        on.filter_map(|m| Some(m.settings.as_ref().ok()?.memory))
            .sum()
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use vblub_manager::RealDisk;

    #[test]
    fn notices_go_when_their_state_is_over() {
        let mut model = Model::default();
        model.tell_state("one", Told::Off, "One is off");
        // Neither another state nor another machine
        model.end_states("one", &[Told::ShutsDown]);
        model.end_states("two", &[Told::Off]);
        assert_eq!(model.notice.as_ref().unwrap().text, "One is off");
        model.end_states("one", &[Told::ShutsDown, Told::Off]);
        assert_eq!(model.notice, None);
        // What came later stays, and so does everything that somebody must read.
        for tell in [Model::tell, Model::complain] {
            model.tell_state("one", Told::Off, "One is off");
            tell(&mut model, "something else");
            model.end_states("one", &[Told::Off]);
            assert_eq!(model.notice.take().unwrap().text, "something else");
        }
    }

    pub fn settings(name: &str) -> Settings {
        let path = |name| std::path::absolute(name).unwrap().to_str().unwrap().into();
        Settings {
            name: name.into(),
            system: System::MacOsX,
            locked: false,
            template: false,
            discards_changes: false,
            firmware: path("openbios.elf"),
            memory: 1024,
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
            mac_address: MacAddress::try_from("02:12:34:56:78:9a".to_string()).unwrap(),
            sound: Sound::None,
            controller: Controller::None,
            usb_ports: false,
            priority: Priority::Normal,
            dvd: Some(path("leopard.iso")),
            boot_arguments: None,
            gpu_rom: None,
            group: None,
        }
    }

    pub fn machine(name: &str, status: Status) -> Machine {
        Machine {
            id: name.to_lowercase().replace(' ', "-"),
            settings: Ok(settings(name)),
            newer: None,
            status,
            folder: "folder".into(),
            graphics: Graphics::Simple,
            disk_sizes: [None; 2],
            now: HistoryStep::default(),
            automatic: Ok(None),
            viewers: Err("not known yet".into()),
            assistants: Ok(MachineAssistants::default()),
            snapshots: Ok(vec![]),
            share: Share::default(),
            elsewhere: None,
            unsure: None,
            shows_rom: true,
        }
    }

    #[test]
    fn losses_are_confirmed() {
        let mut model = Model::default();
        model.set_machines(vec![
            machine("a", Status::Running),
            machine("b", Status::Off),
        ]);
        assert!(model.confirm("a", Power::Pause));
        assert!(!model.confirm("a", Power::Off));
        // Another question in between
        assert!(!model.confirm("a", Power::Reset));
        assert!(!model.confirm("a", Power::Off));
        assert!(model.confirm("a", Power::Off));
        assert!(!model.confirm("a", Power::Off));
        model.open(Page::New);
        assert!(!model.confirm("a", Power::Off));
        // Not possible now, or not there
        assert!(!model.confirm("b", Power::Pause));
        assert!(!model.confirm("b", Power::Reset) && !model.confirm("b", Power::Reset));
        assert!(!model.confirm("c", Power::Start));
    }

    #[test]
    fn systems_come_before_the_hardware() {
        let mut one = machine("One", Status::Off);
        let expected = "Mac OS X, G4 7455, 1 GB, simple graphics";
        assert_eq!(one.summary(), expected);
        one.graphics = Graphics::Radeon9000;
        let settings = one.settings.as_mut().unwrap();
        settings.system = System::Other;
        settings.processor = Processor::Ppc7400;
        settings.memory = 256;
        settings.discards_changes = true;
        assert_eq!(one.system(), None);
        let expected = "G4 7400, 256 MB, Radeon 9000 Pro, discards changes";
        assert_eq!(one.summary(), expected);
        one.settings = Err("bad".into());
        assert_eq!(one.summary(), "The settings cannot be read");
    }

    #[test]
    fn templates_are_apart() {
        let mut model = Model::default();
        let mut template = machine("Clean", Status::Template);
        template.settings.as_mut().unwrap().template = true;
        model.set_machines(vec![machine("Own", Status::Off), template]);
        let names: Vec<_> = model.groups()[0]
            .machines
            .iter()
            .map(|m| m.name())
            .collect();
        assert_eq!(names, ["Own"]);
        let template = model.templates().next().unwrap();
        assert_eq!(model.suggested_clone_name(template), "Clean 2");
        assert_eq!(template.editable(), Editable::Template);
        assert_eq!(template.status.main_power(), None);
        let own = model.machine("own").unwrap();
        assert_eq!(model.suggested_clone_name(own), "Own copy");
        // Another machine must not turn into the one that somebody agreed to.
        model.sure_snapshot = Some(("own".into(), "One".into(), SnapshotUse::Delete));
        model.sure_trash = Some(Trash::default());
        model.open(Page::All);
        assert!(model.sure_snapshot.is_none() && model.sure_trash.is_none());
    }

    #[test]
    fn disks_only_become_larger() {
        assert_eq!(larger_sizes(10 << 30), [20, 40, 80, 120]);
        assert_eq!(larger_sizes((40 << 30) + 1), [80, 120, 250, 500]);
        assert_eq!(larger_sizes(500 << 30), [1000]);
        assert!(larger_sizes(1000 << 30).is_empty());
    }

    #[test]
    fn snapshots_get_names() {
        let mut own = machine("Own", Status::Off);
        assert_eq!(own.suggested_snapshot_name(), "Snapshot 1");
        own.snapshots = Ok(["snapshot 2", "Other"]
            .map(|name| Moment {
                name: name.into(),
                time: 0,
                differences: vec![],
                is_automatic: false,
                before: None,
                size: SnapshotSize::default(),
            })
            .into());
        assert_eq!(own.suggested_snapshot_name(), "Snapshot 3");
    }

    /// Somebody saved them, said no to what a stranger's machine names, or changed them on the
    /// command line.
    #[test]
    fn drafts_follow_new_settings() {
        let old = Settings {
            shared_folder: Some("/home/me/Letters".into()),
            network: Network::Nat,
            ..settings("Gift")
        };
        let new = Settings {
            shared_folder: None,
            network: Network::Isolated,
            memory: old.memory * 2,
            ..old.clone()
        };
        let with = |settings: &Settings| {
            let mut machine = machine("Gift", Status::Off);
            machine.settings = Ok(settings.clone());
            vec![machine]
        };
        let change = |draft: Draft| {
            let mut model = Model::default();
            model.set_machines(with(&old));
            let id = model.machines()[0].id.clone();
            model.drafts.insert(id.clone(), draft);
            model.set_machines(with(&new));
            model.drafts[&id].settings(&new).unwrap()
        };
        assert_eq!(change(Draft::new(&old)), new);
        // Only what the person has changed is still a change.
        let mut draft = Draft::new(&old);
        draft.name = "Present".into();
        let expected = Settings {
            name: "Present".into(),
            ..new.clone()
        };
        assert_eq!(change(draft), expected);
    }

    #[test]
    fn drafts_become_settings() {
        let old = settings("Leopard");
        let mut draft = Draft::new(&old);
        assert_eq!(draft.settings(&old).as_ref(), Ok(&old));
        assert_eq!(draft.changes(&old), 0);
        draft.name = " Büro ".into();
        draft.memory = 512;
        draft.passes_boot_arguments = true;
        draft.boot_arguments = "-v ".into();
        draft.dvd = None;
        assert_eq!(draft.changes(&old), 4);
        let new = draft.settings(&old).unwrap();
        assert_eq!(
            (new.name.as_str(), new.memory, &new.dvd),
            ("Büro", 512, &None)
        );
        assert_eq!(new.boot_arguments.as_deref(), Some("-v"));
        draft.mac_address = "1".into();
        assert!(draft.settings(&old).unwrap_err().contains("network card"));
        draft = Draft::new(&old);
        draft.name = " ".into();
        assert!(draft.settings(&old).unwrap_err().contains("name"));
    }

    #[test]
    fn commands_do_the_same() {
        let mut model = Model::default();
        model.set_machines(vec![machine("a", Status::Off), machine("b", Status::Off)]);
        let old = settings("a");
        let mut new = old.clone();
        new.memory = 256;
        let command = model.command(&old, &new);
        assert_eq!(command, "vblub-manager change a --memory 256");

        // The name of a disk is only known while it is in the list.
        let disk = RealDisk {
            name: "disk4".into(),
            plugged_in: 1,
            device: (1, 4),
            model: "Old Disk".into(),
            serial: None,
            size: 40 << 30,
            bus: "USB",
            partitions: vec![],
            mounted: vec![],
        };
        let mut with_disk = old.clone();
        with_disk.real_disk = Some(ChosenDisk::new(&disk));
        assert_eq!(
            model.command(&with_disk, &old),
            "vblub-manager change a --no-real-disk"
        );
        model.real_disks = Some(Ok(RealDisks {
            offered: vec![disk],
            refused: vec![],
        }));
        let command = model.command(&old, &with_disk);
        assert_eq!(command, "vblub-manager change a --real-disk disk4");

        model.folder = Some("else".into());
        let command = model.command(&old, &old);
        let start = "vblub-manager --folder else create a --firmware ";
        assert!(command.starts_with(start), "{command}");
        // Too little memory, and the same network card as the other one
        assert_eq!(model.warnings("a", &new).len(), 2);
    }

    #[test]
    fn new_machines_get_suitable_values() {
        let mut model = Model::default();
        assert!(model.new.settings().unwrap_err().contains("firmware"));
        model.set_machines(vec![machine("mac os x", Status::Off)]);
        model.open(Page::New);
        let machines = model.machines().to_vec();
        let new = &mut model.new;
        assert_eq!(new.name, "Mac OS X 2");
        assert_eq!(new.settings().unwrap().firmware, settings("").firmware);
        new.choose(System::MacOs9, &machines);
        assert_eq!((new.name.as_str(), new.memory), ("Classic Mac OS", 256));
        assert_eq!(new.settings().unwrap().processor, Processor::Ppc7400);
        assert!(new.lacks_install_disc());
        new.dvd = Some("disc".into());
        assert!(!new.lacks_install_disc());
        new.name = "Mine".into();
        new.choose(System::Other, &machines);
        assert_eq!((new.name.as_str(), new.memory), ("Mine", 1024));
        assert_eq!(new.processor, Processor::Ppc7455);
        new.dvd = None;
        assert!(!new.lacks_install_disc());
        new.choose(System::MacOs9, &machines);
        assert_eq!(new.settings().unwrap().system, System::MacOs9);
        assert_eq!((new.processor, new.disk_size), (Processor::Ppc7400, 10));

        // The firmware of the package comes before that of another machine.
        model.open(Page::All);
        model.included_firmware = Some(settings("").dvd.unwrap());
        model.open(Page::New);
        assert_eq!(model.new.firmware, None);
    }

    #[test]
    fn cards_need_their_roms() {
        let mut model = Model::default();
        model.set_machines(vec![machine("a", Status::Off)]);
        model.open(Page::New);
        let path = |name| settings(name).dvd.unwrap() + name;
        let rom = |name, card| CardRom {
            path: path(name),
            card,
        };
        let new = &mut model.new;
        new.card = Graphics::Radeon9700;
        new.roms = vec![rom("one", Graphics::Radeon9000)];
        let problem = new.settings().unwrap_err();
        assert_eq!(problem, "choose the ROM of the Radeon 9700 first");
        new.roms.push(rom("two", Graphics::Radeon9700));
        assert_eq!(new.settings().unwrap().gpu_rom, Some(path("two")));
        new.own_rom = Some(rom("own", Graphics::Radeon9700));
        assert_eq!(new.settings().unwrap().gpu_rom, Some(path("own")));
        // It is not for this card.
        new.card = Graphics::Radeon9000;
        assert_eq!(new.settings().unwrap().gpu_rom, Some(path("one")));
        new.card = Graphics::Simple;
        assert_eq!(new.settings().unwrap().gpu_rom, None);
        // What is in the folder stays known.
        model.open(Page::All);
        model.open(Page::New);
        assert_eq!((model.new.roms.len(), &model.new.own_rom), (2, &None));
    }

    #[test]
    fn folders_change_only_while_nothing_happens() {
        let mut model = Model::default();
        model.set_machines(vec![machine("a", Status::Off)]);
        assert_eq!(model.folder_obstacle(), None);
        for status in [Status::Paused, Status::Starting, Status::Busy] {
            model.set_status("a", status);
            assert!(model.folder_obstacle().unwrap().contains("run: a."));
        }
        // Another program does not notice it.
        model.set_status("a", Status::InUse);
        assert_eq!(model.folder_obstacle(), None);
        let mut draft = Draft::new(&settings("a"));
        model.drafts.insert("a".into(), draft.clone());
        assert_eq!(model.folder_obstacle(), None);
        draft.memory = 256;
        model.drafts.insert("a".into(), draft);
        assert!(model.folder_obstacle().unwrap().contains("changes of a"));
        model.change_library("other".into());
        assert_eq!(model.folder_obstacle(), None);
        model.is_library_given = true;
        assert!(model.folder_obstacle().is_some());
    }

    #[test]
    fn dialogs_start_at_the_present_disc() {
        let folder = std::env::temp_dir();
        let disc = folder.join("disc 1.iso").to_str().map(String::from);
        let mut one = machine("a", Status::Running);
        one.settings.as_mut().unwrap().dvd = disc.clone();
        let mut model = Model::default();
        let mut two = machine("b", Status::Running);
        two.settings.as_mut().unwrap().dvd = None;
        model.set_machines(vec![one, two]);
        let other = Some(folder.as_path());
        let start = |model: &Model, purpose| model.folder_for(purpose);
        assert_eq!(start(&model, FileFor::OtherDisc), None);
        for page in [Page::Running, Page::Machine("a".into())] {
            model.page = page;
            assert_eq!(start(&model, FileFor::OtherDisc).as_deref(), other);
        }
        assert_eq!(start(&model, FileFor::Dvd).as_deref(), other);
        assert_eq!(start(&model, FileFor::GpuRom), None);
        // One that is chosen but not saved yet counts, too.
        let mut draft = Draft::new(model.machine("a").unwrap().settings.as_ref().unwrap());
        draft.dvd = None;
        model.drafts.insert("a".into(), draft);
        assert_eq!(start(&model, FileFor::Dvd), None);
        assert_eq!(start(&model, FileFor::OtherDisc).as_deref(), other);
        model.page = Page::Machine("b".into());
        assert_eq!(start(&model, FileFor::OtherDisc), None);
        // The folder of the settings comes first, if it is still there.
        model.page = Page::Machine("a".into());
        model.preferences.files = Some("/".into());
        let root = Some(PathBuf::from("/"));
        assert_eq!(start(&model, FileFor::OtherDisc), root);
        model.preferences.files = Some("/not there".into());
        assert_eq!(start(&model, FileFor::OtherDisc).as_deref(), other);
        // Nobody looks for what a stranger names, also not in changes of something else.
        model.machines.as_mut().unwrap()[0].unsure = Some("no answer".into());
        let saved = model.machine("a").unwrap().settings.as_ref().unwrap();
        let mut draft = Draft::new(saved);
        assert_eq!(start(&model, FileFor::OtherDisc), None);
        model.drafts.insert("a".into(), draft.clone());
        assert_eq!(start(&model, FileFor::Dvd), None);
        // But for what the person has chosen just now
        draft.dvd = folder.join("disc 2.iso").to_str().map(String::from);
        model.drafts.insert("a".into(), draft);
        assert_eq!(start(&model, FileFor::Dvd).as_deref(), other);
    }

    #[test]
    fn locks_come_after_the_status() {
        let mut machine = machine("a", Status::Off);
        machine.settings.as_mut().unwrap().locked = true;
        assert_eq!(machine.editable(), Editable::Locked);
        machine.status = Status::Running;
        assert_eq!(machine.editable(), Editable::Nothing);
    }

    #[test]
    fn groups_are_sorted() {
        let member = |name: &str, group: &str, place| {
            let mut machine = machine(name, Status::Off);
            machine.settings.as_mut().unwrap().group = Some(Group {
                place,
                ..Group::new(group)
            });
            machine
        };
        let mut model = Model::default();
        model.set_machines(vec![
            member("a", "work", 3),
            machine("alone", Status::Off),
            member("b", "Work", 1),
            member("c", "Games", 1),
        ]);
        let groups = model.groups();
        let names: Vec<_> = groups.iter().map(|group| group.name).collect();
        assert_eq!(names, [Some("Games"), Some("work"), None]);
        let names =
            |machines: Vec<&Machine>| -> Vec<_> { machines.iter().map(|m| m.id.clone()).collect() };
        assert_eq!(names(model.group("WORK")), ["b", "a"]);
        assert!(model.group("Nobody").is_empty());

        let old = model.machine("a").unwrap().settings.clone().unwrap();
        let mut draft = Draft::new(&old);
        assert_eq!(draft.settings(&old).as_ref(), Ok(&old));
        (draft.place, draft.head_start) = (2, 5);
        assert_eq!(draft.changes(&old), 2);
        draft.group = " ".into();
        assert_eq!(draft.changes(&old), 1);
        assert_eq!(draft.settings(&old).unwrap().group, None);
    }

    #[test]
    fn running_machines_are_chosen() {
        let mut model = Model::default();
        model.set_machines(vec![
            machine("a", Status::Off),
            machine("b", Status::Paused),
            machine("c", Status::Running),
        ]);
        let chosen = |model: &Model| model.chosen().map(|machine| machine.id.clone());
        assert_eq!(chosen(&model).as_deref(), Some("b"));
        model.use_screen("c");
        assert_eq!(model.keyboard, None, "no screen is shown");
        model.open(Page::Running);
        assert_eq!(model.usable_screens(), ["b", "c"]);
        for (id, keyboard) in [("c", Some("c")), ("a", Some("c")), ("b", Some("c"))] {
            model.use_screen(id);
            assert_eq!(model.keyboard.as_deref(), keyboard);
        }
        assert_eq!(chosen(&model).as_deref(), Some("b"));
        model.set_status("b", Status::Off);
        assert_eq!(chosen(&model).as_deref(), Some("c"));

        for processor in 0..=HISTORY {
            let usage = Usage {
                processor: processor as u8,
                ..Usage::default()
            };
            model.usage.insert("c".into(), usage);
            model.remember_usage();
        }
        assert_eq!(model.history.len(), 1);
        let history = &model.history["c"];
        assert_eq!((history.len(), history[0].processor), (HISTORY, 1));
        model.forget("c");
        assert!(model.history.is_empty());
    }

    #[test]
    fn screens_need_cores_too() {
        let mut model = Model::default();
        for (id, processor, screen) in [("a", 80, 25), ("b", 100, 5)] {
            let usage = Usage {
                processor,
                screen,
                ..Usage::default()
            };
            model.usage.insert(id.into(), usage);
        }
        assert_eq!(format!("{:.1}", model.cores_in_use()), "2.1");
    }

    #[test]
    fn speed_is_measured_or_unknown() {
        let mut model = Model::default();
        model.set_machines(vec![machine("c", Status::Running)]);
        let mut tell = |speed, busy| {
            let usage = Usage {
                processor: 80,
                speed,
                busy,
                ..Usage::default()
            };
            model.usage.insert("c".into(), usage);
            model.remember_usage();
            (
                model.pace("c"),
                model.measures_speed,
                model.speeds["c"].len(),
            )
        };
        let pace = |speed, busy| Some(Pace { speed, busy });
        assert_eq!(tell(None, None), (None, false, 1), "no guess");
        assert_eq!(tell(None, Some(3)), (None, false, 2));
        assert_eq!(tell(Some(100), None), (pace(100, None), true, 3));
        assert_eq!(tell(Some(250), Some(20)).0, pace(100, Some(20)));
        // The mean of the known ones in the last five seconds
        assert_eq!(tell(Some(40), Some(41)).0, pace(80, Some(31)));
        assert_eq!(tell(None, None), (None, true, 6));
        for length in 7..=SPEED_SECONDS {
            assert_eq!(tell(Some(50), None).2, length);
        }
        assert_eq!(tell(Some(50), None), (pace(50, None), true, 51));
        model.forget("c");
        assert_eq!(model.pace("c"), None);
    }

    #[test]
    fn pages_of_deleted_machines_close() {
        let mut model = Model::default();
        model.set_machines(vec![
            machine("b", Status::Off),
            machine("A", Status::Paused),
        ]);
        assert_eq!(model.machines()[0].name(), "A");
        assert_eq!(model.memory_in_use(), 1024);
        assert_eq!(format!("{:.1}", model.cores_in_use()), "0.0");
        assert_eq!(model.visible_screens(), ["a"]);
        model.is_table = true;
        assert!(model.visible_screens().is_empty());
        model.open(Page::Machine("a".into()));
        assert_eq!(model.visible_screens(), ["a"]);
        model.tab = Tab::Settings;
        assert!(model.visible_screens().is_empty());
        model.open(Page::Machine("b".into()));
        assert!(model.visible_screens().is_empty());
        model.drafts.insert("b".into(), Draft::new(&settings("b")));
        model.set_machines(vec![machine("b", Status::Off)]);
        assert_eq!(
            (model.drafts.len(), &model.page),
            (1, &Page::Machine("b".into()))
        );
        model.set_machines(vec![]);
        assert_eq!((model.drafts.len(), &model.page), (0, &Page::All));
    }
}
