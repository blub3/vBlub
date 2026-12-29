//! Lets the guest's time pass together with the host's clock.

use std::time::{Duration, Instant};
use vblub_machine::{Machine, TIME_BASE_HZ, Work};

/// How much time passes for the guest at once
const STEP: Duration = Duration::from_millis(1);
/// And at least, if an idle guest waits for less. The host's own waits are not more
/// exact than that.
const LEAST_STEP: Duration = Duration::from_micros(50);
/// More is lost, for example while the host sleeps.
const MOST_OWED: Duration = Duration::from_millis(100);

/// If the host had no time for a guest with threads, it gets the time that it
/// missed in such parts. Leopard panics if a processor holds a lock for a quarter
/// of a second, and at least `LEAST_SHARE` instructions come with each part.
const MOST_AT_ONCE: Duration = Duration::from_millis(5);

/// Instructions between two looks at the rest of the world, at most
const SHARE: u32 = 100_000;
/// And at least. One step comes with each share, so this much of the guest's
/// work gets done in each millisecond of its time. Otherwise, a very slow guest
/// would only answer the interrupts of its timers.
const LEAST_SHARE: u32 = 2000;
/// How long a share takes, if that is between the two
const SHARE_TIME: Duration = Duration::from_micros(500);
/// Enough to see whether a processor that waits in a loop has work now
const IDLE_SHARE: u32 = 1000;

/// A processor at full speed finishes one with each nanosecond.
const INSTRUCTIONS_PER_TICK: u64 = NS_PER_TICK;

const NS_PER_TICK: u64 = 1_000_000_000 / TIME_BASE_HZ as u64;

/// What the time of a guest that works follows. That of an idle one always
/// follows the host's clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Time {
    /// Its instructions: every run is the same, but the time passes slowly.
    Steps,
    /// The host's clock
    #[default]
    Host,
}

/// The account of the guest's time. The host waits longer than it is asked to,
/// much longer if it is busy. What the guest did not get yet follows later.
pub struct Naps {
    time: Time,
    /// Nanoseconds that the guest's clock is behind the host's, or ahead of it
    owed: i64,
    /// When the account was right, and the machine's time then
    settled: Option<(Instant, u64)>,
    is_idle: bool,
    /// Instructions for a guest that works
    share: u32,
    speed: Speed,
    /// What the processors had done the last time, if they have threads. Then
    /// the machine's time follows the host's clock by itself while it runs.
    work: Option<Work>,
}

impl Naps {
    pub fn new(time: Time) -> Self {
        Self {
            time,
            owed: 0,
            settled: None,
            is_idle: false,
            share: SHARE,
            speed: Speed::default(),
            work: None,
        }
    }

    /// Forgets the time until now. For a machine that did not run
    pub fn restart(&mut self) {
        *self = Self::new(self.time);
    }

    /// How many instructions the machine should run at once
    pub fn share(&self) -> u32 {
        if self.is_idle { IDLE_SHARE } else { self.share }
    }

    /// How long to wait at `now`, before the machine goes on
    pub fn wait(&mut self, machine: &Machine, now: Instant) -> Duration {
        let (passed, ticks) = self.settle(machine, now);
        let instructions = ticks * u64::from(machine.instructions_per_tick());
        let work = machine.work();
        if work.is_some() {
            // Each share brings the threads together, which takes a while.
            self.share = TIME_BASE_HZ / 1000 * machine.instructions_per_tick();
        } else if self.time == Time::Host && !self.is_idle && instructions != 0 {
            let share = u128::from(instructions) * SHARE_TIME.as_nanos();
            let share = share / passed.as_nanos().max(1);
            self.share = share.clamp(LEAST_SHARE.into(), SHARE.into()) as u32;
        }
        self.is_idle = machine.is_idle();
        let last = std::mem::replace(&mut self.work, work).or(work);
        let done = match last.zip(work) {
            // The time tells nothing about the speed.
            Some((last, now)) => passed.mul_f64(rate(last, now)),
            None => Duration::from_nanos(ticks * NS_PER_TICK),
        };
        self.speed.add(passed, done, self.is_idle);
        let missing = nanoseconds(self.step(machine)) - self.owed;
        if self.owed < -nanoseconds(STEP) || self.is_idle && missing > 0 {
            Duration::from_nanos(missing as u64).min(STEP)
        } else {
            Duration::ZERO
        }
    }

    /// How much time passes for the guest at once. Programs often wait for less than
    /// a millisecond, many times for each picture. So an idle guest goes on as soon
    /// as one of its timers ends.
    fn step(&self, machine: &Machine) -> Duration {
        if !self.is_idle || self.time == Time::Steps {
            return STEP;
        }
        let time = machine.ticks_until_deadline().saturating_mul(NS_PER_TICK);
        Duration::from_nanos(time).clamp(LEAST_STEP, STEP)
    }

    /// Lets time pass for the machine. The host waited until `now`.
    pub fn finish(&mut self, machine: &mut Machine, now: Instant) {
        let (waited, _) = self.settle(machine, now);
        if self.is_idle {
            self.speed.add_wait(waited);
            if self.time == Time::Steps {
                self.owed += nanoseconds(waited);
            }
        }
        let lost = self.owed - nanoseconds(MOST_OWED);
        if lost > 0 {
            self.owed -= lost;
            self.speed.slice.lost += Duration::from_nanos(lost as u64);
        }
        let may_pass = self.is_idle || self.time == Time::Host;
        // Time that follows the clock has no steps.
        let step = match self.work {
            Some(_) if self.is_idle => self.owed,
            Some(_) => self.owed.min(nanoseconds(MOST_AT_ONCE)),
            None => nanoseconds(self.step(machine)),
        };
        let step = step - step % NS_PER_TICK as i64;
        if may_pass && step > 0 && self.owed >= step {
            // There is never more than `MOST_OWED`.
            machine.advance_time((step as u64 / NS_PER_TICK) as u32);
            self.owed -= step;
            // The machine's time must not count this again.
            self.settled = Some((now, machine.now()));
        }
    }

    /// Brings the account up to `now`. Returns the time since the last time, and
    /// how many ticks the machine finished.
    fn settle(&mut self, machine: &Machine, now: Instant) -> (Duration, u64) {
        let (before, ticks) = self.settled.unwrap_or((now, machine.now()));
        self.settled = Some((now, machine.now()));
        let passed = now.saturating_duration_since(before);
        let ticks = machine.now() - ticks;
        if self.time == Time::Host {
            self.owed += nanoseconds(passed) - (ticks * NS_PER_TICK) as i64;
        }
        (passed, ticks)
    }

    /// The speed and how busy the guest was since the last call, in percent, if
    /// it ran long enough
    pub fn take_speed(&mut self) -> Option<(u8, u8)> {
        self.speed.take()
    }
}

/// How fast processors with threads were, compared with full speed. While they
/// sleep, they are not slow.
fn rate(last: Work, now: Work) -> f64 {
    let full = (now.ticks - last.ticks) * INSTRUCTIONS_PER_TICK;
    if full == 0 {
        return 1.0;
    }
    (now.instructions - last.instructions) as f64 / full as f64
}

fn nanoseconds(time: Duration) -> i64 {
    time.as_nanos().try_into().unwrap_or(i64::MAX / 4)
}

/// How long the guest is watched for one answer to whether it keeps up
const SLICE: Duration = Duration::from_millis(100);

#[derive(Default)]
struct Slice {
    time: Duration,
    /// The part of it in which the guest had nothing to do
    waited: Duration,
    /// How long its instructions take at full speed
    done: Duration,
    was_idle: bool,
    /// Time that the guest will never get
    lost: Duration,
}

/// Whether the guest keeps up. Its clock does not tell: it is right on a slow
/// host, too. But a guest that had nothing to do for a moment has done all its
/// work. If it never had, its instructions count, compared with a processor
/// that finishes 1000 million in a second.
#[derive(Default)]
struct Speed {
    slice: Slice,
    /// Of all slices that are complete
    time: Duration,
    waited: Duration,
    /// How long they would have taken at full speed
    at_full_speed: Duration,
}

impl Speed {
    fn add(&mut self, time: Duration, done: Duration, is_idle: bool) {
        self.slice.time += time;
        self.slice.done += done;
        self.slice.was_idle |= is_idle;
        if self.slice.time < SLICE {
            return;
        }
        let slice = std::mem::take(&mut self.slice);
        let done = if slice.was_idle {
            slice.time
        } else {
            slice.done.min(slice.time)
        };
        self.at_full_speed += done.min(slice.time.saturating_sub(slice.lost));
        self.time += slice.time;
        self.waited += slice.waited;
    }

    fn add_wait(&mut self, time: Duration) {
        self.slice.time += time;
        self.slice.waited += time;
    }

    fn take(&mut self) -> Option<(u8, u8)> {
        if self.time.is_zero() {
            return None;
        }
        let percent = |part: Duration| {
            let share = part.as_secs_f64() / self.time.as_secs_f64();
            (100.0 * share).round() as u8
        };
        let result = (
            percent(self.at_full_speed),
            100 - percent(self.waited).min(100),
        );
        *self = Self {
            slice: std::mem::take(&mut self.slice),
            ..Self::default()
        };
        Some(result)
    }
}

#[cfg(test)]
mod tests;
