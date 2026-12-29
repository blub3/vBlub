//! Decoder for vertex programs
//!
//! No public document describes them for this chip. The words are those of the R300,
//! except for where results go and how single numbers are read. That is taken from what
//! ATI's driver in Tiger makes of programs whose text is known (`tests/guest/fixed.c`).

use super::vertices::{COLOR, COORDINATES, FOG, MORE_COLORS, NORMAL, POSITION, SECOND, WEIGHTS};
use super::{R200, registers as r};
use crate::draw::DrawError;
use crate::r300::vertex_code::{decode_instruction, vector_source};
use crate::shader::vertex::{
    DestinationFile, Instruction, MathOpcode, MathOperation, SourceFile, SourceRegister, Step,
    VectorOpcode, VectorSource,
};
use crate::shader::{Place, field};

/// Constants that a program can have, and instructions
const CONSTANTS: usize = 192;
const INSTRUCTIONS: usize = 128;
/// Temporaries of a program. We keep its results in those after them, as it may write
/// them in parts.
const TEMPORARIES: u8 = 12;
const PLACE: u8 = TEMPORARIES;
const COLORS: u8 = PLACE + 1;
const SETS: u8 = COLORS + 2;
const FOG_PART: u8 = SETS + 6;
const POINT_SIZE: u8 = FOG_PART + 1;

/// Where a program leaves its results: temporaries
pub(super) struct Results {
    pub place: u8,
    pub colors: [u8; 2],
    pub sets: [u8; 6],
    /// In X
    pub fog: u8,
    pub point_size: u8,
}

pub(super) const RESULTS: Results = Results {
    place: PLACE,
    colors: [COLORS, COLORS + 1],
    sets: [SETS, SETS + 1, SETS + 2, SETS + 3, SETS + 4, SETS + 5],
    fog: FOG_PART,
    point_size: POINT_SIZE,
};

/// Whether the vertex unit runs a program
pub(super) fn is_on(card: &R200) -> bool {
    card.register(r::SE_VAP_CNTL) & 0b101 == 0b101
}

/// The constants, in the two halves of the vector memory
pub(super) fn constants(card: &R200) -> impl Iterator<Item = [f32; 4]> {
    let first = field(card.register(r::SE_VAP_PROGRAM_CNTL_1), 0, 10) as usize;
    (first..CONSTANTS).map(|n| card.vector(if n < 96 { n } else { 0x100 + n - 96 }))
}

/// The steps of the program. The constants have their own numbers.
pub(super) fn steps(card: &R200) -> Result<Vec<Step>, DrawError> {
    let control = card.register(r::SE_VAP_PROGRAM_CNTL_0);
    let (first, last) = (field(control, 0, 10), field(control, 20, 10));
    if last as usize >= INSTRUCTIONS || first > last {
        let what = "vertex programs that are too long (SE_VAP_PROGRAM_CNTL_0)";
        return Err(DrawError::Unsupported(what));
    }
    let mut steps = Vec::new();
    for at in first as usize..=last as usize {
        let place = if at < 64 { 0x80 + at } else { 0x180 + at - 64 };
        if let Some(instruction) = instruction(at, card.vectors[place])? {
            steps.push(Step::Execute(instruction));
        }
    }
    Ok(steps)
}

fn instruction(at: usize, mut words: [u32; 4]) -> Result<Option<Instruction>, DrawError> {
    let index = field(words[0], 13, 7) as u8;
    let result = |first: u8, count: u8| (index < count).then_some(first + index);
    let to = match field(words[0], 8, 4) {
        0 => result(0, TEMPORARIES),
        // The header has 1 for the address, and the driver 3.
        1 | 3 => None,
        4 => Some(PLACE),
        5 => result(COLORS, 2),
        6 => result(SETS, 6),
        7 => Some(FOG_PART),
        8 => Some(POINT_SIZE),
        _ => None,
    };
    let is_address = matches!(field(words[0], 8, 4), 1 | 3);
    let Some(to) = to.or(is_address.then_some(0)) else {
        return Err(DrawError::Unsupported(
            "vertex programs with this kind of result (SE_TCL_VECTOR_DATA)",
        ));
    };
    // The number, the kind, and the bits that count on from an address
    words[0] &= !(0x7f << 13 | 0xf << 8 | 1 << 12 | 1 << 31);
    words[0] |= u32::from(to) << 13 | u32::from(is_address) << 8;
    // Bit 3 is for operands that do not count. An address is in one of four numbers.
    for word in &mut words[1..] {
        *word &= !(1 << 3 | 1 << 31);
    }
    let decoded = decode_instruction(at, &words).map_err(DrawError::VertexProgram)?;
    decoded
        .map(|instruction| translate(at, instruction, &words))
        .transpose()
}

fn translate(
    at: usize,
    mut instruction: Instruction,
    words: &[u32; 4],
) -> Result<Instruction, DrawError> {
    let missing = |what| Err(DrawError::Unsupported(what));
    let input = |source: &mut SourceRegister| {
        if source.file == SourceFile::Input {
            source.index = attribute(source.index)?;
        }
        Some(())
    };
    let is_known = match &mut instruction {
        Instruction::Vector(operation) => {
            let used = operation.opcode.uses();
            let mut sources = operation.sources.iter_mut().zip(used);
            if operation.destination.file == DestinationFile::Address
                && operation.opcode != VectorOpcode::Floor
            {
                return missing("addresses that are not rounded (SE_TCL_VECTOR_DATA)");
            }
            sources.all(|(source, used)| !used || input(&mut source.register).is_some())
        }
        Instruction::Math(operation) => {
            // All numbers come from the first operand.
            let whole =
                vector_source(Place::Vertex(at), words[1]).map_err(DrawError::VertexProgram)?;
            let order = match operation.opcode {
                MathOpcode::LightCoefficients => [1, 0, 3],
                // As in the header of Mesa: the power is in Z.
                MathOpcode::Power => [0, 0, 2],
                _ => [3; 3],
            };
            set_scalars(operation, whole, order);
            let mut sources = operation.sources.iter_mut();
            sources.all(|source| input(&mut source.register).is_some())
        }
        Instruction::Dual(..) => {
            return missing("two operations in one step (SE_TCL_VECTOR_DATA)");
        }
    };
    if !is_known {
        return missing("this part of a vertex in programs (SE_TCL_VECTOR_DATA)");
    }
    Ok(instruction)
}

fn set_scalars(operation: &mut MathOperation, from: VectorSource, order: [usize; 3]) {
    let used = operation.opcode.uses();
    for ((source, n), _) in operation
        .sources
        .iter_mut()
        .zip(order)
        .zip(used)
        .filter(|x| x.1)
    {
        source.register = from.register;
        source.component = from.components[n];
        source.negate = from.negate[n];
    }
}

/// The part of a vertex that has this number in a program (as Mesa's driver has them;
/// 0 and 2 were seen)
fn attribute(number: u8) -> Option<u8> {
    Some(match number {
        0 => POSITION,
        1 => NORMAL,
        2 => COLOR,
        3 => SECOND,
        4 | 5 => MORE_COLORS + number - 4,
        6..=11 => COORDINATES + number - 6,
        12 => WEIGHTS,
        15 => FOG,
        _ => return None,
    })
}
