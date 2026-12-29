//! The memory map of a Power Mac with a UniNorth host bridge.
//!
//! | Address | Contents |
//! |---|---|
//! | `00000000` | RAM, up to 2 GB |
//! | `80000000` | PCI memory; the firmware decides where devices are |
//! | `f0000000`, `f2000000`, `f4000000` | PCI buses: AGP, slots, internal |
//! | `f8000000` | UniNorth's own registers |
//! | `fff00000` | ROM, with the NVRAM at `fff04000` |

use crate::{
    ata::{Drive, Problem},
    dbdma::Memory,
    disk_wait::{DiskWait, Processors},
    display::{self, Display, Picture, WatchedScreen},
    firmware_config::{FirmwareConfig, joined_lines},
    gmac::Gmac,
    graphics::{Area, CardProblem, CardRom, Graphics, Painter},
    macio::MacIo,
    nvram::{self, Nvram},
    pci::{HostBridge, PciFunction},
    pmu::Request,
    screamer::Speaker,
    serial::Port,
    storage::Finished,
    together::Company,
    uninorth::UniNorth,
    usb::{self, Gamepad, Handed, HandedPorts, Keyboard, Pointer},
};
use std::{
    collections::BTreeSet,
    io, mem,
    sync::{
        Arc, Mutex, MutexGuard, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
    },
    time::Duration,
};
use vblub_net::{MacAddress, Network};
use vblub_ppc::{Bus, BusError, Notices, Ram};
use vblub_radeon::device::{MEMORY_AREA_BYTES, Permits};
use vblub_state::{Reader, State, StateError, Writer};

pub(crate) const ROM_BASE: u32 = 0xfff0_0000;
pub(crate) const ROM_BYTES: u32 = 0x10_0000;
/// Settings memory, two banks of 8 KB in the ROM chip
pub(crate) const NVRAM_BASE: u32 = 0xfff0_4000;
/// The length of what [`Board::set_nvram`] takes
pub const NVRAM_BYTES: u32 = 2 * nvram::BANK as u32;
const MAX_RAM: u32 = 0x8000_0000;

/// No device can be there: the ROM is.
const NOWHERE: u32 = u32::MAX;

const PCI_MEMORY_END: u32 = 0xf000_0000;
/// Space for a boot ROM, which ends with ours
const ROM_SPACE: u32 = 0xff00_0000;
/// I/O ports of the AGP bus
const AGP_PORTS: u32 = 0xf000_0000;
/// I/O ports of the second bus
const SLOT_PORTS: u32 = 0xf200_0000;
const CONFIG_ADDRESS: u32 = 0x80_0000;
const CONFIG_DATA: u32 = 0xc0_0000;

/// Where OpenBIOS expects the firmware configuration device. A real Mac has
/// nothing here.
const FIRMWARE_CONFIG: u32 = 0xf000_0510;
/// The key that starts a Mac from the disc, in the keyboard page of the usage
/// tables
const KEY_C: u8 = 0x06;

/// Slot of KeyLargo on the second bus.
const MAC_IO_SLOT: u32 = 23;
/// Slot of the graphics card, on the same bus
const DISPLAY_SLOT: u32 = 16;
const USB_SLOT: u32 = 13;
/// Slot of the USB controller for devices of the computer. OpenBIOS gives it the
/// interrupt that KeyLargo's other controller really has.
const HANDED_SLOT: u32 = 12;
/// Slot of the network card. A real one is on the internal bus, but OpenBIOS
/// looks for devices only on the second.
const NETWORK_SLOT: u32 = 15;
/// Slot of the Radeon on the AGP bus
const AGP_SLOT: u32 = 16;

/// Something the guest did that is not implemented, or that the board cannot do
/// by itself. Each is reported once.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Event {
    /// Nothing is at this address. Where cards or RAM could be, only the page is
    /// reported and the address reads as zero. Elsewhere the processor gets a
    /// machine check.
    Unmapped { address: u32, write: bool },
    /// The device there exists but this register does not. It reads as zero.
    UnknownRegister { address: u32, write: bool },
    /// An item of the firmware configuration device that has no contents.
    UnknownFirmwareItem { key: u16 },
    /// A command of the power management unit
    UnknownPowerCommand { command: u8 },
    /// A command that a drive refused
    UnknownDriveCommand { command: u8 },
    /// A packet command that a disc drive refused
    UnknownDiscCommand { command: u8 },
    /// The Radeon did something else than the real one.
    Graphics(CardProblem),
    /// The settings memory has another script than ours, or scripts are off. So
    /// the firmware does not learn about the sound chip and the Radeon, and the
    /// system does not find them.
    StartScriptNotUsed,
    /// The host could not read or write the image of a drive.
    ImageFailure,
    /// The guest got no answer from a hard disk for a long time, or gave up.
    DiskWaits(DiskWait),
    /// The guest switched the machine off.
    PowerOff,
    /// The guest wants the machine to start again.
    Restart,
}

impl Event {
    fn save(&self, to: &mut Writer) {
        let (kind, value, write) = match *self {
            Self::Unmapped { address, write } => (0, address, write),
            Self::UnknownRegister { address, write } => (1, address, write),
            Self::UnknownFirmwareItem { key } => (2, key.into(), false),
            Self::UnknownPowerCommand { command } => (3, command.into(), false),
            Self::UnknownDriveCommand { command } => (4, command.into(), false),
            Self::UnknownDiscCommand { command } => (5, command.into(), false),
            Self::ImageFailure => (6, 0, false),
            Self::PowerOff => (7, 0, false),
            Self::Restart => (8, 0, false),
            Self::Graphics(problem) => {
                let (kind, number, write) = problem.to_numbers();
                (9, u32::from(kind) << 16 | u32::from(number), write)
            }
            Self::StartScriptNotUsed => (10, 0, false),
            Self::DiskWaits(_) => (11, 0, false),
        };
        to.u8(kind);
        to.u32(value);
        to.bool(write);
        if let Self::DiskWaits(wait) = self {
            wait.save(to);
        }
    }

    fn restore(from: &mut Reader) -> Result<Self, StateError> {
        let (kind, value, write) = (from.u8()?, from.u32()?, from.bool()?);
        Ok(match kind {
            0 => Self::Unmapped {
                address: value,
                write,
            },
            1 => Self::UnknownRegister {
                address: value,
                write,
            },
            2 => Self::UnknownFirmwareItem { key: value as u16 },
            3 => Self::UnknownPowerCommand {
                command: value as u8,
            },
            4 => Self::UnknownDriveCommand {
                command: value as u8,
            },
            5 => Self::UnknownDiscCommand {
                command: value as u8,
            },
            6 => Self::ImageFailure,
            7 => Self::PowerOff,
            8 => Self::Restart,
            9 if value >> 24 == 0 => {
                let problem = CardProblem::from_numbers((value >> 16) as u8, value as u16, write);
                Self::Graphics(problem.ok_or_else(|| from.invalid("event"))?)
            }
            10 => Self::StartScriptNotUsed,
            11 => Self::DiskWaits(DiskWait::restore(from)?),
            _ => return Err(from.invalid("event")),
        })
    }
}

#[derive(Default)]
struct Events {
    seen: BTreeSet<Event>,
    new: Vec<Event>,
}

/// A guest that runs wild could otherwise fill the memory of the host.
const MAX_EVENTS: usize = 10_000;

/// Of the saved state: 1 and 2 had no network card, 3 no sound chip.
const BOARD_VERSION: u16 = 4;

/// Later times are refused, so that calculations with them cannot overflow.
const LATEST: u64 = u64::MAX / 4;

/// The devices, whose registers are accessed one processor at a time.
struct Devices {
    /// AGP, slots, internal
    bridges: [HostBridge; 3],
    mac_io: MacIo,
    uni_north: UniNorth,
    display: Display,
    /// The Radeon, which is then there instead of `display`
    radeon: Option<Box<Graphics>>,
    usb: usb::Controller,
    /// For devices that belong to the computer
    handed: Option<Box<usb::Controller<HandedPorts>>>,
    gmac: Gmac,
    firmware_config: FirmwareConfig,
}

impl Devices {
    /// Somebody pressed something.
    fn wake(&mut self) {
        if self.uni_north.sleeps() {
            self.mac_io.pmu.wake();
        }
    }
}

pub struct Board {
    ram: Ram,
    ram_bytes: u32,
    rom: Ram,
    /// The settings memory in the ROM
    nvram: Mutex<Nvram>,
    /// Memory of the graphics card, which is accessed without a lock. The Radeon
    /// also has it.
    picture: Arc<Ram>,
    /// Where the guest put the area with it, or `NOWHERE`
    picture_start: AtomicU32,
    picture_bytes: u32,
    /// The size of the area. A Radeon has two views of its memory there.
    picture_area_bytes: u32,
    handed_out: Arc<HandedOut>,
    /// The pages of it that may be accessed. None if the area always shows the
    /// memory as it is: that of the Radeon can exchange bytes, and hide that
    /// pictures are tiled, and others can have newer pixels.
    permits: Option<Arc<Permits>>,
    devices: Mutex<Devices>,
    /// Processors whose interrupt input is asserted, one bit each
    interrupts: AtomicU32,
    /// Ticks of the time base since the start
    now: AtomicU64,
    /// When a device has something to do next
    deadline: AtomicU64,
    events: Mutex<Events>,
    has_events: AtomicBool,
    /// Whether there is a second processor, and what the one of this turn has to
    /// tell the other
    has_second: AtomicBool,
    notices: Mutex<Notices>,
    /// Processors whose reset line was pulled, one bit each
    resets: AtomicU32,
    /// Whether the time of the processors goes on
    time_base_runs: AtomicBool,
    /// A thread of a drive has finished something.
    drive_finished: Arc<Finished>,
    /// What the processors share if each has a thread
    company: OnceLock<Company>,
}

/// The pages of the graphics card's memory that processors may still use directly
#[derive(Default)]
struct HandedOut {
    /// How often they had to forget them: because the area moved, the Radeon shows
    /// its memory in another way, or it needs pages for itself
    version: AtomicU32,
    /// Offsets of those of a Radeon in the area, and whether they are for writes
    #[cfg(debug_assertions)]
    pages: Mutex<BTreeSet<(u32, bool)>>,
}

impl HandedOut {
    /// Nobody runs, and all look at the version before they go on.
    fn forget(&self) {
        self.version.fetch_add(1, Ordering::Relaxed);
        #[cfg(debug_assertions)]
        lock(&self.pages).clear();
    }
}

/// Who else may run while somebody is at the devices. Every access asks this, so
/// the compiler makes a version of that code for [`Nobody`], without the others.
trait Others {
    fn company(&self) -> Option<&Company>;
}

/// There is one processor, two take turns, or those with threads stand.
struct Nobody;

impl Others for Nobody {
    #[inline(always)]
    fn company(&self) -> Option<&Company> {
        None
    }
}

/// For everybody who does not know that
impl Others for OnceLock<Company> {
    #[inline(always)]
    fn company(&self) -> Option<&Company> {
        self.get()
    }
}

/// No code panics while it holds one of these locks in a way that would leave
/// the contents unusable.
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Whether a card could be there: in PCI memory, or among the I/O ports of one
/// of the three buses
fn is_pci(address: u32) -> bool {
    let is_port =
        matches!(address >> 24, 0xf0 | 0xf2 | 0xf4) && address & 0xff_ffff < CONFIG_ADDRESS;
    (MAX_RAM..PCI_MEMORY_END).contains(&address) || is_port
}

/// Free slots for RAM, and the space before the ROM
fn is_empty(address: u32) -> bool {
    !(MAX_RAM..ROM_SPACE).contains(&address)
}

fn is_nvram(address: u32) -> bool {
    (NVRAM_BASE..NVRAM_BASE + NVRAM_BYTES).contains(&address)
}

/// The PCI buses and what is connected to them. `card_rom` is the size of the
/// Radeon's ROM, if that is the graphics card.
fn bridges(card: Option<&CardRom>) -> [HostBridge; 3] {
    // Apple's identifiers for UniNorth 1.5 and KeyLargo
    let mut bridges = [0x0020, 0x001f, 0x001e].map(HostBridge::new);
    bridges[1].insert(MAC_IO_SLOT, PciFunction::mac_io());
    if let Some(rom) = card {
        bridges[0].use_agp();
        bridges[0].insert(AGP_SLOT, PciFunction::radeon(rom.chip(), rom.bytes()));
    } else {
        bridges[1].insert(DISPLAY_SLOT, PciFunction::display());
    }
    bridges[1].insert(USB_SLOT, PciFunction::usb());
    bridges[1].insert(NETWORK_SLOT, PciFunction::gmac());
    bridges
}

/// What an access to a device came to.
pub(crate) enum Outcome {
    Done,
    UnknownRegister,
    UnknownFirmwareItem(u16),
    Unmapped,
}

impl Outcome {
    fn of_register(known: bool) -> Self {
        if known {
            Self::Done
        } else {
            Self::UnknownRegister
        }
    }
}

/// One access to device registers. Bytes are in the order of their addresses,
/// so that each device can apply its own byte order.
pub(crate) enum Access<'a> {
    Read(&'a mut [u8]),
    Write(&'a [u8]),
}

impl Access<'_> {
    /// The same access for a function that takes it by value
    pub fn reborrow(&mut self) -> Access<'_> {
        match self {
            Access::Read(data) => Access::Read(data),
            Access::Write(data) => Access::Write(data),
        }
    }

    pub fn len(&self) -> usize {
        match self {
            Access::Read(data) => data.len(),
            Access::Write(data) => data.len(),
        }
    }
}

impl Board {
    /// # Panics
    /// If there is no RAM or more than 2 GB.
    pub fn new(ram_bytes: u32) -> Self {
        Self::with_card(ram_bytes, None)
    }

    /// A board with the Radeon of this ROM instead of the simple graphics card
    ///
    /// # Panics
    /// If there is no RAM or more than 2 GB.
    pub fn with_radeon(ram_bytes: u32, rom: CardRom) -> Self {
        Self::with_card(ram_bytes, Some(rom))
    }

    fn with_card(ram_bytes: u32, card: Option<CardRom>) -> Self {
        assert!(0 < ram_bytes && ram_bytes <= MAX_RAM, "impossible RAM size");
        let (picture_bytes, picture_area_bytes) = match &card {
            Some(rom) => (rom.chip().memory_bytes(), MEMORY_AREA_BYTES),
            None => (display::MEMORY_BYTES, display::MEMORY_BYTES),
        };
        let picture = Arc::new(Ram::new(picture_bytes as usize));
        let mut firmware_config = FirmwareConfig::new(ram_bytes);
        // What the firmware does not know about devices, a part for each
        let mut scripts = vec![
            joined_lines(include_str!("nodes.fs")),
            joined_lines(include_str!("uninorth.fs")),
            joined_lines(include_str!("screamer.fs")),
            joined_lines(include_str!("usb.fs")),
        ];
        scripts.extend(card.as_ref().and_then(CardRom::start_script));
        firmware_config.set_start_script(&scripts);
        let bridges = bridges(card.as_ref());
        let radeon = card.map(|rom| Box::new(Graphics::new(rom, picture.clone())));
        let permits = radeon.as_ref().map(|card| card.permits().clone());
        let devices = Devices {
            bridges,
            mac_io: MacIo::default(),
            uni_north: UniNorth::default(),
            display: Display::default(),
            radeon,
            usb: usb::Controller::<usb::Own>::default(),
            handed: None,
            gmac: Gmac::default(),
            firmware_config,
        };
        let board = Self {
            ram: Ram::new(ram_bytes as usize),
            ram_bytes,
            rom: Ram::new(ROM_BYTES as usize),
            nvram: Mutex::new(Nvram::new()),
            picture,
            picture_start: AtomicU32::new(NOWHERE),
            picture_bytes,
            picture_area_bytes,
            permits,
            handed_out: Arc::default(),
            devices: Mutex::new(devices),
            interrupts: AtomicU32::new(0),
            now: AtomicU64::new(0),
            deadline: AtomicU64::new(u64::MAX),
            events: Mutex::default(),
            has_events: AtomicBool::new(false),
            has_second: AtomicBool::new(false),
            notices: Mutex::default(),
            resets: AtomicU32::new(0),
            time_base_runs: AtomicBool::new(true),
            drive_finished: Arc::default(),
            company: OnceLock::new(),
        };
        board.set_nvram(nvram::formatted());
        board.set_boot_arguments("");
        board
    }

    /// Changes the arguments for the operating system in the settings memory.
    /// Returns false if they are too long. To be called before the machine
    /// starts.
    pub fn set_boot_arguments(&self, arguments: &str) -> bool {
        let contents = nvram::with_setting(lock(&self.nvram).contents(), "boot-args", arguments);
        let fits = contents.is_some();
        if let Some(contents) = contents {
            self.load_nvram(contents);
        }
        fits
    }

    /// Replaces the settings memory with what an earlier machine left there.
    /// Returns false if that is damaged.
    pub fn set_nvram(&self, mut contents: Vec<u8>) -> bool {
        let usable = contents.len() == NVRAM_BYTES as usize && nvram::prepare(&mut contents);
        if usable {
            let is_used = nvram::runs_start_script(&contents);
            let is_chosen = !nvram::names_no_drive(&contents);
            self.load_nvram(contents);
            let mut devices = lock(&self.devices);
            devices.firmware_config.set_drive_is_chosen(is_chosen);
            let has_script = devices.firmware_config.has_start_script();
            drop(devices);
            if !is_used && has_script {
                self.report(Event::StartScriptNotUsed);
            }
        }
        usable
    }

    /// The settings memory, if the guest changed it since the last call and is
    /// not in the middle of that
    pub fn take_changed_nvram(&self) -> Option<Vec<u8>> {
        let mut nvram = lock(&self.nvram);
        nvram.take_changed().then(|| nvram.contents().to_vec())
    }

    /// The settings memory as it is now, perhaps in the middle of a change
    pub fn nvram(&self) -> Vec<u8> {
        lock(&self.nvram).contents().to_vec()
    }

    fn load_nvram(&self, contents: Vec<u8>) {
        lock(&self.nvram).load(&self.rom, NVRAM_BASE - ROM_BASE, contents);
    }

    /// Puts all devices into the state they have after power-on. RAM, drives,
    /// the clock and the settings memory keep their contents.
    pub(crate) fn restart(&self) {
        let mut devices = lock(&self.devices);
        devices.bridges = bridges(devices.radeon.as_ref().map(|card| card.rom()));
        if let Some(card) = &mut devices.radeon {
            card.restart();
        }
        devices.mac_io.restart();
        devices.uni_north = UniNorth::default();
        devices.display = Display::default();
        devices.usb.restart();
        if let Some(handed) = &mut devices.handed {
            handed.restart();
            devices.bridges[1].insert(HANDED_SLOT, PciFunction::usb());
        }
        devices.firmware_config.set_this_start_from_disc(false);
        devices.gmac.restart();
        self.picture_start.store(NOWHERE, Ordering::Relaxed);
        self.handed_out.forget();
        self.update_interrupts(&mut devices, &self.company);
        drop(devices);
        let contents = lock(&self.nvram).contents().to_vec();
        if !self.set_nvram(contents) {
            self.set_nvram(nvram::formatted());
        }
        // The next time is news again.
        let mut events = lock(&self.events);
        for event in [Event::Restart, Event::PowerOff] {
            events.seen.remove(&event);
        }
    }

    /// Lets the firmware use the screen instead of the first serial port. To be
    /// called before the machine starts.
    ///
    /// With a Radeon it stays at the serial port: OpenBIOS lacks words that the
    /// driver in the card's ROM needs for text, and stops. The screen is empty
    /// until the guest's own driver starts.
    pub fn use_screen(&self) {
        let mut devices = lock(&self.devices);
        if devices.radeon.is_none() {
            devices.firmware_config.use_screen();
        }
    }

    /// Copies bytes to RAM or ROM before the machine starts.
    pub(crate) fn load(&self, address: u32, bytes: &[u8]) -> Result<(), BusError> {
        if address >= ROM_BASE {
            let result = self.rom.load(address - ROM_BASE, bytes);
            // The contents of a whole ROM include old settings.
            lock(&self.nvram).show(&self.rom, NVRAM_BASE - ROM_BASE);
            result
        } else {
            self.ram.load(address, bytes)
        }
    }

    /// Connects a drive before the machine starts. There are two buses with two
    /// positions each, numbered from 0. Fails if the image cannot be read. A new
    /// machine starts from a disc if it has one.
    ///
    /// # Panics
    /// If there is no such bus or position.
    pub fn connect(&self, bus: usize, position: usize, drive: Drive) -> io::Result<()> {
        let mut devices = lock(&self.devices);
        if matches!(drive, Drive::Disc(_)) {
            devices.firmware_config.start_from_disc(true);
        }
        devices.mac_io.drives[bus].0.connect(position, drive)
    }

    /// Puts another disc into a drive, or takes it out, while the machine is on
    /// or off. Returns false if the guest has locked the drive. The next start
    /// is from the disc, as with [`Self::connect`].
    pub fn change_disc(&self, bus: usize, position: usize, drive: Drive) -> io::Result<bool> {
        let mut devices = lock(&self.devices);
        // What the guest reads from the old disc comes first.
        devices.mac_io.check_drives(&self.memory(), true);
        self.report_drives(&mut devices);
        self.update_interrupts(&mut devices, &self.company);
        let has_disc = matches!(drive, Drive::Disc(_));
        let bus = &mut devices.mac_io.drives[bus].0;
        let is_changed = bus.change_disc(position, drive)?;
        if is_changed {
            devices.firmware_config.start_from_disc(has_disc);
        }
        Ok(is_changed)
    }

    /// Lets the machine start from the disc, even if the settings memory names
    /// another drive, for example because a system was installed. That stays there,
    /// and it counts again after a restart. To be called before the machine starts.
    /// Holding the C key has the same effect.
    pub fn start_from_disc(&self) {
        let mut devices = lock(&self.devices);
        devices.firmware_config.set_this_start_from_disc(true);
    }

    /// Connects the network card before the machine starts. Until then it has no
    /// cable.
    pub fn connect_network(&self, network: Box<dyn Network>) {
        lock(&self.devices).gmac.connect(network);
    }

    /// Gives the network card its address, before the machine starts. Returns
    /// false if it is one that no card can have.
    pub fn set_mac_address(&self, address: MacAddress) -> bool {
        let possible = address[0] & 1 == 0 && address != [0; 6];
        if possible {
            lock(&self.devices).gmac.set_address(address);
        }
        possible
    }

    /// Lets what the guest plays be heard. To be called before the machine starts.
    pub fn connect_speaker(&self, speaker: Box<dyn Speaker>) {
        lock(&self.devices).mac_io.sound.connect(speaker);
    }

    /// Bytes the guest sent to a serial port since the last call.
    pub fn take_serial_output(&self, port: Port) -> Vec<u8> {
        lock(&self.devices).mac_io.serial.take_output(port)
    }

    /// Queues bytes for the guest to receive.
    pub fn send_serial_input(&self, port: Port, bytes: &[u8]) {
        let mut devices = lock(&self.devices);
        devices.mac_io.serial.receive(port, bytes);
        self.update_interrupts(&mut devices, &self.company);
    }

    /// To be called after every change to a device, before it is unlocked.
    fn update_interrupts(&self, devices: &mut Devices, others: &impl Others) {
        let resets = devices.mac_io.take_resets();
        if resets != 0 {
            self.resets.fetch_or(resets, Ordering::Release);
        }
        let run = devices.mac_io.time_base_runs();
        let has_new_time = run != self.time_base_runs();
        if has_new_time {
            self.while_nobody_runs(others, || {
                self.time_base_runs.store(run, Ordering::Relaxed);
                if let Some(company) = others.company() {
                    company.time.let_time_bases_run(run);
                }
            });
        }
        let card = devices.radeon.as_ref();
        let graphics = card.is_some_and(|card| card.interrupt());
        let handed = devices.handed.as_ref();
        let usb = [
            devices.usb.interrupt(),
            handed.is_some_and(|handed| handed.interrupt()),
        ];
        let network = devices.gmac.interrupt();
        let requests = devices.mac_io.interrupt_requests(usb, network, graphics);
        // Who sees the interrupt also sees what the device wrote before.
        self.interrupts.store(requests, Ordering::Release);
        let deadlines = [
            devices.mac_io.deadline(),
            devices.usb.deadline(),
            devices.handed.as_ref().and_then(|handed| handed.deadline()),
            devices.gmac.deadline(),
            devices.radeon.as_ref().and_then(|card| card.deadline()),
        ];
        let deadline = deadlines.into_iter().flatten().min().unwrap_or(u64::MAX);
        let company = others.company();
        let is_earlier = company.is_some() && deadline < self.deadline();
        self.deadline.store(deadline, Ordering::Relaxed);
        if let Some(company) = company {
            let all = if has_new_time { u32::MAX } else { 0 };
            // The first one takes care of the devices.
            company.wake(requests | resets | u32::from(is_earlier) | all);
        }
    }

    /// Changes what processors use without asking. The caller holds the lock of
    /// the devices.
    fn while_nobody_runs(&self, others: &impl Others, change: impl FnOnce()) {
        match others.company() {
            Some(company) => company.meeting.halt(change),
            None => change(),
        }
    }

    /// Lets each processor have a thread from now on.
    ///
    /// # Panics
    /// If they have them already.
    pub(crate) fn use_company(&self, company: Company) {
        self.drive_finished.use_meeting(company.meeting.clone());
        if let Some(permits) = &self.permits {
            let (meeting, handed_out) = (company.meeting.clone(), self.handed_out.clone());
            permits.set_halt(Box::new(move |change| {
                meeting.halt(|| {
                    change();
                    handed_out.forget();
                });
            }));
        }
        let is_new = self.company.set(company).is_ok();
        assert!(is_new, "one thread for each processor is enough");
    }

    pub(crate) fn company(&self) -> Option<&Company> {
        self.company.get()
    }

    pub(crate) fn has_radeon(&self) -> bool {
        lock(&self.devices).radeon.is_some()
    }

    /// Tells the devices the time, in ticks of the time base since the start.
    /// Processors with threads stand.
    pub(crate) fn set_time(&self, now: u64) {
        debug_assert!(self.nobody_runs());
        self.now.store(now, Ordering::Relaxed);
        if now >= self.deadline() {
            self.update_devices(&Nobody);
        }
    }

    /// Whether no thread of a processor may be at work
    fn nobody_runs(&self) -> bool {
        let company = self.company.get();
        company.is_none_or(|company| company.meeting.is_over())
    }

    /// Lets the devices do what is due.
    fn update_devices(&self, others: &impl Others) {
        let mut devices = lock(&self.devices);
        let now = self.time_of_devices(others);
        devices.mac_io.update(now, &self.memory());
        devices.update_usb(now, &self.memory());
        devices.gmac.update(now, &self.memory());
        devices.update_radeon(now, &self.memory());
        self.report_card(&mut devices);
        self.update_interrupts(&mut devices, others);
        self.place_picture(&mut devices, others);
    }

    /// The time for the devices. The caller holds their lock, so it never goes
    /// back for them, even if both processors come at the same time.
    fn time_of_devices(&self, others: &impl Others) -> u64 {
        if let Some(company) = others.company()
            && company.time.passes()
        {
            self.now.fetch_max(company.time.now(), Ordering::Relaxed);
        }
        self.now()
    }

    /// Whether [`do_work`](Self::do_work) has something to do at this time. For
    /// processors with threads
    pub(crate) fn has_work(&self, now: u64) -> bool {
        now >= self.deadline() || self.drive_finished.is_set()
    }

    /// Lets the devices and the drives go on. The processor that calls this
    /// stands.
    pub(crate) fn do_work(&self) {
        self.update_devices(&self.company);
        self.check_drives();
    }

    /// Sets the machine's clock to seconds since the start of 1904.
    pub fn set_clock(&self, time: u32) {
        lock(&self.devices).mac_io.pmu.set_clock(time);
    }

    /// Lets the machine's clock go on by some seconds in which the machine did
    /// not run.
    pub fn advance_clock(&self, seconds: u32) {
        lock(&self.devices).mac_io.pmu.advance_clock(seconds);
    }

    /// When a device has something to do next
    pub(crate) fn deadline(&self) -> u64 {
        self.deadline.load(Ordering::Relaxed)
    }

    pub(crate) fn interrupts(&self, cpu: u32) -> bool {
        self.interrupts.load(Ordering::Acquire) >> cpu & 1 != 0
    }

    /// The interrupts that processors see, one bit each, and those that a new
    /// search finds at the same moment
    #[cfg(test)]
    pub(crate) fn seen_and_found_interrupts(&self) -> [u32; 2] {
        let devices = lock(&self.devices);
        let seen = self.interrupts.load(Ordering::Relaxed);
        [seen, devices.mac_io.find_requests()]
    }

    /// Tells the devices and the firmware that there are two processors. To be
    /// called before the machine starts.
    pub(crate) fn add_processor(&self) {
        self.has_second.store(true, Ordering::Relaxed);
        let mut devices = lock(&self.devices);
        devices.mac_io.add_processor();
        let script = joined_lines(include_str!("processor.fs"));
        devices.firmware_config.add_start_script(&script);
    }

    /// What the processor of this turn has to tell the other
    pub(crate) fn take_notices(&self) -> Notices {
        mem::take(&mut lock(&self.notices))
    }

    pub(crate) fn has_resets(&self) -> bool {
        self.resets() != 0
    }

    pub(crate) fn resets(&self) -> u32 {
        self.resets.load(Ordering::Acquire)
    }

    pub(crate) fn set_resets(&self, processors: u32) {
        self.resets.store(processors, Ordering::Relaxed);
    }

    /// Processors whose reset line was pulled since the last call, one bit each.
    /// The second one waits for that since power-on. There are none in a machine
    /// with one.
    pub(crate) fn take_resets(&self) -> u32 {
        self.resets.swap(0, Ordering::Relaxed)
    }

    /// Whether the time bases and the decrementers of the processors count. The
    /// guest stops them for a moment to make them equal. The time of the devices
    /// goes on.
    pub(crate) fn time_base_runs(&self) -> bool {
        self.time_base_runs.load(Ordering::Relaxed)
    }

    /// Whether the reset line of this processor was pulled since the last call
    pub(crate) fn take_reset(&self, processor: usize) -> bool {
        let bit = 1 << processor;
        self.resets() & bit != 0 && self.resets.fetch_and(!bit, Ordering::Relaxed) & bit != 0
    }

    pub(crate) fn has_events(&self) -> bool {
        self.has_events.load(Ordering::Relaxed)
    }

    pub(crate) fn take_events(&self) -> Vec<Event> {
        let mut events = lock(&self.events);
        self.has_events.store(false, Ordering::Relaxed);
        mem::take(&mut events.new)
    }

    fn report(&self, event: Event) {
        let mut events = lock(&self.events);
        if events.seen.len() < MAX_EVENTS && events.seen.insert(event) {
            events.new.push(event);
            self.has_events.store(true, Ordering::Relaxed);
        }
    }

    pub(crate) fn use_drive_threads(&self) -> io::Result<()> {
        lock(&self.devices)
            .mac_io
            .use_drive_threads(&self.drive_finished)
    }

    pub(crate) fn wait_for_drives(&self, time: Duration) -> bool {
        if time.is_zero() || !lock(&self.devices).mac_io.drives_are_busy() {
            return false;
        }
        self.drive_finished.wait(time);
        true
    }

    pub(crate) fn drives_are_working(&self) -> bool {
        lock(&self.devices).mac_io.drives_are_working()
    }

    /// Lets the guest see what the drives have finished since the last time.
    pub(crate) fn check_drives(&self) {
        if self.drive_finished.take() {
            let mut devices = lock(&self.devices);
            devices.mac_io.check_drives(&self.memory(), false);
            self.report_drives(&mut devices);
            self.update_interrupts(&mut devices, &self.company);
        }
    }

    fn report_drives(&self, devices: &mut Devices) {
        while let Some(problem) = devices.mac_io.take_drive_problem() {
            self.report(match problem {
                Problem::UnknownCommand(command) => Event::UnknownDriveCommand { command },
                Problem::UnknownPacket(command) => Event::UnknownDiscCommand { command },
                Problem::Image => Event::ImageFailure,
            });
        }
    }

    /// Reports if the guest waits too long for a disk. To be called again and
    /// again, but not at every access: nothing here is urgent.
    pub(crate) fn watch_disks(&self) {
        let mut devices = lock(&self.devices);
        devices.mac_io.watch_disks(self.now(), &self.memory());
        for wait in devices.mac_io.take_waits() {
            let processors = match self.company.get() {
                Some(_) => Processors::Threads,
                None if self.has_second.load(Ordering::Relaxed) => Processors::Turns,
                None => Processors::One,
            };
            self.report(Event::DiskWaits(DiskWait {
                processors,
                has_news: self.drive_finished.is_set(),
                ..wait
            }));
        }
    }

    fn report_card(&self, devices: &mut Devices) {
        if let Some(card) = &mut devices.radeon {
            for problem in card.take_problems() {
                self.report(Event::Graphics(problem));
            }
        }
    }

    /// Lets the Radeon draw, if there is one. Without a painter, what the guest
    /// draws with the 3D part stays invisible.
    pub fn set_painter(&self, painter: Box<dyn Painter>) {
        if let Some(card) = &mut lock(&self.devices).radeon {
            card.set_painter(painter);
        }
    }

    /// Puts all pictures into the memory of the graphics card.
    pub(crate) fn settle_graphics(&self) {
        if let Some(card) = &mut lock(&self.devices).radeon {
            card.settle();
        }
    }

    /// Writes down from now on what the Radeon is told to draw, if there is one.
    pub fn start_graphics_recording(&self) {
        if let Some(card) = &mut lock(&self.devices).radeon {
            card.start_recording();
        }
    }

    pub fn take_graphics_recording(&self) -> Option<vblub_radeon::recording::Recording> {
        lock(&self.devices).radeon.as_mut()?.take_recording()
    }

    /// Copies what is on the screen. Returns false if it is off.
    pub fn read_screen(&self, picture: &mut Picture) -> bool {
        let mut screen = WatchedScreen::default();
        if !self.watch_screen(&mut screen) {
            return false;
        }
        *picture = screen.picture;
        true
    }

    /// Brings a screen up to date that somebody watches. Returns whether it is
    /// different now. The machine only waits while what has changed is copied.
    pub fn watch_screen(&self, screen: &mut WatchedScreen) -> bool {
        let mut devices = lock(&self.devices);
        let agp = devices.bridges[0].agp_table();
        if let Some(card) = &mut devices.radeon {
            card.take(&mut screen.shot, &self.memory(), agp);
            drop(devices);
            let size = screen.shot.size().unwrap_or_default();
            let picture = &mut screen.picture;
            [picture.width, picture.height] = size.map(|length| length as usize);
            return screen.shot.finish(&mut picture.pixels);
        }
        if !devices.display.picture(&self.picture, &mut screen.next) {
            screen.next = Picture::default();
        }
        drop(devices);
        let is_new = screen.next != screen.picture;
        if is_new {
            std::mem::swap(&mut screen.next, &mut screen.picture);
        }
        is_new
    }

    /// Width and height of what is on the screen, or None if it is off
    pub fn screen_size(&self) -> Option<[usize; 2]> {
        let devices = lock(&self.devices);
        match &devices.radeon {
            Some(card) => card.size(),
            None => devices.display.size(),
        }
    }

    /// To be called after every change to a device, before it is unlocked.
    /// Translated code notices the change before its next instruction, because
    /// accesses to registers and the passing of time interrupt it.
    ///
    /// With threads, nobody runs while the area moves, or while the Radeon shows its
    /// memory in another way. The same is true of writes that somebody who watches
    /// the screen has to notice: they count from here on, when nobody is writing.
    ///
    /// Draws can not wait for that: the others have to forget their pages before the
    /// card reads or changes anything there. So
    /// [`reserve`](vblub_radeon::device::Memory::reserve) does the same for them, see
    /// [`use_company`](Self::use_company).
    fn place_picture(&self, devices: &mut Devices, others: &impl Others) {
        let start = devices.picture_start();
        let moved = self.picture_start.load(Ordering::Relaxed) != start;
        let card = devices.radeon.as_mut();
        let is_other = card.as_ref().is_some_and(|card| card.has_view_change());
        if is_other || moved {
            self.while_nobody_runs(others, || {
                if let Some(card) = card {
                    card.take_view_change();
                }
                self.picture_start.store(start, Ordering::Relaxed);
                self.handed_out.forget();
            });
        }
        #[cfg(debug_assertions)]
        self.check_handed_out(devices);
    }

    /// Moves the card's memory, as a processor does that writes to its base
    /// address register. Calls `locked` when it has the lock of the devices, and
    /// then `halted` when nobody runs any more.
    #[cfg(test)]
    pub(crate) fn move_picture(&self, to: u32, locked: impl FnOnce(), halted: impl FnOnce()) {
        let mut devices = lock(&self.devices);
        locked();
        for (address, value) in [
            (0xf280_0000, 1 << DISPLAY_SLOT | 0x10),
            (0xf2c0_0000, to),
            (0xf280_0000, 1 << DISPLAY_SLOT | 4),
            (0xf2c0_0000, 2u32),
        ] {
            let access = Access::Write(&value.to_le_bytes());
            devices.access(address, access, 0, &self.memory());
        }
        self.while_nobody_runs(&self.company, halted);
        self.place_picture(&mut devices, &self.company);
    }

    /// Does something while nobody else can access a device.
    #[cfg(test)]
    pub(crate) fn hold_devices<T>(&self, action: impl FnOnce() -> T) -> T {
        let _devices = lock(&self.devices);
        action()
    }

    /// Whether all pages of the graphics card's memory that the processor may
    /// still use directly are ones that it may use now
    #[cfg(debug_assertions)]
    fn check_handed_out(&self, devices: &Devices) {
        let Some(card) = &devices.radeon else { return };
        for &(offset, store) in lock(&self.handed_out.pages).iter() {
            let is_plain = card.plain_page(offset, store).is_some();
            assert!(is_plain, "page {offset:#x}, store: {store}");
        }
    }

    /// Offset in the area with the graphics card's memory, if the address is
    /// there
    fn picture_offset(&self, address: u32) -> Option<u32> {
        let offset = address.checked_sub(self.picture_start.load(Ordering::Relaxed))?;
        (offset < self.picture_area_bytes && address < PCI_MEMORY_END).then_some(offset)
    }

    /// The same if nothing changes what is accessed there
    fn plain_offset(&self, address: u32) -> Option<u32> {
        self.picture_offset(address)
            .filter(|_| self.permits.is_none())
    }

    fn memory(&self) -> Memory<'_> {
        Memory {
            ram: &self.ram,
            bytes: self.ram_bytes,
        }
    }

    /// Presses and releases keys.
    pub fn use_keyboard(&self, action: impl FnOnce(&mut Keyboard)) {
        let mut devices = lock(&self.devices);
        let keyboard = devices.usb.keyboard();
        action(keyboard);
        if keyboard.is_pressed() {
            devices.wake();
        }
    }

    /// Moves the pointer and presses its buttons.
    pub fn use_pointer(&self, action: impl FnOnce(&mut Pointer)) {
        let mut devices = lock(&self.devices);
        let pointer = devices.usb.pointer();
        action(pointer);
        // A movement alone would wake it whenever the pointer crosses the
        // window of the machine.
        if pointer.is_pressed() {
            devices.wake();
        }
    }

    /// Plugs a gamepad into the machine, which must not have started.
    pub fn add_gamepad(&self) {
        lock(&self.devices).usb.add_gamepad();
    }

    /// Returns false if there is no gamepad.
    pub fn use_gamepad(&self, action: impl FnOnce(&mut Gamepad)) -> bool {
        let mut devices = lock(&self.devices);
        let Some(gamepad) = devices.usb.gamepad() else {
            return false;
        };
        action(gamepad);
        if gamepad.is_pressed() {
            devices.wake();
        }
        true
    }

    /// Gives the machine a second USB controller, for devices of the computer. It
    /// must not have started.
    pub fn add_usb_ports(&self) {
        let mut devices = lock(&self.devices);
        devices.handed = Some(Box::default());
        devices.bridges[1].insert(HANDED_SLOT, PciFunction::usb());
        let script = joined_lines(include_str!("usb-devices.fs"));
        devices.firmware_config.add_start_script(&script);
    }

    /// Plugs in a device of the computer. Returns its port, or none if there is
    /// no free one.
    pub fn plug_in(&self, device: Handed) -> Option<usize> {
        let mut devices = lock(&self.devices);
        let handed = devices.handed.as_mut()?;
        let port = (0..HandedPorts::PORTS).find(|port| handed.is_free(*port))?;
        handed.plug(port, Some(device));
        self.update_interrupts(&mut devices, &self.company);
        Some(port)
    }

    /// Pulls out what `plug_in` put into this port.
    pub fn pull_out(&self, port: usize) {
        let mut devices = lock(&self.devices);
        if let Some(handed) = &mut devices.handed
            && port < HandedPorts::PORTS
        {
            handed.plug(port, None);
        }
        self.update_interrupts(&mut devices, &self.company);
    }

    /// Whether the machine was asleep and has to go on now. Returns the address
    /// at which the firmware lets the system continue: the system left it in
    /// this place in RAM, as Darwin's MacRISC2CPU does.
    pub(crate) fn take_wake(&self) -> Option<u32> {
        const CONTINUE_AT: u32 = 0x80;
        let mut devices = lock(&self.devices);
        if !devices.uni_north.sleeps() || !devices.mac_io.pmu.take_wake() {
            return None;
        }
        devices.uni_north.wake();
        drop(devices);
        self.read_u32(CONTINUE_AT).ok()
    }

    fn is_ram(&self, address: u32) -> bool {
        address < self.ram_bytes
    }

    /// Whether devices, or the card's memory, can come to this address or leave it
    pub(crate) fn can_change(&self, address: u32) -> bool {
        !self.is_ram(address) && address < ROM_BASE
    }

    /// Whether an access to this address takes the lock of the devices
    pub(crate) fn is_device(&self, address: u32) -> bool {
        self.can_change(address) && self.plain_offset(address).is_none()
    }

    /// An access by a processor for which nobody waits any more. Until it has the
    /// lock of the devices, others can change what is at the address.
    pub(crate) fn access_what_is_there(
        &self,
        address: u32,
        access: Access,
    ) -> Result<(), BusError> {
        if is_empty(address) {
            self.report_empty(address, matches!(access, Access::Write(_)));
            return Ok(());
        }
        let devices = lock(&self.devices);
        match (self.plain_offset(address), access) {
            (None, access) => self.access_locked(devices, address, access, &self.company),
            (Some(offset), Access::Read(data)) => self.picture.copy_to(offset, data),
            (Some(offset), Access::Write(data)) => self.picture.load(offset, data),
        }
    }

    /// Notes an access to free slots for RAM, to PCI memory or ports that belong
    /// to no card, or to the space before the ROM.
    ///
    /// These are no errors for the processor. Guess: they read as zero. Mac OS 9
    /// needs that: when OpenBIOS starts it, it closes a file that it never
    /// opened, and so uses whatever address it finds. Later the kernel of Mac OS
    /// stops at an error while it looks for cards in the way of the first Macs
    /// with slots, and the Finder crashes at one from port 20.
    fn report_empty(&self, address: u32, write: bool) {
        // Once for each page is enough.
        let address = address & !0xfff;
        self.report(Event::Unmapped { address, write });
    }

    /// Processors with threads use [`access_what_is_there`](Self::access_what_is_there)
    /// while they run.
    fn access_device(&self, address: u32, access: Access) -> Result<(), BusError> {
        debug_assert!(self.nobody_runs());
        if is_empty(address) {
            self.report_empty(address, matches!(access, Access::Write(_)));
            return Ok(());
        }
        self.access_locked(lock(&self.devices), address, access, &Nobody)
    }

    #[inline]
    fn access_locked(
        &self,
        mut devices: MutexGuard<Devices>,
        address: u32,
        access: Access,
        others: &impl Others,
    ) -> Result<(), BusError> {
        let write = matches!(access, Access::Write(_));
        // The card's memory changes nothing else.
        if let Some(card) = &mut devices.radeon
            && let Some(offset) = self.picture_offset(address)
        {
            card.access_memory(offset, access, &self.memory());
            return Ok(());
        }
        let now = self.time_of_devices(others);
        devices.mac_io.update(now, &self.memory());
        let memory = self.memory();
        devices.update_usb(now, &memory);
        devices.gmac.update(now, &memory);
        let outcome = devices.access(address, access, now, &memory);
        self.report_drives(&mut devices);
        for request in devices.mac_io.pmu.take_requests() {
            self.report(match request {
                Request::PowerOff => Event::PowerOff,
                Request::Restart => Event::Restart,
                Request::Unknown(command) => Event::UnknownPowerCommand { command },
            });
        }
        self.report_card(&mut devices);
        self.update_interrupts(&mut devices, others);
        self.place_picture(&mut devices, others);
        drop(devices);
        match outcome {
            Outcome::Done => {}
            Outcome::UnknownRegister => self.report(Event::UnknownRegister { address, write }),
            Outcome::UnknownFirmwareItem(key) => self.report(Event::UnknownFirmwareItem { key }),
            Outcome::Unmapped if is_pci(address) => self.report_empty(address, write),
            Outcome::Unmapped => {
                self.report(Event::Unmapped { address, write });
                return Err(BusError { address });
            }
        }
        Ok(())
    }

    fn read_device<const N: usize>(&self, address: u32) -> Result<[u8; N], BusError> {
        let mut data = [0; N];
        self.access_device(address, Access::Read(&mut data))?;
        Ok(data)
    }

    /// Everything but the contents of the [`memories`](Self::memories). The board
    /// is shared, so this is not `State`.
    pub(crate) fn save(&self, to: &mut Writer) {
        let Self {
            ram: _,
            ram_bytes,
            rom: _,
            nvram,
            picture: _,
            picture_bytes: _,
            picture_area_bytes: _,
            permits: _,
            // These follow from the state of the devices.
            picture_start: _,
            handed_out: _,
            interrupts: _,
            deadline: _,
            time_base_runs: _,
            devices,
            now,
            events,
            has_events: _,
            // Nothing is under way when a machine is saved.
            drive_finished: _,
            has_second: _,
            notices: _,
            resets: _,
            company: _,
        } = self;
        let devices = &*lock(devices);
        to.section("board", BOARD_VERSION, |to| {
            to.bool(devices.radeon.is_some());
            to.u32(*ram_bytes);
            to.u64(now.load(Ordering::Relaxed));
            let Devices {
                bridges,
                mac_io,
                uni_north,
                display,
                radeon,
                usb,
                handed,
                gmac,
                firmware_config,
            } = devices;
            bridges.iter().for_each(|bridge| bridge.save(to));
            mac_io.save(to);
            uni_north.save(to);
            match radeon {
                Some(card) => card.save(to),
                None => display.save(to),
            }
            usb.save(to);
            // The devices on the bus above tell whether it is there.
            if let Some(handed) = handed {
                handed.save(to);
            }
            gmac.save(to);
            firmware_config.save(to);
            lock(nvram).save(to);
            let Events { seen, new } = &*lock(events);
            to.count(seen.len());
            seen.iter().for_each(|event| event.save(to));
            to.count(new.len());
            new.iter().for_each(|event| event.save(to));
        });
    }

    /// The opposite of `save`. After an error, the board must not be used.
    pub(crate) fn restore(&self, from: &mut Reader) -> Result<(), StateError> {
        from.section("board", BOARD_VERSION, |from, version| {
            // Only trial versions of this program wrote these.
            from.check_same(version > 2, "network card")?;
            from.check_same(version == BOARD_VERSION, "sound chip")?;
            let mut devices = lock(&self.devices);
            let same_card = from.bool()? == devices.radeon.is_some();
            from.check_same(same_card, "graphics card")?;
            let ram_bytes = from.u32()?;
            from.check_same(ram_bytes == self.ram_bytes, "size of the RAM")?;
            let now = from.u64()?;
            from.check(now <= LATEST, "time")?;
            self.now.store(now, Ordering::Relaxed);

            for bridge in &mut devices.bridges {
                bridge.restore(from)?;
            }
            devices.mac_io.restore(from)?;
            devices.uni_north.restore(from)?;
            match &mut devices.radeon {
                Some(card) => card.restore(from)?,
                None => devices.display.restore(from)?,
            }
            devices.usb.restore(from)?;
            // It would run all frames since then at once.
            if let Some(handed) = &mut devices.handed {
                handed.restore(from)?;
            }
            let handed = devices.handed.as_ref();
            let handed = handed.and_then(|handed| handed.deadline());
            let mut frames = devices.usb.deadline().into_iter().chain(handed);
            let is_later = frames.all(|frame| frame > now);
            from.check(is_later, "time of the next USB frame")?;
            devices.gmac.restore(from)?;
            devices.firmware_config.restore(from)?;
            lock(&self.nvram).restore(from)?;

            let mut seen = BTreeSet::new();
            for _ in 0..from.count(MAX_EVENTS)? {
                let event = Event::restore(from)?;
                from.check(seen.last().is_none_or(|last| *last < event), "event")?;
                seen.insert(event);
            }
            let mut new = Vec::new();
            for _ in 0..from.count(MAX_EVENTS)? {
                new.push(Event::restore(from)?);
            }
            self.has_events.store(!new.is_empty(), Ordering::Relaxed);
            *lock(&self.events) = Events { seen, new };

            self.update_interrupts(&mut devices, &self.company);
            self.picture_start
                .store(devices.picture_start(), Ordering::Relaxed);
            self.handed_out.forget();
            Ok(())
        })
    }

    /// All plain memory with its size: what `save` leaves out
    pub(crate) fn memories(&self) -> [(&Ram, u32); 3] {
        [
            (&self.ram, self.ram_bytes),
            (&self.rom, ROM_BYTES),
            (&self.picture, self.picture_bytes),
        ]
    }

    /// Finishes what the drives are doing, and makes sure that the images have
    /// everything the guest wrote.
    pub(crate) fn flush_drives(&self) -> io::Result<()> {
        let mut devices = lock(&self.devices);
        devices.mac_io.check_drives(&self.memory(), true);
        self.report_drives(&mut devices);
        self.update_interrupts(&mut devices, &self.company);
        devices.mac_io.flush_drives()
    }

    pub(crate) fn now(&self) -> u64 {
        self.now.load(Ordering::Relaxed)
    }

    fn write_nvram(&self, address: u32, data: &[u8]) {
        let start = NVRAM_BASE - ROM_BASE;
        let at = (address - NVRAM_BASE) as usize;
        lock(&self.nvram).write(&self.rom, start, at, data);
    }

    fn write_device(&self, address: u32, data: &[u8]) -> Result<(), BusError> {
        if address >= ROM_BASE {
            // Writing to the ROM changes nothing.
            self.report(Event::UnknownRegister {
                address,
                write: true,
            });
            return Ok(());
        }
        self.access_device(address, Access::Write(data))
    }
}

impl Devices {
    fn picture_start(&self) -> u32 {
        let (bus, slot) = match self.radeon {
            Some(_) => (&self.bridges[0], AGP_SLOT),
            None => (&self.bridges[1], DISPLAY_SLOT),
        };
        bus.area_start(slot, 0).unwrap_or(NOWHERE)
    }

    fn update_usb(&mut self, now: u64, memory: &Memory) {
        self.usb.update(now, memory);
        if let Some(handed) = &mut self.handed {
            handed.update(now, memory);
        }
    }

    fn update_radeon(&mut self, now: u64, memory: &Memory) {
        let agp = self.bridges[0].agp_table();
        if let Some(card) = &mut self.radeon {
            card.update(now, memory, agp);
        }
    }

    /// Tells the card where the guest put it.
    fn place_radeon(&mut self) {
        let bus = &self.bridges[0];
        let bases = [0, 2].map(|area| bus.base(AGP_SLOT, area).unwrap_or(0));
        let agp_command = bus.card_agp_command(AGP_SLOT).unwrap_or(0);
        if let Some(card) = &mut self.radeon {
            card.set_bases(bases);
            card.set_agp_command(agp_command);
        }
    }

    /// Where an address on the AGP bus is in the Radeon, except its memory
    fn find_in_radeon(&self, address: u32) -> Option<(Area, u32)> {
        let bus = &self.bridges[0];
        if address >= PCI_MEMORY_END {
            let port = address
                .checked_sub(AGP_PORTS)
                .filter(|port| *port < CONFIG_ADDRESS)?;
            return Some((Area::Ports, bus.port_offset(AGP_SLOT, 1, port)?));
        }
        let registers = bus.memory_offset(AGP_SLOT, 2, address);
        let registers = registers.map(|offset| (Area::Registers, offset));
        registers.or_else(|| Some((Area::Rom, bus.rom_offset(AGP_SLOT, address)?)))
    }

    fn access(&mut self, address: u32, access: Access, now: u64, memory: &Memory) -> Outcome {
        if address & !3 == FIRMWARE_CONFIG {
            let has_disc = self.mac_io.drives.iter().any(|drive| drive.0.has_disc());
            let disc_key = has_disc.then(|| self.usb.keyboard().is_held(KEY_C));
            return self.firmware_config.access(address & 3, access, disc_key);
        }
        if let Some((area, offset)) = self.find_in_radeon(address) {
            let agp = self.bridges[0].agp_table();
            if let Some(card) = &mut self.radeon {
                // It reports unknown registers itself.
                card.access(area, offset, access, now, memory, agp);
                return Outcome::Done;
            }
        }
        if address < PCI_MEMORY_END {
            let slots = &self.bridges[1];
            if let Some(offset) = slots.memory_offset(MAC_IO_SLOT, 0, address) {
                return self.mac_io.access(offset, access, now, memory);
            }
            if let Some(offset) = slots.memory_offset(USB_SLOT, 0, address) {
                return Outcome::of_register(self.usb.access(offset, access, now));
            }
            if let Some(handed) = &mut self.handed
                && let Some(offset) = slots.memory_offset(HANDED_SLOT, 0, address)
            {
                return Outcome::of_register(handed.access(offset, access, now));
            }
            if let Some(offset) = slots.memory_offset(NETWORK_SLOT, 0, address) {
                return Outcome::of_register(self.gmac.access(offset, access, now, memory));
            }
            let Some(offset) = slots.memory_offset(DISPLAY_SLOT, 2, address) else {
                return Outcome::Unmapped;
            };
            return Outcome::of_register(self.display.access(offset, access));
        }
        if let Some(port) = address
            .checked_sub(SLOT_PORTS)
            .filter(|port| *port < CONFIG_ADDRESS)
        {
            if self.radeon.is_some() {
                return Outcome::Unmapped;
            }
            let known = self.display.access_port(port, access);
            return known.map_or(Outcome::Unmapped, Outcome::of_register);
        }
        let bridge = match address >> 24 {
            0xf0 => &mut self.bridges[0],
            0xf2 => &mut self.bridges[1],
            0xf4 => &mut self.bridges[2],
            0xf8 => return self.uni_north.access(address & 0xff_ffff, access),
            _ => return Outcome::Unmapped,
        };
        let offset = address & 7;
        match address & 0x00ff_fff8 {
            CONFIG_ADDRESS if offset < 4 => bridge.access_address(offset, access),
            CONFIG_DATA => bridge.access_data(offset, access),
            _ => return Outcome::Unmapped,
        }
        self.place_radeon();
        Outcome::Done
    }
}

macro_rules! access {
    ($read:ident, $write:ident, $type:ty) => {
        fn $read(&self, address: u32) -> Result<$type, BusError> {
            if self.is_ram(address) {
                self.ram.$read(address)
            } else if address >= ROM_BASE {
                self.rom.$read(address - ROM_BASE)
            } else if let Some(offset) = self.plain_offset(address) {
                self.picture.$read(offset)
            } else {
                Ok(<$type>::from_be_bytes(self.read_device(address)?))
            }
        }

        fn $write(&self, address: u32, value: $type) -> Result<(), BusError> {
            if self.is_ram(address) {
                self.ram.$write(address, value)
            } else if is_nvram(address) {
                self.write_nvram(address, &value.to_be_bytes());
                Ok(())
            } else if let Some(offset) = self.plain_offset(address) {
                self.picture.$write(offset, value)
            } else {
                self.write_device(address, &value.to_be_bytes())
            }
        }
    };
}

impl Bus for Board {
    access!(read_u8, write_u8, u8);
    access!(read_u16, write_u16, u16);
    access!(read_u32, write_u32, u32);
    access!(read_u64, write_u64, u64);

    fn direct_page(&self, address: u32, store: bool) -> Option<&[AtomicU64]> {
        if self.is_ram(address) {
            self.ram.page(address)
        } else if address >= ROM_BASE {
            // Writes are reported or go to the settings memory.
            if store {
                None
            } else {
                self.rom.page(address - ROM_BASE)
            }
        } else {
            let offset = self.picture_offset(address & !0xfff)?;
            let Some(permits) = &self.permits else {
                return self.picture.page(offset);
            };
            // A processor that runs must not wait for the lock of the devices: who
            // holds it may wait until nobody runs.
            let place = permits.find(offset, store)?;
            #[cfg(debug_assertions)]
            lock(&self.handed_out.pages).insert((offset, store));
            self.picture.page(place)
        }
    }

    fn has_reservations(&self, address: u32) -> bool {
        self.is_ram(address)
    }

    fn announce_translation(&self, address: u32) {
        if self.has_second.load(Ordering::Relaxed) {
            lock(&self.notices).add_translation(address);
        }
    }

    fn announce_code(&self, physical: u32) {
        if self.has_second.load(Ordering::Relaxed) {
            lock(&self.notices).add_code(physical);
        }
    }

    fn direct_pages_version(&self) -> u32 {
        self.handed_out.version.load(Ordering::Relaxed)
    }

    fn compare_exchange_u32(
        &self,
        address: u32,
        expected: u32,
        new: u32,
    ) -> Result<bool, BusError> {
        if self.is_ram(address) {
            self.ram.compare_exchange_u32(address, expected, new)
        } else {
            // Reservations work in RAM only.
            self.report(Event::Unmapped {
                address,
                write: true,
            });
            Err(BusError { address })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Darwin searches unformatted settings memory for ever.
    #[test]
    fn settings_memory_is_formatted() {
        let board = Board::new(1 << 20);
        let has = |text: &[u8]| {
            let memory = (NVRAM_BASE..NVRAM_BASE + NVRAM_BYTES).map(|a| board.read_u8(a).unwrap());
            let memory: Vec<_> = memory.collect();
            memory.windows(text.len()).any(|part| part == text)
        };
        assert!(has(b"boot-args=\0"));
        assert!(board.set_boot_arguments("-v"));
        assert!(has(b"boot-args=-v\0") && !has(b"boot-args=\0"));
        assert!(!board.set_boot_arguments(&"x".repeat(0x1000)));
        assert!(has(b"boot-args=-v\0"));
    }

    #[test]
    fn only_the_nvram_part_of_the_rom_can_be_written() {
        let board = Board::new(1 << 20);
        for address in [NVRAM_BASE, NVRAM_BASE + NVRAM_BYTES - 4] {
            board.write_u32(address, 0x1234_5678).unwrap();
            assert_eq!(board.read_u32(address), Ok(0x1234_5678));
        }
        assert!(!board.has_events());
        for address in [NVRAM_BASE - 4, NVRAM_BASE + NVRAM_BYTES] {
            board.write_u32(address, 0x1234_5678).unwrap();
            assert_eq!(board.read_u32(address), Ok(0));
        }
        assert_eq!(board.take_events().len(), 2);
    }

    #[test]
    fn restart_resets_devices_and_keeps_contents() {
        const DISK: u32 = 0x8002_0000;
        let board = Board::new(1 << 20);
        let image = Box::new(std::io::Cursor::new(vec![0x5a; 4096]));
        board.connect(0, 0, Drive::HardDisk(image)).unwrap();
        for _ in 0..2 {
            // KeyLargo has no address after a restart.
            assert_eq!(board.read_u8(DISK + 0x70), Ok(0));
            for (register, value) in [(0x10u32, 0x8000_0000u32), (4, 2)] {
                let address = 1 << MAC_IO_SLOT | register;
                board.write_u32(0xf280_0000, address.swap_bytes()).unwrap();
                board.write_u32(0xf2c0_0000, value.swap_bytes()).unwrap();
            }
            assert_eq!(board.read_u8(DISK + 0x70), Ok(0x50));
            // One sector, which stays unread
            for (register, value) in [(2, 1), (3, 0), (4, 0), (5, 0), (6, 0xe0), (7, 0x20)] {
                board.write_u8(DISK + 16 * register, value).unwrap();
            }
            assert_eq!(board.read_u8(DISK + 0x70), Ok(0x58));
            assert_eq!(board.read_u16(DISK), Ok(0x5a5a));
            // In the middle of a command of the settings memory
            for value in [0x20, 0xd0] {
                board.write_u8(NVRAM_BASE + 0x2000, value).unwrap();
            }
            assert_eq!(board.read_u8(NVRAM_BASE + 0x2000), Ok(0x80));
            assert!(board.set_boot_arguments("-v"));
            board.restart();
            assert_eq!(board.read_u8(NVRAM_BASE), Ok(0x5a));
            assert_eq!(board.read_u8(NVRAM_BASE + 0x2000), Ok(0xff));
        }
        assert!(!board.interrupts(0));
    }

    #[test]
    fn nothing_is_behind_the_ram() {
        let board = Board::new(1 << 20);
        let address = 1 << 20;
        for address in [
            address,
            MAX_RAM - 4,
            0xe000_0000,
            SLOT_PORTS + 0x1020,
            ROM_SPACE,
            ROM_BASE - 4,
        ] {
            assert_eq!(board.write_u32(address, 5), Ok(()));
            assert_eq!(board.read_u32(address), Ok(0));
            assert!(board.direct_page(address, false).is_none());
            let news = board.take_events();
            for write in [false, true] {
                let address = address & !0xfff;
                assert!(news.contains(&Event::Unmapped { address, write }));
            }
        }
        let address = 0xf600_0000;
        assert_eq!(board.read_u32(address), Err(BusError { address }));
        assert_eq!(board.write_u8(address, 0), Err(BusError { address }));
    }

    #[test]
    fn firmware_learns_the_ram_size() {
        let board = Board::new(64 << 20);
        board.write_u16(FIRMWARE_CONFIG, 3).unwrap();
        let bytes = [0; 5].map(|_| board.read_u8(FIRMWARE_CONFIG + 2).unwrap());
        // Little-endian, then zeros after the end
        assert_eq!(bytes, [0, 0, 0, 4, 0]);
        assert!(!board.has_events());
    }

    /// The board's own part of a state, for `vblub-state`
    struct Part(Board);

    impl State for Part {
        fn save(&self, to: &mut Writer) {
            self.0.save(to);
        }

        fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
            self.0.restore(from)
        }
    }

    #[test]
    fn events_are_saved() {
        let write = true;
        let address = 0x8765_4321;
        let events = [
            Event::Unmapped { address, write },
            Event::UnknownRegister { address, write },
            Event::UnknownFirmwareItem { key: 0x1234 },
            Event::UnknownPowerCommand { command: 0x12 },
            Event::UnknownDriveCommand { command: 0x34 },
            Event::UnknownDiscCommand { command: 0x56 },
            Event::ImageFailure,
            Event::PowerOff,
            Event::Restart,
            Event::Graphics(CardProblem::ClockRegister { number: 5, write }),
            Event::StartScriptNotUsed,
            Event::DiskWaits(DiskWait {
                processors: Processors::Threads,
                command: 0xc8,
                since: 0x1234_5678,
                descriptor: [1, 2, 3],
                ..DiskWait::default()
            }),
        ];
        let one = Part(Board::new(1 << 20));
        let mut other = Part(Board::new(1 << 20));
        one.0.report(events[8]);
        one.0.take_events();
        // The last one was reported already.
        events.iter().for_each(|event| one.0.report(*event));
        vblub_state::testing::transfer(&one, &mut other);
        assert!(other.0.has_events());
        let news = other.0.take_events();
        assert_eq!(news.len(), 11);
        assert!(!news.contains(&events[8]));
        events.iter().for_each(|event| other.0.report(*event));
        assert!(!other.0.has_events());
    }

    #[test]
    fn states_of_trial_versions_are_refused() {
        struct Old(u16);

        impl State for Old {
            fn save(&self, to: &mut Writer) {
                to.section("board", self.0, |to| to.u32(1 << 20));
            }

            fn restore(&mut self, _: &mut Reader) -> Result<(), StateError> {
                Ok(())
            }
        }

        for (version, missing) in [(1, "network card"), (2, "network card"), (3, "sound chip")] {
            let saved = vblub_state::save(&Old(version));
            let error = vblub_state::restore(&mut Part(Board::new(1 << 20)), &saved);
            let error = error.unwrap_err().to_string();
            assert!(error.contains(missing), "{error}");
        }
    }

    #[test]
    fn usb_frames_long_ago_are_refused() {
        let board = Board::new(1 << 20);
        let usb = 0x9000_0000u32;
        for (register, value) in [(0x10, usb), (4, 2)] {
            let address: u32 = 1 << USB_SLOT | register;
            board.write_u32(0xf280_0000, address.swap_bytes()).unwrap();
            board
                .write_u32(0xf2c0_0000, u32::swap_bytes(value))
                .unwrap();
        }
        // It runs now, so the next frame is a millisecond away.
        board.write_u32(usb + 4, (2u32 << 6).swap_bytes()).unwrap();
        let restored = |board: &Part| {
            let mut other = Part(Board::new(1 << 20));
            let result = vblub_state::restore(&mut other, &vblub_state::save(board));
            result.map(|()| other.0.deadline())
        };
        let part = Part(board);
        assert_eq!(restored(&part), Ok(part.0.deadline()));
        assert_ne!(part.0.deadline(), u64::MAX);
        for time in [1 << 40, u64::MAX] {
            part.0.now.store(time, Ordering::Relaxed);
            assert!(restored(&part).is_err());
        }
    }
}
