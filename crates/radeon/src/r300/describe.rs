//! From register values to a [`Draw`] (R3xx guide, chapter 1)

use std::sync::Arc;

use super::link::{Link, link};
use super::registers as r;
use super::resolve::{Resolve, SAMPLES, resolve};
use super::vertices::Vertices;
use super::{FIRST_CLIP_PLANE, FIRST_CONSTANT, R300};
use crate::card::Board;
use crate::draw::codes::{Viewports, argb, blend_function, compare, stencil_operation};
use crate::draw::lines::{Across, Ends, widen};
use crate::draw::whole::pass_through;
use crate::draw::{
    Area, Blend, ColorFormat, Depth, DepthBias, DepthFormat, Draw, DrawError, Fill, Filter, Layout,
    MicroTiling, Stencil, StencilFace, Swap, Target, Texture, TextureFormat, TextureSource,
    Topology, Viewport, Wrap, YuvConversion,
};
use crate::shader::fragment::{
    self as fragment_form, Channel, FragmentProgram, TARGETS, TextureOpcode,
};
use crate::shader::vertex::CONSTANTS;
use crate::spirv::{
    CLIP_PLANES, Compare, FRAGMENT_ALPHA, FRAGMENT_BIASES, FRAGMENT_BLOCK, FRAGMENT_FOG,
    FRAGMENT_FOG_SCALE, FRAGMENT_KEYS, FRAGMENT_POINT, Fog, FragmentInterface, Output, Position,
    TEXTURE_UNITS, TextureKind, VERTEX_BLOCK, VERTEX_CLIP_PLANES, VERTEX_PIXEL, VERTEX_POINT,
    VERTEX_WINDOW_OFFSET, VERTEX_WINDOW_SCALE, VertexInterface,
};

/// The largest depth that the card calculates with
const LARGEST_DEPTH: f64 = ((1 << 24) - 1) as f64;
/// Wide lines need the results of the vertex program here, not on the host's card. That is
/// enough for the most vertices of a draw, each with a whole program memory without loops.
const MAX_EXECUTED: u64 = 1 << 24;
/// Several samples for each pixel, in `GB_AA_CONFIG`
pub(super) const SMOOTH: u32 = 1;

/// Describes a primitive: `control` is `VAP_VF_CNTL`, `data` are indices or
/// vertices from the commands.
pub(super) fn describe(
    card: &mut R300,
    control: u32,
    data: &[u32],
    board: &mut dyn Board,
) -> Result<Draw, DrawError> {
    let bypass = card.register(r::VAP_CNTL_STATUS) >> 8 & 1 != 0;
    let vertex_program = if bypass {
        Arc::new(pass_through())
    } else {
        card.vertex_program().map_err(DrawError::VertexProgram)?
    };
    let fragment_program = card
        .fragment_program()
        .map_err(DrawError::FragmentProgram)?;
    let card = &*card;
    let vertices = Vertices::new(card, control, data, board)?;
    let mut link = link(card, vertices.topology, bypass);
    let (position, viewport) = position(card)?;

    let areas = areas(card);
    let height = areas.iter().map(|area| area.bottom).max().unwrap_or(0);
    let resolve = resolve(card, height)?;
    // The colors of a draw that resolves are ignored.
    let resolves = resolve.is_some();
    let mut fragment_block = fragment_block(card);
    let (fragment_program, registers, textures, targets) = match resolve {
        Some(Resolve {
            program,
            constant,
            registers,
            texture,
            target,
        }) => {
            fragment_block[0] = constant;
            (program, registers, vec![texture], vec![target])
        }
        None => {
            let targets = targets(card, &fragment_program)?;
            let textures = textures(card, &fragment_program)?;
            (fragment_program, link.registers.clone(), textures, targets)
        }
    };
    let cull = card.register(r::SU_CULL_MODE);
    let clip = card.register(r::VAP_CLIP_CNTL);
    let clips = clip >> 16 & 1 == 0;
    let inputs = vertices.inputs.iter();
    let vertex_interface = VertexInterface {
        inputs: inputs.fold(0, |all, input| all | 1 << input.index),
        position,
        point_size: link.point_size,
        clip_planes: if clips && !bypass {
            clip as u8 & 0x3f
        } else {
            0
        },
        varyings: link.varyings.clone(),
    };
    let fog = fog(card, &mut link);
    let mut fragment_interface = FragmentInterface {
        varyings: link.varyings.len() as u8,
        flat: link.flat,
        linear: card.register(r::GB_SELECT) >> 4 & 1 != 0,
        registers,
        textures: [None; TEXTURE_UNITS],
        biased: 0,
        keyed: 0,
        lookups: Default::default(),
        output: Output::Color,
        targets: [false; TARGETS],
        alpha_test: if resolves {
            Compare::Always
        } else {
            alpha_test(card)
        },
        depth: !resolves && card.register(r::FG_DEPTH_SRC) & 1 != 0,
        float_targets: [false; TARGETS],
        fog: if resolves { Fog::None } else { fog },
        logic: None,
        rounded: [[0; 4]; TARGETS],
    };
    for texture in &textures {
        let unit = usize::from(texture.unit);
        fragment_interface.textures[unit] = Some(texture.kind);
        if texture.mipmap.is_some() && texture.level_bias != 0.0 {
            fragment_interface.biased |= 1 << unit;
            fragment_block[FRAGMENT_BIASES + unit / 4][unit % 4] = texture.level_bias;
        }
        // A pixel is not drawn if one of its texels is the key. A mix of several
        // does not say what they were.
        let mode = card.register(r::TX_FILTER1 + unit as u32 * 4) & 3;
        let is_mixed = [
            Some(texture.magnify),
            Some(texture.minify),
            texture.mipmap,
            texture.layers,
        ]
        .iter()
        .flatten()
        .any(|&filter| filter != Filter::Nearest);
        if mode == 0 || resolves {
            continue;
        }
        let key = card.register(r::TX_CHROMA_KEY + unit as u32 * 4);
        match texture.key_color(key).filter(|_| mode == 1 && !is_mixed) {
            Some(color) => {
                fragment_interface.keyed |= 1 << unit;
                fragment_block[FRAGMENT_KEYS + unit] = color;
            }
            None => link.ignored.push("chroma keys (TX_FILTER1)"),
        }
    }
    for target in &targets {
        fragment_interface.targets[usize::from(target.index)] = true;
        fragment_interface.float_targets[usize::from(target.index)] = target.float;
    }

    let mask = card.register(r::RB3D_COLOR_CHANNEL_MASK);
    let logic = card.register(r::RB3D_ROPCNTL);
    let across = link.across.map(|output| Across {
        output,
        sides: card.registers_from(r::GA_LINE_S0).map(f32::from_bits),
    });
    let mut draw = Draw {
        topology: vertices.topology,
        indices: vertices.indices,
        vertex_count: vertices.count,
        inputs: vertices.inputs,
        vertex_block: vertex_block(card, &viewport),
        vertex_program,
        vertex_interface,
        fragment_block,
        fragment_program,
        fragment_interface,
        textures,
        targets,
        color_mask: [2, 1, 0, 3].map(|n| mask >> n & 1 != 0),
        blend: if resolves { None } else { blend(card)? },
        blend_constant: argb(card.register(r::RB3D_CONSTANT_COLOR)),
        logic_operation: Some((logic >> 8 & 0xf) as u8)
            .filter(|&code| !resolves && logic >> 2 & 1 != 0 && code != 0xc),
        depth: depth(card)?,
        stencil: stencil(card),
        viewport: viewport.host,
        depth_clip: clips,
        areas,
        cull_front: cull & 1 != 0,
        cull_back: cull >> 1 & 1 != 0,
        // The guide calls the cross product positive if a face goes round
        // counterclockwise. On the screen, that is: Leopard's driver leaves the bit
        // at 0 for OpenGL's usual front faces, and we count lines downward.
        front_positive: cull >> 2 & 1 != 0,
        fill: fill(card)?,
        depth_bias: depth_bias(card),
        line_width: size(card, card.register(r::GA_LINE_CNTL)),
        samples: samples(card).filter(|_| !resolves).unwrap_or(1),
        ignored: ignored(card, link),
    };
    // Hosts draw plain lines with a width of 1 as well.
    if draw.topology == Topology::Lines && (across.is_some() || draw.line_width > 1.0) {
        let ends = match card.register(r::GA_LINE_CNTL) >> 16 & 3 {
            0 => Ends::Horizontal,
            1 => Ends::Vertical,
            2 => Ends::Square,
            _ => Ends::Perpendicular,
        };
        let executed = draw.vertex_program.executed();
        if executed.saturating_mul(draw.vertex_count as u64) > MAX_EXECUTED {
            let what = "wide lines with so many vertices and such long loops";
            return Err(DrawError::Unsupported(what));
        }
        widen(&mut draw, ends, across);
        // `PARA_ENABLE`: parallelograms get the bias of front faces.
        let has_bias = card.register(r::SU_POLY_OFFSET_ENABLE) >> 2 & 1 != 0;
        draw.depth_bias = [draw.depth_bias[0].filter(|_| has_bias); 2];
    }
    Ok(draw)
}

/// Subpixels in a pixel
fn subpixels(card: &R300) -> f32 {
    if card.register(r::GB_TILE_CONFIG) >> 16 & 1 != 0 {
        16.0
    } else {
        12.0
    }
}

/// Points and lines have half their size in subpixels in the lower 16 bits.
fn size(card: &R300, half: u32) -> f32 {
    (half & 0xffff) as f32 * 2.0 / subpixels(card)
}

fn position(card: &R300) -> Result<(Position, Viewports), DrawError> {
    let control = card.register(r::VAP_VTE_CNTL);
    let enabled = |bit: u32| control >> bit & 1 != 0;
    let mut scale = [1.0; 3];
    let mut offset = [0.0; 3];
    for n in 0..3 {
        // Scale and offset of X, then Y, then Z, in both registers
        let address = r::VAP_VPORT_XSCALE + n as u32 * 8;
        if enabled(n as u32 * 2) {
            scale[n] = card.float(address);
        }
        if enabled(n as u32 * 2 + 1) {
            offset[n] = card.float(address + 4);
        }
    }
    let shift = card.register(r::GA_OFFSET);
    for (n, shift) in [shift as i16, (shift >> 16) as i16].into_iter().enumerate() {
        offset[n] += f32::from(shift) / subpixels(card);
    }
    // The setup unit makes a number of 24 bits of the depth.
    let depth_scale = f64::from(card.float(r::SU_DEPTH_SCALE));
    let depth_offset = f64::from(card.float(r::SU_DEPTH_OFFSET));
    scale[2] = (f64::from(scale[2]) * depth_scale / LARGEST_DEPTH) as f32;
    offset[2] = ((f64::from(offset[2]) * depth_scale + depth_offset) / LARGEST_DEPTH) as f32;
    let viewport = Viewport { scale, offset };
    let identity = Viewport {
        scale: [1.0; 3],
        offset: [0.0; 3],
    };

    let clips = card.register(r::VAP_CLIP_CNTL) >> 16 & 1 == 0;
    let (xy_divided, z_divided, plain_w) = (enabled(8), enabled(9), enabled(10));
    match (xy_divided, z_divided) {
        // Hosts always cut off what is outside of their viewport. That of the card
        // can be one pixel large if it does not clip.
        (false, false) if plain_w && clips => {
            let zero_to_w = card.register(r::VAP_CNTL_STATUS) >> 22 & 1 != 0;
            let position = if zero_to_w {
                Position::Clip
            } else {
                Position::ClipSymmetric
            };
            let mut host = viewport;
            if !zero_to_w {
                // The module makes 0 to 1 of the depths from -1 to 1.
                host.offset[2] -= host.scale[2];
                host.scale[2] *= 2.0;
            }
            let module = identity;
            Ok((position, Viewports { host, module }))
        }
        (false, false) | (true, true) => {
            let position = Position::Window {
                reciprocal_w: !plain_w,
                divided: xy_divided,
            };
            Ok((position, Viewports::window(viewport)))
        }
        _ => Err(DrawError::Unsupported(
            "this kind of vertex positions (VAP_VTE_CNTL)",
        )),
    }
}

fn vertex_block(card: &R300, viewport: &Viewports) -> Vec<[f32; 4]> {
    let mut block = vec![[0.0; 4]; VERTEX_BLOCK];
    let control = card.register(r::VAP_PVS_CONST_CNTL);
    let (base, highest) = (control as usize & 0xff, control as usize >> 16 & 0xff);
    for (n, constant) in block[..=highest].iter_mut().enumerate() {
        *constant = card.vector(FIRST_CONSTANT + (base + n) % CONSTANTS);
    }
    for n in 0..CLIP_PLANES {
        block[VERTEX_CLIP_PLANES + n] = card.vector(FIRST_CLIP_PLANE + n);
    }
    let of = |[x, y, z]: [f32; 3]| [x, y, z, 0.0];
    block[VERTEX_WINDOW_SCALE] = of(viewport.module.scale);
    block[VERTEX_WINDOW_OFFSET] = of(viewport.module.offset);
    let [x, y] = [0, 1].map(|n| 1.0 / viewport.host.scale[n]);
    block[VERTEX_PIXEL] = [x, y, 0.0, 0.0];
    let limits = card.register(r::GA_POINT_MINMAX);
    let point = card.register(r::GA_POINT_SIZE);
    block[VERTEX_POINT] = [
        size(card, point),
        size(card, limits),
        size(card, limits >> 16),
        size(card, point >> 16),
    ];
    block
}

fn fragment_block(card: &R300) -> Vec<[f32; 4]> {
    let mut block = vec![[0.0; 4]; FRAGMENT_BLOCK];
    for (n, constant) in block[..fragment_form::CONSTANTS].iter_mut().enumerate() {
        let values = card.registers_from::<4>(r::US_ALU_CONST + n as u32 * 16);
        *constant = values.map(from_24_bits);
    }
    block[FRAGMENT_ALPHA][0] = (card.register(r::FG_ALPHA_FUNC) & 0xff) as f32;
    // "(0.9) fixed", but with 10 bits, of which the driver sets all for 1
    let [part, red, green, blue] = card
        .registers_from(r::FG_FOG_FACTOR)
        .map(|value| (value & 0x3ff) as f32 / 1023.0);
    block[FRAGMENT_FOG] = [red, green, blue, part];
    let [scale, offset] = card.registers_from(r::GA_FOG_SCALE).map(f32::from_bits);
    block[FRAGMENT_FOG_SCALE] = [scale, offset, 0.0, 0.0];
    block[FRAGMENT_POINT] = card.registers_from(r::GA_POINT_S0).map(f32::from_bits);
    block
}

/// Where the fog of a pixel comes from (R3xx guide, `FG_FOG_BLEND`, `GB_SELECT`).
/// What is unknown goes to what `link` ignores.
fn fog(card: &R300, link: &mut Link) -> Fog {
    let blend = card.register(r::FG_FOG_BLEND);
    if blend & 1 == 0 {
        return Fog::None;
    }
    let source = card.register(r::GB_SELECT) as usize & 7;
    match (blend >> 1 & 3, link.colors.get(source)) {
        // This gives the part of the fog, as a program in Leopard showed: ATI's driver
        // puts that of the pixel's own color into the vertices, for exponential fog
        // too, and sets -1 and 1 as factor and summand.
        (0, Some(&Some(varying))) => Fog::Linear(varying),
        (0, Some(None)) => {
            link.ignored
                .push("fog from a color that is missing (GB_SELECT)");
            Fog::None
        }
        (3, _) => Fog::Constant,
        (0, None) => {
            link.ignored
                .push("fog that depends on the depth (GB_SELECT)");
            Fog::None
        }
        _ => {
            link.ignored.push("exponential fog (FG_FOG_BLEND)");
            Fog::None
        }
    }
}

/// A sign, 7 bits of exponent and 16 of mantissa. An exponent of zero means
/// zero: there are no denormalized numbers.
fn from_24_bits(value: u32) -> f32 {
    let sign = (value >> 23 & 1) << 31;
    let exponent = value >> 16 & 0x7f;
    if exponent == 0 {
        return f32::from_bits(sign);
    }
    f32::from_bits(sign | (exponent + 127 - 63) << 23 | (value & 0xffff) << 7)
}

fn alpha_test(card: &R300) -> Compare {
    let control = card.register(r::FG_ALPHA_FUNC);
    if control >> 11 & 1 == 0 {
        return Compare::Always;
    }
    match control >> 8 & 7 {
        0 => Compare::Never,
        1 => Compare::Less,
        2 => Compare::Equal,
        3 => Compare::LessOrEqual,
        4 => Compare::Greater,
        5 => Compare::NotEqual,
        6 => Compare::GreaterOrEqual,
        _ => Compare::Always,
    }
}

fn micro_tiling(code: u32, register: &'static str) -> Result<MicroTiling, DrawError> {
    match code & 3 {
        0 => Ok(MicroTiling::Linear),
        1 => Ok(MicroTiling::Tiled),
        2 => Ok(MicroTiling::Square),
        code => Err(DrawError::reserved(register, code)),
    }
}

/// Color and depth buffers have the same bits for this.
pub(super) fn layout(pitch: u32, register: &'static str) -> Result<Layout, DrawError> {
    Ok(Layout {
        macro_tiled: pitch >> 16 & 1 != 0,
        micro_tiled: micro_tiling(pitch >> 17, register)?,
        swap: Swap::from_bits(pitch >> 19),
    })
}

/// The buffers that exist and that the program writes to
fn targets(card: &R300, program: &FragmentProgram) -> Result<Vec<Target>, DrawError> {
    let mut written = [false; TARGETS];
    for instruction in program.nodes.iter().flat_map(|node| &node.alu) {
        let color = instruction.color.target.map(|target| target.index);
        for index in color.into_iter().chain(instruction.alpha.target) {
            written[usize::from(index) % TARGETS] = true;
        }
    }
    let mut targets = Vec::new();
    for n in (0..TARGETS).filter(|&n| written[n]) {
        let output = card.register(r::US_OUT_FMT + n as u32 * 4);
        const UNUSED: u32 = 15;
        let kind = output & 0x1f;
        if kind == UNUSED {
            continue;
        }
        let pitch = card.register(r::RB3D_COLORPITCH + n as u32 * 4);
        let format = match pitch >> 21 & 0xf {
            3 => ColorFormat::Argb1555,
            4 => ColorFormat::Rgb565,
            6 => ColorFormat::Argb8888,
            7 => ColorFormat::Argb32323232,
            9 => ColorFormat::I8,
            10 => ColorFormat::Argb16161616,
            11 | 12 => return Err(DrawError::Unsupported("drawing to YUV")),
            13 => ColorFormat::Uv88,
            15 => ColorFormat::Argb4444,
            code => return Err(DrawError::reserved("RB3D_COLORPITCH", code)),
        };
        targets.push(Target {
            index: n as u8,
            address: card.register(r::RB3D_COLOROFFSET + n as u32 * 4) & !0x1f,
            pitch: pitch & 0x3ffe,
            format,
            float: (16..=21).contains(&kind),
            components: [8, 10, 12, 14].map(|shift| match output >> shift & 3 {
                0 => Channel::Alpha,
                1 => Channel::Red,
                2 => Channel::Green,
                _ => Channel::Blue,
            }),
            // "Mask specifying whether components C3, C2, C1 and C0 are signed"
            signed: [16, 17, 18, 19].map(|bit| output >> bit & 1 != 0),
            layout: if card.register(r::GB_AA_CONFIG) & SMOOTH != 0 {
                SAMPLES
            } else {
                layout(pitch, "RB3D_COLORPITCH")?
            },
        });
    }
    Ok(targets)
}

fn blend(card: &R300) -> Result<Option<Blend>, DrawError> {
    let control = card.register(r::RB3D_BLENDCNTL);
    if control & 1 == 0 {
        return Ok(None);
    }
    let color = blend_function(control, "RB3D_BLENDCNTL")?;
    let alpha = if control >> 1 & 1 != 0 {
        blend_function(card.register(r::RB3D_ABLENDCNTL), "RB3D_ABLENDCNTL")?
    } else {
        color
    };
    Ok(Some(Blend { color, alpha }))
}

const STENCIL_ENABLE: u32 = 1;
const Z_ENABLE: u32 = 1 << 1;
const Z_WRITE_ENABLE: u32 = 1 << 2;
const STENCIL_FRONT_BACK: u32 = 1 << 4;

pub(super) fn depth(card: &R300) -> Result<Option<Depth>, DrawError> {
    let control = card.register(r::ZB_CNTL);
    if control & (STENCIL_ENABLE | Z_ENABLE) == 0 {
        return Ok(None);
    }
    let format = card.register(r::ZB_FORMAT);
    let pitch = card.register(r::ZB_DEPTHPITCH);
    let tests = control & Z_ENABLE != 0;
    let mut layout = layout(pitch, "ZB_DEPTHPITCH")?;
    if let Some(samples) = samples(card) {
        layout.micro_tiled = MicroTiling::Samples(samples);
    }
    Ok(Some(Depth {
        address: card.register(r::ZB_DEPTHOFFSET) & !0x1f,
        pitch: pitch & 0x3ffc,
        format: match format & 0xf {
            0 => DepthFormat::Integer16,
            1 => DepthFormat::Float16 {
                leading_ones: format >> 4 & 1 != 0,
            },
            2 => DepthFormat::Integer24Stencil8,
            code => return Err(DrawError::reserved("ZB_FORMAT", code)),
        },
        layout,
        compare: if tests {
            compare(card.register(r::ZB_ZSTENCILCNTL))
        } else {
            Compare::Always
        },
        // Guess: like in both graphics APIs, nothing is written without a test.
        write: tests && control & Z_WRITE_ENABLE != 0,
    }))
}

fn stencil(card: &R300) -> Option<Stencil> {
    let control = card.register(r::ZB_CNTL);
    if control & STENCIL_ENABLE == 0 {
        return None;
    }
    let functions = card.register(r::ZB_ZSTENCILCNTL);
    let operation = |shift: u32| stencil_operation(functions >> shift);
    let face = |shift: u32| StencilFace {
        compare: compare(functions >> shift),
        fail: operation(shift + 3),
        depth_pass: operation(shift + 6),
        depth_fail: operation(shift + 9),
    };
    let front = face(3);
    let [reference, compare_mask, write_mask, _] =
        card.register(r::ZB_STENCILREFMASK).to_le_bytes();
    Some(Stencil {
        reference,
        compare_mask,
        write_mask,
        front,
        back: if control & STENCIL_FRONT_BACK != 0 {
            face(15)
        } else {
            front
        },
    })
}

/// 6 samples in each of 4 pixels
const ALL_SAMPLES: u32 = 0x00ff_ffff;

/// Bits of `SC_SCREENDOOR` that matter. It has six for each of four pixels, and with
/// fewer samples only the lowest of them (R5xx guide, 10.8.1).
fn existing_samples(card: &R300) -> u32 {
    match samples(card) {
        Some(samples) => ((1 << samples) - 1) * 0b1_000001_000001_000001,
        None => ALL_SAMPLES,
    }
}

/// How many there are of a pixel, if it has several
pub(super) fn samples(card: &R300) -> Option<u8> {
    let config = card.register(r::GB_AA_CONFIG);
    (config & SMOOTH != 0).then(|| number(config))
}

/// The number of samples in `GB_AA_CONFIG`
pub(super) fn number(config: u32) -> u8 {
    [2, 3, 4, 6][config as usize >> 1 & 3]
}

/// Splits the scissor rectangle along the clip rectangles and returns the parts
/// that are visible.
fn areas(card: &R300) -> Vec<Area> {
    // Corners are inclusive, and the R300 adds this to them. Only Mesa tells.
    const OFFSET: u32 = 1440;
    let corner = |address, inclusive: u32| {
        let value = card.register(address);
        [value & 0x1fff, value >> 13 & 0x1fff].map(|v| (v + inclusive).saturating_sub(OFFSET))
    };
    let area = |start, end| {
        let ([left, top], [right, bottom]) = (corner(start, 0), corner(end, 1));
        Area {
            left,
            top,
            right,
            bottom,
        }
    };
    let scissor = area(r::SC_SCISSOR0, r::SC_SCISSOR1);
    let clips = [0, 1, 2, 3].map(|n| {
        let start = r::SC_CLIP_0_A + n * 8;
        area(start, start + 4)
    });
    let rule = card.register(r::SC_CLIP_RULE) & 0xffff;

    let cuts = |edges: fn(&Area) -> [u32; 2]| {
        let [start, end] = edges(&scissor);
        let mut cuts = vec![start, end];
        let inner = clips.iter().flat_map(edges);
        cuts.extend(inner.filter(|cut| (start..end).contains(cut)));
        cuts.sort_unstable();
        cuts.dedup();
        cuts
    };
    let (columns, rows) = (cuts(|a| [a.left, a.right]), cuts(|a| [a.top, a.bottom]));
    let mut areas: Vec<Area> = Vec::new();
    // Without any sample to cover, nothing is drawn.
    let samples = card.register(r::SC_SCREENDOOR) & existing_samples(card);
    if samples == 0 || scissor.left >= scissor.right || scissor.top >= scissor.bottom {
        return areas;
    }
    for row in rows.windows(2) {
        // Parts next to each other become one, and so do the same parts below.
        let mut line: Vec<Area> = Vec::new();
        for column in columns.windows(2) {
            let inside = clips.iter().enumerate().fold(0, |flags, (n, clip)| {
                let inside = (clip.left..clip.right).contains(&column[0])
                    && (clip.top..clip.bottom).contains(&row[0]);
                flags | u32::from(inside) << n
            });
            if rule >> inside & 1 == 0 {
                continue;
            }
            match line.last_mut() {
                Some(last) if last.right == column[0] => last.right = column[1],
                _ => line.push(Area {
                    left: column[0],
                    top: row[0],
                    right: column[1],
                    bottom: row[1],
                }),
            }
        }
        for part in line {
            let above = areas.iter_mut().find(|above| {
                [above.left, above.right, above.bottom] == [part.left, part.right, part.top]
            });
            match above {
                Some(above) => above.bottom = part.bottom,
                None => areas.push(part),
            }
        }
    }
    areas
}

fn fill(card: &R300) -> Result<[Fill; 2], DrawError> {
    let mode = card.register(r::GA_POLY_MODE);
    if mode & 3 == 0 {
        return Ok([Fill::Solid; 2]);
    }
    let fill = |shift: u32| match mode >> shift & 7 {
        0 => Ok(Fill::Points),
        1 => Ok(Fill::Lines),
        2 => Ok(Fill::Solid),
        code => Err(DrawError::reserved("GA_POLY_MODE", code)),
    };
    Ok([fill(4)?, fill(7)?])
}

fn depth_bias(card: &R300) -> [Option<DepthBias>; 2] {
    let enable = card.register(r::SU_POLY_OFFSET_ENABLE);
    [0, 1].map(|face| {
        (enable >> face & 1 != 0).then(|| {
            let registers = r::SU_POLY_OFFSET_FRONT_SCALE + face * 8;
            DepthBias {
                constant: (f64::from(card.float(registers + 4)) / LARGEST_DEPTH) as f32,
                // The card measures the slope from one subpixel to the next.
                slope: card.float(registers) / subpixels(card),
            }
        })
    })
}

/// The textures that the program uses
fn textures(card: &R300, program: &FragmentProgram) -> Result<Vec<Texture>, DrawError> {
    let mut used = [false; TEXTURE_UNITS];
    for instruction in program.nodes.iter().flat_map(|node| &node.textures) {
        if instruction.opcode != TextureOpcode::Kill {
            used[usize::from(instruction.texture) % TEXTURE_UNITS] = true;
        }
    }
    let enabled = card.register(r::TX_ENABLE);
    (0..TEXTURE_UNITS as u32)
        .filter(|&unit| used[unit as usize] && enabled >> unit & 1 != 0)
        .map(|unit| texture(card, unit))
        .collect()
}

fn texture(card: &R300, unit: u32) -> Result<Texture, DrawError> {
    let register = |first| card.register(first + unit * 4);
    let [size, format, pitch] = [r::TX_FORMAT0, r::TX_FORMAT1, r::TX_FORMAT2].map(register);
    let [filter, more] = [r::TX_FILTER0, r::TX_FILTER1].map(register);
    let offset = register(r::TX_OFFSET);
    let kind = match format >> 25 & 3 {
        0 => TextureKind::Plane,
        1 => TextureKind::Volume,
        2 => TextureKind::Cube,
        code => return Err(DrawError::reserved("TX_FORMAT1", code)),
    };
    let source = |shift: u32| match format >> shift & 7 {
        component @ 0..=3 => TextureSource::Component(component as u8),
        4 => TextureSource::Zero,
        _ => TextureSource::One,
    };
    let filtering = |shift: u32| match filter >> shift & 3 {
        // Guess for the reserved value, which the filters below replace
        0 | 1 => Filter::Nearest,
        2 => Filter::Linear,
        _ => Filter::Anisotropic,
    };
    let optional = |shift: u32| (filter >> shift & 3 != 0).then(|| filtering(shift));
    Ok(Texture {
        unit: unit as u8,
        address: offset & !0x1f,
        kind,
        format: texture_format(format & 0x1f)?,
        width: (size & 0x7ff) + 1,
        height: (size >> 11 & 0x7ff) + 1,
        depth: if kind == TextureKind::Volume {
            1 << (size >> 22 & 0xf)
        } else {
            1
        },
        pitch: (size >> 31 != 0).then_some((pitch & 0x3fff) + 1),
        levels: (size >> 26 & 0xf) + 1,
        faces_apart: None,
        layout: Layout {
            macro_tiled: offset >> 2 & 1 != 0,
            micro_tiled: micro_tiling(offset >> 3, "TX_OFFSET")?,
            swap: Swap::from_bits(offset),
        },
        signed: [5, 6, 7, 8].map(|bit| format >> bit & 1 != 0),
        swizzle: [source(12), source(15), source(18), source(9)],
        gamma: format >> 21 & 1 != 0,
        yuv: match format >> 22 & 3 {
            0 => YuvConversion::None,
            1 => YuvConversion::Clamped,
            2 => YuvConversion::Unclamped,
            code => return Err(DrawError::reserved("TX_FORMAT1", code)),
        },
        wrap: [0, 3, 6].map(|shift| wrap(filter >> shift)),
        magnify: filtering(9),
        minify: filtering(11),
        mipmap: optional(13),
        layers: optional(15),
        largest_level: filter >> 17 & 0xf,
        // Signed, with 5 bits after the point
        level_bias: ((more << 19) as i32 >> 22) as f32 / 32.0,
        anisotropy: 1 << (filter >> 21 & 7).min(4),
        border: register(r::TX_BORDER_COLOR),
    })
}

fn wrap(code: u32) -> Wrap {
    match code & 7 {
        0 => Wrap::Repeat,
        1 => Wrap::Mirror,
        2 => Wrap::ClampToEdge,
        3 => Wrap::MirrorOnceToEdge,
        4 => Wrap::ClampHalfToBorder,
        5 => Wrap::MirrorOnceHalfToBorder,
        6 => Wrap::ClampToBorder,
        _ => Wrap::MirrorOnceToBorder,
    }
}

fn texture_format(code: u32) -> Result<TextureFormat, DrawError> {
    use TextureFormat as F;
    const FORMATS: [TextureFormat; 31] = [
        F::X8,
        F::X16,
        F::X4Y4,
        F::X8Y8,
        F::X16Y16,
        F::X3Y3Z2,
        F::X5Y6Z5,
        F::X6Y5Z5,
        F::X11Y11Z10,
        F::X10Y11Z11,
        F::X4Y4Z4W4,
        F::X1Y5Z5W5,
        F::X8Y8Z8W8,
        F::X2Y10Z10W10,
        F::X16Y16Z16W16,
        F::Dxt1,
        F::Dxt3,
        F::Dxt5,
        F::Y8,
        F::Avyu444,
        F::Vyuy422,
        F::Yvyu422,
        F::Mpeg16,
        F::Mpeg16x2,
        F::Float16,
        F::Float16x2,
        F::Float16x4,
        F::Float32,
        F::Float32x2,
        F::Float32x4,
        F::DepthFloat24,
    ];
    let format = FORMATS.get(code as usize).copied();
    format.ok_or(DrawError::reserved("TX_FORMAT1", code))
}

fn ignored(card: &R300, link: Link) -> Vec<&'static str> {
    let mut ignored = link.ignored;
    let mut check = |register, mask, what| {
        if card.register(register) & mask != 0 {
            ignored.push(what);
        }
    };
    check(r::FG_ALPHA_FUNC, 1 << 16, "alpha to mask (FG_ALPHA_FUNC)");
    check(
        r::RB3D_CCTL,
        3 << 5,
        "writing a color to several targets (RB3D_CCTL)",
    );
    check(r::RB3D_CCTL, 1 << 7, "comparing colors (RB3D_CCTL)");
    check(r::GB_SELECT, 1 << 3, "W as the depth (GB_SELECT)");
    check(r::ZB_CNTL, 1 << 3, "signed depths (ZB_CNTL)");
    check(r::SU_TEX_WRAP, !0, "cylindrical wrapping (SU_TEX_WRAP)");
    check(
        r::VAP_CLIP_CNTL,
        1 << 17,
        "culling at planes (VAP_CLIP_CNTL)",
    );
    let existing = existing_samples(card);
    let samples = card.register(r::SC_SCREENDOOR) & existing;
    if samples != 0 && samples != existing {
        ignored.push("drawing only some samples (SC_SCREENDOOR)");
    }
    ignored.dedup();
    ignored
}
