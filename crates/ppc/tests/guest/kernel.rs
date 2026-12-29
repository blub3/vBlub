//! Guest program: a very small operating system.
//!
//! It turns translation on, starts a program in user mode and gives it memory
//! page by page as it touches it. The host test checks the report it leaves.
//!
//! Physical memory: exception vectors from 0, `Report` at 0x5000, saved
//! registers at 0x6000, kernel stack below 0x8000, this program from 0x10000,
//! page table at 0x80000, and pages to give away from 0x90000 on.
#![no_std]
#![no_main]

use core::{
    arch::{asm, global_asm},
    hint::black_box,
};

include!("report.rs");

const REPORT: *mut Report = 0x5000 as *mut Report;
const PAGE_TABLE: u32 = 0x8_0000;
const FREE_PAGES: u32 = 0x9_0000;

/// User addresses: the program itself at its physical address, and memory that
/// appears when it is touched.
const CODE: core::ops::Range<u32> = 0x1_0000..0x8_0000;
const DATA: core::ops::Range<u32> = 0x4000_0000..0x4010_0000;

const READ_ONLY: u32 = 1;
const READ_WRITE: u32 = 2;

global_asm!(
    // Copied to every exception vector. The link register tells which.
    ".globl vector_stub",
    "vector_stub:",
    "mtsprg 0, 1",
    "mflr 1",
    "mtsprg 1, 1",
    "bla save_and_handle",
    // Runs with translation off, so addresses here are physical.
    "save_and_handle:",
    "li 1, 0x6000",
    "stw 0, 0(1)",
    "stmw 2, 8(1)",
    "mfsprg 2, 0",
    "stw 2, 4(1)",
    "mfsprg 2, 1",
    "stw 2, 128(1)",
    "mfcr 2",
    "stw 2, 132(1)",
    "mfxer 2",
    "stw 2, 136(1)",
    "mfctr 2",
    "stw 2, 140(1)",
    "mfspr 2, 26",
    "stw 2, 144(1)",
    "mfspr 2, 27",
    "stw 2, 148(1)",
    "mflr 3",
    "rlwinm 3, 3, 0, 16, 23",
    "mr 4, 1",
    "li 1, 0x7ff0",
    "bl handle",
    "li 1, 0x6000",
    "lwz 2, 128(1)",
    "mtlr 2",
    "lwz 2, 132(1)",
    "mtcrf 255, 2",
    "lwz 2, 136(1)",
    "mtxer 2",
    "lwz 2, 140(1)",
    "mtctr 2",
    "lwz 2, 144(1)",
    "mtspr 26, 2",
    "lwz 2, 148(1)",
    "mtspr 27, 2",
    "lwz 0, 0(1)",
    "lmw 2, 8(1)",
    "lwz 1, 4(1)",
    "rfi",
);

unsafe extern "C" {
    static vector_stub: [u32; 4];
}

/// Registers of the interrupted program, as `save_and_handle` stores them.
#[repr(C)]
struct Frame {
    gpr: [u32; 32],
    lr: u32,
    cr: u32,
    xer: u32,
    ctr: u32,
    srr0: u32,
    srr1: u32,
}

macro_rules! spr {
    ($number:literal) => {{
        let value: u32;
        // SAFETY: reading these registers has no effect.
        unsafe { asm!(concat!("mfspr {}, ", $number), out(reg) value) };
        value
    }};
    ($number:literal, $value:expr) => {
        // SAFETY: only this kernel depends on these registers.
        unsafe { asm!(concat!("mtspr ", $number, ", {}"), in(reg) $value) }
    };
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    stop(1)
}

/// Tells the host that everything is over.
fn stop(status: u32) -> ! {
    // SAFETY: the report is at a fixed address nothing else uses.
    unsafe { (&raw mut (*REPORT).status).write_volatile(status) };
    loop {}
}

#[unsafe(no_mangle)]
extern "C" fn _start() -> ! {
    for vector in [0x300, 0x400, 0x500, 0x600, 0x700, 0x800, 0x900, 0xc00] {
        // SAFETY: the vectors are plain memory. Address 0 is not used.
        unsafe { (vector as *mut [u32; 4]).write_volatile(vector_stub) };
    }
    spr!(25, PAGE_TABLE); // SDR1: 64 KB
    for segment in 0..16u32 {
        // User mode has key 1; supervisor mode key 0.
        let value = 1 << 29 | 0x4_5670 + segment;
        // SAFETY: translation is still off.
        unsafe { asm!("mtsrin {}, {}", in(reg) value, in(reg) segment << 28) };
    }
    // The kernel sees the first megabyte through a block of its own.
    spr!(528, 7u32 << 2 | 2);
    spr!(529, 2u32);
    spr!(536, 7u32 << 2 | 2);
    spr!(537, 2u32);
    // SAFETY: the block above maps this code and its data where they are.
    unsafe { asm!("mtmsr {}", "isync", in(reg) 0x1030) };
    spr!(22, 2000u32); // first timer interrupt
    spr!(26, user as extern "C" fn() -> ! as usize);
    spr!(27, 0xd030u32); // EE, PR, ME, IR, DR
    // SAFETY: continues at `user`, whose stack appears on its first access.
    unsafe { asm!("mr 1, {}", "rfi", in(reg) DATA.end - 64, options(noreturn)) }
}

#[unsafe(no_mangle)]
extern "C" fn handle(vector: u32, frame: &mut Frame) {
    // SAFETY: the kernel runs on one processor and is never interrupted.
    let report = unsafe { &mut *REPORT };
    match vector {
        0x300 => {
            report.data_faults += 1;
            data_fault(report, spr!(19), spr!(18));
        }
        0x400 => {
            report.fetch_faults += 1;
            if frame.srr1 & 0x4000_0000 == 0 || !CODE.contains(&frame.srr0) {
                stop(vector);
            }
            map(report, frame.srr0, frame.srr0, READ_ONLY);
        }
        0x700 => {
            // Privileged instructions and traps are skipped.
            match frame.srr1 & 0x000f_0000 {
                0x4_0000 => report.privileged += 1,
                0x2_0000 => report.traps += 1,
                _ => stop(vector),
            }
            frame.srr0 += 4;
        }
        0x800 => {
            report.float_unavailable += 1;
            frame.srr1 |= 0x2000;
        }
        0x900 => {
            report.ticks += 1;
            spr!(22, 2000u32);
        }
        0xc00 => match frame.gpr[0] {
            1 => frame.gpr[3] = report.ticks,
            2 => {
                report.result = frame.gpr[3];
                stop(FINISHED);
            }
            _ => stop(vector),
        },
        _ => stop(vector),
    }
}

fn data_fault(report: &mut Report, address: u32, cause: u32) {
    let store = cause & 0x0200_0000 != 0;
    if cause & 0x4000_0000 != 0 {
        if CODE.contains(&address) {
            map(report, address, address, READ_ONLY);
        } else if DATA.contains(&address) {
            let physical = FREE_PAGES + report.pages * 0x1000;
            report.pages += 1;
            let access = if store { READ_WRITE } else { READ_ONLY };
            map(report, address, physical, access);
        } else {
            stop(0x300);
        }
    } else if cause & 0x0800_0000 != 0 && store && DATA.contains(&address) {
        // First store to a page that was only read so far
        report.upgrades += 1;
        let Some(entry) =
            entries(address).find(|entry| unsafe { entry.read_volatile() } == tag(address))
        else {
            stop(0x301)
        };
        // SAFETY: `entry` points into the page table.
        unsafe {
            let lower = entry.add(1);
            lower.write_volatile(lower.read_volatile() & !3 | READ_WRITE);
            asm!("tlbie {}", "sync", in(reg) address);
        }
    } else {
        stop(0x302);
    }
}

fn segment_id(address: u32) -> u32 {
    0x4_5670 + (address >> 28)
}

/// First word of the page table entry for an address, in its primary group.
fn tag(address: u32) -> u32 {
    1 << 31 | segment_id(address) << 7 | address >> 22 & 0x3f
}

fn entries(address: u32) -> impl Iterator<Item = *mut u32> {
    let hash = segment_id(address) ^ address >> 12 & 0xffff;
    let group = PAGE_TABLE + (hash & 0x3ff) * 64;
    (0..8).map(move |slot| (group + 8 * slot) as *mut u32)
}

fn map(report: &mut Report, address: u32, physical: u32, access: u32) {
    // SAFETY: `entries` stays inside the page table.
    let free = entries(address).find(|entry| unsafe { entry.read_volatile() } >> 31 == 0);
    let Some(entry) = free else { stop(2) };
    report.mapped += 1;
    // SAFETY: as above. The entry becomes valid last.
    unsafe {
        entry
            .add(1)
            .write_volatile(physical & !0xfff | 0x10 | access);
        asm!("eieio");
        entry.write_volatile(tag(address));
        asm!("sync");
    }
}

fn system_call(number: u32, argument: u32) -> u32 {
    let result;
    // SAFETY: the kernel changes no other register.
    unsafe { asm!("sc", in("r0") number, inlateout("r3") argument => result) };
    result
}

/// The program that runs in user mode.
extern "C" fn user() -> ! {
    let word = |n: u32| (DATA.start + n) as *mut u32;
    let mut sum = 0u32;
    // SAFETY: the kernel provides all pages of `DATA`.
    unsafe {
        // Pages that are written, one of them by a misaligned store across its
        // end, and pages that are read first.
        for page in 0..WRITTEN_PAGES {
            word(page * 0x1000 + 4 * page).write_volatile(page + 1);
        }
        let across = word((WRITTEN_PAGES + 1) * 0x1000 - 2);
        asm!("stw {}, 0({})", in(reg) 0x0102_0304, in(reg_nonzero) across);
        for page in 0..WRITTEN_PAGES {
            sum += word(page * 0x1000 + 4 * page).read_volatile();
        }
        for page in 0..READ_PAGES {
            sum += word(0x4_0000 + page * 0x1000).read_volatile();
        }
        let loaded: u32;
        asm!("lwz {}, 0({})", out(reg) loaded, in(reg_nonzero) across);
        sum += loaded;
        // Now one of the pages that were read is written.
        word(0x4_0000).write_volatile(1000);
        sum += word(0x4_0000).read_volatile();

        let x = f64::from(black_box(sum));
        sum += black_box(x * 0.5) as u32;

        asm!("mfmsr {}", out(reg) _);
        asm!("trap");
    }
    while system_call(1, 0) < 3 {}
    system_call(2, sum);
    loop {}
}

/// # Safety
/// As for C's `memcpy`.
#[unsafe(no_mangle)]
unsafe extern "C" fn memcpy(
    to: *mut core::ffi::c_void,
    from: *const core::ffi::c_void,
    count: usize,
) -> *mut core::ffi::c_void {
    for n in 0..count {
        unsafe {
            let byte = from.cast::<u8>().add(n).read_volatile();
            to.cast::<u8>().add(n).write_volatile(byte);
        }
    }
    to
}
