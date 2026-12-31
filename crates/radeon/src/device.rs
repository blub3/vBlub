//! The whole card as its slot sees it, without a machine: areas of memory,
//! registers and ports to access, and a [`Host`] for all that starts from the
//! card.
//!
//! Times are nanoseconds since any fixed moment. They never go backwards.

use std::ops::{Range, RangeInclusive};
use std::sync::Arc;

use vblub_ppc::Ram;
use vblub_state::{Reader, State, StateError, Writer};

use crate::card::{self, Array, Board, Card, ThreeD};
use crate::draw::{Layout, Swap};
use crate::r200::{self, R200};
use crate::r300::{self, R300};
use crate::recording::{Recorder, Recording};

mod aperture;
mod bank;
mod chip;
mod display;
mod engine;
mod memory;
mod monitor;
mod permits;
pub mod registers;
mod ring;
mod shot;

use aperture::View;
use bank::Bank;
pub use chip::{Chip, VENDOR};
use display::Display;
pub use display::clock;
use engine::Engine;
pub use memory::{Bus, Held, Memory};
pub use monitor::DESCRIPTION as MONITOR_DESCRIPTION;
pub use permits::{Halt, Permits};
use registers as r;
use ring::{Ring, Transfer};
pub use shot::Shot;

/// Class, subclass and programming interface: a VGA compatible display
pub const CLASS: u32 = 0x03_0000;

/// The AGP capability's status in the PCI configuration: rates of 1, 2 and 4,
/// addresses next to the data, and 48 requests at a time
pub const AGP_STATUS: u32 = 0x2f00_0207;

/// Size of the area with the memory, base address register 0. It consists of two
/// apertures. A Radeon 9000 has 128 MB in a real Power Mac G4, too.
pub const MEMORY_AREA_BYTES: u32 = 2 * APERTURE_BYTES;
const APERTURE_BYTES: u32 = 64 << 20;
/// Size of the I/O area, base address register 1, with the first registers
pub const PORT_AREA_BYTES: u32 = 0x100;
/// Size of the area with the registers, base address register 2: twice the same,
/// so that each half can have its own byte order
pub const REGISTER_AREA_BYTES: u32 = 2 * r::BYTES;

/// Pixels of 32 bits that go from one picture to another, or within one
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelCopy {
    pub from: Pixels,
    pub to: Pixels,
    /// Width and height
    pub size: [u32; 2],
}

/// Where a rectangle of pixels starts
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pixels {
    /// Of the picture, as the card's parts see it
    pub address: u32,
    /// Bytes in a line of the picture
    pub pitch: u32,
    pub layout: Layout,
    /// Column and line in the picture
    pub at: [u32; 2],
}

/// What the card needs from the machine
pub trait Host {
    /// Copies from the machine's memory. Bytes that do not exist are zero.
    fn read(&mut self, bus: Bus, address: u32, to: &mut [u8]);

    fn write(&mut self, bus: Bus, address: u32, from: &[u8]);

    /// Whether all these bytes exist
    fn has(&mut self, _bus: Bus, _address: u32, _count: usize) -> bool {
        true
    }

    /// Something from the 3D part or the commands, in their order. `memory` is
    /// as the commands before left it.
    fn event(&mut self, event: card::Event, memory: &mut Memory);

    /// Something wants to access this part of the card's memory, which
    /// [`Memory::hold`] said to ask for. Afterwards newer pixels must be there.
    /// If it is a write, the holder must take what is there before it goes on
    /// with it.
    fn settle(&mut self, _places: Range<u32>, _write: bool, _memory: &Memory) {}

    /// Copies pixels within the card's memory, if it can do so faster than the 2D
    /// engine. The result must be as if it read all pixels first. If it returns
    /// false, the engine does it. It must do that if two different pictures share
    /// some of the memory, as then the order of the lines matters.
    fn copy(&mut self, _copy: &PixelCopy, _memory: &Memory) -> bool {
        false
    }

    /// Pixels that are drawn from now on count, beginning with zero.
    fn count_pixels(&mut self) {}

    /// How many there were, if somebody counts them
    fn counted(&mut self, _memory: &Memory) -> Option<u32> {
        None
    }

    /// Something that this model does not do as the card does. For a report;
    /// nothing has to follow from it.
    fn notice(&mut self, notice: Notice);
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    /// The first access to a register that we do not know. It keeps what is
    /// written.
    UnknownRegister {
        space: Space,
        address: u32,
        /// The value, if the access was a write
        written: Option<u32>,
    },
    /// The first use of something that is not there
    Missing(Missing),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Missing {
    /// Buffers of commands whose words the processor writes itself, or more words
    /// of the main stream than can wait
    PushedBuffers,
    /// DMA from or to registers of the 3D part
    DmaWithRenderer,
    /// DMA to registers that start more work than fits into one go
    LongDma,
    /// Pixels of 24 bits, or of an unknown kind, for the 2D engine. It takes
    /// them for pixels of 32 bits.
    PixelsIn2d,
    /// Copies that exchange two colors
    ColorFlip,
    /// A cursor of an unknown kind. It is shown with 32 bits per pixel.
    CursorKind,
    /// Pixels of an unknown kind on a monitor, which stays black
    DisplayedPixels,
    /// Video that lies over the picture
    Overlay,
}

impl Missing {
    /// Their order must not change, as saved machines use it.
    pub const ALL: [Self; 8] = [
        Self::PushedBuffers,
        Self::DmaWithRenderer,
        Self::LongDma,
        Self::PixelsIn2d,
        Self::ColorFlip,
        Self::CursorKind,
        Self::DisplayedPixels,
        Self::Overlay,
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Space {
    /// The registers themselves
    Direct,
    /// Those of the memory controller behind `MC_IND_INDEX`
    MemoryController,
    /// Those of the clocks behind `CLOCK_CNTL_INDEX`
    Clock,
}

/// Which unknown registers were reported, a bit for each. Those that are
/// reached indirectly follow the others.
type Seen = [u32; (r::BYTES / 4 / 32) as usize + 5];
const FIRST_OF_MEMORY_CONTROLLER: u32 = r::BYTES / 4;
const FIRST_CLOCK: u32 = FIRST_OF_MEMORY_CONTROLLER + 64;
const FIRST_MISSING: u32 = FIRST_CLOCK + 64;

/// Time until the card goes on with commands that are too many for one go
const BREAK: u64 = 100_000;

/// A recording ends when it needs this much memory.
const MAX_RECORDING: usize = 256 << 20;

/// The 3D part and the decoder of commands
enum AnyCard {
    R300(Box<r300::Card>),
    R200(r200::Card),
}

/// Does the same with every kind of card. To be used around loops, not in them.
macro_rules! with_card {
    ($any:expr, $card:ident => $do:expr) => {
        match $any {
            AnyCard::R300($card) => $do,
            AnyCard::R200($card) => $do,
        }
    };
}

pub struct Radeon {
    card: AnyCard,
    parts: Parts,
    record: Record,
}

/// Whether everything that goes into the 3D part is written down
#[derive(Default)]
enum Record {
    #[default]
    Off,
    On(Recorder),
    /// It became too long.
    Full(Recording),
}

impl Record {
    fn run<T: ThreeD>(&mut self, card: &mut Card<T>, words: &[u32], board: &mut dyn Board) {
        if let Self::On(recorder) = self {
            recorder.run(card, words, board);
            self.end_if_full();
        } else {
            card.run(words, board);
        }
    }

    fn write_register<T: ThreeD>(
        &mut self,
        card: &mut Card<T>,
        address: u32,
        value: u32,
        board: &mut dyn Board,
    ) {
        if let Self::On(recorder) = self {
            recorder.write_register(card, address, value, board);
            self.end_if_full();
        } else {
            card.write_register(address, value, board);
        }
    }

    fn end_if_full(&mut self) {
        if matches!(self, Self::On(recorder) if recorder.bytes() > MAX_RECORDING) {
            *self = self.take().map_or(Self::Off, Self::Full);
        }
    }

    fn take(&mut self) -> Option<Recording> {
        match std::mem::take(self) {
            Self::Off => None,
            Self::On(recorder) => Some(recorder.finish()),
            Self::Full(recording) => Some(recording),
        }
    }
}

/// Everything but the 3D part, which reaches it while it runs commands
struct Parts {
    chip: Chip,
    /// Whether a register belongs to the 3D part
    is_3d: fn(u32) -> bool,
    bank: Bank,
    memory: Memory,
    /// The last time that the machine told
    now: u64,
    /// The memory controller's registers behind `MC_IND_INDEX`
    memory_controller: [u32; 64],
    ring: Ring,
    engine: Engine,
    display: Display,
    /// Where the machine sees the memory and the registers
    bases: [u32; 2],
    seen: Seen,
    /// Whether `plain_page` may have changed since the machine asked
    view_changed: bool,
}

/// The other parts as the 3D part sees them
struct Link<'a> {
    parts: &'a mut Parts,
    host: &'a mut dyn Host,
}

impl Default for Radeon {
    fn default() -> Self {
        Self::new(Chip::default().memory_bytes())
    }
}

impl Radeon {
    /// A Radeon 9700 with another size of memory than usual
    pub fn new(memory_bytes: u32) -> Self {
        let cells = Arc::new(Ram::new(memory_bytes as usize));
        Self::with_memory(Chip::R300, cells, memory_bytes)
    }

    /// A card with memory that exists already. Its size is a multiple of 8.
    pub fn with_memory(chip: Chip, cells: Arc<Ram>, bytes: u32) -> Self {
        Self::start(chip, cells, Arc::new(Permits::new(bytes)), bytes)
    }

    /// Everything is as after power-on, but the memory keeps its contents, and who
    /// has its [`permits`](Self::permits) may go on with them.
    pub fn restart(&mut self) {
        let Parts { chip, memory, .. } = &self.parts;
        let (cells, permits) = (memory.cells().clone(), memory.permits().clone());
        *self = Self::start(*chip, cells, permits, memory.bytes());
    }

    fn start(chip: Chip, cells: Arc<Ram>, permits: Arc<Permits>, bytes: u32) -> Self {
        let bank = Bank::new(chip);
        let (card, is_3d): (_, fn(u32) -> bool) = match chip {
            Chip::R300 => (AnyCard::R300(Box::default()), R300::has),
            Chip::Rv250 => (AnyCard::R200(Card::default()), R200::has),
        };
        let parts = Parts {
            chip,
            is_3d,
            memory: Memory::new(cells, permits, bytes, &bank),
            memory_controller: [0; 64],
            ring: Ring::default(),
            engine: Engine::default(),
            display: Display::default(),
            now: 0,
            bank,
            bases: [0; 2],
            seen: [0; _],
            view_changed: false,
        };
        Self {
            card,
            parts,
            record: Record::default(),
        }
    }

    /// Writes down from now on what goes into the 3D part, until it gets too
    /// long. Of the 2D engine, only what it changes in the card's memory is in
    /// it. Resets of the card are not.
    pub fn start_recording(&mut self) {
        self.parts.memory.watch_copies(true);
        self.record = Record::On(with_card!(&self.card, card => Recorder::new(card)));
    }

    /// Ends the recording, if there is one.
    pub fn take_recording(&mut self) -> Option<Recording> {
        self.parts.memory.watch_copies(false);
        self.record.take()
    }

    /// Tells the card what the base address registers 0 and 2 contain: drivers
    /// also look it up in the card.
    pub fn set_bases(&mut self, memory: u32, registers: u32) {
        self.parts.bases = [memory, registers];
    }

    /// Tells the card what the guest wrote into the AGP capability's command,
    /// which drivers also find in the card. Guess: what they write there instead
    /// does not get into the PCI configuration.
    pub fn set_agp_command(&mut self, command: u32) {
        self.parts.bank.set(r::AGP_COMMAND, command);
    }

    /// To call at the [`deadline`](Self::deadline) at the latest: goes on with
    /// what takes time.
    pub fn update(&mut self, now: u64, host: &mut dyn Host) {
        self.parts.pass_time(now);
        self.run(host);
    }

    /// When something happens without an access
    pub fn deadline(&self) -> Option<u64> {
        let display = self.parts.display_deadline();
        let runs = self.is_busy() && !self.parts.commands_wait();
        let commands = runs.then(|| self.parts.now.saturating_add(BREAK));
        commands.into_iter().chain(display).min()
    }

    /// Whether the card requests an interrupt
    pub fn interrupt(&self) -> bool {
        let bank = &self.parts.bank;
        bank.get(r::GEN_INT_STATUS) & bank.get(r::GEN_INT_CNTL) != 0
    }

    /// Width and height of what a head shows, or `None` if it is off
    pub fn size(&self, head: usize) -> Option<[u32; 2]> {
        self.parts.size(head)
    }

    /// The card's memory. Its contents are not part of the saved state, like
    /// the machine's RAM.
    pub fn memory(&self) -> &Memory {
        &self.parts.memory
    }

    pub fn memory_mut(&mut self) -> &mut Memory {
        &mut self.parts.memory
    }

    /// Reads from the area with the registers.
    pub fn read_registers(&mut self, offset: u32, to: &mut [u8], now: u64, host: &mut dyn Host) {
        self.parts.pass_time(now);
        let swap = self.parts.register_swap(offset);
        self.read_bytes(offset, swap, to, host);
    }

    pub fn write_registers(&mut self, offset: u32, from: &[u8], now: u64, host: &mut dyn Host) {
        self.parts.pass_time(now);
        // This may be how the guest says that there are new commands. Before that, it
        // may have written what they need, also where nobody noticed.
        self.parts.memory.note_change();
        let swap = self.parts.register_swap(offset);
        self.write_bytes(offset, swap, from, host);
    }

    /// Reads from the I/O area. Guess: the byte order of the register area does
    /// not matter here, as the setting names only its two apertures.
    pub fn read_port(&mut self, offset: u32, to: &mut [u8], now: u64, host: &mut dyn Host) {
        self.parts.pass_time(now);
        self.read_bytes(offset % PORT_AREA_BYTES, 0, to, host);
    }

    pub fn write_port(&mut self, offset: u32, from: &[u8], now: u64, host: &mut dyn Host) {
        self.parts.pass_time(now);
        self.parts.memory.note_change();
        self.write_bytes(offset % PORT_AREA_BYTES, 0, from, host);
    }

    /// Reads from the area with the card's memory.
    pub fn read_memory(&self, offset: u32, to: &mut [u8], host: &mut dyn Host) {
        for (n, byte) in to.iter_mut().enumerate() {
            let place = aperture::place(offset.wrapping_add(n as u32), &self.parts.bank);
            self.parts.memory.settle(place, 1, false, host);
            self.parts.memory.load(place, std::slice::from_mut(byte));
        }
    }

    pub fn write_memory(&self, offset: u32, from: &[u8], host: &mut dyn Host) {
        for (n, byte) in from.iter().enumerate() {
            let place = aperture::place(offset.wrapping_add(n as u32), &self.parts.bank);
            self.parts.memory.settle(place, 1, true, host);
            self.parts.memory.store(place, std::slice::from_ref(byte));
        }
    }

    /// Where in the card's memory the 4 KB page of the memory area at `offset`
    /// is, if the machine may use it directly: its bytes have the same order
    /// there, no surface is in it, and nobody holds it in a way that forbids to
    /// read, or also to write if `write` is set. Nobody may write unnoticed to
    /// what a [`Shot`] has.
    pub fn plain_page(&self, offset: u32, write: bool) -> Option<u32> {
        let place = View::new(&self.parts.bank).plain_page(offset & !0xfff)?;
        self.parts.memory.is_settled(place, write).then_some(place)
    }

    /// Whether the answers of `plain_page` may have changed since the last
    /// [`take_view_change`](Self::take_view_change), for somebody who still uses
    /// one. Any access or command can do that.
    pub fn has_view_change(&self) -> bool {
        self.parts.view_changed || self.parts.memory.is_stricter()
    }

    /// The same, and brings the [`Permits`] up to date. To call when no processor
    /// runs. If it is so, all have to forget their pages of the memory.
    pub fn take_view_change(&mut self) -> bool {
        if !self.has_view_change() {
            return false;
        }
        self.parts.memory.take_back();
        if std::mem::take(&mut self.parts.view_changed) {
            self.parts.show_view();
        }
        true
    }

    /// What [`plain_page`](Self::plain_page) says, for processors that run. They
    /// belong to the memory, so a card that starts again keeps them.
    pub fn permits(&self) -> &Arc<Permits> {
        self.parts.memory.permits()
    }

    /// `swap` changes the numbers of the bytes in their register. Each register
    /// is read only once, as that may change it.
    fn read_bytes(&mut self, first: u32, swap: u32, to: &mut [u8], host: &mut dyn Host) {
        for (n, bytes) in lanes(first, to.len()) {
            let word = self.read(n, host).to_le_bytes();
            for (at, lane) in bytes {
                to[at] = word[(lane ^ swap) as usize];
            }
        }
    }

    fn write_bytes(&mut self, first: u32, swap: u32, from: &[u8], host: &mut dyn Host) {
        for (n, bytes) in lanes(first, from.len()) {
            let (mut value, mut mask) = ([0; 4], [0; 4]);
            for (at, lane) in bytes {
                value[(lane ^ swap) as usize] = from[at];
                mask[(lane ^ swap) as usize] = 0xff;
            }
            let [value, mask] = [value, mask].map(u32::from_le_bytes);
            self.write(n, value, mask, host);
        }
    }

    /// Whether there are commands to run
    fn is_busy(&self) -> bool {
        self.parts.is_drawing()
            || with_card!(&self.card, card => card.is_running())
            || self.parts.ring.has_pushed()
            || self.parts.ring.has_commands(&self.parts.bank)
    }

    /// Runs commands until there are none left, or for some time.
    fn run(&mut self, host: &mut dyn Host) {
        // A recording can also end by itself.
        let records = matches!(self.record, Record::On(_));
        self.parts.memory.watch_copies(records);
        self.parts.check_wait();
        if self.parts.commands_wait() || !self.is_busy() {
            return;
        }
        let Self {
            card,
            parts,
            record,
        } = self;
        let mut link = Link { parts, host };
        link.parts.ring.start();
        with_card!(card, card => link.run(card, record));
        let Parts {
            ring, bank, memory, ..
        } = &mut *link.parts;
        ring.report(bank, memory, link.host);
        if !self.is_busy() && std::mem::take(&mut self.parts.ring.was_busy) {
            self.parts.raise(GUI_IDLE);
        }
    }

    /// Reads a register.
    fn read(&mut self, address: u32, host: &mut dyn Host) -> u32 {
        // Whoever waits for commands gets on with them.
        self.run(host);
        let address = address % r::BYTES;
        let known = with_card!(&self.card, card => card.read_register(address));
        match known {
            Some(value) => value,
            None if address == r::MM_DATA => self.read_indirectly(host),
            None if self.is_busy() => {
                let value = self.parts.read(address, host) | busy_bits(address);
                if address == r::WAIT_UNTIL {
                    value & !ENGINES_IDLE
                } else {
                    value
                }
            }
            None => self.parts.read(address, host),
        }
    }

    /// Writes the bits of a register that are set in `mask`.
    fn write(&mut self, address: u32, value: u32, mask: u32, host: &mut dyn Host) {
        let address = address % r::BYTES;
        self.parts.ring.start();
        // Open question: commands before this one may not be finished, because
        // a buffer has a break or waits. This write then overtakes them. The
        // card takes the processor's writes through a queue, and those that
        // belong to its engines probably wait there.
        let old = with_card!(&self.card, card => card.read_register(address));
        if let Some(old) = old {
            let parts = &mut self.parts;
            let value = old & !mask | value & mask;
            let mut link = Link { parts, host };
            let record = &mut self.record;
            with_card!(&mut self.card, card => record.write_register(card, address, value, &mut link));
        } else if address == r::MM_DATA {
            self.write_indirectly(value, mask, host);
        } else if r::CP_CSQ_APER_PRIMARY.contains(&address) {
            if !self.parts.ring.push(value) {
                self.parts.miss(Missing::PushedBuffers, host);
            }
            self.run(host);
        } else {
            self.parts.write(address, value, mask, host);
            if address == r::RBBM_SOFT_RESET && value & mask & 1 != 0 {
                with_card!(&mut self.card, card => card.abort());
                self.parts.ring.reset();
                self.parts.bank.set(r::CP_RB_WPTR, 0);
            }
            if address == r::RBBM_SOFT_RESET && value & mask & 1 << 5 != 0 {
                self.parts.engine.reset();
            }
        }
        self.run(host);
    }

    /// Reads what `MM_INDEX` selects.
    fn read_indirectly(&mut self, host: &mut dyn Host) -> u32 {
        let index = self.parts.bank.get(r::MM_INDEX);
        if index & LINEAR != 0 {
            let mut bytes = [0; 4];
            let place = self.indirect_place(index);
            self.parts.memory.settle(place, 4, false, host);
            self.parts.memory.load(place, &mut bytes);
            u32::from_le_bytes(bytes)
        } else if index % r::BYTES == r::MM_DATA {
            0
        } else {
            self.read(index, host)
        }
    }

    /// The place in the memory that `MM_INDEX` selects. What does not answer shows
    /// the rest once more.
    fn indirect_place(&self, index: u32) -> u32 {
        let place = index & !LINEAR;
        if self.parts.chip.shows_half(self.parts.bank.get(r::MEM_CNTL)) {
            place % (self.parts.memory.bytes() / 2)
        } else {
            place
        }
    }

    fn write_indirectly(&mut self, value: u32, mask: u32, host: &mut dyn Host) {
        let index = self.parts.bank.get(r::MM_INDEX);
        if index & LINEAR != 0 {
            let lanes = value.to_le_bytes().into_iter().zip(mask.to_le_bytes());
            for (n, (byte, mask)) in (0..).zip(lanes) {
                if mask != 0 {
                    let place = self.indirect_place(index) + n;
                    self.parts.memory.settle(place, 1, true, host);
                    self.parts.memory.store(place, &[byte]);
                }
            }
        } else if index % r::BYTES != r::MM_DATA {
            self.write(index, value, mask, host);
        }
    }
}

/// Bits in `GEN_INT_STATUS`, and in `GEN_INT_CNTL` to allow them
const GUI_IDLE: u32 = 1 << 19;
const SOFTWARE: u32 = 1 << 25;
/// Writing this requests the software interrupt.
const FIRE: u32 = 1 << 26;

/// Bits of `WAIT_UNTIL`: the 2D and the 3D engine are idle, and their caches written back
const ENGINES_IDLE: u32 = 1 << 16 | 1 << 17;

/// What registers say in addition while commands run
fn busy_bits(address: u32) -> u32 {
    match address {
        // The command stream, the 2D engine, and anything at all
        r::RBBM_STATUS => 1 << 16 | 1 << 17 | 1 << 31,
        // The same, and the main stream's fetcher
        r::CP_STAT => 1 << 9 | 1 << 30 | 1 << 31,
        _ => 0,
    }
}

/// In `MM_INDEX`: the card's memory instead of a register
const LINEAR: u32 = 1 << 31;

/// Splits an access into the registers it touches. Each comes with the numbers
/// of its bytes in the access and in the register.
fn lanes(
    offset: u32,
    count: usize,
) -> impl Iterator<Item = (u32, impl Iterator<Item = (usize, u32)>)> {
    let skip = offset % 4;
    let first = offset - skip;
    let end = skip as usize + count;
    (0..end.div_ceil(4)).map(move |word| {
        let lanes = (0..4).map(move |lane| (word * 4 + lane as usize, lane));
        let lanes = lanes.filter(move |(at, _)| (skip as usize..end).contains(at));
        let bytes = lanes.map(move |(at, lane)| (at - skip as usize, lane));
        (first.wrapping_add(word as u32 * 4), bytes)
    })
}

impl Parts {
    /// Tells the processors how they see the memory now.
    fn show_view(&self) {
        self.memory.permits().show(&View::new(&self.bank));
    }

    fn pass_time(&mut self, now: u64) {
        self.now = self.now.max(now);
        self.update_display();
    }

    /// What to combine the number of a byte with (exclusive or), so that an
    /// access to a half of the register area finds it. M56 register reference,
    /// `CONFIG_CNTL`.
    fn register_swap(&self, offset: u32) -> u32 {
        let second = offset & r::BYTES != 0;
        match self.bank.get(r::CONFIG_CNTL) >> 4 & 3 {
            1 => 3,
            2 if second => 3,
            3 if !second => 3,
            _ => 0,
        }
    }

    fn read(&mut self, address: u32, host: &mut dyn Host) -> u32 {
        if let Some(value) = self.read_display(address, host) {
            return value;
        }
        let [memory, registers] = self.bases;
        match address {
            r::CONFIG_APER_0_BASE | r::PCI_MEMORY_BASE => memory,
            r::CONFIG_APER_1_BASE => memory.wrapping_add(APERTURE_BYTES),
            r::CONFIG_APER_SIZE => APERTURE_BYTES,
            r::CONFIG_REG_1_BASE => registers.wrapping_add(r::BYTES),
            r::CONFIG_REG_APER_SIZE => r::BYTES,
            r::PCI_REGISTER_BASE => registers,
            r::PCI_ID => u32::from(self.chip.device()) << 16 | u32::from(VENDOR),
            r::PCI_CLASS => CLASS << 8,
            r::AGP_STATUS => AGP_STATUS,
            // Idle (for two generations of drivers), and ready since power-on
            r::MC_STATUS => 0x1f,
            r::MC_IND_DATA => {
                let n = self.bank.get(r::MC_IND_INDEX) & 0x3f;
                self.know_memory_controller(n, None, host);
                self.memory_controller[n as usize]
            }
            // Guess: reading shows which engines are idle. ATI's driver for Mac OS 9
            // gives them 100 ms to become so.
            r::WAIT_UNTIL => self.bank.get(address) | ENGINES_IDLE,
            // Room for 64 entries in the queue of register writes
            r::RBBM_STATUS => 64,
            r::CP_RB_RPTR => self.ring.read,
            // The main stream has the lowest bits. The others are always empty.
            r::CP_CSQ_CNTL => self.bank.get(address) | 64 << 8 | self.ring.room(),
            r::CP_CSQ_AVAIL => 64 << 20 | 64 << 10 | self.ring.room(),
            r::CP_ME_RAM_DATAH => self.ring.microcode(self.bank.get(r::CP_ME_RAM_ADDR))[0],
            r::CP_ME_RAM_DATAL => {
                let n = self.bank.get(r::CP_ME_RAM_ADDR);
                self.bank.set(r::CP_ME_RAM_ADDR, (n + 1) & 0xff);
                self.ring.microcode(n)[1]
            }
            _ => {
                self.know(address, None, host);
                self.bank.get(address)
            }
        }
    }

    fn write(&mut self, address: u32, value: u32, mask: u32, host: &mut dyn Host) {
        if r::CP_CSQ_APER_INDIRECT.contains(&address) {
            return self.miss(Missing::PushedBuffers, host);
        }
        self.know(address, Some(value), host);
        let old = self.bank.get(address);
        self.bank.write(address, value, mask);
        if aperture::uses(address) && self.bank.get(address) != old {
            self.view_changed = true;
        }
        match address {
            r::GEN_INT_STATUS => {
                let value = value & mask;
                let status = self.bank.get(address) & !value;
                let fired = if value & FIRE != 0 { SOFTWARE } else { 0 };
                self.bank.set(address, status | fired);
            }
            r::CP_RB_WPTR if self.bank.get(r::CP_RB_CNTL) >> 31 != 0 => {
                self.ring.read = self.bank.get(r::CP_RB_RPTR_WR);
            }
            r::SCRATCH_REG0..=r::SCRATCH_REG7 => {
                // Fences: the driver watches its memory for the value.
                let n = (address - r::SCRATCH_REG0) / 4;
                if self.bank.get(r::CP_SCRATCH_UMSK) >> n & 1 != 0 {
                    let to = self.bank.get(r::CP_SCRATCH_ADDR) & !3;
                    let value = self.bank.get(address).to_le_bytes();
                    self.memory.write(to.wrapping_add(n * 4), &value, host);
                }
            }
            r::CP_ME_RAM_RADDR => self.bank.set(r::CP_ME_RAM_ADDR, value & 0xff),
            r::CP_ME_RAM_DATAL => {
                let n = self.bank.get(r::CP_ME_RAM_ADDR);
                let high = self.bank.get(r::CP_ME_RAM_DATAH);
                self.ring.load_microcode(n, [high, value]);
                self.bank.set(r::CP_ME_RAM_ADDR, (n + 1) & 0xff);
            }
            r::CP_GUI_COMMAND | r::CP_VID_COMMAND => {
                let transfer = Transfer {
                    from: self.bank.get(address - 8),
                    to: self.bank.get(address - 4),
                    command: value,
                };
                self.transfer(transfer, host);
            }
            r::BUS_CNTL
            | r::MC_FB_LOCATION
            | r::MC_AGP_LOCATION
            | r::AGP_BASE
            | r::AIC_CNTL..=r::AIC_HI_ADDR
            | r::AIC_PT_BASE_R300 => self.memory.update(&self.bank),
            r::MC_IND_DATA => {
                let index = self.bank.get(r::MC_IND_INDEX);
                // Writing has to be allowed.
                if index >> 8 & 1 != 0 {
                    self.know_memory_controller(index & 0x3f, Some(value), host);
                    let register = &mut self.memory_controller[index as usize & 0x3f];
                    *register = *register & !mask | value & mask;
                }
            }
            r::DST_OFFSET..r::SCRATCH_REG0
            | r::DST_LINE_START..r::WAIT_UNTIL
            | r::HOST_DATA0..=r::HOST_DATA_LAST
            | r::DST_PITCH_OFFSET_C..=r::SC_BOTTOM_RIGHT_C => {
                let value = if mask == u32::MAX {
                    value
                } else {
                    self.bank.get(address)
                };
                self.write_2d(address, value, host);
            }
            r::OV0_SCALE_CNTL if value & mask & 1 << 30 != 0 => {
                self.miss(Missing::Overlay, host);
            }
            _ => self.write_display(address, value, mask, host),
        }
    }

    fn raise(&mut self, interrupt: u32) {
        let status = self.bank.get(r::GEN_INT_STATUS);
        self.bank.set(r::GEN_INT_STATUS, status | interrupt);
    }

    fn transfer(&mut self, transfer: Transfer, host: &mut dyn Host) {
        self.ring.spend(transfer.bytes() / 4);
        let Transfer {
            mut from, mut to, ..
        } = transfer;
        if transfer.is_plain() {
            let mut buffer = [0; 4096];
            let mut left = transfer.bytes() as usize;
            while left > 0 {
                let count = left.min(buffer.len());
                self.memory.read(from, &mut buffer[..count], host);
                self.memory.write(to, &buffer[..count], host);
                from = from.wrapping_add(count as u32);
                to = to.wrapping_add(count as u32);
                left -= count;
            }
            return;
        }
        let [from_step, to_step] = transfer.steps();
        for _ in 0..transfer.bytes() / 4 {
            let mut bytes = [0; 4];
            if !transfer.reads_registers() {
                self.memory.read(from & !3, &mut bytes, host);
            } else if let Some(register) = self.transfer_register(from, host) {
                bytes = self.read(register, host).to_le_bytes();
            }
            let word = transfer.swap(u32::from_le_bytes(bytes));
            if !transfer.writes_registers() {
                self.memory.write(to & !3, &word.to_le_bytes(), host);
            } else if self.ring.is_tired() {
                return self.miss(Missing::LongDma, host);
            } else if let Some(register) = self.transfer_register(to, host) {
                self.write(register, word, u32::MAX, host);
            }
            from = from.wrapping_add(from_step);
            to = to.wrapping_add(to_step);
        }
    }

    /// A register that DMA may use. Those that start DMA are not among them, as
    /// that could go on forever.
    fn transfer_register(&mut self, address: u32, host: &mut dyn Host) -> Option<u32> {
        let address = address & (r::BYTES - 4);
        let buffers = card::CP_IB2_BASE..=card::CP_IB_BUFSZ;
        if (self.is_3d)(address) || buffers.contains(&address) {
            self.miss(Missing::DmaWithRenderer, host);
            return None;
        }
        (address != r::CP_GUI_COMMAND && address != r::CP_VID_COMMAND).then_some(address)
    }

    fn miss(&mut self, missing: Missing, host: &mut dyn Host) {
        if self.is_new(FIRST_MISSING + missing as u32) {
            host.notice(Notice::Missing(missing));
        }
    }

    fn know(&mut self, address: u32, written: Option<u32>, host: &mut dyn Host) {
        if r::find(address).is_none() {
            self.report(Space::Direct, address, written, host);
        }
    }

    fn know_memory_controller(&mut self, address: u32, written: Option<u32>, host: &mut dyn Host) {
        // The other half of `MC_READ_CNTL_AB`
        const READ_CNTL_CD: u32 = 0x24;
        if address != READ_CNTL_CD {
            self.report(Space::MemoryController, address, written, host);
        }
    }

    /// Reports a register that we do not know, unless that happened before.
    fn report(&mut self, space: Space, address: u32, written: Option<u32>, host: &mut dyn Host) {
        let n = match space {
            Space::Direct => address / 4,
            Space::MemoryController => FIRST_OF_MEMORY_CONTROLLER + address,
            Space::Clock => FIRST_CLOCK + address,
        };
        if self.is_new(n) {
            host.notice(Notice::UnknownRegister {
                space,
                address,
                written,
            });
        }
    }

    fn is_new(&mut self, n: u32) -> bool {
        let seen = &mut self.seen[n as usize / 32];
        let before = *seen;
        *seen |= 1 << (n % 32);
        *seen != before
    }
}

impl Link<'_> {
    /// Runs commands until there are none left, or for some time.
    fn run<T: ThreeD>(&mut self, card: &mut Card<T>, record: &mut Record) {
        let mut chunk = [0; ring::CHUNK];
        loop {
            self.parts.go_on_drawing(self.host);
            if self.paused() {
                break;
            }
            record.run(card, &[], self);
            if self.paused() || card.is_running() {
                break;
            }
            if let Some(word) = self.parts.ring.take_pushed() {
                record.run(card, &[word], self);
                continue;
            }
            let Parts {
                ring, bank, memory, ..
            } = &mut *self.parts;
            if !ring.has_commands(bank) {
                break;
            }
            let count = ring.read_commands(&mut chunk, bank, memory, self.host);
            for &word in &chunk[..count] {
                let parts = &mut *self.parts;
                parts.ring.advance(&parts.bank);
                let expected = parts.ring.read;
                record.run(card, &[word], self);
                let moved = self.parts.ring.read != expected;
                if card.is_running() || moved || self.paused() {
                    break;
                }
            }
        }
    }
}

impl Board for Link<'_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.parts.ring.spend(to.len() as u32 / 4 + 1);
        self.parts.memory.read(address, to, self.host);
    }

    fn read_commands(&mut self, address: u32, to: &mut [u32]) {
        self.parts.ring.spend(to.len() as u32);
        let swap = ring::swap(&self.parts.bank);
        let memory = &self.parts.memory;
        memory.read_words(address, to, swap, self.host);
    }

    fn read_vertices(&mut self, address: u32, to: &mut [u32], swap: Swap) {
        self.parts.ring.spend(to.len() as u32 + 1);
        self.parts.memory.read_words(address, to, swap, self.host);
    }

    fn read_arrays(&mut self, arrays: &[Array], numbers: &[u32], to: &mut [u32], swap: Swap) {
        let size: usize = arrays.iter().map(|array| array.words as usize).sum();
        // As much work as if they came one by one
        let work = numbers.len() * (size + arrays.len());
        self.parts.ring.spend(work.try_into().unwrap_or(u32::MAX));
        let mut start = 0;
        for array in arrays {
            let count = array.words as usize;
            let parts = to.chunks_exact_mut(size.max(1));
            let parts = parts.map(|vertex| &mut vertex[start..start + count]);
            let memory = &self.parts.memory;
            memory.read_array(array, numbers, parts, swap, self.host);
            start += count;
        }
    }

    fn has_arrays(&mut self, arrays: &[Array], numbers: RangeInclusive<u32>) -> bool {
        let memory = &self.parts.memory;
        let mut arrays = arrays.iter();
        arrays.all(|array| {
            let (start, size) = array.bytes(&numbers);
            u32::try_from(start).is_ok_and(|start| memory.has(start, size, self.host))
        })
    }

    fn paused(&mut self) -> bool {
        self.parts.ring.is_tired() || self.parts.commands_wait()
    }

    fn spend(&mut self, work: u32) {
        self.parts.ring.spend(work);
    }

    fn take_copies(&mut self) -> Vec<(u32, Vec<u8>)> {
        self.parts.memory.take_copies()
    }

    fn event(&mut self, event: card::Event) {
        self.parts.ring.was_busy = true;
        match event {
            // The 3D part passes on what is not for it, and also some that is.
            card::Event::Register { address, value } if !(self.parts.is_3d)(address) => {
                self.parts.write(address, value, u32::MAX, self.host);
                if address == r::WAIT_UNTIL {
                    self.parts.wait_until(value);
                }
            }
            card::Event::CountPixels => self.host.count_pixels(),
            card::Event::PixelCount {
                address,
                is_first_pipe,
                swap,
            } => {
                // Guess: if nobody counts, one pixel is the best answer. Zero would
                // hide things.
                let count = if is_first_pipe {
                    self.host.counted(&self.parts.memory).unwrap_or(1)
                } else {
                    0
                };
                let count = count.to_le_bytes();
                let memory = &mut self.parts.memory;
                memory.write_swapped(address, &count, swap, self.host);
            }
            card::Event::Packet { opcode, ref body }
                if self.parts.run_2d(opcode, body, self.host) => {}
            event => {
                if let card::Event::Draw(draw) = &event {
                    let pixels = draw.areas.iter().map(|area| {
                        let width = area.right.saturating_sub(area.left);
                        width.saturating_mul(area.bottom.saturating_sub(area.top))
                    });
                    self.parts.ring.spend(pixels.fold(0, u32::saturating_add));
                }
                self.host.event(event, &mut self.parts.memory);
                let work = self.parts.memory.take_work();
                self.parts.ring.spend(work);
            }
        }
    }
}

impl State for Radeon {
    fn save(&self, to: &mut Writer) {
        let Self {
            card,
            parts,
            record: _,
        } = self;
        let Parts {
            // Where this is kept knows which card it is.
            chip: _,
            is_3d: _,
            bank,
            memory,
            now,
            memory_controller,
            ring,
            engine,
            display,
            bases,
            seen,
            // The machine asks again after restoring.
            view_changed: _,
        } = parts;
        to.section("radeon card", 1, |to| {
            with_card!(card, card => card.save(to));
            bank.save(to);
            memory.save(to);
            to.u64(*now);
            to.u32s(memory_controller);
            ring.save(to);
            engine.save(to);
            display.save(to);
            to.u32s(bases);
            to.u32s(seen);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        let Self {
            card,
            parts,
            record,
        } = self;
        // It would not fit to the new state.
        *record = Record::Off;
        from.section("radeon card", 1, |from, _version| {
            with_card!(card, card => card.restore(from))?;
            parts.bank.restore(from)?;
            parts.memory.restore(from)?;
            parts.memory.update(&parts.bank);
            parts.show_view();
            parts.now = from.u64()?;
            parts.memory_controller = from.u32s()?;
            parts.ring.restore(from)?;
            parts.engine.restore(from)?;
            parts.display.restore(from)?;
            parts.display.follow(&parts.bank);
            parts.bases = from.u32s()?;
            parts.seen = from.u32s()?;
            Ok(())
        })
    }
}
