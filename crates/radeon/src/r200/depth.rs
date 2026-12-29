//! Depth and stencil tests (Mesa's r200_reg.h)

use super::R200;
use super::registers as r;
use crate::draw::codes::{compare, stencil_operation};
use crate::draw::whole::fill_depths;
use crate::draw::{
    Depth, DepthBias, DepthFormat, Draw, DrawError, Layout, MicroTiling, Stencil, StencilFace, Swap,
};
use crate::spirv::Compare;

const STENCIL_ENABLE: u32 = 1 << 7;
const Z_ENABLE: u32 = 1 << 8;
const Z_WRITE_ENABLE: u32 = 1 << 30;

pub(super) fn depth(card: &R200) -> Result<Option<Depth>, DrawError> {
    let control = card.register(r::RB3D_CNTL);
    if control & (STENCIL_ENABLE | Z_ENABLE) == 0 {
        return Ok(None);
    }
    let pitch = card.register(r::RB3D_DEPTHPITCH);
    let functions = card.register(r::RB3D_ZSTENCILCNTL);
    let tests = control & Z_ENABLE != 0;
    Ok(Some(Depth {
        address: card.register(r::RB3D_DEPTHOFFSET) & !0xf,
        pitch: pitch & 0x1ff8,
        format: match functions & 0xf {
            0 => DepthFormat::Integer16,
            // ATI's driver for Mac OS X 10.4 reads them from the memory in this order.
            2 => DepthFormat::Stencil8Integer24,
            3..=5 | 9 | 11 => {
                return Err(DrawError::Unsupported(
                    "this format of depths (RB3D_ZSTENCILCNTL)",
                ));
            }
            code => return Err(DrawError::reserved("RB3D_ZSTENCILCNTL", code)),
        },
        // Guess: the register has no bits for tiles, so they are always there.
        layout: Layout {
            macro_tiled: true,
            micro_tiled: MicroTiling::Wide,
            swap: Swap::from_bits(pitch >> 18),
        },
        compare: if tests {
            compare(functions >> 4)
        } else {
            Compare::Always
        },
        // Guess: like in both graphics APIs, nothing is written without a test.
        write: tests && functions & Z_WRITE_ENABLE != 0,
    }))
}

/// The draw that fills the depth buffer for the command `CLEAR_ZMASK`. The mask says
/// which tiles have the depth in `RB3D_DEPTHCLEARVALUE`, and we have no mask.
pub(super) fn clear(card: &R200, start: u32, words: u32) -> Option<Result<Draw, DrawError>> {
    if start != card.register(r::RB3D_DEPTHMASKOFFSET) {
        return Some(Err(DrawError::Unsupported(
            "fast clears of a part (CLEAR_ZMASK)",
        )));
    }
    let buffer = match depth(card) {
        Ok(buffer) => buffer?,
        Err(error) => return Some(Err(error)),
    };
    /// Pixels for each word of the mask: Quake 3 clears 640 by 480 with 1200.
    const PIXELS: u32 = 256;
    /// Lines of the largest target
    const MOST_LINES: u32 = 2048;
    let lines = (words.saturating_mul(PIXELS) / buffer.pitch.max(1)).min(MOST_LINES);
    let value = card.register(r::RB3D_DEPTHCLEARVALUE);
    let (z, most) = match buffer.format {
        DepthFormat::Integer16 => (value & 0xffff, 0xffff),
        _ => (value & 0xff_ffff, 0xff_ffff),
    };
    let z = (f64::from(z) / f64::from(most)) as f32;
    let stencil = (value >> 24) as u8;
    Some(Ok(fill_depths(buffer, lines, z, stencil)))
}

pub(super) fn stencil(card: &R200) -> Option<Stencil> {
    let functions = card.register(r::RB3D_ZSTENCILCNTL);
    const WITH_STENCIL: u32 = 2;
    if card.register(r::RB3D_CNTL) & STENCIL_ENABLE == 0 || functions & 0xf != WITH_STENCIL {
        return None;
    }
    let face = StencilFace {
        compare: compare(functions >> 12),
        fail: stencil_operation(functions >> 16),
        depth_pass: stencil_operation(functions >> 20),
        depth_fail: stencil_operation(functions >> 24),
    };
    let [reference, _, compare_mask, write_mask] =
        card.register(r::RB3D_STENCILREFMASK).to_le_bytes();
    Some(Stencil {
        reference,
        compare_mask,
        write_mask,
        front: face,
        back: face,
    })
}

/// Guess: the constant is a part of the whole range, and the slope counts pixels.
pub(super) fn bias(card: &R200) -> [Option<DepthBias>; 2] {
    const TRIANGLES: u32 = 1 << 18;
    let value = |register| f32::from_bits(card.register(register));
    let is_on = card.register(r::SE_CNTL) & TRIANGLES != 0;
    [is_on.then(|| DepthBias {
        constant: value(r::SE_ZBIAS_CONSTANT),
        slope: value(r::SE_ZBIAS_FACTOR),
    }); 2]
}
