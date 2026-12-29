use std::{fmt, io};

/// Why an image cannot be used
#[derive(Debug)]
pub enum Error {
    Io(io::Error),
    /// It does not start like a QCOW2 image.
    NotQcow2,
    /// It does not end like an image in Apple's format.
    NotDmg,
    UnknownVersion(u32),
    /// The image needs something that is not implemented here.
    Unsupported(&'static str),
    /// Bits of the header that no program may ignore
    UnknownFeatures(u64),
    /// The program that used it before did not finish. It can only be read.
    Unclean,
    Damaged(&'static str),
    /// A new image would overwrite something.
    NotEmpty,
    /// The image is linked to another one, which is missing.
    BaseMissing,
    /// The image is not linked to another one.
    BaseUnexpected,
    /// The name of the base is empty or does not fit into the image.
    BadBaseName,
    TooLarge,
    /// Images can only grow.
    Smaller,
    ReadOnly,
    /// What was written does not have the contents that it should have.
    Different,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Io(error) => error.fmt(f),
            Self::NotQcow2 => write!(f, "not a QCOW2 image"),
            Self::NotDmg => write!(f, "not an image in Apple's format"),
            Self::UnknownVersion(version) => write!(f, "unknown QCOW2 version {version}"),
            Self::Unsupported(what) => write!(f, "the image uses {what}, which is not supported"),
            Self::UnknownFeatures(bits) => write!(f, "the image uses unknown features ({bits:#x})"),
            Self::Unclean => write!(f, "the image was not closed properly and must be repaired"),
            Self::Damaged(what) => write!(f, "the image is damaged: {what}"),
            Self::NotEmpty => write!(f, "the file for the new image is not empty"),
            Self::BaseMissing => write!(f, "the image is linked to another one that is missing"),
            Self::BaseUnexpected => write!(f, "the image is not linked to another one"),
            Self::BadBaseName => write!(f, "impossible name of a linked image"),
            Self::TooLarge => write!(f, "the image would be too large"),
            Self::Smaller => write!(f, "an image cannot become smaller"),
            Self::ReadOnly => write!(f, "the image can only be read"),
            Self::Different => write!(f, "the new image is not the same as the old one"),
        }
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io(error) => error.source(),
            _ => None,
        }
    }
}

impl From<io::Error> for Error {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<Error> for io::Error {
    fn from(error: Error) -> Self {
        let kind = match error {
            Error::Io(error) => return error,
            Error::ReadOnly => io::ErrorKind::PermissionDenied,
            _ => io::ErrorKind::InvalidData,
        };
        Self::new(kind, error)
    }
}
