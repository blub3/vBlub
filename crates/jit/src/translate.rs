//! Turns PowerPC instructions into x86-64 code.
//!
//! In generated code, `rbx` points to the [`Cpu`], `r12` to the [`Context`],
//! `r14` to the table of data pages, and `r15d` counts the instructions that
//! may still run. The other registers hold values within one instruction.
//!
//! [`Context`]: crate::context::Context

use crate::{
    asm::{Alu, Assembler, Cond, Jump, Operand, Reg, Reg::*, Shift, Unary},
    code::CodeBuffer,
    context::{self, Exit, PAGES, TARGETS},
    memory_operand::indexed_access,
    whole,
};
use floating_point::Careful;
use std::{
    mem::offset_of,
    num::NonZeroU32,
    sync::atomic::{AtomicU64, Ordering::Relaxed},
};
use vblub_ppc::{Counters, Cpu, OTHER_SPRS, Reservation, Xer, instruction::Instruction, msr};

/// Those that leave for the helper
type Jumps = Vec<Jump>;

mod floating_point;
mod vector;

/// Instructions per block, at most. Longer blocks save little time and are
/// interpreted more often because too few instructions may still run.
const MAX_INSTRUCTIONS: usize = 64;

/// The bits of the MSR that change the code of a block or where it is found
#[derive(Clone, Copy)]
pub struct Mode(pub u32);

impl Mode {
    pub fn new(msr: u32) -> Self {
        Self(msr & (msr::PR | msr::FP | msr::VEC | msr::IR))
    }

    /// The mode as a number below 16
    pub fn number(self) -> u32 {
        let bits = [msr::PR, msr::FP, msr::VEC, msr::IR];
        bits.iter()
            .fold(0, |n, bit| n << 1 | u32::from(self.has(*bit)))
    }

    fn has(self, bit: u32) -> bool {
        self.0 & bit != 0
    }
}

/// Whether other processors run at the same time
#[derive(Clone, Copy)]
pub enum Company {
    Alone {
        /// After so many instructions, the time base goes on.
        instructions_per_tick: NonZeroU32,
    },
    /// Time follows a clock that translated code does not know. `stwcx.` and
    /// `sync` have to think of the others.
    Others,
}

/// Code that all blocks share, at the start of the buffer
pub struct Stubs {
    /// Function that runs a block
    pub entry: usize,
    /// Returns from `entry` with the reason in eax.
    exit: usize,
    /// Continues with the block at the address in eax.
    find: usize,
    /// Where the first block may begin
    pub end: usize,
    /// Blocks use `context::Context::whole`.
    pub has_whole_tables: bool,
}

const SAVED: [Reg; 6] = [Rbx, Rbp, R12, R13, R14, R15];

impl Stubs {
    pub fn write(code: &mut CodeBuffer) -> Self {
        let mut a = Assembler::new(code.used());
        // Position 0 stands for "no block".
        a.ret();
        let entry = a.position();
        for register in SAVED {
            a.push(register);
        }
        a.add_rsp(-8);
        a.mov64(Rbx, Rdi);
        a.mov64(R12, Rsi);
        a.mov64(R14, Rcx);
        a.mov(R15, R8);
        a.jump_indirect(Rdx);

        let exit = a.position();
        a.store(context_field(context::REMAINING), R15);
        a.add_rsp(8);
        for register in SAVED.into_iter().rev() {
            a.pop(register);
        }
        a.ret();

        let find = a.position();
        a.store(PC, Rax);
        // The key's part for the segment, in 8 bytes
        a.mov(Rcx, Rax);
        a.shift(Shift::Shr, Rcx, 28);
        a.shift(Shift::Shl, Rcx, 3);
        a.lea(Rcx, Operand::Indexed(R12, Rcx));
        a.alu64(Alu::Xor, Rax, Operand::Mem(Rcx, context::SEGMENT_KEYS));
        a.mov(Rcx, Rax);
        a.alu_imm(Alu::And, Rcx, 4 * (TARGETS as u32 - 1));
        // An entry has 16 bytes, an instruction 4.
        a.shift(Shift::Shl, Rcx, 2);
        a.lea(Rcx, Operand::Indexed(R12, Rcx));
        // The mode is in the upper half.
        a.alu64(Alu::Or, Rax, context_field(context::MODE));
        a.alu64(Alu::Cmp, Rax, Operand::Mem(Rcx, context::TARGETS_AT));
        let unknown = a.jump_if(Cond::NotEqual);
        a.jump_indirect(Operand::Mem(Rcx, context::TARGETS_AT + 8));
        a.land(unknown);
        a.mov_imm(Rax, Exit::Unknown as u32);
        a.jump_to(exit);

        code.append(&a.code);
        Self {
            entry,
            exit,
            find,
            end: code.used(),
            has_whole_tables: false,
        }
    }
}

const fn cpu_field(offset: usize) -> Operand {
    Operand::Mem(Rbx, offset as i32)
}

const fn context_field(offset: i32) -> Operand {
    Operand::Mem(R12, offset)
}

const PC: Operand = cpu_field(offset_of!(Cpu, pc));
const LR: Operand = cpu_field(offset_of!(Cpu, lr));
const CTR: Operand = cpu_field(offset_of!(Cpu, ctr));
const SO: Operand = cpu_field(offset_of!(Cpu, xer) + offset_of!(Xer, so));
const OV: Operand = cpu_field(offset_of!(Cpu, xer) + offset_of!(Xer, ov));
const CA: Operand = cpu_field(offset_of!(Cpu, xer) + offset_of!(Xer, ca));
const COUNT: Operand = cpu_field(offset_of!(Cpu, xer) + offset_of!(Xer, count));

const RESERVED_ADDRESS: Operand =
    cpu_field(offset_of!(Cpu, reservation) + offset_of!(Reservation, address));
const RESERVED_VALUE: Operand =
    cpu_field(offset_of!(Cpu, reservation) + offset_of!(Reservation, value));

const RESERVED_VERSION: Operand =
    cpu_field(offset_of!(Cpu, reservation) + offset_of!(Reservation, version));

const TIME_BASE: Operand = cpu_field(offset_of!(Cpu, time_base));

/// Where the bits of the condition register are in `Context::cr`
const CR_BITS: u64 = 0x0f0f_0f0f_0f0f_0f0f;

fn gpr(n: usize) -> Operand {
    cpu_field(offset_of!(Cpu, gpr) + 4 * n)
}

fn vr(n: usize) -> Operand {
    cpu_field(offset_of!(Cpu, vr) + 16 * n)
}

fn fpr(n: usize) -> Operand {
    cpu_field(offset_of!(Cpu, fpr) + 8 * n)
}

/// The byte with a field of the condition register
fn cr_field(field: u32) -> Operand {
    context_field(context::CR + 7 - field as i32)
}

/// Where a bit of the condition register is in the byte of its field
fn cr_bit(bit: u32) -> (Operand, u32) {
    (cr_field(bit / 4), 3 - bit % 4)
}

/// The conditions of the host for "less" and "greater"
fn order(signed: bool) -> (Cond, Cond) {
    if signed {
        (Cond::Less, Cond::Greater)
    } else {
        (Cond::Below, Cond::Above)
    }
}

pub struct Block {
    pub code: Vec<u8>,
    pub instructions: usize,
}

/// The instruction at an address, from the page it is in
pub fn instruction(page: &[AtomicU64], address: u32) -> Instruction {
    let offset = (address & 0xffc) as usize;
    let cell = u64::from_be(page[offset / 8].load(Relaxed));
    Instruction(if offset & 4 == 0 {
        (cell >> 32) as u32
    } else {
        cell as u32
    })
}

/// How an instruction ends.
enum Flow {
    /// The block goes on.
    Next,
    /// The block ends before this instruction, which is for the interpreter.
    Interpret,
    /// The code has left the block.
    End,
}

/// Code that stands behind the block because it is rarely needed or left by a
/// jump
enum Tail {
    /// An instruction that the interpreter has to finish, such as a load that
    /// did not find its page
    Call {
        helper: i32,
        jumps: Vec<Jump>,
        float_mode: FloatMode,
        back: usize,
        instruction: Instruction,
        number: usize,
    },
    Careful(Careful),
    /// A branch to a fixed address
    Branch {
        jump: Jump,
        float_mode: FloatMode,
        target: u32,
        number: usize,
    },
}

/// What the MXCSR of the host is set to
#[derive(Clone, Copy, PartialEq, Eq)]
enum FloatMode {
    /// The usual one, which all code outside of blocks expects
    Scalar = 0,
    /// For AltiVec, which may flush denormalized numbers to zero
    Vector = 1,
}

/// The flags of the host's processor still tell what a field of the condition
/// register contains, except for its bit for overflows.
#[derive(Clone, Copy)]
struct Flags {
    field: u32,
    signed: bool,
    /// Only code from here on may use them. Whatever follows without
    /// `keeping_flags` is at another position.
    position: usize,
}

struct Translator<'a> {
    a: Assembler,
    stubs: &'a Stubs,
    mode: Mode,
    /// Address of the first instruction
    start: u32,
    /// Number of the present instruction in the block
    number: usize,
    /// Positions where the number of instructions belongs, negated or not
    counts: Vec<(usize, Count)>,
    tails: Vec<Tail>,
    /// The mode at this place
    float_mode: FloatMode,
    /// Where it was set
    float_mode_since: usize,
    flags: Option<Flags>,
    company: Company,
}

/// What an exit gives back of the instructions that the block paid at its start
#[derive(Clone, Copy)]
enum Count {
    All,
    /// The instructions from this one on
    From(usize),
}

/// Translates the instructions from `start` on. Returns None if the first one
/// is for the interpreter. The code will be at `position` of the buffer.
pub fn translate(
    start: u32,
    page: &[AtomicU64],
    mode: Mode,
    position: usize,
    stubs: &Stubs,
    company: Company,
) -> Option<Block> {
    let mut t = Translator {
        a: Assembler::new(position),
        stubs,
        mode,
        start,
        number: 0,
        counts: vec![],
        tails: vec![],
        float_mode: FloatMode::Scalar,
        float_mode_since: 0,
        flags: None,
        company,
    };
    // Pay for the whole block, or do not start.
    t.add_count(Alu::Sub, Count::All);
    let too_few = t.a.jump_if(Cond::Below);

    let room = (0x1000 - start as usize % 0x1000) / 4;
    let limit = room.min(MAX_INSTRUCTIONS);
    loop {
        let address = t.address();
        if t.number == limit {
            t.go_to(address);
            break;
        }
        match t.instruction(instruction(page, address)) {
            Flow::Next => t.number += 1,
            Flow::End => {
                t.number += 1;
                break;
            }
            Flow::Interpret if t.number == 0 => return None,
            Flow::Interpret => {
                t.leave_at(address, Exit::Interpret);
                break;
            }
        }
    }
    let instructions = t.number;
    t.write_tails();
    t.a.land(too_few);
    t.float_mode = FloatMode::Scalar;
    t.add_count(Alu::Add, Count::All);
    t.leave_at(start, Exit::Budget);
    for (position, count) in t.counts {
        let value = match count {
            Count::All => instructions,
            Count::From(number) => instructions - number,
        };
        t.a.code[position] = value as u8;
    }
    Some(Block {
        code: t.a.code,
        instructions,
    })
}

impl Translator<'_> {
    /// Address of the present instruction
    fn address(&self) -> u32 {
        self.start.wrapping_add(4 * self.number as u32)
    }

    /// Adds or subtracts a number of instructions that is not known yet.
    fn add_count(&mut self, op: Alu, count: Count) {
        self.add_count_to(op, R15, count);
    }

    fn add_count_to(&mut self, op: Alu, target: Reg, count: Count) {
        // One byte is enough for any number, and is extended with its sign.
        const { assert!(MAX_INSTRUCTIONS <= i8::MAX as usize) };
        self.a.alu_imm(op, target, 0);
        self.counts.push((self.a.code.len() - 1, count));
    }

    fn use_float_mode(&mut self, mode: FloatMode) {
        if self.float_mode != mode {
            self.float_mode = mode;
            let value = context_field(context::MXCSR_AT + 4 * mode as i32);
            self.a.load_mxcsr(value);
            self.float_mode_since = self.a.position();
        }
    }

    /// Code at the end of the block assumes the present mode, so jumps to it
    /// must not come from before the last change.
    fn check_float_mode_at(&self, jumps: &[Jump]) {
        let after = |jump| self.a.is_after(jump, self.float_mode_since);
        debug_assert!(jumps.iter().all(after), "jump from another mode");
    }

    /// Stops at an instruction.
    fn leave_at(&mut self, address: u32, exit: Exit) {
        self.use_float_mode(FloatMode::Scalar);
        self.a.store_imm(PC, address);
        self.a.mov_imm(Rax, exit as u32);
        self.a.jump_to(self.stubs.exit);
    }

    /// Continues with another block.
    fn go_to(&mut self, target: u32) {
        self.use_float_mode(FloatMode::Scalar);
        // Another page may be somewhere else by the time this runs again.
        if (target ^ self.start) >> 12 != 0 {
            self.a.mov_imm(Rax, target);
            self.a.jump_to(self.stubs.find);
            return;
        }
        // This jump goes to the code after it until its target exists.
        let jump = self.a.jump();
        self.a.land(jump);
        let link = self.a.position() - 4;
        self.a.store_imm(PC, target);
        self.a.lea_code(Rax, link);
        self.a.store64(context_field(context::LINK), Rax);
        self.a.mov_imm(Rax, Exit::Link as u32);
        self.a.jump_to(self.stubs.exit);
    }

    fn write_tails(&mut self) {
        for tail in std::mem::take(&mut self.tails) {
            match tail {
                Tail::Call {
                    helper,
                    jumps,
                    float_mode,
                    back,
                    instruction,
                    number,
                } => {
                    for jump in jumps {
                        self.a.land(jump);
                    }
                    self.number = number;
                    self.float_mode = float_mode;
                    self.call(helper, instruction);
                    self.use_float_mode(float_mode);
                    self.a.jump_to(back);
                }
                Tail::Careful(careful) => self.write_careful(careful),
                Tail::Branch {
                    jump,
                    float_mode,
                    target,
                    number,
                } => {
                    self.a.land(jump);
                    self.float_mode = float_mode;
                    self.add_count(Alu::Add, Count::From(number + 1));
                    self.go_to(target);
                }
            }
        }
    }

    /// Lets a function execute the instruction, and leaves the block if it
    /// asks for that.
    fn call(&mut self, helper: i32, i: Instruction) {
        self.use_float_mode(FloatMode::Scalar);
        self.a.store_imm(PC, self.address());
        self.a.mov64(Rdi, R12);
        self.a.mov_imm(Rsi, i.0);
        self.a.call_indirect(context_field(helper));
        self.a.test(Rax, Rax);
        let good = self.a.jump_if(Cond::Equal);
        self.add_count(Alu::Add, Count::From(self.number));
        self.a.jump_to(self.stubs.exit);
        self.a.land(good);
    }

    fn plain(&mut self, i: Instruction) -> Flow {
        self.call(context::PLAIN_HELPER, i);
        Flow::Next
    }

    fn memory(&mut self, i: Instruction) -> Flow {
        self.call(context::MEMORY_HELPER, i);
        Flow::Next
    }

    /// For instructions that change the state of the processor, or raise an
    /// exception that does. The block ends with them.
    fn system(&mut self, i: Instruction) -> Flow {
        self.call(context::SYSTEM_HELPER, i);
        self.a.mov64(R14, context_field(context::TABLE));
        self.a.mov(Rax, PC);
        self.a.jump_to(self.stubs.find);
        Flow::End
    }

    /// eax = ticks since the time base and the decrementer were updated.
    /// Changes rcx and rdx. Returns false if only the machine knows them.
    fn elapsed_ticks(&mut self) -> bool {
        let Company::Alone {
            instructions_per_tick,
        } = self.company
        else {
            return false;
        };
        // r15d has already paid for this instruction and those after it.
        self.a.mov(Rax, context_field(context::TIME));
        self.a.alu(Alu::Sub, Rax, R15);
        self.add_count_to(Alu::Sub, Rax, Count::From(self.number));
        self.a.alu(Alu::Xor, Rdx, Rdx);
        self.a.mov_imm(Rcx, instructions_per_tick.get());
        self.a.unary(Unary::Div, Rcx);
        true
    }

    fn instruction(&mut self, i: Instruction) -> Flow {
        let (d, a) = (i.rd(), i.ra());
        match i.opcode() {
            3 => return self.plain(i),
            4 if self.mode.has(msr::VEC) => return self.vector(i),
            7 => {
                self.a.imul_imm(Rax, gpr(a), i.simm());
                self.a.store(gpr(d), Rax);
            }
            // subfic
            8 => {
                self.a.mov_imm(Rax, i.simm());
                self.a.alu(Alu::Sub, Rax, gpr(a));
                self.a.set(Cond::NO_CARRY, CA);
                self.a.store(gpr(d), Rax);
            }
            // cmpli, cmpi
            10 => self.compare_immediate(i, i.uimm(), false),
            11 => self.compare_immediate(i, i.simm(), true),
            // addic, addic.
            op @ (12 | 13) => {
                self.a.mov(Rax, gpr(a));
                self.a.alu_imm(Alu::Add, Rax, i.simm());
                self.a.set(Cond::CARRY, CA);
                self.a.store(gpr(d), Rax);
                if op == 13 {
                    self.record();
                }
            }
            14 => self.add_immediate(d, a, i.simm()),
            15 => self.add_immediate(d, a, i.uimm() << 16),
            16 => return self.branch_conditional(i),
            18 => {
                let base = if i.aa() { 0 } else { self.address() };
                if i.lk() {
                    self.a.store_imm(LR, self.address().wrapping_add(4));
                }
                self.go_to(base.wrapping_add(i.branch_offset()));
                return Flow::End;
            }
            19 => return self.instruction_19(i),
            // rlwimi
            20 => {
                let mask = i.mask();
                self.a.mov(Rax, gpr(d));
                self.a.shift(Shift::Rol, Rax, i.sh());
                self.a.alu_imm(Alu::And, Rax, mask);
                self.a.mov(Rcx, gpr(a));
                self.a.alu_imm(Alu::And, Rcx, !mask);
                self.a.alu(Alu::Or, Rax, Rcx);
                self.logical_result(i);
            }
            // rlwinm
            21 => {
                self.a.mov(Rax, gpr(d));
                self.a.shift(Shift::Rol, Rax, i.sh());
                self.mask(i.mask());
                self.logical_result(i);
            }
            // rlwnm
            23 => {
                self.a.mov(Rax, gpr(d));
                self.a.mov(Rcx, gpr(i.rb()));
                self.a.shift_cl(Shift::Rol, false, Rax);
                self.mask(i.mask());
                self.logical_result(i);
            }
            op @ 24..=29 => {
                let value = if op % 2 == 0 {
                    i.uimm()
                } else {
                    i.uimm() << 16
                };
                let operation = match op {
                    24 | 25 => Alu::Or,
                    26 | 27 => Alu::Xor,
                    _ => Alu::And,
                };
                // "nop" is ori 0,0,0
                if op == 24 && value == 0 && a == d {
                    return Flow::Next;
                }
                self.a.mov(Rax, gpr(d));
                if value != 0 || op > 27 {
                    self.a.alu_imm(operation, Rax, value);
                }
                self.a.store(gpr(a), Rax);
                if op > 27 {
                    self.record();
                }
            }
            31 => return self.instruction_31(i),
            op @ 32..=45 => {
                self.immediate_address(i);
                return self.load_store(op - 32, i);
            }
            46 | 47 => {
                self.immediate_address(i);
                self.load_store_multiple(i);
            }
            op @ 48..=55 if self.mode.has(msr::FP) => {
                self.immediate_address(i);
                return self.load_store_floating_point(op - 48, i);
            }
            59 | 63 if self.mode.has(msr::FP) => return self.floating_point(i),
            // sc, and instructions whose unit is off
            17 | 4 | 48..=55 | 59 | 63 => return self.system(i),
            _ => return Flow::Interpret,
        }
        Flow::Next
    }

    fn add_immediate(&mut self, d: usize, a: usize, value: u32) {
        if a == 0 {
            self.a.store_imm(gpr(d), value);
        } else if a == d {
            self.a.alu_imm(Alu::Add, gpr(d), value);
        } else {
            self.a.mov(Rax, gpr(a));
            self.a.alu_imm(Alu::Add, Rax, value);
            self.a.store(gpr(d), Rax);
        }
    }

    fn mask(&mut self, mask: u32) {
        if mask != u32::MAX {
            self.a.alu_imm(Alu::And, Rax, mask);
        }
    }

    /// Stores eax as the result of a logical, shift or rotate instruction.
    fn logical_result(&mut self, i: Instruction) {
        self.a.store(gpr(i.ra()), Rax);
        if i.rc() {
            self.record();
        }
    }

    /// The same for arithmetic
    fn arithmetic_result(&mut self, i: Instruction) {
        self.a.store(gpr(i.rd()), Rax);
        if i.rc() {
            self.record();
        }
    }

    /// Sets `cr0` from eax.
    fn record(&mut self) {
        self.a.test(Rax, Rax);
        self.set_field(0, true);
    }

    /// Sets a field of the condition register from the processor's flags.
    fn set_field(&mut self, field: u32, signed: bool) {
        let (less, greater) = order(signed);
        // Nothing here changes the flags.
        self.a.movzx8(Rax, SO);
        for (bit, register) in [(8, Rcx), (4, Rdx), (2, Rax)] {
            self.a.lea(register, Operand::Mem(Rax, bit));
        }
        self.a.mov64_if(less, Rax, Rcx);
        self.a.mov64_if(greater, Rax, Rdx);
        self.a.store8(cr_field(field), Rax);
        self.flags = Some(Flags {
            field,
            signed,
            position: self.a.position(),
        });
    }

    /// The flags, if they are still those of a compare
    fn present_flags(&self) -> Option<Flags> {
        self.flags
            .filter(|flags| flags.position == self.a.position())
    }

    /// For code that does not change the flags of the host
    fn keeping_flags(&mut self, write: impl FnOnce(&mut Self)) {
        let before = self.present_flags();
        write(self);
        self.flags = before.map(|flags| Flags {
            position: self.a.position(),
            ..flags
        });
    }

    fn compare_immediate(&mut self, i: Instruction, value: u32, signed: bool) {
        self.a.alu_imm(Alu::Cmp, gpr(i.ra()), value);
        self.set_field(i.crfd(), signed);
    }

    /// The condition of the host for a bit of the condition register
    fn condition(&mut self, bit: u32) -> Cond {
        if let Some(flags) = self.present_flags().filter(|f| f.field == bit / 4) {
            let (less, greater) = order(flags.signed);
            match bit % 4 {
                0 => return less,
                1 => return greater,
                2 => return Cond::Equal,
                _ => {}
            }
        }
        let (field, shift) = cr_bit(bit);
        self.a.test8_imm(field, 1 << shift);
        Cond::NotEqual
    }

    /// Finds out whether a branch is taken: not if the code jumps, otherwise if
    /// the condition is true, or always if there is none.
    fn branch_condition(&mut self, i: Instruction) -> (Option<Jump>, Option<Cond>) {
        let bo = i.bo();
        let mut not_taken = None;
        let mut taken = None;
        if bo & 4 == 0 {
            self.a.alu_imm(Alu::Sub, CTR, 1);
            taken = Some(if bo & 2 != 0 {
                Cond::Equal
            } else {
                Cond::NotEqual
            });
        }
        if bo & 16 == 0 {
            not_taken = taken.map(|counted: Cond| self.a.jump_if(counted.opposite()));
            let is_set = self.condition(i.bi());
            taken = Some(if bo & 8 != 0 {
                is_set
            } else {
                is_set.opposite()
            });
        }
        (not_taken, taken)
    }

    /// `bc`
    fn branch_conditional(&mut self, i: Instruction) -> Flow {
        let base = if i.aa() { 0 } else { self.address() };
        let target = base.wrapping_add(i.conditional_offset());
        if i.lk() {
            let next = self.address().wrapping_add(4);
            self.keeping_flags(|t| t.a.store_imm(LR, next));
        }
        let (not_taken, Some(taken)) = self.branch_condition(i) else {
            self.go_to(target);
            return Flow::End;
        };
        let mut jump = None;
        self.keeping_flags(|t| jump = Some(t.a.jump_if(taken)));
        if let Some(not_taken) = not_taken {
            self.a.land(not_taken);
        }
        self.tails.extend(jump.map(|jump| Tail::Branch {
            jump,
            float_mode: self.float_mode,
            target,
            number: self.number,
        }));
        Flow::Next
    }

    /// `bclr`, `bcctr`
    fn branch_to_register(&mut self, i: Instruction, register: Operand) -> Flow {
        let next = self.address().wrapping_add(4);
        self.keeping_flags(|t| {
            t.use_float_mode(FloatMode::Scalar);
            t.a.mov(Rax, register);
            if i.lk() {
                t.a.store_imm(LR, next);
            }
        });
        let (not_taken, taken) = self.branch_condition(i);
        let otherwise = taken.map(|taken| self.a.jump_if(taken.opposite()));
        self.a.alu_imm(Alu::And, Rax, !3);
        if otherwise.is_some() {
            self.add_count(Alu::Add, Count::From(self.number + 1));
        }
        self.a.jump_to(self.stubs.find);
        if otherwise.is_none() {
            return Flow::End;
        }
        for skip in not_taken.into_iter().chain(otherwise) {
            self.a.land(skip);
        }
        Flow::Next
    }

    fn instruction_19(&mut self, i: Instruction) -> Flow {
        match i.extended_opcode() {
            // mcrf
            0 => {
                self.a.movzx8(Rax, cr_field(i.crfs()));
                self.a.store8(cr_field(i.crfd()), Rax);
            }
            16 => return self.branch_to_register(i, LR),
            // rfi
            50 => return self.system(i),
            528 if i.bo() & 4 != 0 => return self.branch_to_register(i, CTR),
            // isync: x86 keeps the order that acquiring a lock needs.
            150 => {}
            // The operation, and whether it takes the complement of the second
            // operand or gives that of the result
            33 => self.cr_logic(i, Alu::Or, false, true),
            129 => self.cr_logic(i, Alu::And, true, false),
            193 => self.cr_logic(i, Alu::Xor, false, false),
            225 => self.cr_logic(i, Alu::And, false, true),
            257 => self.cr_logic(i, Alu::And, false, false),
            289 => self.cr_logic(i, Alu::Xor, false, true),
            417 => self.cr_logic(i, Alu::Or, true, false),
            449 => self.cr_logic(i, Alu::Or, false, false),
            _ => return Flow::Interpret,
        }
        Flow::Next
    }

    fn cr_logic(&mut self, i: Instruction, op: Alu, complement_b: bool, complement: bool) {
        for (register, bit) in [(Rax, i.ra()), (Rcx, i.rb())] {
            let (field, shift) = cr_bit(bit as u32);
            self.a.movzx8(register, field);
            self.a.shift(Shift::Shr, register, shift);
        }
        if complement_b {
            self.a.alu_imm(Alu::Xor, Rcx, 1);
        }
        self.a.alu(op, Rax, Rcx);
        if complement {
            self.a.alu_imm(Alu::Xor, Rax, 1);
        }
        self.a.alu_imm(Alu::And, Rax, 1);
        let (field, shift) = cr_bit(i.rd() as u32);
        self.a.shift(Shift::Shl, Rax, shift);
        self.a.movzx8(Rcx, field);
        self.a.alu_imm(Alu::And, Rcx, !(1 << shift));
        self.a.alu(Alu::Or, Rax, Rcx);
        self.a.store8(field, Rax);
    }

    fn instruction_31(&mut self, i: Instruction) -> Flow {
        if self.arithmetic(i) {
            return Flow::Next;
        }
        let (d, a, b) = (gpr(i.rd()), gpr(i.ra()), gpr(i.rb()));
        let extended = i.extended_opcode();
        let supervisor = !self.mode.has(msr::PR);
        let (fp, vector) = (self.mode.has(msr::FP), self.mode.has(msr::VEC));
        match extended {
            // cmp, cmpl
            0 | 32 => {
                self.a.mov(Rax, a);
                self.a.alu(Alu::Cmp, Rax, b);
                self.set_field(i.crfd(), extended == 0);
            }
            // mulhwu, mulhw
            11 | 75 => {
                self.a.mov(Rax, a);
                let op = if extended == 11 {
                    Unary::Mul
                } else {
                    Unary::Imul
                };
                self.a.unary(op, b);
                self.a.mov(Rax, Rdx);
                self.arithmetic_result(i);
            }
            // mtcrf with a single field
            144 if i.crm().is_power_of_two() => {
                let field = 7 - i.crm().trailing_zeros();
                self.a.mov(Rax, d);
                self.a.shift(Shift::Shr, Rax, 28 - 4 * field);
                self.a.alu_imm(Alu::And, Rax, 15);
                self.a.store8(cr_field(field), Rax);
            }
            // mtcrf with several
            144 => {
                let crm = i.crm();
                let field = |n: u32| (u64::from(crm >> n & 1) * 15) << (8 * n);
                let mask = (0..8).fold(0, |mask, n| mask | field(n));
                self.a.mov(Rax, d);
                self.a.mov_imm64(Rcx, mask);
                self.a.mov_imm64(Rdx, CR_BITS);
                self.a.deposit_bits(Rax, Rax, Rdx);
                self.a.alu64(Alu::And, Rax, Rcx);
                self.a.mov_imm64(Rcx, !mask);
                self.a.alu64(Alu::And, Rcx, context_field(context::CR));
                self.a.alu64(Alu::Or, Rax, Rcx);
                self.a.store64(context_field(context::CR), Rax);
            }
            // mfcr
            19 => {
                self.a.mov64(Rax, context_field(context::CR));
                self.a.mov_imm64(Rcx, CR_BITS);
                self.a.extract_bits(Rax, Rax, Rcx);
                self.a.store(d, Rax);
            }
            // tw, mcrxr
            4 | 512 => return self.plain(i),
            // tlbsync: the machine lets this processor wait, and obey others
            // before its next instruction.
            566 if self.has_company() => return Flow::Interpret,
            // mtmsr, mtsr, mtsrin, tlbie, tlbsync, icbi; and what needs a unit
            // or mode that is off
            146 | 210 | 242 | 306 | 566 | 982 => return self.system(i),
            83 | 595 | 659 if !supervisor => return self.system(i),
            535 | 567 | 599 | 631 | 663 | 695 | 727 | 759 | 983 if !fp => return self.system(i),
            7 | 39 | 71 | 103 | 359 | 135 | 167 | 199 | 231 | 487 | 6 | 38 if !vector => {
                return self.system(i);
            }
            // mftb
            371 if i.spr() == 268 => {
                if !self.elapsed_ticks() {
                    return Flow::Interpret;
                }
                self.a.alu(Alu::Add, Rax, TIME_BASE);
                self.a.store(d, Rax);
            }
            371 if i.spr() == 269 => {
                if !self.elapsed_ticks() {
                    return Flow::Interpret;
                }
                self.a.alu64(Alu::Add, Rax, TIME_BASE);
                self.a.shift64(Shift::Shr, Rax, 32);
                self.a.store(d, Rax);
            }
            // mfmsr, mfsr, mfsrin
            83 if supervisor => {
                self.a.mov(Rax, cpu_field(offset_of!(Cpu, msr)));
                self.a.store(d, Rax);
            }
            595 | 659 => return self.plain(i),
            // mfspr, mtspr
            339 => match self.special_register(i.spr()) {
                Some(register) => {
                    self.a.mov(Rax, register);
                    self.a.store(d, Rax);
                }
                // The decrementer
                None if i.spr() == 22 && supervisor => {
                    if !self.elapsed_ticks() {
                        return Flow::Interpret;
                    }
                    self.a.mov(Rdx, cpu_field(offset_of!(Cpu, decrementer)));
                    self.a.alu(Alu::Sub, Rdx, Rax);
                    self.a.store(d, Rdx);
                }
                // The time base, on a 7400. The interpreter needs the right time.
                None if matches!(i.spr(), 268 | 269) => return Flow::Interpret,
                None if i.spr() == 1 => {
                    self.load_xer();
                    self.a.store(d, Rax);
                }
                None => return self.plain(i),
            },
            467 => match (self.special_register(i.spr()), i.spr()) {
                // Writing them has side effects.
                (Some(register), number) if !matches!(number, 1014 | 1017 | 1018) => {
                    self.a.mov(Rax, d);
                    self.a.store(register, Rax);
                }
                (_, 1) => {
                    self.a.mov(Rax, d);
                    self.store_xer();
                }
                // The decrementer, the time base and HID0 matter to the machine.
                (_, 22 | 284 | 285 | 1008) => return Flow::Interpret,
                _ => return self.system(i),
            },
            // slw, srw: the count has six bits, like that of 64-bit shifts.
            24 | 536 => {
                self.a.mov(Rax, d);
                self.a.mov(Rcx, b);
                let op = if extended == 24 {
                    Shift::Shl
                } else {
                    Shift::Shr
                };
                self.a.shift_cl(op, true, Rax);
                self.logical_result(i);
            }
            792 => self.shift_right_algebraic(i),
            824 => self.shift_right_algebraic_immediate(i),
            26 => {
                self.a.count_leading_zeros(Rax, d);
                self.logical_result(i);
            }
            922 => {
                self.a.movsx16(Rax, d);
                self.logical_result(i);
            }
            954 => {
                self.a.movsx8(Rax, d);
                self.logical_result(i);
            }
            28 => self.logical(i, Alu::And, false, false),
            60 => self.logical(i, Alu::And, true, false),
            124 => self.logical(i, Alu::Or, false, true),
            284 => self.logical(i, Alu::Xor, false, true),
            316 => self.logical(i, Alu::Xor, false, false),
            412 => self.logical(i, Alu::Or, true, false),
            444 => self.logical(i, Alu::Or, false, false),
            476 => self.logical(i, Alu::And, false, true),
            598 => {
                self.a.mfence();
                if self.has_company() {
                    // After `icbi`, it waits like tlbsync. The helper leaves it
                    // to the machine.
                    let announced = context_field(context::HAS_ANNOUNCED);
                    self.a.alu_imm(Alu::Cmp, announced, 0);
                    let waits = self.a.jump_if(Cond::NotEqual);
                    self.otherwise_call(context::MEMORY_HELPER, vec![waits], i);
                }
            }
            // eieio, dcbtst, dcbt, dcba: x86 keeps the order of stores.
            854 | 246 | 278 | 758 => {}
            // lwbrx, lhbrx, stwbrx, sthbrx
            534 | 790 | 662 | 918 => {
                self.indexed_address(i);
                return self.load_store_reversed(i);
            }
            // dcbz
            1014 => {
                self.indexed_address(i);
                self.a.alu_imm(Alu::And, Rax, !31);
                if self.stubs.has_whole_tables {
                    // An access of one byte needs no look at a second page, and this
                    // one never spans two.
                    let (missing, memory) = self.whole_table_memory(1, whole::ZERO);
                    self.a.lea(Rcx, memory);
                    self.a.alu(Alu::Xor, Rdx, Rdx);
                    for offset in [0, 8, 16, 24] {
                        self.a.store64(Operand::Mem(Rcx, offset), Rdx);
                    }
                    self.otherwise_call(context::MEMORY_HELPER, missing, i);
                    return Flow::Next;
                }
                let (mut missing, _) = self.host_memory(32, true);
                // Memory that is not cached raises an exception.
                self.a.mov(Rsi, Rax);
                self.a.shift(Shift::Shr, Rsi, 12);
                self.a.alu_imm(Alu::And, Rsi, PAGES as u32 - 1);
                self.a.lea(Rsi, Operand::Indexed(R14, Rsi));
                let zeroing = Operand::Mem(Rsi, context::NO_ZEROING);
                self.a.alu8_imm(Alu::Cmp, zeroing, 0);
                missing.push(self.a.jump_if(Cond::NotEqual));
                self.a.lea(Rcx, Operand::Indexed(Rcx, Rax));
                self.a.alu(Alu::Xor, Rdx, Rdx);
                for offset in [0, 8, 16, 24] {
                    self.a.store64(Operand::Mem(Rcx, offset), Rdx);
                }
                self.otherwise_call(context::MEMORY_HELPER, missing, i);
            }
            // Strings
            533 | 597 | 661 | 725 => return self.memory(i),
            20 => self.load_reserved(i),
            150 if i.rc() => self.store_conditional(i),
            // dcbst, dcbf: the address must be valid.
            54 | 86 => {
                self.indexed_address(i);
                let (missing, _) = self.host_memory(1, false);
                self.otherwise_call(context::MEMORY_HELPER, missing, i);
            }
            983 if fp => return self.memory(i),
            xo @ 23..=439 if xo % 32 == 23 => {
                self.indexed_address(i);
                return self.load_store(xo / 32, i);
            }
            xo @ 535..=759 if xo % 32 == 23 && fp => {
                self.indexed_address(i);
                return self.load_store_floating_point(xo / 32 - 16, i);
            }
            // dst, dstst, dss: hints
            342 | 374 | 822 => {}
            6 | 38 | 7 | 39 | 71 | 103 | 359 | 135 | 167 | 199 | 231 | 487 => {
                return self.vector_memory(i);
            }
            _ => return Flow::Interpret,
        }
        Flow::Next
    }

    /// A special register that only stores its value and may be accessed here
    fn special_register(&self, number: u32) -> Option<Operand> {
        let offset = match number {
            8 => return Some(LR),
            9 => return Some(CTR),
            _ if number & 16 != 0 && self.mode.has(msr::PR) => return None,
            18 => offset_of!(Cpu, dsisr),
            19 => offset_of!(Cpu, dar),
            26 => offset_of!(Cpu, srr0),
            27 => offset_of!(Cpu, srr1),
            272..=279 => offset_of!(Cpu, sprg) + 4 * (number as usize - 272),
            _ => {
                let is_it = |other: &u16| u32::from(*other) == number;
                offset_of!(Cpu, other_sprs) + 4 * OTHER_SPRS.iter().position(is_it)?
            }
        };
        Some(cpu_field(offset))
    }

    /// eax = the XER, as `Xer::bits`. Changes rcx. The emulator for 68K code in
    /// Mac OS 9 reads and writes it tens of millions of times during a start.
    fn load_xer(&mut self) {
        self.a.movzx8(Rax, SO);
        for flag in [OV, CA] {
            self.a.movzx8(Rcx, flag);
            self.a.double_and_add(Rax, Rcx);
        }
        self.a.shift(Shift::Shl, Rax, Xer::CA.trailing_zeros());
        self.a.movzx8(Rcx, COUNT);
        self.a.alu(Alu::Or, Rax, Rcx);
    }

    /// The XER = eax, as `Xer::from_bits`. Changes rax.
    fn store_xer(&mut self) {
        self.a.mov(Rcx, Rax);
        self.a.alu_imm(Alu::And, Rcx, 0x7f);
        self.a.store8(COUNT, Rcx);
        // The first three bits, one after the other
        for flag in [SO, OV, CA] {
            self.a.shift(Shift::Shl, Rax, 1);
            self.a.set(Cond::CARRY, flag);
        }
    }

    /// `complement_b` and `complement` as for `cr_logic`
    fn logical(&mut self, i: Instruction, op: Alu, complement_b: bool, complement: bool) {
        // "mr" is or rA,rS,rS
        if i.rd() == i.rb() && i.extended_opcode() == 444 {
            self.a.mov(Rax, gpr(i.rd()));
        } else if complement_b {
            self.a.mov(Rax, gpr(i.rb()));
            self.a.unary(Unary::Not, Rax);
            self.a.alu(op, Rax, gpr(i.rd()));
        } else {
            self.a.mov(Rax, gpr(i.rd()));
            self.a.alu(op, Rax, gpr(i.rb()));
        }
        if complement {
            self.a.unary(Unary::Not, Rax);
        }
        self.logical_result(i);
    }

    fn shift_right_algebraic_immediate(&mut self, i: Instruction) {
        let shift = i.sh();
        self.a.mov(Rax, gpr(i.rd()));
        // Carry: negative, and a one was shifted out
        self.a.mov(Rdx, Rax);
        self.a.shift(Shift::Sar, Rdx, 31);
        self.a.alu(Alu::And, Rdx, Rax);
        self.a.test_imm(Rdx, (1 << shift) - 1);
        self.a.set(Cond::NotEqual, CA);
        self.a.shift(Shift::Sar, Rax, shift);
        self.logical_result(i);
    }

    fn shift_right_algebraic(&mut self, i: Instruction) {
        // The count has six bits, like that of 64-bit shifts.
        self.a.movsxd(Rdx, gpr(i.rd()));
        self.a.mov(Rcx, gpr(i.rb()));
        self.a.mov64(Rax, Rdx);
        self.a.shift_cl(Shift::Sar, true, Rax);
        // A one was shifted out if shifting back gives another number.
        self.a.mov64(R8, Rax);
        self.a.shift_cl(Shift::Shl, true, R8);
        self.a.alu64(Alu::Cmp, R8, Rdx);
        self.a.set(Cond::NotEqual, Rcx);
        self.a.shift(Shift::Shr, Rdx, 31);
        self.a.alu(Alu::And, Rcx, Rdx);
        self.a.store8(CA, Rcx);
        self.logical_result(i);
    }

    /// Instructions with an overflow-enable bit. Returns false for others.
    fn arithmetic(&mut self, i: Instruction) -> bool {
        let (a, b) = (gpr(i.ra()), gpr(i.rb()));
        let operation = i.extended_opcode() & 0x1ff;
        // Whether the carry is a borrow, if the instruction changes it
        let mut carry = None;
        match operation {
            // subf, subfc
            40 | 8 => {
                self.a.mov(Rax, b);
                self.a.alu(Alu::Sub, Rax, a);
                carry = (operation == 8).then_some(true);
            }
            // add, addc
            266 | 10 => {
                self.a.mov(Rax, a);
                self.a.alu(Alu::Add, Rax, b);
                carry = (operation == 10).then_some(false);
            }
            // neg
            104 => {
                self.a.mov(Rax, a);
                self.a.unary(Unary::Neg, Rax);
            }
            // subfe: rB - rA, with a borrow if CA is 0
            136 => {
                self.a.mov(Rax, b);
                self.a.alu8_imm(Alu::Cmp, CA, 1);
                self.a.alu(Alu::Sbb, Rax, a);
                carry = Some(true);
            }
            // adde, addze, addme, subfze, subfme
            138 | 202 | 234 | 200 | 232 => {
                self.a.mov(Rax, a);
                if matches!(operation, 200 | 232) {
                    self.a.unary(Unary::Not, Rax);
                }
                // Carries if CA is 1.
                self.a.movzx8(Rcx, CA);
                self.a.alu_imm(Alu::Add, Rcx, u32::MAX);
                match operation {
                    138 => self.a.alu(Alu::Adc, Rax, b),
                    202 | 200 => self.a.alu_imm(Alu::Adc, Rax, 0),
                    _ => self.a.alu_imm(Alu::Adc, Rax, u32::MAX),
                }
                carry = Some(false);
            }
            // mullw
            235 => {
                self.a.mov(Rax, a);
                self.a.imul(Rax, b);
            }
            // Division that reports overflow is rare.
            459 | 491 if i.extended_opcode() & 0x200 != 0 => {
                self.plain(i);
                return true;
            }
            459 => self.divide_unsigned(a, b),
            491 => self.divide_signed(a, b),
            _ => return false,
        }
        match carry {
            Some(true) => self.a.set(Cond::NO_CARRY, CA),
            Some(false) => self.a.set(Cond::CARRY, CA),
            None => {}
        }
        if i.extended_opcode() & 0x200 != 0 {
            self.a.set(Cond::Overflow, Rdx);
            self.a.store8(OV, Rdx);
            self.a.movzx8(Rcx, SO);
            self.a.alu(Alu::Or, Rcx, Rdx);
            self.a.store8(SO, Rcx);
        }
        self.arithmetic_result(i);
        true
    }

    fn divide_unsigned(&mut self, a: Operand, b: Operand) {
        self.a.mov(Rcx, b);
        self.a.alu(Alu::Xor, Rax, Rax);
        self.a.alu(Alu::Xor, Rdx, Rdx);
        self.a.test(Rcx, Rcx);
        let by_zero = self.a.jump_if(Cond::Equal);
        self.a.mov(Rax, a);
        self.a.unary(Unary::Div, Rcx);
        self.a.land(by_zero);
    }

    fn divide_signed(&mut self, a: Operand, b: Operand) {
        self.a.mov(Rax, a);
        self.a.mov(Rcx, b);
        self.a.cdq();
        // Dividing by 0 and -1 may fail.
        self.a.lea(Rsi, Operand::Mem(Rcx, 1));
        self.a.alu_imm(Alu::Cmp, Rsi, 1);
        let special = self.a.jump_if(Cond::BelowOrEqual);
        self.a.unary(Unary::Idiv, Rcx);
        let done = self.a.jump();
        self.a.land(special);
        self.a.test(Rcx, Rcx);
        let by_zero = self.a.jump_if(Cond::Equal);
        self.a.unary(Unary::Neg, Rax);
        let negated = self.a.jump_if(Cond::NoOverflow);
        self.a.land(by_zero);
        // Undefined: the sign of the dividend, like the interpreter
        self.a.mov(Rax, Rdx);
        self.a.land(negated);
        self.a.land(done);
    }

    /// eax = address of a load or store
    fn immediate_address(&mut self, i: Instruction) {
        if i.ra() == 0 {
            self.a.mov_imm(Rax, i.simm());
        } else {
            self.a.mov(Rax, gpr(i.ra()));
            if i.simm() != 0 {
                self.a.alu_imm(Alu::Add, Rax, i.simm());
            }
        }
    }

    fn indexed_address(&mut self, i: Instruction) {
        self.a.mov(Rax, gpr(i.rb()));
        if i.ra() != 0 {
            self.a.alu(Alu::Add, Rax, gpr(i.ra()));
        }
    }

    /// Finds the memory of the host for the address in eax, which stays there.
    /// Changes rcx and rsi. The jump is taken if the page is not in the table
    /// or the access spans two pages.
    fn host_memory(&mut self, bytes: u32, store: bool) -> (Jumps, Operand) {
        if self.stubs.has_whole_tables {
            let part = if store { whole::STORE } else { whole::LOAD };
            return self.whole_table_memory(bytes, part);
        }
        // An entry has 16 bytes.
        self.a.mov(Rcx, Rax);
        self.a.shift(Shift::Shr, Rcx, 8);
        self.a.alu_imm(Alu::And, Rcx, 16 * (PAGES as u32 - 1));
        self.a.lea(Rcx, Operand::Indexed(R14, Rcx));
        // The page of the last byte
        if bytes == 1 {
            self.a.mov(Rsi, Rax);
        } else {
            self.a.lea(Rsi, Operand::Mem(Rax, bytes as i32 - 1));
        }
        self.a.alu_imm(Alu::And, Rsi, 0xffff_f000);
        let tag = if store {
            offset_of!(context::DataPage, store)
        } else {
            offset_of!(context::DataPage, load)
        };
        self.a.alu(Alu::Cmp, Rsi, Operand::Mem(Rcx, tag as i32));
        let missing = self.a.jump_if(Cond::NotEqual);
        let distance = offset_of!(context::DataPage, distance) as i32;
        self.a.mov64(Rcx, Operand::Mem(Rcx, distance));
        (vec![missing], Operand::Indexed(Rcx, Rax))
    }

    /// The same with a table that has a place for each page. `part` is the one
    /// for the kind of access.
    fn whole_table_memory(&mut self, bytes: u32, part: i32) -> (Jumps, Operand) {
        self.a.mov(Rcx, Rax);
        self.a.shift(Shift::Shr, Rcx, 12);
        // The upper half of rcx is 0 now, so this stays inside of the table.
        self.a.mov64(Rcx, Operand::Scaled(R14, Rcx, 3, part));
        self.a.alu64(Alu::Or, Rcx, Rcx);
        let mut jumps = vec![self.a.jump_if(Cond::Equal)];
        if bytes > 1 {
            // If the address has none of the bits of `bytes - 1`, at least as many
            // bytes follow in its page. That is the usual case.
            self.a.test_imm(Rax, bytes - 1);
            let is_inside = self.a.jump_if(Cond::Equal);
            // Then the first and the last byte differ in this bit.
            self.a.lea(Rsi, Operand::Mem(Rax, bytes as i32 - 1));
            self.a.alu(Alu::Xor, Rsi, Rax);
            self.a.test_imm(Rsi, 0x1000);
            jumps.push(self.a.jump_if(Cond::NotEqual));
            self.a.land(is_inside);
        }
        (jumps, Operand::Indexed(Rcx, Rax))
    }

    /// Like `host_memory` for a word whose reservation is wanted, with its
    /// physical address in esi. That is odd if reservations do not work there.
    /// Accesses that are not aligned take one of the jumps, too.
    fn reserved_memory(&mut self, store: bool) -> (Jumps, Operand) {
        self.a.test_imm(Rax, 3);
        let misaligned = self.a.jump_if(Cond::NotEqual);
        let (mut jumps, memory) = self.host_memory(4, store);
        jumps.push(misaligned);
        // An entry has 4 bytes.
        if self.stubs.has_whole_tables {
            self.a.mov(Rsi, Rax);
            self.a.shift(Shift::Shr, Rsi, 12);
            self.a
                .mov(Rsi, Operand::Scaled(R14, Rsi, 2, whole::PHYSICAL));
            self.a.alu(Alu::Add, Rsi, Rax);
            return (jumps, memory);
        }
        self.a.mov(Rsi, Rax);
        self.a.shift(Shift::Shr, Rsi, 10);
        self.a.alu_imm(Alu::And, Rsi, 4 * (PAGES as u32 - 1));
        self.a.lea(Rsi, Operand::Indexed(R14, Rsi));
        self.a.mov(Rsi, Operand::Mem(Rsi, context::PHYSICAL));
        self.a.alu(Alu::Add, Rsi, Rax);
        (jumps, memory)
    }

    fn has_company(&self) -> bool {
        matches!(self.company, Company::Others)
    }

    /// rdi = the counter for the physical address in esi, see `Counters`
    fn find_counter(&mut self) {
        const LINES: u32 = (Counters::COUNT as u32 - 1) * Counters::LINE;
        const BYTES_PER_BYTE: u32 = Counters::STRIDE as u32 / Counters::LINE;
        self.a.mov(Rdi, Rsi);
        self.a.alu_imm(Alu::And, Rdi, LINES);
        self.a.shift(Shift::Shl, Rdi, BYTES_PER_BYTE.ilog2());
        self.a
            .alu64(Alu::Add, Rdi, context_field(context::COUNTERS));
    }

    /// `lwarx`
    fn load_reserved(&mut self, i: Instruction) {
        self.indexed_address(i);
        let (mut jumps, memory) = self.reserved_memory(false);
        self.a.test_imm(Rsi, 1);
        jumps.push(self.a.jump_if(Cond::NotEqual));
        if self.has_company() {
            // As `Counters::version`, before the word. x86 keeps that order.
            self.find_counter();
            self.a.mov64(Rdx, Operand::Mem(Rdi, 0));
            self.a.alu64_imm(Alu::And, Rdx, !1);
            self.a.store64(RESERVED_VERSION, Rdx);
        }
        self.a.load_reversed(32, Rdx, memory);
        self.a.store(RESERVED_ADDRESS, Rsi);
        self.a.store(RESERVED_VALUE, Rdx);
        self.a.store(gpr(i.rd()), Rdx);
        self.otherwise_call(context::MEMORY_HELPER, jumps, i);
    }

    /// `stwcx.`: the helper does it if the reservation is for another address.
    fn store_conditional(&mut self, i: Instruction) {
        self.indexed_address(i);
        let (mut jumps, memory) = self.reserved_memory(true);
        self.a.alu(Alu::Cmp, Rsi, RESERVED_ADDRESS);
        jumps.push(self.a.jump_if(Cond::NotEqual));
        let has_company = self.has_company();
        if has_company {
            self.find_counter();
        }
        self.a.lea(Rsi, memory);
        // As `Counters::store`: it takes the counter if that has not changed.
        let changed = has_company.then(|| {
            self.a.mov64(Rax, RESERVED_VERSION);
            self.a.lea(Rdx, Operand::Mem(Rax, 1));
            self.a.compare_exchange64(Operand::Mem(Rdi, 0), Rdx);
            self.a.set(Cond::Equal, Rcx);
            self.a.jump_if(Cond::NotEqual)
        });
        self.a.load_reversed(32, Rax, RESERVED_VALUE);
        self.a.load_reversed(32, Rdx, gpr(i.rd()));
        self.a.compare_exchange(Operand::Mem(Rsi, 0), Rdx);
        self.a.set(Cond::Equal, Rcx);
        if let Some(changed) = changed {
            // Gives it back, two higher if the word was stored.
            self.a.movzx8(Rcx, Rcx.into());
            self.a.mov64(Rax, RESERVED_VERSION);
            self.a.alu64(Alu::Add, Rax, Rcx);
            self.a.alu64(Alu::Add, Rax, Rcx);
            self.a.store64(Operand::Mem(Rdi, 0), Rax);
            self.a.land(changed);
            self.a.store_imm64(RESERVED_VERSION, 0);
        }
        self.a.movzx8(Rcx, Rcx.into());
        self.a.movzx8(Rax, SO);
        self.a.double_and_add(Rcx, Rax);
        self.a.store8(cr_field(0), Rcx);
        self.a
            .store_imm(RESERVED_ADDRESS, Reservation::NONE.address);
        self.a.store_imm(RESERVED_VALUE, Reservation::NONE.value);
        self.otherwise_call(context::MEMORY_HELPER, jumps, i);
    }

    /// The function at the end of the block executes all of `i` instead.
    fn otherwise_call(&mut self, helper: i32, jumps: Vec<Jump>, i: Instruction) {
        self.check_float_mode_at(&jumps);
        // The function comes back with others.
        self.flags = None;
        self.tails.push(Tail::Call {
            helper,
            jumps,
            float_mode: self.float_mode,
            back: self.a.position(),
            instruction: i,
            number: self.number,
        });
    }

    /// The same for an instruction that does not access memory
    fn otherwise_interpret(&mut self, jumps: Vec<Jump>, i: Instruction) {
        self.otherwise_call(context::PLAIN_HELPER, jumps, i);
    }

    /// The basic loads and stores for the address in eax; see
    /// `Cpu::load_store` for `kind`.
    fn load_store(&mut self, kind: u32, i: Instruction) -> Flow {
        let (d, a) = (i.rd(), i.ra());
        let update = kind % 2 == 1;
        let load = matches!(kind / 2, 0 | 1 | 4 | 5);
        if update && (a == 0 || load && a == d) || kind / 2 > 6 {
            return Flow::Interpret;
        }
        let bytes = match kind / 2 {
            0 | 2 => 4,
            1 | 3 => 1,
            _ => 2,
        };
        let (missing, memory) = self.host_memory(bytes, !load);
        if load {
            match kind / 2 {
                0 => self.a.load_reversed(32, Rdx, memory),
                1 => self.a.movzx8(Rdx, memory),
                4 => {
                    self.a.load_reversed(16, Rdx, memory);
                    self.a.movzx16(Rdx, Rdx);
                }
                _ => {
                    self.a.load_reversed(16, Rdx, memory);
                    self.a.movsx16(Rdx, Rdx);
                }
            }
            self.a.store(gpr(d), Rdx);
        } else {
            self.a.mov(Rdx, gpr(d));
            if bytes == 1 {
                self.a.store8(memory, Rdx);
            } else {
                self.a.store_reversed(8 * bytes, memory, Rdx);
            }
        }
        if update {
            self.a.store(gpr(a), Rax);
        }
        self.otherwise_call(context::MEMORY_HELPER, missing, i);
        Flow::Next
    }

    /// `lmw`, `stmw`
    fn load_store_multiple(&mut self, i: Instruction) {
        let store = i.opcode() == 47;
        self.a.test_imm(Rax, 3);
        let misaligned = self.a.jump_if(Cond::NotEqual);
        let bytes = 4 * (32 - i.rd() as u32);
        let (mut jumps, _) = self.host_memory(bytes, store);
        jumps.push(misaligned);
        self.a.lea(Rcx, Operand::Indexed(Rcx, Rax));
        for (offset, register) in (0..).step_by(4).zip(i.rd()..32) {
            let memory = Operand::Mem(Rcx, offset);
            if store {
                self.a.mov(Rdx, gpr(register));
                self.a.store_reversed(32, memory, Rdx);
            } else {
                self.a.load_reversed(32, Rdx, memory);
                self.a.store(gpr(register), Rdx);
            }
        }
        self.otherwise_call(context::MEMORY_HELPER, jumps, i);
    }

    fn load_store_reversed(&mut self, i: Instruction) -> Flow {
        let d = gpr(i.rd());
        let Some((bytes, store)) = indexed_access(i.extended_opcode()) else {
            return Flow::Interpret;
        };
        let (missing, memory) = self.host_memory(bytes, store);
        match (store, bytes) {
            (false, 4) => self.a.mov(Rdx, memory),
            (false, _) => self.a.movzx16(Rdx, memory),
            (true, _) => self.a.mov(Rdx, d),
        }
        match (store, bytes) {
            (false, _) => self.a.store(d, Rdx),
            (true, 4) => self.a.store(memory, Rdx),
            (true, _) => self.a.store16(memory, Rdx),
        }
        self.otherwise_call(context::MEMORY_HELPER, missing, i);
        Flow::Next
    }

    /// lfs, lfsu, lfd, lfdu, stfs, stfsu, stfd, stfdu
    fn load_store_floating_point(&mut self, kind: u32, i: Instruction) -> Flow {
        let (d, a) = (i.rd(), i.ra());
        let update = kind % 2 == 1;
        if update && a == 0 {
            return Flow::Interpret;
        }
        let (double, store) = (kind & 2 != 0, kind & 4 != 0);
        if !double && !store {
            self.use_float_mode(FloatMode::Scalar);
        }
        // Unlike others, these need an address that is a multiple of 4.
        self.a.test_imm(Rax, 3);
        let mut jumps = vec![self.a.jump_if(Cond::NotEqual)];
        if store && !double {
            // The same bits without rounding. Numbers that are too small for a
            // normalized single need more work.
            self.a.mov64(Rdx, fpr(d));
            self.a.mov64(R8, Rdx);
            self.a.shift64(Shift::Shl, R8, 1);
            let zero = self.a.jump_if(Cond::Equal);
            // The exponent of the smallest normalized single is 897.
            self.a.mov64(R9, R8);
            self.a.shift64(Shift::Shr, R9, 53);
            self.a.alu_imm(Alu::Cmp, R9, 897);
            jumps.push(self.a.jump_if(Cond::Below));
            self.a.land(zero);
        }
        let bytes = if double { 8 } else { 4 };
        let (missing, memory) = self.host_memory(bytes, store);
        jumps.extend(missing);
        match (double, store) {
            (true, false) => {
                self.a.load_reversed(64, Rdx, memory);
                self.a.store64(fpr(d), Rdx);
            }
            (true, true) => {
                self.a.mov64(Rdx, fpr(d));
                self.a.store_reversed(64, memory, Rdx);
            }
            (false, false) => {
                self.a.load_reversed(32, Rdx, memory);
                self.a.movd_to_xmm0(Rdx);
                // The conversion would change NaNs.
                self.a.compare_single_with_itself();
                jumps.push(self.a.jump_if(Cond::Parity));
                self.a.single_to_double();
                self.a.store_double(fpr(d));
            }
            (false, true) => {
                // Bits 0-1 and 5-34 of the double
                self.a.mov64(R8, Rdx);
                self.a.shift64(Shift::Shr, R8, 32);
                self.a.alu_imm(Alu::And, R8, 0xc000_0000);
                self.a.shift64(Shift::Shr, Rdx, 29);
                self.a.alu_imm(Alu::And, Rdx, 0x3fff_ffff);
                self.a.alu(Alu::Or, Rdx, R8);
                self.a.store_reversed(32, memory, Rdx);
            }
        }
        if update {
            self.a.store(gpr(a), Rax);
        }
        self.otherwise_call(context::MEMORY_HELPER, jumps, i);
        Flow::Next
    }
}
