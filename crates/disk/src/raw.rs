use crate::{Access, Error, Result, Storage, position::implement_io};
use std::io;

/// An image that is nothing but the contents of the disk
pub struct Raw {
    storage: Box<dyn Storage>,
    size: u64,
    writable: bool,
    position: u64,
}

impl Raw {
    pub fn open(storage: impl Storage + 'static, access: Access) -> Result<Self> {
        Ok(Self {
            size: storage.size()?,
            storage: Box::new(storage),
            writable: access == Access::Write,
            position: 0,
        })
    }

    /// An empty disk. The host gives it space when it is written, if its file
    /// system can do that.
    pub fn create(storage: impl Storage + 'static, size: u64) -> Result<Self> {
        if storage.size()? != 0 {
            return Err(Error::NotEmpty);
        }
        storage.set_size(size)?;
        Self::open(storage, Access::Write)
    }

    /// An empty disk that has all its space from the start. This writes every
    /// byte, so it takes a while. If it fails, what exists should be deleted.
    pub fn create_reserved(storage: impl Storage + 'static, size: u64) -> Result<Self> {
        if storage.size()? != 0 {
            return Err(Error::NotEmpty);
        }
        let mut image = Self::open(storage, Access::Write)?;
        image.reserve(size)?;
        Ok(image)
    }

    fn reserve(&mut self, size: u64) -> Result<()> {
        let zeros = vec![0; 1 << 20];
        while self.size < size {
            let count = (size - self.size).min(zeros.len() as u64);
            self.storage.write_at(self.size, &zeros[..count as usize])?;
            self.size += count;
        }
        Ok(self.storage.sync()?)
    }

    pub fn size(&self) -> u64 {
        self.size
    }

    /// Adds empty space at the end, without reserving it.
    pub fn enlarge(&mut self, size: u64) -> Result<()> {
        if !self.writable {
            return Err(Error::ReadOnly);
        }
        if size < self.size {
            return Err(Error::Smaller);
        }
        self.storage.set_size(size)?;
        self.size = size;
        Ok(())
    }

    fn read_at(&mut self, position: u64, data: &mut [u8]) -> io::Result<()> {
        self.storage.read_at(position, data)
    }

    fn write_at(&mut self, position: u64, data: &[u8]) -> io::Result<()> {
        if !self.writable {
            return Err(Error::ReadOnly.into());
        }
        self.storage.write_at(position, data)
    }

    fn sync(&mut self) -> io::Result<()> {
        if self.writable {
            self.storage.sync()?;
        }
        Ok(())
    }
}

implement_io!(Raw);
