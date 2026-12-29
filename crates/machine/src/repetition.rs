//! Finds loops that only an interrupt can end. Systems wait in one if they
//! believe that the processor must not nap: Mac OS X does so for ever after it
//! dozed on a 7455, which has no other way to save power.

use crate::board::Board;
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use vblub_ppc::{Bus, BusError, Cpu, msr};

/// Darwin's idle loop has about 60.
const LONGEST: u32 = 200;

/// Whether the processor will be in exactly this state again, with interrupts
/// enabled on the way and without any effect on the rest of the machine. Tries
/// it with a copy that cannot change anything.
pub fn waits_for_interrupt(cpu: &Cpu, board: &Board) -> bool {
    let is_wanted = |cpu: &Cpu| cpu.external_interrupt || cpu.decrementer_pending;
    if is_wanted(cpu) {
        return false;
    }
    let bus = Untouched {
        board,
        is_touched: AtomicBool::new(false),
    };
    let mut copy = cpu.clone();
    let mut takes_interrupts = false;
    for _ in 0..LONGEST {
        takes_interrupts |= copy.msr & msr::EE != 0;
        let result = copy.run_instruction(&bus);
        if result.is_err() || bus.is_touched.load(Relaxed) || is_wanted(&copy) {
            return false;
        }
        if copy.pc == cpu.pc && copy == *cpu {
            return takes_interrupts;
        }
    }
    false
}

/// The board for somebody who may only look at its memory
struct Untouched<'a> {
    board: &'a Board,
    /// There was more to do. What the processor does since then is wrong.
    is_touched: AtomicBool,
}

impl Untouched<'_> {
    fn is_memory(&self, address: u32) -> bool {
        self.board.direct_page(address, false).is_some()
    }

    fn touch(&self) {
        self.is_touched.store(true, Relaxed);
    }
}

/// Whether this may be an instruction that reads the time: `mftb`, or `mfspr`
/// from the decrementer or, on a 7400, from the time base.
fn reads_time(word: u32) -> bool {
    let number = word >> 16 & 31 | word >> 6 & 0x3e0;
    match word & 0xfc00_07fe {
        0x7c00_02e6 => true,
        0x7c00_02a6 => matches!(number, 22 | 268 | 269),
        _ => false,
    }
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
        assert!(!waits(&[READ_DECREMENTER], |_| {}));
        // mfspr r5,268 and r5,269
        for half in [12, 13] {
            let word = 0x7c00_02a6 | 5 << 21 | half << 16 | 8 << 11;
            assert!(!waits(&[word], |cpu| cpu.pvr = vblub_ppc::PVR_7400));
        }
        // A device
        assert!(!waits(&[LOAD], |cpu| cpu.gpr[3] = 0x8000_0000));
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
