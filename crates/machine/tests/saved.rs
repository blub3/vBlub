//! Saving a machine and continuing in another one.

#[path = "../../ppc/tests/support/mod.rs"]
mod support;

use std::{
    io::{Cursor, Read, Seek, SeekFrom, Write},
    panic::{AssertUnwindSafe, catch_unwind},
    path::Path,
    sync::{Arc, Mutex},
    thread,
    time::{Duration, Instant},
};
use support::Program;
use vblub_machine::{CardRom, Drive, Event, Machine, Port, RestoreError, TIME_BASE_HZ};
use vblub_ppc::{Bus, Checkstop, msr};
use vblub_state::{Problem, crc32};

const RAM_BYTES: u32 = 1 << 20;

fn compile(name: &str, options: &[&str]) -> Program {
    let source = format!("tests/guest/{name}.rs");
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join(source);
    Program::compile(name, &source, options)
}

fn busy_program() -> Program {
    let options = [
        "-Copt-level=2",
        "-Clink-arg=--image-base=0",
        "-Clink-arg=--section-start=.external=0x500",
        "-Clink-arg=--section-start=.decrementer=0x900",
        "-Clink-arg=-Ttext=0x10000",
        "-Clink-arg=--section-start=.rodata=0x20000",
        "-Clink-arg=--section-start=.reset=0xfff00100",
    ];
    compile("busy", &options)
}

/// An image that the test can copy
#[derive(Clone)]
struct Shared(Arc<Mutex<Cursor<Vec<u8>>>>);

impl Shared {
    fn new(contents: Vec<u8>) -> Self {
        Self(Arc::new(Mutex::new(Cursor::new(contents))))
    }

    fn contents(&self) -> Vec<u8> {
        self.0.lock().unwrap().get_ref().clone()
    }

    fn replace(&self, contents: Vec<u8>) {
        *self.0.lock().unwrap() = Cursor::new(contents);
    }
}

impl Read for Shared {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().read(buffer)
    }
}

impl Write for Shared {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().write(data)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Seek for Shared {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.0.lock().unwrap().seek(position)
    }
}

fn pattern(bytes: usize) -> Vec<u8> {
    (0..bytes).map(|at| (at ^ (at / 512 * 7)) as u8).collect()
}

/// Everything that a machine needs to continue
struct Moment {
    machine: Vec<u8>,
    disk: Vec<u8>,
    output: Vec<u8>,
    events: Vec<(u32, Event)>,
}

/// A machine with everything it lets the world see
struct Observed {
    machine: Machine,
    disk: Shared,
    output: Vec<u8>,
    events: Vec<(u32, Event)>,
}

impl Observed {
    fn new(firmware: &[u8], disk: Vec<u8>, translate: bool) -> Self {
        let mut machine = Machine::new(RAM_BYTES, firmware).unwrap();
        if translate {
            assert!(machine.use_translator().unwrap());
        }
        let disk = Shared::new(disk);
        let drives = [
            Drive::HardDisk(Box::new(disk.clone())),
            Drive::Disc(Box::new(Cursor::new(pattern(204_800)))),
        ];
        for (bus, drive) in drives.into_iter().enumerate() {
            machine.board.connect(bus, 0, drive).unwrap();
        }
        Self {
            machine,
            disk,
            output: Vec::new(),
            events: Vec::new(),
        }
    }

    fn run(&mut self, count: u32) {
        self.try_run(count).unwrap();
    }

    fn try_run(&mut self, count: u32) -> Result<(), Checkstop> {
        let events = &mut self.events;
        let on_event = |pc, event| events.push((pc, event));
        let result = self.machine.run(count, on_event);
        let output = self.machine.board.take_serial_output(Port::A);
        self.output.extend(output);
        result
    }

    fn save(&mut self) -> Vec<u8> {
        let mut saved = Vec::new();
        self.machine.save(&mut saved).unwrap();
        saved
    }

    fn moment(&mut self) -> Moment {
        Moment {
            machine: self.save(),
            disk: self.disk.contents(),
            output: self.output.clone(),
            events: self.events.clone(),
        }
    }

    /// Goes back, or forward, to a moment. The machine keeps its translator, with
    /// the memory for code that it used before.
    fn at(mut self, moment: &Moment) -> Self {
        self.disk.replace(moment.disk.clone());
        let mut from = &moment.machine[..];
        self.machine = self.machine.restore(&mut from).unwrap();
        assert!(from.is_empty());
        self.output = moment.output.clone();
        self.events = moment.events.clone();
        self
    }

    /// A new machine, which starts with another firmware, at this moment
    fn new_at(moment: &Moment, translate: bool) -> Self {
        Self::new(&[0xff; 4], moment.disk.clone(), translate).at(moment)
    }

    /// Continues in a new machine.
    fn moved(&mut self, translate: bool) -> Self {
        Self::new_at(&self.moment(), translate)
    }

    fn is_same(&mut self, other: &mut Self) -> bool {
        self.machine.cpu == other.machine.cpu
            && self.output == other.output
            && self.events == other.events
            && self.disk.contents() == other.disk.contents()
            && self.save() == other.save()
    }

    fn assert_same(&mut self, other: &mut Self, when: &str) {
        assert_eq!(self.machine.cpu, other.machine.cpu, "{when}");
        assert_eq!(self.output, other.output, "{when}");
        assert_eq!(self.events, other.events, "{when}");
        assert!(self.disk.contents() == other.disk.contents(), "{when}");
        // RAM, ROM, picture memory and all devices
        assert!(self.save() == other.save(), "{when}");
    }
}

fn ram_word(machine: &Observed, address: u32) -> u32 {
    machine.machine.board.read_u32(address).unwrap()
}

/// Where a machine is, in one line. Reading a register of a device may change it,
/// so this comes after all comparisons.
fn describe(machine: &Observed) -> String {
    // The lines between the VIA and the power management unit
    const PORT_B: u32 = 0x8001_6000;
    let cpu = &machine.machine.cpu;
    let port_b = machine.machine.board.read_u8(PORT_B);
    let rounds = machine.output.iter().filter(|byte| **byte == b'\n').count();
    format!(
        "rounds {rounds}, pc {:#x}, lr {:#x}, ctr {:#x}, cr {:#x}, srr0 {:#x}, r0 {:#x}, \
         r3 {:#x}, time {}, port B {port_b:x?}",
        cpu.pc, cpu.lr, cpu.ctr, cpu.cr, cpu.srr0, cpu.gpr[0], cpu.gpr[3], cpu.time_base
    )
}

/// How many words of RAM differ, and the first of them
fn compare_ram(one: &Observed, other: &Observed) -> String {
    let words = (0..RAM_BYTES).step_by(4);
    let different: Vec<_> = words
        .filter(|address| ram_word(one, *address) != ram_word(other, *address))
        .collect();
    let first: Vec<_> = different
        .iter()
        .take(12)
        .map(|address| {
            let [one, other] = [one, other].map(|machine| ram_word(machine, *address));
            format!("{address:#x}: {one:08x} {other:08x}")
        })
        .collect();
    format!("{} words of RAM differ: {first:?}", different.len())
}

/// The code around an address, from the RAM of a machine
fn code_around(machine: &Observed, pc: u32) -> String {
    const BYTES: u32 = 48;
    let start = (pc & !3).saturating_sub(BYTES).min(RAM_BYTES - 2 * BYTES);
    let words: Vec<_> = (start..start + 2 * BYTES)
        .step_by(4)
        .map(|address| format!("{:08x}", ram_word(machine, address)))
        .collect();
    format!("from {start:#x}: {}", words.join(" "))
}

/// Tells which of two machines that should be the same went wrong, and whether
/// that happens each time. The interpreter decides what is right.
fn explain(moment: &Moment, steps: u32, new: Observed, original: Observed) -> String {
    const TIMES: u32 = 5;
    let word = |right| if right { "right" } else { "WRONG" };
    let mut interpreted = Observed::new_at(moment, false);
    interpreted.run(steps);
    let mut lines = vec![];
    for (name, mut machine) in [("new machine", new), ("original", original)] {
        let result = word(machine.is_same(&mut interpreted));
        let pc = machine.machine.cpu.pc;
        lines.push(format!("{name}: {result}, {}", describe(&machine)));
        lines.push(format!("  {}", compare_ram(&machine, &interpreted)));
        lines.push(format!("  its code {}", code_around(&machine, pc)));
        lines.push(format!("  expected {}", code_around(&interpreted, pc)));
        lines.push(format!("  {:x?}", machine.machine.cpu));
        // Its translator writes over the code that it had before.
        for n in 1..=TIMES {
            machine = machine.at(moment);
            machine.run(steps);
            let result = word(machine.is_same(&mut interpreted));
            lines.push(format!("  again, {n}: {result}, {}", describe(&machine)));
        }
    }
    for (name, translate) in [("interpreter", false), ("new translator", true)] {
        for n in 1..=TIMES {
            let mut machine = Observed::new_at(moment, translate);
            machine.run(steps);
            let result = word(machine.is_same(&mut interpreted));
            lines.push(format!("{name}, {n}: {result}, {}", describe(&machine)));
        }
    }
    lines.join("\n")
}

/// Moves a machine many times. The original always runs on for a while too, and
/// in the end a machine that was never saved must be in the same state.
fn move_often(name: &str, firmware: &[u8], translate: impl Fn(u32) -> bool) {
    const TIMES: u32 = 60;
    let new = |translate| Observed::new(firmware, pattern(512_000), translate);
    let mut machine = new(translate(0));
    let mut total = 0;
    let mut random = 0x9e37_79b9u32;
    for n in 1..=TIMES {
        random ^= random << 13;
        random ^= random >> 17;
        random ^= random << 5;
        let steps = [random % 50_000, 20_000];
        machine.run(steps[0]);
        let moment = machine.moment();
        let mut next = Observed::new_at(&moment, translate(n));
        machine.run(steps[1]);
        next.run(steps[1]);
        if !next.is_same(&mut machine) {
            let translated = [translate(n), translate(n - 1)];
            let explanation = explain(&moment, steps[1], next, machine);
            panic!(
                "{name}: the machines differ after move {n}, {} instructions after \
                 {total} + {}; translated: {translated:?} (new, original)\n{explanation}",
                steps[1], steps[0]
            );
        }
        machine = next;
        total += steps[0] + steps[1];
    }
    let mut control = new(translate(0));
    control.run(total);
    control.assert_same(&mut machine, &format!("{name}, in the end"));
    let output = String::from_utf8(machine.output).unwrap();
    let rounds = output.lines().count();
    assert!(rounds > 20, "only {rounds} rounds:\n{output}");
    assert!(machine.events.len() > 20);
    assert!(machine.disk.contents() != pattern(512_000));
}

#[test]
fn interpreted_program_continues_in_new_machines() {
    move_often("interpreted", busy_program().elf(), |_| false);
}

#[test]
fn translated_program_continues_in_new_machines() {
    let mut machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
    if machine.use_translator().unwrap() {
        move_often("translated", busy_program().elf(), |_| true);
        // From one kind to the other and back
        move_often("in turns", busy_program().elf(), |n| n % 2 != 0);
    }
}

/// A disk that takes longer than the machine waits at once
struct Slow(Shared);

impl Slow {
    const TIME: Duration = Duration::from_micros(500);
}

impl Read for Slow {
    fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
        thread::sleep(Self::TIME);
        self.0.read(buffer)
    }
}

impl Write for Slow {
    fn write(&mut self, data: &[u8]) -> std::io::Result<usize> {
        thread::sleep(Self::TIME);
        self.0.write(data)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.0.flush()
    }
}

impl Seek for Slow {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.0.seek(position)
    }
}

/// The guest works on while its disk is slow, and finds what it wrote. Being
/// saved in the middle of a command changes nothing.
#[test]
fn slow_disks_lose_nothing() {
    // The next one reads, so the disk stays the same for a while.
    const ROUNDS: usize = 30;
    let rounds = |output: &[u8]| output.iter().filter(|byte| **byte == b'\n').count();
    let program = busy_program();
    let mut expected = Observed::new(program.elf(), pattern(512_000), false);
    let mut fast_steps = 0;
    while rounds(&expected.output) < ROUNDS {
        expected.run(1000);
        fast_steps += 1;
    }

    let new = |firmware: &[u8], disk: Vec<u8>| {
        let mut machine = Machine::new(RAM_BYTES, firmware).unwrap();
        machine.use_translator().unwrap();
        let disk = Shared::new(disk);
        let drives = [
            Drive::HardDisk(Box::new(Slow(disk.clone()))),
            Drive::Disc(Box::new(Slow(Shared::new(pattern(204_800))))),
        ];
        for (bus, drive) in drives.into_iter().enumerate() {
            machine.board.connect(bus, 0, drive).unwrap();
        }
        machine.use_drive_threads().unwrap();
        (machine, disk)
    };
    let (mut machine, mut disk) = new(program.elf(), pattern(512_000));
    let mut output = vec![];
    let mut steps = 0;
    while rounds(&output) < ROUNDS {
        machine.run(1000, |_, _| {}).unwrap();
        output.extend(machine.board.take_serial_output(Port::A));
        steps += 1;
        if steps % 23 == 0 {
            let mut saved = vec![];
            machine.save(&mut saved).unwrap();
            let (next, next_disk) = new(&[0xff; 4], disk.contents());
            machine = next.restore(&mut &saved[..]).unwrap();
            disk = next_disk;
        }
    }
    assert!(steps > fast_steps, "{steps}, {fast_steps}");
    assert!(disk.contents() == expected.disk.contents());
    assert!(disk.contents() != pattern(512_000));
}

/// The firmware of the other tests sleeps, and uses more of the power management
/// unit.
#[test]
fn sleeping_program_continues_in_new_machines() {
    let options = [
        "-Copt-level=2",
        "-Clink-arg=--image-base=0xfff00000",
        "-Clink-arg=--section-start=.reset=0xfff00100",
        "-Clink-arg=--section-start=.external=0xfff00500",
        "-Clink-arg=-Ttext=0xfff10000",
    ];
    let program = compile("firmware", &options);
    let send = |text: &'static [u8]| {
        move |machine: &mut Observed| {
            machine.machine.board.send_serial_input(Port::A, text);
        }
    };
    let half_a_second = |machine: &mut Observed| machine.machine.advance_time(TIME_BASE_HZ / 2);
    let steps: [&dyn Fn(&mut Observed); 6] = [
        &send(b"hello\r"),
        &send(b"a"),
        &send(b"!"),
        &half_a_second,
        &half_a_second,
        &|_| {},
    ];
    let mut control = Observed::new(program.elf(), pattern(512), false);
    control.machine.board.set_clock(0x1234_5678);
    let mut machine = control.moved(false);
    for (n, step) in steps.into_iter().enumerate() {
        step(&mut control);
        step(&mut machine);
        // Also while it still works on the step
        for part in 0..5 {
            machine = machine.moved(false);
            let results = [&mut control, &mut machine].map(|machine| machine.try_run(500_000));
            assert_eq!(results[0], results[1]);
            assert_eq!(results[0].is_err(), n >= 4);
            control.assert_same(&mut machine, &format!("step {n}, part {part}"));
        }
    }
    let output = String::from_utf8(machine.output).unwrap();
    assert!(output.contains("HELLO0000000c 12345678"), "{output}");
    assert!(output.ends_with("b\""), "{output}");
    let events: Vec<_> = machine.events.iter().map(|(_, event)| *event).collect();
    assert!(events.contains(&Event::PowerOff), "{events:?}");
}

/// The last page of such a RAM is incomplete.
#[test]
fn ram_of_any_size_is_saved() {
    let new = || Machine::new((2 << 20) + 4104, &[0; 4]).unwrap();
    let mut machine = new();
    let places = [0, 4096, (1 << 20) - 8, 1 << 20, (2 << 20) + 4096];
    for address in places {
        machine
            .board
            .write_u64(address, u64::MAX - u64::from(address))
            .unwrap();
    }
    let mut saved = Vec::new();
    machine.save(&mut saved).unwrap();
    // What the new machine has in its RAM must go away.
    let other = new();
    other.board.write_u64(8192, 1).unwrap();
    let other = other.restore(&mut &saved[..]).unwrap();
    for address in (0..(2 << 20) + 4104).step_by(8) {
        let value = other.board.read_u64(address);
        assert_eq!(value, machine.board.read_u64(address), "{address:#x}");
    }
}

fn restore(saved: &[u8]) -> Result<Observed, Problem> {
    let mut new = Observed::new(&[0; 4], pattern(512_000), false);
    match new.machine.restore(&mut &saved[..]) {
        Ok(machine) => {
            new.machine = machine;
            Ok(new)
        }
        Err(RestoreError::State(error)) => Err(error.problem),
        Err(RestoreError::Io(error)) => panic!("{error}"),
    }
}

#[test]
fn other_machines_are_refused() {
    let mut machine = Observed::new(&[0; 4], pattern(512_000), false);
    let saved = machine.save();
    assert!(restore(&saved).is_ok());
    let into = |machine: Machine| match machine.restore(&mut &saved[..]) {
        Err(RestoreError::State(error)) => error.problem,
        _ => panic!("the state was accepted"),
    };
    let larger = Machine::new(2 * RAM_BYTES, &[0; 4]).unwrap();
    assert_eq!(into(larger), Problem::Mismatch("size of the RAM"));
    let without_drives = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
    assert_eq!(into(without_drives), Problem::Mismatch("connected drives"));
    let smaller = Observed::new(&[0; 4], pattern(1024), false).machine;
    assert!(matches!(into(smaller), Problem::Mismatch(_)));
}

/// What a drive has read is part of the state until the guest fetches it.
#[test]
fn a_machine_with_the_largest_read_of_a_disc_opens_again() {
    const MAC_IO: u32 = 0x8000_0000;
    const DISC: u32 = MAC_IO + 0x2_1000;
    const SECTORS: u32 = 0xffff;
    let new = || {
        let machine = Machine::with_radeon(RAM_BYTES, &[0; 4], radeon_9000()).unwrap();
        let disc = Cursor::new(vec![0; SECTORS as usize * 2048]);
        let disc = Drive::Disc(Box::new(disc));
        machine.board.connect(1, 0, disc).unwrap();
        machine
    };
    let mut machine = new();
    let board = &machine.board;
    // The address of KeyLargo in slot 23, then memory accesses on
    for (register, value) in [(0x10_u32, MAC_IO), (4, 2)] {
        let address: u32 = 1 << 23 | register;
        board.write_u32(0xf280_0000, address.swap_bytes()).unwrap();
        board.write_u32(0xf2c0_0000, value.swap_bytes()).unwrap();
    }
    let put = |register: u32, value| board.write_u8(DISC + 16 * register, value).unwrap();
    let send = |packet: [u8; 12]| {
        for (register, value) in [(1, 0), (4, 0xfe), (5, 0xff), (6, 0xa0), (7, 0xa0)] {
            put(register, value);
        }
        for pair in packet.as_chunks().0 {
            board.write_u16(DISC, u16::from_be_bytes(*pair)).unwrap();
        }
    };
    let [.., high, low] = SECTORS.to_be_bytes();
    send([0xa8, 0, 0, 0, 0, 0, 0, 0, high, low, 0, 0]);
    let mut saved = vec![];
    machine.save(&mut saved).unwrap();
    let length = u32::from_le_bytes(saved[8..12].try_into().unwrap());
    assert!(length > SECTORS * 2048);
    assert!(new().restore(&mut &saved[..]).is_ok());
}

/// The file needs no room on the disk for that if it is full of holes.
#[test]
fn a_length_that_cannot_be_reads_nothing() {
    let new = || Observed::new(&[0; 4], pattern(512_000), false);
    let start = new().save()[..8].to_vec();
    for length in [(256 << 20) + 1, u32::MAX] {
        let mut start = &[&start[..], &length.to_le_bytes()].concat()[..];
        let mut rest = std::io::repeat(0).take(length.into());
        let result = new().machine.restore(&mut (&mut start).chain(&mut rest));
        let Err(RestoreError::State(error)) = result else {
            panic!("it was accepted");
        };
        assert_eq!(error.problem, Problem::Invalid("length of the state"));
        assert_eq!(rest.limit(), length.into());
    }
}

#[test]
fn damaged_machines_are_refused() {
    const START: usize = 12;
    let mut machine = Observed::new(busy_program().elf(), pattern(512_000), false);
    machine.run(100_000);
    let saved = machine.save();
    let length = u32::from_le_bytes(saved[8..START].try_into().unwrap()) as usize;
    let end = START + length;

    assert_eq!(
        restore(b"vBlub\0\0\0 and more").err(),
        Some(Problem::NotAState)
    );
    let places = (0..end).step_by(length / 60);
    let memory = (end..saved.len()).step_by((saved.len() - end) / 30);
    for at in places.chain(memory).chain([8, 11, end, saved.len() - 1]) {
        let short = restore(&saved[..at]);
        assert!(short.is_err(), "{at} bytes");
        let mut altered = saved.clone();
        altered[at] ^= 0x10;
        assert!(restore(&altered).is_err(), "byte {at}");
    }

    // Values that somebody changed on purpose may be accepted, but must not
    // cause a panic.
    let mut accepted = 0;
    for at in (START..end - 4).step_by(length / 150) {
        let mut altered = saved.clone();
        altered[at] ^= 0x81;
        let checksum = crc32(&altered[START..end - 4]);
        altered[end - 4..end].copy_from_slice(&checksum.to_le_bytes());
        if let Ok(mut machine) = restore(&altered) {
            accepted += 1;
            _ = machine.try_run(20_000);
            machine.save();
        }
    }
    assert!(accepted > 0);
}

/// A ROM with nothing but its header, for a Radeon 9000
fn radeon_9000() -> CardRom {
    let mut rom = vec![0x77; 0x2_0000];
    rom[..2].copy_from_slice(&[0x55, 0xaa]);
    rom[0x18..0x24].copy_from_slice(b"\x1c\0\0\0PCIR\x02\x10\0\0");
    rom[0x22..0x24].copy_from_slice(&0x4966_u16.to_le_bytes());
    CardRom::new(rom).unwrap()
}

/// Somebody else can write any numbers into a saved machine. They may be accepted, but
/// the machine must neither panic nor keep whoever runs it for long.
///
/// `VBLUB_ATTACK` has the first seed and how many there are, for longer runs.
#[test]
fn any_foreign_machine_is_harmless() {
    const START: usize = 12;
    let wanted = std::env::var("VBLUB_ATTACK").unwrap_or("1 60".to_owned());
    let (first, count) = wanted.split_once(' ').unwrap();
    let (first, count): (u64, u64) = (first.parse().unwrap(), count.parse().unwrap());
    let program = busy_program();
    for has_card in [false, true] {
        let new = |firmware: &[u8]| {
            let mut new = Observed::new(firmware, pattern(512_000), false);
            if has_card {
                new.machine = Machine::with_radeon(RAM_BYTES, firmware, radeon_9000()).unwrap();
                let disc = Drive::Disc(Box::new(Cursor::new(pattern(204_800))));
                let disk = Drive::HardDisk(Box::new(new.disk.clone()));
                new.machine.board.connect(0, 0, disk).unwrap();
                new.machine.board.connect(1, 0, disc).unwrap();
            }
            new
        };
        let mut machine = new(program.elf());
        machine.run(100_000);
        let saved = machine.save();
        let length = u32::from_le_bytes(saved[8..START].try_into().unwrap()) as usize;
        let end = START + length;
        let mut accepted = 0;
        let mut longest = (Duration::ZERO, 0);
        for seed in first..first + count {
            let mut random = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
            let mut any = |most: usize| {
                random ^= random << 13;
                random ^= random >> 7;
                random ^= random << 17;
                (random % most as u64) as usize
            };
            let mut altered = saved.clone();
            let mut changes = vec![];
            for _ in 0..1 + any(3) {
                let bytes = [1, 2, 4, 8][any(4)];
                let at = START + any(length - 4 - bytes);
                let value = match any(6) {
                    0 => 0,
                    1 => u64::MAX,
                    2 => 1,
                    3 => u64::MAX / 2,
                    4 => 0x7fff_ffff,
                    _ => any(usize::MAX) as u64,
                };
                altered[at..at + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
                changes.push((at, bytes, value));
            }
            let checksum = crc32(&altered[START..end - 4]);
            altered[end - 4..end].copy_from_slice(&checksum.to_le_bytes());
            let start = Instant::now();
            let new = new(&[0; 4]);
            let run = AssertUnwindSafe(|| {
                let Ok(restored) = new.machine.restore(&mut &altered[..]) else {
                    return false;
                };
                let mut machine = Observed {
                    machine: restored,
                    ..new
                };
                _ = machine.try_run(50_000);
                machine.save();
                true
            });
            match catch_unwind(run) {
                Ok(is_accepted) => accepted += u32::from(is_accepted),
                Err(_) => panic!("card {has_card}, seed {seed}: {changes:x?}"),
            }
            longest = longest.max((start.elapsed(), seed));
        }
        println!("card {has_card}: {accepted} of {count} accepted, longest {longest:?}");
        assert!(accepted > 0);
        assert!(longest.0 < Duration::from_secs(20), "{longest:?}");
    }
}

/// Hosts can fail while they read or write.
#[test]
fn failures_of_the_host_are_reported() {
    struct Full;
    impl Write for Full {
        fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::StorageFull.into())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    impl Read for Full {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            Err(std::io::ErrorKind::PermissionDenied.into())
        }
    }
    let mut machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
    let error = machine.save(&mut Full).unwrap_err();
    assert_eq!(error.kind(), std::io::ErrorKind::StorageFull);
    let error = machine.restore(&mut Full).err().unwrap();
    assert!(matches!(error, RestoreError::Io(_)), "{error}");
}

/// A program that changes code and the page table without telling the processor
/// can see for how long that remembers the old ones. Saving makes it forget
/// them, so the original must do that too.
#[test]
fn both_machines_forget_code_and_translations() {
    const TABLE: u32 = 0xc_0000;
    const PAGE: u32 = 0xb_0000;
    const MAPPED: u32 = 0x4000_0000;
    let program = Program::assemble(
        "forgets",
        [
            "2: lwz 3, 0(10)", // sets the bit "referenced" if the entry is not known
            "stw 12, 4(11)",   // clears it
            "addi 9, 9, 1",    // the next `li 8, n`
            "rlwimi 9, 0, 0, 0, 15",
            "stw 9, 3f - 2b(13)",
            "3: li 8, 0",
            "add 7, 7, 8",
            "lwz 3, 0(10)",
            "lwz 6, 4(11)",
            "add 7, 7, 6",
            "b 2b",
        ],
    );
    for translate in [false, true] {
        let new = || Observed::new(program.elf(), vec![0; 512], false);
        let mut machine = new();
        if translate && !machine.machine.use_translator().unwrap() {
            continue;
        }
        let entry = TABLE + 64;
        let cpu = &mut machine.machine.cpu;
        cpu.pc = program.entry();
        cpu.msr = msr::IR | msr::DR;
        cpu.sdr1 = TABLE;
        cpu.sr[4] = 1;
        (cpu.ibat[0], cpu.dbat[0]) = ([0x1f, 2], [0x1f, 2]);
        (cpu.gpr[0], cpu.gpr[9]) = (0x3900_0000, 0x3900_0000);
        (cpu.gpr[10], cpu.gpr[11]) = (MAPPED, entry);
        (cpu.gpr[12], cpu.gpr[13]) = (PAGE | 2, program.entry());
        let board = &machine.machine.board;
        board.write_u32(entry, 1 << 31 | 1 << 7).unwrap();
        board.write_u32(entry + 4, PAGE | 2).unwrap();
        for step in 0..40 {
            machine.run(1000 + step);
            let mut next = machine.moved(translate);
            for part in 0..4 {
                machine.run(500);
                next.run(500);
                assert_eq!(
                    machine.machine.cpu, next.machine.cpu,
                    "translated: {translate}, step {step}, part {part}"
                );
            }
            next.assert_same(&mut machine, "after a step");
            machine = next;
        }
        assert_eq!(machine.events, []);
    }
}
