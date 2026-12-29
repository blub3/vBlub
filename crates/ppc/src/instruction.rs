//! Instruction words and their operand fields.

/// A 32-bit PowerPC instruction in host byte order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Instruction(pub u32);

impl Instruction {
    /// Decodes an instruction from guest memory, which is big-endian.
    pub const fn from_guest(bytes: [u8; 4]) -> Self {
        Self(u32::from_be_bytes(bytes))
    }

    /// Bits `first..=last` in PowerPC numbering, right-aligned.
    const fn bits(self, first: u32, last: u32) -> u32 {
        (self.0 << first) >> (31 - (last - first))
    }

    /// Primary opcode, bits 0-5.
    pub const fn opcode(self) -> u32 {
        self.bits(0, 5)
    }

    /// Destination (`rD`) or source (`rS`) register, bits 6-10.
    pub const fn rd(self) -> usize {
        self.bits(6, 10) as usize
    }

    /// Register `rA`, bits 11-15.
    pub const fn ra(self) -> usize {
        self.bits(11, 15) as usize
    }

    /// Register `rB`, bits 16-20.
    pub const fn rb(self) -> usize {
        self.bits(16, 20) as usize
    }

    /// Signed 16-bit immediate, bits 16-31, extended to 32 bits.
    pub const fn simm(self) -> u32 {
        self.0 as u16 as i16 as i32 as u32
    }

    /// Unsigned 16-bit immediate, bits 16-31.
    pub const fn uimm(self) -> u32 {
        self.0 & 0xffff
    }

    /// Condition register field `crfD`, bits 6-8.
    pub const fn crfd(self) -> u32 {
        self.bits(6, 8)
    }

    /// Condition register field `crfS`, bits 11-13.
    pub const fn crfs(self) -> u32 {
        self.bits(11, 13)
    }

    /// Condition register field mask `CRM`, bits 12-19.
    pub const fn crm(self) -> u32 {
        self.bits(12, 19)
    }

    /// Branch options `BO` or trap conditions `TO`, bits 6-10.
    pub const fn bo(self) -> u32 {
        self.bits(6, 10)
    }

    /// Condition register bit `BI`, bits 11-15.
    pub const fn bi(self) -> u32 {
        self.bits(11, 15)
    }

    /// Displacement of `b`, sign-extended, low two bits zero.
    pub const fn branch_offset(self) -> u32 {
        ((((self.0 & 0x03ff_fffc) << 6) as i32) >> 6) as u32
    }

    /// Displacement of `bc`, sign-extended, low two bits zero.
    pub const fn conditional_offset(self) -> u32 {
        self.simm() & !3
    }

    /// Absolute address bit (`AA`), bit 30.
    pub const fn aa(self) -> bool {
        self.0 & 2 != 0
    }

    /// Link bit (`LK`), bit 31.
    pub const fn lk(self) -> bool {
        self.0 & 1 != 0
    }

    /// Shift amount `SH` or byte count `NB`, bits 16-20.
    pub const fn sh(self) -> u32 {
        self.bits(16, 20)
    }

    /// Rotate mask of the M-form instructions, from `MB` and `ME`.
    pub const fn mask(self) -> u32 {
        rotate_mask(self.bits(21, 25), self.bits(26, 30))
    }

    /// Register `frC` of floating-point instructions, bits 21-25.
    pub const fn rc_register(self) -> usize {
        self.bits(21, 25) as usize
    }

    /// The FPSCR bits selected by the field mask `FM`, bits 7-14.
    pub const fn fm(self) -> u32 {
        let fields = self.bits(7, 14);
        let mut mask = 0;
        let mut n = 0;
        while n < 8 {
            if fields >> n & 1 != 0 {
                mask |= 0xf << (4 * n);
            }
            n += 1;
        }
        mask
    }

    pub(crate) fn is_rfi(self) -> bool {
        self.opcode() == 19 && self.extended_opcode() == 50
    }

    pub(crate) fn is_branch(self) -> bool {
        matches!(self.opcode(), 16 | 18)
            || self.opcode() == 19 && matches!(self.extended_opcode(), 16 | 528)
    }

    /// Special-purpose register number; the encoding swaps its two halves.
    pub const fn spr(self) -> u32 {
        self.bits(16, 20) << 5 | self.bits(11, 15)
    }

    /// Ten-bit extended opcode of X-form instructions, bits 21-30.
    pub const fn extended_opcode(self) -> u32 {
        self.bits(21, 30)
    }

    /// Record bit (`Rc`), bit 31.
    pub const fn rc(self) -> bool {
        self.0 & 1 != 0
    }
}

/// `MASK(mb, me)` of the rotate instructions: ones from bit `mb` through bit
/// `me`, wrapping around the word when `mb > me`. Both must be below 32.
pub const fn rotate_mask(mb: u32, me: u32) -> u32 {
    let from_mb = u32::MAX >> mb;
    let through_me = u32::MAX << (31 - me);
    if mb <= me {
        from_mb & through_me
    } else {
        from_mb | through_me
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_addi_with_negative_immediate() {
        // addi r3, r1, -16
        let i = Instruction::from_guest([0x38, 0x61, 0xff, 0xf0]);
        assert_eq!((i.opcode(), i.rd(), i.ra()), (14, 3, 1));
        assert_eq!(i.simm(), 0xffff_fff0);
    }

    #[test]
    fn decodes_x_form_record_instruction() {
        // add. r31, r30, r29
        let i = Instruction(0x7ffe_ea15);
        assert_eq!((i.opcode(), i.rd(), i.ra(), i.rb()), (31, 31, 30, 29));
        assert_eq!(i.extended_opcode(), 266);
        assert!(i.rc());
    }

    #[test]
    fn rotate_mask_covers_plain_and_wrapped_ranges() {
        assert_eq!(rotate_mask(0, 31), 0xffff_ffff);
        assert_eq!(rotate_mask(0, 0), 0x8000_0000);
        assert_eq!(rotate_mask(31, 31), 0x0000_0001);
        assert_eq!(rotate_mask(24, 31), 0x0000_00ff);
        assert_eq!(rotate_mask(28, 3), 0xf000_000f);
        assert_eq!(rotate_mask(16, 15), 0xffff_ffff);
    }
}
