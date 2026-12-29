//! What numbers in registers mean that are the same in several chips (R3xx guide,
//! chapter 1; Mesa's r200_reg.h has the same ones for the R200)

use super::{
    BlendFactor, BlendFunction, BlendOperation, DrawError, StencilOperation, Topology, Viewport,
};
use crate::spirv::Compare;

/// Red, green, blue and alpha of a color with alpha in the highest bits
pub(crate) fn argb(value: u32) -> [f32; 4] {
    [16, 8, 0, 24].map(|shift| (value >> shift & 0xff) as f32 / 255.0)
}

/// Of depth and stencil, which have other numbers than the alpha test
pub(crate) fn compare(code: u32) -> Compare {
    match code & 7 {
        0 => Compare::Never,
        1 => Compare::Less,
        2 => Compare::LessOrEqual,
        3 => Compare::Equal,
        4 => Compare::GreaterOrEqual,
        5 => Compare::Greater,
        6 => Compare::NotEqual,
        _ => Compare::Always,
    }
}

pub(crate) fn stencil_operation(code: u32) -> StencilOperation {
    match code & 7 {
        0 => StencilOperation::Keep,
        1 => StencilOperation::Zero,
        2 => StencilOperation::Replace,
        3 => StencilOperation::IncrementClamp,
        4 => StencilOperation::DecrementClamp,
        5 => StencilOperation::Invert,
        6 => StencilOperation::IncrementWrap,
        _ => StencilOperation::DecrementWrap,
    }
}

/// Viewports: the one for the host, and what the vertex module does itself
pub(crate) struct Viewports {
    pub host: Viewport,
    pub module: Viewport,
}

impl Viewports {
    /// For vertices that are already in the window, or on their way there. Any viewport
    /// will do for the host as long as it is large enough, and the module calculates
    /// backwards from it.
    pub fn window(viewport: Viewport) -> Self {
        /// Half the size of the area that window coordinates can be in
        const WINDOW: f32 = 2048.0;
        let host = Viewport {
            scale: [WINDOW, WINDOW, 1.0],
            offset: [WINDOW, WINDOW, 0.0],
        };
        let module = Viewport {
            scale: [0, 1, 2].map(|n| viewport.scale[n] / host.scale[n]),
            offset: [0, 1, 2].map(|n| (viewport.offset[n] - host.offset[n]) / host.scale[n]),
        };
        Self { host, module }
    }
}

pub(crate) fn blend_function(
    control: u32,
    register: &'static str,
) -> Result<BlendFunction, DrawError> {
    let (operation, clamp) = match control >> 12 & 7 {
        0 => (BlendOperation::Add, true),
        1 => (BlendOperation::Add, false),
        2 => (BlendOperation::Subtract, true),
        3 => (BlendOperation::Subtract, false),
        4 => (BlendOperation::Minimum, false),
        5 => (BlendOperation::Maximum, false),
        6 => (BlendOperation::ReverseSubtract, true),
        _ => (BlendOperation::ReverseSubtract, false),
    };
    let (source, destination) = (control >> 16 & 0x3f, control >> 24 & 0x3f);
    let factors = match (operation, source) {
        (BlendOperation::Minimum | BlendOperation::Maximum, _) => {
            Some((BlendFactor::One, BlendFactor::One))
        }
        // These set both factors.
        (_, 12) => Some((BlendFactor::SourceAlpha, BlendFactor::OneMinusSourceAlpha)),
        (_, 13) => Some((BlendFactor::OneMinusSourceAlpha, BlendFactor::SourceAlpha)),
        _ => blend_factor(source).zip(
            // A destination cannot saturate.
            blend_factor(destination).filter(|&f| f != BlendFactor::SourceAlphaSaturate),
        ),
    };
    let (source, destination) =
        factors.ok_or(DrawError::reserved(register, source | destination << 8))?;
    Ok(BlendFunction {
        operation,
        source,
        destination,
        clamp,
    })
}

/// Direct3D's numbers come first, then OpenGL's in the same order but for color
/// and alpha of the destination.
fn blend_factor(code: u32) -> Option<BlendFactor> {
    Some(match code {
        1 | 32 => BlendFactor::Zero,
        2 | 33 => BlendFactor::One,
        3 | 34 => BlendFactor::SourceColor,
        4 | 35 => BlendFactor::OneMinusSourceColor,
        5 | 38 => BlendFactor::SourceAlpha,
        6 | 39 => BlendFactor::OneMinusSourceAlpha,
        7 | 40 => BlendFactor::DestinationAlpha,
        8 | 41 => BlendFactor::OneMinusDestinationAlpha,
        9 | 36 => BlendFactor::DestinationColor,
        10 | 37 => BlendFactor::OneMinusDestinationColor,
        11 | 42 => BlendFactor::SourceAlphaSaturate,
        43 => BlendFactor::ConstantColor,
        44 => BlendFactor::OneMinusConstantColor,
        45 => BlendFactor::ConstantAlpha,
        46 => BlendFactor::OneMinusConstantAlpha,
        _ => return None,
    })
}

/// Splits primitives into points, lines and triangles. The first corner of each
/// is the one whose color it has with flat shading.
///
/// `provoking` is that field of `GA_COLOR_CONTROL`. The R3xx guide explains it only
/// for triangles. What it does to others is what Mesa found out on real cards
/// (`r300_provoking_vertex_fixes`).
pub(crate) fn primitives(
    kind: u32,
    count: u32,
    provoking: u32,
    register: &'static str,
) -> Result<(Topology, Vec<u32>), DrawError> {
    let mut corners = Vec::new();
    let line = |corners: &mut Vec<u32>, a, b| {
        corners.extend(if provoking == 0 { [a, b] } else { [b, a] });
    };
    let triangle = |corners: [u32; 3], provoking: u32| {
        let first = provoking.min(2) as usize;
        [0, 1, 2].map(|n| corners[(first + n) % 3])
    };
    // Four corners in a circle
    let quad = |corners: &mut Vec<u32>, quad: [u32; 4]| {
        let first = (provoking as usize + 1).min(3);
        let [a, b, c, d] = [0, 1, 2, 3].map(|n| quad[(first + n) % 4]);
        corners.extend([a, b, c, a, c, d]);
    };
    let topology = match kind {
        1 => {
            corners.extend(0..count);
            Topology::Points
        }
        2 => {
            for n in 0..count / 2 {
                line(&mut corners, 2 * n, 2 * n + 1);
            }
            Topology::Lines
        }
        3 | 12 => {
            for n in 1..count {
                line(&mut corners, n - 1, n);
            }
            if kind == 12 && count > 1 {
                line(&mut corners, count - 1, 0);
            }
            Topology::Lines
        }
        4 => {
            for n in 0..count / 3 {
                corners.extend(triangle([3 * n, 3 * n + 1, 3 * n + 2], provoking));
            }
            Topology::Triangles
        }
        5 => {
            for n in 2..count {
                corners.extend(triangle([0, n - 1, n], provoking));
            }
            Topology::Triangles
        }
        6 => {
            for n in 2..count {
                // Every other one is turned around, but keeps its colors.
                let color = n - 2 + provoking.min(2);
                let mut turned = if n % 2 == 0 {
                    [n - 2, n - 1, n]
                } else {
                    [n - 1, n - 2, n]
                };
                while turned[0] != color {
                    turned.rotate_left(1);
                }
                corners.extend(turned);
            }
            Topology::Triangles
        }
        13 => {
            for n in 0..count / 4 {
                quad(&mut corners, [0, 1, 2, 3].map(|corner| 4 * n + corner));
            }
            Topology::Triangles
        }
        14 => {
            for n in 0..(count / 2).saturating_sub(1) {
                quad(&mut corners, [0, 1, 3, 2].map(|corner| 2 * n + corner));
            }
            Topology::Triangles
        }
        15 => {
            if count > 2 {
                // The last vertex setting means the first one here, and the
                // others count from the second one.
                let first = if provoking == 3 { 0 } else { provoking + 1 } % count;
                let around = |n| (first + n) % count;
                for n in 2..count {
                    corners.extend([first, around(n - 1), around(n)]);
                }
            }
            Topology::Triangles
        }
        kind => return Err(DrawError::reserved(register, kind)),
    };
    Ok((topology, corners))
}
