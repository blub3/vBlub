//! Translates vertex and fragment programs to SPIR-V 1.0 modules for Vulkan 1.0
//! (SPIR-V specification; Vulkan specification, "Shaders").
//!
//! A module calculates what the interpreters in [`shader`](crate::shader)
//! calculate; [`precision`](crate::shader::precision) says how closely. What
//! the card does between the two kinds of programs with fixed hardware, such as
//! choosing the coordinates that a fragment program gets, is part of the
//! modules, too. The interfaces here describe it.
//!
//! Resources, all in descriptor set 0:
//!
//! | binding | |
//! |---|---|
//! | [`VERTEX_BINDING`] | uniform block: an array of [`VERTEX_BLOCK`] vec4 |
//! | [`FRAGMENT_BINDING`] | uniform block: an array of [`FRAGMENT_BLOCK`] vec4 |
//! | [`TEXTURE_BINDING`] + n | texture and sampler of unit n |
//!
//! Vertex input n is at location n, varying n and render target n likewise.
//!
//! Points are rectangles of any size, which hosts do not have. So they are drawn
//! as triangles: each point has four vertices with the same inputs, whose index
//! modulo 4 is the corner: left bottom, right bottom, right top, left top. The
//! place on the point is one more varying behind the others.

mod fragment;
mod module;
mod vertex;

pub use fragment::fragment;
pub use vertex::vertex;

use crate::shader::fragment::{self as fragment_form, TARGETS};
use crate::shader::vertex as vertex_form;

pub const VERTEX_BINDING: u32 = 0;
pub const FRAGMENT_BINDING: u32 = 1;
pub const TEXTURE_BINDING: u32 = 2;
pub const TEXTURE_UNITS: usize = 16;
pub const CLIP_PLANES: usize = 6;

/// The vertex block starts with the program's constants, zero where the program
/// must not read them. Then follow the clip planes, in clip coordinates.
pub const VERTEX_CLIP_PLANES: usize = vertex_form::CONSTANTS;
/// For [`Position::Window`]: factors for x, y and z
pub const VERTEX_WINDOW_SCALE: usize = VERTEX_CLIP_PLANES + CLIP_PLANES;
/// For [`Position::Window`]: what is added to x, y and z after that
pub const VERTEX_WINDOW_OFFSET: usize = VERTEX_WINDOW_SCALE + 1;
/// Size of points in pixels; the smallest and the largest size that a program
/// may ask for
pub const VERTEX_POINT: usize = VERTEX_WINDOW_OFFSET + 1;
/// For points: X and Y are the size of a pixel in coordinates divided by w.
pub const VERTEX_PIXEL: usize = VERTEX_POINT + 1;
pub const VERTEX_BLOCK: usize = VERTEX_PIXEL + 1;

/// The fragment block starts with the program's constants. X of this one is the
/// reference for the alpha test, 0 to 255. Y and Z are the pixels of the window
/// that are missing at the left and upper edge, for [`Initial::WindowX`].
pub const FRAGMENT_ALPHA: usize = fragment_form::CONSTANTS;
/// Texture coordinates on points: S and T at the lower left corner, S and T at
/// the upper right corner
pub const FRAGMENT_POINT: usize = FRAGMENT_ALPHA + 1;
/// For [`FragmentInterface::biased`]: four units in each constant
pub const FRAGMENT_BIASES: usize = FRAGMENT_POINT + 1;
/// For [`Lookup::white`]: the colors of the borders
pub const FRAGMENT_BORDERS: usize = FRAGMENT_BIASES + TEXTURE_UNITS / 4;
/// For [`FragmentInterface::fog`]: its color, and its part for [`Fog::Constant`]
pub const FRAGMENT_FOG: usize = FRAGMENT_BORDERS + TEXTURE_UNITS;
/// X and Y are factor and summand for the value of [`Fog::Linear`].
pub const FRAGMENT_FOG_SCALE: usize = FRAGMENT_FOG + 1;
/// For [`FragmentInterface::logic`]: one over the size of the old pictures, in X and Y
pub const FRAGMENT_OLD: usize = FRAGMENT_FOG_SCALE + 1;
/// For [`FragmentInterface::keyed`]: the color of each unit
pub const FRAGMENT_KEYS: usize = FRAGMENT_OLD + 1;
pub const FRAGMENT_BLOCK: usize = FRAGMENT_KEYS + TEXTURE_UNITS;
/// Colors that are nearer than this are the same: textures with keys have 255 steps.
pub const KEY_DISTANCE: f32 = 1.0 / 1024.0;

/// What the host's driver can do beyond Vulkan 1.0
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Host {
    /// `shaderSignedZeroInfNanPreserveFloat32` of `VK_KHR_shader_float_controls`.
    /// Without it, drivers may calculate as if there were no NaN, and Leopard's
    /// programs do make some.
    pub keeps_nan: bool,
}

/// What output 0 of a vertex program is
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Position {
    /// Clip coordinates with z from 0 to w
    Clip,
    /// Clip coordinates with z from -w to w, as in OpenGL. The module changes
    /// them to 0 to w.
    ClipSymmetric,
    /// Window coordinates. The module multiplies them by the scale and adds the
    /// offset from the uniform block, to get what the host divides by w itself.
    Window {
        /// W holds 1/w.
        reciprocal_w: bool,
        /// X, y and z are already divided by w.
        divided: bool,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PointSize {
    /// Not drawing points
    None,
    /// From the uniform block
    Uniform,
    /// X of this output of the program, in pixels, within the uniform's limits
    Output(u8),
}

/// Range that the values of a color are limited to
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Clamp {
    None,
    /// 0 to 1
    One,
    /// -7.9999 to 7.9999
    Eight,
}

/// Values that the vertex program passes to the fragment program
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Varying {
    /// Output of the vertex program
    pub output: u8,
    pub color: Clamp,
    pub alpha: Clamp,
}

/// Everything besides the program that a vertex module depends on
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct VertexInterface {
    /// Bit n: input n comes from the vertex data. The others are zero.
    pub inputs: u32,
    pub position: Position,
    pub point_size: PointSize,
    /// Bit n: clip at plane n
    pub clip_planes: u8,
    pub varyings: Vec<Varying>,
}

/// What a component of a register holds when a fragment program starts
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Initial {
    Zero,
    One,
    Varying {
        index: u8,
        component: u8,
        /// Varying to use on back faces instead
        back: Option<u8>,
    },
    /// Coordinates on the point that is drawn, if the vertex module has points
    PointS,
    PointT,
    /// The middle of the pixel, in pixels from the left or upper edge of the
    /// window
    WindowX,
    WindowY,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TextureKind {
    Plane,
    Volume,
    Cube,
}

/// Whether the alpha of target 0, as an integer of 0 to 255, compares like this
/// with the reference. Others do not get drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Compare {
    Never,
    Less,
    Equal,
    LessOrEqual,
    Greater,
    NotEqual,
    GreaterOrEqual,
    Always,
}

/// Everything besides the program that a fragment module depends on
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct FragmentInterface {
    /// Number of varyings of the vertex module
    pub varyings: u8,
    /// Bit n: varying n has the value of one vertex in the whole primitive.
    pub flat: u16,
    /// Varyings are interpolated in the window and not in perspective.
    pub linear: bool,
    /// Registers that hold something when the program starts. The others are
    /// zero.
    pub registers: Vec<(u8, [Initial; 4])>,
    /// Units without a texture give opaque black (R3xx guide, `TX_ENABLE`).
    pub textures: [Option<TextureKind>; TEXTURE_UNITS],
    /// Bit n: unit n has a bias for its levels in the block. Not all hosts have that
    /// in their samplers.
    pub biased: u16,
    /// Bit n: pixels that get a certain color from unit n are not drawn.
    pub keyed: u16,
    pub lookups: [Lookup; TEXTURE_UNITS],
    /// Targets that exist
    pub targets: [bool; TARGETS],
    pub alpha_test: Compare,
    /// Whether the program sets the depth, if it calculates one
    pub depth: bool,
    /// Targets that hold floats. Colors for the others get limited to 0 to 1,
    /// and NaN becomes 0, which Vulkan leaves open. Guess, like Direct3D.
    pub float_targets: [bool; TARGETS],
    /// What the other targets get from the colors
    pub output: Output,
    /// For targets without floats
    pub fog: Fog,
    /// Instead of `output`, for hosts that cannot do it by themselves
    pub logic: Option<Logic>,
    /// For each target, to how many bits its red, green, blue and alpha get rounded.
    /// With 0 the host does it, and some just drop the bits that are too many.
    pub rounded: [[u8; 4]; TARGETS],
}

/// A logic operation of the bits of new and old colors. The module gets the old
/// ones as textures, so it does not see what the same draw changes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct Logic {
    /// A bit for each case: neither, only the old one, only the new one, and both
    /// bits are set
    pub code: u8,
    /// For each target the unit with its old picture, and how many bits its red,
    /// green, blue and alpha have
    pub old: [Option<(u8, [u8; 4])>; TARGETS],
}

/// Where the part comes from that the fog has in the color of a pixel
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Fog {
    /// No fog
    #[default]
    None,
    /// The block
    Constant,
    /// Alpha of this varying, times a factor and plus a summand, 0 to 1
    Linear(u8),
}

/// For hosts whose samplers do less than those of the card
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct Lookup {
    /// For S, T and R
    pub places: [Place; 3],
    /// Another unit with the same texture and a white border, while the border of
    /// this one is black. The difference says how much of a border is in a color.
    pub white: Option<u8>,
}

/// What happens to a coordinate before the lookup
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Place {
    #[default]
    Same,
    /// 0 to 1
    Limited,
    /// Without its sign
    Mirrored,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum Output {
    #[default]
    Color,
    /// One minus the color
    Inverted,
    White,
}
