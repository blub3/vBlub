//! The translator against the interpreter: two equal machines run the same
//! program and must stay equal, including the time.

use vblub_machine::Machine;
use vblub_ppc::{Bus, Cpu, PVR_7400, fpscr, msr};

const RAM_BYTES: u32 = 1 << 20;
/// Random programs start here.
const CODE: u32 = 0x1_0000;
const CODE_WORDS: u32 = 512;
/// Data that they change
const DATA: u32 = 0x8_0000;

/// Xorshift generator, so that every run tests the same programs
struct Random(u64);

impl Random {
    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 16) as u32
    }

    fn below(&mut self, limit: u32) -> u32 {
        self.next() % limit
    }

    fn pick<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.below(list.len() as u32) as usize]
    }

    /// A number that is likely to be special
    fn value(&mut self) -> u32 {
        match self.below(8) {
            0 => 0,
            1 => u32::MAX,
            2 => 0x8000_0000,
            3 => 0x7fff_ffff,
            4 => self.below(64),
            5 => DATA + self.below(0x1_0000),
            _ => self.next(),
        }
    }

    fn double(&mut self) -> u64 {
        let random = u64::from(self.next()) << 32 | u64::from(self.next());
        match self.below(6) {
            0 => 0,
            1 => (self.next() as i32 as f64).to_bits(),
            2 => f64::from(f32::from_bits(self.next())).to_bits(),
            // Around the smallest singles
            3 => random & !(0x7ff << 52) | u64::from(860 + self.below(50)) << 52,
            4 => 0x7ff0_0000_0000_0000 | random >> 12,
            _ => random,
        }
    }
}

/// Extended opcodes of 31 that programs may use in user mode
const EXTENDED: &[u32] = &[
    0, 4, 8, 10, 11, 19, 20, 23, 24, 26, 28, 32, 40, 54, 55, 60, 75, 86, 87, 104, 119, 124, 136,
    138, 144, 150, 151, 183, 200, 202, 215, 232, 234, 235, 246, 247, 266, 278, 279, 284, 311, 316,
    339, 343, 371, 375, 407, 412, 439, 444, 459, 467, 476, 491, 512, 520, 522, 533, 534, 535, 536,
    552, 567, 597, 598, 599, 616, 631, 648, 650, 661, 662, 663, 695, 712, 714, 725, 727, 744, 746,
    747, 759, 778, 790, 792, 824, 854, 918, 922, 954, 971, 982, 983, 1003, 1014, 6, 7, 38, 39, 71,
    103, 135, 167, 199, 231, 359, 487,
];
/// Those that are useful in supervisor mode only
const SUPERVISOR: &[u32] = &[83, 210, 242, 306, 339, 467, 566, 595, 659];

fn instruction(random: &mut Random, supervisor: bool) -> u32 {
    let operands = random.next() & 0x03ff_ffff;
    let opcode = match random.below(100) {
        0..38 => {
            let extended = if supervisor && random.below(6) == 0 {
                random.pick(SUPERVISOR)
            } else {
                random.pick(EXTENDED)
            };
            let mut word = 31 << 26 | operands & !0x7fe | extended << 1;
            if matches!(extended, 339 | 467) {
                // XER, LR, CTR, decrementer, SRR0, SPRG, BAT, HID0, VRSAVE
                let spr = random.pick(&[1, 8, 9, 22, 26, 273, 276, 287, 538, 1008, 256]);
                word = word & !0x1f_f800 | (spr & 31) << 16 | (spr >> 5) << 11;
            }
            if extended == 371 {
                let half = random.pick(&[268, 268, 269]);
                word = word & !0x1f_f800 | (half & 31) << 16 | (half >> 5) << 11;
            }
            return word;
        }
        // Loads and stores near a pointer: r1-r3 point to the data.
        38..58 => {
            let opcode = random.pick(&[
                32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49, 50, 51, 52,
                53, 54, 55,
            ]);
            let base = 1 + random.below(3);
            let offset = random.next() as u16 as i16 >> random.below(12);
            return opcode << 26 | operands & 31 << 21 | base << 16 | u32::from(offset as u16);
        }
        // Branches inside the program, mostly forward
        58..66 => {
            let distance = (random.below(24) as i32 - 6) * 4;
            let link = u32::from(random.below(8) == 0);
            return if random.below(4) == 0 {
                18 << 26 | distance as u32 & 0x03ff_fffc | link
            } else {
                16 << 26 | operands & 0x03ff_0000 | distance as u32 & 0xfffc | link
            };
        }
        66..72 => {
            let extended = random.pick(&[0, 16, 33, 129, 150, 193, 225, 257, 289, 417, 449, 528]);
            return 19 << 26 | operands & !0x7fe | extended << 1;
        }
        72..76 => {
            let extended = random.pick(&[0, 12, 18, 20, 21, 25, 28, 32, 40, 72, 264, 583, 711]);
            return 63 << 26 | operands & !0x7fe | extended << 1;
        }
        76..78 => return 4 << 26 | operands,
        // System call
        79 => return 0x4400_0002,
        // Anything
        78 => return random.next(),
        _ => random.pick(&[
            3, 7, 8, 10, 11, 12, 13, 14, 15, 20, 21, 23, 24, 25, 26, 27, 28, 29,
        ]),
    };
    opcode << 26 | operands
}

/// Puts code into the program that toggles bits of the MSR.
fn change_state(words: &mut [u32], random: &mut Random) {
    for _ in 0..random.below(12) {
        let place = random.below(CODE_WORDS - 4) as usize;
        let register = 8 + random.below(20);
        let (opcode, bit) = match random.below(10) {
            // xoris
            0 => (27, msr::VEC >> 16),
            // xori
            1 => (26, msr::SE),
            2 => (26, msr::BE),
            3 => (26, msr::FP),
            4 => (26, msr::PR),
            5 => (26, msr::DR),
            6 => (26, msr::IR | msr::DR),
            7 => (26, msr::FE0 | msr::FE1),
            _ => (26, msr::EE),
        };
        let mfmsr = 31 << 26 | register << 21 | 83 << 1;
        let toggle = opcode << 26 | register << 21 | register << 16 | bit;
        let mtmsr = 31 << 26 | register << 21 | 146 << 1;
        words[place..place + 3].copy_from_slice(&[mfmsr, toggle, mtmsr]);
    }
}

/// Puts branches into the program that follow what sets their condition.
fn compare_and_branch(words: &mut [u32], random: &mut Random) {
    for _ in 0..60 {
        let mut place = random.below(CODE_WORDS - 6) as usize;
        let mut field = random.below(8);
        let (a, b, d) = (random.below(32), random.below(32), 4 + random.below(28));
        // The same register twice is equal.
        let b = if random.below(3) == 0 { a } else { b };
        let registers = d << 21 | a << 16 | b << 11;
        words[place] = match random.below(10) {
            // cmpw, cmplw
            n @ (0 | 1) => 31 << 26 | field << 23 | a << 16 | b << 11 | (32 * n) << 1,
            // cmplwi, cmpwi
            n @ 2..6 => (10 + n % 2) << 26 | field << 23 | a << 16 | random.below(3),
            n => {
                field = 0;
                match n {
                    // andi.
                    6 => 28 << 26 | registers & !0xffff | 1 << random.below(16),
                    // subf., addo., divwo.
                    7 => 31 << 26 | registers | 40 << 1 | 1,
                    8 => 31 << 26 | registers | 1 << 10 | 266 << 1 | 1,
                    _ => 31 << 26 | registers | 1 << 10 | 491 << 1 | 1,
                }
            }
        };
        for _ in 0..1 + random.below(3) {
            place += 1;
            let bit = 4 * field + random.below(4);
            // Mostly without counting
            let count = if random.below(4) == 0 { 0 } else { 4 };
            let options = random.next() & 0x1a | count;
            let link = u32::from(random.below(6) == 0);
            let branch = options << 21 | bit << 16 | link;
            words[place] = if random.below(4) == 0 {
                // bclr
                19 << 26 | branch | 16 << 1
            } else {
                16 << 26 | branch | (random.below(12) * 4)
            };
        }
    }
}

/// Every exception skips the instruction that caused it, and system calls
/// just go on. The handler uses SPRG2 and SPRG3 to keep registers.
#[rustfmt::skip]
const HANDLER: [u32; 12] = [
    0x7ff2_43a6, // mtsprg 2,r31
    0x7ff3_43a6, // mtsprg 3,r31
    0x7ffa_02a6, // mfsrr0 r31
    0x3bff_0004, // addi r31,r31,4
    0x7ffa_03a6, // mtsrr0 r31
    0x7ff2_42a6, // mfsprg r31,2
    0x4c00_0064, // rfi
    0, 0, 0, 0, 0,
];
/// The same without skipping, for interrupts
#[rustfmt::skip]
const INTERRUPT_HANDLER: [u32; 1] = [0x4c00_0064];

struct Program {
    words: Vec<u32>,
    data: Vec<u32>,
    cpu: Cpu,
}

impl Program {
    fn new(seed: u64) -> Self {
        let mut random = Random((seed + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let supervisor = random.below(2) == 0;
        let mut words: Vec<_> = (0..CODE_WORDS)
            .map(|_| instruction(&mut random, supervisor))
            .collect();
        if supervisor {
            change_state(&mut words, &mut random);
        }
        let data = (0..0x4000).map(|_| random.value()).collect();
        let mut cpu = Cpu::new(0);
        cpu.pc = CODE;
        cpu.msr = msr::FP | msr::VEC | msr::ME | msr::EE;
        if !supervisor {
            cpu.msr |= msr::PR;
        }
        if random.below(8) == 0 {
            cpu.msr &= !(msr::FP | msr::VEC);
        }
        if random.below(8) == 0 {
            cpu.msr |= msr::FE0 | msr::FE1;
        }
        if random.below(3) != 0 {
            translate_addresses(&mut cpu, &mut random);
        }
        cpu.gpr = std::array::from_fn(|_| random.value());
        for pointer in &mut cpu.gpr[1..4] {
            *pointer = DATA + random.below(0x1_0000);
        }
        cpu.fpr = std::array::from_fn(|_| random.double());
        cpu.vr = std::array::from_fn(|_| {
            u128::from(random.double()) << 64 | u128::from(random.double())
        });
        cpu.cr = random.next();
        cpu.xer = vblub_ppc::Xer::from_bits(random.next());
        cpu.lr = CODE + random.below(CODE_WORDS) * 4;
        cpu.ctr = CODE + random.below(CODE_WORDS) * 4;
        cpu.decrementer = random.below(200);
        Self { words, data, cpu }
    }

    /// Whether the last word is a branch back to the start
    fn repeats(&self) -> bool {
        let back = 4 * (self.words.len() as u32).wrapping_sub(1);
        self.words.last() == Some(&(0x4800_0000 | back.wrapping_neg() & 0x03ff_fffc))
    }

    fn machine(&self) -> Machine {
        let mut machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
        let put = |address: u32, words: &[u32]| {
            for (address, word) in (address..).step_by(4).zip(words) {
                machine.board.write_u32(address, *word).unwrap();
            }
        };
        for vector in 1..=0x2f {
            put(vector << 8, &HANDLER);
        }
        // External interrupt, decrementer; the page tables are never found.
        for vector in [0x500, 0x900] {
            put(vector, &INTERRUPT_HANDLER);
        }
        put(CODE, &self.words);
        // Back to the start at the end. This must not hide longer programs.
        assert!(self.words.len() <= CODE_WORDS as usize || self.repeats());
        if !self.repeats() {
            let back = 0x4800_0000 | (4 * CODE_WORDS).wrapping_neg() & 0x03ff_fffc;
            put(CODE + 4 * CODE_WORDS, &[back]);
        }
        put(DATA, &self.data);
        machine.cpu = self.cpu.clone();
        // Exceptions go to RAM.
        machine.cpu.msr &= !msr::IP;
        machine
    }
}

/// Maps the RAM to itself, except that writing to one part is forbidden.
fn translate_addresses(cpu: &mut Cpu, random: &mut Random) {
    cpu.msr |= msr::IR | msr::DR;
    cpu.ibat[0] = [0x0000_001f, 2];
    cpu.dbat[0] = [DATA & !0x1_ffff | 3, DATA & !0x1_ffff | 2];
    // The code, read-only
    cpu.dbat[1] = [3, 1];
    // The same data somewhere else
    let far = random.next() & 0xf000_0000 | 0x0400_0000;
    cpu.dbat[2] = [far | 3, DATA & !0x1_ffff | 2];
}

fn memory(machine: &Machine) -> Vec<u32> {
    let read = |address| machine.board.read_u32(address).unwrap();
    (0..RAM_BYTES).step_by(4).map(read).collect()
}

/// The registers that differ, one per line
fn difference(expected: &Cpu, actual: &Cpu) -> String {
    let [expected, actual] = [expected, actual].map(|cpu| format!("{cpu:x?}"));
    let words = |text: &str| text.split(", ").map(str::to_owned).collect::<Vec<_>>();
    let pairs = words(&expected).into_iter().zip(words(&actual));
    let differing = pairs.enumerate().filter(|(_, (a, b))| a != b);
    differing
        .map(|(n, (a, b))| format!("{n}: {a} | {b}\n"))
        .collect()
}

/// Finds the instruction after which the machines differ first.
fn first_difference(program: &Program) -> String {
    let mut expected = program.machine();
    let mut path = String::new();
    for count in 1..20_000 {
        let pc = expected.cpu.pc;
        let word = expected.board.read_u32(pc & !3);
        path += &format!("{count}: {pc:x} {word:08x?}\n");
        let _ = expected.run(1, |_, _| {});
        let mut machine = program.machine();
        machine.use_translator().unwrap();
        let _ = machine.run(count, |_, _| {});
        let difference = difference(&expected.cpu, &machine.cpu);
        if !difference.is_empty() {
            // The instructions of the last block, more or less
            let lines: Vec<_> = path.lines().collect();
            let last = lines[lines.len().saturating_sub(20)..].join("\n");
            return format!("{last}\n{difference}");
        }
    }
    "only with other lengths".into()
}

/// Returns false if the program changed code. Then the results may differ,
/// because it does not invalidate the instruction cache.
fn compare(seed: u64, change: fn(&mut [u32], &mut Random)) -> bool {
    let mut program = Program::new(seed);
    change(&mut program.words, &mut Random(seed + 1));
    let (mut expected, mut machine) = (program.machine(), program.machine());
    assert!(
        machine.use_translator().unwrap(),
        "this computer is too old"
    );
    let mut original = memory(&expected);
    original.truncate(DATA as usize / 4);
    let mut events = [vec![], vec![]];
    // Different lengths, so that blocks are cut in different places
    for (round, count) in [1, 7, 40, 200, 1000, 3000, 5000].into_iter().enumerate() {
        let results = [&mut expected, &mut machine]
            .into_iter()
            .zip(&mut events)
            .map(|(machine, events)| machine.run(count, |pc, event| events.push((pc, event))))
            .collect::<Vec<_>>();
        assert_eq!(results[0], results[1], "seed {seed}, round {round}");
        let code = |machine: &Machine| {
            let mut words = memory(machine);
            words.truncate(DATA as usize / 4);
            words
        };
        if code(&expected) != original {
            return false;
        }
        let difference = difference(&expected.cpu, &machine.cpu);
        if !difference.is_empty() {
            panic!("seed {seed}, round {round}\n{}", first_difference(&program));
        }
        assert_eq!(events[0], events[1], "seed {seed}, round {round}");
        if results[0].is_err() {
            break;
        }
    }
    assert!(memory(&expected) == memory(&machine), "seed {seed}: memory");
    true
}

#[test]
fn random_programs_give_the_same_results() {
    compare_programs(|_, _| {});
}

#[test]
fn branches_after_compares_give_the_same_results() {
    compare_programs(compare_and_branch);
}

fn compare_programs(change: fn(&mut [u32], &mut Random)) {
    // Not more, because of `small_tables_give_the_same_results`
    let threads = std::thread::available_parallelism()
        .map_or(1, usize::from)
        .min(8) as u64;
    const PROGRAMS: u64 = 400;
    let valid = std::thread::scope(|scope| {
        let run = |thread| {
            let seeds = (thread..PROGRAMS).step_by(threads as usize);
            seeds.filter(|seed| compare(*seed, change)).count()
        };
        let running: Vec<_> = (0..threads).map(|n| scope.spawn(move || run(n))).collect();
        let counts = running.into_iter().map(|thread| thread.join().unwrap());
        counts.sum::<usize>()
    });
    // Otherwise this test says little.
    assert!(valid > PROGRAMS as usize / 2, "only {valid} programs count");
}

/// Instructions of the test below
mod code {
    pub const CALL_CTR: u32 = 0x4e80_0421;
    pub const RETURN: u32 = 0x4e80_0020;
    pub const ISYNC: u32 = 0x4c00_012c;

    pub fn immediate(opcode: u32, d: u32, a: u32, value: u32) -> u32 {
        opcode << 26 | d << 21 | a << 16 | value
    }

    pub fn extended(d: u32, a: u32, b: u32, opcode: u32) -> u32 {
        31 << 26 | d << 21 | a << 16 | b << 11 | opcode << 1
    }

    pub fn li(d: u32, value: u32) -> u32 {
        immediate(14, d, 0, value)
    }

    pub fn lwz(d: u32, a: u32) -> u32 {
        immediate(32, d, a, 0)
    }

    pub fn stw(s: u32, a: u32) -> u32 {
        immediate(36, s, a, 0)
    }

    pub fn copy(to: u32, from: u32) -> u32 {
        immediate(24, from, to, 0)
    }

    pub fn mtspr(number: u32, s: u32) -> u32 {
        extended(s, number & 31, number >> 5, 467)
    }

    pub fn mfspr(d: u32, number: u32) -> u32 {
        extended(d, number & 31, number >> 5, 339)
    }

    pub fn mtsr(segment: u32, s: u32) -> u32 {
        extended(s, segment, 0, 210)
    }

    pub fn tlbie(address: u32) -> u32 {
        extended(0, 0, address, 306)
    }

    pub fn mtmsr(s: u32) -> u32 {
        extended(s, 0, 0, 146)
    }

    pub fn icbi(address: u32) -> u32 {
        extended(0, 0, address, 982)
    }
}

/// Calls a function and reads a word at one address while everything behind
/// the address changes: segment, page table entry, the code itself, BATs.
#[test]
fn changed_mappings_and_code_take_effect() {
    use code::*;
    const ADDRESS: u32 = 0x2000_0000;
    const PAGES: [u32; 3] = [0x9_0000, 0xa_0000, 0xb_0000];
    const TABLE: u32 = 0xc_0000;
    let entry = |vsid: u32| TABLE + vsid * 64;
    let mapping = |page: u32| PAGES[page as usize] | 2;

    let call_and_read = |result: u32| [mtspr(9, 4), CALL_CTR, copy(result, 20), lwz(result + 1, 4)];
    let mut words = vec![];
    // Twice, so that the second round finds translated code
    for _ in 0..2 {
        words.extend([mtsr(2, 5), stw(8, 9), tlbie(4), ISYNC]);
        words.extend([stw(3, 10), icbi(10), ISYNC]);
        words.extend(call_and_read(21));
        words.extend([mtsr(2, 6), ISYNC]);
        words.extend(call_and_read(23));
        // The page of address space 2 moves.
        words.extend([stw(7, 9), tlbie(4), ISYNC]);
        words.extend(call_and_read(25));
        // The function changes: first one line, then "everything".
        words.extend([stw(11, 10), icbi(4), ISYNC]);
        words.extend(call_and_read(27));
        words.extend([stw(12, 10), mtspr(1008, 13), ISYNC]);
        words.extend(call_and_read(29));
        // A BAT hides the page from loads.
        words.extend([mtspr(539, 15), mtspr(538, 14), ISYNC, lwz(16, 4)]);
        words.extend([mtspr(538, 0), ISYNC, lwz(17, 4)]);
    }
    let end = CODE + 4 * words.len() as u32;
    words.push(0x4800_0000);

    let run = |translate: bool| {
        let mut machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
        let write = |address, word| machine.board.write_u32(address, word).unwrap();
        for (address, word) in (CODE..).step_by(4).zip(&words) {
            write(address, *word);
        }
        for (n, page) in (1..).zip(PAGES) {
            write(page, li(20, n));
            write(page + 4, RETURN);
        }
        for vsid in [1, 2] {
            write(entry(vsid), 1 << 31 | vsid << 7);
            write(entry(vsid) + 4, mapping(vsid - 1));
        }
        let cpu = &mut machine.cpu;
        cpu.pc = CODE;
        cpu.msr = msr::IR | msr::DR;
        cpu.sdr1 = TABLE;
        (cpu.ibat[0], cpu.dbat[0]) = ([0x1f, 2], [0x1f, 2]);
        cpu.gpr[3] = li(20, 3);
        (cpu.gpr[4], cpu.gpr[5], cpu.gpr[6]) = (ADDRESS, 1, 2);
        (cpu.gpr[7], cpu.gpr[8], cpu.gpr[9]) = (mapping(2), mapping(1), entry(2) + 4);
        cpu.gpr[10] = PAGES[2];
        (cpu.gpr[11], cpu.gpr[12]) = (li(20, 4), li(20, 5));
        cpu.gpr[13] = vblub_ppc::hid0::ICFI;
        (cpu.gpr[14], cpu.gpr[15]) = (ADDRESS | 3, 2);
        if translate {
            assert!(machine.use_translator().unwrap());
        }
        machine.run(400, |_, _| {}).unwrap();
        assert_eq!(machine.cpu.pc, end);
        machine.cpu
    };
    let expected = run(false);
    let results: Vec<_> = (1..=5).flat_map(|n| [n, li(20, n)]).collect();
    assert_eq!(expected.gpr[21..31], results);
    // What is at physical address 0, then the function again
    assert_eq!(expected.gpr[16..18], [0, li(20, 5)]);
    let difference = difference(&expected, &run(true));
    assert!(difference.is_empty(), "{difference}");
}

/// A function that is mapped at two addresses and called in two modes changes,
/// and `icbi` names one of the addresses.
#[test]
fn changed_code_takes_effect_at_all_addresses_and_modes() {
    use code::*;
    const FUNCTION: u32 = 0x9_0000;
    // Not at the same place in tables that ignore the upper bits
    const ALIAS: u32 = 0x2000_1000;
    const TABLE: u32 = 0xc_0000;
    const VSID: u32 = 4;
    let (addresses, modes) = ([4, 5], [6, 7]);

    let mut words = vec![];
    // Twice, so that the second round finds translated code
    for _ in 0..2 {
        // The new instruction, and the address for `icbi`
        for (round, (change, address)) in [(8, 4), (9, 5)].into_iter().enumerate() {
            words.extend([stw(change, 4), icbi(address), ISYNC]);
            let mut result = 21 + 4 * round as u32;
            // The mode from before the change comes first, for which code is
            // still known.
            for mode in [modes[round], modes[1 - round]] {
                words.extend([mtmsr(mode), ISYNC]);
                for address in addresses {
                    words.extend([mtspr(9, address), CALL_CTR, copy(result, 20)]);
                    result += 1;
                }
            }
        }
    }
    let end = CODE + 4 * words.len() as u32;
    words.push(0x4800_0000);

    let run = |translate: bool| {
        let mut machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
        let write = |address, word| machine.board.write_u32(address, word).unwrap();
        for (address, word) in (CODE..).step_by(4).zip(&words) {
            write(address, *word);
        }
        write(FUNCTION + 4, RETURN);
        let entry = TABLE + (VSID ^ 1) * 64;
        write(entry, 1 << 31 | VSID << 7);
        write(entry + 4, FUNCTION | 2);
        let cpu = &mut machine.cpu;
        cpu.pc = CODE;
        cpu.msr = msr::IR | msr::DR;
        cpu.sdr1 = TABLE;
        cpu.sr[2] = VSID;
        (cpu.ibat[0], cpu.dbat[0]) = ([0x1f, 2], [0x1f, 2]);
        (cpu.gpr[4], cpu.gpr[5]) = (FUNCTION, ALIAS);
        (cpu.gpr[6], cpu.gpr[7]) = (cpu.msr, cpu.msr | msr::FP);
        (cpu.gpr[8], cpu.gpr[9]) = (li(20, 1), li(20, 2));
        if translate {
            assert!(machine.use_translator().unwrap());
        }
        machine.run(400, |_, _| {}).unwrap();
        assert_eq!(machine.cpu.pc, end);
        machine.cpu
    };
    let expected = run(false);
    assert_eq!(expected.gpr[21..29], [1, 1, 1, 1, 2, 2, 2, 2]);
    let difference = difference(&expected, &run(true));
    assert!(difference.is_empty(), "{difference}");
}

/// HID0 switches four more BATs on and off, which lead to another function and
/// other data. Its bits for napping change nothing.
#[test]
fn hid0_switches_blocks_on_and_off() {
    use code::*;
    use vblub_ppc::hid0;
    // A page, or part of the block that BATs 4 map
    const ADDRESS: u32 = 0x2001_0000;
    const TABLE: u32 = 0xc_0000;
    const VSID: u32 = 0x14;
    const FUNCTION: u32 = 0x9_0000;
    const OTHER: u32 = 0xb_0000;
    let call_and_read = |result: u32| [mtspr(9, 4), CALL_CTR, copy(result, 20), lwz(result + 1, 4)];
    let mut words = vec![];
    // Twice, so that the second round finds translated code
    for _ in 0..2 {
        for (result, value) in [(21, 5), (23, 6), (25, 7), (27, 8), (29, 5)] {
            words.extend([mtspr(1008, value), ISYNC]);
            words.extend(call_and_read(result));
        }
    }
    let end = CODE + 4 * words.len() as u32;
    words.push(0x4800_0000);

    let run = |translate: bool| {
        let mut machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
        let write = |address, word| machine.board.write_u32(address, word).unwrap();
        for (address, word) in (CODE..).step_by(4).zip(&words) {
            write(address, *word);
        }
        for (n, function) in (1..).zip([FUNCTION, OTHER]) {
            write(function, li(20, n));
            write(function + 4, RETURN);
        }
        let entry = TABLE + (VSID ^ 0x10) * 64;
        write(entry, 1 << 31 | VSID << 7);
        write(entry + 4, FUNCTION | 2);
        let cpu = &mut machine.cpu;
        cpu.pc = CODE;
        cpu.msr = msr::IR | msr::DR;
        cpu.sdr1 = TABLE;
        cpu.sr[2] = VSID;
        for bats in [&mut cpu.ibat, &mut cpu.dbat] {
            bats[0] = [0x1f, 2];
            bats[4] = [ADDRESS & !0x1_ffff | 2, OTHER & !0x1_ffff | 2];
        }
        (cpu.gpr[4], cpu.gpr[5]) = (ADDRESS, 0);
        (cpu.gpr[6], cpu.gpr[7]) = (hid0::HIGH_BAT_EN, hid0::HIGH_BAT_EN | hid0::NAP);
        cpu.gpr[8] = hid0::NAP;
        if translate {
            assert!(machine.use_translator().unwrap());
        }
        machine.run(400, |_, _| {}).unwrap();
        (machine.cpu.pc, machine.cpu)
    };
    let (pc, expected) = run(false);
    assert_eq!(pc, end);
    let [first, second] = [1, 2].map(|n| [n, li(20, n)]);
    let results = [first, second, second, first, first].concat();
    assert_eq!(expected.gpr[21..31], results);
    let difference = difference(&expected, &run(true).1);
    assert!(difference.is_empty(), "{difference}");
}

/// Two address spaces that a guest switches between. A page is at the same
/// address in both, with another function and other data.
mod spaces {
    use super::{code::*, *};

    pub const ADDRESS: u32 = 0x2000_0000;
    /// Functions that return 1, 2 and 3
    pub const FUNCTIONS: [u32; 3] = [0x9_0000, 0xa_0000, 0xb_0000];
    pub const TABLE: u32 = 0xc_0000;
    pub const OTHER_TABLE: u32 = 0xd_0000;
    /// What a function returns if it, or its data, may not be used
    pub const FORBIDDEN: u32 = 9;
    pub const KEY: u32 = 1 << 30;
    pub const NO_EXECUTE: u32 = 1 << 28;

    pub fn entry(table: u32, vsid: u32) -> u32 {
        table + vsid * 64
    }

    /// The registers from 4 on that programs use: the address, two segments,
    /// and the place of the first one's entry
    pub const REGISTERS: [u32; 4] = [ADDRESS, 1, 2, TABLE + 64 + 4];

    /// Calls the function and reads its first word. Results are added up in
    /// r28 and r29, so that the order counts.
    pub fn call_and_read() -> Vec<u32> {
        let add = |d, value| [immediate(7, d, d, 11), extended(d, d, value, 266)];
        let mut words = vec![mtspr(9, 4), CALL_CTR];
        words.extend(add(28, 20));
        words.push(lwz(20, 4));
        words.extend(add(29, 20));
        words
    }

    pub fn machine(words: &[u32], registers: &[(usize, u32)]) -> Machine {
        let mut machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
        let put = |address: u32, words: &[u32]| {
            for (address, word) in (address..).step_by(4).zip(words) {
                machine.board.write_u32(address, *word).unwrap();
            }
        };
        put(CODE, words);
        for (n, function) in (1..).zip(FUNCTIONS) {
            put(function, &[li(20, n), RETURN]);
        }
        for (table, first) in [(TABLE, 0), (OTHER_TABLE, 1)] {
            for vsid in [1, 2] {
                let function = FUNCTIONS[first + vsid as usize - 1];
                put(entry(table, vsid), &[1 << 31 | vsid << 7, function | 2]);
            }
        }
        // Forbidden data: go on after the load. Forbidden code: return.
        const RFI: u32 = 0x4c00_0064;
        let skip = [li(20, FORBIDDEN), mfspr(19, 26), immediate(14, 19, 19, 4)];
        put(0x300, &skip);
        put(0x30c, &[mtspr(26, 19), RFI]);
        put(
            0x400,
            &[li(20, FORBIDDEN), mfspr(19, 8), mtspr(26, 19), RFI],
        );
        let cpu = &mut machine.cpu;
        cpu.pc = CODE;
        cpu.msr = msr::IR | msr::DR;
        cpu.sdr1 = TABLE;
        (cpu.ibat[0], cpu.dbat[0]) = ([0x1f, 2], [0x1f, 2]);
        cpu.gpr[4..8].copy_from_slice(&REGISTERS);
        for (n, value) in registers {
            cpu.gpr[*n] = *value;
        }
        machine
    }

    /// Runs a program twice in a row on both engines. `expected` has the results
    /// of the calls.
    pub fn check(name: &str, words: &[u32], registers: &[(usize, u32)], expected: &[u32]) {
        let twice = [words, words].concat();
        let results = [expected, expected].concat();
        let sum = results
            .iter()
            .fold(0_u32, |sum, n| sum.wrapping_mul(11).wrapping_add(*n));
        assert_eq!(compare(name, &twice, registers, &[]).gpr[28], sum, "{name}");
    }

    /// Runs a program on both engines, after writing some more words, and returns
    /// the state at the end.
    pub fn compare(
        name: &str,
        words: &[u32],
        registers: &[(usize, u32)],
        memory: &[(u32, u32)],
    ) -> Cpu {
        let end = CODE + 4 * words.len() as u32;
        assert!(end < FUNCTIONS[0]);
        let words = [words, &[0x4800_0000]].concat();
        let [interpreted, translated] = [false, true].map(|translate| {
            let mut machine = machine(&words, registers);
            for (address, word) in memory {
                machine.board.write_u32(*address, *word).unwrap();
            }
            if translate {
                assert!(machine.use_translator().unwrap());
            }
            for _ in 0..500 {
                machine.run(2000, |_, _| {}).unwrap();
            }
            assert_eq!(machine.cpu.pc, end, "{name}");
            machine.cpu
        });
        let difference = difference(&interpreted, &translated);
        assert!(difference.is_empty(), "{name}: {difference}");
        interpreted
    }
}

/// What a guest changes while another address space is active has to take effect
/// when it comes back.
#[test]
fn changes_of_an_inactive_space_take_effect() {
    use code::*;
    use spaces::*;
    // Both spaces are known afterwards, and the second one is active.
    let visit_both = |words: &mut Vec<u32>| {
        for segment in [5, 6] {
            words.extend([mtsr(2, segment), ISYNC]);
            words.extend(call_and_read());
        }
    };
    let program = |change: &[u32], undo: &[u32]| {
        let mut words = vec![];
        visit_both(&mut words);
        for step in [change, undo] {
            words.extend(step);
            words.extend([ISYNC, mtsr(2, 5), ISYNC]);
            words.extend(call_and_read());
            words.extend([mtsr(2, 6), ISYNC]);
        }
        words
    };
    // The entry in the page table
    let mapping = [(10, FUNCTIONS[2] | 2), (11, FUNCTIONS[0] | 2)];
    let words = program(&[stw(10, 7), tlbie(4)], &[stw(11, 7), tlbie(4)]);
    check("tlbie", &words, &mapping, &[1, 2, 3, 1]);

    // `tlbie` for another page of the same class
    let mapping = [mapping[0], mapping[1], (12, ADDRESS + (64 << 12))];
    let words = program(&[stw(10, 7), tlbie(12)], &[stw(11, 7), tlbie(12)]);
    check("class", &words, &mapping, &[1, 2, 3, 1]);

    // The place of the page table
    let tables = [(10, OTHER_TABLE), (11, TABLE)];
    let words = program(&[mtspr(25, 10)], &[mtspr(25, 11)]);
    check("SDR1", &words, &tables, &[1, 2, 2, 1]);

    // A block of 128 KB instead of the page: BATs 1, or BATs 4 and HID0
    let blocks = [(10, ADDRESS | 2), (11, FUNCTIONS[1] | 2), (12, 0)];
    let on = [
        mtspr(531, 11),
        mtspr(530, 10),
        mtspr(539, 11),
        mtspr(538, 10),
    ];
    let words = program(&on, &[mtspr(530, 12), mtspr(538, 12)]);
    check("BAT", &words, &blocks, &[1, 2, 2, 1]);

    let mut blocks = blocks.to_vec();
    blocks.push((13, vblub_ppc::hid0::HIGH_BAT_EN));
    let mut words = vec![
        mtspr(561, 11),
        mtspr(560, 10),
        mtspr(569, 11),
        mtspr(568, 10),
    ];
    words.extend(program(&[mtspr(1008, 13)], &[mtspr(1008, 12)]));
    check("HID0", &words, &blocks, &[1, 2, 2, 1]);

    // The function itself
    let function = [(10, li(20, 5)), (11, li(20, 1)), (12, FUNCTIONS[0])];
    let words = program(&[stw(10, 12), icbi(12)], &[stw(11, 12), icbi(12)]);
    check("icbi", &words, &function, &[1, 2, 5, 1]);
}

/// Segments with the same pages may still allow different things.
#[test]
fn permissions_of_a_segment_apply_at_once() {
    use code::*;
    use spaces::*;
    let words = |segments: [u32; 2]| {
        let mut words = vec![stw(10, 7), tlbie(4)];
        for segment in segments {
            words.extend([mtsr(2, segment), ISYNC]);
            words.extend(call_and_read());
        }
        words
    };
    for (name, bit) in [("key", KEY), ("no-execute", NO_EXECUTE)] {
        // Only without the key, the page may be used at all.
        let registers = [(10, FUNCTIONS[0]), (6, 1 | bit)];
        check(name, &words([5, 6]), &registers, &[1, FORBIDDEN]);
        check(name, &words([6, 5]), &registers, &[FORBIDDEN, 1]);
    }
}

/// A kernel changes the registers that translate addresses while nothing is
/// translated. What they contain in the end counts from then on.
#[test]
fn changes_without_translation_count_later() {
    use code::*;
    use spaces::*;
    // For instructions and for data, the lower half first
    let set = |upper, lower| {
        [
            mtspr(531, lower),
            mtspr(530, upper),
            mtspr(539, lower),
            mtspr(538, upper),
        ]
    };
    let [none, two] = [set(13, 13), set(10, 11)];
    let [first, second] = [[mtsr(2, 5)], [mtsr(2, 6)]];
    let steps: &[(&[&[u32]], u32)] = &[
        (&[&first, &none], 1),
        // There and back
        (&[&two, &none], 1),
        (&[&second, &first], 1),
        (&[&two], 2),
        (&[&none, &two], 2),
        (&[&two, &none], 1),
        (&[&none, &first], 1),
        (&[&two, &second, &none, &first], 1),
    ];
    let registers = [
        (8, FUNCTIONS[0]),
        (10, ADDRESS | 2),
        (11, FUNCTIONS[1] | 2),
        (13, 0),
        (15, 0),
        (16, msr::IR | msr::DR),
        (17, msr::IR),
        (18, msr::DR),
    ];
    // Translation is switched on by mtmsr, or by a return from an exception to
    // the instruction after it.
    let next = 0x4800_0005; // bl
    let address = [next, mfspr(19, 8), immediate(14, 19, 19, 20)];
    let rfi = [mtspr(26, 19), mtspr(27, 16), 0x4c00_0064];
    let by_rfi = [address, rfi].concat();
    let by_mtmsr = vec![mtmsr(16), ISYNC];
    for (between, on) in [
        (None, &by_mtmsr),
        (Some(17), &by_mtmsr),
        (Some(18), &by_mtmsr),
        (None, &by_rfi),
    ] {
        let (mut words, mut results) = (vec![], vec![]);
        for (changes, expected) in steps {
            words.extend([mtmsr(15), ISYNC]);
            for change in *changes {
                words.extend(*change);
                // Code and data at real addresses
                words.push(copy(12, 4));
                words.push(copy(4, 8));
                words.extend(call_and_read());
                results.push(1);
                words.push(copy(4, 12));
                if let Some(half) = between {
                    words.extend([mtmsr(half), ISYNC, mtmsr(15), ISYNC]);
                }
            }
            words.extend(on);
            for _ in 0..2 {
                words.extend(call_and_read());
                results.push(*expected);
            }
        }
        check("later", &words, &registers, &results);
    }
}

/// Code that changes while its block is not mapped, or only for data, is new
/// when the same mapping comes back.
#[test]
fn code_changed_behind_a_block_is_new_when_it_comes_back() {
    use code::*;
    use spaces::*;
    let instructions = |upper| [mtspr(530, upper), ISYNC];
    let data = |upper| [mtspr(538, upper), ISYNC];
    let call = [
        mtspr(9, 4),
        CALL_CTR,
        immediate(7, 28, 28, 11),
        extended(28, 28, 20, 266),
    ];
    // Function 2 changes by its real address, or through the block for data.
    for through_block in [false, true] {
        let (at, mapped) = if through_block { (4, 10) } else { (8, 13) };
        let mut words = vec![mtsr(2, 5), mtspr(531, 11), mtspr(539, 11)];
        let mut expected = 0_u32;
        for (word, before, after) in [(12, 2, 5), (14, 5, 2), (12, 2, 5)] {
            words.extend(instructions(10));
            words.extend(call);
            words.extend(instructions(13));
            words.extend(call);
            words.extend(data(mapped));
            words.extend([stw(word, at), icbi(at), ISYNC]);
            words.extend(data(13));
            words.extend(call);
            words.extend(instructions(10));
            words.extend(call);
            for result in [before, 1, 1, after] {
                expected = expected.wrapping_mul(11).wrapping_add(result);
            }
        }
        let registers = [
            (8, FUNCTIONS[1]),
            (10, ADDRESS | 2),
            (11, FUNCTIONS[1] | 2),
            (12, li(20, 5)),
            (13, 0),
            (14, li(20, 2)),
        ];
        let cpu = compare("changed code", &words, &registers, &[]);
        assert_eq!(cpu.gpr[28], expected, "through the block: {through_block}");
    }
}

/// The same where only data is translated afterwards
#[test]
fn segments_changed_without_translation_count_for_data() {
    use code::*;
    use spaces::*;
    let read = [
        lwz(20, 4),
        immediate(7, 29, 29, 11),
        extended(29, 29, 20, 266),
    ];
    let (mut words, mut expected) = (vec![], 0_u32);
    for n in [1, 2, 2, 1, 2] {
        // Segment 2 becomes the one with function n.
        words.extend([mtmsr(15), ISYNC, mtsr(2, 4 + n), mtmsr(18), ISYNC]);
        for _ in 0..2 {
            words.extend(read);
            expected = expected.wrapping_mul(11).wrapping_add(li(20, n));
        }
    }
    let cpu = compare("data only", &words, &[(15, 0), (18, msr::DR)], &[]);
    assert_eq!(cpu.gpr[29], expected);
}

/// Registers of a data BAT
fn block(n: u32) -> [u32; 2] {
    [536 + 2 * n, 537 + 2 * n]
}

/// Data BATs that move, with a page underneath
#[test]
fn moving_data_blocks_take_effect() {
    use code::*;
    use spaces::*;
    let read = [
        lwz(20, 4),
        immediate(7, 29, 29, 11),
        extended(29, 29, 20, 266),
    ];
    let check = |name: &str, first: u32, steps: &[&[u32]], values: &[(usize, u32)], sum: &[u32]| {
        let mut words = vec![mtsr(2, 5), ISYNC, copy(4, first)];
        for _ in 0..2 {
            for step in steps {
                words.extend(*step);
                words.push(ISYNC);
                words.extend(read);
                words.extend(read);
            }
        }
        let cpu = compare(name, &words, values, &[]);
        let sum = [sum, sum].concat();
        let expected = sum.iter().flat_map(|n| [n, n]).fold(0_u32, |sum, n| {
            let word = if *n == FORBIDDEN { *n } else { li(20, *n) };
            sum.wrapping_mul(11).wrapping_add(word)
        });
        assert_eq!(cpu.gpr[29], expected, "{name}");
    };
    // Blocks with the functions 2 and 3, and with function 1 in the second half
    let (two, one) = (FUNCTIONS[1] | 2, 0x8_0002);
    let half = ADDRESS + 0x1_0000;
    let [upper, lower] = block(1);
    let [upper2, lower2] = block(2);
    let values = [
        (8, ADDRESS),
        (9, half),
        (10, ADDRESS | 2),
        (11, two),
        (12, one),
        (13, 0),
        (14, ADDRESS | 1),
        (15, two & !3),
        (16, 0xfffe_0002),
        (17, 0xffff_0000),
        (18, ADDRESS | 3),
    ];
    let on = [mtspr(lower, 11), mtspr(upper, 10)];
    let off = [mtspr(upper, 13)];
    check("window", 8, &[&off, &on, &off], &values, &[1, 2, 1]);
    check(
        "moved while on",
        9,
        &[&on, &[mtspr(lower, 12)]],
        &values,
        &[3, 1],
    );
    // Without access, and with it again
    let forbid = [mtspr(lower, 15)];
    check(
        "protection",
        8,
        &[&on, &forbid, &on],
        &values,
        &[2, FORBIDDEN, 2],
    );
    // Only for users: the page underneath counts.
    let user = [mtspr(upper, 14)];
    let both = [mtspr(upper, 18)];
    check("mode", 8, &[&on, &user, &both], &values, &[2, 1, 2]);
    // The first of two blocks counts.
    let second = [mtspr(lower2, 12), mtspr(upper2, 10), mtspr(upper, 13)];
    check("overlap", 9, &[&second, &on, &second], &values, &[1, 3, 1]);
    let end = [mtspr(lower, 11), mtspr(upper, 16)];
    check("end", 17, &[&end, &[mtspr(lower, 12)]], &values, &[3, 1]);
}

/// The same for a program in user mode, which asks the supervisor to move them
#[test]
fn moving_data_blocks_take_effect_in_user_mode() {
    use code::*;
    use spaces::*;
    const RFI: u32 = 0x4c00_0064;
    const SC: u32 = 0x4400_0002;
    let [upper, lower] = block(1);
    let handler = [mtspr(lower, 11), mtspr(upper, 10), ISYNC, RFI];
    let memory: Vec<_> = (0xc00..).step_by(4).zip(handler).collect();
    let read = [
        lwz(20, 4),
        immediate(7, 29, 29, 11),
        extended(29, 29, 20, 266),
    ];
    let mut words = vec![mtsr(2, 5), mtspr(26, 7), mtspr(27, 8), RFI];
    let start = CODE + 4 * words.len() as u32;
    let mut expected = 0_u32;
    // The registers with both halves, and the function that is there
    for (up, low, n) in [
        (13, 13, 1),
        (14, 12, 2),
        (15, 12, 1),
        (14, 12, 2),
        (13, 12, 1),
    ] {
        words.extend([copy(10, up), copy(11, low), SC]);
        words.extend(read);
        expected = expected.wrapping_mul(11).wrapping_add(li(20, n));
    }
    let registers = [
        (7, start),
        (8, msr::IR | msr::DR | msr::PR),
        (12, FUNCTIONS[1] | 2),
        (13, 0),
        (14, ADDRESS | 1),
        (15, ADDRESS | 2),
    ];
    let cpu = compare("user", &words, &registers, &memory);
    assert_eq!(cpu.gpr[29], expected);
}

/// `dcbz` raises an exception where memory is not cached, also if other accesses
/// have prepared the page.
#[test]
fn zeroing_uncached_memory_raises_an_exception() {
    use code::*;
    use spaces::*;
    const DCBZ: u32 = 1014;
    // Count, and go on after the instruction.
    let handler = [
        mfspr(19, 26),
        immediate(14, 19, 19, 4),
        mtspr(26, 19),
        immediate(14, 28, 28, 1),
        0x4c00_0064, // rfi
    ];
    let memory: Vec<_> = (0x600..).step_by(4).zip(handler).collect();
    let mut words = vec![mtsr(2, 5), ISYNC];
    // Uncached, written through, cached, only guarded
    for entry in [10, 11, 12, 13, 10, 12] {
        words.extend([stw(entry, 7), tlbie(4), ISYNC]);
        for access in [ISYNC, lwz(20, 4), stw(8, 4)] {
            words.extend([access, extended(0, 0, 4, DCBZ), lwz(20, 4)]);
            words.extend([immediate(7, 29, 29, 3), extended(29, 29, 20, 266)]);
        }
    }
    let page = FUNCTIONS[0] | 2;
    let registers = [
        (4, ADDRESS + 0x100),
        (8, 0x1234_5678),
        (10, page | 0x20),
        (11, page | 0x40),
        (12, page),
        (13, page | 0x08),
    ];
    let cpu = compare("dcbz", &words, &registers, &memory);
    assert_eq!(cpu.gpr[28], 3 * 3);
}

/// An access that raises an alignment exception does not mark its page as used.
#[test]
fn misaligned_accesses_leave_the_page_table_alone() {
    use code::*;
    use spaces::*;
    let skip = [
        mfspr(19, 26),
        immediate(14, 19, 19, 4),
        mtspr(26, 19),
        0x4c00_0064, // rfi
    ];
    let memory: Vec<_> = (0x600..).step_by(4).zip(skip).collect();
    let mut words = vec![mtsr(2, 5), mtmsr(17), ISYNC];
    let mut accesses: Vec<_> = (46..56).map(|n| immediate(n, 30, 8, 0)).collect();
    accesses
        .extend([20, 535, 567, 599, 631, 663, 695, 727, 759, 983].map(|n| extended(30, 8, 16, n)));
    accesses.push(extended(30, 8, 16, 150) | 1);
    for access in &accesses {
        words.extend([stw(13, 7), tlbie(4), ISYNC, *access, lwz(20, 7)]);
        words.extend([immediate(7, 29, 29, 11), extended(29, 29, 20, 266)]);
    }
    let entry = FUNCTIONS[0] | 2;
    let registers = [
        (8, ADDRESS + 2),
        (13, entry),
        (16, 0),
        (17, msr::IR | msr::DR | msr::FP),
    ];
    let cpu = compare("alignment", &words, &registers, &memory);
    let expected = accesses
        .iter()
        .fold(0_u32, |sum, _| sum.wrapping_mul(11).wrapping_add(entry));
    assert_eq!(cpu.gpr[29], expected);
}

/// `lwarx` and `stwcx.` in any order, with other stores and exceptions between
/// them, at two addresses of one page, one that is not aligned, and a page that
/// may only be read
#[test]
fn reservations_give_the_same_results() {
    use code::*;
    use spaces::*;
    const LWARX: u32 = 20;
    const STWCX: u32 = 150;
    let skip = [
        mfspr(19, 26),
        immediate(14, 19, 19, 4),
        mtspr(26, 19),
        0x4c00_0064, // rfi
    ];
    let mut memory: Vec<_> = (0x600..).step_by(4).zip(skip).collect();
    memory.push((0xc00, 0x4c00_0064));
    memory.push((entry(TABLE, 2) + 4, FUNCTIONS[0] | 2));
    memory.extend([(TABLE, 1 << 31 | 1 << 7), (TABLE + 4, FUNCTIONS[2] | 3)]);
    let registers = [
        (8, ADDRESS),
        (9, ADDRESS + 4),
        (10, ADDRESS + 0x1000_0000),
        (11, ADDRESS + 2),
        (12, ADDRESS + 0x1000),
        (13, FUNCTIONS[0] | 2),
        (14, 1 << 31),
    ];
    let mut random = Random(0x1234_5678_9abc_def1);
    let mut words = vec![mtsr(2, 5), mtsr(3, 6), ISYNC];
    let count = 4000;
    for _ in 0..count {
        let address = random.pick(&[8, 8, 8, 8, 8, 10, 10, 9, 11, 12]);
        // The value changes, or stays as it is.
        words.push(immediate(14, 21, 21, random.below(2)));
        match random.below(24) {
            0..=9 => words.push(extended(20, 0, address, LWARX)),
            10..=19 => {
                words.push(extended(21, 0, address, STWCX) | 1);
                // Count the successes.
                words.push(extended(20, 0, 0, 19)); // mfcr
                words.push(immediate(21, 20, 22, 3 << 11 | 31 << 6 | 31 << 1));
                words.push(extended(28, 28, 22, 266));
            }
            20 => words.push(stw(21, address)),
            21 => words.push(0x4400_0002), // sc
            // The page is unchanged again.
            22 => words.extend([stw(13, 7), tlbie(8), ISYNC]),
            // The summary overflow, which goes to the condition register
            _ => words.push(mtspr(1, random.pick(&[14, 6]))),
        }
        words.extend([immediate(7, 29, 29, 11), extended(29, 29, 20, 266)]);
        words.extend([lwz(20, 7), extended(29, 29, 20, 266)]);
    }
    let cpu = compare("reservations", &words, &registers, &memory);
    assert!((200..count / 2).contains(&cpu.gpr[28]), "{}", cpu.gpr[28]);
}

/// A store by the same processor between them counts by its value, unlike on the
/// real one: only another value makes `stwcx.` fail.
#[test]
fn a_store_between_lwarx_and_stwcx_counts_by_its_value() {
    use code::*;
    let mut words = vec![];
    // Twice: the first round finds the page.
    for (stored, results) in [(7, [10, 11]), (5, [12, 13]), (7, [14, 15]), (5, [16, 17])] {
        words.extend([extended(5, 0, 4, 20), stw(stored, 4)]);
        words.push(extended(8, 0, 4, 150) | 1);
        words.extend([extended(results[0], 0, 0, 19), lwz(results[1], 4)]);
        words.push(immediate(14, 8, 8, 1));
    }
    let cpu = compare_words(&words, vec![1; 16], |cpu| {
        (cpu.gpr[4], cpu.gpr[7], cpu.gpr[8]) = (DATA, 100, 200);
    });
    let results = [10, 12, 14, 16].map(|n| (cpu.gpr[n] >> 29 & 1, cpu.gpr[n + 1]));
    assert_eq!(results, [(0, 100), (1, 201), (0, 100), (1, 203)]);
}

/// A second `stwcx.` fails, also if memory holds 0, which could be the value of
/// a reservation that was only half given up.
#[test]
fn a_reservation_serves_one_store() {
    use code::*;
    let mut words = vec![];
    for (value, results) in [(7, [10, 11]), (9, [12, 13]), (7, [14, 15])] {
        words.push(extended(5, 0, 4, 20));
        for (value, result) in [(value, results[0]), (8, results[1])] {
            words.push(extended(value, 0, 4, 150) | 1);
            words.push(extended(result, 0, 0, 19));
        }
    }
    let cpu = compare_words(&words, vec![1; 16], |cpu| {
        (cpu.gpr[4], cpu.gpr[7], cpu.gpr[8], cpu.gpr[9]) = (DATA, 0, 200, 300);
    });
    let results = [10, 11, 12, 13, 14, 15].map(|n| cpu.gpr[n] >> 29 & 1);
    assert_eq!(results, [1, 0, 1, 0, 1, 0]);
}

/// The timer's interrupt comes between them. `stwcx.` only fails if the handler
/// gives the reservation up, as those of real systems do.
#[test]
fn an_interrupt_between_lwarx_and_stwcx_keeps_the_reservation() {
    use code::*;
    use spaces::*;
    const NOP: u32 = 0x6000_0000;
    const DECREMENTER: u32 = 22;
    let mut words = vec![mtspr(DECREMENTER, 25), mtsr(2, 5), mtmsr(17), ISYNC];
    // Four ticks later
    words.extend([lwz(20, 4), stw(20, 4), li(3, 1), mtspr(DECREMENTER, 3)]);
    words.push(extended(20, 0, 4, 20));
    words.extend([NOP; 160]);
    words.extend([extended(21, 0, 4, 150) | 1, extended(22, 0, 0, 19)]);
    for (gives_up, stored) in [(NOP, 1), (extended(19, 0, 18, 150) | 1, 0)] {
        let handler = [
            immediate(14, 28, 28, 1),
            mfspr(29, 26),
            gives_up,
            mtspr(DECREMENTER, 25),
            0x4c00_0064, // rfi
        ];
        let memory: Vec<_> = (0x900..).step_by(4).zip(handler).collect();
        let registers = [
            (17, msr::IR | msr::DR | msr::EE),
            (18, DATA),
            (25, 0x7fff_ffff),
        ];
        let cpu = compare("interrupt", &words, &registers, &memory);
        assert_eq!(cpu.gpr[28], 1);
        let between = CODE + 4 * 9..CODE + 4 * 169;
        assert!(between.contains(&cpu.gpr[29]), "{:x}", cpu.gpr[29]);
        assert_eq!(cpu.gpr[22] >> 29 & 1, stored);
    }
}

/// Reservations work in RAM only, although translated code reads and writes the
/// picture memory directly, too.
#[test]
fn reservations_in_picture_memory_fail() {
    use code::*;
    const PICTURE: u32 = 0x9000_0000;
    let words = [
        lwz(5, 4),
        stw(5, 4),
        extended(5, 0, 4, 20),
        extended(6, 0, 4, 150) | 1,
    ];
    let [expected, actual] = [false, true].map(|translate| {
        let mut machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
        // The address of the picture memory, then switch it on.
        for (register, value) in [(0x10_u32, PICTURE), (4, 2)] {
            let address = (1 << 16 | register).swap_bytes();
            machine.board.write_u32(0xf280_0000, address).unwrap();
            let value = value.swap_bytes();
            machine.board.write_u32(0xf2c0_0000, value).unwrap();
        }
        machine.board.write_u32(PICTURE, 5).unwrap();
        for (address, word) in (CODE..).step_by(4).zip(words) {
            machine.board.write_u32(address, word).unwrap();
        }
        machine.board.write_u32(0x200, 0x4800_0000).unwrap();
        machine.cpu.pc = CODE;
        machine.cpu.msr = msr::ME;
        machine.cpu.gpr[4] = PICTURE;
        if translate {
            assert!(machine.use_translator().unwrap());
        }
        machine.run(100, |_, _| {}).unwrap();
        assert_eq!(machine.board.read_u32(PICTURE), Ok(5));
        machine.cpu
    });
    assert_eq!(expected.srr0, CODE + 12);
    let difference = difference(&expected, &actual);
    assert!(difference.is_empty(), "{difference}");
}

/// Two pages of one `tlbie` class in four address spaces, with everything that a
/// guest may change about them, in any order
#[test]
fn random_changes_of_address_spaces_take_effect() {
    use code::*;
    use spaces::*;
    let other = ADDRESS + (64 << 12);
    let segments = [1, 2, 1 | KEY, 2 | NO_EXECUTE];
    let entries = [1, 2, 1 ^ 64, 2 ^ 64].map(|n| entry(TABLE, n) + 4);
    let mut registers = vec![(4, ADDRESS), (23, ADDRESS), (24, other)];
    registers.extend((5..).zip(segments));
    registers.extend((9..).zip(entries));
    registers.extend((13..).zip(FUNCTIONS.map(|function| function | 2)));
    registers.extend((16..).zip([li(20, 5), li(20, 1)]));
    registers.push((18, FUNCTIONS[0]));
    registers.extend((25..).zip([TABLE, OTHER_TABLE]));
    let mut memory = vec![];
    for table in [TABLE, OTHER_TABLE] {
        for vsid in [1, 2] {
            let at = entry(table, vsid ^ 64);
            memory.extend([(at, 1 << 31 | vsid << 7), (at + 4, FUNCTIONS[2] | 2)]);
        }
    }
    // Blocks over the first page, over a part without pages, and none
    registers.extend((27..).zip([ADDRESS | 2]));
    registers.extend([
        (30, ADDRESS | 1),
        (31, FUNCTIONS[1] | 2),
        (3, 0x8_0002),
        (2, 0),
    ]);
    memory.extend([(0x8_0000, li(20, 4)), (0x8_0004, RETURN)]);
    let mut random = Random(0x5bd1_e995_1234_5678);
    let mut sums = std::collections::HashSet::new();
    for n in 0..60 {
        let mut words = vec![];
        for _ in 0..300 {
            match random.below(14) {
                0..=3 => words.extend([mtsr(2, 5 + random.below(4)), ISYNC]),
                4 | 5 => {
                    // The address of an entry says which page it is for.
                    let (vsid, page) = (random.below(2), random.below(2));
                    words.push(stw(13 + random.below(3), 9 + vsid + 2 * page));
                    words.extend([tlbie(23 + random.below(2)), ISYNC]);
                }
                6 => {
                    words.push(stw(16 + random.below(2), 18));
                    words.extend([icbi(18), ISYNC]);
                }
                7 if random.below(4) == 0 => {
                    words.extend([mtspr(25, 25 + random.below(2)), ISYNC]);
                }
                12 | 13 => {
                    let [upper, lower] = block(1 + random.below(2));
                    // Instruction BATs are 8 below.
                    let number = if random.below(4) == 0 { 8 } else { 0 };
                    words.push(match random.below(3) {
                        0 => mtspr(lower - number, random.pick(&[31, 3])),
                        _ => mtspr(upper - number, random.pick(&[27, 30, 2, 2])),
                    });
                    words.push(ISYNC);
                }
                8 | 9 => words.push(copy(4, 23 + random.below(2))),
                _ => words.extend(call_and_read()),
            }
        }
        let cpu = compare(&format!("program {n}"), &words, &registers, &memory);
        sums.insert(cpu.gpr[28]);
    }
    assert!(sums.len() > 50, "the programs do too little");
}

/// More contents of segment registers than the translator keeps apart
#[test]
fn many_segments_do_not_get_mixed_up() {
    use code::*;
    use spaces::*;
    let mut words = vec![];
    for segment in [5, 6] {
        words.extend([mtsr(2, segment), ISYNC]);
        words.extend(call_and_read());
    }
    // r10 = 0x100, 0x101 ... in another segment; r11 counts down.
    let around = [
        mtspr(9, 11),
        immediate(14, 10, 10, 1),
        mtsr(3, 10),
        0x4200_fff8, // bdnz -8
    ];
    words.extend(around);
    for segment in [5, 6, 5] {
        words.extend([mtsr(2, segment), ISYNC]);
        words.extend(call_and_read());
    }
    let registers = [(10, 0x100), (11, 70_000)];
    let cpu = compare("many", &words, &registers, &[]);
    let expected = [1, 2, 1, 2, 1].iter().fold(0, |sum, n| sum * 11 + n);
    assert_eq!(cpu.gpr[28], expected);
}

/// A program in user mode may not write segment registers, and its attempt must
/// not count.
#[test]
fn a_failed_segment_change_does_not_count() {
    use code::*;
    use spaces::*;
    const RFI: u32 = 0x4c00_0064;
    // Go on after the instruction.
    let handler = [mfspr(19, 26), immediate(14, 19, 19, 4), mtspr(26, 19), RFI];
    let memory: Vec<_> = (0x700..).step_by(4).zip(handler).collect();
    let mut words = vec![];
    for segment in [5, 6] {
        words.extend([mtsr(2, segment), ISYNC]);
        words.extend(call_and_read());
    }
    // To user mode, at the next instruction
    let next = CODE + 4 * (words.len() as u32 + 3);
    words.extend([mtspr(26, 10), mtspr(27, 11), RFI]);
    // Still in the second space
    words.push(mtsr(2, 5));
    words.extend(call_and_read());
    let user = msr::IR | msr::DR | msr::PR;
    let cpu = compare("failed mtsr", &words, &[(10, next), (11, user)], &memory);
    assert_eq!(cpu.gpr[28], (11 + 2) * 11 + 2);
}

/// Someone else than the guest may replace the processor's registers, for
/// example when a saved machine continues.
#[test]
fn segments_and_blocks_may_change_from_outside() {
    use spaces::*;
    let mut words = call_and_read();
    let count = words.len() as u32;
    words.push(0x4800_0000 | (4 * count).wrapping_neg() & 0x03ff_fffc);
    // The function is called, too.
    let steps = count + 1 + 2;
    let run = |translate: bool| {
        let mut machine = machine(&words, &[]);
        if translate {
            assert!(machine.use_translator().unwrap());
        }
        let mut results = vec![];
        let blocks = [[0; 2], [ADDRESS | 2, FUNCTIONS[1] | 2]];
        for (segment, code, data) in [
            (1, 0, 0),
            (1, 0, 0),
            (2, 0, 0),
            (1, 0, 0),
            (1 | KEY, 0, 0),
            (2, 0, 0),
            (2, 0, 0),
            (1, 0, 0),
            (1, 0, 1),
            (1, 1, 1),
            (1, 1, 0),
            (1, 0, 0),
        ] {
            machine.cpu.sr[2] = segment;
            // The interpreter keeps translations as well.
            machine.cpu.tlb = Default::default();
            machine.cpu.ibat[1] = blocks[code];
            machine.cpu.dbat[1] = blocks[data];
            machine.run(steps, |_, _| {}).unwrap();
            assert_eq!(machine.cpu.pc, CODE);
            results.push(machine.cpu.gpr[28] % 11);
            machine.cpu.gpr[28] = 0;
        }
        (results, machine.cpu)
    };
    let (expected, cpu) = run(false);
    assert_eq!(expected, [1, 1, 2, 1, 1, 2, 2, 1, 1, 2, 2, 1]);
    let (results, translated) = run(true);
    assert_eq!(results, expected);
    assert_eq!(difference(&cpu, &translated), "");
}

/// Runs a program in supervisor mode and expects equal results.
fn compare_words(words: &[u32], data: Vec<u32>, prepare: impl Fn(&mut Cpu)) -> Cpu {
    let mut cpu = Cpu::new(0);
    cpu.pc = CODE;
    cpu.msr = msr::FP | msr::VEC;
    prepare(&mut cpu);
    let mut words = words.to_vec();
    words.push(0x4800_0000);
    let program = Program { words, data, cpu };
    let (mut expected, mut machine) = (program.machine(), program.machine());
    machine.use_translator().unwrap();
    for machine in [&mut expected, &mut machine] {
        machine.run(5000, |_, _| {}).unwrap();
        assert_eq!(machine.cpu.pc, CODE + 4 * program.words.len() as u32 - 4);
    }
    let difference = difference(&expected.cpu, &machine.cpu);
    assert!(difference.is_empty(), "{difference}");
    assert!(memory(&expected) == memory(&machine));
    machine.cpu
}

/// Two pages that follow each other may be far apart in the memory.
#[test]
fn accesses_may_span_two_pages() {
    use code::*;
    const TABLE: u32 = 0xc_0000;
    const END: u32 = 0x2000_1000;
    let mut words = vec![];
    // Entries for both pages, whose physical order is the other one
    for (page, physical) in [(0, 0x9_1000), (1, 0x9_0000)] {
        words.extend([
            immediate(15, 5, 0, 0x8000), // lis: valid, address space 0
            immediate(15, 6, 0, TABLE >> 16),
            stw(5, 6) | (page * 64),
            immediate(15, 5, 0, physical >> 16),
            immediate(24, 5, 5, physical & 0xffff | 2),
            stw(5, 6) | (page * 64 + 4),
        ]);
    }
    words.push(ISYNC);
    // Twice, so that the second round finds the pages in the tables
    for _ in 0..2 {
        for back in [1u32, 2, 3, 4, 8] {
            let offset = back.wrapping_neg() & 0xffff;
            // Word, halfwords, reversed; with r4 at the end of the first page
            for opcode in [32, 36, 40, 44, 42, 34, 38] {
                words.push(immediate(opcode, 7 + back, 4, offset));
            }
            words.push(li(16, offset));
            for opcode in [534, 662, 790, 918, 103, 231] {
                words.push(extended(8 + back, 4, 16, opcode));
            }
            if back % 4 == 0 {
                // lmw, stmw, lfd, stfd
                for opcode in [46, 47, 50, 54] {
                    words.push(immediate(opcode, 28, 4, offset));
                }
            }
        }
    }
    let data = (0..0x8000u32)
        .map(|n| n.wrapping_mul(0x9e37_79b9))
        .collect();
    compare_words(&words, data, |cpu| {
        cpu.msr |= msr::DR;
        cpu.sdr1 = TABLE;
        cpu.dbat[0] = [0x1f, 2];
        cpu.gpr[4] = END;
    });
}

/// All offsets around the border between two pages, with values that no later
/// access hides: each load goes into a sum, and each store has a value of its own.
#[test]
fn all_offsets_around_the_end_of_a_page() {
    use code::*;
    const TABLE: u32 = 0xc_0000;
    const BORDER: u32 = 0x2000_1000;
    const PLACE: u32 = 0xa_0000;
    let mut start = vec![];
    // As above
    for (page, physical) in [(0, 0x9_1000), (1, 0x9_0000)] {
        start.extend([
            immediate(15, 5, 0, 0x8000),
            immediate(15, 6, 0, TABLE >> 16),
            stw(5, 6) | (page * 64),
            immediate(15, 5, 0, physical >> 16),
            immediate(24, 5, 5, physical & 0xffff | 2),
            stw(5, 6) | (page * 64 + 4),
        ]);
    }
    start.push(ISYNC);
    // r3 = 31 * r3 + a register
    let count = |register| [immediate(7, 3, 3, 31), extended(3, 3, register, 266)];
    // r20 = 31 * r20 + 7
    let next = [immediate(7, 20, 20, 31), immediate(14, 20, 20, 7)];
    let data: Vec<_> = (0..0x8000u32)
        .map(|n| n.wrapping_mul(0x9e37_79b9))
        .collect();
    for before in 0..=17u32 {
        let mut words = start.clone();
        // Twice, so that the second round finds the pages in the tables
        for _ in 0..2 {
            let offset = before.wrapping_neg() & 0xffff;
            words.push(li(16, offset));
            // stw, sth, stb, then lwz, lhz, lha, lbz
            for store in [36, 44, 38] {
                words.extend(next);
                words.push(immediate(store, 20, 4, offset));
                for load in [32, 40, 42, 34] {
                    words.push(immediate(load, 10, 4, offset));
                    words.extend(count(10));
                }
            }
            // stwbrx, sthbrx, then lwbrx, lhbrx
            for store in [662, 918] {
                words.extend(next);
                words.push(extended(20, 4, 16, store));
                for load in [534, 790] {
                    words.push(extended(10, 4, 16, load));
                    words.extend(count(10));
                }
            }
            if before % 4 == 0 {
                // lmw r29, stmw r29
                words.push(immediate(46, 29, 4, offset));
                for register in 29..32 {
                    words.extend(count(register));
                }
                words.extend(next);
                words.push(extended(20, 20, 20, 444) | 31 << 16); // or r31, r20, r20
                words.push(immediate(47, 29, 4, offset));
                // lfd, stfd through r17, whose words are counted; then the way back
                for (load, store) in [(50, 54), (48, 52)] {
                    words.push(immediate(load, 5, 4, offset));
                    words.push(immediate(54, 5, 17, 0));
                    for part in [0, 4] {
                        words.push(immediate(32, 10, 17, part));
                        words.extend(count(10));
                    }
                    words.extend(next);
                    words.push(immediate(36, 20, 17, 4));
                    words.push(immediate(50, 6, 17, 0));
                    words.push(immediate(store, 6, 4, offset));
                }
            }
        }
        compare_words(&words, data.clone(), |cpu| {
            cpu.msr |= msr::DR;
            cpu.sdr1 = TABLE;
            cpu.dbat[0] = [0x1f, 2];
            cpu.gpr[4] = BORDER;
            cpu.gpr[17] = PLACE;
            cpu.gpr[20] = 0x1234_5678;
        });
    }
}

/// All that can be in the XER, written, read, and used or changed by others
#[test]
fn every_xer_gives_the_same_results() {
    use code::*;
    const XER: u32 = 1;
    let mut words = vec![immediate(33, 6, 4, 4)]; // lwzu
    for instruction in [
        mtspr(XER, 6),
        extended(20, 0, 9, 661),                // stswx
        extended(10, 10, 11, 1 << 9 | 138) | 1, // addeo.
        extended(12, 10, 12, 8),                // subfc
        extended(12, 13, 6, 792),               // sraw
        extended(13, 12, 10, 1 << 9 | 136),     // subfeo
    ] {
        let next = immediate(14, 8, 8, 4);
        words.extend([instruction, mfspr(7, XER), stw(7, 8), next]);
    }
    let back = (4 * words.len() as u32).wrapping_neg() & 0xffff;
    words.push(immediate(16, 16, 0, back)); // bdnz
    for flags in 0..8 {
        let data = (0..0x4000u32).map(|n| {
            // Also in the bits that the XER does not have
            let random = n.wrapping_mul(0x9e37_79b9) & 0x1fff_ff80;
            flags << 29 | random | (n.wrapping_sub(1) & 0x7f)
        });
        compare_words(&words, data.collect(), |cpu| {
            (cpu.gpr[4], cpu.gpr[8], cpu.gpr[9]) = (DATA, DATA + 0x1000, DATA + 0x8000);
            (cpu.gpr[10], cpu.gpr[11]) = (flags << 28, 0x6b43_a9b5);
            (cpu.gpr[12], cpu.gpr[13]) = (5, 0x9234_5678);
            cpu.gpr[20..32].fill(0x1234_5678);
            cpu.ctr = 128;
        });
    }
}

#[test]
fn numbers_around_the_smallest_single_are_stored_correctly() {
    use code::*;
    let words: Vec<_> = (0..32).map(|n| immediate(52, n, 4, 4 * n)).collect();
    for first in [868u64, 884, 1140] {
        compare_words(&words, vec![0; 32], |cpu| {
            cpu.gpr[4] = DATA;
            for (n, register) in (0..).zip(&mut cpu.fpr) {
                *register = ((n % 2) << 63) | (first + n / 2) << 52 | 0xf_edcb_a987_6543;
            }
        });
    }
}

#[test]
fn time_passes_within_a_block() {
    use code::*;
    let mut words = vec![];
    // 21 instructions per round, so that ticks of 40 begin at various places
    for n in 0..9 {
        words.extend([immediate(24, 0, 0, 0); 18]);
        // mfdec, mftb, mfdec
        words.push(extended(4 + n, 22, 0, 339));
        words.push(extended(13 + n, 268 & 31, 268 >> 5, 371));
        words.push(extended(22 + n, 22, 0, 339));
    }
    let cpu = compare_words(&words, vec![], |cpu| cpu.decrementer = 1000);
    let ticks = |position: u32| std::array::from_fn::<_, 9, _>(|n| (21 * n as u32 + position) / 40);
    assert_eq!(cpu.gpr[4..13], ticks(18).map(|ticks| 1000 - ticks));
    assert_eq!(cpu.gpr[13..22], ticks(19));
    assert_eq!(cpu.gpr[22..31], ticks(20).map(|ticks| 1000 - ticks));
}

/// `mfspr` reads the time base on a 7400 only, and also gets the time within a
/// block.
#[test]
fn the_time_base_as_a_special_register() {
    use code::*;
    let mut words = vec![];
    for n in 0..9 {
        words.extend([immediate(24, 0, 0, 0); 18]);
        words.extend([mfspr(4 + n, 268), mfspr(13 + n, 269), mfspr(22 + n, 268)]);
    }
    let cpu = compare_words(&words, vec![], |cpu| {
        (cpu.pvr, cpu.time_base) = (PVR_7400, 0x1_ffff_fffe);
    });
    let ticks = |position: u32| {
        std::array::from_fn::<_, 9, _>(|n| {
            0x1_ffff_fffe + (21 * n as u64 + u64::from(position)) / 40
        })
    };
    assert_eq!(cpu.gpr[4..13], ticks(18).map(|time| time as u32));
    assert_eq!(cpu.gpr[13..22], ticks(19).map(|time| (time >> 32) as u32));
    assert_eq!(cpu.gpr[22..31], ticks(20).map(|time| time as u32));
}

/// Pages that are a multiple of 1 MB apart have the same place in the table.
#[test]
fn loads_and_stores_may_alternate_between_distant_pages() {
    use code::*;
    let round = [
        lwz(5, 4),
        stw(5, 6) | 8,
        lwz(7, 4),
        stw(7, 4) | 16,
        lwz(8, 6),
    ];
    let cpu = compare_words(&round.repeat(3), vec![0x1234_5678; 8], |cpu| {
        cpu.msr |= msr::DR;
        cpu.dbat[0] = [0x1f, 2];
        cpu.dbat[1] = [0x1000_001f, 2];
        (cpu.gpr[4], cpu.gpr[6]) = (DATA, 0x1000_0000 + DATA);
    });
    assert_eq!([cpu.gpr[5], cpu.gpr[7], cpu.gpr[8]], [0x1234_5678; 3]);
}

/// A number in single precision that is likely to be special
fn single(random: &mut Random) -> u32 {
    let sign = random.next() & 0x8000_0000;
    let fraction = match random.below(4) {
        0 => 0,
        1 => 0x007f_ffff,
        _ => random.next() & 0x007f_ffff,
    };
    let exponent = match random.below(8) {
        0 => 0,
        1 => 1 + random.below(3),
        // Results of multiplying them are around the smallest numbers.
        2 => 60 + random.below(8),
        3 => 253 + random.below(3),
        4 => 150 + random.below(16),
        _ => 120 + random.below(16),
    };
    sign | exponent << 23 | fraction
}

fn vector(random: &mut Random) -> u128 {
    let kind = random.below(8);
    let word = |random: &mut Random| match kind {
        0..4 => single(random),
        4 => 0x0101_0101 * random.below(256),
        // Bytes or halfwords at the limits of their sizes
        5 => random.pick(&[
            0x7f80_ff00,
            0x807f_01ff,
            0x7fff_8000,
            0x8001_ffff,
            0x8000_8000,
            0x0100_fe7e,
        ]),
        6 => random.below(200),
        _ => random.next(),
    };
    (0..4).fold(0, |vector, _| vector << 32 | u128::from(word(random)))
}

/// Runs code without branches again and again on both machines, changing the
/// registers with `randomize` every few instructions.
fn compare_passes(words: Vec<u32>, passes: u32, randomize: impl Fn(&mut Cpu, &mut Random)) {
    // Branches to the next instruction make short blocks. A block only runs if
    // all of it may run.
    let mut words: Vec<_> = words
        .chunks(3)
        .flat_map(|some| some.iter().copied().chain([0x4800_0004]))
        .collect();
    let count = words.len() as u32;
    words.push(0x4800_0000 | (4 * count).wrapping_neg() & 0x03ff_fffc);
    let mut cpu = Cpu::new(0);
    cpu.pc = CODE;
    cpu.msr = msr::FP | msr::VEC | msr::ME;
    let mut singles = Random(0x5555_1234_0000_0001);
    let data = (0..1024).map(|_| single(&mut singles)).collect();
    let program = Program { words, data, cpu };
    let (mut expected, mut machine) = (program.machine(), program.machine());
    machine.use_translator().unwrap();
    let mut random = Random(0x1234_5678_9abc_def1);
    let mut passed = 0;
    while passed < passes {
        randomize(&mut expected.cpu, &mut random);
        // Interrupts would only make the test slower.
        expected.cpu.decrementer = u32::MAX;
        expected.cpu.decrementer_pending = false;
        machine.cpu = expected.cpu.clone();
        let before = expected.cpu.clone();
        let steps = 1 + random.below(24);
        for machine in [&mut expected, &mut machine] {
            machine.run(steps, |_, _| {}).unwrap();
        }
        if expected.cpu != machine.cpu {
            let code: Vec<_> = (0..steps)
                .map(|n| expected.board.read_u32(before.pc + 4 * n).unwrap_or(0))
                .collect();
            let difference = difference(&expected.cpu, &machine.cpu);
            panic!(
                "{steps} steps from {:x}: {code:08x?}\n{difference}\n{before:x?}",
                before.pc
            );
        }
        if expected.cpu.pc < before.pc && before.pc >= CODE {
            passed += u32::from(expected.cpu.pc >= CODE);
        }
    }
}

#[test]
fn all_vector_instructions_give_the_same_results() {
    let mut random = Random(0xfeed_beef_1234_5677);
    let mut words = vec![];
    for operation in 0..2048 {
        // mtvscr would mostly set the same modes.
        if operation != 1604 {
            words.push(4 << 26 | random.next() & 0x03ff_f800 | operation);
        }
    }
    compare_passes(words, 150, |cpu, random| {
        cpu.vr = std::array::from_fn(|_| vector(random));
        // Some equal ones, for comparisons of all elements
        for _ in 0..random.below(16) {
            cpu.vr[random.below(32) as usize] = cpu.vr[random.below(32) as usize];
        }
        cpu.vscr = random.next() & (1 << 16);
    });
}

/// Multiply-adds with results next to the smallest normalized number: the G4
/// looks for small ones before it rounds.
#[test]
fn vector_results_that_round_up_to_a_normalized_number() {
    const LEAST: u32 = 0x0080_0000;
    const ONE: u32 = 0x3f80_0000;
    let mut random = Random(0x3141_5926_5358_9793);
    // vmaddfp and vnmsubfp of a register below 8, one of 8 to 15, and one of 16
    // to 23, into one from 24 on
    let words = (0..600).map(|_| {
        let [d, a, c, b] = [24, 0, 8, 16].map(|first| first + random.below(8));
        let form = 46 + random.below(2);
        4 << 26 | d << 21 | a << 16 | b << 11 | c << 6 | form
    });
    compare_passes(words.collect(), 300, |cpu, random| {
        let mut lanes = |values: &[u32], range: u32| {
            (0..4).fold(0, |vector, _| {
                let sign = random.below(2) << 31;
                let word = (random.pick(values) + random.below(range)) | sign;
                vector << 32 | u128::from(word)
            })
        };
        cpu.vr = std::array::from_fn(|n| match n / 8 {
            0 => lanes(&[LEAST, LEAST, 0x0c80_0000], 2),
            1 => lanes(&[ONE - 3, ONE - 1, 0x3380_0000, 0x3300_0000], 3),
            2 => lanes(&[0, 0, LEAST, LEAST, 1], 1),
            _ => 0,
        });
        cpu.vscr = random.pick(&[0, 1 << 16, 1 << 16]);
    });
}

/// A number in double precision that is likely to be special, or to give a
/// special result
fn special_double(random: &mut Random) -> u64 {
    let single = f64::from(f32::from_bits(single(random)));
    let sign = u64::from(random.below(2)) << 63;
    let fraction = (u64::from(random.next()) << 32 | u64::from(random.next())) >> 12;
    match random.below(12) {
        0 => random.double(),
        1 => sign,
        2 => sign | 0x7ff << 52 | random.pick(&[0, 1, 1 << 51, fraction]),
        // Small integers and what is around the limits of large ones
        3 => (random.below(1000) as f64 - 500.0).to_bits(),
        4 => (random.next() as i32 as f64 + random.pick(&[-0.5, 0.0, 0.25])).to_bits(),
        // In the middle between two singles, or next to that
        5 => {
            let middle = single.to_bits() & !0x1fff_ffff | 0x1000_0000;
            middle.wrapping_add_signed(random.below(3) as i64 - 1)
        }
        // Close to the limits of single and double precision
        6 => {
            sign | u64::from(random.pick(&[873u32, 896, 897, 898, 1149, 1150, 1151])) << 52
                | fraction
        }
        7 => sign | u64::from(random.pick(&[0u32, 1, 2, 3, 2044, 2045, 2046])) << 52 | fraction,
        8 => sign | u64::from(500 + random.below(1000)) << 52 | fraction,
        9 => sign | u64::from(1020 + random.below(6)) << 52 | fraction,
        _ => single.to_bits(),
    }
}

#[test]
fn floating_point_gives_the_same_results() {
    let mut random = Random(0xabcd_ef01_2345_6789);
    let mut words = vec![];
    let extended = [
        0, 12, 14, 15, 18, 20, 21, 23, 24, 25, 26, 28, 29, 30, 31, 32, 38, 40, 64, 70, 72, 134,
        136, 264, 583, 711,
    ];
    for _ in 0..2000 {
        let opcode = random.pick(&[59, 63]);
        // Mostly arithmetic without the record bit
        let operation = if random.below(3) == 0 {
            random.pick(&extended)
        } else {
            random.pick(&[12, 18, 20, 21, 25, 25, 28, 29, 30, 31, 15, 0, 32])
        };
        let mut operands = random.next() & 0x03ff_ffc0;
        if operation >= 32 || matches!(operation, 0 | 12 | 14 | 15) {
            operands &= !0x7c0;
        }
        let record = u32::from(random.below(12) == 0);
        words.push(opcode << 26 | operands | operation << 1 | record);
    }
    compare_passes(words, 300, |cpu, random| {
        cpu.fpr = std::array::from_fn(|_| special_double(random));
        // Usually no exceptions are enabled, and "inexact" happened before.
        let fpscr = match random.below(8) {
            0 => random.next() & 0x9ff8_07ff,
            1 => 0,
            2 => random.below(4) | 0x8200_0000,
            _ => 0x8200_0000 | random.next() & 0x0007_f000,
        };
        cpu.fpscr = fpscr::with_summary(fpscr);
        let exceptions = msr::FE0 | msr::FE1;
        cpu.msr = cpu.msr & !exceptions | if random.below(4) == 0 { exceptions } else { 0 };
    });
}

/// The non-IEEE mode, set, clear, and switched between arithmetic instructions
#[test]
fn the_non_ieee_mode_gives_the_same_results() {
    let mut random = Random(0x1357_9bdf_0246_8ace);
    let words = (0..3000).map(|_| {
        let operands = random.next() & 0x03ff_ffc0;
        let two = operands & !0x7c0;
        match random.below(16) {
            // mtfsb1 29, mtfsb0 29, mtfsfi 7 with only this bit or none
            0 => 63 << 26 | 29 << 21 | 38 << 1,
            1 => 63 << 26 | 29 << 21 | 70 << 1,
            2 => 63 << 26 | 7 << 23 | random.pick(&[0, 4]) << 12 | 134 << 1,
            // mtfsf of the last field
            3 => 63 << 26 | 1 << 17 | operands & 0xf800 | 711 << 1,
            // frsp, fcmpu, fres
            4 => 63 << 26 | two | 12 << 1,
            5 => 63 << 26 | two & !0x60_0000,
            6 => 59 << 26 | two | 24 << 1,
            _ => {
                let operation = random.pick(&[18, 20, 20, 21, 21, 25, 25, 28, 29, 30, 31]);
                random.pick(&[59, 63]) << 26 | operands | operation << 1
            }
        }
    });
    compare_passes(words.collect(), 300, |cpu, random| {
        // Exact results are the ones that the translator keeps, so few bits.
        cpu.fpr = std::array::from_fn(|_| {
            let sign = u64::from(random.below(2)) << 63;
            let fraction = u64::from(random.below(16)) << random.pick(&[0, 29, 30, 48]);
            let exponent = random.pick(&[0_u32, 1, 2, 874, 890, 896, 897, 898, 1022, 1023, 1024]);
            sign | u64::from(exponent) << 52 | fraction
        });
        cpu.fpscr = 0x8200_0000 | random.pick(&[0, fpscr::NI]) | random.pick(&[0, 0, 0, 2]);
    });
}

/// AltiVec may flush denormalized numbers to zero, whatever the other unit does.
#[test]
fn both_floating_point_units_work_side_by_side() {
    let mut random = Random(0x7777_1234_5678_9abc);
    let mut words = vec![];
    for _ in 0..1500 {
        let operands = random.next() & 0x03ff_f800;
        words.push(match random.below(7) {
            // vaddfp, vsubfp, vcmpgtfp, vrefp, vctsxs, mtvscr
            0 | 1 => 4 << 26 | operands | random.pick(&[10, 74, 710, 266, 970, 1604]),
            // vmaddfp
            2 => 4 << 26 | operands | random.next() & 0x7c0 | 46,
            // fadd, fsub, fcmpu, frsp
            3 => 63 << 26 | operands | random.pick(&[42, 40, 0, 24]),
            // fsel
            4 => 63 << 26 | operands | random.next() & 0x7c0 | 46,
            // lfs, lfd from the data
            _ => {
                let opcode = random.pick(&[48, 48, 50]);
                opcode << 26 | operands & 0x03e0_0000 | 4 << 16 | (4 * random.below(1000))
            }
        });
    }
    compare_passes(words, 200, |cpu, random| {
        cpu.gpr[4] = DATA;
        cpu.vr = std::array::from_fn(|_| vector(random));
        cpu.fpr = std::array::from_fn(|_| special_double(random));
        // Sometimes an enabled exception is noted, but the MSR ignores it. Then
        // the interpreter has to do everything.
        let mode = random.pick(&[0, 0, fpscr::XE]) | random.pick(&[0, fpscr::NI]);
        cpu.fpscr = fpscr::with_summary(0x8200_0000 | mode);
        cpu.vscr = random.pick(&[0, 1 << 16, 1 << 16]);
    });
}

/// Mac OS X 10.2 and Mac OS 9.2.2 need these registers. In supervisor mode they say
/// the same whatever was written, and user mode may not use them.
#[test]
fn the_thermometer_says_the_same_and_only_in_supervisor_mode() {
    use code::*;
    const HANDLER: u32 = 0x700;
    const RFI: u32 = 0x4c00_0064;
    const PRIVILEGED: u32 = 1 << 18;
    const NUMBERS: [u32; 3] = [1020, 1021, 1022];
    // r28 adds up what was read, r29 the reasons of the exceptions, both so that
    // the order counts.
    let add = |sum, value| [immediate(7, sum, sum, 11), extended(sum, sum, value, 266)];
    let use_all = || -> Vec<u32> {
        let write = NUMBERS.map(|n| mtspr(n, 4));
        let read = NUMBERS.map(|n| [[li(3, 5), mfspr(3, n)], add(28, 3)].concat());
        [write.to_vec(), read.concat()].concat()
    };
    let words = [use_all(), vec![mtmsr(5), ISYNC], use_all()].concat();
    let end = CODE + 4 * words.len() as u32;
    let handler = [
        vec![mfspr(18, 27)],
        add(29, 18).to_vec(),
        vec![mfspr(19, 26), immediate(14, 19, 19, 4), mtspr(26, 19), RFI],
    ]
    .concat();
    let user = msr::IR | msr::DR | msr::PR;

    let [interpreted, translated] = [false, true].map(|translate| {
        let mut machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
        for (start, words) in [
            (CODE, [&words[..], &[0x4800_0000]].concat()),
            (HANDLER, handler.clone()),
        ] {
            for (address, word) in (start..).step_by(4).zip(words) {
                machine.board.write_u32(address, word).unwrap();
            }
        }
        let cpu = &mut machine.cpu;
        cpu.pc = CODE;
        cpu.msr = msr::IR | msr::DR;
        (cpu.ibat[0], cpu.dbat[0]) = ([0x1f, 2], [0x1f, 2]);
        (cpu.gpr[4], cpu.gpr[5]) = (u32::MAX, user);
        if translate {
            assert!(machine.use_translator().unwrap());
        }
        machine.run(400, |_, _| {}).unwrap();
        machine.cpu
    });
    let sum = |values: [u32; 6]| {
        let add = |sum: u32, n: u32| sum.wrapping_mul(11).wrapping_add(n);
        values.into_iter().fold(0, add)
    };
    // A comparison is always finished. A refused read leaves the 5.
    const FINISHED: u32 = 1 << 30;
    assert_eq!(interpreted.gpr[28], sum([FINISHED, FINISHED, 0, 5, 5, 5]));
    // Three writes and three reads were refused, and nothing in supervisor mode.
    assert_eq!(interpreted.gpr[29], sum([PRIVILEGED | user; 6]));
    assert_eq!((interpreted.pc, interpreted.msr), (end, user));
    assert_eq!(difference(&interpreted, &translated), "");
}

/// Runs tests of this file again, in a process with a limit in KB.
#[cfg(target_os = "linux")]
fn run_with_limit(limit: &str, arguments: &[&str]) {
    let output = std::process::Command::new("sh")
        .args(["-c", &format!("ulimit {limit} && exec \"$@\""), "sh"])
        .arg(std::env::current_exe().unwrap())
        .args(arguments)
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&output.stdout);
    let errors = String::from_utf8_lossy(&output.stderr);
    assert!(output.status.success(), "{text}{errors}");
    assert!(
        text.contains("a_limit_leads_to_small_tables ... ok"),
        "{text}"
    );
}

/// All other tests, with a limit for the addresses of the process. Then the
/// translator takes the small tables by itself, as on Windows.
#[cfg(target_os = "linux")]
#[test]
fn small_tables_give_the_same_results() {
    // Each thread needs addresses, too.
    let arguments = ["--include-ignored", "--test-threads=1", "--skip"];
    let own = "small_tables_give_the_same_results";
    run_with_limit("-v 4194304", &[&arguments[..], &[own]].concat());
    run_with_limit("-d 4194304", &["--ignored"]);
    // Less than the tables need, but enough for code
    run_with_limit("-v 524288", &["--ignored"]);
}

#[test]
#[ignore = "needs a limit, see small_tables_give_the_same_results"]
fn a_limit_leads_to_small_tables() {
    let ticks = std::num::NonZeroU32::new(40).unwrap();
    let alone = vblub_jit::Jit::new(ticks).unwrap();
    let in_company = vblub_jit::Jit::in_company(std::sync::Arc::default()).unwrap();
    assert!(!alone.has_whole_tables() && !in_company.has_whole_tables());
}
