#![allow(dead_code)] // each test file uses a part

pub mod dmg;
pub mod volumes;

use std::{
    fs,
    io::{Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process,
};
use vblub_disk::{Access, Base, Findings, Memory, Qcow2};

/// The same numbers in every run (xorshift)
pub struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }

    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    /// Less than `end`
    pub fn below(&mut self, end: usize) -> usize {
        (self.next() >> 8) as usize % end
    }

    /// Not zero, so that a lost write shows
    pub fn bytes(&mut self, count: usize) -> Vec<u8> {
        (0..count).map(|_| self.next() as u8 | 1).collect()
    }
}

pub fn read(image: &mut (impl Read + Seek), position: usize, count: usize) -> Vec<u8> {
    let mut data = vec![0xee; count];
    image.seek(SeekFrom::Start(position as u64)).unwrap();
    image.read_exact(&mut data).unwrap();
    data
}

pub fn write(image: &mut (impl Write + Seek), position: usize, data: &[u8]) -> std::io::Result<()> {
    image.seek(SeekFrom::Start(position as u64))?;
    image.write_all(data)
}

pub fn read_all(image: &mut (impl Read + Seek)) -> Vec<u8> {
    let mut data = vec![];
    image.seek(SeekFrom::Start(0)).unwrap();
    image.read_to_end(&mut data).unwrap();
    data
}

pub fn open(file: &Memory, access: Access, base: Option<Box<dyn Base>>) -> Qcow2 {
    let opened = Qcow2::open(file.clone(), access).unwrap();
    match base {
        Some(base) => opened.with_base(base).unwrap(),
        None => opened.without_base().unwrap(),
    }
}

pub fn assert_clean(image: &Qcow2) {
    assert_eq!(image.check().unwrap(), Findings::default());
}

/// A folder that is deleted at the end
pub struct Folder(PathBuf);

impl Folder {
    pub fn new(name: &str) -> Self {
        let name = format!("disk-{name}-{}", process::id());
        let path = Path::new(env!("CARGO_TARGET_TMPDIR")).join(name);
        // Of an older process with the same number, which was stopped
        _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        _ = fs::remove_dir_all(&self.0);
    }
}
