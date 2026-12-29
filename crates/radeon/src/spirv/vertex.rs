use std::f32::consts::PI;

use super::module::{BuiltIn, Decoration, Function, Id, Module, Op, Stage, Storage};
use super::{
    CLIP_PLANES, Clamp, Host, PointSize, Position, VERTEX_BINDING, VERTEX_BLOCK,
    VERTEX_CLIP_PLANES, VERTEX_PIXEL, VERTEX_POINT, VERTEX_WINDOW_OFFSET, VERTEX_WINDOW_SCALE,
    VertexInterface,
};
use crate::shader::vertex::{
    ALTERNATE_TEMPORARIES, Address, CONSTANTS, Component, Destination, DestinationFile, INPUTS,
    Instruction, Loop, MathOpcode, MathOperation, OUTPUTS, ScalarSource, SourceFile,
    SourceRegister, Step, TEMPORARIES, VectorOpcode, VectorOperation, VectorSource, VertexProgram,
};
use crate::shader::{ADDRESSES, SMALLEST_SINE};

/// Translates a vertex program. Compare with `shader::vertex_interpret`.
pub fn vertex(program: &VertexProgram, interface: &VertexInterface, host: Host) -> Vec<u32> {
    let mut m = Module::new(Stage::Vertex, host);
    let block = m.uniform_block(VERTEX_BLOCK, VERTEX_BINDING);
    let mut file = |length| {
        let vector = m.vector_type(4);
        // One more for writes outside of the file
        let array = m.array_type(vector, length + 1);
        m.local(array)
    };
    let mut vertex = Vertex {
        block,
        temporaries: file(TEMPORARIES),
        alternates: file(ALTERNATE_TEMPORARIES),
        inputs: file(INPUTS),
        outputs: file(OUTPUTS),
        address: {
            let vector = m.vector_type(4);
            m.local(vector)
        },
        loop_index: None,
    };
    vertex.read_inputs(&mut m, interface.inputs);
    vertex.steps(&mut m, &program.steps);
    vertex.write_outputs(&mut m, interface);
    m.finish()
}

/// Variables of the module
struct Vertex {
    block: Id,
    temporaries: Id,
    alternates: Id,
    inputs: Id,
    outputs: Id,
    /// Whole numbers, but as floats: the range is small, and like this all
    /// registers work alike.
    address: Id,
    /// Of the innermost loop
    loop_index: Option<Id>,
}

/// The number of a register, or nothing if it is outside of its file for sure
enum Index {
    Known(Id),
    /// Needs a check
    Calculated(Id),
    Outside,
}

impl Vertex {
    fn read_inputs(&self, m: &mut Module, inputs: u32) {
        let vector = m.vector_type(4);
        for n in (0..INPUTS).filter(|n| inputs >> n & 1 != 0) {
            let location = Decoration::Location(n as u32);
            let variable = m.variable(Storage::Input, vector, &[location]);
            let value = m.load(vector, variable);
            let register = m.int(n as i32);
            for (c, value) in m.components::<4>(value).into_iter().enumerate() {
                let component = m.int(c as i32);
                let pointer = m.element(Storage::Function, self.inputs, &[register, component]);
                m.store(pointer, value);
            }
        }
    }

    fn steps(&mut self, m: &mut Module, steps: &[Step]) {
        for step in steps {
            match step {
                Step::Execute(Instruction::Vector(operation)) => {
                    let result = self.vector(m, operation);
                    self.write(m, &operation.destination, result);
                }
                Step::Execute(Instruction::Math(operation)) => {
                    let result = self.math(m, operation);
                    self.write(m, &operation.destination, result);
                }
                Step::Execute(Instruction::Dual(vector, math)) => {
                    let results = (self.vector(m, vector), self.math(m, math));
                    self.write(m, &vector.destination, results.0);
                    self.write(m, &math.destination, results.1);
                }
                Step::Loop(l) => self.repeat(m, l),
            }
        }
    }

    fn repeat(&mut self, m: &mut Module, l: &Loop) {
        let int = m.int_type();
        let (counter, index) = (m.local(int), m.local(int));
        let (zero, initial) = (m.int(0), m.int(l.initial.into()));
        m.store(counter, zero);
        m.store(index, initial);
        let outer = self.loop_index.replace(index);
        m.repeat(
            self,
            |_, m| {
                let (done, count) = (m.load(int, counter), m.int(l.count.into()));
                m.op(Op::IntLess, &[done, count])
            },
            |vertex, m| vertex.steps(m, &l.body),
            |_, m| {
                let (done, one) = (m.load(int, counter), m.int(1));
                let done = m.op(Op::IntAdd, &[done, one]);
                m.store(counter, done);
                let (current, step) = (m.load(int, index), m.int(l.step.into()));
                let next = m.op(Op::IntAdd, &[current, step]);
                let (lowest, highest) = (m.int(ADDRESSES.0), m.int(ADDRESSES.1));
                let low = m.op(Op::IntLess, &[next, lowest]);
                let next = m.select_int(low, lowest, next);
                let high = m.op(Op::IntLess, &[highest, next]);
                let next = m.select_int(high, highest, next);
                m.store(index, next);
            },
        );
        self.loop_index = outer;
    }

    fn index(&self, m: &mut Module, index: u8, address: Address, length: usize) -> Index {
        let base = m.int(index.into());
        let offset = match address {
            Address::Register(component) => {
                let component = m.int(i32::from(component & 3));
                let value = m.load_element(Storage::Function, self.address, &[component]);
                m.op(Op::FloatToInt, &[value])
            }
            Address::LoopIndex if self.loop_index.is_some() => {
                let int = m.int_type();
                m.load(int, self.loop_index.unwrap_or_default())
            }
            _ if usize::from(index) < length => return Index::Known(base),
            _ => return Index::Outside,
        };
        Index::Calculated(m.op(Op::IntAdd, &[base, offset]))
    }

    /// Reads those components of a register that `wanted` names.
    fn read(&self, m: &mut Module, register: &SourceRegister, wanted: [bool; 4]) -> [Id; 4] {
        let zero = m.float(0.0);
        if wanted == [false; 4] {
            return [zero; 4];
        }
        let (storage, variable, length) = match register.file {
            SourceFile::Temporary => (Storage::Function, self.temporaries, TEMPORARIES),
            SourceFile::Input => (Storage::Function, self.inputs, INPUTS),
            SourceFile::Constant => (Storage::Uniform, self.block, CONSTANTS),
            SourceFile::AlternateTemporary => {
                (Storage::Function, self.alternates, ALTERNATE_TEMPORARIES)
            }
        };
        let (index, inside) = match self.index(m, register.index, register.address, length) {
            Index::Known(index) => (index, None),
            Index::Calculated(index) => {
                let (length, first) = (m.int(length as i32), m.int(0));
                let inside = m.op(Op::UnsignedLess, &[index, length]);
                (m.select_int(inside, index, first), Some(inside))
            }
            Index::Outside => return [zero; 4],
        };
        std::array::from_fn(|n| {
            if !wanted[n] {
                return zero;
            }
            let (member, component) = (m.int(0), m.int(n as i32));
            let indices = [member, index, component];
            // Only the uniform block is a structure.
            let skipped = usize::from(storage != Storage::Uniform);
            let value = m.load_element(storage, variable, &indices[skipped..]);
            match inside {
                Some(inside) => m.select(inside, value, zero),
                None => value,
            }
        })
    }

    fn write(&self, m: &mut Module, destination: &Destination, mut result: [Id; 4]) {
        let (file, length) = match destination.file {
            DestinationFile::Temporary => (self.temporaries, TEMPORARIES),
            DestinationFile::Output => (self.outputs, OUTPUTS),
            DestinationFile::OutputReplicateX => {
                result = [result[0]; 4];
                (self.outputs, OUTPUTS)
            }
            DestinationFile::AlternateTemporary => (self.alternates, ALTERNATE_TEMPORARIES),
            DestinationFile::Input => (self.inputs, INPUTS),
            DestinationFile::Address => return self.write_address(m, destination.mask, result),
        };
        let index = match self.index(m, destination.index, destination.address, length) {
            Index::Known(index) => index,
            Index::Calculated(index) => {
                let length = m.int(length as i32);
                let inside = m.op(Op::UnsignedLess, &[index, length]);
                m.select_int(inside, index, length)
            }
            Index::Outside => return,
        };
        for n in (0..4).filter(|&n| destination.mask[n]) {
            let component = m.int(n as i32);
            let pointer = m.element(Storage::Function, file, &[index, component]);
            m.store(pointer, result[n]);
        }
    }

    fn write_address(&self, m: &mut Module, mask: [bool; 4], result: [Id; 4]) {
        for n in (0..4).filter(|&n| mask[n]) {
            // NaN becomes zero, and the range keeps the conversion defined.
            let zero = m.float(0.0);
            let is_number = m.op(Op::Equal, &[result[n], result[n]]);
            let value = m.select(is_number, result[n], zero);
            let (lowest, highest) = (m.float(ADDRESSES.0 as f32), m.float(ADDRESSES.1 as f32));
            let value = m.maximum(value, lowest);
            let value = m.minimum(value, highest);
            let value = m.op(Op::FloatToInt, &[value]);
            let value = m.op(Op::IntToFloat, &[value]);
            let component = m.int(n as i32);
            let pointer = m.element(Storage::Function, self.address, &[component]);
            m.store(pointer, value);
        }
    }

    fn vector_source(&self, m: &mut Module, source: &VectorSource) -> [Id; 4] {
        let wanted = [Component::X, Component::Y, Component::Z, Component::W]
            .map(|component| source.components.contains(&component));
        let value = self.read(m, &source.register, wanted);
        std::array::from_fn(|n| {
            let component = select(m, value, source.components[n]);
            if source.negate[n] {
                m.op(Op::Negate, &[component])
            } else {
                component
            }
        })
    }

    fn scalar_source(&self, m: &mut Module, source: &ScalarSource) -> Id {
        let wanted = [Component::X, Component::Y, Component::Z, Component::W]
            .map(|component| source.component == component);
        let value = self.read(m, &source.register, wanted);
        let value = select(m, value, source.component);
        if source.negate {
            m.op(Op::Negate, &[value])
        } else {
            value
        }
    }

    fn vector(&self, m: &mut Module, operation: &VectorOperation) -> [Id; 4] {
        let [a, b, c] = operation
            .sources
            .each_ref()
            .map(|source| self.vector_source(m, source));
        let (zero, one) = (m.float(0.0), m.float(1.0));
        match operation.opcode {
            VectorOpcode::DotProduct => [dot(m, a, b); 4],
            VectorOpcode::DistanceVector => [one, m.op(Op::Multiply, &[a[1], b[1]]), a[2], b[3]],
            VectorOpcode::MultiplyClamp => {
                let product = m.op(Op::Multiply, &[a[0], b[0]]);
                let product = m.maximum(c[0], product);
                let limited = m.op(Op::Multiply, &[a[3], b[3]]);
                let above = m.op(Op::Less, &[c[3], limited]);
                [m.select(above, c[3], product); 4]
            }
            opcode => std::array::from_fn(|n| {
                let (a, b, c) = (a[n], b[n], c[n]);
                match opcode {
                    VectorOpcode::Multiply => m.op(Op::Multiply, &[a, b]),
                    VectorOpcode::Add => m.op(Op::Add, &[a, b]),
                    VectorOpcode::Fraction => m.fraction(a),
                    VectorOpcode::Maximum => m.maximum(a, b),
                    VectorOpcode::Minimum => m.minimum(a, b),
                    VectorOpcode::SetGreaterOrEqual => {
                        let holds = m.op(Op::GreaterOrEqual, &[a, b]);
                        m.select(holds, one, zero)
                    }
                    VectorOpcode::SetLess => {
                        let holds = m.op(Op::Less, &[a, b]);
                        m.select(holds, one, zero)
                    }
                    VectorOpcode::MultiplyTwiceAdd => {
                        let two = m.float(2.0);
                        let product = m.op(Op::Multiply, &[a, b]);
                        m.multiply_add(two, product, c)
                    }
                    VectorOpcode::Floor => m.call(Function::Floor, &[a]),
                    VectorOpcode::Round => {
                        let half = m.float(0.5);
                        let sum = m.op(Op::Add, &[a, half]);
                        m.call(Function::Floor, &[sum])
                    }
                    _ => m.multiply_add(a, b, c),
                }
            }),
        }
    }

    fn math(&self, m: &mut Module, operation: &MathOperation) -> [Id; 4] {
        let [a, b, c] = operation
            .sources
            .each_ref()
            .map(|source| self.scalar_source(m, source));
        let (zero, one) = (m.float(0.0), m.float(1.0));
        let result = match operation.opcode {
            MathOpcode::Exp2Parts => {
                let whole = m.call(Function::Floor, &[a]);
                let whole = m.call(Function::Exp2, &[whole]);
                let (rest, most) = (m.fraction(a), m.float(128.0));
                let large = m.op(Op::Greater, &[a, most]);
                let rest = m.select(large, zero, rest);
                return [whole, rest, m.call(Function::Exp2, &[a]), one];
            }
            MathOpcode::Log2Parts => return log2_parts(m, a),
            MathOpcode::ExpE => m.call(Function::Exp, &[c]),
            MathOpcode::LightCoefficients => {
                let (lowest, highest) = (m.float(-128.0), m.float(128.0));
                let exponent = m.maximum(c, lowest);
                let exponent = m.minimum(exponent, highest);
                let base = m.maximum(a, zero);
                let specular = power(m, base, exponent);
                let lit = m.op(Op::Greater, &[b, zero]);
                let specular = m.select(lit, specular, zero);
                return [one, m.maximum(b, zero), specular, one];
            }
            MathOpcode::Power => power(m, a, c),
            MathOpcode::Reciprocal | MathOpcode::ReciprocalOrZero => {
                let result = m.op(Op::Divide, &[one, a]);
                unless_zero(m, a, result, of_zero(operation.opcode))
            }
            MathOpcode::ReciprocalRoot | MathOpcode::ReciprocalRootOrZero => {
                let positive = m.call(Function::Absolute, &[a]);
                let result = m.call(Function::ReciprocalRoot, &[positive]);
                unless_zero(m, a, result, of_zero(operation.opcode))
            }
            MathOpcode::Multiply => m.op(Op::Multiply, &[a, b]),
            MathOpcode::Exp2 => m.call(Function::Exp2, &[a]),
            MathOpcode::Log2 => log2(m, a),
            MathOpcode::PowerClampB => {
                let result = power(m, a, c);
                let below = m.op(Op::Less, &[a, b]);
                m.select(below, zero, result)
            }
            MathOpcode::PowerClampB1 | MathOpcode::PowerClamp01 => {
                let result = power(m, a, c);
                let above = m.op(Op::Greater, &[a, one]);
                let result = m.select(above, one, result);
                let below = if operation.opcode == MathOpcode::PowerClamp01 {
                    m.op(Op::LessOrEqual, &[a, zero])
                } else {
                    m.op(Op::Less, &[a, b])
                };
                m.select(below, zero, result)
            }
            MathOpcode::Sine => {
                let result = m.call(Function::Sine, &[a]);
                trigonometric(m, a, result, a, 0.0)
            }
            MathOpcode::Cosine => {
                let result = m.call(Function::Cosine, &[a]);
                trigonometric(m, a, result, one, -1.0)
            }
        };
        [result; 4]
    }

    fn output(&self, m: &mut Module, n: u8) -> [Id; 4] {
        let index = m.int(i32::from(n) % OUTPUTS as i32);
        std::array::from_fn(|c| {
            let component = m.int(c as i32);
            m.load_element(Storage::Function, self.outputs, &[index, component])
        })
    }

    fn uniform(&self, m: &mut Module, index: usize) -> [Id; 4] {
        std::array::from_fn(|component| {
            let indices = [0, index, component].map(|n| m.int(n as i32));
            m.load_element(Storage::Uniform, self.block, &indices)
        })
    }

    fn write_outputs(&self, m: &mut Module, interface: &VertexInterface) {
        let float = m.float_type();
        let vector = m.vector_type(4);
        let original = self.output(m, 0);
        let mut position = self.position(m, interface.position, original);
        if interface.point_size != PointSize::None {
            let location = interface.varyings.len() as u32;
            self.point(m, interface.point_size, location, &mut position);
        }
        let built_in = Decoration::BuiltIn(BuiltIn::Position);
        let variable = m.variable(Storage::Output, vector, &[built_in]);
        let position = m.vector(&position);
        m.store(variable, position);

        let planes: Vec<usize> = (0..CLIP_PLANES)
            .filter(|n| interface.clip_planes >> n & 1 != 0)
            .collect();
        if !planes.is_empty() {
            let array = m.array_type(float, planes.len());
            let built_in = Decoration::BuiltIn(BuiltIn::ClipDistance);
            let distances = m.variable(Storage::Output, array, &[built_in]);
            for (n, plane) in planes.into_iter().enumerate() {
                let plane = self.uniform(m, VERTEX_CLIP_PLANES + plane);
                let distance = dot(m, original, plane);
                let n = m.int(n as i32);
                let pointer = m.element(Storage::Output, distances, &[n]);
                m.store(pointer, distance);
            }
        }

        for (n, varying) in interface.varyings.iter().enumerate() {
            let [r, g, b, a] = self.output(m, varying.output);
            let [r, g, b] = [r, g, b].map(|value| clamp(m, value, varying.color));
            let a = clamp(m, a, varying.alpha);
            let value = m.vector(&[r, g, b, a]);
            let location = Decoration::Location(n as u32);
            let variable = m.variable(Storage::Output, vector, &[location]);
            m.store(variable, value);
        }
    }

    /// Moves the vertex to a corner of its point, and writes where that is from
    /// 0 to 1.
    fn point(&self, m: &mut Module, size: PointSize, location: u32, position: &mut [Id; 4]) {
        let [height, smallest, largest, width] = self.uniform(m, VERTEX_POINT);
        let size = if let PointSize::Output(n) = size {
            let [size, ..] = self.output(m, n);
            let size = m.maximum(size, smallest);
            [m.minimum(size, largest); 2]
        } else {
            [width, height]
        };

        let int = m.int_type();
        let built_in = Decoration::BuiltIn(BuiltIn::VertexIndex);
        let index = m.variable(Storage::Input, int, &[built_in]);
        let index = m.load(int, index);
        let one = m.int(1);
        let next = m.op(Op::IntAdd, &[index, one]);
        // Bit 1 is set for corners 2 and 3, and one later for 1 and 2.
        let [right, up] = [next, index].map(|value| {
            let bit = m.op(Op::ShiftRight, &[value, one]);
            let bit = m.op(Op::BitAnd, &[bit, one]);
            m.op(Op::IntToFloat, &[bit])
        });

        let half = m.float(0.5);
        let pixel = self.uniform(m, VERTEX_PIXEL);
        // Lines count from above.
        let sides = [(right, half), (half, up)].map(|(a, b)| m.op(Op::Subtract, &[a, b]));
        for (n, side) in sides.into_iter().enumerate() {
            let pixels = m.op(Op::Multiply, &[side, size[n]]);
            let distance = m.op(Op::Multiply, &[pixels, pixel[n]]);
            position[n] = m.multiply_add(distance, position[3], position[n]);
        }

        let zero = m.float(0.0);
        let place = m.vector(&[right, up, zero, zero]);
        let vector = m.vector_type(4);
        let variable = m.variable(Storage::Output, vector, &[Decoration::Location(location)]);
        m.store(variable, place);
    }

    fn position(&self, m: &mut Module, kind: Position, [x, y, z, w]: [Id; 4]) -> [Id; 4] {
        match kind {
            Position::Clip => [x, y, z, w],
            Position::ClipSymmetric => {
                let half = m.float(0.5);
                let sum = m.op(Op::Add, &[z, w]);
                [x, y, m.op(Op::Multiply, &[sum, half]), w]
            }
            Position::Window {
                reciprocal_w,
                divided,
            } => {
                let one = m.float(1.0);
                let w = if reciprocal_w {
                    let result = m.op(Op::Divide, &[one, w]);
                    // Guess: without a usable w, there is no perspective.
                    unless_zero(m, w, result, 1.0)
                } else {
                    w
                };
                let scale = self.uniform(m, VERTEX_WINDOW_SCALE);
                let offset = self.uniform(m, VERTEX_WINDOW_OFFSET);
                let position = [x, y, z];
                let [x, y, z] = [0, 1, 2].map(|n| {
                    if divided {
                        let value = m.multiply_add(position[n], scale[n], offset[n]);
                        m.op(Op::Multiply, &[value, w])
                    } else {
                        let offset = m.op(Op::Multiply, &[offset[n], w]);
                        m.multiply_add(position[n], scale[n], offset)
                    }
                });
                [x, y, z, w]
            }
        }
    }
}

fn select(m: &mut Module, value: [Id; 4], component: Component) -> Id {
    match component {
        Component::X => value[0],
        Component::Y => value[1],
        Component::Z => value[2],
        Component::W => value[3],
        Component::Zero => m.float(0.0),
        Component::One => m.float(1.0),
    }
}

fn dot(m: &mut Module, a: [Id; 4], b: [Id; 4]) -> Id {
    let products: [Id; 4] = std::array::from_fn(|n| m.op(Op::Multiply, &[a[n], b[n]]));
    let sum = m.op(Op::Add, &[products[0], products[1]]);
    let sum = m.op(Op::Add, &[sum, products[2]]);
    m.op(Op::Add, &[sum, products[3]])
}

fn clamp(m: &mut Module, value: Id, range: Clamp) -> Id {
    let (lowest, highest) = match range {
        Clamp::None => return value,
        Clamp::One => (0.0, 1.0),
        Clamp::Eight => (-7.9999, 7.9999),
    };
    let (lowest, highest) = (m.float(lowest), m.float(highest));
    let value = m.maximum(value, lowest);
    m.minimum(value, highest)
}

fn of_zero(opcode: MathOpcode) -> f32 {
    match opcode {
        MathOpcode::Reciprocal | MathOpcode::ReciprocalRoot => f32::MAX,
        _ => 0.0,
    }
}

fn unless_zero(m: &mut Module, operand: Id, result: Id, of_zero: f32) -> Id {
    let (zero, of_zero) = (m.float(0.0), m.float(of_zero));
    let is_zero = m.op(Op::Equal, &[operand, zero]);
    m.select(is_zero, of_zero, result)
}

fn log2(m: &mut Module, a: Id) -> Id {
    let positive = m.call(Function::Absolute, &[a]);
    let result = m.call(Function::Log2, &[positive]);
    unless_zero(m, a, result, f32::MIN)
}

fn log2_parts(m: &mut Module, a: Id) -> [Id; 4] {
    let bits = m.bits(a);
    let (shift, mask, bias) = (m.int(23), m.int(0xff), m.int(-127));
    let exponent = m.op(Op::ShiftRight, &[bits, shift]);
    let exponent = m.op(Op::BitAnd, &[exponent, mask]);
    let exponent = m.op(Op::IntAdd, &[exponent, bias]);
    let exponent = m.op(Op::IntToFloat, &[exponent]);
    let (mask, one) = (m.int(0x007f_ffff), m.int(0x3f80_0000));
    let mantissa = m.op(Op::BitAnd, &[bits, mask]);
    let mantissa = m.op(Op::BitOr, &[mantissa, one]);
    let mantissa = m.op(Op::Bitcast, &[mantissa]);
    [
        unless_zero(m, a, exponent, f32::MIN),
        unless_zero(m, a, mantissa, 1.0),
        log2(m, a),
        m.float(1.0),
    ]
}

/// The host's power is not defined for bases that are not positive.
fn power(m: &mut Module, base: Id, exponent: Id) -> Id {
    let (zero, one, infinity) = (m.float(0.0), m.float(1.0), m.float(f32::INFINITY));
    let positive = m.call(Function::Absolute, &[base]);
    let result = m.call(Function::Power, &[positive, exponent]);
    let falling = m.op(Op::Less, &[exponent, zero]);
    let of_zero = m.select(falling, infinity, zero);
    let is_zero = m.op(Op::Equal, &[base, zero]);
    let result = m.select(is_zero, of_zero, result);
    let no_exponent = m.op(Op::Equal, &[exponent, zero]);
    let base_one = m.op(Op::Equal, &[positive, one]);
    let is_one = m.op(Op::Or, &[no_exponent, base_one]);
    let result = m.select(is_one, one, result);
    let negated = m.op(Op::Negate, &[result]);
    let negative = m.op(Op::Less, &[base, zero]);
    m.select(negative, negated, result)
}

/// Limits a sine or cosine like `not_too_small` in the interpreter. `argument`
/// is zero where the result may be zero, `outside` the result from pi on.
fn trigonometric(m: &mut Module, angle: Id, result: Id, argument: Id, outside: f32) -> Id {
    let (zero, pi, outside) = (m.float(0.0), m.float(PI), m.float(outside));
    let (least, most) = (m.float(SMALLEST_SINE), m.float(-SMALLEST_SINE));
    let size = m.call(Function::Absolute, &[result]);
    let is_small = m.op(Op::Less, &[size, least]);
    let not_zero = m.op(Op::NotEqual, &[argument, zero]);
    let is_small = m.op(Op::And, &[is_small, not_zero]);
    let negative = m.op(Op::Less, &[result, zero]);
    let limit = m.select(negative, most, least);
    let result = m.select(is_small, limit, result);
    let size = m.call(Function::Absolute, &[angle]);
    let inside = m.op(Op::Less, &[size, pi]);
    m.select(inside, result, outside)
}
