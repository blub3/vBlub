//! ATA bus with up to two drives, as in the ATA/ATAPI-6 standard.
//!
//! Commands are carried out at once, unless a drive has a thread of its own and
//! needs longer than a moment: then it is busy.

use crate::{
    board::Access,
    dbdma,
    disc::{Disc, Reply},
    disk_wait::{DiskWait, Progress, ThreadState},
    storage::{Finished, Job, Outcome, Storage},
};
use std::{
    io::{self, Read, Seek, SeekFrom, Write},
    sync::Arc,
};
use vblub_state::{Reader, State, StateError, Writer};

/// Contents of a drive, for example a file
pub trait Image: Read + Write + Seek + Send {}

impl<T: Read + Write + Seek + Send> Image for T {}

/// A drive to connect to the machine
pub enum Drive {
    HardDisk(Box<dyn Image>),
    /// CD or DVD with sectors of 2048 bytes; it is never written.
    Disc(Box<dyn Image>),
    /// A drive for discs that is empty
    NoDisc,
}

/// Something worth telling the user
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    UnknownCommand(u8),
    UnknownPacket(u8),
    /// The host could not read or write the image.
    Image,
}

// Registers
const ERROR: usize = 1;
const COUNT: usize = 2;
const LOW: usize = 3;
const MIDDLE: usize = 4;
const HIGH: usize = 5;
const DEVICE: usize = 6;
const STATUS: usize = 7;

// Status
const BAD: u8 = 1 << 0;
const DATA_REQUEST: u8 = 1 << 3;
const SEEK_COMPLETE: u8 = 1 << 4;
const READY: u8 = 1 << 6;
const BUSY: u8 = 1 << 7;

// Error
const ABORTED: u8 = 1 << 2;
const NOT_FOUND: u8 = 1 << 4;
const UNCORRECTABLE: u8 = 1 << 6;

// Device control
const INTERRUPTS_OFF: u8 = 1 << 1;
const RESET: u8 = 1 << 2;
const SHOW_PREVIOUS: u8 = 1 << 7;

/// In the device register: the address is a sector number.
const LINEAR: u8 = 1 << 6;

// Reasons for an interrupt of a packet drive, in the count register
const PACKET: u8 = 1 << 0;
const TO_HOST: u8 = 1 << 1;

pub const SECTOR: usize = 512;
const HEADS: u32 = 16;
const SECTORS_PER_TRACK: u32 = 63;
const MAX_MULTIPLE: u8 = 16;
/// Largest number of bytes from one interrupt to the next
const MAX_BLOCK: usize = 0xfffe;
const PACKET_BYTES: usize = 12;

/// Reads `length` bytes from `position`.
pub fn read_image(image: &mut dyn Image, position: u64, length: usize) -> io::Result<Vec<u8>> {
    let mut data = vec![0; length];
    image.seek(SeekFrom::Start(position))?;
    image.read_exact(&mut data)?;
    Ok(data)
}

struct Transfer {
    data: Vec<u8>,
    position: usize,
    /// Bytes from one interrupt to the next
    block: usize,
    /// Where the current block ends
    end: usize,
}

impl Transfer {
    fn new(data: Vec<u8>, block: usize) -> Self {
        let end = block.min(data.len());
        Self {
            data,
            position: 0,
            block,
            end,
        }
    }

    /// Starts the next block. Returns false if there is none.
    fn next(&mut self) -> bool {
        self.end = (self.end + self.block).min(self.data.len());
        self.position < self.data.len()
    }
}

enum Phase {
    Idle,
    /// The host reads the data register.
    Read(Transfer),
    /// The host writes data for this sector.
    Write(Transfer, u64),
    /// The host writes a packet command.
    Packet(Vec<u8>),
    DmaRead(Transfer),
    DmaWrite(Transfer, u64),
    /// The drive is reading, writing or flushing.
    Busy(Next),
}

/// What follows when the drive has finished
#[derive(Clone, Copy)]
enum Next {
    /// The host reads the data register, with so many bytes for an interrupt.
    Read(usize),
    DmaRead,
    /// The disc has the reply to its packet.
    Reply,
    End,
    /// The drive was reset, but has too much left to do from before.
    Reset,
}

enum Contents {
    HardDisk { disk: Storage, sectors: u64 },
    Disc(Disc),
}

impl Contents {
    /// None if there is no disc
    fn storage(&mut self) -> Option<&mut Storage> {
        match self {
            Self::HardDisk { disk, .. } => Some(disk),
            Self::Disc(disc) => disc.storage(),
        }
    }
}

struct Device {
    contents: Contents,
    /// On the cable, 0 or 1
    position: usize,
    /// Written values; the status is separate, in its place is the last command
    registers: [u8; 8],
    /// Values before those, for commands with 48-bit addresses
    previous: [u8; 8],
    status: u8,
    error: u8,
    interrupt: bool,
    phase: Phase,
    /// The transfer belongs to a packet.
    in_packet: bool,
    /// Sectors per interrupt for the commands that use this
    multiple: u8,
    /// As the host set it: kind in the high bits, number in the low ones
    dma_mode: u8,
    problem: Option<Problem>,
}

impl Device {
    fn new(drive: Drive, position: usize) -> io::Result<Self> {
        let contents = match drive {
            Drive::HardDisk(mut image) => {
                let sectors = image.seek(SeekFrom::End(0))? / SECTOR as u64;
                let disk = Storage::Direct(image);
                Contents::HardDisk { disk, sectors }
            }
            Drive::Disc(image) => Contents::Disc(Disc::new(Some(image))?),
            Drive::NoDisc => Contents::Disc(Disc::new(None)?),
        };
        let mut device = Self {
            contents,
            position,
            registers: [0; 8],
            previous: [0; 8],
            status: 0,
            error: 0,
            interrupt: false,
            phase: Phase::Idle,
            in_packet: false,
            multiple: MAX_MULTIPLE,
            dma_mode: 0,
            problem: None,
        };
        device.reset();
        Ok(device)
    }

    /// Whether it is a drive for discs without one
    fn is_empty(&self) -> bool {
        matches!(&self.contents, Contents::Disc(disc) if disc.is_empty())
    }

    fn reset(&mut self) {
        self.forget_job();
        self.phase = Phase::Idle;
        self.interrupt = false;
        self.show_signature();
        // Real drives can also be busy for a while after a reset.
        if !self
            .contents
            .storage()
            .is_none_or(|disk| disk.has_room(false))
        {
            self.phase = Phase::Busy(Next::Reset);
            self.status = BUSY;
        }
    }

    /// A command that is under way has no effect on the machine any more.
    fn forget_job(&mut self) {
        if let Some(storage) = self.contents.storage() {
            storage.forget();
        }
    }

    /// The registers tell what kind of drive it is.
    fn show_signature(&mut self) {
        let (kind, status) = match self.contents {
            Contents::HardDisk { .. } => ([0, 0], READY | SEEK_COMPLETE),
            Contents::Disc(_) => ([0x14, 0xeb], 0),
        };
        self.registers[COUNT] = 1;
        self.registers[LOW] = 1;
        self.registers[MIDDLE..=HIGH].copy_from_slice(&kind);
        self.registers[DEVICE] = 0;
        self.status = status;
        self.error = 1; // no fault found
    }

    /// Ends a command. No bits in `error` mean success.
    fn finish(&mut self, error: u8) {
        self.phase = Phase::Idle;
        self.error = error;
        self.status = READY | SEEK_COMPLETE | if error != 0 { BAD } else { 0 };
        self.interrupt = true;
    }

    fn request_data(&mut self, phase: Phase, interrupt: bool) {
        self.phase = phase;
        self.error = 0;
        self.status = READY | SEEK_COMPLETE | DATA_REQUEST;
        self.interrupt = interrupt;
    }

    fn command(&mut self, command: u8) {
        let is_disc = matches!(self.contents, Contents::Disc(_));
        // Only the reset of a disc drive works meanwhile.
        if matches!(self.phase, Phase::Busy(_)) && !(is_disc && command == 0x08) {
            return;
        }
        self.registers[STATUS] = command;
        self.interrupt = false;
        self.phase = Phase::Idle;
        self.in_packet = false;
        match command {
            // NOP always fails.
            0x00 => self.finish(ABORTED),
            0x08 if is_disc => self.reset(),
            0xa0 if is_disc => {
                self.registers[COUNT] = PACKET;
                self.request_data(Phase::Packet(vec![]), false);
            }
            0xa1 if is_disc => self.identify(),
            // It is not a hard disk, but says so.
            0x20 | 0xec if is_disc => {
                self.show_signature();
                self.finish(ABORTED);
            }
            0xec => self.identify(),
            0xa1 => self.finish(ABORTED),
            0xef => self.set_features(),
            0xe5 => {
                self.registers[COUNT] = 0xff; // active
                self.finish(0);
            }
            // Idle, standby, sleep
            0xe0..=0xe3 | 0xe6 => self.finish(0),
            _ if is_disc => self.unknown(command),
            0x20 | 0x21 => self.read(false, 1),
            0x24 => self.read(true, 1),
            0xc4 => self.read(false, self.multiple),
            0x29 => self.read(true, self.multiple),
            0xc8 | 0xc9 => self.read_dma(false),
            0x25 => self.read_dma(true),
            0x30 | 0x31 => self.write(false, 1),
            0x34 => self.write(true, 1),
            0xc5 => self.write(false, self.multiple),
            0x39 => self.write(true, self.multiple),
            0xca | 0xcb => self.write_dma(false),
            0x35 => self.write_dma(true),
            // Verify, seek
            0x40 | 0x41 | 0x70 => self.check_address(false),
            0x42 => self.check_address(true),
            // Recalibrate
            0x10..=0x1f => self.finish(0),
            // The size of tracks can only be set to what it is.
            0x91 => {
                let same = u32::from(self.registers[COUNT]) == SECTORS_PER_TRACK
                    && u32::from(self.registers[DEVICE] & 15) == HEADS - 1;
                self.finish(if same { 0 } else { ABORTED });
            }
            0xc6 => {
                let count = self.registers[COUNT];
                if count.is_power_of_two() && count <= MAX_MULTIPLE {
                    self.multiple = count;
                    self.finish(0);
                } else {
                    self.finish(ABORTED);
                }
            }
            // Flush
            0xe7 | 0xea => self.start(Job::Flush, Next::End),
            // The highest sector number
            0xf8 => self.show_capacity(false),
            0x27 => self.show_capacity(true),
            _ => self.unknown(command),
        }
    }

    fn unknown(&mut self, command: u8) {
        self.problem = Some(Problem::UnknownCommand(command));
        self.finish(ABORTED);
    }

    /// Reads or writes the contents.
    fn start(&mut self, job: Job, next: Next) {
        let Some(storage) = self.contents.storage() else {
            return;
        };
        if let Some(outcome) = storage.start(job) {
            self.go_on(outcome, next);
        } else {
            self.phase = Phase::Busy(next);
            self.status = BUSY;
        }
    }

    /// The contents were read or written.
    fn go_on(&mut self, outcome: Outcome, next: Next) {
        match (outcome, next) {
            (outcome, Next::Reply) => {
                if let Contents::Disc(disc) = &mut self.contents {
                    let reply = disc.finish_read(outcome, &mut self.problem);
                    self.reply(reply);
                }
            }
            (Err(_), _) => {
                self.problem = Some(Problem::Image);
                self.finish(UNCORRECTABLE);
            }
            (Ok(data), Next::Read(block)) => {
                self.request_data(Phase::Read(Transfer::new(data, block)), true);
            }
            (Ok(data), Next::DmaRead) => {
                self.request_data(Phase::DmaRead(Transfer::new(data, 0)), false);
            }
            (Ok(_), Next::End) => self.finish(0),
            (Ok(_), Next::Reset) => self.reset(),
        }
    }

    /// Goes on with a command if the drive has finished, or waits until it has.
    /// Returns whether anything has changed.
    fn check(&mut self, wait: bool) -> bool {
        let Some(storage) = self.contents.storage() else {
            return false;
        };
        let outcome = match self.phase {
            Phase::Busy(Next::Reset) => storage.has_room(wait).then(|| Ok(vec![])),
            _ if wait => storage.wait(),
            _ => storage.poll(),
        };
        let &Phase::Busy(next) = &self.phase else {
            return false;
        };
        let Some(outcome) = outcome else {
            return false;
        };
        self.go_on(outcome, next);
        true
    }

    fn sectors(&self) -> u64 {
        match self.contents {
            Contents::HardDisk { sectors, .. } => sectors,
            Contents::Disc(_) => 0,
        }
    }

    /// First sector and number of sectors, if they exist
    fn range(&self, extended: bool) -> Option<(u64, u64)> {
        let new = self.registers.map(u64::from);
        let old = self.previous.map(u64::from);
        let low = new[LOW] | new[MIDDLE] << 8 | new[HIGH] << 16;
        let (start, count) = if extended {
            let high = old[LOW] | old[MIDDLE] << 8 | old[HIGH] << 16;
            let count = new[COUNT] | old[COUNT] << 8;
            (low | high << 24, if count == 0 { 1 << 16 } else { count })
        } else {
            let head = new[DEVICE] & 15;
            let start = if self.registers[DEVICE] & LINEAR != 0 {
                low | head << 24
            } else {
                let track = (low >> 8) * u64::from(HEADS) + head;
                // Sectors of a track are counted from 1.
                (track * u64::from(SECTORS_PER_TRACK) + new[LOW]).checked_sub(1)?
            };
            let count = new[COUNT];
            (start, if count == 0 { 256 } else { count })
        };
        (start + count <= self.sectors()).then_some((start, count))
    }

    fn check_address(&mut self, extended: bool) {
        let known = self.range(extended).is_some();
        self.finish(if known { 0 } else { NOT_FOUND });
    }

    /// Reads the sectors that the registers name.
    fn load(&mut self, extended: bool, next: Next) {
        let Some((start, count)) = self.range(extended) else {
            return self.finish(NOT_FOUND);
        };
        let job = Job::Read {
            position: start * SECTOR as u64,
            length: count as usize * SECTOR,
        };
        self.start(job, next);
    }

    fn read(&mut self, extended: bool, multiple: u8) {
        self.load(extended, Next::Read(usize::from(multiple) * SECTOR));
    }

    fn read_dma(&mut self, extended: bool) {
        self.load(extended, Next::DmaRead);
    }

    fn write(&mut self, extended: bool, multiple: u8) {
        let Some((start, count)) = self.range(extended) else {
            return self.finish(NOT_FOUND);
        };
        let data = vec![0; count as usize * SECTOR];
        let transfer = Transfer::new(data, usize::from(multiple) * SECTOR);
        self.request_data(Phase::Write(transfer, start), false);
    }

    fn write_dma(&mut self, extended: bool) {
        let Some((start, count)) = self.range(extended) else {
            return self.finish(NOT_FOUND);
        };
        let transfer = Transfer::new(vec![0; count as usize * SECTOR], 0);
        self.request_data(Phase::DmaWrite(transfer, start), false);
    }

    fn store(&mut self, data: Vec<u8>, sector: u64) {
        let position = sector * SECTOR as u64;
        self.start(Job::Write { position, data }, Next::End);
    }

    fn show_capacity(&mut self, extended: bool) {
        let mut last = self.sectors().saturating_sub(1);
        if !extended {
            last = last.min(0x0fff_ffff);
            self.registers[DEVICE] = self.registers[DEVICE] & 0xf0 | (last >> 24) as u8;
        }
        let bytes = last.to_le_bytes();
        self.registers[LOW..=HIGH].copy_from_slice(&bytes[..3]);
        self.previous[LOW..=HIGH].copy_from_slice(&bytes[3..6]);
        self.finish(0);
    }

    fn set_features(&mut self) {
        let known = match self.registers[ERROR] {
            // Transfer mode: PIO, multiword DMA 0 to 2, Ultra DMA 0 to 2
            3 => match self.registers[COUNT] {
                0..=0x0c => true,
                mode @ (0x20..=0x22 | 0x40..=0x42) => {
                    self.dma_mode = mode;
                    true
                }
                _ => false,
            },
            // Write cache, read-ahead, power-on defaults
            0x02 | 0x82 | 0x55 | 0xaa | 0x66 | 0xcc => true,
            _ => false,
        };
        self.finish(if known { 0 } else { ABORTED });
    }

    /// What the drive says about itself, in 256 little-endian numbers
    fn identify(&mut self) {
        let mut words = [0u16; 256];
        let mut text = |from: usize, to: usize, text: &str| {
            let mut bytes = text.bytes().chain(std::iter::repeat(b' '));
            for word in &mut words[from..=to] {
                // The first character is in the high half.
                *word = [(); 2].iter().fold(0, |word, ()| {
                    word << 8 | u16::from(bytes.next().unwrap_or(b' '))
                });
            }
        };
        text(23, 26, "1.0");
        let is_disc = matches!(self.contents, Contents::Disc(_));
        // Systems tell drives apart by this.
        let serial = match (is_disc, self.position) {
            (true, _) => "VBLUB-2",
            (false, 0) => "VBLUB-1",
            (false, _) => "VBLUB-3",
        };
        text(10, 19, serial);
        let model = if is_disc {
            "vBlub DVD-ROM"
        } else {
            "vBlub hard disk"
        };
        text(27, 46, model);
        words[49] = 0x0f00; // DMA, linear addresses, flow control
        words[53] = 0x0006; // words 64 to 70 and 88 are valid
        let selected = |kind| {
            let mode = self.dma_mode;
            if mode & !7 == kind {
                0x100 << (mode & 7)
            } else {
                0
            }
        };
        words[63] = 0x0007 | selected(0x20);
        words[64] = 0x0003; // PIO modes 3 and 4
        words[65..=68].fill(120); // shortest cycle in nanoseconds
        words[80] = 0x007e; // ATA-1 to ATA/ATAPI-6
        words[88] = 0x0007 | selected(0x40);
        if is_disc {
            words[0] = 0x85c0; // removable disc, asks for packets at once
            words[82] = 0x0210; // device reset and packets
            words[83] = 0x4000;
            words[85] = 0x0210;
        } else {
            let sectors = self.sectors();
            let small = sectors.min(0x0fff_ffff) as u32;
            let track = HEADS * SECTORS_PER_TRACK;
            let cylinders = (small / track).min(16383);
            words[0] = 0x0040;
            words[1] = cylinders as u16;
            words[3] = HEADS as u16;
            words[6] = SECTORS_PER_TRACK as u16;
            words[47] = 0x8000 | u16::from(MAX_MULTIPLE);
            words[53] |= 1; // words 54 to 58 are valid
            words[54] = words[1];
            words[55] = words[3];
            words[56] = words[6];
            let split = |number: u64, n: usize| (number >> (16 * n)) as u16;
            let reachable = u64::from(cylinders * track);
            for n in 0..2 {
                words[57 + n] = split(reachable, n);
                words[60 + n] = split(small.into(), n);
            }
            words[59] = 0x0100 | u16::from(self.multiple);
            words[82] = 0x4020; // NOP, write cache
            words[83] = 0x7400; // both kinds of flush, 48-bit addresses
            words[85] = 0x4020;
            words[86] = 0x3400;
            for n in 0..4 {
                words[100 + n] = split(sectors, n);
            }
        }
        words[84] = 0x4000;
        words[87] = 0x4000;
        let data: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        self.request_data(Phase::Read(Transfer::new(data, SECTOR)), true);
    }

    /// Executes a packet that has arrived.
    fn packet(&mut self, packet: &[u8]) {
        let Contents::Disc(disc) = &mut self.contents else {
            return;
        };
        self.in_packet = true;
        let reply = disc.execute(packet, &mut self.problem);
        self.reply(reply);
    }

    fn reply(&mut self, reply: Reply) {
        match reply {
            Reply::Later(job) => self.start(job, Next::Reply),
            Reply::Failed(key) => {
                self.finish(key << 4 | ABORTED);
                self.registers[COUNT] = PACKET | TO_HOST;
            }
            Reply::Data(data) if data.is_empty() => {
                self.finish(0);
                self.registers[COUNT] = PACKET | TO_HOST;
            }
            Reply::Data(data) => {
                self.registers[COUNT] = TO_HOST;
                if self.registers[ERROR] & 1 != 0 {
                    let transfer = Transfer::new(data, 0);
                    self.request_data(Phase::DmaRead(transfer), false);
                    return;
                }
                let limit = u16::from_le_bytes([self.registers[MIDDLE], self.registers[HIGH]]);
                let limit = if limit < 2 { 0xfffe } else { limit & !1 };
                let transfer = Transfer::new(data, limit.into());
                self.show_length(&transfer);
                self.request_data(Phase::Read(transfer), true);
            }
        }
    }

    /// The host asks how long the block is.
    fn show_length(&mut self, transfer: &Transfer) {
        // An access can be wider than the rest of a short block.
        let length = transfer.end.saturating_sub(transfer.position) as u16;
        self.registers[MIDDLE..=HIGH].copy_from_slice(&length.to_le_bytes());
    }

    /// Ends a transfer to the host.
    fn finish_read(&mut self) {
        self.finish(0);
        if self.in_packet {
            self.registers[COUNT] = PACKET | TO_HOST;
        }
    }

    fn read_data(&mut self, data: &mut [u8]) {
        if matches!(self.phase, Phase::Busy(_)) {
            return;
        }
        let Phase::Read(mut transfer) = std::mem::replace(&mut self.phase, Phase::Idle) else {
            return;
        };
        for byte in data {
            *byte = transfer.data.get(transfer.position).copied().unwrap_or(0);
            transfer.position += 1;
        }
        if transfer.position < transfer.end {
            self.phase = Phase::Read(transfer);
        } else if transfer.next() {
            if self.in_packet {
                self.show_length(&transfer);
            }
            self.request_data(Phase::Read(transfer), true);
        } else if self.in_packet {
            self.finish_read();
        } else {
            // Without packets there is no interrupt when the last block was fetched.
            self.status = READY | SEEK_COMPLETE;
        }
    }

    fn write_data(&mut self, data: &[u8]) {
        match std::mem::replace(&mut self.phase, Phase::Idle) {
            Phase::Packet(mut packet) => {
                packet.extend(data);
                if packet.len() >= PACKET_BYTES {
                    self.packet(&packet[..PACKET_BYTES]);
                } else {
                    self.phase = Phase::Packet(packet);
                }
            }
            Phase::Write(mut transfer, sector) => {
                for (to, from) in transfer.data[transfer.position..].iter_mut().zip(data) {
                    *to = *from;
                }
                transfer.position += data.len();
                if transfer.position < transfer.end {
                    self.phase = Phase::Write(transfer, sector);
                } else if transfer.next() {
                    self.request_data(Phase::Write(transfer, sector), true);
                } else {
                    self.store(transfer.data, sector);
                }
            }
            phase => self.phase = phase,
        }
    }
}

/// One cable
#[derive(Default)]
pub struct AtaBus {
    devices: [Option<Device>; 2],
    selected: usize,
    control: u8,
    /// Has no effect
    timing: [u8; 4],
}

impl AtaBus {
    pub fn connect(&mut self, position: usize, drive: Drive) -> io::Result<()> {
        self.devices[position] = Some(Device::new(drive, position)?);
        Ok(())
    }

    /// Puts another disc into a drive, or none. Returns false if the guest has
    /// locked the drive. No command may be under way.
    pub fn change_disc(&mut self, position: usize, drive: Drive) -> io::Result<bool> {
        let image = match drive {
            Drive::Disc(image) => Some(image),
            Drive::NoDisc => None,
            Drive::HardDisk(_) => return Err(io::ErrorKind::InvalidInput.into()),
        };
        match &mut self.devices[position] {
            Some(Device {
                contents: Contents::Disc(disc),
                ..
            }) => disc.change(image),
            _ => Err(io::ErrorKind::NotFound.into()),
        }
    }

    pub fn has_disc(&self) -> bool {
        let mut devices = self.devices.iter().flatten();
        devices.any(|device| matches!(&device.contents, Contents::Disc(disc) if !disc.is_empty()))
    }

    /// For a new start of the machine; a reset by the guest does less.
    pub fn restart_discs(&mut self) {
        for device in self.devices.iter_mut().flatten() {
            if let Contents::Disc(disc) = &mut device.contents {
                disc.restart();
            }
        }
    }

    pub fn use_threads(&mut self, finished: &Arc<Finished>) -> io::Result<()> {
        for device in self.devices.iter_mut().flatten() {
            match &mut device.contents {
                Contents::HardDisk { disk, .. } => disk.use_thread(finished.clone())?,
                Contents::Disc(disc) => disc.use_threads(finished)?,
            }
        }
        Ok(())
    }

    pub fn is_busy(&self) -> bool {
        let mut devices = self.devices.iter().flatten();
        devices.any(|device| matches!(device.phase, Phase::Busy(_)))
    }

    pub fn is_working(&mut self) -> bool {
        let devices = self.devices.iter_mut().flatten();
        let mut storages = devices.filter_map(|device| device.contents.storage());
        storages.any(Storage::is_working)
    }

    /// Goes on with commands that the drives have finished, or waits for them.
    /// Returns whether anything has changed.
    pub fn check(&mut self, wait: bool) -> bool {
        let devices = self.devices.iter_mut().flatten();
        devices.fold(false, |changed, device| device.check(wait) | changed)
    }

    /// Makes sure that the images have everything that was written. No command may
    /// be under way.
    pub fn flush(&mut self) -> io::Result<()> {
        for device in self.devices.iter_mut().flatten() {
            match &mut device.contents {
                Contents::HardDisk { disk, .. } => disk.flush()?,
                // Nothing is written to it.
                Contents::Disc(_) => {}
            }
        }
        Ok(())
    }

    /// Whether an access begins a command
    pub fn is_command(offset: u32, access: &Access) -> bool {
        offset == 16 * STATUS as u32 && matches!(access, Access::Write(_))
    }

    /// Whether an access resets the drives
    pub fn is_reset(offset: u32, access: &Access) -> bool {
        // Drivers for Macs use 0x160, OpenBIOS 0x80.
        matches!((offset, access), (0x80 | 0x160, Access::Write([value])) if value & RESET != 0)
    }

    /// A hard disk with a command whose end the guest has not seen
    fn awaited_disk(&self) -> Option<&Device> {
        let mut disks = self.devices.iter().flatten();
        disks.find(|device| {
            matches!(device.contents, Contents::HardDisk { .. })
                && (device.interrupt || !matches!(device.phase, Phase::Idle))
        })
    }

    pub fn is_awaited(&self) -> bool {
        self.awaited_disk().is_some()
    }

    /// Fills in what the disk knows about a command that takes too long. None if
    /// there is no such command.
    pub fn describe_wait(&self, wait: DiskWait) -> Option<DiskWait> {
        let disk = self.awaited_disk()?;
        Some(DiskWait {
            command: disk.registers[STATUS],
            progress: match disk.phase {
                Phase::Idle => Progress::Ended,
                Phase::Busy(_) => Progress::Busy,
                _ => Progress::Transfer,
            },
            status: disk.status,
            error: disk.error,
            has_interrupt: disk.interrupt,
            interrupts_are_off: self.control & INTERRUPTS_OFF != 0,
            thread: match &disk.contents {
                Contents::HardDisk { disk, .. } => disk.thread_state(),
                Contents::Disc(_) => ThreadState::None,
            },
            ..wait
        })
    }

    /// Returns false if there is no such register.
    pub fn access(&mut self, offset: u32, access: Access) -> bool {
        // The registers are 16 bytes apart.
        match (offset, access) {
            (0, Access::Read(data)) if data.len() >= 2 => {
                if let Some(device) = &mut self.devices[self.selected] {
                    device.read_data(data);
                }
            }
            (0, Access::Write(data)) if data.len() >= 2 => {
                if let Some(device) = &mut self.devices[self.selected] {
                    device.write_data(data);
                }
            }
            (0x10..=0x70, Access::Read([value])) if offset & 15 == 0 => {
                *value = self.read(offset as usize / 16);
            }
            (0x10..=0x70, Access::Write(&[value])) if offset & 15 == 0 => {
                self.write(offset as usize / 16, value);
            }
            // Drivers for Macs use 0x160, OpenBIOS 0x80.
            (0x80 | 0x160, Access::Read([value])) => {
                *value = self.selected().map_or(0, |device| device.status);
            }
            (0x80 | 0x160, Access::Write(&[value])) => {
                if value & RESET != 0 {
                    self.devices.iter_mut().flatten().for_each(Device::reset);
                    self.selected = 0;
                }
                self.control = value;
            }
            (0x200, Access::Read(data)) if data.len() == 4 => data.copy_from_slice(&self.timing),
            (0x200, Access::Write(data)) if data.len() == 4 => self.timing.copy_from_slice(data),
            // Which interrupts are pending; Darwin checks the drive's.
            (0x300, Access::Read(data)) if data.len() == 4 => {
                let pending = u32::from(self.interrupt()) << 30;
                data.copy_from_slice(&pending.to_le_bytes());
            }
            _ => return false,
        }
        true
    }

    fn selected(&self) -> Option<&Device> {
        self.devices[self.selected].as_ref()
    }

    fn read(&mut self, register: usize) -> u8 {
        let show_previous = self.control & SHOW_PREVIOUS != 0;
        // Nothing drives the wires if the drive is missing.
        let Some(device) = &mut self.devices[self.selected] else {
            return 0;
        };
        match register {
            ERROR => device.error,
            STATUS => {
                device.interrupt = false;
                device.status
            }
            COUNT..=HIGH if show_previous => device.previous[register],
            _ => device.registers[register],
        }
    }

    fn write(&mut self, register: usize, value: u8) {
        self.control &= !SHOW_PREVIOUS;
        if register == STATUS {
            let both = value == 0x90; // self-test
            for (n, device) in self.devices.iter_mut().enumerate() {
                match device {
                    Some(device) if both => {
                        device.reset();
                        device.interrupt = n == 0;
                    }
                    Some(device) if n == self.selected => device.command(value),
                    _ => {}
                }
            }
            if both {
                self.selected = 0;
            }
            return;
        }
        // Both drives listen, unless they are busy.
        let devices = self.devices.iter_mut().flatten();
        for device in devices.filter(|device| !matches!(device.phase, Phase::Busy(_))) {
            device.previous[register] = device.registers[register];
            device.registers[register] = value;
        }
        if register == DEVICE {
            self.selected = usize::from(value >> 4 & 1);
        }
    }

    pub fn interrupt(&self) -> bool {
        self.control & INTERRUPTS_OFF == 0 && self.selected().is_some_and(|device| device.interrupt)
    }

    pub fn take_problem(&mut self) -> Option<Problem> {
        let mut devices = self.devices.iter_mut().flatten();
        devices.find_map(|device| device.problem.take())
    }
}

impl dbdma::Device for AtaBus {
    fn take(&mut self, limit: usize) -> Vec<u8> {
        let Some(device) = &mut self.devices[self.selected] else {
            return vec![];
        };
        let Phase::DmaRead(transfer) = &mut device.phase else {
            return vec![];
        };
        let rest = &transfer.data[transfer.position..];
        let data = rest[..limit.min(rest.len())].to_vec();
        transfer.position += data.len();
        if transfer.position == transfer.data.len() {
            device.finish_read();
        }
        data
    }

    fn wanted(&self) -> usize {
        match self.selected().map(|device| &device.phase) {
            Some(Phase::DmaWrite(transfer, _)) => transfer.data.len() - transfer.position,
            _ => 0,
        }
    }

    fn give(&mut self, data: &[u8]) {
        let Some(device) = &mut self.devices[self.selected] else {
            return;
        };
        let Phase::DmaWrite(transfer, sector) = &mut device.phase else {
            return;
        };
        let end = transfer.position + data.len();
        transfer.data[transfer.position..end].copy_from_slice(data);
        transfer.position = end;
        if end == transfer.data.len() {
            let (data, sector) = (std::mem::take(&mut transfer.data), *sector);
            device.store(data, sector);
        }
    }
}

impl Transfer {
    fn save(&self, to: &mut Writer) {
        let Self {
            data,
            position,
            block,
            end,
        } = self;
        to.bytes(data);
        to.count(*position);
        to.count(*block);
        to.count(*end);
    }

    fn restore(from: &mut Reader) -> Result<Self, StateError> {
        let data = from.bytes(usize::MAX)?;
        Ok(Self {
            position: from.count(data.len())?,
            block: from.count(MAX_BLOCK)?,
            end: from.count(data.len())?,
            data,
        })
    }
}

impl Phase {
    fn save(&self, to: &mut Writer) {
        match self {
            Self::Idle => to.u8(0),
            Self::Read(transfer) => {
                to.u8(1);
                transfer.save(to);
            }
            Self::Write(transfer, sector) => {
                to.u8(2);
                transfer.save(to);
                to.u64(*sector);
            }
            Self::Packet(packet) => {
                to.u8(3);
                to.bytes(packet);
            }
            Self::DmaRead(transfer) => {
                to.u8(4);
                transfer.save(to);
            }
            Self::DmaWrite(transfer, sector) => {
                to.u8(5);
                transfer.save(to);
                to.u64(*sector);
            }
            Self::Busy(_) => unreachable!("machines are saved when their drives have finished"),
        }
    }

    /// `sectors` is the size of the hard disk.
    fn restore(from: &mut Reader, sectors: u64) -> Result<Self, StateError> {
        let write = |from: &mut Reader| {
            let transfer = Transfer::restore(from)?;
            let start = from.u64()?;
            let count = (transfer.data.len() / SECTOR) as u64;
            let whole = transfer.data.len().is_multiple_of(SECTOR);
            let inside = start.checked_add(count).is_some_and(|end| end <= sectors);
            from.check(whole && inside, "place of a transfer on the disk")?;
            Ok((transfer, start))
        };
        Ok(match from.u8()? {
            0 => Self::Idle,
            1 => Self::Read(Transfer::restore(from)?),
            2 => {
                let (transfer, sector) = write(from)?;
                Self::Write(transfer, sector)
            }
            3 => Self::Packet(from.bytes(PACKET_BYTES)?),
            4 => Self::DmaRead(Transfer::restore(from)?),
            5 => {
                let (transfer, sector) = write(from)?;
                Self::DmaWrite(transfer, sector)
            }
            _ => return Err(from.invalid("phase of a command")),
        })
    }
}

fn save_problem(problem: Problem, to: &mut Writer) {
    let (kind, command) = match problem {
        Problem::UnknownCommand(command) => (0, command),
        Problem::UnknownPacket(command) => (1, command),
        Problem::Image => (2, 0),
    };
    to.u8(kind);
    to.u8(command);
}

fn restore_problem(from: &mut Reader) -> Result<Problem, StateError> {
    let (kind, command) = (from.u8()?, from.u8()?);
    match kind {
        0 => Ok(Problem::UnknownCommand(command)),
        1 => Ok(Problem::UnknownPacket(command)),
        2 => Ok(Problem::Image),
        _ => Err(from.invalid("kind of a problem")),
    }
}

/// The contents of a hard disk are not part of this, only its size.
impl State for Device {
    fn save(&self, to: &mut Writer) {
        let Self {
            contents,
            position: _,
            registers,
            previous,
            status,
            error,
            interrupt,
            phase,
            in_packet,
            multiple,
            dma_mode,
            problem,
        } = self;
        to.section("drive", 1, |to| {
            match contents {
                Contents::HardDisk { disk: _, sectors } => {
                    to.bool(false);
                    to.u64(*sectors);
                }
                Contents::Disc(disc) => {
                    to.bool(true);
                    disc.save(to);
                }
            }
            to.u8s(registers);
            to.u8s(previous);
            to.u8(*status);
            to.u8(*error);
            to.bool(*interrupt);
            phase.save(to);
            to.bool(*in_packet);
            to.u8(*multiple);
            to.u8(*dma_mode);
            to.option(*problem, |to, problem| save_problem(problem, to));
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.forget_job();
        from.section("drive", 1, |from, _| {
            let is_disc = from.bool()?;
            match &mut self.contents {
                Contents::HardDisk { disk: _, sectors } => {
                    from.check_same(!is_disc, "kind of a drive")?;
                    let saved = from.u64()?;
                    from.check_same(saved == *sectors, "size of a hard disk")?;
                }
                Contents::Disc(disc) => {
                    from.check_same(is_disc, "kind of a drive")?;
                    disc.restore(from)?;
                }
            }
            self.registers = from.u8s()?;
            self.previous = from.u8s()?;
            self.status = from.u8()?;
            self.error = from.u8()?;
            self.interrupt = from.bool()?;
            self.phase = Phase::restore(from, self.sectors())?;
            self.in_packet = from.bool()?;
            self.multiple = from.u8()?;
            let known = (1..=MAX_MULTIPLE).contains(&self.multiple);
            from.check(known, "sectors per interrupt")?;
            self.dma_mode = from.u8()?;
            self.problem = from.option(restore_problem)?;
            Ok(())
        })
    }
}

impl State for AtaBus {
    fn save(&self, to: &mut Writer) {
        let Self {
            devices,
            selected,
            control,
            timing,
        } = self;
        to.section("drive-bus", 1, |to| {
            for device in devices {
                to.option(device.as_ref(), |to, device| device.save(to));
            }
            to.count(*selected);
            to.u8(*control);
            to.u8s(timing);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("drive-bus", 1, |from, _| {
            for device in &mut self.devices {
                let connected = from.bool()?;
                if !connected && device.as_ref().is_some_and(Device::is_empty) {
                    // Older machines had no drive when there was no disc.
                    continue;
                }
                from.check_same(connected == device.is_some(), "connected drives")?;
                if let Some(device) = device {
                    device.restore(from)?;
                }
            }
            self.selected = from.count(self.devices.len() - 1)?;
            self.control = from.u8()?;
            self.timing = from.u8s()?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{dbdma::Device as _, disc};
    use std::{
        io::Cursor,
        sync::{
            Mutex,
            atomic::{AtomicBool, Ordering},
            mpsc,
        },
        time::Duration,
    };
    use vblub_state::{Problem as Refusal, testing};

    /// An image whose contents the test can still see
    #[derive(Clone)]
    struct Shared(Arc<Mutex<Cursor<Vec<u8>>>>);

    impl Shared {
        /// Every sector is filled with its number.
        fn new(sectors: usize) -> Self {
            let bytes = (0..sectors * SECTOR).map(|n| (n / SECTOR) as u8);
            Self(Arc::new(Mutex::new(Cursor::new(bytes.collect()))))
        }

        fn contents(&self) -> Vec<u8> {
            self.0.lock().unwrap().get_ref().clone()
        }

        /// Another image with the same contents
        fn copied(&self) -> Self {
            Self(Arc::new(Mutex::new(Cursor::new(self.contents()))))
        }
    }

    impl Read for Shared {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.0.lock().unwrap().read(buffer)
        }
    }

    impl Write for Shared {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().write(buffer)
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    impl Seek for Shared {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.0.lock().unwrap().seek(position)
        }
    }

    const DISK_SECTORS: usize = 8;

    /// A hard disk and a disc
    fn bus(disk: &Shared) -> AtaBus {
        let mut bus = AtaBus::default();
        let disc = Shared::new(4 * disc::SECTOR / SECTOR);
        let drives = [
            Drive::HardDisk(Box::new(disk.clone())),
            Drive::Disc(Box::new(disc)),
        ];
        for (position, drive) in drives.into_iter().enumerate() {
            bus.connect(position, drive).unwrap();
        }
        bus
    }

    fn write(bus: &mut AtaBus, register: usize, value: u8) {
        assert!(bus.access(16 * register as u32, Access::Write(&[value])));
    }

    fn read(bus: &mut AtaBus, register: usize) -> u8 {
        let mut value = [0];
        assert!(bus.access(16 * register as u32, Access::Read(&mut value)));
        value[0]
    }

    fn read_data(bus: &mut AtaBus, bytes: usize) -> Vec<u8> {
        let mut data = vec![0; bytes];
        for part in data.chunks_mut(4) {
            assert!(bus.access(0, Access::Read(part)));
        }
        data
    }

    fn write_data(bus: &mut AtaBus, data: &[u8]) {
        for part in data.chunks(4) {
            assert!(bus.access(0, Access::Write(part)));
        }
    }

    /// A command to the hard disk for sectors from 2 on
    fn command(bus: &mut AtaBus, command: u8, count: u8) {
        write(bus, DEVICE, LINEAR);
        write(bus, COUNT, count);
        write(bus, LOW, 2);
        write(bus, STATUS, command);
    }

    const READ_DISC: [u8; 12] = [0x28, 0, 0, 0, 0, 1, 0, 0, 1, 0, 0, 0];

    /// Asks the disc drive for a packet. `features` is 1 for DMA.
    fn packet(bus: &mut AtaBus, features: u8) {
        write(bus, DEVICE, 1 << 4);
        write(bus, ERROR, features);
        // Blocks of 512 bytes
        write(bus, MIDDLE, 0);
        write(bus, HIGH, 2);
        write(bus, STATUS, 0xa0);
    }

    /// Lets `begin` start something, saves, restores into another bus with a
    /// copy of the disk, and does the rest on both. `finish` returns what the
    /// guest sees.
    fn check(begin: impl Fn(&mut AtaBus), finish: impl Fn(&mut AtaBus) -> Vec<u8>) {
        let disk = Shared::new(DISK_SECTORS);
        let mut original = bus(&disk);
        begin(&mut original);
        let other_disk = disk.copied();
        let mut copy = bus(&other_disk);
        testing::transfer(&original, &mut copy);
        let results = [&mut original, &mut copy].map(|bus| {
            let mut result = finish(bus);
            for position in [0, 1 << 4] {
                write(bus, DEVICE, position);
                result.push(bus.interrupt().into());
                result.extend((1..8).map(|register| read(bus, register)));
            }
            result
        });
        assert!(results[0] == results[1]);
        assert!(disk.contents() == other_disk.contents());
        assert!(vblub_state::save(&original) == vblub_state::save(&copy));
    }

    /// The most memory that this process ever had in bytes, from the system
    #[cfg(target_os = "linux")]
    fn most_memory() -> u64 {
        let status = std::fs::read_to_string("/proc/self/status").unwrap();
        let line = status.lines().find(|line| line.starts_with("VmHWM:"));
        let number = line.unwrap().split_whitespace().nth(1).unwrap();
        number.parse::<u64>().unwrap() * 1024
    }

    /// Whether this process does only this test. If not, another one does it here, as
    /// the system counts the memory of a whole process.
    #[cfg(target_os = "linux")]
    fn is_alone(name: &str) -> bool {
        const ALONE: &str = "VBLUB_TEST_ALONE";
        if std::env::var_os(ALONE).is_some() {
            return true;
        }
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", &format!("ata::tests::{name}"), "--nocapture"])
            .env(ALONE, "1")
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout);
        // Without the right name it would do nothing, and be content.
        assert!(
            output.status.success() && text.contains("1 passed"),
            "{text}{}",
            String::from_utf8_lossy(&output.stderr)
        );
        false
    }

    /// The guest asks for much, resets the drive at once, and asks again. Nobody
    /// fetches what was read for nothing.
    #[test]
    #[cfg(target_os = "linux")]
    fn reads_that_nobody_wants_need_no_memory() {
        if !is_alone("reads_that_nobody_wants_need_no_memory") {
            return;
        }
        const COMMANDS: usize = 40;
        const SECTORS: usize = 1 << 16;
        let mut bus = AtaBus::default();
        bus.connect(0, Drive::HardDisk(Box::new(Shared::new(SECTORS))))
            .unwrap();
        bus.use_threads(&Arc::default()).unwrap();
        let before = most_memory();
        for _ in 0..COMMANDS {
            // All sectors from the first on
            for register in [COUNT, LOW, MIDDLE, HIGH] {
                write(&mut bus, register, 0);
                write(&mut bus, register, 0);
            }
            write(&mut bus, STATUS, 0x25);
            assert!(bus.access(0x160, Access::Write(&[RESET])));
            assert!(bus.access(0x160, Access::Write(&[0])));
        }
        // The drive finishes what is left, and nobody fetches it meanwhile.
        drop(bus);
        // The system's numbers are a little rounded, so it can also seem to be less.
        let more = most_memory().saturating_sub(before);
        let reads = more as f64 / (SECTORS * SECTOR) as f64;
        println!("memory for {reads:.2} reads");
        // Without a limit it would be nearly all of them.
        assert!(reads < 4.0, "memory for {reads:.2} reads");
    }

    #[test]
    fn transfers_by_the_processor_continue() {
        check(
            |bus| {
                command(bus, 0x20, 2);
                assert_eq!(read_data(bus, 700), [vec![2; 512], vec![3; 188]].concat());
            },
            |bus| {
                assert_ne!(read(bus, STATUS) & DATA_REQUEST, 0);
                let data = read_data(bus, 324);
                assert_eq!(data, [3; 324]);
                assert_eq!(read(bus, STATUS) & DATA_REQUEST, 0);
                data
            },
        );
        check(
            |bus| {
                command(bus, 0x30, 2);
                write_data(bus, &[0xaa; 700]);
            },
            |bus| {
                write_data(bus, &[0xbb; 324]);
                assert_eq!(read(bus, STATUS) & (DATA_REQUEST | BAD), 0);
                command(bus, 0x20, 2);
                let data = read_data(bus, 1024);
                assert_eq!(data, [vec![0xaa; 700], vec![0xbb; 324]].concat());
                data
            },
        );
    }

    #[test]
    fn transfers_by_dma_continue() {
        check(
            |bus| {
                command(bus, 0xc8, 2);
                assert_eq!(bus.take(600).len(), 600);
            },
            |bus| {
                assert!(!bus.interrupt());
                let data = bus.take(1000);
                assert_eq!(data, [3; 424]);
                assert!(bus.interrupt());
                data
            },
        );
        check(
            |bus| {
                command(bus, 0xca, 2);
                bus.give(&[0xaa; 600]);
            },
            |bus| {
                assert_eq!(bus.wanted(), 424);
                bus.give(&[0xbb; 424]);
                assert!(bus.interrupt());
                command(bus, 0xc8, 2);
                let data = bus.take(2000);
                assert_eq!(data, [vec![0xaa; 600], vec![0xbb; 424]].concat());
                data
            },
        );
    }

    #[test]
    fn packets_continue() {
        // Sector 1 of the disc
        let expected: Vec<u8> = (0..2048).map(|n| 4 + (n / 512) as u8).collect();
        // Within the packet
        check(
            |bus| {
                packet(bus, 1);
                write_data(bus, &READ_DISC[..8]);
            },
            |bus| {
                write_data(bus, &READ_DISC[8..]);
                let data = bus.take(5000);
                assert_eq!(data, expected);
                data
            },
        );
        // Within the data
        check(
            |bus| {
                packet(bus, 0);
                write_data(bus, &READ_DISC);
                assert_eq!(read_data(bus, 600), expected[..600]);
            },
            |bus| {
                assert_eq!([read(bus, MIDDLE), read(bus, HIGH)], [0, 2]);
                let data = read_data(bus, 1448);
                assert_eq!(data, expected[600..]);
                assert_eq!(read(bus, COUNT), PACKET | TO_HOST);
                data
            },
        );
    }

    #[test]
    fn settings_and_problems_come_back() {
        check(
            |bus| {
                command(bus, 0xc6, 4);
                write(bus, ERROR, 3);
                command(bus, 0xef, 0x42);
                command(bus, 0x99, 0);
                bus.access(0x200, Access::Write(&[1, 2, 3, 4]));
                bus.access(0x160, Access::Write(&[INTERRUPTS_OFF | SHOW_PREVIOUS]));
            },
            |bus| {
                assert_eq!(bus.take_problem(), Some(Problem::UnknownCommand(0x99)));
                assert!(!bus.interrupt());
                let mut timing = [0; 4];
                bus.access(0x200, Access::Read(&mut timing));
                assert_eq!(timing, [1, 2, 3, 4]);
                assert_eq!(read(bus, LOW), 2);
                command(bus, 0xec, 0);
                let data = read_data(bus, 512);
                // Sectors per interrupt; Ultra DMA mode 2
                assert_eq!((data[118], data[177]), (4, 4));
                data
            },
        );
    }

    #[test]
    fn other_drives_are_refused() {
        let disk = Shared::new(DISK_SECTORS);
        let saved = vblub_state::save(&bus(&disk));
        let with = |drives: Vec<Drive>| {
            let mut bus = AtaBus::default();
            for (position, drive) in drives.into_iter().enumerate() {
                bus.connect(position, drive).unwrap();
            }
            bus
        };
        let hard_disk = |sectors| Drive::HardDisk(Box::new(Shared::new(sectors)));
        let disc = |sectors| Drive::Disc(Box::new(Shared::new(sectors)));
        for (drives, expected) in [
            (vec![], "connected drives"),
            (vec![hard_disk(8)], "connected drives"),
            (vec![disc(16), hard_disk(8)], "kind of a drive"),
            (vec![hard_disk(9), disc(16)], "size of a hard disk"),
            (vec![hard_disk(8), disc(12)], "size of a disc"),
        ] {
            let error = vblub_state::restore(&mut with(drives), &saved).unwrap_err();
            assert_eq!(error.problem, Refusal::Mismatch(expected));
        }
        // Machines without a disc had no drive for it in older versions.
        let nothing = vblub_state::save(&AtaBus::default());
        vblub_state::restore(&mut with(vec![Drive::NoDisc]), &nothing).unwrap();
        assert!(vblub_state::restore(&mut with(vec![disc(16)]), &nothing).is_err());
    }

    /// The guest may read more at once than a block has left.
    #[test]
    fn wide_accesses_to_short_blocks() {
        let mut bus = bus(&Shared::new(DISK_SECTORS));
        packet(&mut bus, 0);
        write(&mut bus, MIDDLE, 2);
        write(&mut bus, HIGH, 0);
        write_data(&mut bus, &READ_DISC);
        for _ in 0..2048 / 8 {
            assert!(bus.access(0, Access::Read(&mut [0; 8])));
        }
        assert_eq!(read(&mut bus, STATUS) & DATA_REQUEST, 0);
    }

    #[test]
    fn damaged_state_is_harmless() {
        let begin: [fn(&mut AtaBus); 5] = [
            |bus| {
                command(bus, 0x20, 2);
                read_data(bus, 8);
            },
            |bus| {
                command(bus, 0x30, 1);
                write_data(bus, &[1; 8]);
            },
            |bus| {
                command(bus, 0xca, 1);
                bus.give(&[1; 8]);
            },
            |bus| {
                packet(bus, 0);
                write_data(bus, &READ_DISC);
            },
            |bus| {
                packet(bus, 1);
                write_data(bus, &READ_DISC[..8]);
            },
        ];
        for begin in begin {
            let mut damaged = bus(&Shared::new(DISK_SECTORS));
            begin(&mut damaged);
            let fresh = || bus(&Shared::new(DISK_SECTORS));
            testing::damage(&damaged, fresh, |bus| {
                read_data(bus, 520);
                write_data(bus, &[2; 520]);
                bus.take(3000);
                bus.give(&vec![3; bus.wanted()]);
                bus.interrupt();
                bus.take_problem();
                command(bus, 0xc4, 3);
                read_data(bus, 520);
            });
        }
    }

    /// An image whose jobs wait until the test lets them go on
    struct Slow {
        image: Shared,
        gate: mpsc::Receiver<()>,
        log: Arc<Mutex<Vec<&'static str>>>,
        fails: Arc<AtomicBool>,
    }

    impl Slow {
        fn pass(&self, what: &'static str) -> io::Result<()> {
            // Without a test it goes on.
            let _ = self.gate.recv();
            self.log.lock().unwrap().push(what);
            if self.fails.load(Ordering::Relaxed) {
                return Err(io::ErrorKind::Other.into());
            }
            Ok(())
        }
    }

    impl Read for Slow {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.pass("read")?;
            self.image.read(buffer)
        }
    }

    impl Write for Slow {
        fn write(&mut self, buffer: &[u8]) -> io::Result<usize> {
            self.pass("write")?;
            self.image.write(buffer)
        }

        fn flush(&mut self) -> io::Result<()> {
            self.pass("flush")
        }
    }

    impl Seek for Slow {
        fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
            self.image.seek(position)
        }
    }

    /// A bus with a hard disk or a disc on a thread
    struct Threaded {
        bus: AtaBus,
        disk: Shared,
        gate: mpsc::Sender<()>,
        log: Arc<Mutex<Vec<&'static str>>>,
        fails: Arc<AtomicBool>,
        finished: Arc<Finished>,
    }

    impl Threaded {
        fn new() -> Self {
            Self::with(0, Drive::HardDisk)
        }

        fn disc() -> Self {
            Self::with(1, Drive::Disc)
        }

        fn with(position: usize, drive: fn(Box<dyn Image>) -> Drive) -> Self {
            let disk = Shared::new(DISK_SECTORS);
            let (gate, waiting) = mpsc::channel();
            let log = Arc::<Mutex<_>>::default();
            let fails = Arc::default();
            let slow = Slow {
                image: disk.clone(),
                gate: waiting,
                log: Arc::clone(&log),
                fails: Arc::clone(&fails),
            };
            let mut bus = AtaBus::default();
            if position == 1 {
                // The drive looks at a disc that comes.
                gate.send(()).unwrap();
            }
            bus.connect(position, drive(Box::new(slow))).unwrap();
            log.lock().unwrap().clear();
            let finished = Arc::default();
            bus.use_threads(&finished).unwrap();
            Self {
                bus,
                disk,
                gate,
                log,
                fails,
                finished,
            }
        }

        fn assert_busy(&mut self) {
            assert!(!self.bus.check(false));
            assert_eq!(read(&mut self.bus, STATUS), BUSY);
            assert!(!self.bus.interrupt());
        }

        /// A read that did not begin is left out after a reset.
        fn wait_until_begun(&mut self) {
            let device = self.bus.devices.iter_mut().flatten().next().unwrap();
            let storage = device.contents.storage().unwrap();
            while !matches!(storage.thread_state(), ThreadState::Works) {
                std::thread::yield_now();
            }
        }

        /// Lets the job go on, and waits as a machine does.
        fn finish(&mut self) {
            self.gate.send(()).unwrap();
            self.finished.wait(Duration::MAX);
            assert!(self.finished.take());
            assert!(self.bus.check(false));
        }
    }

    #[test]
    fn slow_disks_are_busy() {
        let mut slow = Threaded::new();
        command(&mut slow.bus, 0xc8, 2);
        slow.assert_busy();
        // Nothing of this has an effect.
        command(&mut slow.bus, 0xec, 1);
        assert_eq!(read(&mut slow.bus, COUNT), 2);
        assert!(slow.bus.access(0, Access::Read(&mut [0; 4])));
        assert!(slow.bus.access(0, Access::Write(&[0; 4])));
        assert!(slow.bus.take(1024).is_empty());
        slow.assert_busy();
        slow.finish();
        assert_eq!(slow.bus.take(1024), [[2; 512], [3; 512]].concat());
        assert!(slow.bus.interrupt());
        assert_eq!(read(&mut slow.bus, STATUS), READY | SEEK_COMPLETE);

        // With the data register, too
        command(&mut slow.bus, 0x20, 1);
        slow.assert_busy();
        slow.finish();
        assert!(slow.bus.interrupt());
        assert_eq!(read_data(&mut slow.bus, 512), [2; 512]);

        // What was written is safe when the flush has ended.
        command(&mut slow.bus, 0xca, 1);
        slow.bus.give(&[9; 512]);
        slow.assert_busy();
        slow.finish();
        assert!(slow.bus.interrupt());
        command(&mut slow.bus, 0xe7, 0);
        slow.assert_busy();
        slow.finish();
        assert!(slow.bus.interrupt());
        assert_eq!(slow.disk.contents()[1024..1536], [9; 512]);
        assert_eq!(
            *slow.log.lock().unwrap(),
            ["read", "read", "write", "flush"]
        );
    }

    #[test]
    fn resets_forget_slow_commands() {
        let mut slow = Threaded::new();
        command(&mut slow.bus, 0xca, 1);
        slow.bus.give(&[9; 512]);
        slow.assert_busy();
        for control in [RESET, 0] {
            slow.bus.access(0x160, Access::Write(&[control]));
        }
        assert_eq!(read(&mut slow.bus, STATUS), READY | SEEK_COMPLETE);
        // Whoever saves the machine has to know that something is still written.
        assert!(!slow.bus.is_busy() && slow.bus.is_working());
        // The next command sees what the one before still wrote.
        command(&mut slow.bus, 0xc8, 1);
        slow.assert_busy();
        slow.gate.send(()).unwrap();
        slow.gate.send(()).unwrap();
        assert!(slow.bus.check(true));
        assert_eq!(slow.bus.take(1000), [9; 512]);
        assert!(slow.bus.interrupt());
        assert!(!slow.bus.check(true));
        assert!(!slow.bus.is_working());
    }

    /// Nothing that the guest wrote gets lost, but it cannot pile up more and more.
    #[test]
    fn drives_with_much_left_to_do_stay_busy() {
        let mut slow = Threaded::new();
        let reset = |slow: &mut Threaded| {
            for control in [RESET, 0] {
                slow.bus.access(0x160, Access::Write(&[control]));
            }
        };
        for (sector, status) in [(1, READY | SEEK_COMPLETE), (2, BUSY)] {
            command(&mut slow.bus, 0xca, 1);
            slow.bus.give(&[8 + sector; 512]);
            slow.assert_busy();
            reset(&mut slow);
            assert_eq!(read(&mut slow.bus, STATUS), status);
        }
        // Neither a command nor another reset changes that.
        command(&mut slow.bus, 0xca, 1);
        assert_eq!(slow.bus.wanted(), 0);
        reset(&mut slow);
        slow.assert_busy();
        assert!(slow.bus.is_busy());
        slow.finish();
        assert_eq!(read(&mut slow.bus, STATUS), READY | SEEK_COMPLETE);
        assert_eq!(read(&mut slow.bus, COUNT), 1);
        assert!(!slow.bus.interrupt());
        // The second one is still to come.
        assert!(slow.bus.is_working());
        slow.gate.send(()).unwrap();
        while slow.bus.is_working() {
            slow.finished.wait(Duration::from_millis(10));
        }
        assert_eq!(*slow.log.lock().unwrap(), ["write", "write"]);
        assert_eq!(slow.disk.contents()[1024..1536], [10; 512]);
    }

    /// Reads that did not begin yet are left out, even if there are many.
    #[test]
    fn unwanted_reads_are_left_out() {
        let mut slow = Threaded::new();
        command(&mut slow.bus, 0xca, 1);
        slow.bus.give(&[9; 512]);
        slow.assert_busy();
        for control in [RESET, 0] {
            slow.bus.access(0x160, Access::Write(&[control]));
        }
        command(&mut slow.bus, 0xc8, 1);
        slow.assert_busy();
        for control in [RESET, 0] {
            slow.bus.access(0x160, Access::Write(&[control]));
        }
        slow.assert_busy();
        // This lets only the write go on.
        slow.gate.send(()).unwrap();
        while slow.bus.is_working() {
            slow.finished.wait(Duration::from_millis(10));
        }
        slow.bus.check(false);
        assert_eq!(read(&mut slow.bus, STATUS), READY | SEEK_COMPLETE);
        assert_eq!(*slow.log.lock().unwrap(), ["write"]);
    }

    #[test]
    fn failures_of_slow_disks_are_reported() {
        let mut slow = Threaded::new();
        slow.fails.store(true, Ordering::Relaxed);
        command(&mut slow.bus, 0xc8, 1);
        slow.assert_busy();
        slow.finish();
        assert!(slow.bus.interrupt());
        assert_ne!(read(&mut slow.bus, STATUS) & BAD, 0);
        assert_eq!(read(&mut slow.bus, ERROR), UNCORRECTABLE);
        assert_eq!(slow.bus.take_problem(), Some(Problem::Image));
        // Also while everything is written at the end
        slow.gate.send(()).unwrap();
        assert!(slow.bus.flush().is_err());
    }

    #[test]
    fn slow_discs_are_busy() {
        let mut slow = Threaded::disc();
        let sector: Vec<u8> = [4, 5, 6, 7].map(|n| [n; 512]).concat();
        packet(&mut slow.bus, 1);
        write_data(&mut slow.bus, &READ_DISC);
        slow.assert_busy();
        // This has no effect.
        packet(&mut slow.bus, 0);
        write_data(&mut slow.bus, &READ_DISC);
        slow.assert_busy();
        slow.finish();
        assert!(slow.bus.take(5000) == sector);
        assert!(slow.bus.interrupt());
        assert_eq!(read(&mut slow.bus, COUNT), PACKET | TO_HOST);

        packet(&mut slow.bus, 0);
        write_data(&mut slow.bus, &READ_DISC);
        slow.assert_busy();
        slow.finish();
        assert!(slow.bus.interrupt());
        assert_eq!(read(&mut slow.bus, HIGH), 2);
        assert!(read_data(&mut slow.bus, 2048) == sector);

        // A reset ends it, and the next command gets its own data.
        packet(&mut slow.bus, 1);
        write_data(&mut slow.bus, &READ_DISC);
        slow.assert_busy();
        slow.wait_until_begun();
        write(&mut slow.bus, STATUS, 0x08);
        assert_eq!(read(&mut slow.bus, STATUS), 0);
        packet(&mut slow.bus, 1);
        let mut first_sector = READ_DISC;
        first_sector[5] = 0;
        write_data(&mut slow.bus, &first_sector);
        slow.assert_busy();
        slow.gate.send(()).unwrap();
        slow.gate.send(()).unwrap();
        assert!(slow.bus.check(true));
        assert_eq!(slow.bus.take(512), [0; 512]);
        assert_eq!(*slow.log.lock().unwrap(), ["read"; 4]);
    }

    #[test]
    fn failures_of_slow_discs_are_reported() {
        let mut slow = Threaded::disc();
        slow.fails.store(true, Ordering::Relaxed);
        packet(&mut slow.bus, 1);
        write_data(&mut slow.bus, &READ_DISC);
        slow.assert_busy();
        slow.finish();
        assert!(slow.bus.interrupt());
        assert_ne!(read(&mut slow.bus, STATUS) & BAD, 0);
        assert_eq!(read(&mut slow.bus, ERROR), 3 << 4 | ABORTED);
        assert_eq!(slow.bus.take_problem(), Some(Problem::Image));
    }

    #[test]
    fn slow_writes_are_finished_at_the_end() {
        let mut slow = Threaded::new();
        command(&mut slow.bus, 0xca, 1);
        slow.bus.give(&[9; 512]);
        slow.assert_busy();
        let Threaded {
            bus, disk, gate, ..
        } = slow;
        gate.send(()).unwrap();
        drop(bus);
        assert_eq!(disk.contents()[1024..1536], [9; 512]);
    }
}
