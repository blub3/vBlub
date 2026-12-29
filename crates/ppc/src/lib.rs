//! PowerPC G4 processor model.
//!
//! [`Cpu`] holds one processor's registers and interprets instructions one at
//! a time, with [`Cpu::run_instruction`]. Several processors, each on its own thread, can share one [`Bus`].
//!
//! PowerPC manuals number bits from the most significant end: bit 0 is the
//! top bit of a word. Names and comments in this crate follow the manuals,
//! mainly the *Programming Environments Manual for 32-Bit Implementations of
//! the PowerPC Architecture* (PEM) and the *MPC7450 RISC Microprocessor Family
//! Reference Manual*.

mod cpu;
mod exception;
mod float;
pub mod fpscr;
pub mod hid0;
pub mod instruction;
mod interpreter;
mod memory;
mod mmu;
pub mod msr;
mod notices;
mod reservations;
mod tlb;

pub use cpu::{Cpu, OTHER_SPRS, PVR_7400, PVR_7455, Xer};
pub use exception::{Checkstop, Exception, ProgramCause};
pub use memory::{Bus, BusError, Ram};
pub use notices::Notices;
pub use reservations::{Counters, Reservation};
pub use tlb::Tlb;
