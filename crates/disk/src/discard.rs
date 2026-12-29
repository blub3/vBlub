use crate::{Base, CLUSTER_BITS, Qcow2, Result, Storage, position::implement_io};
use std::{
    fs::{self, File, OpenOptions},
    io,
    path::{Path, PathBuf},
    process,
    sync::atomic::{AtomicU32, Ordering},
};

/// A layer over an image that takes all changes and is thrown away with them.
/// The image below is never written.
pub struct Discard {
    /// Before the path, so that the file is closed when it is deleted
    image: Qcow2,
    _file: TemporaryFile,
    position: u64,
}

/// Deletes its file in the end, if that was not possible at once.
struct TemporaryFile(Option<PathBuf>);

impl Drop for TemporaryFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0 {
            // Nobody is left who could do something about an error.
            _ = fs::remove_file(path);
        }
    }
}

/// Its contents do not outlive the program, so nothing has to be safe.
struct Temporary(File);

impl Storage for Temporary {
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<()> {
        self.0.read_at(position, data)
    }

    fn write_at(&self, position: u64, data: &[u8]) -> io::Result<()> {
        Storage::write_at(&self.0, position, data)
    }

    fn size(&self) -> io::Result<u64> {
        self.0.size()
    }

    fn set_size(&self, size: u64) -> io::Result<()> {
        self.0.set_size(size)
    }

    fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}

/// A file that only this user can read, because it holds the guest's data
fn create(directory: &Path) -> io::Result<(File, PathBuf)> {
    static COUNT: AtomicU32 = AtomicU32::new(0);
    let mut options = OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    loop {
        let count = COUNT.fetch_add(1, Ordering::Relaxed);
        let path = directory.join(format!("vblub-changes-{}-{count}.tmp", process::id()));
        match options.open(&path) {
            Ok(file) => return Ok((file, path)),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
}

impl Discard {
    /// Changes are kept in a file in `directory`. Where the system allows it,
    /// the file has no name, so that it vanishes even if the program dies.
    pub fn new(base: Box<dyn Base>, directory: &Path) -> Result<Self> {
        let (file, path) = create(directory)?;
        let deleted = fs::remove_file(&path).is_ok();
        let path = TemporaryFile((!deleted).then_some(path));
        Ok(Self {
            image: Qcow2::create_unnamed(Temporary(file), base, CLUSTER_BITS)?,
            _file: path,
            position: 0,
        })
    }

    pub fn size(&self) -> u64 {
        self.image.size()
    }

    fn read_at(&mut self, position: u64, data: &mut [u8]) -> io::Result<()> {
        self.image.read_at(position, data)
    }

    fn write_at(&mut self, position: u64, data: &[u8]) -> io::Result<()> {
        self.image.write_at(position, data)
    }

    fn sync(&mut self) -> io::Result<()> {
        Ok(())
    }
}

implement_io!(Discard);
