//! AltiVec instructions.
//!
//! The elements of a `u128` in memory have the order that the host's vector
//! instructions expect, only counted from the other end. Floating point needs
//! more care: a result that is a NaN is left to the interpreter, because the
//! host chooses another one; denormalized numbers count as zero if VSCR[NJ]
//! is set, for operands with the help of the host's MXCSR.

use super::{FloatMode, Flow, Translator, cpu_field, cr_field, vr};
use crate::{
    asm::{Alu, Cond, Operand, Reg::*, Shift, Vector, X0, X1, X2, X3, X4, X5, Xmm},
    context::{self, Constant},
    whole,
};
use std::mem::offset_of;
use vblub_ppc::{Cpu, instruction::Instruction, msr};

const VSCR: Operand = cpu_field(offset_of!(Cpu, vscr));
const SATURATED: u32 = 1;

impl Translator<'_> {
    /// Opcode 4. The vector unit is on.
    pub(super) fn vector(&mut self, i: Instruction) -> Flow {
        let (d, a, b) = (vr(i.rd()), vr(i.ra()), vr(i.rb()));
        let operation = i.0 & 0x7ff;
        if operation & 63 == 6 {
            return self.vector_compare(i);
        }
        if operation & 63 >= 32 {
            return self.vector_combine_three(i);
        }

        // One instruction of the host for a and b
        if let Some(op) = simple(operation) {
            self.a.load_vector(X0, a);
            self.a.vector(op, X0, X0, b);
            self.a.store_vector(d, X0);
            return Flow::Next;
        }
        // The same, saturating; and the one that does not saturate
        if let Some((op, wrapping)) = saturating(operation) {
            self.a.load_vector(X1, a);
            self.a.vector(op, X0, X1, b);
            self.a.vector(wrapping, X1, X1, b);
            self.a.vector(Vector::XOR, X1, X1, X0);
            self.note_saturation(X1);
            self.a.store_vector(d, X0);
            return Flow::Next;
        }
        match operation {
            // vadduws
            640 => {
                self.a.load_vector(X0, a);
                self.a.load_vector(X1, b);
                self.add_limited_unsigned();
            }
            // vaddsws, vsubsws
            896 | 1920 => {
                self.a.load_vector(X0, a);
                self.a.load_vector(X1, b);
                self.add_limited_signed(operation == 1920);
            }
            // vaddcuw: whether b is larger than what still fits
            384 => {
                self.a.load_vector(X1, b);
                self.a.load_vector(X0, a);
                self.a.vector(Vector::XOR, X0, X0, self.ones());
                self.a.vector(Vector::MIN_U32, X0, X0, X1);
                self.a.vector(Vector::EQUAL32, X0, X0, X1);
                self.a.vector(Vector::XOR, X0, X0, self.ones());
                self.a.vector_shift(Vector::RIGHT32, X0, X0, 31);
            }
            // vsubcuw: whether a is not smaller
            1408 => {
                self.a.load_vector(X1, a);
                self.a.vector(Vector::MAX_U32, X0, X1, b);
                self.a.vector(Vector::EQUAL32, X0, X0, X1);
                self.a.vector_shift(Vector::RIGHT32, X0, X0, 31);
            }
            // vsubuws
            1664 => {
                self.a.load_vector(X2, a);
                self.a.load_vector(X1, b);
                self.a.vector(Vector::MAX_U32, X0, X2, X1);
                self.a.vector(Vector::XOR, X3, X0, X2);
                self.a.vector(Vector::SUB32, X0, X0, X1);
                self.note_saturation(X3);
            }
            // vandc: the host inverts the first operand.
            1092 => {
                self.a.load_vector(X0, b);
                self.a.vector(Vector::AND_NOT, X0, X0, a);
            }
            // vnor
            1284 => {
                self.a.load_vector(X0, a);
                self.a.vector(Vector::OR, X0, X0, b);
                self.a.vector(Vector::XOR, X0, X0, self.ones());
            }
            // vrlw, vslw, vsrw, vsraw
            132 | 388 | 644 | 900 => {
                self.a.load_vector(X0, a);
                self.a.load_vector(X1, b);
                self.a
                    .vector(Vector::AND, X1, X1, constant(Constant::Shift31));
                match operation {
                    132 => {
                        self.a
                            .vector(Vector::SUB32, X2, X1, constant(Constant::Word32));
                        self.a.vector_unary(Vector::ABS32, X2, X2);
                        self.a.vector(Vector::SHIFT_LEFT32, X1, X0, X1);
                        self.a.vector(Vector::SHIFT_RIGHT32, X0, X0, X2);
                        self.a.vector(Vector::OR, X0, X0, X1);
                    }
                    388 => self.a.vector(Vector::SHIFT_LEFT32, X0, X0, X1),
                    644 => self.a.vector(Vector::SHIFT_RIGHT32, X0, X0, X1),
                    _ => self.a.vector(Vector::SHIFT_ALGEBRAIC32, X0, X0, X1),
                }
            }
            // vrlb, vrlh, vslb, vslh, vsrb, vsrh, vsrab, vsrah
            4 | 68 | 260 | 324 | 516 | 580 | 772 | 836 => {
                self.a.load_vector(X3, a);
                self.a.load_vector(X4, b);
                let bits = if operation & 64 == 0 { 8 } else { 16 };
                self.shift_small_elements(operation >> 8, bits);
            }
            // vsl, vsr: by up to 7 bits. The bits that cross the middle come
            // from the other half, shifted by the rest of 64.
            452 | 708 => {
                let (shift, back, bytes) = if operation == 452 {
                    let bytes = Vector::LEFT_BYTES;
                    (Vector::SHIFT_LEFT64, Vector::SHIFT_RIGHT64, bytes)
                } else {
                    let bytes = Vector::RIGHT_BYTES;
                    (Vector::SHIFT_RIGHT64, Vector::SHIFT_LEFT64, bytes)
                };
                self.a.mov(Rax, b);
                self.a.alu_imm(Alu::And, Rax, 7);
                self.a.mov_imm(Rcx, 64);
                self.a.alu(Alu::Sub, Rcx, Rax);
                self.a.mov64_to_vector(X1, Rax);
                self.a.mov64_to_vector(X2, Rcx);
                self.a.load_vector(X0, a);
                self.a.vector_shift(bytes, X3, X0, 8);
                self.a.vector(shift, X0, X0, X1);
                self.a.vector(back, X3, X3, X2);
                self.a.vector(Vector::OR, X0, X0, X3);
            }
            // vslo, vsro: by bytes
            1036 | 1100 => {
                self.a.mov(Rax, b);
                self.a.shift(Shift::Shr, Rax, 3);
                self.a.alu_imm(Alu::And, Rax, 15);
                self.a.mov64_to_vector(X1, Rax);
                self.a.vector_unary(Vector::BROADCAST8, X1, X1);
                let (from, op) = if operation == 1036 {
                    (Constant::Ascending, Vector::SUB8)
                } else {
                    (Constant::AscendingUpTo7f, Vector::ADD8)
                };
                self.a.load_vector(X2, constant(from));
                self.a.vector(op, X1, X2, X1);
                self.a.load_vector(X0, a);
                self.a.vector(Vector::SHUFFLE8, X0, X0, X1);
            }
            // vmuloub to vmulesh
            8 | 72 | 264 | 328 | 520 | 584 | 776 | 840 => {
                let bits = if operation & 64 == 0 { 8 } else { 16 };
                let (even, signed) = (operation & 512 != 0, operation & 256 != 0);
                self.a.load_vector(X0, a);
                self.a.load_vector(X1, b);
                for x in [X0, X1] {
                    self.widen(x, x, bits, even, signed);
                }
                let multiply = if bits == 8 {
                    Vector::MULTIPLY16
                } else {
                    Vector::MULTIPLY32
                };
                self.a.vector(multiply, X0, X0, X1);
            }
            // vmrghb to vmrglw: the element of a is the more significant one.
            12 | 76 | 140 | 268 | 332 | 396 => {
                let op = match operation {
                    12 => Vector::INTERLEAVE_HIGH8,
                    76 => Vector::INTERLEAVE_HIGH16,
                    140 => Vector::INTERLEAVE_HIGH32,
                    268 => Vector::INTERLEAVE_LOW8,
                    332 => Vector::INTERLEAVE_LOW16,
                    _ => Vector::INTERLEAVE_LOW32,
                };
                self.a.load_vector(X0, b);
                self.a.vector(op, X0, X0, a);
            }
            // vspltb, vsplth, vspltw
            524 | 588 | 652 => {
                let (op, bytes) = match operation {
                    524 => (Vector::BROADCAST8, 1),
                    588 => (Vector::BROADCAST16, 2),
                    _ => (Vector::BROADCAST32, 4),
                };
                let from = 16 - bytes - i.ra() * bytes % 16;
                self.a.vector_unary(op, X0, vr_part(i.rb(), from));
            }
            // vspltisb, vspltish, vspltisw
            780 | 844 | 908 => {
                let value = ((i.ra() as i64) << 59 >> 59) as u64;
                let pattern = match operation {
                    780 => (value & 0xff) * 0x0101_0101_0101_0101,
                    844 => (value & 0xffff) * 0x0001_0001_0001_0001,
                    _ => (value & 0xffff_ffff) * 0x0000_0001_0000_0001,
                };
                match pattern {
                    0 => self.a.vector(Vector::XOR, X0, X0, X0),
                    u64::MAX => self.a.vector(Vector::EQUAL32, X0, X0, X0),
                    _ => {
                        self.a.mov_imm64(Rax, pattern);
                        self.a.mov64_to_vector(X0, Rax);
                        self.a.vector_unary(Vector::BROADCAST64, X0, X0);
                    }
                }
            }
            // vpkuhum to vpkswss
            14 | 78 | 142 | 206 | 270 | 334 | 398 | 462 => self.vector_pack(i),
            // vupkhsb, vupkhsh, vupklsb, vupklsh
            526 => (self.a).vector_unary(Vector::EXTEND_S8, X0, vr_part(i.rb(), 8)),
            590 => (self.a).vector_unary(Vector::EXTEND_S16, X0, vr_part(i.rb(), 8)),
            654 => (self.a).vector_unary(Vector::EXTEND_S8, X0, vr_part(i.rb(), 0)),
            718 => (self.a).vector_unary(Vector::EXTEND_S16, X0, vr_part(i.rb(), 0)),
            // mfvscr
            1540 => {
                self.a.mov(Rax, VSCR);
                self.a.mov64_to_vector(X0, Rax);
            }
            // vaddfp to vctsxs
            _ if operation & 63 == 10 => return self.vector_float(i),
            _ => return self.plain(i),
        }
        self.a.store_vector(d, X0);
        Flow::Next
    }

    fn ones(&self) -> Operand {
        constant(Constant::Ones)
    }

    /// Sets VSCR[SAT] if there is a one in `x`.
    fn note_saturation(&mut self, x: Xmm) {
        self.a.vector_unary(Vector::TEST, x, x);
        let none = self.a.jump_if(Cond::Equal);
        self.a.alu_imm(Alu::Or, VSCR, SATURATED);
        self.a.land(none);
    }

    /// X0 = X0 + X1 without signs. What does not fit is cut off before.
    fn add_limited_unsigned(&mut self) {
        self.a.vector(Vector::XOR, X2, X1, self.ones());
        self.a.vector(Vector::MIN_U32, X2, X2, X0);
        self.a.vector(Vector::XOR, X3, X2, X0);
        self.a.vector(Vector::ADD32, X0, X2, X1);
        self.note_saturation(X3);
    }

    /// X0 = X0 + X1 or X0 - X1 with signs
    fn add_limited_signed(&mut self, subtract: bool) {
        let op = if subtract {
            Vector::SUB32
        } else {
            Vector::ADD32
        };
        self.a.vector(op, X2, X0, X1);
        // The sign is wrong if it differs from that of the first operand, and
        // the operands had the same one, or different ones for a difference.
        self.a.vector(Vector::XOR, X3, X0, X2);
        self.a.vector(Vector::XOR, X1, X1, X0);
        let combine = if subtract {
            Vector::AND
        } else {
            Vector::AND_NOT
        };
        self.a.vector(combine, X1, X1, X3);
        self.a.vector_shift(Vector::ALGEBRAIC32, X1, X1, 31);
        // The limit that is next to the first operand
        self.a.vector_shift(Vector::ALGEBRAIC32, X0, X0, 31);
        self.a
            .vector(Vector::XOR, X0, X0, constant(Constant::Max32));
        self.a.blend(X0, X2, X0, X1);
        self.note_saturation(X1);
    }

    /// X0 = the bytes or halfwords of X3, shifted by those of X4. The host can
    /// only shift words by different counts, so each part of the words takes a
    /// turn in their uppermost bits. `kind`: rotate, left, right, algebraic
    fn shift_small_elements(&mut self, kind: u32, bits: u8) {
        let count_bits = bits.trailing_zeros() as u8;
        for part in (0..32).step_by(bits.into()) {
            // Only bits of this part remain in X1, and only its count in X2.
            self.a.vector_shift(Vector::RIGHT32, X1, X3, part);
            self.a.vector_shift(Vector::LEFT32, X1, X1, 32 - bits);
            self.a
                .vector_shift(Vector::LEFT32, X2, X4, 32 - count_bits - part);
            self.a
                .vector_shift(Vector::RIGHT32, X2, X2, 32 - count_bits);
            if kind == 0 {
                self.a.vector_shift(Vector::RIGHT32, X5, X1, bits);
                self.a.vector(Vector::OR, X1, X1, X5);
            }
            let op = match kind {
                0 | 1 => Vector::SHIFT_LEFT32,
                2 => Vector::SHIFT_RIGHT32,
                _ => Vector::SHIFT_ALGEBRAIC32,
            };
            self.a.vector(op, X1, X1, X2);
            self.a.vector_shift(Vector::RIGHT32, X1, X1, 32 - bits);
            if part == 0 {
                self.a.vector(Vector::OR, X0, X1, X1);
            } else {
                self.a.vector_shift(Vector::LEFT32, X1, X1, part);
                self.a.vector(Vector::OR, X0, X0, X1);
            }
        }
    }

    /// Extends every second element to twice its size: the upper halves of the
    /// larger elements, or the lower ones.
    fn widen(&mut self, to: Xmm, from: Xmm, bits: u8, upper: bool, signed: bool) {
        let (left, logical, algebraic) = if bits == 8 {
            (Vector::LEFT16, Vector::RIGHT16, Vector::ALGEBRAIC16)
        } else {
            (Vector::LEFT32, Vector::RIGHT32, Vector::ALGEBRAIC32)
        };
        let mut from = from;
        if !upper {
            self.a.vector_shift(left, to, from, bits);
            from = to;
        }
        let right = if signed { algebraic } else { logical };
        self.a.vector_shift(right, to, from, bits);
    }

    fn vector_combine_three(&mut self, i: Instruction) -> Flow {
        let (a, b, c) = (vr(i.ra()), vr(i.rb()), vr(i.rc_register()));
        match i.0 & 63 {
            // vmhaddshs, vmhraddshs
            form @ (32 | 33) => {
                for (x, half) in [(X0, 0), (X1, 8)] {
                    let extend = Vector::EXTEND_S16;
                    self.a.vector_unary(extend, x, vr_part(i.ra(), half));
                    self.a.vector_unary(extend, X2, vr_part(i.rb(), half));
                    self.a.vector(Vector::MULTIPLY32, x, x, X2);
                    if form == 33 {
                        self.a
                            .vector(Vector::ADD32, x, x, constant(Constant::Half15));
                    }
                    self.a.vector_shift(Vector::ALGEBRAIC32, x, x, 15);
                    self.a
                        .vector_unary(extend, X2, vr_part(i.rc_register(), half));
                    self.a.vector(Vector::ADD32, x, x, X2);
                }
                let low = Some((Vector::MAX_S32, Constant::Min16));
                self.pack_limited(Vector::MIN_S32, Constant::Max16, low, Vector::PACK_S32);
            }
            // vmsumuhs: if the products alone are too large, so is the sum.
            39 => {
                self.a.load_vector(X3, a);
                self.a.load_vector(X4, b);
                self.widen(X0, X3, 16, true, false);
                self.widen(X1, X4, 16, true, false);
                self.a.vector(Vector::MULTIPLY32, X0, X0, X1);
                self.widen(X3, X3, 16, false, false);
                self.widen(X4, X4, 16, false, false);
                self.a.vector(Vector::MULTIPLY32, X1, X3, X4);
                self.add_limited_unsigned();
                self.a.load_vector(X1, c);
                self.add_limited_unsigned();
            }
            // vmsumshs
            41 => {
                self.a.load_vector(X0, a);
                self.a.vector(Vector::MULTIPLY_AND_ADD16, X0, X0, b);
                // Only the sum of the two largest products does not fit. It
                // looks like the smallest number, which no other sum gives.
                self.a
                    .vector(Vector::EQUAL32, X1, X0, constant(Constant::Signs));
                self.a.signs32(Rax, X1);
                self.a.test(Rax, Rax);
                let too_large = self.a.jump_if(Cond::NotEqual);
                self.a.load_vector(X1, c);
                self.add_limited_signed(false);
                self.a.store_vector(vr(i.rd()), X0);
                self.otherwise_interpret(vec![too_large], i);
                return Flow::Next;
            }
            // vmladduhm
            34 => {
                self.a.load_vector(X0, a);
                self.a.vector(Vector::MULTIPLY16, X0, X0, b);
                self.a.vector(Vector::ADD16, X0, X0, c);
            }
            // vmsumubm, vmsummbm, vmsumuhm
            form @ (36..=38) => {
                let bits = if form == 38 { 16 } else { 8 };
                let multiply = if form == 38 {
                    Vector::MULTIPLY32
                } else {
                    Vector::MULTIPLY_AND_ADD16
                };
                self.a.load_vector(X0, c);
                self.a.load_vector(X3, a);
                self.a.load_vector(X4, b);
                for upper in [false, true] {
                    self.widen(X1, X3, bits, upper, form == 37);
                    self.widen(X2, X4, bits, upper, false);
                    self.a.vector(multiply, X1, X1, X2);
                    self.a.vector(Vector::ADD32, X0, X0, X1);
                }
            }
            // vmsumshm
            40 => {
                self.a.load_vector(X0, a);
                self.a.vector(Vector::MULTIPLY_AND_ADD16, X0, X0, b);
                self.a.vector(Vector::ADD32, X0, X0, c);
            }
            // vsel
            42 => {
                self.a.load_vector(X1, c);
                self.a.vector(Vector::AND_NOT, X0, X1, a);
                self.a.vector(Vector::AND, X1, X1, b);
                self.a.vector(Vector::OR, X0, X0, X1);
            }
            // vperm: the host counts bytes from the other end. Bit 4 of the
            // inverted number is one for the bytes of a.
            43 => {
                self.a.load_vector(X1, c);
                self.a
                    .vector(Vector::AND_NOT, X1, X1, constant(Constant::Low5Bits));
                self.a.load_vector(X0, a);
                self.a.vector(Vector::SHUFFLE8, X0, X0, X1);
                if i.ra() != i.rb() {
                    self.a.load_vector(X2, b);
                    self.a.vector(Vector::SHUFFLE8, X2, X2, X1);
                    self.a.vector_shift(Vector::LEFT16, X1, X1, 3);
                    self.a.blend(X0, X2, X0, X1);
                }
            }
            // vsldoi
            44 if i.rc_register() < 16 => {
                self.a.load_vector(X0, a);
                if i.rc_register() != 0 {
                    let count = 16 - i.rc_register() as u8;
                    self.a.vector(Vector::ALIGN, X0, X0, b);
                    self.a.immediate(count);
                }
            }
            // vmaddfp, vnmsubfp
            form @ (46 | 47) => {
                self.use_float_mode(FloatMode::Vector);
                self.a.load_vector(X0, a);
                self.a.load_vector(X1, c);
                let op = if form == 46 {
                    Vector::MULTIPLY_ADD32
                } else {
                    Vector::MULTIPLY_SUBTRACT32
                };
                // X0 = X0 * X1 + b
                self.a.vector(op, X0, X1, b);
                if form == 47 {
                    self.a
                        .vector(Vector::XOR, X0, X0, constant(Constant::Signs));
                }
                // In the non-Java mode, a result that was too small before it was
                // rounded is zero. If it is the smallest normalized number now,
                // only the interpreter can tell.
                self.a.vector_shift(Vector::LEFT32, X2, X0, 1);
                self.a
                    .vector(Vector::EQUAL32, X2, X2, constant(Constant::LeastDoubled));
                self.float_result(i, Some(X2));
                return Flow::Next;
            }
            _ => return self.plain(i),
        }
        self.a.store_vector(vr(i.rd()), X0);
        Flow::Next
    }

    fn vector_pack(&mut self, i: Instruction) {
        use Constant::*;
        let operation = i.0 & 0x7ff;
        let words = operation & 64 != 0;
        let (kept, min, max) = if words {
            (LowHalves32, Vector::MIN_S32, Vector::MAX_S32)
        } else {
            (LowHalves16, Vector::MIN_S16, Vector::MAX_S16)
        };
        let pack = match operation {
            398 => Vector::PACK_S16,
            462 => Vector::PACK_S32,
            _ if words => Vector::PACK_U32,
            _ => Vector::PACK_U16,
        };
        self.a.load_vector(X0, vr(i.rb()));
        self.a.load_vector(X1, vr(i.ra()));
        // vpkuhum, vpkuwum
        if operation < 128 {
            for x in [X0, X1] {
                self.a.vector(Vector::AND, x, x, constant(kept));
            }
            self.a.vector(pack, X0, X0, X1);
            return;
        }
        // The limits, and how to apply the upper one
        let (min, high, low) = match operation {
            // vpkuhus, vpkuwus
            142 => (Vector::MIN_U16, kept, None),
            206 => (Vector::MIN_U32, kept, None),
            // vpkshus, vpkswus
            270 | 334 => (min, kept, Some(Zero)),
            // vpkshss, vpkswss
            398 => (min, Max8, Some(Min8)),
            _ => (min, Max16, Some(Min16)),
        };
        self.pack_limited(min, high, low.map(|low| (max, low)), pack);
    }

    /// Limits the elements of X0 and X1, notes whether that changed them, and
    /// packs them into the lower and upper half of X0.
    fn pack_limited(
        &mut self,
        min: Vector,
        high: Constant,
        low: Option<(Vector, Constant)>,
        pack: Vector,
    ) {
        for (limited, x) in [(X2, X0), (X3, X1)] {
            self.a.vector(min, limited, x, constant(high));
            if let Some((max, low)) = low {
                self.a.vector(max, limited, limited, constant(low));
            }
            self.a.vector(Vector::XOR, x, x, limited);
        }
        self.a.vector(Vector::OR, X1, X1, X0);
        self.note_saturation(X1);
        self.a.vector(pack, X0, X2, X3);
    }

    fn vector_compare(&mut self, i: Instruction) -> Flow {
        let (a, b) = (vr(i.ra()), vr(i.rb()));
        match i.0 & 0x3ff {
            // vcmpequb, vcmpgtsb and larger ones
            operation @ (6 | 70 | 134 | 774 | 838 | 902) => {
                let op = match operation {
                    6 => Vector::EQUAL8,
                    70 => Vector::EQUAL16,
                    134 => Vector::EQUAL32,
                    774 => Vector::GREATER8,
                    838 => Vector::GREATER16,
                    _ => Vector::GREATER32,
                };
                self.a.load_vector(X0, a);
                self.a.vector(op, X0, X0, b);
            }
            // vcmpgtub, vcmpgtuh, vcmpgtuw: a is not the smaller one.
            operation @ (518 | 582 | 646) => {
                let (min, equal) = match operation {
                    518 => (Vector::MIN_U8, Vector::EQUAL8),
                    582 => (Vector::MIN_U16, Vector::EQUAL16),
                    _ => (Vector::MIN_U32, Vector::EQUAL32),
                };
                self.a.load_vector(X1, a);
                self.a.vector(min, X0, X1, b);
                self.a.vector(equal, X0, X0, X1);
                self.a.vector(Vector::XOR, X0, X0, self.ones());
            }
            // vcmpeqfp, vcmpgefp, vcmpgtfp
            operation @ (198 | 454 | 710) => {
                self.use_float_mode(FloatMode::Vector);
                self.a.load_vector(X0, a);
                self.a.vector(Vector::COMPARE_FLOAT, X0, X0, b);
                self.a.immediate(match operation {
                    198 => 0,
                    454 => 13,
                    _ => 14,
                });
            }
            _ => return self.plain(i),
        }
        self.a.store_vector(vr(i.rd()), X0);
        if i.0 & 0x400 != 0 {
            // cr6: all, 0, none, 0
            self.a.signs8(Rax, X0);
            self.a.alu_imm(Alu::Cmp, Rax, 0xffff);
            self.a.set(Cond::Equal, Rcx);
            self.a.test(Rax, Rax);
            self.a.set(Cond::Equal, Rdx);
            self.a.movzx8(Rcx, Rcx.into());
            self.a.movzx8(Rdx, Rdx.into());
            self.a.shift(Shift::Shl, Rcx, 2);
            self.a.alu(Alu::Or, Rcx, Rdx);
            self.a.shift(Shift::Shl, Rcx, 1);
            self.a.store8(cr_field(6), Rcx);
        }
        Flow::Next
    }

    /// Stores the result X0 unless an element is a NaN or `doubtful` has
    /// elements with ones. Elements that are denormalized become zero if
    /// VSCR[NJ] is set.
    fn float_result(&mut self, i: Instruction, doubtful: Option<Xmm>) {
        self.a.vector(Vector::COMPARE_FLOAT, X1, X0, X0);
        self.a.immediate(3);
        if let Some(doubtful) = doubtful {
            self.a.vector(Vector::OR, X1, X1, doubtful);
        }
        self.a.signs32(Rax, X1);
        self.a.test(Rax, Rax);
        let nan = self.a.jump_if(Cond::NotEqual);
        self.a
            .vector(Vector::AND, X1, X0, constant(Constant::Exponents));
        self.a
            .vector(Vector::EQUAL32, X1, X1, constant(Constant::Flushed));
        self.a.vector_shift(Vector::RIGHT32, X1, X1, 1);
        self.a.vector(Vector::AND_NOT, X0, X1, X0);
        self.a.store_vector(vr(i.rd()), X0);
        self.otherwise_interpret(vec![nan], i);
    }

    /// Floating-point instructions with one or two operands
    fn vector_float(&mut self, i: Instruction) -> Flow {
        let operation = i.0 & 0x7ff;
        let (a, b) = (vr(i.ra()), vr(i.rb()));
        match operation {
            10 | 74 | 1034 | 1098 | 266 | 330 | 522 | 586 | 650 | 714 | 778 | 842 | 906 | 970 => {}
            _ => return self.plain(i),
        }
        self.use_float_mode(FloatMode::Vector);
        match operation {
            // vaddfp, vsubfp
            10 | 74 => {
                let op = if operation == 10 {
                    Vector::ADD_FLOAT
                } else {
                    Vector::SUBTRACT_FLOAT
                };
                self.a.load_vector(X0, a);
                self.a.vector(op, X0, X0, b);
            }
            // vmaxfp, vminfp: for equal operands, the host returns the second.
            // They only differ in the signs of zeros.
            1034 | 1098 => {
                let (op, combine) = if operation == 1034 {
                    (Vector::MAX_FLOAT, Vector::AND)
                } else {
                    (Vector::MIN_FLOAT, Vector::OR)
                };
                self.a.load_vector(X0, a);
                self.a.load_vector(X1, b);
                // All ones if one of them is a NaN, which then is the result
                self.a.vector(Vector::COMPARE_FLOAT, X3, X0, X1);
                self.a.immediate(3);
                self.a.vector(op, X2, X0, X1);
                self.a.vector(op, X0, X1, X0);
                self.a.vector(combine, X0, X0, X2);
                self.a.vector(Vector::OR, X0, X0, X3);
            }
            // vrefp, vrsqrtefp: rounded from the result in double precision
            266 | 330 => {
                self.a.widen_float(X0, b);
                if operation == 330 {
                    self.a.square_root_double(X0, X0);
                }
                self.a.broadcast_double(X1, constant(Constant::OneDouble));
                self.a.divide_double(X0, X1, X0);
                self.a.narrow_double(X0, X0);
                self.a.zero_upper();
            }
            // vrfin, vrfiz, vrfip, vrfim
            522 | 586 | 650 | 714 => {
                self.a.vector_unary(Vector::ROUND_FLOAT, X0, b);
                // 8 is for not reporting inexact results.
                self.a.immediate(match operation {
                    522 => 8,
                    586 => 11,
                    650 => 10,
                    _ => 9,
                });
                self.a.store_vector(vr(i.rd()), X0);
                return Flow::Next;
            }
            // vcfux, vcfsx
            778 | 842 => {
                if operation == 842 {
                    self.a.vector_unary(Vector::INTEGER_TO_FLOAT, X0, b);
                } else {
                    // Both halves are exact; only their sum is rounded.
                    self.a.load_vector(X1, b);
                    self.a
                        .vector(Vector::AND, X0, X1, constant(Constant::LowHalves32));
                    self.a.vector_shift(Vector::RIGHT32, X1, X1, 16);
                    self.a.vector_unary(Vector::INTEGER_TO_FLOAT, X0, X0);
                    self.a.vector_unary(Vector::INTEGER_TO_FLOAT, X1, X1);
                    self.power_of_2(X2, 16);
                    self.a.vector(Vector::MULTIPLY_FLOAT, X1, X1, X2);
                    self.a.vector(Vector::ADD_FLOAT, X0, X0, X1);
                }
                if i.ra() != 0 {
                    self.power_of_2(X1, -(i.ra() as i32));
                    self.a.vector(Vector::MULTIPLY_FLOAT, X0, X0, X1);
                }
                self.a.store_vector(vr(i.rd()), X0);
                return Flow::Next;
            }
            // vctuxs, vctsxs
            _ => {
                self.a.load_vector(X0, b);
                if i.ra() != 0 {
                    self.power_of_2(X1, i.ra() as i32);
                    self.a.vector(Vector::MULTIPLY_FLOAT, X0, X0, X1);
                }
                self.a.vector_unary(Vector::FLOAT_TO_INTEGER, X0, X0);
                // What does not fit becomes 0x8000_0000.
                if operation == 906 {
                    self.a.signs32(Rax, X0);
                } else {
                    self.a
                        .vector(Vector::EQUAL32, X1, X0, constant(Constant::Signs));
                    self.a.signs32(Rax, X1);
                }
                self.a.test(Rax, Rax);
                let too_large = self.a.jump_if(Cond::NotEqual);
                self.a.store_vector(vr(i.rd()), X0);
                self.otherwise_interpret(vec![too_large], i);
                return Flow::Next;
            }
        }
        self.float_result(i, None);
        Flow::Next
    }

    /// All elements = 2 to the power of `exponent`
    fn power_of_2(&mut self, x: Xmm, exponent: i32) {
        self.a.mov_imm(Rax, ((127 + exponent) as u32) << 23);
        self.a.mov64_to_vector(x, Rax);
        self.a.vector_unary(Vector::BROADCAST32, x, x);
    }

    /// The vector instructions with opcode 31, except hints
    pub(super) fn vector_memory(&mut self, i: Instruction) -> Flow {
        debug_assert!(self.mode.has(msr::VEC));
        self.indexed_address(i);
        let d = vr(i.rd());
        match i.extended_opcode() {
            // lvsl, lvsr
            6 | 38 => {
                self.a.alu_imm(Alu::And, Rax, 15);
                self.a.mov64_to_vector(X0, Rax);
                self.a.vector_unary(Vector::BROADCAST8, X0, X0);
                self.a.load_vector(X1, constant(Constant::Descending));
                if i.extended_opcode() == 6 {
                    self.a.vector(Vector::ADD8, X0, X1, X0);
                } else {
                    self.a.vector(Vector::SUB8, X0, X1, X0);
                    self.a
                        .vector(Vector::ADD8, X0, X0, constant(Constant::Sixteen));
                }
                self.a.store_vector(d, X0);
            }
            // lvx, lvxl, stvx, stvxl
            operation @ (103 | 359 | 231 | 487) => {
                let store = matches!(operation, 231 | 487);
                self.a.alu_imm(Alu::And, Rax, !15);
                let (missing, memory) = if self.stubs.has_whole_tables {
                    // It never spans two pages.
                    let part = if store { whole::STORE } else { whole::LOAD };
                    self.whole_table_memory(1, part)
                } else {
                    self.host_memory(16, store)
                };
                if store {
                    self.a.load_vector(X0, d);
                } else {
                    self.a.load_vector(X0, memory);
                }
                self.a
                    .vector(Vector::SHUFFLE8, X0, X0, constant(Constant::Reversed));
                self.a.store_vector(if store { memory } else { d }, X0);
                self.otherwise_call(context::MEMORY_HELPER, missing, i);
            }
            // lvebx, lvehx, lvewx, stvebx, stvehx, stvewx
            operation => {
                let bytes = 1 << (operation >> 5 & 3);
                let store = operation & 128 != 0;
                self.a.alu_imm(Alu::And, Rax, !(bytes - 1));
                let (missing, memory) = self.host_memory(bytes, store);
                // The element's place in the register
                self.a.mov(R8, Rax);
                self.a.alu_imm(Alu::And, R8, 15);
                self.a.unary(crate::asm::Unary::Not, R8);
                self.a.movsxd(R8, R8);
                self.a.lea(R8, Operand::Indexed(Rbx, R8));
                let place = offset_of!(Cpu, vr) + 16 * i.rd() + 17 - bytes as usize;
                let place = Operand::Mem(R8, place as i32);
                let (from, to) = if store {
                    (place, memory)
                } else {
                    (memory, place)
                };
                if bytes == 1 {
                    self.a.movzx8(Rdx, from);
                    self.a.store8(to, Rdx);
                } else {
                    self.a.load_reversed(8 * bytes, Rdx, from);
                    if bytes == 2 {
                        self.a.store16(to, Rdx);
                    } else {
                        self.a.store(to, Rdx);
                    }
                }
                self.otherwise_call(context::MEMORY_HELPER, missing, i);
            }
        }
        Flow::Next
    }
}

fn constant(constant: Constant) -> Operand {
    super::context_field(constant.offset())
}

/// Bytes of a vector register from `offset` on, counted from the last
fn vr_part(n: usize, offset: usize) -> Operand {
    cpu_field(offset_of!(Cpu, vr) + 16 * n + offset)
}

fn simple(operation: u32) -> Option<Vector> {
    Some(match operation {
        0 => Vector::ADD8,
        64 => Vector::ADD16,
        128 => Vector::ADD32,
        1024 => Vector::SUB8,
        1088 => Vector::SUB16,
        1152 => Vector::SUB32,
        2 => Vector::MAX_U8,
        66 => Vector::MAX_U16,
        130 => Vector::MAX_U32,
        258 => Vector::MAX_S8,
        322 => Vector::MAX_S16,
        386 => Vector::MAX_S32,
        514 => Vector::MIN_U8,
        578 => Vector::MIN_U16,
        642 => Vector::MIN_U32,
        770 => Vector::MIN_S8,
        834 => Vector::MIN_S16,
        898 => Vector::MIN_S32,
        1026 => Vector::AVERAGE8,
        1090 => Vector::AVERAGE16,
        1028 => Vector::AND,
        1156 => Vector::OR,
        1220 => Vector::XOR,
        _ => return None,
    })
}

fn saturating(operation: u32) -> Option<(Vector, Vector)> {
    Some(match operation {
        512 => (Vector::ADD_LIMITED_U8, Vector::ADD8),
        576 => (Vector::ADD_LIMITED_U16, Vector::ADD16),
        768 => (Vector::ADD_LIMITED_S8, Vector::ADD8),
        832 => (Vector::ADD_LIMITED_S16, Vector::ADD16),
        1536 => (Vector::SUB_LIMITED_U8, Vector::SUB8),
        1600 => (Vector::SUB_LIMITED_U16, Vector::SUB16),
        1792 => (Vector::SUB_LIMITED_S8, Vector::SUB8),
        1856 => (Vector::SUB_LIMITED_S16, Vector::SUB16),
        _ => return None,
    })
}
