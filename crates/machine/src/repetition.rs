//! Finds loops that only an interrupt can end. Systems wait in one if they
//! believe that the processor must not nap: Mac OS X does so for ever after it
//! dozed on a 7455, which has no other way to save power.

use crate::board::Board;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use vblub_ppc::{Bus, BusError, Cpu, msr};

/// Darwin's idle loop has about 60.
const LONGEST: u32 = 200;
/// The number of this special register
const DECREMENTER: u32 = 22;

/// Whether the processor will be in exactly this state again, with interrupts
/// enabled on the way and without any effect on the rest of the machine. Tries
/// it with a copy that cannot change anything.
pub fn waits_for_interrupt(cpu: &Cpu, board: &Board) -> bool {
    if is_wanted(cpu) {
        return false;
    }
    let bus = Untouched {
        board,
        is_touched: AtomicBool::new(false),
        reads_decrementer: AtomicBool::new(false),
    };
    if repeats(cpu, &bus) {
        // What was read stands in no register, or time has not gone on since.
        return !bus.reads_decrementer.load(Relaxed) || waits_until(0, cpu, &bus);
    }
    // Then a register still has what an earlier round read.
    bus.reads_decrementer.load(Relaxed)
        && !bus.is_touched.load(Relaxed)
        && waits_until(cpu.decrementer, cpu, &bus)
        && waits_until(0, cpu, &bus)
}

fn is_wanted(cpu: &Cpu) -> bool {
    cpu.external_interrupt || cpu.decrementer_pending
}

/// Whether the processor comes back to this state, with the time standing still
fn repeats(cpu: &Cpu, bus: &Untouched) -> bool {
    let mut copy = cpu.clone();
    let mut takes_interrupts = false;
    for _ in 0..LONGEST {
        takes_interrupts |= copy.msr & msr::EE != 0;
        if !goes_on(&mut copy, bus) {
            return false;
        }
        if copy.pc == cpu.pc && copy == *cpu {
            return takes_interrupts;
        }
    }
    false
}

/// Whether it is in a loop without an effect, too, when the decrementer has this value.
/// The idle loop of Mac OS X 10.3 looks whether it is long below zero. A loop that waits
/// for a certain value does something else with one of two: that of now, and the last
/// one before the interrupt.
fn waits_until(decrementer: u32, cpu: &Cpu, bus: &Untouched) -> bool {
    let mut copy = cpu.clone();
    copy.decrementer = decrementer;
    // So that all registers have this value and no older one
    (0..LONGEST).all(|_| goes_on(&mut copy, bus)) && repeats(&copy, bus)
}

/// Runs an instruction. False if it had an effect, or if the loop ends here.
fn goes_on(copy: &mut Cpu, bus: &Untouched) -> bool {
    copy.run_instruction(bus).is_ok() && !bus.is_touched.load(Relaxed) && !is_wanted(copy)
}

/// The board for somebody who may only look at its memory
struct Untouched<'a> {
    board: &'a Board,
    /// There was more to do. What the processor does since then is wrong.
    is_touched: AtomicBool,
    reads_decrementer: AtomicBool,
}

impl Untouched<'_> {
    fn is_memory(&self, address: u32) -> bool {
        self.board.direct_page(address, false).is_some()
    }

    fn touch(&self) {
        self.is_touched.store(true, Relaxed);
    }
}

/// Whether this may be an instruction that reads the time base: `mftb`, or, on a 7400,
/// `mfspr`
fn reads_time(word: u32) -> bool {
    word & 0xfc00_07fe == 0x7c00_02e6 || matches!(read_register(word), Some(268 | 269))
}

/// The number of the special register that `mfspr` reads
fn read_register(word: u32) -> Option<u32> {
    let number = word >> 16 & 31 | word >> 6 & 0x3e0;
    (word & 0xfc00_07fe == 0x7c00_02a6).then_some(number)
}

macro_rules! access {
    ($read:ident, $write:ident, $type:ty) => {
        fn $read(&self, address: u32) -> Result<$type, BusError> {
            if self.is_memory(address) {
                return self.board.$read(address);
            }
            self.touch();
            Ok(0)
        }

        fn $write(&self, address: u32, value: $type) -> Result<(), BusError> {
            // The same value again changes nothing.
            if !self.is_memory(address) || self.board.$read(address)? != value {
                self.touch();
            }
            Ok(())
        }
    };
}

impl Bus for Untouched<'_> {
    access!(read_u8, write_u8, u8);
    access!(read_u16, write_u16, u16);
    access!(read_u64, write_u64, u64);

    /// Instructions come this way, too.
    fn read_u32(&self, address: u32) -> Result<u32, BusError> {
        if self.is_memory(address) {
            let word = self.board.read_u32(address)?;
            if !reads_time(word) {
                if read_register(word) == Some(DECREMENTER) {
                    self.reads_decrementer.store(true, Relaxed);
                }
                return Ok(word);
            }
        }
        self.touch();
        Ok(0)
    }

    fn write_u32(&self, address: u32, value: u32) -> Result<(), BusError> {
        if !self.is_memory(address) || self.board.read_u32(address)? != value {
            self.touch();
        }
        Ok(())
    }

    /// Says that it worked: the processor would try to mark a page as used
    /// again and again.
    fn compare_exchange_u32(&self, _: u32, _: u32, _: u32) -> Result<bool, BusError> {
        self.touch();
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LOOP: u32 = 0x1000;
    const DATA: u32 = 0x2000;

    /// Whether a loop of these instructions, which ends with a branch to its
    /// start, waits for an interrupt
    fn waits(instructions: &[u32], change: impl FnOnce(&mut Cpu)) -> bool {
        let board = Board::new(1 << 20);
        let mut end = LOOP;
        for word in instructions {
            board.write_u32(end, *word).unwrap();
            end += 4;
        }
        let back = LOOP.wrapping_sub(end) & 0x03ff_fffc;
        board.write_u32(end, 18 << 26 | back).unwrap();
        board.write_u32(DATA, 7).unwrap();
        let mut cpu = Cpu::new(0);
        (cpu.pc, cpu.msr) = (LOOP, msr::EE);
        cpu.gpr[3] = DATA;
        change(&mut cpu);
        // The first round loads registers.
        for _ in 0..=instructions.len() {
            cpu.run_instruction(&board).unwrap();
        }
        assert_eq!(cpu.pc, LOOP);
        waits_for_interrupt(&cpu, &board)
    }

    /// `lwz r4,0(r3)`
    const LOAD: u32 = 32 << 26 | 4 << 21 | 3 << 16;
    /// `stw r4,4(r3)`
    const STORE: u32 = 36 << 26 | 4 << 21 | 3 << 16 | 4;
    /// `addi r5,r5,1`
    const ADD_ONE: u32 = 14 << 26 | 5 << 21 | 5 << 16 | 1;
    /// `mftb r5`
    const READ_TIME: u32 = 0x7c00_02e6 | 5 << 21 | 0x000c_4000;
    /// `mfdec r5`
    const READ_DECREMENTER: u32 = 0x7c00_02a6 | 5 << 21 | 22 << 16;

    #[test]
    fn loops_without_an_effect_wait() {
        assert!(waits(&[], |_| {}));
        assert!(waits(&[LOAD, STORE], |_| {}));
    }

    #[test]
    fn everything_else_goes_on() {
        // Nothing would end it.
        assert!(!waits(&[], |cpu| cpu.msr = 0));
        assert!(!waits(&[ADD_ONE], |_| {}));
        assert!(!waits(&[READ_TIME], |_| {}));
        // mfspr r5,268 and r5,269
        for half in [12, 13] {
            let word = 0x7c00_02a6 | 5 << 21 | half << 16 | 8 << 11;
            assert!(!waits(&[word], |cpu| cpu.pvr = vblub_ppc::PVR_7400));
        }
        // A device
        assert!(!waits(&[LOAD], |cpu| cpu.gpr[3] = 0x8000_0000));
    }

    /// `cmpwi r5,VALUE` and a branch over the next instruction if it is not less
    fn if_less(value: i16) -> [u32; 2] {
        [
            11 << 26 | 5 << 16 | u32::from(value as u16),
            16 << 26 | 4 << 21 | 8,
        ]
    }

    /// `addi r6,r6,1`
    const COUNT: u32 = 14 << 26 | 6 << 21 | 6 << 16 | 1;

    #[test]
    fn a_loop_may_look_whether_the_decrementer_is_below_zero() {
        // As the idle loop of Mac OS X 10.3, with the value of an earlier round in r5
        let waits_with = |least, decrementer: u32| {
            let [compare, branch] = if_less(least);
            let words = [READ_DECREMENTER, compare, branch, COUNT];
            let board = Board::new(1 << 20);
            for (at, word) in (LOOP..).step_by(4).zip(words) {
                board.write_u32(at, word).unwrap();
            }
            let back = 18 << 26 | (-16i32 as u32 & 0x03ff_fffc);
            board.write_u32(LOOP + 16, back).unwrap();
            let mut cpu = Cpu::new(0);
            (cpu.pc, cpu.msr) = (LOOP, msr::EE);
            cpu.gpr[5] = decrementer.wrapping_add(30);
            cpu.decrementer = decrementer;
            waits_for_interrupt(&cpu, &board)
        };
        assert!(waits_with(-10, 5000));
        assert!(waits_with(-10, 0));
        // It is late already.
        assert!(!waits_with(-10, -11i32 as u32));
        // It does something 100 ticks before the interrupt.
        assert!(!waits_with(100, 5000));
        assert!(!waits_with(100, 50));
        // The value goes into memory.
        assert!(!waits(&[READ_DECREMENTER, STORE | 1 << 21], |cpu| cpu
            .decrementer =
            9));
        // In no register afterwards
        assert!(waits(&[READ_DECREMENTER, LOAD | 1 << 21], |cpu| cpu
            .decrementer =
            9));
    }

    /// The processor changes the page table then.
    #[test]
    fn the_first_use_of_a_page_is_an_effect() {
        const TABLE: u32 = 0x1_0000;
        let board = Board::new(1 << 20);
        board.write_u32(LOOP, LOAD).unwrap();
        board.write_u32(LOOP + 4, 18 << 26 | 0x03ff_fffc).unwrap();
        // The entry for page 2 of segment 0, not used yet
        let entry = TABLE + 2 * 64;
        board.write_u32(entry, 1 << 31).unwrap();
        board.write_u32(entry + 4, DATA | 2).unwrap();
        let mut cpu = Cpu::new(0);
        (cpu.pc, cpu.msr, cpu.sdr1) = (LOOP, msr::EE | msr::DR, TABLE);
        cpu.gpr[3] = DATA;
        assert!(!waits_for_interrupt(&cpu, &board));
        assert_eq!(board.read_u32(entry + 4), Ok(DATA | 2));
        for _ in 0..2 {
            cpu.run_instruction(&board).unwrap();
        }
        assert_ne!(board.read_u32(entry + 4), Ok(DATA | 2));
        assert!(waits_for_interrupt(&cpu, &board));
    }

    #[test]
    fn a_wanted_interrupt_comes_first() {
        let board = Board::new(1 << 20);
        board.write_u32(LOOP, 18 << 26).unwrap();
        let mut cpu = Cpu::new(0);
        (cpu.pc, cpu.msr) = (LOOP, msr::EE);
        assert!(waits_for_interrupt(&cpu, &board));
        cpu.decrementer_pending = true;
        assert!(!waits_for_interrupt(&cpu, &board));
    }
}
