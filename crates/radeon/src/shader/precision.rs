//! How exactly shaders calculate. This is the only place that decides it.
//!
//! The R300 calculates vertex programs with 32-bit floats and fragment programs
//! with 24-bit ones (sign, 7 bits of exponent, 16 bits of mantissa; the R3xx
//! guide shows the format for the constants, `US_ALU_CONST_R`). No document we
//! have says how it rounds.
//!
//! **We calculate both with 32 bits and do not imitate the 24.** Every host GPU
//! has 32-bit floats, while rounding after each step would cost time and still
//! not give the card's exact results. Consequences:
//!
//! - Fragment results have up to seven more correct bits than the card's. They
//!   differ from it by about one part in 2^16 for each operation.
//! - Values above 2^64 stay finite, where the card's format ends.
//! - Denormalized numbers become zero, as on the R5xx (R5xx guide, 8.7.1).
//! - Infinities and NaN follow the R5xx guide, 8.7. Guess: the R300 does the
//!   same where a program can tell.
//!
//! The interpreter is the reference for generated shaders. Those may differ from
//! it by the tolerance of the opcode, which comes from what Vulkan demands of a
//! GPU (Vulkan specification, "Precision and Operation of SPIR-V Instructions").
//! Only the opcodes for which Vulkan allows errors have one. Tolerances apply
//! to one operation on the same operands, not to a whole program, and compare
//! 32-bit with 32-bit results; a comparison with a real card needs wider ones.

use super::fragment::{AlphaOpcode, ColorOpcode};
use super::vertex::{MathOpcode, VectorOpcode};

/// How far a result may be from the reference
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tolerance {
    /// In relation to the reference
    pub relative: f32,
    pub absolute: f32,
}

/// Unit in the last place, in relation to the value: at most this
const ULP: f32 = f32::EPSILON;

impl Tolerance {
    pub const EXACT: Self = Self::relative(0.0);

    const fn relative(relative: f32) -> Self {
        Self {
            relative,
            absolute: 0.0,
        }
    }

    /// Whether `actual` is close enough. Zeros are equal whatever their sign,
    /// and denormalized numbers count as zero.
    pub fn accepts(self, reference: f32, actual: f32) -> bool {
        let (reference, actual) = (flush(reference), flush(actual));
        if reference.is_nan() || actual.is_nan() {
            return reference.is_nan() && actual.is_nan();
        }
        reference == actual
            || reference.is_finite()
                && (reference - actual).abs() <= self.absolute.max(self.relative * reference.abs())
    }
}

/// 3 + 2 * |x| units for 2^x, with |x| up to 128
const EXP: Tolerance = Tolerance::relative(259.0 * ULP);
/// Three units, but near one 2^-21
const LOG: Tolerance = Tolerance {
    relative: 3.0 * ULP,
    absolute: 1.0 / (1 << 21) as f32,
};
/// Vulkan derives x^y from 2^(y * log2(x)). This holds for |y| up to 128.
const POWER: Tolerance = Tolerance::relative(1e-3);
/// 2.5 units for a division
const RECIPROCAL: Tolerance = Tolerance::relative(2.5 * ULP);
/// Two units, and one for the reference itself, which rounds twice
const RECIPROCAL_ROOT: Tolerance = Tolerance::relative(3.0 * ULP);
/// 2^-11 within -pi to pi
const TRIGONOMETRIC: Tolerance = Tolerance {
    relative: 0.0,
    absolute: 1.0 / (1 << 11) as f32,
};

impl VectorOpcode {
    /// Vulkan rounds sums and products correctly, and our shaders forbid it to
    /// join them.
    pub const fn tolerance(self) -> Tolerance {
        match self {
            Self::DotProduct
            | Self::Multiply
            | Self::Add
            | Self::MultiplyAdd
            | Self::DistanceVector
            | Self::Fraction
            | Self::Maximum
            | Self::Minimum
            | Self::SetGreaterOrEqual
            | Self::SetLess
            | Self::MultiplyTwiceAdd
            | Self::MultiplyClamp
            | Self::Floor
            | Self::Round => Tolerance::EXACT,
        }
    }
}

impl MathOpcode {
    pub const fn tolerance(self) -> Tolerance {
        match self {
            Self::Multiply => Tolerance::EXACT,
            Self::Exp2Parts | Self::Exp2 => EXP,
            // Calculated as 2^(x * log2(e)), whose product is rounded, too
            Self::ExpE => Tolerance::relative(400.0 * ULP),
            Self::Log2Parts | Self::Log2 => LOG,
            Self::LightCoefficients
            | Self::Power
            | Self::PowerClampB
            | Self::PowerClampB1
            | Self::PowerClamp01 => POWER,
            Self::Reciprocal | Self::ReciprocalOrZero => RECIPROCAL,
            Self::ReciprocalRoot | Self::ReciprocalRootOrZero => RECIPROCAL_ROOT,
            Self::Sine | Self::Cosine => TRIGONOMETRIC,
        }
    }
}

impl ColorOpcode {
    /// `FromAlpha` has the tolerance of the alpha operation.
    pub const fn tolerance(self) -> Tolerance {
        match self {
            Self::MultiplyAdd
            | Self::Dot3
            | Self::Dot4
            | Self::Dot2Add
            | Self::Minimum
            | Self::Maximum
            | Self::SelectAboveHalf
            | Self::SelectNotNegative
            | Self::Fraction
            | Self::FromAlpha => Tolerance::EXACT,
        }
    }
}

impl AlphaOpcode {
    pub const fn tolerance(self) -> Tolerance {
        match self {
            Self::MultiplyAdd
            | Self::FromColor
            | Self::Minimum
            | Self::Maximum
            | Self::SelectAboveHalf
            | Self::SelectNotNegative
            | Self::Fraction => Tolerance::EXACT,
            Self::Exp2 => EXP,
            Self::Log2 => LOG,
            Self::Reciprocal => RECIPROCAL,
            Self::ReciprocalRoot => RECIPROCAL_ROOT,
        }
    }
}

/// Denormalized numbers become zero with the same sign.
pub(super) fn flush(value: f32) -> f32 {
    if value.is_subnormal() {
        0.0f32.copysign(value)
    } else {
        value
    }
}

/// A if it is smaller, otherwise B, also if one of them is NaN (R5xx guide,
/// 8.7.2). The other functions here treat NaN alike.
pub(super) fn minimum(a: f32, b: f32) -> f32 {
    if a < b { a } else { b }
}

pub(super) fn maximum(a: f32, b: f32) -> f32 {
    if a >= b { a } else { b }
}

pub(super) fn fraction(a: f32) -> f32 {
    a - a.floor()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tolerance_accepts_what_it_says() {
        let relative = Tolerance::relative(0.01);
        assert!(relative.accepts(100.0, 101.0));
        assert!(!relative.accepts(100.0, 101.1));
        assert!(!relative.accepts(0.0, 1e-30));
        assert!(TRIGONOMETRIC.accepts(0.0, -4e-4));
        assert!(!TRIGONOMETRIC.accepts(0.0, -5e-4));
        assert!(Tolerance::EXACT.accepts(0.0, -0.0));
        assert!(Tolerance::EXACT.accepts(0.0, 1e-40));
        assert!(Tolerance::EXACT.accepts(f32::NAN, f32::NAN));
        assert!(!POWER.accepts(f32::NAN, 1.0));
        assert!(POWER.accepts(f32::INFINITY, f32::INFINITY));
        assert!(!POWER.accepts(f32::INFINITY, f32::MAX));
        assert!(!POWER.accepts(f32::MAX, f32::INFINITY));
    }
}
