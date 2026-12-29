use std::{error::Error, fmt};

/// Why a state could not be restored
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StateError {
    /// The innermost section that was expected or read; empty outside of all
    pub section: &'static str,
    pub problem: Problem,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Problem {
    /// The data do not start like a saved state.
    NotAState,
    /// The checksum is wrong.
    Damaged,
    /// Another section is in this place.
    WrongSection,
    /// Of the section, or of the format if there is no section
    UnknownVersion(u16),
    TooShort,
    /// Something is left over at the end.
    TooLong,
    /// This has a value that cannot be.
    Invalid(&'static str),
    /// This is different in the machine that should take over the state.
    Mismatch(&'static str),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        if !self.section.is_empty() {
            write!(f, "section \"{}\": ", self.section)?;
        }
        match self.problem {
            Problem::NotAState => write!(f, "not a saved state"),
            Problem::Damaged => write!(f, "the saved state is damaged"),
            Problem::WrongSection => write!(f, "another section is in its place"),
            Problem::UnknownVersion(version) => write!(f, "unknown version {version}"),
            Problem::TooShort => write!(f, "it ends too early"),
            Problem::TooLong => write!(f, "it is longer than expected"),
            Problem::Invalid(what) => write!(f, "impossible value: {what}"),
            Problem::Mismatch(what) => write!(f, "this machine is different: {what}"),
        }
    }
}

impl Error for StateError {}
