//! Guest program: keeps timers, both drives, DMA, the page table and most
//! devices busy at once, and prints a checksum of everything it saw after each
//! round. It runs from RAM with address translation.
#![no_std]
#![no_main]

use core::arch::{asm, global_asm};

global_asm!(
    // Writable, so that the linker does not join it with the RAM far below
    ".section .reset, \"awx\"",
    ".globl _start",
    "_start:",
    "lis 1, 0x10", // stack below 1 MB of RAM
    "stwu 1, -64(1)",
    "lis 3, main@ha",
    "addi 3, 3, main@l",
    "mtctr 3",
    "bctr",
    // The handlers are in RAM. They keep all registers that Rust uses.
    ".macro handler function",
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
    "bl \\function",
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
    ".endm",
    ".section .external, \"axR\"", // R: keep it although nothing refers to it
    "handler interrupted",
    ".section .decrementer, \"axR\"",
    "handler decrementer_passed_zero",
    ".previous",
);

const MAC_IO: u32 = 0x8000_0000;
const USB: u32 = 0x8010_0000;
const CONTROL_A: u32 = MAC_IO + 0x1_3020;
const DATA_A: u32 = MAC_IO + 0x1_3030;
const VIA: u32 = MAC_IO + 0x1_6000;
const INTERRUPT_CONTROLLER: u32 = MAC_IO + 0x4_0000;
/// Nothing is at this register and those after it.
const UNKNOWN: u32 = MAC_IO + 0x7_0000;
/// The second bank of the settings memory
const FLASH: u32 = 0xfff0_6000;

struct Place {
    registers: u32,
    channel: u32,
    lines: [u32; 2],
    /// Where the interrupt handler counts the interrupts of these lines
    counts: [u32; 2],
}

const DISK: Place = Place {
    registers: MAC_IO + 0x2_0000,
    channel: MAC_IO + 0x8b00,
    lines: [0x0d, 2],
    counts: [0x8_0000, 0x8_0004],
};
const DISC: Place = Place {
    registers: MAC_IO + 0x2_1000,
    channel: MAC_IO + 0x8d00,
    lines: [0x0e, 3],
    counts: [0x8_0008, 0x8_000c],
};
const LINE_VIA: u32 = 0x19;

// Places in RAM
const TIMER_COUNT: u32 = 0x8_0010;
const DECREMENTER_COUNT: u32 = 0x8_0014;
/// Instructions that the program changes
const FUNCTION: u32 = 0x8_8000;
/// Commands for DMA
const LIST: u32 = 0x9_0000;
/// The USB controller writes here once per millisecond.
const USB_AREA: u32 = 0x9_1000;
const BUFFER: u32 = 0xa_0000;
/// 16 pages that are mapped at `MAPPED`
const PAGES: u32 = 0xb_0000;
const TABLE: u32 = 0xc_0000;

const MAPPED: u32 = 0x4000_0000;
const SEGMENT: u32 = 0x123;

const DECREMENTER_TICKS: u32 = 700;

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}

// SAFETY of all four: the program owns the whole machine, and all addresses are
// those of devices or of RAM that only these functions use.
fn read(address: u32) -> u32 {
    unsafe { (address as *const u32).read_volatile() }
}

fn write(address: u32, value: u32) {
    unsafe { (address as *mut u32).write_volatile(value) }
}

fn read_byte(address: u32) -> u8 {
    unsafe { (address as *const u8).read_volatile() }
}

fn write_byte(address: u32, value: u8) {
    unsafe { (address as *mut u8).write_volatile(value) }
}

/// Device registers are little-endian.
fn set(address: u32, value: u32) {
    write(address, value.swap_bytes());
}

fn get(address: u32) -> u32 {
    read(address).swap_bytes()
}

fn configure(slot: u32, register: u32, value: u32) {
    set(0xf280_0000, 1 << slot | register);
    set(0xf2c0_0000, value);
}

fn put(byte: u8) {
    while read_byte(CONTROL_A) & 4 == 0 {}
    write_byte(DATA_A, byte);
}

fn put_number(value: u32) {
    for shift in (0..8).rev() {
        let digit = (value >> (4 * shift) & 15) as u8;
        put(digit + if digit < 10 { b'0' } else { b'a' - 10 });
    }
}

fn via(register: u32) -> u32 {
    VIA + 512 * register
}

/// Transfers one byte in the direction that was set.
fn pmu_transfer() {
    write_byte(via(0), read_byte(via(0)) & !0x10);
    while read_byte(via(0)) & 8 != 0 {}
    write_byte(via(0), read_byte(via(0)) | 0x10);
    while read_byte(via(0)) & 8 == 0 {}
}

/// The clock of the power management unit. Timer 1 of the VIA stays repeating.
fn clock() -> u32 {
    write_byte(via(11), 0x5c);
    write_byte(via(10), 0x38);
    pmu_transfer();
    let mut time = 0;
    for _ in 0..4 {
        write_byte(via(11), 0x4c);
        read_byte(via(10));
        pmu_transfer();
        time = time << 8 | u32::from(read_byte(via(10)));
    }
    time
}

fn time_base() -> u32 {
    let ticks;
    // SAFETY: reads a register. LLVM would write `mftb` in a form that a G4 does
    // not accept.
    unsafe { asm!(".long 0x7c6c42e6", out("3") ticks) }; // mftb 3
    ticks
}

fn count(address: u32) {
    write(address, read(address) + 1);
}

#[unsafe(no_mangle)]
extern "C" fn decrementer_passed_zero() {
    count(DECREMENTER_COUNT);
    // SAFETY: starts it again.
    unsafe { asm!("mtdec {}", in(reg) DECREMENTER_TICKS) };
}

#[unsafe(no_mangle)]
extern "C" fn interrupted() {
    loop {
        let line = get(INTERRUPT_CONTROLLER + 0x2_00a0);
        if line == 0xff {
            break;
        }
        if line == LINE_VIA {
            read_byte(via(4));
            count(TIMER_COUNT);
        }
        for place in [&DISK, &DISC] {
            if line == place.lines[0] {
                read_byte(place.registers + 0x70);
                count(place.counts[0]);
            } else if line == place.lines[1] {
                count(place.counts[1]);
            }
        }
        write(INTERRUPT_CONTROLLER + 0x2_00b0, 0);
    }
}

fn wait_for_more(address: u32, old: u32) {
    while read(address) == old {}
}

fn command(place: &Place, first: u32, values: &[u8]) {
    for (register, &value) in (first..).zip(values) {
        write_byte(place.registers + 16 * register, value);
    }
}

fn read_data(place: &Place, to: u32, bytes: u32) {
    for at in (0..bytes).step_by(2) {
        // SAFETY: as for the functions above
        unsafe {
            let data = (place.registers as *const u16).read_volatile();
            ((to + at) as *mut u16).write_volatile(data);
        }
    }
}

fn start_channel(place: &Place, commands: &[(u32, u32)]) {
    for (address, &(command, target)) in (LIST..).step_by(16).zip(commands) {
        set(address, command);
        set(address + 4, target);
        write(address + 12, 0);
    }
    set(place.channel, 0xffff << 16);
    set(place.channel + 0xc, LIST);
    set(place.channel, 1 << 31 | 1 << 15);
}

const INPUT_MORE: u32 = 2 << 28;
const INPUT_LAST: u32 = 3 << 28 | 3 << 20; // with interrupt
const OUTPUT_LAST: u32 = 1 << 28 | 3 << 20;
const STOP: u32 = 7 << 28;

fn use_disk(kind: u32, sector: u32) {
    let [_, high, middle, low] = sector.to_be_bytes();
    let old = DISK.counts.map(read);
    let start = |code| command(&DISK, 2, &[2, low, middle, high, 0xe0, code]);
    match kind {
        // Through the data register, with an interrupt for each sector
        0 => {
            start(0x20);
            for n in 0..2 {
                wait_for_more(DISK.counts[0], old[0] + n);
                read_data(&DISK, BUFFER + 512 * n, 512);
            }
        }
        1 => {
            start(0xc8);
            let more = (INPUT_MORE | 100, BUFFER + 0x801);
            start_channel(&DISK, &[more, (INPUT_LAST | 924, BUFFER), (STOP, 0)]);
            wait_for_more(DISK.counts[0], old[0]);
            wait_for_more(DISK.counts[1], old[1]);
        }
        _ => {
            start_channel(&DISK, &[(OUTPUT_LAST | 1024, BUFFER), (STOP, 0)]);
            start(0xca);
            wait_for_more(DISK.counts[0], old[0]);
            wait_for_more(DISK.counts[1], old[1]);
        }
    }
}

fn use_disc(dma: bool, sector: u8) {
    const BLOCK: u32 = 1002;
    let old = DISC.counts.map(read);
    let [high, low] = (BLOCK as u16).to_be_bytes();
    command(&DISC, 1, &[dma.into(), 0, 0, low, high, 0, 0xa0]);
    while read_byte(DISC.registers + 0x70) & 8 == 0 {}
    for word in [0x2800, 0, sector.into(), 0, 0x0100, 0] {
        // SAFETY: as for the functions above
        unsafe { (DISC.registers as *mut u16).write_volatile(word) };
    }
    if dma {
        start_channel(&DISC, &[(INPUT_LAST | 2048, BUFFER + 0x1000), (STOP, 0)]);
        wait_for_more(DISC.counts[0], old[0]);
        wait_for_more(DISC.counts[1], old[1]);
        return;
    }
    let mut at = 0;
    let mut block = 0;
    while at < 2048 {
        wait_for_more(DISC.counts[0], old[0] + block);
        let shown = [0x50, 0x40].map(|register| read_byte(DISC.registers + register));
        let bytes = u32::from(u16::from_be_bytes(shown));
        read_data(&DISC, BUFFER + 0x1000 + at, bytes);
        at += bytes;
        block += 1;
    }
    // The last interrupt tells that everything is over.
    wait_for_more(DISC.counts[0], old[0] + block);
}

/// Maps a page in the segment with the page table, without marking it as used
/// or changed.
fn map(page: u32, to: u32) {
    let entry = TABLE + 64 * ((SEGMENT ^ page) & 0x3ff);
    // SAFETY: nothing but `use_mapped_pages` uses the page.
    unsafe {
        write(entry, 0);
        asm!("sync", "tlbie {}", "sync", in(reg) MAPPED + (page << 12));
        write(entry + 4, PAGES + (to << 12) | 2);
        asm!("sync");
        write(entry, 1 << 31 | SEGMENT << 7);
        asm!("sync");
    }
}

fn use_mapped_pages(random: u32) -> u32 {
    let (one, other) = (random % 16, random / 16 % 16);
    map(one, other);
    let mut sum = 0u32;
    for n in 0..24 {
        let address = MAPPED + ((random >> 8).wrapping_mul(n * 2 + 1) & 0xfffc);
        let value = read(address).wrapping_add(random ^ n);
        write(address, value);
        sum = sum.rotate_left(3) ^ value;
    }
    sum
}

/// Replaces a function and calls it.
fn call_changed_code(value: u16) -> u32 {
    write(FUNCTION, 0x3860_0000 | u32::from(value)); // li 3, value
    write(FUNCTION + 4, 0x4e80_0020); // blr
    let result;
    // SAFETY: the function changes only register 3.
    unsafe {
        asm!(
            "dcbst 0, 4", "sync", "icbi 0, 4", "sync", "isync",
            "mtctr 4", "bctrl",
            in("4") FUNCTION, lateout("3") result, out("ctr") _, out("lr") _,
        );
    }
    result
}

/// Programs one byte of the settings memory with the commands of flash chips.
fn use_flash(at: u32, value: u8) -> u32 {
    write_byte(FLASH + at, 0x40);
    write_byte(FLASH + at, value);
    let status = read_byte(FLASH);
    write_byte(FLASH, 0xff);
    u32::from(status) << 8 | u32::from(read_byte(FLASH + at))
}

fn set_up() {
    configure(23, 0x10, MAC_IO);
    configure(23, 4, 2);
    configure(13, 0x10, USB);
    configure(13, 4, 2);
    // SAFETY: maps RAM, devices and ROM to themselves.
    unsafe {
        asm!(
            "mtibatu 0, {ram}", "mtibatl 0, {ram_low}",
            "mtdbatu 0, {ram}", "mtdbatl 0, {ram_low}",
            "mtdbatu 1, {devices}", "mtdbatl 1, {devices_low}",
            "mtdbatu 2, {rom}", "mtdbatl 2, {rom_low}",
            "mtsdr1 {table}", "mtsr 4, {segment}", "isync",
            ram = in(reg) 0x1ffe, ram_low = in(reg) 0x12,
            devices = in(reg) 0x8000_1ffeu32, devices_low = in(reg) 0x8000_002au32,
            rom = in(reg) 0xf000_1ffeu32, rom_low = in(reg) 0xf000_002au32,
            table = in(reg) TABLE, segment = in(reg) SEGMENT,
        );
    }
    for page in 0..16 {
        map(page, page);
    }
    set(INTERRUPT_CONTROLLER + 0x10e0, 0xff);
    set(INTERRUPT_CONTROLLER + 0x1020, 1 << 29);
    set(INTERRUPT_CONTROLLER + 0x2_0080, 0);
    let level = 1 << 22;
    let lines = [(DISK.lines, level), (DISC.lines, level)];
    let lines = lines.map(|(lines, level)| [(lines[0], level), (lines[1], 0)]);
    for (line, level) in lines.into_iter().flatten().chain([(LINE_VIA, level)]) {
        set(INTERRUPT_CONTROLLER + 0x1_0010 + 32 * line, 1);
        let control = level | 8 << 16 | line;
        set(INTERRUPT_CONTROLLER + 0x1_0000 + 32 * line, control);
    }
    // Timer 1 interrupts again and again.
    for (register, value) in [(11, 0x40), (14, 0xc0), (4, 60), (5, 0)] {
        write_byte(via(register), value);
    }
    // The USB controller runs, with nothing to transfer.
    set(USB + 0x18, USB_AREA);
    set(USB + 4, 2 << 6);
    decrementer_passed_zero();
    // SAFETY: the handlers are in place: exceptions go to RAM from now on, with
    // interrupts and address translation.
    unsafe { asm!("mtmsr {}", "isync", in(reg) 0x9030) };
}

#[unsafe(no_mangle)]
extern "C" fn main() -> ! {
    set_up();
    let mut random = 0x1234_5678u32;
    let mut sum = 0u32;
    for round in 0.. {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        let mut add = |value: u32| sum = sum.rotate_left(5) ^ value.wrapping_mul(0x9e37_79b1);
        use_disk(round % 3, random % 900);
        use_disc(round & 1 != 0, (random >> 12) as u8 % 99);
        for at in (0..0x1800).step_by(4) {
            add(read(BUFFER + at));
        }
        add(use_mapped_pages(random));
        add(call_changed_code(random as u16 & 0x7fff));
        add(use_flash(round & 0x1fff, random as u8));
        add(clock());
        add(time_base());
        add(read(TIMER_COUNT));
        add(read(DECREMENTER_COUNT));
        add(get(USB_AREA + 0x80));
        add(read(UNKNOWN + 4 * (round & 0xfff)));
        put_number(sum);
        put(b'\n');
    }
    loop {}
}
