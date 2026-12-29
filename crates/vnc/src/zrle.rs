//! Makes parts of the picture small for slow connections: "ZRLE" (RFC 6143, section
//! 7.7.6). Tiles are written with as few numbers as possible, and then all of them
//! go through one stream of zlib, which lasts as long as the connection.

use crate::pixels::Format;
use miniz_oxide::deflate::core::{
    CompressorOxide, TDEFLFlush, TDEFLStatus, compress_to_output, create_comp_flags_from_zip_params,
};

pub const TILE: usize = 64;
/// More do not fit into the number of a kind.
const MAX_COLOURS: usize = 127;

const PLAIN: u8 = 0;
const ONE_COLOUR: u8 = 1;
/// Plus the number of colours
const RUNS: u8 = 128;

/// The colours of a tile, the first one first
struct Colours {
    all: Vec<u32>,
    /// Where they are in `all`, plus 1, at places that follow from the colour
    places: [u8; 256],
}

impl Colours {
    fn new() -> Self {
        Self {
            all: vec![],
            places: [0; 256],
        }
    }

    fn clear(&mut self) {
        self.all.clear();
        self.places.fill(0);
    }

    /// None if there are too many
    fn number(&mut self, pixel: u32) -> Option<u8> {
        // Spreads similar colours.
        let mut at = (pixel.wrapping_mul(0x9e37_79b1) >> 24) as u8;
        loop {
            // At least half of the places are free.
            let place = &mut self.places[usize::from(at)];
            if *place == 0 {
                if self.all.len() == MAX_COLOURS {
                    return None;
                }
                self.all.push(pixel);
                *place = self.all.len() as u8;
            }
            if self.all[usize::from(*place) - 1] == pixel {
                return Some(*place - 1);
            }
            at = at.wrapping_add(1);
        }
    }
}

/// Neighbours of the same colour
struct Run {
    pixel: u32,
    colour: u8,
    length: usize,
}

/// A stream of zlib that lasts as long as the connection
pub struct Packer(Box<CompressorOxide>);

impl Packer {
    pub fn new() -> Self {
        // Higher levels take five times as long for a seventh less.
        const LEVEL: i32 = 1;
        const WITH_HEADER: i32 = 1;
        let flags = create_comp_flags_from_zip_params(LEVEL, WITH_HEADER, 0);
        Self(Box::new(CompressorOxide::new(flags)))
    }

    /// Appends the data, with the length of what that becomes before it. The viewer has to
    /// get all of them in this order, because each needs those before.
    pub fn write(&mut self, data: &[u8], to: &mut Vec<u8>) {
        let start = to.len();
        to.extend([0; 4]);
        // Everything is in it at the end, so that the viewer need not wait.
        let flush = TDEFLFlush::Sync;
        let (status, read) = compress_to_output(&mut self.0, data, flush, |bytes| {
            to.extend(bytes);
            true
        });
        assert!(status == TDEFLStatus::Okay && read == data.len());
        let length = (to.len() - start - 4) as u32;
        to[start..start + 4].copy_from_slice(&length.to_be_bytes());
    }
}

pub struct Encoder {
    packer: Packer,
    colours: Colours,
    runs: Vec<Run>,
    tiles: Vec<u8>,
}

impl Encoder {
    pub fn new() -> Self {
        Self {
            packer: Packer::new(),
            colours: Colours::new(),
            runs: vec![],
            tiles: vec![],
        }
    }

    /// Appends an area that is `width` pixels wide. See [`Packer::write`].
    pub fn write(&mut self, area: &[u32], width: usize, format: &Format, to: &mut Vec<u8>) {
        self.tiles.clear();
        let mut tile = Vec::with_capacity(TILE * TILE);
        for rows in area.chunks(TILE * width) {
            for x in (0..width).step_by(TILE) {
                let tile_width = TILE.min(width - x);
                tile.clear();
                for row in rows.chunks(width) {
                    tile.extend(&row[x..x + tile_width]);
                }
                self.write_tile(&tile, tile_width, format);
            }
        }
        self.packer.write(&self.tiles, to);
    }

    /// Finds the runs of a tile. Returns whether all have numbers of colours.
    fn find_runs(&mut self, tile: &[u32]) -> bool {
        self.colours.clear();
        self.runs.clear();
        let mut is_numbered = true;
        for &pixel in tile {
            if let Some(last) = self.runs.last_mut().filter(|last| last.pixel == pixel) {
                last.length += 1;
                continue;
            }
            let colour = is_numbered.then(|| self.colours.number(pixel)).flatten();
            is_numbered = colour.is_some();
            self.runs.push(Run {
                pixel,
                colour: colour.unwrap_or(0),
                length: 1,
            });
        }
        is_numbered
    }

    fn write_tile(&mut self, tile: &[u32], width: usize, format: &Format) {
        let is_numbered = self.find_runs(tile);
        let Self { runs, tiles, .. } = self;
        let colours = &self.colours.all[..];
        if runs.len() == 1 {
            tiles.push(ONE_COLOUR);
            return format.write_short(&tile[..1], tiles);
        }

        let bytes = format.short_bytes();
        let plain = bytes * tile.len();
        let length_bytes = |run: &Run| (run.length - 1) / 255 + 1;
        let in_runs: usize = runs.iter().map(|run| bytes + length_bytes(run)).sum();
        let table = bytes * colours.len();
        let numbered = |run: &Run| match run.length {
            1 => 1,
            _ => 1 + length_bytes(run),
        };
        let in_numbered_runs = table + runs.iter().map(numbered).sum::<usize>();
        let in_numbered_runs = if is_numbered {
            in_numbered_runs
        } else {
            usize::MAX
        };
        // Several pixels in one byte
        let bits = match colours.len() {
            _ if !is_numbered => None,
            0..=2 => Some(1),
            3..=4 => Some(2),
            5..=16 => Some(4),
            _ => None,
        };
        let packed = |bits: usize| table + (width * bits).div_ceil(8) * (tile.len() / width);
        let packed = bits.map_or(usize::MAX, packed);

        let smallest = plain.min(in_runs).min(in_numbered_runs).min(packed);
        if let Some(bits) = bits.filter(|_| smallest == packed) {
            tiles.push(colours.len() as u8);
            format.write_short(colours, tiles);
            let mut numbers = runs
                .iter()
                .flat_map(|run| std::iter::repeat_n(run.colour, run.length));
            for _ in 0..tile.len() / width {
                let (mut byte, mut free) = (0, 8);
                for number in numbers.by_ref().take(width) {
                    free -= bits;
                    byte |= number << free;
                    if free == 0 {
                        tiles.push(byte);
                        (byte, free) = (0, 8);
                    }
                }
                // Each row begins with a new byte.
                if free < 8 {
                    tiles.push(byte);
                }
            }
        } else if smallest == in_numbered_runs {
            tiles.push(RUNS + colours.len() as u8);
            format.write_short(colours, tiles);
            for run in runs {
                if run.length == 1 {
                    tiles.push(run.colour);
                } else {
                    tiles.push(run.colour | 0x80);
                    write_length(run.length, tiles);
                }
            }
        } else if smallest == in_runs {
            tiles.push(RUNS);
            for run in runs {
                format.write_short(&[run.pixel], tiles);
                write_length(run.length, tiles);
            }
        } else {
            tiles.push(PLAIN);
            format.write_short(tile, tiles);
        }
    }
}

fn write_length(length: usize, to: &mut Vec<u8>) {
    let rest = length - 1;
    to.extend(std::iter::repeat_n(255, rest / 255));
    to.push((rest % 255) as u8);
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use miniz_oxide::{
        DataFormat, MZFlush,
        inflate::stream::{InflateState, inflate},
    };

    /// What a viewer does, for pixels of three bytes with the lowest first
    pub(crate) struct Decoder {
        stream: Box<InflateState>,
        /// Which kinds of tiles there were
        pub(crate) kinds: Vec<u8>,
    }

    fn take<'a>(data: &mut &'a [u8], count: usize) -> &'a [u8] {
        data.split_off(..count).expect("the data ends too early")
    }

    fn pixel(data: &mut &[u8]) -> u32 {
        let bytes = take(data, 3);
        u32::from_le_bytes([bytes[0], bytes[1], bytes[2], 0])
    }

    fn length(data: &mut &[u8]) -> usize {
        let mut length = 1;
        loop {
            let byte = usize::from(take(data, 1)[0]);
            length += byte;
            if byte != 255 {
                return length;
            }
        }
    }

    impl Decoder {
        pub(crate) fn new() -> Self {
            Self {
                stream: InflateState::new_boxed(DataFormat::Zlib),
                kinds: vec![],
            }
        }

        pub(crate) fn inflate(&mut self, mut data: &[u8]) -> Vec<u8> {
            let mut all = vec![];
            let mut part = vec![0; 1 << 16];
            loop {
                let result = inflate(&mut self.stream, data, &mut part, MZFlush::None);
                data = &data[result.bytes_consumed..];
                all.extend(&part[..result.bytes_written]);
                if data.is_empty() && result.bytes_written < part.len() {
                    return all;
                }
                result.status.unwrap();
            }
        }

        /// `data` comes without its length.
        pub(crate) fn read(&mut self, data: &[u8], width: usize, height: usize) -> Vec<u32> {
            let data = self.inflate(data);
            let mut data = &data[..];
            let mut pixels = vec![u32::MAX; width * height];
            for y in (0..height).step_by(TILE) {
                for x in (0..width).step_by(TILE) {
                    let tile = [TILE.min(width - x), TILE.min(height - y)];
                    let tile_pixels = self.read_tile(&mut data, tile);
                    for (row, new) in tile_pixels.chunks(tile[0]).enumerate() {
                        pixels[(y + row) * width + x..][..tile[0]].copy_from_slice(new);
                    }
                }
            }
            assert!(data.is_empty());
            pixels
        }

        fn read_tile(&mut self, data: &mut &[u8], [width, height]: [usize; 2]) -> Vec<u32> {
            let count = width * height;
            let kind = take(data, 1)[0];
            self.kinds.push(kind);
            let mut pixels = vec![];
            match kind {
                PLAIN => pixels.extend((0..count).map(|_| pixel(data))),
                ONE_COLOUR => pixels = vec![pixel(data); count],
                2..=16 => {
                    let colours: Vec<_> = (0..kind).map(|_| pixel(data)).collect();
                    let bits = [1, 2, 4][usize::from(kind > 2) + usize::from(kind > 4)];
                    for _ in 0..height {
                        let row = take(data, (width * bits).div_ceil(8));
                        for x in 0..width {
                            let byte = row[x * bits / 8] << (x * bits % 8);
                            pixels.push(colours[usize::from(byte >> (8 - bits))]);
                        }
                    }
                }
                RUNS => {
                    while pixels.len() < count {
                        let pixel = pixel(data);
                        let length = length(data);
                        pixels.extend(vec![pixel; length]);
                    }
                }
                130.. => {
                    let colours: Vec<_> = (RUNS..kind).map(|_| pixel(data)).collect();
                    while pixels.len() < count {
                        let number = take(data, 1)[0];
                        let length = if number >= 0x80 { length(data) } else { 1 };
                        let colour = colours[usize::from(number & 0x7f)];
                        pixels.extend(vec![colour; length]);
                    }
                }
                _ => panic!("there is no kind {kind}"),
            }
            assert_eq!(pixels.len(), count);
            pixels
        }
    }

    #[test]
    fn every_kind_of_tile_comes_back() {
        let (mut encoder, mut decoder) = (Encoder::new(), Decoder::new());
        let format = Format::default();
        let mut number = 0x9e37_79b9_u32;
        let mut random = move || {
            number ^= number << 13;
            number ^= number >> 17;
            number ^= number << 5;
            number >> 8
        };
        // One stream for all of them
        for [width, height] in [[64, 64], [1, 1], [130, 70], [7, 200], [65, 1]] {
            for colours in [1, 2, 3, 4, 5, 16, 17, 126, 127, 128, 5000] {
                for run in [1, 2, 9, 255, 256, 700, 5000] {
                    let palette: Vec<_> = (0..colours).map(|_| random()).collect();
                    let mut last = 0;
                    let pixels: Vec<_> = (0..width * height)
                        .map(|_| {
                            if random() % run == 0 {
                                last = random() % colours;
                            }
                            palette[last as usize]
                        })
                        .collect();
                    let mut data = vec![];
                    encoder.write(&pixels, width, &format, &mut data);
                    let (length, data) = data.split_at(4);
                    assert_eq!(length, (data.len() as u32).to_be_bytes());
                    assert!(decoder.read(data, width, height) == pixels);
                }
            }
        }
        // Packed, and runs of few and of many colours
        for kinds in [
            0..=0,
            1..=1,
            2..=2,
            3..=4,
            5..=16,
            128..=128,
            130..=140,
            200..=255,
        ] {
            let is_found = decoder.kinds.iter().any(|kind| kinds.contains(kind));
            assert!(is_found, "no tile of the kinds {kinds:?}");
        }
        assert!(
            decoder
                .kinds
                .iter()
                .all(|kind| !(17..128).contains(kind) && *kind != 129)
        );
    }

    #[test]
    fn lengths_have_a_last_byte_below_255() {
        for (length, expected) in [
            (1, &[0][..]),
            (255, &[254]),
            (256, &[255, 0]),
            (511, &[255, 255, 0]),
        ] {
            let mut bytes = vec![];
            write_length(length, &mut bytes);
            assert_eq!(bytes, expected);
        }
    }
}
