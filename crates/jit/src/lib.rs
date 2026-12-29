//! Translator from PowerPC to x86-64 code.
//!
//! Code is translated in blocks and kept until the guest invalidates the cache
//! lines it came from. The results are exactly those of the interpreter: a
//! block counts its instructions, runs only if all of them may run, and leaves
//! accesses to devices and changes of the time to the machine. The guest's registers stay in [`Cpu`]; only the
//! condition register has another form while translated code runs.
//!
//! Unlike the interpreter, translated code does not see changed instructions
//! before the guest executes `icbi` for them, like the real processor.

// The safety of generated code rests on the translator: it only accesses the
// processor, the context and pages that `Bus::direct_page` handed out.
#![allow(unsafe_code)]

mod asm;
mod code;
mod context;
#[cfg(all(test, unix))]
mod hostile;
mod memory_operand;
mod translate;
mod whole;

use code::CodeBuffer;
use context::{Context, Exit, INTERPRET, PAGE, UNKNOWN, pack_cr, unpack_cr};
use std::{io, num::NonZeroU32, sync::Arc};
use translate::{Block, Company, Mode, Stubs, translate};
use vblub_ppc::{Bus, Checkstop, Counters, Cpu, Notices};
use whole::Whole;

/// All code is dropped when this is full, and what the guest still uses has to be
/// translated again. All the code of a start of Leopard would be about 400 MB.
const CODE_BYTES: usize = 128 << 20;
/// Room that a block may need
const MAX_BLOCK_BYTES: usize = 64 << 10;

/// One processor's translated code
pub struct Jit {
    context: *mut Context,
    code: CodeBuffer,
    stubs: Stubs,
    direct_pages: u32,
    company: Company,
    /// Translated code uses them by their address.
    _counters: Option<Arc<Counters>>,
}

// SAFETY: the context belongs to this object alone.
unsafe impl Send for Jit {}

impl Drop for Jit {
    fn drop(&mut self) {
        // SAFETY: `new` made this pointer from a box.
        drop(unsafe { Box::from_raw(self.context) });
    }
}

impl Jit {
    /// Whether this computer has all instructions that translated code uses:
    /// those of level 3 of the x86-64 architecture, that is, from 2013 on.
    pub fn is_supported() -> bool {
        is_x86_feature_detected!("bmi2")
            && is_x86_feature_detected!("movbe")
            && is_x86_feature_detected!("lzcnt")
            && is_x86_feature_detected!("avx2")
            && is_x86_feature_detected!("fma")
    }

    /// For a processor that is the only one to run. The time base and the
    /// decrementer advance after every `instructions_per_tick` instructions.
    /// Fails if the system does not provide memory for code.
    pub fn new(instructions_per_tick: NonZeroU32) -> io::Result<Self> {
        let company = Company::Alone {
            instructions_per_tick,
        };
        Self::with(company, None, CODE_BYTES, Whole::new)
    }

    /// For one of several processors that run at the same time. The bus has to
    /// use the same `counters`. Translated code knows nothing about the time then:
    /// instructions that read it are for [`Jit::interpret`], and so are those that
    /// may have to wait for the other processors.
    pub fn in_company(counters: Arc<Counters>) -> io::Result<Self> {
        Self::with(Company::Others, Some(counters), CODE_BYTES, Whole::new)
    }

    /// If `whole` fails, it uses the small tables.
    fn with(
        company: Company,
        counters: Option<Arc<Counters>>,
        code_bytes: usize,
        whole: fn() -> io::Result<Whole>,
    ) -> io::Result<Self> {
        // First, because nothing works without it.
        let mut code = CodeBuffer::new(code_bytes)?;
        let whole = whole().ok();
        let mut stubs = Stubs::write(&mut code);
        stubs.has_whole_tables = whole.is_some();
        let mut context = Context::new();
        context.whole = whole.map(Box::new);
        if let Some(counters) = &counters {
            context.counters = counters.as_ptr();
        }
        Ok(Self {
            context: Box::into_raw(context),
            code,
            stubs,
            direct_pages: 0,
            company,
            _counters: counters,
        })
    }

    /// One with the small tables, and one as this system gets it
    #[cfg(test)]
    fn both_kinds() -> [Self; 2] {
        let instructions_per_tick = NonZeroU32::new(40).unwrap();
        let company = Company::Alone {
            instructions_per_tick,
        };
        let small = Self::with(company, None, CODE_BYTES, || {
            Err(io::ErrorKind::OutOfMemory.into())
        })
        .unwrap();
        assert!(!small.has_whole_tables());
        let usual = Self::new(instructions_per_tick).unwrap();
        assert_eq!(usual.has_whole_tables(), cfg!(unix));
        [small, usual]
    }

    /// Whether there is a place for every page of an address space. Without, the
    /// results are the same, but it takes longer. That is so on Windows, and where
    /// the system does not provide the addresses, for example because of a limit.
    pub fn has_whole_tables(&self) -> bool {
        self.stubs.has_whole_tables
    }

    fn context(&mut self) -> &mut Context {
        // SAFETY: `new` made this pointer from a box, and no generated code runs
        // while `self` is borrowed here.
        unsafe { &mut *self.context }
    }

    /// Drops all code and translations. Needed after changing the memory or
    /// registers of the processor from outside.
    pub fn clear(&mut self) {
        self.context().clear();
    }

    /// Forgets what another processor changed. The processor itself has to
    /// [obey](Cpu::obey) too.
    pub fn obey(&mut self, notices: &Notices) {
        self.context().obey(notices);
    }

    /// Says whether others may not know yet what this processor
    /// [announced](Bus::announce_code). Then its next `sync` is for
    /// [`Jit::interpret`]. To be called after each instruction that ran there, if
    /// there are others.
    pub fn set_announced(&mut self, has_announced: bool) {
        self.context().has_announced = has_announced.into();
    }

    /// Runs up to `count` instructions and returns how many ran. If they are
    /// fewer, the next one is for [`Jit::interpret`], or another processor
    /// [calls](Bus::is_called) this one. The last tick was
    /// `since_tick` instructions ago; the caller lets the time pass afterwards,
    /// and takes care of interrupts and of a napping processor.
    pub fn run(
        &mut self,
        cpu: &mut Cpu,
        bus: &dyn Bus,
        count: u32,
        since_tick: u32,
    ) -> Result<u32, Checkstop> {
        let version = bus.direct_pages_version();
        if self.direct_pages != version {
            self.direct_pages = version;
            self.context().clear_data();
        }
        let count = count.min(i32::MAX as u32);
        let context = self.context();
        context.cr = unpack_cr(cpu.cr);
        context.update_vector_mode(cpu);
        context.update_scalar_mode(cpu);
        context.remaining = count as i32;
        context.time = count + since_tick;
        let result = self.run_blocks(cpu, bus);
        let context = self.context();
        cpu.cr = pack_cr(context.cr);
        context.settle_status(cpu);
        result?;
        Ok(count - context.remaining as u32)
    }

    fn run_blocks(&mut self, cpu: &mut Cpu, bus: &dyn Bus) -> Result<(), Checkstop> {
        let mut link = None;
        while let Some(mode) = self.context().update_mode(cpu) {
            let Some(block) = self.find(cpu, bus, mode, &mut link) else {
                break;
            };
            if let Some(jump) = link.take() {
                let distance = block as i64 - (jump as i64 + 4);
                self.code.patch(jump, distance as i32);
            }
            let exit = self.enter(cpu, bus, block);
            let start = self.code.address(0);
            let context = self.context();
            match exit {
                Exit::None | Exit::Budget | Exit::Interpret => break,
                Exit::Unknown => {}
                Exit::Link => link = Some(context.link as usize - start as usize),
                Exit::Exception => {
                    context.remaining -= 1;
                    if let Some(checkstop) = context.checkstop.take() {
                        return Err(checkstop);
                    }
                    // They take long. Many of them would let the others wait.
                    if matches!(self.company, Company::Others) && bus.is_called() {
                        break;
                    }
                }
            }
        }
        Ok(())
    }

    fn enter(&mut self, cpu: &mut Cpu, bus: &dyn Bus, block: usize) -> Exit {
        self.code.make_visible();
        let cpu: *mut Cpu = cpu;
        let context = self.context();
        context.enter(cpu, bus);
        let data = context.table;
        let remaining = context.remaining;
        let code = self.code.address(block);
        type Entry = extern "sysv64" fn(*mut Cpu, *mut Context, *const u8, *const u8, i32) -> u32;
        // SAFETY: `Stubs::write` puts a function of this type there. It runs the
        // block, which only accesses the processor, the context, and pages that
        // the bus handed out. All of them outlive the call.
        let exit = unsafe {
            let entry: Entry = std::mem::transmute(self.code.address(self.stubs.entry));
            entry(cpu, self.context, code, data, remaining)
        };
        Exit::from_code(exit)
    }

    /// Finds or translates the block at `pc`. None if its first instruction is
    /// for the interpreter. Forgets `link` if the code it is in was dropped.
    fn find(
        &mut self,
        cpu: &Cpu,
        bus: &dyn Bus,
        mode: Mode,
        link: &mut Option<usize>,
    ) -> Option<usize> {
        let physical = cpu.code_address(bus, cpu.pc)?;
        let key = (physical & PAGE, cpu.pc & PAGE, mode.0);
        let index = (cpu.pc & !PAGE) as usize / 4;
        let block = match self.context().pages.block(key, index) {
            INTERPRET => return None,
            block if block != UNKNOWN => block as usize,
            _ => {
                let memory = bus.direct_page(physical, false)?;
                if self.code.free() < MAX_BLOCK_BYTES {
                    self.clear();
                }
                if self.context().pages.is_empty() {
                    self.code.truncate(self.stubs.end);
                    *link = None;
                }
                let start = self.code.used();
                let block = translate(cpu.pc, memory, mode, start, &self.stubs, self.company);
                let pages = &mut self.context().pages;
                let Some(Block { code, instructions }) = block else {
                    pages.insert(key, index, INTERPRET, 1);
                    return None;
                };
                pages.insert(key, index, start as u32, instructions);
                self.code.append(&code);
                start
            }
        };
        let code = self.code.address(block);
        self.context().add_target(cpu.pc, code);
        Some(block)
    }

    /// Runs one instruction with the interpreter, or enters the handler of a
    /// pending interrupt.
    pub fn interpret(&mut self, cpu: &mut Cpu, bus: &dyn Bus) -> Result<(), Checkstop> {
        // It may also come from a device, which nobody may ask twice.
        let context = self.context();
        cpu.run_instruction_after(bus, |cpu, i| context.before(cpu, bus, i))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use vblub_ppc::Ram;

    /// More code than fits, so that the buffer is emptied again and again
    #[test]
    fn a_full_code_buffer_is_reused() {
        const RAM_BYTES: usize = 1 << 20;
        const CODE: u32 = 0x1_0000;
        const WORDS: u32 = 0x1_0000;
        let ram = Ram::new(RAM_BYTES);
        let write = |n: u32, word| ram.write_u32(CODE + 4 * n, word).unwrap();
        for n in 0..WORDS - 1 {
            write(
                n,
                match n % 16 {
                    // b +8, twice per 16, so that there are many short blocks
                    3 | 9 => 0x4800_0008,
                    // addi r(n), r(n), n
                    _ => 14 << 26 | (n % 29) << 21 | (n % 29 + 1) << 16 | n & 0x7fff,
                },
            );
        }
        write(
            WORDS - 1,
            0x4800_0000 | (4 * (WORDS - 1)).wrapping_neg() & 0x03ff_fffc,
        );
        let mut expected = Cpu::new(0);
        (expected.pc, expected.msr) = (CODE, 0);
        let mut cpu = expected.clone();

        let ticks = NonZeroU32::new(40).unwrap();
        let company = Company::Alone {
            instructions_per_tick: ticks,
        };
        let mut jit = Jit::with(company, None, 5 * MAX_BLOCK_BYTES, Whole::new).unwrap();
        let mut emptied = 0;
        let mut used = 0;
        for _ in 0..500 {
            let mut left = 401;
            while left != 0 {
                let ran = jit.run(&mut cpu, &ram, left, 0).unwrap();
                left -= ran;
                if left != 0 {
                    jit.interpret(&mut cpu, &ram).unwrap();
                    left -= 1;
                }
            }
            for _ in 0..401 {
                expected.run_instruction(&ram).unwrap();
            }
            assert_eq!(cpu, expected);
            emptied += u32::from(jit.code.used() < used);
            used = jit.code.used();
        }
        assert!(emptied > 5, "only {emptied} times");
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
    }

    const PAGES: [u32; 2] = [0x1000, 0x2000];
    const SLOTS: u32 = 32;
    const SLOT_WORDS: u32 = 64;

    /// Two pages with pieces of code that lead to each other in all ways, and
    /// calculate something else each time. Some are so long that their code has
    /// several KB, because copying more than about 2 KB works in another way.
    fn write_program(ram: &Ram, random: &mut Random) {
        let slot = |n: u32| PAGES[(n % 2) as usize] + n / 2 * 4 * SLOT_WORDS;
        // An odd number, so that the last jumps go through all pieces
        let step = 2 * random.below(SLOTS / 2) + 1;
        for n in 0..SLOTS {
            let mut words = vec![];
            for _ in 0..=random.below(5) {
                let value = random.below(0x8000);
                words.push(match random.below(4) {
                    0 => 14 << 26 | 3 << 21 | 3 << 16 | value, // addi r3, r3, value
                    1 => 7 << 26 | 3 << 21 | 3 << 16 | value | 1, // mulli r3, r3, value
                    2 => 26 << 26 | 3 << 21 | 3 << 16 | value, // xori r3, r3, value
                    // rlwinm r3, r3, value % 32, 0, 31
                    _ => 21 << 26 | 3 << 21 | 3 << 16 | (value % 32) << 11 | 31 << 1,
                });
            }
            if random.below(4) == 0 {
                for _ in 0..10 + random.below(18) {
                    // addo. r3, r3, r5, which needs much code
                    words.push(31 << 26 | 3 << 21 | 3 << 16 | 5 << 11 | 1 << 10 | 266 << 1 | 1);
                    // A branch if the result is negative, or 0. Its code is behind
                    // that of the whole piece.
                    let bit = if random.below(10) == 0 { 0 } else { 2 };
                    let far = slot(random.below(SLOTS));
                    let branch = 16 << 26 | 12 << 21 | bit << 16;
                    words.push(relative(branch, far, slot(n), &words));
                }
            }
            let [near, next] = [random.below(SLOTS), (n + step) % SLOTS].map(slot);
            let kind = random.below(5);
            match kind {
                0 => {}
                1 => {
                    // andi. r4, r3, bit, and beq
                    words.push(28 << 26 | 3 << 21 | 4 << 16 | 1 << random.below(8));
                    words.push(relative(
                        16 << 26 | 12 << 21 | 2 << 16,
                        near,
                        slot(n),
                        &words,
                    ));
                }
                // bdnz
                2 => words.push(relative(16 << 26 | 16 << 21, near, slot(n), &words)),
                _ => {
                    // li r5, next, and mtlr r5 and blr, or mtctr r5 and bctr
                    words.push(14 << 26 | 5 << 21 | next);
                    let (register, branch) = if kind == 3 { (8, 16) } else { (9, 528) };
                    words.push(31 << 26 | 5 << 21 | register << 16 | 467 << 1);
                    words.push(19 << 26 | 20 << 21 | branch << 1);
                }
            }
            words.push(relative(18 << 26, next, slot(n), &words)); // b
            assert!(words.len() <= SLOT_WORDS as usize);
            for (address, word) in (slot(n)..).step_by(4).zip(words) {
                ram.write_u32(address, word).unwrap();
            }
        }
    }

    /// A branch to `target` that follows `before` in the piece at `start`
    fn relative(branch: u32, target: u32, start: u32, before: &[u32]) -> u32 {
        let distance = target.wrapping_sub(start + 4 * before.len() as u32);
        let bits = if branch >> 26 == 18 {
            0x03ff_fffc
        } else {
            0xfffc
        };
        branch | distance & bits
    }

    fn run_translated(jit: &mut Jit, cpu: &mut Cpu, ram: &Ram, count: u32) {
        let mut left = count;
        while left != 0 {
            let ran = jit.run(cpu, ram, left, 0).unwrap();
            left -= ran;
            if left != 0 {
                jit.interpret(cpu, ram).unwrap();
                left -= 1;
            }
        }
    }

    /// Where the code of the next program goes
    #[derive(Clone, Copy, PartialEq)]
    enum Place {
        OverOldCode,
        BehindOldCode,
        /// Into the memory of another translator. The old one gives its own back,
        /// and the system may soon use the same addresses again.
        NewMemory,
    }

    /// Runs one short program after another at the same guest addresses, in more
    /// threads than there are processors, so that they also change those. The
    /// variables `VBLUB_CODE_TEST_SECONDS` and `VBLUB_CODE_TEST_THREADS` choose
    /// something else. With one thread, nothing else keeps the processor busy.
    fn replace_code_often(place: Place) {
        const SECONDS: u64 = 4;
        const INSTRUCTIONS: u32 = 400;
        const PARTS: u32 = 3;
        let variable = |name, usual| {
            let text = std::env::var(name);
            text.map_or(usual, |text| text.parse().unwrap())
        };
        let seconds = variable("VBLUB_CODE_TEST_SECONDS", SECONDS);
        let end = Instant::now() + Duration::from_secs(seconds);
        let replace = |seed: u32| {
            let ram = Ram::new(0x3000);
            let mut random = Random(seed);
            let ticks = NonZeroU32::new(40).unwrap();
            let mut jit = Jit::new(ticks).unwrap();
            let mut start = Cpu::new(0);
            (start.pc, start.msr) = (PAGES[0], 0);
            let (mut n, mut is_linked) = (0, false);
            while Instant::now() < end {
                n += 1;
                write_program(&ram, &mut random);
                if place == Place::NewMemory {
                    jit = Jit::new(ticks).unwrap();
                }
                jit.clear();
                if place == Place::BehindOldCode {
                    // As long as there is a page, the buffer is not empty.
                    let nowhere = (1, 1, 0);
                    jit.context().pages.insert(nowhere, 0, INTERPRET, 1);
                }
                start.ctr = random.below(20);
                let mut cpu = start.clone();
                let mut expected = start.clone();
                for part in 0..PARTS {
                    run_translated(&mut jit, &mut cpu, &ram, INSTRUCTIONS);
                    for _ in 0..INSTRUCTIONS {
                        expected.run_instruction(&ram).unwrap();
                    }
                    if cpu == expected {
                        continue;
                    }
                    // Is it wrong each time?
                    let again = |jit: &mut Jit| {
                        let mut cpu = start.clone();
                        jit.clear();
                        run_translated(jit, &mut cpu, &ram, (part + 1) * INSTRUCTIONS);
                        cpu == expected
                    };
                    let same = [(); 5].map(|()| again(&mut jit));
                    let new = [(); 5].map(|()| again(&mut Jit::new(ticks).unwrap()));
                    panic!(
                        "seed {seed}, program {n}, part {part}; right when repeated: \
                         {same:?}, with a new translator: {new:?}\n\
                         translated {cpu:x?}\nexpected {expected:x?}"
                    );
                }
                is_linked |= !jit.context().link.is_null();
                // The next program starts with other numbers.
                start.gpr = cpu.gpr;
            }
            println!("seed {seed}: {n} programs");
            // On a busy computer, a thread may not have had a turn at all.
            assert!(is_linked || n == 0, "no jump was linked");
            n
        };
        let processors = std::thread::available_parallelism().map_or(1, |n| n.get().min(8));
        let threads = variable("VBLUB_CODE_TEST_THREADS", 2 * processors as u64);
        std::thread::scope(|scope| {
            let replace = &replace;
            let run = |n: u32| scope.spawn(move || replace(n.wrapping_mul(0x9e37_79b9)));
            let all: Vec<_> = (1..=threads as u32).map(run).collect();
            let programs: u32 = all.into_iter().map(|one| one.join().unwrap()).sum();
            assert_ne!(programs, 0);
        });
    }

    #[test]
    fn new_code_replaces_old_code_in_the_same_place() {
        replace_code_often(Place::OverOldCode);
    }

    /// If only the test above fails, writing over old code is what goes wrong.
    #[test]
    fn new_code_replaces_old_code_in_another_place() {
        replace_code_often(Place::BehindOldCode);
    }

    #[test]
    fn new_code_is_right_in_new_memory() {
        replace_code_often(Place::NewMemory);
    }
}
