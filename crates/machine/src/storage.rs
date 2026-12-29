//! Where the contents of a disk or a disc are read and written: at once, or on a
//! thread of its own while the machine goes on.

use crate::{ata::Image, disk_wait::ThreadState, meeting::Meeting};
use std::{
    io::{self, SeekFrom},
    mem,
    sync::{
        Arc, Condvar, Mutex, OnceLock, PoisonError,
        atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

/// What the host has in memory comes faster than this. A guest that is told that
/// the drive is busy notices the end only up to a millisecond later.
const SHORT: Duration = Duration::from_micros(100);

/// A drive takes no command while more jobs than this are left that nobody wants.
/// Otherwise a guest that resets it again and again could fill the memory.
const MAX_UNWANTED: usize = 1;

/// Tells the machine that a drive has finished something.
#[derive(Default)]
pub struct Finished {
    is_set: AtomicBool,
    /// Held while it is set, so that nobody begins to wait just then
    lock: Mutex<()>,
    changed: Condvar,
    /// Where the first processor may sleep, if each has a thread
    meeting: OnceLock<Arc<Meeting>>,
}

impl Finished {
    fn set(&self) {
        let held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        self.is_set.store(true, Ordering::Release);
        self.changed.notify_all();
        drop(held);
        if let Some(meeting) = self.meeting.get() {
            meeting.wake(0);
        }
    }

    /// Also wakes the first processor from now on.
    pub fn use_meeting(&self, meeting: Arc<Meeting>) {
        let _ = self.meeting.set(meeting);
    }

    pub fn is_set(&self) -> bool {
        self.is_set.load(Ordering::Relaxed)
    }

    /// Whether anything has finished since the last call
    pub fn take(&self) -> bool {
        self.is_set() && self.is_set.swap(false, Ordering::Acquire)
    }

    /// Waits until something has finished, but not longer than `time`.
    pub fn wait(&self, time: Duration) {
        let held = self.lock.lock().unwrap_or_else(PoisonError::into_inner);
        let is_missing = |(): &mut ()| !self.is_set();
        // It does not matter which of the two it was.
        let _ = self.changed.wait_timeout_while(held, time, is_missing);
    }
}

/// Positions are in bytes.
pub enum Job {
    Read { position: u64, length: usize },
    Write { position: u64, data: Vec<u8> },
    Flush,
}

/// The data that were read, if it was that
pub type Outcome = io::Result<Vec<u8>>;

impl Job {
    /// Nothing changes without it.
    fn is_read(&self) -> bool {
        matches!(self, Self::Read { .. })
    }

    fn run(self, image: &mut dyn Image) -> Outcome {
        match self {
            Self::Read { position, length } => {
                let mut data = vec![0; length];
                image.seek(SeekFrom::Start(position))?;
                image.read_exact(&mut data)?;
                return Ok(data);
            }
            Self::Write { position, data } => {
                image.seek(SeekFrom::Start(position))?;
                image.write_all(&data)?;
            }
            Self::Flush => image.flush()?,
        }
        Ok(vec![])
    }
}

/// Has the image, and does one job after the other.
pub struct Worker {
    /// None only at the end
    jobs: Option<Sender<(u64, Job)>>,
    outcomes: Receiver<Outcome>,
    thread: Option<JoinHandle<()>>,
    /// How many outcomes will still come that nobody wants, before the others
    unwanted: usize,
    is_busy: bool,
    /// The number of the last job, counted from 1
    last: u64,
    /// Nobody wants the outcomes up to this number.
    forgotten: Arc<AtomicU64>,
    /// A `ThreadState`, for a look when something is wrong
    does: Arc<AtomicU8>,
}

pub enum Storage {
    Direct(Box<dyn Image>),
    Threaded(Worker),
}

impl Storage {
    /// Lets the machine go on during long jobs. `finished` is set after each.
    pub fn use_thread(&mut self, finished: Arc<Finished>) -> io::Result<()> {
        if let Self::Direct(image) = self {
            let image = mem::replace(image, Box::new(io::empty()));
            *self = Self::Threaded(Worker::new(image, finished)?);
        }
        Ok(())
    }

    /// Returns None if it takes longer: then `poll` or `wait` have the outcome.
    pub fn start(&mut self, job: Job) -> Option<Outcome> {
        match self {
            Self::Direct(image) => Some(job.run(image.as_mut())),
            Self::Threaded(worker) => {
                worker.start(job);
                worker.outcome(SHORT)
            }
        }
    }

    pub fn thread_state(&self) -> ThreadState {
        match self {
            Self::Direct(_) => ThreadState::None,
            Self::Threaded(worker) => worker.state(),
        }
    }

    pub fn poll(&mut self) -> Option<Outcome> {
        match self {
            Self::Threaded(worker) if worker.is_busy => worker.outcome(Duration::ZERO),
            Self::Threaded(worker) => {
                worker.drop_unwanted();
                None
            }
            Self::Direct(_) => None,
        }
    }

    /// None if there is nothing to wait for
    pub fn wait(&mut self) -> Option<Outcome> {
        match self {
            Self::Threaded(worker) if worker.is_busy => worker.outcome(Duration::MAX),
            _ => None,
        }
    }

    /// The machine does not want to know the outcome any more. What was begun is
    /// still finished, before anything else; only reads can be left out.
    pub fn forget(&mut self) {
        if let Self::Threaded(worker) = self
            && mem::take(&mut worker.is_busy)
        {
            worker.unwanted += 1;
            worker.forgotten.store(worker.last, Ordering::Release);
            worker.drop_unwanted();
        }
    }

    /// Whether another job may begin. If not, that changes when one has finished;
    /// with `wait`, this waits for it.
    pub fn has_room(&mut self, wait: bool) -> bool {
        let Self::Threaded(worker) = self else {
            return true;
        };
        worker.drop_unwanted();
        while wait && worker.unwanted > MAX_UNWANTED {
            match worker.outcomes.recv() {
                Ok(_) => worker.unwanted -= 1,
                Err(_) => worker.unwanted = 0,
            }
        }
        worker.unwanted <= MAX_UNWANTED
    }

    /// Whether anything that was begun is not finished, also if nobody wants to know
    /// the outcome
    pub fn is_working(&mut self) -> bool {
        match self {
            Self::Threaded(worker) => worker.is_working(),
            _ => false,
        }
    }

    /// Makes sure that the image has everything that was written. The outcome of
    /// the last job must have been fetched.
    pub fn flush(&mut self) -> io::Result<()> {
        self.start(Job::Flush)
            .or_else(|| self.wait())
            .unwrap_or_else(|| Err(stopped()))
            .map(drop)
    }
}

/// The thread has failed.
fn stopped() -> io::Error {
    io::Error::other("nobody reads and writes the image any more")
}

impl Worker {
    fn new(mut image: Box<dyn Image>, finished: Arc<Finished>) -> io::Result<Self> {
        let (jobs, new_jobs) = mpsc::channel::<(u64, Job)>();
        let (sender, outcomes) = mpsc::channel();
        let does = Arc::new(AtomicU8::new(ThreadState::WaitsForWork as u8));
        let now_does = does.clone();
        let forgotten = Arc::new(AtomicU64::new(0));
        let is_forgotten = {
            let forgotten = forgotten.clone();
            move |number| number <= forgotten.load(Ordering::Acquire)
        };
        let thread = thread::Builder::new().name("drive".into()).spawn(move || {
            let note = |state| now_does.store(state as u8, Ordering::Relaxed);
            for (number, job) in new_jobs {
                let is_left_out = job.is_read() && is_forgotten(number);
                note(ThreadState::Works);
                let mut outcome = if is_left_out {
                    Ok(vec![])
                } else {
                    job.run(image.as_mut())
                };
                if is_forgotten(number) {
                    // Until somebody fetches it, it should not need memory.
                    outcome = outcome.map(|_| vec![]);
                }
                note(ThreadState::Tells);
                // Nobody wants it if the machine is gone. The rest is done anyway.
                let _ = sender.send(outcome);
                finished.set();
                note(ThreadState::WaitsForWork);
            }
        })?;
        Ok(Self {
            jobs: Some(jobs),
            outcomes,
            thread: Some(thread),
            unwanted: 0,
            is_busy: false,
            last: 0,
            forgotten,
            does,
        })
    }

    fn state(&self) -> ThreadState {
        const WORKS: u8 = ThreadState::Works as u8;
        const TELLS: u8 = ThreadState::Tells as u8;
        if self.thread.as_ref().is_none_or(JoinHandle::is_finished) {
            return ThreadState::Gone;
        }
        match self.does.load(Ordering::Relaxed) {
            WORKS => ThreadState::Works,
            TELLS => ThreadState::Tells,
            _ => ThreadState::WaitsForWork,
        }
    }

    fn start(&mut self, job: Job) {
        // If this fails, there is no outcome either.
        self.last += 1;
        let _ = self.jobs.as_ref().map(|jobs| jobs.send((self.last, job)));
        self.is_busy = true;
    }

    /// Fetches the outcomes that are there and that nobody wants.
    fn drop_unwanted(&mut self) {
        while self.unwanted > 0 {
            match self.outcomes.try_recv() {
                Ok(_) => self.unwanted -= 1,
                Err(TryRecvError::Empty) => return,
                // No more will come.
                Err(TryRecvError::Disconnected) => self.unwanted = 0,
            }
        }
    }

    fn is_working(&mut self) -> bool {
        self.drop_unwanted();
        self.unwanted > 0 || self.is_busy
    }

    /// The outcome of the last job, if it comes within this time
    fn outcome(&mut self, time: Duration) -> Option<Outcome> {
        let start = Instant::now();
        loop {
            let result = if time == Duration::MAX {
                self.outcomes
                    .recv()
                    .map_err(|_| RecvTimeoutError::Disconnected)
            } else {
                self.outcomes
                    .recv_timeout(time.saturating_sub(start.elapsed()))
            };
            let outcome = match result {
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => Err(stopped()),
                Ok(_) if self.unwanted > 0 => {
                    self.unwanted -= 1;
                    continue;
                }
                Ok(outcome) => outcome,
            };
            self.is_busy = false;
            return Some(outcome);
        }
    }
}

impl Drop for Worker {
    /// Finishes what was begun.
    fn drop(&mut self) {
        self.jobs = None;
        if let Some(thread) = self.thread.take() {
            // It has told about its failure already.
            let _ = thread.join();
        }
    }
}
