//! Writes SPIR-V modules with one entry point.

use std::collections::BTreeMap;

use super::Host;

pub(super) type Id = u32;

const MAGIC: u32 = 0x0723_0203;
const VERSION_1_0: u32 = 0x0001_0000;

/// Instructions that have a function of their own
mod op {
    pub const EXTENSION: u16 = 10;
    pub const EXT_INST_IMPORT: u16 = 11;
    pub const EXT_INST: u16 = 12;
    pub const MEMORY_MODEL: u16 = 14;
    pub const ENTRY_POINT: u16 = 15;
    pub const EXECUTION_MODE: u16 = 16;
    pub const CAPABILITY: u16 = 17;
    pub const TYPE_VOID: u16 = 19;
    pub const TYPE_BOOL: u16 = 20;
    pub const TYPE_INT: u16 = 21;
    pub const TYPE_FLOAT: u16 = 22;
    pub const TYPE_VECTOR: u16 = 23;
    pub const TYPE_IMAGE: u16 = 25;
    pub const TYPE_SAMPLED_IMAGE: u16 = 27;
    pub const TYPE_ARRAY: u16 = 28;
    pub const TYPE_STRUCT: u16 = 30;
    pub const TYPE_POINTER: u16 = 32;
    pub const TYPE_FUNCTION: u16 = 33;
    pub const CONSTANT_TRUE: u16 = 41;
    pub const CONSTANT_FALSE: u16 = 42;
    pub const CONSTANT: u16 = 43;
    pub const CONSTANT_NULL: u16 = 46;
    pub const FUNCTION: u16 = 54;
    pub const FUNCTION_END: u16 = 56;
    pub const VARIABLE: u16 = 59;
    pub const LOAD: u16 = 61;
    pub const STORE: u16 = 62;
    pub const ACCESS_CHAIN: u16 = 65;
    pub const DECORATE: u16 = 71;
    pub const MEMBER_DECORATE: u16 = 72;
    pub const COMPOSITE_CONSTRUCT: u16 = 80;
    pub const COMPOSITE_EXTRACT: u16 = 81;
    pub const IMAGE_SAMPLE_IMPLICIT_LOD: u16 = 87;
    pub const SELECT: u16 = 169;
    pub const LOOP_MERGE: u16 = 246;
    pub const SELECTION_MERGE: u16 = 247;
    pub const LABEL: u16 = 248;
    pub const BRANCH: u16 = 249;
    pub const BRANCH_CONDITIONAL: u16 = 250;
    pub const KILL: u16 = 252;
    pub const RETURN: u16 = 253;
}

/// Instructions with operands of one type and a result
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u16)]
pub(super) enum Op {
    FloatToInt = 110,
    IntToFloat = 111,
    Bitcast = 124,
    Negate = 127,
    IntAdd = 128,
    Add = 129,
    Subtract = 131,
    Multiply = 133,
    Divide = 136,
    Or = 166,
    And = 167,
    Not = 168,
    /// Compares integers as unsigned ones, so negative ones are large.
    UnsignedLess = 176,
    IntLess = 177,
    Equal = 180,
    NotEqual = 182,
    Less = 184,
    Greater = 186,
    LessOrEqual = 188,
    GreaterOrEqual = 190,
    /// These two are also true if an operand is NaN.
    UnorderedLess = 185,
    UnorderedGreaterOrEqual = 191,
    ShiftRight = 194,
    BitOr = 197,
    BitAnd = 199,
    BitNot = 200,
}

impl Op {
    /// Arithmetic that the host must not join with other operations
    fn is_arithmetic(self) -> bool {
        matches!(
            self,
            Self::Negate | Self::Add | Self::Subtract | Self::Multiply | Self::Divide
        )
    }
}

/// Functions of the instruction set `GLSL.std.450`
#[derive(Clone, Copy)]
pub(super) enum Function {
    Absolute = 4,
    Floor = 8,
    Sine = 13,
    Cosine = 14,
    Power = 26,
    Exp = 27,
    Exp2 = 29,
    Log2 = 30,
    ReciprocalRoot = 32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Storage {
    UniformConstant = 0,
    Input = 1,
    Uniform = 2,
    Output = 3,
    Function = 7,
}

#[derive(Clone, Copy)]
pub(super) enum BuiltIn {
    Position = 0,
    ClipDistance = 3,
    FragCoord = 15,
    FrontFacing = 17,
    FragDepth = 22,
    VertexIndex = 42,
}

pub(super) enum Decoration {
    Block,
    ArrayStride(u32),
    BuiltIn(BuiltIn),
    NoPerspective,
    Flat,
    Location(u32),
    Binding(u32),
    DescriptorSet(u32),
    NoContraction,
}

impl Decoration {
    fn words(&self) -> Vec<u32> {
        match *self {
            Self::Block => vec![2],
            Self::ArrayStride(bytes) => vec![6, bytes],
            Self::BuiltIn(built_in) => vec![11, built_in as u32],
            Self::NoPerspective => vec![13],
            Self::Flat => vec![14],
            Self::Location(n) => vec![30, n],
            Self::Binding(n) => vec![33, n],
            Self::DescriptorSet(n) => vec![34, n],
            Self::NoContraction => vec![42],
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Dimensions {
    Two = 1,
    Three = 2,
    Cube = 3,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Vertex = 0,
    Fragment = 4,
}

/// A module that is being written. Its function is open from the start.
pub(super) struct Module {
    host: Host,
    stage: Stage,
    last_id: Id,
    functions: Id,
    entry: Id,
    clip_distances: bool,
    replaces_depth: bool,
    decorations: Vec<u32>,
    /// Types, constants and variables outside of the function
    globals: Vec<u32>,
    /// Types and constants by their instruction without the result
    known: BTreeMap<Vec<u32>, Id>,
    /// Inputs and outputs
    interface: Vec<Id>,
    /// Variables of the function, which come first in it
    variables: Vec<u32>,
    code: Vec<u32>,
}

fn write(to: &mut Vec<u32>, op: u16, operands: &[u32]) {
    to.push((operands.len() as u32 + 1) << 16 | u32::from(op));
    to.extend(operands);
}

impl Module {
    pub fn new(stage: Stage, host: Host) -> Self {
        Self {
            stage,
            host,
            last_id: 2,
            functions: 1,
            entry: 2,
            clip_distances: false,
            replaces_depth: false,
            decorations: Vec::new(),
            globals: Vec::new(),
            known: BTreeMap::new(),
            interface: Vec::new(),
            variables: Vec::new(),
            code: Vec::new(),
        }
    }

    pub fn id(&mut self) -> Id {
        self.last_id += 1;
        self.last_id
    }

    /// Ends the function and puts everything in order.
    pub fn finish(mut self) -> Vec<u32> {
        let void = self.global(op::TYPE_VOID, None, &[]);
        let function = self.global(op::TYPE_FUNCTION, None, &[void]);
        let start = self.id();

        let mut words = vec![MAGIC, VERSION_1_0, 0, self.last_id + 1, 0];
        const SHADER: u32 = 1;
        const CLIP_DISTANCE: u32 = 32;
        write(&mut words, op::CAPABILITY, &[SHADER]);
        if self.clip_distances {
            write(&mut words, op::CAPABILITY, &[CLIP_DISTANCE]);
        }
        // SPV_KHR_float_controls
        const SIGNED_ZERO_INF_NAN_PRESERVE: u32 = 4466;
        if self.host.keeps_nan {
            let capability = [SIGNED_ZERO_INF_NAN_PRESERVE];
            write(&mut words, op::CAPABILITY, &capability);
            let extension = string("SPV_KHR_float_controls");
            write(&mut words, op::EXTENSION, &extension);
        }
        let mut import = vec![self.functions];
        import.extend(string("GLSL.std.450"));
        write(&mut words, op::EXT_INST_IMPORT, &import);
        // Logical addressing, memory model GLSL450
        write(&mut words, op::MEMORY_MODEL, &[0, 1]);
        let mut entry = vec![self.stage as u32, self.entry];
        entry.extend(string("main"));
        entry.extend(&self.interface);
        write(&mut words, op::ENTRY_POINT, &entry);
        if self.stage == Stage::Fragment {
            const ORIGIN_UPPER_LEFT: u32 = 7;
            write(
                &mut words,
                op::EXECUTION_MODE,
                &[self.entry, ORIGIN_UPPER_LEFT],
            );
        }
        if self.replaces_depth {
            const DEPTH_REPLACING: u32 = 12;
            write(
                &mut words,
                op::EXECUTION_MODE,
                &[self.entry, DEPTH_REPLACING],
            );
        }
        if self.host.keeps_nan {
            const SIGNED_ZERO_INF_NAN_PRESERVE: u32 = 4461;
            const BITS: u32 = 32;
            let mode = [self.entry, SIGNED_ZERO_INF_NAN_PRESERVE, BITS];
            write(&mut words, op::EXECUTION_MODE, &mode);
        }
        words.extend(&self.decorations);
        words.extend(&self.globals);
        write(&mut words, op::FUNCTION, &[void, self.entry, 0, function]);
        write(&mut words, op::LABEL, &[start]);
        words.extend(&self.variables);
        words.extend(&self.code);
        write(&mut words, op::RETURN, &[]);
        write(&mut words, op::FUNCTION_END, &[]);
        words
    }

    /// A type or constant, only once in the module, as SPIR-V demands of types
    fn global(&mut self, op: u16, of_type: Option<Id>, operands: &[u32]) -> Id {
        let mut key = vec![u32::from(op), of_type.unwrap_or(0)];
        key.extend(operands);
        if let Some(&id) = self.known.get(&key) {
            return id;
        }
        let id = self.id();
        let mut words: Vec<u32> = of_type.into_iter().collect();
        words.push(id);
        words.extend(operands);
        write(&mut self.globals, op, &words);
        self.known.insert(key, id);
        id
    }

    pub fn bool_type(&mut self) -> Id {
        self.global(op::TYPE_BOOL, None, &[])
    }

    pub fn int_type(&mut self) -> Id {
        self.global(op::TYPE_INT, None, &[32, 1])
    }

    pub fn float_type(&mut self) -> Id {
        self.global(op::TYPE_FLOAT, None, &[32])
    }

    pub fn vector_type(&mut self, components: u32) -> Id {
        let float = self.float_type();
        self.global(op::TYPE_VECTOR, None, &[float, components])
    }

    pub fn array_type(&mut self, element: Id, length: usize) -> Id {
        let length = self.int(length as i32);
        self.global(op::TYPE_ARRAY, None, &[element, length])
    }

    pub fn int(&mut self, value: i32) -> Id {
        let int = self.int_type();
        self.global(op::CONSTANT, Some(int), &[value as u32])
    }

    pub fn float(&mut self, value: f32) -> Id {
        let float = self.float_type();
        self.global(op::CONSTANT, Some(float), &[value.to_bits()])
    }

    pub fn bool(&mut self, value: bool) -> Id {
        let bool = self.bool_type();
        let op = if value {
            op::CONSTANT_TRUE
        } else {
            op::CONSTANT_FALSE
        };
        self.global(op, Some(bool), &[])
    }

    fn pointer_type(&mut self, storage: Storage, to: Id) -> Id {
        self.global(op::TYPE_POINTER, None, &[storage as u32, to])
    }

    pub fn decorate(&mut self, id: Id, decoration: &Decoration) {
        let mut words = vec![id];
        words.extend(decoration.words());
        write(&mut self.decorations, op::DECORATE, &words);
    }

    /// An input, output or resource
    pub fn variable(&mut self, storage: Storage, of_type: Id, decorations: &[Decoration]) -> Id {
        let pointer = self.pointer_type(storage, of_type);
        let id = self.id();
        write(
            &mut self.globals,
            op::VARIABLE,
            &[pointer, id, storage as u32],
        );
        if matches!(storage, Storage::Input | Storage::Output) {
            self.interface.push(id);
        }
        for decoration in decorations {
            self.decorate(id, decoration);
            match decoration {
                Decoration::BuiltIn(BuiltIn::ClipDistance) => self.clip_distances = true,
                Decoration::BuiltIn(BuiltIn::FragDepth) => self.replaces_depth = true,
                _ => {}
            }
        }
        id
    }

    /// A variable of the function that starts as zero
    pub fn local(&mut self, of_type: Id) -> Id {
        let zero = self.global(op::CONSTANT_NULL, Some(of_type), &[]);
        let pointer = self.pointer_type(Storage::Function, of_type);
        let id = self.id();
        let operands = [pointer, id, Storage::Function as u32, zero];
        write(&mut self.variables, op::VARIABLE, &operands);
        id
    }

    /// A uniform block with an array of vec4 as its only member
    pub fn uniform_block(&mut self, length: usize, binding: u32) -> Id {
        let vector = self.vector_type(4);
        let array = self.array_type(vector, length);
        self.decorate(array, &Decoration::ArrayStride(16));
        let block = self.global(op::TYPE_STRUCT, None, &[array]);
        self.decorate(block, &Decoration::Block);
        const OFFSET: u32 = 35;
        write(
            &mut self.decorations,
            op::MEMBER_DECORATE,
            &[block, 0, OFFSET, 0],
        );
        let place = [Decoration::DescriptorSet(0), Decoration::Binding(binding)];
        self.variable(Storage::Uniform, block, &place)
    }

    fn sampled_image_type(&mut self, dimensions: Dimensions) -> Id {
        let float = self.float_type();
        // No depth, no array, one sample, used with a sampler, any format
        let image = [float, dimensions as u32, 0, 0, 0, 1, 0];
        let image = self.global(op::TYPE_IMAGE, None, &image);
        self.global(op::TYPE_SAMPLED_IMAGE, None, &[image])
    }

    pub fn texture(&mut self, dimensions: Dimensions, binding: u32) -> Id {
        let of_type = self.sampled_image_type(dimensions);
        let place = [Decoration::DescriptorSet(0), Decoration::Binding(binding)];
        self.variable(Storage::UniformConstant, of_type, &place)
    }

    /// Writes an instruction with a result.
    fn result(&mut self, op: u16, of_type: Id, operands: &[u32]) -> Id {
        let id = self.id();
        let mut words = vec![of_type, id];
        words.extend(operands);
        write(&mut self.code, op, &words);
        id
    }

    pub fn op(&mut self, op: Op, operands: &[Id]) -> Id {
        let of_type = match op {
            Op::FloatToInt | Op::IntAdd | Op::ShiftRight | Op::BitOr | Op::BitAnd | Op::BitNot => {
                self.int_type()
            }
            Op::IntToFloat
            | Op::Negate
            | Op::Add
            | Op::Subtract
            | Op::Multiply
            | Op::Divide
            | Op::Bitcast => self.float_type(),
            Op::Or
            | Op::And
            | Op::Not
            | Op::UnsignedLess
            | Op::IntLess
            | Op::Equal
            | Op::NotEqual
            | Op::Less
            | Op::Greater
            | Op::LessOrEqual
            | Op::GreaterOrEqual
            | Op::UnorderedLess
            | Op::UnorderedGreaterOrEqual => self.bool_type(),
        };
        let id = self.result(op as u16, of_type, operands);
        if op.is_arithmetic() {
            self.decorate(id, &Decoration::NoContraction);
        }
        id
    }

    /// The bits of a float
    pub fn bits(&mut self, value: Id) -> Id {
        let int = self.int_type();
        self.result(Op::Bitcast as u16, int, &[value])
    }

    pub fn call(&mut self, function: Function, operands: &[Id]) -> Id {
        let float = self.float_type();
        let mut words = vec![self.functions, function as u32];
        words.extend(operands);
        self.result(op::EXT_INST, float, &words)
    }

    pub fn select(&mut self, condition: Id, yes: Id, no: Id) -> Id {
        let float = self.float_type();
        self.result(op::SELECT, float, &[condition, yes, no])
    }

    pub fn select_int(&mut self, condition: Id, yes: Id, no: Id) -> Id {
        let int = self.int_type();
        self.result(op::SELECT, int, &[condition, yes, no])
    }

    pub fn load(&mut self, of_type: Id, pointer: Id) -> Id {
        self.result(op::LOAD, of_type, &[pointer])
    }

    pub fn store(&mut self, pointer: Id, value: Id) {
        write(&mut self.code, op::STORE, &[pointer, value]);
    }

    /// Pointer to a float in a variable
    pub fn element(&mut self, storage: Storage, variable: Id, indices: &[Id]) -> Id {
        let float = self.float_type();
        let pointer = self.pointer_type(storage, float);
        let mut words = vec![variable];
        words.extend(indices);
        self.result(op::ACCESS_CHAIN, pointer, &words)
    }

    pub fn load_element(&mut self, storage: Storage, variable: Id, indices: &[Id]) -> Id {
        let pointer = self.element(storage, variable, indices);
        let float = self.float_type();
        self.load(float, pointer)
    }

    pub fn vector(&mut self, components: &[Id]) -> Id {
        let vector = self.vector_type(components.len() as u32);
        self.result(op::COMPOSITE_CONSTRUCT, vector, components)
    }

    /// The first `N` components of a vector of floats
    pub fn components<const N: usize>(&mut self, vector: Id) -> [Id; N] {
        let float = self.float_type();
        std::array::from_fn(|n| self.result(op::COMPOSITE_EXTRACT, float, &[vector, n as u32]))
    }

    pub fn sample(
        &mut self,
        texture: Id,
        dimensions: Dimensions,
        coordinate: Id,
        bias: Option<Id>,
    ) -> Id {
        let of_type = self.sampled_image_type(dimensions);
        let image = self.load(of_type, texture);
        let vector = self.vector_type(4);
        let mut operands = vec![image, coordinate];
        if let Some(bias) = bias {
            const BIAS: u32 = 1;
            operands.extend([BIAS, bias]);
        }
        self.result(op::IMAGE_SAMPLE_IMPLICIT_LOD, vector, &operands)
    }

    /// Drops the pixel if the condition holds.
    pub fn kill_if(&mut self, condition: Id) {
        let (kill, after) = (self.id(), self.id());
        write(&mut self.code, op::SELECTION_MERGE, &[after, 0]);
        let branch = [condition, kill, after];
        write(&mut self.code, op::BRANCH_CONDITIONAL, &branch);
        write(&mut self.code, op::LABEL, &[kill]);
        write(&mut self.code, op::KILL, &[]);
        write(&mut self.code, op::LABEL, &[after]);
    }

    /// Runs `body` while `condition` holds, and `next` after each time.
    pub fn repeat<T>(
        &mut self,
        context: &mut T,
        condition: impl FnOnce(&mut T, &mut Self) -> Id,
        body: impl FnOnce(&mut T, &mut Self),
        next: impl FnOnce(&mut T, &mut Self),
    ) {
        let [header, test, start, advance, after] = std::array::from_fn(|_| self.id());
        write(&mut self.code, op::BRANCH, &[header]);
        write(&mut self.code, op::LABEL, &[header]);
        write(&mut self.code, op::LOOP_MERGE, &[after, advance, 0]);
        write(&mut self.code, op::BRANCH, &[test]);
        write(&mut self.code, op::LABEL, &[test]);
        let condition = condition(context, self);
        let branch = [condition, start, after];
        write(&mut self.code, op::BRANCH_CONDITIONAL, &branch);
        write(&mut self.code, op::LABEL, &[start]);
        body(context, self);
        write(&mut self.code, op::BRANCH, &[advance]);
        write(&mut self.code, op::LABEL, &[advance]);
        next(context, self);
        write(&mut self.code, op::BRANCH, &[header]);
        write(&mut self.code, op::LABEL, &[after]);
    }

    // The same special cases as in `shader::precision`. Metal makes its own
    // minimum and maximum, which avoid NaN, of comparisons that are false for it.

    pub fn minimum(&mut self, a: Id, b: Id) -> Id {
        let take_b = self.op(Op::UnorderedGreaterOrEqual, &[a, b]);
        self.select(take_b, b, a)
    }

    pub fn maximum(&mut self, a: Id, b: Id) -> Id {
        let take_b = self.op(Op::UnorderedLess, &[a, b]);
        self.select(take_b, b, a)
    }

    pub fn fraction(&mut self, a: Id) -> Id {
        let floor = self.call(Function::Floor, &[a]);
        self.op(Op::Subtract, &[a, floor])
    }

    pub fn multiply_add(&mut self, a: Id, b: Id, c: Id) -> Id {
        let product = self.op(Op::Multiply, &[a, b]);
        self.op(Op::Add, &[product, c])
    }
}

/// Characters and a zero at the end, filled up to whole words
fn string(text: &str) -> Vec<u32> {
    let mut bytes = text.as_bytes().to_vec();
    bytes.push(0);
    bytes
        .chunks(4)
        .map(|chunk| {
            let mut word = [0; 4];
            word[..chunk.len()].copy_from_slice(chunk);
            u32::from_le_bytes(word)
        })
        .collect()
}
