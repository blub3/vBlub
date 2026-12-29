//! Programs that two processors run at the same time, each in a thread of its
//! own, for the interpreter and for the translator.

use crate::support::Program;
use std::{
    sync::{
        Arc, Barrier,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use vblub_ppc::{Bus, BusError, Counters, Cpu, Ram, Reservation, msr};

/// Memory for two processors
pub struct Shared {
    ram: Ram,
    /// Without them, only the values count, as for processors that take turns.
    pub counters: Option<Arc<Counters>>,
    /// How often a processor waited for the others
    pub waits: AtomicU64,
    /// A processor announced something since then.
    pub has_announced: AtomicBool,
}

impl Shared {
    pub fn new(ram: Ram, with_counters: bool) -> Self {
        Self {
            ram,
            counters: with_counters.then(Arc::default),
            waits: AtomicU64::new(0),
            has_announced: AtomicBool::new(false),
        }
    }
}

macro_rules! access {
    ($read:ident, $write:ident, $type:ty) => {
        fn $read(&self, address: u32) -> Result<$type, BusError> {
            self.ram.$read(address)
        }

        fn $write(&self, address: u32, value: $type) -> Result<(), BusError> {
            self.ram.$write(address, value)
        }
    };
}

impl Bus for Shared {
    access!(read_u8, write_u8, u8);
    access!(read_u16, write_u16, u16);
    access!(read_u32, write_u32, u32);
    access!(read_u64, write_u64, u64);

    fn compare_exchange_u32(&self, address: u32, old: u32, new: u32) -> Result<bool, BusError> {
        self.ram.compare_exchange_u32(address, old, new)
    }

    fn reservation_version(&self, address: u32) -> u64 {
        let counters = self.counters.as_ref();
        counters.map_or(0, |counters| counters.version(address))
    }

    fn store_reserved(&self, held: Reservation, new: u32) -> Result<bool, BusError> {
        let exchange = || self.compare_exchange_u32(held.address, held.value, new);
        match &self.counters {
            Some(counters) => counters.store(held, exchange),
            None => exchange(),
        }
    }

    fn direct_page(&self, address: u32, _store: bool) -> Option<&[AtomicU64]> {
        self.ram.page(address)
    }

    fn announce_translation(&self, _address: u32) {
        self.has_announced.store(true, Ordering::Relaxed);
    }

    fn announce_code(&self, _physical: u32) {
        self.has_announced.store(true, Ordering::Relaxed);
    }

    fn wait_for_others(&self) {
        self.waits.fetch_add(1, Ordering::Relaxed);
        self.has_announced.store(false, Ordering::Relaxed);
    }
}

/// How a processor runs
pub trait Engine {
    fn new(bus: &Shared) -> Self;

    /// Runs `count` instructions.
    fn run(&mut self, cpu: &mut Cpu, bus: &Shared, count: u32);
}

pub struct Interpreter;

impl Engine for Interpreter {
    fn new(_: &Shared) -> Self {
        Self
    }

    fn run(&mut self, cpu: &mut Cpu, bus: &Shared, count: u32) {
        for _ in 0..count {
            cpu.run_instruction(bus).unwrap();
        }
    }
}

const DATA: u32 = 0x8000;

/// A program whose last instruction is a branch to itself
struct Test {
    program: Program,
    lines: Vec<&'static str>,
}

impl Test {
    fn new(name: &str, lines: &[&'static str]) -> Self {
        let lines: Vec<_> = lines.iter().copied().chain(["b ."]).collect();
        Self {
            program: Program::assemble(name, lines.iter().copied()),
            lines,
        }
    }

    fn end(&self) -> u32 {
        self.program.entry() + 4 * (self.lines.len() as u32 - 1)
    }

    fn cpu(&self, number: u32) -> Cpu {
        Cpu {
            pc: self.program.entry(),
            msr: msr::FP,
            ..Cpu::new(number)
        }
    }

    /// Runs both processors to the end of the program.
    fn run<E: Engine>(&self, bus: &Shared, cpus: [Cpu; 2]) -> [Cpu; 2] {
        // Many times what a busy computer needs. A guest that hangs is a result,
        // too: a damaged list can lose all its elements.
        const LIMIT: Duration = Duration::from_secs(30);
        let start = Barrier::new(2);
        let run = |mut cpu: Cpu| {
            let mut engine = E::new(bus);
            start.wait();
            let began = Instant::now();
            while cpu.pc != self.end() {
                engine.run(&mut cpu, bus, 5000);
                assert!(began.elapsed() < LIMIT, "it hangs: {cpu:x?}");
            }
            cpu
        };
        thread::scope(|scope| {
            let threads = cpus.map(|cpu| scope.spawn(|| run(cpu)));
            threads.map(|thread| thread.join().unwrap())
        })
    }
}

/// Elements of 32 bytes: the next one, and which processor uses it now
const ELEMENTS: [u32; 4] = [DATA + 0x100, DATA + 0x120, DATA + 0x140, DATA + 0x160];

/// Takes two elements from a list, marks them, and returns them, the first one
/// first. r20 counts those that somebody else was using.
///
/// Systems take elements like this.
const LIST: [&str; 40] = [
    "1: lwarx 5,0,3",
    "cmpwi 5,0",
    "beq- 1b",
    "lwz 6,0(5)",
    "stwcx. 6,0,3",
    "bne- 1b",
    "isync",
    "lwz 7,4(5)",
    "cmpwi 7,0",
    "beq 2f",
    "addi 20,20,1",
    "2: stw 8,4(5)",
    "3: lwarx 9,0,3",
    "cmpwi 9,0",
    "beq- 3b",
    "lwz 6,0(9)",
    "stwcx. 6,0,3",
    "bne- 3b",
    "isync",
    "lwz 7,4(9)",
    "cmpwi 7,0",
    "beq 4f",
    "addi 20,20,1",
    "4: stw 8,4(9)",
    "li 7,0",
    "stw 7,4(5)",
    "5: lwarx 6,0,3",
    "stw 6,0(5)",
    "eieio",
    "stwcx. 5,0,3",
    "bne- 5b",
    "stw 7,4(9)",
    "6: lwarx 6,0,3",
    "stw 6,0(9)",
    "eieio",
    "stwcx. 9,0,3",
    "bne- 6b",
    "bdnz 1b",
    "sync",
    "nop",
];

fn list(with_counters: bool, rounds: u32) -> (Test, Shared, [Cpu; 2]) {
    let test = Test::new("list", &LIST);
    let bus = Shared::new(test.program.load(), with_counters);
    let mut link = DATA;
    for element in ELEMENTS {
        bus.write_u32(link, element).unwrap();
        link = element;
    }
    let cpus = [0, 1].map(|n| {
        let mut cpu = test.cpu(n);
        (cpu.gpr[3], cpu.gpr[8], cpu.ctr) = (DATA, n + 1, rounds);
        cpu
    });
    (test, bus, cpus)
}

/// The elements of the list, or None if it is damaged
fn elements(bus: &Shared) -> Option<Vec<u32>> {
    let mut found = vec![];
    let mut next = bus.read_u32(DATA).unwrap();
    while next != 0 {
        if found.contains(&next) || !ELEMENTS.contains(&next) {
            return None;
        }
        found.push(next);
        next = bus.read_u32(next).unwrap();
    }
    found.sort_unstable();
    Some(found)
}

/// Whether both can use the list for so many rounds
pub fn list_stays_whole<E: Engine>(with_counters: bool, rounds: u32) -> bool {
    let (test, bus, cpus) = list(with_counters, rounds);
    let cpus = test.run::<E>(&bus, cpus);
    let used_twice = cpus[0].gpr[20] + cpus[1].gpr[20];
    used_twice == 0 && elements(&bus).is_some_and(|found| found == ELEMENTS)
}

/// The same in one thread, at the worst moment: before the first processor
/// stores the second element as the first of the list, the other takes both and
/// returns the first one.
pub fn list_stays_whole_at_the_worst_moment<E: Engine>(with_counters: bool) -> bool {
    let (test, bus, cpus) = list(with_counters, 1);
    let mut cpus = cpus.map(|cpu| (cpu, E::new(&bus)));
    // Everything before the first `stwcx.`; and to the end of the third one
    for ((cpu, engine), count) in cpus.iter_mut().zip([4, 2 * 11 + 2 + 4]) {
        for _ in 0..count {
            engine.run(cpu, &bus, 1);
        }
    }
    let first = cpus.each_ref().map(|(cpu, _)| cpu.gpr[5]);
    assert_eq!(first, [ELEMENTS[0]; 2]);
    assert_eq!(bus.read_u32(DATA), Ok(ELEMENTS[0]), "it is back");
    assert_eq!(cpus[1].0.gpr[9], ELEMENTS[1], "this one is not");
    for (cpu, engine) in &mut cpus {
        for _ in 0..200 {
            engine.run(cpu, &bus, 1);
        }
        assert_eq!(cpu.pc, test.end());
    }
    let used_twice = cpus[0].0.gpr[20] + cpus[1].0.gpr[20];
    used_twice == 0 && elements(&bus).is_some_and(|found| found == ELEMENTS)
}

/// Both add to a number under a lock, and to another one with `stwcx.` alone.
/// Returns both.
pub fn count_together<E: Engine>(rounds: u32) -> [u32; 2] {
    let lines = [
        "1: lwarx 5,0,3",
        "cmpwi 5,0",
        "bne- 1b",
        "stwcx. 8,0,3",
        "bne- 1b",
        "isync",
        "lwz 5,4(3)",
        "addi 5,5,1",
        "stw 5,4(3)",
        "eieio",
        "stw 0,0(3)",
        "2: lwarx 5,0,4",
        "addi 5,5,1",
        "stwcx. 5,0,4",
        "bne- 2b",
        "bdnz 1b",
    ];
    let test = Test::new("count", &lines);
    let bus = Shared::new(test.program.load(), true);
    let cpus = [0, 1].map(|n| {
        let mut cpu = test.cpu(n);
        (cpu.gpr[3], cpu.gpr[4]) = (DATA, DATA + 8);
        (cpu.gpr[8], cpu.ctr) = (1, rounds);
        cpu
    });
    test.run::<E>(&bus, cpus);
    [4, 8].map(|offset| bus.read_u32(DATA + offset).unwrap())
}

/// In each round, both store to their own word, execute `barrier`, and read the
/// other's word. Returns in how many rounds neither saw the other's store, which
/// `sync` forbids.
pub fn rounds_without_seeing_each_other<E: Engine>(barrier: &'static str, rounds: u32) -> u32 {
    let lines = [
        "1: addi 7,7,1",
        "stw 7,0(3)",
        barrier,
        "lwz 9,0(4)",
        // 1 if the other's word is still from the last round. The place of the
        // answer changes, so that the other can read it during the next round.
        "subf 10,9,7",
        "slwi 11,7,1",
        "or 11,11,10",
        "rlwinm 14,7,2,29,29",
        "stwx 11,14,5",
        "2: lwzx 12,14,6",
        "srwi 13,12,1",
        "cmpw 13,7",
        "bne 2b",
        "and 12,12,10",
        "rlwinm 12,12,0,31,31",
        "add 20,20,12",
        "bdnz 1b",
    ];
    let test = Test::new("barrier", &lines);
    let bus = Shared::new(test.program.load(), true);
    let cpus = [0, 1].map(|n| {
        let mut cpu = test.cpu(n);
        let own = |base: u32, n: u32| DATA + base + 0x80 * n;
        (cpu.gpr[3], cpu.gpr[4]) = (own(0, n), own(0, 1 - n));
        (cpu.gpr[5], cpu.gpr[6]) = (own(0x40, n), own(0x40, 1 - n));
        cpu.ctr = rounds;
        cpu
    });
    let [first, second] = test.run::<E>(&bus, cpus);
    assert_eq!(first.gpr[20], second.gpr[20]);
    first.gpr[20]
}

/// One writes a message and then its number, the other reads the number and then
/// the message. Returns how often the message was older than its number.
pub fn messages_that_came_too_late<E: Engine>(messages: u32) -> u32 {
    // The reader compares halfwords by the sign of their difference. The writer
    // can be far ahead of it.
    assert!(messages < 1 << 15);
    let lines = [
        "cmpwi 8,0",
        "bne 2f",
        // The writer, with stores of different sizes, two of them to neighbours
        "1: addi 7,7,1",
        "stw 7,0x40(3)",
        "sth 7,0x46(3)",
        "stw 7,0x100(3)",
        "eieio",
        "stw 7,0(3)",
        "bdnz 1b",
        "b 4f",
        // The reader looks at the number until the last one is there.
        "2: lwz 7,0(3)",
        "cmpw 7,9",
        "bne 3f",
        "3: isync",
        "lwz 10,0x100(3)",
        "lhz 11,0x46(3)",
        "lwz 12,0x40(3)",
        // Later messages may have come already.
        "subf 10,7,10",
        "srwi 10,10,31",
        "add 20,20,10",
        "subf 11,7,11",
        "rlwinm 11,11,17,31,31",
        "add 20,20,11",
        "subf 12,7,12",
        "srwi 12,12,31",
        "add 20,20,12",
        "bne 2b",
        "4: nop",
    ];
    let test = Test::new("messages", &lines);
    let bus = Shared::new(test.program.load(), true);
    let cpus = [0, 1].map(|n| {
        let mut cpu = test.cpu(n);
        (cpu.gpr[3], cpu.gpr[8]) = (DATA, n);
        (cpu.gpr[9], cpu.ctr) = (messages, messages);
        cpu
    });
    test.run::<E>(&bus, cpus)[1].gpr[20]
}
