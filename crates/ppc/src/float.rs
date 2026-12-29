//! Floating-point arithmetic in integers.
//!
//! Results are first computed exactly, or with a sticky bit that stands for
//! everything below it, and then rounded once. This gives all rounding modes
//! and the details FPSCR reports without depending on the host's FPU.

use std::ops::Neg;

const SIGN: u64 = 1 << 63;
const FRACTION: u64 = (1 << 52) - 1;
const QUIET: u64 = 1 << 51;
pub const INFINITY: u64 = 0x7ff << 52;
/// The NaN that invalid operations produce.
pub const DEFAULT_NAN: u64 = INFINITY | QUIET;

/// Values of the FPSCR's RN field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rounding {
    Nearest,
    Zero,
    Up,
    Down,
}

impl Rounding {
    pub fn from_bits(rn: u32) -> Self {
        match rn & 3 {
            0 => Self::Nearest,
            1 => Self::Zero,
            2 => Self::Up,
            _ => Self::Down,
        }
    }

    /// Whether to add one unit to a magnitude, given what is cut off.
    fn increments(self, negative: bool, odd: bool, rest: Rest) -> bool {
        match self {
            Self::Nearest => rest == Rest::AboveHalf || rest == Rest::Half && odd,
            Self::Zero => false,
            Self::Up => !negative && rest != Rest::Zero,
            Self::Down => negative && rest != Rest::Zero,
        }
    }

    /// Sign of a sum that is exactly zero, from operands that are not both
    /// zeros of the same sign.
    fn zero_sum_is_negative(self) -> bool {
        self == Self::Down
    }
}

/// The part cut off by rounding, relative to the last place kept.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Rest {
    Zero,
    BelowHalf,
    Half,
    AboveHalf,
}

/// Precision and exponent range of a result.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Single,
    Double,
}

impl Format {
    fn precision(self) -> u32 {
        match self {
            Self::Single => 24,
            Self::Double => 53,
        }
    }

    fn min_exponent(self) -> i32 {
        1 - self.max_exponent()
    }

    fn max_exponent(self) -> i32 {
        match self {
            Self::Single => 127,
            Self::Double => 1023,
        }
    }

    /// Exponent adjustment of enabled overflow and underflow exceptions.
    fn wrap(self) -> i32 {
        match self {
            Self::Single => 192,
            Self::Double => 1536,
        }
    }

    /// Whether a value in double format is denormalized in this format.
    pub fn is_denormal(self, bits: u64) -> bool {
        let exponent = (bits & INFINITY) >> 52;
        bits & !SIGN != 0 && (exponent as i32) < self.min_exponent() + 1023
    }
}

pub fn is_nan(bits: u64) -> bool {
    bits & !SIGN > INFINITY
}

pub fn is_signaling_nan(bits: u64) -> bool {
    is_nan(bits) && bits & QUIET == 0
}

pub fn quieted(nan: u64) -> u64 {
    nan | QUIET
}

/// A nonzero finite number: `significand * 2^exponent`.
#[derive(Clone, Copy, Debug)]
pub struct Finite {
    negative: bool,
    exponent: i32,
    significand: u128,
}

/// A number that is not a NaN. Zeros and infinities carry "is negative".
#[derive(Clone, Copy, Debug)]
pub enum Number {
    Zero(bool),
    Finite(Finite),
    Infinity(bool),
}

/// A finite value rounded to a format, as double format bits.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rounded {
    pub bits: u64,
    pub inexact: bool,
    /// The magnitude was rounded up.
    pub incremented: bool,
    pub overflow: bool,
    pub underflow: bool,
}

/// Which exceptions deliver an adjusted exponent instead of a default result.
#[derive(Clone, Copy, Debug, Default)]
pub struct Traps {
    pub overflow: bool,
    pub underflow: bool,
}

impl Number {
    /// Decodes a value that is not a NaN.
    pub fn from_bits(bits: u64) -> Self {
        let negative = bits & SIGN != 0;
        let (exponent, fraction) = ((bits & INFINITY) >> 52, bits & FRACTION);
        match (exponent, fraction) {
            (0x7ff, _) => Self::Infinity(negative),
            (0, 0) => Self::Zero(negative),
            _ => Self::Finite(Finite {
                negative,
                exponent: exponent.max(1) as i32 - 1075,
                significand: (fraction | u64::from(exponent != 0) << 52).into(),
            }),
        }
    }

    pub fn is_negative(self) -> bool {
        match self {
            Self::Zero(negative) | Self::Infinity(negative) => negative,
            Self::Finite(finite) => finite.negative,
        }
    }

    /// The product, or `None` for zero times infinity.
    pub fn multiply(self, other: Self) -> Option<Self> {
        let negative = self.is_negative() != other.is_negative();
        Some(match (self, other) {
            (Self::Zero(_), Self::Infinity(_)) | (Self::Infinity(_), Self::Zero(_)) => return None,
            (Self::Infinity(_), _) | (_, Self::Infinity(_)) => Self::Infinity(negative),
            (Self::Zero(_), _) | (_, Self::Zero(_)) => Self::Zero(negative),
            (Self::Finite(a), Self::Finite(b)) => Self::Finite(Finite {
                negative,
                exponent: a.exponent + b.exponent,
                // At most 53 bits each
                significand: a.significand * b.significand,
            }),
        })
    }

    /// The sum, or `None` for infinities of opposite signs.
    pub fn add(self, other: Self, rounding: Rounding) -> Option<Self> {
        Some(match (self, other) {
            (Self::Infinity(a), Self::Infinity(b)) if a != b => return None,
            (Self::Infinity(_), _) => self,
            (_, Self::Infinity(_)) => other,
            (Self::Zero(a), Self::Zero(b)) if a == b => self,
            (Self::Zero(_), Self::Zero(_)) => Self::Zero(rounding.zero_sum_is_negative()),
            (Self::Zero(_), _) => other,
            (_, Self::Zero(_)) => self,
            (Self::Finite(a), Self::Finite(b)) => match a.add(b) {
                Some(sum) => Self::Finite(sum),
                None => Self::Zero(rounding.zero_sum_is_negative()),
            },
        })
    }
}

impl Neg for Number {
    type Output = Self;

    fn neg(self) -> Self {
        match self {
            Self::Zero(negative) => Self::Zero(!negative),
            Self::Infinity(negative) => Self::Infinity(!negative),
            Self::Finite(finite) => Self::Finite(Finite {
                negative: !finite.negative,
                ..finite
            }),
        }
    }
}

/// Shifts right; the lowest bit of the result is also set if any bit was lost.
fn shift_right_sticky(value: u128, count: u32) -> u128 {
    match count {
        0 => value,
        1..=127 => value >> count | u128::from(value << (128 - count) != 0),
        _ => u128::from(value != 0),
    }
}

impl Finite {
    /// The same value with the highest set bit at position `top`. Only shifts
    /// left, so `top` must not be below the current position.
    fn aligned_to(self, top: u32) -> Self {
        let shift = top - self.significand.ilog2();
        Self {
            exponent: self.exponent - shift as i32,
            significand: self.significand << shift,
            ..self
        }
    }

    /// The quotient, with a sticky lowest bit.
    pub fn divide(self, divisor: Self) -> Self {
        // A 128-bit by 64-bit division gives at least 64 quotient bits.
        let (a, b) = (self.aligned_to(127), divisor.aligned_to(63));
        let quotient = a.significand / b.significand;
        let inexact = a.significand % b.significand != 0;
        Self {
            negative: a.negative != b.negative,
            exponent: a.exponent - b.exponent,
            significand: quotient | u128::from(inexact),
        }
    }

    /// The sum with a sticky lowest bit, or `None` if it is zero.
    fn add(self, other: Self) -> Option<Self> {
        // Bit 127 is room for the carry. Operands have at most 106 bits, so at
        // least 21 zeros follow them: when the exponents are close enough for
        // leading bits to cancel, the shift loses nothing.
        let (mut large, mut small) = (self.aligned_to(126), other.aligned_to(126));
        if small.exponent > large.exponent {
            (large, small) = (small, large);
        }
        let shift = large.exponent.abs_diff(small.exponent);
        let addend = shift_right_sticky(small.significand, shift);
        let (negative, significand) = if large.negative == small.negative {
            (large.negative, large.significand + addend)
        } else if large.significand >= addend {
            (large.negative, large.significand - addend)
        } else {
            (small.negative, addend - large.significand)
        };
        (significand != 0).then_some(Self {
            negative,
            exponent: large.exponent,
            significand,
        })
    }

    pub fn round(self, format: Format, rounding: Rounding, traps: Traps) -> Rounded {
        let precision = format.precision();
        let normal = self.aligned_to(127);
        // The value is between 1 and 2 times 2^exponent.
        let mut exponent = normal.exponent + 127;
        let tiny = exponent < format.min_exponent();
        if tiny && traps.underflow {
            exponent += format.wrap();
        }
        // Denormalized results keep fewer bits.
        let lost = format.min_exponent().saturating_sub(exponent).max(0) as u32;
        exponent += lost as i32;
        let (mut kept, rest) = split(normal.significand, 128 - precision + lost);
        let inexact = rest != Rest::Zero;
        let mut incremented = rounding.increments(self.negative, kept & 1 != 0, rest);
        kept += u64::from(incremented);
        if kept >> precision != 0 {
            kept >>= 1;
            exponent += 1;
        }

        let overflow = exponent > format.max_exponent();
        if overflow && traps.overflow {
            exponent -= format.wrap();
        } else if overflow {
            // FR is undefined here; report it like any other rounding.
            incremented = rounding.increments(self.negative, true, Rest::AboveHalf);
            let magnitude = if incremented {
                INFINITY
            } else {
                let largest = (1 << precision) - 1;
                pack(largest, format.max_exponent() - precision as i32 + 1)
            };
            return Rounded {
                bits: magnitude | u64::from(self.negative) << 63,
                inexact: true,
                incremented,
                overflow,
                underflow: false,
            };
        }
        Rounded {
            bits: pack(kept, exponent - precision as i32 + 1) | u64::from(self.negative) << 63,
            inexact,
            incremented,
            overflow,
            underflow: tiny && (inexact || traps.underflow),
        }
    }
}

/// The bits of `value` above `count`, and what the others amount to. `value`
/// has its highest bit set, and `count` leaves at most 53 bits.
fn split(value: u128, count: u32) -> (u64, Rest) {
    let half = match count {
        ..128 => 1 << (count - 1),
        128 => 1 << 127,
        _ => return (0, Rest::BelowHalf),
    };
    let kept = value.checked_shr(count).unwrap_or(0);
    let rest = match (value & half != 0, value & (half - 1) != 0) {
        (false, false) => Rest::Zero,
        (false, true) => Rest::BelowHalf,
        (true, false) => Rest::Half,
        (true, true) => Rest::AboveHalf,
    };
    (kept as u64, rest)
}

/// Double format bits of `significand * 2^exponent`, which must fit exactly.
fn pack(significand: u64, exponent: i32) -> u64 {
    if significand == 0 {
        return 0;
    }
    let top = significand.ilog2() as i32;
    let biased = exponent + top + 1023;
    if biased > 0 {
        (biased as u64) << 52 | significand << (52 - top) & FRACTION
    } else {
        significand << (exponent + 1074)
    }
}

/// A number rounded to a 32-bit integer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Integer {
    pub value: i32,
    pub inexact: bool,
    pub incremented: bool,
}

/// Rounds to an integer; `Err` holds the nearest one if it does not fit.
pub fn to_integer(number: Number, rounding: Rounding) -> Result<Integer, i32> {
    let limit = if number.is_negative() {
        i32::MIN
    } else {
        i32::MAX
    };
    let finite = match number {
        Number::Infinity(_) => return Err(limit),
        Number::Zero(_) => {
            return Ok(Integer {
                value: 0,
                inexact: false,
                incremented: false,
            });
        }
        Number::Finite(finite) => finite.aligned_to(127),
    };
    // The integer part is what is left of bit -exponent.
    let drop = -finite.exponent;
    if drop < 128 - 53 {
        return Err(limit);
    }
    let (kept, rest) = split(finite.significand, drop as u32);
    let incremented = rounding.increments(finite.negative, kept & 1 != 0, rest);
    let magnitude = (kept + u64::from(incremented)) as i64;
    let value = if finite.negative {
        -magnitude
    } else {
        magnitude
    };
    Ok(Integer {
        value: value.try_into().map_err(|_| limit)?,
        inexact: rest != Rest::Zero,
        incremented,
    })
}

/// Converts single format to double format, as `lfs` does. Always exact, and
/// keeps signaling NaNs as they are.
pub fn single_to_double(single: u32) -> u64 {
    let sign = u64::from(single >> 31) << 63;
    let fraction = u64::from(single & 0x007f_ffff);
    sign | match single >> 23 & 0xff {
        0xff => INFINITY | fraction << 29,
        0 => pack(fraction, -149),
        exponent => u64::from(exponent + 1023 - 127) << 52 | fraction << 29,
    }
}

/// Converts double format to single format, as `stfs` does: without rounding.
///
/// The manual leaves values too small for single format undefined; they
/// become zero here.
pub fn double_to_single(double: u64) -> u32 {
    let sign = (double >> 32) as u32 & 0x8000_0000;
    let exponent = (double >> 52 & 0x7ff) as u32;
    match exponent {
        897.. => sign | (double >> 32) as u32 & 0x4000_0000 | (double >> 29) as u32 & 0x3fff_ffff,
        874..=896 => {
            let significand = (double & FRACTION | 1 << 52) >> 29;
            sign | (significand >> (897 - exponent)) as u32
        }
        _ => sign,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_format_round_trips() {
        for n in (0..=u32::MAX)
            .step_by(65_521)
            .chain([1, 0x7f80_0001, 0xff80_0000, 0x7f_ffff])
        {
            let double = single_to_double(n);
            assert_eq!(double_to_single(double), n, "{n:#x}");
            let value = f32::from_bits(n);
            if !value.is_nan() {
                assert_eq!(double, f64::from(value).to_bits(), "{n:#x}");
            }
        }
    }

    #[test]
    fn storing_a_double_as_single_truncates() {
        assert_eq!(double_to_single(0x3fff_ffff_ffff_ffff), 0x3fff_ffff);
        assert_eq!(double_to_single(1), 0);
        assert_eq!(double_to_single(SIGN), 0x8000_0000);
    }
}
