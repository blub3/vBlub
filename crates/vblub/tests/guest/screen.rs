//! Guest program: a firmware that shows a picture and does what it is told
//! through the serial port, one letter at a time.
#![no_std]
#![no_main]

use core::arch::global_asm;

global_asm!(
    ".section .reset, \"ax\"",
    ".globl _start",
    "_start:",
    "lis 1, 0x10", // stack below 1 MB of RAM
    "stwu 1, -64(1)",
    "b main",
);

const MAC_IO: u32 = 0x8000_0000;
const CONTROL_A: u32 = MAC_IO + 0x1_3020;
const DATA_A: u32 = MAC_IO + 0x1_3030;
const VIA: u32 = MAC_IO + 0x1_6000;
const PICTURE: u32 = 0x9000_0000;
const DISPLAY: u32 = 0x9100_0000;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

// SAFETY of all three: the addresses are those of devices.
fn write(address: u32, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}

fn read_byte(address: u32) -> u8 {
    unsafe { (address as *const u8).read_volatile() }
}

fn write_byte(address: u32, value: u8) {
    unsafe { (address as *mut u8).write_volatile(value) }
}

fn configure(slot: u32, register: u32, value: u32) {
    write(0xf280_0000, (1 << slot | register).swap_bytes());
    write(0xf2c0_0000, value.swap_bytes());
}

fn put(byte: u8) {
    while read_byte(CONTROL_A) & 4 == 0 {}
    write_byte(DATA_A, byte);
}

fn get() -> u8 {
    while read_byte(CONTROL_A) & 1 == 0 {}
    read_byte(DATA_A)
}

fn via(register: u32) -> u32 {
    VIA + 512 * register
}

/// Sends a command to the power management unit.
fn pmu(message: &[u8]) {
    for byte in message {
        write_byte(via(11), 0x1c);
        write_byte(via(10), *byte);
        write_byte(via(0), read_byte(via(0)) & !0x10);
        while read_byte(via(0)) & 8 != 0 {}
        write_byte(via(0), read_byte(via(0)) | 0x10);
        while read_byte(via(0)) & 8 == 0 {}
    }
}

fn set_mode(width: u16, height: u16) {
    for (register, value) in [(1, width), (2, height), (3, 32), (4, 0x41)] {
        let address = DISPLAY + 0x500 + 2 * register;
        // SAFETY: a register of the graphics card
        unsafe { (address as *mut u16).write_volatile(value.swap_bytes()) };
    }
}

/// Reads a sector of the last hard disk and returns its first byte, or `e` after an
/// error.
fn read_disk(sector: u16) -> u8 {
    const LAST: u32 = MAC_IO + 0x2_1000;
    let [high, low] = sector.to_be_bytes();
    for (register, value) in [(6, 0xf0), (2, 1), (3, low), (4, high), (5, 0), (7, 0x20)] {
        write_byte(LAST + 16 * register, value);
    }
    let mut status = 0x80;
    while status & 0x80 != 0 {
        status = read_byte(LAST + 0x70);
    }
    if status & 1 != 0 {
        return b'e';
    }
    let mut first = None;
    for _ in 0..256 {
        // SAFETY: the data register of the drive
        let data = unsafe { (LAST as *const u16).read_volatile() };
        first.get_or_insert(data);
    }
    first.map_or(b'e', |data| data as u8)
}

/// Plays the same sample again and again, on both sides with another sign.
fn play() {
    const CHANNEL: u32 = MAC_IO + 0x8800;
    const LIST: u32 = 0x4_0000;
    const SOUND: u32 = 0x5_0000;
    const BYTES: u32 = 0x1000;
    for n in 0..BYTES / 4 {
        write(SOUND + 4 * n, 0x2000_e000);
    }
    // One command, which always jumps to itself
    for (n, value) in [0x000c_0000 | BYTES, SOUND, LIST, 0].into_iter().enumerate() {
        write(LIST + 4 * n as u32, value.swap_bytes());
    }
    write(CHANNEL + 0xc, LIST.swap_bytes());
    write(CHANNEL, 0x8000_8000_u32.swap_bytes());
}

/// Writes a sector of the first hard disk, full of the letter `w`. Returns that, or `e`
/// after an error.
fn write_disk(sector: u16) -> u8 {
    const FIRST: u32 = MAC_IO + 0x2_0000;
    let [high, low] = sector.to_be_bytes();
    for (register, value) in [(6, 0xe0), (2, 1), (3, low), (4, high), (5, 0), (7, 0x30)] {
        write_byte(FIRST + 16 * register, value);
    }
    let wait = || {
        let mut status = 0x80;
        while status & 0x80 != 0 {
            status = read_byte(FIRST + 0x70);
        }
        status & 1 == 0
    };
    if !wait() {
        return b'e';
    }
    for _ in 0..256 {
        // SAFETY: the data register of the drive
        unsafe { (FIRST as *mut u16).write_volatile(0x7777) };
    }
    if wait() { b'w' } else { b'e' }
}

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    configure(23, 0x10, MAC_IO);
    configure(23, 4, 2);
    configure(16, 0x10, PICTURE);
    configure(16, 0x18, DISPLAY);
    configure(16, 4, 2);
    let mut colour = 0x10_2030;
    let mut sector = 100;
    let mut written = 0;
    set_mode(64, 48);
    loop {
        for n in 0..80 * 60 {
            write(PICTURE + 4 * n, colour);
        }
        put(b'.');
        match get() {
            b'c' => colour += 0x01_0101,
            b'd' => {
                put(read_disk(sector));
                // Far enough that nobody has read it yet
                sector += 300;
            }
            b'w' => {
                put(write_disk(written));
                // In another cluster of the image, which has to grow for it
                written += 128;
            }
            b's' => set_mode(80, 60),
            b'p' => play(),
            b'u' => write(MAC_IO + 0x7_fffc, 0),
            b'r' => pmu(&[0xd0]),
            b'o' => pmu(b"\x7eMATT"),
            // Nothing is there, which stops the processor.
            b'x' => _ = read_byte(0xf600_0000),
            _ => {}
        }
    }
}
