//! The generated shaders on a real device against the reference interpreters
//!
//! Each case is one pixel: a point, whose values go through the pipeline as they
//! are.

mod device;
#[path = "../../radeon/tests/raster/mod.rs"]
mod raster;
#[path = "../../radeon/tests/shaders/mod.rs"]
mod shaders;

use std::sync::Arc;

use device::{Contents, gpu};
use shaders::random::Random;
use shaders::*;
use vblub_radeon::draw::{
    Area, ColorFormat, Draw, Fill, Input, Layout, MicroTiling, Swap, Target, Topology, Viewport,
};
use vblub_radeon::shader::Textures;
use vblub_radeon::shader::fragment::{
    AlphaOpcode, Channel, ColorDestination, ColorOpcode, FragmentProgram, Register,
};
use vblub_radeon::shader::precision::Tolerance;
use vblub_radeon::shader::vertex::{
    Instruction, MathOpcode, Step, VectorOpcode, VectorOperation, VectorSource, VertexProgram,
};
use vblub_radeon::spirv::{
    Clamp, Compare, FRAGMENT_ALPHA, FRAGMENT_BLOCK, Fog, FragmentInterface, Initial, Output,
    PointSize, Position, VERTEX_BLOCK, VERTEX_PIXEL, VERTEX_POINT, Varying, VertexInterface,
};
use vblub_radeon_vulkan::{Gpu, Renderer};

type Vector = [f32; 4];

/// The input with the place of the point
const PLACE: usize = 15;
/// Inputs that are there
const INPUTS: usize = 16;
/// In pixels that no point covers
const UNTOUCHED: Vector = [-12345.0; 4];

/// Clip coordinates of the middle of a pixel in a line of `count`
fn place(n: usize, count: usize) -> Vector {
    [(2 * n + 1) as f32 / count as f32 - 1.0, 0.0, 0.5, 1.0]
}

fn copy_vector(from: u8, to: u8) -> Instruction {
    Instruction::Vector(VectorOperation {
        // Adding zero would change a negative zero.
        opcode: VectorOpcode::Maximum,
        sources: [input(from), input(from), VectorSource::ZERO],
        destination: output(to),
    })
}

fn vertex_interface(outputs: std::ops::Range<u8>) -> VertexInterface {
    VertexInterface {
        inputs: (1 << INPUTS) - 1,
        position: Position::Clip,
        point_size: PointSize::Uniform,
        clip_planes: 0,
        varyings: outputs
            .map(|output| Varying {
                output,
                color: Clamp::None,
                alpha: Clamp::None,
            })
            .collect(),
    }
}

/// Register n from varying n
fn fragment_interface(varyings: u8) -> FragmentInterface {
    let register = |index| {
        [0, 1, 2, 3].map(|component| Initial::Varying {
            index,
            component,
            back: None,
        })
    };
    FragmentInterface {
        varyings,
        flat: u16::MAX,
        linear: false,
        registers: (0..varyings).map(|n| (n, register(n))).collect(),
        textures: [None; 16],
        biased: 0,
        keyed: 0,
        lookups: Default::default(),
        output: Output::Color,
        targets: [true; 4],
        alpha_test: Compare::Always,
        depth: false,
        float_targets: [true; 4],
        fog: Fog::None,
        logic: None,
        rounded: Default::default(),
    }
}

/// A line of pixels with four targets of floats
struct Canvas {
    renderer: Renderer,
    width: usize,
}

impl Canvas {
    fn new(gpu: Gpu, width: usize) -> Self {
        Self {
            renderer: Renderer::new(gpu).unwrap(),
            width,
        }
    }

    /// The four targets of every pixel
    fn draw(
        &mut self,
        (vertex_program, vertex_interface): (&VertexProgram, &VertexInterface),
        (fragment_program, fragment_interface): (&FragmentProgram, &FragmentInterface),
        constants: [&[Vector]; 2],
        vertices: &[[Vector; INPUTS]],
    ) -> Vec<[Vector; 4]> {
        let width = self.width as f32;
        let mut vertex_block = vec![[0.0; 4]; VERTEX_BLOCK];
        vertex_block[..constants[0].len()].copy_from_slice(constants[0]);
        vertex_block[VERTEX_POINT] = [1.0; 4];
        vertex_block[VERTEX_PIXEL] = [2.0 / width, 2.0, 0.0, 0.0];
        let mut fragment_block = vec![[0.0; 4]; FRAGMENT_BLOCK];
        fragment_block[..constants[1].len()].copy_from_slice(constants[1]);
        let input = |index: usize| Input {
            index: index as u8,
            values: vertices.iter().map(|inputs| inputs[index]).collect(),
        };
        let target = |index: u8| Target {
            index,
            address: u32::from(index) * 4096,
            pitch: 64,
            format: ColorFormat::Argb32323232,
            float: true,
            components: [Channel::Red, Channel::Green, Channel::Blue, Channel::Alpha],
            signed: [false; 4],
            layout: Layout {
                macro_tiled: false,
                micro_tiled: MicroTiling::Linear,
                swap: Swap::None,
            },
        };
        let draw = Draw {
            topology: Topology::Points,
            indices: (0..vertices.len() as u32).collect(),
            vertex_count: vertices.len(),
            inputs: (0..INPUTS).map(input).collect(),
            vertex_program: Arc::new(vertex_program.clone()),
            vertex_interface: vertex_interface.clone(),
            vertex_block,
            fragment_program: Arc::new(fragment_program.clone()),
            fragment_interface: fragment_interface.clone(),
            fragment_block,
            textures: Vec::new(),
            targets: [0, 1, 2, 3].map(target).to_vec(),
            color_mask: [true; 4],
            blend: None,
            blend_constant: [0.0; 4],
            logic_operation: None,
            depth: None,
            stencil: None,
            viewport: Viewport {
                scale: [width / 2.0, 0.5, 1.0],
                offset: [width / 2.0, 0.5, 0.0],
            },
            depth_clip: true,
            areas: vec![Area {
                left: 0,
                top: 0,
                right: self.width as u32,
                bottom: 1,
            }],
            cull_front: false,
            cull_back: false,
            front_positive: true,
            fill: [Fill::Solid; 2],
            depth_bias: [None; 2],
            line_width: 1.0,
            samples: 1,
            ignored: Vec::new(),
        };
        let mut memory = raster::Memory::default();
        let untouched: Vec<u8> = UNTOUCHED.iter().flat_map(|v| v.to_le_bytes()).collect();
        let place = |n: usize, x: usize| (n * 4096 + x * 16) as u32;
        for n in 0..4 {
            memory.write_all(place(n, 0), &untouched.repeat(self.width));
        }
        self.renderer
            .draw(&draw, &mut Contents(&mut memory))
            .unwrap();
        let color = |n, x| {
            let mut bytes = [[0; 4]; 4];
            memory.read_all(place(n, x), bytes.as_flattened_mut());
            bytes.map(f32::from_le_bytes)
        };
        let pixels = (0..self.width).map(|x| [0, 1, 2, 3].map(|n| color(n, x)));
        pixels.collect()
    }
}

/// Runs a program with several inputs and compares outputs 1 to 15. Output 0 is
/// the place of the point. Returns what is wrong.
fn compare_vertex(
    canvas: &mut Canvas,
    program: &VertexProgram,
    inputs: &[[Vector; INPUTS]],
    constants: &[Vector],
    tolerance: Tolerance,
) -> Vec<String> {
    let mut program = program.clone();
    let steps = &mut program.steps;
    steps.push(Step::Execute(copy_vector(PLACE as u8, 0)));
    let mut inputs = inputs.to_vec();
    for (n, inputs) in inputs.iter_mut().enumerate() {
        inputs[PLACE] = place(n, canvas.width);
    }
    // Target n shows varying n.
    let mut show = alu(ColorOpcode::Maximum, AlphaOpcode::Maximum);
    let show = [0, 1, 2, 3].map(|n| {
        show.color.arguments = [color_argument(Register::Temporary(n)); 3];
        show.alpha.arguments = [alpha_argument(Register::Temporary(n)); 3];
        show.color.target = Some(ColorDestination {
            index: n,
            mask: [true; 3],
        });
        show.alpha.target = Some(n);
        show
    });
    let show = fragment_program(&show);
    let mut faults = Vec::new();
    for first in [0, 4, 8, 12] {
        let interface = vertex_interface(first..first + 4);
        let pixels = canvas.draw(
            (&program, &interface),
            (&show, &fragment_interface(4)),
            [constants, &[]],
            &inputs,
        );
        for (inputs, pixel) in inputs.iter().zip(pixels) {
            let mut all = [[0.0; 4]; 32];
            all[..INPUTS].copy_from_slice(inputs);
            let expected = program.run(&all, constants);
            // The program may have changed the input with the place.
            if expected[0] != inputs[PLACE] {
                continue;
            }
            for (n, actual) in (usize::from(first)..).zip(pixel) {
                let mut pairs = expected[n].into_iter().zip(actual);
                if !pairs.all(|(e, a)| tolerance.accepts(e, a)) {
                    faults.push(format!(
                        "output {n}: {:?}, not {actual:?}\n{program}{inputs:?}",
                        expected[n]
                    ));
                }
            }
        }
    }
    faults
}

struct NoTextures;

impl Textures for NoTextures {
    fn sample(&mut self, _: u8, _: [f32; 3], _: f32) -> Vector {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// The same for a fragment program that starts with values in registers 0 to 7
fn compare_fragment(
    canvas: &mut Canvas,
    program: &FragmentProgram,
    values: &[[Vector; 8]],
    constants: &[Vector; 32],
    [color, alpha]: [Tolerance; 2],
) -> Vec<String> {
    let steps: Vec<_> = (0..8).map(|n| copy_vector(n, n + 1)).collect();
    let mut pass = vertex_program(&steps);
    pass.steps.push(Step::Execute(copy_vector(PLACE as u8, 0)));
    let vertices: Vec<_> = values
        .iter()
        .enumerate()
        .map(|(n, values)| {
            let mut inputs = [[0.0; 4]; INPUTS];
            inputs[..8].copy_from_slice(values);
            inputs[PLACE] = place(n, canvas.width);
            inputs
        })
        .collect();
    let pixels = canvas.draw(
        (&pass, &vertex_interface(1..9)),
        (program, &fragment_interface(8)),
        [&[], constants],
        &vertices,
    );
    let mut faults = Vec::new();
    for (values, actual) in values.iter().zip(pixels) {
        let mut registers = [[0.0; 4]; 32];
        registers[..8].copy_from_slice(values);
        let expected = program.run(registers, constants, &mut NoTextures);
        let fits = if expected.killed {
            actual == [UNTOUCHED; 4]
        } else {
            expected.targets.iter().zip(&actual).all(|(e, a)| {
                (0..3).all(|c| color.accepts(e[c], a[c])) && alpha.accepts(e[3], a[3])
            })
        };
        if !fits {
            faults.push(format!("{expected:?}, not {actual:?}\n{program}{values:?}"));
        }
    }
    faults
}

#[track_caller]
fn assert_none(faults: &[String]) {
    let first: Vec<_> = faults.iter().take(5).map(String::as_str).collect();
    assert!(
        faults.is_empty(),
        "{} faults\n{}",
        faults.len(),
        first.join("\n\n")
    );
}

#[test]
fn every_vector_opcode() {
    let Some(gpu) = gpu() else { return };
    let mut canvas = Canvas::new(gpu, 1);
    let mut faults = Vec::new();
    for (opcode, operands, _) in VECTOR_CASES {
        let mut program = vector_program(*opcode);
        if let Step::Execute(Instruction::Vector(operation)) = &mut program.steps[0] {
            operation.destination = output(1);
        }
        let mut inputs = [[0.0; 4]; INPUTS];
        inputs[..3].copy_from_slice(operands);
        let tolerance = opcode.tolerance();
        faults.extend(compare_vertex(
            &mut canvas,
            &program,
            &[inputs],
            &[],
            tolerance,
        ));
    }
    assert_none(&faults);
}

#[test]
fn every_math_opcode() {
    let Some(gpu) = gpu() else { return };
    let mut canvas = Canvas::new(gpu, 1);
    let mut faults = Vec::new();
    for (opcode, operands, _) in MATH_CASES {
        let mut program = math_program(*opcode);
        if let Step::Execute(Instruction::Math(operation)) = &mut program.steps[0] {
            operation.destination = output(1);
        }
        let mut inputs = [[0.0; 4]; INPUTS];
        inputs[..3].copy_from_slice(&operands.map(|x| [x; 4]));
        let tolerance = opcode.tolerance();
        faults.extend(compare_vertex(
            &mut canvas,
            &program,
            &[inputs],
            &[],
            tolerance,
        ));
    }
    assert_none(&faults);
}

#[test]
fn every_color_opcode() {
    let Some(gpu) = gpu() else { return };
    let mut canvas = Canvas::new(gpu, 1);
    let mut faults = Vec::new();
    for (opcode, operands, _) in COLOR_CASES {
        let program = fragment_program(&[alu(*opcode, AlphaOpcode::Minimum)]);
        let mut values = [[0.0; 4]; 8];
        values[..3].copy_from_slice(operands);
        let tolerance = [opcode.tolerance(), Tolerance::EXACT];
        let constants = [[0.0; 4]; 32];
        let found = compare_fragment(&mut canvas, &program, &[values], &constants, tolerance);
        faults.extend(found);
    }
    assert_none(&faults);
}

#[test]
fn every_alpha_opcode() {
    let Some(gpu) = gpu() else { return };
    let mut canvas = Canvas::new(gpu, 1);
    let mut faults = Vec::new();
    for (opcode, operands, _) in ALPHA_CASES {
        let program = fragment_program(&[alu(ColorOpcode::FromAlpha, *opcode)]);
        let mut values = [[0.0; 4]; 8];
        values[..3].copy_from_slice(&operands.map(|a| [0.0, 0.0, 0.0, a]));
        let tolerance = [opcode.tolerance(); 2];
        let constants = [[0.0; 4]; 32];
        let found = compare_fragment(&mut canvas, &program, &[values], &constants, tolerance);
        faults.extend(found);
    }
    assert_none(&faults);
}

/// Replaces the operations that Vulkan does not calculate exactly. After a few
/// more, their errors could be of any size.
fn make_exact(steps: &mut [Step]) {
    for step in steps {
        match step {
            Step::Loop(inner) => make_exact(&mut inner.body),
            Step::Execute(Instruction::Math(math) | Instruction::Dual(_, math)) => {
                if math.opcode.tolerance() != Tolerance::EXACT {
                    math.opcode = MathOpcode::Multiply;
                }
            }
            Step::Execute(Instruction::Vector(_)) => {}
        }
    }
}

#[test]
fn random_vertex_programs() {
    let Some(gpu) = gpu() else { return };
    let mut canvas = Canvas::new(gpu, 16);
    let mut random = Random(0x9e37_79b9_7f4a_7c15);
    let mut faults = Vec::new();
    for _ in 0..40 {
        let mut program = random.vertex_program();
        make_exact(&mut program.steps);
        let inputs: Vec<_> = (0..16).map(|_| random.values()).collect();
        let constants = random.values::<12>();
        let exact = Tolerance::EXACT;
        faults.extend(compare_vertex(
            &mut canvas,
            &program,
            &inputs,
            &constants,
            exact,
        ));
    }
    assert_none(&faults);
}

#[test]
fn random_fragment_programs() {
    let Some(gpu) = gpu() else { return };
    let mut canvas = Canvas::new(gpu, 16);
    let mut random = Random(0x2545_f491_4f6c_dd1d);
    let mut faults = Vec::new();
    for _ in 0..300 {
        let mut program = random.fragment_program();
        for instruction in program.nodes.iter_mut().flat_map(|node| &mut node.alu) {
            if instruction.alpha.opcode.tolerance() != Tolerance::EXACT {
                instruction.alpha.opcode = AlphaOpcode::MultiplyAdd;
            }
        }
        let values: Vec<_> = (0..16).map(|_| random.values()).collect();
        let constants = random.values();
        let exact = [Tolerance::EXACT; 2];
        faults.extend(compare_fragment(
            &mut canvas,
            &program,
            &values,
            &constants,
            exact,
        ));
    }
    assert_none(&faults);
}

#[test]
fn the_alpha_test_drops_pixels() {
    let Some(gpu) = gpu() else { return };
    let mut canvas = Canvas::new(gpu, 3);
    let program = fragment_program(&[alu(ColorOpcode::Maximum, AlphaOpcode::Maximum)]);
    let mut interface = fragment_interface(1);
    interface.alpha_test = Compare::Greater;
    let mut constants = [[0.0; 4]; FRAGMENT_BLOCK];
    constants[FRAGMENT_ALPHA] = [128.0; 4];
    let mut pass = vertex_program(&[copy_vector(0, 1)]);
    pass.steps.push(Step::Execute(copy_vector(PLACE as u8, 0)));
    let alphas = [127.0, 128.0, 129.0].map(|alpha| [0.25, 0.5, 0.75, alpha / 255.0]);
    let vertices = [0, 1, 2].map(|n| {
        let mut inputs = [[0.0; 4]; INPUTS];
        (inputs[0], inputs[PLACE]) = (alphas[n], place(n, 3));
        inputs
    });
    let pixels = canvas.draw(
        (&pass, &vertex_interface(1..2)),
        (&program, &interface),
        [&[], &constants],
        &vertices,
    );
    let first: Vec<_> = pixels.iter().map(|targets| targets[0]).collect();
    assert_eq!(first, [UNTOUCHED, UNTOUCHED, alphas[2]]);
}
