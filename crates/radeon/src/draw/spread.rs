//! Draws that give all samples of a pixel the same value.

use std::ops::Range;
use std::sync::Arc;

use super::whole::{fill, position, program, scale, show, show_depth};
use super::{
    Depth, Draw, Filter, Stencil, StencilFace, StencilOperation, Target, Texture, TextureFormat,
    TextureSource, Wrap, YuvConversion,
};
use crate::shader::fragment::Register;
use crate::spirv::{Compare, TextureKind};

/// Where the pixels go
#[derive(Clone, Copy, Debug)]
pub enum Spread {
    Color(Target),
    /// With this stencil for all, if there is one
    Depth(Depth, Option<u8>),
}

/// The draw that copies these lines from a picture with one sample per pixel. That
/// one has the same size, and the renderer has to provide it as the texture of
/// unit 0: its address means nothing.
pub fn spread(to: Spread, [width, height]: [u32; 2], lines: Range<u32>, samples: u8) -> Draw {
    let from = Register::Temporary(0);
    let mut draw = fill(
        width,
        lines,
        match to {
            Spread::Color(_) => show(from),
            Spread::Depth(..) => show_depth(from),
        },
    );
    let nodes = program(draw.fragment_program.nodes[0].alu[0]);
    draw.fragment_program = Arc::new(nodes);
    draw.fragment_block[0] = scale(width, height);
    draw.fragment_interface.registers = vec![position()];
    draw.fragment_interface.textures[0] = Some(TextureKind::Plane);
    draw.samples = samples;
    let layout = match to {
        Spread::Color(target) => target.layout,
        Spread::Depth(depth, _) => depth.layout,
    };
    draw.textures = vec![Texture {
        unit: 0,
        address: 0,
        kind: TextureKind::Plane,
        format: TextureFormat::X8Y8Z8W8,
        width,
        height,
        depth: 1,
        pitch: Some(width),
        levels: 1,
        faces_apart: None,
        layout,
        signed: [false; 4],
        swizzle: [0, 1, 2, 3].map(TextureSource::Component),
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
    }];
    match to {
        Spread::Color(target) => {
            draw.fragment_interface.targets[0] = true;
            draw.targets = vec![Target { index: 0, ..target }];
        }
        Spread::Depth(depth, stencil) => {
            draw.fragment_interface.depth = true;
            draw.depth = Some(Depth {
                compare: Compare::Always,
                write: true,
                ..depth
            });
            let face = StencilFace {
                compare: Compare::Always,
                fail: StencilOperation::Replace,
                depth_pass: StencilOperation::Replace,
                depth_fail: StencilOperation::Replace,
            };
            draw.stencil = stencil.map(|reference| Stencil {
                reference,
                compare_mask: 0xff,
                write_mask: 0xff,
                front: face,
                back: face,
            });
        }
    }
    draw
}
