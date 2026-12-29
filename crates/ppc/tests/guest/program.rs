//! Guest program: runs parts of workload.rs on the emulated processor.
#![no_std]
#![no_main]

mod workload;

use core::{ffi::c_void, sync::atomic::AtomicU32};

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    // SAFETY: an illegal instruction stops the emulated processor here.
    unsafe { core::arch::asm!(".long 0", options(noreturn)) }
}

/// `command` below `STAGES` runs that stage; otherwise counts `argument` times
/// with the lock at address `shared` and the counter after it.
#[unsafe(no_mangle)]
extern "C" fn _start(command: u32, argument: u32, shared: *const AtomicU32) -> u32 {
    if command < workload::STAGES {
        return workload::stage(command, argument);
    }
    // SAFETY: the test passes the address of two words no other code uses.
    let (lock, counter) = unsafe { (&*shared, &*shared.add(1)) };
    workload::locked_count(lock, counter, argument);
    0
}

/// Unwinding tables in `core` refer to this; nothing ever calls it.
#[unsafe(no_mangle)]
extern "C" fn rust_eh_personality() {}

// The compiler expects these to exist. Volatile accesses keep it from turning
// the loops back into calls to the same functions.
//
// SAFETY of both: callers pass valid ranges, as for the C functions.

#[unsafe(no_mangle)]
unsafe extern "C" fn memset(to: *mut c_void, value: i32, count: usize) -> *mut c_void {
    for n in 0..count {
        unsafe { to.cast::<u8>().add(n).write_volatile(value as u8) };
    }
    to
}

#[unsafe(no_mangle)]
unsafe extern "C" fn memcpy(to: *mut c_void, from: *const c_void, count: usize) -> *mut c_void {
    for n in 0..count {
        unsafe {
            let byte = from.cast::<u8>().add(n).read_volatile();
            to.cast::<u8>().add(n).write_volatile(byte);
        }
    }
    to
}
