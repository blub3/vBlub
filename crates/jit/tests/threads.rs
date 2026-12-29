//! Translated code of processors that run at the same time.

#[path = "../../ppc/tests/support/mod.rs"]
mod support;
#[path = "../../ppc/tests/support/together.rs"]
mod together;

use std::{num::NonZeroU32, sync::atomic::Ordering};
use together::*;
use vblub_jit::Jit;
use vblub_ppc::{Bus, Cpu, Ram, msr};

struct Translator(Jit);

impl Engine for Translator {
    fn new(bus: &Shared) -> Self {
        let jit = match &bus.counters {
            Some(counters) => Jit::in_company(counters.clone()),
            None => Jit::new(NonZeroU32::new(40).unwrap()),
        };
        Self(jit.unwrap())
    }

    fn run(&mut self, cpu: &mut Cpu, bus: &Shared, count: u32) {
        let mut left = count;
        while left != 0 {
            left -= self.0.run(cpu, bus, left, 0).unwrap();
            if left != 0 {
                self.interpret(cpu, bus);
                left -= 1;
            }
        }
    }
}

impl Translator {
    fn interpret(&mut self, cpu: &mut Cpu, bus: &Shared) {
        self.0.interpret(cpu, bus).unwrap();
        self.0
            .set_announced(bus.has_announced.load(Ordering::Relaxed));
    }
}

#[test]
fn a_list_stays_whole() {
    assert!(list_stays_whole_at_the_worst_moment::<Translator>(true));
    assert!(!list_stays_whole_at_the_worst_moment::<Translator>(false));
    assert!(list_stays_whole::<Translator>(true, 500_000));
}

#[test]
fn nothing_is_counted_twice_or_lost() {
    const ROUNDS: u32 = 500_000;
    assert_eq!(count_together::<Translator>(ROUNDS), [2 * ROUNDS; 2]);
}

#[test]
fn sync_shows_stores_to_the_other() {
    let rounds = rounds_without_seeing_each_other::<Translator>("sync", 500_000);
    assert_eq!(rounds, 0);
}

#[test]
fn messages_come_in_order() {
    for _ in 0..10 {
        assert_eq!(messages_that_came_too_late::<Translator>(30_000), 0);
    }
}

/// Numbers for test programs, the same in each run
struct Random(u32);

impl Random {
    fn below(&mut self, limit: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0 % limit
    }

    fn pick(&mut self, list: &[u32]) -> u32 {
        list[self.below(list.len() as u32) as usize]
    }
}

const CODE: u32 = 0x1000;
const CODE_WORDS: u32 = 64;
const DATA: u32 = 0x4000;
/// Four words in each of four lines, two of which share a counter
const LINES: [u32; 4] = [DATA, DATA + 32, DATA + 0x8000, DATA + 0x8020];

/// r1 to r8 point to words in `LINES`, r9 to r15 have small numbers.
fn instruction(random: &mut Random) -> u32 {
    let (pointer, number) = (1 + random.below(8), 9 + random.below(7));
    let extended = |operation: u32, d: u32, b: u32| 31 << 26 | d << 21 | b << 11 | operation << 1;
    match random.below(16) {
        0..4 => extended(20, number, pointer),        // lwarx
        4..8 => extended(150, number, pointer) | 1,   // stwcx.
        8 => 36 << 26 | number << 21 | pointer << 16, // stw
        9 => 32 << 26 | number << 21 | pointer << 16, // lwz
        10 => extended(598, 0, 0),                    // sync
        11 => extended(random.pick(&[982, 306, 566]), 0, pointer), // icbi, tlbie, tlbsync
        12 => extended(371, number, 0) | 12 << 16 | 8 << 11, // mftb
        13 => 31 << 26 | number << 21 | 22 << 16 | 339 << 1, // mfdec
        14 => extended(24 + 420, number, number),     // or
        // bne +8
        _ => 16 << 26 | 4 << 21 | 2 << 16 | 8,
    }
}

/// The translator and the interpreter do the same, while another processor
/// disturbs both in the same way between their parts.
#[test]
fn translated_code_is_like_the_interpreter() {
    let (mut stored, mut waits) = (0, 0);
    for seed in 1..400_u32 {
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9));
        let program: Vec<_> = (1..CODE_WORDS).map(|_| instruction(&mut random)).collect();
        let mut start = Cpu::new(0);
        (start.pc, start.msr) = (CODE, if seed % 8 == 0 { msr::PR } else { 0 });
        start.time_base = 0x1_0000_0005;
        for (n, register) in start.gpr.iter_mut().enumerate().skip(1) {
            let line = LINES[random.below(4) as usize];
            *register = if n < 9 {
                line + 4 * random.below(4)
            } else {
                random.below(4)
            };
        }
        let mut sides = [(); 2].map(|()| {
            let bus = Shared::new(Ram::new(0x2_0000), true);
            for (address, word) in (CODE..).step_by(4).zip(&program) {
                bus.write_u32(address, *word).unwrap();
            }
            let back = 18 << 26 | (4 * (CODE_WORDS - 1)).wrapping_neg() & 0x03ff_fffc;
            bus.write_u32(CODE + 4 * (CODE_WORDS - 1), back).unwrap();
            // The handler for illegal and privileged instructions goes on after them.
            let handler = [
                31 << 26 | 16 << 21 | 26 << 16 | 339 << 1, // mfsrr0 r16
                14 << 26 | 16 << 21 | 16 << 16 | 4,        // addi r16, r16, 4
                31 << 26 | 16 << 21 | 26 << 16 | 467 << 1, // mtsrr0 r16
                19 << 26 | 50 << 1,                        // rfi
            ];
            for (address, word) in (0x700..).step_by(4).zip(handler) {
                bus.write_u32(address, word).unwrap();
            }
            (start.clone(), bus)
        });
        let mut translator = Translator::new(&sides[0].1);
        for part in 0..20 {
            let count = 1 + random.below(100);
            let [(translated, bus), (expected, other_bus)] = &mut sides;
            translator.run(translated, bus, count);
            Interpreter.run(expected, other_bus, count);
            assert!(
                translated == expected,
                "seed {seed}, part {part}\ntranslated {translated:x?}\nexpected {expected:x?}"
            );
            let (word, store) = (random.pick(&LINES), random.below(3));
            let value = random.below(4);
            let [first, second] = [&*bus, &*other_bus].map(|bus| {
                match store {
                    0 => bus.write_u32(word, value).unwrap(),
                    1 => {
                        let mut other = Cpu::new(1);
                        (other.gpr[1], other.gpr[9]) = (word, value);
                        for operation in [20 << 1, 150 << 1 | 1] {
                            let i = 31 << 26 | 9 << 21 | 1 << 11 | operation;
                            other
                                .run_fetched(vblub_ppc::instruction::Instruction(i), bus)
                                .unwrap();
                        }
                        assert_eq!(other.cr >> 28, 2);
                    }
                    _ => {}
                }
                let words = (0..16).map(|n| bus.read_u32(LINES[n / 4] + 4 * (n as u32 % 4)));
                let versions = LINES.map(|line| bus.reservation_version(line));
                (words.collect::<Vec<_>>(), versions)
            });
            assert_eq!(first, second, "seed {seed}, part {part}");
            stored += first.1.iter().sum::<u64>();
        }
        // Translated code leaves out waits that nobody needs.
        let [some, all] = sides
            .each_ref()
            .map(|(_, bus)| bus.waits.load(Ordering::Relaxed));
        assert!(some <= all, "seed {seed}: {some}, {all}");
        waits += some;
    }
    assert!(stored > 1000 && waits > 1000, "{stored}, {waits}");
}

/// `sync` waits for the other processors only if they have something to learn,
/// also if an interrupt comes in between. `tlbsync` always waits, so `sync` need not
/// do it once more.
#[test]
fn sync_waits_after_icbi() {
    const TLBSYNC: u32 = 31 << 26 | 566 << 1;
    const SYNC: u32 = 31 << 26 | 598 << 1;
    const ICBI: u32 = 31 << 26 | 1 << 11 | 982 << 1;
    const HERE: u32 = 18 << 26;
    let bus = Shared::new(Ram::new(0x2_0000), true);
    for (address, word) in (CODE..)
        .step_by(4)
        .zip([SYNC, SYNC, ICBI, SYNC, SYNC, ICBI, TLBSYNC, SYNC, HERE])
    {
        bus.write_u32(address, word).unwrap();
    }
    bus.write_u32(0x500, 19 << 26 | 50 << 1).unwrap(); // rfi
    let mut translator = Translator::new(&bus);
    let mut cpu = Cpu::new(0);
    (cpu.pc, cpu.msr, cpu.gpr[1]) = (CODE, msr::EE, DATA);
    let waits = || bus.waits.load(Ordering::Relaxed);
    translator.run(&mut cpu, &bus, 3);
    assert_eq!((cpu.pc, waits()), (CODE + 12, 0));
    cpu.external_interrupt = true;
    translator.interpret(&mut cpu, &bus);
    assert_eq!(cpu.pc, 0x500);
    cpu.external_interrupt = false;
    // The first `sync` after each `icbi`, or the `tlbsync` before it
    translator.run(&mut cpu, &bus, 12);
    assert_eq!((cpu.pc, waits()), (CODE + 32, 2));
}

/// Only the machine knows the time, and lets a processor wait for others.
#[test]
fn some_instructions_are_left_to_the_machine() {
    let special = |operation: u32, number: u32| 31 << 26 | 3 << 21 | number << 16 | operation << 1;
    for (word, name) in [
        (special(371, 12) | 8 << 11, "mftb"),
        (special(371, 13) | 8 << 11, "mftbu"),
        (special(339, 22), "mfdec"),
        (special(566, 0), "tlbsync"),
    ] {
        let bus = Shared::new(Ram::new(0x2_0000), true);
        let add = 14 << 26 | 4 << 21 | 4 << 16 | 1; // addi r4, r4, 1
        for (address, word) in (CODE..).step_by(4).zip([add, word, add]) {
            bus.write_u32(address, word).unwrap();
        }
        let mut translator = Translator::new(&bus);
        let mut cpu = Cpu::new(0);
        (cpu.pc, cpu.msr) = (CODE, 0);
        assert_eq!(translator.0.run(&mut cpu, &bus, 3, 0), Ok(1), "{name}");
        assert_eq!((cpu.pc, cpu.gpr[4]), (CODE + 4, 1), "{name}");
    }
}
