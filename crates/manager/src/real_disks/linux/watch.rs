//! Notices that somebody pulls out the real disk of a machine, puts one in, or that
//! this computer mounts it.
//!
//! Nobody is asked before Linux mounts a disk. While the machine has it open, the kernel
//! refuses that by itself, because it was opened for one user alone. But while the
//! machine waits for its disk, the desktop can be faster.
//!
//! So this only looks, some times in a second, at files that the kernel has in memory.

use super::{Sys, number};
use crate::real_disks::{DiskEvent, Watching};
use std::{
    collections::BTreeSet,
    fmt, fs,
    path::Path,
    sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError},
    thread::{self, JoinHandle},
    time::Duration,
};

/// Between two looks. The process of the machine notices a disk that is gone by itself,
/// too, as soon as the guest reads from it.
const PAUSE: Duration = Duration::from_millis(200);

type Wake = Box<dyn Fn() + Send>;

/// One plugging-in of a disk
#[derive(Clone, Debug, PartialEq, Eq)]
struct Disk {
    name: String,
    /// `diskseq`, which no other one gets
    number: u64,
}

#[derive(Default)]
struct State {
    /// The disk of the machine. While the machine waits for it, the one that came
    disk: Option<Disk>,
    is_waiting: bool,
    /// In bytes
    size: u64,
    /// Those that were there at the last look. None of them has just come.
    known: BTreeSet<u64>,
    is_mounted: bool,
    /// What was mounted at the last look
    table: Vec<u8>,
    news: Vec<DiskEvent>,
    wake: Option<Wake>,
    is_over: bool,
}

impl State {
    fn add(&mut self, news: DiskEvent) {
        if self.news.last() != Some(&news) {
            self.news.push(news);
        }
        if let Some(wake) = &self.wake {
            wake();
        }
    }

    /// Whatever cannot be read now is seen the next time.
    fn look(&mut self, sys: &Sys) {
        let Ok(disks) = sys.disks_of_size(self.size) else {
            return;
        };
        if let Some(disk) = &self.disk
            && !disks.contains(disk)
        {
            self.disk = None;
            self.is_waiting = true;
            self.is_mounted = false;
            self.add(DiskEvent::Gone);
        }
        if self.is_waiting && self.disk.is_none() {
            let mut new = disks
                .iter()
                .filter(|disk| !self.known.contains(&disk.number));
            if let Some(disk) = new.next() {
                self.disk = Some(disk.clone());
                self.table.clear();
                self.add(DiskEvent::Came);
            }
        }
        self.known = disks.into_iter().map(|disk| disk.number).collect();
        self.look_at_mounts(sys);
    }

    fn look_at_mounts(&mut self, sys: &Sys) {
        let Some(disk) = &self.disk else {
            return;
        };
        let Ok(table) = fs::read(sys.root.join("proc/self/mountinfo")) else {
            return;
        };
        if table == self.table {
            return;
        }
        let Ok(places) = sys.places(&disk.name) else {
            return;
        };
        self.table = table;
        let is_mounted = !places.is_empty();
        if is_mounted != self.is_mounted {
            self.is_mounted = is_mounted;
            self.add(match is_mounted {
                true => DiskEvent::Mounted,
                false => DiskEvent::Unmounted,
            });
        }
    }
}

impl Sys {
    /// The real disks of this size, and only what is known without a doubt
    fn disks_of_size(&self, size: u64) -> Result<Vec<Disk>, String> {
        let mut disks = vec![];
        for folder in self.whole()? {
            // A card reader stays when its card goes, and has no size then.
            let is_right = !self.is_made_up(&folder)
                && number(&folder, "size").is_ok_and(|n| n.checked_mul(512) == Some(size));
            if let Ok(number) = number(&folder, "diskseq")
                && is_right
            {
                let name = super::last(&folder);
                disks.push(Disk { name, number });
            }
        }
        Ok(disks)
    }
}

type Shared = Arc<(Mutex<State>, Condvar)>;

/// Looks until it is dropped.
pub struct Watch {
    shared: Shared,
    sys: Arc<Sys>,
    looking: Option<JoinHandle<()>>,
}

impl fmt::Debug for Watch {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.debug_struct("Watch").finish_non_exhaustive()
    }
}

fn lock(shared: &Shared) -> MutexGuard<'_, State> {
    shared.0.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Watch {
    pub fn new(size: u64) -> Result<Self, String> {
        Self::with(Path::new("/"), size, PAUSE)
    }

    /// `root` has the folders `sys` and `proc`.
    pub fn with(root: &Path, size: u64, pause: Duration) -> Result<Self, String> {
        let sys = Arc::new(Sys::new(root)?);
        let known = sys.disks_of_size(size)?;
        let state = State {
            size,
            is_waiting: true,
            known: known.into_iter().map(|disk| disk.number).collect(),
            ..State::default()
        };
        let shared = Arc::new((Mutex::new(state), Condvar::new()));
        let (for_thread, its_sys) = (shared.clone(), sys.clone());
        let looking = thread::Builder::new()
            .name("real disk".into())
            .spawn(move || {
                let mut state = lock(&for_thread);
                while !state.is_over {
                    state.look(&its_sys);
                    let waited = for_thread.1.wait_timeout(state, pause);
                    state = waited.unwrap_or_else(PoisonError::into_inner).0;
                }
            });
        let looking = looking.map_err(|error| format!("cannot watch the disks: {error}"))?;
        Ok(Self {
            shared,
            sys,
            looking: Some(looking),
        })
    }
}

impl Watching for Watch {
    fn protect(&self, name: &str) {
        let mut state = lock(&self.shared);
        let folder = self.sys.block(name);
        // If it is gone already, a number that no disk has says so at the next look.
        let number = folder.and_then(|folder| number(&folder, "diskseq").ok());
        state.disk = Some(Disk {
            name: name.into(),
            number: number.unwrap_or(0),
        });
        state.is_waiting = false;
        state.is_mounted = false;
        state.table.clear();
    }

    fn wait(&self) {
        lock(&self.shared).is_waiting = true;
    }

    fn set_wake(&self, wake: Wake) {
        lock(&self.shared).wake = Some(wake);
    }

    fn take(&self) -> Vec<DiskEvent> {
        std::mem::take(&mut lock(&self.shared).news)
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        lock(&self.shared).is_over = true;
        self.shared.1.notify_all();
        if let Some(looking) = self.looking.take() {
            _ = looking.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{super::tests::Made, *};
    use std::{fs, sync::mpsc, time::Instant};

    const SIZE: u64 = 1 << 20;

    /// One look after the other, without a thread
    struct Looks<'a> {
        made: &'a Made,
        state: State,
    }

    impl Looks<'_> {
        fn news(&mut self) -> Vec<DiskEvent> {
            self.state.look(&Sys::new(&self.made.0).unwrap());
            std::mem::take(&mut self.state.news)
        }
    }

    fn looks(made: &Made) -> Looks<'_> {
        let state = State {
            size: SIZE,
            disk: Some(Disk {
                name: "sdb".into(),
                number: 7,
            }),
            // The inner disk and this one
            known: [1, 7].into(),
            ..State::default()
        };
        Looks { made, state }
    }

    #[test]
    fn a_disk_goes_and_comes() {
        let made = Made::new();
        let disk = made.usb('b');
        let mut looks = looks(&made);
        assert_eq!(looks.news(), []);
        made.pull_out('b');
        assert_eq!(looks.news(), [DiskEvent::Gone]);
        assert_eq!(looks.news(), []);
        // One of another size, and then one that has the right one and another name
        let other = made.usb('c');
        made.write(&format!("sys/devices/{other}/size"), "4096\n");
        made.write(&format!("sys/devices/{other}/diskseq"), "8\n");
        assert_eq!(looks.news(), []);
        let right = made.usb('d');
        made.write(&format!("sys/devices/{right}/diskseq"), "9\n");
        assert_eq!(looks.news(), [DiskEvent::Came]);
        assert_eq!(looks.news(), []);
        // It was a wrong one, and goes, too.
        made.pull_out('d');
        assert_eq!(looks.news(), [DiskEvent::Gone]);
        made.usb('b');
        made.write(&format!("sys/devices/{disk}/diskseq"), "10\n");
        assert_eq!(looks.news(), [DiskEvent::Came]);
    }

    /// Faster than this looks, and under the same name
    #[test]
    fn a_quick_change_is_seen() {
        let made = Made::new();
        let disk = made.usb('b');
        let mut looks = looks(&made);
        made.write(&format!("sys/devices/{disk}/diskseq"), "8\n");
        assert_eq!(looks.news(), [DiskEvent::Gone, DiskEvent::Came]);
        // The card goes, and the reader stays.
        made.write(&format!("sys/devices/{disk}/size"), "0\n");
        assert_eq!(looks.news(), [DiskEvent::Gone]);
    }

    /// Another disk of the size that was there all the time is not the one that comes.
    #[test]
    fn only_a_new_disk_comes() {
        let made = Made::new();
        made.usb('b');
        let other = made.usb('c');
        made.write(&format!("sys/devices/{other}/diskseq"), "5\n");
        let mut looks = looks(&made);
        assert_eq!(looks.news(), []);
        made.pull_out('b');
        assert_eq!(looks.news(), [DiskEvent::Gone]);
        assert_eq!(looks.news(), []);
    }

    #[test]
    fn a_mount_is_seen() {
        let made = Made::new();
        made.usb('b');
        made.usb('c');
        let mut looks = looks(&made);
        made.mounts(&[("8:33", "/media/me/x", "/dev/sdc1")]);
        assert_eq!(looks.news(), []);
        made.mounts(&[("8:17", "/media/me/x", "/dev/sdb1")]);
        assert_eq!(looks.news(), [DiskEvent::Mounted]);
        assert_eq!(looks.news(), []);
        made.mounts(&[]);
        assert_eq!(looks.news(), [DiskEvent::Unmounted]);
        // Nobody knows, so there is nothing to say.
        fs::remove_file(made.0.join("proc/self/mountinfo")).unwrap();
        assert_eq!(looks.news(), []);
    }

    #[test]
    fn it_looks_by_itself_and_ends() {
        let made = Made::new();
        made.usb('b');
        let watch = Watch::with(&made.0, SIZE, Duration::from_millis(1)).unwrap();
        let (sender, wake) = mpsc::channel();
        watch.set_wake(Box::new(move || _ = sender.send(())));
        watch.protect("sdb");
        made.pull_out('b');
        wake.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(watch.take(), [DiskEvent::Gone]);
        // It is already gone when it should be protected.
        watch.protect("sdb");
        wake.recv_timeout(Duration::from_secs(60)).unwrap();
        assert_eq!(watch.take(), [DiskEvent::Gone]);
        drop(watch);
        // Nobody calls any more.
        assert!(wake.recv().is_err());

        // Dropping does not wait for the next look.
        let watch = Watch::with(&made.0, SIZE, Duration::from_secs(600)).unwrap();
        let start = Instant::now();
        drop(watch);
        assert!(start.elapsed() < Duration::from_secs(60));
    }
}
