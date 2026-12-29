//! Decoder for vertex programs (R5xx guide, 7.5.5, 7.5.6 and 7.5.9).
//!
//! The bits for absolute values, saturation and predicates came with the R5xx
//! and are ignored here. Guess: a real R300 ignores them too.

use crate::shader::vertex::{
    Address, Component, Destination, DestinationFile, Instruction, Loop, MathOpcode, MathOperation,
    ScalarSource, SourceFile, SourceRegister, Step, VectorOpcode, VectorOperation, VectorSource,
    VertexProgram,
};
use crate::shader::{DecodeError, Place, bit, field};

/// Loops and subroutines within each other. This is the limit of the R5xx; the
/// guide gives none for the R300.
const MAX_DEPTH: usize = 8;
/// Subroutines that call others could otherwise fill the memory.
const MAX_INSTRUCTIONS: usize = 1 << 14;
/// So many run for a vertex at most. The chip has no limit: the guide counts "4+ trillion
/// instructions with nested loops". But the host's processor or its graphics card has to
/// run them, and would be busy for hours. This is enough for a loop around the whole
/// program memory of an R300 with all of its 255 rounds. Leopard's desktop and its chess
/// run 35 at most, without loops.
const MAX_EXECUTED: u64 = 1 << 16;

/// A vertex program as the card holds it
#[derive(Clone, Copy, Debug)]
pub struct VertexCode<'a> {
    /// Program memory, 256 instructions on the R300
    pub memory: &'a [[u32; 4]],
    /// `VAP_PVS_CODE_CNTL_0`
    pub code_control: u32,
    /// `VAP_PVS_FLOW_CNTL_OPC`
    pub flow_opcodes: u32,
    /// `VAP_PVS_FLOW_CNTL_ADDRS_0` to `_15`
    pub flow_addresses: [u32; 16],
    /// `VAP_PVS_FLOW_CNTL_LOOP_INDEX_0` to `_15`
    pub flow_loops: [u32; 16],
}

/// What happens after an instruction that starts flow control
enum Flow {
    Jump {
        target: usize,
    },
    Loop {
        first: usize,
        last: usize,
        n: usize,
    },
    Call {
        first: usize,
        last: usize,
        back: usize,
    },
}

impl VertexCode<'_> {
    pub fn decode(&self) -> Result<VertexProgram, DecodeError> {
        let first = field(self.code_control, 0, 10) as usize;
        let last = field(self.code_control, 20, 10) as usize;
        let mut left = MAX_INSTRUCTIONS;
        let steps = self.region(first, last, 0, &mut left)?;
        let program = VertexProgram { steps };
        if program.executed() > MAX_EXECUTED {
            let reason = "loops with too many rounds";
            return Err(DecodeError::invalid(Place::Vertex(first), reason));
        }
        Ok(program)
    }

    /// Follows the program from `first` until `last` has been executed.
    fn region(
        &self,
        first: usize,
        last: usize,
        depth: usize,
        left: &mut usize,
    ) -> Result<Vec<Step>, DecodeError> {
        let invalid = |at, reason| Err(DecodeError::invalid(Place::Vertex(at), reason));
        if depth > MAX_DEPTH {
            return invalid(first, "loops or subroutines nested too deeply");
        }
        let mut steps = Vec::new();
        let mut at = first;
        loop {
            if at > last {
                return invalid(at, "outside of its program, loop or subroutine");
            }
            let Some(words) = self.memory.get(at) else {
                return invalid(at, "outside of the program memory");
            };
            if *left == 0 {
                return invalid(at, "program too long");
            }
            *left -= 1;
            steps.extend(decode_instruction(at, words)?.map(Step::Execute));

            // Flow control acts after the instruction it is attached to.
            let (end, next) = match self.flow_after(at)? {
                None => (at, at + 1),
                Some(Flow::Jump { target }) => {
                    if target <= at {
                        return invalid(at, "jump backwards");
                    }
                    (at, target)
                }
                Some(Flow::Loop { first, last, n }) => {
                    if first <= at {
                        return invalid(at, "loop that starts itself");
                    }
                    let count = field(self.flow_addresses[n], 8, 8) as u8;
                    if count == 0 {
                        // 7.5.5: drivers have to jump over the loop instead.
                        return invalid(at, "loop that runs zero times");
                    }
                    steps.push(Step::Loop(Loop {
                        count,
                        initial: field(self.flow_loops[n], 0, 8) as u8,
                        step: field(self.flow_loops[n], 8, 8) as u8 as i8,
                        body: self.region(first, last, depth + 1, left)?,
                    }));
                    (last, last + 1)
                }
                Some(Flow::Call { first, last, back }) => {
                    if back <= at {
                        return invalid(at, "return backwards");
                    }
                    steps.extend(self.region(first, last, depth + 1, left)?);
                    (at, back)
                }
            };
            // A loop can end together with what surrounds it.
            if end == last {
                return Ok(steps);
            }
            at = next;
        }
    }

    fn flow_after(&self, at: usize) -> Result<Option<Flow>, DecodeError> {
        let mut found = None;
        for (n, &addresses) in self.flow_addresses.iter().enumerate() {
            let opcode = field(self.flow_opcodes, 2 * n as u32, 2);
            let [active, jump, last, back] = addresses.to_le_bytes().map(usize::from);
            if opcode == 0 || active != at {
                continue;
            }
            if found.is_some() {
                // The guide does not say which one would come first.
                let reason = "two flow control operations at once";
                return Err(DecodeError::invalid(Place::Vertex(at), reason));
            }
            found = Some(match opcode {
                1 => Flow::Jump { target: jump },
                2 => Flow::Loop {
                    first: back,
                    last,
                    n,
                },
                _ => Flow::Call {
                    first: jump,
                    last,
                    back,
                },
            });
        }
        Ok(found)
    }
}

/// Returns nothing for an instruction without effect.
pub(crate) fn decode_instruction(
    at: usize,
    words: &[u32; 4],
) -> Result<Option<Instruction>, DecodeError> {
    let place = Place::Vertex(at);
    let operation = words[0];
    let (math, macro_operation) = (bit(operation, 6), bit(operation, 7));
    let dual = bit(operation, 28);
    let code = field(operation, 0, 6);
    let reserved = |field| DecodeError::reserved(place, field, code);

    if math {
        if macro_operation || dual {
            let reason = "math operation marked as macro or dual";
            return Err(DecodeError::invalid(place, reason));
        }
        if code == 0 {
            return Ok(None);
        }
        let opcode = MathOpcode::from_code(code).ok_or(reserved("math opcode"))?;
        let Some(destination) = destination(place, operation)? else {
            return Ok(None);
        };
        if destination.file == DestinationFile::Address {
            let reason = "address register written by a math operation";
            return Err(DecodeError::invalid(place, reason));
        }
        let mut sources = [ScalarSource::ZERO; 3];
        for (n, _) in opcode.uses().iter().enumerate().filter(|(_, used)| **used) {
            sources[n] = scalar_source(place, words[n + 1], 3)?;
        }
        return Ok(Some(Instruction::Math(MathOperation {
            opcode,
            sources,
            destination,
        })));
    }

    let vector = vector_operation(place, words)?;
    if !dual {
        return Ok(vector.map(Instruction::Vector));
    }
    if macro_operation || VectorOpcode::from_code(code).is_some_and(|opcode| opcode.uses()[2]) {
        let reason = "dual operation needs its third operand";
        return Err(DecodeError::invalid(place, reason));
    }
    let math = dual_math_operation(place, words[3])?;
    Ok(match (vector, math) {
        (Some(vector), Some(math)) => Some(Instruction::Dual(vector, math)),
        (vector, math) => vector
            .map(Instruction::Vector)
            .or(math.map(Instruction::Math)),
    })
}

fn vector_operation(
    place: Place,
    words: &[u32; 4],
) -> Result<Option<VectorOperation>, DecodeError> {
    let code = field(words[0], 0, 6);
    // Macros are multiply-adds that read three different temporaries. The card
    // needs two cycles for them; the result is the same.
    let opcode = match (bit(words[0], 7), code) {
        (true, 0) => VectorOpcode::MultiplyAdd,
        (true, 1) => VectorOpcode::MultiplyTwiceAdd,
        (true, _) => return Err(DecodeError::reserved(place, "macro opcode", code)),
        (false, 0) => return Ok(None),
        (false, _) => VectorOpcode::from_code(code).ok_or(DecodeError::reserved(
            place,
            "vector opcode",
            code,
        ))?,
    };
    let Some(destination) = destination(place, words[0])? else {
        return Ok(None);
    };
    if destination.file == DestinationFile::Address
        && !matches!(opcode, VectorOpcode::Floor | VectorOpcode::Round)
    {
        let reason = "address register written without conversion to an integer";
        return Err(DecodeError::invalid(place, reason));
    }
    let mut sources = [VectorSource::ZERO; 3];
    for (n, _) in opcode.uses().iter().enumerate().filter(|(_, used)| **used) {
        sources[n] = vector_source(place, words[n + 1])?;
    }
    Ok(Some(VectorOperation {
        opcode,
        sources,
        destination,
    }))
}

/// The math half of a dual operation, in place of the third operand
fn dual_math_operation(place: Place, word: u32) -> Result<Option<MathOperation>, DecodeError> {
    let code = u32::from(bit(word, 2)) << 4 | field(word, 21, 4);
    if code == 0 {
        return Ok(None);
    }
    let opcode = MathOpcode::from_code(code).ok_or(DecodeError::reserved(
        place,
        "dual math opcode",
        code,
    ))?;
    // There are two operands, X and Y of the source. Guess: the second one is
    // both B and C, as with the other instructions once a driver has repeated
    // its last operand (7.5.8).
    let mut sources = [ScalarSource::ZERO; 3];
    for (n, _) in opcode.uses().iter().enumerate().filter(|(_, used)| **used) {
        sources[n] = scalar_source(place, word, n.min(1) as u32)?;
    }
    let mut mask = [false; 4];
    mask[field(word, 27, 2) as usize] = true;
    let destination = Destination {
        file: DestinationFile::AlternateTemporary,
        index: field(word, 19, 2) as u8,
        address: Address::Absolute,
        mask,
    };
    Ok(Some(MathOperation {
        opcode,
        sources,
        destination,
    }))
}

/// Returns nothing if no component is written.
fn destination(place: Place, word: u32) -> Result<Option<Destination>, DecodeError> {
    let mask = [20, 21, 22, 23].map(|n| bit(word, n));
    if mask == [false; 4] {
        return Ok(None);
    }
    let file = match field(word, 8, 4) {
        0 => DestinationFile::Temporary,
        1 => DestinationFile::Address,
        2 => DestinationFile::Output,
        3 => DestinationFile::OutputReplicateX,
        4 => DestinationFile::AlternateTemporary,
        5 => DestinationFile::Input,
        file => return Err(DecodeError::reserved(place, "destination type", file)),
    };
    Ok(Some(Destination {
        file,
        index: field(word, 13, 7) as u8,
        address: address(place, word, bit(word, 12), bit(word, 31))?,
        mask,
    }))
}

fn address(place: Place, word: u32, high: bool, low: bool) -> Result<Address, DecodeError> {
    match (high, low) {
        (false, false) => Ok(Address::Absolute),
        (false, true) => Ok(Address::Register(field(word, 29, 2) as u8)),
        (true, false) => Ok(Address::LoopIndex),
        (true, true) => Err(DecodeError::reserved(place, "address mode", 3)),
    }
}

fn source_register(place: Place, word: u32) -> Result<SourceRegister, DecodeError> {
    Ok(SourceRegister {
        file: match field(word, 0, 2) {
            0 => SourceFile::Temporary,
            1 => SourceFile::Input,
            2 => SourceFile::Constant,
            _ => SourceFile::AlternateTemporary,
        },
        index: field(word, 5, 8) as u8,
        address: address(place, word, bit(word, 31), bit(word, 4))?,
    })
}

/// What the n-th component of an operand selects
fn component(word: u32, n: u32) -> Component {
    match field(word, 13 + 3 * n, 3) {
        0 => Component::X,
        1 => Component::Y,
        2 => Component::Z,
        3 => Component::W,
        5 => Component::One,
        // 4 is zero. 6 and 7 are undocumented, but Mesa writes 7 for
        // components that do not matter. Guess: they are zero as well.
        _ => Component::Zero,
    }
}

pub(crate) fn vector_source(place: Place, word: u32) -> Result<VectorSource, DecodeError> {
    Ok(VectorSource {
        register: source_register(place, word)?,
        components: [0, 1, 2, 3].map(|n| component(word, n)),
        negate: [25, 26, 27, 28].map(|n| bit(word, n)),
    })
}

fn scalar_source(place: Place, word: u32, n: u32) -> Result<ScalarSource, DecodeError> {
    Ok(ScalarSource {
        register: source_register(place, word)?,
        component: component(word, n),
        negate: bit(word, 25 + n),
    })
}
