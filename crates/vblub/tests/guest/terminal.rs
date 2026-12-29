//! Guest program: a firmware that sends to the serial port what changes a terminal.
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

/// A title, a colour, clearing the screen in two ways, a letter in two bytes, and one
/// byte that is no letter
const TEXT: &[u8] = b"one\x1b]0;title\x07\x1b[31mtwo\x1b[2J\xc2\x9b2Jthree \xc3\xbc \xff\nend\n";

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

// SAFETY of both: the addresses are those of devices.
fn configure(slot: u32, register: u32, value: u32) {
    unsafe {
        (0xf280_0000 as *mut u32).write_volatile((1 << slot | register).swap_bytes());
        (0xf2c0_0000 as *mut u32).write_volatile(value.swap_bytes());
    }
}

fn put(byte: u8) {
    unsafe {
        while (CONTROL_A as *const u8).read_volatile() & 4 == 0 {}
        (DATA_A as *mut u8).write_volatile(byte);
    }
}

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    configure(23, 0x10, MAC_IO);
    configure(23, 4, 2);
    TEXT.iter().copied().for_each(put);
    loop {}
}
