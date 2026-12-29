//! The blocks of a volume and which files they belong to

use super::{Halt, Look, bytes::Bits, finding::FindingKind};

/// Blocks that follow each other: the first one and how many
pub type Extent = (u32, u32);

/// Where the data of a file are
#[derive(Default)]
pub struct Fork {
    pub extents: Vec<Extent>,
    pub size: u64,
}

pub struct Space {
    /// Where the first block is on the disk
    pub start: u64,
    pub block_bytes: u64,
    pub blocks: u32,
}

impl Space {
    pub fn at(&self, block: u32) -> u64 {
        self.start + u64::from(block) * self.block_bytes
    }

    /// Where a byte of a file is on the disk, and how many follow it there
    fn find(&self, fork: &Fork, mut offset: u64) -> Option<(u64, u64)> {
        for (first, count) in &fork.extents {
            let bytes = u64::from(*count) * self.block_bytes;
            if offset < bytes {
                let fits = first
                    .checked_add(*count)
                    .is_some_and(|end| end <= self.blocks);
                return fits.then(|| (self.at(*first) + offset, bytes - offset));
            }
            offset -= bytes;
        }
        None
    }

    pub fn place(&self, fork: &Fork, offset: u64) -> Option<u64> {
        self.find(fork, offset).map(|(place, _)| place)
    }

    /// The result is false if the file does not have these bytes.
    pub fn read(
        &self,
        look: &mut Look,
        fork: &Fork,
        mut offset: u64,
        mut data: &mut [u8],
    ) -> Result<bool, Halt> {
        while !data.is_empty() {
            let Some((place, bytes)) = self.find(fork, offset) else {
                return Ok(false);
            };
            let count = bytes.min(data.len() as u64) as usize;
            let (now, rest) = data.split_at_mut(count);
            look.read(place, now)?;
            data = rest;
            offset += count as u64;
        }
        Ok(true)
    }
}

/// The blocks that belong to something
pub struct Owned {
    pub bits: Bits,
    /// Blocks that were taken, each as often as it was
    taken: u64,
}

impl Owned {
    pub fn new(space: &Space) -> Self {
        Self {
            bits: Bits::new(space.blocks.into()),
            taken: 0,
        }
    }

    /// `at` is where the extent is written.
    pub fn take(&mut self, look: &mut Look, space: &Space, (first, count): Extent, at: u64) {
        if first
            .checked_add(count)
            .is_none_or(|end| end > space.blocks)
        {
            look.found(FindingKind::BlockBeyondEnd, at);
            return;
        }
        self.taken += u64::from(count);
        if self.taken > 2 * u64::from(space.blocks) {
            // Going through them all again and again would take forever.
            look.found(FindingKind::BlockTwice, at);
            return;
        }
        let mut was_free = true;
        for block in first..first + count {
            if self.bits.get(block.into()) {
                if was_free {
                    look.found(FindingKind::BlockTwice, space.at(block));
                }
                was_free = false;
            } else {
                self.bits.set(block.into());
                was_free = true;
            }
        }
    }
}
