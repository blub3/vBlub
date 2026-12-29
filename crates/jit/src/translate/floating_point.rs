//! Floating-point instructions.
//!
//! The host computes the results. Bits of the FPSCR that describe the last
//! result are only worked out when something may look at them; see `Status`.
//! This is right as long as an instruction raises no exception that is not in
//! the FPSCR yet. Usually only "inexact" can be new, and it stays set once it
//! happened. The fast way therefore needs
//!
//! - round to nearest, no enabled exceptions, and FPSCR[XX] set;
//! - a normalized result that is not close to the limits of its format.
//!
//! Everything else is computed again with the host's exception flags cleared.
//! If none of them is set afterwards, the result was exact and is right too.
//! The interpreter does the rest. In the non-IEEE mode (FPSCR[NI]) that is
//! everything that the fast way does not do, see `Context::update_scalar_mode`.

use super::{FloatMode, Flow, Tail, Translator, context_field, cpu_field, cr_field, fpr};
use crate::{
    asm::{Alu, Cond, Jump, Operand, Reg::*, Shift, Vector, X0, X1, X2, X3},
    context::{self, Constant},
};
use std::mem::offset_of;
use vblub_ppc::{Cpu, fpscr, instruction::Instruction};

const FPSCR: Operand = cpu_field(offset_of!(Cpu, fpscr));
/// The bits that enable exceptions, and the rounding mode
const CONTROL: u32 = fpscr::VE | fpscr::OE | fpscr::UE | fpscr::ZE | fpscr::XE | 3;

/// The upper half of a register that receives an integer, like the interpreter
const UPPER_WORD: u32 = 0xfff8_0000;

/// The arithmetic instructions, by the lower five bits of their opcodes
#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Divide = 18,
    Subtract = 20,
    Add = 21,
    Multiply = 25,
    MultiplySubtract = 28,
    MultiplyAdd = 29,
    NegativeMultiplySubtract = 30,
    NegativeMultiplyAdd = 31,
    /// `frsp`
    Round = 12,
}

/// An instruction whose result needs a closer look
pub(super) struct Careful {
    instruction: Instruction,
    operation: Operation,
    single: bool,
    /// To the careful way
    unusual: Vec<Jump>,
    /// To the interpreter
    impossible: Vec<Jump>,
    /// Where the result is stored
    store: usize,
    /// Where the block goes on
    next: usize,
    number: usize,
}

impl Translator<'_> {
    /// Opcodes 59 and 63. The floating-point unit is on.
    pub(super) fn floating_point(&mut self, i: Instruction) -> Flow {
        if i.rc() {
            return self.plain(i);
        }
        let single = i.opcode() == 59;
        let operation = match i.extended_opcode() & 31 {
            18 => Operation::Divide,
            20 => Operation::Subtract,
            21 => Operation::Add,
            25 => Operation::Multiply,
            28 => Operation::MultiplySubtract,
            29 => Operation::MultiplyAdd,
            30 => Operation::NegativeMultiplySubtract,
            31 => Operation::NegativeMultiplyAdd,
            23 if !single => return self.select(i),
            _ if single => return self.plain(i),
            _ => match i.extended_opcode() {
                12 => Operation::Round,
                0 | 32 => return self.compare_floating_point(i),
                15 => return self.truncate_to_integer(i),
                40 | 72 | 136 | 264 => return self.change_sign(i),
                _ => return self.plain(i),
            },
        };
        self.arithmetic_floating_point(i, operation, single || operation == Operation::Round);
        Flow::Next
    }

    /// X0 = result, not rounded to single precision. The operands stay in X1 to
    /// X3.
    fn compute(&mut self, operation: Operation) {
        match operation {
            Operation::Round => self.a.vector(Vector::OR, X0, X2, X2),
            Operation::Divide => self.a.vector(Vector::DIVIDE_ONE, X0, X1, X2),
            Operation::Subtract => self.a.vector(Vector::SUBTRACT_ONE, X0, X1, X2),
            Operation::Add => self.a.vector(Vector::ADD_ONE, X0, X1, X2),
            Operation::Multiply => self.a.vector(Vector::MULTIPLY_ONE, X0, X1, X3),
            Operation::MultiplyAdd | Operation::NegativeMultiplyAdd => {
                self.a.vector(Vector::OR, X0, X1, X1);
                self.a.multiply_add_one(false, X0, X3, X2);
            }
            Operation::MultiplySubtract | Operation::NegativeMultiplySubtract => {
                self.a.vector(Vector::OR, X0, X1, X1);
                self.a.multiply_add_one(true, X0, X3, X2);
            }
        }
    }

    fn round_to_single(&mut self) {
        self.a.vector(Vector::NARROW_ONE, X0, X0, X0);
        self.a.vector(Vector::WIDEN_ONE, X0, X0, X0);
    }

    fn arithmetic_floating_point(&mut self, i: Instruction, operation: Operation, single: bool) {
        self.use_float_mode(FloatMode::Scalar);
        let uses_a = operation != Operation::Round;
        let uses_b = operation != Operation::Multiply;
        let uses_c = operation as u32 >= Operation::Multiply as u32;
        let operands = [
            (uses_a, X1, i.ra(), context::STATUS_A),
            (uses_b, X2, i.rb(), context::STATUS_B),
            (uses_c, X3, i.rc_register(), context::STATUS_C),
        ];
        for (used, x, register, _) in operands {
            if used {
                self.a.load_one(x, fpr(register));
            }
        }
        self.a.mov(Rax, FPSCR);
        self.a.alu_imm(Alu::And, Rax, fpscr::XX | CONTROL);
        self.a.alu_imm(Alu::Cmp, Rax, fpscr::XX);
        let mut unusual = vec![self.a.jump_if(Cond::NotEqual)];
        let mut impossible = vec![];
        self.compute(operation);
        if single {
            // Rounding twice is wrong only if the first result is just in the
            // middle between two singles.
            self.a.mov64_from_vector(Rax, X0);
            self.a.alu_imm(Alu::And, Rax, 0x1fff_ffff);
            self.a.alu_imm(Alu::Cmp, Rax, 0x1000_0000);
            impossible.push(self.a.jump_if(Cond::Equal));
            self.round_to_single();
        }
        // Exponents that are not close to the limits
        let (first, last) = if single { (898, 1149) } else { (2, 2045) };
        self.a.mov64_from_vector(Rax, X0);
        self.a.shift64(Shift::Shr, Rax, 52);
        self.a.alu_imm(Alu::And, Rax, 0x7ff);
        self.a.alu_imm(Alu::Sub, Rax, first);
        self.a.alu_imm(Alu::Cmp, Rax, last - first);
        unusual.push(self.a.jump_if(Cond::Above));

        let store = self.a.position();
        if matches!(
            operation,
            Operation::NegativeMultiplyAdd | Operation::NegativeMultiplySubtract
        ) {
            let sign = context_field(Constant::SignDouble.offset());
            self.a.vector(Vector::XOR, X0, X0, sign);
        }
        for (used, x, _, place) in operands {
            if used {
                self.a.store_one(context_field(place), x);
            }
        }
        self.a
            .store_imm(context_field(context::STATUS_INSTRUCTION), i.0);
        self.a.store_imm64(context_field(context::STATUS_LATER), 0);
        self.a.store_one(fpr(i.rd()), X0);
        self.check_float_mode_at(&unusual);
        self.check_float_mode_at(&impossible);
        self.tails.push(Tail::Careful(Careful {
            instruction: i,
            operation,
            single,
            unusual,
            impossible,
            store,
            next: self.a.position(),
            number: self.number,
        }));
    }

    pub(super) fn write_careful(&mut self, careful: Careful) {
        self.number = careful.number;
        self.float_mode = FloatMode::Scalar;
        for jump in careful.unusual {
            self.a.land(jump);
        }
        let mut impossible = careful.impossible;
        self.a.test_imm(FPSCR, CONTROL);
        impossible.push(self.a.jump_if(Cond::NotEqual));
        // This also clears the flags of the host.
        self.a.load_mxcsr(context_field(context::MXCSR_AT));
        self.compute(careful.operation);
        if careful.single {
            self.round_to_single();
        }
        let flags = context_field(context::HOST_FLAGS);
        self.a.store_mxcsr(flags);
        self.a.test8_imm(flags, 0x3f);
        impossible.push(self.a.jump_if(Cond::NotEqual));
        self.a.compare_one(X0, X0);
        impossible.push(self.a.jump_if(Cond::Parity));
        self.a.jump_to(careful.store);
        for jump in impossible {
            self.a.land(jump);
        }
        self.call(context::PLAIN_HELPER, careful.instruction);
        self.a.jump_to(careful.next);
    }

    /// Jumps if an enabled exception is still noted in the FPSCR. If the MSR
    /// enables it too, every instruction of this unit traps, even a move.
    fn jump_if_exception_enabled(&mut self) -> Jump {
        self.a.test_imm(FPSCR, fpscr::FEX);
        self.a.jump_if(Cond::NotEqual)
    }

    /// `fcmpu`, `fcmpo`. Comparing NaNs is left to the interpreter.
    fn compare_floating_point(&mut self, i: Instruction) -> Flow {
        self.use_float_mode(FloatMode::Scalar);
        let trap = self.jump_if_exception_enabled();
        self.a.load_one(X1, fpr(i.ra()));
        self.a.load_one(X2, fpr(i.rb()));
        self.a.compare_one(X1, X2);
        let nan = self.a.jump_if(Cond::Parity);
        self.a.set(Cond::Below, Rcx);
        self.a.set(Cond::Above, Rdx);
        self.a.set(Cond::Equal, Rax);
        for register in [Rcx, Rdx, Rax] {
            self.a.movzx8(register, register.into());
        }
        self.a.double_and_add(Rcx, Rdx);
        self.a.double_and_add(Rcx, Rax);
        self.a.shift(Shift::Shl, Rcx, 1);
        self.a.store8(cr_field(i.crfd()), Rcx);
        self.a.alu_imm(Alu::Or, Rcx, context::KNOWN);
        self.a.store(context_field(context::STATUS_COMPARED), Rcx);
        self.otherwise_interpret(vec![trap, nan], i);
        Flow::Next
    }

    /// `fsel`: C if A is not negative, else B, also if A is a NaN
    fn select(&mut self, i: Instruction) -> Flow {
        self.use_float_mode(FloatMode::Scalar);
        let trap = self.jump_if_exception_enabled();
        self.a.load_one(X1, fpr(i.ra()));
        self.a.vector(Vector::XOR, X0, X0, X0);
        self.a.mov64(Rax, fpr(i.rb()));
        self.a.compare_one(X1, X0);
        self.a.mov64_if(Cond::NotBelow, Rax, fpr(i.rc_register()));
        self.a.store64(fpr(i.rd()), Rax);
        self.otherwise_interpret(vec![trap], i);
        Flow::Next
    }

    /// `fneg`, `fmr`, `fnabs`, `fabs`
    fn change_sign(&mut self, i: Instruction) -> Flow {
        let trap = self.jump_if_exception_enabled();
        self.a.mov64(Rax, fpr(i.rb()));
        match i.extended_opcode() {
            40 => self.a.change_bit63(crate::asm::BitChange::Invert, Rax),
            136 => self.a.change_bit63(crate::asm::BitChange::Set, Rax),
            264 => self.a.change_bit63(crate::asm::BitChange::Clear, Rax),
            _ => {}
        }
        self.a.store64(fpr(i.rd()), Rax);
        self.otherwise_interpret(vec![trap], i);
        Flow::Next
    }

    /// `fctiwz`
    fn truncate_to_integer(&mut self, i: Instruction) -> Flow {
        self.use_float_mode(FloatMode::Scalar);
        self.a.mov(Rax, FPSCR);
        self.a.alu_imm(Alu::And, Rax, fpscr::XX | CONTROL);
        self.a.alu_imm(Alu::Cmp, Rax, fpscr::XX);
        let unusual = self.a.jump_if(Cond::NotEqual);
        self.a.load_one(X2, fpr(i.rb()));
        self.a.truncate_one(Rax, X2);
        // The answer for NaNs and what does not fit
        self.a.alu_imm(Alu::Cmp, Rax, 0x8000_0000);
        let too_large = self.a.jump_if(Cond::Equal);
        self.a.integer_to_one(X1, Rax);
        self.a.alu(Alu::Xor, Rcx, Rcx);
        self.a.compare_one(X1, X2);
        self.a.set(Cond::NotEqual, Rcx);
        self.a.alu_imm(Alu::Or, Rcx, context::KNOWN);
        self.a.store(context_field(context::STATUS_INEXACT), Rcx);
        self.a.store(fpr(i.rd()), Rax);
        let upper = cpu_field(offset_of!(Cpu, fpr) + 8 * i.rd() + 4);
        self.a.store_imm(upper, UPPER_WORD);
        self.otherwise_interpret(vec![unusual, too_large], i);
        Flow::Next
    }
}
