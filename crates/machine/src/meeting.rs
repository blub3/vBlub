//! Where processors that run at the same time wait for each other.
//!
//! A processor that runs uses what it knows: translations, code, and pages of
//! memory that it accesses without asking. Others may change all that, and have
//! to be sure that nobody uses the old state any more. They never touch what a
//! processor knows. They send it mail, or halt it, and it comes here between two
//! slices of its instructions.
//!
//! Nobody waits here for a processor that stands, because that one learns
//! everything before it goes on. And whoever waits stands meanwhile. So two that
//! wait for each other at the same time both go on.

use std::{
    hint, mem,
    sync::{
        Condvar, Mutex, MutexGuard, PoisonError,
        atomic::{AtomicBool, Ordering, fence},
    },
    time::Instant,
};
use vblub_ppc::Notices;

pub(crate) const PROCESSORS: usize = 2;

/// Looks at the state before a thread sleeps while it waits. The others usually
/// come after a few microseconds; waking a thread takes longer.
const LOOKS: u32 = 100;
const PAUSES_PER_LOOK: u32 = 20;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Doing {
    /// It uses what it knows.
    Running,
    /// It accesses a device, or waits for the lock of the devices. It may have
    /// found the address in an old translation, but uses nothing else.
    AtDevice,
    /// It waits here, sleeps, or does not run at all.
    Standing,
}

struct State {
    doing: [Doing; PROCESSORS],
    /// What each has to forget before it goes on
    mail: [Notices; PROCESSORS],
    /// Nobody may go on.
    is_halted: bool,
    /// Threads that wait for `changed`
    waiting: u32,
}

pub(crate) struct Meeting {
    state: Mutex<State>,
    changed: Condvar,
    /// The processor has to come here. It looks at this before each slice.
    is_called: [AtomicBool; PROCESSORS],
    /// It sleeps until somebody wakes it.
    is_asleep: [AtomicBool; PROCESSORS],
    woken: [Condvar; PROCESSORS],
    /// Both have to stop.
    is_over: AtomicBool,
}

impl Default for Meeting {
    /// Everybody stands, and nobody is to run.
    fn default() -> Self {
        Self {
            state: Mutex::new(State {
                doing: [Doing::Standing; PROCESSORS],
                mail: Default::default(),
                is_halted: false,
                waiting: 0,
            }),
            changed: Condvar::new(),
            is_called: Default::default(),
            is_asleep: Default::default(),
            woken: Default::default(),
            is_over: AtomicBool::new(true),
        }
    }
}

/// Lets the others go on, also if the thread that halted them panics
struct Halt<'a>(&'a Meeting);

impl Drop for Halt<'_> {
    fn drop(&mut self) {
        let mut state = self.0.lock();
        state.is_halted = false;
        self.0.tell(&state);
    }
}

impl Meeting {
    /// No code panics while it holds this lock.
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// To be called after every change that somebody could wait for
    fn tell(&self, state: &State) {
        if state.waiting != 0 {
            self.changed.notify_all();
        }
    }

    fn wait_until(&self, is_so: impl Fn(&State) -> bool) -> MutexGuard<'_, State> {
        for _ in 0..LOOKS {
            let state = self.lock();
            if is_so(&state) {
                return state;
            }
            drop(state);
            (0..PAUSES_PER_LOOK).for_each(|_| hint::spin_loop());
        }
        let mut state = self.lock();
        state.waiting += 1;
        while !is_so(&state) {
            let held = self.changed.wait(state);
            state = held.unwrap_or_else(PoisonError::into_inner);
        }
        state.waiting -= 1;
        state
    }

    fn is_now(&self, number: usize, doing: Doing) {
        let mut state = self.lock();
        state.doing[number] = doing;
        self.tell(&state);
    }

    /// The processor uses nothing that it knows until it calls
    /// [`go_on`](Self::go_on).
    pub fn stand(&self, number: usize) {
        self.is_now(number, Doing::Standing);
    }

    /// The same, but it finishes an access to a device first.
    pub fn visit_device(&self, number: usize) {
        self.is_now(number, Doing::AtDevice);
    }

    /// The processor runs from now on, as soon as nobody is halted. It has to
    /// obey the answer first.
    pub fn go_on(&self, number: usize) -> Notices {
        let mut state = self.wait_until(|state| !state.is_halted);
        state.doing[number] = Doing::Running;
        self.is_called[number].store(false, Ordering::Relaxed);
        let mail = mem::take(&mut state.mail[number]);
        self.tell(&state);
        mail
    }

    /// To be called before each slice of a processor that runs. If there is an
    /// answer, it has to obey it first.
    pub fn look(&self, number: usize) -> Option<Notices> {
        // Who called it waits, or does not mind. The lock keeps the order.
        self.is_called(number).then(|| {
            self.stand(number);
            self.go_on(number)
        })
    }

    /// Whether [`look`](Self::look) has something to do
    pub fn is_called(&self, number: usize) -> bool {
        self.is_called[number].load(Ordering::Relaxed)
    }

    /// Sends mail to all others.
    pub fn announce(&self, from: usize, add: impl Fn(&mut Notices)) {
        let mut state = self.lock();
        for number in (0..PROCESSORS).filter(|number| *number != from) {
            add(&mut state.mail[number]);
            self.is_called[number].store(true, Ordering::Relaxed);
        }
    }

    /// Waits until no other processor uses anything older than its mail. This one
    /// stands afterwards.
    pub fn wait_for_others(&self, number: usize) {
        self.stand(number);
        drop(self.wait_until(|state| {
            let mut others = (0..PROCESSORS).filter(|other| *other != number);
            others
                .all(|other| state.mail[other].is_empty() || state.doing[other] == Doing::Standing)
        }));
    }

    /// Changes something while nobody runs. The caller holds the lock of the
    /// devices, so there is only one at a time. If it is a processor, it does not
    /// run either: it is at a device.
    pub fn halt<T>(&self, change: impl FnOnce() -> T) -> T {
        let mut state = self.lock();
        debug_assert!(!state.is_halted, "two at a time");
        state.is_halted = true;
        for is_called in &self.is_called {
            is_called.store(true, Ordering::Relaxed);
        }
        drop(state);
        let _halt = Halt(self);
        drop(self.wait_until(|state| !state.doing.contains(&Doing::Running)));
        change()
    }

    /// Stands until `is_wanted`, but not longer than `until`, and not after the
    /// [end](Self::end). `is_wanted` may only look at atomic values. Who changes
    /// them calls [`wake`](Self::wake) afterwards.
    pub fn sleep(&self, number: usize, until: Option<Instant>, is_wanted: impl Fn() -> bool) {
        let mut state = self.lock();
        state.doing[number] = Doing::Standing;
        self.tell(&state);
        self.is_asleep[number].store(true, Ordering::Relaxed);
        // Together with the one in `wake`: either that sees that this processor
        // sleeps, or this sees why it is woken.
        fence(Ordering::SeqCst);
        let mut is_new = true;
        while !is_wanted() && !self.is_over() {
            if mem::take(&mut is_new) {
                // Another one may wait for all to sleep.
                for other in (0..PROCESSORS).filter(|other| *other != number) {
                    if self.is_asleep(other) {
                        self.woken[other].notify_all();
                    }
                }
            }
            let woken = &self.woken[number];
            state = match until {
                None => woken.wait(state).unwrap_or_else(PoisonError::into_inner),
                Some(until) => {
                    let left = until.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        break;
                    }
                    let held = woken.wait_timeout(state, left);
                    held.unwrap_or_else(PoisonError::into_inner).0
                }
            };
        }
        self.is_asleep[number].store(false, Ordering::Relaxed);
    }

    /// Lets a processor that sleeps look again whether it is wanted.
    pub fn wake(&self, number: usize) {
        fence(Ordering::SeqCst);
        if self.is_asleep[number].load(Ordering::Relaxed) {
            // It holds the lock between looking and sleeping.
            let _state = self.lock();
            self.woken[number].notify_all();
        }
    }

    pub fn is_asleep(&self, number: usize) -> bool {
        self.is_asleep[number].load(Ordering::Relaxed)
    }

    /// Lets both run. To be called while they do not.
    pub fn begin(&self) {
        self.is_over.store(false, Ordering::Relaxed);
    }

    /// Lets both stop after their slices.
    pub fn end(&self) {
        self.is_over.store(true, Ordering::Relaxed);
        (0..PROCESSORS).for_each(|number| self.wake(number));
    }

    pub fn is_over(&self) -> bool {
        self.is_over.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            Arc,
            atomic::{AtomicU32, AtomicU64},
            mpsc,
        },
        thread,
        time::Duration,
    };

    /// Runs both threads, and panics if they hang. They count their steps: a slow
    /// computer needs long for all of them, but only who hangs makes none.
    fn together(action: impl Fn(usize, &AtomicU64) + Send + Sync + 'static) {
        const LIMIT: Duration = Duration::from_secs(30);
        let shared = Arc::new((action, AtomicU64::new(0)));
        let (done, finished) = mpsc::channel();
        let threads = [0, 1].map(|number| {
            let (shared, done) = (shared.clone(), done.clone());
            thread::spawn(move || {
                let (action, steps) = &*shared;
                action(number, steps);
                let _ = done.send(());
            })
        });
        drop(done);
        let (mut left, mut before) = (PROCESSORS, 0);
        while left != 0 {
            match finished.recv_timeout(LIMIT) {
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    let steps = shared.1.load(Ordering::Relaxed);
                    assert_ne!(steps, before, "they wait for each other");
                    before = steps;
                }
                // An error means that one has panicked.
                _ => left -= 1,
            }
        }
        for thread in threads {
            thread.join().unwrap();
        }
    }

    /// A thing that all may know, and the version of it that each uses now, or
    /// `NOTHING`
    struct Known {
        meeting: Meeting,
        newest: AtomicU64,
        used: [AtomicU64; PROCESSORS],
        /// The same for an access to a device
        used_at_device: [AtomicU64; PROCESSORS],
    }

    const NOTHING: u64 = u64::MAX;

    /// Both use something, change it, and halt each other in all orders. Nobody
    /// may use an old version after `wait_for_others`, or any during `halt`.
    #[test]
    fn nobody_uses_what_is_old() {
        const STEPS: u32 = 100_000;
        let devices = Mutex::new(());
        let known = Known {
            meeting: Meeting::default(),
            newest: AtomicU64::new(0),
            used: [(); PROCESSORS].map(|()| AtomicU64::new(NOTHING)),
            used_at_device: [(); PROCESSORS].map(|()| AtomicU64::new(NOTHING)),
        };
        together(move |number, steps| {
            let Known {
                meeting,
                newest,
                used,
                used_at_device,
            } = &known;
            let mut random = 0x9e37_79b9_u32.wrapping_mul(number as u32 + 1);
            let mut below = |limit: u32| {
                random ^= random << 13;
                random ^= random >> 17;
                random ^= random << 5;
                random % limit
            };
            let mut mine = 0;
            let mut stands = true;
            for _ in 0..STEPS {
                steps.fetch_add(1, Ordering::Relaxed);
                // The mail tells only that there is something new.
                let mail = if stands {
                    Some(meeting.go_on(number))
                } else {
                    meeting.look(number)
                };
                stands = false;
                if mail.is_some_and(|mail| !mail.is_empty()) {
                    mine = newest.load(Ordering::Relaxed);
                }
                // A slice. The processor stops to use it before it comes back.
                used[number].store(mine, Ordering::SeqCst);
                (0..below(50)).for_each(|_| hint::spin_loop());
                if below(500) == 0 {
                    // So long that who waits for this one stops looking.
                    thread::sleep(Duration::from_micros(200));
                }
                used[number].store(NOTHING, Ordering::Release);
                match below(16) {
                    0 => {
                        let new = newest.fetch_add(1, Ordering::SeqCst) + 1;
                        mine = new;
                        meeting.announce(number, |mail| mail.add_translation(0));
                        meeting.wait_for_others(number);
                        stands = true;
                        for used in [used, used_at_device] {
                            let other = used[1 - number].load(Ordering::SeqCst);
                            assert!(other >= new, "{other} is older than {new}");
                        }
                    }
                    1 => {
                        used_at_device[number].store(mine, Ordering::SeqCst);
                        meeting.visit_device(number);
                        stands = true;
                        let _devices = devices.lock().unwrap();
                        if below(4) == 0 {
                            meeting.halt(|| {
                                for _ in 0..3 {
                                    for used in used {
                                        assert_eq!(used.load(Ordering::SeqCst), NOTHING);
                                    }
                                    hint::spin_loop();
                                }
                            });
                        }
                        used_at_device[number].store(NOTHING, Ordering::Release);
                    }
                    _ => {}
                }
            }
            meeting.stand(number);
        });
    }

    /// Each sleeps until the other wants it, without a time limit. One lost call
    /// would let both sleep for ever.
    #[test]
    fn nobody_misses_being_woken() {
        const ROUNDS: u32 = 50_000;
        let meeting = Meeting::default();
        meeting.begin();
        let is_wanted = [AtomicBool::new(true), AtomicBool::new(false)];
        together(move |number, steps| {
            for round in 0..ROUNDS {
                steps.fetch_add(1, Ordering::Relaxed);
                if round % 3 == 0 {
                    meeting.go_on(number);
                }
                let own = &is_wanted[number];
                meeting.sleep(number, None, || own.load(Ordering::Relaxed));
                assert!(own.swap(false, Ordering::Relaxed));
                is_wanted[1 - number].store(true, Ordering::Relaxed);
                meeting.wake(1 - number);
            }
        });
    }

    /// One falls asleep just when the other wakes it.
    #[test]
    fn nobody_is_woken_too_early() {
        const ROUNDS: u32 = 300_000;
        let meeting = Meeting::default();
        meeting.begin();
        let is_wanted = AtomicBool::new(false);
        let rounds = [AtomicU32::new(0), AtomicU32::new(0)];
        together(move |number, steps| {
            for round in 1..=ROUNDS {
                steps.fetch_add(1, Ordering::Relaxed);
                rounds[number].store(round, Ordering::Release);
                let mut looks = 0_u32;
                while rounds[1 - number].load(Ordering::Acquire) < round {
                    looks += 1;
                    if looks > 10_000 {
                        // The other one may need this core.
                        thread::yield_now();
                    }
                    hint::spin_loop();
                }
                if number == 0 {
                    meeting.sleep(0, None, || is_wanted.load(Ordering::Relaxed));
                    is_wanted.store(false, Ordering::Relaxed);
                } else {
                    // Any moment between the first and the last step to sleep
                    let start = Instant::now();
                    let delay = Duration::from_nanos(u64::from(round % 1024));
                    while start.elapsed() < delay {}
                    is_wanted.store(true, Ordering::Relaxed);
                    meeting.wake(0);
                }
            }
        });
    }

    #[test]
    fn sleep_ends_with_its_time_and_with_the_run() {
        let meeting = Meeting::default();
        meeting.begin();
        let start = Instant::now();
        let time = Duration::from_millis(20);
        meeting.sleep(0, Some(start + time), || false);
        assert!(start.elapsed() >= time);
        assert!(!meeting.is_asleep(0));
        together(move |number, _| {
            if number == 0 {
                meeting.sleep(0, None, || false);
            } else {
                while !meeting.is_asleep(0) {
                    thread::yield_now();
                }
                meeting.end();
            }
        });
    }

    /// Who panics while the others are halted does not leave them behind.
    #[test]
    fn a_panic_ends_the_halt() {
        let meeting = Meeting::default();
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            meeting.halt(|| panic!("on purpose"));
        }));
        assert!(result.is_err());
        assert!(meeting.go_on(1).is_empty());
    }
}
