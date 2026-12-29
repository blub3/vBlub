//! What the card does between vertex and fragment programs (R3xx guide, 1.4
//! and 1.10; R5xx guide, 7.4.5)

use super::R300;
use super::registers as r;
use crate::draw::Topology;
use crate::spirv::{Clamp, Initial, PointSize, Varying};

const COLORS: u32 = 4;
const TEXTURES: u32 = 8;
/// The last output. Only the size of points may be there.
const ACROSS: u8 = 15;

pub(super) struct Link {
    pub point_size: PointSize,
    pub varyings: Vec<Varying>,
    pub flat: u16,
    /// Registers of the fragment program at its start
    pub registers: Vec<(u8, [Initial; 4])>,
    /// Varyings with the four colors, if they exist
    pub colors: [Option<u8>; COLORS as usize],
    /// The output for coordinates that the card makes for lines, if it does
    pub across: Option<u8>,
    pub ignored: Vec<&'static str>,
}

/// `bypass`: vertices go past the vertex program.
pub(super) fn link(card: &R300, topology: Topology, bypass: bool) -> Link {
    let formats = [
        card.register(r::VAP_OUT_VTX_FMT_0),
        card.register(r::VAP_OUT_VTX_FMT_1),
    ];
    let mut ignored = Vec::new();

    // Outputs of a program follow each other without gaps. Without a program
    // each has a fixed place, which only Mesa tells.
    let mut next = 1;
    let mut place = |fixed| {
        let packed = next;
        next += 1;
        if bypass { fixed } else { packed }
    };
    let has_size = formats[0] >> 16 & 1 != 0;
    let size = has_size.then(|| place(15));
    let point_size = match (topology, size) {
        (Topology::Points, Some(output)) => PointSize::Output(output),
        (Topology::Points, None) => PointSize::Uniform,
        _ => PointSize::None,
    };

    let mut varyings = Vec::new();
    let mut flat = 0;
    let shading = card.register(r::GA_COLOR_CONTROL);
    let clamps = card.register(r::GA_ROUND_MODE);
    let clamp = |bit: u32| match clamps >> bit & 1 {
        0 => Clamp::One,
        _ => Clamp::Eight,
    };
    let mut colors = Vec::new();
    let mut numbered = [None; COLORS as usize];
    for n in (0..COLORS).filter(|n| formats[0] >> (n + 1) & 1 != 0) {
        const SOLID: u32 = 0;
        const FLAT: u32 = 1;
        let [rgb, alpha] = [0, 2].map(|shift| shading >> (n * 4 + shift) & 3);
        if rgb == SOLID || alpha == SOLID {
            ignored.push("solid colors (GA_COLOR_CONTROL)");
        } else if rgb != alpha {
            ignored.push("different shading of color and alpha (GA_COLOR_CONTROL)");
        }
        if rgb == FLAT {
            flat |= 1 << varyings.len();
        }
        colors.push(varyings.len() as u8);
        numbered[n as usize] = Some(varyings.len() as u8);
        varyings.push(Varying {
            output: place(2 + n as u8),
            color: clamp(4),
            alpha: clamp(5),
        });
    }

    // The rasterizer counts all components of all texture coordinates.
    let mut coordinates = Vec::new();
    let stuffing = card.register(r::GB_ENABLE);
    let stuffed = match topology {
        Topology::Points => stuffing & 1 != 0,
        // ATI's driver for Mac OS X allows it for everything, and then no texture
        // uses it.
        Topology::Lines => stuffing & 0b10 != 0 && stuffing >> 16 != 0,
        Topology::Triangles => {
            if stuffing & 0b100 != 0 && stuffing >> 16 != 0 {
                ignored.push("texture coordinates made for triangles (GB_ENABLE)");
            }
            false
        }
    };
    let across = (stuffed && topology == Topology::Lines).then(|| {
        varyings.push(Varying {
            output: ACROSS,
            color: Clamp::None,
            alpha: Clamp::None,
        });
        varyings.len() as u8 - 1
    });
    // The lower two bits only say when a pattern starts again.
    if across.is_some() && card.register(r::GA_LINE_STIPPLE_CONFIG) & !3 != 0 {
        ignored.push("line patterns (GA_LINE_STIPPLE_CONFIG)");
    }
    for n in 0..TEXTURES {
        let count = (formats[1] >> (n * 3) & 7).min(4) as u8;
        let index = varyings.len() as u8;
        if count > 0 {
            varyings.push(Varying {
                output: place(6 + n as u8),
                color: Clamp::None,
                alpha: Clamp::None,
            });
        }
        let source = stuffing >> (16 + n * 2) & 3;
        if stuffed && source != 0 {
            // R is 0 for points and 1 for lines (R5xx guide, 10.7.1 and 10.7.3).
            let made = match across {
                Some(index) => [0, 1, 2].map(|component| Initial::Varying {
                    index,
                    component,
                    back: None,
                }),
                None => [Initial::PointS, Initial::PointT, Initial::Zero],
            };
            coordinates.extend(&made[..if source == 1 { 2 } else { 3 }]);
        } else {
            coordinates.extend((0..count).map(|component| Initial::Varying {
                index,
                component,
                back: None,
            }));
        }
    }

    // Guess, from what Mesa does: with four colors of which the rasterizer gets
    // only two, the others are those of back faces.
    let rasterized = card.register(r::RS_COUNT) >> 7 & 0xf;
    let two_sided = colors.len() == 4 && rasterized <= 2;

    let mut registers = Vec::new();
    let count = card.register(r::RS_INST_COUNT) & 0xf;
    for n in 0..=count {
        let instruction = card.register(r::RS_INST + n * 4);
        let source = |shift: u32| card.register(r::RS_IP + (instruction >> shift & 7) * 4);
        if instruction >> 3 & 1 != 0 {
            let source = source(0);
            let first = (source & 0x3f) as usize;
            let register = (instruction >> 6 & 0x1f) as u8;
            let value = [13, 16, 19, 22].map(|shift| match source >> shift & 7 {
                component @ 0..=3 => coordinates
                    .get(first + component as usize)
                    .copied()
                    .unwrap_or(Initial::Zero),
                4 => Initial::Zero,
                _ => Initial::One,
            });
            registers.push((register, value));
        }
        if instruction >> 14 & 1 != 0 {
            let source = source(11);
            let place = (source >> 6 & 7) as usize;
            let register = (instruction >> 17 & 0x1f) as u8;
            let back = if two_sided && place < 2 {
                colors.get(place + 2).copied()
            } else {
                None
            };
            let color = |component| match colors.get(place) {
                Some(&index) => Initial::Varying {
                    index,
                    component,
                    back,
                },
                None => Initial::Zero,
            };
            let format = source >> 9 & 0xf;
            let rgb = match format {
                0..=2 => [color(0), color(1), color(2)],
                8..=10 => [Initial::One; 3],
                _ => [Initial::Zero; 3],
            };
            let alpha = match format {
                0 | 4 | 8 => color(3),
                2 | 6 | 10 => Initial::One,
                _ => Initial::Zero,
            };
            registers.push((register, [rgb[0], rgb[1], rgb[2], alpha]));
        }
    }
    Link {
        point_size,
        varyings,
        flat,
        registers,
        colors: numbered,
        across: across.map(|_| ACROSS),
        ignored,
    }
}
