//! KeyLargo: the chip with the Mac's own devices.

use crate::{
    TIME_BASE_HZ,
    ata::{AtaBus, Problem},
    board::{Access, Outcome},
    dbdma::{Channel, Memory, NoDevice},
    disk_wait::DiskWait,
    openpic::InterruptController,
    pmu::Pmu,
    screamer::Screamer,
    serial::{Port, SerialController},
    storage::Finished,
    via::{self, Via},
};
use std::{io, mem, ops::Range, sync::Arc};
use vblub_state::{Reader, State, StateError, Writer};

/// Media bay and feature control: clocks and resets of the other parts, which
/// have no effect
const FEATURES: Range<u32> = 0x34..0x50;
/// Other DMA channels, one for every 256 bytes
const CHANNELS: Range<u32> = 0x8000..0x9000;
/// General-purpose lines, one byte each, those with interrupts first
const EXTERNAL_LINES: Range<u32> = 0x58..0x6a;
const LINES: Range<u32> = 0x6a..0x7b;
/// In such a byte: the level to put out, the level of the line, and whether it
/// is an output. Nothing pulls the other lines low.
const LINE_OUTPUT: u8 = 1 << 0;
const LINE_LEVEL: u8 = 1 << 1;
const LINE_IS_OUTPUT: u8 = 1 << 2;
/// These lead to the reset inputs of the two processors, and are outputs only if
/// there are two. The device tree names these places, as that of a real Power Mac
/// G4 (MDD).
const RESET_LINES: Range<u32> = 0x71..0x73;
/// These do the same. Darwin's MacRISC2CPU takes them if the device tree says
/// nothing, as it did once, and saved guests have remembered them.
const OLD_RESET_LINES: Range<u32> = 0x5b..0x5d;
/// While it is low, the time of both processors stands still.
const TIME_BASE_LINE: u32 = 0x73;
/// The PMU asks for attention on this line, by pulling it low.
const PMU_LINE: u32 = 0x59;
/// A counter that software uses to measure time, low word first
const COUNTER: Range<u32> = 0x1_5038..0x1_5040;
const COUNTER_HZ: u64 = 18_432_000;
/// The same registers as `SERIAL` in the order of older Macs
const OLD_SERIAL: Range<u32> = 0x1_2000..0x1_2008;
const SERIAL: u32 = 0x1_3000;
const SOUND: u32 = 0x1_4000;
/// DMA channels of the sound chip: output and input
const SOUND_CHANNELS: [u32; 2] = [0x8800, 0x8900];
const VIA: Range<u32> = 0x1_6000..0x1_8000;
const INTERRUPT_CONTROLLER: u32 = 0x4_0000;

/// Interrupt lines, as OpenBIOS describes them in its device tree
const SERIAL_LINES: [(Port, usize); 2] = [(Port::A, 0x25), (Port::B, 0x24)];

/// Where a drive bus and its DMA channel are
struct DrivePlace {
    registers: u32,
    channel: u32,
    interrupt: usize,
    channel_interrupt: usize,
}

const DRIVE_PLACES: [DrivePlace; 2] = [
    DrivePlace {
        registers: 0x2_0000,
        channel: 0x8b00,
        interrupt: 0x0d,
        channel_interrupt: 2,
    },
    DrivePlace {
        registers: 0x2_1000,
        channel: 0x8d00,
        interrupt: 0x0e,
        channel_interrupt: 3,
    },
];
/// Device control register of a drive bus, and its reset bit
const DRIVE_CONTROL: u32 = 0x160;
const DRIVE_RESET: u8 = 1 << 2;
/// Of the sound chip's DMA channels, output and input, as in the device tree of a
/// real iMac DV. OpenBIOS does not know them; screamer.fs has the same numbers.
const SOUND_INTERRUPTS: [usize; 2] = [9, 10];
const VIA_INTERRUPT: usize = 0x19;
const PMU_INTERRUPT: usize = 0x2f;
/// OpenBIOS connects PCI slots 13 and 12 with these: the controllers for the
/// devices that vBlub makes and for those of the computer.
const USB_INTERRUPTS: [usize; 2] = [0x1c, 0x1b];
/// And slot 15 with this one
const NETWORK_INTERRUPT: usize = 0x1e;
/// The AGP slot, as on a real Power Mac G4
const GRAPHICS_INTERRUPT: usize = 0x30;

/// Nothing that works takes so many ticks. Leopard gives a command up after 30
/// seconds, so this looks before the guest changes anything.
const LONG_WAIT: u64 = 25 * TIME_BASE_HZ as u64;
/// A guest that never gets an answer tries again and again.
const MOST_WAITS: u32 = 20;

/// A command of a hard disk whose end the guest has not seen
#[derive(Clone, Copy)]
struct Awaited {
    since: u64,
    is_told: bool,
}

#[derive(Default)]
pub struct MacIo {
    pub serial: SerialController,
    interrupts: InterruptController,
    via: Via,
    pub pmu: Pmu,
    pub sound: Screamer,
    features: [u8; (FEATURES.end - FEATURES.start) as usize],
    lines: [u8; (LINES.end - LINES.start) as usize],
    reset_lines: [u8; 2],
    /// Processors whose reset line went low since the last look, one bit each
    resets: u32,
    channels: [Channel; (CHANNELS.end - CHANNELS.start) as usize / 256],
    pub drives: [(AtaBus, Channel); 2],
    /// For each of `drives`, possibly over since the last `watch_disks`. Not part of
    /// a saved state: a restored machine counts from its start.
    awaited: [Option<Awaited>; 2],
    /// What nobody was told yet, and how many there were
    waits: Vec<DiskWait>,
    wait_count: u32,
}

/// Converts ticks of the time base to those of the VIA.
fn via_time(now: u64) -> u64 {
    (u128::from(now) * u128::from(via::HZ) / u128::from(TIME_BASE_HZ)) as u64
}

/// The first tick of the time base at which the VIA's time is `ticks`
fn from_via_time(ticks: u64) -> u64 {
    (u128::from(ticks) * u128::from(TIME_BASE_HZ)).div_ceil(u128::from(via::HZ)) as u64
}

/// What a line looks like to software that reads it
fn read_line(line: u8) -> u8 {
    line | if is_low(line) { 0 } else { LINE_LEVEL }
}

fn is_low(line: u8) -> bool {
    line & (LINE_IS_OUTPUT | LINE_OUTPUT) == LINE_IS_OUTPUT
}

/// Reads or writes a line that software may use as an output. Most of them lead to
/// nothing here. One switches the amplifier of the speaker.
fn access_output(line: &mut u8, access: Access) -> bool {
    match access {
        Access::Read([value]) => *value = read_line(*line),
        Access::Write([value]) => *line = value & (LINE_IS_OUTPUT | LINE_OUTPUT),
        _ => return false,
    }
    true
}

fn read_counter(offset: u32, access: Access, now: u64) -> bool {
    let count = u128::from(now) * u128::from(COUNTER_HZ) / u128::from(TIME_BASE_HZ);
    let bytes = (count as u64).to_le_bytes();
    match access {
        Access::Read(data) if data.len() == 4 && offset & 3 == 0 => {
            data.copy_from_slice(&bytes[offset as usize..][..4]);
            true
        }
        _ => false,
    }
}

/// Moves the data that the drives have or want.
fn run_channel(
    interrupts: &mut InterruptController,
    place: &DrivePlace,
    bus: &mut AtaBus,
    channel: &mut Channel,
    memory: &Memory,
) {
    channel.run(memory, bus);
    if channel.take_interrupt() {
        // It is a pulse.
        interrupts.set_line(place.channel_interrupt, true);
        interrupts.set_line(place.channel_interrupt, false);
    }
}

impl MacIo {
    /// To be called before the machine starts.
    pub fn add_processor(&mut self) {
        self.interrupts = InterruptController::for_processors(true);
    }

    fn has_second(&self) -> bool {
        self.interrupts.has_second()
    }

    /// Processors that software resets, one bit each. Only with two of them.
    pub fn take_resets(&mut self) -> u32 {
        mem::take(&mut self.resets)
    }

    /// Whether the time bases of the processors count. With one processor nobody
    /// has a reason to stop them, and it has no effect.
    pub fn time_base_runs(&self) -> bool {
        !self.has_second() || !is_low(self.lines[(TIME_BASE_LINE - LINES.start) as usize])
    }

    /// Resets everything. The drives stay connected and the clock runs on.
    pub fn restart(&mut self) {
        let drives = mem::take(&mut self.drives).map(|(mut bus, _)| {
            for control in [DRIVE_RESET, 0] {
                bus.access(DRIVE_CONTROL, Access::Write(&[control]));
            }
            bus.restart_discs();
            (bus, Channel::default())
        });
        *self = Self {
            interrupts: InterruptController::for_processors(self.has_second()),
            pmu: self.pmu.restarted(),
            sound: self.sound.restarted(),
            drives,
            ..Self::default()
        };
    }

    pub fn access(
        &mut self,
        offset: u32,
        mut access: Access,
        now: u64,
        memory: &Memory,
    ) -> Outcome {
        if offset >= INTERRUPT_CONTROLLER {
            return self
                .interrupts
                .access(offset - INTERRUPT_CONTROLLER, access);
        }
        let known = if let Some(known) = self.access_drives(offset, &mut access, now, memory) {
            known
        } else if let Some(n) = SOUND_CHANNELS.iter().position(|at| *at == offset & !0xff) {
            self.sound
                .access_channel(n == 1, offset & 0xff, access, memory)
        } else if offset & !0xfff == SOUND {
            self.sound.access(offset & 0xfff, access, now)
        } else if CHANNELS.contains(&offset) {
            let channel = &mut self.channels[(offset - CHANNELS.start) as usize / 256];
            let known = channel.access(offset & 0xff, access, memory);
            channel.run(memory, &mut NoDevice);
            known
        } else if FEATURES.contains(&offset) {
            self.access_features((offset - FEATURES.start) as usize, access)
        } else if COUNTER.contains(&offset) {
            read_counter(offset - COUNTER.start, access, now)
        } else if OLD_SERIAL.contains(&offset) {
            // Port in bit 1, data or control in bit 2
            let offset = offset & 7;
            offset & 1 == 0
                && self
                    .serial
                    .access((offset & 2) << 4 | (offset & 4) << 2, access)
        } else if offset & !0xff == SERIAL {
            self.serial.access(offset & 0xff, access)
        } else if VIA.contains(&offset) {
            self.access_via(offset - VIA.start, access, now)
        } else if self.has_second() && OLD_RESET_LINES.contains(&offset) {
            let n = (offset - OLD_RESET_LINES.start) as usize;
            let was_low = is_low(self.reset_lines[n]);
            let known = access_output(&mut self.reset_lines[n], access);
            self.note_reset(n, was_low, self.reset_lines[n]);
            known
        } else if EXTERNAL_LINES.contains(&offset) {
            self.read_external_line(offset, access)
        } else if LINES.contains(&offset) {
            let n = (offset - LINES.start) as usize;
            let was_low = is_low(self.lines[n]);
            let known = access_output(&mut self.lines[n], access);
            if self.has_second() && RESET_LINES.contains(&offset) {
                let processor = (offset - RESET_LINES.start) as usize;
                self.note_reset(processor, was_low, self.lines[n]);
            }
            known
        } else {
            false
        };
        if known {
            Outcome::Done
        } else {
            Outcome::UnknownRegister
        }
    }

    /// Returns None if the address belongs to something else.
    fn access_drives(
        &mut self,
        offset: u32,
        access: &mut Access,
        now: u64,
        memory: &Memory,
    ) -> Option<bool> {
        for (n, place) in DRIVE_PLACES.iter().enumerate() {
            let register = offset & 0xfff;
            let is_bus = offset & !0xfff == place.registers;
            if is_bus && AtaBus::is_reset(register, access) {
                self.tell_wait(n, now, true, memory);
            }
            let (bus, channel) = &mut self.drives[n];
            let known = if is_bus {
                bus.access(register, access.reborrow())
            } else if offset & !0xff == place.channel {
                channel.access(offset & 0xff, access.reborrow(), memory)
            } else {
                continue;
            };
            run_channel(&mut self.interrupts, place, bus, channel, memory);
            if is_bus && AtaBus::is_command(register, access) {
                self.awaited[n] = Some(Awaited {
                    since: now,
                    is_told: false,
                });
            }
            return Some(known);
        }
        None
    }

    /// Looks for commands of hard disks that take too long.
    pub fn watch_disks(&mut self, now: u64, memory: &Memory) {
        for n in 0..self.awaited.len() {
            let is_awaited = self.drives[n].0.is_awaited();
            let awaited = is_awaited.then(|| {
                self.awaited[n].unwrap_or(Awaited {
                    since: now,
                    is_told: false,
                })
            });
            self.awaited[n] = awaited;
            if awaited.is_some_and(|one| now >= one.since + LONG_WAIT) {
                self.tell_wait(n, now, false, memory);
            }
        }
    }

    /// Notes what a disk and everything behind it do, if nobody was told about this
    /// command yet.
    fn tell_wait(&mut self, n: usize, now: u64, is_given_up: bool, memory: &Memory) {
        let Some(awaited) = self.awaited[n].as_mut().filter(|one| !one.is_told) else {
            return;
        };
        awaited.is_told = true;
        let milliseconds = |ticks| (ticks / u64::from(TIME_BASE_HZ / 1000)) as u32;
        let place = &DRIVE_PLACES[n];
        let wait = DiskWait {
            since: milliseconds(awaited.since),
            waited: milliseconds(now.saturating_sub(awaited.since)),
            is_given_up,
            disk_source: self.interrupts.source_state(place.interrupt),
            channel_source: self.interrupts.source_state(place.channel_interrupt),
            attention: self.interrupts.attention(),
            ..DiskWait::default()
        };
        let (bus, channel) = &self.drives[n];
        if self.wait_count < MOST_WAITS
            && let Some(wait) = bus.describe_wait(channel.describe_wait(memory, wait))
        {
            self.wait_count += 1;
            self.waits.push(wait);
        }
    }

    /// Commands of hard disks that took too long, or that the guest gave up, each
    /// once. The board knows the rest about them.
    pub fn take_waits(&mut self) -> Vec<DiskWait> {
        mem::take(&mut self.waits)
    }

    pub fn use_drive_threads(&mut self, finished: &Arc<Finished>) -> io::Result<()> {
        self.drives
            .iter_mut()
            .try_for_each(|(bus, _)| bus.use_threads(finished))
    }

    pub fn drives_are_busy(&self) -> bool {
        self.drives.iter().any(|(bus, _)| bus.is_busy())
    }

    /// Also with something that the guest does not wait for any more
    pub fn drives_are_working(&mut self) -> bool {
        self.drives.iter_mut().any(|(bus, _)| bus.is_working())
    }

    /// Goes on with commands that the drives have finished. If wanted, waits for
    /// those that they have not.
    pub fn check_drives(&mut self, memory: &Memory, wait: bool) {
        for (place, (bus, channel)) in DRIVE_PLACES.iter().zip(&mut self.drives) {
            if bus.check(wait) {
                run_channel(&mut self.interrupts, place, bus, channel, memory);
            }
        }
    }

    fn access_features(&mut self, offset: usize, access: Access) -> bool {
        let Some(stored) = self.features.get_mut(offset..offset + access.len()) else {
            return false;
        };
        match access {
            Access::Read(data) => data.copy_from_slice(stored),
            Access::Write(data) => stored.copy_from_slice(data),
        }
        true
    }

    /// Makes sure that the images have everything that was written.
    pub fn flush_drives(&mut self) -> io::Result<()> {
        self.drives.iter_mut().try_for_each(|(bus, _)| bus.flush())
    }

    pub fn take_drive_problem(&mut self) -> Option<Problem> {
        self.drives
            .iter_mut()
            .find_map(|(bus, _)| bus.take_problem())
    }

    fn access_via(&mut self, offset: u32, access: Access, now: u64) -> bool {
        // The registers are 512 bytes apart.
        if !offset.is_multiple_of(512) {
            return false;
        }
        let register = offset / 512;
        let now = via_time(now);
        match access {
            Access::Read([value]) => *value = self.via.read(register, now),
            Access::Write(&[value]) => self.via.write(register, value, now, &mut self.pmu),
            _ => return false,
        }
        true
    }

    fn read_external_line(&self, offset: u32, access: Access) -> bool {
        match access {
            Access::Read([value]) => {
                let low = offset == PMU_LINE && self.pmu.interrupt();
                *value = if low { 0 } else { LINE_LEVEL };
                true
            }
            _ => false,
        }
    }

    /// Only pulling the line down resets the processor.
    fn note_reset(&mut self, processor: usize, was_low: bool, line: u8) {
        if is_low(line) && !was_low {
            self.resets |= 1 << processor;
        }
    }

    /// Lets the devices notice that time has passed.
    pub fn update(&mut self, now: u64, memory: &Memory) {
        self.sound.update(now, memory);
        self.via.update(via_time(now));
        self.pmu.update(now);
    }

    /// When `update` has something to do next
    pub fn deadline(&self) -> Option<u64> {
        let via = self.via.deadline().map(from_via_time);
        let others = [self.pmu.deadline(), self.sound.deadline()];
        via.into_iter().chain(others.into_iter().flatten()).min()
    }

    /// Processors to interrupt now, one bit each. `usb`, `network` and `graphics`
    /// are the interrupts of devices that are not part of this one.
    pub fn interrupt_requests(&mut self, usb: [bool; 2], network: bool, graphics: bool) -> u32 {
        self.interrupts.set_line(NETWORK_INTERRUPT, network);
        for (line, usb) in USB_INTERRUPTS.into_iter().zip(usb) {
            self.interrupts.set_line(line, usb);
        }
        self.interrupts.set_line(GRAPHICS_INTERRUPT, graphics);
        self.interrupts
            .set_line(VIA_INTERRUPT, self.via.interrupt());
        self.interrupts
            .set_line(PMU_INTERRUPT, self.pmu.interrupt());
        for (place, (bus, _)) in DRIVE_PLACES.iter().zip(&self.drives) {
            self.interrupts.set_line(place.interrupt, bus.interrupt());
        }
        let sound = self.sound.take_interrupts();
        for (line, _) in SOUND_INTERRUPTS
            .into_iter()
            .zip(sound)
            .filter(|(_, on)| *on)
        {
            // It is a pulse.
            self.interrupts.set_line(line, true);
            self.interrupts.set_line(line, false);
        }
        for (port, line) in SERIAL_LINES {
            let asserted = self.serial.interrupts(port);
            self.interrupts.set_line(line, asserted);
        }
        self.interrupts.requests()
    }

    /// What the last `interrupt_requests` has to be if nothing changed since, by a
    /// new search
    #[cfg(test)]
    pub fn find_requests(&self) -> u32 {
        self.interrupts.find_requests()
    }
}

impl State for MacIo {
    fn save(&self, to: &mut Writer) {
        let Self {
            serial,
            interrupts,
            via,
            pmu,
            sound,
            features,
            lines,
            reset_lines,
            // The board takes them at once.
            resets: _,
            channels,
            drives,
            awaited: _,
            waits: _,
            wait_count: _,
        } = self;
        // Older programs can read what has one processor.
        let version = if self.has_second() { 2 } else { 1 };
        to.section("mac-io", version, |to| {
            serial.save(to);
            interrupts.save(to);
            via.save(to);
            pmu.save(to);
            sound.save(to);
            to.u8s(features);
            to.u8s(lines);
            channels.iter().for_each(|channel| channel.save(to));
            for (bus, channel) in drives {
                bus.save(to);
                channel.save(to);
            }
            if version == 2 {
                to.u8s(reset_lines);
            }
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("mac-io", 2, |from, version| {
            let same = (version == 2) == self.has_second();
            from.check_same(same, "number of processors")?;
            self.serial.restore(from)?;
            self.interrupts.restore(from)?;
            self.via.restore(from)?;
            self.pmu.restore(from)?;
            self.sound.restore(from)?;
            self.features = from.u8s()?;
            self.lines = from.u8s()?;
            let is_known = |line: &u8| line & !(LINE_IS_OUTPUT | LINE_OUTPUT) == 0;
            from.check(self.lines.iter().all(is_known), "line")?;
            for channel in &mut self.channels {
                channel.restore(from)?;
            }
            for (bus, channel) in &mut self.drives {
                bus.restore(from)?;
                channel.restore(from)?;
            }
            if version == 2 {
                self.reset_lines = from.u8s()?;
                from.check(self.reset_lines.iter().all(is_known), "reset line")?;
            }
            self.awaited = Default::default();
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::via::Peripheral;
    use vblub_ppc::Ram;
    use vblub_state::testing;

    #[test]
    fn lines_keep_their_output() {
        let mut line = 0;
        for (written, expected) in [(0xf8, 2), (1, 3), (4, 4), (5, 7)] {
            assert!(access_output(&mut line, Access::Write(&[written])));
            let mut value = [0];
            assert!(access_output(&mut line, Access::Read(&mut value)));
            assert_eq!(value, [expected]);
        }
    }

    fn with_two() -> MacIo {
        let mut mac_io = MacIo::default();
        mac_io.add_processor();
        mac_io
    }

    fn access(mac_io: &mut MacIo, offset: u32, access: Access) -> bool {
        let ram = Ram::new(4096);
        let (ram, bytes) = (&ram, 4096);
        let outcome = mac_io.access(offset, access, 0, &Memory { ram, bytes });
        matches!(outcome, Outcome::Done)
    }

    fn read(mac_io: &mut MacIo, offset: u32) -> u8 {
        let mut value = [0];
        assert!(access(mac_io, offset, Access::Read(&mut value)));
        value[0]
    }

    /// One command of a disk after the other, at given times
    struct Disk {
        mac_io: MacIo,
        ram: Ram,
    }

    impl Disk {
        const COMMAND: u32 = 0x2_0070;
        const CONTROL: u32 = 0x2_0160;
        const SOURCE: u32 = INTERRUPT_CONTROLLER + 0x1_0000 + 0xd * 32;

        fn new() -> Self {
            let image = Box::new(io::Cursor::new(vec![0; 1 << 20]));
            let mut mac_io = MacIo::default();
            let disk = crate::Drive::HardDisk(image);
            mac_io.drives[0].0.connect(0, disk).unwrap();
            let ram = Ram::new(4096);
            Self { mac_io, ram }
        }

        fn write(&mut self, offset: u32, data: &[u8], seconds: u64) {
            let (now, memory) = Self::at(&self.ram, seconds);
            self.mac_io.watch_disks(now, &memory);
            self.mac_io
                .access(offset, Access::Write(data), now, &memory);
            self.mac_io.interrupt_requests([false; 2], false, false);
        }

        fn read_status(&mut self, seconds: u64) {
            let (now, memory) = Self::at(&self.ram, seconds);
            let access = Access::Read(&mut [0]);
            self.mac_io.access(Self::COMMAND, access, now, &memory);
        }

        fn waits_at(&mut self, seconds: u64) -> Vec<DiskWait> {
            let (now, memory) = Self::at(&self.ram, seconds);
            self.mac_io.watch_disks(now, &memory);
            self.mac_io.take_waits()
        }

        fn at(ram: &Ram, seconds: u64) -> (u64, Memory<'_>) {
            let now = seconds * u64::from(TIME_BASE_HZ);
            (now, Memory { ram, bytes: 4096 })
        }
    }

    #[test]
    fn a_disk_without_an_answer_is_told_once() {
        const IDLE: u8 = 0xe1;
        let mut disk = Disk::new();
        // The interrupt is on, the disk ends this command at once, and the guest looks.
        disk.write(Disk::SOURCE, &0x0048_000d_u32.to_le_bytes(), 0);
        disk.write(Disk::COMMAND, &[IDLE], 1);
        disk.read_status(2);
        assert_eq!(disk.waits_at(100), []);

        // The same, but the interrupt is masked, and the guest never looks.
        disk.write(Disk::SOURCE, &0x8048_000d_u32.to_le_bytes(), 100);
        disk.write(Disk::COMMAND, &[IDLE], 101);
        assert_eq!(disk.waits_at(125), []);
        let waits = disk.waits_at(127);
        let [wait] = waits[..] else {
            panic!("{waits:?}");
        };
        assert_eq!((wait.command, wait.since), (IDLE, 101_000));
        assert_eq!((wait.waited, wait.is_given_up), (26_000, false));
        assert_eq!(
            (wait.status, wait.error, wait.has_interrupt),
            (0x50, 0, true)
        );
        assert!(wait.disk_source.is_masked && wait.disk_source.is_asserted);
        assert!(!wait.disk_source.is_handled && !wait.attention[0].is_asked);
        // Nobody hears of it again, not even when the guest gives up.
        assert_eq!(disk.waits_at(200), []);
        for control in [4, 0] {
            disk.write(Disk::CONTROL, &[control], 201);
        }
        assert_eq!(disk.waits_at(300), []);

        // Another one that the guest gives up earlier
        disk.write(Disk::COMMAND, &[IDLE], 300);
        disk.write(Disk::CONTROL, &[4], 310);
        let waits = disk.mac_io.take_waits();
        let told = waits
            .iter()
            .map(|wait| (wait.since, wait.waited, wait.is_given_up));
        assert_eq!(told.collect::<Vec<_>>(), [(300_000, 10_000, true)]);
        // Without a command, a reset is nothing special.
        disk.write(Disk::CONTROL, &[0], 311);
        disk.write(Disk::CONTROL, &[4], 312);
        assert_eq!(disk.waits_at(400), []);
        disk.write(Disk::CONTROL, &[0], 400);

        // A restored machine waits as long as any other, from its start.
        disk.write(Disk::COMMAND, &[IDLE], 400);
        let mut restored = Disk::new();
        testing::transfer(&disk.mac_io, &mut restored.mac_io);
        assert_eq!(restored.waits_at(425), []);
        assert_eq!(restored.waits_at(449), []);
        let waits = restored.waits_at(450);
        let told = waits.iter().map(|wait| (wait.command, wait.since));
        assert_eq!(told.collect::<Vec<_>>(), [(IDLE, 425_000)]);

        // A guest without a disk does not fill the log.
        for n in 0..100 {
            disk.write(Disk::COMMAND, &[IDLE], 400 + 40 * n);
        }
        assert_eq!(disk.waits_at(10_000).len(), MOST_WAITS as usize - 2);
    }

    #[test]
    fn lines_reset_processors() {
        let mut mac_io = with_two();
        let old = OLD_RESET_LINES.enumerate();
        for (n, line) in RESET_LINES.enumerate().chain(old) {
            assert_eq!(read(&mut mac_io, line), LINE_LEVEL);
            // Pulled low, held there, let go; only the first is a reset. Then an
            // output that is high, and low again
            for (written, seen, reset) in [
                (4, 4, true),
                (4, 4, false),
                (0, 2, false),
                (5, 7, false),
                (4, 4, true),
                (0, 2, false),
            ] {
                assert!(access(&mut mac_io, line, Access::Write(&[written])));
                assert_eq!(read(&mut mac_io, line), seen);
                assert_eq!(mac_io.take_resets(), u32::from(reset) << n);
                assert_eq!(mac_io.take_resets(), 0);
            }
        }
        // The lines beside them are still only read.
        assert!(!access(&mut mac_io, 0x5a, Access::Write(&[4])));
        assert!(!access(&mut mac_io, 0x5d, Access::Write(&[4])));
        // These are lines like others.
        for line in [0x70, 0x74] {
            assert!(access(&mut mac_io, line, Access::Write(&[4])));
            assert_eq!((read(&mut mac_io, line), mac_io.take_resets()), (4, 0));
        }
    }

    /// A line that is low stays so in the copy, and is no new reset.
    #[test]
    fn reset_lines_come_back() {
        for line in RESET_LINES.chain(OLD_RESET_LINES) {
            let mut mac_io = with_two();
            access(&mut mac_io, line, Access::Write(&[4]));
            assert_ne!(mac_io.take_resets(), 0);
            let mut other = with_two();
            testing::transfer(&mac_io, &mut other);
            for (written, reset) in [(4, false), (0, false), (4, true)] {
                access(&mut other, line, Access::Write(&[written]));
                assert_eq!(other.take_resets() != 0, reset);
            }
        }
    }

    #[test]
    fn a_line_stops_the_time() {
        let mut mac_io = with_two();
        assert!(mac_io.time_base_runs());
        for (written, runs) in [(4, false), (0, true), (4, false), (5, true)] {
            assert!(access(
                &mut mac_io,
                TIME_BASE_LINE,
                Access::Write(&[written])
            ));
            assert_eq!(mac_io.time_base_runs(), runs);
        }
        access(&mut mac_io, TIME_BASE_LINE, Access::Write(&[4]));
        let mut other = with_two();
        testing::transfer(&mac_io, &mut other);
        assert!(!other.time_base_runs());
        // It is still a machine with two after a restart.
        other.restart();
        assert!(other.time_base_runs());
        assert!(access(&mut other, RESET_LINES.start, Access::Write(&[4])));
    }

    /// The guest must see the same as before there were two.
    #[test]
    fn one_processor_has_no_lines_for_two() {
        let mut mac_io = MacIo::default();
        for line in OLD_RESET_LINES {
            assert!(!access(&mut mac_io, line, Access::Write(&[4])));
            assert_eq!(read(&mut mac_io, line), LINE_LEVEL);
        }
        for line in RESET_LINES {
            assert!(access(&mut mac_io, line, Access::Write(&[4])));
            assert_eq!(read(&mut mac_io, line), 4);
        }
        assert_eq!(mac_io.take_resets(), 0);
        assert!(access(&mut mac_io, TIME_BASE_LINE, Access::Write(&[4])));
        assert_eq!(read(&mut mac_io, TIME_BASE_LINE), 4);
        assert!(mac_io.time_base_runs());
        for (has_second, features) in [(false, 0x3f_0002_u32), (true, 0x3f_0102)] {
            let mut mac_io = if has_second {
                with_two()
            } else {
                MacIo::default()
            };
            let mut value = [0; 4];
            let register = INTERRUPT_CONTROLLER + 0x1000;
            assert!(access(&mut mac_io, register, Access::Read(&mut value)));
            assert_eq!(u32::from_le_bytes(value), features);
        }
    }

    #[test]
    fn the_number_of_processors_must_be_the_same() {
        let kinds: [fn() -> MacIo; 2] = [MacIo::default, with_two];
        for (from, to) in [(0, 1), (1, 0)] {
            let saved = vblub_state::save(&kinds[from]());
            let error = vblub_state::restore(&mut kinds[to](), &saved);
            let error = error.unwrap_err().to_string();
            assert!(error.contains("number of processors"), "{error}");
        }
    }

    #[test]
    fn damaged_state_is_refused() {
        let mut mac_io = MacIo {
            features: std::array::from_fn(|n| n as u8),
            lines: [LINE_IS_OUTPUT; _],
            reset_lines: [LINE_IS_OUTPUT; _],
            ..with_two()
        };
        mac_io.pmu.receive(0x7f);
        let bytes = 1 << 12;
        let ram = Ram::new(bytes as usize);
        let memory = Memory { ram: &ram, bytes };
        testing::damage(&mac_io, with_two, |mac_io| {
            for now in [0, 1 << 40] {
                mac_io.update(now, &memory);
                mac_io.interrupt_requests([true; 2], true, true);
                mac_io.deadline();
            }
        });
    }
}
