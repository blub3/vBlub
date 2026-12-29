//! `Read`, `Write` and `Seek` for types that access data at any position.

use std::io::{self, SeekFrom};

pub fn seek(old: u64, size: u64, to: SeekFrom) -> io::Result<u64> {
    let position = match to {
        SeekFrom::Start(position) => Some(position),
        SeekFrom::End(offset) => size.checked_add_signed(offset),
        SeekFrom::Current(offset) => old.checked_add_signed(offset),
    };
    position.ok_or(io::ErrorKind::InvalidInput.into())
}

/// How much of `length` bytes is before the end of the disk
pub fn clip(position: u64, size: u64, length: usize) -> usize {
    let left = size.saturating_sub(position);
    length.min(left.try_into().unwrap_or(usize::MAX))
}

/// The type needs a field `position` and the methods `size`, `read_at`,
/// `write_at` and `sync`.
macro_rules! implement_io {
    ($type:ty) => {
        impl std::io::Read for $type {
            fn read(&mut self, data: &mut [u8]) -> std::io::Result<usize> {
                let count = $crate::position::clip(self.position, self.size(), data.len());
                self.read_at(self.position, &mut data[..count])?;
                self.position += count as u64;
                Ok(count)
            }
        }

        impl std::io::Write for $type {
            fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
                let count = $crate::position::clip(self.position, self.size(), data.len());
                self.write_at(self.position, &data[..count])?;
                self.position += count as u64;
                Ok(count)
            }

            fn flush(&mut self) -> std::io::Result<()> {
                self.sync()
            }
        }

        impl std::io::Seek for $type {
            fn seek(&mut self, to: std::io::SeekFrom) -> std::io::Result<u64> {
                self.position = $crate::position::seek(self.position, self.size(), to)?;
                Ok(self.position)
            }
        }
    };
}
pub(crate) use implement_io;
