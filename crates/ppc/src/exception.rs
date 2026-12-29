//! Exceptions: why an instruction does not complete, and how the processor
//! enters the system's handlers.

use crate::{
    cpu::Cpu,
    instruction::Instruction,
    memory::{Bus, BusError},
    msr,
};

/// An exception, with what its handler will want to know.
///
/// When an instruction raises one, `Cpu::pc` still points at it and its target
/// registers are unchanged. Memory may have been partly written by a store
/// that spans several words. Enabled floating-point exceptions differ: they
/// are raised after the result, if any, was written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exception {
    /// No device or memory answered at this physical address.
    MachineCheck {
        address: u32,
    },
    /// A data access failed; `cause` holds the DSISR bits.
    DataStorage {
        address: u32,
        cause: u32,
    },
    /// An instruction fetch failed; `cause` holds the SRR1 bits.
    InstructionStorage {
        cause: u32,
    },
    /// Interrupt from a device.
    External,
    /// The operand of this instruction must be aligned or cacheable.
    Alignment {
        address: u32,
    },
    Program(ProgramCause),
    FloatingPointUnavailable,
    /// The decrementer passed zero.
    Decrementer,
    /// The `sc` instruction.
    SystemCall,
    /// An instruction completed while tracing.
    Trace,
    AltiVecUnavailable,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProgramCause {
    /// A floating-point exception that FPSCR and the MSR both enable.
    FloatingPoint,
    /// Unknown, or in an invalid form.
    Illegal,
    /// Allowed in supervisor mode only.
    Privileged,
    /// A trap instruction whose condition was true.
    Trap,
}

/// The processor stopped for good: a machine check happened while the MSR did
/// not allow it to be handled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Checkstop {
    /// Physical address that caused the machine check.
    pub address: u32,
}

impl From<BusError> for Exception {
    fn from(error: BusError) -> Self {
        Self::MachineCheck {
            address: error.address,
        }
    }
}

impl Exception {
    /// Offset of the handler, and the cause bits for SRR1.
    fn vector(self) -> (u32, u32) {
        match self {
            // Transfer error acknowledge
            Self::MachineCheck { .. } => (0x200, 1 << 18),
            Self::DataStorage { .. } => (0x300, 0),
            Self::InstructionStorage { cause } => (0x400, cause),
            Self::External => (0x500, 0),
            Self::Alignment { .. } => (0x600, 0),
            Self::Program(ProgramCause::FloatingPoint) => (0x700, 1 << 20),
            Self::Program(ProgramCause::Illegal) => (0x700, 1 << 19),
            Self::Program(ProgramCause::Privileged) => (0x700, 1 << 18),
            Self::Program(ProgramCause::Trap) => (0x700, 1 << 17),
            Self::FloatingPointUnavailable => (0x800, 0),
            Self::Decrementer => (0x900, 0),
            Self::SystemCall => (0xc00, 0),
            Self::Trace => (0xd00, 0),
            Self::AltiVecUnavailable => (0xf20, 0),
        }
    }
}

/// DSISR after an alignment exception: the parts of the instruction that a
/// handler needs to emulate it (PEM, table 6-8).
fn alignment_dsisr(i: Instruction) -> u32 {
    let operation = if i.opcode() == 31 {
        // Bits 29-30, 25 and 21-24 of an indexed instruction
        (i.0 >> 1 & 3) << 15 | (i.0 >> 6 & 1) << 14 | (i.0 >> 7 & 0xf) << 10
    } else {
        // Bits 5 and 1-4 of the opcode
        (i.0 >> 26 & 1) << 14 | (i.0 >> 27 & 0xf) << 10
    };
    operation | (i.rd() as u32) << 5 | i.ra() as u32
}

impl Cpu {
    /// Runs one instruction, or enters the handler of an exception it raises
    /// or of a pending interrupt. Does nothing while the processor naps.
    pub fn run_instruction<B: Bus + ?Sized>(&mut self, bus: &B) -> Result<(), Checkstop> {
        self.run_instruction_after(bus, |_, _| {})
    }

    /// The same, but calls `before` with the instruction once it was fetched, if
    /// there is one. For the translator, which has to know what it changes.
    #[inline(always)]
    pub fn run_instruction_after<B: Bus + ?Sized>(
        &mut self,
        bus: &B,
        before: impl FnOnce(&Self, Instruction),
    ) -> Result<(), Checkstop> {
        if self.msr & msr::EE != 0 {
            if self.external_interrupt {
                return self.enter_handler(Exception::External, Instruction(0));
            }
            if self.decrementer_pending {
                self.decrementer_pending = false;
                return self.enter_handler(Exception::Decrementer, Instruction(0));
            }
        }
        if self.is_napping() {
            return Ok(());
        }
        let instruction = match self.fetch(bus) {
            Ok(instruction) => instruction,
            Err(exception) => return self.enter_handler(exception, Instruction(0)),
        };
        before(self, instruction);
        let traced = self.msr & msr::SE != 0 && !instruction.is_rfi()
            || self.msr & msr::BE != 0 && instruction.is_branch();
        if self.run_fetched(instruction, bus)? && traced {
            self.enter_handler(Exception::Trace, instruction)?;
        }
        Ok(())
    }

    /// Runs an instruction that was fetched from `pc` already. Returns false if
    /// it raised an exception, whose handler was entered. For the translator,
    /// which checks for interrupts and tracing itself.
    pub fn run_fetched<B: Bus + ?Sized>(
        &mut self,
        instruction: Instruction,
        bus: &B,
    ) -> Result<bool, Checkstop> {
        match self.execute(instruction, bus) {
            Ok(next) => {
                self.pc = next;
                Ok(true)
            }
            Err(exception) => {
                self.enter_handler(exception, instruction)?;
                Ok(false)
            }
        }
    }

    /// Saves the state in SRR0 and SRR1 and continues at the handler, in
    /// supervisor mode with translation and interrupts off.
    fn enter_handler(&mut self, exception: Exception, i: Instruction) -> Result<(), Checkstop> {
        match exception {
            Exception::MachineCheck { address } if self.msr & msr::ME == 0 => {
                return Err(Checkstop { address });
            }
            Exception::DataStorage { address, cause } => (self.dar, self.dsisr) = (address, cause),
            Exception::Alignment { address } => {
                (self.dar, self.dsisr) = (address, alignment_dsisr(i));
            }
            _ => {}
        }
        let (offset, cause) = exception.vector();
        // A system call returns to the instruction after it.
        let resume = if exception == Exception::SystemCall {
            4
        } else {
            0
        };
        self.enter(offset, self.pc.wrapping_add(resume), cause);
        if matches!(exception, Exception::MachineCheck { .. }) {
            self.msr &= !msr::ME;
        }
        Ok(())
    }

    /// Something pulled the reset line of the processor for a moment. It keeps
    /// its registers.
    pub fn soft_reset(&mut self) {
        self.enter(0x100, self.pc, 0);
    }

    /// Continues at the handler with this offset.
    fn enter(&mut self, offset: u32, resume: u32, cause: u32) {
        self.srr0 = resume;
        self.srr1 = self.msr & msr::SAVED | cause;

        let base = if self.msr & msr::IP != 0 {
            0xfff0_0000
        } else {
            0
        };
        self.pc = base | offset;
        self.msr &= msr::ILE | msr::ME | msr::IP;
        if self.msr & msr::ILE != 0 {
            self.msr |= msr::LE;
        }
    }

    /// `rfi`: back to the interrupted program.
    pub(crate) fn return_from_interrupt(&mut self) -> u32 {
        self.msr = self.msr & !(msr::RESTORED | msr::POW) | self.srr1 & msr::RESTORED;
        self.srr0 & !3
    }

    /// Whether the processor waits for an interrupt with its clock stopped.
    pub fn is_napping(&self) -> bool {
        self.msr & msr::POW != 0 && self.hid0 & (crate::hid0::NAP | crate::hid0::SLEEP) != 0
    }

    /// Lets `ticks` of the time base pass. The machine decides how they relate
    /// to real time.
    pub fn advance_time(&mut self, ticks: u32) {
        self.time_base = self.time_base.wrapping_add(ticks.into());
        // The interrupt comes when the decrementer goes from 0 to -1.
        if self.decrementer >> 31 == 0 && ticks > self.decrementer {
            self.decrementer_pending = true;
        }
        self.decrementer = self.decrementer.wrapping_sub(ticks);
    }
}
