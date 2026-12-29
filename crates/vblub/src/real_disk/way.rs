//! The way to a real disk that somebody can pull out while the machine runs.
//!
//! The guest never hears of that: whoever reads then waits, on the thread of the
//! drive, until the disk is back or somebody goes on without it. For the guest, the
//! drive is only busy, and the machine is paused meanwhile.

use std::{
    io,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
};
use vblub_disk::{Device, Sectors, is_gone};

type Disk = Arc<dyn Sectors + Sync>;

/// All clones are the same way.
#[derive(Clone)]
pub struct Way(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// In bytes
    size: u64,
    /// What has to be on a disk that comes back
    sample: u32,
    /// Whoever reads may wait. Otherwise there is no thread for each drive, and the whole
    /// machine would.
    waits: bool,
    /// If its start was unreadable from the beginning, that says nothing.
    starts_well: bool,
}

struct State {
    disk: Disk,
    /// Counts the disks, so that an error of an old one does not blame the new one
    number: u64,
    is_missing: bool,
    /// Somebody goes on without it.
    is_given_up: bool,
    /// Nobody may wait now, for example because the machine ends.
    is_hurried: bool,
}

impl Way {
    /// The sample is taken at once.
    pub fn new(disk: impl Sectors + Sync + 'static, size: u64, waits: bool) -> io::Result<Self> {
        let disk: Disk = Arc::new(disk);
        let sample = sample(&disk, size)?;
        let starts_well = can_read_start(&disk);
        let state = State {
            disk,
            number: 0,
            is_missing: false,
            is_given_up: false,
            is_hurried: false,
        };
        Ok(Self(Arc::new(Shared {
            state: Mutex::new(state),
            changed: Condvar::new(),
            size,
            sample,
            waits,
            starts_well,
        })))
    }

    pub fn sample(&self) -> u32 {
        self.0.sample
    }

    /// Whether the machine must stand still
    pub fn is_missing(&self) -> bool {
        self.0.state().is_missing
    }

    /// The disk is there again. Whoever waits reads from this one.
    pub fn put_back(&self, disk: impl Sectors + Sync + 'static) -> io::Result<()> {
        let disk: Disk = Arc::new(disk);
        if sample(&disk, self.0.size)? != self.0.sample {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "it has other contents than before",
            ));
        }
        let mut state = self.0.state();
        state.disk = disk;
        state.number += 1;
        state.is_missing = false;
        drop(state);
        self.0.changed.notify_all();
        Ok(())
    }

    /// From now on, every access fails.
    pub fn give_up(&self) {
        let mut state = self.0.state();
        state.is_given_up = true;
        state.is_missing = false;
        drop(state);
        self.0.changed.notify_all();
    }

    /// Whether nobody may wait for the disk. An access that would wait fails then.
    pub fn hurry(&self, is_hurried: bool) {
        self.0.state().is_hurried = is_hurried;
        self.0.changed.notify_all();
    }
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Without `Way`, so nobody waits
fn sample(disk: &Disk, size: u64) -> io::Result<u32> {
    Device::new(Plain(disk.clone()), size, 512)?.sample()
}

struct Plain(Disk);

impl Sectors for Plain {
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<usize> {
        self.0.read_at(position, data)
    }
}

fn can_read_start(disk: &Disk) -> bool {
    disk.read_at(0, &mut [0; 512]).is_ok_and(|count| count > 0)
}

impl Sectors for Way {
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<usize> {
        let shared = &*self.0;
        loop {
            let mut state = shared.state();
            while state.is_missing && !state.is_hurried {
                let changed = shared.changed.wait(state);
                state = changed.unwrap_or_else(PoisonError::into_inner);
            }
            if state.is_given_up || state.is_missing {
                return Err(io::Error::new(
                    io::ErrorKind::NotConnected,
                    "the real disk is not there any more",
                ));
            }
            let (disk, number) = (state.disk.clone(), state.number);
            // Reading can take long, and the others have to see the state.
            drop(state);
            let error = match disk.read_at(position, data) {
                Err(error) if error.kind() != io::ErrorKind::Interrupted => error,
                // Nobody reads behind the end, so there should be something.
                Ok(0) if !data.is_empty() => io::ErrorKind::UnexpectedEof.into(),
                result => return result,
            };
            // Some adapters only say that they cannot read. One that cannot even
            // read the first sector any more has lost its disk.
            if !shared.waits || !is_gone(&error) && (!shared.starts_well || can_read_start(&disk)) {
                return Err(error);
            }
            let mut state = shared.state();
            state.is_missing |= state.number == number && !state.is_given_up;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{Read, Seek, SeekFrom},
        sync::mpsc,
        thread,
        time::Duration,
    };
    use vblub_disk::{Access, Raw};

    const SIZE: usize = 1 << 20;
    /// So long, somebody who waits must not come back.
    const MOMENT: Duration = Duration::from_millis(30);

    /// A disk that can vanish
    #[derive(Clone)]
    struct Fake(Arc<Mutex<(Vec<u8>, Option<i32>)>>);

    impl Fake {
        fn new(byte: u8) -> Self {
            Self(Arc::new(Mutex::new((vec![byte; SIZE], None))))
        }

        fn fail_with(&self, code: Option<i32>) {
            self.0.lock().unwrap().1 = code;
        }
    }

    impl Sectors for Fake {
        fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<usize> {
            let (bytes, error) = &*self.0.lock().unwrap();
            if let Some(code) = error {
                return Err(io::Error::from_raw_os_error(*code));
            }
            let start = position as usize;
            data.copy_from_slice(&bytes[start..start + data.len()]);
            Ok(data.len())
        }
    }

    /// Reads on another thread, as a drive does.
    fn read(way: &Way) -> mpsc::Receiver<io::Result<Vec<u8>>> {
        let (sender, receiver) = mpsc::channel();
        let way = way.clone();
        thread::spawn(move || {
            let device = Device::new(way, SIZE as u64, 512).unwrap();
            let mut disk = Raw::open(device, Access::Read).unwrap();
            let mut data = vec![0; 5000];
            disk.seek(SeekFrom::Start(300_000)).unwrap();
            _ = sender.send(disk.read_exact(&mut data).map(|()| data));
        });
        receiver
    }

    /// What the system says about a disk that is gone, and about one that cannot be read
    #[cfg(unix)]
    const ERRORS: [i32; 2] = [6, 5];
    #[cfg(windows)]
    const ERRORS: [i32; 2] = [1167, 23];

    #[test]
    fn whoever_reads_waits_for_the_disk() {
        for error in ERRORS {
            let disk = Fake::new(7);
            let way = Way::new(disk.clone(), SIZE as u64, true).unwrap();
            let patience = Duration::from_secs(60);
            assert_eq!(
                read(&way).recv_timeout(patience).unwrap().unwrap(),
                [7; 5000]
            );
            assert!(!way.is_missing());

            disk.fail_with(Some(error));
            let waiting = read(&way);
            assert!(waiting.recv_timeout(MOMENT).is_err());
            while !way.is_missing() {
                thread::sleep(Duration::from_millis(1));
            }
            // Neither another disk nor one that cannot be read
            for wrong in [Fake::new(8), disk] {
                assert!(way.put_back(wrong).is_err());
                assert!(way.is_missing() && waiting.recv_timeout(MOMENT).is_err());
            }
            way.put_back(Fake::new(7)).unwrap();
            assert_eq!(waiting.recv_timeout(patience).unwrap().unwrap(), [7; 5000]);
            assert!(!way.is_missing());
        }
    }

    #[test]
    fn nobody_waits_for_ever() {
        for gives_up in [true, false] {
            let disk = Fake::new(7);
            let way = Way::new(disk.clone(), SIZE as u64, true).unwrap();
            disk.fail_with(Some(ERRORS[0]));
            let waiting = read(&way);
            assert!(waiting.recv_timeout(MOMENT).is_err());
            if gives_up {
                way.give_up();
            } else {
                way.hurry(true);
            }
            assert!(waiting.recv().unwrap().is_err());
            assert!(read(&way).recv().unwrap().is_err());
            assert_eq!(way.is_missing(), !gives_up);
        }
    }

    /// A bad sector is one for the guest.
    #[test]
    fn a_disk_that_was_always_bad_is_not_missing() {
        let disk = Fake::new(7);
        disk.fail_with(Some(ERRORS[1]));
        let way = Way::new(disk, SIZE as u64, true).unwrap();
        assert!(read(&way).recv().unwrap().is_err());
        assert!(!way.is_missing());
    }
}
