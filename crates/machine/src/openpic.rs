//! KeyLargo's interrupt controller (Open PIC Register Interface, revision
//! 1.2). Darwin's AppleMPIC driver shows how it is used.
//!
//! The timers keep what is written, but they never count, and starting one is
//! reported as an unknown register. No system here starts one: Mac OS 9 only masks
//! them, and Darwin's AppleKeyLargo saves and writes back their registers when
//! the machine sleeps. Its source and AppleMPIC's name the registers.

use crate::{
    board::{Access, Outcome},
    disk_wait::{Attention, SourceState},
};
use vblub_state::{Reader, State, StateError, Writer};

pub const SOURCES: usize = 64;
/// Interrupts that processors send to each other
const MESSAGES: usize = 4;
/// Of one processor. There are only 16 priorities, and each has to be higher than
/// the last one.
const MAX_IN_SERVICE: usize = SOURCES + MESSAGES;
const CPUS: usize = 2;
const TIMERS: usize = 4;

const MASKED: u32 = 1 << 31;
const ACTIVE: u32 = 1 << 30;
const LEVEL: u32 = 1 << 22;
/// Mask, polarity, sense, priority and vector
const WRITABLE: u32 = 0x80cf_00ff;
const RESET: u32 = 1 << 31;
const LOWEST_TASK_PRIORITY: u32 = 15;

#[derive(Clone, Copy)]
struct Source {
    /// Vector and priority register
    control: u32,
    /// Processors to interrupt, one bit each
    destination: u32,
    /// The device asserts its line.
    line: bool,
    /// Processors that still have to take an edge or a message
    latched: u32,
    /// A processor took it and did not finish yet.
    in_service: bool,
}

impl Source {
    const IDLE: Self = Self {
        control: MASKED,
        destination: 0,
        line: false,
        latched: 0,
        in_service: false,
    };

    fn priority(&self) -> u32 {
        self.control >> 16 & 15
    }

    /// Processors for which the source asks for attention
    fn waiting(&self) -> u32 {
        if self.control & LEVEL != 0 && self.line {
            self.destination
        } else {
            self.latched
        }
    }

    fn read_control(&self) -> u32 {
        let active = self.in_service || self.waiting() != 0;
        self.control | if active { ACTIVE } else { 0 }
    }
}

/// The registers of a timer that stands
#[derive(Clone, Copy, PartialEq, Eq)]
struct Timer {
    base_count: u32,
    /// Vector and priority register
    control: u32,
    destination: u32,
}

/// In the base count: the timer does not count. Not checked against a
/// document: the position of this bit, and that it is set after a reset.
const STANDS: u32 = 1 << 31;

impl Timer {
    const IDLE: Self = Self {
        base_count: STANDS,
        control: MASKED,
        destination: 0,
    };
}

#[derive(Clone, Default)]
struct Processor {
    task_priority: u32,
    /// Sources it handles, the most urgent last
    in_service: Vec<usize>,
}

pub struct InterruptController {
    /// Device lines, then messages between processors
    sources: [Source; SOURCES + MESSAGES],
    processors: [Processor; CPUS],
    /// Whether the machine has the second one. Its registers are there anyway.
    has_second: bool,
    configuration: u32,
    spurious_vector: u32,
    timers: [Timer; TIMERS],
    /// What software notes about the speed of the timers
    timer_frequency: u32,
    /// The answer of `requests`, until something changes. Devices ask for it
    /// far more often than that, and finding it takes a while. Processors do not
    /// ask here, see `Board::interrupts`. So who asks and who changes something
    /// has the devices locked, also if processors run at the same time.
    requests: Option<u32>,
}

impl Default for InterruptController {
    fn default() -> Self {
        let processor = Processor {
            task_priority: LOWEST_TASK_PRIORITY,
            in_service: Vec::new(),
        };
        Self {
            sources: [Source::IDLE; SOURCES + MESSAGES],
            processors: [processor.clone(), processor],
            has_second: false,
            configuration: 0,
            spurious_vector: 0xff,
            timers: [Timer::IDLE; TIMERS],
            timer_frequency: 0,
            requests: None,
        }
    }
}

impl InterruptController {
    pub fn for_processors(has_second: bool) -> Self {
        Self {
            has_second,
            ..Self::default()
        }
    }

    pub fn has_second(&self) -> bool {
        self.has_second
    }

    /// Tells the state of a device's interrupt line.
    pub fn set_line(&mut self, source: usize, asserted: bool) {
        let source = &mut self.sources[source];
        if asserted == source.line {
            return;
        }
        if asserted && source.control & LEVEL == 0 {
            source.latched = source.destination;
        }
        source.line = asserted;
        self.requests = None;
    }

    /// The source that a processor should handle now
    fn most_urgent(&self, cpu: usize) -> Option<usize> {
        let processor = &self.processors[cpu];
        let current = processor.in_service.last();
        let floor = current
            .map_or(0, |&n| self.sources[n].priority())
            .max(processor.task_priority);
        let candidates = self.sources.iter().enumerate().filter(|(_, source)| {
            source.waiting() >> cpu & 1 != 0
                && source.control & MASKED == 0
                && !source.in_service
                && source.priority() > floor
        });
        // Of equal priorities the first source wins.
        candidates
            .rev()
            .max_by_key(|(_, source)| source.priority())
            .map(|(n, _)| n)
    }

    /// Processors whose interrupt input is asserted, one bit each
    pub fn requests(&mut self) -> u32 {
        match self.requests {
            Some(requests) => requests,
            None => {
                let requests = self.find_requests();
                self.requests = Some(requests);
                requests
            }
        }
    }

    /// The same without the kept answer
    pub fn find_requests(&self) -> u32 {
        (0..CPUS)
            .filter(|&cpu| self.most_urgent(cpu).is_some())
            .fold(0, |bits, cpu| bits | 1 << cpu)
    }

    pub fn source_state(&self, source: usize) -> SourceState {
        let source = &self.sources[source];
        SourceState {
            is_masked: source.control & MASKED != 0,
            is_asserted: source.line,
            latched: source.latched as u8,
            is_handled: source.in_service,
        }
    }

    /// What the processors do
    pub fn attention(&self) -> [Attention; CPUS] {
        std::array::from_fn(|cpu| {
            let processor = &self.processors[cpu];
            Attention {
                priority: processor.task_priority as u8,
                handles: processor.in_service.last().map(|&source| source as u8),
                is_asked: self.most_urgent(cpu).is_some(),
            }
        })
    }

    fn acknowledge(&mut self, cpu: usize) -> u32 {
        // Without the limit, a guest that changes priorities and ends nothing could
        // go on for ever.
        if self.processors[cpu].in_service.len() >= MAX_IN_SERVICE {
            return self.spurious_vector;
        }
        let Some(n) = self.most_urgent(cpu) else {
            return self.spurious_vector;
        };
        self.requests = None;
        let source = &mut self.sources[n];
        if n < SOURCES {
            // The first processor to ask gets it.
            source.latched = 0;
            source.in_service = true;
        } else {
            // A message goes to every processor it was sent to.
            source.latched &= !(1 << cpu);
        }
        self.processors[cpu].in_service.push(n);
        source.control & 0xff
    }

    fn end(&mut self, cpu: usize) {
        if let Some(n) = self.processors[cpu].in_service.pop() {
            self.sources[n].in_service = false;
        }
    }

    pub fn access(&mut self, offset: u32, access: Access) -> Outcome {
        // All registers are 32-bit little-endian, 16 bytes apart.
        if !offset.is_multiple_of(16) {
            return Outcome::UnknownRegister;
        }
        let known = match access {
            Access::Read(data) => {
                let value = self.read(offset);
                match <&mut [u8; 4]>::try_from(data) {
                    Ok(data) => {
                        *data = value.unwrap_or(0).to_le_bytes();
                        value.is_some()
                    }
                    Err(_) => false,
                }
            }
            Access::Write(data) => match data.try_into() {
                Ok(data) => self.write(offset, u32::from_le_bytes(data)),
                Err(_) => false,
            },
        };
        if known {
            Outcome::Done
        } else {
            Outcome::UnknownRegister
        }
    }

    fn read(&mut self, offset: u32) -> Option<u32> {
        if let Some((cpu, register)) = processor_register(offset) {
            return match register {
                0x80 => Some(self.processors[cpu].task_priority),
                0x90 => Some(cpu as u32),
                0xa0 => Some(self.acknowledge(cpu)),
                0xb0 => Some(0),
                _ => None,
            };
        }
        if let Some((n, is_destination)) = source_register(offset) {
            let source = &self.sources[n];
            return Some(if is_destination {
                source.destination
            } else {
                source.read_control()
            });
        }
        match offset {
            // Features: the last source, the last processor, version 1.2
            0x1000 => Some((SOURCES as u32 - 1) << 16 | u32::from(self.has_second) << 8 | 2),
            0x1020 => Some(self.configuration),
            // Vendor
            0x1080 => Some(0),
            0x10a0..=0x10d0 => Some(self.sources[message(offset, 0x10a0)].read_control()),
            0x10e0 => Some(self.spurious_vector),
            0x10f0 => Some(self.timer_frequency),
            _ => {
                let (n, register) = timer_register(offset)?;
                let timer = &self.timers[n];
                Some(match register {
                    // The current count
                    0 => 0,
                    0x10 => timer.base_count,
                    0x20 => timer.control,
                    _ => timer.destination,
                })
            }
        }
    }

    fn write(&mut self, offset: u32, value: u32) -> bool {
        self.requests = None;
        if let Some((cpu, register)) = processor_register(offset) {
            match register {
                0x40..=0x70 => {
                    let targets = value & ((1 << CPUS) - 1);
                    self.sources[message(register, 0x40)].latched |= targets;
                }
                0x80 => self.processors[cpu].task_priority = value & 15,
                0xb0 => self.end(cpu),
                _ => return false,
            }
            return true;
        }
        if let Some((n, is_destination)) = source_register(offset) {
            let source = &mut self.sources[n];
            if is_destination {
                source.destination = value & ((1 << CPUS) - 1);
            } else {
                source.control = value & WRITABLE;
            }
            return true;
        }
        match offset {
            0x1020 if value & RESET != 0 => self.reset(),
            0x1020 => self.configuration = value,
            0x10a0..=0x10d0 => {
                // Messages have neither polarity nor sense.
                let control = value & WRITABLE & !(LEVEL | 1 << 23);
                self.sources[message(offset, 0x10a0)].control = control;
            }
            0x10e0 => self.spurious_vector = value & 0xff,
            0x10f0 => self.timer_frequency = value,
            _ => {
                let Some((n, register)) = timer_register(offset) else {
                    return false;
                };
                let timer = &mut self.timers[n];
                match register {
                    // The current count is only for reading.
                    0 => {}
                    0x10 => {
                        timer.base_count = value;
                        return value & STANDS != 0;
                    }
                    // Like messages
                    0x20 => timer.control = value & WRITABLE & !(LEVEL | 1 << 23),
                    _ => timer.destination = value & ((1 << CPUS) - 1),
                }
            }
        }
        true
    }

    /// Forgets everything but the state of the lines, at once.
    fn reset(&mut self) {
        let lines = self.sources.map(|source| source.line);
        *self = Self::for_processors(self.has_second);
        for (source, line) in self.sources.iter_mut().zip(lines) {
            source.line = line;
        }
    }
}

/// Index of a message among the sources
fn message(offset: u32, first: u32) -> usize {
    SOURCES + ((offset - first) / 16) as usize
}

/// Timer and register of an offset
fn timer_register(offset: u32) -> Option<(usize, u32)> {
    let offset = offset.checked_sub(0x1100)?;
    let timer = (offset / 64) as usize;
    (timer < TIMERS).then_some((timer, offset % 64))
}

/// Processor and register of an offset in the per-processor area
fn processor_register(offset: u32) -> Option<(usize, u32)> {
    let offset = offset.checked_sub(0x2_0000)?;
    let cpu = (offset >> 12) as usize;
    (cpu < CPUS).then_some((cpu, offset & 0xfff))
}

/// Source of an offset, and whether it means the destination register
fn source_register(offset: u32) -> Option<(usize, bool)> {
    let offset = offset.checked_sub(0x1_0000)?;
    let source = (offset / 32) as usize;
    (source < SOURCES).then_some((source, offset & 16 != 0))
}

impl State for InterruptController {
    fn save(&self, to: &mut Writer) {
        let Self {
            sources,
            processors,
            // The machine knows it.
            has_second: _,
            configuration,
            spurious_vector,
            timers,
            timer_frequency,
            // Found again when needed
            requests: _,
        } = self;
        // Older programs can read what does not use the timers.
        let is_plain = *timers == [Timer::IDLE; TIMERS] && *timer_frequency == 0;
        let version = if is_plain { 1 } else { 2 };
        to.section("interrupt-controller", version, |to| {
            for source in sources {
                let Source {
                    control,
                    destination,
                    line,
                    latched,
                    in_service,
                } = source;
                to.u32(*control);
                to.u32(*destination);
                to.bool(*line);
                to.u32(*latched);
                to.bool(*in_service);
            }
            for processor in processors {
                let Processor {
                    task_priority,
                    in_service,
                } = processor;
                to.u32(*task_priority);
                to.count(in_service.len());
                in_service.iter().for_each(|source| to.count(*source));
            }
            to.u32(*configuration);
            to.u32(*spurious_vector);
            if version == 2 {
                for timer in timers {
                    let Timer {
                        base_count,
                        control,
                        destination,
                    } = timer;
                    [base_count, control, destination]
                        .into_iter()
                        .for_each(|value| to.u32(*value));
                }
                to.u32(*timer_frequency);
            }
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.requests = None;
        from.section("interrupt-controller", 2, |from, version| {
            for source in &mut self.sources {
                *source = Source {
                    control: from.u32()?,
                    destination: from.u32()?,
                    line: from.bool()?,
                    latched: from.u32()?,
                    in_service: from.bool()?,
                };
            }
            for processor in &mut self.processors {
                *processor = Processor {
                    task_priority: from.u32()?,
                    in_service: Vec::new(),
                };
                for _ in 0..from.count(MAX_IN_SERVICE)? {
                    let source = from.count(self.sources.len() - 1)?;
                    processor.in_service.push(source);
                }
            }
            self.configuration = from.u32()?;
            self.spurious_vector = from.u32()?;
            (self.timers, self.timer_frequency) = ([Timer::IDLE; TIMERS], 0);
            if version == 2 {
                for timer in &mut self.timers {
                    *timer = Timer {
                        base_count: from.u32()?,
                        control: from.u32()?,
                        destination: from.u32()?,
                    };
                }
                self.timer_frequency = from.u32()?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_state::testing;

    const ACKNOWLEDGE: u32 = 0x2_00a0;
    const END: u32 = 0x2_00b0;
    const SPURIOUS: u32 = 0xff;

    fn read(pic: &mut InterruptController, offset: u32) -> u32 {
        let mut data = [0; 4];
        let outcome = pic.access(offset, Access::Read(&mut data));
        assert!(matches!(outcome, Outcome::Done), "{offset:#x}");
        u32::from_le_bytes(data)
    }

    fn write(pic: &mut InterruptController, offset: u32, value: u32) {
        let outcome = pic.access(offset, Access::Write(&value.to_le_bytes()));
        assert!(matches!(outcome, Outcome::Done), "{offset:#x}");
    }

    /// Two messages in turn, each with a higher priority than the last one had when the
    /// guest looks
    #[test]
    fn interrupts_that_never_end_have_a_limit() {
        let mut pic = InterruptController::default();
        write(&mut pic, 0x2_0080, 0);
        for n in 0..1 << 16 {
            let (new, old) = (n % 2, (n + 1) % 2);
            write(&mut pic, 0x10a0 + 16 * old, 1 << 16);
            write(&mut pic, 0x10a0 + 16 * new, 2 << 16);
            write(&mut pic, 0x2_0040 + 16 * new, 1);
            read(&mut pic, ACKNOWLEDGE);
        }
        let count = pic.processors[0].in_service.len();
        assert!(count <= SOURCES + MESSAGES, "{count} at the same time");
    }

    /// A controller ready for interrupts, with sources (number, priority) that
    /// use their number as vector
    fn controller(sources: &[(u32, u32)], sense: u32) -> InterruptController {
        let mut pic = InterruptController::default();
        write(&mut pic, 0x2_0080, 0);
        for (n, priority) in sources {
            write(&mut pic, 0x1_0010 + n * 32, 1);
            write(&mut pic, 0x1_0000 + n * 32, sense | priority << 16 | n);
        }
        pic
    }

    #[test]
    fn level_interrupts_stay_until_the_device_is_served() {
        let mut pic = controller(&[(37, 8)], LEVEL);
        assert_eq!(pic.requests(), 0);
        pic.set_line(37, true);
        assert_eq!(pic.requests(), 1);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), 37);
        assert_eq!(pic.requests(), 0);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), SPURIOUS);
        assert_ne!(read(&mut pic, 0x1_0000 + 37 * 32) & ACTIVE, 0);
        write(&mut pic, END, 0);
        assert_eq!(pic.requests(), 1);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), 37);
        pic.set_line(37, false);
        write(&mut pic, END, 0);
        assert_eq!(pic.requests(), 0);
        assert_eq!(read(&mut pic, 0x1_0000 + 37 * 32) & ACTIVE, 0);
    }

    #[test]
    fn edges_are_remembered_once() {
        let mut pic = controller(&[(5, 8)], 0);
        pic.set_line(5, true);
        pic.set_line(5, false);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), 5);
        // Another one while the first is handled
        pic.set_line(5, true);
        assert_eq!(pic.requests(), 0);
        write(&mut pic, END, 0);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), 5);
        write(&mut pic, END, 0);
        assert_eq!(pic.requests(), 0);
    }

    #[test]
    fn urgent_interrupts_come_first_and_interrupt_others() {
        let mut pic = controller(&[(3, 8), (4, 8), (9, 12)], LEVEL);
        pic.set_line(4, true);
        pic.set_line(3, true);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), 3);
        assert_eq!(pic.requests(), 0);
        pic.set_line(9, true);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), 9);
        pic.set_line(9, false);
        write(&mut pic, END, 0);
        assert_eq!(pic.requests(), 0);
        pic.set_line(3, false);
        write(&mut pic, END, 0);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), 4);
    }

    #[test]
    fn masks_priorities_and_destinations_hold_interrupts_back() {
        let mut pic = controller(&[(7, 8)], LEVEL);
        pic.set_line(7, true);
        write(&mut pic, 0x2_0080, 8);
        assert_eq!(pic.requests(), 0);
        write(&mut pic, 0x2_0080, 7);
        assert_eq!(pic.requests(), 1);
        write(&mut pic, 0x1_0000 + 7 * 32, MASKED | LEVEL | 8 << 16 | 7);
        assert_eq!(pic.requests(), 0);
        write(&mut pic, 0x1_0000 + 7 * 32, LEVEL | 7);
        assert_eq!(pic.requests(), 0, "priority 0 never interrupts");
        write(&mut pic, 0x1_0000 + 7 * 32, LEVEL | 8 << 16 | 7);
        write(&mut pic, 0x1_0010 + 7 * 32, 2);
        write(&mut pic, 0x2_1080, 0);
        assert_eq!(pic.requests(), 2);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), SPURIOUS);
        assert_eq!(read(&mut pic, ACKNOWLEDGE + 0x1000), 7);
        let features = read(&mut pic, 0x1000);
        write(&mut pic, 0x1020, RESET);
        assert_eq!(read(&mut pic, 0x1020), 0);
        assert_eq!(pic.requests(), 0);
        assert_eq!(read(&mut pic, 0x1000), features);
        let mut pic = InterruptController::for_processors(true);
        write(&mut pic, 0x1020, RESET);
        assert_eq!(read(&mut pic, 0x1000), features | 1 << 8);
    }

    #[test]
    fn processors_send_messages() {
        let mut pic = controller(&[], 0);
        write(&mut pic, 0x2_1080, 0);
        write(&mut pic, 0x10b0, 14 << 16 | 65);
        // From processor 0 to both
        write(&mut pic, 0x2_0050, 3);
        assert_eq!(pic.requests(), 3);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), 65);
        assert_eq!(pic.requests(), 2);
        assert_eq!(read(&mut pic, ACKNOWLEDGE + 0x1000), 65);
        write(&mut pic, END, 0);
        write(&mut pic, END + 0x1000, 0);
        assert_eq!(pic.requests(), 0);
    }

    #[test]
    fn timers_keep_what_is_written_but_do_not_start() {
        let mut pic = controller(&[], 0);
        // Mac OS 9 reads the vector registers and writes them back.
        for timer in 0..4 {
            let register = 0x1120 + timer * 0x40;
            let control = read(&mut pic, register);
            assert_eq!(control, MASKED);
            write(&mut pic, register, control | MASKED);
            write(&mut pic, register, MASKED | timer << 16 | (70 + timer));
            write(&mut pic, register + 0x10, 7);
        }
        // Darwin saves everything before it sleeps, and writes it afterwards.
        write(&mut pic, 0x10f0, 4_000_000);
        let registers: Vec<_> = (0x10f0..0x1200).step_by(16).collect();
        let saved: Vec<_> = registers.iter().map(|&n| read(&mut pic, n)).collect();
        assert_eq!(saved[..5], [4_000_000, 0, STANDS, MASKED | 70, 3]);
        write(&mut pic, 0x1020, RESET);
        assert_eq!(read(&mut pic, 0x1160), MASKED);
        for (register, value) in registers.iter().zip(&saved) {
            write(&mut pic, *register, *value);
        }
        let again: Vec<_> = registers.iter().map(|&n| read(&mut pic, n)).collect();
        assert_eq!(again, saved);
        assert_eq!(pic.requests(), 0);
        // Somebody would wait for it in vain. The log shows that.
        let outcome = pic.access(0x1110, Access::Write(&1000u32.to_le_bytes()));
        assert!(matches!(outcome, Outcome::UnknownRegister));
        assert_eq!(read(&mut pic, 0x1110), 1000);
    }

    /// Without use of the timers, the state is the same as before they existed, in
    /// both directions.
    #[test]
    fn timers_are_only_saved_if_they_are_used() {
        let mut pic = example();
        let plain = vblub_state::save(&pic);
        write(&mut pic, 0x1120, MASKED);
        assert!(vblub_state::save(&pic) == plain);
        write(&mut pic, 0x1120, MASKED | 9);
        write(&mut pic, 0x10f0, 5);
        // Four timers with three registers, and their frequency
        let length = vblub_state::save(&pic).len();
        assert_eq!(length, plain.len() + 4 * 13);
        let mut copy = InterruptController::default();
        testing::transfer(&pic, &mut copy);
        assert_eq!(read(&mut copy, 0x1120), MASKED | 9);
        assert_eq!(read(&mut copy, 0x10f0), 5);
        // A state without them clears what was there.
        testing::transfer(&example(), &mut copy);
        assert_eq!(read(&mut copy, 0x1120), MASKED);
        assert_eq!(read(&mut copy, 0x10f0), 0);
    }

    #[test]
    fn unusual_accesses_are_refused() {
        let mut pic = InterruptController::default();
        for (offset, bytes) in [(0x1001, 1), (0x1000, 2), (0x1200, 4), (0x2_2080, 4)] {
            let mut data = vec![0; bytes];
            let outcome = pic.access(offset, Access::Read(&mut data));
            assert!(matches!(outcome, Outcome::UnknownRegister), "{offset:#x}");
        }
    }

    /// Source 3 and then 9 are in service, 4 and an edge of 5 wait, and
    /// processor 1 has a message.
    fn example() -> InterruptController {
        let mut pic = controller(&[(3, 8), (4, 8), (9, 12)], LEVEL);
        write(&mut pic, 0x1_0010 + 5 * 32, 1);
        write(&mut pic, 0x1_0000 + 5 * 32, 7 << 16 | 5);
        write(&mut pic, 0x10b0, 14 << 16 | 65);
        write(&mut pic, 0x10e0, 0xfe);
        write(&mut pic, 0x2_1080, 2);
        pic.set_line(4, true);
        pic.set_line(3, true);
        pic.set_line(5, true);
        pic.set_line(5, false);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), 3);
        pic.set_line(9, true);
        assert_eq!(read(&mut pic, ACKNOWLEDGE), 9);
        write(&mut pic, 0x2_0050, 2);
        pic
    }

    #[test]
    fn restored_controller_finishes_interrupts() {
        let mut original = example();
        let mut copy = InterruptController::default();
        testing::transfer(&original, &mut copy);
        for pic in [&mut original, &mut copy] {
            assert_eq!(pic.requests(), 2);
            assert_eq!(read(pic, ACKNOWLEDGE + 0x1000), 65);
            pic.set_line(9, false);
            write(pic, END, 0);
            assert_eq!(pic.requests(), 0, "source 3 is still in service");
            pic.set_line(3, false);
            write(pic, END, 0);
            assert_eq!(read(pic, ACKNOWLEDGE), 4);
            pic.set_line(4, false);
            write(pic, END, 0);
            assert_eq!(read(pic, ACKNOWLEDGE), 5);
            write(pic, END, 0);
            assert_eq!(read(pic, ACKNOWLEDGE), 0xfe);
            // A line that stays asserted is no new edge.
            write(pic, 0x1_0000 + 9 * 32, 12 << 16 | 9);
            pic.set_line(9, true);
            assert_eq!(read(pic, ACKNOWLEDGE), 9);
        }
    }

    /// After each of many steps in a random order, the kept answer is what a
    /// search finds.
    #[test]
    fn kept_requests_are_right() {
        let mut state = 1u32;
        let mut random = |below: u32| {
            // xorshift
            state ^= state << 13;
            state ^= state >> 17;
            state ^= state << 5;
            state % below
        };
        // Few sources, so that they meet often
        const FEW: u32 = 4;
        let mut pic = InterruptController::for_processors(true);
        let mut seen = [0; 1 << CPUS];
        for step in 0..100_000 {
            let (source, cpu) = (random(FEW), random(CPUS as u32) << 12);
            match random(12) {
                0..=3 => pic.set_line(source as usize, random(2) != 0),
                4 => write(&mut pic, 0x1_0010 + source * 32, random(4)),
                5 => {
                    let flags = [0, LEVEL, LEVEL, MASKED][random(4) as usize];
                    let control = flags | random(16) << 16 | source;
                    write(&mut pic, 0x1_0000 + source * 32, control);
                }
                6 => write(&mut pic, 0x10a0 + source * 16, random(16) << 16 | 64),
                7 => write(&mut pic, 0x2_0040 + cpu + source * 16, random(4)),
                8 => write(&mut pic, 0x2_0080 + cpu, random(8)),
                9 => _ = read(&mut pic, ACKNOWLEDGE + cpu),
                10 => write(&mut pic, END + cpu, 0),
                _ if random(500) == 0 => write(&mut pic, 0x1020, RESET),
                _ if random(20) == 0 => {
                    let mut copy = example();
                    copy.requests();
                    testing::transfer(&pic, &mut copy);
                    pic = copy;
                }
                _ => {}
            }
            let requests = pic.requests();
            assert_eq!(requests, pic.find_requests(), "step {step}");
            assert_eq!(pic.requests(), requests, "step {step}");
            seen[requests as usize] += 1;
        }
        assert!(seen.iter().all(|&count| count > 1000), "{seen:?}");
    }

    #[test]
    fn damaged_state_is_harmless() {
        let mut pic = example();
        write(&mut pic, 0x10f0, 5);
        testing::damage(&pic, InterruptController::default, |pic| {
            for cpu in 0..CPUS {
                pic.acknowledge(cpu);
                (0..3).for_each(|_| pic.end(cpu));
            }
            pic.requests();
        });
    }
}
