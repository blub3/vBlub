use crate::{
    CLUSTER_BITS, Error, Qcow2, Result, Storage,
    device::{BLOCK, Device, SECTOR, is_gone},
};
use std::{
    io::{self, Seek, SeekFrom, Write},
    ops::Range,
};

/// How far the copy of a disk is
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CopyProgress {
    /// Bytes that nobody has to read any more
    pub done: u64,
    pub size: u64,
    /// Bytes in places that failed and get a second try, sector by sector. It
    /// can take seconds for each.
    pub damaged: u64,
}

/// What to do after a step of the copy
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CopyNext {
    GoOn,
    /// Ends the copy with what there is. The places without a second try count
    /// as unreadable.
    Enough,
    /// The new image is of no use then.
    Cancel,
}

/// What a disk did not give away
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Copied {
    /// Numbers of sectors with 512 bytes, in order. The copy has zeros there,
    /// so whoever shows it has to tell about them.
    pub unreadable: Vec<Range<u64>>,
}

impl Copied {
    /// Adds a sector behind all others.
    fn add(&mut self, sectors: Range<u64>) {
        match self.unreadable.last_mut() {
            Some(last) if last.end == sectors.start => last.end = sectors.end,
            _ => self.unreadable.push(sectors),
        }
    }

    pub fn sectors(&self) -> u64 {
        let counts = self.unreadable.iter();
        counts.map(|sectors| sectors.end - sectors.start).sum()
    }
}

impl Device {
    /// Copies everything that can be read into a new image that grows, in an
    /// empty file. Returns None if it was cancelled.
    ///
    /// Old disks may fail for good at any time. So what is easy to read comes
    /// first, and only then the places that failed. If the disk is gone, that is
    /// an error.
    pub fn copy(
        &self,
        target: impl Storage + 'static,
        go_on: &mut dyn FnMut(CopyProgress) -> CopyNext,
    ) -> Result<Option<Copied>> {
        let size = self.size()?;
        let mut image = Qcow2::create(target, size, CLUSTER_BITS)?;
        let mut write = |position: u64, data: &[u8]| {
            // A new image has zeros everywhere, and without space for them.
            if data.iter().all(|byte| *byte == 0) {
                return Ok(());
            }
            image.seek(SeekFrom::Start(position))?;
            image.write_all(data)
        };
        let mut progress = CopyProgress {
            done: 0,
            size,
            damaged: 0,
        };
        let mut damaged = vec![];
        let mut problem = None;
        let mut data = vec![0; BLOCK as usize];
        let mut next = CopyNext::GoOn;
        for start in (0..size).step_by(BLOCK as usize) {
            let count = BLOCK.min(size - start);
            let data = &mut data[..count as usize];
            if next == CopyNext::Enough {
                damaged.push(start);
                continue;
            }
            match self.read_sectors(start, data) {
                Ok(()) => {
                    write(start, data)?;
                    progress.done += count;
                }
                Err(error) if is_gone(&error) => return Err(error.into()),
                Err(error) => {
                    damaged.push(start);
                    progress.damaged += count;
                    problem = problem.or(Some(error));
                }
            }
            next = go_on(progress);
            if next == CopyNext::Cancel {
                return Ok(None);
            }
        }

        let mut copied = Copied::default();
        for start in damaged {
            for at in (start..size.min(start + BLOCK)).step_by(SECTOR as usize) {
                let sector = at / SECTOR..at / SECTOR + 1;
                if next == CopyNext::Enough {
                    copied.add(sector);
                    continue;
                }
                let data = &mut data[..SECTOR as usize];
                match self.read_sectors(at, data) {
                    Ok(()) => write(at, data)?,
                    Err(error) if is_gone(&error) => return Err(error.into()),
                    Err(_) => copied.add(sector),
                }
                progress.done += SECTOR;
                progress.damaged -= SECTOR;
                next = go_on(progress);
                if next == CopyNext::Cancel {
                    return Ok(None);
                }
            }
        }
        // An empty image would look like an empty disk.
        if copied.sectors() == size / SECTOR {
            let nothing = || io::Error::other("nothing of the disk was read");
            return Err(Error::Io(problem.unwrap_or_else(nothing)));
        }
        image.flush()?;
        Ok(Some(copied))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Access, Findings, Memory,
        device::tests::{Fake, SIZE, contents, fake},
    };
    use std::{io::Read, slice::from_ref};

    fn all(file: &Memory) -> Vec<u8> {
        let image = Qcow2::open(file.clone(), Access::Read).unwrap();
        assert_eq!(image.check().unwrap(), Findings::default());
        let mut data = vec![];
        let mut image = image.without_base().unwrap();
        image.read_to_end(&mut data).unwrap();
        data
    }

    fn reads(fake: &Fake) -> Vec<(u64, usize)> {
        fake.0.lock().unwrap().reads.clone()
    }

    #[test]
    fn copies_have_everything_that_can_be_read() {
        // Nothing, one, neighbours over the end of a block, the first and the last
        let last = SIZE as u64 / 512 - 1;
        for bad in [
            vec![],
            vec![9],
            vec![126, 127, 128, 129, 200],
            vec![0, last],
        ] {
            let (_, device) = fake(&bad);
            let file = Memory::default();
            let mut steps = vec![];
            let mut go_on = |progress| {
                steps.push(progress);
                CopyNext::GoOn
            };
            let copied = device.copy(file.clone(), &mut go_on).unwrap().unwrap();
            let sectors: Vec<_> = copied.unreadable.iter().cloned().flatten().collect();
            assert_eq!((sectors, copied.sectors()), (bad.clone(), bad.len() as u64));
            let mut model = contents();
            for sector in bad {
                model[sector as usize * 512..][..512].fill(0);
            }
            assert!(all(&file) == model);
            assert!(steps.windows(2).all(|two| two[0].done <= two[1].done));
            let size = SIZE as u64;
            let end = CopyProgress {
                done: size,
                size,
                damaged: 0,
            };
            assert_eq!(steps.last(), Some(&end));
        }
        let (_, device) = fake(&[126, 127, 128, 129, 200]);
        let copied = device.copy(Memory::default(), &mut |_| CopyNext::GoOn);
        assert_eq!(copied.unwrap().unwrap().unreadable, [126..130, 200..201]);
    }

    #[test]
    fn damaged_places_come_last() {
        let (fake, device) = fake(&[3]);
        let mut go_on = |_| CopyNext::GoOn;
        device.copy(Memory::default(), &mut go_on).unwrap();
        let reads = reads(&fake);
        let blocks = SIZE.div_ceil(BLOCK as usize);
        assert!(
            reads[..blocks]
                .iter()
                .map(|(at, _)| *at)
                .eq((0..).step_by(BLOCK as usize).take(blocks))
        );
        assert!(
            reads[blocks..]
                .iter()
                .all(|(at, count)| *at < BLOCK && *count == 512)
        );
        assert_eq!(reads.len(), blocks + 128);
    }

    #[test]
    fn copies_can_end_early() {
        let (_, device) = fake(&[3]);
        assert_eq!(
            device
                .copy(Memory::default(), &mut |_| CopyNext::Cancel)
                .unwrap(),
            None
        );
        // In the second part, before the bad sector
        let file = Memory::default();
        let mut enough = |progress: CopyProgress| match progress.done > SIZE as u64 - BLOCK {
            true => CopyNext::Enough,
            false => CopyNext::GoOn,
        };
        let copied = device.copy(file.clone(), &mut enough).unwrap().unwrap();
        assert_eq!(copied.unreadable, from_ref(&(1..128)));
        let mut model = contents();
        model[512..BLOCK as usize].fill(0);
        assert!(all(&file) == model);
        // In the first part: what nobody has read is no zeros without a word.
        let copied = device.copy(Memory::default(), &mut |_| CopyNext::Enough);
        assert!(copied.is_err());
        let (_, device) = fake(&[]);
        let copied = device.copy(Memory::default(), &mut |_| CopyNext::Enough);
        let copied = copied.unwrap().unwrap();
        assert_eq!(copied.unreadable, from_ref(&(128..SIZE as u64 / 512)));
    }

    #[test]
    fn disks_that_vanish_or_give_nothing_are_errors() {
        let (fake_disk, device) = fake(&[]);
        let mut steps = 0;
        let mut pull = |_| {
            steps += 1;
            fake_disk.0.lock().unwrap().is_gone = steps == 2;
            CopyNext::GoOn
        };
        let Err(Error::Io(error)) = device.copy(Memory::default(), &mut pull) else {
            panic!("copied");
        };
        assert!(is_gone(&error));
        let every: Vec<_> = (0..SIZE as u64 / 512).collect();
        let (_, device) = fake(&every);
        assert!(
            device
                .copy(Memory::default(), &mut |_| CopyNext::GoOn)
                .is_err()
        );
        // Nor is anything overwritten.
        let (_, device) = fake(&[]);
        let used = Memory::new(vec![1; 512]);
        assert!(device.copy(used.clone(), &mut |_| CopyNext::GoOn).is_err());
        assert_eq!(*used.bytes(), [1; 512]);
    }
}
