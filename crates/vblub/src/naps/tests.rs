//! The host's clock is one of the tests' own, and so is the host's speed.

use super::*;
use vblub_ppc::Bus;

const MS: Duration = Duration::from_millis(1);

const PROGRAM: u32 = 0x1000;
/// Works for ever, and counts in r3.
const WORK: [u32; 2] = [
    0x3863_0001, // addi r3, r3, 1
    0x4bff_fffc, // b .-4
];
/// Naps between the interrupts, with r7 in the MSR.
const REST: [u32; 3] = [
    0x7ce0_0124, // mtmsr r7
    0x4c00_012c, // isync
    0x4bff_fff8, // b .-8
];
const NAP: u32 = 1 << 18;
const INTERRUPTS: u32 = 1 << 15;

struct Simulation {
    machine: Machine,
    naps: Naps,
    start: Instant,
    now: Instant,
    /// How long the host needs for 1000 instructions, in nanoseconds
    speed: u64,
}

impl Simulation {
    /// The guest runs `program`, and the handler of a timer that comes once in a
    /// millisecond and takes `work` instructions.
    fn new(time: Time, program: &[u32], work: u16, speed: u64) -> Self {
        let mut machine = Machine::new(1 << 20, &[0; 4]).unwrap();
        let handler = [
            0x3880_61a8,                   // li r4, 25000
            0x7c96_03a6,                   // mtdec r4
            0x38a5_0001,                   // addi r5, r5, 1
            0x38c0_0000 | u32::from(work), // li r6, work
            0x7cc9_03a6,                   // mtctr r6
            0x4200_0000,                   // bdnz .
            0x4c00_0064,                   // rfi
        ];
        for (start, code) in [(0x900, &handler[..]), (PROGRAM, program)] {
            for (address, word) in (start..).step_by(4).zip(code) {
                machine.board.write_u32(address, *word).unwrap();
            }
        }
        machine.cpu.pc = PROGRAM;
        machine.cpu.msr = INTERRUPTS;
        machine.cpu.hid0 |= 1 << 22;
        machine.cpu.gpr[7] = INTERRUPTS | NAP;
        machine.cpu.decrementer = 25000;
        let start = Instant::now();
        Self {
            machine,
            naps: Naps::new(time),
            start,
            now: start,
            speed,
        }
    }

    /// One round of the emulator. Returns how long the machine ran.
    fn round(&mut self) -> Duration {
        self.now += self.naps.wait(&self.machine, self.now);
        self.naps.finish(&mut self.machine, self.now);
        let before = self.machine.now();
        self.machine.run(self.naps.share(), |_, _| {}).unwrap();
        let instructions =
            (self.machine.now() - before) * u64::from(self.machine.instructions_per_tick());
        let time = Duration::from_nanos(instructions * self.speed / 1000);
        self.now += time;
        time
    }

    fn run(&mut self, time: Duration) {
        let end = self.now + time;
        while self.now < end {
            self.round();
        }
    }

    /// The guest's time since the start, compared with the host's
    fn clock(&self) -> f64 {
        let guest = self.machine.now() as f64 / f64::from(TIME_BASE_HZ);
        guest / (self.now - self.start).as_secs_f64()
    }
}

#[track_caller]
fn assert_near(value: f64, expected: f64) {
    assert!(
        (value / expected - 1.0).abs() < 0.02,
        "{value}, not {expected}"
    );
}

#[test]
fn clock_follows_the_host() {
    for (program, work) in [(&WORK[..], 10), (&WORK, 3000), (&REST, 10), (&REST, 3000)] {
        // From 20 to 200 million instructions per second
        for speed in [50_000, 5_000] {
            let mut guest = Simulation::new(Time::Host, program, work, speed);
            guest.run(200 * MS);
            assert_near(guest.clock(), 1.0);
        }
    }
}

#[test]
fn clock_follows_the_instructions() {
    let mut guest = Simulation::new(Time::Steps, &WORK, 10, 10_000);
    guest.run(200 * MS);
    assert_near(guest.clock(), 0.1);
    assert_eq!(guest.naps.share(), SHARE);
}

/// A program that waits for a fifth of a millisecond gets no more than that, and one
/// that waits longer does not keep the host busy.
#[test]
fn short_waits_are_short() {
    for (ticks, interrupts, most_rounds) in [(5000, 450..=510, 1100), (25_000, 95..=102, 320)] {
        let mut guest = Simulation::new(Time::Host, &REST, 10, 5_000);
        let timer = 0x3880_0000 | ticks; // li r4, ticks
        guest.machine.board.write_u32(0x900, timer).unwrap();
        guest.machine.cpu.decrementer = ticks;
        let mut rounds = 0;
        while guest.now < guest.start + 100 * MS {
            guest.round();
            rounds += 1;
        }
        let count = guest.machine.cpu.gpr[5];
        assert!(interrupts.contains(&count), "{ticks}: {count} interrupts");
        assert!(rounds < most_rounds, "{ticks}: {rounds} rounds");
        assert_near(guest.clock(), 1.0);
    }
}

#[test]
fn clock_does_not_run_ahead() {
    // 4000 million instructions per second
    let mut guest = Simulation::new(Time::Host, &WORK, 10, 250);
    for _ in 0..500 {
        guest.round();
        let host = (guest.now - guest.start).as_nanos() as i64;
        let ahead = (guest.machine.now() * NS_PER_TICK) as i64 - host;
        assert!(ahead < nanoseconds(3 * MS), "{ahead}");
    }
}

#[test]
fn interrupts_leave_time_for_work() {
    // The timer's work takes longer than the time until it comes again.
    let mut guest = Simulation::new(Time::Host, &WORK, 1800, 1_000_000);
    guest.run(1000 * MS);
    let [done, interrupts] = [3, 5].map(|register| guest.machine.cpu.gpr[register]);
    assert!(interrupts > 300, "{interrupts}");
    // Two instructions for each time
    assert!(done > 30_000, "{done}");
    // So its clock is slow, but not more than necessary.
    assert!((0.4..0.7).contains(&guest.clock()), "{}", guest.clock());
}

#[test]
fn shares_are_short_for_slow_guests() {
    for speed in [200_000, 100_000, 20_000] {
        let mut guest = Simulation::new(Time::Host, &WORK, 10, speed);
        guest.run(100 * MS);
        assert_near(guest.round().as_secs_f64(), SHARE_TIME.as_secs_f64());
    }
}

#[test]
fn long_breaks_are_lost() {
    for time in [Time::Steps, Time::Host] {
        let mut guest = Simulation::new(time, &REST, 10, 10_000);
        guest.run(50 * MS);
        let milliseconds = |guest: &Simulation| guest.machine.now() / 25_000;
        let before = milliseconds(&guest);
        // The host sleeps while the machine waits.
        guest.naps.wait(&guest.machine, guest.now);
        guest.now += 1_000_000 * MS;
        guest.naps.finish(&mut guest.machine, guest.now);
        guest.run(10 * MS);
        let passed = milliseconds(&guest) - before;
        assert!((105..=112).contains(&passed), "{time:?}: {passed}");

        // The machine is paused.
        let before = milliseconds(&guest);
        guest.now += 1_000_000 * MS;
        guest.naps.restart();
        guest.run(10 * MS);
        let passed = milliseconds(&guest) - before;
        assert!((8..=11).contains(&passed), "{time:?}: {passed}");
    }
}

#[test]
fn speed_tells_whether_the_guest_keeps_up() {
    for time in [Time::Steps, Time::Host] {
        // 200 million instructions per second
        let mut guest = Simulation::new(time, &WORK, 10, 5_000);
        assert_eq!(guest.naps.take_speed(), None);
        guest.run(50 * MS);
        assert_eq!(guest.naps.take_speed(), None);
        guest.run(200 * MS);
        assert_eq!(guest.naps.take_speed(), Some((20, 100)));

        // A guest that rests keeps up, also a slow one.
        let mut guest = Simulation::new(time, &REST, 5000, 100_000);
        guest.run(500 * MS);
        let (speed, busy) = guest.naps.take_speed().unwrap();
        assert_eq!(speed, 100);
        assert!((30..=60).contains(&busy), "{busy}");
    }
}

#[test]
fn speed_is_the_mean_of_slices() {
    let mut speed = Speed::default();
    // Three with rest, one without at a fifth of the speed
    for is_idle in [true, true, false, true] {
        speed.add(60 * MS, 12 * MS, is_idle);
        speed.add_wait(if is_idle { 40 * MS } else { Duration::ZERO });
        speed.add(
            if is_idle { Duration::ZERO } else { 40 * MS },
            8 * MS,
            false,
        );
    }
    assert_eq!(speed.take(), Some((80, 70)));
    assert_eq!(speed.take(), None);
    // Half of the time is gone, though the guest seems to rest.
    speed.slice.lost = 50 * MS;
    speed.add(100 * MS, Duration::ZERO, true);
    assert_eq!(speed.take(), Some((50, 100)));
}

/// Processors with threads follow the clock while they run. The rest of the time
/// follows without steps.
#[test]
fn threads_follow_the_host() {
    for (program, is_working) in [(&WORK[..], true), (&REST, false)] {
        let mut guest = Simulation::new(Time::Host, program, 10, 0);
        guest.machine.add_processor().unwrap();
        guest.machine.use_threads().unwrap();
        let start = Instant::now();
        let mut naps = Naps::new(Time::Host);
        let (mut last, mut longest) = (start, Duration::ZERO);
        // A few rounds tell nothing if the host was away in one of them.
        let mut rounds = 0;
        while last - start < 300 * MS || rounds < 100 {
            rounds += 1;
            let wait = naps.wait(&guest.machine, Instant::now());
            assert!(wait == Duration::ZERO || !is_working);
            std::thread::sleep(wait);
            let now = Instant::now();
            naps.finish(&mut guest.machine, now);
            longest = longest.max(now - last);
            last = now;
            // Nothing is lost if the host was not away for long.
            let passed = (now - start).as_nanos() as u64;
            let time = guest.machine.now() * NS_PER_TICK;
            assert!(time <= passed);
            if longest < MOST_AT_ONCE {
                assert!(passed - time < 1000 * NS_PER_TICK, "{passed}, {time}");
            }
            guest.machine.run(naps.share(), |_, _| {}).unwrap();
        }
        let (speed, busy) = naps.take_speed().unwrap();
        // An interpreter does not reach full speed, and less than 1 % on a busy computer.
        let expected = if is_working { 0..=60 } else { 100..=100 };
        assert!(expected.contains(&speed), "{speed}");
        assert_eq!(busy == 100, is_working, "{busy}");
    }
}

/// The host had no time for the guest for a while. A processor may hold a lock, so
/// one that works gets that time in parts, and one that rests gets all of it.
#[test]
fn threads_get_the_time_that_they_missed_in_parts() {
    for (program, is_working) in [(&WORK[..], true), (&REST, false)] {
        let mut guest = Simulation::new(Time::Host, program, 10, 0);
        let machine = &mut guest.machine;
        machine.add_processor().unwrap();
        machine.use_threads().unwrap();
        machine.run(IDLE_SHARE, |_, _| {}).unwrap();
        // The clock of this test, which the runs do not follow
        let mut now = Instant::now();
        let mut naps = Naps::new(Time::Host);
        naps.wait(machine, now);
        naps.finish(machine, now);
        let mut parts = Vec::new();
        for gap in [80 * MS, Duration::ZERO, Duration::ZERO] {
            now += gap;
            naps.wait(machine, now);
            let before = machine.now();
            naps.finish(machine, now);
            parts.push((machine.now() - before) * NS_PER_TICK / 1_000_000);
        }
        let expected = if is_working { [5, 5, 5] } else { [80, 0, 0] };
        assert_eq!(parts, expected);
    }
}
