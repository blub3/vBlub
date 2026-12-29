//! Where the pixels of a picture are in memory.
//!
//! Memory consists of blocks of 32 bytes, which hold a piece of a line or, with
//! *micro tiles*, of several lines. With *macro tiles*, 8 by 8 such blocks
//! follow each other in 2 KB (R5xx guide, chapter 2). The order of these 64 is
//! not in the guide; it is that of Mesa's software access to pictures
//! (`radeon_span.c`, 7.10).

use std::ops::Range;

use crate::draw::{Layout, MicroTiling};

/// Bytes of a block, and of a line of it without micro tiles
const BLOCK: u32 = 32;
/// Pixels along a side of the squares that several samples come in
const SQUARE: u32 = 4;

/// How a picture is stored, for elements (pixels, or compressed blocks) of one
/// size
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tiling {
    /// Size of an element in bytes, a power of two up to 16
    bytes: u32,
    /// Elements in a line of a block, and its lines
    width: u32,
    height: u32,
    /// Blocks in a line of blocks, or of macro tiles
    pitch: u32,
    macro_tiled: bool,
    /// Zero without an order for several samples
    samples: u32,
}

impl Tiling {
    /// `pitch` is the distance of two lines in bytes, if they were stored one
    /// after the other.
    pub fn new(layout: Layout, bytes: u32, pitch: u32) -> Self {
        let bytes = bytes.clamp(1, 16).next_power_of_two();
        if let MicroTiling::Samples(samples) = layout.micro_tiled {
            return Self {
                bytes,
                width: 1,
                height: SQUARE,
                pitch: pitch / (SQUARE * bytes),
                macro_tiled: false,
                samples: samples.into(),
            };
        }
        // Larger elements have no micro tiles.
        let height = match (layout.micro_tiled, bytes) {
            (MicroTiling::Wide, _) => 2,
            (MicroTiling::Linear, _) | (_, 16) => 1,
            (_, 1) | (MicroTiling::Square, 2) => 4,
            _ => 2,
        };
        let mut blocks = pitch / (BLOCK / height);
        if layout.macro_tiled {
            blocks /= 8;
        }
        Self {
            bytes,
            width: BLOCK / height / bytes,
            height,
            pitch: blocks,
            macro_tiled: layout.macro_tiled,
            samples: 0,
        }
    }

    /// What the length of a line in bytes, as `pitch` has it, must be a multiple
    /// of so that lines consist of whole blocks or macro tiles
    pub fn line_unit(self) -> u32 {
        if self.samples > 0 {
            return SQUARE * self.bytes;
        }
        BLOCK / self.height * self.tile()
    }

    /// The same for the number of lines
    pub fn height_unit(self) -> u32 {
        if self.samples > 0 {
            return 2 * SQUARE;
        }
        self.height * self.tile()
    }

    /// Blocks along a side of a tile
    fn tile(self) -> u32 {
        if self.macro_tiled { 8 } else { 1 }
    }

    /// Whether lines follow each other
    pub fn is_linear(self) -> bool {
        self.height == 1 && !self.macro_tiled
    }

    /// The bytes of all blocks or macro tiles with parts of these lines, from the
    /// start of the picture on
    pub fn lines(self, top: u32, bottom: u32) -> Range<u32> {
        let unit = self.height_unit();
        let bytes = if self.samples > 0 {
            self.pitch.saturating_mul(2 * self.square_bytes())
        } else {
            self.pitch.saturating_mul(BLOCK * self.tile() * self.tile())
        };
        let start = (top / unit).saturating_mul(bytes);
        start..bottom.div_ceil(unit).saturating_mul(bytes)
    }

    /// How many elements follow each other in memory, starting with the one
    /// at `x`. In linear pictures it is the rest of the line, however long that is.
    pub fn run(self, x: u32) -> u32 {
        if self.is_linear() {
            return u32::MAX - x;
        }
        self.width - x % self.width
    }

    /// The number of bytes from the start of the picture to an element. It
    /// wraps around like the card's addresses.
    pub fn offset(self, x: u32, y: u32) -> u32 {
        if self.samples > 0 {
            return self.sample_offset(x, y);
        }
        let (block_x, block_y) = (x / self.width, y / self.height);
        let inside = (y % self.height * self.width + x % self.width) * self.bytes;
        let block = if self.macro_tiled {
            let tile = (block_y / 8).wrapping_mul(self.pitch);
            tile.wrapping_add(block_x / 8).wrapping_mul(64) | in_macro_tile(block_x, block_y)
        } else {
            block_y.wrapping_mul(self.pitch).wrapping_add(block_x)
        };
        block.wrapping_mul(BLOCK) | inside
    }

    /// The first sample of a pixel. The order of squares is in the R5xx guide,
    /// 10.8.3: two below each other, then the next two.
    fn sample_offset(self, x: u32, y: u32) -> u32 {
        let pair = (y / (2 * SQUARE)).wrapping_mul(self.pitch);
        let square = pair.wrapping_add(x / SQUARE).wrapping_mul(2) | (y / SQUARE % 2);
        // Within a square the guide has no order. With two samples, ATI's driver for
        // Mac OS X reads the depth of all 16 pixels there. Guess: the same with more
        let quarter = (x / 2 % 2) + (y / 2 % 2) * 2;
        let pixel = (x % 2) + (y % 2) * 2;
        let mut inside = (quarter * 4 * self.samples + pixel) * self.bytes;
        if self.samples == 4 {
            inside ^= (x / SQUARE % 2) * 4 * BLOCK;
        }
        square
            .wrapping_mul(self.square_bytes())
            .wrapping_add(inside)
    }

    /// Bytes of a square with all samples
    fn square_bytes(self) -> u32 {
        SQUARE * SQUARE * self.samples * self.bytes
    }
}

/// The number of a block in its macro tile. The place of the tile itself
/// matters too: so neighbours are in different banks of the memory.
fn in_macro_tile(x: u32, y: u32) -> u32 {
    let bit = |value: u32, n: u32| value >> n & 1;
    bit(x, 0)
        | bit(y, 0) << 1
        | (bit(y, 2) ^ bit(x, 1)) << 2
        | (bit(y, 1) ^ bit(x, 2)) << 3
        | (bit(y, 3) ^ bit(x, 2)) << 4
        | (bit(y, 2) ^ bit(x, 3)) << 5
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::draw::Swap;

    const KINDS: [MicroTiling; 4] = [
        MicroTiling::Linear,
        MicroTiling::Tiled,
        MicroTiling::Wide,
        MicroTiling::Square,
    ];

    fn layout(macro_tiled: bool, micro_tiled: MicroTiling) -> Layout {
        Layout {
            macro_tiled,
            micro_tiled,
            swap: Swap::None,
        }
    }

    /// The formulas for 32 bits per pixel as Mesa has them, with a pitch in
    /// bytes
    #[test]
    fn pixels_of_32_bits_are_where_mesa_finds_them() {
        let pitch = 1024;
        let both = Tiling::new(layout(true, MicroTiling::Tiled), 4, pitch);
        let only_macro = Tiling::new(layout(true, MicroTiling::Linear), 4, pitch);
        let only_micro = Tiling::new(layout(false, MicroTiling::Tiled), 4, pitch);
        let bit = |value: u32, n: u32| value >> n & 1;
        for (x, y) in (0..256).flat_map(|x| (0..64).map(move |y| (x, y))) {
            let expected = (((y >> 4) * (pitch >> 7) + (x >> 5)) << 11)
                | (bit(y, 3) ^ bit(x, 5)) << 10
                | (bit(y, 4) ^ bit(x, 4)) << 9
                | (bit(y, 2) ^ bit(x, 4)) << 8
                | (bit(y, 3) ^ bit(x, 3)) << 7
                | bit(y, 1) << 6
                | bit(x, 2) << 5
                | bit(y, 0) << 4
                | (x & 3) << 2;
            assert_eq!(both.offset(x, y), expected, "{x} {y}");
            let expected = (((y >> 3) * (pitch >> 8) + (x >> 6)) << 11)
                | (bit(y, 2) ^ bit(x, 6)) << 10
                | (bit(y, 3) ^ bit(x, 5)) << 9
                | (bit(y, 1) ^ bit(x, 5)) << 8
                | (bit(y, 2) ^ bit(x, 4)) << 7
                | bit(y, 0) << 6
                | (x & 15) << 2;
            assert_eq!(only_macro.offset(x, y), expected, "{x} {y}");
            let expected = (((y >> 1) * (pitch >> 4) + (x >> 2)) << 5) | bit(y, 0) << 4;
            assert_eq!(only_micro.offset(x, y), expected | (x & 3) << 2, "{x} {y}");
        }
    }

    #[test]
    fn every_place_belongs_to_one_element() {
        for bytes in [1, 2, 4, 8, 16] {
            for (macro_tiled, micro) in [false, true]
                .into_iter()
                .flat_map(|m| KINDS.map(|k| (m, k)))
            {
                let tiling = Tiling::new(layout(macro_tiled, micro), bytes, 512);
                let mut used = vec![false; 512 * 64];
                for (x, y) in (0..512 / bytes).flat_map(|x| (0..64).map(move |y| (x, y))) {
                    let offset = tiling.offset(x, y);
                    assert!(tiling.lines(y, y + 1).contains(&offset));
                    assert_eq!(offset % bytes, 0);
                    let place = &mut used[offset as usize];
                    assert!(!std::mem::replace(place, true), "{tiling:?} {x} {y}");
                    if tiling.run(x) > 1 {
                        assert_eq!(tiling.offset(x + 1, y), offset + bytes);
                    }
                }
            }
        }
    }

    /// The first is what Leopard's driver read in Chess, for a pixel of a depth
    /// buffer. The others follow from the guide's formula.
    #[test]
    fn samples_have_their_own_order() {
        let of = |samples| Tiling::new(layout(true, MicroTiling::Samples(samples)), 4, 704 * 4);
        assert_eq!(of(2).offset(350, 418), 0x24_1760);
        for (samples, words, x) in [(2, 4, 0), (3, 6, 0), (4, 8, 4), (6, 12, 0)] {
            let start = 32 * (words * (350 / 4 * 2 + 1) + 2 * words * (422 / 8) * (704 / 4));
            assert_eq!(of(samples).offset(348, 420), start + 32 * x, "{samples}");
        }
        for samples in [2, 3, 4, 6] {
            let tiling = Tiling::new(layout(false, MicroTiling::Samples(samples)), 4, 64 * 4);
            let mut used = vec![false; 64 * 64 * usize::from(samples)];
            for (x, y) in (0..64).flat_map(|x| (0..64).map(move |y| (x, y))) {
                let offset = tiling.offset(x, y);
                assert!(tiling.lines(y, y + 1).contains(&offset));
                let place = &mut used[offset as usize / 4];
                assert!(!std::mem::replace(place, true), "{samples} {x} {y}");
            }
        }
    }

    #[test]
    fn linear_pictures_are_stored_line_by_line() {
        let tiling = Tiling::new(layout(false, MicroTiling::Linear), 2, 96);
        assert!(tiling.is_linear());
        assert_eq!(tiling.offset(5, 7), 7 * 96 + 10);
        // Wherever the guest wants a pixel to be
        for pitch in [0, 1, u32::MAX] {
            Tiling::new(layout(true, MicroTiling::Tiled), 4, pitch).offset(u32::MAX, u32::MAX);
        }
    }
}
