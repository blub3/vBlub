//! A small assembler for the x86-64 instructions that the translator uses
//! ("Intel 64 and IA-32 Architectures Software Developer's Manual", volume 2).

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Reg {
    Rax,
    Rcx,
    Rdx,
    Rbx,
    Rsp,
    Rbp,
    Rsi,
    Rdi,
    R8,
    R9,
    #[cfg_attr(not(test), expect(dead_code))]
    R10,
    #[expect(dead_code)]
    R11,
    R12,
    R13,
    R14,
    R15,
}

/// A register or a place in memory
#[derive(Clone, Copy, Debug)]
pub enum Operand {
    Reg(Reg),
    /// Base and displacement
    Mem(Reg, i32),
    /// Base plus index
    Indexed(Reg, Reg),
    /// Base, plus index times 2 to this power, plus displacement
    Scaled(Reg, Reg, u8, i32),
}

impl From<Reg> for Operand {
    fn from(register: Reg) -> Self {
        Self::Reg(register)
    }
}

/// A vector register, or its lower half for one number
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Xmm(Reg);

pub const X0: Xmm = Xmm(Reg::Rax);
pub const X1: Xmm = Xmm(Reg::Rcx);
pub const X2: Xmm = Xmm(Reg::Rdx);
pub const X3: Xmm = Xmm(Reg::Rbx);
pub const X4: Xmm = Xmm(Reg::Rsp);
pub const X5: Xmm = Xmm(Reg::Rbp);

impl From<Xmm> for Operand {
    fn from(register: Xmm) -> Self {
        // The encoding tells them apart by the instruction.
        Self::Reg(register.0)
    }
}

/// Vector instructions for elements of the size in bits at the end of the name:
/// prefix, map and opcode as for [`Assembler::vex`], and for shifts by a
/// constant the number that extends the opcode
#[derive(Clone, Copy)]
pub struct Vector(u8, u8, u8, u8);

impl Vector {
    pub const ADD8: Self = Self(1, 1, 0xfc, 0);
    pub const ADD16: Self = Self(1, 1, 0xfd, 0);
    pub const ADD32: Self = Self(1, 1, 0xfe, 0);
    pub const SUB8: Self = Self(1, 1, 0xf8, 0);
    pub const SUB16: Self = Self(1, 1, 0xf9, 0);
    pub const SUB32: Self = Self(1, 1, 0xfa, 0);
    pub const ADD_LIMITED_U8: Self = Self(1, 1, 0xdc, 0);
    pub const ADD_LIMITED_U16: Self = Self(1, 1, 0xdd, 0);
    pub const ADD_LIMITED_S8: Self = Self(1, 1, 0xec, 0);
    pub const ADD_LIMITED_S16: Self = Self(1, 1, 0xed, 0);
    pub const SUB_LIMITED_U8: Self = Self(1, 1, 0xd8, 0);
    pub const SUB_LIMITED_U16: Self = Self(1, 1, 0xd9, 0);
    pub const SUB_LIMITED_S8: Self = Self(1, 1, 0xe8, 0);
    pub const SUB_LIMITED_S16: Self = Self(1, 1, 0xe9, 0);
    pub const MAX_U8: Self = Self(1, 1, 0xde, 0);
    pub const MAX_U16: Self = Self(1, 2, 0x3e, 0);
    pub const MAX_U32: Self = Self(1, 2, 0x3f, 0);
    pub const MAX_S8: Self = Self(1, 2, 0x3c, 0);
    pub const MAX_S16: Self = Self(1, 1, 0xee, 0);
    pub const MAX_S32: Self = Self(1, 2, 0x3d, 0);
    pub const MIN_U8: Self = Self(1, 1, 0xda, 0);
    pub const MIN_U16: Self = Self(1, 2, 0x3a, 0);
    pub const MIN_U32: Self = Self(1, 2, 0x3b, 0);
    pub const MIN_S8: Self = Self(1, 2, 0x38, 0);
    pub const MIN_S16: Self = Self(1, 1, 0xea, 0);
    pub const MIN_S32: Self = Self(1, 2, 0x39, 0);
    pub const AVERAGE8: Self = Self(1, 1, 0xe0, 0);
    pub const AVERAGE16: Self = Self(1, 1, 0xe3, 0);
    pub const ABS32: Self = Self(1, 2, 0x1e, 0);
    pub const EQUAL8: Self = Self(1, 1, 0x74, 0);
    pub const EQUAL16: Self = Self(1, 1, 0x75, 0);
    pub const EQUAL32: Self = Self(1, 1, 0x76, 0);
    pub const GREATER8: Self = Self(1, 1, 0x64, 0);
    pub const GREATER16: Self = Self(1, 1, 0x65, 0);
    pub const GREATER32: Self = Self(1, 1, 0x66, 0);
    pub const AND: Self = Self(1, 1, 0xdb, 0);
    pub const AND_NOT: Self = Self(1, 1, 0xdf, 0);
    pub const OR: Self = Self(1, 1, 0xeb, 0);
    pub const XOR: Self = Self(1, 1, 0xef, 0);
    pub const SHIFT_LEFT32: Self = Self(1, 2, 0x47, 0);
    pub const SHIFT_RIGHT32: Self = Self(1, 2, 0x45, 0);
    pub const SHIFT_ALGEBRAIC32: Self = Self(1, 2, 0x46, 0);
    pub const MULTIPLY16: Self = Self(1, 1, 0xd5, 0);
    pub const MULTIPLY32: Self = Self(1, 2, 0x40, 0);
    pub const MULTIPLY_AND_ADD16: Self = Self(1, 1, 0xf5, 0);
    pub const INTERLEAVE_LOW8: Self = Self(1, 1, 0x60, 0);
    pub const INTERLEAVE_LOW16: Self = Self(1, 1, 0x61, 0);
    pub const INTERLEAVE_LOW32: Self = Self(1, 1, 0x62, 0);
    pub const INTERLEAVE_HIGH8: Self = Self(1, 1, 0x68, 0);
    pub const INTERLEAVE_HIGH16: Self = Self(1, 1, 0x69, 0);
    pub const INTERLEAVE_HIGH32: Self = Self(1, 1, 0x6a, 0);
    pub const PACK_S16: Self = Self(1, 1, 0x63, 0);
    pub const PACK_S32: Self = Self(1, 1, 0x6b, 0);
    pub const PACK_U16: Self = Self(1, 1, 0x67, 0);
    pub const PACK_U32: Self = Self(1, 2, 0x2b, 0);
    pub const BROADCAST8: Self = Self(1, 2, 0x78, 0);
    pub const BROADCAST16: Self = Self(1, 2, 0x79, 0);
    pub const BROADCAST32: Self = Self(1, 2, 0x58, 0);
    pub const BROADCAST64: Self = Self(1, 2, 0x59, 0);
    pub const EXTEND_S8: Self = Self(1, 2, 0x20, 0);
    pub const EXTEND_S16: Self = Self(1, 2, 0x23, 0);
    pub const SHUFFLE8: Self = Self(1, 2, 0x00, 0);
    pub const ALIGN: Self = Self(1, 3, 0x0f, 0);
    pub const TEST: Self = Self(1, 2, 0x17, 0);
    pub const LEFT16: Self = Self(1, 1, 0x71, 6);
    pub const RIGHT16: Self = Self(1, 1, 0x71, 2);
    pub const ALGEBRAIC16: Self = Self(1, 1, 0x71, 4);
    pub const LEFT32: Self = Self(1, 1, 0x72, 6);
    pub const RIGHT32: Self = Self(1, 1, 0x72, 2);
    pub const ALGEBRAIC32: Self = Self(1, 1, 0x72, 4);
    /// Shift 64-bit elements by the number in the lower half of the second operand
    pub const SHIFT_LEFT64: Self = Self(1, 1, 0xf3, 0);
    pub const SHIFT_RIGHT64: Self = Self(1, 1, 0xd3, 0);
    /// Shift the whole register by a constant number of bytes
    pub const LEFT_BYTES: Self = Self(1, 1, 0x73, 7);
    pub const RIGHT_BYTES: Self = Self(1, 1, 0x73, 3);
    pub const ADD_FLOAT: Self = Self(0, 1, 0x58, 0);
    pub const SUBTRACT_FLOAT: Self = Self(0, 1, 0x5c, 0);
    pub const MULTIPLY_FLOAT: Self = Self(0, 1, 0x59, 0);
    pub const MAX_FLOAT: Self = Self(0, 1, 0x5f, 0);
    pub const MIN_FLOAT: Self = Self(0, 1, 0x5d, 0);
    pub const COMPARE_FLOAT: Self = Self(0, 1, 0xc2, 0);
    pub const ROUND_FLOAT: Self = Self(1, 3, 0x08, 0);
    pub const INTEGER_TO_FLOAT: Self = Self(0, 1, 0x5b, 0);
    pub const FLOAT_TO_INTEGER: Self = Self(2, 1, 0x5b, 0);
    // For one number in double precision, except for `WIDEN_ONE`
    pub const ADD_ONE: Self = Self(3, 1, 0x58, 0);
    pub const SUBTRACT_ONE: Self = Self(3, 1, 0x5c, 0);
    pub const MULTIPLY_ONE: Self = Self(3, 1, 0x59, 0);
    pub const DIVIDE_ONE: Self = Self(3, 1, 0x5e, 0);
    /// To and from single precision
    pub const NARROW_ONE: Self = Self(3, 1, 0x5a, 0);
    pub const WIDEN_ONE: Self = Self(2, 1, 0x5a, 0);
    pub const MULTIPLY_ADD32: Self = Self(1, 2, 0xa8, 0);
    pub const MULTIPLY_SUBTRACT32: Self = Self(1, 2, 0xaa, 0);
}

/// Changes of a single bit, by their number in the opcode
#[derive(Clone, Copy, Debug)]
pub enum BitChange {
    Set = 5,
    Clear = 6,
    Invert = 7,
}

/// Two-operand instructions, by their number in the opcode
#[derive(Clone, Copy, Debug)]
pub enum Alu {
    Add = 0,
    Or = 1,
    Adc = 2,
    Sbb = 3,
    And = 4,
    Sub = 5,
    Xor = 6,
    Cmp = 7,
}

/// One-operand instructions with opcode F7, by their number there
#[derive(Clone, Copy, Debug)]
pub enum Unary {
    Not = 2,
    Neg = 3,
    /// edx:eax = eax * operand
    Mul = 4,
    Imul = 5,
    Div = 6,
    Idiv = 7,
}

#[derive(Clone, Copy, Debug)]
pub enum Shift {
    Rol = 0,
    Shl = 4,
    Shr = 5,
    Sar = 7,
}

/// Conditions of jumps and `setcc`
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Cond {
    Overflow = 0,
    NoOverflow = 1,
    Below = 2,
    NotBelow = 3,
    Equal = 4,
    NotEqual = 5,
    BelowOrEqual = 6,
    Above = 7,
    Parity = 10,
    NoParity = 11,
    Less = 12,
    NotLess = 13,
    NotGreater = 14,
    Greater = 15,
}

impl Cond {
    pub const CARRY: Self = Self::Below;
    pub const NO_CARRY: Self = Self::NotBelow;

    /// The condition that is true whenever this one is not
    pub fn opposite(self) -> Self {
        match self {
            Self::Overflow => Self::NoOverflow,
            Self::NoOverflow => Self::Overflow,
            Self::Below => Self::NotBelow,
            Self::NotBelow => Self::Below,
            Self::Equal => Self::NotEqual,
            Self::NotEqual => Self::Equal,
            Self::BelowOrEqual => Self::Above,
            Self::Above => Self::BelowOrEqual,
            Self::Parity => Self::NoParity,
            Self::NoParity => Self::Parity,
            Self::Less => Self::NotLess,
            Self::NotLess => Self::Less,
            Self::NotGreater => Self::Greater,
            Self::Greater => Self::NotGreater,
        }
    }
}

/// A jump whose target is not known yet
#[must_use]
pub struct Jump(usize);

/// Code that will stand at a known place.
#[derive(Default)]
pub struct Assembler {
    /// Where the code will start, counted like all positions from the start of
    /// the code buffer
    start: usize,
    pub code: Vec<u8>,
}

impl Assembler {
    pub fn new(start: usize) -> Self {
        Self {
            start,
            code: Vec::with_capacity(2048),
        }
    }

    pub fn position(&self) -> usize {
        self.start + self.code.len()
    }

    /// The general form: optional prefix, REX, opcode, operands.
    fn emit(&mut self, prefix: u8, wide: bool, opcode: &[u8], reg: u8, operand: Operand) {
        if prefix != 0 {
            self.code.push(prefix);
        }
        let (base, index) = match operand {
            Operand::Reg(base) | Operand::Mem(base, _) => (base as u8, 0),
            Operand::Indexed(base, index) | Operand::Scaled(base, index, ..) => {
                (base as u8, index as u8)
            }
        };
        let rex = u8::from(wide) << 3 | (reg >> 3) << 2 | (index >> 3) << 1 | base >> 3;
        if rex != 0 {
            self.code.push(0x40 | rex);
        }
        self.code.extend_from_slice(opcode);
        self.operand(reg, operand);
    }

    /// The bytes that name a register and an operand
    fn operand(&mut self, reg: u8, operand: Operand) {
        let (base, index) = match operand {
            Operand::Reg(base) | Operand::Mem(base, _) => (base as u8, 0),
            Operand::Indexed(base, index) | Operand::Scaled(base, index, ..) => {
                (base as u8, index as u8)
            }
        };
        let reg = (reg & 7) << 3;
        match operand {
            Operand::Reg(_) => self.code.push(0xc0 | reg | base & 7),
            Operand::Mem(_, displacement) => {
                let short = i8::try_from(displacement);
                let mode = if short.is_ok() { 0x40 } else { 0x80 };
                self.code.push(mode | reg | base & 7);
                if base & 7 == 4 {
                    self.code.push(0x24);
                }
                match short {
                    Ok(short) => self.code.push(short as u8),
                    Err(_) => self.code.extend(displacement.to_le_bytes()),
                }
            }
            Operand::Indexed(..) => {
                debug_assert!(index != 4, "rsp cannot be an index");
                self.code
                    .extend([0x44 | reg, (index & 7) << 3 | base & 7, 0]);
            }
            Operand::Scaled(_, _, scale, displacement) => {
                debug_assert!(index != 4 && scale < 4, "no such address");
                self.code
                    .extend([0x84 | reg, scale << 6 | (index & 7) << 3 | base & 7]);
                self.code.extend(displacement.to_le_bytes());
            }
        }
    }

    /// The form with a VEX prefix and three operands. `map` is 1 for opcodes
    /// after 0F, 2 for 0F 38 and 3 for 0F 3A; `prefix` is 1 for 66, 2 for F3 and
    /// 3 for F2.
    fn vex(
        &mut self,
        (prefix, map, opcode): (u8, u8, u8),
        wide: bool,
        long: bool,
        reg: u8,
        second: u8,
        operand: Operand,
    ) {
        let (base, index) = match operand {
            Operand::Reg(base) | Operand::Mem(base, _) => (base as u8, 0),
            Operand::Indexed(base, index) | Operand::Scaled(base, index, ..) => {
                (base as u8, index as u8)
            }
        };
        let high = (reg >> 3) << 7 | (index >> 3) << 6 | (base >> 3) << 5;
        self.code.extend([
            0xc4,
            high ^ 0xe0 | map,
            u8::from(wide) << 7 | (second ^ 15) << 3 | u8::from(long) << 2 | prefix,
            opcode,
        ]);
        self.operand(reg, operand);
    }

    /// `target = first op second`
    pub fn vector(&mut self, op: Vector, target: Xmm, first: Xmm, second: impl Into<Operand>) {
        let (target, first) = (target.0 as u8, first.0 as u8);
        self.vex(
            (op.0, op.1, op.2),
            false,
            false,
            target,
            first,
            second.into(),
        );
    }

    pub fn vector_unary(&mut self, op: Vector, target: Xmm, source: impl Into<Operand>) {
        self.vector(op, target, X0, source);
    }

    /// Shifts by a constant.
    pub fn vector_shift(&mut self, op: Vector, target: Xmm, source: Xmm, count: u8) {
        let target = target.0 as u8;
        self.vex(
            (op.0, op.1, op.2),
            false,
            false,
            op.3,
            target,
            source.into(),
        );
        self.immediate(count);
    }

    /// The last byte of some vector instructions
    pub fn immediate(&mut self, value: u8) {
        self.code.push(value);
    }

    pub fn load_vector(&mut self, target: Xmm, source: Operand) {
        self.vex((2, 1, 0x6f), false, false, target.0 as u8, 0, source);
    }

    pub fn store_vector(&mut self, target: Operand, source: Xmm) {
        self.vex((2, 1, 0x7f), false, false, source.0 as u8, 0, target);
    }

    /// Clears the upper half.
    pub fn mov64_to_vector(&mut self, target: Xmm, source: Reg) {
        self.vex((1, 1, 0x6e), true, false, target.0 as u8, 0, source.into());
    }

    /// The highest bits of all bytes
    pub fn signs8(&mut self, target: Reg, source: Xmm) {
        self.vex((1, 1, 0xd7), false, false, target as u8, 0, source.into());
    }

    pub fn signs32(&mut self, target: Reg, source: Xmm) {
        self.vex((0, 1, 0x50), false, false, target as u8, 0, source.into());
    }

    /// Bytes from `other` where the highest bit of `mask` is one, else from
    /// `first`
    pub fn blend(&mut self, target: Xmm, first: Xmm, other: Xmm, mask: Xmm) {
        let (target, first) = (target.0 as u8, first.0 as u8);
        self.vex((1, 3, 0x4c), false, false, target, first, other.into());
        self.immediate((mask.0 as u8) << 4);
    }

    // Four numbers in double precision, for which registers have twice the size

    pub fn widen_float(&mut self, target: Xmm, source: Operand) {
        self.vex((0, 1, 0x5a), false, true, target.0 as u8, 0, source);
    }

    pub fn narrow_double(&mut self, target: Xmm, source: Xmm) {
        self.vex((1, 1, 0x5a), false, true, target.0 as u8, 0, source.into());
    }

    pub fn square_root_double(&mut self, target: Xmm, source: Xmm) {
        self.vex((1, 1, 0x51), false, true, target.0 as u8, 0, source.into());
    }

    pub fn divide_double(&mut self, target: Xmm, first: Xmm, second: Xmm) {
        let (target, first) = (target.0 as u8, first.0 as u8);
        self.vex((1, 1, 0x5e), false, true, target, first, second.into());
    }

    pub fn broadcast_double(&mut self, target: Xmm, source: Operand) {
        self.vex((1, 2, 0x19), false, true, target.0 as u8, 0, source);
    }

    /// Needed after using the larger registers, for the speed of other code
    pub fn zero_upper(&mut self) {
        self.code.extend([0xc5, 0xf8, 0x77]);
    }

    // One number in double precision

    pub fn load_one(&mut self, target: Xmm, source: Operand) {
        self.vex((3, 1, 0x10), false, false, target.0 as u8, 0, source);
    }

    pub fn store_one(&mut self, target: Operand, source: Xmm) {
        self.vex((3, 1, 0x11), false, false, source.0 as u8, 0, target);
    }

    pub fn mov64_from_vector(&mut self, target: Reg, source: Xmm) {
        self.vex((1, 1, 0x7e), true, false, source.0 as u8, 0, target.into());
    }

    /// `target = target * factor + addend`, or minus, rounded once
    pub fn multiply_add_one(&mut self, subtract: bool, target: Xmm, factor: Xmm, addend: Xmm) {
        let opcode = if subtract { 0xab } else { 0xa9 };
        let (target, factor) = (target.0 as u8, factor.0 as u8);
        self.vex((1, 2, opcode), true, false, target, factor, addend.into());
    }

    /// Sets the flags like comparing integers without sign, and `Parity` for
    /// NaNs.
    pub fn compare_one(&mut self, a: Xmm, b: Xmm) {
        self.vex((1, 1, 0x2e), false, false, a.0 as u8, 0, b.into());
    }

    pub fn truncate_one(&mut self, target: Reg, source: Xmm) {
        self.vex((3, 1, 0x2c), false, false, target as u8, 0, source.into());
    }

    pub fn integer_to_one(&mut self, target: Xmm, source: Reg) {
        let target = target.0 as u8;
        self.vex((3, 1, 0x2a), false, false, target, target, source.into());
    }

    pub fn store_mxcsr(&mut self, target: Operand) {
        self.emit(0, false, &[0x0f, 0xae], 3, target);
    }

    /// Changes the sign of a number in double precision.
    pub fn change_bit63(&mut self, change: BitChange, target: Reg) {
        self.emit(0, true, &[0x0f, 0xba], change as u8, target.into());
        self.immediate(63);
    }

    /// Moves if the condition is true.
    pub fn mov64_if(&mut self, condition: Cond, target: Reg, source: impl Into<Operand>) {
        let opcode = [0x0f, 0x40 | condition as u8];
        self.emit(0, true, &opcode, target as u8, source.into());
    }

    /// Stores a value that is extended with its sign.
    pub fn store_imm64(&mut self, target: Operand, value: i32) {
        self.emit(0, true, &[0xc7], 0, target);
        self.code.extend(value.to_le_bytes());
    }

    /// Sets how the host rounds and treats denormalized numbers.
    pub fn load_mxcsr(&mut self, source: Operand) {
        self.emit(0, false, &[0x0f, 0xae], 2, source);
    }

    /// Collects the bits of `source` where `mask` has ones.
    pub fn extract_bits(&mut self, target: Reg, source: Reg, mask: Reg) {
        let (target, source) = (target as u8, source as u8);
        self.vex((2, 2, 0xf5), true, false, target, source, mask.into());
    }

    /// Spreads the lowest bits of `source` to where `mask` has ones.
    pub fn deposit_bits(&mut self, target: Reg, source: Reg, mask: Reg) {
        let (target, source) = (target as u8, source as u8);
        self.vex((3, 2, 0xf5), true, false, target, source, mask.into());
    }

    pub fn alu(&mut self, op: Alu, target: Reg, source: impl Into<Operand>) {
        self.emit(
            0,
            false,
            &[(op as u8) << 3 | 3],
            target as u8,
            source.into(),
        );
    }

    pub fn alu64(&mut self, op: Alu, target: Reg, source: impl Into<Operand>) {
        self.emit(0, true, &[(op as u8) << 3 | 3], target as u8, source.into());
    }

    /// 32 bits, with any target
    pub fn alu_imm(&mut self, op: Alu, target: impl Into<Operand>, value: u32) {
        match i8::try_from(value as i32) {
            Ok(short) => {
                self.emit(0, false, &[0x83], op as u8, target.into());
                self.code.push(short as u8);
            }
            Err(_) => {
                self.emit(0, false, &[0x81], op as u8, target.into());
                self.code.extend(value.to_le_bytes());
            }
        }
    }

    /// `value` stands for 64 bits, with its sign in the upper ones.
    pub fn alu64_imm(&mut self, op: Alu, target: Reg, value: i8) {
        self.emit(0, true, &[0x83], op as u8, target.into());
        self.code.push(value as u8);
    }

    /// Changes or compares a byte in memory.
    pub fn alu8_imm(&mut self, op: Alu, target: Operand, value: u8) {
        self.emit(0, false, &[0x80], op as u8, target);
        self.code.push(value);
    }

    pub fn unary(&mut self, op: Unary, operand: impl Into<Operand>) {
        self.emit(0, false, &[0xf7], op as u8, operand.into());
    }

    /// Shifts by a constant below 32.
    pub fn shift(&mut self, op: Shift, target: Reg, count: u32) {
        if count != 0 {
            self.emit(0, false, &[0xc1], op as u8, target.into());
            self.code.push(count as u8);
        }
    }

    /// Shifts by `cl`.
    pub fn shift_cl(&mut self, op: Shift, wide: bool, target: Reg) {
        self.emit(0, wide, &[0xd3], op as u8, target.into());
    }

    pub fn mov(&mut self, target: Reg, source: impl Into<Operand>) {
        self.emit(0, false, &[0x8b], target as u8, source.into());
    }

    pub fn mov64(&mut self, target: Reg, source: impl Into<Operand>) {
        self.emit(0, true, &[0x8b], target as u8, source.into());
    }

    pub fn store(&mut self, target: Operand, source: Reg) {
        self.emit(0, false, &[0x89], source as u8, target);
    }

    pub fn store64(&mut self, target: Operand, source: Reg) {
        self.emit(0, true, &[0x89], source as u8, target);
    }

    pub fn store16(&mut self, target: Operand, source: Reg) {
        self.emit(0x66, false, &[0x89], source as u8, target);
    }

    /// `source` is one of the first four registers.
    pub fn store8(&mut self, target: Operand, source: Reg) {
        debug_assert!((source as u8) < 4);
        self.emit(0, false, &[0x88], source as u8, target);
    }

    pub fn mov_imm(&mut self, target: Reg, value: u32) {
        if target as u8 > 7 {
            self.code.push(0x41);
        }
        self.code.push(0xb8 | target as u8 & 7);
        self.code.extend(value.to_le_bytes());
    }

    pub fn mov_imm64(&mut self, target: Reg, value: u64) {
        let rex = 0x48 | target as u8 >> 3;
        self.code.extend([rex, 0xb8 | target as u8 & 7]);
        self.code.extend(value.to_le_bytes());
    }

    pub fn store_imm(&mut self, target: Operand, value: u32) {
        self.emit(0, false, &[0xc7], 0, target);
        self.code.extend(value.to_le_bytes());
    }

    /// Loads that extend to 32 bits
    pub fn movzx8(&mut self, target: Reg, source: Operand) {
        debug_assert!(!matches!(source, Operand::Reg(r) if r as u8 > 3));
        self.emit(0, false, &[0x0f, 0xb6], target as u8, source);
    }

    pub fn movzx16(&mut self, target: Reg, source: impl Into<Operand>) {
        self.emit(0, false, &[0x0f, 0xb7], target as u8, source.into());
    }

    pub fn movsx8(&mut self, target: Reg, source: Operand) {
        debug_assert!(!matches!(source, Operand::Reg(r) if r as u8 > 3));
        self.emit(0, false, &[0x0f, 0xbe], target as u8, source);
    }

    pub fn movsx16(&mut self, target: Reg, source: impl Into<Operand>) {
        self.emit(0, false, &[0x0f, 0xbf], target as u8, source.into());
    }

    /// Extends 32 bits to 64 with the sign.
    pub fn movsxd(&mut self, target: Reg, source: impl Into<Operand>) {
        self.emit(0, true, &[0x63], target as u8, source.into());
    }

    /// Loads or stores with the bytes in reverse order
    pub fn load_reversed(&mut self, bits: u32, target: Reg, source: Operand) {
        let prefix = if bits == 16 { 0x66 } else { 0 };
        self.emit(
            prefix,
            bits == 64,
            &[0x0f, 0x38, 0xf0],
            target as u8,
            source,
        );
    }

    pub fn store_reversed(&mut self, bits: u32, target: Operand, source: Reg) {
        let prefix = if bits == 16 { 0x66 } else { 0 };
        self.emit(
            prefix,
            bits == 64,
            &[0x0f, 0x38, 0xf1],
            source as u8,
            target,
        );
    }

    /// If memory holds eax, stores `new` there, in one atomic step, and sets the
    /// condition `Equal`. Otherwise changes eax.
    pub fn compare_exchange(&mut self, target: Operand, new: Reg) {
        self.emit(0xf0, false, &[0x0f, 0xb1], new as u8, target);
    }

    /// The same with 64 bits and rax
    pub fn compare_exchange64(&mut self, target: Operand, new: Reg) {
        self.code.push(0xf0);
        self.emit(0, true, &[0x0f, 0xb1], new as u8, target);
    }

    pub fn lea(&mut self, target: Reg, source: Operand) {
        self.emit(0, true, &[0x8d], target as u8, source);
    }

    /// `target = target * 2 + addend`, without changing flags
    pub fn double_and_add(&mut self, target: Reg, addend: Reg) {
        debug_assert!((target as u8) < 4 && (addend as u8) < 4);
        // lea target, [addend + target * 2 + 0]
        let sib = 0x40 | (target as u8) << 3 | addend as u8;
        self.code.extend([0x8d, 0x44 | (target as u8) << 3, sib, 0]);
    }

    /// Address of a position in the code
    pub fn lea_code(&mut self, target: Reg, position: usize) {
        debug_assert!((target as u8) < 8);
        self.code.extend([0x48, 0x8d, 5 | (target as u8) << 3]);
        self.distance_to(position);
    }

    pub fn imul(&mut self, target: Reg, source: impl Into<Operand>) {
        self.emit(0, false, &[0x0f, 0xaf], target as u8, source.into());
    }

    pub fn imul_imm(&mut self, target: Reg, source: impl Into<Operand>, value: u32) {
        self.emit(0, false, &[0x69], target as u8, source.into());
        self.code.extend(value.to_le_bytes());
    }

    pub fn count_leading_zeros(&mut self, target: Reg, source: impl Into<Operand>) {
        self.emit(0xf3, false, &[0x0f, 0xbd], target as u8, source.into());
    }

    pub fn test(&mut self, a: Reg, b: Reg) {
        self.emit(0, false, &[0x85], b as u8, a.into());
    }

    pub fn test_imm(&mut self, a: impl Into<Operand>, value: u32) {
        self.emit(0, false, &[0xf7], 0, a.into());
        self.code.extend(value.to_le_bytes());
    }

    pub fn test8_imm(&mut self, a: Operand, value: u8) {
        self.emit(0, false, &[0xf6], 0, a);
        self.code.push(value);
    }

    /// Sets a byte to 0 or 1.
    pub fn set(&mut self, condition: Cond, target: impl Into<Operand>) {
        let target = target.into();
        debug_assert!(!matches!(target, Operand::Reg(r) if r as u8 > 3));
        self.emit(0, false, &[0x0f, 0x90 | condition as u8], 0, target);
    }

    /// edx = the sign of eax, 32 times
    pub fn cdq(&mut self) {
        self.code.push(0x99);
    }

    pub fn mfence(&mut self) {
        self.code.extend([0x0f, 0xae, 0xf0]);
    }

    pub fn push(&mut self, register: Reg) {
        if register as u8 > 7 {
            self.code.push(0x41);
        }
        self.code.push(0x50 | register as u8 & 7);
    }

    pub fn pop(&mut self, register: Reg) {
        if register as u8 > 7 {
            self.code.push(0x41);
        }
        self.code.push(0x58 | register as u8 & 7);
    }

    pub fn ret(&mut self) {
        self.code.push(0xc3);
    }

    /// Moves the stack pointer.
    pub fn add_rsp(&mut self, value: i8) {
        self.code.extend([0x48, 0x83, 0xc4, value as u8]);
    }

    pub fn call_indirect(&mut self, target: Operand) {
        self.emit(0, false, &[0xff], 2, target);
    }

    pub fn jump_indirect(&mut self, target: impl Into<Operand>) {
        self.emit(0, false, &[0xff], 4, target.into());
    }

    fn distance_to(&mut self, position: usize) {
        let distance = position as i64 - (self.position() as i64 + 4);
        self.code.extend((distance as i32).to_le_bytes());
    }

    /// Jumps to a position that is known already.
    pub fn jump_to(&mut self, position: usize) {
        self.code.push(0xe9);
        self.distance_to(position);
    }

    pub fn jump_if_to(&mut self, condition: Cond, position: usize) {
        self.code.extend([0x0f, 0x80 | condition as u8]);
        self.distance_to(position);
    }

    pub fn jump(&mut self) -> Jump {
        self.jump_to(0);
        Jump(self.code.len())
    }

    pub fn jump_if(&mut self, condition: Cond) -> Jump {
        self.jump_if_to(condition, 0);
        Jump(self.code.len())
    }

    /// Whether a jump was written at or after a position.
    pub fn is_after(&self, jump: &Jump, position: usize) -> bool {
        self.start + jump.0 > position
    }

    /// Lets an earlier jump lead here.
    pub fn land(&mut self, jump: Jump) {
        let distance = (self.code.len() - jump.0) as i32;
        self.code[jump.0 - 4..jump.0].copy_from_slice(&distance.to_le_bytes());
    }

    // Floating point, with xmm0

    /// xmm0 = eax-like register
    pub fn movd_to_xmm0(&mut self, source: Reg) {
        self.emit(0x66, false, &[0x0f, 0x6e], 0, source.into());
    }

    /// Converts the single in xmm0 to a double.
    pub fn single_to_double(&mut self) {
        self.code.extend([0xf3, 0x0f, 0x5a, 0xc0]);
    }

    /// Compares the single in xmm0 with itself: `Parity` if it is a NaN.
    pub fn compare_single_with_itself(&mut self) {
        self.code.extend([0x0f, 0x2e, 0xc0]);
    }

    pub fn store_double(&mut self, target: Operand) {
        self.emit(0xf2, false, &[0x0f, 0x11], 0, target);
    }

    /// Shifts all 64 bits by a constant.
    pub fn shift64(&mut self, op: Shift, target: Reg, count: u8) {
        self.emit(0, true, &[0xc1], op as u8, target.into());
        self.code.push(count);
    }
}

#[cfg(test)]
mod tests {
    use super::{Operand::*, Reg::*, *};

    /// Encodings checked with LLVM's assembler, which leaves out displacements
    /// of zero
    #[test]
    fn instructions_are_encoded_correctly() {
        type Emit = fn(&mut Assembler);
        let cases: [(Emit, &[u8]); 43] = [
            // vpmaxuw xmm2, xmm1, [rbx + 0x10]
            (
                |a| a.vector(Vector::MAX_U16, X2, X1, Mem(Rbx, 16)),
                &[0xc4, 0xe2, 0x71, 0x3e, 0x53, 0x10],
            ),
            // vpblendvb xmm0, xmm2, xmm0, xmm1
            (
                |a| a.blend(X0, X2, X0, X1),
                &[0xc4, 0xe3, 0x69, 0x4c, 0xc0, 0x10],
            ),
            // vmovq xmm1, rax
            (
                |a| a.mov64_to_vector(X1, Rax),
                &[0xc4, 0xe1, 0xf9, 0x6e, 0xc8],
            ),
            // vpmovmskb eax, xmm0
            (|a| a.signs8(Rax, X0), &[0xc4, 0xe1, 0x79, 0xd7, 0xc0]),
            // vmovmskps eax, xmm1
            (|a| a.signs32(Rax, X1), &[0xc4, 0xe1, 0x78, 0x50, 0xc1]),
            // vcvtps2pd ymm0, [rbx + 0x10]
            (
                |a| a.widen_float(X0, Mem(Rbx, 16)),
                &[0xc4, 0xe1, 0x7c, 0x5a, 0x43, 0x10],
            ),
            // vcvtpd2ps xmm0, ymm0
            (|a| a.narrow_double(X0, X0), &[0xc4, 0xe1, 0x7d, 0x5a, 0xc0]),
            // vsqrtpd ymm0, ymm0
            (
                |a| a.square_root_double(X0, X0),
                &[0xc4, 0xe1, 0x7d, 0x51, 0xc0],
            ),
            // vdivpd ymm0, ymm1, ymm0
            (
                |a| a.divide_double(X0, X1, X0),
                &[0xc4, 0xe1, 0x75, 0x5e, 0xc0],
            ),
            // vbroadcastsd ymm1, [r12 + 0x10]
            (
                |a| a.broadcast_double(X1, Mem(R12, 16)),
                &[0xc4, 0xc2, 0x7d, 0x19, 0x4c, 0x24, 0x10],
            ),
            // ldmxcsr [r12 + 0x10]
            (
                |a| a.load_mxcsr(Mem(R12, 16)),
                &[0x41, 0x0f, 0xae, 0x54, 0x24, 0x10],
            ),
            // vfmadd213ps xmm0, xmm1, [rbx + 0x10]
            (
                |a| a.vector(Vector::MULTIPLY_ADD32, X0, X1, Mem(Rbx, 16)),
                &[0xc4, 0xe2, 0x71, 0xa8, 0x43, 0x10],
            ),
            // vcvttps2dq xmm0, xmm0
            (
                |a| a.vector_unary(Vector::FLOAT_TO_INTEGER, X0, X0),
                &[0xc4, 0xe1, 0x7a, 0x5b, 0xc0],
            ),
            // pext rax, rdx, rcx
            (
                |a| a.extract_bits(Rax, Rdx, Rcx),
                &[0xc4, 0xe2, 0xea, 0xf5, 0xc1],
            ),
            // pdep r9, rax, r10
            (
                |a| a.deposit_bits(R9, Rax, R10),
                &[0xc4, 0x42, 0xfb, 0xf5, 0xca],
            ),
            // mov r8, 0x0f0f0f0f0f0f0f0f
            (
                |a| a.mov_imm64(R8, 0x0f0f_0f0f_0f0f_0f0f),
                &[0x49, 0xb8, 15, 15, 15, 15, 15, 15, 15, 15],
            ),
            // add eax, [rbx + 8]
            (|a| a.alu(Alu::Add, Rax, Mem(Rbx, 8)), &[0x03, 0x43, 0x08]),
            // cmp r9, [r12 + 0x100]
            (
                |a| a.alu64(Alu::Cmp, R9, Mem(R12, 0x100)),
                &[0x4d, 0x3b, 0x8c, 0x24, 0, 1, 0, 0],
            ),
            // sub r15d, 5
            (|a| a.alu_imm(Alu::Sub, R15, 5), &[0x41, 0x83, 0xef, 5]),
            // and ecx, 0x12345678
            (
                |a| a.alu_imm(Alu::And, Rcx, 0x1234_5678),
                &[0x81, 0xe1, 0x78, 0x56, 0x34, 0x12],
            ),
            // cmp byte ptr [rbx + 4], 1
            (
                |a| a.alu8_imm(Alu::Cmp, Mem(Rbx, 4), 1),
                &[0x80, 0x7b, 4, 1],
            ),
            // mov rcx, [r13]
            (|a| a.mov64(Rcx, Mem(R13, 0)), &[0x49, 0x8b, 0x4d, 0]),
            // mov [rcx + r8], edx
            (
                |a| a.store(Indexed(Rcx, R8), Rdx),
                &[0x42, 0x89, 0x54, 1, 0],
            ),
            // movbe edx, [rcx + rax]
            (
                |a| a.load_reversed(32, Rdx, Indexed(Rcx, Rax)),
                &[0x0f, 0x38, 0xf0, 0x54, 1, 0],
            ),
            // movbe [rcx + rax], dx
            (
                |a| a.store_reversed(16, Indexed(Rcx, Rax), Rdx),
                &[0x66, 0x0f, 0x38, 0xf1, 0x54, 1, 0],
            ),
            // movbe r9, [rcx + rax]
            (
                |a| a.load_reversed(64, R9, Indexed(Rcx, Rax)),
                &[0x4c, 0x0f, 0x38, 0xf0, 0x4c, 1, 0],
            ),
            // lock cmpxchg [rsi], edx
            (
                |a| a.compare_exchange(Mem(Rsi, 0), Rdx),
                &[0xf0, 0x0f, 0xb1, 0x56, 0],
            ),
            // lock cmpxchg [rdi], rdx
            (
                |a| a.compare_exchange64(Mem(Rdi, 0), Rdx),
                &[0xf0, 0x48, 0x0f, 0xb1, 0x57, 0],
            ),
            // and rdx, -2
            (
                |a| a.alu64_imm(Alu::And, Rdx, -2),
                &[0x48, 0x83, 0xe2, 0xfe],
            ),
            // mov r8d, 1
            (|a| a.mov_imm(R8, 1), &[0x41, 0xb8, 1, 0, 0, 0]),
            // mov dword ptr [rbx + 4], 2
            (
                |a| a.store_imm(Mem(Rbx, 4), 2),
                &[0xc7, 0x43, 4, 2, 0, 0, 0],
            ),
            // lea eax, [rcx + rax * 2]
            (|a| a.double_and_add(Rax, Rcx), &[0x8d, 0x44, 0x41, 0]),
            // lea ecx, [rdx + rcx * 2]
            (|a| a.double_and_add(Rcx, Rdx), &[0x8d, 0x4c, 0x4a, 0]),
            // sar r8, cl
            (|a| a.shift_cl(Shift::Sar, true, R8), &[0x49, 0xd3, 0xf8]),
            // rol eax, 3
            (|a| a.shift(Shift::Rol, Rax, 3), &[0xc1, 0xc0, 3]),
            // movsxd rax, dword ptr [rbx + 4]
            (|a| a.movsxd(Rax, Mem(Rbx, 4)), &[0x48, 0x63, 0x43, 4]),
            // lzcnt eax, dword ptr [rbx + 4]
            (
                |a| a.count_leading_zeros(Rax, Mem(Rbx, 4)),
                &[0xf3, 0x0f, 0xbd, 0x43, 4],
            ),
            // setb byte ptr [rbx + 4]
            (|a| a.set(Cond::Below, Mem(Rbx, 4)), &[0x0f, 0x92, 0x43, 4]),
            // test byte ptr [r12 + 4], 8
            (
                |a| a.test8_imm(Mem(R12, 4), 8),
                &[0x41, 0xf6, 0x44, 0x24, 4, 8],
            ),
            // call [r12 + 8]
            (
                |a| a.call_indirect(Mem(R12, 8)),
                &[0x41, 0xff, 0x54, 0x24, 8],
            ),
            // movd xmm0, edx
            (|a| a.movd_to_xmm0(Rdx), &[0x66, 0x0f, 0x6e, 0xc2]),
            // movsd [rbx + 4], xmm0
            (
                |a| a.store_double(Mem(Rbx, 4)),
                &[0xf2, 0x0f, 0x11, 0x43, 4],
            ),
            // shr rdx, 32
            (|a| a.shift64(Shift::Shr, Rdx, 32), &[0x48, 0xc1, 0xea, 32]),
        ];
        for (n, (emit, expected)) in cases.iter().enumerate() {
            let mut assembler = Assembler::new(0);
            emit(&mut assembler);
            assert_eq!(assembler.code, *expected, "case {n}");
        }
    }

    #[test]
    fn jumps_count_from_their_end() {
        let mut assembler = Assembler::new(100);
        let jump = assembler.jump_if(Cond::Equal);
        assembler.jump_to(100);
        assembler.land(jump);
        assert_eq!(
            assembler.code,
            [0x0f, 0x84, 5, 0, 0, 0, 0xe9, 0xf5, 0xff, 0xff, 0xff]
        );
    }
}
