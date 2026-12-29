//! Floating-point instructions.
//!
//! Not modelled yet: the exception when an `mtmsr` or `rfi` enables
//! floating-point exceptions that already happened.
//!
//! # Non-IEEE mode (FPSCR[NI])
//! The manuals say that "results" are "forced to the value zero" instead of
//! being denormalized (MPC7450 2.3.4, p. 2-69; MPC7410 2.2.4, p. 2-40), and that
//! everything else follows IEEE 754 (p. 2-81; p. 2-52). They say nothing more.
//! These are **guesses**, the same for the 7400 and the 7455:
//! - The zero has the sign of the result, after the negation of `fnmadd` and
//!   `fnmsub`.
//! - What counts is the number after rounding, in the format of the
//!   instruction. If it rounds up to the smallest normalized one, that stays.
//! - OX, UX, XX, FR and FI are those of the IEEE mode. Only FPRF describes the
//!   zero.
//! - `frsp` and `fres` count as arithmetic. No other instruction changes:
//!   moves, `fsel`, loads and stores keep denormalized numbers.
//! - Operands keep their values, also in comparisons and conversions to
//!   integers, and so does the product inside a multiply-add.
//!
//! With UE set, a tiny result is adjusted to a normalized number, which stays.

use super::{ILLEGAL, load_store::require_word_alignment};
use crate::{
    cpu::Cpu,
    exception::Exception,
    exception::ProgramCause,
    float::{self, Format, Number, Rounded, Rounding, Traps},
    fpscr::*,
    instruction::Instruction,
    memory::Bus,
    mmu::Access,
    msr,
};
use std::cmp::Ordering;

/// Upper half of registers that receive a 32-bit value. The manual leaves it
/// undefined.
const UPPER_WORD: u64 = 0xfff8_0000 << 32;

/// Result of an operation before rounding.
enum Value {
    Number(Number),
    Nan(u64),
}

/// A result and the exceptions found while computing it.
struct Outcome {
    value: Value,
    exceptions: u32,
}

impl Outcome {
    fn number(number: Number) -> Self {
        Self {
            value: Value::Number(number),
            exceptions: 0,
        }
    }

    fn invalid(cause: u32) -> Self {
        Self {
            value: Value::Nan(float::DEFAULT_NAN),
            exceptions: cause,
        }
    }

    /// The result if any operand is a NaN: the first one. `operands` are in
    /// the order the manual gives them priority: A, B, C.
    fn from_nans(operands: &[u64]) -> Option<Self> {
        let first = operands.iter().find(|bits| float::is_nan(**bits))?;
        let signaling = operands.iter().any(|bits| float::is_signaling_nan(*bits));
        Some(Self {
            value: Value::Nan(float::quieted(*first)),
            exceptions: if signaling { VXSNAN } else { 0 },
        })
    }
}

fn add(a: u64, b: u64, subtract: bool, rounding: Rounding) -> Outcome {
    Outcome::from_nans(&[a, b]).unwrap_or_else(|| {
        let (a, b) = (Number::from_bits(a), Number::from_bits(b));
        a.add(if subtract { -b } else { b }, rounding)
            .map_or(Outcome::invalid(VXISI), Outcome::number)
    })
}

fn multiply(a: u64, c: u64) -> Outcome {
    Outcome::from_nans(&[a, c]).unwrap_or_else(|| {
        Number::from_bits(a)
            .multiply(Number::from_bits(c))
            .map_or(Outcome::invalid(VXIMZ), Outcome::number)
    })
}

fn divide(a: u64, b: u64) -> Outcome {
    Outcome::from_nans(&[a, b]).unwrap_or_else(|| {
        let (a, b) = (Number::from_bits(a), Number::from_bits(b));
        let negative = a.is_negative() != b.is_negative();
        match (a, b) {
            (Number::Infinity(_), Number::Infinity(_)) => Outcome::invalid(VXIDI),
            (Number::Zero(_), Number::Zero(_)) => Outcome::invalid(VXZDZ),
            (Number::Infinity(_), _) => Outcome::number(Number::Infinity(negative)),
            (_, Number::Zero(_)) => Outcome {
                value: Value::Number(Number::Infinity(negative)),
                exceptions: ZX,
            },
            (Number::Zero(_), _) | (_, Number::Infinity(_)) => {
                Outcome::number(Number::Zero(negative))
            }
            (Number::Finite(a), Number::Finite(b)) => Outcome::number(Number::Finite(a.divide(b))),
        }
    })
}

/// `a * c + b`, or `a * c - b`
fn multiply_add(a: u64, c: u64, b: u64, subtract: bool, rounding: Rounding) -> Outcome {
    if let Some(mut outcome) = Outcome::from_nans(&[a, b, c]) {
        // Infinity times zero is invalid even if a quiet NaN is added to it.
        outcome.exceptions |= multiply(a, c).exceptions & VXIMZ;
        return outcome;
    }
    let Some(product) = Number::from_bits(a).multiply(Number::from_bits(c)) else {
        return Outcome::invalid(VXIMZ);
    };
    let b = Number::from_bits(b);
    product
        .add(if subtract { -b } else { b }, rounding)
        .map_or(Outcome::invalid(VXISI), Outcome::number)
}

impl Rounded {
    /// The FPSCR exception bits this rounding raises.
    fn exceptions(self) -> u32 {
        let bit = |happened, bit| if happened { bit } else { 0 };
        bit(self.overflow, OX) | bit(self.underflow, UX) | bit(self.inexact, XX)
    }
}

/// Class of a result, for FPSCR[FPRF].
fn classify(bits: u64, format: Format) -> u32 {
    if float::is_nan(bits) {
        return 0b10001;
    }
    let negative = bits >> 63 != 0;
    match (Number::from_bits(bits), negative) {
        (Number::Infinity(_), true) => 0b01001,
        (Number::Infinity(_), false) => 0b00101,
        (Number::Zero(_), true) => 0b10010,
        (Number::Zero(_), false) => 0b00010,
        (_, true) if format.is_denormal(bits) => 0b11000,
        (_, false) if format.is_denormal(bits) => 0b10100,
        (_, true) => 0b01000,
        (_, false) => 0b00100,
    }
}

impl Cpu {
    pub(super) fn require_floating_point(&self) -> Result<(), Exception> {
        if self.msr & msr::FP != 0 {
            Ok(())
        } else {
            Err(Exception::FloatingPointUnavailable)
        }
    }

    /// Raises the program exception if FPSCR and the MSR both enable it. The
    /// imprecise modes behave like the precise one.
    pub(super) fn check_enabled_exceptions(&self) -> Result<(), Exception> {
        if self.fpscr & FEX != 0 && self.msr & (msr::FE0 | msr::FE1) != 0 {
            Err(Exception::Program(ProgramCause::FloatingPoint))
        } else {
            Ok(())
        }
    }

    fn rounding(&self) -> Rounding {
        Rounding::from_bits(self.fpscr)
    }

    fn traps(&self) -> Traps {
        Traps {
            overflow: self.fpscr & OE != 0,
            underflow: self.fpscr & UE != 0,
        }
    }

    /// Records exceptions. Returns false if one of them is enabled in a way
    /// that keeps the instruction from writing its result.
    fn raise(&mut self, exceptions: u32) -> bool {
        self.fpscr = with_raised(self.fpscr, exceptions);
        let suppressed = exceptions & INVALID != 0 && self.fpscr & VE != 0
            || exceptions & ZX != 0 && self.fpscr & ZE != 0;
        if suppressed {
            self.fpscr &= !(FR | FI);
        }
        !suppressed
    }

    fn set_fraction_bits(&mut self, incremented: bool, inexact: bool) {
        self.fpscr &= !(FR | FI);
        self.fpscr |= if incremented { FR } else { 0 } | if inexact { FI } else { 0 };
    }

    /// Rounds a result, writes it to `frD` and updates FPSCR.
    fn finish(&mut self, i: Instruction, outcome: Outcome, format: Format, negate: bool) {
        let mut exceptions = outcome.exceptions;
        let (mut incremented, mut inexact) = (false, false);
        let mut bits = match outcome.value {
            Value::Nan(bits) => bits,
            Value::Number(Number::Zero(negative)) => u64::from(negative) << 63,
            Value::Number(Number::Infinity(negative)) => {
                float::INFINITY | u64::from(negative) << 63
            }
            Value::Number(Number::Finite(finite)) => {
                let rounded = finite.round(format, self.rounding(), self.traps());
                (incremented, inexact) = (rounded.incremented, rounded.inexact);
                exceptions |= rounded.exceptions();
                rounded.bits
            }
        };
        if negate && !float::is_nan(bits) {
            bits ^= 1 << 63;
        }
        if self.fpscr & NI != 0 && format.is_denormal(bits) {
            bits &= 1 << 63;
        }
        if self.raise(exceptions) {
            self.fpr[i.rd()] = bits;
            self.set_fraction_bits(incremented, inexact);
            self.fpscr = self.fpscr & !FPRF | classify(bits, format) << FPRF_SHIFT;
        }
    }

    /// Changes the FPSCR as the arithmetic instruction `i` does with these
    /// operands A, B and C, and nothing else. For the translator, which
    /// computes results in another way.
    pub fn repeat_status(&mut self, i: Instruction, operands: [u64; 3]) {
        let format = if i.opcode() == 59 {
            Format::Single
        } else {
            Format::Double
        };
        let target = self.fpr[i.rd()];
        let result = self.execute_with_operands(i, format, operands);
        debug_assert_eq!(result, Ok(()));
        self.fpr[i.rd()] = target;
    }

    /// Primary opcodes 59 (single results) and 63 (everything else).
    pub(super) fn execute_floating_point(
        &mut self,
        i: Instruction,
        format: Format,
    ) -> Result<(), Exception> {
        let operands = [i.ra(), i.rb(), i.rc_register()].map(|n| self.fpr[n]);
        self.execute_with_operands(i, format, operands)
    }

    fn execute_with_operands(
        &mut self,
        i: Instruction,
        format: Format,
        [a, b, c]: [u64; 3],
    ) -> Result<(), Exception> {
        let rounding = self.rounding();
        let double = format == Format::Double;
        // The low five bits tell the arithmetic instructions apart; no other
        // instruction uses these values.
        match i.extended_opcode() & 31 {
            18 => self.finish(i, divide(a, b), format, false),
            20 => self.finish(i, add(a, b, true, rounding), format, false),
            21 => self.finish(i, add(a, b, false, rounding), format, false),
            // fsel
            23 if double => {
                let selects_c = !float::is_nan(a) && (a >> 63 == 0 || a << 1 == 0);
                self.fpr[i.rd()] = if selects_c { c } else { b };
            }
            24 if !double => self.reciprocal_estimate(i, b),
            25 => self.finish(i, multiply(a, c), format, false),
            26 if double => self.reciprocal_square_root_estimate(i, b),
            // fmsub, fmadd, fnmsub, fnmadd
            op @ 28..=31 => {
                let outcome = multiply_add(a, c, b, op & 1 == 0, rounding);
                self.finish(i, outcome, format, op & 2 != 0);
            }
            _ if double => return self.execute_63(i, a, b),
            _ => return Err(ILLEGAL),
        }
        self.record_floating_point(i);
        Ok(())
    }

    /// Primary opcode 63 except arithmetic: conversions, comparisons, moves
    /// and FPSCR instructions.
    fn execute_63(&mut self, i: Instruction, a: u64, b: u64) -> Result<(), Exception> {
        match i.extended_opcode() {
            // fcmpu, fcmpo
            0 => return self.compare_floating_point(i, a, b, false),
            32 => return self.compare_floating_point(i, a, b, true),
            // frsp
            12 => {
                let outcome = match Outcome::from_nans(&[b]) {
                    Some(Outcome {
                        value: Value::Nan(nan),
                        exceptions,
                    }) => Outcome {
                        // Keep only the bits single format has.
                        value: Value::Nan(nan & !0x1fff_ffff),
                        exceptions,
                    },
                    _ => Outcome::number(Number::from_bits(b)),
                };
                self.finish(i, outcome, Format::Single, false);
            }
            // fctiw, fctiwz
            14 => self.convert_to_integer(i, b, self.rounding()),
            15 => self.convert_to_integer(i, b, Rounding::Zero),
            // fneg, fmr, fnabs, fabs
            40 => self.fpr[i.rd()] = b ^ 1 << 63,
            72 => self.fpr[i.rd()] = b,
            136 => self.fpr[i.rd()] = b | 1 << 63,
            264 => self.fpr[i.rd()] = b & !(1 << 63),
            // mtfsb1, mtfsb0
            38 => {
                let bit = 0x8000_0000 >> i.rd();
                self.fpscr = if bit & EXCEPTIONS != 0 {
                    with_raised(self.fpscr, bit)
                } else {
                    with_summary(self.fpscr | bit)
                };
            }
            70 => self.fpscr = with_summary(self.fpscr & !(0x8000_0000 >> i.rd())),
            // mcrfs: also clears the exception bits it copies
            64 => {
                let shift = 28 - 4 * i.crfs();
                self.set_cr_field(i.crfd(), self.fpscr >> shift & 0xf);
                let cleared = 0xf << shift & (FX | EXCEPTIONS);
                self.fpscr = with_summary(self.fpscr & !cleared);
                return Ok(());
            }
            // mtfsfi
            134 => {
                let shift = 28 - 4 * i.crfd();
                let field = (i.sh() >> 1) << shift;
                self.fpscr = with_summary(self.fpscr & !(0xf << shift) | field);
            }
            // mffs
            583 => self.fpr[i.rd()] = UPPER_WORD | u64::from(self.fpscr),
            // mtfsf
            711 => {
                let mask = i.fm();
                self.fpscr = with_summary(self.fpscr & !mask | b as u32 & mask);
            }
            _ => return Err(ILLEGAL),
        }
        self.record_floating_point(i);
        Ok(())
    }

    /// With the record bit, copies FX, FEX, VX and OX to `cr1`.
    fn record_floating_point(&mut self, i: Instruction) {
        if i.rc() {
            self.set_cr_field(1, self.fpscr >> 28);
        }
    }

    fn compare_floating_point(
        &mut self,
        i: Instruction,
        a: u64,
        b: u64,
        ordered: bool,
    ) -> Result<(), Exception> {
        // The bits are already checked for NaNs, so host comparison is exact.
        let result = match f64::from_bits(a).partial_cmp(&f64::from_bits(b)) {
            Some(Ordering::Less) => 8,
            Some(Ordering::Greater) => 4,
            Some(Ordering::Equal) => 2,
            None => 1,
        };
        let signaling = float::is_signaling_nan(a) || float::is_signaling_nan(b);
        let mut exceptions = if signaling { VXSNAN } else { 0 };
        if ordered && result == 1 && !(signaling && self.fpscr & VE != 0) {
            exceptions |= VXVC;
        }
        self.fpscr = with_raised(self.fpscr & !FPCC | result << FPRF_SHIFT, exceptions);
        self.set_cr_field(i.crfd(), result);
        Ok(())
    }

    fn convert_to_integer(&mut self, i: Instruction, b: u64, rounding: Rounding) {
        let converted = if float::is_nan(b) {
            Err(i32::MIN)
        } else {
            float::to_integer(Number::from_bits(b), rounding)
        };
        let signaling = if float::is_signaling_nan(b) {
            VXSNAN
        } else {
            0
        };
        let (value, exceptions, incremented, inexact) = match converted {
            Ok(int) => {
                let exceptions = if int.inexact { XX } else { 0 };
                (int.value, exceptions, int.incremented, int.inexact)
            }
            Err(nearest) => (nearest, VXCVI | signaling, false, false),
        };
        if self.raise(exceptions) {
            self.fpr[i.rd()] = UPPER_WORD | u64::from(value as u32);
            self.set_fraction_bits(incremented, inexact);
        }
    }

    /// `fres`. The G4 looks an estimate up in a table; this returns the
    /// properly rounded value, which is within the accuracy the manual asks for.
    fn reciprocal_estimate(&mut self, i: Instruction, b: u64) {
        let mut outcome = divide(1f64.to_bits(), b);
        // Round here, because an estimate does not report being inexact.
        if let Value::Number(Number::Finite(finite)) = outcome.value {
            let rounded = finite.round(Format::Single, self.rounding(), self.traps());
            outcome.value = Value::Number(Number::from_bits(rounded.bits));
            outcome.exceptions = rounded.exceptions() & !XX;
        }
        self.finish(i, outcome, Format::Single, false);
    }

    /// `frsqrte`, like `fres` more accurate than the G4.
    fn reciprocal_square_root_estimate(&mut self, i: Instruction, b: u64) {
        let outcome = Outcome::from_nans(&[b]).unwrap_or_else(|| match Number::from_bits(b) {
            Number::Zero(negative) => Outcome {
                value: Value::Number(Number::Infinity(negative)),
                exceptions: ZX,
            },
            number if number.is_negative() => Outcome::invalid(VXSQRT),
            _ => {
                let estimate = 1.0 / f64::from_bits(b).sqrt();
                Outcome::number(Number::from_bits(estimate.to_bits()))
            }
        });
        self.finish(i, outcome, Format::Double, false);
    }

    /// The eight floating-point loads and stores, ordered as opcodes 48-55.
    pub(super) fn load_store_floating_point<B: Bus + ?Sized>(
        &mut self,
        kind: u32,
        i: Instruction,
        address: u32,
        bus: &B,
    ) -> Result<(), Exception> {
        let update = kind % 2 == 1;
        if update && i.ra() == 0 {
            return Err(ILLEGAL);
        }
        require_word_alignment(address)?;
        let register = self.fpr[i.rd()];
        match kind / 2 {
            0 => self.fpr[i.rd()] = float::single_to_double(self.load_u32(bus, address)?),
            1 if address.is_multiple_of(8) => {
                let physical = self.translate(bus, address, Access::Load)?.physical;
                self.fpr[i.rd()] = bus.read_u64(physical)?;
            }
            1 => {
                let high = u64::from(self.load_u32(bus, address)?);
                let low = u64::from(self.load_u32(bus, address.wrapping_add(4))?);
                self.fpr[i.rd()] = high << 32 | low;
            }
            2 => self.store_u32(bus, address, float::double_to_single(register))?,
            _ if address.is_multiple_of(8) => {
                let physical = self.translate(bus, address, Access::Store)?.physical;
                bus.write_u64(physical, register)?;
            }
            _ => {
                self.store_u32(bus, address, (register >> 32) as u32)?;
                self.store_u32(bus, address.wrapping_add(4), register as u32)?;
            }
        }
        if update {
            self.gpr[i.ra()] = address;
        }
        Ok(())
    }
}
