//! Generated SPIR-V modules against the reference interpreter
//!
//! `spirv-val` from the SPIRV-Tools checks them as well if it is installed.

mod shaders;

use std::collections::BTreeMap;
use std::process::{Command, Stdio};

use shaders::machine::*;
use shaders::random::Random;
use shaders::*;
use vblub_radeon::shader::fragment::{
    AlphaOpcode, ColorOpcode, FragmentProgram, TextureInstruction, TextureOpcode,
};
use vblub_radeon::shader::precision::Tolerance;
use vblub_radeon::shader::vertex::{
    Instruction, MathOpcode, VectorOpcode, VectorOperation, VectorSource, VertexProgram,
};
use vblub_radeon::shader::{Pixel, Textures};
use vblub_radeon::spirv::{
    Clamp, Compare, FRAGMENT_ALPHA, FRAGMENT_BLOCK, FRAGMENT_FOG, FRAGMENT_FOG_SCALE,
    FRAGMENT_POINT, Fog, FragmentInterface, Host, Initial, Output, PointSize, Position,
    TEXTURE_BINDING, TextureKind, VERTEX_BLOCK, VERTEX_CLIP_PLANES, VERTEX_PIXEL, VERTEX_POINT,
    VERTEX_WINDOW_OFFSET, VERTEX_WINDOW_SCALE, Varying, VertexInterface, fragment, vertex,
};

type Vector = [f32; 4];
type Outputs = BTreeMap<Place, Vec<f32>>;

fn bits(vectors: &[Vector]) -> Vec<u32> {
    vectors.iter().flatten().map(|v| v.to_bits()).collect()
}

/// All outputs as varyings, and all inputs
fn vertex_interface() -> VertexInterface {
    VertexInterface {
        inputs: u32::MAX,
        position: Position::Clip,
        point_size: PointSize::None,
        clip_planes: 0,
        varyings: (0..16)
            .map(|output| Varying {
                output,
                color: Clamp::None,
                alpha: Clamp::None,
            })
            .collect(),
    }
}

fn run_vertex(words: &[u32], inputs: &[Vector; 32], block: &[Vector]) -> Outputs {
    let input = |place| match place {
        Place::Location(n) => bits(&inputs[n as usize..][..1]),
        Place::Binding(0) => bits(block),
        VERTEX_INDEX => vec![4 * 7 + 2],
        _ => panic!("unexpected input {place:?}"),
    };
    let outputs = Machine::new(words).run(&input, &mut |_, _, _| panic!("texture"));
    outputs.expect("vertex dropped")
}

fn vertex_block(constants: &[Vector]) -> Vec<Vector> {
    let mut block = vec![[0.0; 4]; VERTEX_BLOCK];
    block[..constants.len()].copy_from_slice(constants);
    block
}

/// Runs a program both ways and compares all outputs.
fn compare_vertex(
    program: &VertexProgram,
    inputs: &[Vector; 32],
    constants: &[Vector],
    tolerance: Tolerance,
) {
    let expected = program.run(inputs, constants);
    let words = vertex(program, &vertex_interface(), Host::default());
    let outputs = run_vertex(&words, inputs, &vertex_block(constants));
    for (n, expected) in expected.iter().enumerate() {
        let actual = &outputs[&Place::Location(n as u32)];
        for (e, a) in expected.iter().zip(actual) {
            assert!(
                tolerance.accepts(*e, *a),
                "output {n}: {expected:?} {actual:?}\n{program}{inputs:?}"
            );
        }
    }
}

fn filled<const N: usize>(values: &[Vector]) -> [Vector; N] {
    let mut all = [[0.0; 4]; N];
    all[..values.len()].copy_from_slice(values);
    all
}

#[test]
fn every_vector_opcode() {
    for (opcode, operands, _) in VECTOR_CASES {
        let program = vector_program(*opcode);
        compare_vertex(&program, &filled(operands), &[], opcode.tolerance());
    }
}

#[test]
fn every_math_opcode() {
    for (opcode, operands, _) in MATH_CASES {
        let operands = operands.map(|x| [x; 4]);
        let program = math_program(*opcode);
        compare_vertex(&program, &filled(&operands), &[], opcode.tolerance());
    }
}

/// All targets, no textures, registers 0 to 15 from the varyings
fn fragment_interface() -> FragmentInterface {
    let register = |index| {
        [0, 1, 2, 3].map(|component| Initial::Varying {
            index,
            component,
            back: None,
        })
    };
    FragmentInterface {
        varyings: 16,
        flat: 0,
        linear: false,
        registers: (0..16).map(|n| (n, register(n))).collect(),
        textures: [None; 16],
        biased: 0,
        keyed: 0,
        lookups: Default::default(),
        output: Output::Color,
        targets: [true; 4],
        alpha_test: Compare::Always,
        depth: true,
        float_targets: [true; 4],
        fog: Fog::None,
        logic: None,
        rounded: Default::default(),
    }
}

/// Some color that depends on everything
fn texel(unit: u32, coordinate: &[f32], bias: f32) -> Vector {
    let [s, t] = [coordinate[0], coordinate[1]];
    let r = coordinate.get(2).copied().unwrap_or(0.0);
    [s + unit as f32, t - r, r * 0.5, bias + s]
}

/// The same texture for the interpreter; plane textures ignore R.
struct Texels([Option<TextureKind>; 16]);

impl Textures for Texels {
    fn sample(&mut self, unit: u8, coordinate: [f32; 3], bias: f32) -> Vector {
        match self.0[usize::from(unit)] {
            None => [0.0, 0.0, 0.0, 1.0],
            Some(TextureKind::Plane) => texel(unit.into(), &coordinate[..2], bias),
            Some(_) => texel(unit.into(), &coordinate, bias),
        }
    }
}

fn run_fragment(
    words: &[u32],
    varyings: &[Vector],
    block: &[Vector],
    front: bool,
) -> Option<Outputs> {
    let input = |place| match place {
        Place::Location(n) => bits(&varyings[n as usize..][..1]),
        Place::Binding(1) => bits(block),
        FRONT_FACING => vec![front.into()],
        // In all tests, the pixel is at 3, 5 of the image.
        FRAG_COORD => bits(&[[3.5, 5.5, 0.5, 1.0]]),
        _ => panic!("unexpected input {place:?}"),
    };
    Machine::new(words).run(&input, &mut |binding, coordinate, bias| {
        texel(binding - TEXTURE_BINDING, coordinate, bias)
    })
}

fn fragment_block(constants: &[Vector]) -> Vec<Vector> {
    let mut block = vec![[0.0; 4]; FRAGMENT_BLOCK];
    block[..constants.len()].copy_from_slice(constants);
    block
}

fn compare_fragment(
    program: &FragmentProgram,
    interface: &FragmentInterface,
    values: &[Vector; 16],
    constants: &[Vector; 32],
    [color, alpha]: [Tolerance; 2],
) {
    let mut textures = Texels(interface.textures);
    let expected = program.run(filled(values), constants, &mut textures);
    let words = fragment(program, interface, Host::default());
    let actual = run_fragment(&words, values, &fragment_block(constants), true);
    let Some(actual) = actual else {
        assert!(expected.killed, "{program}{values:?}");
        return;
    };
    let accepts = |tolerance: Tolerance, e, a| {
        assert!(
            tolerance.accepts(e, a),
            "{expected:?} {actual:?}\n{program}{values:?}"
        );
    };
    assert!(!expected.killed, "{program}{values:?}");
    for (n, expected) in expected.targets.iter().enumerate() {
        let actual = &actual[&Place::Location(n as u32)];
        for c in 0..3 {
            accepts(color, expected[c], actual[c]);
        }
        accepts(alpha, expected[3], actual[3]);
    }
    match (expected.depth, actual.get(&DEPTH)) {
        (Some(expected), Some(actual)) => accepts(alpha, expected, actual[0]),
        (expected, actual) => assert_eq!(expected.is_some(), actual.is_some()),
    }
}

#[test]
fn every_color_opcode() {
    for (opcode, operands, _) in COLOR_CASES {
        let program = fragment_program(&[alu(*opcode, AlphaOpcode::Minimum)]);
        let tolerance = [opcode.tolerance(), Tolerance::EXACT];
        let interface = fragment_interface();
        compare_fragment(
            &program,
            &interface,
            &filled(operands),
            &filled(&[]),
            tolerance,
        );
    }
}

#[test]
fn every_alpha_opcode() {
    let interface = fragment_interface();
    for (opcode, operands, _) in ALPHA_CASES {
        let program = fragment_program(&[alu(ColorOpcode::FromAlpha, *opcode)]);
        let values = filled(&operands.map(|a| [0.0, 0.0, 0.0, a]));
        let tolerance = [opcode.tolerance(); 2];
        compare_fragment(&program, &interface, &values, &filled(&[]), tolerance);
    }
    for color in [ColorOpcode::Dot3, ColorOpcode::Dot4, ColorOpcode::Dot2Add] {
        let program = fragment_program(&[alu(color, AlphaOpcode::FromColor)]);
        let values = filled(&[[1.5, 2.0, 3.0, 4.0], [5.0; 4], [6.0; 4]]);
        let tolerance = [Tolerance::EXACT; 2];
        compare_fragment(&program, &interface, &values, &filled(&[]), tolerance);
    }
}

#[test]
fn every_texture_opcode() {
    let kinds = [TextureKind::Plane, TextureKind::Volume, TextureKind::Cube];
    for &opcode in TextureOpcode::ALL {
        for kind in kinds.map(Some).into_iter().chain([None]) {
            let mut program = fragment_program(&[alu(ColorOpcode::Maximum, AlphaOpcode::Maximum)]);
            for destination in [0, 1] {
                program.nodes[0].textures.push(TextureInstruction {
                    opcode,
                    coordinate: 5,
                    destination,
                    texture: 7,
                });
            }
            let mut interface = fragment_interface();
            interface.textures[7] = kind;
            for last in [2.0, -4.0] {
                let mut values = [[0.0; 4]; 16];
                values[5] = [2.0, 4.0, 7.0, last];
                let tolerance = [Tolerance::EXACT; 2];
                compare_fragment(&program, &interface, &values, &filled(&[]), tolerance);
            }
        }
    }
}

/// The test's machine calculates single functions like the interpreter, so
/// even whole programs give nearly the same results.
const SAME: Tolerance = Tolerance {
    relative: 1e-4,
    absolute: 1e-4,
};

#[test]
fn random_vertex_programs() {
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    for _ in 0..600 {
        let program = random.vertex_program();
        let (inputs, constants) = (random.values(), random.values::<12>());
        compare_vertex(&program, &inputs, &constants, SAME);
    }
}

#[test]
fn random_fragment_programs() {
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    for _ in 0..600 {
        let program = random.fragment_program();
        let mut interface = fragment_interface();
        interface.textures[1] = Some(TextureKind::Plane);
        interface.textures[2] = Some(TextureKind::Volume);
        interface.textures[3] = Some(TextureKind::Cube);
        let (values, constants) = (random.values(), random.values());
        compare_fragment(&program, &interface, &values, &constants, [SAME; 2]);
    }
}

fn pass_through() -> VertexProgram {
    let steps = (0..16).map(|n| {
        Instruction::Vector(VectorOperation {
            opcode: VectorOpcode::Add,
            sources: [input(n), VectorSource::ZERO, VectorSource::ZERO],
            destination: output(n),
        })
    });
    vertex_program(&steps.collect::<Vec<_>>())
}

#[test]
fn positions_fit_the_host() {
    let position = [2.0, -4.0, 1.0, 4.0];
    let mut block = vertex_block(&[]);
    block[VERTEX_WINDOW_SCALE] = [0.5, 0.25, 2.0, 99.0];
    block[VERTEX_WINDOW_OFFSET] = [-1.0, 1.0, 0.5, 99.0];
    let run = |kind, position| {
        let interface = VertexInterface {
            position: kind,
            varyings: Vec::new(),
            ..vertex_interface()
        };
        let words = vertex(&pass_through(), &interface, Host::default());
        let outputs = run_vertex(&words, &filled(&[position]), &block);
        assert_eq!(outputs.len(), 1);
        outputs[&POSITION].clone()
    };
    assert_eq!(run(Position::Clip, position), position);
    assert_eq!(
        run(Position::ClipSymmetric, position),
        [2.0, -4.0, 2.5, 4.0]
    );
    let window = Position::Window {
        reciprocal_w: false,
        divided: true,
    };
    // (0, 0, 2.5) times w
    assert_eq!(run(window, position), [0.0, 0.0, 10.0, 4.0]);
    let window = Position::Window {
        reciprocal_w: true,
        divided: true,
    };
    assert_eq!(run(window, [6.0, 0.0, 1.0, 4.0]), [0.5, 0.25, 0.625, 0.25]);
    assert_eq!(run(window, [6.0, 0.0, 1.0, 0.0]), [2.0, 1.0, 2.5, 1.0]);
    // Only the offset is times w then.
    let window = Position::Window {
        reciprocal_w: true,
        divided: false,
    };
    assert_eq!(run(window, [6.0, 0.0, 1.0, 4.0]), [2.75, 0.25, 2.125, 0.25]);
}

#[test]
fn clip_planes_and_point_sizes() {
    let mut block = vertex_block(&[]);
    block[VERTEX_CLIP_PLANES + 1] = [1.0, 0.0, 0.0, 2.0];
    block[VERTEX_CLIP_PLANES + 5] = [0.0, -1.0, 0.5, 0.0];
    // Height 3, width 6
    block[VERTEX_POINT] = [3.0, 1.0, 8.0, 6.0];
    block[VERTEX_PIXEL] = [0.5, 0.25, 0.0, 0.0];
    let run = |point_size, size| {
        let interface = VertexInterface {
            // Planes see the position of the program, not that of the host.
            position: Position::ClipSymmetric,
            point_size,
            clip_planes: 0b10_0010,
            ..vertex_interface()
        };
        let words = vertex(&pass_through(), &interface, Host::default());
        let inputs = filled(&[[2.0, -4.0, 1.0, 4.0], [size, 77.0, 77.0, 77.0]]);
        let outputs = run_vertex(&words, &inputs, &block);
        assert_eq!(outputs[&CLIP_DISTANCE], [10.0, 4.5]);
        // The corner on the right and above, as pixels from the middle
        let place = outputs.get(&Place::Location(16));
        assert!(place.is_none_or(|place| *place == [1.0, 1.0, 0.0, 0.0]));
        let [x, y] = [outputs[&POSITION][0] - 2.0, outputs[&POSITION][1] + 4.0];
        place.map(|_| [x / 4.0 / 0.5, y / 4.0 / 0.25])
    };
    assert_eq!(run(PointSize::None, 5.0), None);
    assert_eq!(run(PointSize::Uniform, 5.0), Some([3.0, -1.5]));
    for (size, expected) in [(5.0, 5.0), (0.5, 1.0), (9.0, 8.0)] {
        let half = expected * 0.5;
        assert_eq!(run(PointSize::Output(1), size), Some([half, -half]));
    }
}

#[test]
fn varyings_are_clamped_and_missing_inputs_are_zero() {
    let interface = VertexInterface {
        inputs: 0b10,
        varyings: vec![
            Varying {
                output: 1,
                color: Clamp::One,
                alpha: Clamp::Eight,
            },
            Varying {
                output: 2,
                color: Clamp::None,
                alpha: Clamp::None,
            },
        ],
        ..vertex_interface()
    };
    let words = vertex(&pass_through(), &interface, Host::default());
    let inputs = [[-1.0, 0.5, 2.0, 9.0]; 32];
    let outputs = run_vertex(&words, &inputs, &vertex_block(&[]));
    assert_eq!(outputs[&Place::Location(0)], [0.0, 0.5, 1.0, 7.9999]);
    assert_eq!(outputs[&Place::Location(1)], [0.0; 4]);
}

/// Copies register 0 to target 0.
fn copy() -> FragmentProgram {
    let mut i = alu(ColorOpcode::Maximum, AlphaOpcode::Maximum);
    i.color.arguments[1] = i.color.arguments[0];
    i.alpha.arguments[1] = i.alpha.arguments[0];
    fragment_program(&[i])
}

#[test]
fn registers_start_as_the_rasterizer_fills_them() {
    let varying = |component| Initial::Varying {
        index: 0,
        component,
        back: Some(2),
    };
    let interface = FragmentInterface {
        varyings: 3,
        flat: 0b10,
        linear: true,
        registers: vec![(0, [varying(1), Initial::One, Initial::Zero, varying(3)])],
        targets: [true, false, false, false],
        ..fragment_interface()
    };
    let words = fragment(&copy(), &interface, Host::default());
    let varyings = [[1.0, 2.0, 3.0, 4.0], [0.0; 4], [5.0, 6.0, 7.0, 8.0]];
    let run = |front| run_fragment(&words, &varyings, &fragment_block(&[]), front).unwrap();
    assert_eq!(run(true)[&Place::Location(0)], [2.0, 1.0, 0.0, 4.0]);
    assert_eq!(run(false)[&Place::Location(0)], [6.0, 1.0, 0.0, 8.0]);
    assert_eq!(run(true).len(), 1);
}

#[test]
fn points_have_coordinates() {
    let interface = FragmentInterface {
        varyings: 0,
        registers: vec![(
            0,
            [
                Initial::PointS,
                Initial::PointT,
                Initial::Zero,
                Initial::One,
            ],
        )],
        ..fragment_interface()
    };
    let words = fragment(&copy(), &interface, Host::default());
    let mut block = fragment_block(&[]);
    // The pixel is a quarter from the left and a quarter from below.
    block[FRAGMENT_POINT] = [0.0, 1.0, 4.0, 0.0];
    let place = [[0.25, 0.25, 0.0, 0.0]];
    let outputs = run_fragment(&words, &place, &block, true).unwrap();
    assert_eq!(outputs[&Place::Location(0)], [1.0, 0.75, 0.0, 1.0]);
}

#[test]
fn programs_can_know_the_place_in_the_window() {
    let interface = FragmentInterface {
        varyings: 0,
        registers: vec![(
            0,
            [
                Initial::WindowX,
                Initial::WindowY,
                Initial::Zero,
                Initial::One,
            ],
        )],
        ..fragment_interface()
    };
    let words = fragment(&copy(), &interface, Host::default());
    let mut block = fragment_block(&[]);
    // Where the image starts in the window
    block[FRAGMENT_ALPHA] = [0.0, 100.0, 200.0, 0.0];
    let outputs = run_fragment(&words, &[], &block, true).unwrap();
    assert_eq!(outputs[&Place::Location(0)], [103.5, 205.5, 0.0, 1.0]);
}

#[test]
fn only_floats_exceed_the_range_of_colors() {
    let interface = FragmentInterface {
        float_targets: [false; 4],
        ..fragment_interface()
    };
    let words = fragment(&copy(), &interface, Host::default());
    let mut varyings = [[0.0; 4]; 16];
    varyings[0] = [NAN, -1.0, 0.5, 2.0];
    let outputs = run_fragment(&words, &varyings, &fragment_block(&[]), true).unwrap();
    assert_eq!(outputs[&Place::Location(0)], [0.0, 0.0, 0.5, 1.0]);
}

#[test]
fn fog_hides_colors() {
    let mut block = fragment_block(&[]);
    block[FRAGMENT_FOG] = [0.0, 1.0, 0.5, 0.25];
    block[FRAGMENT_FOG_SCALE] = [-0.5, 1.0, 0.0, 0.0];
    let color = [1.0, 0.0, 0.5, 0.75];
    // The second varying says how much of the color is left.
    let cases = [
        (Fog::None, 1.0, color),
        (Fog::Constant, 1.0, [0.75, 0.25, 0.5, 0.75]),
        (Fog::Linear(1), 1.0, [0.5, 0.5, 0.5, 0.75]),
        (Fog::Linear(1), 9.0, color),
        (Fog::Linear(1), -1.0, [0.0, 1.0, 0.5, 0.75]),
    ];
    for (fog, clear, expected) in cases {
        let interface = FragmentInterface {
            fog,
            float_targets: [false; 4],
            ..fragment_interface()
        };
        let words = fragment(&copy(), &interface, Host::default());
        let mut varyings = [[0.0; 4]; 16];
        varyings[0] = color;
        varyings[1][3] = clear;
        let outputs = run_fragment(&words, &varyings, &block, true).unwrap();
        assert_eq!(outputs[&Place::Location(0)], expected, "{fog:?} {clear}");
    }
}

#[test]
fn alpha_tests() {
    // Whether 127, 128 and 129 pass with 128 as the reference
    let expected = [
        (Compare::Never, [false, false, false]),
        (Compare::Less, [true, false, false]),
        (Compare::Equal, [false, true, false]),
        (Compare::LessOrEqual, [true, true, false]),
        (Compare::Greater, [false, false, true]),
        (Compare::NotEqual, [true, false, true]),
        (Compare::GreaterOrEqual, [false, true, true]),
        (Compare::Always, [true, true, true]),
    ];
    let mut block = fragment_block(&[]);
    block[FRAGMENT_ALPHA][0] = 128.0;
    for (alpha_test, passes) in expected {
        let interface = FragmentInterface {
            alpha_test,
            ..fragment_interface()
        };
        let words = fragment(&copy(), &interface, Host::default());
        for (alpha, pass) in [127.0, 128.0, 129.0].into_iter().zip(passes) {
            let varyings = [[0.0, 0.0, 0.0, alpha / 255.0]; 16];
            let outputs = run_fragment(&words, &varyings, &block, true);
            assert_eq!(outputs.is_some(), pass, "{alpha_test:?} {alpha}");
        }
    }
}

#[test]
fn depth_only_if_the_card_uses_it() {
    let mut program = copy();
    program.nodes[0].alu[0].alpha.depth = true;
    for depth in [false, true] {
        let interface = FragmentInterface {
            depth,
            ..fragment_interface()
        };
        let words = fragment(&program, &interface, Host::default());
        let outputs = run_fragment(&words, &[[0.5; 4]; 16], &fragment_block(&[]), true).unwrap();
        let expected = depth.then(|| vec![0.5]);
        assert_eq!(outputs.get(&DEPTH), expected.as_ref());
    }
    // `Pixel` has the depth whatever the card does with it.
    let pixel: Pixel = program.run([[0.5; 4]; 32], &[[0.0; 4]; 32], &mut Texels([None; 16]));
    assert_eq!(pixel.depth, Some(0.5));
}

#[test]
fn spirv_val_accepts_the_modules() {
    let found = Command::new("spirv-val")
        .arg("--version")
        .stdout(Stdio::null())
        .status();
    if found.is_err() {
        eprintln!("SKIPPED: spirv-val (SPIRV-Tools) is not installed");
        return;
    }
    let mut random = Random(0x1234_5678_9abc_def1);
    let mut modules = Vec::new();
    let host = Host { keeps_nan: true };
    for &opcode in VectorOpcode::ALL {
        modules.push(vertex(&vector_program(opcode), &vertex_interface(), host));
    }
    for &opcode in MathOpcode::ALL {
        modules.push(vertex(&math_program(opcode), &vertex_interface(), host));
    }
    let interface = VertexInterface {
        clip_planes: 0x3f,
        point_size: PointSize::Output(1),
        position: Position::Window {
            reciprocal_w: true,
            divided: true,
        },
        ..vertex_interface()
    };
    for _ in 0..20 {
        let steps = random.steps(0);
        modules.push(vertex(&VertexProgram { steps }, &interface, host));
    }
    let mut interface = FragmentInterface {
        alpha_test: Compare::Greater,
        ..fragment_interface()
    };
    let kinds = [TextureKind::Plane, TextureKind::Volume, TextureKind::Cube];
    for (n, kind) in kinds.into_iter().enumerate() {
        interface.textures[n] = Some(kind);
    }
    interface.registers.push((
        20,
        [
            Initial::PointS,
            Initial::PointT,
            Initial::Varying {
                index: 0,
                component: 0,
                back: Some(1),
            },
            Initial::One,
        ],
    ));
    for &color in ColorOpcode::ALL {
        for &alpha in AlphaOpcode::ALL {
            let mut program = fragment_program(&[alu(color, alpha)]);
            for &opcode in TextureOpcode::ALL {
                for texture in 0..3 {
                    program.nodes[0].textures.push(TextureInstruction {
                        opcode,
                        coordinate: 3,
                        destination: 2,
                        texture,
                    });
                }
            }
            program.nodes[0].alu[0].alpha.depth = true;
            modules.push(fragment(&program, &interface, host));
        }
    }
    let folder = std::env::temp_dir().join(format!("vblub-spirv-{}", std::process::id()));
    std::fs::create_dir_all(&folder).unwrap();
    let file = folder.join("module.spv");
    for (n, words) in modules.iter().enumerate() {
        let bytes: Vec<u8> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
        std::fs::write(&file, bytes).unwrap();
        let output = Command::new("spirv-val")
            .args(["--target-env", "vulkan1.0"])
            .arg(&file)
            .output()
            .unwrap();
        let message = String::from_utf8_lossy(&output.stderr);
        assert!(output.status.success(), "module {n}: {message}");
    }
    std::fs::remove_dir_all(&folder).unwrap();
}
