//! The time of a machine whose processors run at the same time. It follows the
//! clock of the host, which never goes back from one thread to another. So a
//! guest that compares the times of two processors finds them in order.
//!
//! The host may take the thread of a processor away for long. If all of that time
//! passed for the guest at once, it would look as if this processor had stood
//! still. Leopard panics if one holds a lock for a quarter of a second. So time
//! stands at the end of each run until both have finished it, and `Naps` gives
//! the guest the rest later, in small parts.

use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    time::{Duration, Instant},
};

use crate::TIME_BASE_HZ;

const NS_PER_TICK: u64 = 1_000_000_000 / TIME_BASE_HZ as u64;

/// For `HostTime::stopped_at`: the time bases count.
const RUNS: u64 = u64::MAX;

/// All values change only while no processor runs, so that everybody sees them
/// together. The lock of the meeting keeps the order.
pub(crate) struct HostTime {
    /// Some moment
    start: Instant,
    /// The machine's time at that moment. It may be before its power-on, and
    /// then wraps around.
    ticks_at_start: AtomicU64,
    /// Time does not pass this.
    end: AtomicU64,
    /// The machine's time when the guest stopped the time bases, or `RUNS`
    stopped_at: AtomicU64,
    /// How long they stood until now
    stood: AtomicU64,
    /// Whether the machine's time passes: at least one processor runs, or has
    /// not finished its last instruction.
    passes: AtomicBool,
}

impl Default for HostTime {
    fn default() -> Self {
        Self {
            start: Instant::now(),
            ticks_at_start: AtomicU64::new(0),
            end: AtomicU64::new(u64::MAX),
            stopped_at: AtomicU64::new(RUNS),
            stood: AtomicU64::new(0),
            passes: AtomicBool::new(false),
        }
    }
}

impl HostTime {
    fn since_start(&self) -> u64 {
        self.start.elapsed().as_nanos() as u64 / NS_PER_TICK
    }

    /// The machine's time goes on from `now` until `end`, in ticks of the time
    /// base.
    pub fn set(&self, now: u64, end: u64, time_bases_run: bool) {
        let ticks = now.wrapping_sub(self.since_start());
        self.ticks_at_start.store(ticks, Relaxed);
        self.end.store(end, Relaxed);
        self.stood.store(0, Relaxed);
        let stopped_at = if time_bases_run { RUNS } else { now };
        self.stopped_at.store(stopped_at, Relaxed);
        self.passes.store(true, Relaxed);
    }

    /// Both processors stand now, and the machine's time as well.
    pub fn stop(&self) {
        self.passes.store(false, Relaxed);
    }

    pub fn passes(&self) -> bool {
        self.passes.load(Relaxed)
    }

    /// The machine's time
    pub fn now(&self) -> u64 {
        let ticks = self.ticks_at_start.load(Relaxed);
        let now = ticks.wrapping_add(self.since_start());
        now.min(self.end.load(Relaxed))
    }

    /// When the machine's time will be `ticks`: now if it is over, and None if it
    /// is too far away.
    pub fn moment(&self, ticks: u64) -> Option<Instant> {
        let left = ticks.saturating_sub(self.now());
        let time = Duration::from_nanos(left.checked_mul(NS_PER_TICK)?);
        Instant::now().checked_add(time)
    }

    /// How far the time bases have counted at this time of the machine. Each has
    /// its own distance to this number.
    pub fn time_base(&self, now: u64) -> u64 {
        now.min(self.stopped_at.load(Relaxed)) - self.stood.load(Relaxed)
    }

    /// Stops the time bases and the decrementers of all processors, or lets them
    /// go on.
    pub fn let_time_bases_run(&self, run: bool) {
        let now = self.now();
        let stopped_at = self.stopped_at.load(Relaxed);
        match (stopped_at == RUNS, run) {
            (true, false) => self.stopped_at.store(now, Relaxed),
            (false, true) => {
                self.stood.fetch_add(now - stopped_at, Relaxed);
                self.stopped_at.store(RUNS, Relaxed);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::thread;

    #[test]
    fn time_goes_on_from_where_it_was() {
        let time = HostTime::default();
        for start in [0, 5, 1 << 40] {
            time.set(start, u64::MAX, true);
            let (first, base) = (time.now(), time.time_base(start));
            assert!(first >= start && first < start + 25_000_000);
            assert_eq!(base, start);
            thread::sleep(Duration::from_millis(5));
            assert!(time.now() >= first + 125_000);
        }
        let moment = time.moment(time.now() + 25_000_000).unwrap();
        let left = moment.saturating_duration_since(Instant::now());
        assert!(left <= Duration::from_secs(1) && left > Duration::from_millis(500));
        assert_eq!(time.moment(u64::MAX), None);
        assert!(time.moment(0).unwrap() <= Instant::now());
    }

    #[test]
    fn time_does_not_pass_the_end() {
        let time = HostTime::default();
        for (start, end) in [(0, 50_000), (9, 9), (1 << 40, (1 << 40) + 25_000)] {
            time.set(start, end, true);
            let first = time.now();
            assert!((start..=end).contains(&first));
            thread::sleep(Duration::from_millis(3));
            assert_eq!((time.now(), time.time_base(time.now())), (end, end));
            assert!(time.moment(end).unwrap() <= Instant::now());
        }
    }

    #[test]
    fn time_bases_stand_and_go_on() {
        let time = HostTime::default();
        time.set(1000, u64::MAX, true);
        for _ in 0..2 {
            let before = time.time_base(time.now());
            time.let_time_bases_run(false);
            let stopped = time.time_base(time.now());
            assert!(stopped >= before);
            thread::sleep(Duration::from_millis(2));
            time.let_time_bases_run(false);
            assert_eq!(time.time_base(time.now()), stopped);
            time.let_time_bases_run(true);
            let now = time.now();
            assert!(time.time_base(now) >= stopped);
            assert!(time.time_base(now) <= now - 50_000);
        }
        // A machine that begins with a stopped time base
        time.set(7000, u64::MAX, false);
        thread::sleep(Duration::from_millis(1));
        assert_eq!(time.time_base(time.now()), 7000);
        time.let_time_bases_run(true);
        assert!((7000..7000 + 25_000_000).contains(&time.time_base(time.now())));
    }

    /// Two threads hand each other the time that they have just read.
    #[test]
    fn time_never_goes_back_between_threads() {
        let time = HostTime::default();
        let last = AtomicU64::new(0);
        thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    for _ in 0..300_000 {
                        let before = last.load(std::sync::atomic::Ordering::Acquire);
                        let now = time.now();
                        assert!(now >= before, "{now} after {before}");
                        last.fetch_max(now, std::sync::atomic::Ordering::AcqRel);
                    }
                });
            }
        });
    }
}
