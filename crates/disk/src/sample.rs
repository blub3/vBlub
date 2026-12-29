//! Tells whether a real disk is still as it was, without reading all of it

use crate::{
    Device, Storage,
    device::{BLOCK, SECTOR, is_gone},
    look::{half, word},
};
use std::{collections::BTreeSet, io};

/// Pieces over the whole disk
const PIECES: u64 = 32;
const PIECE: u64 = 4096;
/// Of a map of partitions. More are only in damaged ones.
const MAX_PARTITIONS: u32 = 128;
/// The descriptions of HFS and HFS Plus volumes are there. They change each
/// time that a system uses the volume.
const VOLUME_HEADER: u64 = 1024;

impl Device {
    /// CRC-32 of pieces of the disk: some everywhere, and the start of each
    /// partition, where file systems note that somebody used them.
    ///
    /// Two samples that differ are of different contents. The same one only
    /// makes it likely that nothing changed.
    pub fn sample(&self) -> io::Result<u32> {
        let size = self.size()?;
        let mut pieces: BTreeSet<(u64, u64)> = (0..PIECES)
            .map(|n| {
                let at = u128::from(size.saturating_sub(PIECE)) * u128::from(n);
                let at = (at / u128::from(PIECES - 1)) as u64;
                (at - at % SECTOR, PIECE)
            })
            .collect();
        // Without a map, the volume starts with the disk.
        pieces.insert((0, BLOCK));
        for start in self.partitions()? {
            pieces.insert((start, BLOCK));
            pieces.extend(self.inner_volume(start)?.map(|at| (at, PIECE)));
        }
        let mut hash = crc32fast::Hasher::new();
        for (at, length) in pieces.into_iter().filter(|(at, _)| *at < size) {
            hash.update(&at.to_le_bytes());
            match self.piece(at, length.min(size - at))? {
                Some(data) => hash.update(&data),
                None => hash.update(b"bad"),
            }
        }
        Ok(hash.finalize())
    }

    /// None if it cannot be read. An error only if the disk is gone.
    fn piece(&self, at: u64, length: u64) -> io::Result<Option<Vec<u8>>> {
        let mut data = vec![0; length as usize];
        match self.read_at(at, &mut data) {
            Ok(()) => Ok(Some(data)),
            Err(error) if is_gone(&error) => Err(error),
            Err(_) => Ok(None),
        }
    }

    /// Where they start, from the maps of Apple, of today's computers and of old
    /// PCs. Nothing depends on whether a map is right.
    fn partitions(&self) -> io::Result<Vec<u64>> {
        let little = |data: &[u8], at: usize| {
            let bytes = data[at..at + 4].try_into().expect("four bytes");
            u64::from(u32::from_le_bytes(bytes))
        };
        let mut starts = vec![];
        let sector = |n: u64| self.piece(n * SECTOR, SECTOR);
        let Some(first) = sector(0)? else {
            return Ok(starts);
        };
        if first.ends_with(&[0x55, 0xaa]) {
            starts.extend((0..4).map(|n| little(&first, 446 + n * 16 + 8)));
        }
        let second = sector(1)?.unwrap_or_default();
        if second.starts_with(b"PM") {
            let count = word(&second, 4).min(MAX_PARTITIONS);
            for n in 1..=u64::from(count) {
                let entry = sector(n)?.filter(|entry| entry.starts_with(b"PM"));
                starts.extend(entry.map(|entry| u64::from(word(&entry, 8))));
            }
        } else if second.starts_with(b"EFI PART")
            && let Some(entries) = self.piece(2 * SECTOR, u64::from(MAX_PARTITIONS) * 128)?
        {
            let (entries, _) = entries.as_chunks::<128>();
            let start = |entry: &[u8; 128]| little(entry, 32) | little(entry, 36) << 32;
            starts.extend(entries.iter().map(start));
        }
        starts.retain(|start| *start != 0);
        // Numbers that cannot be right must not be too large to calculate with.
        let size = self.size()?;
        let starts = starts.into_iter().filter_map(|start| {
            let start = start.checked_mul(SECTOR)?;
            (start < size && start.checked_add(BLOCK).is_some()).then_some(start)
        });
        Ok(starts.collect())
    }

    /// Where the description of an HFS Plus volume is that lies inside of an HFS
    /// volume, as Mac OS 9 makes them
    fn inner_volume(&self, start: u64) -> io::Result<Option<u64>> {
        let header = self.piece(start + VOLUME_HEADER, SECTOR)?;
        let header = header.filter(|header| header.starts_with(b"BD"));
        Ok(header
            .filter(|header| &header[124..126] == b"H+")
            .map(|header| {
                let first = start + u64::from(half(&header, 28)) * SECTOR;
                let blocks = u64::from(half(&header, 126)) * u64::from(word(&header, 20));
                let at = first.saturating_add(blocks + VOLUME_HEADER);
                at - at % SECTOR
            }))
    }
}

#[cfg(test)]
mod tests {
    use crate::device::{Device, SECTOR, Sectors, tests::fake};
    use std::io;

    const SIZE: usize = 4 << 20;

    /// Changing one byte at each of these places has to be noticed.
    fn check(disk: &[u8], places: &[usize]) {
        let (fake, _) = fake(&[]);
        let sample = |bytes: Vec<u8>| {
            let size = bytes.len() as u64;
            fake.0.lock().unwrap().bytes = bytes;
            let device = Device::new(fake.clone(), size, SECTOR as u32).unwrap();
            device.sample().unwrap()
        };
        let before = sample(disk.to_vec());
        assert_eq!(sample(disk.to_vec()), before);
        for place in places {
            let mut changed = disk.to_vec();
            changed[*place] ^= 1;
            assert_ne!(sample(changed), before, "{place}");
        }
    }

    #[test]
    fn used_volumes_are_noticed() {
        let start = 777 * 512;
        let mut disk = vec![0; SIZE];
        check(&disk, &[0, 1024, SIZE - 1]);

        // Apple's map, and HFS Plus inside of HFS
        disk[..2].copy_from_slice(b"ER");
        disk[512..514].copy_from_slice(b"PM");
        disk[519] = 1;
        disk[520..524].copy_from_slice(&777u32.to_be_bytes());
        check(&disk, &[start + 1024 + 5]);
        disk[start + 1024..][..2].copy_from_slice(b"BD");
        disk[start + 1024 + 20..][..4].copy_from_slice(&4096u32.to_be_bytes());
        disk[start + 1024 + 29] = 9;
        disk[start + 1024 + 124..][..4].copy_from_slice(b"H+\0\x40");
        check(&disk, &[start + 9 * 512 + 0x40 * 4096 + 1024 + 100]);

        let mut disk = vec![0; SIZE];
        disk[510..512].copy_from_slice(&[0x55, 0xaa]);
        disk[446 + 8..][..4].copy_from_slice(&777u32.to_le_bytes());
        check(&disk, &[start + 1024]);

        let mut disk = vec![0; SIZE];
        disk[512..520].copy_from_slice(b"EFI PART");
        disk[1024 + 128 + 32..][..4].copy_from_slice(&777u32.to_le_bytes());
        check(&disk, &[start + 1024]);
    }

    /// Without a real file: 4 TB that are zero except for the map and one volume
    #[test]
    fn volumes_behind_2_tb_are_noticed() {
        const SIZE: u64 = 4 << 40;
        #[derive(Clone, Copy)]
        struct Large {
            /// Where the second volume starts
            second: u64,
            /// How often somebody used it
            uses: u8,
        }
        impl Sectors for Large {
            fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<usize> {
                data.fill(0);
                let mut put = |at: u64, bytes: &[u8]| {
                    for (at, byte) in (at..).zip(bytes) {
                        let here = at.checked_sub(position).map(|here| here as usize);
                        if let Some(place) = here.and_then(|here| data.get_mut(here)) {
                            *place = *byte;
                        }
                    }
                };
                put(512, b"EFI PART");
                put(1024 + 32, &409_640u64.to_le_bytes());
                put(1024 + 128 + 32, &(self.second / SECTOR).to_le_bytes());
                if self.second > 2 << 40 {
                    // Nobody can calculate with this one.
                    put(1024 + 256 + 32, &u64::MAX.to_le_bytes());
                }
                put(self.second.saturating_add(1024 + 70), &[self.uses]);
                Ok(data.len())
            }
        }
        let sample = |second, uses| {
            let device = Device::new(Large { second, uses }, SIZE, SECTOR as u32);
            device.unwrap().sample().unwrap()
        };
        for second in [1 << 40, (2 << 40) - 512, 2 << 40, (2 << 40) + 512, 3 << 40] {
            assert_eq!(sample(second, 1), sample(second, 1));
            assert_ne!(sample(second, 1), sample(second, 2), "{second}");
        }
        // The number from before that. Disks without such a volume keep theirs, so their
        // saved machines still open.
        assert_eq!(sample(1 << 40, 1), 4_084_028_740);
    }

    #[test]
    fn bad_sectors_and_wrong_maps_do_no_harm() {
        let (_, device) = fake(&[0, 1, 20]);
        assert_eq!(device.sample().unwrap(), device.sample().unwrap());
        let mut disk = vec![0xff; 100 << 10];
        disk[512..514].copy_from_slice(b"PM");
        disk[1024..1026].copy_from_slice(b"PM");
        check(&disk, &[]);
        let (fake, device) = fake(&[]);
        fake.0.lock().unwrap().is_gone = true;
        assert!(device.sample().is_err());
    }
}
