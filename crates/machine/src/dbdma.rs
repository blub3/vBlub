//! KeyLargo's descriptor-based DMA. A channel executes a list of commands in
//! RAM, most of which move data between RAM and a device.
//!
//! NetBSD's sys/arch/macppc/dev/dbdma.h describes registers and commands.
//! Everything is little-endian.

use crate::{board::Access, disk_wait::DiskWait};
use vblub_ppc::Ram;
use vblub_state::{Reader, State, StateError, Writer};

// Control and status register. The low byte is free for the driver's use.
const RUN: u32 = 1 << 15;
const PAUSE: u32 = 1 << 14;
const FLUSH: u32 = 1 << 13;
const WAKE: u32 = 1 << 12;
const DEAD: u32 = 1 << 11;
const ACTIVE: u32 = 1 << 10;
const BRANCH_TAKEN: u32 = 1 << 8;
const WRITABLE: u32 = RUN | PAUSE | FLUSH | WAKE | 0xff;

// Kinds of command
const OUTPUT_MORE: u16 = 0;
const OUTPUT_LAST: u16 = 1;
const INPUT_MORE: u16 = 2;
const INPUT_LAST: u16 = 3;
const STORE: u16 = 4;
const LOAD: u16 = 5;
const NOTHING: u16 = 6;
const STOP: u16 = 7;

/// Address space of a command that is the device's stream of data
const STREAM: u16 = 0;
const SYSTEM_MEMORY: u16 = 6;

/// A list with so many commands that move no data, in one go, is taken for a mistake.
/// Data between them do not help: a byte now and then would make it go on for minutes.
const MAX_IDLE_COMMANDS: u32 = 100_000;

/// RAM as devices see it
pub struct Memory<'a> {
    pub ram: &'a Ram,
    pub bytes: u32,
}

impl Memory<'_> {
    pub fn contains(&self, address: u32, length: usize) -> bool {
        u64::from(address) + length as u64 <= u64::from(self.bytes)
    }

    /// Returns None if part of it is not in RAM.
    pub fn read(&self, address: u32, data: &mut [u8]) -> Option<()> {
        if !self.contains(address, data.len()) {
            return None;
        }
        self.ram.copy_to(address, data).ok()
    }

    pub fn write(&self, address: u32, data: &[u8]) -> Option<()> {
        if !self.contains(address, data.len()) {
            return None;
        }
        self.ram.load(address, data).ok()
    }
}

/// The device at the other end of a channel
pub trait Device {
    /// Up to `limit` bytes that the device has ready
    fn take(&mut self, limit: usize) -> Vec<u8>;
    /// How many bytes the device wants
    fn wanted(&self) -> usize;
    /// Not more than it wants
    fn give(&mut self, data: &[u8]);
    /// Its register at `address`, if commands can load it
    fn register(&self, _address: u32) -> Option<u32> {
        None
    }
}

/// For channels whose device does not exist yet
pub struct NoDevice;

impl Device for NoDevice {
    fn take(&mut self, _: usize) -> Vec<u8> {
        vec![]
    }

    fn wanted(&self) -> usize {
        0
    }

    fn give(&mut self, _: &[u8]) {}
}

struct Command {
    kind: u16,
    space: u16,
    /// Conditions: interrupt, branch, wait
    conditions: [u16; 3],
    /// Where the next data go
    address: u32,
    argument: u32,
    /// Bytes still to move
    left: u16,
}

#[derive(Default)]
pub struct Channel {
    /// All but `ACTIVE`
    status: u32,
    /// Has commands to execute, though it may be paused
    active: bool,
    pointer: u32,
    /// Selections for the conditions, in their order
    selections: [u32; 3],
    current: Option<Command>,
    interrupt: bool,
}

impl Channel {
    /// Returns false if there is no such register. `run` must follow.
    pub fn access(&mut self, offset: u32, access: Access, memory: &Memory) -> bool {
        if !offset.is_multiple_of(4) {
            return false;
        }
        match access {
            Access::Read(data) => {
                let value = match offset {
                    0x04 => self.visible_status(),
                    0x0c => self.pointer,
                    0x10..=0x18 => self.selections[offset as usize / 4 - 4],
                    _ => 0,
                };
                let Ok(data) = <&mut [u8; 4]>::try_from(data) else {
                    return false;
                };
                *data = value.to_le_bytes();
            }
            Access::Write(data) => {
                let Ok(data) = <[u8; 4]>::try_from(data) else {
                    return false;
                };
                let value = u32::from_le_bytes(data);
                match offset {
                    0x00 => self.control(value, memory),
                    0x0c if !self.active => self.pointer = value & !15,
                    0x10..=0x18 => self.selections[offset as usize / 4 - 4] = value,
                    _ => {}
                }
            }
        }
        true
    }

    fn visible_status(&self) -> u32 {
        self.status | if self.is_running() { ACTIVE } else { 0 }
    }

    /// The upper half of `value` selects the bits to change.
    fn control(&mut self, value: u32, memory: &Memory) {
        let mask = value >> 16 & WRITABLE;
        let old = self.status;
        self.status = old & !mask | value & mask;
        let flush = self.status & FLUSH != 0;
        self.status &= !FLUSH;
        if flush {
            // Data are never held back, only the count of what is missing.
            if let Some(command) = &self.current
                && matches!(command.kind, INPUT_MORE | INPUT_LAST)
            {
                let left = command.left;
                self.write_status(left, memory);
            }
        }
        let started = self.status & RUN != 0 && old & RUN == 0;
        let woken = self.status & WAKE != 0;
        self.status &= !WAKE;
        if self.status & RUN == 0 {
            self.status &= !(DEAD | BRANCH_TAKEN);
            self.active = false;
            self.current = None;
        } else if (started || woken) && self.status & DEAD == 0 {
            self.active = true;
        }
    }

    /// Whether the channel has requested an interrupt since the last call
    pub fn take_interrupt(&mut self) -> bool {
        std::mem::take(&mut self.interrupt)
    }

    /// Fills in what the channel knows about a command of its drive that takes too
    /// long.
    pub fn describe_wait(&self, memory: &Memory, wait: DiskWait) -> DiskWait {
        let word = |address| {
            let mut bytes = [0; 4];
            // Zeros are as good as anything where nothing is.
            let _ = memory.read(address, &mut bytes);
            u32::from_le_bytes(bytes)
        };
        // Each has 16 bytes, and its end is in the last four.
        let before = word(self.pointer.wrapping_sub(4));
        DiskWait {
            channel_status: self.visible_status(),
            descriptor: [self.pointer, word(self.pointer), before],
            ..wait
        }
    }

    /// Whether it executes commands, or waits for the device to go on
    pub fn is_running(&self) -> bool {
        self.active && self.status & PAUSE == 0
    }

    /// How many bytes the command still has to move that waits for the device
    pub fn left(&self) -> Option<u16> {
        let command = self.current.as_ref()?;
        self.is_running().then_some(command.left)
    }

    /// Executes commands until the channel stops or has to wait.
    pub fn run(&mut self, memory: &Memory, device: &mut impl Device) {
        let mut idle = 0;
        while self.is_running() {
            let progress = self.step(memory, device, &mut idle);
            if progress.is_none() || idle > MAX_IDLE_COMMANDS {
                self.status |= DEAD;
                self.active = false;
                self.current = None;
            } else if progress == Some(false) {
                break;
            }
        }
    }

    /// Does one command, or as much as possible. Returns whether it is
    /// complete, or None if it is invalid.
    fn step(&mut self, memory: &Memory, device: &mut impl Device, idle: &mut u32) -> Option<bool> {
        let mut command = match self.current.take() {
            Some(command) => command,
            None => self.fetch(memory)?,
        };
        let before = *idle;
        *idle += 1;
        match command.kind {
            STOP => {
                self.active = false;
                return Some(true);
            }
            NOTHING => {}
            STORE | LOAD => {
                if command.space != SYSTEM_MEMORY {
                    return None;
                }
                let length = match command.left & 7 {
                    4.. => 4,
                    2.. => 2,
                    _ => 1,
                };
                if command.kind == STORE {
                    let bytes = command.argument.to_le_bytes();
                    memory.write(command.address, &bytes[..length])?;
                } else {
                    let mut bytes = [0; 4];
                    let loaded = memory.read(command.address, &mut bytes[..length]);
                    if loaded.is_none() {
                        let register = device.register(command.address)?.to_le_bytes();
                        bytes[..length].copy_from_slice(&register[..length]);
                    }
                    memory.write(self.pointer + 8, &bytes)?;
                }
                command.left = 0;
            }
            _ if command.space != STREAM => return None,
            kind @ (OUTPUT_MORE | OUTPUT_LAST | INPUT_MORE | INPUT_LAST) => {
                while command.left != 0 {
                    let limit = usize::from(command.left);
                    let moved = if matches!(kind, INPUT_MORE | INPUT_LAST) {
                        let data = device.take(limit);
                        memory.write(command.address, &data)?;
                        data.len()
                    } else {
                        let mut data = vec![0; limit.min(device.wanted())];
                        memory.read(command.address, &mut data)?;
                        device.give(&data);
                        data.len()
                    };
                    if moved == 0 {
                        self.current = Some(command);
                        return Some(false);
                    }
                    *idle = before;
                    command.address = command.address.wrapping_add(moved as u32);
                    command.left -= moved as u16;
                }
            }
            _ => return None,
        }
        let [interrupt, branch, wait] = [0, 1, 2].map(|n| self.condition(command.conditions[n], n));
        if wait {
            // Repeating the rest of a command does no harm.
            self.current = Some(command);
            return Some(false);
        }
        self.status &= !BRANCH_TAKEN;
        if branch {
            self.status |= BRANCH_TAKEN;
        }
        self.write_status(command.left, memory)?;
        self.interrupt |= interrupt;
        self.pointer = if branch {
            command.argument & !15
        } else {
            self.pointer.wrapping_add(16)
        };
        Some(true)
    }

    fn fetch(&self, memory: &Memory) -> Option<Command> {
        let mut bytes = [0; 12];
        memory.read(self.pointer, &mut bytes)?;
        let half = |at| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
        let word = |at| u32::from(half(at)) | u32::from(half(at + 2)) << 16;
        let command = half(2);
        let kind = command >> 12;
        (kind <= STOP).then(|| Command {
            kind,
            space: command >> 8 & 7,
            conditions: [command >> 4 & 3, command >> 2 & 3, command & 3],
            address: word(4),
            argument: word(8),
            left: half(0),
        })
    }

    /// Fills in the end of the current command.
    fn write_status(&self, left: u16, memory: &Memory) -> Option<()> {
        let status = self.visible_status() << 16 | u32::from(left);
        memory.write(self.pointer.checked_add(12)?, &status.to_le_bytes())
    }

    fn condition(&self, when: u16, n: usize) -> bool {
        let selection = self.selections[n];
        let met = (self.status ^ selection) & (selection >> 16) & 0xff == 0;
        match when {
            0 => false,
            1 => met,
            2 => !met,
            _ => true,
        }
    }
}

impl State for Channel {
    fn save(&self, to: &mut Writer) {
        let Self {
            status,
            active,
            pointer,
            selections,
            current,
            interrupt,
        } = self;
        to.section("dma-channel", 1, |to| {
            to.u32(*status);
            to.bool(*active);
            to.u32(*pointer);
            to.u32s(selections);
            to.option(current.as_ref(), |to, command| {
                let Command {
                    kind,
                    space,
                    conditions,
                    address,
                    argument,
                    left,
                } = command;
                to.u16(*kind);
                to.u16(*space);
                to.u16s(conditions);
                to.u32(*address);
                to.u32(*argument);
                to.u16(*left);
            });
            to.bool(*interrupt);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("dma-channel", 1, |from, _| {
            *self = Self {
                status: from.u32()?,
                active: from.bool()?,
                pointer: from.u32()?,
                selections: from.u32s()?,
                current: from.option(|from| {
                    Ok(Command {
                        kind: from.u16()?,
                        space: from.u16()?,
                        conditions: from.u16s()?,
                        address: from.u32()?,
                        argument: from.u32()?,
                        left: from.u16()?,
                    })
                })?,
                interrupt: from.bool()?,
            };
            // Commands are aligned, so sums within one cannot overflow.
            from.check(self.pointer & 15 == 0, "address of a DMA command")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_ppc::Bus;
    use vblub_state::testing;

    /// Sends the bytes it has, and wants as many as `wanted` says.
    #[derive(Default)]
    struct Endpoint {
        ready: Vec<u8>,
        wanted: usize,
        received: Vec<u8>,
    }

    impl Device for Endpoint {
        fn take(&mut self, limit: usize) -> Vec<u8> {
            self.ready.drain(..limit.min(self.ready.len())).collect()
        }

        fn wanted(&self) -> usize {
            self.wanted
        }

        fn give(&mut self, data: &[u8]) {
            self.wanted -= data.len();
            self.received.extend(data);
        }

        fn register(&self, address: u32) -> Option<u32> {
            (address == REGISTER).then_some(0x1234_5678)
        }
    }

    const LIST: u32 = 0x100;
    const REGISTER: u32 = 0x8000_0010;

    struct Setup {
        ram: Ram,
        channel: Channel,
        device: Endpoint,
    }

    impl Setup {
        /// Commands as (command, count, address, argument)
        fn new(list: &[(u16, u16, u32, u32)]) -> Self {
            let ram = Ram::new(0x1000);
            for (n, &(command, count, address, argument)) in list.iter().enumerate() {
                let mut bytes = count.to_le_bytes().to_vec();
                bytes.extend(command.to_le_bytes());
                bytes.extend(address.to_le_bytes());
                bytes.extend(argument.to_le_bytes());
                ram.load(LIST + 16 * n as u32, &bytes).unwrap();
            }
            let mut setup = Self {
                ram,
                channel: Channel::default(),
                device: Endpoint::default(),
            };
            setup.write(0x0c, LIST);
            setup
        }

        fn write(&mut self, offset: u32, value: u32) {
            let memory = Memory {
                ram: &self.ram,
                bytes: 0x1000,
            };
            let access = Access::Write(&value.to_le_bytes());
            assert!(self.channel.access(offset, access, &memory));
            self.channel.run(&memory, &mut self.device);
        }

        fn set(&mut self, bits: u32) {
            self.write(0, bits << 16 | bits);
        }

        fn clear(&mut self, bits: u32) {
            self.write(0, bits << 16);
        }

        fn status(&self) -> u32 {
            self.channel.visible_status()
        }

        /// Status and remaining bytes that command `n` was completed with
        fn result(&self, n: u32) -> (u32, u32) {
            let word = self.ram.read_u32(LIST + 16 * n + 12).unwrap().swap_bytes();
            (word >> 16, word & 0xffff)
        }
    }

    #[test]
    fn data_are_scattered_and_gathered() {
        let mut setup = Setup::new(&[
            (INPUT_MORE << 12, 3, 0x205, 0),
            (INPUT_LAST << 12 | 3 << 4, 2, 0x301, 0),
            (OUTPUT_LAST << 12, 4, 0x204, 0),
            (STOP << 12, 0, 0, 0),
        ]);
        setup.device.ready = vec![1, 2, 3, 4];
        setup.set(RUN);
        // One byte is missing.
        assert_eq!(setup.status(), RUN | ACTIVE);
        assert_eq!(setup.result(0), (RUN | ACTIVE, 0));
        assert_eq!(setup.result(1), (0, 0));
        assert!(!setup.channel.take_interrupt());
        setup.set(FLUSH);
        assert_eq!(setup.result(1), (RUN | ACTIVE, 1));
        assert_eq!(setup.status(), RUN | ACTIVE);

        setup.device.ready = vec![5];
        setup.device.wanted = 4;
        setup.set(0);
        assert!(setup.channel.take_interrupt());
        assert_eq!(setup.ram.read_u32(0x204), Ok(0x0001_0203));
        assert_eq!(setup.ram.read_u32(0x300), Ok(0x0004_0500));
        assert_eq!(setup.device.received, [0, 1, 2, 3]);
        assert_eq!(setup.status(), RUN);
        assert_eq!(setup.channel.pointer, LIST + 48);
    }

    #[test]
    fn stopped_channel_continues_when_woken() {
        let mut setup = Setup::new(&[(STOP << 12, 0, 0, 0), (STOP << 12, 0, 0, 0)]);
        setup.set(RUN);
        assert_eq!(setup.status(), RUN);
        // The driver replaces the command that stopped it.
        setup.ram.load(LIST + 3, &[(NOTHING << 4) as u8]).unwrap();
        setup.set(WAKE);
        assert_eq!(setup.channel.pointer, LIST + 16);
        assert_eq!(setup.status(), RUN);
        setup.clear(RUN);
        assert_eq!(setup.status(), 0);
    }

    #[test]
    fn conditions_compare_the_drivers_bits() {
        // Waits while bit 0 is clear, then branches if bit 1 is set.
        let command = NOTHING << 12 | 1 << 2 | 2;
        for (bits, target) in [(1, LIST + 16), (3, LIST + 32)] {
            let mut setup = Setup::new(&[
                (command, 0, 0, LIST + 32),
                (STOP << 12, 0, 0, 0),
                (STOP << 12, 0, 0, 0),
            ]);
            setup.write(0x14, 2 << 16 | 2);
            setup.write(0x18, 1 << 16 | 1);
            setup.set(RUN);
            assert_eq!(
                (setup.status(), setup.channel.pointer),
                (RUN | ACTIVE, LIST)
            );
            setup.set(bits);
            assert_eq!(setup.channel.pointer, target);
            let taken = if bits == 3 { BRANCH_TAKEN } else { 0 };
            assert_eq!(setup.status(), RUN | bits | taken);
        }
    }

    #[test]
    fn words_are_stored_and_loaded() {
        let system = SYSTEM_MEMORY << 8;
        let mut setup = Setup::new(&[
            (STORE << 12 | system, 2, 0x200, 0x1234_5678),
            (LOAD << 12 | system, 4, 0x200, 0),
            (LOAD << 12 | system, 4, REGISTER, 0),
            (LOAD << 12 | system, 2, REGISTER, 0),
            (STOP << 12, 0, 0, 0),
        ]);
        setup.set(RUN);
        assert_eq!(setup.ram.read_u32(0x200), Ok(0x7856_0000));
        assert_eq!(setup.ram.read_u32(LIST + 24), Ok(0x7856_0000));
        assert_eq!(setup.ram.read_u32(LIST + 40), Ok(0x7856_3412));
        assert_eq!(setup.ram.read_u32(LIST + 56), Ok(0x7856_0000));
    }

    #[test]
    fn pause_holds_the_channel() {
        let mut setup = Setup::new(&[(INPUT_LAST << 12, 1, 0x200, 0), (STOP << 12, 0, 0, 0)]);
        setup.set(RUN);
        setup.set(PAUSE);
        setup.device.ready = vec![7];
        setup.set(0);
        assert_eq!(setup.status(), RUN | PAUSE);
        setup.clear(PAUSE);
        assert_eq!(setup.ram.read_u8(0x200), Ok(7));
        assert_eq!(setup.status(), RUN);
    }

    #[test]
    fn mistakes_stop_the_channel() {
        for command in [
            (INPUT_LAST << 12, 2, 0xfff, 0),
            (INPUT_LAST << 12, 2, u32::MAX, 0),
            (INPUT_LAST << 12 | 1 << 8, 2, 0x200, 0),
            (LOAD << 12 | SYSTEM_MEMORY << 8, 4, REGISTER + 4, 0),
            (8 << 12, 0, 0, 0),
            // Branches to itself for ever
            (NOTHING << 12 | 3 << 2, 0, 0, LIST),
            (NOTHING << 12 | 3 << 2, 0, 0, 0xffff_fff0),
        ] {
            let mut setup = Setup::new(&[command]);
            setup.device.ready = vec![1, 2];
            setup.set(RUN);
            assert_eq!(setup.status() & !BRANCH_TAKEN, RUN | DEAD, "{command:x?}");
            setup.set(WAKE);
            assert_eq!(setup.status() & !BRANCH_TAKEN, RUN | DEAD);
            setup.clear(RUN);
            assert_eq!(setup.status(), 0);
        }
    }

    /// The first command raised an interrupt, the second one waits for two of
    /// its five bytes, and the last one will branch.
    fn example() -> Setup {
        let mut setup = Setup::new(&[
            (INPUT_MORE << 12 | 3 << 4, 1, 0x200, 0),
            (INPUT_LAST << 12, 5, 0x301, 0),
            (NOTHING << 12 | 1 << 2, 0, 0, LIST + 64),
            (STOP << 12, 0, 0, 0),
            (STOP << 12, 0, 0, 0),
        ]);
        setup.write(0x14, 2 << 16 | 2);
        setup.device.ready = vec![1, 2, 3, 4];
        setup.set(RUN | 2);
        setup
    }

    #[test]
    fn restored_channel_finishes_its_command() {
        let mut original = example();
        let mut copy = example();
        copy.channel = Channel::default();
        testing::transfer(&original.channel, &mut copy.channel);
        for setup in [&mut original, &mut copy] {
            assert_eq!(setup.status(), RUN | ACTIVE | 2);
            assert!(setup.channel.take_interrupt());
            setup.device.ready = vec![5, 6, 7];
            setup.set(0);
            assert_eq!(setup.ram.read_u32(0x300), Ok(0x0002_0304));
            assert_eq!(setup.ram.read_u32(0x304), Ok(0x0506_0000));
            assert_eq!(setup.device.ready, [7]);
            assert_eq!(setup.result(1), (RUN | ACTIVE | 2, 0));
            assert_eq!(setup.channel.pointer, LIST + 64);
            assert_eq!(setup.status(), RUN | BRANCH_TAKEN | 2);
            assert!(!setup.channel.take_interrupt());
        }
    }

    #[test]
    fn damaged_state_is_harmless() {
        let mut setup = example();
        let channel = std::mem::take(&mut setup.channel);
        testing::damage(&channel, Channel::default, |channel| {
            std::mem::swap(&mut setup.channel, channel);
            setup.device.ready = vec![5; 3];
            setup.device.wanted = 3;
            setup.set(FLUSH);
        });
    }
}
