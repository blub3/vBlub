//! Bits of the floating-point status and control register.

pub const FX: u32 = 1 << 31;
pub const FEX: u32 = 1 << 30;
pub const VX: u32 = 1 << 29;
pub const OX: u32 = 1 << 28;
pub const UX: u32 = 1 << 27;
pub const ZX: u32 = 1 << 26;
pub const XX: u32 = 1 << 25;
pub const VXSNAN: u32 = 1 << 24;
pub const VXISI: u32 = 1 << 23;
pub const VXIDI: u32 = 1 << 22;
pub const VXZDZ: u32 = 1 << 21;
pub const VXIMZ: u32 = 1 << 20;
pub const VXVC: u32 = 1 << 19;
pub const FR: u32 = 1 << 18;
pub const FI: u32 = 1 << 17;
/// Class of the last result, five bits.
pub const FPRF: u32 = 0x1f << FPRF_SHIFT;
pub const FPRF_SHIFT: u32 = 12;
/// The four low bits of FPRF, which comparisons set.
pub const FPCC: u32 = 0xf << FPRF_SHIFT;
const RESERVED: u32 = 1 << 11;
pub const VXSOFT: u32 = 1 << 10;
pub const VXSQRT: u32 = 1 << 9;
pub const VXCVI: u32 = 1 << 8;
pub const VE: u32 = 1 << 7;
pub const OE: u32 = 1 << 6;
pub const UE: u32 = 1 << 5;
pub const ZE: u32 = 1 << 4;
pub const XE: u32 = 1 << 3;
/// Non-IEEE mode: denormalized results become zeros.
pub const NI: u32 = 1 << 2;

/// Every cause of an invalid operation.
pub const INVALID: u32 = VXSNAN | VXISI | VXIDI | VXZDZ | VXIMZ | VXVC | VXSOFT | VXSQRT | VXCVI;
/// The exception bits that stay set until software clears them.
pub const EXCEPTIONS: u32 = OX | UX | ZX | XX | INVALID;

/// `value` with the bits that only summarize others worked out again.
pub fn with_summary(value: u32) -> u32 {
    let mut value = value & !(FEX | VX | RESERVED);
    if value & INVALID != 0 {
        value |= VX;
    }
    // VX, OX, UX, ZX and XX are in the same order as VE, OE, UE, ZE and XE.
    if value >> 22 & value & (VE | OE | UE | ZE | XE) != 0 {
        value |= FEX;
    }
    value
}

/// `value` after an operation raised these exceptions.
pub fn with_raised(value: u32, exceptions: u32) -> u32 {
    let first_time = exceptions & !value & EXCEPTIONS != 0;
    with_summary(value | exceptions | if first_time { FX } else { 0 })
}
