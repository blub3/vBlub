//! The reference interpreter against independently calculated values

mod shaders;

use shaders::*;
use vblub_radeon::shader::fragment::{
    AlphaOpcode, Channel, ColorDestination, ColorOpcode, Component as Pick, FragmentProgram,
    Modifier, Presubtract, Register, TextureInstruction, TextureOpcode,
};
use vblub_radeon::shader::precision::Tolerance;
use vblub_radeon::shader::vertex::{
    Address, Component, Destination, DestinationFile, Instruction, Loop, MathOpcode, MathOperation,
    ScalarSource, SourceFile, SourceRegister, Step, VectorOpcode, VectorOperation, VectorSource,
    VertexProgram,
};
use vblub_radeon::shader::{Pixel, Textures};

type Vector = [f32; 4];

/// The expected values are rounded to 32 bits, so nearly nothing is allowed.
const ROUNDING: Tolerance = Tolerance {
    relative: 3.0 * f32::EPSILON,
    absolute: 0.0,
};

fn assert_close(actual: &[f32], expected: &[f32], what: &str) {
    assert_eq!(actual.len(), expected.len());
    for (a, e) in actual.iter().zip(expected) {
        assert!(ROUNDING.accepts(*e, *a), "{what}: {actual:?} {expected:?}");
    }
}

fn inputs(values: &[Vector]) -> [Vector; 32] {
    let mut inputs = [[0.0; 4]; 32];
    inputs[..values.len()].copy_from_slice(values);
    inputs
}

#[test]
fn every_vector_opcode() {
    for opcode in VectorOpcode::ALL {
        assert!(VECTOR_CASES.iter().any(|(o, ..)| o == opcode), "{opcode:?}");
    }
    for (opcode, operands, expected) in VECTOR_CASES {
        let outputs = vector_program(*opcode).run(&inputs(operands), &[]);
        assert_close(&outputs[0], expected, &format!("{opcode:?} {operands:?}"));
    }
}

#[test]
fn every_math_opcode() {
    for opcode in MathOpcode::ALL {
        assert!(MATH_CASES.iter().any(|(o, ..)| o == opcode), "{opcode:?}");
    }
    for (opcode, operands, expected) in MATH_CASES {
        let operands = operands.map(|x| [x, 77.0, 77.0, 77.0]);
        let outputs = math_program(*opcode).run(&inputs(&operands), &[]);
        assert_close(&outputs[0], expected, &format!("{opcode:?} {operands:?}"));
    }
}

fn moved(source: VectorSource, destination: Destination) -> Step {
    Step::Execute(Instruction::Vector(VectorOperation {
        opcode: VectorOpcode::Add,
        sources: [source, VectorSource::ZERO, VectorSource::ZERO],
        destination,
    }))
}

fn to_address(source: VectorSource, opcode: VectorOpcode) -> Step {
    Step::Execute(Instruction::Vector(VectorOperation {
        opcode,
        sources: [source, VectorSource::ZERO, VectorSource::ZERO],
        destination: Destination {
            file: DestinationFile::Address,
            ..output(0)
        },
    }))
}

fn run(steps: Vec<Step>, values: &[Vector], constants: &[Vector]) -> [Vector; 16] {
    VertexProgram { steps }.run(&inputs(values), constants)
}

#[test]
fn components_are_selected_then_negated() {
    let source = VectorSource {
        components: [Component::W, Component::Zero, Component::One, Component::X],
        negate: [true, false, true, false],
        ..input(0)
    };
    let outputs = run(vec![moved(source, output(3))], &[[1.0, 2.0, 3.0, 4.0]], &[]);
    assert_eq!(outputs[3], [-4.0, 0.0, -1.0, 1.0]);
}

#[test]
fn only_masked_components_are_written() {
    let destination = Destination {
        mask: [false, true, false, true],
        ..output(0)
    };
    let replicated = Destination {
        file: DestinationFile::OutputReplicateX,
        index: 1,
        ..destination
    };
    let steps = vec![moved(input(0), destination), moved(input(0), replicated)];
    let outputs = run(steps, &[[1.0, 2.0, 3.0, 4.0]], &[]);
    assert_eq!(outputs[0], [0.0, 2.0, 0.0, 4.0]);
    assert_eq!(outputs[1], [0.0, 1.0, 0.0, 1.0]);
}

#[test]
fn addressed_constants_outside_of_the_range_are_zero() {
    let constants: Vec<Vector> = (0..4).map(|n| [n as f32 + 1.0; 4]).collect();
    let constant = |component| {
        vector(SourceRegister {
            file: SourceFile::Constant,
            index: 1,
            address: Address::Register(component),
        })
    };
    let steps = vec![
        to_address(input(0), VectorOpcode::Floor),
        moved(constant(0), output(0)),
        moved(constant(1), output(1)),
        moved(constant(2), output(2)),
        moved(constant(3), output(3)),
    ];
    let outputs = run(steps, &[[1.9, -1.0, -1.5, 3.0]], &constants);
    assert_eq!(outputs.map(|o| o[0])[..4], [3.0, 1.0, 0.0, 0.0]);
}

#[test]
fn address_registers_are_limited() {
    // -256 + 255 is still below zero, 255 + 1 beyond 256 constants.
    let constants = [[5.0; 4]; 256];
    let read = |index, component| {
        vector(SourceRegister {
            file: SourceFile::Constant,
            index,
            address: Address::Register(component),
        })
    };
    let steps = vec![
        to_address(input(0), VectorOpcode::Round),
        moved(read(255, 0), output(0)),
        moved(read(0, 1), output(1)),
        moved(read(3, 2), output(2)),
    ];
    let outputs = run(steps, &[[-1e9, 1e9, NAN, 0.0]], &constants);
    assert_eq!(outputs.map(|o| o[0])[..3], [0.0, 5.0, 5.0]);
}

#[test]
fn loops_count_and_step_their_index() {
    // Sums c[aL] over 4, 3, 2 and in an inner loop 0, 1 for each of them.
    let constant = |index| {
        vector(SourceRegister {
            file: SourceFile::Constant,
            index,
            address: Address::LoopIndex,
        })
    };
    let total = Destination {
        file: DestinationFile::Temporary,
        ..output(0)
    };
    let add = Step::Execute(Instruction::Vector(VectorOperation {
        opcode: VectorOpcode::Add,
        sources: [
            vector(register(SourceFile::Temporary, 0)),
            constant(0),
            VectorSource::ZERO,
        ],
        destination: total,
    }));
    let inner = Step::Loop(Loop {
        count: 2,
        initial: 0,
        step: 1,
        body: vec![add.clone()],
    });
    let outer = Step::Loop(Loop {
        count: 3,
        initial: 4,
        step: -1,
        body: vec![inner, add],
    });
    let steps = vec![
        outer,
        moved(vector(register(SourceFile::Temporary, 0)), output(0)),
        // Outside of the loops the index is zero.
        moved(constant(1), output(1)),
    ];
    let constants = [1.0, 10.0, 100.0, 1000.0, 10000.0].map(|c| [c; 4]);
    let outputs = run(steps, &[], &constants);
    assert_eq!(outputs[0][0], 11133.0);
    assert_eq!(outputs[1][0], 10.0);
}

#[test]
fn dual_operations_read_before_they_write() {
    // t0 = i0 first; then t0 = t0 + t0 and s1.z = 1 / t0.y together
    let temporary = Destination {
        file: DestinationFile::Temporary,
        ..output(0)
    };
    let t0 = register(SourceFile::Temporary, 0);
    let add = VectorOperation {
        opcode: VectorOpcode::Add,
        sources: [vector(t0), vector(t0), VectorSource::ZERO],
        destination: temporary,
    };
    let reciprocal = MathOperation {
        opcode: MathOpcode::Reciprocal,
        sources: [
            ScalarSource {
                register: t0,
                component: Component::Y,
                negate: true,
            },
            ScalarSource::ZERO,
            ScalarSource::ZERO,
        ],
        destination: Destination {
            file: DestinationFile::AlternateTemporary,
            index: 1,
            address: Address::Absolute,
            mask: [false, false, true, false],
        },
    };
    let steps = vec![
        moved(input(0), temporary),
        Step::Execute(Instruction::Dual(add, reciprocal)),
        moved(vector(t0), output(0)),
        moved(
            vector(register(SourceFile::AlternateTemporary, 1)),
            output(1),
        ),
    ];
    let outputs = run(steps, &[[1.0, 2.0, 3.0, 4.0]], &[]);
    assert_eq!(outputs[0], [2.0, 4.0, 6.0, 8.0]);
    assert_eq!(outputs[1], [0.0, 0.0, -0.5, 0.0]);
}

/// Returns coordinate and bias as the color.
struct Echo(Vec<u8>);

impl Textures for Echo {
    fn sample(&mut self, unit: u8, [s, t, r]: [f32; 3], bias: f32) -> Vector {
        self.0.push(unit);
        [s, t, r, bias]
    }
}

fn pixel(program: &FragmentProgram, values: &[Vector], constants: &[Vector]) -> Pixel {
    program.run(inputs(values), &inputs(constants), &mut Echo(Vec::new()))
}

#[test]
fn every_color_opcode() {
    for opcode in ColorOpcode::ALL {
        let elsewhere = *opcode == ColorOpcode::FromAlpha;
        assert!(elsewhere || COLOR_CASES.iter().any(|(o, ..)| o == opcode));
    }
    for (opcode, operands, expected) in COLOR_CASES {
        let program = fragment_program(&[alu(*opcode, AlphaOpcode::Minimum)]);
        let result = pixel(&program, operands, &[]);
        let what = format!("{opcode:?} {operands:?}");
        assert_close(&result.targets[0][..3], expected, &what);
    }
}

#[test]
fn every_alpha_opcode() {
    for opcode in AlphaOpcode::ALL {
        let elsewhere = *opcode == AlphaOpcode::FromColor;
        assert!(elsewhere || ALPHA_CASES.iter().any(|(o, ..)| o == opcode));
    }
    for (opcode, operands, expected) in ALPHA_CASES {
        // The color operation copies the result.
        let program = fragment_program(&[alu(ColorOpcode::FromAlpha, *opcode)]);
        let operands = operands.map(|a| [77.0, 77.0, 77.0, a]);
        let result = pixel(&program, &operands, &[]);
        let what = format!("{opcode:?} {operands:?}");
        assert_close(&result.targets[0], &[*expected; 4], &what);
    }
}

#[test]
fn alpha_copies_dot_products() {
    let operands = [[1.0, 2.0, 3.0, 4.0], [1.0; 4], [0.5; 4]];
    let expected = [
        (ColorOpcode::Dot3, 6.0),
        (ColorOpcode::Dot4, 10.0),
        (ColorOpcode::Dot2Add, 3.5),
    ];
    for (opcode, expected) in expected {
        let program = fragment_program(&[alu(opcode, AlphaOpcode::FromColor)]);
        assert_eq!(pixel(&program, &operands, &[]).targets[0], [expected; 4]);
    }
}

#[test]
fn presubtract_and_argument_modifiers() {
    let values = [[0.25, 0.5, 0.75, 1.0], [1.0, 2.0, 3.0, 4.0]];
    let (t0, t1) = (Register::Temporary(0), Register::Temporary(1));
    let expected = [
        (Presubtract::OneMinusTwice(t0), [0.5, 0.0, -0.5, -1.0]),
        (Presubtract::Difference(t1, t0), [0.75, 1.5, 2.25, 3.0]),
        (Presubtract::Sum(t1, t0), [1.25, 2.5, 3.75, 5.0]),
        (Presubtract::OneMinus(t0), [0.75, 0.5, 0.25, 0.0]),
    ];
    for (presubtract, value) in expected {
        for (absolute, negate) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut i = alu(ColorOpcode::Maximum, AlphaOpcode::Maximum);
            i.color_presubtract = Some(presubtract);
            i.alpha_presubtract = Some(presubtract);
            for a in &mut i.color.arguments {
                a.components = [Channel::Red, Channel::Green, Channel::Blue].map(Pick::Presubtract);
                (a.absolute, a.negate) = (absolute, negate);
            }
            for a in &mut i.alpha.arguments {
                a.components = [Pick::Presubtract(Channel::Alpha)];
                (a.absolute, a.negate) = (absolute, negate);
            }
            let expected = value.map(|v: f32| {
                let v = if absolute { v.abs() } else { v };
                if negate { -v } else { v }
            });
            let result = pixel(&fragment_program(&[i]), &values, &[]);
            assert_eq!(result.targets[0], expected, "{presubtract}");
        }
    }
}

#[test]
fn constants_and_fixed_values() {
    let mut i = alu(ColorOpcode::MultiplyAdd, AlphaOpcode::MultiplyAdd);
    i.color.arguments[0] = color_argument(Register::Constant(31));
    i.color.arguments[1].components = [Pick::Half, Pick::One, Pick::Zero];
    i.color.arguments[2].components = [Pick::One; 3];
    i.alpha.arguments[0] = alpha_argument(Register::Constant(31));
    i.alpha.arguments[1].components = [Pick::Half];
    i.alpha.arguments[2].components = [Pick::Zero];
    let mut constants = [[0.0; 4]; 32];
    constants[31] = [2.0, 4.0, 6.0, 8.0];
    let result = pixel(&fragment_program(&[i]), &[], &constants);
    assert_eq!(result.targets[0], [2.0, 5.0, 1.0, 4.0]);
}

#[test]
fn output_modifiers() {
    for shift in -3..=3i8 {
        for clamp in [false, true] {
            let mut i = alu(ColorOpcode::Maximum, AlphaOpcode::Maximum);
            i.color.modifier = Modifier { shift, clamp };
            i.alpha.modifier = Modifier { shift, clamp };
            let value = [0.5, -1.0, 3.0, 0.0625];
            let result = pixel(&fragment_program(&[i]), &[value, value], &[]);
            let expected = value.map(|v| {
                let v = v * 2f32.powi(i32::from(shift));
                if clamp { v.clamp(0.0, 1.0) } else { v }
            });
            assert_eq!(result.targets[0], expected);
        }
    }
}

#[test]
fn results_go_to_registers_targets_and_depth() {
    let mut first = alu(ColorOpcode::Maximum, AlphaOpcode::Maximum);
    first.color.temporary = Some(ColorDestination {
        index: 1,
        mask: [false, true, false],
    });
    first.color.target = Some(ColorDestination {
        index: 3,
        mask: [true, false, true],
    });
    first.alpha.temporary = Some(0);
    first.alpha.target = Some(2);
    first.alpha.depth = true;
    let second = alu(ColorOpcode::Minimum, AlphaOpcode::Minimum);
    let values = [[1.0, 2.0, 3.0, 0.5], [0.0, 0.0, 9.0, 0.25]];
    let result = pixel(&fragment_program(&[first, second]), &values, &[]);
    assert_eq!(result.targets[3], [1.0, 0.0, 9.0, 0.0]);
    assert_eq!(result.targets[2], [0.0, 0.0, 0.0, 0.5]);
    assert_eq!(result.depth, Some(0.5));
    // The minimum of t0 and the changed t1
    assert_eq!(result.targets[0], [0.0, 2.0, 3.0, 0.25]);
}

#[test]
fn every_texture_opcode() {
    let sample = |opcode, coordinate| {
        let mut program = fragment_program(&[alu(ColorOpcode::Maximum, AlphaOpcode::Maximum)]);
        for destination in [0, 1] {
            program.nodes[0].textures.push(TextureInstruction {
                opcode,
                coordinate: 5,
                destination,
                texture: 7,
            });
        }
        let mut values = [[0.0; 4]; 6];
        values[5] = coordinate;
        let mut echo = Echo(Vec::new());
        let pixel = program.run(inputs(&values), &inputs(&[]), &mut echo);
        (pixel, echo.0)
    };
    let expected = [
        (TextureOpcode::Load, [2.0, 4.0, 6.0, 0.0]),
        (TextureOpcode::LoadProjected, [1.0, 2.0, 3.0, 0.0]),
        (TextureOpcode::LoadBiased, [2.0, 4.0, 6.0, 2.0]),
    ];
    for (opcode, expected) in expected {
        let (pixel, units) = sample(opcode, [2.0, 4.0, 6.0, 2.0]);
        assert_eq!(pixel.targets[0], expected, "{opcode:?}");
        assert_eq!(units, [7, 7]);
        assert!(!pixel.killed);
    }
    for (coordinate, killed) in [
        ([0.0, 1.0, 2.0, 0.0], false),
        ([-0.0; 4], false),
        ([1.0, 1.0, 1.0, -0.1], true),
    ] {
        let (pixel, units) = sample(TextureOpcode::Kill, coordinate);
        assert_eq!(pixel.killed, killed);
        assert!(units.is_empty());
    }
}
