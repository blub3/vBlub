//! Vertex and fragment programs: from the card's instruction words to a
//! readable form.
//!
//! The form keeps only what has an effect. Operands that an operation does not
//! use may hold anything in the card's memory; here they are always zero.

use std::error::Error;
use std::fmt;

/// Defines an enum of opcodes with the card's numbers, short names and the
/// operands (A, B, C) that each one uses.
macro_rules! opcodes {
    ($(#[$meta:meta])* $name:ident {
        $($(#[$doc:meta])* $variant:ident = $code:literal, $text:literal, $uses:expr;)*
    }) => {
        $(#[$meta])*
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$doc])* $variant = $code,)*
        }

        impl $name {
            pub const ALL: &[Self] = &[$(Self::$variant),*];

            pub(crate) fn from_code(code: u32) -> Option<Self> {
                match code {
                    $($code => Some(Self::$variant),)*
                    _ => None,
                }
            }

            pub const fn name(self) -> &'static str {
                match self {
                    $(Self::$variant => $text,)*
                }
            }

            /// Which of the operands A, B and C the operation reads
            pub const fn uses(self) -> [bool; 3] {
                match self {
                    $(Self::$variant => $uses,)*
                }
            }
        }
    };
}

const NONE: [bool; 3] = [false; 3];
const A: [bool; 3] = [true, false, false];
const AB: [bool; 3] = [true, true, false];
const AC: [bool; 3] = [true, false, true];
const ABC: [bool; 3] = [true; 3];
const C: [bool; 3] = [false, false, true];

pub mod fragment;
mod fragment_interpret;
pub mod precision;
pub mod vertex;
mod vertex_interpret;

pub use fragment_interpret::{Pixel, Textures};
pub(crate) use vertex_interpret::{ADDRESSES, SMALLEST_SINE};

/// Where in a program something is wrong
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Register(&'static str),
    /// Address in the vertex program memory
    Vertex(usize),
    /// Number of a texture instruction
    Texture(usize),
    /// Number of a fragment ALU instruction
    Alu(usize),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// A field has a value without a documented meaning on the R300.
    Reserved {
        field: &'static str,
        value: u32,
    },
    Invalid(&'static str),
}

/// A program that the card's documentation does not allow
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodeError {
    pub place: Place,
    pub problem: Problem,
}

impl DecodeError {
    pub(crate) fn reserved(place: Place, field: &'static str, value: u32) -> Self {
        let problem = Problem::Reserved { field, value };
        Self { place, problem }
    }

    pub(crate) fn invalid(place: Place, reason: &'static str) -> Self {
        let problem = Problem::Invalid(reason);
        Self { place, problem }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.place {
            Place::Register(name) => write!(f, "{name}: "),
            Place::Vertex(n) => write!(f, "vertex instruction {n}: "),
            Place::Texture(n) => write!(f, "texture instruction {n}: "),
            Place::Alu(n) => write!(f, "fragment instruction {n}: "),
        }?;
        match self.problem {
            Problem::Reserved { field, value } => write!(f, "reserved {field} {value}"),
            Problem::Invalid(reason) => f.write_str(reason),
        }
    }
}

impl Error for DecodeError {}

/// `count` bits of `word` from bit `shift`; bit 0 is the lowest.
pub(crate) const fn field(word: u32, shift: u32, count: u32) -> u32 {
    word >> shift & ((1 << count) - 1)
}

pub(crate) const fn bit(word: u32, n: u32) -> bool {
    word >> n & 1 != 0
}
