//! Hard disk and disc drive, used through the registers as a driver would.

use std::{
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};
use vblub_machine::{Board, Drive, Machine};
use vblub_ppc::Bus;

const MAC_IO: u32 = 0x8000_0000;
const CONTROLLER: u32 = MAC_IO + 0x4_0000;
const DISK: Place = Place {
    registers: MAC_IO + 0x2_0000,
    channel: MAC_IO + 0x8b00,
    lines: [0x0d, 2],
};
const DISC: Place = Place {
    registers: MAC_IO + 0x2_1000,
    channel: MAC_IO + 0x8d00,
    lines: [0x0e, 3],
};
const NOTHING_PENDING: u32 = 0xff;

const RUN: u32 = 1 << 15;
const ACTIVE: u32 = 1 << 10;
const INPUT_MORE: u32 = 2 << 28;
const INPUT_LAST: u32 = 3 << 28 | 3 << 20; // with interrupt
const OUTPUT_LAST: u32 = 1 << 28 | 3 << 20;
const STOP: u32 = 7 << 28;
const LIST: u32 = 0x1000;

#[derive(Clone, Copy)]
struct Place {
    registers: u32,
    channel: u32,
    /// Interrupts of the drive and of its DMA channel
    lines: [u32; 2],
}

/// An image that the test can look at
#[derive(Clone)]
struct Shared(Arc<Mutex<Cursor<Vec<u8>>>>);

impl Shared {
    fn contents(&self, position: usize, length: usize) -> Vec<u8> {
        self.0.lock().unwrap().get_ref()[position..position + length].to_vec()
    }
}

impl Read for Shared {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.lock().unwrap().read(buffer)
    }
}

impl Write for Shared {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        self.0.lock().unwrap().write(data)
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

/// Every sector of 512 bytes differs, and so do neighbouring bytes.
fn pattern(position: usize) -> u8 {
    (position ^ (position / 512 * 7)) as u8
}

fn expected(position: usize, length: usize) -> Vec<u8> {
    (position..position + length).map(pattern).collect()
}

struct Host {
    board: Board,
    disk: Shared,
}

impl Host {
    /// A disk with 1000 sectors, a disc with 100
    fn new() -> Self {
        Self::with_disc(expected(0, 204_800))
    }

    fn with_disc(disc: Vec<u8>) -> Self {
        let board = Board::new(1 << 20);
        let disk = Shared(Arc::new(Mutex::new(Cursor::new(expected(0, 512_000)))));
        let disc = Cursor::new(disc);
        let drive = Drive::HardDisk(Box::new(disk.clone()));
        board.connect(0, 0, drive).unwrap();
        board.connect(1, 0, Drive::Disc(Box::new(disc))).unwrap();

        // The address of KeyLargo in slot 23, then memory accesses on
        for (register, value) in [(0x10u32, MAC_IO), (4, 2)] {
            let address: u32 = 1 << 23 | register;
            board.write_u32(0xf280_0000, address.swap_bytes()).unwrap();
            board.write_u32(0xf2c0_0000, value.swap_bytes()).unwrap();
        }
        let host = Self { board, disk };
        host.write_word(CONTROLLER + 0x10e0, NOTHING_PENDING);
        host.write_word(CONTROLLER + 0x1020, 1 << 29);
        host.write_word(CONTROLLER + 0x2_0080, 0);
        for place in [DISK, DISC] {
            for (line, level) in place.lines.into_iter().zip([1 << 22, 0]) {
                host.write_word(CONTROLLER + 0x1_0010 + 32 * line, 1);
                let control = level | 8 << 16 | line;
                host.write_word(CONTROLLER + 0x1_0000 + 32 * line, control);
            }
        }
        host
    }

    fn read_word(&self, address: u32) -> u32 {
        self.board.read_u32(address).unwrap().swap_bytes()
    }

    fn write_word(&self, address: u32, value: u32) {
        self.board.write_u32(address, value.swap_bytes()).unwrap();
    }

    /// Takes the most urgent interrupt and finishes it.
    fn interrupt(&self) -> u32 {
        let line = self.read_word(CONTROLLER + 0x2_00a0);
        if line != NOTHING_PENDING {
            self.write_word(CONTROLLER + 0x2_00b0, 0);
        }
        line
    }

    fn get(&self, place: Place, register: u32) -> u8 {
        self.board.read_u8(place.registers + 16 * register).unwrap()
    }

    fn put(&self, place: Place, register: u32, value: u8) {
        let address = place.registers + 16 * register;
        self.board.write_u8(address, value).unwrap();
    }

    fn command(&self, sector: u32, count: u8, command: u8) {
        let [low, middle, high, top] = sector.to_le_bytes();
        for (register, value) in
            [2, 3, 4, 5, 6, 7]
                .into_iter()
                .zip([count, low, middle, high, 0xe0 | top, command])
        {
            self.put(DISK, register, value);
        }
    }

    fn read_data(&self, place: Place, length: usize) -> Vec<u8> {
        let words = (0..length / 2).map(|_| self.board.read_u16(place.registers).unwrap());
        words.flat_map(u16::to_be_bytes).collect()
    }

    fn write_data(&self, place: Place, data: &[u8]) {
        for pair in data.chunks(2) {
            let word = u16::from_be_bytes([pair[0], pair[1]]);
            self.board.write_u16(place.registers, word).unwrap();
        }
    }

    /// Status after an interrupt, which reading it ends
    fn status(&self, place: Place) -> u8 {
        assert_eq!(self.interrupt(), place.lines[0]);
        assert_eq!(self.read_word(place.registers + 0x300), 1 << 30);
        let status = self.get(place, 7);
        assert_eq!(self.read_word(place.registers + 0x300), 0);
        assert_eq!(self.interrupt(), NOTHING_PENDING);
        status
    }

    /// Commands as (command and count, address)
    fn start_dma(&self, place: Place, list: &[(u32, u32)]) {
        for (address, &(command, target)) in (LIST..).step_by(16).zip(list) {
            self.write_word(address, command);
            self.write_word(address + 4, target);
            self.write_word(address + 12, 0);
        }
        self.write_word(place.channel, 0xffff << 16);
        self.write_word(place.channel + 0x0c, LIST);
        self.write_word(place.channel, RUN << 16 | RUN);
    }

    fn memory(&self, address: u32, length: u32) -> Vec<u8> {
        let bytes = address..address + length;
        bytes.map(|a| self.board.read_u8(a).unwrap()).collect()
    }

    /// Sends a packet. The host accepts blocks of up to `limit` bytes.
    fn packet(&self, start: &[u8], limit: u16, dma: bool) {
        let [low, high] = limit.to_le_bytes();
        let values = [dma.into(), 0, 0, low, high, 0, 0xa0];
        for (register, value) in (1..).zip(values) {
            self.put(DISC, register, value);
        }
        assert_eq!((self.get(DISC, 7) & 0x89, self.get(DISC, 2)), (8, 1));
        let mut packet = start.to_vec();
        packet.resize(12, 0);
        self.write_data(DISC, &packet);
    }

    /// Sends a packet and fetches the reply.
    fn reply(&self, start: &[u8]) -> Vec<u8> {
        self.packet(start, 0xfffe, false);
        let mut data = Vec::new();
        loop {
            let status = self.status(DISC);
            assert_eq!(status & 1, 0, "{start:x?} failed");
            if status & 8 == 0 {
                assert_eq!(self.get(DISC, 2), 3);
                return data;
            }
            assert_eq!(self.get(DISC, 2), 2);
            let length = u16::from_le_bytes([self.get(DISC, 4), self.get(DISC, 5)]);
            let block = self.read_data(DISC, usize::from(length).next_multiple_of(2));
            data.extend(&block[..length.into()]);
        }
    }

    /// Sends a packet that must fail, and returns the reason.
    fn failure(&self, start: &[u8]) -> [u8; 3] {
        self.packet(start, 0xfffe, false);
        assert_eq!(self.status(DISC) & 9, 1);
        let key = self.get(DISC, 1) >> 4;
        let sense = self.reply(&[3, 0, 0, 0, 18]);
        assert_eq!((sense.len(), sense[2]), (18, key));
        [key, sense[12], sense[13]]
    }
}

#[test]
fn disk_identifies_itself() {
    let host = Host::new();
    host.command(0, 0, 0xec);
    assert_eq!(host.status(DISK), 0x58);
    let data = host.read_data(DISK, 512);
    assert_eq!(host.get(DISK, 7), 0x50);
    let word = |n: usize| u16::from_le_bytes([data[2 * n], data[2 * n + 1]]);
    let model: Vec<u8> = (27..=46).flat_map(|n| word(n).to_be_bytes()).collect();
    assert_eq!(model, format!("{:40}", "vBlub hard disk").as_bytes());
    assert_eq!((word(60), word(61)), (1000, 0));
    assert_eq!((word(100), word(101)), (1000, 0));
    assert_eq!(word(63) >> 8, 0);
    // The transfer mode that the host chooses is shown.
    host.put(DISK, 1, 3);
    host.command(0, 0x22, 0xef);
    assert_eq!(host.status(DISK), 0x50);
    host.command(0, 0, 0xec);
    assert_eq!(host.read_data(DISK, 512)[2 * 63 + 1], 4);
}

#[test]
fn disk_moves_data_through_the_register() {
    let host = Host::new();
    host.command(5, 3, 0x20);
    for n in 0..3 {
        assert_eq!(host.status(DISK), 0x58);
        assert_eq!(host.read_data(DISK, 512), expected((5 + n) * 512, 512));
    }
    assert_eq!(host.interrupt(), NOTHING_PENDING);
    assert_eq!(host.get(DISK, 7), 0x50);

    // Two sectors for each interrupt
    host.command(0, 2, 0xc6);
    host.status(DISK);
    host.command(8, 3, 0xc5);
    let data: Vec<u8> = (0..3 * 512u32).map(|n| (n / 3) as u8).collect();
    assert_eq!(host.interrupt(), NOTHING_PENDING);
    host.write_data(DISK, &data[..1024]);
    assert_eq!(host.status(DISK), 0x58);
    host.write_data(DISK, &data[1024..]);
    assert_eq!(host.status(DISK), 0x50);
    assert_eq!(host.disk.contents(8 * 512, 1536), data);
    assert_eq!(host.disk.contents(7 * 512, 512), expected(7 * 512, 512));
    assert_eq!(host.disk.contents(11 * 512, 512), expected(11 * 512, 512));
}

#[test]
fn disk_uses_dma() {
    let host = Host::new();
    // The registers take the high half of the address and count first.
    host.command(0, 0, 0x40);
    host.status(DISK);
    for (register, high, low) in [(2, 0, 4), (3, 0, 20), (4, 0, 0), (5, 0, 0)] {
        host.put(DISK, register, high);
        host.put(DISK, register, low);
    }
    host.put(DISK, 7, 0x25);
    assert_eq!(host.interrupt(), NOTHING_PENDING);
    host.start_dma(
        DISK,
        &[
            (INPUT_MORE | 1000, 0x2001),
            (INPUT_LAST | 1048, 0x4000),
            (STOP, 0),
        ],
    );
    assert_eq!(host.read_word(DISK.channel + 4), RUN);
    assert_eq!(host.memory(0x2001, 1000), expected(20 * 512, 1000));
    assert_eq!(host.memory(0x4000, 1048), expected(20 * 512 + 1000, 1048));
    assert_eq!(host.memory(0x4000 + 1048, 1), [0]);
    let mut lines = [host.interrupt(), host.interrupt()];
    if lines[0] == lines[1] {
        // The drive keeps asking until its status is read.
        host.get(DISK, 7);
        lines[1] = host.interrupt();
    }
    lines.sort();
    assert_eq!(lines, [2, 0x0d]);
    assert_eq!(host.get(DISK, 7), 0x50);

    // The other way, with the channel started before the drive
    host.start_dma(DISK, &[(OUTPUT_LAST | 1024, 0x2001), (STOP, 0)]);
    assert_eq!(host.read_word(DISK.channel + 4), RUN | ACTIVE);
    host.command(900, 2, 0xca);
    assert_eq!(host.read_word(DISK.channel + 4), RUN);
    assert_eq!(host.get(DISK, 7), 0x50);
    assert_eq!(
        host.disk.contents(900 * 512, 1000),
        expected(20 * 512, 1000)
    );
}

#[test]
fn disk_refuses_what_does_not_exist() {
    let host = Host::new();
    for command in [0x20, 0x30, 0xc8, 0xca, 0x40] {
        host.command(999, 1, command);
        assert_eq!(host.get(DISK, 7) & 1, 0);
        // The last sector exists, the one after it does not.
        host.command(999, 2, command);
        assert_eq!(host.status(DISK), 0x51);
        assert_eq!(host.get(DISK, 1), 0x10);
    }
    host.command(0, 1, 0xf1);
    assert_eq!((host.status(DISK), host.get(DISK, 1)), (0x51, 4));
    host.command(0, 0, 0xf8);
    let last = [3, 4, 5].map(|register| host.get(DISK, register));
    assert_eq!(last, [0xe7, 0x03, 0]);
    // Cylinder 0, head 1, sector 1 is sector 63.
    for (register, value) in (2..).zip([1, 1, 0, 0, 0xa1, 0x20]) {
        host.put(DISK, register, value);
    }
    assert_eq!(host.read_data(DISK, 512), expected(63 * 512, 512));
}

#[test]
fn drives_are_told_apart() {
    let host = Host::new();
    for (place, kind) in [(DISK, [0, 0]), (DISC, [0x14, 0xeb])] {
        host.put(place, 0x16, 4);
        host.put(place, 0x16, 0);
        assert_eq!([2, 3].map(|r| host.get(place, r)), [1, 1]);
        assert_eq!([4, 5].map(|r| host.get(place, r)), kind);
        // Nothing is at the second position.
        host.put(place, 6, 0x10);
        host.put(place, 7, 0xec);
        assert_eq!([2, 4, 7, 0x16].map(|r| host.get(place, r)), [0; 4]);
        assert_eq!(host.interrupt(), NOTHING_PENDING);
        host.put(place, 6, 0);
    }
    host.put(DISC, 7, 0xec);
    assert_eq!(host.status(DISC) & 1, 1);
    assert_eq!([4, 5].map(|r| host.get(DISC, r)), [0x14, 0xeb]);
    host.put(DISC, 7, 0xa1);
    assert_eq!(host.status(DISC) & 9, 8);
    assert_eq!(host.read_data(DISC, 512)[..2], [0xc0, 0x85]);
    assert_eq!(host.interrupt(), NOTHING_PENDING);
    // Interrupts can be switched off.
    host.put(DISK, 0x16, 2);
    host.command(0, 1, 0x20);
    assert_eq!(host.interrupt(), NOTHING_PENDING);
    host.put(DISK, 8, 0);
    assert_eq!(host.interrupt(), DISK.lines[0]);
}

#[test]
fn disc_is_read() {
    let host = Host::new();
    assert_eq!(host.reply(&[0x25]), [0, 0, 0, 99, 0, 0, 8, 0]);
    // In blocks of 1502 bytes, as the host wishes
    host.packet(&[0x28, 0, 0, 0, 0, 98, 0, 0, 2], 1502, false);
    let mut data = Vec::new();
    for length in [1502, 1502, 1092] {
        assert_eq!(host.status(DISC) & 9, 8);
        let shown = u16::from_le_bytes([host.get(DISC, 4), host.get(DISC, 5)]);
        assert_eq!(shown, length);
        data.extend(host.read_data(DISC, length.into()));
    }
    assert_eq!(host.status(DISC) & 9, 0);
    assert_eq!(data, expected(98 * 2048, 4096));

    host.packet(&[0xa8, 0, 0, 0, 0, 7, 0, 0, 0, 1], 0, true);
    host.start_dma(DISC, &[(INPUT_LAST | 2048, 0x3000), (STOP, 0)]);
    assert_eq!(host.memory(0x3000, 2048), expected(7 * 2048, 2048));
    assert_eq!((host.get(DISC, 7) & 9, host.get(DISC, 2)), (0, 3));
}

#[test]
fn bare_volume_gets_a_partition_map() {
    let mut volume = expected(0, 204_800);
    volume[1024..1026].copy_from_slice(b"H+");
    let host = Host::with_disc(volume.clone());
    assert_eq!(host.reply(&[0x25])[..4], [0, 0, 0, 115]);
    let map = host.reply(&[0x28, 0, 0, 0, 0, 0, 0, 0, 1]);
    assert_eq!(map[..4], *b"ER\x08\0");
    // The volume starts at block 64 and has 400 blocks of 512 bytes.
    assert_eq!(map[1024..1040], *b"PM\0\0\0\0\0\x02\0\0\0\x40\0\0\x01\x90");
    assert_eq!(map[1072..1082], *b"Apple_HFS\0");
    // A read across the end of the map
    let data = host.reply(&[0x28, 0, 0, 0, 0, 15, 0, 0, 3]);
    assert_eq!(data[..2048], [0; 2048]);
    assert_eq!(data[2048..], volume[..4096]);
    // The last sector
    let data = host.reply(&[0x28, 0, 0, 0, 0, 115, 0, 0, 1]);
    assert_eq!(data, volume[99 * 2048..]);

    // A disc with a map keeps it.
    volume[..2].copy_from_slice(b"ER");
    let host = Host::with_disc(volume);
    assert_eq!(host.reply(&[0x25])[..4], [0, 0, 0, 99]);
}

#[test]
fn disc_drive_describes_itself_and_its_disc() {
    let host = Host::new();
    let inquiry = host.reply(&[0x12, 0, 0, 0, 36]);
    assert_eq!((inquiry.len(), inquiry[0], inquiry[1]), (36, 5, 0x80));
    assert_eq!(&inquiry[8..23], b"VBLUB   DVD-ROM");
    // The host gets no more than it asks for, even if that is odd.
    assert_eq!(host.reply(&[0x12, 0, 0, 0, 5]), inquiry[..5]);
    let contents = [0, 18, 1, 1, 0, 0x14, 1, 0, 0, 0, 0, 0];
    let toc = host.reply(&[0x43, 0, 0, 0, 0, 0, 0, 0, 255]);
    assert_eq!(toc[..12], contents);
    assert_eq!(toc[12..], [0, 0x14, 0xaa, 0, 0, 0, 0, 100]);
    let toc = host.reply(&[0x43, 2, 0, 0, 0, 0, 0xaa, 0, 255]);
    assert_eq!(toc, [0, 10, 1, 1, 0, 0x14, 0xaa, 0, 0, 0, 3, 25]);
    let configuration = host.reply(&[0x46, 0, 0, 0, 0, 0, 0, 0, 255]);
    assert_eq!(
        configuration[..4],
        (configuration.len() as u32 - 4).to_be_bytes()
    );
    assert_eq!(configuration[6..8], [0, 8]);
    let mode = host.reply(&[0x5a, 0, 0x2a, 0, 0, 0, 0, 0, 255]);
    assert_eq!((mode.len(), mode[1], mode[8], mode[9]), (28, 26, 0x2a, 18));
}

#[test]
fn disc_drive_explains_failures() {
    let host = Host::new();
    assert_eq!(host.failure(&[0x28, 0, 0, 0, 0, 99, 0, 0, 2]), [5, 0x21, 0]);
    assert_eq!(host.failure(&[0xff]), [5, 0x20, 0]);
    // A reason is given once.
    assert_eq!(host.reply(&[3, 0, 0, 0, 18])[2], 0);
    assert_eq!(host.reply(&[0]), []);
    // The disc is kept while it is locked.
    host.reply(&[0x1e, 0, 0, 0, 1]);
    assert_eq!(host.failure(&[0x1b, 0, 0, 0, 2]), [5, 0x53, 2]);
    host.reply(&[0x1e, 0, 0, 0, 0]);
    host.reply(&[0x1b, 0, 0, 0, 2]);
    assert_eq!(host.failure(&[0]), [2, 0x3a, 0]);
}

#[test]
fn second_disk_has_its_own_contents() {
    let host = Host::new();
    let second = Shared(Arc::new(Mutex::new(Cursor::new(vec![9; 4096]))));
    let drive = Drive::HardDisk(Box::new(second.clone()));
    host.board.connect(0, 1, drive).unwrap();
    // The bit in the device register chooses the drive.
    let command = |device: u8, sector: u8, command: u8| {
        for (register, value) in (2..).zip([1, sector, 0, 0, device, command]) {
            host.put(DISK, register, value);
        }
    };
    let mut serials = [0xe0, 0xf0].map(|device| {
        command(device, 0, 0xec);
        host.status(DISK);
        host.read_data(DISK, 512)[20..40].to_vec()
    });
    serials.sort();
    assert!(serials[0] != serials[1]);
    command(0xf0, 7, 0x20);
    host.status(DISK);
    assert_eq!(host.read_data(DISK, 512), [9; 512]);
    command(0xf0, 1, 0x30);
    host.write_data(DISK, &[8; 512]);
    host.status(DISK);
    assert_eq!(second.contents(512, 512), [8; 512]);
    assert_eq!(host.disk.contents(512, 512), expected(512, 512));
    // It has eight sectors, the first one more.
    command(0xf0, 8, 0x20);
    assert_eq!(host.status(DISK), 0x51);
    command(0xe0, 8, 0x20);
    assert_eq!(host.status(DISK), 0x58);
    assert_eq!(host.read_data(DISK, 512), expected(8 * 512, 512));
}

#[test]
fn discs_are_changed() {
    let host = Host::new();
    let disc = |sectors: usize| Drive::Disc(Box::new(Cursor::new(vec![9; sectors * 2048])));
    host.reply(&[0x1e, 0, 0, 0, 1]);
    assert!(!host.board.change_disc(1, 0, Drive::NoDisc).unwrap());
    host.reply(&[0x1e, 0, 0, 0, 0]);
    assert!(host.board.change_disc(1, 0, disc(4)).unwrap());
    assert_eq!(host.failure(&[0]), [2, 0x3a, 0]);
    assert_eq!(host.failure(&[0]), [6, 0x28, 0]);
    assert_eq!(host.reply(&[0x25]), [0, 0, 0, 3, 0, 0, 8, 0]);
    assert!(host.board.change_disc(1, 0, Drive::NoDisc).unwrap());
    for _ in 0..2 {
        assert_eq!(host.failure(&[0]), [2, 0x3a, 0]);
    }
    // Only drives for discs take them.
    assert!(host.board.change_disc(0, 0, disc(4)).is_err());
    assert!(host.board.change_disc(1, 1, disc(4)).is_err());
}

/// Commands that only move numbers in memory need no device at the channel.
#[test]
fn channels_without_a_device_carry_out_lists() {
    let host = Host::new();
    let unused = Place {
        channel: MAC_IO + 0x8000,
        ..DISK
    };
    let [store, load] = [4, 5].map(|kind| kind << 28 | 6 << 24);
    let source = 0x2100;
    host.write_word(source, 0xcafe_f00d);
    host.write_word(0x2000, 0);
    host.write_word(LIST + 8, 0x0bad_beef);
    // A store of two bytes, one of four, and a load into the third command itself
    let list = [(store | 2, 0x2000), (store | 4, 0x2004), (load | 4, source)];
    host.write_word(LIST + 16 + 8, 0x600d_c0de);
    host.start_dma(unused, &[&list[..], &[(STOP, 0)]].concat());
    assert_eq!(host.read_word(0x2000), 0xbeef);
    assert_eq!(host.read_word(0x2004), 0x600d_c0de);
    assert_eq!(host.read_word(LIST + 32 + 8), 0xcafe_f00d);
    assert_eq!(host.read_word(unused.channel + 4), RUN);
}

#[test]
fn bridge_registers_keep_their_values() {
    let board = Host::new().board;
    assert_eq!(board.read_u32(0xf800_0000), Ok(7));
    for address in [0xf800_0040, MAC_IO + 0x38] {
        board.write_u32(address, 0x1234_5678).unwrap();
        assert_eq!(board.read_u32(address), Ok(0x1234_5678));
    }
    assert_eq!(board.read_u8(MAC_IO + 0x3a), Ok(0x56));
}

/// Zeros that come when the test wants
struct Held(mpsc::Receiver<()>, u64);

impl Read for Held {
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        self.0.recv().map_err(io::Error::other)?;
        buffer.fill(0);
        Ok(buffer.len())
    }
}

impl Write for Held {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        Ok(data.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Held {
    fn seek(&mut self, position: SeekFrom) -> io::Result<u64> {
        self.1 = match position {
            SeekFrom::Start(position) => position,
            _ => 512_000,
        };
        Ok(self.1)
    }
}

/// A guest that rests goes on as soon as its disk has finished.
#[test]
fn slow_disks_end_a_rest() {
    const LONG: Duration = Duration::from_secs(60);
    const BUSY: u8 = 0x80;
    let (gate, held) = mpsc::channel();
    let mut machine = Machine::new(1 << 20, &[0; 4]).unwrap();
    let drive = Drive::HardDisk(Box::new(Held(held, 0)));
    machine.board.connect(0, 0, drive).unwrap();
    machine.use_drive_threads().unwrap();
    for (register, value) in [(0x10u32, MAC_IO), (4, 2)] {
        let address: u32 = 1 << 23 | register;
        let board = &machine.board;
        board.write_u32(0xf280_0000, address.swap_bytes()).unwrap();
        board.write_u32(0xf2c0_0000, value.swap_bytes()).unwrap();
    }
    // The guest: a loop at 0
    machine.board.write_u32(0, 0x4800_0000).unwrap();
    machine.cpu.pc = 0;
    let status = |machine: &Machine| machine.board.read_u8(DISK.registers + 0x160).unwrap();

    let start = Instant::now();
    assert!(!machine.wait_for_drives(LONG));
    for (register, value) in (2..).zip([1, 0, 0, 0, 0xe0, 0x20]) {
        let address = DISK.registers + 16 * register;
        machine.board.write_u8(address, value).unwrap();
    }
    assert!(machine.wait_for_drives(Duration::from_millis(1)));
    machine.run(10, |_, _| {}).unwrap();
    assert_eq!(status(&machine), BUSY);
    gate.send(()).unwrap();
    assert!(machine.wait_for_drives(LONG));
    machine.run(10, |_, _| {}).unwrap();
    assert_eq!(status(&machine) & BUSY, 0);
    assert!(!machine.wait_for_drives(LONG));
    assert!(start.elapsed() < LONG);
}
