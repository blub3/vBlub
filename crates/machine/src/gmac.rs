//! UniNorth's network card, which Apple calls GMAC. It descends from Sun's GEM
//! ("GEM Gigabit Ethernet ASIC Specification").
//!
//! NetBSD's sys/dev/ic/gemreg.h names the registers, and Darwin's
//! AppleGMACEthernet driver shows which of them matter. Everything is
//! little-endian. Frames are moved at once, so buffers inside the card, pauses
//! and collisions do not exist. Not implemented either: filtering by a pattern
//! of the address, and delayed interrupts.

use crate::{TIME_BASE_HZ, board::Access, dbdma::Memory, phy::Phy};
use std::time::Duration;
use vblub_net::{MAX_FRAME_BYTES, MacAddress, Network};
use vblub_state::{Reader, State, StateError, Writer, crc32};

pub const REGISTER_BYTES: u32 = 0x20_0000;

const STATUS: u32 = 0x000c;
const INTERRUPT_MASK: u32 = 0x0010;
const ACKNOWLEDGE: u32 = 0x0014;
/// The same as `STATUS`, but reading it changes nothing.
const STATUS_ALIAS: u32 = 0x001c;
const BUS_ERRORS: u32 = 0x1000;
const RESET: u32 = 0x1010;

const TX_KICK: u32 = 0x2000;
const TX_CONFIG: u32 = 0x2004;
const TX_RING: u32 = 0x2008;
const TX_COMPLETION: u32 = 0x2100;
const TX_BUFFER_SIZE: u32 = 0x2118;

const RX_CONFIG: u32 = 0x4000;
const RX_RING: u32 = 0x4004;
const RX_KICK: u32 = 0x4100;
const RX_COMPLETION: u32 = 0x4104;
const RX_BUFFER_SIZE: u32 = 0x4120;

const TX_MAC_RESET: u32 = 0x6000;
const RX_MAC_RESET: u32 = 0x6004;
const TX_MAC_STATUS: u32 = 0x6010;
const RX_MAC_STATUS: u32 = 0x6014;
const PAUSE_STATUS: u32 = 0x6018;
/// The masks follow each other like the three registers above.
const TX_MAC_MASK: u32 = 0x6020;
const RX_MAC_MASK: u32 = 0x6024;
const TX_MAC_CONFIG: u32 = 0x6030;
const RX_MAC_CONFIG: u32 = 0x6034;
/// Three registers with 16 bits each, the end of the address first
const ADDRESS: u32 = 0x6080;
const ALTERNATE_ADDRESS: u32 = 0x608c;
/// 16 registers with 16 bits each, the end of the table first
const HASH_TABLE: u32 = 0x60c0;
const PHY_FRAME: u32 = 0x620c;
/// How the card is connected with PHYs
const PHY_CONFIG: u32 = 0x6210;

/// Start and length of the areas with registers, in bytes
const AREAS: [(u32, u32); 7] = [
    (0x0000, 0x20),  // interrupts
    (0x1000, 0x14),  // PCI
    (0x2000, 0x11c), // sending
    (0x3000, 0x14),  // waking up by a frame
    (0x4000, 0x124), // receiving
    (0x6000, 0x220), // Ethernet, PHY
    (0x9000, 0x60),  // optical fibre, which is not connected
];
const REGISTERS: usize = {
    let mut bytes = 0;
    let mut area = 0;
    while area < AREAS.len() {
        bytes += AREAS[area].1;
        area += 1;
    }
    bytes as usize / 4
};

// Status. The number of the next frame to be sent is in the bits from 19 up.
/// A frame was sent whose descriptor asked for an interrupt.
const TX_INTERRUPT: u32 = 1 << 0;
/// Everything was sent.
const TX_EMPTY: u32 = 1 << 1;
const TX_DONE: u32 = 1 << 2;
const RX_DONE: u32 = 1 << 4;
/// Reading the status clears these.
const EVENTS: u32 = 0x7f;
const TX_MAC: u32 = 1 << 14;
const RX_MAC: u32 = 1 << 15;
const BUS_ERROR: u32 = 1 << 18;
const TX_COMPLETION_SHIFT: u32 = 19;

/// In `BUS_ERRORS`
const NO_SUCH_ADDRESS: u32 = 1 << 2;

// Reset
const RESET_TX: u32 = 1 << 0;
const RESET_RX: u32 = 1 << 1;

/// In all four configurations
const ENABLE: u32 = 1 << 0;

/// In the status of either half
const FRAME_DONE: u32 = 1 << 0;
const TX_TOO_LONG: u32 = 1 << 2;

// Configuration of the receiver
const STRIP_CHECKSUM: u32 = 1 << 2;
const PROMISCUOUS: u32 = 1 << 3;
const ALL_GROUPS: u32 = 1 << 4;
const HASH_FILTER: u32 = 1 << 5;

// Descriptors to send
const LENGTH: u32 = 0x7fff;
const CHECKSUM: u32 = 1 << 29;
const LAST: u32 = 1 << 30;
const FIRST: u32 = 1 << 31;
/// In the second word
const INTERRUPT: u32 = 1 << 0;

// Descriptors to receive, second word
const PASSED_HASH: u32 = 1 << 28;
const PASSED_ALTERNATE: u32 = 1 << 29;

/// In `PHY_CONFIG`: a PHY is attached to the first pair of wires. Without this,
/// the driver of Mac OS 9 gives up although the PHY answers.
const PHY_ATTACHED: u32 = 1 << 8;

/// What a frame has at least, without its checksum
const MIN_FRAME_BYTES: usize = 60;
const BROADCAST: MacAddress = [0xff; 6];

/// Locally administered: no maker has it.
const DEFAULT_ADDRESS: MacAddress = *b"\x02\0vB\0\x01";

pub struct Gmac {
    /// What the address registers contain after a reset
    address: MacAddress,
    /// Those of all `AREAS`
    registers: [u32; REGISTERS],
    phy: Phy,
    network: Option<Box<dyn Network>>,
}

/// Position of a register in `Gmac::registers`
fn index(offset: u32) -> Option<usize> {
    let mut before = 0;
    for (start, bytes) in AREAS {
        if (start..start + bytes).contains(&offset) {
            let bytes = before + offset - start;
            return bytes.is_multiple_of(4).then_some(bytes as usize / 4);
        }
        before += bytes;
    }
    None
}

/// The sum that TCP and UDP use, without the final complement
fn sum(data: &[u8]) -> u16 {
    let words = data.chunks(2);
    let sum: u32 = words
        .map(|word| u32::from(word[0]) << 8 | u32::from(*word.get(1).unwrap_or(&0)))
        .sum();
    let sum = (sum >> 16) + (sum & 0xffff);
    ((sum >> 16) + (sum & 0xffff)) as u16
}

fn to_duration(ticks: u64) -> Duration {
    let second = u64::from(TIME_BASE_HZ);
    let nanoseconds = ticks % second * 1_000_000_000 / second;
    Duration::new(ticks / second, nanoseconds as u32)
}

/// The first tick that is not before `time`
fn to_ticks(time: Duration) -> u64 {
    let ticks = time.as_nanos() * u128::from(TIME_BASE_HZ);
    ticks.div_ceil(1_000_000_000).try_into().unwrap_or(u64::MAX)
}

/// A list of descriptors in RAM, 16 bytes each
#[derive(Clone, Copy)]
struct Ring {
    /// None if it is far beyond the RAM
    start: Option<u32>,
    entries: u32,
}

impl Ring {
    fn next(self, at: u32) -> u32 {
        (at + 1) % self.entries
    }

    fn address(self, at: u32) -> Option<u32> {
        self.start?.checked_add(at * 16)
    }

    /// Two words and the address of a buffer
    fn read(self, at: u32, memory: &Memory) -> Option<([u32; 2], u64)> {
        let mut bytes = [0; 16];
        memory.read(self.address(at)?, &mut bytes)?;
        let word = |n: usize| u32::from_le_bytes(*bytes[n..].first_chunk().unwrap());
        let buffer = u64::from(word(12)) << 32 | u64::from(word(8));
        Some(([word(0), word(4)], buffer))
    }
}

/// A frame that the guest wants to send
struct Outgoing {
    /// None if it is too long
    frame: Option<Vec<u8>>,
    interrupt: bool,
    /// The descriptor after its last one
    next: u32,
}

impl Default for Gmac {
    fn default() -> Self {
        let mut card = Self {
            address: DEFAULT_ADDRESS,
            registers: [0; REGISTERS],
            phy: Phy::default(),
            network: None,
        };
        card.reset();
        card
    }
}

impl Gmac {
    /// The state after power-on. Address and network stay.
    pub fn restart(&mut self) {
        self.phy = Phy::default();
        self.reset();
    }

    pub fn set_address(&mut self, address: MacAddress) {
        self.address = address;
        self.reset();
    }

    pub fn connect(&mut self, network: Box<dyn Network>) {
        self.network = Some(network);
    }

    fn get(&self, register: u32) -> u32 {
        index(register).map_or(0, |n| self.registers[n])
    }

    fn set(&mut self, register: u32, value: u32) {
        if let Some(n) = index(register) {
            self.registers[n] = value;
        }
    }

    fn set_bits(&mut self, register: u32, bits: u32) {
        self.set(register, self.get(register) | bits);
    }

    fn clear_bits(&mut self, register: u32, bits: u32) {
        self.set(register, self.get(register) & !bits);
    }

    fn reset(&mut self) {
        self.registers.fill(0);
        for mask in [INTERRUPT_MASK, TX_MAC_MASK, RX_MAC_MASK] {
            self.set(mask, u32::MAX);
        }
        // In units of 64 bytes: 9 KB and 20 KB
        self.set(TX_BUFFER_SIZE, 0x90);
        self.set(RX_BUFFER_SIZE, 0x140);
        // Firmware reads the address here.
        let [a, b, c, d, e, f] = self.address;
        for (register, bytes) in (ADDRESS..).step_by(4).zip([[e, f], [c, d], [a, b]]) {
            self.set(register, u16::from_be_bytes(bytes).into());
        }
    }

    /// Resets the part that moves data between RAM and card in one direction.
    fn reset_direction(&mut self, config: u32, kick: u32, completion: u32) {
        self.clear_bits(config, ENABLE);
        self.set(kick, 0);
        self.set(completion, 0);
    }

    /// Returns false if there is no such register. Mac OS 9 accesses only the
    /// bytes that a register really has, one, two or four.
    pub fn access(&mut self, offset: u32, access: Access, now: u64, memory: &Memory) -> bool {
        let register = offset & !3;
        if index(register).is_none() {
            return false;
        }
        let start = (offset & 3) as usize;
        match access {
            Access::Read(data) if start + data.len() <= 4 => {
                let value = self.read(register).to_le_bytes();
                data.copy_from_slice(&value[start..][..data.len()]);
            }
            Access::Write(data) if start + data.len() <= 4 => {
                // The other bytes stay as they are.
                let mut value = self.get(register).to_le_bytes();
                value[start..][..data.len()].copy_from_slice(data);
                self.write(register, u32::from_le_bytes(value));
                self.run(now, memory);
            }
            _ => return false,
        }
        true
    }

    fn read(&mut self, register: u32) -> u32 {
        match register {
            STATUS => {
                let status = self.status();
                self.clear_bits(STATUS, EVENTS);
                status
            }
            STATUS_ALIAS => self.status(),
            TX_MAC_STATUS | RX_MAC_STATUS | PAUSE_STATUS => {
                let status = self.get(register);
                self.set(register, 0);
                status
            }
            BUS_ERRORS => {
                self.clear_bits(STATUS, BUS_ERROR);
                let errors = self.get(BUS_ERRORS);
                self.set(BUS_ERRORS, 0);
                errors
            }
            PHY_CONFIG => self.get(PHY_CONFIG) | PHY_ATTACHED,
            _ => self.get(register),
        }
    }

    fn write(&mut self, register: u32, value: u32) {
        match register {
            STATUS | STATUS_ALIAS | BUS_ERRORS | TX_COMPLETION | RX_COMPLETION | TX_BUFFER_SIZE
            | RX_BUFFER_SIZE | TX_MAC_STATUS | RX_MAC_STATUS | PAUSE_STATUS => {}
            ACKNOWLEDGE => self.clear_bits(STATUS, value & EVENTS),
            // All resets are done at once, so these registers read as zero.
            RESET => match value & (RESET_TX | RESET_RX) {
                0 => {}
                RESET_TX => self.reset_direction(TX_CONFIG, TX_KICK, TX_COMPLETION),
                RESET_RX => self.reset_direction(RX_CONFIG, RX_KICK, RX_COMPLETION),
                _ => self.reset(),
            },
            TX_MAC_RESET if value & 1 != 0 => self.set(TX_MAC_CONFIG, 0),
            RX_MAC_RESET if value & 1 != 0 => self.set(RX_MAC_CONFIG, 0),
            TX_MAC_RESET | RX_MAC_RESET => {}
            PHY_FRAME => {
                let answer = self.access_phy(value);
                self.set(PHY_FRAME, answer);
            }
            _ => self.set(register, value),
        }
    }

    /// Transfers one register of a PHY. The request has the form in which it
    /// goes over the wires.
    fn access_phy(&mut self, request: u32) -> u32 {
        const WRITE: u32 = 1;
        const READ: u32 = 2;
        const DONE: u32 = 1 << 16;
        const DATA: u32 = 0xffff;
        let operation = request >> 28 & 3;
        let register = (request >> 18 & 31) as usize;
        // It has address 0. Nothing answers at others.
        let exists = request >> 23 & 31 == 0;
        let data = match operation {
            READ if exists => self.phy.read(register, self.network.is_some()).into(),
            READ => DATA,
            WRITE if exists => {
                self.phy.write(register, request as u16);
                request & DATA
            }
            _ => request & DATA,
        };
        request & !DATA | DONE | data
    }

    fn status(&self) -> u32 {
        let summary = |status, mask, bit| {
            let waits = self.get(status) & !self.get(mask) != 0;
            if waits { bit } else { 0 }
        };
        self.get(STATUS)
            | summary(TX_MAC_STATUS, TX_MAC_MASK, TX_MAC)
            | summary(RX_MAC_STATUS, RX_MAC_MASK, RX_MAC)
            | self.position(TX_COMPLETION, TX_CONFIG) << TX_COMPLETION_SHIFT
    }

    pub fn interrupt(&self) -> bool {
        const COMPLETION: u32 = u32::MAX << TX_COMPLETION_SHIFT;
        self.status() & !self.get(INTERRUPT_MASK) & !COMPLETION != 0
    }

    /// When `update` has something to do next
    pub fn deadline(&self) -> Option<u64> {
        // Without free descriptors, only the guest can let it go on.
        if self.is_full() {
            return None;
        }
        self.network.as_ref()?.next_event().map(to_ticks)
    }

    /// Lets the card notice that time has passed.
    pub fn update(&mut self, now: u64, memory: &Memory) {
        if self.deadline().is_some_and(|deadline| deadline <= now) {
            self.run(now, memory);
        }
    }

    /// Moves all frames that can be moved now.
    fn run(&mut self, now: u64, memory: &Memory) {
        let now = to_duration(now);
        if self.can_send() {
            self.send(now, memory);
        }
        while !self.is_full()
            && let Some(network) = &mut self.network
            && let Some(frame) = network.receive(now)
        {
            // Nobody listens otherwise, and the frame is lost.
            if self.can_receive() {
                self.receive(frame, memory);
            }
        }
    }

    fn can_send(&self) -> bool {
        self.get(TX_CONFIG) & self.get(TX_MAC_CONFIG) & ENABLE != 0
    }

    fn can_receive(&self) -> bool {
        self.get(RX_CONFIG) & self.get(RX_MAC_CONFIG) & ENABLE != 0
    }

    /// Whether a frame would have to wait for a free descriptor
    fn is_full(&self) -> bool {
        let position = |register| self.position(register, RX_CONFIG);
        self.can_receive() && position(RX_COMPLETION) == position(RX_KICK)
    }

    /// 32 to 8192 descriptors
    fn entries(&self, config: u32) -> u32 {
        32 << (self.get(config) >> 1 & 15).min(8)
    }

    /// The descriptor that a register means, which is always in the ring
    fn position(&self, register: u32, config: u32) -> u32 {
        self.get(register) % self.entries(config)
    }

    fn ring(&self, start: u32, config: u32) -> Ring {
        let in_reach = self.get(start + 4) == 0;
        Ring {
            start: in_reach.then(|| self.get(start) & !0x7ff),
            entries: self.entries(config),
        }
    }

    /// An address from the guest is not in RAM: this direction stops.
    fn stop_after_error(&mut self, config: u32) {
        self.clear_bits(config, ENABLE);
        self.set_bits(BUS_ERRORS, NO_SUCH_ADDRESS);
        self.set_bits(STATUS, BUS_ERROR);
    }

    fn send(&mut self, now: Duration, memory: &Memory) {
        let ring = self.ring(TX_RING, TX_CONFIG);
        let end = self.position(TX_KICK, TX_CONFIG);
        let mut at = self.position(TX_COMPLETION, TX_CONFIG);
        // Every frame moves `at` towards `end`, so one round is the most.
        while at != end {
            let Some(outgoing) = Self::collect(ring, at, end, memory) else {
                return self.stop_after_error(TX_CONFIG);
            };
            // The rest of the frame is yet to come.
            let Some(outgoing) = outgoing else {
                return;
            };
            match (outgoing.frame, &mut self.network) {
                (Some(frame), Some(network)) => network.send(&frame, now),
                (Some(_), None) => {}
                (None, _) => self.set_bits(TX_MAC_STATUS, TX_TOO_LONG),
            }
            at = outgoing.next;
            self.set(TX_COMPLETION, at);
            self.set_bits(TX_MAC_STATUS, FRAME_DONE);
            self.set_bits(STATUS, TX_DONE);
            if outgoing.interrupt {
                self.set_bits(STATUS, TX_INTERRUPT);
            }
            if at == end {
                self.set_bits(STATUS, TX_EMPTY);
            }
        }
    }

    /// Reads a frame from its descriptors. Returns None after a wrong address,
    /// and Some(None) if the descriptors end before the frame.
    fn collect(ring: Ring, start: u32, end: u32, memory: &Memory) -> Option<Option<Outgoing>> {
        let mut frame = Vec::new();
        let mut checksum = None;
        let mut interrupt = false;
        let mut too_long = false;
        let mut at = start;
        while at != end {
            let ([flags, more_flags], buffer) = ring.read(at, memory)?;
            at = ring.next(at);
            interrupt |= more_flags & INTERRUPT != 0;
            if flags & FIRST != 0 {
                frame.clear();
                too_long = false;
                checksum = (flags & CHECKSUM != 0).then_some(flags);
            }
            let length = (flags & LENGTH) as usize;
            too_long |= frame.len() + length > MAX_FRAME_BYTES;
            if !too_long && length > 0 {
                let before = frame.len();
                frame.resize(before + length, 0);
                memory.read(buffer.try_into().ok()?, &mut frame[before..])?;
            }
            if flags & LAST != 0 {
                if let Some(flags) = checksum {
                    insert_checksum(&mut frame, flags);
                }
                frame.resize(frame.len().max(MIN_FRAME_BYTES), 0);
                return Some(Some(Outgoing {
                    frame: (!too_long).then_some(frame),
                    interrupt,
                    next: at,
                }));
            }
        }
        Some(None)
    }

    /// Checks whether the guest wants a frame to this address. Returns the
    /// flags for its descriptor.
    fn filter(&self, to: MacAddress) -> Option<u32> {
        let config = self.get(RX_MAC_CONFIG);
        let is_group = to[0] & 1 != 0;
        if config & PROMISCUOUS != 0
            || to == BROADCAST
            || to == self.address_at(ADDRESS)
            || is_group && config & ALL_GROUPS != 0
        {
            Some(0)
        } else if to == self.address_at(ALTERNATE_ADDRESS) {
            Some(PASSED_ALTERNATE)
        } else if is_group && config & HASH_FILTER != 0 {
            // The usual checksum chooses one of 256 bits.
            let hash = crc32(&to) >> 24;
            let bits = self.get(HASH_TABLE + 4 * (15 - hash / 16));
            (bits >> (hash % 16) & 1 != 0).then_some(PASSED_HASH)
        } else {
            None
        }
    }

    fn address_at(&self, register: u32) -> MacAddress {
        let bytes = |n: u32| (self.get(register + 4 * n) as u16).to_be_bytes();
        let [[a, b], [c, d], [e, f]] = [bytes(2), bytes(1), bytes(0)];
        [a, b, c, d, e, f]
    }

    /// Gives a frame to the guest, which has a free descriptor.
    fn receive(&mut self, frame: Vec<u8>, memory: &Memory) {
        let to = frame.first_chunk().copied();
        if frame.len() <= MAX_FRAME_BYTES
            && let Some(flags) = to.and_then(|to| self.filter(to))
            && self.store(frame, flags, memory).is_none()
        {
            self.stop_after_error(RX_CONFIG);
        }
    }

    /// Returns None if an address is not in RAM.
    fn store(&mut self, mut frame: Vec<u8>, flags: u32, memory: &Memory) -> Option<()> {
        let config = self.get(RX_CONFIG);
        let offset = config >> 10 & 7;
        let sum_start = (config >> 13 & 0x7f) as usize;

        frame.resize(frame.len().max(MIN_FRAME_BYTES), 0);
        let checksum = !sum(frame.get(sum_start..).unwrap_or_default());
        if self.get(RX_MAC_CONFIG) & STRIP_CHECKSUM == 0 {
            frame.extend(crc32(&frame).to_le_bytes());
        }

        let ring = self.ring(RX_RING, RX_CONFIG);
        let at = self.position(RX_COMPLETION, RX_CONFIG);
        let ([size, _], buffer) = ring.read(at, memory)?;
        let length = frame.len() as u32;
        // Mac OS 9 gives the size 0 and gets frames on a real Mac, so the card
        // cannot take that for the limit. Guess: it writes the whole frame then.
        // That is at most 7 + MAX_FRAME_BYTES + 4 for the checksum = 1529 bytes,
        // as `receive` drops longer frames. Mac OS 9's buffers are 1536 bytes
        // apart. With a size, nothing is written beyond it.
        let size = size >> 16 & LENGTH;
        if size != 0 && offset + length > size {
            return Some(()); // The buffer is too small, and the frame is lost.
        }
        let buffer = u32::try_from(buffer).ok()?.checked_add(offset)?;
        memory.write(buffer, &frame)?;
        // Without the highest bit, the descriptor belongs to the guest.
        let words = [length << 16 | u32::from(checksum), flags];
        let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        memory.write(ring.address(at)?, &bytes)?;

        self.set(RX_COMPLETION, ring.next(at));
        self.set_bits(RX_MAC_STATUS, FRAME_DONE);
        self.set_bits(STATUS, RX_DONE);
        Some(())
    }
}

/// Completes the checksum of a frame as the flags of its descriptor say.
/// The guest has put a part of the sum into its place.
fn insert_checksum(frame: &mut [u8], flags: u32) {
    let start = (flags >> 15 & 0x3f) as usize;
    let place = (flags >> 21 & 0xff) as usize;
    if let Some(data) = frame.get(start..) {
        let checksum = !sum(data);
        if let Some(place) = frame.get_mut(place..place + 2) {
            place.copy_from_slice(&checksum.to_be_bytes());
        }
    }
}

impl State for Gmac {
    fn save(&self, to: &mut Writer) {
        let Self {
            address,
            registers,
            phy,
            network,
        } = self;
        to.section("gmac", 1, |to| {
            to.u8s(address);
            to.u32s(registers);
            phy.save(to);
            to.option(network.as_ref(), |to, network| network.save(to));
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("gmac", 1, |from, _| {
            // All values are possible: they are checked when they are used.
            self.address = from.u8s()?;
            self.registers = from.u32s()?;
            self.phy.restore(from)?;
            let is_connected = from.bool()?;
            from.check_same(is_connected == self.network.is_some(), "network")?;
            self.network
                .as_mut()
                .map_or(Ok(()), |network| network.restore(from))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_net::Isolated;
    use vblub_ppc::Ram;
    use vblub_state::testing;

    fn connected() -> Gmac {
        let mut card = Gmac::default();
        card.connect(Box::new(Isolated::new()));
        card
    }

    #[test]
    fn damaged_state_is_refused() {
        let bytes = 1 << 16;
        let ram = Ram::new(bytes as usize);
        let memory = Memory { ram: &ram, bytes };
        let mut card = connected();
        for (register, value) in [(TX_KICK, 5), (RX_KICK, 28), (RX_MAC_CONFIG, 0x3d)] {
            card.set(register, value);
        }
        for register in [TX_CONFIG, RX_CONFIG, TX_MAC_CONFIG] {
            card.set(register, 1);
        }
        testing::transfer(&card, &mut connected());
        testing::damage(&card, connected, |card| {
            for now in [0, u64::MAX] {
                card.run(now, &memory);
                card.receive(vec![1; 60], &memory);
                card.interrupt();
                card.deadline();
            }
        });
    }

    #[test]
    fn times_are_converted() {
        let second = u64::from(TIME_BASE_HZ);
        for ticks in [0, 1, 7, second - 1, second, 1 << 50] {
            assert_eq!(to_ticks(to_duration(ticks)), ticks);
        }
        assert_eq!(to_ticks(Duration::from_nanos(41)), 2);
        assert_eq!(to_ticks(Duration::MAX), u64::MAX);
    }
}
