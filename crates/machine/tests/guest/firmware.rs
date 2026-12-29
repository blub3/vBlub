//! Guest program: a firmware that finds the serial port on the PCI bus and
//! talks through it.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};

global_asm!(
    ".section .reset, \"ax\"",
    ".globl _start",
    "_start:",
    "lis 1, 0x10", // stack below 1 MB of RAM
    "stwu 1, -64(1)",
    "b main",
    // The handler of external interrupts, in the ROM as after a reset
    ".section .external, \"axR\"", // R: keep it although nothing refers to it
    "stwu 1, -160(1)",
    "stw 0, 8(1)",
    "stmw 3, 12(1)",
    "mflr 0",
    "stw 0, 128(1)",
    "mfcr 0",
    "stw 0, 132(1)",
    "mfctr 0",
    "stw 0, 136(1)",
    "mfxer 0",
    "stw 0, 140(1)",
    "bl interrupted",
    "lwz 0, 128(1)",
    "mtlr 0",
    "lwz 0, 132(1)",
    "mtcrf 255, 0",
    "lwz 0, 136(1)",
    "mtctr 0",
    "lwz 0, 140(1)",
    "mtxer 0",
    "lwz 0, 8(1)",
    "lmw 3, 12(1)",
    "addi 1, 1, 160",
    "rfi",
    ".previous",
);

const CONFIG_ADDRESS: *mut u32 = 0xf280_0000 as *mut u32;
const CONFIG_DATA: *mut u32 = 0xf2c0_0000 as *mut u32;
const MAC_IO: u32 = 0x8000_0000;
const CONTROL_A: *mut u8 = (MAC_IO + 0x1_3020) as *mut u8;
const INTERRUPT_CONTROLLER: u32 = MAC_IO + 0x4_0000;
/// Interrupt line of serial port A
const LINE_A: u32 = 0x25;
const VIA: u32 = MAC_IO + 0x1_6000;
/// Interrupt line of the power management unit
const LINE_PMU: u32 = 0x2f;
/// In RAM: set when the interrupt handler received the last character
const FINISHED: *mut u32 = 0x8000 as *mut u32;
const DATA_A: *mut u8 = (MAC_IO + 0x1_3030) as *mut u8;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

fn select(slot: u32, register: u32) {
    let address = 1 << slot | register;
    // SAFETY: these are device registers.
    unsafe {
        while CONFIG_ADDRESS.read_volatile().swap_bytes() != address {
            CONFIG_ADDRESS.write_volatile(address.swap_bytes());
        }
    }
}

fn config_read(slot: u32, register: u32) -> u32 {
    select(slot, register);
    // SAFETY: as above
    unsafe { CONFIG_DATA.read_volatile().swap_bytes() }
}

fn config_write(slot: u32, register: u32, value: u32) {
    select(slot, register);
    // SAFETY: as above
    unsafe { CONFIG_DATA.write_volatile(value.swap_bytes()) }
}

fn put(byte: u8) {
    // SAFETY: called after the serial port was set up
    unsafe {
        while CONTROL_A.read_volatile() & 4 == 0 {}
        DATA_A.write_volatile(byte);
    }
}

fn get() -> u8 {
    // SAFETY: as above
    unsafe {
        while CONTROL_A.read_volatile() & 1 == 0 {}
        DATA_A.read_volatile()
    }
}

fn put_number(value: u32) {
    for shift in (0..8).rev() {
        let digit = (value >> (4 * shift) & 15) as u8;
        put(if digit < 10 {
            b'0' + digit
        } else {
            b'a' + digit - 10
        });
    }
}

fn via(register: u32) -> *mut u8 {
    (VIA + 512 * register) as *mut u8
}

/// Transfers one byte in the direction that was set, as NetBSD does.
fn pmu_transfer() {
    // SAFETY: device registers
    unsafe {
        via(0).write_volatile(via(0).read_volatile() & !0x10);
        while via(0).read_volatile() & 8 != 0 {}
        via(0).write_volatile(via(0).read_volatile() | 0x10);
        while via(0).read_volatile() & 8 == 0 {}
    }
}

fn pmu(message: &[u8], response: &mut [u8]) {
    // SAFETY: device registers
    unsafe {
        for byte in message {
            via(11).write_volatile(0x1c);
            via(10).write_volatile(*byte);
            pmu_transfer();
        }
        for byte in response {
            via(11).write_volatile(0x0c);
            via(10).read_volatile();
            pmu_transfer();
            *byte = via(10).read_volatile();
        }
    }
}

/// Reads the time base. LLVM would write `mftb` in the form of `mfspr`, which a G4
/// does not accept.
fn time_base() -> u32 {
    let now;
    // SAFETY: only reads a register
    unsafe { asm!(".long 0x7c6c42e6", out("3") now) }; // mftb 3
    now
}

/// What the first timer of the VIA counted while the time base went on by `WAIT` ticks
/// or a few more, and how many those were
fn measure_clocks() -> (u32, u32) {
    const WAIT: u32 = 55_000;
    let counter = || {
        // SAFETY: device registers
        let [high, low, again] = [5, 4, 5].map(|n| unsafe { via(n).read_volatile() });
        // Between two reads, the lower byte can go below zero.
        (high == again).then(|| u16::from_be_bytes([high, low]))
    };
    // SAFETY: device registers. The higher byte starts the timer.
    unsafe {
        via(4).write_volatile(0xff);
        via(5).write_volatile(0xff);
    }
    let start = time_base();
    let mut passed = 0;
    while passed < WAIT {
        passed = time_base().wrapping_sub(start);
    }
    loop {
        if let Some(left) = counter() {
            return (u32::from(u16::MAX - left), passed);
        }
    }
}

fn controller(register: u32) -> *mut u32 {
    (INTERRUPT_CONTROLLER + register) as *mut u32
}

fn write_serial(register: u8, value: u8) {
    // SAFETY: device registers
    unsafe {
        CONTROL_A.write_volatile(if register >= 8 {
            register
        } else {
            register & 7
        });
        CONTROL_A.write_volatile(value);
    }
}

/// Resets the interrupt controller, which clears the bit when it is done; masks all
/// sources; and lets two of them through to this processor, at a level that it accepts.
fn enable_interrupts() {
    // SAFETY: device registers, which are little-endian
    unsafe {
        let write = |register, value: u32| controller(register).write_volatile(value.swap_bytes());
        write(0x1020, 1 << 31);
        while controller(0x1020).read_volatile().swap_bytes() >> 31 != 0 {}
        let sources = controller(0x1000).read_volatile().swap_bytes() >> 16 & 0x7ff;
        for n in 0..=sources {
            write(0x1_0000 + 32 * n, 1 << 31);
        }
        write(0x10e0, 0xff);
        write(0x1020, 1 << 29);
        write(0x2_0080, 0);
        write(0x1_0010 + 32 * LINE_A, 1);
        write(0x1_0000 + 32 * LINE_A, 1 << 22 | 8 << 16 | LINE_A);
        write(0x1_0010 + 32 * LINE_PMU, 1);
        write(0x1_0000 + 32 * LINE_PMU, 1 << 22 | 8 << 16 | LINE_PMU);
    }
    write_serial(1, 0x10);
    write_serial(9, 0x08);
}

/// Called with interrupts disabled.
#[unsafe(no_mangle)]
extern "C" fn interrupted() {
    // SAFETY: device registers, and a word that nothing else uses
    unsafe {
        loop {
            match controller(0x2_00a0).read_volatile().swap_bytes() {
                LINE_A => {}
                0xff => break,
                LINE_PMU => {
                    // The line is low now, and high after the reason was read.
                    let before = ((MAC_IO + 0x59) as *mut u8).read_volatile();
                    let mut reason = [0; 2];
                    pmu(&[0x78], &mut reason);
                    let after = ((MAC_IO + 0x59) as *mut u8).read_volatile();
                    if (before, reason, after) == (0, [1, 0x80], 2) {
                        FINISHED.write_volatile(1);
                    }
                }
                _ => put(b'?'),
            }
            while CONTROL_A.read_volatile() & 1 != 0 {
                let byte = DATA_A.read_volatile();
                put(byte + 1);
                if byte == b'!' {
                    FINISHED.write_volatile(1);
                }
            }
            controller(0x2_00b0).write_volatile(0);
        }
    }
}

/// Sleeps until the interrupt handler has seen the last character.
fn wait_for_interrupts() {
    // SAFETY: the handler is in place and keeps all registers.
    unsafe {
        FINISHED.write_volatile(0);
        let state: u32;
        asm!("mfmsr {}", out(reg) state);
        asm!("mtspr 1008, {}", in(reg) 1 << 22); // HID0: nap
        while FINISHED.read_volatile() == 0 {
            // Enables interrupts and stops in one step
            asm!("mtmsr {}", "isync", in(reg) state | 1 << 18 | 1 << 15);
            asm!("mtmsr {}", in(reg) state);
        }
    }
}

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    let slot = (11..32).find(|&slot| config_read(slot, 0) == 0x0022_106b);
    let Some(slot) = slot else { loop {} };
    config_write(slot, 0x10, u32::MAX);
    let size = !config_read(slot, 0x10) + 1;
    config_write(slot, 0x10, MAC_IO);
    config_write(slot, 4, 2);

    put_number(slot);
    put(b' ');
    put_number(size);
    put(b' ');
    // SAFETY: the firmware configuration device is there.
    unsafe {
        (0xf000_0510 as *mut u16).write_volatile(0);
        for _ in 0..4 {
            put((0xf000_0512 as *mut u8).read_volatile());
        }
        (0xf000_0510 as *mut u16).write_volatile(0x1234);
    }
    put(b'\n');
    loop {
        match get() {
            b'\r' => break,
            b'#' => pmu(&[0xd0], &mut []), // restart
            byte => put(byte.to_ascii_uppercase()),
        }
    }
    let (mut version, mut time) = ([0], [0; 4]);
    pmu(&[0xea], &mut version);
    pmu(&[0x38], &mut time);
    put_number(version[0].into());
    put(b' ');
    put_number(u32::from_be_bytes(time));
    let (via_ticks, time_base_ticks) = measure_clocks();
    put(b' ');
    put_number(via_ticks);
    put(b' ');
    put_number(time_base_ticks);

    enable_interrupts();
    wait_for_interrupts();
    // Again, for the interrupt that comes every second
    pmu(&[0x70, 0x80], &mut []);
    wait_for_interrupts();
    pmu(b"\x7eMATT", &mut [0]);
    // SAFETY: nothing is there, which stops the processor.
    unsafe {
        ((MAC_IO + 0x7_fffc) as *mut u32).write_volatile(0);
        asm!("lwz {0}, 0({0})", inout(reg_nonzero) 0xf600_0000u32 => _);
    }
    loop {}
}
