//! 6522 versatile interface adapter, through which KeyLargo talks to the PMU.
//!
//! Times are in the VIA's own ticks. Not modelled: handshakes on port A,
//! output of the timers on port B and counting of pulses.

use vblub_state::{Reader, State, StateError, Writer};

/// Ticks per second. Darwin measures the other clocks with this one.
pub const HZ: u64 = 783_360;

// Interrupt flags
const SHIFT: u8 = 1 << 2;
const TIMER_2: u8 = 1 << 5;
const TIMER_1: u8 = 1 << 6;
/// In the interrupt flags: some enabled one is set. In the enable register:
/// set bits instead of clearing them.
const ANY: u8 = 1 << 7;

// Auxiliary control register
const SHIFT_OUT: u8 = 1 << 4;
const TIMER_1_REPEATS: u8 = 1 << 6;

// Port B: the lines between VIA and PMU, asserted when low
const ACKNOWLEDGE: u8 = 1 << 3;
const REQUEST: u8 = 1 << 4;

#[derive(Default)]
struct Timer {
    latch: u16,
    /// Value at `start`
    count: u16,
    start: u64,
    /// Will set its flag when it passes zero
    running: bool,
}

impl Timer {
    fn load(&mut self, now: u64) {
        (self.count, self.start, self.running) = (self.latch, now, true);
    }

    fn counter(&self, now: u64) -> u16 {
        self.count.wrapping_sub((now - self.start) as u16)
    }

    fn expiry(&self) -> u64 {
        self.start + u64::from(self.count) + 1
    }
}

/// What the PMU does while the host requests a byte
pub trait Peripheral {
    fn receive(&mut self, byte: u8);
    fn send(&mut self) -> u8;
}

pub struct Via {
    port_a: u8,
    port_b: u8,
    direction_a: u8,
    direction_b: u8,
    timers: [Timer; 2],
    shift: u8,
    control: u8,
    peripheral_control: u8,
    flags: u8,
    enabled: u8,
}

impl Default for Via {
    fn default() -> Self {
        Self {
            port_a: 0,
            port_b: REQUEST,
            direction_a: 0,
            direction_b: REQUEST,
            timers: Default::default(),
            shift: 0,
            control: 0,
            peripheral_control: 0,
            flags: 0,
            enabled: 0,
        }
    }
}

impl Via {
    /// Sets the flags of timers that expired.
    pub fn update(&mut self, now: u64) {
        let repeats = self.control & TIMER_1_REPEATS != 0;
        for (n, flag) in [TIMER_1, TIMER_2].into_iter().enumerate() {
            let timer = &mut self.timers[n];
            if !timer.running || now < timer.expiry() {
                continue;
            }
            self.flags |= flag;
            if n == 0 && repeats {
                // It is loaded again one tick after it passed zero.
                let period = u64::from(timer.latch) + 2;
                let first = timer.expiry() + 1;
                timer.start = first + now.saturating_sub(first) / period * period;
                timer.count = timer.latch;
            } else {
                timer.running = false;
            }
        }
    }

    /// When `update` has something to do next
    pub fn deadline(&self) -> Option<u64> {
        let running = self.timers.iter().filter(|timer| timer.running);
        running.map(Timer::expiry).min()
    }

    pub fn interrupt(&self) -> bool {
        self.flags & self.enabled != 0
    }

    pub fn read(&mut self, register: u32, now: u64) -> u8 {
        self.update(now);
        let [low, high] = self.timers[usize::from(register >= 8)]
            .counter(now.max(self.timers[usize::from(register >= 8)].start))
            .to_le_bytes();
        match register {
            0 => {
                // The PMU answers a request at once.
                let acknowledge = if self.port_b & REQUEST == 0 {
                    0
                } else {
                    ACKNOWLEDGE
                };
                self.port_b & !ACKNOWLEDGE | acknowledge
            }
            1 | 15 => self.port_a,
            2 => self.direction_b,
            3 => self.direction_a,
            4 => {
                self.flags &= !TIMER_1;
                low
            }
            8 => {
                self.flags &= !TIMER_2;
                low
            }
            5 | 9 => high,
            6 => self.timers[0].latch as u8,
            7 => (self.timers[0].latch >> 8) as u8,
            10 => {
                self.flags &= !SHIFT;
                self.shift
            }
            11 => self.control,
            12 => self.peripheral_control,
            13 => self.flags | if self.interrupt() { ANY } else { 0 },
            _ => self.enabled | ANY,
        }
    }

    pub fn write(&mut self, register: u32, value: u8, now: u64, pmu: &mut impl Peripheral) {
        self.update(now);
        let timer = &mut self.timers[usize::from(register >= 8)];
        match register {
            0 => {
                let request = self.port_b & !value & REQUEST != 0;
                self.port_b = value;
                if request {
                    self.transfer(pmu);
                }
            }
            1 | 15 => self.port_a = value,
            2 => self.direction_b = value,
            3 => self.direction_a = value,
            4 | 6 | 8 => timer.latch = timer.latch & 0xff00 | u16::from(value),
            5 | 7 | 9 => {
                timer.latch = timer.latch & 0x00ff | u16::from(value) << 8;
                self.flags &= !if register == 9 { TIMER_2 } else { TIMER_1 };
                if register != 7 {
                    timer.load(now);
                }
            }
            10 => {
                self.flags &= !SHIFT;
                self.shift = value;
            }
            11 => self.control = value,
            12 => self.peripheral_control = value,
            13 => self.flags &= !value,
            _ if value & ANY != 0 => self.enabled |= value & !ANY,
            _ => self.enabled &= !value,
        }
    }

    /// The PMU moves one byte to or from the shift register.
    fn transfer(&mut self, pmu: &mut impl Peripheral) {
        if self.control & SHIFT_OUT != 0 {
            pmu.receive(self.shift);
        } else {
            self.shift = pmu.send();
        }
        self.flags |= SHIFT;
    }
}

/// Later starts of a timer cannot be, and would make sums overflow.
const LATEST: u64 = u64::MAX / 2;

impl State for Via {
    fn save(&self, to: &mut Writer) {
        let Self {
            port_a,
            port_b,
            direction_a,
            direction_b,
            timers,
            shift,
            control,
            peripheral_control,
            flags,
            enabled,
        } = self;
        to.section("via", 1, |to| {
            to.u8(*port_a);
            to.u8(*port_b);
            to.u8(*direction_a);
            to.u8(*direction_b);
            for timer in timers {
                let Timer {
                    latch,
                    count,
                    start,
                    running,
                } = timer;
                to.u16(*latch);
                to.u16(*count);
                to.u64(*start);
                to.bool(*running);
            }
            to.u8(*shift);
            to.u8(*control);
            to.u8(*peripheral_control);
            to.u8(*flags);
            to.u8(*enabled);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        let timer = |from: &mut Reader| {
            let timer = Timer {
                latch: from.u16()?,
                count: from.u16()?,
                start: from.u64()?,
                running: from.bool()?,
            };
            from.check(timer.start <= LATEST, "start of a timer")?;
            Ok(timer)
        };
        from.section("via", 1, |from, _| {
            *self = Self {
                port_a: from.u8()?,
                port_b: from.u8()?,
                direction_a: from.u8()?,
                direction_b: from.u8()?,
                timers: [timer(from)?, timer(from)?],
                shift: from.u8()?,
                control: from.u8()?,
                peripheral_control: from.u8()?,
                flags: from.u8()?,
                enabled: from.u8()?,
            };
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_state::testing;

    #[derive(Default)]
    struct Echo(Vec<u8>);

    impl Peripheral for Echo {
        fn receive(&mut self, byte: u8) {
            self.0.push(byte);
        }

        fn send(&mut self) -> u8 {
            self.0.pop().unwrap()
        }
    }

    fn set(via: &mut Via, register: u32, value: u8, now: u64) {
        via.write(register, value, now, &mut Echo::default());
    }

    #[test]
    fn single_timer_run() {
        let mut via = Via::default();
        set(&mut via, 14, ANY | TIMER_1, 100);
        set(&mut via, 4, 0x10, 100);
        set(&mut via, 5, 0x01, 100);
        assert_eq!((via.read(5, 101), via.read(4, 101)), (0x01, 0x0f));
        assert_eq!(via.deadline(), Some(100 + 0x111));
        via.update(100 + 0x110);
        assert!(!via.interrupt());
        via.update(100 + 0x111);
        assert!(via.interrupt());
        assert_eq!(via.read(13, 400), ANY | TIMER_1);
        // The counter goes on; reading it clears the flag for good.
        assert_eq!(via.read(4, 100 + 0x112), 0xfe);
        via.update(1 << 40);
        assert_eq!(via.read(13, 1 << 40), 0);
        assert_eq!(via.deadline(), None);
    }

    #[test]
    fn repeating_timer() {
        let mut via = Via::default();
        set(&mut via, 11, TIMER_1_REPEATS, 0);
        set(&mut via, 4, 8, 0);
        set(&mut via, 5, 0, 0);
        for expiry in [9, 19, 29] {
            assert_eq!(via.deadline(), Some(expiry));
            via.update(expiry);
            assert_eq!(via.read(13, expiry), TIMER_1);
            set(&mut via, 13, TIMER_1, expiry);
        }
        // Many periods late
        via.update(1005);
        assert_eq!(via.deadline(), Some(1009));
    }

    #[test]
    fn second_timer_has_its_own_flag() {
        let mut via = Via::default();
        set(&mut via, 14, ANY | TIMER_1, 0);
        set(&mut via, 8, 3, 0);
        set(&mut via, 9, 0, 0);
        assert_eq!(via.read(13, 4), TIMER_2);
        assert!(!via.interrupt());
        set(&mut via, 14, ANY | TIMER_2, 4);
        assert!(via.interrupt());
        set(&mut via, 14, TIMER_2, 4);
        assert_eq!(via.read(14, 4), ANY | TIMER_1);
        assert!(!via.interrupt());
    }

    #[test]
    fn requests_transfer_bytes() {
        let (mut via, mut pmu) = (Via::default(), Echo::default());
        assert_eq!(via.read(0, 0) & ACKNOWLEDGE, ACKNOWLEDGE);
        via.write(11, SHIFT_OUT | 0x0c, 0, &mut pmu);
        via.write(10, 0x5a, 0, &mut pmu);
        via.write(0, 0, 0, &mut pmu);
        assert_eq!(pmu.0, [0x5a]);
        assert_eq!(via.read(0, 0) & ACKNOWLEDGE, 0);
        assert_eq!(via.read(13, 0), SHIFT);
        // Only the change to low is a request.
        via.write(0, 0, 0, &mut pmu);
        via.write(0, REQUEST, 0, &mut pmu);
        assert_eq!(pmu.0, [0x5a]);
        assert_eq!(via.read(0, 0) & ACKNOWLEDGE, ACKNOWLEDGE);
        via.write(11, 0x0c, 0, &mut pmu);
        via.write(10, 0, 0, &mut pmu);
        via.write(0, 0, 0, &mut pmu);
        assert_eq!(via.read(10, 0), 0x5a);
        assert_eq!(via.read(13, 0), 0);
    }

    /// Both timers run, the first one repeatedly, and a byte is to be sent.
    fn example() -> Via {
        let mut via = Via::default();
        for (register, value) in [
            (1, 0x12),
            (2, 0x34),
            (3, 0x56),
            (11, TIMER_1_REPEATS | SHIFT_OUT),
            (12, 0x78),
            (14, ANY | TIMER_1),
            (4, 8),
            (5, 0),
            (8, 50),
            (9, 0),
            (4, 5),
            (10, 0x9a),
        ] {
            set(&mut via, register, value, 100);
        }
        via.update(110);
        via
    }

    #[test]
    fn restored_timers_run_on() {
        let mut original = example();
        let mut copy = Via::default();
        testing::transfer(&original, &mut copy);
        let mut results = [&mut original, &mut copy].map(|via| {
            let mut pmu = Echo::default();
            via.write(0, 0, 110, &mut pmu);
            assert_eq!(pmu.0, [0x9a]);
            let mut seen = vec![];
            for now in (111..180).step_by(3) {
                seen.push((via.deadline(), via.interrupt()));
                seen.extend((0..16).map(|n| (Some(via.read(n, now).into()), false)));
            }
            seen
        });
        assert_eq!(results[0].len(), 23 * 17);
        assert_eq!(std::mem::take(&mut results[0]), results[1]);
    }

    #[test]
    fn damaged_state_is_harmless() {
        testing::damage(&example(), Via::default, |via| {
            via.deadline();
            via.update(200);
            (0..16).for_each(|register| _ = via.read(register, 200));
        });
    }
}
