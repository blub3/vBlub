//! Logic operations for devices without them, such as those with Metal, and for
//! pictures that are floats here, where no device has them

use vblub_radeon::draw::{Blend, BlendFactor as Factor, BlendFunction, BlendOperation::Add, Draw};
use vblub_radeon::spirv::{Output, TEXTURE_UNITS};

use crate::gpu::Shared;
use crate::surface;

/// Blending instead of a logic operation
pub(super) struct Imitation {
    pub output: Output,
    pub blend: Blend,
    /// Whether it is right for all colors, and not only for components of 0 and 1.
    /// Programs mostly use those, to invert what is there.
    pub is_exact: bool,
}

/// Whether the shader has to calculate it from the old pixels. That needs a copy of
/// them for each draw, so it is only for what is wrong otherwise.
pub(super) fn needs_old(draw: &Draw, shared: &Shared) -> bool {
    if draw.logic_operation.is_none() || draw.targets.iter().any(|target| target.float) {
        return false;
    }
    let is_free = |unit: &u8| draw.textures.iter().all(|texture| texture.unit != *unit);
    let free = (0..TEXTURE_UNITS as u8).filter(is_free).count();
    let has_floats =
        (draw.targets.iter()).any(|target| surface::is_kept_as_floats(target, shared.packs_colors));
    let is_wrong = has_floats
        || shared.features.logic_op == 0
            && imitation(draw, shared).is_none_or(|imitation| !imitation.is_exact);
    is_wrong && free >= draw.targets.len()
}

/// `None` if the draw needs none, or if there is none
pub(super) fn imitation(draw: &Draw, shared: &Shared) -> Option<Imitation> {
    use Factor::{
        DestinationColor as Old, One, OneMinusDestinationColor as NotOld,
        OneMinusSourceColor as NotNew, Zero,
    };
    let code = draw.logic_operation? & 0xf;
    if shared.features.logic_op != 0 {
        return None;
    }
    // The numbers are those of GDI's ROP2 codes, less one, as the guide says.
    let (output, source, destination) = match code {
        0x0 => (Output::White, Zero, Zero),
        0x1 => (Output::Inverted, NotOld, Zero),
        0x2 => (Output::Color, Zero, NotNew),
        0x3 => (Output::Inverted, One, Zero),
        0x4 => (Output::Color, NotOld, Zero),
        0x5 => (Output::White, NotOld, Zero),
        0x6 => (Output::Color, NotOld, NotNew),
        0x8 => (Output::Color, Old, Zero),
        0x9 => (Output::Inverted, NotOld, NotNew),
        0xa => (Output::White, Zero, One),
        0xb => (Output::Inverted, NotOld, One),
        0xc => (Output::Color, One, Zero),
        0xe => (Output::Color, NotOld, One),
        0xf => (Output::White, One, Zero),
        // Not both, and the new one or not the old one
        _ => return None,
    };
    let function = BlendFunction {
        operation: Add,
        source,
        destination,
        clamp: true,
    };
    Some(Imitation {
        output,
        blend: Blend {
            color: function,
            alpha: function,
        },
        is_exact: output == Output::White || matches!(code, 0x3 | 0xc),
    })
}
