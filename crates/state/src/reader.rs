use crate::{CHECKSUM_BYTES, FORMAT, MAGIC, Problem, StateError, crc::crc32};

/// Reads a state in the order in which it was written.
pub struct Reader<'a> {
    /// What is left of the current section
    data: &'a [u8],
    section: &'static str,
}

macro_rules! numbers {
    ($($one:ident $many:ident),*) => {$(
        pub fn $one(&mut self) -> Result<$one, StateError> {
            Ok($one::from_le_bytes(self.array()?))
        }

        pub fn $many<const N: usize>(&mut self) -> Result<[$one; N], StateError> {
            let mut values = [0; N];
            for value in &mut values {
                *value = self.$one()?;
            }
            Ok(values)
        }
    )*};
}

impl<'a> Reader<'a> {
    pub(crate) fn new(data: &'a [u8]) -> Result<Self, StateError> {
        let mut reader = Self { data, section: "" };
        if !data.starts_with(&MAGIC) {
            return Err(reader.error(Problem::NotAState));
        }
        // Before the checksum, which another format may have elsewhere
        reader.take(MAGIC.len())?;
        let format = reader.u16()?;
        if format != FORMAT {
            return Err(reader.error(Problem::UnknownVersion(format)));
        }
        let Some((contents, checksum)) = reader.data.split_last_chunk::<CHECKSUM_BYTES>() else {
            return Err(reader.error(Problem::TooShort));
        };
        if crc32(&data[..data.len() - CHECKSUM_BYTES]) != u32::from_le_bytes(*checksum) {
            return Err(reader.error(Problem::Damaged));
        }
        reader.data = contents;
        Ok(reader)
    }

    /// Checks that nothing is left.
    pub(crate) fn finish(self) -> Result<(), StateError> {
        if self.data.is_empty() {
            Ok(())
        } else {
            Err(self.error(Problem::TooLong))
        }
    }

    /// Reads a section with this name and a version from 1 to `newest`.
    /// `contents` gets the version and has to read everything in it.
    pub fn section<T>(
        &mut self,
        name: &'static str,
        newest: u16,
        contents: impl FnOnce(&mut Self, u16) -> Result<T, StateError>,
    ) -> Result<T, StateError> {
        let mut section = Self {
            data: self.data,
            section: name,
        };
        let length = section.u8()?;
        if section.take(length.into())? != name.as_bytes() {
            return Err(section.error(Problem::WrongSection));
        }
        let version = section.u16()?;
        if !(1..=newest).contains(&version) {
            return Err(section.error(Problem::UnknownVersion(version)));
        }
        let length = section.u64()?;
        let length = length.try_into().unwrap_or(usize::MAX);
        let data = section.take(length)?;
        self.data = std::mem::replace(&mut section.data, data);
        let value = contents(&mut section, version)?;
        section.finish()?;
        Ok(value)
    }

    fn take(&mut self, length: usize) -> Result<&'a [u8], StateError> {
        let Some((taken, rest)) = self.data.split_at_checked(length) else {
            return Err(self.error(Problem::TooShort));
        };
        self.data = rest;
        Ok(taken)
    }

    fn array<const N: usize>(&mut self) -> Result<[u8; N], StateError> {
        let Some((taken, rest)) = self.data.split_first_chunk() else {
            return Err(self.error(Problem::TooShort));
        };
        self.data = rest;
        Ok(*taken)
    }

    numbers!(u8 u8s, u16 u16s, u32 u32s, u64 u64s, u128 u128s);

    pub fn bool(&mut self) -> Result<bool, StateError> {
        match self.u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(self.invalid("neither true nor false")),
        }
    }

    /// A length, position or index that is not larger than `max`. As the
    /// number of things that follow, it can still be larger than the rest of
    /// the data, so do not reserve memory for them.
    pub fn count(&mut self, max: usize) -> Result<usize, StateError> {
        usize::try_from(self.u64()?)
            .ok()
            .filter(|value| *value <= max)
            .ok_or(self.invalid("a number is too large"))
    }

    /// Up to `max` bytes, written by [`Writer::bytes`](crate::Writer::bytes)
    pub fn bytes(&mut self, max: usize) -> Result<Vec<u8>, StateError> {
        let length = self.count(max)?;
        Ok(self.take(length)?.to_vec())
    }

    pub fn option<T>(
        &mut self,
        contents: impl FnOnce(&mut Self) -> Result<T, StateError>,
    ) -> Result<Option<T>, StateError> {
        self.bool()?.then(|| contents(self)).transpose()
    }

    /// Refuses the state unless `condition` holds. `what` names the value that
    /// is impossible otherwise.
    pub fn check(&self, condition: bool, what: &'static str) -> Result<(), StateError> {
        if condition {
            Ok(())
        } else {
            Err(self.invalid(what))
        }
    }

    /// Refuses the state unless `condition` holds. `what` names the part of
    /// this machine that is not like that of the saved one.
    pub fn check_same(&self, condition: bool, what: &'static str) -> Result<(), StateError> {
        if condition {
            Ok(())
        } else {
            Err(self.error(Problem::Mismatch(what)))
        }
    }

    /// The error for a value that cannot be
    pub fn invalid(&self, what: &'static str) -> StateError {
        self.error(Problem::Invalid(what))
    }

    fn error(&self, problem: Problem) -> StateError {
        StateError {
            section: self.section,
            problem,
        }
    }
}
