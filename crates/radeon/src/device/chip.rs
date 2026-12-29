//! What differs between the cards outside of their 3D parts

use crate::draw::MicroTiling;

/// The maker of all these cards, ATI
pub const VENDOR: u16 = 0x1002;

/// The chip on a card, which decides about nearly everything
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Chip {
    /// Mac Radeon 9700
    #[default]
    R300,
    /// Radeon 9000 Pro
    Rv250,
}

impl Chip {
    pub const ALL: [Self; 2] = [Self::R300, Self::Rv250];

    /// The one with this number in the PCI configuration, if there is one here
    pub fn find(vendor: u16, device: u16) -> Option<Self> {
        let mut all = Self::ALL.into_iter();
        all.find(|chip| vendor == VENDOR && device == chip.device())
    }

    pub const fn device(self) -> u16 {
        match self {
            Self::R300 => 0x4e44,
            Self::Rv250 => 0x4966,
        }
    }

    /// The card's memory. The RV250's is that of a card in a real Power Mac G4.
    pub const fn memory_bytes(self) -> u32 {
        match self {
            Self::R300 => 128 << 20,
            Self::Rv250 => 64 << 20,
        }
    }

    /// `MEM_CNTL` after a reset, whose lowest bits stand for the width of the
    /// memory's bus. That is 256 bits for the R300; two bits hold it there. One
    /// bit is left on older chips (`RADEON_MEM_NUM_CHANNELS_MASK` in the X
    /// driver's radeon_reg.h). Guess: this card has the 128 bits that it stands for.
    pub(super) const fn memory_width(self) -> u32 {
        match self {
            Self::R300 => 2,
            Self::Rv250 => 1,
        }
    }

    /// What `SURFACE_INFO` counts the length of a line in, in bytes. ATI's driver for
    /// Mac OS 9 has 0x50 there for a video with lines of 1280 bytes on a Radeon 9000.
    pub(super) const fn surface_unit(self) -> u32 {
        match self {
            Self::R300 => 8,
            Self::Rv250 => 16,
        }
    }

    /// How pixels are arranged where a register says that there are micro tiles
    pub(super) const fn micro_tiles(self) -> MicroTiling {
        match self {
            Self::R300 => MicroTiling::Tiled,
            Self::Rv250 => MicroTiling::Wide,
        }
    }

    /// Whether only half of the memory answers while `MEM_CNTL` has this value.
    /// The program in a Radeon 9000's ROM switches one of the two channels off,
    /// looks how much memory there is, and doubles that. The R300's does not look.
    pub(super) const fn shows_half(self, memory_control: u32) -> bool {
        matches!(self, Self::Rv250) && memory_control & 1 == 0
    }
}

#[cfg(test)]
mod tests {
    use super::super::registers::ALL;
    use crate::card::ThreeD;
    use crate::r200::R200;
    use crate::r300::R300;

    /// The 3D parts are asked first, so they would hide such a register.
    #[test]
    fn no_register_has_two_owners() {
        for register in ALL {
            let address = register.address;
            // ATI's drivers use these four of the R200 for its textures, as in the
            // R100, and set colors there that would be a bad place to copy to.
            let is_other = (0x1c80..0x1c90).contains(&address);
            assert!(!R300::has(address), "{address:#x}");
            assert_eq!(R200::has(address), is_other, "{address:#x}");
        }
    }
}
