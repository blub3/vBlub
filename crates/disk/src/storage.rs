//! Where the bytes of an image are.

use std::{
    fs::File,
    io,
    sync::{Arc, Mutex, MutexGuard, PoisonError},
};

/// A file, as far as images need it
pub trait Storage: Send {
    /// Fills `data` from `position`. What is behind the end reads as zero.
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<()>;
    /// Writes all of it. A gap between the end and `position` becomes zero.
    fn write_at(&self, position: u64, data: &[u8]) -> io::Result<()>;
    fn size(&self) -> io::Result<u64>;
    fn set_size(&self, size: u64) -> io::Result<()>;
    /// Returns when everything written is safe even if the power fails.
    fn sync(&self) -> io::Result<()>;
}

#[cfg(unix)]
pub(crate) fn read_some(file: &File, position: u64, data: &mut [u8]) -> io::Result<usize> {
    std::os::unix::fs::FileExt::read_at(file, data, position)
}

#[cfg(unix)]
fn write_some(file: &File, position: u64, data: &[u8]) -> io::Result<usize> {
    std::os::unix::fs::FileExt::write_at(file, data, position)
}

#[cfg(windows)]
pub(crate) fn read_some(file: &File, position: u64, data: &mut [u8]) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_read(file, data, position)
}

#[cfg(windows)]
fn write_some(file: &File, position: u64, data: &[u8]) -> io::Result<usize> {
    std::os::windows::fs::FileExt::seek_write(file, data, position)
}

impl Storage for File {
    fn read_at(&self, mut position: u64, mut data: &mut [u8]) -> io::Result<()> {
        while !data.is_empty() {
            match read_some(self, position, data) {
                Ok(0) => {
                    data.fill(0);
                    break;
                }
                Ok(count) => {
                    data = &mut data[count..];
                    position += count as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn write_at(&self, mut position: u64, mut data: &[u8]) -> io::Result<()> {
        while !data.is_empty() {
            match write_some(self, position, data) {
                Ok(0) => return Err(io::ErrorKind::WriteZero.into()),
                Ok(count) => {
                    data = &data[count..];
                    position += count as u64;
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    fn size(&self) -> io::Result<u64> {
        Ok(self.metadata()?.len())
    }

    fn set_size(&self, size: u64) -> io::Result<()> {
        self.set_len(size)
    }

    fn sync(&self) -> io::Result<()> {
        self.sync_data()
    }
}

/// Bytes in memory, for tests. Clones share them.
#[derive(Clone, Default)]
pub struct Memory(Arc<Mutex<Vec<u8>>>);

impl Memory {
    pub fn new(bytes: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(bytes)))
    }

    pub fn bytes(&self) -> MutexGuard<'_, Vec<u8>> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Storage for Memory {
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<()> {
        let bytes = self.bytes();
        let start = usize::try_from(position).unwrap_or(usize::MAX);
        let rest = bytes.get(start..).unwrap_or(&[]);
        let count = rest.len().min(data.len());
        data[..count].copy_from_slice(&rest[..count]);
        data[count..].fill(0);
        Ok(())
    }

    fn write_at(&self, position: u64, data: &[u8]) -> io::Result<()> {
        if data.is_empty() {
            return Ok(());
        }
        let mut bytes = self.bytes();
        // A test that gets here with a larger image has found a mistake.
        const LIMIT: usize = 1 << 26;
        let start = usize::try_from(position).unwrap_or(usize::MAX);
        let end = start.saturating_add(data.len());
        if end > LIMIT {
            return Err(io::ErrorKind::StorageFull.into());
        }
        if end > bytes.len() {
            bytes.resize(end, 0);
        }
        bytes[start..end].copy_from_slice(data);
        Ok(())
    }

    fn size(&self) -> io::Result<u64> {
        Ok(self.bytes().len() as u64)
    }

    fn set_size(&self, size: u64) -> io::Result<()> {
        let size = size.try_into().map_err(|_| io::ErrorKind::StorageFull)?;
        self.bytes().resize(size, 0);
        Ok(())
    }

    fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}
