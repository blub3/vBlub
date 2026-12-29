//! Images whose volume is full. The guest never hears of that: the thread of the
//! drive waits until there is room again, and the machine is paused meanwhile. For the
//! guest, the drive is only busy.
//!
//! This is between an image and its file, where every write has a fixed place. So the
//! one that failed is simply done again, and an image that grows never sees that it
//! was interrupted between two of its writes.

use std::{
    fs::File,
    io,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
};
use vblub_disk::Storage;

/// For all images of a machine. All clones are the same.
#[derive(Clone)]
pub struct Room(Arc<Shared>);

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    /// Whoever writes may wait: each drive has its own thread, and somebody can let the
    /// machine go on.
    waits: bool,
}

#[derive(Default)]
struct State {
    /// What a person has to know, for each write that waits
    problems: Vec<String>,
    /// Counts how often all of them were told to try again
    tries: u64,
    /// Nobody may wait now, for example because the machine ends.
    is_hurried: bool,
}

/// A file that waits for room. `name` is for the person.
pub struct Patient<T> {
    file: T,
    name: String,
    room: Room,
}

/// Only what a person can repair. Everything else is an error for the guest, as from a
/// drive that is broken.
fn problem(name: &str, error: &io::Error) -> Option<String> {
    let help = match error.kind() {
        io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => {
            "Make room on its volume, then let the machine go on: nothing is lost."
        }
        io::ErrorKind::FileTooLarge => {
            "The file has the greatest size that its volume allows; with FAT, that is 4 GB. More \
             room alone does not help: switch the machine off, and move it to a volume with \
             another format."
        }
        _ => return None,
    };
    Some(format!("{name} cannot be written: {error}. {help}"))
}

impl Room {
    pub fn new(waits: bool) -> Self {
        Self(Arc::new(Shared {
            state: Mutex::default(),
            changed: Condvar::new(),
            waits,
        }))
    }

    pub fn watch(&self, file: File, name: &str) -> Patient<File> {
        Patient {
            file,
            name: name.into(),
            room: self.clone(),
        }
    }

    /// Why the machine must stand still, if it must
    pub fn problem(&self) -> Option<String> {
        self.state().problems.first().cloned()
    }

    /// Everything that waits is written again. If it still fails, there is a problem
    /// again.
    pub fn try_again(&self) {
        let mut state = self.state();
        state.problems.clear();
        state.tries += 1;
        state.is_hurried = false;
        drop(state);
        self.0.changed.notify_all();
    }

    /// Nobody waits any more. What cannot be written, even now, is an error for the
    /// guest.
    pub fn hurry(&self) {
        let mut state = self.state();
        state.problems.clear();
        state.is_hurried = true;
        drop(state);
        self.0.changed.notify_all();
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self, name: &str, write: impl Fn() -> io::Result<()>) -> io::Result<()> {
        // What is hurried gets one more try.
        let mut is_last = false;
        loop {
            // Before writing, which can take long: a new try may be wanted meanwhile.
            let tries = self.state().tries;
            let Err(error) = write() else {
                return Ok(());
            };
            let problem = problem(name, &error).filter(|_| self.0.waits && !is_last);
            let Some(problem) = problem else {
                return Err(error);
            };
            let mut state = self.state();
            if state.tries == tries && !state.is_hurried {
                state.problems.push(problem);
            }
            while state.tries == tries && !state.is_hurried {
                let changed = self.0.changed.wait(state);
                state = changed.unwrap_or_else(PoisonError::into_inner);
            }
            is_last = state.is_hurried;
        }
    }
}

impl<T: Storage> Storage for Patient<T> {
    fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<()> {
        self.file.read_at(position, data)
    }

    fn write_at(&self, position: u64, data: &[u8]) -> io::Result<()> {
        let write = || self.file.write_at(position, data);
        self.room.write(&self.name, write)
    }

    fn size(&self) -> io::Result<u64> {
        self.file.size()
    }

    fn set_size(&self, size: u64) -> io::Result<()> {
        let write = || self.file.set_size(size);
        self.room.write(&self.name, write)
    }

    /// Never again if it fails: some systems forget the error, and the data with it.
    fn sync(&self) -> io::Result<()> {
        self.file.sync()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{ErrorKind, Read, Seek, SeekFrom, Write},
        sync::{
            atomic::{AtomicU64, Ordering},
            mpsc,
        },
        thread,
        time::{Duration, Instant},
    };
    use vblub_disk::{Access, Memory, Qcow2};

    const PATIENCE: Duration = Duration::from_secs(60);
    /// So long, somebody who waits must not come back.
    const MOMENT: Duration = Duration::from_millis(30);

    /// A volume that takes only so many writes until there is more room. One that fails
    /// leaves half of its data, as files do.
    #[derive(Clone)]
    struct Volume {
        file: Memory,
        left: Arc<AtomicU64>,
        error: ErrorKind,
    }

    impl Storage for Volume {
        fn read_at(&self, position: u64, data: &mut [u8]) -> io::Result<()> {
            self.file.read_at(position, data)
        }

        fn write_at(&self, position: u64, data: &[u8]) -> io::Result<()> {
            let less = |left: u64| left.checked_sub(1);
            let old = self
                .left
                .try_update(Ordering::Relaxed, Ordering::Relaxed, less);
            if old.is_err() {
                self.file.write_at(position, &data[..data.len() / 2])?;
                return Err(self.error.into());
            }
            self.file.write_at(position, data)
        }

        fn size(&self) -> io::Result<u64> {
            self.file.size()
        }

        fn set_size(&self, size: u64) -> io::Result<()> {
            self.file.set_size(size)
        }

        fn sync(&self) -> io::Result<()> {
            self.file.sync()
        }
    }

    fn volume(error: ErrorKind) -> Volume {
        Volume {
            file: Memory::default(),
            left: Arc::new(AtomicU64::new(u64::MAX)),
            error,
        }
    }

    fn watched(room: &Room, volume: &Volume) -> Patient<Volume> {
        Patient {
            file: volume.clone(),
            name: "the image".into(),
            room: room.clone(),
        }
    }

    fn wait_for_problem(room: &Room) -> String {
        let start = Instant::now();
        loop {
            if let Some(problem) = room.problem() {
                return problem;
            }
            assert!(start.elapsed() < PATIENCE, "nobody waits for room");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Whichever of its writes fails, the growing image goes on as if nothing was.
    #[test]
    fn growing_images_go_on_after_every_write() {
        const SIZE: u64 = 1 << 20;
        // Small clusters, so that all kinds of tables are written
        const CLUSTER_BITS: u32 = 9;
        let room = Room::new(true);
        let volume = volume(ErrorKind::StorageFull);
        let created = Qcow2::create(volume.clone(), SIZE, CLUSTER_BITS);
        created.unwrap().flush().unwrap();
        volume.left.store(0, Ordering::Relaxed);
        let image = Qcow2::open(watched(&room, &volume), Access::Write).unwrap();
        let mut image = image.without_base().unwrap();

        // Also twice at the same place
        let parts = (0..60).map(|n| (n * 37 % 50 * 17_000 + 100, vec![n as u8 + 1; 3000]));
        let parts: Vec<(u64, Vec<u8>)> = parts.collect();
        let mut expected = vec![0; SIZE as usize];
        for (position, data) in &parts {
            expected[*position as usize..][..data.len()].copy_from_slice(data);
        }
        let writer = thread::spawn(move || {
            for (position, data) in parts {
                image.seek(SeekFrom::Start(position)).unwrap();
                image.write_all(&data).unwrap();
            }
            image.flush().unwrap();
        });
        let mut pauses = 0;
        while !writer.is_finished() {
            if room.problem().is_some() {
                pauses += 1;
                volume.left.store(1, Ordering::Relaxed);
                room.try_again();
            }
            thread::yield_now();
        }
        writer.join().unwrap();
        assert!(pauses > 200, "only {pauses} pauses");

        let image = Qcow2::open(volume.file, Access::Read).unwrap();
        let mut image = image.without_base().unwrap();
        let findings = image.check().unwrap();
        assert!(findings.is_sound() && findings.leaked == 0, "{findings:?}");
        let mut seen = vec![];
        image.read_to_end(&mut seen).unwrap();
        assert!(seen == expected);
    }

    #[test]
    fn whoever_writes_waits_for_room() {
        for (error, help) in [
            (ErrorKind::StorageFull, "Make room"),
            (ErrorKind::QuotaExceeded, "Make room"),
            (ErrorKind::FileTooLarge, "does not help"),
        ] {
            let room = Room::new(true);
            let volume = volume(error);
            volume.left.store(0, Ordering::Relaxed);
            let write = || {
                let file = watched(&room, &volume);
                let (sender, receiver) = mpsc::channel();
                thread::spawn(move || _ = sender.send(file.write_at(5, b"text")));
                receiver
            };
            let waiting = write();
            let text = wait_for_problem(&room);
            assert!(
                text.starts_with("the image ") && text.contains(help),
                "{text}"
            );
            // Still no room
            room.try_again();
            wait_for_problem(&room);
            assert!(waiting.recv_timeout(MOMENT).is_err());
            volume.left.store(1, Ordering::Relaxed);
            room.try_again();
            waiting.recv_timeout(PATIENCE).unwrap().unwrap();
            assert_eq!(volume.file.bytes()[5..], *b"text");
            assert_eq!(room.problem(), None);

            // At the end, nobody waits, but there is one more try.
            for has_room in [false, true] {
                let waiting = write();
                wait_for_problem(&room);
                volume.left.store(has_room.into(), Ordering::Relaxed);
                room.hurry();
                let result = waiting.recv_timeout(PATIENCE).unwrap();
                assert_eq!(result.is_ok(), has_room);
                let result = write().recv_timeout(PATIENCE).unwrap();
                assert_eq!(result.unwrap_err().kind(), error);
                room.try_again();
            }
        }
    }

    #[test]
    fn other_errors_are_for_the_guest() {
        for (waits, error) in [
            (true, ErrorKind::PermissionDenied),
            (true, ErrorKind::Other),
            (false, ErrorKind::StorageFull),
        ] {
            let room = Room::new(waits);
            let volume = volume(error);
            volume.left.store(0, Ordering::Relaxed);
            let result = watched(&room, &volume).write_at(0, b"text");
            assert_eq!(result.unwrap_err().kind(), error);
            assert_eq!(room.problem(), None);
        }
    }
}
