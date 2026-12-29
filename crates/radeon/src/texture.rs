//! Where the parts of a texture are in memory, and what colors they contain
//! (R5xx guide, chapter 4 and `TX_FORMAT1`)
//!
//! Levels follow each other from the largest to the smallest. Each has all of
//! its layers or faces.

use std::error::Error;
use std::fmt;

use crate::draw::{Layout, Texture, TextureFormat, TextureSource, YuvConversion};
use crate::spirv::TextureKind;
use crate::tiling::Tiling;

/// A mipmap level in memory
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Level {
    /// Bytes from the texture's address to the level, or to that of its first face
    pub offset: u64,
    /// In texels
    pub width: u32,
    pub height: u32,
    /// Layers of a volume, or faces of a cube
    pub layers: u32,
    /// Bytes of a line of blocks, and of a layer
    pub pitch: u32,
    pub layer_bytes: u64,
    /// Small levels have no macro tiles.
    pub layout: Layout,
}

impl Level {
    /// With all layers
    pub fn bytes(&self) -> u64 {
        self.layer_bytes * u64::from(self.layers)
    }
}

/// One layer or face of a level
#[derive(Clone, Debug, PartialEq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pub colors: Colors,
}

/// Red, green, blue and alpha of each texel, line by line, as the fragment
/// program gets them
#[derive(Clone, Debug, PartialEq)]
pub enum Colors {
    /// From 0 to 1, in 255 steps
    Bytes(Vec<[u8; 4]>),
    /// For all textures that this does not suffice for
    Floats(Vec<[f32; 4]>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextureError {
    /// The texture does not have this level or layer.
    Absent,
    /// No public document describes the bits.
    Undocumented(TextureFormat),
}

impl fmt::Display for TextureError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Absent => write!(f, "the texture has no such part"),
            Self::Undocumented(format) => write!(f, "texels of the kind {format:?} are unknown"),
        }
    }
}

impl Error for TextureError {}

/// More than registers can ask for
const MAX_LEVELS: u32 = 16;

impl Texture {
    /// The levels in memory, the largest first
    pub fn levels(&self) -> impl Iterator<Item = Level> {
        let mut offset = 0;
        (0..self.levels.min(MAX_LEVELS)).map(move |n| {
            let level = self.level(n, offset);
            offset += match self.faces_apart {
                Some(_) => level.layer_bytes,
                None => level.bytes(),
            };
            level
        })
    }

    fn level(&self, n: u32, offset: u64) -> Level {
        let (bytes, texels) = self.format.block();
        let smaller = |size: u32| (size >> n).max(1);
        let [width, height] = [self.width, self.height].map(smaller);
        let mut layout = self.layout;
        let tiling = Tiling::new(layout, bytes, 0);
        // Levels that are smaller than a macro tile have none. (Mesa,
        // r300_texture_desc.c, where that needs more than one tile on the first
        // R300. But ATI's driver for Mac OS X uses exactly one there, for levels
        // and for targets that become textures.)
        let line = self.pitch.map_or(width, smaller);
        let columns = line.div_ceil(texels) * bytes;
        let is_small = columns < tiling.line_unit() || height < tiling.height_unit() * texels;
        layout.macro_tiled &= !is_small;

        let tiling = Tiling::new(layout, bytes, 0);
        // Whoever uses levels, layers or faces needs powers of two. (Mesa)
        let mut rows = height;
        if self.levels > 1 || self.kind != TextureKind::Plane {
            rows = rows.next_power_of_two();
        }
        let rows = rows.div_ceil(texels).next_multiple_of(tiling.height_unit());
        let pitch = columns.next_multiple_of(tiling.line_unit());
        Level {
            offset,
            width,
            height,
            layers: match self.kind {
                TextureKind::Plane => 1,
                TextureKind::Volume => smaller(self.depth),
                TextureKind::Cube => 6,
            },
            pitch,
            layer_bytes: u64::from(pitch) * u64::from(rows),
            layout,
        }
    }

    /// How many bytes from its address on the texture has, with all levels,
    /// faces and layers
    pub fn size(&self) -> u64 {
        let Some(step) = self.faces_apart else {
            return self.levels().map(|level| level.bytes()).sum();
        };
        let face = self.levels().map(|level| level.layer_bytes).sum::<u64>();
        u64::from(step) * 5 + face
    }

    /// The colors of a layer or face of a level. `contents` are the bytes from
    /// the texture's address on. Those that are missing count as zero.
    pub fn decode(&self, contents: &[u8], level: u32, layer: u32) -> Result<Picture, TextureError> {
        let level = self.levels().nth(level as usize);
        let level = level.filter(|level| layer < level.layers);
        let level = level.ok_or(TextureError::Absent)?;
        if self.format == TextureFormat::DepthFloat24 {
            return Err(TextureError::Undocumented(self.format));
        }
        let step = self.faces_apart.map_or(level.layer_bytes, u64::from);
        let start = level.offset + step * u64::from(layer);
        let contents = usize::try_from(start)
            .ok()
            .and_then(|at| contents.get(at..));
        let blocks = Blocks {
            contents: contents.unwrap_or(&[]),
            tiling: Tiling::new(level.layout, self.format.block().0, level.pitch),
            bytes: self.format.block().0,
            lanes: level.layout.swap.lanes() as usize,
        };
        let colors = if self.has_bytes() {
            let quantize = |color: [u8; 4]| self.select(color, 0, 255);
            Colors::Bytes(match self.format {
                TextureFormat::Dxt1 | TextureFormat::Dxt3 | TextureFormat::Dxt5 => {
                    blocks.compressed(&level, self.format, quantize)
                }
                TextureFormat::Vyuy422 | TextureFormat::Yvyu422 => {
                    blocks.pairs(&level, self.format, |yuv| {
                        self.convert_yuv(yuv).map(to_byte)
                    })
                }
                TextureFormat::Avyu444 | TextureFormat::Y8 => {
                    blocks.texels(&level, |bits| self.luminance(bits).map(to_byte))
                }
                TextureFormat::X8Y8Z8W8 => blocks.four_bytes(&level, self.swizzle),
                format => {
                    let widths = format.widths();
                    blocks.texels(&level, |bits| {
                        quantize(components(widths, bits, |value, width| {
                            let max = (1 << width) - 1;
                            ((value * 255 + max / 2) / max) as u8
                        }))
                    })
                }
            })
        } else {
            let finish = |color| self.without_gamma(self.select(color, 0.0, 1.0));
            Colors::Floats(match self.format {
                TextureFormat::Dxt1 | TextureFormat::Dxt3 | TextureFormat::Dxt5 => {
                    let finish = |color: [u8; 4]| finish(color.map(|part| f32::from(part) / 255.0));
                    blocks.compressed(&level, self.format, finish)
                }
                TextureFormat::Vyuy422 | TextureFormat::Yvyu422 => {
                    blocks.pairs(&level, self.format, |yuv| self.convert_yuv(yuv))
                }
                TextureFormat::Avyu444 | TextureFormat::Y8 => {
                    blocks.texels(&level, |bits| self.luminance(bits))
                }
                _ => blocks.texels(&level, |bits| finish(self.components(bits))),
            })
        };
        Ok(Picture {
            width: level.width,
            height: level.height,
            colors,
        })
    }

    /// The color outside of the texture
    pub fn border_color(&self) -> [f32; 4] {
        let bits = u128::from(self.border);
        match self.format {
            TextureFormat::Avyu444 | TextureFormat::Y8 => self.luminance(bits),
            // "Should be AVYU for all YUV formats", says the R5xx guide about
            // `TX_CHROMA_KEY`. Guess: here too.
            TextureFormat::Vyuy422 | TextureFormat::Yvyu422 => self.convert_avyu(bits),
            // Guess: those without a place for a whole texel have 8 bits for
            // each component.
            format if !matches!(format.block(), (1..=4, 1)) => {
                let [blue, green, red, alpha] =
                    components(&[8; 4], bits, |value, _| value as f32 / 255.0);
                let color = sources([red, green, blue, alpha], format);
                self.without_gamma(self.select(color, 0.0, 1.0))
            }
            _ => self.without_gamma(self.select(self.components(bits), 0.0, 1.0)),
        }
    }

    /// The color that [`decode`](Self::decode) gives for a texel with these bits, if
    /// the color alone says that the texel has them
    pub fn key_color(&self, bits: u32) -> Option<[f32; 4]> {
        let (bytes, texels) = self.format.block();
        if !self.has_bytes() || bytes > 4 || texels != 1 {
            return None;
        }
        let color = |bits| {
            let texel = Self {
                border: bits,
                ..*self
            };
            texel
                .border_color()
                .map(|value| (value * 255.0).round() / 255.0)
        };
        let key = color(bits);
        // The fragment program may get only some of the components.
        (0..bytes * 8)
            .all(|bit| color(bits ^ 1 << bit) != key)
            .then_some(key)
    }

    /// Whether [`decode`](Self::decode) gives [`Colors::Bytes`]
    pub fn has_bytes(&self) -> bool {
        use TextureFormat as F;
        match self.format {
            F::Avyu444 | F::Vyuy422 | F::Yvyu422 => self.yuv != YuvConversion::Unclamped,
            F::Y8 => true,
            F::Dxt1 | F::Dxt3 | F::Dxt5 => !self.gamma,
            format => format.is_small() && !self.gamma && !self.signed.contains(&true),
        }
    }

    fn select<T: Copy>(&self, components: [T; 4], zero: T, one: T) -> [T; 4] {
        self.swizzle.map(|source| match source {
            TextureSource::Component(n) => components[n as usize & 3],
            TextureSource::Zero => zero,
            TextureSource::One => one,
        })
    }

    /// Guess: the curve is that of sRGB, as Mesa uses the bit for such textures.
    fn without_gamma(&self, [red, green, blue, alpha]: [f32; 4]) -> [f32; 4] {
        // "Only apply to 8bit or less components"
        if !self.gamma || !self.format.is_small() {
            return [red, green, blue, alpha];
        }
        let [red, green, blue] = [red, green, blue].map(|value| {
            if value <= 0.040_45 {
                value / 12.92
            } else {
                ((value + 0.055) / 1.055).powf(2.4)
            }
        });
        [red, green, blue, alpha]
    }

    fn components(&self, bits: u128) -> [f32; 4] {
        use TextureFormat as F;
        let part = |n: u32, width: u32| (bits >> (n * width)) as u32;
        let float = |count: u32, width: u32, value: fn(u32) -> f32| {
            std::array::from_fn(|n| {
                let n = n as u32;
                if n < count {
                    value(part(n, width))
                } else {
                    0.0
                }
            })
        };
        match self.format {
            F::Float16 => float(1, 16, from_half),
            F::Float16x2 => float(2, 16, from_half),
            F::Float16x4 => float(4, 16, from_half),
            F::Float32 => float(1, 32, f32::from_bits),
            F::Float32x2 => float(2, 32, f32::from_bits),
            F::Float32x4 => float(4, 32, f32::from_bits),
            _ => {
                let mut signed = self.signed.iter();
                components(self.format.widths(), bits, |value, width| {
                    let is_signed = signed.next() == Some(&true);
                    if is_signed && width > 1 {
                        // The lowest number is as much as the one above it.
                        let shift = 32 - width;
                        let value = (value << shift) as i32 >> shift;
                        (value as f32 / ((1 << (width - 1)) - 1) as f32).max(-1.0)
                    } else {
                        value as f32 / ((1 << width) - 1) as f32
                    }
                })
            }
        }
    }

    /// Texels with a whole color, or with only brightness. Signs and the sources
    /// of channels do not matter for them.
    fn luminance(&self, bits: u128) -> [f32; 4] {
        if self.format == TextureFormat::Avyu444 {
            return self.convert_avyu(bits);
        }
        let value = (bits & 0xff) as f32 / 255.0;
        // Guess
        [value, value, value, 1.0]
    }

    fn convert_avyu(&self, bits: u128) -> [f32; 4] {
        let [u, y, v, alpha] = components(&[8; 4], bits, |value, _| value as u8);
        let [red, green, blue, _] = self.convert_yuv([y, u, v]);
        [red, green, blue, f32::from(alpha) / 255.0]
    }

    /// Guess: the usual conversion, ITU-R BT.601 with brightness from 16 to 235.
    /// Without one, channels are in the order that Mesa expects of such
    /// textures: U, Y, V.
    fn convert_yuv(&self, [y, u, v]: [u8; 3]) -> [f32; 4] {
        if self.yuv == YuvConversion::None {
            let [red, green, blue] = [u, y, v].map(|part| f32::from(part) / 255.0);
            return [red, green, blue, 1.0];
        }
        let y = (f32::from(y) - 16.0) / 219.0;
        let [u, v] = [u, v].map(|part| (f32::from(part) - 128.0) / 224.0);
        let color = [
            y + 1.402 * v,
            y - 0.344_136 * u - 0.714_136 * v,
            y + 1.772 * u,
        ];
        let [red, green, blue] = if self.yuv == YuvConversion::Clamped {
            color.map(|part| part.clamp(0.0, 1.0))
        } else {
            color
        };
        [red, green, blue, 1.0]
    }
}

impl TextureFormat {
    /// Whether no component has more than 8 bits
    fn is_small(self) -> bool {
        match self {
            Self::Dxt1 | Self::Dxt3 | Self::Dxt5 | Self::Vyuy422 | Self::Yvyu422 => true,
            _ => matches!(self.widths().iter().max(), Some(..=8)),
        }
    }

    /// Bits of the components, from the lowest on, if they are integers
    fn widths(self) -> &'static [u32] {
        match self {
            Self::X8 | Self::Y8 => &[8],
            Self::X16 | Self::Mpeg16 => &[16],
            Self::X4Y4 => &[4, 4],
            Self::X8Y8 => &[8, 8],
            Self::X16Y16 | Self::Mpeg16x2 => &[16, 16],
            Self::X3Y3Z2 => &[2, 3, 3],
            Self::X5Y6Z5 => &[5, 6, 5],
            Self::X6Y5Z5 => &[5, 5, 6],
            Self::X11Y11Z10 => &[10, 11, 11],
            Self::X10Y11Z11 => &[11, 11, 10],
            Self::X4Y4Z4W4 => &[4; 4],
            Self::X1Y5Z5W5 => &[5, 5, 5, 1],
            Self::X8Y8Z8W8 | Self::Avyu444 => &[8; 4],
            Self::X2Y10Z10W10 => &[10, 10, 10, 2],
            Self::X16Y16Z16W16 => &[16; 4],
            _ => &[],
        }
    }
}

/// Splits a texel. Components that it does not have are zero.
fn components<T: Default>(
    widths: &[u32],
    bits: u128,
    mut convert: impl FnMut(u32, u32) -> T,
) -> [T; 4] {
    let mut rest = bits;
    let mut widths = widths.iter();
    std::array::from_fn(|_| {
        let Some(&width) = widths.next() else {
            return T::default();
        };
        let value = rest as u32 & ((1 << width) - 1);
        rest >>= width;
        convert(value, width)
    })
}

fn to_byte(value: f32) -> u8 {
    (value * 255.0).round() as u8
}

/// A number with 1 bit for the sign, 5 for the exponent and 10 for the rest
/// ("S10E5"). Guess: the largest exponent means infinity and the like, as usual.
fn from_half(bits: u32) -> f32 {
    let sign = (bits & 0x8000) << 16;
    let rest = bits & 0x3ff;
    let magnitude = match bits >> 10 & 0x1f {
        0 => rest as f32 / (1 << 24) as f32,
        0x1f => f32::from_bits(0x7f80_0000 | rest << 13),
        exponent => f32::from_bits((exponent + 112) << 23 | rest << 13),
    };
    f32::from_bits(magnitude.to_bits() | sign)
}

/// A layer in memory
struct Blocks<'a> {
    contents: &'a [u8],
    tiling: Tiling,
    /// Bytes of a block
    bytes: u32,
    /// See `Swap::lanes`
    lanes: usize,
}

impl Blocks<'_> {
    fn block(&self, x: u32, y: u32) -> u128 {
        let at = self.tiling.offset(x, y) as usize;
        let count = self.bytes as usize;
        let mut bytes = [0; 16];
        if let (0, Some(from)) = (self.lanes, self.contents.get(at..at + count)) {
            bytes[..count].copy_from_slice(from);
        } else {
            for (n, byte) in bytes[..count].iter_mut().enumerate() {
                let from = self.contents.get((at + n) ^ self.lanes);
                *byte = from.copied().unwrap_or(0);
            }
        }
        u128::from_le_bytes(bytes)
    }

    fn texels<T>(&self, level: &Level, color: impl Fn(u128) -> [T; 4]) -> Vec<[T; 4]> {
        let places = (0..level.height).flat_map(|y| (0..level.width).map(move |x| (x, y)));
        places.map(|(x, y)| color(self.block(x, y))).collect()
    }

    /// The colors of texels with a byte for each component. Most textures have
    /// them, so this is a faster way than [`texels`](Self::texels).
    fn four_bytes(&self, level: &Level, swizzle: [TextureSource; 4]) -> Vec<[u8; 4]> {
        // Exchanged bytes stay within the texel.
        let order = swizzle.map(|source| match source {
            TextureSource::Component(n) => (n as usize & 3) ^ self.lanes,
            TextureSource::Zero => 4,
            TextureSource::One => 5,
        });
        // Compilers make several texels at once of an order that they know.
        match order {
            [2, 1, 0, 3] => self.reordered(level, |[a, b, c, d]| [c, b, a, d]),
            [1, 2, 3, 0] => self.reordered(level, |[a, b, c, d]| [b, c, d, a]),
            [2, 1, 0, 5] => self.reordered(level, |[a, b, c, _]| [c, b, a, 255]),
            [1, 2, 3, 5] => self.reordered(level, |[_, b, c, d]| [b, c, d, 255]),
            _ => self.reordered(level, |[a, b, c, d]| {
                let sources = [a, b, c, d, 0, 255, 0, 0];
                order.map(|n| sources[n & 7])
            }),
        }
    }

    /// `color` gets the bytes of a texel as they are in memory.
    fn reordered(&self, level: &Level, color: impl Fn([u8; 4]) -> [u8; 4]) -> Vec<[u8; 4]> {
        let mut colors = Vec::with_capacity(level.width as usize * level.height as usize);
        for y in 0..level.height {
            let mut x = 0;
            while x < level.width {
                let count = self.tiling.run(x).min(level.width - x);
                let at = self.tiling.offset(x, y) as usize;
                let run = self.contents.get(at..at + count as usize * 4);
                if let Some(run) = run {
                    colors.extend(run.as_chunks::<4>().0.iter().map(|texel| color(*texel)));
                } else {
                    // The part that is missing
                    colors.extend((x..x + count).map(|x| {
                        let at = self.tiling.offset(x, y) as usize;
                        let byte = |n| self.contents.get(at + n).copied().unwrap_or(0);
                        color([0, 1, 2, 3].map(byte))
                    }));
                }
                x += count;
            }
        }
        colors
    }

    /// Two neighbours share U and V.
    fn pairs<T>(
        &self,
        level: &Level,
        format: TextureFormat,
        color: impl Fn([u8; 3]) -> [T; 4],
    ) -> Vec<[T; 4]> {
        // Bytes with brightness and with the rest
        let [bright, other] = if format == TextureFormat::Vyuy422 {
            [0, 8]
        } else {
            [8, 0]
        };
        let places = (0..level.height).flat_map(|y| (0..level.width).map(move |x| (x, y)));
        let part = |x: u32, y: u32, shift: u32| (self.block(x, y) >> shift) as u8;
        places
            .map(|(x, y)| {
                let [u, v] = [x & !1, x | 1].map(|x| part(x, y, other));
                color([part(x, y, bright), u, v])
            })
            .collect()
    }

    fn compressed<T: Copy + Default>(
        &self,
        level: &Level,
        format: TextureFormat,
        color: impl Fn([u8; 4]) -> [T; 4],
    ) -> Vec<[T; 4]> {
        let [width, height] = [level.width, level.height];
        let mut colors = vec![[T::default(); 4]; width as usize * height as usize];
        for (x, y) in
            (0..height.div_ceil(4)).flat_map(|y| (0..width.div_ceil(4)).map(move |x| (x, y)))
        {
            let texels = decompress(self.block(x, y), format);
            for (n, texel) in (0..).zip(texels) {
                let (x, y) = (x * 4 + n % 4, y * 4 + n / 4);
                if x < width && y < height {
                    colors[(y * width + x) as usize] = color(texel);
                }
            }
        }
        colors
    }
}

/// Components of a compressed texel, from red, green, blue and alpha. The guides do
/// not tell their order. ATI's driver for Mac OS X takes them from these places for
/// DXT1 and DXT5, and Mesa for the R300 for all three.
fn sources<T: Copy>([red, green, blue, alpha]: [T; 4], format: TextureFormat) -> [T; 4] {
    match format {
        TextureFormat::Dxt5 => [alpha, blue, green, red],
        _ => [blue, green, red, alpha],
    }
}

/// The 16 texels of a compressed block (S3TC, as `GL_EXT_texture_compression_s3tc`
/// describes it), with their components as `sources` gives them
fn decompress(block: u128, format: TextureFormat) -> [[u8; 4]; 16] {
    let has_alpha = format != TextureFormat::Dxt1;
    let colors = if has_alpha { block >> 64 } else { block } as u64;
    let ends = [colors as u32 & 0xffff, colors as u32 >> 16];
    let [first, second] = ends.map(|end| {
        [(11, 31), (5, 63), (0, 31)].map(|(shift, max)| (end >> shift & max) * 255 / max)
    });
    let mix = |a: u32, b: u32| {
        let sum = a + b;
        let [red, green, blue] = [0, 1, 2].map(|n| ((first[n] * a + second[n] * b) / sum) as u8);
        [red, green, blue, 255]
    };
    let table = if has_alpha || ends[0] > ends[1] {
        [mix(1, 0), mix(0, 1), mix(2, 1), mix(1, 2)]
    } else {
        [mix(1, 0), mix(0, 1), mix(1, 1), [0; 4]]
    };

    let alpha = block as u64;
    let [low, high] = [alpha as u32 & 0xff, alpha as u32 >> 8 & 0xff];
    std::array::from_fn(|n| {
        let mut color = table[(colors >> (32 + n * 2) & 3) as usize];
        if format == TextureFormat::Dxt3 {
            color[3] = (alpha >> (n * 4) & 15) as u8 * 17;
        } else if format == TextureFormat::Dxt5 {
            let code = (alpha >> (16 + n * 3) & 7) as u32;
            color[3] = match code {
                0 => low,
                1 => high,
                _ if low > high => (low * (8 - code) + high * (code - 1)) / 7,
                6 => 0,
                7 => 255,
                _ => (low * (6 - code) + high * (code - 1)) / 5,
            } as u8;
        }
        sources(color, format)
    })
}
