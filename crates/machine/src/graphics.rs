//! The cards from `vblub-radeon` in the AGP slot: a Radeon 9700, or a 9000.

use crate::{TIME_BASE_HZ, board::Access, dbdma::Memory, firmware_config::joined_lines};
use std::{collections::BTreeSet, error::Error, fmt, ops::Range, sync::Arc};
use vblub_ppc::Ram;
use vblub_radeon::{
    card,
    device::{
        self, Bus, Chip, Host, Missing, Notice, PORT_AREA_BYTES, Permits, PixelCopy, Radeon, Shot,
        Space,
    },
    draw::Draw,
    recording::Recording,
};
use vblub_state::{Reader, State, StateError, Writer};

/// The card counts nanoseconds.
const NS_PER_TICK: u64 = 1_000_000_000 / TIME_BASE_HZ as u64;

/// The largest expansion ROM that PCI allows
const MAX_ROM: usize = 16 << 20;

/// The contents of the chip on the card that holds its firmware
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardRom {
    chip: Chip,
    contents: Vec<u8>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CardRomError {
    /// It is too large, or its size is not a power of two.
    Size,
    /// It does not start like the ROM of a PCI card.
    NotARom,
    /// It belongs to a card that does not exist here, with these numbers of
    /// maker and device.
    OtherCard { maker: u16, device: u16 },
}

impl fmt::Display for CardRomError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Size => write!(f, "the size is wrong for the ROM of a card"),
            Self::NotARom => write!(f, "not the ROM of a PCI card"),
            Self::OtherCard { maker, device } => {
                write!(
                    f,
                    "the ROM of a different card, {maker:04x}:{device:04x} instead of"
                )?;
                for (n, chip) in Chip::ALL.into_iter().enumerate() {
                    let or = if n == 0 { "" } else { " or" };
                    write!(f, "{or} {:04x}:{:04x}", device::VENDOR, chip.device())?;
                }
                Ok(())
            }
        }
    }
}

impl Error for CardRomError {}

impl CardRom {
    /// Checks that the file belongs to the card (PCI Local Bus Specification
    /// 2.2, section 6.3.1).
    pub fn new(contents: Vec<u8>) -> Result<Self, CardRomError> {
        if !contents.len().is_power_of_two() || !(2048..=MAX_ROM).contains(&contents.len()) {
            return Err(CardRomError::Size);
        }
        let number = |at: usize| u16::from_le_bytes([contents[at], contents[at + 1]]);
        let data = usize::from(number(0x18));
        if !contents.starts_with(&[0x55, 0xaa])
            || contents.get(data..data + 4) != Some(b"PCIR")
            || data + 8 > contents.len()
        {
            return Err(CardRomError::NotARom);
        }
        let (maker, device) = (number(data + 4), number(data + 6));
        match Chip::find(maker, device) {
            Some(chip) => Ok(Self { chip, contents }),
            None => Err(CardRomError::OtherCard { maker, device }),
        }
    }

    /// The chip on the card that it belongs to
    pub(crate) fn chip(&self) -> Chip {
        self.chip
    }

    /// A part of the machine's start script, in Forth: what OpenBIOS has to know
    /// for the program in this ROM, and then the start of it. None if there is no such program.
    pub(crate) fn start_script(&self) -> Option<String> {
        let number = |at: usize| Some(u16::from_le_bytes(*self.contents.get(at..)?.first_chunk()?));
        // The kind of code: 1 is Open Firmware, and then its start is at 2 (PCI
        // binding to IEEE 1275).
        let kind = *self.contents.get(usize::from(number(0x18)?) + 0x14)?;
        let program = number(2).filter(|_| kind == 1)?;
        let bytes = self.bytes();
        let constants = format!("hex {bytes:x} constant rom-bytes {program:x} constant program ");
        Some(constants + &joined_lines(include_str!("radeon.fs")))
    }

    pub(crate) fn bytes(&self) -> u32 {
        self.contents.len() as u32
    }
}

/// Something that the Radeon does not do as the real one
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum CardProblem {
    /// Registers that are not known
    Register {
        address: u16,
        write: bool,
    },
    MemoryControllerRegister {
        number: u8,
        write: bool,
    },
    ClockRegister {
        number: u8,
        write: bool,
    },
    /// A part of the card that does not exist here
    Missing(Missing),
    /// A command with an unknown number
    Command {
        opcode: u8,
    },
    /// Commands that make no sense, or whose meaning is not known. The [`Painter`]
    /// gets the reason.
    BadCommands,
    /// The guest draws with the 3D part, and there is no [`Painter`].
    Drawing,
    /// It draws into the memory of the machine, which is not possible while the
    /// other processor may write there. The pixels are lost.
    DrawingBesideOthers,
}

impl CardProblem {
    /// As a kind, a number and whether it was a write
    pub(crate) fn to_numbers(self) -> (u8, u16, bool) {
        match self {
            Self::Register { address, write } => (0, address, write),
            Self::MemoryControllerRegister { number, write } => (1, number.into(), write),
            Self::ClockRegister { number, write } => (2, number.into(), write),
            Self::Missing(missing) => {
                let n = Missing::ALL.iter().position(|other| *other == missing);
                (3, n.unwrap_or_default() as u16, false)
            }
            Self::Command { opcode } => (4, opcode.into(), false),
            Self::BadCommands => (5, 0, false),
            Self::Drawing => (6, 0, false),
            Self::DrawingBesideOthers => (7, 0, false),
        }
    }

    pub(crate) fn from_numbers(kind: u8, number: u16, write: bool) -> Option<Self> {
        let low = number as u8;
        Some(match kind {
            0 => Self::Register {
                address: number,
                write,
            },
            1 => Self::MemoryControllerRegister { number: low, write },
            2 => Self::ClockRegister { number: low, write },
            3 => Self::Missing(*Missing::ALL.get(usize::from(number))?),
            4 => Self::Command { opcode: low },
            5 => Self::BadCommands,
            6 => Self::Drawing,
            7 => Self::DrawingBesideOthers,
            _ => return None,
        })
    }
}

/// The host bridge's table for the AGP address space
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AgpTable {
    /// Where the AGP space starts, in steps of 256 MB
    pub start: u32,
    /// Where the table is in RAM
    pub entries: u32,
    pub pages: u32,
}

const PAGE: u32 = 4096;

impl AgpTable {
    /// The address in RAM. Entries are little-endian: the page, and bit 0 if it
    /// is valid. (Darwin's AppleMacRiscAGP driver)
    fn translate(&self, address: u32, memory: &Memory) -> Option<u32> {
        let offset = address.checked_sub(self.start)?;
        let page = offset / PAGE;
        if page >= self.pages {
            return None;
        }
        let mut entry = [0; 4];
        memory.read(self.entries.checked_add(4 * page)?, &mut entry)?;
        let entry = u32::from_le_bytes(entry);
        (entry & 1 != 0).then_some(entry & !(PAGE - 1) | (offset % PAGE))
    }
}

/// Draws what the card's 3D part is told to draw.
///
/// It may keep pictures for itself, if it says so with [`device::Memory::hold`].
/// Methods return false if it cannot draw any more. Then the machine goes on
/// without it.
pub trait Painter: Send {
    fn draw(&mut self, draw: &Draw, memory: &mut CardMemory) -> bool;

    /// Puts newer pixels of these places into the card's memory. If `write` is
    /// set, the places change now, and it must read them again before it uses
    /// them.
    fn settle(&mut self, _places: Range<u32>, _write: bool, _memory: &device::Memory) -> bool {
        true
    }

    /// Copies pixels like [`Host::copy`]. `Some(false)` leaves it to the caller,
    /// and `None` means that it cannot draw any more.
    fn copy(&mut self, _copy: &PixelCopy, _memory: &device::Memory) -> Option<bool> {
        Some(false)
    }

    /// Counts pixels that are drawn from now on, beginning with zero.
    fn count_pixels(&mut self) {}

    /// How many there were, if it counts them. `None` in the outer one means that
    /// it cannot draw any more.
    fn counted(&mut self) -> Option<Option<u32>> {
        Some(None)
    }

    /// The guest wanted something that cannot be described, so nothing is drawn.
    /// `name` is one of a limited number, and `reason` may have numbers of the guest.
    fn refused(&mut self, _name: &'static str, _reason: &dyn fmt::Display) {}

    /// The contents of the memory are new, or will be. What it kept is worth
    /// nothing.
    fn forget(&mut self) {}
}

/// The addresses that the card's parts use: its own memory, and through its slot
/// that of the machine
pub struct CardMemory<'a, 'b> {
    memory: &'a mut device::Memory,
    slot: &'a mut Slot<'b>,
}

impl CardMemory<'_, '_> {
    /// Bytes that do not exist are zero.
    pub fn read(&mut self, address: u32, to: &mut [u8]) {
        self.memory.read(address, to, self.slot);
    }

    /// To be used for areas that were read before, with changes. In the memory of
    /// the machine, nobody can reserve them. So nothing is written there if another
    /// processor may have changed them since: it would lose that.
    pub fn write(&mut self, address: u32, from: &[u8]) {
        let last = address.wrapping_add(from.len().saturating_sub(1) as u32);
        if self.memory.others_run()
            && [address, last]
                .map(|at| self.memory.on_card(at))
                .contains(&None)
        {
            self.slot.problems.insert(CardProblem::DrawingBesideOthers);
            return;
        }
        self.memory.write_drawn(address, from, self.slot);
    }

    /// The memory on the card
    pub fn card(&self) -> &device::Memory {
        self.memory
    }
}

/// What the card reaches through its slot
struct Slot<'a> {
    memory: &'a Memory<'a>,
    agp: Option<AgpTable>,
    problems: &'a mut BTreeSet<CardProblem>,
    painter: &'a mut Option<Box<dyn Painter>>,
}

impl Slot<'_> {
    /// Calls `each` for every part of an area that is in one piece in RAM.
    fn split(
        &self,
        bus: Bus,
        address: u32,
        length: usize,
        mut each: impl FnMut(u32, usize, usize),
    ) {
        let mut done = 0;
        while done < length {
            let at = address.wrapping_add(done as u32);
            let count = ((PAGE - at % PAGE) as usize).min(length - done);
            let place = match bus {
                Bus::Pci => Some(at),
                Bus::Agp => self.agp.and_then(|table| table.translate(at, self.memory)),
            };
            if let Some(place) = place {
                each(place, done, count);
            }
            done += count;
        }
    }
}

impl Host for Slot<'_> {
    fn read(&mut self, bus: Bus, address: u32, to: &mut [u8]) {
        to.fill(0);
        self.split(bus, address, to.len(), |place, start, count| {
            // What is not in RAM stays zero.
            let _ = self.memory.read(place, &mut to[start..start + count]);
        });
    }

    fn write(&mut self, bus: Bus, address: u32, from: &[u8]) {
        self.split(bus, address, from.len(), |place, start, count| {
            let _ = self.memory.write(place, &from[start..start + count]);
        });
    }

    fn has(&mut self, bus: Bus, address: u32, count: usize) -> bool {
        let mut found = 0;
        self.split(bus, address, count, |place, _, count| {
            if self.memory.contains(place, count) {
                found += count;
            }
        });
        found == count
    }

    fn event(&mut self, event: card::Event, memory: &mut device::Memory) {
        if let card::Event::Draw(draw) = &event
            && let Some(mut painter) = self.painter.take()
        {
            let mut card = CardMemory { memory, slot: self };
            if painter.draw(draw, &mut card) {
                *self.painter = Some(painter);
            } else {
                memory.release();
            }
            return;
        }
        if let Some(painter) = &mut self.painter {
            match &event {
                card::Event::Undrawable(error) => painter.refused(error.name(), error),
                card::Event::Broken(broken) => painter.refused(broken.name(), &broken.name()),
                _ => {}
            }
        }
        self.problems.insert(match event {
            card::Event::Draw(_) => CardProblem::Drawing,
            card::Event::Packet { opcode, .. } => CardProblem::Command { opcode },
            card::Event::Undrawable(_) | card::Event::Broken(_) => CardProblem::BadCommands,
            // Caches, which are always empty here
            card::Event::Register { .. } => return,
            // The card does these itself.
            card::Event::CountPixels | card::Event::PixelCount { .. } => return,
        });
    }

    fn settle(&mut self, places: Range<u32>, write: bool, memory: &device::Memory) {
        // While it draws, it takes care of that itself.
        if let Some(painter) = &mut self.painter
            && !painter.settle(places, write, memory)
        {
            *self.painter = None;
            memory.release();
        }
    }

    fn copy(&mut self, copy: &PixelCopy, memory: &device::Memory) -> bool {
        let Some(painter) = &mut self.painter else {
            return false;
        };
        painter.copy(copy, memory).unwrap_or_else(|| {
            *self.painter = None;
            memory.release();
            false
        })
    }

    fn count_pixels(&mut self) {
        if let Some(painter) = &mut self.painter {
            painter.count_pixels();
        }
    }

    fn counted(&mut self, memory: &device::Memory) -> Option<u32> {
        let count = self.painter.as_mut()?.counted();
        if count.is_none() {
            *self.painter = None;
            memory.release();
        }
        count.flatten()
    }

    fn notice(&mut self, notice: Notice) {
        self.problems.insert(match notice {
            Notice::UnknownRegister {
                space,
                address,
                written,
            } => {
                let write = written.is_some();
                let number = address as u8;
                match space {
                    Space::Direct => CardProblem::Register {
                        address: address as u16,
                        write,
                    },
                    Space::MemoryController => {
                        CardProblem::MemoryControllerRegister { number, write }
                    }
                    Space::Clock => CardProblem::ClockRegister { number, write },
                }
            }
            Notice::Missing(missing) => CardProblem::Missing(missing),
        });
    }
}

/// The areas of the card that the guest can place
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Area {
    Registers,
    Ports,
    Rom,
}

pub struct Graphics {
    radeon: Radeon,
    rom: CardRom,
    problems: BTreeSet<CardProblem>,
    painter: Option<Box<dyn Painter>>,
}

impl Graphics {
    /// The card that the ROM belongs to. `memory` has the size for its chip.
    pub fn new(rom: CardRom, memory: Arc<Ram>) -> Self {
        Self {
            radeon: Radeon::with_memory(rom.chip, memory, rom.chip.memory_bytes()),
            rom,
            problems: BTreeSet::new(),
            painter: None,
        }
    }

    pub fn set_painter(&mut self, painter: Box<dyn Painter>) {
        self.painter = Some(painter);
    }

    pub fn rom(&self) -> &CardRom {
        &self.rom
    }

    /// Lets the painter put all that it has into the card's memory.
    pub fn settle(&mut self) {
        let memory = self.radeon.memory();
        if let Some(painter) = &mut self.painter
            && !painter.settle(0..memory.bytes(), false, memory)
        {
            self.painter = None;
            memory.release();
        }
    }

    /// Resets everything but the contents of the memory.
    pub fn restart(&mut self) {
        self.settle();
        if let Some(painter) = &mut self.painter {
            painter.forget();
        }
        self.radeon.restart();
    }

    /// The base addresses of the memory and the registers
    pub fn set_bases(&mut self, bases: [u32; 2]) {
        let [memory, registers] = bases;
        self.radeon.set_bases(memory, registers);
    }

    pub fn set_agp_command(&mut self, command: u32) {
        self.radeon.set_agp_command(command);
    }

    pub fn start_recording(&mut self) {
        self.radeon.start_recording();
    }

    pub fn take_recording(&mut self) -> Option<Recording> {
        self.radeon.take_recording()
    }

    pub fn access(
        &mut self,
        area: Area,
        offset: u32,
        access: Access,
        now: u64,
        memory: &Memory,
        agp: Option<AgpTable>,
    ) {
        let mut slot = Slot {
            memory,
            agp,
            problems: &mut self.problems,
            painter: &mut self.painter,
        };
        let (radeon, slot, now) = (&mut self.radeon, &mut slot, now * NS_PER_TICK);
        match (area, access) {
            (Area::Registers, Access::Read(data)) => {
                radeon.read_registers(offset, data, now, slot);
            }
            (Area::Registers, Access::Write(data)) => {
                radeon.write_registers(offset, data, now, slot);
            }
            (Area::Ports, Access::Read(data)) => {
                radeon.read_port(offset % PORT_AREA_BYTES, data, now, slot);
            }
            (Area::Ports, Access::Write(data)) => {
                radeon.write_port(offset % PORT_AREA_BYTES, data, now, slot);
            }
            (Area::Rom, Access::Read(data)) => {
                for (at, byte) in (offset as usize..).zip(data) {
                    *byte = self.rom.contents.get(at).copied().unwrap_or(0xff);
                }
            }
            (Area::Rom, Access::Write(_)) => {}
        }
    }

    /// What processors may do without asking. It stays the same one for ever.
    pub fn permits(&self) -> &Arc<Permits> {
        self.radeon.permits()
    }

    /// See [`Radeon::plain_page`].
    #[cfg(debug_assertions)]
    pub fn plain_page(&self, offset: u32, write: bool) -> Option<u32> {
        self.radeon.plain_page(offset, write)
    }

    /// See [`Radeon::has_view_change`].
    pub fn has_view_change(&self) -> bool {
        self.radeon.has_view_change()
    }

    /// See [`Radeon::take_view_change`].
    pub fn take_view_change(&mut self) -> bool {
        self.radeon.take_view_change()
    }

    pub fn access_memory(&mut self, offset: u32, access: Access, memory: &Memory) {
        let mut slot = Slot {
            memory,
            // The card's memory needs no way out of the card.
            agp: None,
            problems: &mut self.problems,
            painter: &mut self.painter,
        };
        match access {
            Access::Read(data) => self.radeon.read_memory(offset, data, &mut slot),
            Access::Write(data) => self.radeon.write_memory(offset, data, &mut slot),
        }
    }

    /// Goes on with what takes time. `now` is in ticks of the time base.
    pub fn update(&mut self, now: u64, memory: &Memory, agp: Option<AgpTable>) {
        let mut slot = Slot {
            memory,
            agp,
            problems: &mut self.problems,
            painter: &mut self.painter,
        };
        self.radeon.update(now * NS_PER_TICK, &mut slot);
    }

    /// The first tick at which `update` has something to do
    pub fn deadline(&self) -> Option<u64> {
        Some(self.radeon.deadline()?.div_ceil(NS_PER_TICK))
    }

    pub fn interrupt(&self) -> bool {
        self.radeon.interrupt()
    }

    /// What did not work since the last call
    pub fn take_problems(&mut self) -> BTreeSet<CardProblem> {
        std::mem::take(&mut self.problems)
    }

    /// Width and height of the picture, if there is one
    pub fn size(&self) -> Option<[usize; 2]> {
        let size = (0..2).find_map(|head| self.radeon.size(head))?;
        Some(size.map(|n| n as usize))
    }

    /// Brings a shot of the first head that is on up to date.
    pub fn take(&mut self, shot: &mut Shot, memory: &Memory, agp: Option<AgpTable>) {
        let mut slot = Slot {
            memory,
            agp,
            problems: &mut self.problems,
            painter: &mut self.painter,
        };
        let head = (0..2).find(|head| self.radeon.size(*head).is_some());
        self.radeon.take(head.unwrap_or(0), shot, &mut slot);
    }
}

/// The contents of the card's memory are not part of this.
impl State for Graphics {
    fn save(&self, to: &mut Writer) {
        let Self {
            radeon,
            rom,
            // Each access hands them on.
            problems: _,
            // `settle` puts everything it has into the memory before.
            painter: _,
        } = self;
        to.section("graphics", 1, |to| {
            to.bytes(&rom.contents);
            radeon.save(to);
        });
    }

    /// The ROM becomes that of the saved machine, like its firmware.
    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("graphics", 1, |from, _| {
            let rom = from.bytes(MAX_ROM)?;
            from.check_same(
                rom.len() == self.rom.contents.len(),
                "size of the card's ROM",
            )?;
            let rom = CardRom::new(rom).map_err(|_| from.invalid("ROM of the card"))?;
            from.check_same(rom.chip == self.rom.chip, "graphics card")?;
            self.rom = rom;
            self.radeon.restore(from)?;
            self.radeon.memory().release();
            if let Some(painter) = &mut self.painter {
                painter.forget();
            }
            self.problems.clear();
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_card_knows_what_memory_there_is() {
        let ram = Ram::new(8 * PAGE as usize);
        let memory = Memory {
            ram: &ram,
            bytes: 8 * PAGE,
        };
        // The table is in page 0: two pages of RAM, one that is not valid, and one
        // behind the end of the RAM.
        let entries = [3 * PAGE + 1, 7 * PAGE + 1, 5 * PAGE, 8 * PAGE + 1];
        for (at, entry) in (0..).step_by(4).zip(entries) {
            memory.write(at, &entry.to_le_bytes()).unwrap();
        }
        let start = 0x8000_0000;
        let mut slot = Slot {
            memory: &memory,
            agp: Some(AgpTable {
                start,
                pages: 4,
                entries: 0,
            }),
            problems: &mut BTreeSet::new(),
            painter: &mut None,
        };
        let page = PAGE as usize;
        assert!(slot.has(Bus::Agp, start, 2 * page));
        assert!(!slot.has(Bus::Agp, start, 2 * page + 1));
        assert!(!slot.has(Bus::Agp, start + 3 * PAGE, 4));
        assert!(!slot.has(Bus::Agp, start + 4 * PAGE, 4));
        assert!(slot.has(Bus::Pci, 8 * PAGE - 4, 4));
        assert!(!slot.has(Bus::Pci, 8 * PAGE - 4, 5));
    }

    #[test]
    fn roms_of_other_cards_are_refused() {
        let mut rom = vec![0; 4096];
        assert_eq!(CardRom::new(vec![0; 5000]), Err(CardRomError::Size));
        assert_eq!(CardRom::new(rom.clone()), Err(CardRomError::NotARom));
        rom[..2].copy_from_slice(&[0x55, 0xaa]);
        rom[0x18] = 0x1c;
        rom[0x1c..0x24].copy_from_slice(b"PCIR\x02\x10\x59\x51");
        let (maker, device) = (0x1002, 0x5159);
        let other = CardRomError::OtherCard { maker, device };
        assert_eq!(CardRom::new(rom.clone()), Err(other));
        let text = other.to_string();
        assert!(
            text.ends_with("1002:5159 instead of 1002:4e44 or 1002:4966"),
            "{text}"
        );
        for chip in Chip::ALL {
            rom[0x22..0x24].copy_from_slice(&chip.device().to_le_bytes());
            let rom = CardRom::new(rom.clone()).unwrap();
            assert_eq!((rom.chip(), rom.start_script()), (chip, None));
        }
        // A program for Open Firmware at 40
        (rom[2], rom[0x30]) = (0x40, 1);
        let script = CardRom::new(rom.clone()).unwrap().start_script().unwrap();
        assert!(script.starts_with("hex 1000 constant rom-bytes 40 constant program dev /"));
        assert!(script.ends_with("end-package") && !script.contains(['\\', '\n']));
        // The header points behind the end.
        rom[0x18..0x1a].fill(0xff);
        assert_eq!(CardRom::new(rom), Err(CardRomError::NotARom));
    }

    #[test]
    fn problems_can_be_saved() {
        let write = true;
        let mut problems = vec![
            CardProblem::Register {
                address: 0x1234,
                write,
            },
            CardProblem::MemoryControllerRegister { number: 5, write },
            CardProblem::ClockRegister { number: 6, write },
            CardProblem::Command { opcode: 7 },
            CardProblem::BadCommands,
            CardProblem::Drawing,
            CardProblem::DrawingBesideOthers,
        ];
        problems.extend(Missing::ALL.map(CardProblem::Missing));
        for problem in problems {
            let (kind, number, write) = problem.to_numbers();
            assert_eq!(
                CardProblem::from_numbers(kind, number, write),
                Some(problem)
            );
        }
        assert_eq!(CardProblem::from_numbers(3, 100, false), None);
        assert_eq!(CardProblem::from_numbers(8, 0, false), None);
    }
}
