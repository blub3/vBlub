//! Reference interpreter for fragment programs. The operations follow the R3xx
//! guide, 1.9, and the R5xx guide, 8.4; [`precision`](super::precision) says how
//! exactly they calculate.

use super::fragment::{
    AlphaOpcode, AluInstruction, Argument, CONSTANTS, Channel, ColorOpcode, Component,
    FragmentProgram, Modifier, Presubtract, Register, TARGETS, TEMPORARIES, TextureOpcode,
};
use super::precision::{flush, fraction, maximum, minimum};

type Vector = [f32; 4];

/// Where the interpreter gets its textures
pub trait Textures {
    /// Looks up a texture. The coordinate is already divided by its fourth
    /// component if that was asked for. `bias` is added to the level of detail.
    fn sample(&mut self, unit: u8, coordinate: [f32; 3], bias: f32) -> Vector;
}

/// What a fragment program calculates for one pixel
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pixel {
    /// A `kil` dropped the pixel.
    pub killed: bool,
    /// Zero where the program writes nothing
    pub targets: [Vector; TARGETS],
    /// If the program writes it
    pub depth: Option<f32>,
}

impl FragmentProgram {
    /// Calculates one pixel. `temporaries` are the registers as the rasterizer
    /// fills them.
    pub fn run(
        &self,
        mut temporaries: [Vector; TEMPORARIES],
        constants: &[Vector; CONSTANTS],
        textures: &mut dyn Textures,
    ) -> Pixel {
        let mut pixel = Pixel::default();
        for node in &self.nodes {
            for texture in &node.textures {
                let coordinate = temporaries[usize::from(texture.coordinate) % TEMPORARIES];
                let [s, t, r, q] = coordinate.map(flush);
                let (coordinate, bias) = match texture.opcode {
                    TextureOpcode::Kill => {
                        pixel.killed |= [s, t, r, q].iter().any(|&c| c < 0.0);
                        continue;
                    }
                    TextureOpcode::Load => ([s, t, r], 0.0),
                    TextureOpcode::LoadProjected => ([s / q, t / q, r / q], 0.0),
                    TextureOpcode::LoadBiased => ([s, t, r], q),
                };
                temporaries[usize::from(texture.destination) % TEMPORARIES] =
                    textures.sample(texture.texture, coordinate, bias);
            }
            for instruction in &node.alu {
                execute(instruction, &mut temporaries, constants, &mut pixel);
            }
        }
        pixel
    }
}

fn execute(
    instruction: &AluInstruction,
    temporaries: &mut [Vector; TEMPORARIES],
    constants: &[Vector; CONSTANTS],
    pixel: &mut Pixel,
) {
    let (color, alpha) = (&instruction.color, &instruction.alpha);
    let operands = Operands {
        instruction,
        temporaries,
        constants,
    };
    let [a, b, c] = color.arguments.each_ref().map(|a| operands.argument(a));
    let [aa, ab, ac] = alpha.arguments.each_ref().map(|a| operands.argument(a)[0]);

    let dot3 = a[0] * b[0] + a[1] * b[1] + a[2] * b[2];
    let dot = match color.opcode {
        ColorOpcode::Dot3 => dot3,
        ColorOpcode::Dot4 => dot3 + aa * ab,
        ColorOpcode::Dot2Add => a[0] * b[0] + a[1] * b[1] + c[2],
        // The guide allows FromColor only together with these.
        _ => 0.0,
    };
    let alpha_result = match alpha.opcode {
        AlphaOpcode::MultiplyAdd => aa * ab + ac,
        AlphaOpcode::FromColor => dot,
        AlphaOpcode::Minimum => minimum(aa, ab),
        AlphaOpcode::Maximum => maximum(aa, ab),
        AlphaOpcode::SelectAboveHalf => above_half(aa, ab, ac),
        AlphaOpcode::SelectNotNegative => not_negative(aa, ab, ac),
        AlphaOpcode::Fraction => fraction(aa),
        // Results are flushed before the output modifier (8.7.3).
        AlphaOpcode::Exp2 => flush(aa.exp2()),
        AlphaOpcode::Log2 if aa == 0.0 => f32::NEG_INFINITY,
        AlphaOpcode::Log2 => aa.log2(),
        AlphaOpcode::Reciprocal => flush(1.0 / aa),
        // Without the sign of a zero, unlike IEEE 754 (8.7.3)
        AlphaOpcode::ReciprocalRoot if aa == 0.0 => f32::INFINITY,
        AlphaOpcode::ReciprocalRoot => 1.0 / aa.sqrt(),
    };
    let each = |f: fn(f32, f32, f32) -> f32| [0, 1, 2].map(|n| f(a[n], b[n], c[n]));
    let color_result = match color.opcode {
        ColorOpcode::MultiplyAdd => each(|a, b, c| a * b + c),
        ColorOpcode::Dot3 | ColorOpcode::Dot4 | ColorOpcode::Dot2Add => [dot; 3],
        ColorOpcode::Minimum => each(|a, b, _| minimum(a, b)),
        ColorOpcode::Maximum => each(|a, b, _| maximum(a, b)),
        ColorOpcode::SelectAboveHalf => each(above_half),
        ColorOpcode::SelectNotNegative => each(not_negative),
        ColorOpcode::Fraction => each(|a, _, _| fraction(a)),
        // Guess: the result as it is before the alpha operation's modifier
        ColorOpcode::FromAlpha => [alpha_result; 3],
    };

    let color_result = color_result.map(|value| modify(value, color.modifier));
    let alpha_result = modify(alpha_result, alpha.modifier);
    if let Some(destination) = &color.temporary {
        let register = &mut temporaries[usize::from(destination.index) % TEMPORARIES];
        write_color(register, color_result, destination.mask);
    }
    if let Some(destination) = &color.target {
        let target = &mut pixel.targets[usize::from(destination.index) % TARGETS];
        write_color(target, color_result, destination.mask);
    }
    if let Some(index) = alpha.temporary {
        temporaries[usize::from(index) % TEMPORARIES][3] = alpha_result;
    }
    if let Some(index) = alpha.target {
        pixel.targets[usize::from(index) % TARGETS][3] = alpha_result;
    }
    if alpha.depth {
        pixel.depth = Some(alpha_result);
    }
}

struct Operands<'a> {
    instruction: &'a AluInstruction,
    temporaries: &'a [Vector; TEMPORARIES],
    constants: &'a [Vector; CONSTANTS],
}

impl Operands<'_> {
    fn register(&self, register: Register, channel: Channel) -> f32 {
        let value = match register {
            Register::Temporary(n) => &self.temporaries[usize::from(n) % TEMPORARIES],
            Register::Constant(n) => &self.constants[usize::from(n) % CONSTANTS],
        };
        flush(value[channel as usize])
    }

    fn component(&self, component: Component) -> f32 {
        match component {
            Component::Register(register, channel) => self.register(register, channel),
            Component::Presubtract(channel) => self.presubtract(channel),
            Component::Zero => 0.0,
            Component::Half => 0.5,
            Component::One => 1.0,
        }
    }

    fn presubtract(&self, channel: Channel) -> f32 {
        let operation = match channel {
            Channel::Alpha => self.instruction.alpha_presubtract,
            _ => self.instruction.color_presubtract,
        };
        let value = |register| self.register(register, channel);
        match operation {
            Some(Presubtract::OneMinusTwice(a)) => 1.0 - 2.0 * value(a),
            Some(Presubtract::Difference(a, b)) => value(a) - value(b),
            Some(Presubtract::Sum(a, b)) => value(a) + value(b),
            Some(Presubtract::OneMinus(a)) => 1.0 - value(a),
            None => 0.0,
        }
    }

    fn argument<const N: usize>(&self, argument: &Argument<N>) -> [f32; N] {
        argument.components.map(|component| {
            let mut value = self.component(component);
            if argument.absolute {
                value = value.abs();
            }
            if argument.negate { -value } else { value }
        })
    }
}

fn above_half(a: f32, b: f32, c: f32) -> f32 {
    if c > 0.5 { a } else { b }
}

fn not_negative(a: f32, b: f32, c: f32) -> f32 {
    if c >= 0.0 { a } else { b }
}

/// Guess: clamping turns NaN into zero.
fn modify(value: f32, modifier: Modifier) -> f32 {
    let value = value * f32::from(modifier.shift).exp2();
    flush(if modifier.clamp {
        minimum(maximum(value, 0.0), 1.0)
    } else {
        value
    })
}

fn write_color(register: &mut Vector, value: [f32; 3], mask: [bool; 3]) {
    for n in 0..3 {
        if mask[n] {
            register[n] = value[n];
        }
    }
}
