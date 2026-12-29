//! Interpreter: the reference for how each instruction behaves.

mod altivec;
mod floating_point;
mod load_store;
mod system;

use crate::{
    cpu::{Cpu, Xer},
    exception::{Exception, ProgramCause},
    float::Format,
    instruction::Instruction,
    memory::Bus,
    mmu::Access,
};
use std::sync::atomic::{Ordering, fence};

const ILLEGAL: Exception = Exception::Program(ProgramCause::Illegal);

const PRIVILEGED: Exception = Exception::Program(ProgramCause::Privileged);

/// Result, carry out of bit 0, and signed overflow of `a + b + carry`.
fn add_with_carry(a: u32, b: u32, carry: bool) -> (u32, bool, bool) {
    let wide = u64::from(a) + u64::from(b) + u64::from(carry);
    let sum = wide as u32;
    let overflow = !(a ^ b) & (a ^ sum) & 0x8000_0000 != 0;
    (sum, wide >> 32 != 0, overflow)
}

/// Whether a trap instruction with conditions `to` traps on `a` and `b`.
fn trap_condition(to: u32, a: u32, b: u32) -> bool {
    let (signed_a, signed_b) = (a as i32, b as i32);
    to & 16 != 0 && signed_a < signed_b
        || to & 8 != 0 && signed_a > signed_b
        || to & 4 != 0 && a == b
        || to & 2 != 0 && a < b
        || to & 1 != 0 && a > b
}

impl Cpu {
    /// Executes one instruction and returns the exception it raises instead of
    /// entering its handler. Pending interrupts are ignored.
    pub fn step<B: Bus + ?Sized>(&mut self, bus: &B) -> Result<(), Exception> {
        let instruction = self.fetch(bus)?;
        self.pc = self.execute(instruction, bus)?;
        Ok(())
    }

    pub(crate) fn fetch<B: Bus + ?Sized>(&self, bus: &B) -> Result<Instruction, Exception> {
        let address = self.translate(bus, self.pc, Access::Fetch)?.physical;
        Ok(Instruction(bus.read_u32(address)?))
    }

    /// Executes `i` and returns the address of the instruction to run next.
    pub(crate) fn execute<B: Bus + ?Sized>(
        &mut self,
        i: Instruction,
        bus: &B,
    ) -> Result<u32, Exception> {
        let next = self.pc.wrapping_add(4);
        let (d, a) = (i.rd(), i.ra());
        match i.opcode() {
            // twi
            3 if trap_condition(i.bo(), self.gpr[a], i.simm()) => {
                return Err(Exception::Program(ProgramCause::Trap));
            }
            3 => {}
            4 => self.execute_altivec(i)?,
            // mulli
            7 => self.gpr[d] = self.gpr[a].wrapping_mul(i.simm()),
            // subfic
            8 => {
                let (result, carry, _) = add_with_carry(!self.gpr[a], i.simm(), true);
                self.xer.ca = carry;
                self.gpr[d] = result;
            }
            // cmpli
            10 => self.set_ordering(i.crfd(), self.gpr[a].cmp(&i.uimm())),
            // cmpi
            11 => {
                let ordering = (self.gpr[a] as i32).cmp(&(i.simm() as i32));
                self.set_ordering(i.crfd(), ordering);
            }
            // addic, addic.
            op @ (12 | 13) => {
                let (result, carry, _) = add_with_carry(self.gpr[a], i.simm(), false);
                self.xer.ca = carry;
                self.gpr[d] = result;
                if op == 13 {
                    self.record(result);
                }
            }
            // addi, addis
            14 => self.gpr[d] = self.gpr_or_zero(a).wrapping_add(i.simm()),
            15 => self.gpr[d] = self.gpr_or_zero(a).wrapping_add(i.uimm() << 16),
            // bc
            16 => {
                let base = if i.aa() { 0 } else { self.pc };
                let target = base.wrapping_add(i.conditional_offset());
                return Ok(self.branch_conditional(i, target, next));
            }
            // sc
            17 => return Err(Exception::SystemCall),
            // b
            18 => {
                let base = if i.aa() { 0 } else { self.pc };
                if i.lk() {
                    self.lr = next;
                }
                return Ok(base.wrapping_add(i.branch_offset()));
            }
            19 => return self.execute_19(i, next),
            // rlwimi
            20 => {
                let mask = i.mask();
                let rotated = self.gpr[d].rotate_left(i.sh());
                self.set_logical(i, rotated & mask | self.gpr[a] & !mask);
            }
            // rlwinm
            21 => self.set_logical(i, self.gpr[d].rotate_left(i.sh()) & i.mask()),
            // rlwnm
            23 => {
                let shift = self.gpr[i.rb()] & 31;
                self.set_logical(i, self.gpr[d].rotate_left(shift) & i.mask());
            }
            // ori, oris, xori, xoris
            24 => self.gpr[a] = self.gpr[d] | i.uimm(),
            25 => self.gpr[a] = self.gpr[d] | i.uimm() << 16,
            26 => self.gpr[a] = self.gpr[d] ^ i.uimm(),
            27 => self.gpr[a] = self.gpr[d] ^ i.uimm() << 16,
            // andi., andis.
            op @ (28 | 29) => {
                let immediate = if op == 28 { i.uimm() } else { i.uimm() << 16 };
                let result = self.gpr[d] & immediate;
                self.gpr[a] = result;
                self.record(result);
            }
            31 => self.execute_31(i, bus)?,
            op @ 32..=45 => {
                let address = self.gpr_or_zero(a).wrapping_add(i.simm());
                self.load_store(op - 32, i, address, bus)?;
            }
            // lmw, stmw
            46 => self.load_multiple(i, bus)?,
            47 => self.store_multiple(i, bus)?,
            op @ 48..=55 => {
                self.require_floating_point()?;
                let address = self.gpr_or_zero(a).wrapping_add(i.simm());
                self.load_store_floating_point(op - 48, i, address, bus)?;
            }
            op @ (59 | 63) => {
                self.require_floating_point()?;
                let format = if op == 59 {
                    Format::Single
                } else {
                    Format::Double
                };
                self.execute_floating_point(i, format)?;
                self.check_enabled_exceptions()?;
            }
            _ => return Err(ILLEGAL),
        }
        Ok(next)
    }

    /// Primary opcode 19: branches to registers and condition register logic.
    fn execute_19(&mut self, i: Instruction, next: u32) -> Result<u32, Exception> {
        let operation: fn(bool, bool) -> bool = match i.extended_opcode() {
            // mcrf
            0 => {
                self.set_cr_field(i.crfd(), self.cr_field(i.crfs()));
                return Ok(next);
            }
            // bclr
            16 => return Ok(self.branch_conditional(i, self.lr & !3, next)),
            // bcctr; the form that also decrements CTR is invalid
            528 if i.bo() & 4 != 0 => {
                return Ok(self.branch_conditional(i, self.ctr & !3, next));
            }
            // rfi
            50 => {
                self.require_supervisor()?;
                return Ok(self.return_from_interrupt());
            }
            // isync: the interpreter has no prefetched instructions to drop, but
            // it completes the acquire sequence that starts with lwarx
            150 => {
                fence(Ordering::Acquire);
                return Ok(next);
            }
            33 => |a, b| !(a | b),  // crnor
            129 => |a, b| a & !b,   // crandc
            193 => |a, b| a ^ b,    // crxor
            225 => |a, b| !(a & b), // crnand
            257 => |a, b| a & b,    // crand
            289 => |a, b| a == b,   // creqv
            417 => |a, b| a | !b,   // crorc
            449 => |a, b| a | b,    // cror
            _ => return Err(ILLEGAL),
        };
        let result = operation(self.cr_bit(i.ra() as u32), self.cr_bit(i.rb() as u32));
        self.set_cr_bit(i.rd() as u32, result);
        Ok(next)
    }

    /// Primary opcode 31: register-to-register instructions.
    fn execute_31<B: Bus + ?Sized>(&mut self, i: Instruction, bus: &B) -> Result<(), Exception> {
        if self.arithmetic(i) || self.supervisor_instruction(i, bus)? {
            return Ok(());
        }
        let source = self.gpr[i.rd()];
        let (a, b) = (self.gpr[i.ra()], self.gpr[i.rb()]);
        let address = self.gpr_or_zero(i.ra()).wrapping_add(b);
        if self.altivec_load_store(i, address, bus)? {
            return Ok(());
        }
        match i.extended_opcode() {
            // cmp, cmpl
            0 => self.set_ordering(i.crfd(), (a as i32).cmp(&(b as i32))),
            32 => self.set_ordering(i.crfd(), a.cmp(&b)),
            // tw
            4 if trap_condition(i.bo(), a, b) => {
                return Err(Exception::Program(ProgramCause::Trap));
            }
            4 => {}
            // mulhwu, mulhw
            11 => {
                let product = u64::from(a) * u64::from(b);
                self.set_arithmetic(i, (product >> 32) as u32);
            }
            75 => {
                let product = i64::from(a as i32) * i64::from(b as i32);
                self.set_arithmetic(i, (product >> 32) as u32);
            }
            // mfcr
            19 => self.gpr[i.rd()] = self.cr,
            // mtcrf
            144 => {
                let mask = (0..8)
                    .filter(|field| i.crm() & 0x80 >> field != 0)
                    .fold(0, |mask, field| mask | 0xf000_0000 >> (4 * field));
                self.cr = source & mask | self.cr & !mask;
            }
            // mcrxr
            512 => {
                self.set_cr_field(i.crfd(), self.xer.bits() >> 28);
                self.xer = Xer {
                    count: self.xer.count,
                    ..Xer::default()
                };
            }
            // mfspr, mtspr
            339 => self.gpr[i.rd()] = self.read_spr(i.spr())?,
            467 => self.write_spr(i.spr(), source)?,
            // mftb
            371 => self.gpr[i.rd()] = self.read_time_base(i.spr())?,
            // slw, srw
            24 => self.set_logical(i, source.checked_shl(b & 63).unwrap_or(0)),
            536 => self.set_logical(i, source.checked_shr(b & 63).unwrap_or(0)),
            // sraw, srawi
            792 => self.shift_right_algebraic(i, b & 63),
            824 => self.shift_right_algebraic(i, i.sh()),
            // cntlzw, extsh, extsb
            26 => self.set_logical(i, source.leading_zeros()),
            922 => self.set_logical(i, source as i16 as u32),
            954 => self.set_logical(i, source as i8 as u32),
            28 => self.set_logical(i, source & b),     // and
            60 => self.set_logical(i, source & !b),    // andc
            124 => self.set_logical(i, !(source | b)), // nor
            284 => self.set_logical(i, !(source ^ b)), // eqv
            316 => self.set_logical(i, source ^ b),    // xor
            412 => self.set_logical(i, source | !b),   // orc
            444 => self.set_logical(i, source | b),    // or
            476 => self.set_logical(i, !(source & b)), // nand
            // sync, which also completes `icbi`, and eieio
            598 => {
                fence(Ordering::SeqCst);
                bus.wait_for_others();
            }
            854 => fence(Ordering::AcqRel),
            // Caches are not modelled, but dcbst, dcbf and icbi need a valid
            // address. dcbtst, dcbt and dcba are only hints.
            54 | 86 => {
                self.translate(bus, address, Access::Load)?;
            }
            982 => {
                let translation = self.translate(bus, address, Access::Load)?;
                bus.announce_code(translation.physical);
            }
            246 | 278 | 758 => {}
            // dcbi
            470 => {
                self.require_supervisor()?;
                self.translate(bus, address, Access::Store)?;
            }
            // dcbz
            1014 => {
                let translation = self.translate(bus, address, Access::Store)?;
                if !translation.is_write_back() {
                    return Err(Exception::Alignment { address });
                }
                let line = translation.physical & !31;
                for offset in (0..32).step_by(4) {
                    bus.write_u32(line + offset, 0)?;
                }
            }
            // lwarx, stwcx.
            20 => self.load_reserved(i, address, bus)?,
            150 if i.rc() => self.store_conditional(i, address, bus)?,
            // lwbrx, lhbrx, stwbrx, sthbrx
            534 => self.gpr[i.rd()] = self.load_u32(bus, address)?.swap_bytes(),
            790 => self.gpr[i.rd()] = self.load_u16(bus, address)?.swap_bytes().into(),
            662 => self.store_u32(bus, address, source.swap_bytes())?,
            918 => self.store_u16(bus, address, (source as u16).swap_bytes())?,
            // lswx, lswi, stswx, stswi
            533 => self.load_string(i, address, self.xer.count.into(), bus)?,
            597 => self.load_string(i, self.gpr_or_zero(i.ra()), string_length(i), bus)?,
            661 => self.store_string(i, address, self.xer.count.into(), bus)?,
            725 => self.store_string(i, self.gpr_or_zero(i.ra()), string_length(i), bus)?,
            // Indexed loads and stores, in the same order as opcodes 32-45
            xo @ 23..=439 if xo % 32 == 23 => self.load_store(xo / 32, i, address, bus)?,
            // The same for floating point, in the order of opcodes 48-55
            xo @ 535..=759 if xo % 32 == 23 => {
                self.require_floating_point()?;
                self.load_store_floating_point(xo / 32 - 16, i, address, bus)?;
            }
            // stfiwx
            983 => {
                self.require_floating_point()?;
                load_store::require_word_alignment(address)?;
                self.store_u32(bus, address, self.fpr[i.rd()] as u32)?;
            }
            _ => return Err(ILLEGAL),
        }
        Ok(())
    }

    /// The instructions with an overflow-enable bit. Returns false for others.
    fn arithmetic(&mut self, i: Instruction) -> bool {
        let (a, b) = (self.gpr[i.ra()], self.gpr[i.rb()]);
        let ca = self.xer.ca;
        // The bool tells whether the instruction changes XER[CA].
        let ((result, carry, overflow), sets_carry) = match i.extended_opcode() & 0x1ff {
            8 => (add_with_carry(!a, b, true), true),        // subfc
            10 => (add_with_carry(a, b, false), true),       // addc
            40 => (add_with_carry(!a, b, true), false),      // subf
            104 => (add_with_carry(!a, 0, true), false),     // neg
            136 => (add_with_carry(!a, b, ca), true),        // subfe
            138 => (add_with_carry(a, b, ca), true),         // adde
            200 => (add_with_carry(!a, 0, ca), true),        // subfze
            202 => (add_with_carry(a, 0, ca), true),         // addze
            232 => (add_with_carry(!a, u32::MAX, ca), true), // subfme
            234 => (add_with_carry(a, u32::MAX, ca), true),  // addme
            266 => (add_with_carry(a, b, false), false),     // add
            // mullw
            235 => {
                let (result, overflow) = (a as i32).overflowing_mul(b as i32);
                ((result as u32, false, overflow), false)
            }
            // divwu, divw. The manual leaves the result undefined when it
            // overflows; these values still have to be checked on a real G4.
            459 => ((a.checked_div(b).unwrap_or(0), false, b == 0), false),
            491 => {
                let quotient = (a as i32).checked_div(b as i32);
                let undefined = (a as i32) >> 31;
                let result = quotient.unwrap_or(undefined) as u32;
                ((result, false, quotient.is_none()), false)
            }
            _ => return false,
        };
        if sets_carry {
            self.xer.ca = carry;
        }
        if i.extended_opcode() & 0x200 != 0 {
            self.xer.ov = overflow;
            self.xer.so |= overflow;
        }
        self.set_arithmetic(i, result);
        true
    }

    fn shift_right_algebraic(&mut self, i: Instruction, shift: u32) {
        let source = self.gpr[i.rd()] as i32;
        let result = source >> shift.min(31);
        let lost = if shift > 31 {
            source
        } else {
            source & ((1u32 << shift) - 1) as i32
        };
        self.xer.ca = source < 0 && lost != 0;
        self.set_logical(i, result as u32);
    }

    /// Decides a conditional branch, counting CTR down if asked to.
    fn branch_conditional(&mut self, i: Instruction, target: u32, next: u32) -> u32 {
        let bo = i.bo();
        let mut taken = bo & 16 != 0 || self.cr_bit(i.bi()) == (bo & 8 != 0);
        if bo & 4 == 0 {
            self.ctr = self.ctr.wrapping_sub(1);
            taken &= (self.ctr == 0) == (bo & 2 != 0);
        }
        if i.lk() {
            self.lr = next;
        }
        if taken { target } else { next }
    }

    /// Register `rA`, where register number 0 means the value 0.
    fn gpr_or_zero(&self, a: usize) -> u32 {
        if a == 0 { 0 } else { self.gpr[a] }
    }

    /// Writes the result of an arithmetic instruction to `rD`.
    fn set_arithmetic(&mut self, i: Instruction, result: u32) {
        self.gpr[i.rd()] = result;
        if i.rc() {
            self.record(result);
        }
    }

    /// Writes the result of a logical, shift or rotate instruction to `rA`.
    fn set_logical(&mut self, i: Instruction, result: u32) {
        self.gpr[i.ra()] = result;
        if i.rc() {
            self.record(result);
        }
    }
}

/// Byte count of `lswi` and `stswi`; 0 in the instruction means 32.
fn string_length(i: Instruction) -> u32 {
    if i.sh() == 0 { 32 } else { i.sh() }
}
