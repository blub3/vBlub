//! Draws that cover whole lines of a picture, for what cards do besides drawing.

use std::ops::Range;
use std::sync::Arc;

use super::{
    Area, Depth, DepthFormat, Draw, Fill, Input, Stencil, StencilFace, StencilOperation, Topology,
    Viewport,
};
use crate::shader::fragment::{
    AlphaOpcode, AlphaOperation, AluInstruction, Argument, Channel, ColorDestination, ColorOpcode,
    ColorOperation, Component, FragmentProgram, Modifier, Node, Register, TARGETS,
    TextureInstruction, TextureOpcode,
};
use crate::shader::vertex::{
    Address, Component as VertexComponent, Destination, DestinationFile, INPUTS, Instruction,
    OUTPUTS, SourceFile, SourceRegister, Step, VectorOpcode, VectorOperation, VectorSource,
    VertexProgram,
};
use crate::spirv::{
    Compare, FRAGMENT_BLOCK, Fog, FragmentInterface, Initial, Output, PointSize, Position,
    TEXTURE_UNITS, VERTEX_BLOCK, VertexInterface,
};

/// A draw that does this with all pixels of some lines, but has no targets yet
pub(crate) fn fill(width: u32, lines: Range<u32>, instruction: AluInstruction) -> Draw {
    let half = [width, lines.end].map(|size| size as f32 / 2.0);
    let corners = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]];
    Draw {
        topology: Topology::Triangles,
        indices: vec![0, 1, 2, 0, 2, 3],
        vertex_count: corners.len(),
        inputs: vec![Input {
            index: 0,
            values: corners.map(|[x, y]| [x, y, 0.0, 1.0]).to_vec(),
        }],
        vertex_program: Arc::new(pass_through()),
        vertex_interface: VertexInterface {
            inputs: 1,
            position: Position::Clip,
            point_size: PointSize::None,
            clip_planes: 0,
            varyings: Vec::new(),
        },
        vertex_block: vec![[0.0; 4]; VERTEX_BLOCK],
        fragment_program: Arc::new(FragmentProgram {
            nodes: vec![Node {
                textures: Vec::new(),
                alu: vec![instruction],
            }],
        }),
        fragment_interface: FragmentInterface {
            varyings: 0,
            flat: 0,
            linear: false,
            registers: Vec::new(),
            textures: [None; TEXTURE_UNITS],
            biased: 0,
            keyed: 0,
            lookups: Default::default(),
            output: Output::Color,
            targets: [false; TARGETS],
            alpha_test: Compare::Always,
            depth: false,
            float_targets: [false; TARGETS],
            fog: Fog::None,
            logic: None,
            rounded: [[0; 4]; TARGETS],
        },
        fragment_block: vec![[0.0; 4]; FRAGMENT_BLOCK],
        textures: Vec::new(),
        targets: Vec::new(),
        color_mask: [true; 4],
        blend: None,
        blend_constant: [0.0; 4],
        logic_operation: None,
        depth: None,
        stencil: None,
        viewport: Viewport {
            scale: [half[0], half[1], 1.0],
            offset: [half[0], half[1], 0.0],
        },
        depth_clip: true,
        areas: vec![Area {
            left: 0,
            top: lines.start,
            right: width,
            bottom: lines.end,
        }],
        cull_front: false,
        cull_back: false,
        front_positive: true,
        fill: [Fill::Solid; 2],
        depth_bias: [None; 2],
        line_width: 1.0,
        samples: 1,
        ignored: Vec::new(),
    }
}

/// A draw that fills the first lines of a depth buffer, and its stencils if it has any
pub(crate) fn fill_depths(buffer: Depth, lines: u32, z: f32, stencil: u8) -> Draw {
    let mut draw = fill(buffer.pitch, 0..lines, show(Register::Constant(0)));
    for input in &mut draw.inputs {
        input.values.iter_mut().for_each(|corner| corner[2] = z);
    }
    draw.color_mask = [false; 4];
    draw.depth = Some(Depth {
        compare: Compare::Always,
        write: true,
        ..buffer
    });
    let replace = StencilFace {
        compare: Compare::Always,
        fail: StencilOperation::Replace,
        depth_pass: StencilOperation::Replace,
        depth_fail: StencilOperation::Replace,
    };
    draw.stencil = matches!(
        buffer.format,
        DepthFormat::Integer24Stencil8 | DepthFormat::Stencil8Integer24
    )
    .then_some(Stencil {
        reference: stencil,
        compare_mask: 0xff,
        write_mask: 0xff,
        front: replace,
        back: replace,
    });
    draw
}

/// Without a program the vertex data are the outputs.
pub(crate) fn pass_through() -> VertexProgram {
    let steps = (0..OUTPUTS as u8).map(|index| {
        let source = VectorSource {
            register: SourceRegister {
                file: SourceFile::Input,
                index,
                address: Address::Absolute,
            },
            components: [
                VertexComponent::X,
                VertexComponent::Y,
                VertexComponent::Z,
                VertexComponent::W,
            ],
            negate: [false; 4],
        };
        Step::Execute(Instruction::Vector(VectorOperation {
            opcode: VectorOpcode::Add,
            sources: [source, VectorSource::ZERO, VectorSource::ZERO],
            destination: Destination {
                file: DestinationFile::Output,
                index,
                address: Address::Absolute,
                mask: [true; 4],
            },
        }))
    });
    const _: () = assert!(OUTPUTS <= INPUTS);
    VertexProgram {
        steps: steps.collect(),
    }
}

/// From pixels to the coordinates of a texture with this size
pub(crate) fn scale(width: u32, height: u32) -> [f32; 4] {
    [1.0 / width as f32, 1.0 / height as f32, 0.0, 0.0]
}

/// The register that begins with the place of the pixel, for `program`
pub(crate) fn position() -> (u8, [Initial; 4]) {
    let place = [Initial::WindowX, Initial::WindowY];
    (0, [place[0], place[1], Initial::Zero, Initial::One])
}

/// Neither shifts nor clamps
const PLAIN: Modifier = Modifier {
    shift: 0,
    clamp: false,
};

const COLORS: [Channel; 3] = [Channel::Red, Channel::Green, Channel::Blue];

const NO_ALPHA: AlphaOperation = AlphaOperation {
    opcode: AlphaOpcode::MultiplyAdd,
    arguments: [Argument::ZERO; 3],
    modifier: PLAIN,
    temporary: None,
    target: None,
    depth: false,
};

/// Multiplies the position in the window by the constant, looks up the texture
/// there, and does this with it.
pub(crate) fn program(last: AluInstruction) -> FragmentProgram {
    let of = |register| Argument {
        components: COLORS.map(|channel| Component::Register(register, channel)),
        ..Argument::ZERO
    };
    let place = AluInstruction {
        color_presubtract: None,
        alpha_presubtract: None,
        color: ColorOperation {
            opcode: ColorOpcode::MultiplyAdd,
            arguments: [
                of(Register::Temporary(0)),
                of(Register::Constant(0)),
                Argument::ZERO,
            ],
            modifier: PLAIN,
            temporary: Some(ColorDestination {
                index: 0,
                mask: [true; 3],
            }),
            target: None,
        },
        alpha: NO_ALPHA,
    };
    FragmentProgram {
        nodes: vec![
            Node {
                textures: Vec::new(),
                alu: vec![place],
            },
            Node {
                textures: vec![TextureInstruction {
                    opcode: TextureOpcode::Load,
                    coordinate: 0,
                    destination: 0,
                    texture: 0,
                }],
                alu: vec![last],
            },
        ],
    }
}

/// Makes red the depth of the pixel.
pub(crate) fn show_depth(register: Register) -> AluInstruction {
    let shown = show(register);
    AluInstruction {
        color: ColorOperation {
            target: None,
            ..shown.color
        },
        alpha: AlphaOperation {
            arguments: [
                Argument {
                    components: [Component::Register(register, Channel::Red)],
                    ..Argument::ZERO
                },
                shown.alpha.arguments[1],
                Argument::ZERO,
            ],
            depth: true,
            ..NO_ALPHA
        },
        ..shown
    }
}

/// Makes a register the color of the pixel.
pub(crate) fn show(register: Register) -> AluInstruction {
    AluInstruction {
        color_presubtract: None,
        alpha_presubtract: None,
        color: ColorOperation {
            opcode: ColorOpcode::MultiplyAdd,
            arguments: [
                Argument {
                    components: COLORS.map(|channel| Component::Register(register, channel)),
                    ..Argument::ZERO
                },
                Argument {
                    components: [Component::One; 3],
                    ..Argument::ZERO
                },
                Argument::ZERO,
            ],
            modifier: PLAIN,
            temporary: None,
            target: Some(ColorDestination {
                index: 0,
                mask: [true; 3],
            }),
        },
        alpha: AlphaOperation {
            arguments: [
                Argument {
                    components: [Component::Register(register, Channel::Alpha)],
                    ..Argument::ZERO
                },
                Argument {
                    components: [Component::One],
                    ..Argument::ZERO
                },
                Argument::ZERO,
            ],
            target: Some(0),
            ..NO_ALPHA
        },
    }
}
