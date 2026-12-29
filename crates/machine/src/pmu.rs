//! The power management unit: a small processor of its own that keeps the
//! clock and switches the power.
//!
//! NetBSD's drivers for Power Macs (sys/arch/macppc/dev/pmu.c and pm_direct.h)
//! show its commands. The host sends a command with its arguments and then
//! fetches the response, one byte at a time.

use crate::{
    TIME_BASE_HZ,
    pmu_lengths::{ARGUMENTS, Length, RESPONSE},
    via::Peripheral,
};
use std::{collections::VecDeque, mem};
use vblub_state::{Reader, State, StateError, Writer};

const SET_CLOCK: u8 = 0x30;
const READ_CLOCK: u8 = 0x38;
const SET_INTERRUPT_MASK: u8 = 0x70;
const ACKNOWLEDGE_INTERRUPTS: u8 = 0x78;
const POWER_OFF: u8 = 0x7e;
const SLEEP: u8 = 0x7f;
const RESTART: u8 = 0xd0;
const READ_LID: u8 = 0xdc;
const SYSTEM_READY: u8 = 0xdf;
/// The arguments are not known. Leopard always sends the same.
const READ_FIRMWARE: u8 = 0xe8;
const READ_FAMILY: u8 = 0xea;

/// The answer to `SLEEP`. Darwin's driver repeats the command until it gets it,
/// while everything else already stands still.
const SLEEPS_SOON: u8 = 0x70;

/// Interrupt reason: a second has passed.
const SECOND: u8 = 1 << 7;

/// Release, version and family of the PMU's own program, as in `pmu-version` in the
/// device tree of a real Power Mac G4 (MDD). Leopard's driver has newer programs
/// for old PMUs and replaces theirs. If nobody answers, it takes what is on its
/// stack for the answer. Once, that looked like an old PMU, and the new program
/// arrived here as thousands of commands, one of them a restart.
const FIRMWARE: [u8; 3] = [0xd0, 0x7e, 0x0c];

/// Something the PMU cannot do by itself
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Request {
    PowerOff,
    Restart,
    /// A command that is not implemented. It gets a response of zeros.
    Unknown(u8),
}

#[derive(Default)]
pub struct Pmu {
    /// The command that is arriving, with its arguments
    command: Vec<u8>,
    response: VecDeque<u8>,
    requests: Vec<Request>,
    /// Seconds since 1904 when the time was 0
    clock: u32,
    /// Seconds of machine time
    seconds: u64,
    interrupt_mask: u8,
    /// Reasons for an interrupt, whether enabled or not
    pending: u8,
    /// The system wants to sleep, as soon as the processor stops.
    sleeps: bool,
    /// Somebody woke the machine up since then.
    wakes: bool,
}

impl Pmu {
    pub fn wake(&mut self) {
        self.wakes = true;
    }

    /// Whether the machine has to go on now
    pub fn take_wake(&mut self) -> bool {
        let wakes = self.sleeps && self.wakes;
        if wakes {
            (self.sleeps, self.wakes) = (false, false);
        }
        wakes
    }

    pub fn update(&mut self, now: u64) {
        let seconds = now / u64::from(TIME_BASE_HZ);
        if seconds != self.seconds {
            self.seconds = seconds;
            self.pending |= SECOND & self.interrupt_mask;
        }
    }

    /// When `update` has something to do next. The clock itself is always
    /// updated before it is read.
    pub fn deadline(&self) -> Option<u64> {
        (self.interrupt_mask & SECOND != 0).then(|| (self.seconds + 1) * u64::from(TIME_BASE_HZ))
    }

    pub fn interrupt(&self) -> bool {
        self.pending & self.interrupt_mask != 0
    }

    /// The same after a reset, which does not stop the clock
    pub fn restarted(&self) -> Self {
        Self {
            clock: self.clock,
            seconds: self.seconds,
            ..Self::default()
        }
    }

    /// Sets the clock to seconds since the start of 1904.
    pub fn set_clock(&mut self, time: u32) {
        self.clock = time.wrapping_sub(self.seconds as u32);
    }

    /// Lets the clock go on by some seconds in which the machine did not run.
    pub fn advance_clock(&mut self, seconds: u32) {
        self.clock = self.clock.wrapping_add(seconds);
    }

    pub fn take_requests(&mut self) -> Vec<Request> {
        mem::take(&mut self.requests)
    }

    fn execute(&mut self) {
        let message = mem::take(&mut self.command);
        let command = message[0];
        let first = if ARGUMENTS[usize::from(command)] < 0 {
            2
        } else {
            1
        };
        let arguments = &message[first..];
        let mut data = match (command, arguments) {
            (SET_CLOCK, &[a, b, c, d]) => {
                self.set_clock(u32::from_be_bytes([a, b, c, d]));
                vec![]
            }
            (READ_CLOCK, _) => {
                let time = self.clock.wrapping_add(self.seconds as u32);
                time.to_be_bytes().to_vec()
            }
            (SET_INTERRUPT_MASK, &[mask]) => {
                self.interrupt_mask = mask;
                self.pending &= mask;
                vec![]
            }
            (ACKNOWLEDGE_INTERRUPTS, _) => vec![mem::take(&mut self.pending)],
            // The argument is a password against accidents.
            (POWER_OFF, b"MATT") => {
                self.requests.push(Request::PowerOff);
                vec![]
            }
            (SLEEP, b"MATT") => {
                (self.sleeps, self.wakes) = (true, false);
                vec![SLEEPS_SOON]
            }
            (RESTART, _) => {
                self.requests.push(Request::Restart);
                vec![]
            }
            // Open; bit 0 would mean closed. Mac OS 9.2.2 refuses to sleep because of
            // this, with a message. That is better than what follows if the lid is
            // closed: with a Radeon the screen went black for ever, and `SLEEP` never came.
            (READ_LID, _) => vec![0],
            (SYSTEM_READY, _) => vec![],
            (READ_FIRMWARE, _) => FIRMWARE.to_vec(),
            (READ_FAMILY, _) => vec![FIRMWARE[2]],
            _ => {
                self.requests.push(Request::Unknown(command));
                vec![]
            }
        };
        self.response.clear();
        match RESPONSE[usize::from(command)] {
            0.. => data.resize(RESPONSE[usize::from(command)] as usize, 0),
            _ => self.response.push_back(data.len() as u8),
        }
        self.response.extend(data);
    }
}

/// Length of the command that starts like this, if that is known already
fn complete_length(command: &[u8]) -> Option<usize> {
    let length: Length = ARGUMENTS[usize::from(*command.first()?)];
    if length < 0 {
        command.get(1).map(|count| 2 + usize::from(*count))
    } else {
        Some(1 + length as usize)
    }
}

impl Peripheral for Pmu {
    fn receive(&mut self, byte: u8) {
        // A new command replaces a response that nobody fetched.
        self.response.clear();
        self.command.push(byte);
        if complete_length(&self.command) == Some(self.command.len()) {
            self.execute();
        }
    }

    fn send(&mut self) -> u8 {
        self.command.clear();
        self.response.pop_front().unwrap_or(0)
    }
}

/// A command or a response: two bytes and up to 255 more
const MAX_MESSAGE: usize = 257;
/// The board takes them after each access, so there are never many.
const MAX_REQUESTS: usize = 16;
/// So far away that calculations with the time cannot overflow
const LATEST_SECOND: u64 = u64::MAX / TIME_BASE_HZ as u64 / 2;

impl State for Pmu {
    fn save(&self, to: &mut Writer) {
        let Self {
            command,
            response,
            requests,
            clock,
            seconds,
            interrupt_mask,
            pending,
            sleeps,
            wakes,
        } = self;
        to.section("power-management", 1, |to| {
            to.bytes(command);
            to.bytes(&response.iter().copied().collect::<Vec<_>>());
            to.count(requests.len());
            for request in requests {
                let (kind, command) = match *request {
                    Request::PowerOff => (0, 0),
                    Request::Restart => (1, 0),
                    Request::Unknown(command) => (2, command),
                };
                to.u8(kind);
                to.u8(command);
            }
            to.u32(*clock);
            to.u64(*seconds);
            to.u8(*interrupt_mask);
            to.u8(*pending);
            to.bool(*sleeps);
            to.bool(*wakes);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("power-management", 1, |from, _| {
            let command = from.bytes(MAX_MESSAGE)?;
            // Otherwise it would never end.
            let arrives = complete_length(&command).is_none_or(|length| command.len() < length);
            from.check(arrives, "command")?;
            let response = from.bytes(MAX_MESSAGE)?.into();
            let mut requests = Vec::new();
            for _ in 0..from.count(MAX_REQUESTS)? {
                requests.push(match (from.u8()?, from.u8()?) {
                    (0, _) => Request::PowerOff,
                    (1, _) => Request::Restart,
                    (2, command) => Request::Unknown(command),
                    _ => return Err(from.invalid("request")),
                });
            }
            *self = Self {
                command,
                response,
                requests,
                clock: from.u32()?,
                seconds: from.u64()?,
                interrupt_mask: from.u8()?,
                pending: from.u8()?,
                sleeps: from.bool()?,
                wakes: from.bool()?,
            };
            from.check(self.seconds <= LATEST_SECOND, "time")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_state::testing;

    fn exchange(pmu: &mut Pmu, message: &[u8], length: usize) -> Vec<u8> {
        message.iter().for_each(|&byte| pmu.receive(byte));
        assert_eq!(pmu.response.len(), length, "{message:x?}");
        (0..length).map(|_| pmu.send()).collect()
    }

    #[test]
    fn clock_runs() {
        let mut pmu = Pmu::default();
        pmu.update(10 * u64::from(TIME_BASE_HZ));
        exchange(&mut pmu, &[SET_CLOCK, 0x12, 0x34, 0x56, 0x78], 0);
        pmu.update(13 * u64::from(TIME_BASE_HZ) - 1);
        assert_eq!(
            exchange(&mut pmu, &[READ_CLOCK], 4),
            [0x12, 0x34, 0x56, 0x7a]
        );
        pmu.advance_clock(0x100);
        assert_eq!(
            exchange(&mut pmu, &[READ_CLOCK], 4),
            [0x12, 0x34, 0x57, 0x7a]
        );
    }

    #[test]
    fn seconds_interrupt_if_enabled() {
        let second = u64::from(TIME_BASE_HZ);
        let mut pmu = Pmu::default();
        pmu.update(second);
        assert!(!pmu.interrupt() && pmu.deadline().is_none());
        exchange(&mut pmu, &[SET_INTERRUPT_MASK, SECOND], 0);
        assert!(!pmu.interrupt());
        assert_eq!(pmu.deadline(), Some(2 * second));
        pmu.update(2 * second);
        assert!(pmu.interrupt());
        // The length comes first, and reading it ends the interrupt.
        assert_eq!(
            exchange(&mut pmu, &[ACKNOWLEDGE_INTERRUPTS], 2),
            [1, SECOND]
        );
        assert!(!pmu.interrupt());
        assert_eq!(exchange(&mut pmu, &[ACKNOWLEDGE_INTERRUPTS], 2), [1, 0]);
    }

    /// The number of bytes comes first. Leopard believes it even if it is 0.
    #[test]
    fn firmware_is_known() {
        let mut pmu = Pmu::default();
        let answer = exchange(&mut pmu, &[READ_FIRMWARE, 0x80, 2, 3], 4);
        assert_eq!(answer, [3, 0xd0, 0x7e, 0x0c]);
        assert!(pmu.take_requests().is_empty());
    }

    /// Mac OS 9.2.2 does not come back from sleep, and does not try it like this.
    #[test]
    fn lid_is_open() {
        assert_eq!(exchange(&mut Pmu::default(), &[READ_LID], 1), [0]);
    }

    #[test]
    fn power_off_needs_the_password() {
        let mut pmu = Pmu::default();
        exchange(&mut pmu, b"\x7eMATE", 1);
        assert_eq!(pmu.take_requests(), [Request::Unknown(POWER_OFF)]);
        exchange(&mut pmu, b"\x7eMATT", 1);
        assert_eq!(pmu.take_requests(), [Request::PowerOff]);
    }

    #[test]
    fn sleep_ends_once() {
        let mut pmu = Pmu::default();
        pmu.wake();
        assert_eq!(exchange(&mut pmu, b"\x7fMATT", 1), [0x70]);
        assert!(pmu.sleeps && !pmu.take_wake());
        pmu.wake();
        let mut other = Pmu::default();
        testing::transfer(&pmu, &mut other);
        assert!(other.take_wake() && !other.sleeps && !other.take_wake());
    }

    /// Whatever the length of a command, the next one is understood.
    #[test]
    fn every_command_keeps_the_protocol_in_step() {
        let mut pmu = Pmu::default();
        for command in 0..=255u8 {
            pmu.receive(command);
            let count = match ARGUMENTS[usize::from(command)] {
                length @ 0.. => length,
                _ => {
                    pmu.receive(3);
                    3
                }
            };
            (0..count).for_each(|_| pmu.receive(0xee));
            assert!(pmu.command.is_empty(), "{command:#x}");
            assert_eq!(exchange(&mut pmu, &[READ_FAMILY], 1), [FIRMWARE[2]]);
        }
    }

    #[test]
    fn state_continues_inside_a_message() {
        let mut pmu = Pmu::default();
        pmu.update(10 * u64::from(TIME_BASE_HZ));
        let messages: [(&[u8], usize); 5] = [
            (&[SET_CLOCK, 0x12, 0x34, 0x56, 0x78], 0),
            (&[SET_INTERRUPT_MASK, SECOND], 0),
            (&[READ_CLOCK], 4),
            (&[ACKNOWLEDGE_INTERRUPTS], 2),
            (b"\x7eMATE", 1),
        ];
        for (n, (message, length)) in (11..).zip(messages) {
            pmu.update(n * u64::from(TIME_BASE_HZ));
            let mut other = Pmu::default();
            for &byte in message {
                testing::transfer(&pmu, &mut other);
                pmu.receive(byte);
                other.receive(byte);
            }
            for _ in 0..length {
                testing::transfer(&pmu, &mut other);
                assert_eq!(pmu.send(), other.send());
            }
            assert_eq!(pmu.interrupt(), other.interrupt());
            assert_eq!(pmu.deadline(), other.deadline());
            testing::transfer(&pmu, &mut other);
            assert_eq!(pmu.take_requests(), other.take_requests());
        }
    }

    #[test]
    fn damaged_state_is_refused() {
        // While a command arrives, and while there is a response
        for message in [
            &[SET_CLOCK, 1, 2][..],
            &[SET_INTERRUPT_MASK, SECOND, 0xee, 0],
        ] {
            let mut pmu = Pmu::default();
            message.iter().for_each(|&byte| pmu.receive(byte));
            testing::damage(&pmu, Pmu::default, |pmu| {
                _ = (pmu.interrupt(), pmu.deadline());
                pmu.update(5 * u64::from(TIME_BASE_HZ));
                pmu.receive(READ_CLOCK);
                (0..300).for_each(|_| pmu.receive(0));
                pmu.send();
            });
        }
    }
}
