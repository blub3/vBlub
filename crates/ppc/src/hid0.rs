//! Bits of the 7455's hardware implementation register 0 that matter here.

/// Use BATs 4-7 as well; see [`crate::Cpu::uses_high_bats`].
pub const HIGH_BAT_EN: u32 = 1 << 23;
pub const NAP: u32 = 1 << 22;
pub const SLEEP: u32 = 1 << 21;
/// Start invalidating the instruction and data cache; both read as 0 again.
pub const ICFI: u32 = 1 << 11;
pub const DCFI: u32 = 1 << 10;
