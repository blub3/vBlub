//! Pictures for a Radeon 9000 that use everything its vertex unit, its textures and its
//! lines can do. Each one is right and says what it has; then a number of it can be wrong.

use vblub_radeon::r200::registers as r;

use crate::stream::{Random, feed, floats, operation, set};
use crate::{AGP, PLACES, SIZE, other, setup};

pub struct Picture {
    /// What it has, by name
    pub parts: Vec<&'static str>,
    pub registers: Vec<u32>,
    /// Arrays, with their addresses
    pub memory: Vec<(u32, Vec<u32>)>,
    pub draw: Vec<u32>,
    /// What comes after the draw
    pub after: Vec<u32>,
}

/// Choices
struct Dice<'a>(&'a mut Random);

impl Dice<'_> {
    fn below(&mut self, most: u32) -> u32 {
        self.0.next() % most
    }

    fn one_in(&mut self, most: u32) -> bool {
        self.below(most) == 0
    }

    fn of<T: Copy>(&mut self, list: &[T]) -> T {
        list[self.below(list.len() as u32) as usize]
    }

    fn between(&mut self, least: f32, most: f32) -> f32 {
        least + (most - least) * self.below(1001) as f32 / 1000.0
    }

    fn four(&mut self, least: f32, most: f32) -> [f32; 4] {
        [0; 4].map(|_| self.between(least, most))
    }
}

fn vectors(first: u32, values: &[[u32; 4]]) -> Vec<u32> {
    let index = set(r::SE_TCL_VECTOR_INDX, &[1 << 16 | first]);
    [index, feed(r::SE_TCL_VECTOR_DATA, values.as_flattened())].concat()
}

fn scalars(first: u32, values: &[f32]) -> Vec<u32> {
    let index = set(r::SE_TCL_SCALAR_INDX, &[1 << 16 | first]);
    let values: Vec<u32> = values.iter().map(|value| value.to_bits()).collect();
    [index, feed(r::SE_TCL_SCALAR_DATA, &values)].concat()
}

const NORMAL: u32 = 1 << 6;

/// The parts of a vertex, in their order
#[derive(Clone, Copy, PartialEq)]
enum Part {
    /// With this format
    Position(u32),
    Weights,
    Normal,
    PointSize,
    Fog,
    Color,
    Coordinates,
}

/// `SE_VTX_FMT_0` and `SE_VTX_FMT_1`, and the parts with their numbers of words
fn format(dice: &mut Dice, has_normal: bool) -> ([u32; 2], Vec<(Part, u32)>) {
    let position = dice.of(&[0, 1, 2, 3, 3]);
    let mut format = [position, 0];
    let mut parts = vec![(Part::Position(position), [2, 3, 3, 4][position as usize])];
    if dice.one_in(6) {
        let weights = 1 + dice.below(4);
        format[0] |= weights << 2;
        parts.push((Part::Weights, weights));
    }
    if has_normal {
        format[0] |= NORMAL;
        parts.push((Part::Normal, 3));
    }
    for (bit, part) in [(7, Part::PointSize), (8, Part::Fog)] {
        if dice.one_in(3) {
            format[0] |= 1 << bit;
            parts.push((part, 1));
        }
    }
    for n in 0..8 {
        if dice.one_in([2, 3, 16][(n as usize).min(2)]) {
            let kind = 1 + dice.below(3);
            format[0] |= kind << (11 + 2 * n);
            parts.push((Part::Color, [1, 3, 4][kind as usize - 1]));
        }
    }
    for set in 0..6 {
        if dice.one_in(3) {
            let words = 1 + dice.below(4);
            format[1] |= words << (3 * set);
            parts.push((Part::Coordinates, words));
        }
    }
    (format, parts)
}

fn value(dice: &mut Dice, part: Part, words: u32) -> Vec<u32> {
    let size = SIZE as f32;
    let numbers = match part {
        Part::Position(format) => {
            let [x, y] = [0.0; 2].map(|_: f32| dice.between(0.0, size));
            let depth = dice.between(0.0, 1.0);
            let w = if dice.one_in(4) {
                dice.between(0.5, 2.0)
            } else {
                1.0
            };
            [x, y, if format == 2 { w } else { depth }, w]
        }
        Part::Color if words == 1 => return vec![dice.0.next()],
        Part::Color | Part::Weights | Part::Fog => dice.four(0.0, 1.0),
        Part::Normal => dice.four(-1.0, 1.0),
        Part::PointSize => dice.four(0.0, 20.0),
        Part::Coordinates => {
            let most = dice.of(&[1.0, 4.0, size]);
            let [s, t, ..] = dice.four(-1.0, most);
            let [q, last] = [0; 2].map(|_| dice.between(0.5, 2.0));
            [s, t, q, last]
        }
    };
    numbers.map(f32::to_bits)[..words as usize].to_vec()
}

/// Small changes of the identity
fn matrix(dice: &mut Dice) -> [[u32; 4]; 4] {
    [0, 1, 2, 3].map(|n| {
        let mut row = dice.four(-0.2, 0.2);
        row[n] += 1.0;
        if dice.one_in(20) {
            row = [0.0; 4];
        }
        floats(row)
    })
}

/// Everything for the lights
fn lights(dice: &mut Dice, parts: &mut Vec<&'static str>) -> Vec<u32> {
    parts.push("lights");
    let mut model = 0x2129 | dice.of(&[0, 1 << 1, 1 << 2]);
    if dice.one_in(2) {
        model |= 1 << 6;
    }
    if dice.one_in(2) {
        model |= 1 << 10;
        parts.push("two sides");
    }
    let sources = (0..8).map(|n| dice.of(&[0, 1, 2, 3, 0xf]) << (4 * n));
    let sources = sources.sum();
    let mut each = [0; 4];
    for n in 0..8 {
        if n == 0 || dice.one_in(3) {
            let control = 1 | dice.below(0x20);
            // Only what is near has a cone.
            if control & 0x18 == 0x18 && !parts.contains(&"cones") {
                parts.push("cones");
            }
            each[n / 2] |= control << (n % 2 * 16);
        }
    }
    let size = SIZE as f32;
    let mut lists = vec![];
    for (first, least, most) in [
        // Three colors, then places, halves, and how light gets weaker
        (0x28, 0.0, 1.0),
        (0x30, 0.0, 1.0),
        (0x38, 0.0, 1.0),
        (0x40, -1.0, if dice.one_in(2) { 1.0 } else { size }),
        (0x48, -1.0, 1.0),
        (0x50, 0.0, 0.1),
        (0xb0, 0.0, 1.0),
    ] {
        let values = [0; 8].map(|_| floats(dice.four(least, most)));
        lists.extend(vectors(first, &values));
    }
    let numbers = [0; 16].map(|_| dice.between(0.0, 1.0));
    let shininess = [0; 2].map(|_| dice.between(0.0, 64.0));
    let view = dice.of(&[[0.0; 4], [0.0, 0.0, -1.0, 1.0]]);
    [
        set(r::SE_TCL_LIGHT_MODEL_CTL_0, &[model, sources]),
        set(r::SE_TCL_PER_LIGHT_CTL_0, &each),
        vectors(0x5e, &[floats(view)]),
        lists,
        scalars(0x10, &numbers),
        scalars(0x100, &shininess),
    ]
    .concat()
}

/// Numbers of the parts of a vertex in a program
const ATTRIBUTES: [u32; 14] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 15];

fn operand(dice: &mut Dice, is_relative: bool) -> u32 {
    const INPUT: u32 = 1;
    const CONSTANT: u32 = 2;
    let source = if is_relative {
        CONSTANT | 1 << 4 | dice.below(192) << 5
    } else {
        match dice.below(3) {
            0 => dice.below(12) << 5,
            1 => INPUT | dice.of(&ATTRIBUTES) << 5,
            _ => CONSTANT | dice.below(192) << 5,
        }
    };
    let components = [0, 1, 2, 3].map(|n| dice.of(&[0, 1, 2, 3, n, n, 4, 5]) << (13 + 3 * n));
    let negated = if dice.one_in(4) { dice.below(16) } else { 0 };
    components
        .into_iter()
        .fold(source | negated << 25, |all, part| all | part)
}

/// A vertex program with its constants. The position is right, and the rest is anything.
fn program(dice: &mut Dice, parts: &mut Vec<&'static str>) -> Vec<u32> {
    parts.push("vertex programs");
    const DOT: u32 = 1;
    const FLOOR: u32 = 13;
    const ADDRESS: u32 = 3;
    const PLACE: u32 = 4;
    let result =
        |code: u32, kind: u32, index: u32, mask: u32| code | kind << 8 | index << 13 | mask << 20;
    // X, Y, Z and W of an operand
    const SAME: u32 = 0o3210 << 13;
    let mut steps = vec![];
    for n in 0..4 {
        steps.push([
            result(DOT, PLACE, 0, 1 << n),
            1 | SAME,
            2 | n << 5 | SAME,
            9,
        ]);
    }
    let count = dice.of(&[4, 12, 40, 120]);
    let mut has_address = false;
    for _ in 0..count {
        let mask = 1 + dice.below(15);
        if dice.one_in(12) {
            steps.push([result(FLOOR, ADDRESS, 0, 1), operand(dice, false), 9, 9]);
            has_address = true;
            continue;
        }
        let (kind, most) = dice.of(&[(0, 12), (0, 12), (5, 2), (6, 6), (7, 1), (8, 1)]);
        let index = dice.below(most);
        let code = if dice.one_in(3) {
            0x40 | (1 + dice.below(17))
        } else {
            1 + dice.below(14)
        };
        let is_relative = has_address && dice.one_in(3);
        let operands = [is_relative, false, false].map(|is_relative| operand(dice, is_relative));
        let [a, b, c] = operands;
        steps.push([result(code, kind, index, mask), a, b, c]);
    }
    if has_address {
        parts.push("constants from an address");
    }
    let first = dice.below(128 - steps.len() as u32 + 1);
    let last = first + steps.len() as u32 - 1;
    let mut code = vec![];
    for (at, step) in (first..).zip(&steps) {
        let place = if at < 64 { 0x80 + at } else { 0x180 + at - 64 };
        code.extend(vectors(place, &[*step]));
    }
    if first < 64 && last >= 64 {
        parts.push("programs in both halves");
    }
    let half = SIZE as f32 / 2.0;
    let to_clip = [
        [1.0 / half, 0.0, 0.0, -1.0],
        [0.0, -1.0 / half, 0.0, 1.0],
        [0.0, 0.0, -1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    // The first constant can be another one.
    let start = dice.of(&[0, 0, 40]);
    let halves = [0, 0x100].map(|half| {
        let most = dice.of(&[1.0, 200.0]);
        let values = [0; 96].map(|_| floats(dice.four(-most, most)));
        vectors(half, &values)
    });
    let gives = 1 | dice.0.next() & 0x033f_0300;
    [
        halves.concat(),
        vectors(start, &to_clip.map(floats)),
        code,
        set(r::SE_VAP_CNTL, &[0x0024_0005]),
        set(r::SE_VAP_PROGRAM_CNTL_0, &[first | last << 20, start]),
        set(r::SE_TCL_OUTPUT_VTX_COMP_SEL, &[gives]),
        set(r::SE_TCL_LIGHT_MODEL_CTL_0, &[0]),
    ]
    .concat()
}

/// Texture coordinates that are calculated, and matrices for them
fn coordinates(dice: &mut Dice, has_normal: bool, parts: &mut Vec<&'static str>) -> Vec<u32> {
    let [made, moved] = [0; 2].map(|_| dice.below(0x40) & dice.below(0x40));
    if made != 0 {
        parts.push("calculated coordinates");
    }
    if moved != 0 {
        parts.push("matrices for coordinates");
    }
    let kinds: &[u32] = if has_normal {
        &[0, 1, 5, 8, 9, 0xa, 0xb, 0xd]
    } else {
        &[0, 1, 5, 8, 9]
    };
    let kinds = (0..6).map(|set| dice.of(kinds) << (4 * set)).sum();
    let matrices: Vec<_> = (0..8).flat_map(|_| matrix(dice)).collect();
    let mut some = || u32::from_le_bytes([0; 4].map(|_| dice.below(8) as u8));
    let select = [some(), some()];
    [
        vectors(0x80, &matrices),
        set(r::SE_TCL_MATRIX_SEL_3, &select),
        set(r::SE_TCL_TEX_PROC_CTL_0, &[made | moved << 8, kinds]),
    ]
    .concat()
}

fn texture(dice: &mut Dice, unit: u32, parts: &mut Vec<&'static str>) -> Vec<u32> {
    const PLANE: u32 = 0;
    const CUBE: u32 = 1;
    const VOLUME: u32 = 2;
    const PROJECTED: u32 = 3;
    let kind = dice.of(&[PLANE, PLANE, CUBE, VOLUME, PROJECTED]);
    let is_any_size = matches!(kind, PLANE | PROJECTED) && dice.one_in(3);
    let is_compressed = dice.one_in(3);
    let texels = if is_compressed {
        dice.of(&[12, 14, 15])
    } else if is_any_size {
        dice.of(&[6, 22, 10, 11])
    } else {
        dice.of(&[0, 1, 3, 4, 5, 6, 7, 22])
    };
    let names = [
        (kind == CUBE, "cubes"),
        (kind == VOLUME, "volumes"),
        (kind == PROJECTED, "projected textures"),
        (is_compressed, "compressed textures"),
        (matches!(texels, 10 | 11), "videos"),
    ];
    parts.extend(names.into_iter().filter(|name| name.0).map(|name| name.1));
    let most = if kind == VOLUME { 4 } else { 6 };
    let width = 2 + dice.below(most - 1);
    let height = if kind == CUBE {
        width
    } else {
        2 + dice.below(most - 1)
    };
    let mut format = texels | 0x40 | dice.below(6) << 24;
    let mut levels = 0;
    let mut minify = dice.below(2);
    if is_any_size {
        format |= 1 << 7;
    } else {
        format |= width << 8 | height << 12;
        levels = dice.below(width.max(height) + 1);
        minify = dice.of(&[0, 1, 2, 3, 6, 7, 8, 10, 11]);
    }
    let is_video = u32::from(matches!(texels, 10 | 11));
    let wraps = dice.0.next() & (7 << 23 | 7 << 27);
    let filter = dice.below(2)
        | minify << 1
        | dice.below(5) << 5
        | levels << 16
        | is_video << 20
        | wraps
        | dice.below(2) << 31;
    let bias = if dice.one_in(3) {
        dice.below(0x400) << 19
    } else {
        0
    };
    let depth = if kind == VOLUME { dice.below(4) } else { 0 };
    let more = depth | dice.below(8) << 9 | kind << 16 | bias;
    let size = dice.below(SIZE) | dice.below(SIZE) << 16;
    let registers = [filter, format, more, size, SIZE * 4 - 32, dice.0.next()];
    // Both kinds of tiles, and an order of bytes
    let place = dice.of(&PLACES[..5]) | dice.below(4) << 2 | dice.of(&[0, 0, 1, 2]);
    let step = dice.of(&[0x20, 0x800, 0x2000]);
    let faces: Vec<_> = match kind {
        CUBE => (0..6).map(|face| place + face * step).collect(),
        _ => vec![place],
    };
    [
        set(r::PP_TXFILTER + unit * r::TEXTURE_STEP, &registers),
        set(r::PP_TXOFFSET + unit * r::OFFSET_STEP, &faces),
    ]
    .concat()
}

/// Stages that combine what there is, and the bits that turn them on
fn stages(dice: &mut Dice, units: u32) -> (Vec<u32>, u32) {
    let mut sources = vec![0, 4, 5, 6, 7, 8, 9, 26, 27];
    let units = (0..6).filter(|unit| units >> unit & 1 != 0);
    sources.extend(units.flat_map(|unit| [10 + 2 * unit, 11 + 2 * unit]));
    let count = dice.of(&[1, 1, 2, 4, 8]);
    let mut registers = vec![];
    let mut on = 0;
    for stage in 0..count {
        on |= if stage == 7 {
            1 << 11
        } else {
            1 << (12 + stage)
        };
        let kinds = [dice.of(&[0, 0, 3, 4]), dice.of(&[0, 0, 3])];
        for (is_alpha, kind) in [false, true].into_iter().zip(kinds) {
            let arguments = (0..3).map(|n| dice.of(&sources) << (5 * n));
            let arguments: u32 = arguments.sum();
            let changes = dice.0.next() & dice.0.next() & 0xfff << 16;
            let to = if stage + 1 == count { 1 } else { dice.below(7) };
            let from_color = u32::from(is_alpha && kinds[0] == 4 && dice.one_in(2));
            let more = dice.below(0x80)
                | dice.of(&[0, 0, 1, 2, 3, 5, 6, 7]) << 8
                | dice.of(&[1, 2]) << 12
                | to << 16
                | from_color << 20;
            registers.extend([arguments | changes | kind << 28, more]);
        }
    }
    (set(r::PP_TXCBLEND, &registers), on)
}

/// The target, depths and how to draw faces and lines
fn surfaces(dice: &mut Dice, kind: u32, parts: &mut Vec<&'static str>) -> Vec<u32> {
    const LINES: [u32; 4] = [2, 3, 10, 12];
    let format = dice.of(&[3, 4, 6, 6, 6, 15]);
    // Blending, a mask, and alpha in a way of its own, then stencils and depths
    let mut bits = dice.0.next() & (1 | 1 << 1 | 1 << 16);
    bits |= dice.of(&[0, 0, 1 << 8, 1 << 8, 1 << 7, 3 << 7]);
    let mut blend = |_| {
        let factors = (32 + dice.below(10)) << 16 | (32 + dice.below(10)) << 24;
        dice.below(8) << 12 | factors
    };
    let blend = [blend(0), blend(1)];
    // Mostly nothing hides anything.
    let any = dice.0.next() & 0x7070;
    let functions = dice.of(&[0x7070, 0x7070, any]);
    let depths = dice.of(&[0, 2]) | dice.0.next() & 0x0777_0000 | functions | dice.below(2) << 30;
    let shading = dice.of(&[1, 2, 2]);
    let mut faces = 0x0800_a000 | shading << 8 | shading << 10 | dice.below(4) << 6;
    let fills = [0; 2].map(|_| dice.of(&[3, 3, 3, 1, 2]));
    faces |= dice.below(2) | fills[0] << 1 | fills[1] << 3 | dice.below(2) << 18;
    let is_wide = dice.one_in(2);
    if LINES.contains(&kind) && is_wide {
        parts.push("wide lines");
    }
    faces |= u32::from(is_wide) << 20;
    if shading == 1 {
        parts.push("flat colors");
    }
    let sizes = [16 + dice.below(300), dice.of(&[0, 160, 0x7fff])];
    let shift = [0; 2].map(|_| dice.between(-0.01, 0.01));
    [
        set(r::RB3D_CNTL, &[format << 10 | bits]),
        set(r::RB3D_ABLENDCNTL, &blend),
        set(r::RB3D_BLENDCOLOR, &[dice.0.next()]),
        set(r::RB3D_PLANEMASK, &[dice.of(&[!0, !0, 0xff00_ff00])]),
        set(r::RB3D_ZSTENCILCNTL, &[depths]),
        set(r::RB3D_DEPTHPITCH, &[SIZE | dice.below(4) << 18]),
        set(r::RB3D_STENCILREFMASK, &[0xffff_0000 | dice.below(256)]),
        set(r::SE_CNTL, &[faces]),
        set(r::SE_LINE_WIDTH, &[16 + dice.below(200)]),
        set(r::RE_POINTSIZE, &[sizes[0] | sizes[1] << 16]),
        set(r::SE_ZBIAS_FACTOR, &floats(shift)),
        set(r::RE_TOP_LEFT, &[0]),
        set(r::RE_AUX_SCISSOR_CNTL, &[0]),
        // Tests for alpha: mostly for at least a little
        set(r::PP_MISC, &[dice.of(&[6, 6, 3]) << 8 | dice.below(32)]),
        set(r::PP_TFACTOR, &[0; 8].map(|_| dice.0.next())),
    ]
    .concat()
}

/// The fog and where its part comes from, and clip planes. The bits are for `PP_CNTL`.
fn fog(dice: &mut Dice, has_program: bool, parts: &mut Vec<&'static str>) -> (Vec<u32>, u32) {
    let source = dice.of(&[2, 3, 3, 4]);
    let is_on = dice.one_in(2);
    let mut kind = 0;
    if is_on {
        kind = dice.below(4);
        parts.push(match (source, kind) {
            _ if has_program => "fog of programs",
            (3, 1) => "fog by e",
            (3, 2) => "fog by e squared",
            (3, 3) => "fog on a line",
            _ => "fog of vertices",
        });
    }
    // In each of the three spaces, or none of them
    let mut control = kind << 8 | dice.below(2) << 10;
    let mut planes = vec![];
    if dice.one_in(4) && !has_program {
        control |= dice.below(0x40) << 2 | dice.below(4);
        parts.push("clip planes");
        // Each leaves more than a half of the picture, in pixels or in clip coordinates.
        let far = dice.of(&[0.2, SIZE as f32]);
        let values = [0; 6].map(|_| {
            let [x, y, z, _] = dice.four(-1.0, 1.0);
            floats([x, y, z, far])
        });
        planes = vectors(0x60, &values);
    }
    let numbers = [0.0, dice.between(0.0, 2.0), dice.between(-2.0, 0.0), 0.0];
    let color = source << 25 | dice.0.next() & 0xff_ffff;
    let mut commands = [
        set(r::PP_FOG_COLOR, &[color]),
        set(r::SE_TCL_UCP_VERT_BLEND_CTL, &[control]),
    ]
    .concat();
    if !has_program {
        commands.extend(vectors(0x5d, &[floats(numbers)]));
        commands.extend(planes);
    }
    (commands, u32::from(is_on) << 22)
}

const RECTANGLES: u32 = 8;

/// The command, and the arrays if it needs some
fn vertices(dice: &mut Dice, kind: u32, layout: &[(Part, u32)], picture: &mut Picture) -> Vec<u32> {
    let count = 6 + dice.below(4) * 6;
    let mut control = count << 16 | 0x300 | dice.below(2) << 6 | kind;
    let vertices: Vec<Vec<Vec<u32>>> = (0..count)
        .map(|_| {
            let parts = layout.iter();
            parts
                .map(|&(part, words)| value(dice, part, words))
                .collect()
        })
        .collect();
    let way = dice.below(5);
    if way < 2 {
        let data = vertices.concat().concat();
        control |= 3 << 4;
        return match way {
            0 => operation(0x35, &[vec![control], data].concat()),
            _ => operation(0x29, &[vec![0, control], data].concat()),
        };
    }
    let mut start = dice.of(&[AGP + 0x1000, AGP + 0x8000, 0x4_4000]);
    // Only what comes from outside the card has another order of bytes.
    let is_swapped = start & AGP != 0 && dice.one_in(2);
    let mut arrays: Vec<[u32; 2]> = vec![];
    let mut add = |values: Vec<u32>, words: u32, stride: u32, memory: &mut Vec<_>| {
        let bytes = values.len() as u32 * 4;
        let ordered = values.into_iter().map(|value| match is_swapped {
            true => value.swap_bytes(),
            false => value,
        });
        memory.push((start, ordered.collect()));
        arrays.push([words | stride << 8, start]);
        start += bytes;
    };
    if layout.len() <= 12 && dice.one_in(2) {
        picture.parts.push("arrays of their own");
        for (n, &(_, words)) in layout.iter().enumerate() {
            let all: Vec<_> = vertices.iter().map(|vertex| vertex[n].clone()).collect();
            // All vertices can share one value.
            let stride = if n > 0 && dice.one_in(5) { 0 } else { words };
            add(all.concat(), words, stride, &mut picture.memory);
        }
    } else {
        picture.parts.push("arrays of whole vertices");
        let words = layout.iter().map(|part| part.1).sum();
        add(
            vertices.concat().concat(),
            words,
            words,
            &mut picture.memory,
        );
    }
    let mut registers = vec![arrays.len() as u32 | 0x8000];
    for pair in arrays.chunks(2) {
        let second = pair.get(1).copied().unwrap_or_default();
        registers.extend([pair[0][0] | second[0] << 16, pair[0][1], second[1]]);
    }
    let arrays = [
        set(r::SE_VAP_CNTL_STATUS, &[u32::from(is_swapped) * 2]),
        set(r::SE_VTX_NUM_ARRAYS, &registers),
    ];
    picture.registers.extend(arrays.concat());
    if way == 2 || kind == RECTANGLES {
        return operation(0x34, &[control | 2 << 4]);
    }
    picture.parts.push("indices");
    let numbers: Vec<u32> = (0..count).map(|_| dice.below(count)).collect();
    control |= 1 << 4;
    let words: Vec<u32> = if way == 3 {
        numbers.chunks(2).map(|n| n[0] | n[1] << 16).collect()
    } else {
        control |= 1 << 11;
        numbers
    };
    operation(0x36, &[vec![control], words].concat())
}

impl Picture {
    pub fn new(random: &mut Random) -> Self {
        let registers = setup(random);
        let dice = &mut Dice(random);
        let mut picture = Self {
            parts: vec![],
            registers,
            memory: vec![],
            draw: vec![],
            after: vec![],
        };
        let parts = &mut picture.parts;
        let kind = dice.of(&[4, 4, 5, 6, 13, 14, 15, RECTANGLES, 1, 1, 2, 3, 12, 9, 10]);
        let name = match kind {
            1 => Some("points"),
            9 => Some("corners of faces"),
            10 => Some("edges of faces"),
            2 | 3 | 12 => Some("lines"),
            RECTANGLES => Some("rectangles"),
            _ => None,
        };
        parts.extend(name);
        let mut commands = surfaces(dice, kind, parts);
        let units = dice.below(0x40) & dice.below(0x40);
        for unit in (0..6).filter(|unit| units >> unit & 1 != 0) {
            commands.extend(texture(dice, unit, parts));
        }
        let (stages, stages_on) = stages(dice, units);
        commands.extend(stages);
        let has_program = dice.one_in(3);
        let has_lights = !has_program && dice.one_in(2);
        let has_normal = has_lights || dice.one_in(3);
        commands.extend(coordinates(dice, has_normal, parts));
        if has_lights {
            commands.extend(lights(dice, parts));
        } else {
            commands.extend(set(r::SE_TCL_LIGHT_MODEL_CTL_0, &[0]));
        }
        let (fog, fog_on) = fog(dice, has_program, parts);
        commands.extend(fog);
        // Alpha tests, and the second color at last
        let more = dice.of(&[0, 0, 1 << 21, 1 << 21, 1 << 23]);
        let control = units << 4 | stages_on | fog_on | more;
        commands.extend(set(r::PP_CNTL, &[control]));
        if has_program {
            // Last, as its code is where the matrices are
            commands.extend(program(dice, parts));
        }
        let (format, layout) = format(dice, has_normal);
        commands.extend(set(r::SE_VTX_FMT_0, &format));
        if dice.one_in(6) {
            parts.push("clears with an offset");
            // Each window has its own part of the mask.
            let mask = dice.of(&[0, 0x400, 0x5a00]);
            commands.extend(set(r::RB3D_DEPTHMASKOFFSET, &[mask]));
            commands.extend(set(r::RB3D_DEPTHCLEARVALUE, &[dice.0.next()]));
            commands.extend(operation(0x32, &[mask, 1 + dice.below(32), 0]));
        }
        picture.registers.extend(commands);
        picture.draw = vertices(dice, kind, &layout, &mut picture);
        if dice.one_in(4) {
            picture.parts.push("counting of pixels");
            picture.registers.extend(set(r::RB3D_ZPASS_DATA, &[0]));
            let place = dice.of(&[0x4_8000, AGP + 0x400]);
            picture.after = set(r::RB3D_ZPASS_ADDR, &[place]);
        }
        picture.parts.sort_unstable();
        picture.parts.dedup();
        picture
    }

    /// Puts another number at one place, but not where a command begins.
    pub fn spoil(&mut self, random: &mut Random) {
        let lists = [&mut self.registers, &mut self.draw, &mut self.after];
        let list = match random.next() % 8 {
            0 if !self.memory.is_empty() => {
                let n = random.next() as usize % self.memory.len();
                let words = &mut self.memory[n].1;
                let at = random.next() as usize % words.len();
                words[at] = other(random, words[at]);
                return;
            }
            0..=5 => 0,
            6 => 1,
            _ => usize::from(!lists[2].is_empty()) * 2,
        };
        let words = &mut *lists.into_iter().nth(list).unwrap();
        let mut starts = vec![];
        let mut at = 0;
        while let Some(head) = words.get(at) {
            let count = (head >> 16 & 0x3fff) as usize + 1;
            starts.push((at + 1, count));
            at += 1 + count;
        }
        let (start, count) = starts[random.next() as usize % starts.len()];
        // The first words say most.
        let within = [count, count.min(2)][random.next() as usize % 2];
        let at = start + random.next() as usize % within;
        words[at] = other(random, words[at]);
    }
}
