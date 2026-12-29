//! From register values to draws. The numbers are from the R3xx guide.

mod shaders;
mod stream;

use std::sync::Arc;

use shaders::machine::{Machine, POSITION, Place as At, VERTEX_INDEX};
use stream::*;
use vblub_radeon::card::Event;
use vblub_radeon::draw::*;
use vblub_radeon::r300::Card;
use vblub_radeon::r300::registers as r;
use vblub_radeon::shader::fragment::Channel;
use vblub_radeon::spirv::{
    self, Clamp, Compare, FRAGMENT_ALPHA, Initial, PointSize, Position, TextureKind, VERTEX_POINT,
};

/// The draw of a triangle after more register writes
fn with(more: &[Vec<u32>]) -> Draw {
    triangle_with(more).draw()
}

fn reserved(register: &'static str, value: u32) -> DrawError {
    DrawError::Reserved { register, value }
}

const LINEAR: Layout = Layout {
    macro_tiled: false,
    micro_tiled: MicroTiling::Linear,
    swap: Swap::None,
};

#[test]
fn a_plain_triangle() {
    let draw = with(&[]);
    assert_eq!(draw.topology, Topology::Triangles);
    assert_eq!(draw.vertex_program.to_string().lines().count(), 2);
    assert_eq!(draw.vertex_interface.inputs, 0b11);
    assert_eq!(draw.vertex_interface.position, Position::ClipSymmetric);
    let area = Area {
        left: 0,
        top: 0,
        right: 640,
        bottom: 480,
    };
    assert_eq!(draw.areas, [area]);
    let target = Target {
        index: 0,
        address: 0x8_0000,
        pitch: 640,
        format: ColorFormat::Argb8888,
        float: false,
        components: [Channel::Blue, Channel::Green, Channel::Red, Channel::Alpha],
        signed: [false; 4],
        layout: LINEAR,
    };
    assert_eq!(draw.targets, [target]);
    assert_eq!(draw.fragment_interface.targets, [true, false, false, false]);
    assert_eq!(draw.color_mask, [true; 4]);
    assert_eq!(draw.fill, [Fill::Solid; 2]);
    assert_eq!((draw.blend, draw.logic_operation), (None, None));
    assert_eq!((draw.depth, draw.stencil), (None, None));
    assert_eq!((draw.cull_front, draw.cull_back), (false, false));
    assert_eq!(draw.depth_bias, [None, None]);
    assert!(!draw.front_positive && draw.depth_clip && draw.textures.is_empty());
    assert_eq!(draw.fragment_interface.alpha_test, Compare::Always);
    assert_eq!(draw.ignored, [""; 0]);
}

/// Pixels and depth of a vertex, from the generated module and the viewport
fn place(draw: &Draw, vertex: usize) -> ([f32; 3], f32) {
    let words = spirv::vertex(
        &draw.vertex_program,
        &draw.vertex_interface,
        spirv::Host::default(),
    );
    let input = |place| match place {
        At::Location(n) => {
            let input = draw.inputs.iter().find(|i| u32::from(i.index) == n);
            input.unwrap().values[vertex].map(f32::to_bits).to_vec()
        }
        VERTEX_INDEX => vec![0],
        _ => draw
            .vertex_block
            .as_flattened()
            .iter()
            .map(|v| v.to_bits())
            .collect(),
    };
    let outputs = Machine::new(&words)
        .run(&input, &mut |_, _, _| panic!())
        .unwrap();
    let [x, y, z, w] = outputs[&POSITION][..] else {
        panic!()
    };
    let Viewport { scale, offset } = draw.viewport;
    let pixel = [0, 1, 2].map(|n| [x, y, z][n] / w * scale[n] + offset[n]);
    (pixel, w)
}

fn close(a: [f32; 3], b: [f32; 3]) {
    let near = a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-3);
    assert!(near, "{a:?} {b:?}");
}

#[test]
fn positions_end_up_in_the_right_place() {
    // X is the vertex's number, y 0.5, z 0.25 and w 1.
    close(place(&with(&[]), 1).0, [640.0, 120.0, 0.625]);
    // The card's clip space can be the one of Direct3D, with the same viewport.
    let direct = with(&[set(r::VAP_CNTL_STATUS, &[1 << 22])]);
    assert_eq!(direct.vertex_interface.position, Position::Clip);
    close(place(&direct, 1).0, [640.0, 120.0, 0.625]);

    // Without the viewport, w is still the divisor.
    let vertex = floats([10.0, 20.0, 0.5, 2.0, 0.0, 0.0, 0.0, 0.0]);
    let draw = |more: &[Vec<u32>]| {
        let body = [vec![control(1, EMBEDDED, 1)], vertex.to_vec()].concat();
        run(&[setup(), more.concat(), operation(0x35, &body)].concat()).draw()
    };
    close(
        place(&draw(&[set(r::VAP_VTE_CNTL, &[0x400])]), 0).0,
        [5.0, 10.0, 0.25],
    );
    // Window coordinates with 1/w
    let window = draw(&[set(r::VAP_VTE_CNTL, &[0x300])]);
    assert_eq!(place(&window, 0), ([10.0, 20.0, 0.5], 0.5));
    // The same before the division
    let window = draw(&[set(r::VAP_VTE_CNTL, &[0])]);
    assert_eq!(place(&window, 0), ([20.0, 40.0, 1.0], 0.5));
    // With w, and moved by GA_OFFSET, in 1/12 pixels: 1 and -0.5
    let offset = set(r::GA_OFFSET, &[12 | 0xfffa << 16]);
    let window = draw(&[set(r::VAP_VTE_CNTL, &[0x700]), offset]);
    let (pixel, w) = place(&window, 0);
    close(pixel, [11.0, 19.5, 0.5]);
    assert_eq!(w, 2.0);
    // The viewport applies to them as well, in full.
    let window = draw(&[set(r::VAP_VTE_CNTL, &[0x73f])]);
    close(place(&window, 0).0, [3520.0, -4560.0, 0.75]);

    let error = triangle_with(&[set(r::VAP_VTE_CNTL, &[0x43f | 1 << 8])]).error();
    assert!(matches!(error, DrawError::Unsupported(_)));
}

/// Without a vertex program, color 0 is input 2.
#[test]
fn vertices_can_bypass_the_program() {
    let draw = with(&[
        set(r::VAP_CNTL_STATUS, &[1 << 8]),
        set(r::VAP_PROG_STREAM_CNTL, &[3 | (3 | 2 << 8 | LAST) << 16]),
        set(r::VAP_CLIP_CNTL, &[0x3f]),
    ]);
    assert_eq!(draw.vertex_interface.varyings[0].output, 2);
    assert_eq!(draw.vertex_interface.clip_planes, 0);
    let inputs = [[7.0; 4]; 32];
    assert_eq!(draw.vertex_program.run(&inputs, &[])[2], [7.0; 4]);
    close(place(&draw, 1).0, [640.0, 120.0, 0.625]);
}

/// Reads a single element of a vertex.
fn element(control_bits: u32, extended: u32, method: u32, data: &[u32]) -> [f32; 4] {
    let stream = [
        setup(),
        set(r::VAP_PROG_STREAM_CNTL, &[control_bits | LAST]),
        set(r::VAP_PROG_STREAM_CNTL_EXT, &[extended]),
        set(r::VAP_PSC_SGN_NORM_CNTL, &[method]),
        set(r::VAP_VTX_SIZE, &[data.len() as u32]),
        operation(0x35, &[&[control(1, EMBEDDED, 1)], data].concat()),
    ];
    run(&stream.concat()).draw().inputs[0].values[0]
}

#[test]
fn every_vertex_format() {
    const SIGNED: u32 = 1 << 14;
    const NORMAL: u32 = 1 << 15;
    let data = floats([1.5, 2.5, 3.5, 4.5]);
    let bytes = [0xff80_7f01];
    let shorts = [0x8000_7fff, 0xffff_0001];
    let cases: [(u32, &[u32], [f32; 4]); 16] = [
        (0, &data, [1.5, 0.0, 0.0, 1.0]),
        (1, &data, [1.5, 2.5, 0.0, 1.0]),
        (2, &data, [1.5, 2.5, 3.5, 1.0]),
        (3, &data, [1.5, 2.5, 3.5, 4.5]),
        (4, &bytes, [1.0, 127.0, 128.0, 255.0]),
        (4 | SIGNED, &bytes, [1.0, 127.0, -128.0, -1.0]),
        (4 | NORMAL, &[0xff00_3300], [0.0, 0.2, 0.0, 1.0]),
        (5, &bytes, [128.0, 127.0, 1.0, 255.0]),
        (6, &shorts, [32767.0, 32768.0, 0.0, 1.0]),
        (6 | SIGNED, &shorts, [32767.0, -32768.0, 0.0, 1.0]),
        (7 | SIGNED, &shorts, [32767.0, -32768.0, 1.0, -1.0]),
        (8, &[0xffff_fc01], [1.0, 1023.0, 1023.0, 1.0]),
        (8 | SIGNED, &[0x1ff0_0801], [1.0, 2.0, 511.0, 1.0]),
        (8 | SIGNED, &[0x2000_07ff], [-1.0, 1.0, -512.0, 1.0]),
        (9, &[1 << 22 | 2 << 11 | 3], [3.0, 2.0, 1.0, 1.0]),
        (9 | SIGNED, &[0x8020_0400], [-1024.0, -1024.0, -512.0, 1.0]),
    ];
    for (format, data, expected) in cases {
        assert_eq!(element(format, PLAIN, 0, data), expected, "{format:#x}");
    }
    // The three ways to make -1 to 1 of signed numbers
    let signed = |method| element(4 | SIGNED | NORMAL, PLAIN, method, &[0x7f00_8180]);
    assert_eq!(signed(0), [-128.0 / 127.0, -1.0, 0.0, 1.0]);
    assert_eq!(signed(1), [-1.0, -1.0, 0.0, 1.0]);
    assert_eq!(signed(2), [-1.0, -253.0 / 255.0, 1.0 / 255.0, 1.0]);
    // Swizzle w, one, zero, x, and without writing y
    let swizzle = 3 | 5 << 3 | 4 << 6 | 0xd << 12;
    assert_eq!(element(3, swizzle, 0, &data), [4.5, 0.0, 0.0, 1.5]);
}

#[test]
fn elements_skip_words_and_share_inputs() {
    // X and y, a word to skip, then z and w of the same input
    let xy = 1 | 1 << 4;
    let zw = 1 | LAST;
    let low = PLAIN & 0xfff | 3 << 12;
    // The components are x and y of what is read.
    let high = 1 << 9 | 0xc << 12;
    let draw = with(&[
        set(r::VAP_PROG_STREAM_CNTL, &[xy | zw << 16]),
        set(r::VAP_PROG_STREAM_CNTL_EXT, &[low | high << 16]),
    ]);
    assert_eq!(draw.inputs.len(), 1);
    assert_eq!(draw.inputs[0].values[2], [2.0, 0.5, 1.0, 2.0 / 256.0]);

    let error = triangle_with(&[set(r::VAP_PROG_STREAM_CNTL, &[LAST | 12])]).error();
    assert_eq!(error, reserved("VAP_PROG_STREAM_CNTL", 12));
    let endless = triangle_with(&[set(r::VAP_PROG_STREAM_CNTL, &[0; 8])]).error();
    assert!(matches!(endless, DrawError::Unsupported(_)));
}

fn varying(index: u8, back: Option<u8>) -> [Initial; 4] {
    [0, 1, 2, 3].map(|component| Initial::Varying {
        index,
        component,
        back,
    })
}

#[test]
fn colors_and_textures_reach_the_registers() {
    use Initial::{One, Zero};
    let draw = with(&[
        // Colors 0 and 2, two components of texture 1, four of texture 3
        set(r::VAP_OUT_VTX_FMT_0, &[0b1011, 2 << 3 | 4 << 9]),
        // Color 0 flat, color 2 smooth
        set(r::GA_COLOR_CONTROL, &[0x5 | 0xa << 8]),
        // Not limited for rgb, limited for alpha
        set(r::GA_ROUND_MODE, &[1 << 4]),
        set(r::RS_COUNT, &[6 | 2 << 7, 2]),
        // Source 0: component 1, zero, one, component 0 from the second on;
        // color 1 as rgb1
        // Source 1: components from the third on; color 0 as 000a
        set(
            r::RS_IP,
            &[
                1 << 6 | 2 << 9 | 1 << 13 | 4 << 16 | 5 << 19,
                2 | 4 << 9 | 1 << 16 | 2 << 19 | 3 << 22,
            ],
        ),
        set(
            r::RS_INST,
            &[
                // Texture from source 1 to register 4
                1 | 1 << 3 | 4 << 6,
                // From source 0 to 5, and its color to 6
                1 << 3 | 5 << 6 | 1 << 14 | 6 << 17,
                // Color from source 1 to 7
                1 << 11 | 1 << 14 | 7 << 17,
            ],
        ),
    ]);
    let varyings = &draw.vertex_interface.varyings;
    let outputs: Vec<_> = varyings
        .iter()
        .map(|v| (v.output, v.color, v.alpha))
        .collect();
    assert_eq!(
        outputs,
        [
            (1, Clamp::Eight, Clamp::One),
            (2, Clamp::Eight, Clamp::One),
            (3, Clamp::None, Clamp::None),
            (4, Clamp::None, Clamp::None),
        ]
    );
    let interface = &draw.fragment_interface;
    assert_eq!((interface.varyings, interface.flat), (4, 0b0001));
    let [first, second] = [2, 3].map(|n| varying(n, None));
    let [r, g, b, _] = varying(1, None);
    assert_eq!(
        interface.registers,
        [
            (4, second),
            (5, [first[1], Zero, One, first[0]]),
            (6, [r, g, b, One]),
            (7, [Zero, Zero, Zero, varying(0, None)[3]]),
        ]
    );
}

#[test]
fn back_faces_have_their_own_colors() {
    let colors = |count: u32| {
        let draw = with(&[
            set(r::VAP_OUT_VTX_FMT_0, &[0b11111]),
            set(r::RS_COUNT, &[count << 7, 1]),
            set(r::RS_IP, &[0, 1 << 6]),
            set(r::RS_INST, &[1 << 14, 1 << 11 | 1 << 14 | 1 << 17]),
        ]);
        draw.fragment_interface.registers
    };
    assert_eq!(
        colors(2),
        [(0, varying(0, Some(2))), (1, varying(1, Some(3)))]
    );
    assert_eq!(colors(4), [(0, varying(0, None)), (1, varying(1, None))]);
}

#[test]
fn points() {
    let points = |more: &[Vec<u32>]| {
        let draw = embedded(1, 3);
        run(&[setup(), more.concat(), draw].concat()).draw()
    };
    // In units of 1/6 pixel: 4 pixels, from 1 to 10
    let sizes = [
        set(r::GA_POINT_SIZE, &[24 | 48 << 16]),
        set(r::GA_POINT_MINMAX, &[6 | 60 << 16]),
    ]
    .concat();
    let draw = points(std::slice::from_ref(&sizes));
    assert_eq!(draw.topology, Topology::Points);
    assert_eq!(draw.vertex_interface.point_size, PointSize::Uniform);
    // The height and the width
    assert_eq!(draw.vertex_block[VERTEX_POINT], [4.0, 1.0, 10.0, 8.0]);
    // Or 1/8
    let fine = set(r::GB_TILE_CONFIG, &[1 << 16]);
    let draw = points(&[sizes.clone(), fine]);
    assert_eq!(draw.vertex_block[VERTEX_POINT], [3.0, 0.75, 7.5, 6.0]);

    // From the program: the size comes before colors. Here it is the input for
    // the color, whose x is 0, 1/256 and 2/256.
    let own = set(r::VAP_OUT_VTX_FMT_0, &[0b11 | 1 << 16]);
    let program = vertex_program(&[copy(0, 0), copy(1, 0), copy(2, 1)]);
    let draw = points(&[sizes, own, program]);
    assert_eq!(draw.vertex_interface.point_size, PointSize::Output(1));
    assert_eq!(draw.vertex_interface.varyings[0].output, 2);
    let words = spirv::vertex(
        &draw.vertex_program,
        &draw.vertex_interface,
        spirv::Host::default(),
    );
    let input = |place| match place {
        At::Location(n) => draw.inputs[n as usize].values[2].map(f32::to_bits).to_vec(),
        // The right upper corner of any point
        VERTEX_INDEX => vec![4 * 7 + 2],
        _ => draw
            .vertex_block
            .as_flattened()
            .iter()
            .map(|v| v.to_bits())
            .collect(),
    };
    let outputs = Machine::new(&words)
        .run(&input, &mut |_, _, _| panic!())
        .unwrap();
    assert_eq!(outputs[&At::Location(1)], [1.0, 1.0, 0.0, 0.0]);

    // Texture 1 is the place on the point, between the coordinates of others.
    let sprite = [
        set(r::VAP_OUT_VTX_FMT_0, &[0b1, 4 | 4 << 6]),
        set(r::GB_ENABLE, &[1 | 1 << 18]),
        set(r::RS_COUNT, &[10, 1]),
        set(
            r::RS_IP,
            &[
                4 | 1 << 16 | 4 << 19 | 5 << 22,
                6 | 1 << 16 | 2 << 19 | 3 << 22,
            ],
        ),
        set(r::RS_INST, &[1 << 3, 1 | 1 << 3 | 1 << 6]),
        set(r::GA_POINT_S0, &floats([0.0, 1.0, 1.0, 0.0])),
    ]
    .concat();
    let draw = points(std::slice::from_ref(&sprite));
    let registers = [
        (
            0,
            [
                Initial::PointS,
                Initial::PointT,
                Initial::Zero,
                Initial::One,
            ],
        ),
        (1, varying(1, None)),
    ];
    assert_eq!(draw.fragment_interface.registers, registers);
    assert_eq!(
        draw.fragment_block[spirv::FRAGMENT_POINT],
        [0.0, 1.0, 1.0, 0.0]
    );
    // Triangles do not have such coordinates.
    let draw = with(&[sprite]);
    assert_eq!(
        draw.fragment_interface.registers[0].1[0],
        varying(1, None)[0]
    );
}

#[test]
fn constants() {
    let draw = with(&[
        set(r::VAP_PVS_VECTOR_INDX, &[512 + 255]),
        // Goes on at the first constant
        feed(r::VAP_PVS_VECTOR_DATA, &floats([1.0, 2.0, 3.0, 4.0, 5.0])),
        set(r::VAP_PVS_CONST_CNTL, &[255 | 1 << 16]),
        set(r::VAP_PVS_VECTOR_INDX, &[1025]),
        feed(r::VAP_PVS_VECTOR_DATA, &floats([0.0, 1.0, 0.0, 9.0])),
        set(r::VAP_CLIP_CNTL, &[0b10]),
        // 24 bits: 1, -2.5, the smallest number and one that counts as zero
        set(0x4c10, &[0x3f_0000, 0xc0_4000, 0x01_0000, 0x00_ffff]),
        set(r::FG_ALPHA_FUNC, &[0x80 | 4 << 8 | 1 << 11]),
    ]);
    assert_eq!(draw.vertex_block[0], [1.0, 2.0, 3.0, 4.0]);
    assert_eq!(draw.vertex_block[1], [5.0, 0.0, 0.0, 0.0]);
    let plane = draw.vertex_block[spirv::VERTEX_CLIP_PLANES + 1];
    assert_eq!(plane, [0.0, 1.0, 0.0, 9.0]);
    assert_eq!(draw.vertex_interface.clip_planes, 0b10);
    let smallest = 2.0_f32.powi(-62);
    assert_eq!(draw.fragment_block[1], [1.0, -2.5, smallest, 0.0]);
    assert_eq!(draw.fragment_block[FRAGMENT_ALPHA][0], 128.0);
    assert_eq!(draw.fragment_interface.alpha_test, Compare::Greater);
    // Constants beyond the highest are zero for the program.
    let draw = with(&[
        set(r::VAP_PVS_VECTOR_INDX, &[513]),
        feed(r::VAP_PVS_VECTOR_DATA, &floats([1.0])),
    ]);
    assert_eq!(draw.vertex_block[1], [0.0; 4]);
}

#[test]
fn blending() {
    use BlendFactor as F;
    use BlendOperation as O;
    let control = |operation: u32, source: u32, destination: u32| {
        1 | operation << 12 | source << 16 | destination << 24
    };
    let blend = |value| with(&[set(r::RB3D_BLENDCNTL, &[value])]).blend.unwrap();
    let factors = [
        (1, 32, F::Zero),
        (2, 33, F::One),
        (3, 34, F::SourceColor),
        (4, 35, F::OneMinusSourceColor),
        (5, 38, F::SourceAlpha),
        (6, 39, F::OneMinusSourceAlpha),
        (7, 40, F::DestinationAlpha),
        (8, 41, F::OneMinusDestinationAlpha),
        (9, 36, F::DestinationColor),
        (10, 37, F::OneMinusDestinationColor),
        (43, 43, F::ConstantColor),
        (44, 44, F::OneMinusConstantColor),
        (45, 45, F::ConstantAlpha),
        (46, 46, F::OneMinusConstantAlpha),
    ];
    for (one, other, factor) in factors {
        let blend = blend(control(0, one, other));
        assert_eq!(
            (blend.color.source, blend.color.destination),
            (factor, factor)
        );
        assert_eq!(blend.color, blend.alpha);
    }
    assert_eq!(
        blend(control(0, 42, 1)).color.source,
        F::SourceAlphaSaturate
    );
    let both = blend(control(0, 13, 1)).color;
    assert_eq!(
        (both.source, both.destination),
        (F::OneMinusSourceAlpha, F::SourceAlpha)
    );
    let operations = [
        (O::Add, true),
        (O::Add, false),
        (O::Subtract, true),
        (O::Subtract, false),
        (O::Minimum, false),
        (O::Maximum, false),
        (O::ReverseSubtract, true),
        (O::ReverseSubtract, false),
    ];
    for (code, expected) in operations.into_iter().enumerate() {
        let function = blend(control(code as u32, 33, 32)).color;
        assert_eq!((function.operation, function.clamp), expected);
    }

    let separate = with(&[
        set(
            r::RB3D_BLENDCNTL,
            &[
                control(0, 38, 39) | 2,
                control(4, 33, 33),
                0b0101,
                0,
                0x4000_ff80,
            ],
        ),
        set(r::RB3D_ROPCNTL, &[1 << 2 | 6 << 8]),
    ]);
    let blend = separate.blend.unwrap();
    assert_eq!(blend.color.source, F::SourceAlpha);
    assert_eq!(blend.alpha.operation, O::Minimum);
    // Blue and red
    assert_eq!(separate.color_mask, [true, false, true, false]);
    assert_eq!(separate.logic_operation, Some(6));
    let copy = with(&[set(r::RB3D_ROPCNTL, &[1 << 2 | 0xc << 8])]);
    assert_eq!(copy.logic_operation, None);

    let constant = with(&[set(r::RB3D_CONSTANT_COLOR, &[0x33ff_0066])]);
    assert_eq!(constant.blend_constant, [1.0, 0.0, 0.4, 0.2]);
    let error = triangle_with(&[set(r::RB3D_BLENDCNTL, &[control(0, 33, 42)])]).error();
    assert_eq!(error, reserved("RB3D_BLENDCNTL", 33 | 42 << 8));
}

#[test]
fn depth_and_stencil() {
    use Compare as C;
    use StencilOperation as S;
    let functions = [
        C::Never,
        C::Less,
        C::LessOrEqual,
        C::Equal,
        C::GreaterOrEqual,
        C::Greater,
        C::NotEqual,
        C::Always,
    ];
    let surface = [
        set(r::ZB_FORMAT, &[2]),
        set(
            r::ZB_DEPTHOFFSET,
            &[0x10_0000, 1024 | 1 << 16 | 1 << 17 | 2 << 19],
        ),
    ]
    .concat();
    for (code, compare) in (0..).zip(functions) {
        let depth = with(&[surface.clone(), set(r::ZB_CNTL, &[0b110, code])]).depth;
        let expected = Depth {
            address: 0x10_0000,
            pitch: 1024,
            format: DepthFormat::Integer24Stencil8,
            layout: Layout {
                macro_tiled: true,
                micro_tiled: MicroTiling::Tiled,
                swap: Swap::Bytes32,
            },
            compare,
            write: true,
        };
        assert_eq!(depth, Some(expected));
    }
    // Writing without a test does nothing.
    let stencil_only = with(&[surface.clone(), set(r::ZB_CNTL, &[0b101, 0])]);
    let depth = stencil_only.depth.unwrap();
    assert_eq!((depth.compare, depth.write), (C::Always, false));

    let operations = [
        S::Keep,
        S::Zero,
        S::Replace,
        S::IncrementClamp,
        S::DecrementClamp,
        S::Invert,
        S::IncrementWrap,
        S::DecrementWrap,
    ];
    for n in 0..8 {
        let [a, b, c, d] = [0, 1, 2, 3].map(|add| (n + add) % 8);
        let front = a << 3 | b << 6 | c << 9 | d << 12;
        let back = d << 15 | c << 18 | b << 21 | a << 24;
        let face = |[a, b, c, d]: [u32; 4]| StencilFace {
            compare: functions[a as usize],
            fail: operations[b as usize],
            depth_pass: operations[c as usize],
            depth_fail: operations[d as usize],
        };
        let words = [front | back, 0x0056_3412];
        let stencil = |control| {
            let state = set(r::ZB_CNTL, &[control, words[0], words[1]]);
            with(&[surface.clone(), state]).stencil.unwrap()
        };
        let both = stencil(1 | 1 << 4);
        assert_eq!(
            (both.front, both.back),
            (face([a, b, c, d]), face([d, c, b, a]))
        );
        assert_eq!(
            [both.reference, both.compare_mask, both.write_mask],
            [0x12, 0x34, 0x56]
        );
        let one = stencil(1);
        assert_eq!((one.front, one.back), (both.front, both.front));
    }
    let error = triangle_with(&[set(r::ZB_FORMAT, &[3]), set(r::ZB_CNTL, &[2])]).error();
    assert_eq!(error, reserved("ZB_FORMAT", 3));
}

#[test]
fn faces_lines_and_depth_offsets() {
    let draw = with(&[
        set(r::SU_CULL_MODE, &[0b110]),
        // Front faces as lines, back faces as points
        set(r::GA_POLY_MODE, &[1 | 1 << 4]),
        // 9 subpixels to each side
        set(r::GA_LINE_CNTL, &[9]),
        set(
            r::SU_POLY_OFFSET_FRONT_SCALE,
            &floats([24.0, 16_777_215.0, 6.0, 0.0]),
        ),
        set(r::SU_POLY_OFFSET_ENABLE, &[0b01]),
        set(r::VAP_CLIP_CNTL, &[1 << 16 | 0x3f]),
    ]);
    assert_eq!((draw.cull_front, draw.cull_back), (false, true));
    assert!(draw.front_positive);
    assert_eq!(draw.fill, [Fill::Lines, Fill::Points]);
    assert_eq!(draw.line_width, 1.5);
    let front = DepthBias {
        constant: 1.0,
        slope: 2.0,
    };
    assert_eq!(draw.depth_bias, [Some(front), None]);
    assert!(!draw.depth_clip);
    assert_eq!(draw.vertex_interface.clip_planes, 0);
    let back = with(&[
        set(r::SU_POLY_OFFSET_FRONT_SCALE, &floats([0.0, 0.0, 6.0, 0.0])),
        set(r::SU_POLY_OFFSET_ENABLE, &[0b10]),
    ]);
    assert_eq!(back.depth_bias[1].unwrap().slope, 0.5);
}

/// For each pixel of a small window: the areas contain it exactly once if the
/// scissor contains it and the rule allows it, and otherwise not at all.
#[test]
fn clip_rectangles() {
    const SIZE: u32 = 20;
    let mut random = Random(7);
    let mut most = 0;
    for _ in 0..200 {
        let mut rectangle = || {
            let mut sides = [0; 4].map(|_| random.next() % SIZE);
            // Most have their corners in the right order.
            if !random.next().is_multiple_of(8) {
                if sides[0] > sides[2] {
                    sides.swap(0, 2);
                }
                if sides[1] > sides[3] {
                    sides.swap(1, 3);
                }
            }
            sides
        };
        let rectangles: [[u32; 4]; 5] = [0; 5].map(|_| rectangle());
        let rule = random.next() & 0xffff;
        let corners = rectangles.map(|[x1, y1, x2, y2]| [corner(x1, y1), corner(x2, y2)]);
        let areas = with(&[
            set(r::SC_CLIP_0_A, corners[..4].as_flattened()),
            set(r::SC_CLIP_RULE, &[rule]),
            set(r::SC_SCISSOR0, &corners[4]),
        ])
        .areas;
        most = most.max(areas.len());
        for (x, y) in (0..SIZE * SIZE).map(|n| (n % SIZE, n / SIZE)) {
            let inside =
                rectangles.map(|[x1, y1, x2, y2]| (x1..=x2).contains(&x) && (y1..=y2).contains(&y));
            let flags = (0..4).fold(0, |flags, n| flags | u32::from(inside[n]) << n);
            let visible = inside[4] && rule >> flags & 1 != 0;
            let count = areas.iter().filter(|area| {
                (area.left..area.right).contains(&x) && (area.top..area.bottom).contains(&y)
            });
            assert_eq!(count.count(), usize::from(visible), "{x}, {y} {areas:?}");
        }
    }
    assert!(most > 3);
    // The sample mask can hide everything.
    let hidden = with(&[set(r::SC_SCREENDOOR, &[0])]);
    assert!(hidden.areas.is_empty() && hidden.ignored.is_empty());
    // What is left of or above the target is cut off.
    let start = 1430 | 1400 << 13;
    let areas = with(&[set(r::SC_SCISSOR0, &[start, corner(9, 4)])]).areas;
    let expected = Area {
        left: 0,
        top: 0,
        right: 10,
        bottom: 5,
    };
    assert_eq!(areas, [expected]);
}

#[test]
fn targets() {
    use ColorFormat as F;
    let formats = [
        (3, F::Argb1555),
        (4, F::Rgb565),
        (6, F::Argb8888),
        (7, F::Argb32323232),
        (9, F::I8),
        (10, F::Argb16161616),
        (13, F::Uv88),
        (15, F::Argb4444),
    ];
    for (code, format) in formats {
        let pitch = code << 21 | 3 << 19 | 2 << 17 | 256;
        let draw = with(&[
            set(r::RB3D_COLORPITCH, &[pitch]),
            // Floats with 16 bits, all components are red, C3 is signed.
            set(r::US_OUT_FMT, &[18 | 0x55 << 8 | 8 << 16]),
        ]);
        let target = draw.targets[0];
        assert_eq!((target.format, target.pitch), (format, 256));
        assert_eq!(target.components, [Channel::Red; 4]);
        assert_eq!(target.signed, [false, false, false, true]);
        assert!(target.float);
        let layout = Layout {
            macro_tiled: false,
            micro_tiled: MicroTiling::Square,
            swap: Swap::Halves32,
        };
        assert_eq!(target.layout, layout);
    }
    let error = triangle_with(&[set(r::RB3D_COLORPITCH, &[5 << 21])]).error();
    assert_eq!(error, reserved("RB3D_COLORPITCH", 5));
    // Only depth is drawn.
    let draw = with(&[set(r::US_OUT_FMT, &[15])]);
    assert!(draw.targets.is_empty());
    assert_eq!(draw.fragment_interface.targets, [false; 4]);
    // The program writes to target 2 only.
    let draw = with(&[
        set(r::US_ALU_RGB_ADDR, &[7 << 26 | 2 << 29]),
        set(r::US_ALU_ALPHA_ADDR, &[1 << 24 | 2 << 25]),
        set(r::RB3D_COLOROFFSET + 8, &[0x4000]),
    ]);
    let found: Vec<_> = draw.targets.iter().map(|t| (t.index, t.address)).collect();
    assert_eq!(found, [(2, 0x4000)]);
}

/// Makes the program load texture 3.
fn texture_state(registers: [(u32, u32); 7]) -> Vec<Vec<u32>> {
    let mut state = vec![
        set(r::US_CONFIG, &[1 << 3]),
        set(r::US_TEX_INST, &[1 << 15 | 3 << 11]),
        set(r::TX_ENABLE, &[0b1001]),
    ];
    let units = registers.map(|(register, value)| set(register + 3 * 4, &[value]));
    state.extend(units);
    state
}

#[test]
fn textures() {
    use TextureSource as T;
    let state = |format: u32| {
        texture_state([
            // Clamp to edge, mirror, clamp to border; linear, nearest, linear;
            // no filter between layers; largest level 1; 4 samples
            (
                r::TX_FILTER0,
                2 | 1 << 3 | 6 << 6 | 2 << 9 | 1 << 11 | 2 << 13 | 1 << 17 | 2 << 21,
            ),
            // -1.5 levels
            (r::TX_FILTER1, (0x400 - 48) << 3),
            (r::TX_FORMAT0, 255 | 63 << 11 | 3 << 22 | 8 << 26 | 1 << 31),
            (r::TX_FORMAT1, format),
            (r::TX_FORMAT2, 319),
            (r::TX_OFFSET, 0x2_0000 | 1 << 2 | 1 << 3 | 1),
            (r::TX_BORDER_COLOR, 0x1234_5678),
        ])
    };
    // Alpha one, red to blue components 2, 1, 0; component 1 is signed; a volume
    let format = 12 | 1 << 6 | 5 << 9 | 2 << 12 | 1 << 15 | 1 << 21 | 1 << 25;
    let draw = with(&state(format));
    let expected = Texture {
        unit: 3,
        address: 0x2_0000,
        kind: TextureKind::Volume,
        format: TextureFormat::X8Y8Z8W8,
        width: 256,
        height: 64,
        depth: 8,
        pitch: Some(320),
        levels: 9,
        faces_apart: None,
        layout: Layout {
            macro_tiled: true,
            micro_tiled: MicroTiling::Tiled,
            swap: Swap::Bytes16,
        },
        signed: [false, true, false, false],
        swizzle: [T::Component(2), T::Component(1), T::Component(0), T::One],
        gamma: true,
        yuv: YuvConversion::None,
        wrap: [Wrap::ClampToEdge, Wrap::Mirror, Wrap::ClampToBorder],
        magnify: Filter::Linear,
        minify: Filter::Nearest,
        mipmap: Some(Filter::Linear),
        layers: None,
        largest_level: 1,
        level_bias: -1.5,
        anisotropy: 4,
        border: 0x1234_5678,
    };
    assert_eq!(draw.textures, [expected]);
    let kinds = &draw.fragment_interface.textures;
    assert_eq!(draw.fragment_interface.biased, 1 << 3);
    assert_eq!(draw.fragment_block[spirv::FRAGMENT_BIASES][3], -1.5);
    assert_eq!(kinds[3], Some(TextureKind::Volume));
    assert_eq!(kinds.iter().flatten().count(), 1);

    let of = |format| with(&state(format)).textures[0];
    assert_eq!(of(2 << 25).kind, TextureKind::Cube);
    assert_eq!(of(15).format, TextureFormat::Dxt1);
    assert_eq!(of(30).format, TextureFormat::DepthFloat24);
    assert_eq!(of(20 | 1 << 22).yuv, YuvConversion::Clamped);
    let error = |format| triangle_with(&state(format)).error();
    assert_eq!(error(31), reserved("TX_FORMAT1", 31));
    assert_eq!(error(3 << 25), reserved("TX_FORMAT1", 3));

    // A texture that is off is not there, and gives opaque black.
    let mut off = state(format);
    off.push(set(r::TX_ENABLE, &[0b0111]));
    let draw = with(&off);
    assert!(draw.textures.is_empty());
    assert_eq!(draw.fragment_interface.textures, [None; 16]);
}

#[test]
fn chroma_keys_are_colors() {
    let state = |filter: u32, mode: u32, format: u32| {
        let mut state = texture_state([
            (r::TX_FILTER0, filter),
            (r::TX_FILTER1, mode),
            (r::TX_FORMAT0, 7 | 7 << 11),
            (r::TX_FORMAT1, format),
            (r::TX_FORMAT2, 0),
            (r::TX_OFFSET, 0x2_0000),
            (r::TX_BORDER_COLOR, 0),
        ]);
        state.push(set(r::TX_CHROMA_KEY + 3 * 4, &[0x33]));
        with(&state)
    };
    // As ATI's driver for Mac OS X sets it for smooth lines: one component, which
    // goes to all but alpha
    const NEAREST: u32 = 1 << 9 | 1 << 11;
    const ONLY_X: u32 = 5 << 9;
    let draw = state(NEAREST, 1, ONLY_X);
    assert_eq!(draw.ignored, [""; 0]);
    assert_eq!(draw.fragment_interface.keyed, 1 << 3);
    let color = draw.fragment_block[spirv::FRAGMENT_KEYS + 3];
    assert_eq!(color, [0.2, 0.2, 0.2, 1.0]);
    assert_eq!(state(NEAREST, 0, ONLY_X).fragment_interface.keyed, 0);

    // The other kind, mixed texels, and components that nobody sees
    let unknown = [
        (NEAREST, 2, ONLY_X),
        (NEAREST | 3 << 9, 1, ONLY_X),
        (NEAREST, 1, 3 | 5 << 9),
    ];
    for (filter, mode, format) in unknown {
        let draw = state(filter, mode, format);
        assert_eq!(draw.ignored, ["chroma keys (TX_FILTER1)"]);
        assert_eq!(draw.fragment_interface.keyed, 0);
    }
}

#[test]
fn sizes_of_textures() {
    let size = |format0: u32, format1: u32, offset: u32| {
        let draw = with(&texture_state([
            (r::TX_FORMAT0, format0),
            (r::TX_FORMAT1, format1),
            (r::TX_OFFSET, offset),
            (r::TX_FILTER0, 0),
            (r::TX_FILTER1, 0),
            (r::TX_FORMAT2, 99),
            (r::TX_BORDER_COLOR, 0),
        ]));
        draw.textures[0].size()
    };
    let dimensions = |width: u32, height: u32, levels: u32| {
        (width - 1) | ((height - 1) << 11) | ((levels - 1) << 26)
    };
    assert_eq!(size(dimensions(64, 64, 1), 12, 0), 64 * 64 * 4);
    // Lines of 100 texels
    assert_eq!(size(dimensions(64, 64, 1) | 1 << 31, 12, 0), 416 * 64);
    // Lines are at least 32 bytes long.
    assert_eq!(size(dimensions(8, 8, 4), 0, 0), 32 * (8 + 4 + 2 + 1));
    // Blocks of 4 by 4 texels with 8 bytes
    assert_eq!(size(dimensions(64, 64, 1), 15, 0), 64 * 64 / 2);
    assert_eq!(
        size(dimensions(64, 64, 1), 12 | 2 << 25, 0),
        6 * 64 * 64 * 4
    );
    assert_eq!(
        size(dimensions(64, 64, 1) | 3 << 22, 12 | 1 << 25, 0),
        8 * 64 * 64 * 4
    );
    // Tiles of 2 KB, but not where one is too large
    assert_eq!(size(dimensions(65, 9, 1), 12, 1 << 2), 512 * 16);
    assert_eq!(size(dimensions(64, 9, 1), 12, 1 << 2), 256 * 16);
    assert_eq!(size(dimensions(63, 9, 1), 12, 1 << 2), 256 * 9);
    assert_eq!(size(dimensions(65, 7, 1), 12, 1 << 2), 288 * 7);
}

#[test]
fn missing_features_are_named() {
    let missing = [
        (r::FG_FOG_BLEND, 1 | 1 << 1),
        (r::FG_ALPHA_FUNC, 1 << 16),
        (r::RB3D_CCTL, 1 << 5),
        (r::RB3D_CCTL, 1 << 7),
        (r::GB_SELECT, 1 << 3),
        (r::ZB_CNTL, 1 << 3),
        (r::SU_TEX_WRAP, 1),
        (r::GA_COLOR_CONTROL, 0),
        (r::GA_COLOR_CONTROL, 0b0110),
        (r::GB_ENABLE, 1 << 2 | 1 << 16),
        (r::SC_SCREENDOOR, 0x5),
    ];
    let mut names = Vec::new();
    for (register, value) in missing {
        let ignored = with(&[set(register, &[value])]).ignored;
        assert_eq!(ignored.len(), 1, "{register:#x}");
        names.extend(ignored);
    }
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), missing.len());
    assert_eq!(with(&[set(r::GB_ENABLE, &[0b111])]).ignored.len(), 0);
    // Fog that comes from the third color, which nobody writes
    let fog = [set(r::FG_FOG_BLEND, &[1]), set(r::GB_SELECT, &[2])];
    assert_eq!(with(&fog).ignored.len(), 1);
    // Both samples of each pixel, and then one of them
    for (samples, count) in [(0xc_30c3, 0), (0x4_1041, 1)] {
        let two = set(r::GB_AA_CONFIG, &[1]);
        let draw = with(&[two, set(r::SC_SCREENDOOR, &[samples])]);
        assert_eq!((draw.ignored.len(), draw.samples), (count, 2), "{draw:?}");
    }
}

/// The defaults must not make a card that cannot do anything.
#[test]
fn defaults() {
    let card = Card::default();
    let read = |address| card.read_register(address).unwrap();
    assert_eq!(read(r::VAP_VF_MAX_VTX_INDX), 0xff_ffff);
    assert_eq!(read(r::SU_DEPTH_SCALE), 1.0_f32.to_bits());
    assert_eq!(read(r::RB3D_COLOR_CHANNEL_MASK), 0xf);
    assert_eq!(read(r::VAP_CNTL), 9 << 18);
}

/// The draw of a line between two places in the clip space of OpenGL, after more
/// register writes
fn line(ends: [[f32; 4]; 2], more: &[Vec<u32>]) -> Draw {
    let vertices = ends.map(|[x, y, z, w]| floats([x, y, z, w, 1.0, 0.5, 0.0, 1.0]));
    let body = [vec![control(2, EMBEDDED, 2)], vertices.concat()].concat();
    let first = set(r::GA_COLOR_CONTROL, &[0xaaaa]);
    run(&[setup(), first, more.concat(), operation(0x35, &body)].concat()).draw()
}

#[test]
fn wide_lines_are_parallelograms() {
    // 320 pixels to the right, 3 pixels wide
    let level = [[0.0, 0.0, 0.0, 1.0], [2.0, 0.0, 1.0, 2.0]];
    let corners = |draw: &Draw| [0, 1, 2, 3].map(|n| place(draw, n).0);
    for (ends, expected) in [
        (
            0b01,
            [
                [320.0, 238.5],
                [640.0, 238.5],
                [640.0, 241.5],
                [320.0, 241.5],
            ],
        ),
        (
            0b10,
            [
                [320.0, 238.5],
                [640.0, 238.5],
                [640.0, 241.5],
                [320.0, 241.5],
            ],
        ),
        (
            0b11,
            [
                [320.0, 238.5],
                [640.0, 238.5],
                [640.0, 241.5],
                [320.0, 241.5],
            ],
        ),
    ] {
        let draw = line(level, &[set(r::GA_LINE_CNTL, &[18 | ends << 16])]);
        assert_eq!(draw.topology, Topology::Triangles);
        assert_eq!((draw.indices.len(), draw.vertex_count), (6, 4));
        assert!(!draw.cull_front && !draw.cull_back && draw.front_positive);
        for (corner, [x, y]) in corners(&draw).into_iter().zip(expected) {
            let z = if x == 320.0 { 0.5 } else { 0.75 };
            close(corner, [x, y, z]);
        }
        assert_eq!(draw.inputs[1].values[1], [1.0, 0.5, 0.0, 1.0]);
    }
    // One that ends horizontally does not exist.
    let none = line(level, &[set(r::GA_LINE_CNTL, &[18])]);
    assert!(none.indices.is_empty());

    // Perpendicular to a slope of 3 to 4, 5 pixels wide
    let slope = [[0.0, 0.0, 0.0, 1.0], [0.25, 0.25, 0.0, 1.0]];
    let draw = line(slope, &[set(r::GA_LINE_CNTL, &[30 | 3 << 16])]);
    let [a, b, ..] = corners(&draw);
    close(a, [318.5, 238.0, 0.5]);
    close(b, [398.5, 178.0, 0.5]);
    // All triangles turn the same way.
    let places: Vec<_> = draw
        .indices
        .iter()
        .map(|&n| place(&draw, n as usize).0)
        .collect();
    for [a, b, c] in places.as_chunks::<3>().0 {
        assert!((b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]) > 0.0);
    }

    // What is behind the viewer is cut off in front of the near plane, at z = -w.
    let through = [[0.0, 0.0, 0.0, 1.0], [2.0, 0.0, -3.0, -1.0]];
    let draw = line(through, &[set(r::GA_LINE_CNTL, &[18 | 3 << 16])]);
    close(corners(&draw)[1], [320.0 + 320.0 * 0.4 / 0.6, 238.5, 0.0]);
    let behind = [[0.0, 0.0, -2.0, 1.0], [2.0, 0.0, -3.0, 1.0]];
    let draw = line(behind, &[set(r::GA_LINE_CNTL, &[18 | 3 << 16])]);
    assert!(draw.indices.is_empty());

    // The host draws lines with one pixel.
    let thin = line(level, &[set(r::GA_LINE_CNTL, &[6])]);
    assert_eq!(thin.topology, Topology::Lines);
}

#[test]
fn smooth_lines_have_coordinates_across() {
    // Like ATI's driver for Mac OS X: texture 0 is the place across the line.
    let smooth = |more: &[Vec<u32>]| {
        let state = [
            set(r::VAP_OUT_VTX_FMT_0, &[0b1]),
            set(r::GB_ENABLE, &[0b111 | 2 << 16]),
            set(r::RS_COUNT, &[4, 0]),
            set(r::RS_IP, &[1 << 16 | 2 << 19 | 5 << 22]),
            set(r::RS_INST, &[1 << 3]),
            set(r::GA_LINE_S0, &floats([0.25, 0.75])),
            // A pattern would start again with each line, but is as long as nothing.
            set(r::GA_LINE_STIPPLE_CONFIG, &[1]),
            set(r::SU_POLY_OFFSET_FRONT_SCALE, &floats([12.0, 0.0])),
            more.concat(),
        ];
        line([[0.0, 0.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]], &state)
    };
    let draw = smooth(&[set(r::GA_LINE_CNTL, &[6 | 3 << 16])]);
    assert_eq!(draw.ignored, [""; 0]);
    let across = draw.vertex_interface.varyings.len() as u8 - 1;
    assert_eq!(draw.fragment_interface.varyings, across + 1);
    let output = draw.vertex_interface.varyings[usize::from(across)].output;
    let values = draw.inputs.iter().find(|input| input.index == output);
    let sides = [0.25, 0.25, 0.75, 0.75].map(|s| [s, 0.0, 1.0, 0.0]);
    assert_eq!(values.unwrap().values, sides);
    let [s, t, r, _] = varying(across, None);
    let (_, register) = draw.fragment_interface.registers[0];
    assert_eq!(register, [s, t, r, Initial::One]);

    // Polygons' offsets are not for lines, if the driver does not say so.
    let bias = |bits| smooth(&[set(r::SU_POLY_OFFSET_ENABLE, &[bits])]).depth_bias;
    assert_eq!(bias(0b011), [None; 2]);
    assert_eq!(
        bias(0b101).map(|bias| bias.map(|b| b.slope)),
        [Some(1.0); 2]
    );
    // What a pattern looks like is not known yet.
    let pattern = smooth(&[set(r::GA_LINE_STIPPLE_CONFIG, &[1.0f32.to_bits()])]);
    assert_eq!(pattern.ignored, ["line patterns (GA_LINE_STIPPLE_CONFIG)"]);
}

/// Drivers write the programs again before most draws. Then they are the same ones, and
/// whatever else is different counts at once.
#[test]
fn programs_stay_until_a_part_of_them_changes() {
    let programs = |stream: &[Vec<u32>]| {
        let events = run(&stream.concat()).events;
        let programs = events.into_iter().map(|event| match event {
            Event::Draw(draw) => (draw.vertex_program, draw.fragment_program),
            other => panic!("{other:?}"),
        });
        programs.collect::<Vec<_>>()
    };
    let draw = || embedded(TRIANGLES, 3);
    let [first, second] = &programs(&[setup(), draw(), setup(), draw()])[..] else {
        panic!("not two draws");
    };
    assert!(Arc::ptr_eq(&first.0, &second.0) && Arc::ptr_eq(&first.1, &second.1));

    let code = |at, values: &[u32]| {
        let start = set(r::VAP_PVS_VECTOR_INDX, &[at]);
        [start, feed(r::VAP_PVS_VECTOR_DATA, values)].concat()
    };
    let [position, _, zeros, _] = copy(1, 0);
    let [.., source, _, _] = copy(1, 1);
    let elsewhere = [
        code(4, [copy(0, 1), copy(1, 0)].as_flattened()),
        set(r::VAP_PVS_CODE_CNTL_0, &[4 | 5 << 20]),
    ]
    .concat();
    for (is_vertex, change) in [
        // The first, the second and the third word of an instruction
        (true, code(1, &[position & !(1 << 20)])),
        (true, code(1, &copy(1, 0))),
        (true, code(1, &[position, source, zeros ^ 1 << 13])),
        (true, set(r::VAP_PVS_CODE_CNTL_0, &[0])),
        // Another program behind the first one, which stays
        (true, elsewhere),
        (false, set(r::US_ALU_RGB_ADDR, &[1 | 7 << 26])),
        (false, set(r::US_ALU_ALPHA_ADDR, &[1 | 1 << 24])),
        (false, set(r::US_ALU_RGB_INST, &[20 << 7 | 20 << 14])),
        (false, set(r::US_ALU_ALPHA_INST, &[16 << 7 | 16 << 14])),
    ] {
        let fresh = programs(&[setup(), change.clone(), draw()]);
        let late = programs(&[setup(), draw(), setup(), change, draw()]);
        assert_eq!(late[1], fresh[0]);
        let is_other = [late[1].0 != late[0].0, late[1].1 != late[0].1];
        assert_eq!(is_other, [is_vertex, !is_vertex]);
    }
}
