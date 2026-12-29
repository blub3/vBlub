//! Bits of the machine state register.

/// AltiVec instructions are available.
pub const VEC: u32 = 1 << 25;
/// Power management: with HID0 set up for it, the processor stops.
pub const POW: u32 = 1 << 18;
pub const ILE: u32 = 1 << 16;
/// External and decrementer interrupts are enabled.
pub const EE: u32 = 1 << 15;
/// Problem state, that is, user mode.
pub const PR: u32 = 1 << 14;
/// Floating-point instructions are available.
pub const FP: u32 = 1 << 13;
/// A machine check is an exception instead of a checkstop.
pub const ME: u32 = 1 << 12;
pub const FE0: u32 = 1 << 11;
/// Trace every instruction.
pub const SE: u32 = 1 << 10;
/// Trace every branch.
pub const BE: u32 = 1 << 9;
pub const FE1: u32 = 1 << 8;
/// Exception vectors are at 0xfff00000 instead of 0.
pub const IP: u32 = 1 << 6;
/// Instruction addresses are translated.
pub const IR: u32 = 1 << 5;
/// Data addresses are translated.
pub const DR: u32 = 1 << 4;
pub const PMM: u32 = 1 << 2;
pub const RI: u32 = 1 << 1;
/// Little-endian mode, which this model does not implement.
pub const LE: u32 = 1;

pub(crate) const IMPLEMENTED: u32 =
    VEC | POW | ILE | EE | PR | FP | ME | FE0 | SE | BE | FE1 | IP | IR | DR | PMM | RI | LE;

/// The bits exceptions save in SRR1; the others there tell the cause.
pub(crate) const SAVED: u32 = 0x87c0_ffff;

/// The bits `rfi` takes from SRR1.
pub(crate) const RESTORED: u32 = 0x87c0_ff73;
