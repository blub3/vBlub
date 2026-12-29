//! What a processor finds at the moment when the disk interrupts it, or tells in
//! RAM that a transfer is over, while the other processor or the thread of the
//! drive has just finished it.

use super::*;
use crate::ata::Drive;
use std::{
    io::{self, Cursor, Read, Seek, SeekFrom, Write},
    sync::atomic::{AtomicU32, Ordering},
};

const MAC_IO: u32 = 0x8000_0000;
pub const DISK: u32 = MAC_IO + 0x2_0000;
const CHANNEL: u32 = MAC_IO + 0x8b00;
pub const CONTROLLER: u32 = MAC_IO + 0x4_0000;
pub const DISK_LINE: u32 = 0x0d;
/// Offsets for processor 0
const ACKNOWLEDGE: u32 = CONTROLLER + 0x2_00a0;
const END: u32 = CONTROLLER + 0x2_00b0;

const SECTORS: u32 = 8;
const LIST: u32 = 0x1000;
/// Not in one piece, like the buffers of a guest
const PIECES: [(u32, u32); 3] = [(0x2ff0, 0x10), (0x5000, 0x800), (0x4010, 0x7f0)];
const RUN: u32 = 0x8000;
const ACTIVE: u32 = 0x400;
/// In the last word of a command: it is over, and nothing is left.
const DONE: u32 = (RUN | ACTIVE) << 16;

/// Each word tells its place. Some accesses take longer than the machine waits
/// for them, so the thread of the drive ends the transfer.
struct Disk {
    contents: Cursor<Vec<u8>>,
    accesses: u32,
}

impl Disk {
    fn new() -> Self {
        let words = (0..64 * SECTORS * 128).flat_map(u32::to_be_bytes);
        Self {
            contents: Cursor::new(words.collect()),
            accesses: 0,
        }
    }

    fn take_time(&mut self) {
        self.accesses += 1;
        if self.accesses.is_multiple_of(4) {
            thread::sleep(Duration::from_micros(120));
        }
    }
}

impl Read for Disk {
    fn read(&mut self, to: &mut [u8]) -> io::Result<usize> {
        self.take_time();
        self.contents.read(to)
    }
}

impl Write for Disk {
    fn write(&mut self, from: &[u8]) -> io::Result<usize> {
        self.take_time();
        self.contents.write(from)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl Seek for Disk {
    fn seek(&mut self, to: SeekFrom) -> io::Result<u64> {
        self.contents.seek(to)
    }
}

fn read(place: &Place, address: u32) -> u32 {
    let value = place.read_u32(address).unwrap().swap_bytes();
    place.go_on();
    value
}

fn write(place: &Place, address: u32, value: u32) {
    place.write_u32(address, value.swap_bytes()).unwrap();
    place.go_on();
}

fn write_byte(place: &Place, address: u32, value: u8) {
    place.write_u8(address, value).unwrap();
    place.go_on();
}

/// The second processor starts a transfer, as a driver does.
fn start(place: &Place, round: u32) {
    for (n, (address, bytes)) in (0..).zip(PIECES) {
        let last = n as usize == PIECES.len() - 1;
        let kind = if last { 3 } else { 2 };
        for (at, word) in (0..).zip([kind << 28 | bytes, address, 0, 0]) {
            write(place, LIST + n * 16 + at * 4, word);
        }
        (address..address + bytes)
            .step_by(4)
            .for_each(|at| place.write_u32(at, u32::MAX).unwrap());
    }
    let stop = LIST + PIECES.len() as u32 * 16;
    (0..4).for_each(|at| write(place, stop + at * 4, if at == 0 { 7 << 28 } else { 0 }));

    write(place, CHANNEL, (RUN | 0xff) << 16);
    write(place, CHANNEL + 0x0c, LIST);
    let sector = round % 64 * SECTORS;
    for (register, value) in [
        (6, 0xe0),
        (2, SECTORS),
        (3, sector),
        (4, sector >> 8),
        (5, 0),
    ] {
        write_byte(place, DISK + register * 16, value as u8);
    }
    // Which of the two is last differs between drivers.
    if round.is_multiple_of(2) {
        write_byte(place, DISK + 0x70, 0xc8);
        write(place, CHANNEL, RUN << 16 | RUN);
    } else {
        write(place, CHANNEL, RUN << 16 | RUN);
        write_byte(place, DISK + 0x70, 0xc8);
    }
}

/// What must be in RAM when the transfer is over. What came last is looked at
/// first: a moment later it would be there in any case.
fn check_ram(place: &Place, round: u32, by: &str) {
    let mut word = (round % 64 + 1) * SECTORS * 128;
    for (address, bytes) in PIECES.into_iter().rev() {
        for at in (address..address + bytes).step_by(4).rev() {
            word -= 1;
            assert_eq!(place.read_u32(at), Ok(word), "{by}: round {round}, {at:#x}");
        }
    }
    for n in (0..PIECES.len() as u32).rev() {
        let end = place.read_u32(LIST + n * 16 + 12).unwrap().swap_bytes();
        assert_eq!(end, DONE, "{by}: end of command {n} in round {round}");
    }
}

/// Tells the other thread that this one is over, also after a panic. It would
/// wait for ever.
struct Over<'a>(&'a AtomicBool);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

/// With a disk, and with KeyLargo at its address
pub fn board_with_disk() -> Board {
    let board = Board::new(1 << 20);
    for (register, value) in [(0x10_u32, MAC_IO), (4, 2)] {
        let address = 1 << 23 | register;
        board.write_u32(0xf280_0000, address.swap_bytes()).unwrap();
        board
            .write_u32(0xf2c0_0000, u32::swap_bytes(value))
            .unwrap();
    }
    board
        .connect(0, 0, Drive::HardDisk(Box::new(Disk::new())))
        .unwrap();
    board
}

/// `ROUNDS` in the environment asks for more of them.
#[test]
fn a_transfer_is_complete_when_it_says_so() {
    let rounds = std::env::var("ROUNDS").map_or(5000, |text| text.parse().unwrap());
    let board = &board_with_disk();
    board.use_drive_threads().unwrap();
    board.use_company(Company::default());
    board.company().unwrap().time.set(0, u64::MAX, true);

    // Rounds that were started, and those that are over
    let started = &AtomicU32::new(0);
    let finished = &AtomicU32::new(0);
    let [first_is_over, second_is_over] = &[(); 2].map(|()| AtomicBool::new(false));
    let place = |number| Place {
        board,
        company: board.company().unwrap(),
        number,
        has_stopped: AtomicBool::new(true),
        has_announced: AtomicBool::new(false),
    };
    thread::scope(|scope| {
        scope.spawn(move || {
            let _over = Over(second_is_over);
            let place = place(1);
            place.go_on();
            for round in 0..rounds {
                while finished.load(Ordering::Acquire) != round {
                    if first_is_over.load(Ordering::Acquire) {
                        return;
                    }
                    place.go_on();
                    hint::spin_loop();
                }
                start(&place, round);
                started.store(round + 1, Ordering::Release);
            }
        });
        let _over = Over(first_is_over);
        let place = place(0);
        place.go_on();
        for (register, value) in [
            (0x2_0080, 0),
            (0x1_0010 + DISK_LINE * 32, 1),
            (0x1_0000 + DISK_LINE * 32, 1 << 22 | 8 << 16 | DISK_LINE),
        ] {
            write(&place, CONTROLLER + register, value);
        }
        let last = LIST + (PIECES.len() as u32 - 1) * 16 + 12;
        for round in 0..rounds {
            let limit = Instant::now() + Duration::from_secs(10);
            let mut was_told = false;
            loop {
                assert!(Instant::now() < limit, "no interrupt in round {round}");
                place.go_on();
                if board.has_work(place.company.time.now()) {
                    place.stand();
                    board.do_work();
                    place.go_on();
                }
                // The interrupt of the transfer before is gone, so this is new.
                if board.interrupts(0) {
                    break;
                }
                // Half of the rounds look at RAM as well.
                let looks = if round % 4 < 2 && !was_told { 500 } else { 0 };
                if (0..looks).any(|_| place.read_u32(last) == Ok(DONE.swap_bytes())) {
                    check_ram(&place, round, "RAM");
                    was_told = true;
                }
            }
            check_ram(&place, round, "interrupt");
            assert_eq!(read(&place, CHANNEL + 4) & (ACTIVE | 0x800), 0, "{round}");
            assert_eq!(read(&place, ACKNOWLEDGE), DISK_LINE, "round {round}");
            // The driver is in the middle of its start until then.
            while started.load(Ordering::Acquire) != round + 1 {
                let is_over = second_is_over.load(Ordering::Acquire);
                assert!(!is_over || started.load(Ordering::Acquire) == rounds);
                place.go_on();
                hint::spin_loop();
            }
            let status = place.read_u8(DISK + 0x70).unwrap();
            place.go_on();
            assert_eq!(status, 0x50, "status of the drive in round {round}");
            write(&place, END, 0);
            assert!(!board.interrupts(0), "round {round}");
            // Nothing is left from this round that looks like the next one.
            write(&place, last, 0);
            finished.store(round + 1, Ordering::Release);
        }
    });
}
