//! AltiVec: the vector unit.
//!
//! A register is a `u128` whose most significant byte is element 0, the one at
//! the lowest address. Bit positions below ("shift") count from the least
//! significant end instead.
//!
//! With VSCR[NJ] clear, a 7447A leaves some denormalized numbers to software
//! through the AltiVec assist exception. Here the instruction itself returns
//! the result that software would deliver.

use super::ILLEGAL;
use crate::{
    cpu::Cpu,
    exception::Exception,
    float::{self, Format, Number, Rounding, Traps},
    instruction::Instruction,
    memory::Bus,
    mmu::Access,
    msr,
};

/// VSCR: some element was saturated; stays set until software clears it.
const SAT: u32 = 1;
/// VSCR: non-Java mode, in which denormalized numbers count as zero.
const NJ: u32 = 1 << 16;

const DEFAULT_NAN: u32 = 0x7fc0_0000;

/// The element of `bits` bits at `shift`.
fn lane(vector: u128, shift: u32, bits: u32) -> u32 {
    (vector >> shift) as u32 & u32::MAX >> (32 - bits)
}

fn signed_lane(vector: u128, shift: u32, bits: u32) -> i64 {
    let unused = 32 - bits;
    ((lane(vector, shift, bits) << unused) as i32 >> unused).into()
}

/// An element as a number, signed or not.
fn number_lane(vector: u128, shift: u32, bits: u32, signed: bool) -> i64 {
    if signed {
        signed_lane(vector, shift, bits)
    } else {
        lane(vector, shift, bits).into()
    }
}

/// Builds a vector from elements of `bits` bits; `f` gets each one's shift.
/// Bits of the result that do not fit the element are dropped.
fn build(bits: u32, mut f: impl FnMut(u32) -> i64) -> u128 {
    let mask = u128::MAX >> (128 - bits);
    (0..128).step_by(bits as usize).fold(0, |vector, shift| {
        vector | (f(shift) as u128 & mask) << shift
    })
}

/// Limits a value to what an element can hold, and notes if that changed it.
fn saturate(value: i64, bits: u32, signed: bool, saturated: &mut bool) -> i64 {
    let (min, max) = if signed {
        (-1 << (bits - 1), (1 << (bits - 1)) - 1)
    } else {
        (0, (1 << bits) - 1)
    };
    *saturated |= value < min || value > max;
    value.clamp(min, max)
}

/// Element size in bits from the two opcode bits that hold it.
fn size(operation: u32) -> Option<u32> {
    match operation >> 6 & 3 {
        3 => None,
        n => Some(8 << n),
    }
}

/// `vaddubm` to `vsubsws`
fn add_subtract(operation: u32, a: u128, b: u128, saturated: &mut bool) -> Option<u128> {
    let bits = size(operation)?;
    let group = operation >> 8;
    let (subtract, signed) = (group & 4 != 0, group & 1 != 0);
    Some(match group & 3 {
        // vaddcuw, vsubcuw: the carry out
        1 if bits == 32 => build(32, |s| {
            let (a, b) = (lane(a, s, 32), lane(b, s, 32));
            i64::from(if subtract {
                a >= b
            } else {
                a.checked_add(b).is_none()
            })
        }),
        1 => return None,
        kind => build(bits, |s| {
            let (a, b) = (
                number_lane(a, s, bits, signed),
                number_lane(b, s, bits, signed),
            );
            let result = if subtract { a - b } else { a + b };
            if kind == 0 {
                result
            } else {
                saturate(result, bits, signed, saturated)
            }
        }),
    })
}

/// `vmaxub` to `vavgsw`
fn select_or_average(operation: u32, a: u128, b: u128) -> Option<u128> {
    let bits = size(operation)?;
    let group = operation >> 8;
    let f: fn(i64, i64) -> i64 = match group {
        0 | 1 => i64::max,
        2 | 3 => i64::min,
        4 | 5 => |a, b| (a + b + 1) >> 1,
        _ => return None,
    };
    let signed = group & 1 != 0;
    Some(build(bits, |s| {
        f(
            number_lane(a, s, bits, signed),
            number_lane(b, s, bits, signed),
        )
    }))
}

/// Shifts, rotates and logic
fn shift_or_combine(operation: u32, a: u128, b: u128) -> Option<u128> {
    match operation {
        452 => return Some(a << (b & 7)), // vsl
        708 => return Some(a >> (b & 7)), // vsr
        1028 => return Some(a & b),       // vand
        1092 => return Some(a & !b),      // vandc
        1156 => return Some(a | b),       // vor
        1220 => return Some(a ^ b),       // vxor
        1284 => return Some(!(a | b)),    // vnor
        _ => {}
    }
    let bits = size(operation)?;
    let group = operation >> 8;
    if group > 3 {
        return None;
    }
    Some(build(bits, |s| {
        let count = lane(b, s, bits) % bits;
        let value = i64::from(lane(a, s, bits));
        match group {
            0 => value << count | value >> (bits - count), // vrl
            1 => value << count,                           // vsl
            2 => value >> count,                           // vsr
            _ => signed_lane(a, s, bits) >> count,         // vsra
        }
    }))
}

/// `vmuloub` to `vmulesh`, and the sums across elements
fn multiply_or_sum(operation: u32, a: u128, b: u128, saturated: &mut bool) -> Option<u128> {
    let group = operation >> 8;
    let signed = group & 1 != 0;
    Some(match (operation, size(operation)?) {
        (0..1024, bits @ (8 | 16)) => {
            // Even elements are the upper halves of the elements they fill.
            let half = if group & 2 != 0 { bits } else { 0 };
            build(2 * bits, |s| {
                number_lane(a, s + half, bits, signed) * number_lane(b, s + half, bits, signed)
            })
        }
        // vsum4ubs, vsum4shs, vsum4sbs
        (1544 | 1608 | 1800, bits) => build(32, |s| {
            let sum: i64 = (s..s + 32)
                .step_by(bits as usize)
                .map(|s| number_lane(a, s, bits, operation != 1544))
                .sum();
            let signed = operation != 1544;
            saturate(sum + number_lane(b, s, 32, signed), 32, signed, saturated)
        }),
        // vsum2sws, vsumsws: the sums go to the last word of their part.
        (1672 | 1928, _) => {
            let part = if operation == 1672 { 64 } else { 128 };
            build(32, |s| {
                if s % part != 0 {
                    return 0;
                }
                let words = (s..s + part).step_by(32);
                let sum: i64 = words.map(|s| signed_lane(a, s, 32)).sum();
                saturate(sum + signed_lane(b, s, 32), 32, true, saturated)
            })
        }
        _ => return None,
    })
}

/// Merges, splats and shifts by whole bytes. `immediate` is the `UIMM` field.
fn rearrange(operation: u32, a: u128, b: u128, immediate: u32) -> Option<u128> {
    let bytes = (b as u32 >> 3 & 15) * 8;
    match operation {
        1036 => return Some(a << bytes), // vslo
        1100 => return Some(a >> bytes), // vsro
        _ => {}
    }
    let bits = size(operation)?;
    Some(match operation >> 8 {
        // vmrgh, vmrgl
        group @ (0 | 1) => {
            let half = if group == 0 { 64 } else { 0 };
            build(2 * bits, |s| {
                let from = half + s / 2;
                i64::from(lane(a, from, bits)) << bits | i64::from(lane(b, from, bits))
            })
        }
        // vsplt: elements count from the most significant end.
        2 => {
            let element = lane(b, 128 - bits - immediate * bits % 128, bits);
            build(bits, |_| element.into())
        }
        // vspltis: a signed 5-bit value
        3 => build(bits, |_| ((immediate as i64) << 59) >> 59),
        _ => return None,
    })
}

/// Packs two vectors into elements of half the size, and unpacks one.
fn pack_or_unpack(operation: u32, a: u128, b: u128, saturated: &mut bool) -> Option<u128> {
    // Element `s` of the result comes from the element twice as large, twice
    // as far into both vectors put together.
    let source = |s: u32| if s < 64 { (b, 2 * s) } else { (a, 2 * s - 128) };
    let upper = |s: u32| 64 + s / 2;
    Some(match operation {
        // vpkuhum, vpkuwum, vpkuhus, vpkuwus, vpkshus, vpkswus, vpkshss, vpkswss
        14 | 78 | 142 | 206 | 270 | 334 | 398 | 462 => {
            let bits = if operation & 64 == 0 { 8 } else { 16 };
            let (from_signed, to_signed) = (operation >= 256, operation >= 384);
            build(bits, |s| {
                let (vector, from) = source(s);
                let value = number_lane(vector, from, 2 * bits, from_signed);
                if operation < 128 {
                    value
                } else {
                    saturate(value, bits, to_signed, saturated)
                }
            })
        }
        // vpkpx: 8:8:8:8 pixels to 1:5:5:5
        782 => build(16, |s| {
            let (vector, from) = source(s);
            let pixel = lane(vector, from, 32);
            let color = pixel >> 9 & 0x7c00 | pixel >> 6 & 0x03e0 | pixel >> 3 & 0x001f;
            (pixel >> 9 & 0x8000 | color).into()
        }),
        526 => build(16, |s| signed_lane(b, upper(s), 8)), // vupkhsb
        590 => build(32, |s| signed_lane(b, upper(s), 16)), // vupkhsh
        654 => build(16, |s| signed_lane(b, s / 2, 8)),    // vupklsb
        718 => build(32, |s| signed_lane(b, s / 2, 16)),   // vupklsh
        846 => build(32, |s| unpack_pixel(lane(b, upper(s), 16))), // vupkhpx
        974 => build(32, |s| unpack_pixel(lane(b, s / 2, 16))), // vupklpx
        _ => return None,
    })
}

/// A 1:5:5:5 pixel as 8:8:8:8, with the top bit spread over its byte.
fn unpack_pixel(pixel: u32) -> i64 {
    let alpha = if pixel & 0x8000 != 0 { 0xff00_0000 } else { 0 };
    (alpha | (pixel & 0x7c00) << 6 | (pixel & 0x03e0) << 3 | pixel & 0x001f).into()
}

/// The instructions with three source registers, except floating point.
/// `selector` is the shift count of `vsldoi`.
fn combine_three(
    operation: u32,
    [a, b, c]: [u128; 3],
    selector: u32,
    saturated: &mut bool,
) -> Option<u128> {
    // Sum of the products of the elements inside each word, plus `c`
    let sum_products = |s: u32, bits: u32, a_signed: bool, b_signed: bool| -> i64 {
        let products = (s..s + 32)
            .step_by(bits as usize)
            .map(|s| number_lane(a, s, bits, a_signed) * number_lane(b, s, bits, b_signed));
        products.sum::<i64>() + number_lane(c, s, 32, a_signed)
    };
    Some(match operation {
        // vmhaddshs, vmhraddshs
        32 | 33 => build(16, |s| {
            let rounding = if operation == 33 { 0x4000 } else { 0 };
            let product = signed_lane(a, s, 16) * signed_lane(b, s, 16) + rounding;
            saturate((product >> 15) + signed_lane(c, s, 16), 16, true, saturated)
        }),
        // vmladduhm
        34 => build(16, |s| {
            signed_lane(a, s, 16) * signed_lane(b, s, 16) + signed_lane(c, s, 16)
        }),
        36 => build(32, |s| sum_products(s, 8, false, false)), // vmsumubm
        37 => build(32, |s| sum_products(s, 8, true, false)),  // vmsummbm
        38 => build(32, |s| sum_products(s, 16, false, false)), // vmsumuhm
        39 => build(32, |s| {
            saturate(sum_products(s, 16, false, false), 32, false, saturated) // vmsumuhs
        }),
        40 => build(32, |s| sum_products(s, 16, true, true)), // vmsumshm
        41 => build(32, |s| {
            saturate(sum_products(s, 16, true, true), 32, true, saturated) // vmsumshs
        }),
        42 => a & !c | b & c, // vsel
        // vperm: each byte of c picks one of the 32 bytes of a and b.
        43 => build(8, |s| {
            let index = lane(c, s, 8) & 31;
            let from = if index < 16 { a } else { b };
            lane(from, 120 - index % 16 * 8, 8).into()
        }),
        // vsldoi
        44 if selector < 16 => {
            let count = 8 * selector;
            a << count | b.checked_shr(128 - count).unwrap_or(0)
        }
        _ => return None,
    })
}

/// Single precision arithmetic, always rounded to nearest and without
/// exceptions.
#[derive(Clone, Copy)]
struct FloatUnit {
    /// Denormalized operands and results become zero.
    flush: bool,
}

impl FloatUnit {
    fn flushed(self, value: u32) -> u32 {
        if self.flush && value & 0x7f80_0000 == 0 {
            value & 0x8000_0000
        } else {
            value
        }
    }

    fn operand(self, vector: u128, shift: u32) -> u32 {
        self.flushed(lane(vector, shift, 32))
    }

    fn number(value: u32) -> Number {
        Number::from_bits(float::single_to_double(value))
    }

    fn rounded(self, number: Number) -> u32 {
        match number {
            Number::Zero(negative) => u32::from(negative) << 31,
            Number::Infinity(negative) => u32::from(negative) << 31 | 0x7f80_0000,
            Number::Finite(finite) => {
                let result = finite.round(Format::Single, Rounding::Nearest, Traps::default());
                let single = float::double_to_single(result.bits);
                // The G4 looks for small results before it rounds them (both
                // manuals, p. 7-14): one that rounds up to the smallest
                // normalized number is zero, too.
                if self.flush && result.underflow {
                    single & 0x8000_0000
                } else {
                    self.flushed(single)
                }
            }
        }
    }

    fn add(self, a: u32, b: u32) -> u32 {
        first_nan(&[a, b]).unwrap_or_else(|| {
            Self::number(a)
                .add(Self::number(b), Rounding::Nearest)
                .map_or(DEFAULT_NAN, |sum| self.rounded(sum))
        })
    }

    /// `a * c + b`
    fn multiply_add(self, a: u32, c: u32, b: u32) -> u32 {
        first_nan(&[a, b, c]).unwrap_or_else(|| {
            Self::number(a)
                .multiply(Self::number(c))
                .and_then(|product| product.add(Self::number(b), Rounding::Nearest))
                .map_or(DEFAULT_NAN, |sum| self.rounded(sum))
        })
    }

    /// Rounds a result that basic operations of the host computed.
    fn round_host(self, value: f64) -> u32 {
        self.rounded(Number::from_bits(value.to_bits()))
    }

    /// The instructions with one operand.
    fn unary(self, operation: u32, x: u32) -> Option<u32> {
        if let Some(nan) = first_nan(&[x]) {
            return matches!(operation, 266 | 330 | 394 | 458 | 522 | 586 | 650 | 714)
                .then_some(nan);
        }
        let value = f32::from_bits(x);
        let wide = f64::from(value);
        Some(match operation {
            // The estimates are more accurate than the G4's.
            266 => self.round_host(1.0 / wide), // vrefp
            // vrsqrtefp
            330 if value < 0.0 => DEFAULT_NAN,
            330 if value == 0.0 => x | 0x7f80_0000,
            330 => self.round_host(1.0 / wide.sqrt()),
            394 => self.round_host(exp2(wide)), // vexptefp
            // vlogefp
            458 if value < 0.0 => DEFAULT_NAN,
            458 => self.round_host(log2(wide)),
            522 => value.round_ties_even().to_bits(), // vrfin
            586 => value.trunc().to_bits(),           // vrfiz
            650 => value.ceil().to_bits(),            // vrfip
            714 => value.floor().to_bits(),           // vrfim
            _ => return None,
        })
    }
}

fn is_nan(value: u32) -> bool {
    value & 0x7fff_ffff > 0x7f80_0000
}

/// The first NaN, made quiet, which is then the result.
fn first_nan(operands: &[u32]) -> Option<u32> {
    let nan = operands.iter().find(|value| is_nan(**value))?;
    Some(nan | 0x0040_0000)
}

/// 2 to the power of `x`. The standard library's function may differ between
/// hosts; this uses only operations that IEEE 754 defines exactly.
fn exp2(x: f64) -> f64 {
    if x >= 128.0 {
        return f64::INFINITY;
    }
    if x < -200.0 {
        return 0.0;
    }
    let whole = x.floor();
    let y = (x - whole) * std::f64::consts::LN_2;
    // Taylor series of e^y for y below 0.7
    let series = (1..=16)
        .rev()
        .fold(1.0, |sum, n| 1.0 + sum * y / f64::from(n));
    series * f64::from_bits(((whole as i64 + 1023) as u64) << 52)
}

/// Base 2 logarithm of a number that is not negative, exact for powers of 2.
fn log2(x: f64) -> f64 {
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return x;
    }
    // Single precision numbers are never denormalized in double precision.
    let bits = x.to_bits();
    let exponent = (bits >> 52) as i32 - 1023;
    let mantissa = f64::from_bits(bits & ((1 << 52) - 1) | 1023 << 52);
    let t = (mantissa - 1.0) / (mantissa + 1.0);
    let series = (0..=16)
        .rev()
        .fold(0.0, |sum, n| sum * t * t + 1.0 / f64::from(2 * n + 1));
    f64::from(exponent) + 2.0 * std::f64::consts::LOG2_E * t * series
}

/// `vctuxs`, `vctsxs`: multiplies by a power of 2 and cuts the fraction off.
fn float_to_integer(x: u32, power: u32, signed: bool, saturated: &mut bool) -> i64 {
    if is_nan(x) {
        return 0;
    }
    let scaled = f64::from(f32::from_bits(x)) * f64::from(1u32 << power);
    // The conversion itself stops at the limits of i64.
    saturate(scaled as i64, 32, signed, saturated)
}

impl Cpu {
    pub(super) fn require_altivec(&self) -> Result<(), Exception> {
        if self.msr & msr::VEC != 0 {
            Ok(())
        } else {
            Err(Exception::AltiVecUnavailable)
        }
    }

    fn float_unit(&self) -> FloatUnit {
        FloatUnit {
            flush: self.vscr & NJ != 0,
        }
    }

    /// Primary opcode 4.
    pub(super) fn execute_altivec(&mut self, i: Instruction) -> Result<(), Exception> {
        self.require_altivec()?;
        let (a, b, c) = (self.vr[i.ra()], self.vr[i.rb()], self.vr[i.rc_register()]);
        let mut saturated = false;
        let operation = i.0 & 0x7ff;
        let immediate = i.ra() as u32;
        let result = match operation & 63 {
            0 => add_subtract(operation, a, b, &mut saturated),
            2 => select_or_average(operation, a, b),
            6 => self.compare_vectors(i, a, b),
            // mfvscr, mtvscr
            4 if operation == 1540 => Some(self.vscr.into()),
            4 if operation == 1604 => {
                self.vscr = b as u32 & (NJ | SAT);
                return Ok(());
            }
            4 => shift_or_combine(operation, a, b),
            8 => multiply_or_sum(operation, a, b, &mut saturated),
            10 => self.vector_float(operation, a, b, immediate, &mut saturated),
            12 => rearrange(operation, a, b, immediate),
            14 => pack_or_unpack(operation, a, b, &mut saturated),
            // vmaddfp, vnmsubfp
            form @ (46 | 47) => {
                let unit = self.float_unit();
                Some(build(32, |s| {
                    let [a, b, c] = [a, b, c].map(|vector| unit.operand(vector, s));
                    if form == 46 {
                        return unit.multiply_add(a, c, b).into();
                    }
                    let negated = if is_nan(b) { b } else { b ^ 1 << 31 };
                    let result = unit.multiply_add(a, c, negated);
                    (if is_nan(result) {
                        result
                    } else {
                        result ^ 1 << 31
                    })
                    .into()
                }))
            }
            form => combine_three(form, [a, b, c], i.rc_register() as u32, &mut saturated),
        };
        self.vr[i.rd()] = result.ok_or(ILLEGAL)?;
        if saturated {
            self.vscr |= SAT;
        }
        Ok(())
    }

    /// Floating-point instructions with one or two operands.
    fn vector_float(
        &self,
        operation: u32,
        a: u128,
        b: u128,
        immediate: u32,
        saturated: &mut bool,
    ) -> Option<u128> {
        let unit = self.float_unit();
        let binary = |f: &dyn Fn(u32, u32) -> u32| {
            Some(build(32, |s| {
                f(unit.operand(a, s), unit.operand(b, s)).into()
            }))
        };
        // For numbers of the same value, that is zeros, the sign decides.
        let is_less = |a: u32, b: u32| {
            let (x, y) = (f32::from_bits(a), f32::from_bits(b));
            x < y || x == y && a > b
        };
        match operation {
            10 => binary(&|a, b| unit.add(a, b)), // vaddfp
            // vsubfp
            74 => binary(&|a, b| unit.add(a, if is_nan(b) { b } else { b ^ 1 << 31 })),
            // vmaxfp, vminfp
            1034 => binary(&|a, b| first_nan(&[a, b]).unwrap_or(if is_less(a, b) { b } else { a })),
            1098 => binary(&|a, b| first_nan(&[a, b]).unwrap_or(if is_less(a, b) { a } else { b })),
            // vcfux, vcfsx: an integer divided by a power of 2
            778 | 842 => Some(build(32, |s| {
                let value = number_lane(b, s, 32, operation == 842) as f64;
                unit.round_host(value / f64::from(1u32 << immediate)).into()
            })),
            // vctuxs, vctsxs
            906 | 970 => Some(build(32, |s| {
                float_to_integer(unit.operand(b, s), immediate, operation == 970, saturated)
            })),
            _ => {
                let mut result = 0;
                for shift in (0..128).step_by(32) {
                    let element = unit.unary(operation, unit.operand(b, shift))?;
                    result |= u128::from(element) << shift;
                }
                Some(result)
            }
        }
    }

    /// Comparisons: elements become all ones or zero. With the record bit,
    /// `cr6` tells whether that is so for all of them or for none.
    fn compare_vectors(&mut self, i: Instruction, a: u128, b: u128) -> Option<u128> {
        let operation = i.0 & 0x3ff;
        let unit = self.float_unit();
        let float = |f: fn(f32, f32) -> bool| {
            build(32, |s| {
                let [a, b] = [a, b].map(|vector| f32::from_bits(unit.operand(vector, s)));
                -i64::from(f(a, b))
            })
        };
        let integer = |f: fn(i64, i64) -> bool, signed| {
            let bits = size(operation)?;
            Some(build(bits, |s| {
                let [a, b] = [a, b].map(|vector| number_lane(vector, s, bits, signed));
                -i64::from(f(a, b))
            }))
        };
        let record = i.0 & 0x400 != 0;
        let result = match operation {
            198 => float(|a, b| a == b), // vcmpeqfp
            454 => float(|a, b| a >= b), // vcmpgefp
            710 => float(|a, b| a > b),  // vcmpgtfp
            // vcmpbfp: one bit for being above b, one for being below -b
            966 => {
                let above = float(|a, b| !matches!(a.partial_cmp(&b), Some(o) if o.is_le()));
                let below = float(|a, b| !matches!(a.partial_cmp(&-b), Some(o) if o.is_ge()));
                let result = build(32, |s| {
                    i64::from(lane(above, s, 1) << 31 | lane(below, s, 1) << 30)
                });
                if record {
                    self.set_cr_field(6, u32::from(result == 0) << 1);
                }
                return Some(result);
            }
            _ => match operation >> 8 {
                0 => integer(|a, b| a == b, false)?,
                2 => integer(|a, b| a > b, false)?,
                3 => integer(|a, b| a > b, true)?,
                _ => return None,
            },
        };
        if record {
            let (all, none) = (result == u128::MAX, result == 0);
            self.set_cr_field(6, u32::from(all) << 3 | u32::from(none) << 1);
        }
        Some(result)
    }

    /// The vector instructions with primary opcode 31. Returns false for
    /// other instructions.
    pub(super) fn altivec_load_store<B: Bus + ?Sized>(
        &mut self,
        i: Instruction,
        address: u32,
        bus: &B,
    ) -> Result<bool, Exception> {
        let operation = i.extended_opcode();
        match operation {
            // dst, dstst, dss: hints about future accesses, always available
            342 | 374 | 822 => return Ok(true),
            6 | 7 | 38 | 39 | 71 | 103 | 135 | 167 | 199 | 231 | 359 | 487 => {}
            _ => return Ok(false),
        }
        self.require_altivec()?;
        let (d, offset) = (i.rd(), address % 16);
        // Size of a single element, which stays at its place in the register
        let bytes = 1 << (operation >> 5 & 3);
        let shift = 128 - 8 * (offset / bytes * bytes + bytes);
        let element = address & !(bytes - 1);
        match operation {
            // lvsl, lvsr: the vperm pattern that lines misaligned data up
            6 => self.vr[d] = build(8, |s| i64::from(offset + 15 - s / 8)),
            38 => self.vr[d] = build(8, |s| i64::from(31 - offset - s / 8)),
            // lvebx, lvehx, lvewx. The other elements are undefined; they stay.
            7 | 39 | 71 => {
                let value = match bytes {
                    1 => self.load_u8(bus, element)?.into(),
                    2 => self.load_u16(bus, element)?.into(),
                    _ => self.load_u32(bus, element)?,
                };
                let mask = u128::from(u32::MAX >> (32 - 8 * bytes));
                self.vr[d] = self.vr[d] & !(mask << shift) | u128::from(value) << shift;
            }
            // stvebx, stvehx, stvewx
            135 => self.store_u8(bus, element, lane(self.vr[d], shift, 8) as u8)?,
            167 => self.store_u16(bus, element, lane(self.vr[d], shift, 16) as u16)?,
            199 => self.store_u32(bus, element, lane(self.vr[d], shift, 32))?,
            // lvx, lvxl
            103 | 359 => {
                let physical = self.translate(bus, address & !15, Access::Load)?.physical;
                let high = u128::from(bus.read_u64(physical)?);
                self.vr[d] = high << 64 | u128::from(bus.read_u64(physical + 8)?);
            }
            // stvx, stvxl
            _ => {
                let physical = self.translate(bus, address & !15, Access::Store)?.physical;
                bus.write_u64(physical, (self.vr[d] >> 64) as u64)?;
                bus.write_u64(physical + 8, self.vr[d] as u64)?;
            }
        }
        Ok(true)
    }
}
