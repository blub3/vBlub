//! A look at what is on a disk: how much of it the guest uses, which space is
//! empty, and whether the volumes are damaged. It only reads.
//!
//! Volumes can be HFS Plus (Technical Note TN1150) and HFS ("Inside Macintosh:
//! Files"), in the partitions of an Apple partition map ("Inside Macintosh:
//! Devices") or alone on the disk.
//!
//! The order of names is only compared where it is certain without Apple's
//! tables: for letters, digits and a few signs. Neither format has checksums, so
//! nothing can be said about the contents of files.

mod bytes;
mod finding;
mod partitions;
mod space;
mod tree;
mod volume;

pub(crate) use bytes::{half, word};
pub use finding::{Finding, FindingKind, Report, Tree, Weight};
pub use volume::VolumeKind;

use crate::{Base, Result, size_of_base};
use std::{
    io::{self, SeekFrom},
    ops::Range,
};

/// What is on a disk
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Contents {
    pub size: u64,
    pub volumes: Vec<Volume>,
    pub report: Report,
    /// Bytes of partitions that are not volumes, like drivers
    system: u64,
    empty: Vec<Range<u64>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Volume {
    pub name: String,
    pub kind: VolumeKind,
    /// Where it is on the disk
    pub start: u64,
    pub size: u64,
    /// The bytes that are marked as used. If the system did not finish its work
    /// on the volume, they are only nearly right.
    pub used: Option<u64>,
    pub state: VolumeState,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VolumeState {
    Clean,
    /// The system did not finish its work on it. That is normal after the
    /// machine was switched off, and the next start repairs it. Until then,
    /// nobody can say what is damaged.
    NotClosed,
    Damaged,
    /// Its format is not known here.
    Unknown,
}

impl Contents {
    /// The bytes that the guest uses. None if a part of the disk is not
    /// understood.
    pub fn used(&self) -> Option<u64> {
        if self.volumes.is_empty() {
            return None;
        }
        let used = self.volumes.iter().map(|volume| volume.used);
        used.sum::<Option<u64>>().map(|used| used + self.system)
    }

    /// Whether each volume was closed and nothing is damaged. Not if there is no
    /// volume.
    pub fn is_clean(&self) -> bool {
        let is_clean = |volume: &Volume| volume.state == VolumeState::Clean;
        self.report.damage == 0 && !self.volumes.is_empty() && self.volumes.iter().all(is_clean)
    }

    /// Parts of the disk that the guest does not need, in order. There are none
    /// unless each volume is clean and nothing at all is damaged.
    pub fn empty(&self) -> &[Range<u64>] {
        &self.empty
    }
}

/// Whether a part of the disk is empty as a whole
pub(crate) fn is_within(part: Range<u64>, contents: &Contents) -> bool {
    let empty = contents.empty();
    // The first one that does not end before the part does
    let index = empty.partition_point(|empty| empty.end < part.end);
    !part.is_empty() && empty.get(index).is_some_and(|one| one.start <= part.start)
}

/// Reads the disk with all its layers. `go_on` gets how many bytes of the disk
/// are done and how many there are, and returns false to cancel. Then the result
/// is None.
///
/// The machine must be off. If the file of a layer is damaged, this can fail, so
/// look at the files first.
pub fn look(
    disk: &mut dyn Base,
    go_on: &mut dyn FnMut(u64, u64) -> bool,
) -> Result<Option<Contents>> {
    let size = size_of_base(disk)?;
    let look = Look {
        disk,
        go_on,
        size,
        report: Report::default(),
        volume: None,
        empty: Empty::default(),
        part: 0..0,
        read: 0,
        to_read: 0,
    };
    match look.run() {
        Ok(contents) => Ok(Some(contents)),
        Err(Halt::Cancelled) => Ok(None),
        Err(Halt::Io(error)) => Err(error.into()),
    }
}

/// Why a look ends early
enum Halt {
    Cancelled,
    Io(io::Error),
}

impl From<io::Error> for Halt {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// The parts of the disk that nothing uses
struct Empty {
    parts: Vec<Range<u64>>,
    /// Shorter ones are left out.
    least: u64,
}

impl Default for Empty {
    fn default() -> Self {
        Self {
            parts: vec![],
            least: 1,
        }
    }
}

impl Empty {
    /// A disk can have more parts than there is memory for.
    const LIMIT: usize = if cfg!(test) { 1 << 10 } else { 1 << 20 };

    /// If there are too many, the shortest ones are forgotten. Then less space can be
    /// given back, but nothing is wrong.
    fn add(&mut self, part: Range<u64>) {
        let length = |part: &Range<u64>| part.end - part.start;
        while self.parts.len() >= Self::LIMIT {
            self.least = self.least.saturating_mul(2);
            self.parts.retain(|part| length(part) >= self.least);
        }
        if length(&part) >= self.least {
            self.parts.push(part);
        }
    }
}

struct Look<'a> {
    disk: &'a mut dyn Base,
    go_on: &'a mut dyn FnMut(u64, u64) -> bool,
    size: u64,
    report: Report,
    /// The volume that new findings are about
    volume: Option<usize>,
    empty: Empty,
    /// The part of the disk that is being looked at, and how far that is
    part: Range<u64>,
    read: u64,
    to_read: u64,
}

impl Look<'_> {
    fn run(mut self) -> Result<Contents, Halt> {
        let mut contents = Contents {
            size: self.size,
            volumes: vec![],
            report: Report::default(),
            system: 0,
            empty: vec![],
        };
        let found = partitions::read(&mut self)?;
        contents.system = found.system;
        for partition in found.volumes {
            self.volume = Some(contents.volumes.len());
            self.begin(partition.place.clone(), 0)?;
            let damage = self.report.damage;
            let mut volume = volume::look(&mut self, partition)?;
            if self.report.damage > damage {
                volume.state = VolumeState::Damaged;
            }
            contents.volumes.push(volume);
        }
        self.begin(self.size..self.size, 0)?;
        contents.report = self.report;
        if contents.is_clean() {
            contents.empty = self.empty.parts;
        }
        contents.empty.sort_by_key(|part| part.start);
        Ok(contents)
    }

    fn found(&mut self, kind: FindingKind, at: u64) {
        self.report.add(Finding {
            kind,
            at,
            volume: self.volume,
        });
    }

    /// Reads zeros behind the end of the disk.
    fn read(&mut self, at: u64, data: &mut [u8]) -> io::Result<()> {
        let count = crate::position::clip(at, self.size, data.len());
        let (data, rest) = data.split_at_mut(count);
        rest.fill(0);
        if !data.is_empty() {
            self.disk.seek(SeekFrom::Start(at))?;
            self.disk.read_exact(data)?;
        }
        Ok(())
    }

    /// A new part of the disk begins, of which so many bytes will be read.
    fn begin(&mut self, part: Range<u64>, to_read: u64) -> Result<(), Halt> {
        self.part = part;
        self.read = 0;
        self.to_read = to_read;
        self.step(0)
    }

    /// So many more bytes were read.
    fn step(&mut self, bytes: u64) -> Result<(), Halt> {
        self.read += bytes;
        let length = u128::from(self.part.end - self.part.start);
        let done = u128::from(self.read.min(self.to_read));
        let done = (length * done / u128::from(self.to_read.max(1))) as u64;
        if (self.go_on)(self.part.start + done, self.size) {
            Ok(())
        } else {
            Err(Halt::Cancelled)
        }
    }
}

#[test]
fn many_empty_parts_need_little_memory() {
    let mut empty = Empty::default();
    // Every sixteenth part is long.
    let part = |n: u64| (n << 20, if n.is_multiple_of(16) { 1 << 16 } else { 512 });
    for (start, length) in (0..10 * Empty::LIMIT as u64).map(part) {
        empty.add(start..start + length);
        assert!(empty.parts.len() <= Empty::LIMIT);
    }
    let is_long = |part: &&Range<u64>| part.end - part.start == 1 << 16;
    let long = empty.parts.iter().filter(is_long).count();
    assert_eq!(long, (10 * Empty::LIMIT).div_ceil(16));

    // All long ones can be too many as well.
    for n in 0..2 * Empty::LIMIT as u64 {
        empty.add(n << 20..(n << 20) + (1 << 16));
    }
    assert!(empty.parts.len() <= Empty::LIMIT);
}
