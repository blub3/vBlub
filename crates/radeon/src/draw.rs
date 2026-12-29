//! What the card is asked to draw, as plain data.
//!
//! A [`Draw`] has everything for one call of a graphics API, apart from the
//! contents of textures and render targets, which it names by their address.
//! Primitives are already split into points, lines and triangles.

use std::error::Error;
use std::fmt;
use std::sync::Arc;

use crate::shader::fragment::{Channel, FragmentProgram};
use crate::shader::vertex::VertexProgram;
use crate::shader::{DecodeError, Problem};
use crate::spirv::{Compare, FragmentInterface, TextureKind, VertexInterface};

pub(crate) mod codes;
pub(crate) mod lines;
mod spread;
pub(crate) mod whole;

pub use spread::{Spread, spread};

/// Why something cannot be drawn
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DrawError {
    /// The vertex program cannot be decoded.
    VertexProgram(DecodeError),
    /// The fragment program cannot be decoded.
    FragmentProgram(DecodeError),
    /// A register has a value without a documented meaning.
    Reserved { register: &'static str, value: u32 },
    /// The card can do this, but we cannot.
    Unsupported(&'static str),
    /// The vertices have less data than the stream control registers say.
    ShortVertex,
}

impl DrawError {
    /// Says which kind of error it is. There is only a limited number of them, whatever
    /// a guest does.
    pub fn name(&self) -> &'static str {
        match self {
            Self::VertexProgram(error) | Self::FragmentProgram(error) => match error.problem {
                Problem::Reserved { field, .. } => field,
                Problem::Invalid(reason) => reason,
            },
            Self::Reserved { register, .. } => register,
            Self::Unsupported(what) => what,
            Self::ShortVertex => "vertices with too little data",
        }
    }

    pub(crate) fn reserved(register: &'static str, value: u32) -> Self {
        Self::Reserved { register, value }
    }
}

impl fmt::Display for DrawError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::VertexProgram(error) => write!(f, "vertex program: {error}"),
            Self::FragmentProgram(error) => write!(f, "fragment program: {error}"),
            Self::Reserved { register, value } => write!(f, "reserved value {value} in {register}"),
            Self::Unsupported(what) => write!(f, "not supported: {what}"),
            Self::ShortVertex => f.write_str(self.name()),
        }
    }
}

impl Error for DrawError {}

#[derive(Clone, Debug, PartialEq)]
pub struct Draw {
    pub topology: Topology,
    /// Vertices of the points, lines or triangles. With flat shading, each has
    /// the color of its first vertex.
    pub indices: Vec<u32>,
    pub vertex_count: usize,
    pub inputs: Vec<Input>,

    pub vertex_program: Arc<VertexProgram>,
    pub vertex_interface: VertexInterface,
    /// Contents of the vertex program's uniform block
    pub vertex_block: Vec<[f32; 4]>,
    pub fragment_program: Arc<FragmentProgram>,
    pub fragment_interface: FragmentInterface,
    /// Contents of the fragment program's uniform block
    pub fragment_block: Vec<[f32; 4]>,

    pub textures: Vec<Texture>,
    pub targets: Vec<Target>,
    /// Which of red, green, blue and alpha are written, in all targets
    pub color_mask: [bool; 4],
    pub blend: Option<Blend>,
    pub blend_constant: [f32; 4],
    /// GDI's code for how to combine colors with the target, if not simply
    /// copying them (12)
    pub logic_operation: Option<u8>,

    pub depth: Option<Depth>,
    pub stencil: Option<Stencil>,

    pub viewport: Viewport,
    /// Drop what is in front of or behind the depth range.
    pub depth_clip: bool,
    /// Parts of the targets to draw to. They do not overlap.
    pub areas: Vec<Area>,
    pub cull_front: bool,
    pub cull_back: bool,
    /// Triangles are front faces if the cross product of their edges is
    /// positive, in pixel coordinates with lines counted from the start of the
    /// target. Otherwise if it is negative.
    pub front_positive: bool,
    /// How front and back faces are filled
    pub fill: [Fill; 2],
    /// For front and back faces
    pub depth_bias: [Option<DepthBias>; 2],
    pub line_width: f32,
    /// How many each pixel of the targets has: 1, 2, 3, 4 or 6. The card shows
    /// their average.
    pub samples: u8,

    /// Features that the registers ask for and that this description lacks. The
    /// picture may be wrong without them.
    pub ignored: Vec<&'static str>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Topology {
    Points,
    Lines,
    Triangles,
}

/// Values of one input of the vertex program, for each vertex
#[derive(Clone, Debug, PartialEq)]
pub struct Input {
    pub index: u8,
    pub values: Vec<[f32; 4]>,
}

/// Where the clip coordinates from the vertex module end up: x/w, y/w and z/w
/// times the scale plus the offset are pixels, and a depth from 0 to 1
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Viewport {
    pub scale: [f32; 3],
    pub offset: [f32; 3],
}

/// Pixels from `left` and `top` up to, but without, `right` and `bottom`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Area {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Fill {
    Points,
    Lines,
    Solid,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DepthBias {
    /// Added to the depth, which is from 0 to 1
    pub constant: f32,
    /// Times the largest change of the depth from one pixel to the next
    pub slope: f32,
}

/// How the bytes of a surface are arranged
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Layout {
    /// In 2 KB tiles
    pub macro_tiled: bool,
    pub micro_tiled: MicroTiling,
    pub swap: Swap,
}

/// Arrangement within 32 bytes
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum MicroTiling {
    Linear,
    Tiled,
    /// Two lines of 16 bytes, whatever size pixels or compressed blocks have. This is
    /// how the R200 does it.
    Wide,
    /// Only with 16 bits per pixel
    Square,
    /// With so many samples per pixel, of which we have the first. Macro tiles do
    /// not matter then.
    Samples(u8),
}

/// Bytes to exchange when reading from or writing to memory
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Swap {
    None,
    /// In each 16 bits
    Bytes16,
    /// In each 32 bits
    Bytes32,
    /// The halves of each 32 bits
    Halves32,
}

impl Swap {
    /// From the two bits that several registers have for it (R5xx guide,
    /// 11.1, `BUF_SWAP`)
    pub(crate) fn from_bits(bits: u32) -> Self {
        [Self::None, Self::Bytes16, Self::Bytes32, Self::Halves32][bits as usize & 3]
    }

    /// Where the byte at an address goes: to that address with these bits
    /// inverted
    pub fn lanes(self) -> u32 {
        match self {
            Self::None => 0,
            Self::Bytes16 => 1,
            Self::Bytes32 => 3,
            Self::Halves32 => 2,
        }
    }

    /// Swaps whole words.
    pub fn bytes(self, bytes: &mut [u8]) {
        if self != Self::None {
            for bytes in bytes.as_chunks_mut::<4>().0 {
                *bytes = self.word(u32::from_le_bytes(*bytes)).to_le_bytes();
            }
        }
    }

    pub fn word(self, word: u32) -> u32 {
        match self {
            Self::None => word,
            Self::Bytes16 => word.swap_bytes().rotate_left(16),
            Self::Bytes32 => word.swap_bytes(),
            Self::Halves32 => word.rotate_left(16),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ColorFormat {
    Argb1555,
    Rgb565,
    Argb8888,
    Argb32323232,
    I8,
    Argb16161616,
    Uv88,
    Argb4444,
}

impl ColorFormat {
    /// Of a pixel
    pub fn bytes(self) -> u32 {
        match self {
            Self::I8 => 1,
            Self::Argb1555 | Self::Rgb565 | Self::Argb4444 | Self::Uv88 => 2,
            Self::Argb8888 => 4,
            Self::Argb16161616 => 8,
            Self::Argb32323232 => 16,
        }
    }
}

/// A color buffer
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Target {
    /// Number of the output of the fragment module
    pub index: u8,
    pub address: u32,
    /// Pixels from one line to the next
    pub pitch: u32,
    pub format: ColorFormat,
    /// Floats instead of fixed-point numbers, with 16 or 32 bits
    pub float: bool,
    /// What the components in memory hold, from the lowest bits on
    pub components: [Channel; 4],
    /// Components that are signed
    pub signed: [bool; 4],
    /// `swap` is only for targets outside the card's memory. That is a guess:
    /// ATI's driver for Mac OS X draws with it to pictures that it then shows,
    /// or uses as textures, without. And it draws pixels that a program wants to
    /// read to the host's memory, with it, and expects them swapped.
    pub layout: Layout,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Blend {
    pub color: BlendFunction,
    pub alpha: BlendFunction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlendFunction {
    pub operation: BlendOperation,
    pub source: BlendFactor,
    pub destination: BlendFactor,
    /// Limit the result to the range from 0 to 1.
    pub clamp: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlendOperation {
    Add,
    /// Source minus destination
    Subtract,
    /// Destination minus source
    ReverseSubtract,
    Minimum,
    Maximum,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum BlendFactor {
    Zero,
    One,
    SourceColor,
    OneMinusSourceColor,
    DestinationColor,
    OneMinusDestinationColor,
    SourceAlpha,
    OneMinusSourceAlpha,
    DestinationAlpha,
    OneMinusDestinationAlpha,
    SourceAlphaSaturate,
    ConstantColor,
    OneMinusConstantColor,
    ConstantAlpha,
    OneMinusConstantAlpha,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DepthFormat {
    Integer16,
    /// 13 bits of mantissa and 3 of exponent, which counts leading ones or zeros
    Float16 {
        leading_ones: bool,
    },
    /// The upper 24 bits, with the stencil in the lower 8
    Integer24Stencil8,
    /// The lower 24 bits, with the stencil in the upper 8
    Stencil8Integer24,
}

/// Depth buffer and depth test. It is also there if only the stencil needs it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Depth {
    pub address: u32,
    /// Pixels from one line to the next
    pub pitch: u32,
    pub format: DepthFormat,
    /// `swap` like in [`Target`]
    pub layout: Layout,
    /// `Always` if there is no depth test
    pub compare: Compare,
    pub write: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Stencil {
    pub reference: u8,
    pub compare_mask: u8,
    pub write_mask: u8,
    pub front: StencilFace,
    pub back: StencilFace,
}

/// The test passes if the reference compares like this with the stencil.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct StencilFace {
    pub compare: Compare,
    pub fail: StencilOperation,
    pub depth_pass: StencilOperation,
    pub depth_fail: StencilOperation,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum StencilOperation {
    Keep,
    Zero,
    Replace,
    IncrementClamp,
    DecrementClamp,
    Invert,
    IncrementWrap,
    DecrementWrap,
}

/// Names give the bits of the components from the highest to the lowest.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureFormat {
    X8,
    X16,
    X4Y4,
    X8Y8,
    X16Y16,
    X3Y3Z2,
    X5Y6Z5,
    X6Y5Z5,
    X11Y11Z10,
    X10Y11Z11,
    X4Y4Z4W4,
    X1Y5Z5W5,
    X8Y8Z8W8,
    X2Y10Z10W10,
    X16Y16Z16W16,
    /// Compressed. Only Mesa names these three.
    Dxt1,
    Dxt3,
    Dxt5,
    Y8,
    Avyu444,
    Vyuy422,
    Yvyu422,
    Mpeg16,
    Mpeg16x2,
    Float16,
    Float16x2,
    Float16x4,
    Float32,
    Float32x2,
    Float32x4,
    DepthFloat24,
}

/// What a channel of a texture's color is
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureSource {
    /// Component 0 to 3 in memory, from the lowest bits on
    Component(u8),
    Zero,
    One,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Wrap {
    Repeat,
    Mirror,
    ClampToEdge,
    MirrorOnceToEdge,
    /// Clamps to the middle between edge and border.
    ClampHalfToBorder,
    MirrorOnceHalfToBorder,
    ClampToBorder,
    MirrorOnceToBorder,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Filter {
    Nearest,
    Linear,
    /// Only Mesa names this one.
    Anisotropic,
}

/// Colors that a texture replaces
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum YuvConversion {
    None,
    Clamped,
    Unclamped,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Texture {
    pub unit: u8,
    pub address: u32,
    pub kind: TextureKind,
    pub format: TextureFormat,
    pub width: u32,
    pub height: u32,
    pub depth: u32,
    /// Texels from one line to the next, if that is not up to the width
    pub pitch: Option<u32>,
    /// Number of mipmap levels in memory
    pub levels: u32,
    /// Bytes from one face of a cube to the next, if each has all of its levels in one
    /// place. Otherwise each level has all of its faces.
    pub faces_apart: Option<u32>,
    pub layout: Layout,
    /// Components in memory that are signed
    pub signed: [bool; 4],
    /// Sources of red, green, blue and alpha
    pub swizzle: [TextureSource; 4],
    /// Remove gamma.
    pub gamma: bool,
    pub yuv: YuvConversion,

    /// For S, T and R
    pub wrap: [Wrap; 3],
    pub magnify: Filter,
    pub minify: Filter,
    /// Between mipmap levels, or nothing to use only the largest
    pub mipmap: Option<Filter>,
    /// Between layers of a volume, or nothing to do as within them
    pub layers: Option<Filter>,
    pub largest_level: u32,
    /// The fragment block has it, too.
    pub level_bias: f32,
    pub anisotropy: u8,
    /// In the format of the texture
    pub border: u32,
}

impl TextureFormat {
    /// Bytes of a block and its width and height in texels. Only compressed
    /// formats have blocks larger than one texel.
    pub const fn block(self) -> (u32, u32) {
        match self {
            Self::X8 | Self::X4Y4 | Self::X3Y3Z2 | Self::Y8 => (1, 1),
            Self::X16
            | Self::X8Y8
            | Self::X5Y6Z5
            | Self::X6Y5Z5
            | Self::X4Y4Z4W4
            | Self::X1Y5Z5W5
            | Self::Vyuy422
            | Self::Yvyu422
            | Self::Mpeg16
            | Self::Float16 => (2, 1),
            Self::X16Y16
            | Self::X11Y11Z10
            | Self::X10Y11Z11
            | Self::X8Y8Z8W8
            | Self::X2Y10Z10W10
            | Self::Avyu444
            | Self::Mpeg16x2
            | Self::Float16x2
            | Self::Float32
            | Self::DepthFloat24 => (4, 1),
            Self::X16Y16Z16W16 | Self::Float16x4 | Self::Float32x2 => (8, 1),
            Self::Float32x4 => (16, 1),
            Self::Dxt1 => (8, 4),
            Self::Dxt3 | Self::Dxt5 => (16, 4),
        }
    }
}
