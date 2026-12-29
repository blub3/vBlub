//! Pixels of targets, between the card's memory and the formats of the device

use ash::vk;
use vblub_radeon::draw::{ColorFormat, Depth, DepthFormat, Layout, MicroTiling, Swap, Target};
use vblub_radeon::tiling::Tiling;

use crate::Memory;
use crate::gpu::DepthFormats;

/// The part of a picture in the card's memory that a draw can change, as it was
/// there before
pub(crate) struct Surface {
    address: u32,
    tiling: Tiling,
    /// Of a pixel
    bytes: usize,
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    /// Bytes from the picture's address to those in `contents`
    start: u32,
    contents: Vec<u8>,
    /// How the bytes in the memory differ from those in `contents`
    swap: Swap,
}

/// Left, top, width and height
pub(crate) type Rectangle = [u32; 4];

impl Surface {
    pub fn read(
        address: u32,
        layout: Layout,
        bytes: u32,
        pitch: u32,
        [left, top, width, height]: Rectangle,
        memory: &mut dyn Memory,
    ) -> Self {
        let tiling = Tiling::new(layout, bytes, pitch.wrapping_mul(bytes));
        let lines = tiling.lines(top, top + height);
        let mut contents = vec![0; lines.len()];
        memory.read(address.wrapping_add(lines.start), &mut contents);
        let swap = if memory.is_on_card(address) {
            Swap::None
        } else {
            layout.swap
        };
        swap.bytes(&mut contents);
        Self {
            address,
            tiling,
            bytes: bytes as usize,
            left,
            top,
            width,
            height,
            start: lines.start,
            contents,
            swap,
        }
    }

    pub fn write(&mut self, memory: &mut dyn Memory) {
        self.swap.bytes(&mut self.contents);
        memory.write(self.address.wrapping_add(self.start), &self.contents);
    }

    /// Calls `each` with all pixels line by line.
    fn pixels(&mut self, mut each: impl FnMut(&mut [u8])) {
        let bytes = self.bytes;
        self.runs(|run| run.chunks_exact_mut(bytes).for_each(&mut each));
    }

    /// Like [`pixels`](Self::pixels), with those together that are next to each
    /// other
    fn runs(&mut self, mut each: impl FnMut(&mut [u8])) {
        // For pixels that a strange pitch puts elsewhere
        let mut nowhere = [0; 16];
        for y in self.top..self.top + self.height {
            let mut x = self.left;
            let end = self.left + self.width;
            while x < end {
                let count = self.tiling.run(x).min(end - x);
                let at = self.tiling.offset(x, y).wrapping_sub(self.start) as usize;
                let run = count as usize * self.bytes;
                match at
                    .checked_add(run)
                    .and_then(|end| self.contents.get_mut(at..end))
                {
                    Some(run) => each(run),
                    None => (x..x + count).for_each(|x| {
                        let at = self.tiling.offset(x, y).wrapping_sub(self.start) as usize;
                        let end = at.saturating_add(self.bytes);
                        let pixel = self.contents.get_mut(at..end);
                        each(pixel.unwrap_or(&mut nowhere[..self.bytes]));
                    }),
                }
                x += count;
            }
        }
    }
}

/// Bits of the components, from the lowest on
fn widths(format: ColorFormat) -> &'static [u32] {
    match format {
        ColorFormat::Argb1555 => &[5, 5, 5, 1],
        ColorFormat::Rgb565 => &[5, 6, 5],
        ColorFormat::Argb8888 => &[8; 4],
        ColorFormat::Argb32323232 => &[32; 4],
        ColorFormat::I8 => &[8],
        ColorFormat::Argb16161616 => &[16; 4],
        ColorFormat::Uv88 => &[8; 2],
        ColorFormat::Argb4444 => &[4; 4],
    }
}

/// Bytes stay bytes, and colors of 16 bits stay as they are if the device
/// [packs](crate::gpu::Shared::packs_colors) them. All others become floats, as devices
/// blend few formats, and get rounded when they go back.
pub(crate) fn color_format(target: &Target, packs: bool) -> vk::Format {
    if widths(target.format)[0] == 8 {
        return vk::Format::R8G8B8A8_UNORM;
    }
    let is_usual = target.components.map(|channel| channel as usize) == BLUE_FIRST;
    match target.format {
        ColorFormat::Argb1555 if packs && is_usual => vk::Format::A1R5G5B5_UNORM_PACK16,
        ColorFormat::Rgb565 if packs && is_usual => vk::Format::R5G6B5_UNORM_PACK16,
        _ => vk::Format::R32G32B32A32_SFLOAT,
    }
}

pub(crate) fn is_kept_as_floats(target: &Target, packs: bool) -> bool {
    color_format(target, packs) == vk::Format::R32G32B32A32_SFLOAT
}

/// Whether the device has the same bits as the card
pub(crate) fn is_packed(format: vk::Format) -> bool {
    [
        vk::Format::A1R5G5B5_UNORM_PACK16,
        vk::Format::R5G6B5_UNORM_PACK16,
    ]
    .contains(&format)
}

/// Between the card's bytes, which begin with the lower one, and those of the device,
/// which are in the order of this computer
#[inline]
fn copy_packed(from: &[u8], to: &mut [u8]) {
    let pixels = from.as_chunks::<2>().0.iter().zip(to.as_chunks_mut().0);
    pixels.for_each(|(from, to)| *to = u16::from_le_bytes(*from).to_ne_bytes());
}

/// Bits of red, green, blue and alpha, and none for those without a place
pub(crate) fn channel_widths(target: &Target) -> [u8; 4] {
    let mut all = [0; 4];
    for (&width, channel) in widths(target.format).iter().zip(target.components) {
        all[channel as usize] = width as u8;
    }
    all
}

/// The order of the channels in nearly all targets, which gets a faster way
const BLUE_FIRST: [usize; 4] = [2, 1, 0, 3];

#[inline]
fn swap_red_and_blue(from: &[u8], to: &mut [u8]) {
    let pixels = from
        .as_chunks::<4>()
        .0
        .iter()
        .zip(to.as_chunks_mut::<4>().0);
    for (&[a, b, c, d], to) in pixels {
        *to = [c, b, a, d];
    }
}

fn bits_of(pixel: &[u8]) -> u128 {
    let bytes = pixel.iter().rev();
    bytes.fold(0, |bits, byte| bits << 8 | u128::from(*byte))
}

/// Adds the pixels to `to`, in the format above. Channels without a place are
/// zero, or one for alpha.
pub(crate) fn decode_color(target: &Target, packs: bool, surface: &mut Surface, to: &mut Vec<u8>) {
    if is_packed(color_format(target, packs)) {
        let mut at = to.len();
        to.resize(at + surface.width as usize * surface.height as usize * 2, 0);
        surface.runs(|run| {
            copy_packed(run, &mut to[at..]);
            at += run.len();
        });
        return;
    }
    let widths = widths(target.format);
    let places = target.components.map(|channel| channel as usize);
    if widths == [8; 4] && places == BLUE_FIRST {
        let mut at = to.len();
        to.resize(at + surface.width as usize * surface.height as usize * 4, 0);
        surface.runs(|run| {
            swap_red_and_blue(run, &mut to[at..]);
            at += run.len();
        });
        return;
    }
    if widths[0] == 8 {
        surface.pixels(|pixel| {
            let mut color = [0, 0, 0, 255];
            for (value, &channel) in pixel.iter().zip(&places) {
                color[channel] = *value;
            }
            to.extend(color);
        });
        return;
    }
    surface.pixels(|pixel| {
        let mut bits = bits_of(pixel);
        let mut color = [0.0, 0.0, 0.0, 1.0_f32];
        for (&width, &channel) in widths.iter().zip(&places) {
            let most = (1_u64 << width) - 1;
            let value = bits as u64 & most;
            color[channel] = match (target.float, width) {
                (true, 32) => f32::from_bits(value as u32),
                (true, _) => from_half(value as u32),
                _ => (value as f64 / most as f64) as f32,
            };
            bits >>= width;
        }
        to.extend(color.iter().flat_map(|value| value.to_ne_bytes()));
    });
}

pub(crate) fn encode_color(target: &Target, packs: bool, from: &[u8], surface: &mut Surface) {
    if is_packed(color_format(target, packs)) {
        let mut from = from;
        surface.runs(|run| {
            copy_packed(from, run);
            from = &from[run.len().min(from.len())..];
        });
        return;
    }
    let widths = widths(target.format);
    let places = target.components.map(|channel| channel as usize);
    if widths == [8; 4] && places == BLUE_FIRST {
        let mut from = from;
        surface.runs(|run| {
            swap_red_and_blue(from, run);
            from = &from[run.len().min(from.len())..];
        });
        return;
    }
    if widths[0] == 8 {
        let mut colors = from.as_chunks::<4>().0.iter();
        surface.pixels(|pixel| {
            let Some(color) = colors.next() else { return };
            for (value, &channel) in pixel.iter_mut().zip(&places) {
                *value = color[channel];
            }
        });
        return;
    }
    let mut colors = from.as_chunks::<4>().0.as_chunks::<4>().0.iter();
    surface.pixels(|pixel| {
        let Some(color) = colors.next() else { return };
        let color = color.map(f32::from_ne_bytes);
        let old = bits_of(pixel);
        let mut bits = 0;
        let mut shift = 0;
        for (&width, &channel) in widths.iter().zip(&places) {
            let value = color[channel];
            let value = match (target.float, width) {
                // What is no number has many forms, and the way through the device
                // changes them. So those that were there before stay.
                (true, 32) => match (old >> shift) as u32 {
                    old if value.is_nan() && f32::from_bits(old).is_nan() => old,
                    _ => value.to_bits(),
                },
                (true, _) => match (old >> shift) as u32 & 0xffff {
                    old if value.is_nan() && from_half(old).is_nan() => old,
                    _ => to_half(value),
                },
                _ => {
                    let most = ((1_u64 << width) - 1) as f64;
                    (f64::from(value).clamp(0.0, 1.0) * most).round() as u32
                }
            };
            bits |= u128::from(value) << shift;
            shift += width;
        }
        let bytes = bits.to_le_bytes();
        pixel.copy_from_slice(&bytes[..pixel.len()]);
    });
}

/// Puts colors from the device into the card's memory, one line of tiles after the
/// other. Old pixels are only read in tiles that keep some of them. Returns `false`,
/// and does nothing, if the way through a [`Surface`] is needed: for colors that get
/// calculated, and for pictures that do not consist of whole tiles.
pub(crate) fn write_colors(
    target: &Target,
    packs: bool,
    from: &[u8],
    [left, top, width, height]: Rectangle,
    memory: &mut dyn Memory,
) -> bool {
    let is_packed = is_packed(color_format(target, packs));
    let places = target.components.map(|channel| channel as usize);
    let bytes = target.format.bytes();
    let tiling = Tiling::new(target.layout, bytes, target.pitch.wrapping_mul(bytes));
    // Pixels and lines of a tile, or of a block without them
    let [across, down] = [tiling.line_unit() / bytes, tiling.height_unit()];
    let is_simple = is_packed || target.format == ColorFormat::Argb8888 && places == BLUE_FIRST;
    let has_samples = matches!(target.layout.micro_tiled, MicroTiling::Samples(_));
    let right = left.saturating_add(width);
    let count = width as usize * height as usize * bytes as usize;
    if !is_simple
        || has_samples
        || target.layout.swap != Swap::None
        || !target.pitch.is_multiple_of(across)
        || right > target.pitch
        || count == 0
        || from.len() < count
    {
        return false;
    }

    let tile = across * down * bytes;
    let tiles = left / across..right.div_ceil(across);
    let first = tiles.start * tile;
    // The order of the blocks in a tile is another one in every second line of
    // tiles, and then the same again.
    let known = height.min(2 * down);
    let starts = || {
        let next = |x: &u32| Some(x + tiling.run(*x).min(right - x)).filter(|x| *x < right);
        std::iter::successors(Some(left), next)
    };
    let runs: Vec<u32> = (top..top + known)
        .flat_map(|y| starts().map(move |x| (x, y)))
        .map(|(x, y)| tiling.offset(x, y) - tiling.lines(y, y + 1).start - first)
        .collect();
    let lengths: Vec<usize> = starts()
        .map(|x| (tiling.run(x).min(right - x) * bytes) as usize)
        .collect();

    let mut contents = vec![0; (tiles.len() as u32 * tile) as usize];
    let mut lines = from.chunks_exact((width * bytes) as usize);
    let mut y = top;
    while y < top + height {
        let end = (y / down * down + down).min(top + height);
        let start = tiling.lines(y, y + 1).start.wrapping_add(first);
        let address = target.address.wrapping_add(start);
        if end - y < down {
            memory.read(address, &mut contents);
        } else {
            let mut read = |n: u32| {
                let at = (n - tiles.start) * tile;
                let old = &mut contents[at as usize..][..tile as usize];
                memory.read(address.wrapping_add(at), old);
            };
            if left % across != 0 {
                read(tiles.start);
            }
            if right % across != 0 {
                read(tiles.end - 1);
            }
        }
        for (y, mut line) in (y..end).zip(&mut lines) {
            let n = ((y - top) % known) as usize * lengths.len();
            for (&at, &length) in runs[n..].iter().zip(&lengths) {
                let (run, rest) = line.split_at(length);
                line = rest;
                let to = &mut contents[at as usize..][..length];
                if !is_packed {
                    swap_red_and_blue(run, to);
                } else if length == 32 {
                    // Nearly always. A copy whose size is known is much faster.
                    copy_packed(&run[..32], &mut to[..32]);
                } else {
                    copy_packed(run, to);
                }
            }
        }
        memory.write(address, &contents);
        y = end;
    }
    true
}

/// Floats with 5 bits of exponent and 10 of mantissa. Too large ones become
/// infinite. All others that [`from_half`] gives stay the same, as pixels that no
/// draw changes take this way too.
fn to_half(value: f32) -> u32 {
    let bits = value.to_bits();
    let sign = bits >> 16 & 0x8000;
    let magnitude = bits & 0x7fff_ffff;
    sign | match magnitude {
        ..0x3880_0000 => (f32::from_bits(magnitude) * SMALLEST).round() as u32,
        0x3880_0000..0x4780_0000 => ((magnitude - 0x3800_0000 + 0x1000) >> 13).min(0x7c00),
        0x7f80_0001.. => 0x7e00,
        _ => 0x7c00,
    }
}

/// How often the smallest half is in 1
const SMALLEST: f32 = (1 << 24) as f32;

fn from_half(bits: u32) -> f32 {
    let magnitude = match bits & 0x7fff {
        small @ ..0x400 => (small as f32 / SMALLEST).to_bits(),
        rest @ 0x400..0x7c00 => (rest << 13) + 0x3800_0000,
        rest => 0x7f80_0000 | rest << 13,
    };
    f32::from_bits(magnitude | (bits & 0x8000) << 16)
}

const MOST: f64 = ((1 << 24) - 1) as f64;

/// The card compares depths as integers, but a device with floats has more exact
/// ones. So an integer has to become the float that it was made of, or a second draw
/// at the same place would be in front of the first one or behind it. From 0.5 on,
/// all floats are multiples of 2^-24, and nearly each integer has just one of them.
/// Below, there are more floats, and only the multiples come back.
fn depth_to_float(depth: u32) -> f32 {
    let multiple = depth + u32::from(depth > 1 << 23);
    multiple as f32 / (1 << 24) as f32
}

fn depth_from_float(depth: f32) -> u32 {
    (f64::from(depth).clamp(0.0, 1.0) * MOST).round() as u32
}

/// Of a pixel in the card's memory
pub(crate) fn depth_bytes(depth: &Depth) -> u32 {
    match depth.format {
        DepthFormat::Integer16 | DepthFormat::Float16 { .. } => 2,
        DepthFormat::Integer24Stencil8 | DepthFormat::Stencil8Integer24 => 4,
    }
}

/// The device's format, and bytes of the depth of a pixel in copies
pub(crate) fn depth_format(depth: &Depth, known: DepthFormats) -> Option<(vk::Format, usize)> {
    match (depth.format, known) {
        (DepthFormat::Integer16, _) => Some((vk::Format::D16_UNORM, 2)),
        (DepthFormat::Float16 { .. }, _) => None,
        (DepthFormat::Integer24Stencil8 | DepthFormat::Stencil8Integer24, known) => match known {
            DepthFormats::Integer24 => Some((vk::Format::D24_UNORM_S8_UINT, 4)),
            DepthFormats::Float32 => Some((vk::Format::D32_SFLOAT_S8_UINT, 4)),
        },
    }
}

/// How far a pixel has to turn to the left until the stencil is in its lower bits
fn stencil_turn(format: DepthFormat) -> u32 {
    match format {
        DepthFormat::Stencil8Integer24 => 8,
        _ => 0,
    }
}

/// Adds the depth of all pixels, and then the stencil of all if there is one.
pub(crate) fn decode_depth(
    format: DepthFormat,
    known: DepthFormats,
    surface: &mut Surface,
    to: &mut Vec<u8>,
) {
    let turn = stencil_turn(format);
    let mut stencil = Vec::new();
    surface.pixels(|pixel| match *pixel {
        [a, b, c, d] => {
            let pixel = u32::from_le_bytes([a, b, c, d]).rotate_left(turn);
            let depth = pixel >> 8;
            to.extend(match known {
                DepthFormats::Integer24 => depth.to_ne_bytes(),
                DepthFormats::Float32 => depth_to_float(depth).to_ne_bytes(),
            });
            stencil.push(pixel as u8);
        }
        [a, b] => to.extend(u16::from_le_bytes([a, b]).to_ne_bytes()),
        _ => {}
    });
    to.append(&mut stencil);
}

pub(crate) fn encode_depth(
    format: DepthFormat,
    known: DepthFormats,
    from: &[u8],
    surface: &mut Surface,
) {
    let turn = stencil_turn(format);
    if surface.bytes == 2 {
        let mut values = from.as_chunks::<2>().0.iter();
        surface.pixels(|pixel| {
            if let Some(value) = values.next() {
                pixel.copy_from_slice(&u16::from_ne_bytes(*value).to_le_bytes());
            }
        });
        return;
    }
    let count = surface.width as usize * surface.height as usize;
    let (depth, stencil) = from.split_at(count * 4);
    let mut values = depth.as_chunks::<4>().0.iter().zip(stencil);
    surface.pixels(|pixel| {
        let Some((depth, stencil)) = values.next() else {
            return;
        };
        let depth = match known {
            DepthFormats::Integer24 => u32::from_ne_bytes(*depth),
            DepthFormats::Float32 => depth_from_float(f32::from_ne_bytes(*depth)),
        };
        let value = (depth << 8 | u32::from(*stencil)).rotate_right(turn);
        pixel.copy_from_slice(&value.to_le_bytes());
    });
}

#[cfg(test)]
mod tests {
    use vblub_radeon::shader::fragment::Channel;

    use super::*;

    #[test]
    fn depths_stay_the_same() {
        for depth in 0..1 << 24 {
            assert_eq!(depth_from_float(depth_to_float(depth)), depth);
        }
        // Two floats share the integer of 0.5.
        let shared = 0.5 + f32::EPSILON / 2.0;
        assert_eq!(depth_from_float(shared), depth_from_float(0.5));
        for bits in 0.5_f32.to_bits()..=1.0_f32.to_bits() {
            let depth = f32::from_bits(bits);
            let back = depth_to_float(depth_from_float(depth));
            assert!(back == depth || depth == shared, "{depth}");
        }
        assert_eq!([0, 1 << 22].map(depth_to_float), [0.0, 0.25]);
    }

    /// Memory that knows what was read
    struct Plain {
        bytes: Vec<u8>,
        read: usize,
    }

    impl Memory for Plain {
        fn read(&mut self, address: u32, to: &mut [u8]) {
            self.read += to.len();
            to.copy_from_slice(&self.bytes[address as usize..][..to.len()]);
        }

        fn write(&mut self, address: u32, from: &[u8]) {
            self.bytes[address as usize..][..from.len()].copy_from_slice(from);
        }
    }

    fn target(format: ColorFormat, macro_tiled: bool, micro_tiled: MicroTiling) -> Target {
        Target {
            index: 0,
            address: 0x1000,
            pitch: 256,
            format,
            components: [Channel::Blue, Channel::Green, Channel::Red, Channel::Alpha],
            float: false,
            signed: [false; 4],
            layout: Layout {
                macro_tiled,
                micro_tiled,
                swap: Swap::None,
            },
        }
    }

    /// Both ways leave the same memory, whatever part of the picture is new.
    #[test]
    fn whole_tiles_are_like_single_pixels() {
        let mut random = 0x1234_5678_u32;
        let mut next = |below: u32| {
            random = random.wrapping_mul(0x0019_660d).wrapping_add(0x3c6e_f35f);
            (random >> 8) % below
        };
        let formats = [
            ColorFormat::Rgb565,
            ColorFormat::Argb1555,
            ColorFormat::Argb8888,
        ];
        let tiles = [MicroTiling::Linear, MicroTiling::Tiled, MicroTiling::Square];
        for n in 0..1800 {
            let format = formats[n % 3];
            let target = target(format, n / 3 % 2 == 0, tiles[n / 6 % 3]);
            let [left, top] = [next(256), next(120)];
            let mut area = [left, top, 1 + next(256 - left), 1 + next(120 - top)];
            if n % 5 == 0 {
                area = [0, 0, 256, 64];
            }
            let bytes = format.bytes();
            let old: Vec<u8> = (0..0x1000 + 256 * 128 * bytes + 0x1000)
                .map(|_| next(256) as u8)
                .collect();
            let from: Vec<u8> = (0..area[2] * area[3] * bytes)
                .map(|_| next(256) as u8)
                .collect();
            let mut slow = Plain {
                bytes: old,
                read: 0,
            };
            let mut fast = Plain {
                bytes: slow.bytes.clone(),
                read: 0,
            };
            let layout = target.layout;
            let mut surface =
                Surface::read(target.address, layout, bytes, target.pitch, area, &mut slow);
            encode_color(&target, true, &from, &mut surface);
            surface.write(&mut slow);
            assert!(write_colors(&target, true, &from, area, &mut fast));
            assert!(slow.bytes == fast.bytes, "{target:?} {area:?}");
            assert!(fast.read <= slow.read);
            if n % 5 == 0 {
                assert_eq!(fast.read, 0, "{target:?}");
            }
        }
    }

    /// These need the old pixels, or have another order.
    #[test]
    fn other_colors_are_left_alone() {
        let usual = target(ColorFormat::Argb8888, true, MicroTiling::Tiled);
        let mut memory = Plain {
            bytes: vec![0; 0x4_0000],
            read: 0,
        };
        let area = [0, 0, 64, 64];
        let mut strange_pitch = usual;
        strange_pitch.pitch = 100;
        let mut samples = usual;
        samples.layout.micro_tiled = MicroTiling::Samples(2);
        let floats = target(ColorFormat::Argb16161616, true, MicroTiling::Tiled);
        let mut red_first = usual;
        red_first.components.swap(0, 2);
        for target in [strange_pitch, samples, floats, red_first] {
            let from = vec![1; 64 * 64 * 16];
            assert!(!write_colors(&target, true, &from, area, &mut memory));
        }
        // Not packed on this device, so they are floats there.
        let floats = target(ColorFormat::Rgb565, true, MicroTiling::Tiled);
        let from = vec![1; 64 * 64 * 16];
        assert!(!write_colors(&floats, false, &from, area, &mut memory));
        assert!(!write_colors(&usual, true, &from, [0; 4], &mut memory));
        assert!(memory.bytes.iter().all(|byte| *byte == 0));
    }

    /// `cargo test --release -p vblub-radeon-vulkan --lib -- --ignored --nocapture`
    #[test]
    #[ignore = "measures"]
    fn time_of_both_ways() {
        for (format, size, pitch) in [
            (ColorFormat::Rgb565, [640, 480], 640),
            (ColorFormat::Rgb565, [1600, 1200], 1664),
            (ColorFormat::Argb8888, [1600, 1200], 1600),
        ] {
            let mut target = target(format, true, MicroTiling::Linear);
            target.pitch = pitch;
            let bytes = format.bytes();
            let mut memory = Plain {
                bytes: vec![0; (0x1000 + pitch * (size[1] + 16) * bytes) as usize],
                read: 0,
            };
            let area = [0, 0, size[0], size[1]];
            let from = vec![1; (size[0] * size[1] * bytes) as usize];
            let mut best = [f64::MAX; 2];
            for n in 0..400 {
                let start = std::time::Instant::now();
                if n % 2 == 0 {
                    let layout = target.layout;
                    let mut surface =
                        Surface::read(0x1000, layout, bytes, pitch, area, &mut memory);
                    encode_color(&target, true, &from, &mut surface);
                    surface.write(&mut memory);
                } else {
                    assert!(write_colors(&target, true, &from, area, &mut memory));
                }
                best[n % 2] = best[n % 2].min(start.elapsed().as_secs_f64() * 1e3);
            }
            println!(
                "{format:?} {size:?}: {:.2} ms, now {:.2} ms",
                best[0], best[1]
            );
        }
    }

    #[test]
    fn halves_stay_the_same() {
        // All but those that are no numbers
        for bits in (0..=0x7c00).chain(0x8000..=0xfc00) {
            assert_eq!(to_half(from_half(bits)), bits, "{bits:#x}");
        }
        assert_eq!(from_half(0x3555), 0.333_251_95);
        assert_eq!([1e-9, 1e9].map(to_half), [0, 0x7c00]);
    }
}
