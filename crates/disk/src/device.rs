use crate::{Error, Result, Storage, position::clip};
use std::{
    collections::BTreeMap,
    fs::File,
    io,
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

/// The sectors of the disks that old Macs know. Others would not fit to what
/// the guest's drive has, and Apple's partition map counts in them.
pub(crate) const SECTOR: u64 = 512;
/// So much is read at once.
pub(crate) const BLOCK: u64 = 64 << 10;
/// A bad sector can take many seconds, and guests try each several times.
const REMEMBERED: Duration = Duration::from_secs(60);
/// A disk that has more is lost anyway.
const MAX_BAD: usize = 4096;

/// Clusters for a layer over a [`Device`]. The first write to a cluster reads
/// the rest of it, so a bad sector makes a whole cluster unwritable.
pub const DEVICE_CLUSTER_BITS: u32 = 12;

/// Where the sectors of a real disk are read
pub trait Sectors: Send {
    /// Both position and length are whole sectors. Returns how many bytes were
    /// read, and zero only at the end.
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<usize>;
}

impl Sectors for File {
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<usize> {
        crate::storage::read_some(self, position, data)
    }
}

/// A real disk of this computer. It is only read: whatever changes has to go
/// into a layer over it.
///
/// Other than a file, it does not tell its size, is only read in whole sectors,
/// and may have some that cannot be read. Those are errors, never zeros.
pub struct Device {
    sectors: Box<dyn Sectors>,
    size: u64,
    known: Mutex<Known>,
    remembered: Duration,
}

#[derive(Default)]
struct Known {
    /// The position of the last block, and what is there
    block: Option<(u64, Vec<u8>)>,
    /// Positions of bad sectors, and when that was found
    bad: BTreeMap<u64, Instant>,
    /// Those of blocks that cannot be read at once
    damaged: BTreeMap<u64, Instant>,
}

impl Device {
    /// The size in bytes and that of a sector are those that the system tells
    /// about the opened disk.
    pub fn new(sectors: impl Sectors + 'static, size: u64, sector: u32) -> Result<Self> {
        if u64::from(sector) != SECTOR {
            return Err(Error::Unsupported("sectors that do not have 512 bytes"));
        }
        if size == 0 || !size.is_multiple_of(SECTOR) {
            return Err(Error::Unsupported("a disk without whole sectors"));
        }
        Ok(Self {
            sectors: Box::new(sectors),
            size,
            known: Mutex::default(),
            remembered: REMEMBERED,
        })
    }

    /// Fills `data`, which is inside of the disk, or fails.
    pub(crate) fn read_sectors(&self, mut position: u64, mut data: &mut [u8]) -> io::Result<()> {
        while !data.is_empty() {
            match self.sectors.read_at(position, data) {
                // The disk ends too early. Zeros would look like its contents.
                Ok(0) => return Err(io::ErrorKind::UnexpectedEof.into()),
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

    /// Reads bytes of a single block.
    fn read_part(&self, known: &mut Known, position: u64, data: &mut [u8]) -> io::Result<()> {
        let start = position - position % BLOCK;
        let within = (position - start) as usize;
        let part = within..within + data.len();
        if let Some((at, block)) = &known.block
            && *at == start
        {
            data.copy_from_slice(&block[part]);
            return Ok(());
        }
        for times in [&mut known.bad, &mut known.damaged] {
            times.retain(|_, since| since.elapsed() < self.remembered);
        }
        let mut block = vec![0; clip(start, self.size, BLOCK as usize)];
        // Otherwise each request nearby would try the bad sector again.
        if !known.damaged.contains_key(&start) {
            match self.read_sectors(start, &mut block) {
                Ok(()) => {
                    data.copy_from_slice(&block[part]);
                    known.block = Some((start, block));
                    return Ok(());
                }
                Err(error) if is_gone(&error) => return Err(error),
                Err(_) => note(&mut known.damaged, start),
            }
        }
        // Only the sectors that are wanted, so that the others stay readable
        let first = position - position % SECTOR;
        let end = (position + data.len() as u64).next_multiple_of(SECTOR);
        for at in (first..end).step_by(SECTOR as usize) {
            if known.bad.contains_key(&at) {
                return Err(io::Error::other("this sector could not be read before"));
            }
            let here = (at - start) as usize;
            let result = self.read_sectors(at, &mut block[here..here + SECTOR as usize]);
            if let Err(error) = result {
                if !is_gone(&error) {
                    note(&mut known.bad, at);
                }
                return Err(error);
            }
        }
        data.copy_from_slice(&block[part]);
        Ok(())
    }
}

fn note(times: &mut BTreeMap<u64, Instant>, position: u64) {
    if times.len() < MAX_BAD {
        times.insert(position, Instant::now());
    }
}

/// Whether the whole disk is missing, for example because somebody pulled it out
pub fn is_gone(error: &io::Error) -> bool {
    // ENXIO and ENODEV, which have the same numbers on macOS and Linux
    #[cfg(unix)]
    const GONE: &[i32] = &[6, 19];
    // Not ready, no longer available, no such device, not connected
    #[cfg(windows)]
    const GONE: &[i32] = &[21, 55, 433, 1167];
    error
        .raw_os_error()
        .is_some_and(|code| GONE.contains(&code))
}

impl Storage for Device {
    fn read_at(&self, mut position: u64, data: &mut [u8]) -> io::Result<()> {
        let inside = clip(position, self.size, data.len());
        let (mut data, behind) = data.split_at_mut(inside);
        behind.fill(0);
        let mut known = self.known.lock().unwrap_or_else(PoisonError::into_inner);
        while !data.is_empty() {
            let left = (BLOCK - position % BLOCK) as usize;
            let (part, rest) = data.split_at_mut(left.min(data.len()));
            self.read_part(&mut known, position, part)?;
            position += part.len() as u64;
            data = rest;
        }
        Ok(())
    }

    fn write_at(&self, _: u64, _: &[u8]) -> io::Result<()> {
        Err(Error::ReadOnly.into())
    }

    fn size(&self) -> io::Result<u64> {
        Ok(self.size)
    }

    fn set_size(&self, _: u64) -> io::Result<()> {
        Err(Error::ReadOnly.into())
    }

    fn sync(&self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::{Access, BaseFormat, BaseName, Memory, Qcow2, Raw};
    use std::{
        io::{Read, Seek, SeekFrom, Write},
        sync::Arc,
    };

    /// A made-up disk that is as strict as a real one
    #[derive(Clone, Default)]
    pub struct Fake(pub Arc<Mutex<Disk>>);

    #[derive(Default)]
    pub struct Disk {
        pub bytes: Vec<u8>,
        /// Numbers of sectors
        pub bad: Vec<u64>,
        pub is_gone: bool,
        /// At most so many bytes at once
        limit: usize,
        /// Position and length
        pub reads: Vec<(u64, usize)>,
    }

    impl Sectors for Fake {
        fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<usize> {
            let mut disk = self.0.lock().unwrap();
            let sector = SECTOR as usize;
            assert!(position.is_multiple_of(SECTOR) && data.len().is_multiple_of(sector));
            disk.reads.push((position, data.len()));
            if disk.is_gone {
                return Err(io::Error::from_raw_os_error(if cfg!(windows) {
                    1167
                } else {
                    6
                }));
            }
            let sectors = position / SECTOR..(position + data.len() as u64) / SECTOR;
            if disk.bad.iter().any(|bad| sectors.contains(bad)) {
                return Err(io::Error::from_raw_os_error(if cfg!(windows) {
                    23
                } else {
                    5
                }));
            }
            let rest = disk.bytes.get(position as usize..).unwrap_or(&[]);
            let count = rest.len().min(data.len()).min(disk.limit);
            data[..count].copy_from_slice(&rest[..count]);
            Ok(count)
        }
    }

    pub const SIZE: usize = 5 * BLOCK as usize / 2 + 512;

    pub fn contents() -> Vec<u8> {
        (0..SIZE)
            .map(|n| (n / 512 * 7 + n % 251) as u8 | 1)
            .collect()
    }

    pub fn fake(bad: &[u64]) -> (Fake, Device) {
        let fake = Fake::default();
        {
            let mut disk = fake.0.lock().unwrap();
            disk.bytes = contents();
            disk.bad = bad.to_vec();
            disk.limit = usize::MAX;
        }
        let device = Device::new(fake.clone(), SIZE as u64, 512).unwrap();
        (fake, device)
    }

    fn read(device: &Device, position: usize, count: usize) -> io::Result<Vec<u8>> {
        let mut data = vec![0xee; count];
        Storage::read_at(device, position as u64, &mut data).map(|()| data)
    }

    #[test]
    fn any_bytes_are_read_through_whole_sectors() {
        let (fake, device) = fake(&[]);
        let model = contents();
        for limit in [usize::MAX, 1024] {
            fake.0.lock().unwrap().limit = limit;
            for position in (0..SIZE).step_by(4099) {
                for count in [1, 511, 512, 4096, 100_000] {
                    let end = SIZE.min(position + count);
                    let mut expected = model[position..end].to_vec();
                    expected.resize(count, 0);
                    assert!(read(&device, position, count).unwrap() == expected);
                }
            }
        }
        let mut raw = Raw::open(device, Access::Read).unwrap();
        assert_eq!(raw.seek(SeekFrom::End(0)).unwrap(), SIZE as u64);
        raw.rewind().unwrap();
        let mut all = vec![];
        raw.read_to_end(&mut all).unwrap();
        assert!(all == model);
    }

    #[test]
    fn neighbours_come_from_one_read() {
        let (fake, device) = fake(&[]);
        for position in (0..BLOCK as usize).step_by(4096) {
            read(&device, position, 4096).unwrap();
        }
        assert_eq!(fake.0.lock().unwrap().reads, [(0, BLOCK as usize)]);
    }

    #[test]
    fn only_bad_sectors_fail() {
        let (fake, device) = fake(&[9, 200]);
        let model = contents();
        for sector in 0..SIZE / 512 {
            let result = read(&device, sector * 512, 512);
            match sector {
                9 | 200 => assert!(result.is_err()),
                _ => assert!(result.unwrap() == model[sector * 512..][..512], "{sector}"),
            }
        }
        // All or nothing, and a part of the sector is as bad as the whole.
        assert!(read(&device, 0, 9 * 512).is_ok());
        assert!(read(&device, 0, 9 * 512 + 1).is_err());
        assert!(read(&device, 10 * 512 - 1, 600).is_err());

        // Nobody waits for the same bad sector twice within the time.
        let mut disk = fake.0.lock().unwrap();
        let tried = |sector: u64| {
            let touches = |(at, count): &&(u64, usize)| {
                (*at..at + *count as u64).contains(&(sector * SECTOR))
            };
            disk.reads.iter().filter(touches).count()
        };
        assert_eq!((tried(9), tried(200)), (2, 2));
        // It may have been the cable.
        disk.bad.clear();
        drop(disk);
        assert!(read(&device, 9 * 512, 512).is_err());
        let device = Device {
            remembered: Duration::ZERO,
            ..device
        };
        assert!(read(&device, 9 * 512, 512).unwrap() == model[9 * 512..][..512]);
    }

    #[test]
    fn missing_disks_are_no_bad_sectors() {
        let (fake, device) = fake(&[]);
        fake.0.lock().unwrap().is_gone = true;
        assert!(is_gone(&read(&device, 0, 4096).unwrap_err()));
        assert_eq!(fake.0.lock().unwrap().reads.len(), 1);
        // The same one is back.
        fake.0.lock().unwrap().is_gone = false;
        assert!(read(&device, 0, 4096).unwrap() == contents()[..4096]);
    }

    #[test]
    fn disks_that_end_early_do_not_look_empty() {
        let (fake, device) = fake(&[]);
        fake.0.lock().unwrap().bytes.truncate(1024);
        assert!(read(&device, 0, 1024).is_ok());
        let error = read(&device, 0, 1536).unwrap_err();
        assert!(!is_gone(&error));
    }

    #[test]
    fn nothing_is_written() {
        let (_, device) = fake(&[]);
        let kind = |result: io::Result<()>| result.unwrap_err().kind();
        let denied = io::ErrorKind::PermissionDenied;
        assert_eq!(kind(device.write_at(0, &[1])), denied);
        assert_eq!(kind(device.set_size(0)), denied);
        assert!(device.sync().is_ok());
    }

    #[test]
    fn strange_disks_are_refused() {
        for (size, sector) in [(1 << 20, 4096), (1 << 20, 0), (0, 512), (1000, 512)] {
            let device = Device::new(Fake::default(), size, sector);
            assert!(matches!(device, Err(Error::Unsupported(_))), "{size}");
        }
    }

    #[test]
    fn layers_lose_one_cluster_for_a_bad_sector() {
        let (_, device) = fake(&[20]);
        let base = Raw::open(device, Access::Read).unwrap();
        let name = BaseName::new("a real disk", BaseFormat::Raw);
        let file = Memory::default();
        let mut layer =
            Qcow2::create_linked(file, &name, Box::new(base), DEVICE_CLUSTER_BITS).unwrap();
        let mut model = contents();
        let mut failed = vec![];
        for sector in 0..SIZE / 512 {
            layer.seek(SeekFrom::Start(sector as u64 * 512)).unwrap();
            match layer.write_all(&[2; 512]) {
                Ok(()) => model[sector * 512..][..512].fill(2),
                Err(_) => failed.push(sector),
            }
        }
        assert_eq!(failed, (16..24).collect::<Vec<_>>());
        // Whoever writes the whole cluster does not need the bad one.
        let mut check = |layer: &mut Qcow2, skip: Option<usize>| {
            for sector in (0..SIZE / 512).filter(|sector| Some(*sector) != skip) {
                let mut data = [0; 512];
                layer.seek(SeekFrom::Start(sector as u64 * 512)).unwrap();
                layer.read_exact(&mut data).unwrap();
                assert!(data == model[sector * 512..][..512], "{sector}");
            }
            model[16 * 512..24 * 512].fill(3);
        };
        check(&mut layer, Some(20));
        layer.seek(SeekFrom::Start(20 * 512)).unwrap();
        assert!(layer.read_exact(&mut [0; 512]).is_err());
        layer.seek(SeekFrom::Start(16 * 512)).unwrap();
        layer.write_all(&[3; 4096]).unwrap();
        check(&mut layer, None);
        assert_eq!(layer.check().unwrap().leaked, 0);
    }
}
