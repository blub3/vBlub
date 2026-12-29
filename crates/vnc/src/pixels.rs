//! How a viewer wants its pixels

use crate::Picture;
use std::ops::Range;

/// Bytes of a format in a message
pub const FORMAT_BYTES: usize = 16;

/// A format that can be used. Whatever a viewer sent, every pixel fits into its
/// bytes.
#[derive(Clone)]
pub struct Format {
    /// 1, 2 or 4
    bytes: usize,
    is_big_endian: bool,
    /// What red, green and blue add to a pixel, for each of their values
    colours: Box<[[u32; 256]; 3]>,
    /// Which bytes of a pixel are sent where nothing else is wanted: three if the
    /// fourth has no colour in it (RFC 6143, "CPIXEL")
    short: Range<usize>,
    /// Whether viewers disagree about the fourth byte in packed tiles. The colours need only
    /// three, but the viewer says that all bits count. The standard says four then, and Screen
    /// Sharing of macOS reads three.
    pub is_doubtful: bool,
    /// The viewer has to be told the colours of its 256 numbers.
    pub needs_table: bool,
}

/// Bits of red, green and blue in the numbers of a table, and where they are
const TABLE: ([u32; 3], [u32; 3]) = ([7, 7, 3], [0, 3, 6]);

impl Default for Format {
    /// That of [`Picture`], in the order that most computers use
    fn default() -> Self {
        Self::parse(&Self::message()).expect("the format makes sense")
    }
}

impl Format {
    fn new(bytes: usize, is_big_endian: bool, most: [u32; 3], shifts: [u32; 3]) -> Self {
        let colours = Box::new(std::array::from_fn(|colour| {
            let (most, shift) = (most[colour], shifts[colour]);
            std::array::from_fn(|value| ((value as u32 * most + 127) / 255) << shift)
        }));
        Self {
            bytes,
            is_big_endian,
            colours,
            short: 0..bytes,
            is_doubtful: false,
            needs_table: false,
        }
    }

    /// Reads what a viewer wants. None if that makes no sense
    pub fn parse(data: &[u8; FORMAT_BYTES]) -> Option<Self> {
        let &[bits, depth, is_big, is_true, ..] = data;
        let bytes = match bits {
            8 | 16 | 32 => usize::from(bits / 8),
            _ => return None,
        };
        if is_true == 0 {
            if bytes != 1 {
                return None;
            }
            let (most, shifts) = TABLE;
            let mut format = Self::new(1, false, most, shifts);
            format.needs_table = true;
            return Some(format);
        }
        let most = [4, 6, 8].map(|at| u32::from(u16::from_be_bytes([data[at], data[at + 1]])));
        let shifts = [10, 11, 12].map(|at| u32::from(data[at]));
        let fits = |(most, shift): (&u32, &u32)| {
            *shift < 32 && u64::from(*most) << shift < 1 << (8 * bytes)
        };
        let fits = most.iter().zip(&shifts).all(fits);
        if !fits {
            return None;
        }
        let mut format = Self::new(bytes, is_big != 0, most, shifts);
        if bytes == 4 {
            let used = most.iter().zip(&shifts);
            let used = used.fold(0, |used, (most, shift)| used | most << shift);
            let is_first_free = if used >> 24 == 0 {
                Some(is_big != 0)
            } else {
                (used & 0xff == 0).then_some(is_big == 0)
            };
            format.is_doubtful = depth > 24 && is_first_free.is_some();
            format.short = match is_first_free {
                _ if depth > 24 => 0..4,
                Some(true) => 1..4,
                Some(false) => 0..3,
                None => 0..4,
            };
        }
        Some(format)
    }

    /// The default as a message says it
    pub fn message() -> [u8; FORMAT_BYTES] {
        [32, 24, 0, 1, 0, 255, 0, 255, 0, 255, 16, 8, 0, 0, 0, 0]
    }

    /// Red, green and blue of all numbers in the table, as the message has them
    pub fn table() -> Vec<u8> {
        let (most, shifts) = TABLE;
        let part = |number: u32, colour: usize| {
            let value = number >> shifts[colour] & most[colour];
            (value * 0xffff / most[colour]) as u16
        };
        let numbers = (0..256).flat_map(|number| [0, 1, 2].map(|colour| part(number, colour)));
        numbers.flat_map(u16::to_be_bytes).collect()
    }

    fn convert(&self, pixel: u32) -> u32 {
        let [_, red, green, blue] = pixel.to_be_bytes().map(usize::from);
        self.colours[0][red] | self.colours[1][green] | self.colours[2][blue]
    }

    pub fn short_bytes(&self) -> usize {
        self.short.len()
    }

    /// Appends pixels without the byte that has no colour, if there is one.
    pub fn write_short(&self, pixels: &[u32], to: &mut Vec<u8>) {
        if self.short.len() == self.bytes {
            return self.write(pixels, to);
        }
        for pixel in pixels {
            let pixel = self.convert(*pixel);
            let bytes = if self.is_big_endian {
                pixel.to_be_bytes()
            } else {
                pixel.to_le_bytes()
            };
            to.extend(&bytes[self.short.clone()]);
        }
    }

    /// Appends pixels.
    pub fn write(&self, pixels: &[u32], to: &mut Vec<u8>) {
        let pixels = pixels.iter().map(|pixel| self.convert(*pixel));
        match (self.bytes, self.is_big_endian) {
            (1, _) => to.extend(pixels.map(|pixel| pixel as u8)),
            (2, false) => to.extend(pixels.flat_map(|pixel| (pixel as u16).to_le_bytes())),
            (2, true) => to.extend(pixels.flat_map(|pixel| (pixel as u16).to_be_bytes())),
            (_, false) => to.extend(pixels.flat_map(u32::to_le_bytes)),
            (_, true) => to.extend(pixels.flat_map(u32::to_be_bytes)),
        }
    }
}

/// A part of the screen
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Area {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

impl Area {
    pub fn all(picture: &Picture) -> Self {
        Self {
            x: 0,
            y: 0,
            width: picture.width,
            height: picture.height,
        }
    }

    pub fn is_empty(&self) -> bool {
        self.width == 0 || self.height == 0
    }

    /// What both have. Empty if that is nothing
    pub fn within(&self, other: &Self) -> Self {
        let cut = |from: usize, length: usize, other: usize, other_length: usize| {
            let start = from.max(other);
            let end = (from + length).min(other + other_length);
            (start, end.saturating_sub(start))
        };
        let (x, width) = cut(self.x, self.width, other.x, other.width);
        let (y, height) = cut(self.y, self.height, other.y, other.height);
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// The smallest one that has both in it
    pub fn with(&self, other: &Self) -> Self {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        let (x, y) = (self.x.min(other.x), self.y.min(other.y));
        let right = (self.x + self.width).max(other.x + other.width);
        let bottom = (self.y + self.height).max(other.y + other.height);
        Self {
            x,
            y,
            width: right - x,
            height: bottom - y,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn format(bits: u8, is_big: u8, most: [u16; 3], shifts: [u8; 3]) -> [u8; FORMAT_BYTES] {
        let mut data = [0; FORMAT_BYTES];
        data[..4].copy_from_slice(&[bits, 24, is_big, 1]);
        for at in 0..3 {
            data[4 + 2 * at..][..2].copy_from_slice(&most[at].to_be_bytes());
            data[10 + at] = shifts[at];
        }
        data
    }

    fn write(data: [u8; FORMAT_BYTES], pixel: u32) -> Vec<u8> {
        let mut bytes = vec![];
        Format::parse(&data).unwrap().write(&[pixel], &mut bytes);
        bytes
    }

    #[test]
    fn pixels_have_the_wanted_form() {
        assert_eq!(write(Format::message(), 0x12_3456), [0x56, 0x34, 0x12, 0]);
        let big = format(32, 1, [255; 3], [16, 8, 0]);
        assert_eq!(write(big, 0xff12_3456), [0, 0x12, 0x34, 0x56]);
        let small = format(16, 0, [31, 63, 31], [11, 5, 0]);
        assert_eq!(write(small, 0xff_0000), [0, 0xf8]);
        assert_eq!(write(small, 0xff_ffff), [0xff, 0xff]);
        let tiny = format(8, 0, [7, 7, 3], [0, 3, 6]);
        assert_eq!(write(tiny, 0x00_00ff), [0xc0]);
        // With a table, the numbers are ours.
        let mut table = [0; FORMAT_BYTES];
        table[0] = 8;
        assert_eq!(write(table, 0xff_ffff), [0xff]);
        let colours = Format::table();
        assert_eq!(colours.len(), 256 * 6);
        assert_eq!(colours[255 * 6..], [0xff; 6]);
        assert_eq!(colours[7 * 6..][..6], [0xff, 0xff, 0, 0, 0, 0]);
    }

    #[test]
    fn a_byte_without_a_colour_is_left_out() {
        let short = |data| {
            let mut bytes = vec![];
            let format = Format::parse(&data).unwrap();
            format.write_short(&[0x12_3456], &mut bytes);
            assert_eq!(bytes.len(), format.short_bytes());
            bytes
        };
        let low = [16, 8, 0];
        let high = [24, 16, 8];
        assert_eq!(short(format(32, 0, [255; 3], low)), [0x56, 0x34, 0x12]);
        assert_eq!(short(format(32, 1, [255; 3], low)), [0x12, 0x34, 0x56]);
        assert_eq!(short(format(32, 0, [255; 3], high)), [0x56, 0x34, 0x12]);
        assert_eq!(short(format(32, 1, [255; 3], high)), [0x12, 0x34, 0x56]);
        // Both ends are used, or the viewer says that all bits count.
        let wide = format(32, 1, [255; 3], [24, 8, 0]);
        assert_eq!(short(wide), [0x12, 0, 0x34, 0x56]);
        let mut deep = format(32, 1, [255; 3], low);
        deep[1] = 32;
        assert_eq!(short(deep), [0, 0x12, 0x34, 0x56]);
        assert_eq!(short(format(16, 0, [31, 63, 31], [11, 5, 0])).len(), 2);
    }

    #[test]
    fn senseless_formats_are_refused() {
        for (bits, most, shifts) in [
            (0, [255; 3], [0; 3]),
            (24, [255; 3], [16, 8, 0]),
            (64, [255; 3], [16, 8, 0]),
            (8, [255; 3], [16, 8, 0]),
            (16, [31, 63, 31], [12, 5, 0]),
            (32, [255; 3], [25, 8, 0]),
            (32, [255; 3], [16, 8, 32]),
            (32, [0; 3], [255; 3]),
        ] {
            assert!(Format::parse(&format(bits, 0, most, shifts)).is_none());
        }
        let mut table = [0; FORMAT_BYTES];
        table[0] = 32;
        assert!(Format::parse(&table).is_none());
        // The largest that fits
        let wide = format(32, 0, [u16::MAX; 3], [16, 0, 0]);
        assert_eq!(write(wide, 0xff_ffff), [0xff; 4]);
    }

    #[test]
    fn areas_are_cut_and_joined() {
        let area = |x, y, width, height| Area {
            x,
            y,
            width,
            height,
        };
        let screen = area(0, 0, 100, 50);
        assert_eq!(area(90, 40, 60, 60).within(&screen), area(90, 40, 10, 10));
        assert!(area(200, 0, 5, 5).within(&screen).is_empty());
        let both = area(10, 10, 5, 5).with(&area(20, 0, 5, 5));
        assert_eq!(both, area(10, 0, 15, 15));
        assert_eq!(area(0, 0, 0, 9).with(&both), both);
    }
}
