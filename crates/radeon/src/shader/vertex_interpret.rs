//! Reference interpreter for vertex programs. The operations follow the R5xx
//! guide, 7.5.7 and 7.5.8; [`precision`](super::precision) says how exactly
//! they calculate.

use std::f32::consts::PI;

use super::precision::{flush, fraction, maximum, minimum};
use super::vertex::{
    ALTERNATE_TEMPORARIES, Address, Component, Destination, DestinationFile, INPUTS, Instruction,
    MathOpcode, MathOperation, OUTPUTS, ScalarSource, SourceFile, SourceRegister, Step,
    TEMPORARIES, VectorOpcode, VectorOperation, VectorSource, VertexProgram,
};

type Vector = [f32; 4];

/// The smallest result of sine and cosine other than zero (7.5.8)
pub(crate) const SMALLEST_SINE: f32 = f32::from_bits(0x3380_0000);
/// Range of the address registers and the loop index
pub(crate) const ADDRESSES: (i32, i32) = (-256, 255);

impl VertexProgram {
    /// Calculates the outputs of one vertex.
    ///
    /// `constants` are those that the program may use, from the first to the
    /// highest address allowed by `VAP_PVS_CONST_CNTL`. Reads beyond them give
    /// zero. Guess: so do reads beyond the other kinds of registers, which on
    /// the card belong to other vertices, and writes there are lost. Registers
    /// that were never written also hold zero.
    pub fn run(&self, inputs: &[Vector; INPUTS], constants: &[Vector]) -> [Vector; OUTPUTS] {
        let mut vertex = Vertex {
            constants,
            inputs: *inputs,
            temporaries: [[0.0; 4]; TEMPORARIES],
            alternates: [[0.0; 4]; ALTERNATE_TEMPORARIES],
            outputs: [[0.0; 4]; OUTPUTS],
            address: [0; 4],
            loop_index: 0,
        };
        vertex.run(&self.steps);
        vertex.outputs
    }
}

struct Vertex<'a> {
    constants: &'a [Vector],
    inputs: [Vector; INPUTS],
    temporaries: [Vector; TEMPORARIES],
    alternates: [Vector; ALTERNATE_TEMPORARIES],
    outputs: [Vector; OUTPUTS],
    address: [i32; 4],
    /// Of the innermost loop; zero outside of loops
    loop_index: i32,
}

impl Vertex<'_> {
    fn run(&mut self, steps: &[Step]) {
        for step in steps {
            match step {
                Step::Execute(Instruction::Vector(operation)) => {
                    let result = self.vector(operation);
                    self.write(&operation.destination, result);
                }
                Step::Execute(Instruction::Math(operation)) => {
                    let result = self.math(operation);
                    self.write(&operation.destination, result);
                }
                Step::Execute(Instruction::Dual(vector, math)) => {
                    let results = (self.vector(vector), self.math(math));
                    self.write(&vector.destination, results.0);
                    self.write(&math.destination, results.1);
                }
                Step::Loop(l) => {
                    let outer = self.loop_index;
                    self.loop_index = i32::from(l.initial);
                    for _ in 0..l.count {
                        self.run(&l.body);
                        let next = self.loop_index + i32::from(l.step);
                        self.loop_index = next.clamp(ADDRESSES.0, ADDRESSES.1);
                    }
                    self.loop_index = outer;
                }
            }
        }
    }

    /// Returns nothing for a negative address.
    fn index(&self, index: u8, address: Address) -> Option<usize> {
        let offset = match address {
            Address::Absolute => 0,
            Address::Register(component) => self.address[usize::from(component & 3)],
            Address::LoopIndex => self.loop_index,
        };
        usize::try_from(i32::from(index) + offset).ok()
    }

    fn read(&self, register: &SourceRegister) -> Vector {
        let file: &[Vector] = match register.file {
            SourceFile::Temporary => &self.temporaries,
            SourceFile::Input => &self.inputs,
            SourceFile::Constant => self.constants,
            SourceFile::AlternateTemporary => &self.alternates,
        };
        let value = self
            .index(register.index, register.address)
            .and_then(|n| file.get(n));
        value.copied().unwrap_or_default()
    }

    fn write(&mut self, destination: &Destination, mut result: Vector) {
        if destination.file == DestinationFile::Address {
            for (n, value) in result.into_iter().enumerate() {
                if destination.mask[n] {
                    // The conversion saturates and turns NaN into zero.
                    self.address[n] = (value as i32).clamp(ADDRESSES.0, ADDRESSES.1);
                }
            }
            return;
        }
        let Some(index) = self.index(destination.index, destination.address) else {
            return;
        };
        let file: &mut [Vector] = match destination.file {
            DestinationFile::Temporary => &mut self.temporaries,
            DestinationFile::Output => &mut self.outputs,
            DestinationFile::OutputReplicateX => {
                result = [result[0]; 4];
                &mut self.outputs
            }
            DestinationFile::AlternateTemporary => &mut self.alternates,
            DestinationFile::Input => &mut self.inputs,
            DestinationFile::Address => return,
        };
        let Some(register) = file.get_mut(index) else {
            return;
        };
        for (n, value) in result.into_iter().enumerate() {
            if destination.mask[n] {
                register[n] = flush(value);
            }
        }
    }

    fn vector_source(&self, source: &VectorSource) -> Vector {
        let value = self.read(&source.register);
        let mut result = [0.0; 4];
        for n in 0..4 {
            let component = select(&value, source.components[n]);
            result[n] = if source.negate[n] {
                -component
            } else {
                component
            };
        }
        result
    }

    fn scalar_source(&self, source: &ScalarSource) -> f32 {
        let value = select(&self.read(&source.register), source.component);
        if source.negate { -value } else { value }
    }

    fn vector(&self, operation: &VectorOperation) -> Vector {
        let [a, b, c] = operation.sources.each_ref().map(|s| self.vector_source(s));
        let each = |f: fn(f32, f32, f32) -> f32| [0, 1, 2, 3].map(|n| f(a[n], b[n], c[n]));
        let truth = |value| if value { 1.0 } else { 0.0 };
        match operation.opcode {
            VectorOpcode::DotProduct => [a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3]; 4],
            VectorOpcode::Multiply => each(|a, b, _| a * b),
            VectorOpcode::Add => each(|a, b, _| a + b),
            VectorOpcode::MultiplyAdd => each(|a, b, c| a * b + c),
            VectorOpcode::DistanceVector => [1.0, a[1] * b[1], a[2], b[3]],
            VectorOpcode::Fraction => each(|a, _, _| fraction(a)),
            VectorOpcode::Maximum => each(|a, b, _| maximum(a, b)),
            VectorOpcode::Minimum => each(|a, b, _| minimum(a, b)),
            VectorOpcode::SetGreaterOrEqual => [0, 1, 2, 3].map(|n| truth(a[n] >= b[n])),
            VectorOpcode::SetLess => [0, 1, 2, 3].map(|n| truth(a[n] < b[n])),
            VectorOpcode::MultiplyTwiceAdd => each(|a, b, c| 2.0 * (a * b) + c),
            VectorOpcode::MultiplyClamp => {
                let product = a[0] * b[0];
                [if c[3] < a[3] * b[3] {
                    c[3]
                } else if c[0] >= product {
                    c[0]
                } else {
                    product
                }; 4]
            }
            VectorOpcode::Floor => each(|a, _, _| a.floor()),
            VectorOpcode::Round => each(|a, _, _| (a + 0.5).floor()),
        }
    }

    fn math(&self, operation: &MathOperation) -> Vector {
        let [a, b, c] = operation.sources.each_ref().map(|s| self.scalar_source(s));
        let reciprocal = |of: f32, of_zero| if a == 0.0 { of_zero } else { 1.0 / of };
        let result = match operation.opcode {
            MathOpcode::Exp2Parts => {
                let rest = if a > 128.0 { 0.0 } else { fraction(a) };
                return [a.floor().exp2(), rest, a.exp2(), 1.0];
            }
            MathOpcode::Log2Parts => {
                if a == 0.0 {
                    return [f32::MIN, 1.0, f32::MIN, 1.0];
                }
                let bits = a.to_bits();
                let exponent = (bits >> 23 & 0xff) as i32 - 127;
                let mantissa = f32::from_bits(bits & 0x007f_ffff | 0x3f80_0000);
                return [exponent as f32, mantissa, a.abs().log2(), 1.0];
            }
            MathOpcode::ExpE => c.exp(),
            MathOpcode::LightCoefficients => {
                let specular = if b > 0.0 {
                    power(maximum(a, 0.0), minimum(maximum(c, -128.0), 128.0))
                } else {
                    0.0
                };
                return [1.0, maximum(b, 0.0), specular, 1.0];
            }
            MathOpcode::Power => power(a, c),
            MathOpcode::Reciprocal => reciprocal(a, f32::MAX),
            MathOpcode::ReciprocalOrZero => reciprocal(a, 0.0),
            MathOpcode::ReciprocalRoot => reciprocal(a.abs().sqrt(), f32::MAX),
            MathOpcode::ReciprocalRootOrZero => reciprocal(a.abs().sqrt(), 0.0),
            MathOpcode::Multiply => a * b,
            MathOpcode::Exp2 => a.exp2(),
            MathOpcode::Log2 if a == 0.0 => f32::MIN,
            MathOpcode::Log2 => a.abs().log2(),
            MathOpcode::PowerClampB if a < b => 0.0,
            MathOpcode::PowerClampB => power(a, c),
            MathOpcode::PowerClampB1 if a < b => 0.0,
            MathOpcode::PowerClampB1 if a > 1.0 => 1.0,
            MathOpcode::PowerClampB1 => power(a, c),
            MathOpcode::PowerClamp01 if a <= 0.0 => 0.0,
            MathOpcode::PowerClamp01 if a > 1.0 => 1.0,
            MathOpcode::PowerClamp01 => power(a, c),
            // Beyond pi, and for NaN, these are the values at pi.
            MathOpcode::Sine if a.abs() < PI => not_too_small(a, a.sin()),
            MathOpcode::Sine => 0.0,
            MathOpcode::Cosine if a.abs() < PI => not_too_small(1.0, a.cos()),
            MathOpcode::Cosine => -1.0,
        };
        [result; 4]
    }
}

/// Operands with denormalized numbers count as zero.
fn select(value: &Vector, component: Component) -> f32 {
    match component {
        Component::X => flush(value[0]),
        Component::Y => flush(value[1]),
        Component::Z => flush(value[2]),
        Component::W => flush(value[3]),
        Component::Zero => 0.0,
        Component::One => 1.0,
    }
}

/// `ME_POWER_FUNC_FF`: negative bases give negative results.
fn power(base: f32, exponent: f32) -> f32 {
    let result = base.abs().powf(exponent);
    if base < 0.0 { -result } else { result }
}

fn not_too_small(argument: f32, result: f32) -> f32 {
    if argument != 0.0 && result.abs() < SMALLEST_SINE {
        SMALLEST_SINE.copysign(result)
    } else {
        result
    }
}
