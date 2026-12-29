use crate::{FORMAT, MAGIC, crc::crc32};

/// Collects a state.
pub struct Writer {
    data: Vec<u8>,
}

macro_rules! numbers {
    ($($one:ident $many:ident),*) => {$(
        pub fn $one(&mut self, value: $one) {
            self.data.extend(value.to_le_bytes());
        }

        /// An array whose length is always the same, so it is not stored
        pub fn $many<const N: usize>(&mut self, values: &[$one; N]) {
            values.iter().for_each(|value| self.$one(*value));
        }
    )*};
}

impl Writer {
    pub(crate) fn new() -> Self {
        let mut writer = Self {
            data: MAGIC.to_vec(),
        };
        writer.u16(FORMAT);
        writer
    }

    pub(crate) fn finish(mut self) -> Vec<u8> {
        self.u32(crc32(&self.data));
        self.data
    }

    /// Writes a section with what `contents` writes. Versions start at 1.
    ///
    /// # Panics
    /// If the name is longer than 255 bytes.
    pub fn section(&mut self, name: &'static str, version: u16, contents: impl FnOnce(&mut Self)) {
        self.u8(name.len().try_into().expect("name of a section too long"));
        self.data.extend(name.as_bytes());
        self.u16(version);
        let length_at = self.data.len();
        self.u64(0);
        let start = self.data.len();
        contents(self);
        let length = (self.data.len() - start) as u64;
        self.data[length_at..start].copy_from_slice(&length.to_le_bytes());
    }

    numbers!(u8 u8s, u16 u16s, u32 u32s, u64 u64s, u128 u128s);

    pub fn bool(&mut self, value: bool) {
        self.u8(value.into());
    }

    /// A length, position or index
    pub fn count(&mut self, value: usize) {
        self.u64(value as u64);
    }

    /// Bytes with their number
    pub fn bytes(&mut self, bytes: &[u8]) {
        self.count(bytes.len());
        self.data.extend(bytes);
    }

    /// Whether there is a value, then what `contents` writes about it
    pub fn option<T>(&mut self, value: Option<T>, contents: impl FnOnce(&mut Self, T)) {
        self.bool(value.is_some());
        if let Some(value) = value {
            contents(self, value);
        }
    }
}
