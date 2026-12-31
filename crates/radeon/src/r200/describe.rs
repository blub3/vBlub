//! From register values to a [`Draw`] (Mesa's r200_reg.h)

use super::depth::{bias, depth, stencil};
use super::programs::Programs;
use super::registers as r;
use super::stages::{self, CUBE, DIFFUSE, UNITS, VOLUME, is_enabled, use_of_coordinates};
use super::vertex_code::{self, RESULTS};
use super::vertex_unit::{
    ALPHA, MATRICES, SCALES, Unit, all, constant, input, result, temporary, unknown_coordinates,
};
use super::vertices::{
    COLOR, COORDINATES, FOG, NORMAL, POINT_SIZE, POSITION, SECOND, Source, Vertices,
};
use super::{R200, lights};
use crate::card::Board;
use crate::draw::codes::{Viewports, argb, blend_function, compare};
use crate::draw::lines::{Ends, widen};
use crate::draw::{
    Area, Blend, ColorFormat, Draw, DrawError, Fill, Filter, Layout, MicroTiling, Swap, Target,
    Texture, TextureFormat, TextureSource, Topology, Viewport, Wrap, YuvConversion,
};
use crate::shader::fragment::{Channel, TARGETS};
use crate::shader::vertex::{Component, VectorOpcode, VectorSource, VertexProgram};
use crate::spirv::{
    CLIP_PLANES, Clamp, Compare, FRAGMENT_ALPHA, FRAGMENT_BIASES, FRAGMENT_BLOCK, FRAGMENT_FOG,
    FRAGMENT_FOG_SCALE, Fog, FragmentInterface, Initial, Output, PointSize, Position,
    TEXTURE_UNITS, TextureKind, VERTEX_BLOCK, VERTEX_CLIP_PLANES, VERTEX_PIXEL, VERTEX_POINT,
    VERTEX_WINDOW_OFFSET, VERTEX_WINDOW_SCALE, Varying, VertexInterface,
};

/// `R200_VS_UCP_ADDR`: vector with the first of the program's clip planes
const FIRST_CLIP_PLANE: usize = 0x60;

/// Outputs of the vertex program. Those of the texture units follow [`FIRST_SET`].
const FRONT: [u8; 2] = [1, 8];
const BACK: [u8; 2] = [9, 10];
const FIRST_SET: u8 = 2;
/// How much of its own color a pixel keeps in the fog, in W
const FOG_PART: u8 = 11;
/// In X
const SIZE_OF_POINT: u8 = 12;

/// Describes a primitive: `control` is `SE_VF_CNTL`.
pub(super) fn describe(
    card: &R200,
    programs: &mut Programs,
    control: u32,
    vertices: Source,
    board: &mut dyn Board,
) -> Result<Draw, DrawError> {
    refuse(card)?;
    let vertices = Vertices::new(card, control, vertices, board)?;
    let has = |index| vertices.inputs.iter().any(|input| input.index == index);
    let fragment_program = programs.fragment(card)?;
    let units = (0..UNITS).filter(|&unit| is_enabled(card, unit));
    let textures = units
        .map(|unit| texture(card, unit))
        .collect::<Result<Vec<_>, _>>()?;
    let target = target(card)?;

    let (position, viewports) = position(card)?;
    let mut link = Link::default();
    let mut unit = vertex_unit(card, &has, &textures, &mut link)?;
    let planes = clip_planes(card).unwrap_or_default();
    unit.block[VERTEX_CLIP_PLANES..][..CLIP_PLANES].copy_from_slice(&planes.values);
    let of = |[x, y, z]: [f32; 3]| [x, y, z, 0.0];
    unit.block[VERTEX_WINDOW_SCALE] = of(viewports.module.scale);
    unit.block[VERTEX_WINDOW_OFFSET] = of(viewports.module.offset);
    let [x, y] = [0, 1].map(|n| 1.0 / viewports.host.scale[n]);
    unit.block[VERTEX_PIXEL] = [x, y, 0.0, 0.0];
    // Nobody writes the size for points of one pixel, nor the largest one.
    let size = card.register(r::RE_POINTSIZE);
    let [size, largest] =
        [(size, 1.0), (size >> 16, LARGEST_POINT)].map(|(value, missing)| match value & 0xffff {
            0 => missing,
            value => value as f32 / 16.0,
        });
    unit.block[VERTEX_POINT] = [size, 1.0, largest, size];
    let Link {
        varyings,
        registers,
        flat,
        fog,
        has_size,
        ..
    } = link;

    let mut fragment_block = vec![[0.0; 4]; FRAGMENT_BLOCK];
    for (n, constant) in (0..).zip(&mut fragment_block[..8]) {
        *constant = argb(card.register(r::PP_TFACTOR + n * 4));
    }
    let [red, green, blue, _] = argb(card.register(r::PP_FOG_COLOR));
    fragment_block[FRAGMENT_FOG] = [red, green, blue, 0.0];
    // The varying has the part of the pixel's own color.
    fragment_block[FRAGMENT_FOG_SCALE] = [-1.0, 1.0, 0.0, 0.0];
    let misc = card.register(r::PP_MISC);
    fragment_block[FRAGMENT_ALPHA][0] = (misc & 0xff) as f32;
    let mut fragment_interface = FragmentInterface {
        varyings: varyings.len() as u8,
        flat,
        linear: card.register(r::RE_CNTL) >> 3 & 1 == 0,
        registers,
        textures: [None; TEXTURE_UNITS],
        biased: 0,
        keyed: 0,
        lookups: Default::default(),
        output: Output::Color,
        targets: [false; TARGETS],
        alpha_test: if card.register(r::PP_CNTL) >> 23 & 1 != 0 {
            compare(misc >> 8)
        } else {
            Compare::Always
        },
        depth: false,
        float_targets: [false; TARGETS],
        fog,
        logic: None,
        rounded: [[0; 4]; TARGETS],
    };
    fragment_interface.targets[0] = true;
    for texture in &textures {
        let unit = usize::from(texture.unit);
        fragment_interface.textures[unit] = Some(texture.kind);
        if texture.mipmap.is_some() && texture.level_bias != 0.0 {
            fragment_interface.biased |= 1 << unit;
            fragment_block[FRAGMENT_BIASES + unit / 4][unit % 4] = texture.level_bias;
        }
    }
    let raster = card.register(r::RB3D_CNTL);
    let faces = card.register(r::SE_CNTL);
    let is_transformed = card.register(r::SE_VAP_CNTL) & TRANSFORM != 0;
    let transformed_faces = match is_transformed {
        true => card.register(r::SE_TCL_UCP_VERT_BLEND_CTL),
        false => 0,
    };
    // `WIDELINE_ENABLE`
    let line_width = match faces >> 20 & 1 {
        0 => 1.0,
        _ => (card.register(r::SE_LINE_WIDTH) & 0xffff) as f32 / 16.0,
    };
    let mut draw = Draw {
        topology: vertices.topology,
        indices: vertices.indices,
        vertex_count: vertices.count,
        vertex_program: programs.vertex(VertexProgram { steps: unit.steps }),
        vertex_interface: VertexInterface {
            inputs: vertices
                .inputs
                .iter()
                .fold(0, |all, input| all | 1 << input.index),
            position,
            point_size: match vertices.topology {
                Topology::Points if has_size => PointSize::Output(SIZE_OF_POINT),
                Topology::Points => PointSize::Uniform,
                _ => PointSize::None,
            },
            clip_planes: planes.used,
            varyings,
        },
        inputs: vertices.inputs,
        vertex_block: unit.block,
        fragment_program,
        fragment_interface,
        fragment_block,
        textures,
        color_mask: color_mask(card, target.format).unwrap_or([true; 4]),
        targets: vec![target],
        blend: blend(card)?,
        blend_constant: argb(card.register(r::RB3D_BLENDCOLOR)),
        logic_operation: Some((card.register(r::RB3D_ROPCNTL) >> 8 & 0xf) as u8)
            .filter(|&code| raster >> 6 & 1 != 0 && code != 0xc),
        depth: depth(card)?,
        stencil: stencil(card),
        viewport: viewports.host,
        depth_clip: is_transformed,
        areas: area(card).into_iter().collect(),
        // Both units can hide faces.
        cull_front: faces >> 3 & 3 == HIDDEN || transformed_faces >> 29 & 1 != 0,
        cull_back: faces >> 1 & 3 == HIDDEN || transformed_faces >> 30 & 1 != 0,
        // The bit is for counterclockwise, on the screen, whose lines count downward.
        front_positive: faces & 1 == 0,
        fill: [faces >> 3, faces >> 1].map(fill),
        depth_bias: bias(card),
        line_width,
        samples: 1,
        ignored: ignored(card, fog),
    };
    // Hosts draw lines with a width of 1 as well.
    if draw.topology == Topology::Lines && line_width > 1.0 {
        // As Apple's own renderer draws them, which is what OpenGL asks for
        widen(&mut draw, Ends::Square, None);
    }
    Ok(draw)
}

/// More than any chip of this time draws
const LARGEST_POINT: f32 = 2048.0;

fn fill(code: u32) -> Fill {
    match code & 3 {
        1 => Fill::Points,
        2 => Fill::Lines,
        _ => Fill::Solid,
    }
}

/// What goes from the vertices to the pixels
#[derive(Default)]
struct Link {
    varyings: Vec<Varying>,
    /// Registers of the pixel's program that it fills
    registers: Vec<(u8, [Initial; 4])>,
    flat: u16,
    fog: Fog,
    /// Vertices have their own sizes of points.
    has_size: bool,
}

impl Link {
    fn varying(&mut self, output: u8, clamp: Clamp) -> u8 {
        self.varyings.push(Varying {
            output,
            color: clamp,
            alpha: clamp,
        });
        self.varyings.len() as u8 - 1
    }

    /// Passes an output, and perhaps another one for backs, to a register.
    fn pass(&mut self, output: u8, back: Option<u8>, register: u8, clamp: Clamp) -> u8 {
        let index = self.varying(output, clamp);
        let back = back.map(|back| self.varying(back, clamp));
        let components = [0, 1, 2, 3].map(|component| Initial::Varying {
            index,
            component,
            back,
        });
        self.registers.push((register, components));
        index
    }
}

/// The steps of the vertex unit
fn vertex_unit<'a>(
    card: &'a R200,
    has: &impl Fn(u8) -> bool,
    textures: &[Texture],
    link: &mut Link,
) -> Result<Unit<'a>, DrawError> {
    let mut unit = Unit::new(card, vec![[0.0; 4]; VERTEX_BLOCK]);
    let is_transformed = card.register(r::SE_VAP_CNTL) & TRANSFORM != 0;
    let has_program = vertex_code::is_on(card);
    let is_lit = !has_program && lights::are_on(card);
    // `SE_TCL_OUTPUT_VTX_COMP_SEL`, for programs
    let gives = |bit: u32| card.register(r::SE_TCL_OUTPUT_VTX_COMP_SEL) >> bit & 1 != 0;
    let everything = [true; 4];
    let mut colors = [has(COLOR), has(SECOND)];
    let mut backs = [None; 2];
    if has_program {
        for (to, from) in unit.block.iter_mut().zip(vertex_code::constants(card)) {
            *to = from;
        }
        unit.steps = vertex_code::steps(card)?;
        let sources = [temporary(RESULTS.place)];
        unit.put(VectorOpcode::Add, &sources, result(0, everything));
        colors = [gives(8), gives(9)];
        for n in (0..2).filter(|&n| colors[n]) {
            let sources = [temporary(RESULTS.colors[n])];
            unit.put(VectorOpcode::Add, &sources, result(FRONT[n], everything));
        }
    } else {
        if is_transformed {
            let matrix = card.register(r::SE_TCL_MATRIX_SEL_2) as usize & 0xff;
            for n in 0..4 {
                unit.set(n as u8, card.vector(MATRICES + matrix * 4 + n));
                let sources = [input(POSITION), constant(n as u8)];
                let mask = [0, 1, 2, 3].map(|component| component == n);
                unit.put(VectorOpcode::DotProduct, &sources, result(0, mask));
            }
        } else {
            unit.put(VectorOpcode::Add, &[input(POSITION)], result(0, everything));
        }
        if is_lit {
            lights::refuse(card)?;
            if !has(NORMAL) {
                return Err(DrawError::Unsupported(
                    "lights without directions of faces (SE_VTX_FMT_0)",
                ));
            }
            lights::add(&mut unit, has, [FRONT, BACK]);
            colors = [true, lights::have_two_colors(card)];
            if lights::have_two_sides(card) {
                backs = BACK.map(Some);
            }
        }
        for (n, from) in [COLOR, SECOND].into_iter().enumerate() {
            if !is_lit && colors[n] {
                unit.put(
                    VectorOpcode::Add,
                    &[input(from)],
                    result(FRONT[n], everything),
                );
            }
        }
    }
    let mut varyings = [None; 2];
    for (n, register) in [DIFFUSE, stages::SECOND].into_iter().enumerate() {
        if colors[n] {
            varyings[n] = Some(link.pass(FRONT[n], backs[n], register, Clamp::One));
        }
    }
    const FLAT: u32 = 1;
    if card.register(r::SE_CNTL) >> 8 & 3 == FLAT {
        link.flat = ((1u32 << link.varyings.len()) - 1) as u16;
    }
    fog(&mut unit, has, varyings, link);
    if has_program && gives(25) || !has_program && has(POINT_SIZE) {
        let size = if has_program {
            temporary(RESULTS.point_size)
        } else {
            input(POINT_SIZE)
        };
        unit.put(
            VectorOpcode::Add,
            &[size],
            result(SIZE_OF_POINT, everything),
        );
        link.has_size = true;
    }

    // `VTX_ST_DENORMALIZED`: coordinates count texels, but only those of textures of any
    // size. Leopard draws with both kinds at once, and has from 0 to 1 for the other one.
    let in_texels = card.register(r::SE_VTE_CNTL) >> 12 & 1 != 0;
    for texture in textures {
        let number = u32::from(texture.unit);
        let set = card.texture_register(r::PP_TXFORMAT, number) >> 24 & 7;
        let set = (set as u8).min(5);
        let output = FIRST_SET + texture.unit;
        let has_layer = matches!(use_of_coordinates(card, number), CUBE | VOLUME);
        let made = if has_program {
            gives(16 + u32::from(set)).then(|| temporary(RESULTS.sets[usize::from(set)]))
        } else if is_transformed {
            if unknown_coordinates(card, set) {
                return Err(DrawError::Unsupported(
                    "coordinates from this place (SE_TCL_TEX_PROC_CTL_1)",
                ));
            }
            unit.coordinates(set, has_layer)
        } else {
            None
        };
        let from = if has_program {
            made
        } else {
            made.or_else(|| has(COORDINATES + set).then(|| input(COORDINATES + set)))
        };
        if let Some(from) = from {
            let factors = if in_texels && texture.pitch.is_some() {
                let [width, height] = [texture.width, texture.height].map(|size| 1.0 / size as f32);
                [width, height, 1.0, 1.0]
            } else {
                [1.0; 4]
            };
            if factors == [1.0; 4] {
                unit.put(VectorOpcode::Add, &[from], result(output, everything));
            } else {
                let scale = scale(has_program, texture.unit);
                unit.set(scale, factors);
                let sources = [from, constant(scale)];
                unit.put(VectorOpcode::Multiply, &sources, result(output, everything));
            }
        } else {
            // Guess: all vertices are at the same place then. ATI's driver for Mac OS 9
            // clears depths like that, where the color does not matter.
            let mut place = VectorSource::ZERO;
            place.components[3] = Component::One;
            unit.put(VectorOpcode::Add, &[place], result(output, everything));
        }
        link.pass(output, None, texture.unit, Clamp::None);
    }
    Ok(unit)
}

/// The constant with the size of a texel. Programs have 192 of their own.
fn scale(has_program: bool, unit: u8) -> u8 {
    if has_program {
        192 + unit
    } else {
        SCALES + unit
    }
}

/// Where the part of the fog comes from (`PP_FOG_COLOR`)
fn fog(unit: &mut Unit, has: &impl Fn(u8) -> bool, colors: [Option<u8>; 2], link: &mut Link) {
    let card = unit.card;
    if card.register(r::PP_CNTL) >> 22 & 1 == 0 {
        return;
    }
    let is_transformed = card.register(r::SE_VAP_CNTL) & TRANSFORM != 0;
    let has_program = vertex_code::is_on(card);
    let found = match card.register(r::PP_FOG_COLOR) >> 25 & 7 {
        2 => colors[0],
        // What the vertex unit calculates goes there, too.
        3 if is_transformed && !has_program && unit.fog(FOG_PART) => {
            Some(link.varying(FOG_PART, Clamp::One))
        }
        3 => colors[1],
        4 if has_program || has(FOG) => {
            let from = if has_program {
                temporary(RESULTS.fog)
            } else {
                input(FOG)
            };
            let sources = [all(from, Component::X)];
            unit.put(VectorOpcode::Add, &sources, result(FOG_PART, ALPHA));
            Some(link.varying(FOG_PART, Clamp::One))
        }
        _ => None,
    };
    link.fog = found.map_or(Fog::None, Fog::Linear);
}

/// The vertex unit is on, in `SE_VAP_CNTL`.
const TRANSFORM: u32 = 1;
/// A kind of faces in `SE_CNTL`
const HIDDEN: u32 = 0;

/// Names what is missing and would make a picture useless.
fn refuse(card: &R200) -> Result<(), DrawError> {
    let vertex_unit = card.register(r::SE_VAP_CNTL);
    let what = if vertex_unit & 0b101 == 0b100 {
        "vertex programs without the vertex unit (SE_VAP_CNTL)"
    } else if card.register(r::PP_CNTL_X) != 0 || card.register(r::PP_CNTL) >> 19 & 1 != 0 {
        "fragment programs (PP_CNTL_X, PP_CNTL)"
    } else {
        return Ok(());
    };
    Err(DrawError::Unsupported(what))
}

/// The clip planes of the program, for clip coordinates
#[derive(Default)]
struct ClipPlanes {
    /// A bit for each
    used: u8,
    values: [[f32; 4]; CLIP_PLANES],
}

/// Returns None if the matrix does not lead back from clip coordinates.
fn clip_planes(card: &R200) -> Option<ClipPlanes> {
    const IN_CLIP_SPACE: u32 = 1 << 0;
    const IN_MODEL_SPACE: u32 = 1 << 1;
    const CLIPS_NOTHING: u32 = 1 << 11;
    let control = card.register(r::SE_TCL_UCP_VERT_BLEND_CTL);
    let used = (control >> 2 & 0x3f) as u8;
    let is_transformed = card.register(r::SE_VAP_CNTL) & TRANSFORM != 0;
    if used == 0 || control & CLIPS_NOTHING != 0 || !is_transformed {
        return Some(ClipPlanes::default());
    }
    let matrix = |select| {
        let first = MATRICES + (card.register(select) as usize & 0xff) * 4;
        [0, 1, 2, 3].map(|n| card.vector(first + n).map(f64::from))
    };
    let mut values = [0, 1, 2, 3, 4, 5].map(|n| card.vector(FIRST_CLIP_PLANE + n));
    if control & IN_CLIP_SPACE == 0 {
        let to_clip = matrix(r::SE_TCL_MATRIX_SEL_2);
        // Quake 3 lets things grow from nothing. Then all is in one point.
        if to_clip.iter().all(|row| row[..3] == [0.0; 3]) {
            return Some(ClipPlanes::default());
        }
        let mut back = inverse(to_clip)?;
        if control & IN_MODEL_SPACE == 0 {
            // Seen with Quake 3 for Mac OS 9: then they are where the viewer is at 0.
            back = product(matrix(r::SE_TCL_MATRIX_SEL_0), back);
        }
        for plane in &mut values {
            let [value, ..] = product([plane.map(f64::from), [0.0; 4], [0.0; 4], [0.0; 4]], back);
            *plane = value.map(|value| value as f32);
        }
    }
    Some(ClipPlanes { used, values })
}

type Matrix = [[f64; 4]; 4];

fn product(a: Matrix, b: Matrix) -> Matrix {
    let columns = [0, 1, 2, 3];
    a.map(|row| columns.map(|n| (0..4).map(|k| row[k] * b[k][n]).sum()))
}

/// By elimination, with the largest number of each column
fn inverse(mut from: Matrix) -> Option<Matrix> {
    let mut to = [0, 1, 2, 3].map(|n| [0, 1, 2, 3].map(|k| f64::from(u8::from(n == k))));
    for n in 0..4 {
        let largest = (n..4).max_by(|&a, &b| from[a][n].abs().total_cmp(&from[b][n].abs()))?;
        from.swap(n, largest);
        to.swap(n, largest);
        let factor = 1.0 / from[n][n];
        if !factor.is_finite() {
            return None;
        }
        from[n] = from[n].map(|value| value * factor);
        to[n] = to[n].map(|value| value * factor);
        for other in (0..4).filter(|&other| other != n) {
            let factor = from[other][n];
            for k in 0..4 {
                from[other][k] -= factor * from[n][k];
                to[other][k] -= factor * to[n][k];
            }
        }
    }
    Some(to)
}

fn ignored(card: &R200, fog: Fog) -> Vec<&'static str> {
    let on = |register, mask| card.register(register) & mask != 0;
    const FLAT: u32 = 1;
    const SMOOTH: u32 = 2;
    let shading = card.register(r::SE_CNTL);
    let shadings = [shading >> 8 & 3, shading >> 10 & 3];
    let is_masked = target(card).is_ok_and(|target| color_mask(card, target.format).is_none());
    let turns = |register, bit: u32| card.register(register) >> bit & 1;
    let missing = [
        (
            on(r::PP_CNTL, 1 << 22) && fog == Fog::None,
            "fog from this place (PP_FOG_COLOR)",
        ),
        (on(r::PP_CNTL, 3 << 24), "smooth edges (PP_CNTL)"),
        (is_masked, "writing only some bits (RB3D_PLANEMASK)"),
        (
            shadings != [SMOOTH; 2] && shadings != [FLAT; 2],
            "solid colors, or others than alpha (SE_CNTL)",
        ),
        (
            on(r::SE_TCL_UCP_VERT_BLEND_CTL, 3 << 29)
                && turns(r::SE_TCL_UCP_VERT_BLEND_CTL, 28) != turns(r::SE_CNTL, 0),
            "two kinds of front faces (SE_CNTL, SE_TCL_UCP_VERT_BLEND_CTL)",
        ),
        (on(r::RE_CNTL, 0b101), "patterns (RE_CNTL)"),
        (
            // They do not matter while the driver has calculated the vertices itself.
            on(r::SE_VAP_CNTL, 1)
                && on(r::SE_TCL_LIGHT_MODEL_CTL_0, lights::ENABLE)
                && !lights::are_on(card)
                && !vertex_code::is_on(card),
            "lights (SE_TCL_LIGHT_MODEL_CTL_0)",
        ),
        (
            clip_planes(card).is_none(),
            "clip planes with a flat matrix (SE_TCL_MATRIX_SEL_2)",
        ),
        (
            on(r::RE_AUX_SCISSOR_CNTL, 0x67 << 24),
            "more scissors (RE_AUX_SCISSOR_CNTL)",
        ),
        (
            (0..UNITS).any(|unit| {
                let format = card.texture_register(r::PP_TXFORMAT, unit);
                is_enabled(card, unit) && format >> 28 & 3 != 0
            }),
            "chroma keys and masks (PP_TXFORMAT)",
        ),
    ];
    let missing = missing.into_iter().filter(|(is_missing, _)| *is_missing);
    missing.map(|(_, what)| what).collect()
}

/// Which components the draw writes, or none if a component has bits of both kinds
fn color_mask(card: &R200, format: ColorFormat) -> Option<[bool; 4]> {
    const ENABLE: u32 = 1 << 1;
    if card.register(r::RB3D_CNTL) & ENABLE == 0 {
        return Some([true; 4]);
    }
    // Blue has the lowest bits, then green, red and alpha.
    let [blue, green, red, alpha] = match format {
        ColorFormat::Argb1555 => [5, 5, 5, 1],
        ColorFormat::Rgb565 => [5, 6, 5, 0],
        ColorFormat::Argb4444 => [4; 4],
        _ => [8; 4],
    };
    let mask = card.register(r::RB3D_PLANEMASK);
    let part = |from: u32, bits: u32| {
        let all = (1 << bits) - 1;
        let part = mask >> from & all;
        (part == 0 || part == all).then_some(part != 0)
    };
    Some([
        part(blue + green, red)?,
        part(blue, green)?,
        part(0, blue)?,
        part(blue + green + red, alpha)?,
    ])
}

fn position(card: &R200) -> Result<(Position, Viewports), DrawError> {
    let control = card.register(r::SE_VTE_CNTL);
    let is_transformed = card.register(r::SE_VAP_CNTL) & TRANSFORM != 0;
    // Whether x and y, and z, are already divided by w, and whether that is not 1/w
    let [xy_divided, z_divided, plain_w] = [8, 9, 10].map(|bit| control >> bit & 1 != 0);
    // Without a W, which is 1 then, it is the same. ATI's driver for Mac OS 9 shows video
    // like that, and only says that x and y are divided.
    const HAS_W: u32 = 1 << 1;
    let is_mixed = xy_divided != z_divided && card.register(r::SE_VTX_FMT_0) & HAS_W != 0;
    if is_mixed || is_transformed && (xy_divided || z_divided || !plain_w) {
        return Err(DrawError::Unsupported(
            "this kind of vertex positions (SE_VTE_CNTL)",
        ));
    }
    let value = |n: usize, missing| {
        let register = card.register(r::SE_VPORT_XSCALE + n as u32 * 4);
        match control >> n & 1 {
            0 => missing,
            _ => f32::from_bits(register),
        }
    };
    let mut scale = [0, 2, 4].map(|n| value(n, 1.0));
    let mut offset = [1, 3, 5].map(|n| value(n, 0.0));
    if !is_transformed {
        let position = Position::Window {
            reciprocal_w: !plain_w,
            divided: xy_divided,
        };
        let viewports = Viewports::window(Viewport { scale, offset });
        return Ok((position, viewports));
    }
    // The module makes 0 to 1 of the depths from -1 to 1.
    offset[2] -= scale[2];
    scale[2] *= 2.0;
    let host = Viewport { scale, offset };
    let module = Viewport {
        scale: [1.0; 3],
        offset: [0.0; 3],
    };
    Ok((Position::ClipSymmetric, Viewports { host, module }))
}

/// The window, and within it the first scissor. Corners are inclusive.
///
/// `RE_WIDTH_HEIGHT` is the last corner, whatever its name says, and `RE_TOP_LEFT` does
/// not move the viewport: Quake 3 draws small faces with (112, 230) and (127, 245), and
/// a viewport whose middle is at (120, 238) of the target.
fn area(card: &R200) -> Option<Area> {
    let corner = |register| {
        let value = card.register(register);
        [value & 0x1fff, value >> 16 & 0x1fff]
    };
    let [mut right, mut bottom] = corner(r::RE_WIDTH_HEIGHT);
    let [mut left, mut top] = corner(r::RE_TOP_LEFT);
    if card.register(r::RE_AUX_SCISSOR_CNTL) >> 28 & 1 != 0 {
        let start = corner(r::RE_SCISSOR_TL_0);
        (left, top) = (left.max(start[0]), top.max(start[1]));
        let end = corner(r::RE_SCISSOR_BR_0);
        (right, bottom) = (right.min(end[0]), bottom.min(end[1]));
    }
    (left <= right && top <= bottom).then_some(Area {
        left,
        top,
        right: right + 1,
        bottom: bottom + 1,
    })
}

fn micro_tiling(is_tiled: bool) -> MicroTiling {
    if is_tiled {
        MicroTiling::Wide
    } else {
        MicroTiling::Linear
    }
}

fn target(card: &R200) -> Result<Target, DrawError> {
    let pitch = card.register(r::RB3D_COLORPITCH);
    Ok(Target {
        index: 0,
        address: card.register(r::RB3D_COLOROFFSET) & !0xf,
        pitch: pitch & 0x1ff8,
        format: match card.register(r::RB3D_CNTL) >> 10 & 0xf {
            3 => ColorFormat::Argb1555,
            4 => ColorFormat::Rgb565,
            6 => ColorFormat::Argb8888,
            15 => ColorFormat::Argb4444,
            7..=9 | 11 | 12 | 14 => {
                return Err(DrawError::Unsupported(
                    "this format of the target (RB3D_CNTL)",
                ));
            }
            code => return Err(DrawError::reserved("RB3D_CNTL", code)),
        },
        float: false,
        components: [Channel::Blue, Channel::Green, Channel::Red, Channel::Alpha],
        signed: [false; 4],
        layout: Layout {
            macro_tiled: pitch >> 16 & 1 != 0,
            micro_tiled: micro_tiling(pitch >> 17 & 1 != 0),
            swap: Swap::from_bits(pitch >> 18),
        },
    })
}

fn blend(card: &R200) -> Result<Option<Blend>, DrawError> {
    let control = card.register(r::RB3D_CNTL);
    if control & 1 == 0 {
        return Ok(None);
    }
    let function = |address, name| blend_function(card.register(address), name);
    let color = function(r::RB3D_CBLENDCNTL, "RB3D_CBLENDCNTL")?;
    let alpha = if control >> 16 & 1 != 0 {
        function(r::RB3D_ABLENDCNTL, "RB3D_ABLENDCNTL")?
    } else {
        color
    };
    Ok(Some(Blend { color, alpha }))
}

/// Width and height that the R200 has (Mesa)
const LARGEST_TEXTURE: u32 = 2048;

fn texture(card: &R200, unit: u32) -> Result<Texture, DrawError> {
    let register = |first| card.texture_register(first, unit);
    let [filter, format, more] = [r::PP_TXFILTER, r::PP_TXFORMAT, r::PP_TXFORMAT_X].map(register);
    let offset = card.register(r::PP_TXOFFSET + unit * r::OFFSET_STEP);
    let (texels, [red, green, blue], alpha) = texture_format(format & 0x1f)?;
    let is_any_size = format >> 7 & 1 != 0;
    let [width, height] = if is_any_size {
        let size = register(r::PP_TXSIZE);
        [(size & 0x7ff) + 1, (size >> 16 & 0x7ff) + 1]
    } else {
        [1 << (format >> 8 & 0xf), 1 << (format >> 12 & 0xf)]
    };
    // The numbers have room for 32768.
    if width.max(height) > LARGEST_TEXTURE {
        return Err(DrawError::Unsupported("textures this large (PP_TXFORMAT)"));
    }
    let kind = match use_of_coordinates(card, unit) {
        CUBE => TextureKind::Cube,
        VOLUME => TextureKind::Volume,
        _ => TextureKind::Plane,
    };
    let faces_apart = match kind {
        TextureKind::Cube => Some(faces_apart(card, unit)?),
        _ => None,
    };
    // `BORDER_MODE_D3D`
    let is_whole_border = filter >> 31 != 0;
    use TextureSource::{Component, One};
    let anisotropic = filter >> 1 & 8 != 0;
    let minify = match filter >> 1 & 0xf {
        8.. => Filter::Anisotropic,
        1 | 6 | 7 => Filter::Linear,
        _ => Filter::Nearest,
    };
    Ok(Texture {
        unit: unit as u8,
        address: offset & !0x1f,
        kind,
        format: texels,
        width,
        height,
        depth: match kind {
            TextureKind::Volume => 1 << (more & 0xf),
            _ => 1,
        },
        // The register has 32 bytes less.
        pitch: is_any_size.then(|| ((register(r::PP_TXPITCH) & 0x3fe0) + 32) / texels.block().0),
        levels: (filter >> 16 & 0xf) + 1,
        faces_apart,
        layout: Layout {
            macro_tiled: offset >> 2 & 1 != 0,
            micro_tiled: micro_tiling(offset >> 3 & 1 != 0),
            swap: Swap::from_bits(offset),
        },
        signed: [false; 4],
        swizzle: [
            Component(red),
            Component(green),
            Component(blue),
            // `TXFORMAT_ALPHA_IN_MAP`
            alpha
                .filter(|_| format >> 6 & 1 != 0)
                .map_or(One, Component),
        ],
        gamma: false,
        // `YUV_TO_RGB`
        yuv: if filter >> 20 & 1 != 0 {
            YuvConversion::Clamped
        } else {
            YuvConversion::None
        },
        wrap: [filter >> 23, filter >> 27, more >> 9].map(|code| wrap(code, is_whole_border)),
        magnify: if filter & 1 != 0 {
            Filter::Linear
        } else {
            Filter::Nearest
        },
        minify,
        mipmap: match filter >> 1 & 0xf {
            2 | 6 | 10 => Some(Filter::Nearest),
            3 | 7 | 11 => Some(Filter::Linear),
            _ => None,
        },
        layers: None,
        largest_level: more >> 12 & 0xf,
        // Signed, with 8 bits after the point
        level_bias: (more as i32 >> 19) as f32 / 256.0,
        anisotropy: if anisotropic {
            1 << (filter >> 5 & 7).min(4)
        } else {
            1
        },
        border: register(r::PP_BORDER_COLOR),
    })
}

/// From one face of a cube to the next one. Each has a register for its address, but
/// Tiger's driver has them in order, and we need them so.
fn faces_apart(card: &R200, unit: u32) -> Result<u32, DrawError> {
    let first = r::PP_TXOFFSET + unit * r::OFFSET_STEP;
    let faces = [0, 1, 2, 3, 4, 5].map(|n| card.register(first + n * 4) & !0x1f);
    let step = faces[1].wrapping_sub(faces[0]);
    let is_in_order = faces
        .windows(2)
        .all(|pair| pair[1] > pair[0] && pair[1] - pair[0] == step);
    if !is_in_order {
        return Err(DrawError::Unsupported(
            "cubes whose faces are not in order (PP_CUBIC_OFFSET)",
        ));
    }
    Ok(step)
}

/// The format, which components are red, green and blue, counted from the lowest bits
/// on, and which one is alpha
fn texture_format(code: u32) -> Result<(TextureFormat, [u8; 3], Option<u8>), DrawError> {
    use TextureFormat as F;
    Ok(match code {
        0 => (F::X8, [0; 3], Some(0)),
        1 => (F::X8Y8, [0; 3], Some(1)),
        3 => (F::X1Y5Z5W5, [2, 1, 0], Some(3)),
        4 => (F::X5Y6Z5, [2, 1, 0], None),
        5 => (F::X4Y4Z4W4, [2, 1, 0], Some(3)),
        6 => (F::X8Y8Z8W8, [2, 1, 0], Some(3)),
        7 => (F::X8Y8Z8W8, [3, 2, 1], Some(0)),
        // Two neighbours share U and V.
        10 => (F::Vyuy422, [0, 1, 2], None),
        11 => (F::Yvyu422, [0, 1, 2], None),
        12 => (F::Dxt1, [2, 1, 0], Some(3)),
        14 => (F::Dxt3, [2, 1, 0], Some(3)),
        15 => (F::Dxt5, [3, 2, 1], Some(0)),
        22 => (F::X8Y8Z8W8, [0, 1, 2], Some(3)),
        2 | 8 | 9 | 18..=21 | 23 => {
            return Err(DrawError::Unsupported(
                "this format of a texture (PP_TXFORMAT)",
            ));
        }
        code => return Err(DrawError::reserved("PP_TXFORMAT", code)),
    })
}

fn wrap(code: u32, is_whole_border: bool) -> Wrap {
    match code & 7 {
        0 => Wrap::Repeat,
        1 => Wrap::Mirror,
        2 => Wrap::ClampToEdge,
        3 => Wrap::MirrorOnceToEdge,
        4 => Wrap::ClampToBorder,
        5 => Wrap::MirrorOnceToBorder,
        6 if is_whole_border => Wrap::ClampToBorder,
        7 if is_whole_border => Wrap::MirrorOnceToBorder,
        6 => Wrap::ClampHalfToBorder,
        _ => Wrap::MirrorOnceHalfToBorder,
    }
}

impl R200 {
    /// A register of a texture unit, given that of the first unit
    pub(super) fn texture_register(&self, first: u32, unit: u32) -> u32 {
        self.register(first + unit * r::TEXTURE_STEP)
    }
}
