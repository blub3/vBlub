//! How the machine sees the card's memory: with bytes swapped, and tiled
//! pictures as if they were stored line by line

use std::ops::RangeInclusive;

use super::bank::Bank;
use super::{APERTURE_BYTES, Chip, MEMORY_AREA_BYTES, registers as r};
use crate::draw::{Layout, MicroTiling, Swap};
use crate::tiling::Tiling;

/// Where in the card's memory a byte of the memory area is
pub(super) fn place(offset: u32, bank: &Bank) -> u32 {
    let aperture = offset / APERTURE_BYTES % 2;
    let offset = unswapped_place(offset, bank.get(r::HOST_PATH_CNTL));
    let control = bank.get(r::SURFACE_CNTL);
    if control >> 8 & 1 == 0
        && let Some(surface) = Surface::find(offset, bank)
    {
        return surface.place(offset ^ swap(surface.info, aperture), bank.chip());
    }
    offset ^ swap(control, aperture)
}

/// The same without exchanged bytes and surfaces
fn unswapped_place(offset: u32, path_control: u32) -> u32 {
    // One behind the other, or both at the start of the memory
    let continued = path_control >> 23 & 1 != 0;
    let size = if continued {
        MEMORY_AREA_BYTES
    } else {
        APERTURE_BYTES
    };
    offset % size
}

/// The registers that tell which pages of the area are plain
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct View {
    surface_control: u32,
    path_control: u32,
    /// First and last byte of each surface
    bounds: [[u32; 2]; SURFACES as usize],
}

impl View {
    pub const WORDS: usize = 2 + 2 * SURFACES as usize;

    pub fn new(bank: &Bank) -> Self {
        Self {
            surface_control: bank.get(r::SURFACE_CNTL),
            path_control: bank.get(r::HOST_PATH_CNTL),
            bounds: std::array::from_fn(|n| Surface::bounds(n as u32, bank)),
        }
    }

    pub fn from_words(words: [u32; Self::WORDS]) -> Self {
        let [surface_control, path_control, ref bounds @ ..] = words;
        Self {
            surface_control,
            path_control,
            bounds: std::array::from_fn(|n| [bounds[2 * n], bounds[2 * n + 1]]),
        }
    }

    pub fn to_words(self) -> [u32; Self::WORDS] {
        let controls = [self.surface_control, self.path_control];
        let bounds = self.bounds.as_flattened();
        std::array::from_fn(|n| if n < 2 { controls[n] } else { bounds[n - 2] })
    }

    /// Where the 4 KB page of the memory area that starts at `offset` is, if its
    /// bytes are next to each other and in the same order
    pub fn plain_page(&self, offset: u32) -> Option<u32> {
        let aperture = offset / APERTURE_BYTES % 2;
        if swap(self.surface_control, aperture) != 0 {
            return None;
        }
        let first = unswapped_place(offset, self.path_control);
        let last = first + 0xfff;
        let has_surfaces = self.surface_control >> 8 & 1 == 0;
        let is_covered = |[start, end]: &[u32; 2]| start < end && *start <= last && first <= *end;
        let is_plain = !(has_surfaces && self.bounds.iter().any(is_covered));
        is_plain.then_some(first)
    }
}

/// Whether [`place`] depends on a register
pub(super) fn uses(register: u32) -> bool {
    matches!(register, r::HOST_PATH_CNTL | r::SURFACE_CNTL)
        || (r::SURFACE0_LOWER_BOUND..=r::SURFACE7_INFO).contains(&register)
}

/// Each aperture has a bit for swapping 16 bits, and one for 32.
fn swap(register: u32, aperture: u32) -> u32 {
    let swap = match register >> (20 + 2 * aperture) & 3 {
        0 => Swap::None,
        1 => Swap::Bytes16,
        _ => Swap::Bytes32,
    };
    swap.lanes()
}

const SURFACES: u32 = 8;

/// A part of the memory with its own rules
struct Surface {
    first: u32,
    info: u32,
}

impl Surface {
    fn find(offset: u32, bank: &Bank) -> Option<Self> {
        Self::all(bank).find_map(|(area, info)| {
            let first = *area.start();
            area.contains(&offset).then_some(Self { first, info })
        })
    }

    /// The first and the last byte
    fn bounds(n: u32, bank: &Bank) -> [u32; 2] {
        [r::SURFACE0_LOWER_BOUND, r::SURFACE0_UPPER_BOUND].map(|at| bank.get(at + n * 0x10))
    }

    /// The areas of the surfaces that are on, with their `SURFACE_INFO`
    fn all(bank: &Bank) -> impl Iterator<Item = (RangeInclusive<u32>, u32)> {
        (0..SURFACES).filter_map(|n| {
            let [first, last] = Self::bounds(n, bank);
            // Drivers switch a surface off with zeros.
            (first < last).then(|| (first..=last, bank.get(r::SURFACE0_INFO + n * 0x10)))
        })
    }

    fn place(&self, offset: u32, chip: Chip) -> u32 {
        // Guess: 10 bits
        let pitch = (self.info & 0x3ff) * chip.surface_unit();
        let Some((macro_tiled, micro_tiled, bytes)) = self.tiles(chip) else {
            return offset;
        };
        if pitch == 0 {
            return offset;
        }
        let inside = offset - self.first.min(offset);
        let (x, y) = (inside % pitch, inside / pitch);
        let layout = Layout {
            macro_tiled,
            micro_tiled,
            swap: Swap::None,
        };
        let tiling = Tiling::new(layout, bytes, pitch);
        self.first.wrapping_add(tiling.offset(x / bytes, y)) + x % bytes
    }

    /// Macro tiles, micro tiles, and the bytes of a pixel, if the surface has tiles
    fn tiles(&self, chip: Chip) -> Option<(bool, MicroTiling, u32)> {
        let kind = self.info >> 16 & 7;
        match chip {
            // Guess: depth is in micro tiles with 32 bits per pixel, which the name
            // of the bit says. The X driver uses it together with macro tiles.
            Chip::R300 => match kind & 3 {
                0 => None,
                1 => Some((true, MicroTiling::Linear, 1)),
                kind => Some((kind == 3, MicroTiling::Tiled, 4)),
            },
            // Names from Mesa. ATI's driver for Mac OS X 10.4 reads depths with the
            // fourth.
            Chip::Rv250 => match kind {
                1 => Some((true, MicroTiling::Linear, 1)),
                2 => Some((false, MicroTiling::Wide, 1)),
                3..=5 => Some((true, MicroTiling::Wide, 1)),
                _ => None,
            },
        }
    }
}
