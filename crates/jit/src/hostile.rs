//! What a hostile guest could try with the tables that have a place for every
//! page. Written by somebody who did not write the tables.

use crate::Jit;
#[cfg(target_os = "linux")]
use crate::whole::{Found, Whole};
use std::{
    sync::atomic::AtomicU64,
    time::{Duration, Instant},
};
use vblub_ppc::{Bus, BusError, Cpu, Ram, hid0, msr};

const RAM_BYTES: u32 = 0xa_0000;
const TABLES: [u32; 2] = [0x8_0000, 0x9_0000];
/// Nothing maps this, and a guest may write there.
const SPARE: u32 = 0x7_fff0;
const ROM: u32 = 0xfff0_0000;
const PROGRAM: u32 = ROM + 0x1_0000;
const PAGE: u32 = 0xffff_f000;

/// RAM and a ROM, in which code is safe from the guest's stores
struct Memory {
    ram: Ram,
    rom: Ram,
    /// A page that has to be asked for each access
    device: Option<u32>,
}

impl Memory {
    fn new() -> Self {
        Self {
            ram: Ram::new(RAM_BYTES as usize),
            rom: Ram::new((ROM.wrapping_neg()) as usize),
            device: None,
        }
    }

    fn place(&self, address: u32) -> (&Ram, u32) {
        match address.checked_sub(ROM) {
            Some(offset) => (&self.rom, offset),
            None => (&self.ram, address),
        }
    }

    fn put(&self, address: u32, words: &[u32]) {
        for (address, word) in (address..).step_by(4).zip(words) {
            let (memory, offset) = self.place(address);
            memory.write_u32(offset, *word).unwrap();
        }
    }
}

macro_rules! access {
    ($read:ident, $write:ident, $type:ty) => {
        fn $read(&self, address: u32) -> Result<$type, BusError> {
            let (memory, offset) = self.place(address);
            memory.$read(offset).map_err(|_| BusError { address })
        }
        fn $write(&self, address: u32, value: $type) -> Result<(), BusError> {
            if address >= ROM {
                return Err(BusError { address });
            }
            self.ram.$write(address, value)
        }
    };
}

impl Bus for Memory {
    access!(read_u8, write_u8, u8);
    access!(read_u16, write_u16, u16);
    access!(read_u32, write_u32, u32);
    access!(read_u64, write_u64, u64);
    fn compare_exchange_u32(&self, address: u32, old: u32, new: u32) -> Result<bool, BusError> {
        self.ram.compare_exchange_u32(address, old, new)
    }
    fn direct_page(&self, address: u32, store: bool) -> Option<&[AtomicU64]> {
        if self.device == Some(address & PAGE) || store && address >= ROM {
            return None;
        }
        let (memory, offset) = self.place(address);
        memory.page(offset)
    }
}

/// Numbers for tests, the same in each run
struct Random(u32);

impl Random {
    fn below(&mut self, limit: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        ((u64::from(self.0) * u64::from(limit)) >> 32) as u32
    }

    fn pick<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.below(list.len() as u32) as usize]
    }
}

/// An instruction with three registers
fn x(d: u32, a: u32, b: u32, operation: u32) -> u32 {
    31 << 26 | d << 21 | a << 16 | b << 11 | operation << 1
}

/// One with 16 bits in it
fn d(opcode: u32, d: u32, a: u32, value: u32) -> u32 {
    opcode << 26 | d << 21 | a << 16 | value & 0xffff
}

/// `mtspr` or `mfspr`
fn spr(register: u32, number: u32, write: bool) -> u32 {
    let operation = if write { 467 } else { 339 };
    x(register, number & 31, number >> 5, operation)
}

fn load(register: u32, value: u32) -> [u32; 2] {
    [
        d(15, register, 0, value >> 16),
        d(24, register, register, value),
    ]
}

const RFI: u32 = 19 << 26 | 50 << 1;
const SC: u32 = 17 << 26 | 2;

/// Counts what an exception says, and goes on behind the instruction.
fn write_handlers(memory: &Memory) {
    let handler = [
        spr(30, 19, false),
        d(7, 28, 28, 31),
        x(28, 28, 30, 266),
        spr(30, 18, false),
        d(7, 29, 29, 31),
        x(29, 29, 30, 266),
        spr(30, 26, false),
        d(14, 30, 30, 4),
        spr(30, 26, true),
        RFI,
    ];
    for vector in [0x200, 0x300, 0x400, 0x600, 0x700, 0x800, 0xf20] {
        memory.put(ROM + vector, &handler);
    }
    // `sc` writes a page table entry, says so, and changes bits of the MSR.
    memory.put(
        ROM + 0xc00,
        &[
            d(36, 5, 3, 0),
            d(36, 6, 3, 4),
            x(0, 0, 7, 306),
            x(0, 0, 0, 598),
            spr(30, 27, false),
            x(30, 30, 8, 316),
            spr(30, 27, true),
            RFI,
        ],
    );
}

const SEGMENTS: [u32; 4] = [0, 1, 2, 15];
const PAGES: [u32; 6] = [0, 1, 2, 0x40, 0x200, 0xffff];

/// An address near the border between two pages, or somewhere else in one
fn address(random: &mut Random) -> u32 {
    let page = random.pick(&SEGMENTS) << 28 | random.pick(&PAGES) << 12;
    match random.below(4) {
        0 => page + random.below(0x1000),
        1 => page + (random.below(0x400) << 2),
        2 => page.wrapping_sub(random.below(40)),
        _ => page.wrapping_sub(random.below(33) << 2),
    }
}

/// Loads and stores of all kinds, with changes of everything that addresses
/// depend on in between
fn hostile_program(random: &mut Random) -> Vec<u32> {
    let mut words = vec![];
    let registers = [10, 11, 12, 13];
    for register in registers {
        words.extend(load(register, address(random)));
    }
    words.extend(load(14, 0));
    while words.len() < 3000 {
        let (base, data) = (random.pick(&registers), 16 + random.below(12));
        match random.below(24) {
            0..=4 => words.extend(load(base, address(random))),
            5..=9 => {
                // lwz, lwzu, lbz, lbzu, stw, stwu, stb, stbu, lhz, lhzu, lha,
                // lhau, sth, sthu, lfs, lfsu, lfd, lfdu, stfs, stfsu, stfd,
                // stfdu, lmw, stmw
                let opcode = 32 + random.below(24);
                if matches!(opcode, 46 | 47) {
                    // Not over the registers of this program
                    let first = 16 + random.below(12);
                    if opcode == 47 {
                        words.push(d(47, first, base, 0));
                    } else {
                        // Loads up to r31, which nobody uses, r28 to r30 too.
                        words.push(d(46, first, base, 0));
                    }
                } else {
                    let offset = random.pick(&[0, 0, 4, 0xfffc, 0x1000, 0xfff7]);
                    words.push(d(opcode, data, base, offset));
                }
            }
            10..=12 => {
                // lwbrx, lhbrx, stwbrx, sthbrx, dcbz, lvx, stvx, lvebx, lvehx,
                // lvewx, stvebx, stvehx, stvewx, stfiwx, lwzx, stwx, dcbst
                let operation = random.pick(&[
                    534, 790, 662, 918, 1014, 103, 231, 7, 39, 71, 135, 167, 199, 983, 23, 151, 54,
                ]);
                let register = if matches!(operation, 1014 | 54) {
                    0
                } else {
                    data
                };
                words.push(x(register, 14, base, operation));
            }
            13 => {
                // lwarx, perhaps with something between, and stwcx.
                words.push(x(data, 14, base, 20));
                if random.below(4) == 0 {
                    words.push(d(36, data, random.pick(&registers), 0));
                }
                let to = if random.below(4) == 0 {
                    random.pick(&registers)
                } else {
                    base
                };
                words.push(x(data, 14, to, 150) | 1);
            }
            14 => {
                // lswi, stswi
                let count = 1 + random.below(12);
                words.push(x(16, base, count, random.pick(&[597, 725])));
            }
            15 | 16 => {
                // mtsr, with key bits, and rarely a direct-store segment
                let direct = u32::from(random.below(12) == 0) << 31;
                let value = random.below(3) | random.below(4) << 29 | direct;
                words.extend(load(9, value));
                words.push(x(9, random.pick(&SEGMENTS), 0, 210));
            }
            17 => {
                let number = random.pick(&[536, 538, 568]);
                let size = random.pick(&[0, 1, 0xf, 0x7ff, 0x400]) << 2;
                let block = address(random) & 0xfffe_0000 & !(size << 15);
                let upper = if random.below(3) == 0 {
                    0
                } else {
                    block | size | random.below(4)
                };
                words.extend(load(9, upper));
                words.push(spr(9, number, true));
            }
            18 => {
                let number = random.pick(&[537, 539, 569]);
                let lower = random.below(2) << 17 | random.below(4) << 5 | random.below(4);
                words.extend(load(9, lower));
                words.push(spr(9, number, true));
            }
            19 if random.below(6) == 0 => {
                words.extend(load(9, random.pick(&[0, hid0::HIGH_BAT_EN])));
                words.push(spr(9, 1008, true));
            }
            19 if random.below(6) == 0 => {
                words.extend(load(9, random.pick(&TABLES)));
                words.push(spr(9, 25, true));
                for page in PAGES {
                    words.extend(load(7, page << 12));
                    words.push(x(0, 0, 7, 306));
                }
            }
            _ => {
                // Mostly to the state in which addresses are translated
                let bits = random.pick(&[0, 0, msr::PR, msr::DR, msr::DR | msr::PR]);
                words.extend(load(8, bits));
                if random.below(4) == 0 {
                    for (register, value) in [(3, SPARE), (5, 0), (6, 0)] {
                        words.extend(load(register, value));
                    }
                } else {
                    let (vsid, page) = (random.below(3), random.pick(&PAGES));
                    let group = ((vsid ^ page) & 0x3ff) * 64;
                    let slot = PAGES.iter().position(|p| *p == page).unwrap() as u32;
                    // Never two entries for the same page
                    let entry = random.pick(&TABLES) + group + 8 * slot;
                    let valid = u32::from(random.below(5) != 0) << 31;
                    let bits = random.below(4) << 5 | random.pick(&[0, 1, 2, 2, 2, 3]);
                    words.extend(load(3, entry));
                    words.extend(load(5, valid | vsid << 7 | page >> 10));
                    words.extend(load(6, random.below(0x30) << 12 | bits));
                    // Any address of the class will do.
                    words.extend(load(7, ((page % 64) << 12) | random.below(1 << 14) << 18));
                }
                words.push(SC);
            }
        }
    }
    // Again from the start, in the state that is there now
    let back = (4 * words.len() as u32).wrapping_neg() & 0x03ff_fffc;
    words.push(18 << 26 | back);
    words
}

fn jit(whole: bool) -> Jit {
    let [small, usual] = Jit::both_kinds();
    if whole { usual } else { small }
}

fn run(jit: &mut Jit, cpu: &mut Cpu, bus: &Memory, count: u32) {
    let mut left = count;
    while left != 0 {
        let ran = jit.run(cpu, bus, left, 0).unwrap();
        left -= ran;
        if left != 0 {
            jit.interpret(cpu, bus).unwrap();
            left -= 1;
        }
    }
}

/// The program must find the same memory as with the interpreter, which has no
/// such tables, and must change nothing else.
#[test]
fn a_hostile_program_reaches_only_its_pages() {
    let rounds = std::env::var("HOSTILE_ROUNDS").map_or(60, |n| n.parse().unwrap());
    let first = std::env::var("HOSTILE_FIRST").map_or(1, |n| n.parse().unwrap());
    let mut exceptions = 0;
    for seed in first..first + rounds {
        let mut random = Random(0x9e37_79b9_u32.wrapping_mul(seed));
        let program = hostile_program(&mut random);
        let machines = [Memory::new(), Memory::new()];
        for memory in &machines {
            write_handlers(memory);
            memory.put(PROGRAM, &program);
            for n in (0..0x4_8000).step_by(4) {
                memory
                    .ram
                    .write_u32(n, n.wrapping_mul(0x0101_6b55))
                    .unwrap();
            }
        }
        let mut expected = Cpu::new(0);
        expected.pc = PROGRAM;
        expected.msr = msr::IP | msr::ME | msr::FP | msr::VEC | msr::DR;
        expected.sdr1 = TABLES[0];
        let mut cpu = expected.clone();
        let mut jit = jit(true);
        for step in 0..60 {
            for _ in 0..500 {
                expected.run_instruction(&machines[0]).unwrap();
            }
            run(&mut jit, &mut cpu, &machines[1], 500);
            assert!(
                cpu == expected,
                "seed {seed}, step {step}: {cpu:x?}\n{expected:x?}"
            );
            let same = (0..RAM_BYTES).step_by(8).find(|address| {
                let [left, right] = machines.each_ref().map(|m| m.ram.read_u64(*address));
                left != right
            });
            assert_eq!(same, None, "seed {seed}, step {step}: memory");
        }
        exceptions += u32::from(cpu.gpr[28] != 0);
    }
    assert!(exceptions > rounds / 2);
}

/// How long the translated code needs for one instruction of a guest that changes
/// BATs of 256 MB, after it used one page in each 2 MB there. With `spaces`, it
/// changes all eight, and then goes through eight address spaces that all have
/// such pages.
fn time_of_block_changes(whole: bool, spaces: bool) -> Duration {
    const COUNT: u32 = 600;
    const LOOP: u32 = PROGRAM + 0x2_0000;
    let memory = Memory::new();
    write_handlers(&memory);
    let vsids = if spaces { 1..9 } else { 1..2 };
    // Each of them has one page in each 2 MB of segment 1.
    for vsid in vsids.clone() {
        for chunk in 0..128u32 {
            let page = chunk << 9 | chunk;
            let group = TABLES[0] + ((vsid ^ page) & 0x3ff) * 64;
            let entry = (group..group + 64)
                .step_by(8)
                .find(|entry| memory.ram.read_u32(*entry) == Ok(0))
                .expect("a free entry");
            memory.put(entry, &[1 << 31 | vsid << 7 | page >> 10, 0x1002]);
        }
    }
    let mut touch = vec![];
    for vsid in vsids.clone() {
        touch.extend(load(9, vsid));
        touch.push(x(9, 1, 0, 210));
        for bits in [0, msr::PR] {
            for (register, value) in [(3, SPARE), (8, bits)] {
                touch.extend(load(register, value));
            }
            touch.push(SC);
            for chunk in 0..128u32 {
                touch.extend(load(10, 1 << 28 | chunk << 21 | chunk << 12));
                touch.push(d(32, 20, 10, 0));
            }
        }
        touch.extend(load(8, msr::PR));
        touch.push(SC);
    }
    touch.push(18 << 26); // b .
    memory.put(PROGRAM, &touch);
    let mut cpu = Cpu::new(0);
    cpu.msr = msr::IP | msr::ME | msr::DR;
    (cpu.sdr1, cpu.sr[1], cpu.pc) = (TABLES[0], 1, PROGRAM);
    cpu.hid0 = hid0::HIGH_BAT_EN;
    let mut jit = jit(whole);
    run(&mut jit, &mut cpu, &memory, 10_000);
    assert_eq!((cpu.msr & msr::PR, cpu.gpr[28]), (0, 0));

    // r9 and r10 have the two contents of the BATs, r1 to r8 the segments.
    let mut changes = vec![];
    for value in [9, 10] {
        if spaces {
            changes.extend([536, 538, 540, 542, 568, 570, 572, 574].map(|n| spr(value, n, true)));
            changes.extend((1..9).map(|register| x(register, 1, 0, 210)));
        } else {
            changes.push(spr(value, 536, true));
        }
    }
    let back = (4 * changes.len() as u32).wrapping_neg() & 0x03ff_fffc;
    changes.push(18 << 26 | back);
    memory.put(LOOP, &changes);
    cpu.pc = LOOP;
    // Valid for one of the privileges each. No access follows.
    (cpu.gpr[9], cpu.gpr[10]) = (0x1000_1ffe, 0x1000_1ffd);
    for (register, value) in cpu.gpr[1..9].iter_mut().zip(1..) {
        *register = value;
    }
    run(&mut jit, &mut cpu, &memory, 100);
    let start = Instant::now();
    run(&mut jit, &mut cpu, &memory, COUNT);
    start.elapsed() / COUNT
}

/// A guest must not be able to make one instruction so slow that the thread of
/// its processor does not listen for seconds: others wait for it, and it only
/// looks every 4000 instructions.
#[ignore = "measures time; needs a quiet release build"]
#[test]
fn a_change_of_a_block_is_not_much_slower_than_before() {
    let mut is_slow = false;
    for spaces in [false, true] {
        let [before, now] = [false, true].map(|whole| time_of_block_changes(whole, spaces));
        println!(
            "spaces: {spaces}; for each instruction {before:?} before, {now:?} now; \
             4000 of them {:?} and {:?}",
            4000 * before,
            4000 * now
        );
        is_slow |= now > 5 * before;
    }
    assert!(!is_slow);
}

/// A `tlbie` counts, too, if they are in a page that has to
/// be asked for each access, where the translator cannot look at it.
#[test]
fn instructions_in_a_device_empty_the_tables() {
    const CODE: u32 = 0x3_0000;
    const DATA: u32 = 0x1000_0000;
    let mut is_old = false;
    // The interpreter, today's table, and whole tables
    for engine in [None, Some(false), Some(true)] {
        let mut memory = Memory::new();
        write_handlers(&memory);
        memory.device = Some(CODE);
        let entry = TABLES[0] + 64;
        memory.put(entry, &[1 << 31 | 1 << 7, 0x1002]);
        memory.put(0x1000, &[0x1111]);
        memory.put(0x2000, &[0x2222]);
        // lwz r20, 0(r10), then to the device and back
        memory.put(PROGRAM, &[d(32, 20, 10, 0), spr(12, 8, true), 0x4e80_0021]);
        memory.put(PROGRAM + 12, &[d(32, 21, 10, 0), 18 << 26]);
        // stw r6, 4(r3); tlbie r10; sync; blr
        let code = [
            d(36, 6, 11, 4),
            x(0, 0, 10, 306),
            x(0, 0, 0, 598),
            0x4e80_0020,
        ];
        memory.put(CODE, &code);
        let mut cpu = Cpu::new(0);
        (cpu.pc, cpu.sdr1) = (PROGRAM, TABLES[0]);
        cpu.msr = msr::IP | msr::ME | msr::DR;
        cpu.sr[1] = 1;
        // The page table by a block
        cpu.dbat[0] = [0x2000_0002, 0x8_0002];
        cpu.gpr[10] = DATA;
        cpu.gpr[11] = 0x2000_0000 + (entry - 0x8_0000);
        cpu.gpr[12] = CODE;
        cpu.gpr[6] = 0x2002;
        match engine {
            Some(whole) => run(&mut jit(whole), &mut cpu, &memory, 40),
            None => (0..40).for_each(|_| cpu.run_instruction(&memory).unwrap()),
        }
        let seen = (cpu.gpr[20], cpu.gpr[21]);
        println!("{engine:?}: {seen:x?}");
        assert_eq!(seen.0, 0x1111);
        is_old |= seen.1 != 0x2222;
    }
    assert!(!is_old);
}

/// The memory of this process and its page tables, in bytes, as the kernel counts it
#[cfg(target_os = "linux")]
fn resident() -> usize {
    let text = std::fs::read_to_string("/proc/self/status").unwrap();
    let value = |name: &str| -> usize {
        let line = text.lines().find(|line| line.starts_with(name)).unwrap();
        line.split_whitespace().nth(1).unwrap().parse().unwrap()
    };
    1024 * (value("RssAnon:") + value("VmPTE:"))
}

/// The most that a guest can make the tables of one processor need, with the lists
/// for `tlbie`. Prints it; other tests must not run at the same time.
#[cfg(target_os = "linux")]
#[ignore = "counts the memory of the whole process, so it has to run alone"]
#[test]
fn all_memory_of_the_tables_has_a_limit() {
    const FOUND: Found = Found {
        distance: 0x1234_5000,
        physical: 0,
        store: true,
        zeroing: true,
    };
    let before = resident();
    let mut whole = Whole::new().unwrap();
    let mut cpu = Cpu::new(0);
    cpu.msr = msr::DR;
    let mut most = 0;
    // One page in each 2 MB of some spaces first
    for space in 1..7 {
        cpu.sr = [space; 16];
        whole.change_segments();
        whole.choose(&cpu);
        for chunk in 0..512u32 {
            whole.insert(chunk << 21 | (chunk % 64) << 12, FOUND);
        }
    }
    most = most.max(resident() - before);
    println!("with parts of {} MB", most >> 20);
    // Then the lists: 2 GB come and go with eight blocks.
    cpu.sr = [9; 16];
    whole.change_segments();
    for round in 0..40u32 {
        cpu.dbat = std::array::from_fn(|n| [(n as u32) << 28 | 0x1ffc | (1 + round % 2), 0]);
        whole.choose(&cpu);
        for page in 0..1u32 << 19 {
            whole.insert(page << 12, FOUND);
        }
        most = most.max(resident() - before);
    }
    println!("at most {} MB", most >> 20);
    assert!(most <= 96 << 20, "{most}");
}
