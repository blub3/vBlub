//! Draws that make a displayable picture of a buffer with several samples per
//! pixel (R5xx guide, 10.8.2).
//!
//! For everybody else, such a buffer has the average already. So this makes a
//! draw that copies it, with the buffer as its texture.

use std::sync::Arc;

use super::R300;
use super::describe::{SMOOTH, layout};
use super::registers as r;
use crate::draw::whole::{position, program, scale, show};
use crate::draw::{
    ColorFormat, DrawError, Filter, Layout, MicroTiling, Swap, Target, Texture, TextureFormat,
    TextureSource, Wrap, YuvConversion,
};
use crate::shader::fragment::{Channel, FragmentProgram, Register};
use crate::spirv::{Initial, TextureKind};

/// Where the card keeps several samples, it has its own order for them, and the
/// tiling is that of the picture that they become (R5xx guide, 10.8.1). Nobody
/// else can read them, so for us they follow each other.
pub(super) const SAMPLES: Layout = Layout {
    macro_tiled: false,
    micro_tiled: MicroTiling::Linear,
    swap: Swap::None,
};

/// The components of ARGB8888, with the lowest bits first
pub(super) const CHANNELS: [Channel; 4] =
    [Channel::Blue, Channel::Green, Channel::Red, Channel::Alpha];

pub(super) struct Resolve {
    pub program: Arc<FragmentProgram>,
    /// The first constant of the program
    pub constant: [f32; 4],
    pub registers: Vec<(u8, [Initial; 4])>,
    pub texture: Texture,
    pub target: Target,
}

/// What to do instead of the program and its textures if the card resolves.
/// `height` is how many lines the draw can reach.
pub(super) fn resolve(card: &R300, height: u32) -> Result<Option<Resolve>, DrawError> {
    if card.register(r::RB3D_AARESOLVE_CTL) & 1 == 0 {
        return Ok(None);
    }
    let pitch = card.register(r::RB3D_COLORPITCH);
    const ARGB8888: u32 = 6;
    if pitch >> 21 & 0xf != ARGB8888 {
        // "Only 32-bit color modes can be anti-aliased."
        return Err(DrawError::Unsupported(
            "resolving samples of other formats than ARGB8888",
        ));
    }
    let width = (pitch & 0x3ffe).max(1);
    let height = height.max(1);
    let samples = card.register(r::GB_AA_CONFIG) & SMOOTH != 0;
    Ok(Some(Resolve {
        program: Arc::new(program(show(Register::Temporary(0)))),
        constant: scale(width, height),
        registers: vec![position()],
        texture: Texture {
            unit: 0,
            address: card.register(r::RB3D_COLOROFFSET) & !0x1f,
            kind: TextureKind::Plane,
            format: TextureFormat::X8Y8Z8W8,
            width,
            height,
            depth: 1,
            pitch: Some(width),
            levels: 1,
            faces_apart: None,
            // Without samples, it was drawn like any other target.
            layout: if samples {
                SAMPLES
            } else {
                layout(pitch, "RB3D_COLORPITCH")?
            },
            signed: [false; 4],
            // As in `CHANNELS`
            swizzle: [2, 1, 0, 3].map(TextureSource::Component),
            gamma: false,
            yuv: YuvConversion::None,
            wrap: [Wrap::ClampToEdge; 3],
            magnify: Filter::Nearest,
            minify: Filter::Nearest,
            mipmap: None,
            layers: None,
            largest_level: 0,
            level_bias: 0.0,
            anisotropy: 1,
            border: 0,
        },
        target: Target {
            index: 0,
            address: card.register(r::RB3D_AARESOLVE_OFFSET) & !0x1f,
            pitch: card.register(r::RB3D_AARESOLVE_PITCH) & 0x3ffe,
            format: ColorFormat::Argb8888,
            float: false,
            components: CHANNELS,
            signed: [false; 4],
            layout: layout(pitch, "RB3D_COLORPITCH")?,
        },
    }))
}
