//! The lights of the vertex unit, as steps of a vertex program (Mesa's r200_reg.h)
//!
//! The header names the registers and the places in the vector memory. What is in them is
//! taken from Grapher in Tiger with the 9000: colors of lights that are already
//! multiplied with those of the material, places where the viewer is at 0, and three
//! numbers for how light gets weaker, the constant one last. Cones, second colors and
//! backs are taken from `tests/guest/fixed.c` there.

use super::R200;
use super::registers as r;
use super::vertex_unit::{
    ALPHA, FIRST_OF_LIGHTS, LIGHTS, NUMBERS, Unit, XYZ, all, constant, input, negative, one,
    result, temporary, to,
};
use super::vertices::{COLOR, NORMAL, POSITION, SECOND};
use crate::draw::DrawError;
use crate::shader::vertex::{Component, MathOpcode, VectorOpcode, VectorSource};

pub(super) const ENABLE: u32 = 1;
const IN_MODEL_SPACE: u32 = 1 << 1;
pub(super) const NEAR_VIEWER: u32 = 1 << 2;
/// Specular light belongs to the one color, not to one of its own.
const ONE_COLOR: u32 = 1 << 6;
const TWO_SIDES: u32 = 1 << 10;

/// For each light
const HAS_AMBIENT: u32 = 1 << 1;
const HAS_SPECULAR: u32 = 1 << 2;
const IS_NEAR: u32 = 1 << 3;
const HAS_CONE: u32 = 1 << 4;
const HAS_TWO_CONES: u32 = 1 << 5;

/// Vectors with one value for each light
const AMBIENT: usize = 0x28;
const DIFFUSE: usize = 0x30;
const SPECULAR: usize = 0x38;
/// Where it is, or for one that is far away, the direction to it
const PLACE: usize = 0x40;
/// For one that is far away, the direction between it and the viewer. For one with a cone,
/// the direction to where the cone comes from.
const HALF: usize = 0x48;
const WEAKER: usize = 0x50;
/// What there is without any light
const GLOBAL: usize = 0x5c;
/// Four colors: what it sends out itself, ambient, diffuse, specular. Those for backs
/// follow.
const MATERIAL: usize = 0xb0;

/// Scalars with one value for each light: how light gets weaker to the edge of its cone,
/// and the cosine at this edge
const EXPONENT: usize = 0x10;
const EDGE: usize = 0x18;

/// Constants: both materials, the global light, and seven for each light
const COLORS: u8 = LIGHTS;
const GLOBAL_COLOR: u8 = COLORS + 8;
const EACH: u8 = GLOBAL_COLOR + 1;

/// Temporaries
const NORMALIZED: u8 = FIRST_OF_LIGHTS;
const TO_LIGHT: u8 = NORMALIZED + 1;
const BETWEEN: u8 = NORMALIZED + 2;
const FACTORS: u8 = NORMALIZED + 3;
const DISTANCE: u8 = NORMALIZED + 4;
const PART: u8 = NORMALIZED + 5;
const CONE: u8 = NORMALIZED + 6;
/// The color of each side, then its second color
const SUMS: u8 = NORMALIZED + 7;

/// Whether the card has to calculate the colors
pub(super) fn are_on(card: &R200) -> bool {
    const CALCULATES_COLOR: u32 = 1 << 8;
    card.register(r::SE_VAP_CNTL) & 1 != 0
        && card.register(r::SE_TCL_LIGHT_MODEL_CTL_0) & ENABLE != 0
        && card.register(r::SE_TCL_OUTPUT_VTX_COMP_SEL) & CALCULATES_COLOR != 0
}

/// Whether faces have other colors at their back
pub(super) fn have_two_sides(card: &R200) -> bool {
    card.register(r::SE_TCL_LIGHT_MODEL_CTL_0) & TWO_SIDES != 0
}

/// Whether specular light is a color of its own
pub(super) fn have_two_colors(card: &R200) -> bool {
    card.register(r::SE_TCL_LIGHT_MODEL_CTL_0) & ONE_COLOR == 0
        && lights(card).any(|(_, control)| control & HAS_SPECULAR != 0)
}

/// Whether the colors in the vertices do not count, because of lights
pub(super) fn need_no_color(card: &R200) -> bool {
    let colors = if have_two_sides(card) { 8 } else { 4 };
    are_on(card) && (0..colors).all(|n| color_source(card, n) != FIRST_COLOR)
}

/// What is missing for these lights
pub(super) fn refuse(card: &R200) -> Result<(), DrawError> {
    let model = card.register(r::SE_TCL_LIGHT_MODEL_CTL_0);
    let colors = if have_two_sides(card) { 8 } else { 4 };
    let missing = if model & NEAR_VIEWER != 0 && model & IN_MODEL_SPACE != 0 {
        "lights around a model with a viewer that is near (SE_TCL_LIGHT_MODEL_CTL_0)"
    } else if lights(card).any(|(_, control)| control & HAS_TWO_CONES != 0) {
        "lights with two cones (SE_TCL_PER_LIGHT_CTL_0)"
    } else if (0..colors).any(|n| (4..BACK_MATERIAL).contains(&color_source(card, n))) {
        "materials from more colors (SE_TCL_LIGHT_MODEL_CTL_1)"
    } else {
        return Ok(());
    };
    Err(DrawError::Unsupported(missing))
}

/// The lights that are on, and what is said about each
fn lights(card: &R200) -> impl Iterator<Item = (usize, u32)> {
    let all = [0, 1, 2, 3].map(|n| card.register(r::SE_TCL_PER_LIGHT_CTL_0 + n * 4));
    let lights = (0..8).map(move |n| (n, all[n / 2] >> (n % 2 * 16) & 0xffff));
    lights.filter(|(_, control)| control & 1 != 0)
}

/// What `color_source` gives, and 0 if the color is already in the lights
const FRONT_MATERIAL: u32 = 1;
const FIRST_COLOR: u32 = 2;
const BACK_MATERIAL: u32 = 0xf;

/// Where a color of the material comes from, in the order of [`MATERIAL`]
fn color_source(card: &R200, n: u32) -> u32 {
    card.register(r::SE_TCL_LIGHT_MODEL_CTL_1) >> (n * 4) & 0xf
}

/// One side of the faces
struct Side {
    colors: [Option<VectorSource>; 4],
    normal: VectorSource,
    shininess: Component,
    /// Temporaries with the color and the second one, which may be the same
    sums: [u8; 2],
    outputs: [u8; 2],
}

/// Adds the steps that calculate the colors. `outputs` are those for the color and the
/// second one of the front, then the same for the back.
pub(super) fn add(unit: &mut Unit, has: impl Fn(u8) -> bool, outputs: [[u8; 2]; 2]) {
    use Component::{W, X, Y, Z};
    use VectorOpcode::{Add, DotProduct, Maximum, Multiply, MultiplyAdd, SetGreaterOrEqual};

    let card = unit.card;
    let model = card.register(r::SE_TCL_LIGHT_MODEL_CTL_0);
    let (point, normal) = if model & IN_MODEL_SPACE == 0 {
        (unit.point(), unit.direction())
    } else if unit.is_normalized() {
        unit.put(Add, &[input(NORMAL)], to(NORMALIZED, XYZ));
        unit.normalize(NORMALIZED);
        (input(POSITION), temporary(NORMALIZED))
    } else {
        (input(POSITION), input(NORMAL))
    };
    for n in 0..8 {
        unit.set(COLORS + n, card.vector(MATERIAL + usize::from(n)));
    }
    unit.set(GLOBAL_COLOR, card.vector(GLOBAL));
    let color = |n: u32| {
        let own = constant(COLORS + n as u8);
        match color_source(card, n) {
            0 => None,
            FRONT_MATERIAL => Some(constant(COLORS + n as u8 % 4)),
            FIRST_COLOR if has(COLOR) => Some(input(COLOR)),
            3 if has(SECOND) => Some(input(SECOND)),
            BACK_MATERIAL => Some(constant(COLORS + 4 + n as u8 % 4)),
            _ => Some(own),
        }
    };
    let two_colors = have_two_colors(card);
    let sums = |first| {
        if two_colors {
            [first, first + 1]
        } else {
            [first; 2]
        }
    };
    let mut sides = vec![Side {
        colors: [0, 1, 2, 3].map(color),
        normal,
        shininess: X,
        sums: sums(SUMS),
        outputs: outputs[0],
    }];
    if have_two_sides(card) {
        sides.push(Side {
            colors: [4, 5, 6, 7].map(color),
            normal: negative(normal),
            shininess: Y,
            sums: sums(SUMS + 2),
            outputs: outputs[1],
        });
    }
    for side in &sides {
        let [own, ambient, ..] = side.colors;
        // Without a color of the material for ambient light, the global one already has
        // it, and what the material sends out, too.
        let sum = to(side.sums[0], [true; 4]);
        match ambient {
            None => unit.put(Add, &[constant(GLOBAL_COLOR)], sum),
            Some(ambient) => {
                let own = own.unwrap_or(VectorSource::ZERO);
                unit.put(MultiplyAdd, &[constant(GLOBAL_COLOR), ambient, own], sum);
            }
        }
        if two_colors {
            unit.put(Add, &[], to(side.sums[1], [true; 4]));
        }
    }
    let mut next = EACH;
    for (n, control) in lights(card) {
        let values = [AMBIENT, DIFFUSE, SPECULAR, PLACE, HALF, WEAKER];
        let [ambient, diffuse, specular, place, half, weaker, edge] =
            [0, 1, 2, 3, 4, 5, 6].map(|k| constant(next + k));
        for (index, first) in (next..).zip(values) {
            unit.set(index, card.vector(first + n));
        }
        let [exponent, cosine] = [EXPONENT, EDGE].map(|first| card.scalar(first + n));
        unit.set(next + 6, [exponent, cosine, 0.0, 0.0]);
        next += 7;

        let has_specular = control & HAS_SPECULAR != 0;
        let is_near = control & IS_NEAR != 0;
        let light = temporary(TO_LIGHT);
        if is_near {
            unit.put(Add, &[place, negative(point)], to(TO_LIGHT, XYZ));
            // The square of the distance, 1 / distance, the distance, and 1
            unit.dot(light, light, DISTANCE, 0);
            let root = MathOpcode::ReciprocalRootOrZero;
            unit.math(root, &[(DISTANCE, X)], one(DISTANCE, 1));
            let distance = temporary(DISTANCE);
            unit.put(Multiply, &[light, all(distance, Y)], to(TO_LIGHT, XYZ));
            let sources = [all(distance, X), all(distance, Y)];
            unit.put(Multiply, &sources, one(DISTANCE, 2));
            // How much is left: 1 / (square * X + distance * Y + Z)
            let mut parts = distance;
            parts.components = [X, Z, Component::One, Component::Zero];
            unit.put(DotProduct, &[parts, weaker], one(DISTANCE, 3));
            let whole = MathOpcode::ReciprocalOrZero;
            unit.math(whole, &[(DISTANCE, W)], one(DISTANCE, 3));
        } else {
            unit.put(Add, &[place], to(TO_LIGHT, XYZ));
        }
        let has_cone = is_near && control & HAS_CONE != 0;
        if has_cone {
            // The cosine, the exponent, and the cosine at the edge
            unit.dot(light, half, CONE, 0);
            let mut numbers = edge;
            numbers.components = [X, X, Y, X];
            let mask = [false, true, true, false];
            unit.put(Add, &[numbers], to(CONE, mask));
            let from = [(CONE, X), (CONE, X), (CONE, Y)];
            unit.math(MathOpcode::LightCoefficients, &from, to(FACTORS, [true; 4]));
            let cone = temporary(CONE);
            let is_inside = [all(cone, X), all(cone, Z)];
            unit.put(SetGreaterOrEqual, &is_inside, one(CONE, 3));
            let sources = [all(temporary(FACTORS), Z), all(cone, W)];
            unit.put(Multiply, &sources, one(CONE, 3));
            let sources = [all(temporary(DISTANCE), W), all(cone, W)];
            unit.put(Multiply, &sources, one(DISTANCE, 3));
        }
        if has_specular {
            if is_near || model & NEAR_VIEWER != 0 {
                let view = unit.view();
                unit.put(Add, &[light, negative(view)], to(BETWEEN, XYZ));
                unit.normalize(BETWEEN);
            } else {
                unit.put(Add, &[half], to(BETWEEN, XYZ));
            }
        }
        for side in &sides {
            // How much diffuse and specular light: 1, X, X > 0 ? Y ^ W : 0, 1
            unit.dot(side.normal, light, FACTORS, 0);
            unit.dot(side.normal, temporary(BETWEEN), FACTORS, 1);
            let shininess = all(constant(NUMBERS), side.shininess);
            unit.put(Add, &[shininess], to(FACTORS, ALPHA));
            let from = [(FACTORS, Y), (FACTORS, X), (FACTORS, W)];
            unit.math(MathOpcode::LightCoefficients, &from, to(FACTORS, [true; 4]));
            let factors = temporary(FACTORS);
            let uses = [
                (control & HAS_AMBIENT != 0, X, ambient, 1, 0),
                (true, Y, diffuse, 2, 0),
                (has_specular, Z, specular, 3, 1),
            ];
            for (_, component, color, material, sum) in uses.into_iter().filter(|use_of| use_of.0) {
                let mut factor = all(factors, component);
                if is_near {
                    let left = all(temporary(DISTANCE), W);
                    unit.put(Multiply, &[factor, left], to(PART, [true; 4]));
                    factor = temporary(PART);
                }
                if let Some(material) = side.colors[material] {
                    unit.put(Multiply, &[factor, material], to(PART, [true; 4]));
                    factor = temporary(PART);
                }
                let sum = side.sums[sum];
                unit.put(MultiplyAdd, &[color, factor, temporary(sum)], to(sum, XYZ));
            }
        }
    }
    for (n, side) in (0..).zip(&sides) {
        // Guess: how much one sees through it is that of the diffuse color.
        let own = constant(COLORS + 4 * n + 2);
        let alpha = side.colors[2].unwrap_or(own);
        let [sum, second] = side.sums;
        unit.put(Add, &[temporary(sum)], result(side.outputs[0], XYZ));
        unit.put(
            Maximum,
            &[alpha, VectorSource::ZERO],
            result(side.outputs[0], ALPHA),
        );
        if two_colors {
            let to = result(side.outputs[1], [true; 4]);
            unit.put(Add, &[temporary(second)], to);
        }
    }
}
