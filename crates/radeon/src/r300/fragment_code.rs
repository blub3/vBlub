//! Decoder for fragment programs (R3xx guide, 1.9).
//!
//! The bit that inserts a NOP is left out: it gives the card time to finish a
//! result, which is always finished here.

use crate::shader::fragment::{
    AlphaOpcode, AlphaOperation, AluInstruction, Argument, Channel, ColorDestination, ColorOpcode,
    ColorOperation, Component, FragmentProgram, Modifier, Node, Presubtract, Register,
    TextureInstruction, TextureOpcode,
};
use crate::shader::{DecodeError, Place, bit, field};

const ALU_INSTRUCTIONS: usize = 64;
const TEXTURE_INSTRUCTIONS: usize = 32;
const NODES: usize = 4;

/// A fragment program as the card's registers hold it
#[derive(Clone, Copy, Debug)]
pub struct FragmentCode<'a> {
    /// `US_CONFIG`
    pub config: u32,
    /// `US_CODE_OFFSET`
    pub code_offset: u32,
    /// `US_CODE_ADDR_0` to `_3`
    pub code_addresses: [u32; NODES],
    /// `US_TEX_INST_0` to `_31`
    pub textures: &'a [u32; TEXTURE_INSTRUCTIONS],
    /// `US_ALU_RGB_ADDR_0` to `_63`
    pub color_addresses: &'a [u32; ALU_INSTRUCTIONS],
    /// `US_ALU_ALPHA_ADDR_0` to `_63`
    pub alpha_addresses: &'a [u32; ALU_INSTRUCTIONS],
    /// `US_ALU_RGB_INST_0` to `_63`
    pub color_instructions: &'a [u32; ALU_INSTRUCTIONS],
    /// `US_ALU_ALPHA_INST_0` to `_63`
    pub alpha_instructions: &'a [u32; ALU_INSTRUCTIONS],
}

impl FragmentCode<'_> {
    pub fn decode(&self) -> Result<FragmentProgram, DecodeError> {
        let levels = field(self.config, 0, 3) as usize;
        if levels >= NODES {
            let place = Place::Register("US_CONFIG");
            return Err(DecodeError::reserved(place, "level", levels as u32));
        }
        // Programs with fewer nodes use the last registers.
        let first = NODES - 1 - levels;
        let nodes = (first..NODES).map(|n| {
            let has_textures = n > first || bit(self.config, 3);
            self.node(self.code_addresses[n], has_textures)
        });
        Ok(FragmentProgram {
            nodes: nodes.collect::<Result<_, _>>()?,
        })
    }

    fn node(&self, addresses: u32, has_textures: bool) -> Result<Node, DecodeError> {
        // The sizes in these registers are one less than the real ones. Guess:
        // addresses beyond the end start again at zero.
        let alu_start = field(addresses, 0, 6) + field(self.code_offset, 0, 6);
        let alu_size = field(addresses, 6, 6) + 1;
        let texture_start = field(addresses, 12, 5) + field(self.code_offset, 13, 5);
        let texture_size = if has_textures {
            field(addresses, 17, 5) + 1
        } else {
            0
        };
        let mut node = Node::default();
        for n in texture_start..texture_start + texture_size {
            let n = n as usize % TEXTURE_INSTRUCTIONS;
            node.textures.extend(self.texture(n)?);
        }
        for n in alu_start..alu_start + alu_size {
            node.alu.push(self.alu(n as usize % ALU_INSTRUCTIONS)?);
        }
        Ok(node)
    }

    /// Returns nothing for a NOP.
    fn texture(&self, n: usize) -> Result<Option<TextureInstruction>, DecodeError> {
        let word = self.textures[n];
        let code = field(word, 15, 3);
        if code == 0 {
            return Ok(None);
        }
        let opcode = TextureOpcode::from_code(code).ok_or(DecodeError::reserved(
            Place::Texture(n),
            "opcode",
            code,
        ))?;
        let kill = opcode == TextureOpcode::Kill;
        let unless_kill = |value| if kill { 0 } else { value as u8 };
        Ok(Some(TextureInstruction {
            opcode,
            coordinate: field(word, 0, 5) as u8,
            destination: unless_kill(field(word, 6, 5)),
            texture: unless_kill(field(word, 11, 4)),
        }))
    }

    fn alu(&self, n: usize) -> Result<AluInstruction, DecodeError> {
        let place = Place::Alu(n);
        let (color_address, alpha_address) = (self.color_addresses[n], self.alpha_addresses[n]);
        let (color_word, alpha_word) = (self.color_instructions[n], self.alpha_instructions[n]);
        let sources = Sources {
            color: registers(color_address),
            alpha: registers(alpha_address),
        };

        let code = field(color_word, 23, 4);
        let color_opcode = ColorOpcode::from_code(code).ok_or(DecodeError::reserved(
            place,
            "color opcode",
            code,
        ))?;
        let code = field(alpha_word, 23, 4);
        let alpha_opcode = AlphaOpcode::from_code(code).ok_or(DecodeError::reserved(
            place,
            "alpha opcode",
            code,
        ))?;

        let mut color_arguments = [Argument::ZERO; 3];
        for (n, used) in color_opcode.uses().into_iter().enumerate() {
            if used {
                let (select, absolute, negate) = argument(color_word, n);
                color_arguments[n] = Argument {
                    components: sources.color_components(select),
                    absolute,
                    negate,
                };
            }
        }
        let mut alpha_arguments = [Argument::ZERO; 3];
        for (n, used) in alpha_opcode.uses().into_iter().enumerate() {
            let used_by_color = color_opcode == ColorOpcode::Dot4 && n < 2;
            if used || used_by_color {
                let (select, absolute, negate) = argument(alpha_word, n);
                let component = sources
                    .alpha_component(select)
                    .ok_or(DecodeError::reserved(place, "alpha operand", select))?;
                alpha_arguments[n] = Argument {
                    components: [component],
                    absolute,
                    negate,
                };
            }
        }

        // Either operation can read either value.
        let components = || {
            let color = color_arguments.iter().flat_map(|a| a.components);
            color.chain(alpha_arguments.iter().flat_map(|a| a.components))
        };
        let reads_alpha = components().any(|c| c == Component::Presubtract(Channel::Alpha));
        let reads_color = components()
            .any(|c| matches!(c, Component::Presubtract(channel) if channel != Channel::Alpha));

        let color_destination = |index, first: u32| {
            let mask = [0, 1, 2].map(|n| bit(color_address, first + n));
            (mask != [false; 3]).then_some(ColorDestination { index, mask })
        };
        Ok(AluInstruction {
            color_presubtract: reads_color.then(|| presubtract(color_word, &sources.color)),
            alpha_presubtract: reads_alpha.then(|| presubtract(alpha_word, &sources.alpha)),
            color: ColorOperation {
                opcode: color_opcode,
                arguments: color_arguments,
                modifier: modifier(place, color_word)?,
                temporary: color_destination(field(color_address, 18, 5) as u8, 23),
                target: color_destination(field(color_address, 29, 2) as u8, 26),
            },
            alpha: AlphaOperation {
                opcode: alpha_opcode,
                arguments: alpha_arguments,
                modifier: modifier(place, alpha_word)?,
                temporary: bit(alpha_address, 23).then_some(field(alpha_address, 18, 5) as u8),
                target: bit(alpha_address, 24).then_some(field(alpha_address, 25, 2) as u8),
                depth: bit(alpha_address, 27),
            },
        })
    }
}

/// The registers from which an instruction's operands can choose. Red, green
/// and blue always come from the first three, alpha from the others.
struct Sources {
    color: [Register; 3],
    alpha: [Register; 3],
}

impl Sources {
    fn component(&self, n: u32, channel: Channel) -> Component {
        let registers = match channel {
            Channel::Alpha => &self.alpha,
            _ => &self.color,
        };
        Component::Register(registers[n as usize], channel)
    }

    /// `SEL_A`, `SEL_B` and `SEL_C` of `US_ALU_RGB_INST`
    fn color_components(&self, select: u32) -> [Component; 3] {
        use Channel::{Alpha, Blue, Green, Red};
        let source = |n, channels: [Channel; 3]| channels.map(|c| self.component(n, c));
        match select {
            0..12 => source(
                select / 4,
                [[Red, Green, Blue], [Red; 3], [Green; 3], [Blue; 3]][select as usize % 4],
            ),
            12..15 => source(select - 12, [Alpha; 3]),
            15 => [Red, Green, Blue].map(Component::Presubtract),
            16..20 => [Component::Presubtract([Red, Green, Blue, Alpha][select as usize - 16]); 3],
            20 => [Component::Zero; 3],
            21 => [Component::One; 3],
            22 => [Component::Half; 3],
            23..26 => source(select - 23, [Green, Blue, Red]),
            26..29 => source(select - 26, [Blue, Red, Green]),
            _ => source(select - 29, [Alpha, Blue, Green]),
        }
    }

    /// `SEL_A`, `SEL_B` and `SEL_C` of `US_ALU_ALPHA_INST`
    fn alpha_component(&self, select: u32) -> Option<Component> {
        use Channel::{Alpha, Blue, Green, Red};
        Some(match select {
            0..9 => self.component(select / 3, [Red, Green, Blue][select as usize % 3]),
            9..12 => self.component(select - 9, Alpha),
            12..16 => Component::Presubtract([Red, Green, Blue, Alpha][select as usize - 12]),
            16 => Component::Zero,
            17 => Component::One,
            18 => Component::Half,
            _ => return None,
        })
    }
}

/// `ADDR0` to `ADDR2`
fn registers(word: u32) -> [Register; 3] {
    [0, 6, 12].map(|shift| {
        let n = field(word, shift, 5) as u8;
        if bit(word, shift + 5) {
            Register::Constant(n)
        } else {
            Register::Temporary(n)
        }
    })
}

/// Selection, absolute value and negation of the n-th operand
fn argument(word: u32, n: usize) -> (u32, bool, bool) {
    let word = word >> (7 * n);
    (field(word, 0, 5), bit(word, 6), bit(word, 5))
}

fn presubtract(word: u32, &[first, second, _]: &[Register; 3]) -> Presubtract {
    match field(word, 21, 2) {
        0 => Presubtract::OneMinusTwice(first),
        1 => Presubtract::Difference(second, first),
        2 => Presubtract::Sum(second, first),
        _ => Presubtract::OneMinus(first),
    }
}

fn modifier(place: Place, word: u32) -> Result<Modifier, DecodeError> {
    let code = field(word, 27, 3);
    let shift = match code {
        0..4 => code as i8,
        4..7 => 3 - code as i8,
        _ => return Err(DecodeError::reserved(place, "output modifier", code)),
    };
    Ok(Modifier {
        shift,
        clamp: bit(word, 30),
    })
}
