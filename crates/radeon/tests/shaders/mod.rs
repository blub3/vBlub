//! Programs and operand values that the tests share

#![allow(dead_code, reason = "each test file uses other parts of this module")]

pub mod machine;
pub mod random;

use vblub_radeon::shader::fragment::{
    AlphaOpcode, AlphaOperation, AluInstruction, Argument, Channel, ColorDestination, ColorOpcode,
    ColorOperation, Component as Pick, FragmentProgram, Modifier, Node, Register,
};
use vblub_radeon::shader::vertex::{
    Address, Component, Destination, DestinationFile, Instruction, MathOpcode, MathOperation,
    ScalarSource, SourceFile, SourceRegister, Step, VectorOpcode, VectorOperation, VectorSource,
    VertexProgram,
};

pub const MAX: f32 = f32::MAX;
pub const INF: f32 = f32::INFINITY;
pub const NAN: f32 = f32::NAN;
pub const ALL: [bool; 4] = [true; 4];

pub fn output(index: u8) -> Destination {
    Destination {
        file: DestinationFile::Output,
        index,
        address: Address::Absolute,
        mask: ALL,
    }
}

pub fn register(file: SourceFile, index: u8) -> SourceRegister {
    SourceRegister {
        file,
        index,
        address: Address::Absolute,
    }
}

pub fn vector(register: SourceRegister) -> VectorSource {
    VectorSource {
        register,
        components: [Component::X, Component::Y, Component::Z, Component::W],
        negate: [false; 4],
    }
}

pub fn input(index: u8) -> VectorSource {
    vector(register(SourceFile::Input, index))
}

pub fn scalar(index: u8) -> ScalarSource {
    ScalarSource {
        register: register(SourceFile::Input, index),
        component: Component::X,
        negate: false,
    }
}

pub fn vertex_program(instructions: &[Instruction]) -> VertexProgram {
    VertexProgram {
        steps: instructions.iter().copied().map(Step::Execute).collect(),
    }
}

/// Inputs 0 to 2 as operands, result in output 0
pub fn vector_program(opcode: VectorOpcode) -> VertexProgram {
    let mut sources = [VectorSource::ZERO; 3];
    for (n, used) in opcode.uses().into_iter().enumerate() {
        if used {
            sources[n] = input(n as u8);
        }
    }
    vertex_program(&[Instruction::Vector(VectorOperation {
        opcode,
        sources,
        destination: output(0),
    })])
}

/// The X of inputs 0 to 2 as operands, result in output 0
pub fn math_program(opcode: MathOpcode) -> VertexProgram {
    let mut sources = [ScalarSource::ZERO; 3];
    for (n, used) in opcode.uses().into_iter().enumerate() {
        if used {
            sources[n] = scalar(n as u8);
        }
    }
    vertex_program(&[Instruction::Math(MathOperation {
        opcode,
        sources,
        destination: output(0),
    })])
}

pub fn color_argument(register: Register) -> Argument<3> {
    Argument {
        components: [Channel::Red, Channel::Green, Channel::Blue]
            .map(|channel| Pick::Register(register, channel)),
        absolute: false,
        negate: false,
    }
}

pub fn alpha_argument(register: Register) -> Argument<1> {
    Argument {
        components: [Pick::Register(register, Channel::Alpha)],
        absolute: false,
        negate: false,
    }
}

/// Temporaries 0 to 2 as operands of both operations, results in target 0
pub fn alu(color: ColorOpcode, alpha: AlphaOpcode) -> AluInstruction {
    AluInstruction {
        color_presubtract: None,
        alpha_presubtract: None,
        color: ColorOperation {
            opcode: color,
            arguments: [0, 1, 2].map(|n| color_argument(Register::Temporary(n))),
            modifier: Modifier::default(),
            temporary: None,
            target: Some(ColorDestination {
                index: 0,
                mask: [true; 3],
            }),
        },
        alpha: AlphaOperation {
            opcode: alpha,
            arguments: [0, 1, 2].map(|n| alpha_argument(Register::Temporary(n))),
            modifier: Modifier::default(),
            temporary: None,
            target: Some(0),
            depth: false,
        },
    }
}

pub fn fragment_program(alu: &[AluInstruction]) -> FragmentProgram {
    FragmentProgram {
        nodes: vec![Node {
            textures: Vec::new(),
            alu: alu.to_vec(),
        }],
    }
}

type Vector = [f32; 4];

/// Operands and result, calculated by hand or with double precision
pub const VECTOR_CASES: &[(VectorOpcode, [Vector; 3], Vector)] = {
    use VectorOpcode as V;
    const A: Vector = [1.5, -2.0, 0.25, 4.0];
    const B: Vector = [2.0, 3.0, -8.0, 0.5];
    const C: Vector = [10.0, 20.0, 30.0, 40.0];
    const O: Vector = [0.0; 4];
    &[
        (V::DotProduct, [A, B, O], [-3.0; 4]),
        (V::Multiply, [A, B, O], [3.0, -6.0, -2.0, 2.0]),
        (V::Add, [A, B, O], [3.5, 1.0, -7.75, 4.5]),
        (V::MultiplyAdd, [A, B, C], [13.0, 14.0, 28.0, 42.0]),
        (V::DistanceVector, [A, B, O], [1.0, -6.0, 0.25, 0.5]),
        (
            V::Fraction,
            [[1.75, -1.75, 3.0, -0.25], O, O],
            [0.75, 0.25, 0.0, 0.75],
        ),
        (V::Maximum, [A, B, O], [2.0, 3.0, 0.25, 4.0]),
        (V::Minimum, [A, B, O], [1.5, -2.0, -8.0, 0.5]),
        // The second operand if either is NaN
        (
            V::Maximum,
            [[NAN, 1.0, INF, -INF], [2.0, NAN, 5.0, 5.0], O],
            [2.0, NAN, INF, 5.0],
        ),
        (
            V::Minimum,
            [[NAN, 1.0, INF, -INF], [2.0, NAN, 5.0, 5.0], O],
            [2.0, NAN, 5.0, -INF],
        ),
        (
            V::SetGreaterOrEqual,
            [[1.0, 2.0, 3.0, NAN], [2.0, 2.0, 2.0, 2.0], O],
            [0.0, 1.0, 1.0, 0.0],
        ),
        (
            V::SetLess,
            [[1.0, 2.0, 3.0, NAN], [2.0, 2.0, 2.0, 2.0], O],
            [1.0, 0.0, 0.0, 0.0],
        ),
        (V::MultiplyTwiceAdd, [A, B, C], [16.0, 8.0, 26.0, 44.0]),
        // C.w is the largest, C.x the smallest value of the product.
        (
            V::MultiplyClamp,
            [
                [3.0, 0.0, 0.0, 3.0],
                [4.0, 0.0, 0.0, 4.0],
                [1.0, 0.0, 0.0, 64.0],
            ],
            [12.0; 4],
        ),
        (
            V::MultiplyClamp,
            [
                [3.0, 0.0, 0.0, 3.0],
                [4.0, 0.0, 0.0, 4.0],
                [1.0, 0.0, 0.0, 8.0],
            ],
            [8.0; 4],
        ),
        (
            V::MultiplyClamp,
            [
                [3.0, 0.0, 0.0, 3.0],
                [4.0, 0.0, 0.0, 4.0],
                [16.0, 0.0, 0.0, 64.0],
            ],
            [16.0; 4],
        ),
        (
            V::Floor,
            [[1.75, -1.25, 3.0, -0.5], O, O],
            [1.0, -2.0, 3.0, -1.0],
        ),
        (
            V::Round,
            [[1.5, -1.5, 2.25, -0.75], O, O],
            [2.0, -1.0, 2.0, -1.0],
        ),
    ]
};

pub const MATH_CASES: &[(MathOpcode, [f32; 3], Vector)] = {
    use MathOpcode as M;
    &[
        (
            M::Exp2Parts,
            [2.75, 0.0, 0.0],
            [4.0, 0.75, 6.727_171_4, 1.0],
        ),
        (
            M::Exp2Parts,
            [-1.5, 0.0, 0.0],
            [0.25, 0.5, 0.353_553_4, 1.0],
        ),
        (M::Exp2Parts, [200.5, 0.0, 0.0], [INF, 0.0, INF, 1.0]),
        (
            M::Log2Parts,
            [-10.0, 0.0, 0.0],
            [3.0, 1.25, std::f32::consts::LOG2_10, 1.0],
        ),
        (
            M::Log2Parts,
            [0.375, 0.0, 0.0],
            [-2.0, 1.5, -1.415_037_5, 1.0],
        ),
        (M::Log2Parts, [0.0, 0.0, 0.0], [-MAX, 1.0, -MAX, 1.0]),
        (M::ExpE, [9.0, 9.0, 1.5], [4.481_689; 4]),
        // Shininess in A, diffuse in B, power in C
        (
            M::LightCoefficients,
            [0.5, 0.25, 3.0],
            [1.0, 0.25, 0.125, 1.0],
        ),
        (M::LightCoefficients, [0.5, -1.0, 3.0], [1.0, 0.0, 0.0, 1.0]),
        (M::LightCoefficients, [-2.0, 1.0, 3.0], [1.0, 1.0, 0.0, 1.0]),
        // The power ends at -128. Without that, this would be infinite. 0.5 would not do:
        // 2^128 is just too large for a float, and a device may be a little below it.
        (
            M::LightCoefficients,
            [0.6, 1.0, -500.0],
            [1.0, 1.0, 2.492_514_8e28, 1.0],
        ),
        (M::Power, [2.5, 0.0, 1.5], [3.952_847; 4]),
        (M::Power, [-3.0, 0.0, 2.0], [-9.0; 4]),
        (M::Power, [0.0, 0.0, -2.0], [INF; 4]),
        (M::Power, [0.0, 0.0, 2.0], [0.0; 4]),
        (M::Power, [0.0, 0.0, 0.0], [1.0; 4]),
        (M::Power, [INF, 0.0, 2.0], [INF; 4]),
        (M::Power, [INF, 0.0, -2.0], [0.0; 4]),
        (M::Power, [2.0, 0.0, -INF], [0.0; 4]),
        (M::Power, [0.5, 0.0, -INF], [INF; 4]),
        (M::Power, [2.0, 0.0, INF], [INF; 4]),
        (M::Power, [0.5, 0.0, INF], [0.0; 4]),
        (M::Power, [1.0, 0.0, INF], [1.0; 4]),
        (M::Power, [-1.0, 0.0, INF], [-1.0; 4]),
        (M::Reciprocal, [-8.0, 0.0, 0.0], [-0.125; 4]),
        (M::Reciprocal, [0.0, 0.0, 0.0], [MAX; 4]),
        (M::ReciprocalOrZero, [-8.0, 0.0, 0.0], [-0.125; 4]),
        (M::ReciprocalOrZero, [0.0, 0.0, 0.0], [0.0; 4]),
        (M::ReciprocalRoot, [-7.0, 0.0, 0.0], [0.377_964_47; 4]),
        (M::ReciprocalRoot, [0.0, 0.0, 0.0], [MAX; 4]),
        (M::ReciprocalRootOrZero, [16.0, 0.0, 0.0], [0.25; 4]),
        (M::ReciprocalRootOrZero, [0.0, 0.0, 0.0], [0.0; 4]),
        (M::Multiply, [3.0, -0.5, 9.0], [-1.5; 4]),
        (M::Exp2, [-1.5, 9.0, 9.0], [0.353_553_4; 4]),
        (M::Log2, [-10.0, 0.0, 0.0], [std::f32::consts::LOG2_10; 4]),
        (M::Log2, [0.0, 0.0, 0.0], [-MAX; 4]),
        // Limit in B
        (M::PowerClampB, [0.25, 0.5, 2.0], [0.0; 4]),
        (M::PowerClampB, [3.0, 0.5, 2.0], [9.0; 4]),
        (M::PowerClampB1, [0.25, 0.5, 2.0], [0.0; 4]),
        (M::PowerClampB1, [0.75, 0.5, 2.0], [0.5625; 4]),
        (M::PowerClampB1, [3.0, 0.5, 2.0], [1.0; 4]),
        (M::PowerClamp01, [-1.0, 0.0, 2.0], [0.0; 4]),
        (M::PowerClamp01, [0.0, 0.0, 0.0], [0.0; 4]),
        (M::PowerClamp01, [0.75, 0.0, 2.0], [0.5625; 4]),
        (M::PowerClamp01, [3.0, 0.0, 2.0], [1.0; 4]),
        (M::Sine, [1.0, 0.0, 0.0], [0.841_470_96; 4]),
        (M::Sine, [0.0, 0.0, 0.0], [0.0; 4]),
        (M::Sine, [1e-20, 0.0, 0.0], [5.960_464_5e-8; 4]),
        (M::Sine, [5.0, 0.0, 0.0], [0.0; 4]),
        (M::Sine, [NAN, 0.0, 0.0], [0.0; 4]),
        (M::Cosine, [1.0, 0.0, 0.0], [0.540_302_3; 4]),
        (M::Cosine, [-4.0, 0.0, 0.0], [-1.0; 4]),
    ]
};

/// Red, green and blue of the result; alpha operands go into `Dot4`.
pub const COLOR_CASES: &[(ColorOpcode, [Vector; 3], [f32; 3])] = {
    use ColorOpcode as C;
    const A: Vector = [1.5, -2.0, 0.25, 4.0];
    const B: Vector = [2.0, 3.0, -8.0, 0.5];
    const D: Vector = [10.0, 20.0, 30.0, 40.0];
    const O: Vector = [0.0; 4];
    &[
        (C::MultiplyAdd, [A, B, D], [13.0, 14.0, 28.0]),
        (C::Dot3, [A, B, D], [-5.0; 3]),
        (C::Dot4, [A, B, D], [-3.0; 3]),
        (C::Dot2Add, [A, B, D], [27.0; 3]),
        (C::Minimum, [A, B, O], [1.5, -2.0, -8.0]),
        (C::Maximum, [A, B, O], [2.0, 3.0, 0.25]),
        (
            C::Minimum,
            [[NAN, 1.0, 1.0, 0.0], [2.0, 3.0, INF, 0.0], O],
            [2.0, 1.0, 1.0],
        ),
        (
            C::SelectAboveHalf,
            [A, B, [0.5, 0.75, NAN, 0.0]],
            [2.0, -2.0, -8.0],
        ),
        (
            C::SelectNotNegative,
            [A, B, [-0.0, -0.75, NAN, 0.0]],
            [1.5, 3.0, -8.0],
        ),
        (
            C::Fraction,
            [[1.75, -1.75, -0.25, 0.0], O, O],
            [0.75, 0.25, 0.75],
        ),
    ]
};

pub const ALPHA_CASES: &[(AlphaOpcode, [f32; 3], f32)] = {
    use AlphaOpcode as A;
    &[
        (A::MultiplyAdd, [3.0, -0.5, 4.0], 2.5),
        (A::Minimum, [3.0, -0.5, 0.0], -0.5),
        (A::Maximum, [3.0, -0.5, 0.0], 3.0),
        (A::Maximum, [NAN, -0.5, 0.0], -0.5),
        (A::SelectAboveHalf, [3.0, -0.5, 0.75], 3.0),
        (A::SelectAboveHalf, [3.0, -0.5, 0.5], -0.5),
        (A::SelectNotNegative, [3.0, -0.5, 0.0], 3.0),
        (A::SelectNotNegative, [3.0, -0.5, -0.1], -0.5),
        (A::Fraction, [-1.75, 0.0, 0.0], 0.25),
        (A::Exp2, [2.75, 0.0, 0.0], 6.727_171_4),
        (A::Exp2, [-INF, 0.0, 0.0], 0.0),
        (A::Log2, [10.0, 0.0, 0.0], std::f32::consts::LOG2_10),
        (A::Log2, [0.0, 0.0, 0.0], -INF),
        (A::Log2, [-1.0, 0.0, 0.0], NAN),
        (A::Reciprocal, [-8.0, 0.0, 0.0], -0.125),
        (A::Reciprocal, [0.0, 0.0, 0.0], INF),
        (A::Reciprocal, [-0.0, 0.0, 0.0], -INF),
        (A::Reciprocal, [INF, 0.0, 0.0], 0.0),
        (A::ReciprocalRoot, [16.0, 0.0, 0.0], 0.25),
        (A::ReciprocalRoot, [-0.0, 0.0, 0.0], INF),
        (A::ReciprocalRoot, [-4.0, 0.0, 0.0], NAN),
    ]
};
