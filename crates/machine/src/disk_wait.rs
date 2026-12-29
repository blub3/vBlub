//! What the machine tells when the guest gets no answer from a hard disk.
//!
//! That happened once, in a long trial with two processors, and nobody could say
//! afterwards where the answer got lost. So this has the state of everything
//! between the disk and the processors at that moment, but nothing of what the
//! guest reads or writes.

use std::fmt;
use vblub_state::{Reader, StateError, Writer};

/// How the machine runs its processors
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Processors {
    #[default]
    One,
    Turns,
    Threads,
}

/// What a disk does with the command
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Progress {
    /// It has ended the command.
    #[default]
    Ended,
    /// The image is read or written.
    Busy,
    /// Data have to go to the guest or come from there.
    Transfer,
}

/// What the thread of a drive does
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum ThreadState {
    /// There is none.
    #[default]
    None,
    WaitsForWork,
    Works,
    /// The work is done, and it tells the machine about that.
    Tells,
    Gone,
}

/// The state of a source in the interrupt controller
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct SourceState {
    pub is_masked: bool,
    /// The device asks for attention with its line.
    pub is_asserted: bool,
    /// Processors that still have to take an edge, one bit each
    pub latched: u8,
    /// A processor took it and did not end it yet.
    pub is_handled: bool,
}

/// What a processor does for the interrupt controller
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Attention {
    /// Only more urgent interrupts reach it.
    pub priority: u8,
    /// The source that it handles
    pub handles: Option<u8>,
    /// An interrupt waits for it.
    pub is_asked: bool,
}

/// A command of a hard disk whose end the guest has not seen for a long time, or
/// that it has given up
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct DiskWait {
    pub processors: Processors,
    pub command: u8,
    /// When the guest gave it, in milliseconds of the machine's time
    pub since: u32,
    /// For how many milliseconds it has waited
    pub waited: u32,
    /// The guest resets the disk now.
    pub is_given_up: bool,

    pub progress: Progress,
    pub status: u8,
    pub error: u8,
    /// The disk has an interrupt that the guest has not seen.
    pub has_interrupt: bool,
    /// The guest has told the drives not to interrupt.
    pub interrupts_are_off: bool,
    pub thread: ThreadState,
    /// A drive has finished something that the machine has not looked at.
    pub has_news: bool,

    /// Of the DMA channel, with `RUN` and `ACTIVE`
    pub channel_status: u32,
    /// Its place in the list, the first word there, and what the channel wrote at
    /// the end of the descriptor before
    pub descriptor: [u32; 3],

    pub disk_source: SourceState,
    pub channel_source: SourceState,
    pub attention: [Attention; 2],
}

impl DiskWait {
    pub(crate) fn save(&self, to: &mut Writer) {
        let Self {
            processors,
            command,
            since,
            waited,
            is_given_up,
            progress,
            status,
            error,
            has_interrupt,
            interrupts_are_off,
            thread,
            has_news,
            channel_status,
            descriptor,
            disk_source,
            channel_source,
            attention,
        } = *self;
        to.u8s(&[processors as u8, progress as u8, thread as u8]);
        to.u8s(&[command, status, error]);
        to.u32s(&[since, waited, channel_status]);
        to.u32s(&descriptor);
        for value in [is_given_up, has_interrupt, interrupts_are_off, has_news] {
            to.bool(value);
        }
        for source in [disk_source, channel_source] {
            to.bool(source.is_masked);
            to.bool(source.is_asserted);
            to.u8(source.latched);
            to.bool(source.is_handled);
        }
        for one in attention {
            to.u8(one.priority);
            to.option(one.handles, |to, source| to.u8(source));
            to.bool(one.is_asked);
        }
    }

    pub(crate) fn restore(from: &mut Reader) -> Result<Self, StateError> {
        fn one_of<T: Copy>(from: &mut Reader, all: &[T]) -> Result<T, StateError> {
            let number = usize::from(from.u8()?);
            let found = all.get(number).copied();
            found.ok_or_else(|| from.invalid("wait for a disk"))
        }
        use ThreadState::{Gone, None, Tells, WaitsForWork, Works};
        let mut wait = Self {
            processors: one_of(
                from,
                &[Processors::One, Processors::Turns, Processors::Threads],
            )?,
            progress: one_of(from, &[Progress::Ended, Progress::Busy, Progress::Transfer])?,
            thread: one_of(from, &[None, WaitsForWork, Works, Tells, Gone])?,
            command: from.u8()?,
            status: from.u8()?,
            error: from.u8()?,
            since: from.u32()?,
            waited: from.u32()?,
            channel_status: from.u32()?,
            descriptor: from.u32s()?,
            is_given_up: from.bool()?,
            has_interrupt: from.bool()?,
            interrupts_are_off: from.bool()?,
            has_news: from.bool()?,
            ..Self::default()
        };
        for source in [&mut wait.disk_source, &mut wait.channel_source] {
            *source = SourceState {
                is_masked: from.bool()?,
                is_asserted: from.bool()?,
                latched: from.u8()?,
                is_handled: from.bool()?,
            };
        }
        for one in &mut wait.attention {
            *one = Attention {
                priority: from.u8()?,
                handles: from.option(Reader::u8)?,
                is_asked: from.bool()?,
            };
        }
        Ok(wait)
    }
}

impl fmt::Display for SourceState {
    fn fmt(&self, to: &mut fmt::Formatter) -> fmt::Result {
        let masked = if self.is_masked { "masked" } else { "enabled" };
        let line = if self.is_asserted { "on" } else { "off" };
        write!(to, "{masked}, line {line}")?;
        if self.latched != 0 {
            write!(to, ", edge for {:#b}", self.latched)?;
        }
        write!(to, "{}", if self.is_handled { ", handled" } else { "" })
    }
}

impl fmt::Display for DiskWait {
    fn fmt(&self, to: &mut fmt::Formatter) -> fmt::Result {
        let seconds = |ms| f64::from(ms) / 1000.0;
        let yes = |is_so, text| if is_so { text } else { "" };
        write!(
            to,
            "command {:#04x} given at {:.1} s, {:.1} s ago{}; processors: {:?}; disk: {:?}, \
             status {:#04x}, error {:#04x}{}{}, thread {:?}{}",
            self.command,
            seconds(self.since),
            seconds(self.waited),
            yes(self.is_given_up, ", the guest resets the disk"),
            self.processors,
            self.progress,
            self.status,
            self.error,
            yes(self.has_interrupt, ", interrupt"),
            yes(self.interrupts_are_off, ", interrupts off"),
            self.thread,
            yes(self.has_news, " with news"),
        )?;
        let [place, first, before] = self.descriptor;
        write!(
            to,
            "; DMA: status {:#06x}, at {place:#x}: {first:#010x}, result before {before:#010x}",
            self.channel_status
        )?;
        write!(
            to,
            "; interrupt of the disk: {}; of the DMA: {}",
            self.disk_source, self.channel_source
        )?;
        for (n, one) in self.attention.iter().enumerate() {
            write!(to, "; processor {n}: priority {}", one.priority)?;
            if let Some(source) = one.handles {
                write!(to, ", handles {source:#x}")?;
            }
            write!(to, "{}", yes(one.is_asked, ", asked"))?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_state::{State, testing};

    /// As when the interrupt of the disk stays masked
    const WAIT: DiskWait = DiskWait {
        processors: Processors::Threads,
        command: 0xc8,
        since: 84_300,
        waited: 30_040,
        is_given_up: true,
        progress: Progress::Ended,
        status: 0x50,
        error: 0,
        has_interrupt: true,
        interrupts_are_off: false,
        thread: ThreadState::WaitsForWork,
        has_news: false,
        channel_status: 0x8400,
        descriptor: [0x135_aa10, 0x7000_0000, 0x8400_0000],
        disk_source: SourceState {
            is_masked: true,
            is_asserted: true,
            latched: 0,
            is_handled: false,
        },
        channel_source: SourceState {
            is_masked: false,
            is_asserted: false,
            latched: 1,
            is_handled: true,
        },
        attention: [
            Attention {
                priority: 0,
                handles: Some(2),
                is_asked: false,
            },
            Attention {
                priority: 15,
                handles: None,
                is_asked: true,
            },
        ],
    };

    #[test]
    fn a_wait_says_everything_in_one_line() {
        assert_eq!(
            WAIT.to_string(),
            "command 0xc8 given at 84.3 s, 30.0 s ago, the guest resets the disk; \
             processors: Threads; disk: Ended, status 0x50, error 0x00, interrupt, \
             thread WaitsForWork; DMA: status 0x8400, at 0x135aa10: 0x70000000, \
             result before 0x84000000; interrupt of the disk: masked, line on; \
             of the DMA: enabled, line off, edge for 0b1, handled; \
             processor 0: priority 0, handles 0x2; processor 1: priority 15, asked"
        );
    }

    struct Saved(DiskWait);

    impl State for Saved {
        fn save(&self, to: &mut Writer) {
            to.section("wait", 1, |to| self.0.save(to));
        }

        fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
            self.0 = from.section("wait", 1, |from, _| DiskWait::restore(from))?;
            Ok(())
        }
    }

    #[test]
    fn a_wait_is_saved() {
        let busy = DiskWait {
            progress: Progress::Busy,
            thread: ThreadState::Gone,
            interrupts_are_off: true,
            has_news: true,
            error: 4,
            is_given_up: false,
            processors: Processors::Turns,
            ..WAIT
        };
        for wait in [WAIT, busy] {
            let mut other = Saved(DiskWait::default());
            testing::transfer(&Saved(wait), &mut other);
            assert_eq!(other.0, wait);
        }
        testing::damage(&Saved(WAIT), || Saved(DiskWait::default()), |_| ());
    }
}
