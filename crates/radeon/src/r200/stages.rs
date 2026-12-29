//! From the stages that combine textures and colors to a fragment program (Mesa's
//! r200_reg.h, `PP_TXCBLEND_0` and those after it)

use super::R200;
use super::registers as r;
use crate::draw::DrawError;
use crate::draw::whole::show;
use crate::shader::fragment::{
    AlphaOpcode, AlphaOperation, AluInstruction, Argument, Channel, ColorDestination, ColorOpcode,
    ColorOperation, Component, FragmentProgram, Modifier, Node, Register, TextureInstruction,
    TextureOpcode,
};

pub(super) const UNITS: u32 = 6;
/// Temporary with the color of the vertices, behind the six of the stages
pub(super) const DIFFUSE: u8 = UNITS as u8;
/// Temporary for a part of a mixture
const REST: u8 = DIFFUSE + 1;
/// Temporaries for the three arguments, if they are changed first
const CHANGED: u8 = REST + 1;
/// Temporary with the second color of the vertices
pub(super) const SECOND: u8 = CHANGED + 3;
const STAGES: u32 = 8;

/// How most results are written
const PLAIN: Modifier = Modifier {
    shift: 0,
    clamp: false,
};

/// All that a program comes from
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Registers {
    /// How the units that are on use their coordinates, from `PP_TXFORMAT_X`
    units: [Option<u32>; UNITS as usize],
    /// `PP_TXCBLEND` and the three after it, for the stages that are on
    stages: [Option<[u32; 4]>; STAGES as usize],
    /// `PP_CNTL` adds the second color at last.
    adds_second: bool,
}

impl Registers {
    pub fn new(card: &R200) -> Self {
        let mut result = Self {
            units: [None; UNITS as usize],
            stages: [None; STAGES as usize],
            adds_second: card.register(r::PP_CNTL) >> 21 & 1 != 0,
        };
        for (unit, use_of) in (0..).zip(&mut result.units) {
            if is_enabled(card, unit) {
                *use_of = Some(use_of_coordinates(card, unit));
            }
        }
        for (stage, registers) in (0..).zip(&mut result.stages) {
            // The last one has the bit before those of the others.
            let bit = if stage == 7 { 11 } else { 12 + stage };
            if card.register(r::PP_CNTL) >> bit & 1 != 0 {
                let first = r::PP_TXCBLEND + stage * 0x10;
                *registers = Some([0, 4, 8, 12].map(|n| card.register(first + n)));
            }
        }
        result
    }

    /// The color of a pixel is what the stages leave in the first register. Each unit's
    /// texture is in the register with its number, where its coordinates were before.
    pub fn program(&self) -> Result<FragmentProgram, DrawError> {
        let mut node = Node {
            textures: Vec::new(),
            alu: Vec::new(),
        };
        for (unit, use_of) in (0..).zip(&self.units) {
            let opcode = match use_of {
                None => continue,
                Some(PLANE | CUBE | VOLUME) => TextureOpcode::Load,
                Some(3) => TextureOpcode::LoadProjected,
                Some(_) => {
                    return Err(DrawError::Unsupported(
                        "this use of texture coordinates (PP_TXFORMAT_X)",
                    ));
                }
            };
            node.textures.push(TextureInstruction {
                opcode,
                coordinate: unit,
                destination: unit,
                texture: unit,
            });
        }
        for registers in self.stages.iter().flatten() {
            add_stage(*registers, &mut node.alu)?;
        }
        if self.adds_second {
            node.alu.push(add_second());
        }
        node.alu.push(show(Register::Temporary(0)));
        Ok(FragmentProgram { nodes: vec![node] })
    }
}

pub(super) fn is_enabled(card: &R200, unit: u32) -> bool {
    card.register(r::PP_CNTL) >> (4 + unit) & 1 != 0
}

/// `PP_TXFORMAT_X`: what a unit does with its coordinates. 3 is for those with Q.
pub(super) fn use_of_coordinates(card: &R200, unit: u32) -> u32 {
    card.texture_register(r::PP_TXFORMAT_X, unit) >> 16 & 7
}
const PLANE: u32 = 0;
pub(super) const CUBE: u32 = 1;
pub(super) const VOLUME: u32 = 2;

fn add_second() -> AluInstruction {
    const COLORS: [Channel; 3] = [Channel::Red, Channel::Green, Channel::Blue];
    let color = |register| Argument {
        components: COLORS
            .map(|channel| Component::Register(Register::Temporary(register), channel)),
        ..Argument::ZERO
    };
    let one = Argument {
        components: [Component::One; 3],
        ..Argument::ZERO
    };
    let alpha = Argument {
        components: [Component::Register(Register::Temporary(0), Channel::Alpha)],
        ..Argument::ZERO
    };
    let one_alpha = Argument {
        components: [Component::One],
        ..Argument::ZERO
    };
    multiply_add(
        ([color(0), one, color(SECOND)], PLAIN, Some(0)),
        ([alpha, one_alpha, Argument::ZERO], PLAIN, Some(0)),
    )
}

/// Adds what a stage does, which takes more steps where it mixes or changes arguments.
fn add_stage(
    [color, more_color, alpha, more_alpha]: [u32; 4],
    alu: &mut Vec<AluInstruction>,
) -> Result<(), DrawError> {
    // Which components to write, turned around, and copied within the arguments
    /// The scalar product of the colors goes to alpha, too.
    const ALPHA_TOO: u32 = 1 << 20;
    if more_color & 0xff70_0000 != 0 || more_alpha & 0xfff0_0000 & !ALPHA_TOO != 0 {
        return Err(DrawError::Unsupported(
            "exchanged components (PP_TXCBLEND2, PP_TXABLEND2)",
        ));
    }
    const COLORS: [Channel; 3] = [Channel::Red, Channel::Green, Channel::Blue];
    let color = arguments(color, more_color, |register, other| {
        if other {
            [Component::Register(register, Channel::Alpha); 3]
        } else {
            COLORS.map(|channel| Component::Register(register, channel))
        }
    })?;
    let alpha = arguments(alpha, more_alpha, |register, other| {
        let channel = if other { Channel::Blue } else { Channel::Alpha };
        [Component::Register(register, channel)]
    })?;
    let before = color.before.into_iter().zip(alpha.before);
    for (color, alpha) in before.filter(|both| *both != (None, None)) {
        alu.push(multiply_add(
            color.unwrap_or(([Argument::ZERO; 3], PLAIN, None)),
            alpha.unwrap_or(([Argument::ZERO; 3], PLAIN, None)),
        ));
    }
    let mut last = multiply_add(
        (
            color.arguments,
            modifier(more_color)?,
            destination(more_color)?,
        ),
        (
            alpha.arguments,
            modifier(more_alpha)?,
            destination(more_alpha)?,
        ),
    );
    if color.is_product {
        last.color.opcode = ColorOpcode::Dot3;
    }
    if more_alpha & ALPHA_TOO != 0 {
        if !color.is_product {
            return Err(DrawError::Unsupported(
                "alpha from a color that is no product (PP_TXABLEND2)",
            ));
        }
        last.alpha.opcode = AlphaOpcode::FromColor;
    } else if alpha.is_product {
        return Err(DrawError::Unsupported(
            "products of colors in alpha alone (PP_TXABLEND)",
        ));
    }
    alu.push(last);
    Ok(())
}

/// What to calculate, how to change the result, and the temporary for it
type Operation<const N: usize> = ([Argument<N>; 3], Modifier, Option<u8>);

fn multiply_add(color: Operation<3>, alpha: Operation<1>) -> AluInstruction {
    AluInstruction {
        color_presubtract: None,
        alpha_presubtract: None,
        color: ColorOperation {
            opcode: ColorOpcode::MultiplyAdd,
            arguments: color.0,
            modifier: color.1,
            temporary: color.2.map(|index| ColorDestination {
                index,
                mask: [true; 3],
            }),
            target: None,
        },
        alpha: AlphaOperation {
            opcode: AlphaOpcode::MultiplyAdd,
            arguments: alpha.0,
            modifier: alpha.1,
            temporary: alpha.2,
            target: None,
            depth: false,
        },
    }
}

/// The arguments of a stage, and the steps before it that calculate them: one for each
/// argument that is changed, and one for a part of a mixture
struct Arguments<const N: usize> {
    before: [Option<Operation<N>>; 4],
    arguments: [Argument<N>; 3],
    /// The scalar product of the first two is wanted.
    is_product: bool,
}

/// The arguments of A * B + C. A mixture, A * (1 - C) + B * C, is B * C + `REST`.
/// (Which of A and B is there without C is a guess: the header has only the name `LERP`.)
/// `components` says what to read of a register: its own part, or the other one, which is
/// alpha for colors and blue for alpha.
fn arguments<const N: usize>(
    control: u32,
    more: u32,
    components: impl Fn(Register, bool) -> [Component; N],
) -> Result<Arguments<N>, DrawError> {
    const MULTIPLY_ADD: u32 = 0;
    const MIX: u32 = 3;
    const PRODUCT: u32 = 4;
    let operation = control >> 28 & 7;
    if ![MULTIPLY_ADD, MIX, PRODUCT].contains(&operation) {
        return Err(DrawError::Unsupported(
            "this way to combine colors (PP_TXCBLEND, PP_TXABLEND)",
        ));
    }
    let temporary = |index| Argument {
        components: components(Register::Temporary(index), false),
        ..Argument::ZERO
    };
    let mut before = [None; 4];
    let mut arguments = [Argument::ZERO; 3];
    for (n, argument) in arguments.iter_mut().enumerate() {
        let code = control >> (n * 5) & 0x1f;
        let register = match code >> 1 {
            0 if code == 0 => None,
            2 => Some(Register::Temporary(DIFFUSE)),
            3 => Some(Register::Temporary(SECOND)),
            4 => Some(Register::Constant((more & 7) as u8)),
            unit @ 5..=10 => Some(Register::Temporary(unit as u8 - 5)),
            13 => Some(Register::Constant((more >> 4 & 7) as u8)),
            _ => {
                return Err(DrawError::Unsupported(
                    "this source of colors (PP_TXCBLEND, PP_TXABLEND)",
                ));
            }
        };
        if let Some(register) = register {
            argument.components = components(register, code & 1 != 0);
        }
        let changes = control >> (16 + n * 4) & 0xf;
        if changes & 7 != 0 {
            let result = CHANGED + n as u8;
            before[n] = Some(change(*argument, changes, result));
            *argument = temporary(result);
        }
        argument.negate = changes >> 3 != 0;
    }
    if operation == MIX {
        let [a, b, c] = arguments;
        let mut minus = c;
        minus.negate = !c.negate;
        before[3] = Some(([a, minus, a], PLAIN, Some(REST)));
        arguments = [b, c, temporary(REST)];
    }
    Ok(Arguments {
        before,
        arguments,
        is_product: operation == PRODUCT,
    })
}

/// One minus the argument, then minus a half, then twice as much. (Guess: that is the
/// order of the bits, and the header has no other.)
fn change<const N: usize>(mut argument: Argument<N>, changes: u32, result: u8) -> Operation<N> {
    let [one_minus, minus_half, twice] = [0, 1, 2].map(|bit| changes >> bit & 1 != 0);
    argument.negate = one_minus;
    let all = |component| Argument {
        components: [component; N],
        ..Argument::ZERO
    };
    let mut offset = match (one_minus, minus_half) {
        (false, false) => Argument::ZERO,
        (true, false) => all(Component::One),
        (_, true) => all(Component::Half),
    };
    offset.negate = minus_half && !one_minus;
    let modifier = Modifier {
        shift: twice.into(),
        clamp: false,
    };
    (
        [argument, all(Component::One), offset],
        modifier,
        Some(result),
    )
}

fn modifier(more: u32) -> Result<Modifier, DrawError> {
    Ok(Modifier {
        shift: match more >> 8 & 7 {
            code @ 0..=3 => code as i8,
            4 => return Err(DrawError::reserved("PP_TXCBLEND2", 4)),
            code => 4 - code as i8,
        },
        clamp: match more >> 12 & 3 {
            1 => true,
            // -8 to 8, as the registers of the programs hold more
            2 => false,
            _ => return Err(DrawError::Unsupported("colors that wrap (PP_TXCBLEND2)")),
        },
    })
}

fn destination(more: u32) -> Result<Option<u8>, DrawError> {
    match (more >> 16 & 7) as u8 {
        0 => Ok(None),
        n @ 1..=6 => Ok(Some(n - 1)),
        n => Err(DrawError::reserved("PP_TXCBLEND2", n.into())),
    }
}
