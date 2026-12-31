//! The Radeon 9000: its registers, and what its 3D part draws

mod raster;
mod stream;

use std::sync::Arc;

use raster::{Drawn, Raster, replay};
use stream::{TestBoard, floats, operation, set};
use vblub_ppc::Ram;
use vblub_radeon::card::{Board, Event};
use vblub_radeon::device::{Chip, Radeon};
use vblub_radeon::draw::{Area, DrawError, Swap, Topology, Wrap};
use vblub_radeon::r200::Card;
use vblub_radeon::r200::registers as r;
use vblub_radeon::r300;
use vblub_radeon::recording::{Recorder, Recording};
use vblub_radeon::spirv::{FRAGMENT_FOG, Fog, Initial};

#[derive(Default)]
struct Events(Vec<Event>);

impl Board for Events {
    fn read(&mut self, _address: u32, to: &mut [u8]) {
        to.fill(0);
    }

    fn event(&mut self, event: Event) {
        self.0.push(event);
    }
}

#[test]
fn it_keeps_its_registers() {
    let mut card = Card::default();
    let mut board = Events::default();
    // Three registers at 1c14, and the last one
    card.run(&[0x0002_0705, 5, 6, 7], &mut board);
    card.write_register(0x32fc, 8, &mut board);
    let read = [0x1c14, 0x1c18, 0x1c1c, 0x32fc, 0x1dc0].map(|n| card.read_register(n));
    assert_eq!(read, [Some(5), Some(6), Some(7), Some(8), None]);
    assert_eq!(board.0, []);
    // Not its own, and those of the R300 are not either.
    card.run(&[0x1720 / 4, 1, 0x4e00 / 4, 2], &mut board);
    let register = |address, value| Event::Register { address, value };
    assert_eq!(board.0, [register(0x1720, 1), register(0x4e00, 2)]);
}

#[test]
fn unknown_commands_are_reported() {
    let mut board = Events::default();
    Card::default().run(&[0xc001_3800, 1, 2], &mut board);
    let (opcode, body) = (0x38, vec![1, 2]);
    assert_eq!(board.0, [Event::Packet { opcode, body }]);
}

#[test]
fn states_and_recordings_know_their_card() {
    let mut board = Events::default();
    let mut card = Card::default();
    card.write_register(0x2080, 9, &mut board);
    // Half of a command
    card.run(&[0xc001_3400, 1], &mut board);
    let state = vblub_state::save(&card);
    let mut again = Card::default();
    vblub_state::restore(&mut again, &state).unwrap();
    assert_eq!(again.read_register(0x2080), Some(9));
    assert_eq!(vblub_state::save(&again), state);
    assert!(vblub_state::restore(&mut r300::Card::default(), &state).is_err());

    let mut recorder = Recorder::new(&card);
    recorder.run(&mut card, &[2], &mut board);
    let recording = Recording::from_bytes(&recorder.finish().to_bytes()).unwrap();
    let mut events = Vec::new();
    recording
        .replay(&mut |event, _| events.push(event))
        .unwrap();
    assert_eq!(events, board.0);
}

#[test]
fn chips_have_their_own_states() {
    let radeon = |chip: Chip| {
        let bytes = 1 << 12;
        Radeon::with_memory(chip, Arc::new(Ram::new(bytes as usize)), bytes)
    };
    for chip in Chip::ALL {
        let state = vblub_state::save(&radeon(chip));
        for other in Chip::ALL {
            let result = vblub_state::restore(&mut radeon(other), &state);
            assert_eq!(result.is_ok(), chip == other);
        }
    }
}

/// Width and height of the pictures
const SIZE: u32 = 64;
const SCREEN: u32 = 0x8_0000;
const WINDOW: u32 = 0xa_0000;
/// The stage that takes only the color of the vertices, and the one that multiplies
/// it by a texture
const PLAIN: [u32; 4] = [4 << 10, 0x11000, 4 << 10, 0x11000];
const TEXTURED: [u32; 4] = [0x144, 0x11000, 0x144, 0x11000];

/// What ATI's driver sets for the desktop of Mac OS X 10.2, for a smaller target:
/// coordinates are pixels, with lines counted from the top.
fn setup() -> Vec<u32> {
    let half = SIZE as f32 / 2.0;
    [
        set(r::SE_VAP_CNTL, &[0x0024_0001]),
        set(r::SE_CNTL, &[0x0800_aadf]),
        set(r::RE_CNTL, &[0x0554_000a]),
        set(r::SE_VTE_CNTL, &[0x143f]),
        set(r::SE_TCL_MATRIX_SEL_2, &[0x110e_0b08]),
        // The matrix with the number 8
        set(r::SE_TCL_VECTOR_INDX, &[1 << 16 | 0xa0]),
        stream::feed(
            r::SE_TCL_VECTOR_DATA,
            [
                floats([1.0 / half, 0.0, 0.0, -1.0]),
                floats([0.0, -1.0 / half, 0.0, 1.0]),
                floats([0.0, 0.0, -1.0, 0.0]),
                floats([0.0, 0.0, 0.0, 1.0]),
            ]
            .as_flattened(),
        ),
        set(
            r::SE_VPORT_XSCALE,
            &floats([half, half, -half, half, 0.5, 0.5]),
        ),
        set(r::RE_WIDTH_HEIGHT, &[(SIZE - 1) | (SIZE - 1) << 16]),
        // The alpha test: more than zero
        set(r::PP_MISC, &[0x500]),
        set(r::PP_TFACTOR, &[!0; 6]),
        set(r::RB3D_BLENDCOLOR, &[0, 0x2721_0000, 0x2721_0000]),
        to(SCREEN),
    ]
    .concat()
}

/// Chooses a target with 32 bits in large tiles, whose bytes the driver wants swapped.
fn to(address: u32) -> Vec<u32> {
    [
        set(r::RB3D_COLOROFFSET, &[address]),
        set(r::RB3D_COLORPITCH, &[SIZE | 0x9_0000]),
    ]
    .concat()
}

/// Four corners in a circle, with the pixels or texels from left, top to right, bottom
fn corners([left, top, right, bottom]: [f32; 4]) -> [[f32; 2]; 4] {
    [[left, top], [right, top], [right, bottom], [left, bottom]]
}

const QUADS: u32 = 0x4_033d;

/// Red, green, blue and alpha as [`QUADS`] has them: blue comes first
fn numbers([red, green, blue, alpha]: [f32; 4]) -> [u32; 4] {
    floats([blue, green, red, alpha])
}

fn rectangle(area: [f32; 4], color: [f32; 4], blends: bool) -> Vec<u32> {
    let mut body = vec![0x1803, QUADS];
    for [x, y] in corners(area) {
        body.extend(floats([x, y, 0.0, 1.0]));
        body.extend(numbers(color));
    }
    [
        set(r::PP_CNTL, &[0x0080_1000]),
        set(r::RB3D_CNTL, &[6 << 10 | u32::from(blends)]),
        set(r::SE_VTX_FMT_0, &[0x1803, 0]),
        set(r::PP_TXCBLEND, &PLAIN),
        operation(0x29, &body),
    ]
    .concat()
}

/// A part of the window with [`SIZE`] by [`SIZE`] pixels. The unit's registers have
/// the addresses of the R100, as in the driver.
fn textured(area: [f32; 4], texels: [f32; 4]) -> Vec<u32> {
    let mut body = vec![0x1807, QUADS];
    for ([x, y], [s, t]) in corners(area).into_iter().zip(corners(texels)) {
        body.extend(floats([x, y, 0.0, 1.0]));
        body.extend(floats([1.0; 4]));
        body.extend(floats([s, t, 0.0, 1.0]));
    }
    [
        set(r::PP_CNTL, &[0x0080_1010]),
        set(r::RB3D_CNTL, &[6 << 10]),
        set(r::SE_VTX_FMT_0, &[0x1803, 4]),
        set(r::PP_TXCBLEND, &TEXTURED),
        // Filter, format, and the address with the bit for large tiles
        set(0x1c54, &[0x1100_0000, 0xc6, WINDOW | 1 << 2]),
        set(r::PP_TXFORMAT_X, &[0xff43_0400]),
        set(0x1d04, &[(SIZE - 1) | (SIZE - 1) << 16, SIZE * 4 - 32]),
        operation(0x29, &body),
    ]
    .concat()
}

const FULL: [f32; 4] = [0.0, 0.0, SIZE as f32, SIZE as f32];

fn draw(commands: &[Vec<u32>]) -> vblub_radeon::draw::Draw {
    let mut board = TestBoard::default();
    let commands = [setup(), commands.concat()].concat();
    Card::default().run(&commands, &mut board);
    board.draw()
}

fn error(commands: &[Vec<u32>]) -> DrawError {
    let mut board = TestBoard::default();
    let commands = [setup(), commands.concat()].concat();
    Card::default().run(&commands, &mut board);
    board.error()
}

/// The last target of the commands
fn picture(commands: &[Vec<u32>]) -> impl Fn(u32, u32) -> [u8; 4] + use<> {
    picture_from(TestBoard::default(), commands)
}

fn picture_from(
    mut board: TestBoard,
    commands: &[Vec<u32>],
) -> impl Fn(u32, u32) -> [u8; 4] + use<> {
    let mut card = Card::default();
    let mut recorder = Recorder::new(&card);
    let commands = [setup(), commands.concat()].concat();
    recorder.run(&mut card, &commands, &mut board);
    let recording = Recording::from_bytes(&recorder.finish().to_bytes()).unwrap();
    let mut last: Option<Drawn> = None;
    let raster = replay(
        &recording,
        &mut |raster: &mut Raster, draw| raster.draw(draw),
        &mut |_, event, drawn| {
            assert!(matches!(event, Event::Draw(_)), "{event:?}");
            last = drawn;
        },
    )
    .unwrap();
    assert!(raster.missing.is_empty(), "{:?}", raster.missing);
    let pixels = raster.picture(&last.unwrap().target, SIZE, SIZE);
    move |x, y| pixels[(y * SIZE + x) as usize]
}

#[test]
fn first_units_have_two_addresses() {
    let mut card = Card::default();
    let mut board = Events::default();
    let pairs = [
        (0x1c20, 0x3220),
        (0x1c54, 0x2c00),
        (0x1c70, 0x2c24),
        (0x1c8c, 0x2d30),
        (0x1c68, 0x2ee0),
        (0x1c80, 0x2ee4),
        (0x1c98, 0x2ee8),
        (0x1d04, 0x2c0c),
        (0x1d18, 0x2c50),
        (0x1d28, 0x2c38),
        (0x1d48, 0x2c54),
    ];
    for (n, (old, new)) in (1..).zip(pairs) {
        card.write_register(old, n, &mut board);
        let read = [old, new].map(|address| card.read_register(address));
        assert_eq!(read, [Some(n); 2], "{old:x}");
    }
    assert_eq!(board.0, []);
}

#[test]
fn rectangles_have_their_pixels() {
    let red = [1.0, 0.0, 0.0, 1.0];
    let at = picture(&[
        rectangle(FULL, [0.0, 0.0, 1.0, 1.0], false),
        rectangle([8.0, 4.0, 16.0, 6.0], red, false),
        // Half transparent, with colors that are already multiplied
        rectangle([32.0, 32.0, 40.0, 40.0], [0.4, 0.0, 0.0, 0.6], true),
    ]);
    for (x, y, expected) in [
        (7, 4, [0, 0, 255, 255]),
        (8, 4, [255, 0, 0, 255]),
        (15, 5, [255, 0, 0, 255]),
        (16, 5, [0, 0, 255, 255]),
        (8, 6, [0, 0, 255, 255]),
        (35, 35, [102, 0, 102, 255]),
    ] {
        assert_eq!(at(x, y), expected, "{x} {y}");
    }
}

#[test]
fn windows_are_textures() {
    let (gray, blue) = ([0.8, 0.8, 0.8, 1.0], [0.2, 0.4, 0.8, 1.0]);
    let at = picture(&[
        to(WINDOW),
        rectangle(FULL, gray, false),
        rectangle([0.0, 0.0, 64.0, 8.0], blue, false),
        to(SCREEN),
        rectangle(FULL, [0.0, 1.0, 0.0, 1.0], false),
        // The part of the window from (32, 4) on
        textured([10.0, 20.0, 42.0, 64.0], [32.0, 4.0, 64.0, 48.0]),
    ]);
    let green = [0, 255, 0, 255];
    for (x, y, expected) in [
        (9, 20, green),
        (10, 20, [51, 102, 204, 255]),
        (41, 23, [51, 102, 204, 255]),
        (41, 24, [204, 204, 204, 255]),
        (42, 24, green),
        (10, 19, green),
    ] {
        assert_eq!(at(x, y), expected, "{x} {y}");
    }
}

/// As Leopard draws some of its windows: the second texture has only alpha, small
/// levels and coordinates of its own, from 0 to 1. It is the shape of the first one.
#[test]
fn two_textures_are_combined() {
    const SHAPE: u32 = 0xc_0000;
    let half = SIZE as f32 / 2.0;
    let mut vertices = Vec::new();
    for ([x, y], [s, t]) in corners(FULL).into_iter().zip(corners([0.0, 0.0, 1.0, 1.0])) {
        vertices.extend(floats([x, y, 0.0, 1.0]));
        vertices.extend(floats([1.0; 4]));
        vertices.extend(floats([x, y, 0.0, 1.0]));
        vertices.extend(floats([s, t]));
    }
    // The left half of 32 texels in 32 lines is there, then a level with 16.
    let line = |size: usize| [vec![!0; size / 8], vec![0; size / 8]].concat();
    let shape = [line(32).repeat(32), line(32).repeat(16)].concat();
    let commands = [
        to(WINDOW),
        rectangle(FULL, [1.0, 0.0, 0.0, 1.0], false),
        to(SCREEN),
        // For its registers. What it draws is hidden by the next one.
        textured(FULL, FULL),
        rectangle(FULL, [0.0, 0.0, 1.0, 1.0], false),
        set(r::PP_TXCBLEND, &TEXTURED),
        set(r::PP_CNTL, &[0x0080_3030]),
        set(r::RB3D_CNTL, &[6 << 10 | 1]),
        set(r::RB3D_CBLENDCNTL, &[0x2721_0000]),
        set(r::SE_VTX_FMT_0, &[0x1803, 4 | 2 << 3]),
        // What the first stage left, times the alpha of the second texture
        set(
            r::PP_TXCBLEND + 0x10,
            &[10 | 13 << 5, 0x11000, 10 | 12 << 5, 0x11000],
        ),
        // The second unit under its old address
        set(0x1c6c, &[0x1101_0000, 1 << 24 | 0x5540, SHAPE]),
        set(r::PP_TXFORMAT_X + r::TEXTURE_STEP, &[0]),
        operation(0x35, &[&[QUADS], &vertices[..]].concat()),
    ];
    let mut board = TestBoard::default();
    board.store(SHAPE, &shape);
    let pixel = picture_from(board, &commands);
    assert_eq!(pixel(half as u32 / 2, 9), [255, 0, 0, 255]);
    assert_eq!(pixel(half as u32 + 9, 9), [0, 0, 255, 255]);
}

/// The way of ATI's driver for Mac OS 9: a rectangle that begins at the right, with
/// places in pixels and texels, and without Z and W. Only x and y count as divided.
fn video(format: u32) -> Vec<u32> {
    let size = SIZE as f32;
    let mut body = vec![0x3_0038];
    for [x, y] in [[size, 0.0], [0.0, 0.0], [0.0, size]] {
        body.extend(floats([x, y, x, y]));
    }
    [
        set(r::SE_VAP_CNTL, &[0x0024_0000]),
        set(r::SE_VTE_CNTL, &[0x1100]),
        set(r::PP_CNTL, &[0x1010]),
        set(r::PP_TXCBLEND, &[0x2800, 0x11000, 0x2800, 0x11000]),
        set(r::PP_TXFILTER, &[0x1110_0000, 0x9a80 | format, 0]),
        set(
            r::PP_TXSIZE,
            &[(SIZE - 1) | (SIZE - 1) << 16, SIZE * 2 - 32],
        ),
        set(r::PP_TXOFFSET, &[WINDOW]),
        set(r::RB3D_CNTL, &[6 << 10]),
        set(r::SE_VTX_FMT_0, &[0, 2]),
        operation(0x35, &body),
    ]
    .concat()
}

/// The card adds the fourth corner. Mac OS 9 leaves out one next to its first corner,
/// Tiger the one across from it: it cleared only half of the depths before.
#[test]
fn rectangles_have_three_corners() {
    let [left, top, right, bottom] = [8.0, 4.0, 24.0, 20.0];
    let around = [[left, top], [right, top], [right, bottom], [left, bottom]];
    for missing in 0..4 {
        for order in [[1, 2, 3], [2, 1, 3], [1, 3, 2], [3, 2, 1]] {
            let mut body = vec![0x3_0038];
            for n in order {
                let [x, y] = around[(missing + n) % 4];
                body.extend(floats([x, y, 0.0, 1.0]));
                // The color shows whether other parts of the fourth corner are right.
                body.extend(numbers([x / 24.0, y / 20.0, 0.0, 1.0]));
            }
            let at = picture(&[
                rectangle(FULL, [0.0, 0.0, 1.0, 1.0], false),
                operation(0x35, &body),
            ]);
            let is_near = |x: u32, y: u32| {
                let place = [(x as f32 + 0.5) / 24.0, (y as f32 + 0.5) / 20.0, 0.0, 1.0];
                let pixels = at(x, y).into_iter().zip(place);
                pixels.fold(true, |all, (is, part)| {
                    all && (f32::from(is) - part * 255.0).abs() <= 1.0
                })
            };
            for (x, y) in [(8, 4), (23, 4), (23, 19), (8, 19), (16, 12)] {
                assert!(is_near(x, y), "{missing} {order:?}: {x} {y} {:?}", at(x, y));
            }
            for (x, y) in [(7, 4), (24, 4), (24, 19), (8, 20), (8, 3)] {
                let blue = [0, 0, 255, 255];
                assert_eq!(at(x, y), blue, "{missing} {order:?}: {x} {y}");
            }
        }
    }
}

#[test]
fn videos_have_brightness_and_color() {
    // Two pixels: U, the first Y, V, the second Y. The other format begins with Y.
    let (white, red) = ([128, 235, 128, 16], [90, 81, 240, 81]);
    for format in [10, 11] {
        let words = [white, red].map(|[u, first, v, second]| {
            u32::from_le_bytes(match format {
                10 => [first, u, second, v],
                _ => [u, first, v, second],
            })
        });
        let mut board = TestBoard::default();
        for y in 0..SIZE {
            let line = [[words[0]; 16], [words[1]; 16]].concat();
            board.store(WINDOW + y * SIZE * 2, &line);
        }
        let pixel = picture_from(board, &[video(format)]);
        assert_eq!([pixel(0, 0), pixel(30, 63)], [[255; 4]; 2]);
        assert_eq!([pixel(1, 0), pixel(31, 63)], [[0, 0, 0, 255]; 2]);
        let [red, green, blue, _] = pixel(40, 9);
        assert!(red > 250 && green < 5 && blue < 5, "{format}");
        assert_eq!(pixel(63, 63), pixel(40, 9));
    }
    assert_eq!(draw(&[video(11)]).ignored, [""; 0]);
    // With a W, it matters whether z is divided, too.
    let with_w = [
        video(11),
        set(r::SE_VTX_FMT_0, &[3]),
        operation(0x35, &[&[0x3_0038], &floats([1.0; 18])[..]].concat()),
    ];
    let mut board = TestBoard::default();
    Card::default().run(&[setup(), with_w.concat()].concat(), &mut board);
    let last = board.events.pop();
    assert!(
        matches!(last, Some(Event::Undrawable(DrawError::Unsupported(_)))),
        "{last:?}"
    );
}

/// What a face shows with the lights that `PER_LIGHT_CTL_0` turns on. The numbers of the
/// registers are those of Grapher in Tiger. `sources` is `SE_TCL_LIGHT_MODEL_CTL_1`.
fn lit(lights: u32, sources: u32) -> [u8; 4] {
    lit_with(lights, sources, &[])
}

/// Numbers for the vertex unit
fn vectors(first: u32, values: &[[f32; 4]]) -> Vec<u32> {
    let index = set(r::SE_TCL_VECTOR_INDX, &[1 << 16 | first]);
    let values: Vec<u32> = values.iter().flat_map(|&value| floats(value)).collect();
    [index, stream::feed(r::SE_TCL_VECTOR_DATA, &values)].concat()
}

fn scalars(first: u32, values: &[f32]) -> Vec<u32> {
    let index = set(r::SE_TCL_SCALAR_INDX, &[1 << 16 | first]);
    let values: Vec<u32> = values.iter().map(|value| value.to_bits()).collect();
    [index, stream::feed(r::SE_TCL_SCALAR_DATA, &values)].concat()
}

/// The same with other commands before the face
fn lit_with(lights: u32, sources: u32, change: &[u32]) -> [u8; 4] {
    let mut same = [[0.0; 4]; 4];
    (0..4).for_each(|n| same[n][n] = 1.0);
    let mut body = vec![QUADS];
    for [x, y] in corners(FULL) {
        // The length of the normal does not count.
        body.extend(floats([x, y, 0.0, 1.0]));
        body.extend(floats([0.0, 0.0, 5.0]));
        body.extend(numbers([0.5, 1.0, 1.0, 1.0]));
    }
    let middle = SIZE as f32 / 2.0;
    let at = picture(&[
        rectangle(FULL, [0.0, 0.0, 1.0, 1.0], false),
        set(r::SE_TCL_MATRIX_SEL_0, &[0x13100d0a, 0x120f0c09]),
        vectors(0xa4, &same),
        vectors(0xa8, &same),
        // The global light, the material, then two lights: one far away, one near
        vectors(0x5c, &[[0.1, 0.05, 0.0, 1.0]]),
        vectors(
            0xb0,
            &[
                [0.0, 0.1, 0.0, 1.0],
                [0.5, 0.5, 0.5, 1.0],
                [0.25, 0.5, 1.0, 1.0],
                [1.0; 4],
            ],
        ),
        vectors(0x28, &[[0.0, 0.0, 0.2, 1.0]; 2]),
        vectors(0x30, &[[0.4, 0.2, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]]),
        vectors(0x38, &[[0.0, 0.5, 0.0, 1.0]; 2]),
        vectors(0x40, &[[0.6, 0.0, 0.8, 0.0], [middle, middle, 24.0, 1.0]]),
        vectors(0x48, &[[0.0, 0.6, 0.8, 0.0], [0.0, 0.0, 1.0, 0.0]]),
        vectors(0x50, &[[0.0, 0.0, 1.0, 0.0], [0.0001, 0.01, 0.4, 0.0]]),
        set(r::SE_TCL_SCALAR_INDX, &[1 << 16 | 0x100]),
        set(r::SE_TCL_SCALAR_DATA, &[2.0_f32.to_bits()]),
        set(r::SE_TCL_OUTPUT_VTX_COMP_SEL, &[0x101]),
        set(r::SE_TCL_LIGHT_MODEL_CTL_0, &[0x2169, sources, lights]),
        set(r::SE_VTX_FMT_0, &[0x1843, 0]),
        change.to_vec(),
        operation(0x35, &body),
    ]);
    at(9, 40)
}

#[test]
fn faces_have_lights() {
    let check = |lights, sources, expected: [f32; 3]| {
        let is = lit(lights, sources);
        for (is, expected) in is.into_iter().zip(expected) {
            let expected = expected.min(1.0) * 255.0;
            assert!(
                (f32::from(is) - expected).abs() <= 1.0,
                "{lights:x} {sources:x}: {is} {expected}"
            );
        }
        assert_eq!(is[3], 255);
    };
    check(0, 0, [0.1, 0.05, 0.0]);
    // 0.8 of the diffuse light, then ambient light, then specular light with 0.8 * 0.8
    check(0b1, 0, [0.1 + 0.32, 0.05 + 0.16, 0.0]);
    check(0b11, 0, [0.42, 0.21, 0.2]);
    check(0b101, 0, [0.42, 0.21 + 0.32, 0.0]);
    // The second light is as far from each corner.
    let middle = SIZE as f32 / 2.0;
    let square = 2.0 * middle * middle + 24.0 * 24.0;
    let distance = square.sqrt();
    let left = 1.0 / (0.0001 * square + 0.01 * distance + 0.4);
    let cosine = 24.0 / distance;
    check(0b1001 << 16, 0, [0.1 + left * cosine, 0.05, 0.0]);
    // The direction between the light and the viewer is halfway, so half the angle counts.
    let half = (1.0 + cosine) / 2.0;
    check(
        0b1101 << 16,
        0,
        [0.1 + left * cosine, 0.05 + 0.5 * left * half, 0.0],
    );
    // The colors of the material, then ambient and diffuse ones from the vertices
    check(0b11, 0x1111, [0.05 + 0.08, 0.125 + 0.08, 0.1]);
    check(0b11, 0x1221, [0.05 + 0.16, 0.15 + 0.16, 0.2]);
}

/// Beside the light in the middle, from which each corner is as far
#[test]
fn lights_can_be_cones() {
    const NEAR_CONE: u32 = 0b1_1001 << 16;
    let middle = SIZE as f32 / 2.0;
    let square = 2.0 * middle * middle + 24.0 * 24.0;
    let cosine = 24.0 / square.sqrt();
    let left = 1.0 / (0.0001 * square + 0.01 * square.sqrt() + 0.4);
    let red = |exponent: f32, least: f32| {
        let cone = [scalars(0x11, &[exponent]), scalars(0x19, &[least])].concat();
        f32::from(lit_with(NEAR_CONE, 0, &cone)[0]) / 255.0
    };
    let expected = |part: f32| 0.1 + left * cosine * part;
    assert!((red(0.0, 0.0) - expected(1.0)).abs() < 0.01);
    assert!((red(1.0, 0.0) - expected(cosine)).abs() < 0.01);
    // The corners are outside of this one.
    assert!((red(1.0, cosine + 0.01) - expected(0.0)).abs() < 0.01);
}

/// How a rectangle at this depth looks in green fog
#[test]
fn fog_covers_what_is_far() {
    const FOG: u32 = 1 << 22;
    /// The part comes with the alpha of the second color.
    const COLOR: u32 = 3 << 25 | 0x00_ff00;
    let green = |z: f32, control: u32, [summand, factor]: [f32; 2]| {
        let mut same = [[0.0; 4]; 4];
        (0..4).for_each(|n| same[n][n] = 1.0);
        let mut body = vec![QUADS];
        for [x, y] in corners(FULL) {
            body.extend(floats([x, y, z, 1.0]));
            body.extend([RED_BYTES]);
        }
        let change = [
            set(r::PP_CNTL, &[0x1000 | FOG]),
            set(r::PP_FOG_COLOR, &[COLOR]),
            set(r::SE_TCL_MATRIX_SEL_0, &[0x0a]),
            vectors(0xa8, &same),
            vectors(0x5d, &[[0.0, summand, factor, 0.0]]),
            set(r::SE_TCL_UCP_VERT_BLEND_CTL, &[control]),
            set(r::SE_VTX_FMT_0, &[0x803, 0]),
            operation(0x35, &body),
        ];
        let first = [
            rectangle(FULL, [1.0; 4], false),
            set(r::PP_TXCBLEND, &PLAIN),
        ];
        let [red, green, ..] = picture(&[first.concat(), change.concat()])(0, SIZE - 1);
        assert!(red.abs_diff(255 - green) <= 1, "{red} {green}");
        f32::from(green) / 255.0
    };
    let check = |is: f32, expected: f32| assert!((is - expected).abs() < 0.01, "{is} {expected}");
    let e = |power: f32| 1.0 - power.exp();
    let [e_, squared, line] = [1, 2, 3].map(|kind: u32| kind << 8);
    check(green(-0.5, line, [1.5, -2.0]), 0.5);
    check(green(-0.5, line, [1.5, -1.0]), 0.0);
    check(green(-0.5, e_, [0.0, -2.0]), e(-1.0));
    check(green(-0.5, squared, [0.0, -2.0]), e(-0.5));
    // The distance from the viewer, in the lower left corner
    check(green(0.0, line | 1 << 10, [1.0, -1.0 / 128.0]), 0.5);
}

#[test]
fn some_lights_are_refused() {
    for (model, light) in [(0x216d, 1), (0x2569, 1), (0x2169, 0x11), (0x2169, 0x41)] {
        let commands = [
            set(r::SE_TCL_OUTPUT_VTX_COMP_SEL, &[0x101]),
            set(r::SE_TCL_LIGHT_MODEL_CTL_0, &[model, 0, light]),
            rectangle(FULL, [1.0; 4], false),
        ];
        let mut board = TestBoard::default();
        Card::default().run(&[setup(), commands.concat()].concat(), &mut board);
        let last = board.events.pop();
        assert!(
            matches!(last, Some(Event::Undrawable(DrawError::Unsupported(_)))),
            "{model:x} {light:x}: {last:?}"
        );
    }
}

/// As Leopard's Finder shows the picture of a disk once it has it, instead of another
#[test]
fn stages_mix_with_a_factor() {
    // A quarter of the color of the vertices, and the rest from the texture
    let mix = 3 << 28 | 10 | 4 << 5 | 8 << 10;
    let corner = |[x, y]: [f32; 2]| {
        let place = floats([x, y, 0.0, 1.0]);
        [place, numbers([0.0, 0.0, 1.0, 1.0]), place].concat()
    };
    let blue: Vec<u32> = corners(FULL).into_iter().flat_map(corner).collect();
    let commands = [
        to(WINDOW),
        rectangle(FULL, [1.0, 0.0, 0.0, 1.0], false),
        to(SCREEN),
        // For its registers. The next one hides what it draws.
        textured(FULL, FULL),
        set(r::PP_TFACTOR, &[0x4040_4040]),
        set(r::PP_TXCBLEND, &[mix, 0x11000, mix, 0x11000]),
        operation(0x35, &[&[QUADS], &blue[..]].concat()),
    ];
    let pixel = picture_from(TestBoard::default(), &commands);
    assert_eq!(pixel(9, 9), [191, 0, 64, 255]);
}

/// One minus an argument, minus a half, and twice as much
#[test]
fn arguments_can_change() {
    const ONE_MINUS: u32 = 1;
    const MINUS_HALF: u32 = 2;
    const TWICE: u32 = 4;
    const NEGATIVE: u32 = 8;
    const COLOR: u32 = 4;
    let stage = |arguments: u32| {
        // Alpha stays that of the vertices.
        let stage = [arguments, 0x11000, COLOR << 10, 0x11000];
        let color = [0.8, 0.6, 0.2, 1.0];
        let again: Vec<u32> = corners(FULL)
            .into_iter()
            .flat_map(|[x, y]| [floats([x, y, 0.0, 1.0]), numbers(color)].concat())
            .collect();
        let at = picture(&[
            rectangle(FULL, [0.0, 0.0, 0.0, 1.0], false),
            set(r::PP_TXCBLEND, &stage),
            operation(0x35, &[&[QUADS], &again[..]].concat()),
        ]);
        at(9, 9)
    };
    // The third argument alone is added to nothing.
    let third = |change: u32| stage(COLOR << 10 | change << 24);
    for (change, expected) in [
        (0, [204, 153, 51]),
        (ONE_MINUS, [51, 102, 204]),
        (MINUS_HALF, [76, 26, 0]),
        (TWICE, [255, 255, 102]),
        (MINUS_HALF | TWICE, [153, 51, 0]),
        (ONE_MINUS | MINUS_HALF, [0, 0, 77]),
        (MINUS_HALF | NEGATIVE, [0, 0, 77]),
        (ONE_MINUS | MINUS_HALF | TWICE | NEGATIVE, [153, 51, 0]),
    ] {
        let [red, green, blue, alpha] = third(change);
        for (is, should) in [red, green, blue].into_iter().zip(expected) {
            assert!(is.abs_diff(should) <= 1, "{change}: {is} {should}");
        }
        assert_eq!(alpha, 255);
    }
    // As Quake 3 has it for alpha: the color times one minus nothing
    let times_one = stage(COLOR | ONE_MINUS << 20);
    assert_eq!(times_one, [204, 153, 51, 255]);
    // Two changes at once: (1 - color) * 2 * color
    let [red, ..] = stage(COLOR | COLOR << 5 | ONE_MINUS << 16 | TWICE << 20);
    assert!(red.abs_diff(82) <= 1, "{red}");
}

const VERTICES: u32 = 0x1000;
const SWAP: u32 = 2;
/// Where position, color and coordinates are in the vertices below, and their words. The
/// format of the vertices promises four words for each, as Leopard's driver does.
const PARTS: [(u32, u32); 3] = [(0, 4), (4, 1), (5, 2)];
const WORDS: u32 = 7;

/// The address, words and stride of an array
type Place = (u32, u32, u32);

fn places() -> [Place; 3] {
    PARTS.map(|(start, words)| (VERTICES + start * 4, words, WORDS))
}

/// The window like [`textured`], with these arrays. The last event, and a recording
fn run_from_memory(arrays: &[Place], count: u32) -> (Event, Recording) {
    run_with_arrays(arrays, operation(0x34, &[count << 16 | 0xfed]))
}

fn run_with_arrays(arrays: &[Place], last: Vec<u32>) -> (Event, Recording) {
    let mut words = Vec::new();
    for [x, y] in corners(FULL) {
        words.extend(floats([x, y, 0.0, 1.0]));
        // Red comes first, in the lowest byte.
        words.push(0xff_00_33_ff);
        words.extend(floats([x, y]));
    }
    let mut board = TestBoard::default();
    let swapped: Vec<u32> = words.iter().map(|word| word.swap_bytes()).collect();
    board.store(VERTICES, &swapped);
    let mut registers = vec![arrays.len() as u32 | 0x8000];
    for pair in arrays.chunks(2) {
        let sizes = pair.iter().map(|(_, words, stride)| words | stride << 8);
        registers.push(sizes.rev().fold(0, |all, size| all << 16 | size));
        registers.extend(pair.iter().map(|(address, ..)| address));
    }
    let commands = [
        setup(),
        // Everything but the vertices
        textured(FULL, FULL),
        set(r::SE_VAP_CNTL_STATUS, &[SWAP]),
        set(r::SE_VTX_NUM_ARRAYS, &registers),
        last,
    ];
    let mut card = Card::default();
    let mut recorder = Recorder::new(&card);
    recorder.run(&mut card, &commands.concat(), &mut board);
    (board.events.pop().unwrap(), recorder.finish())
}

/// Recordings know whether there was memory for the vertices.
fn last_event(recording: &Recording) -> Event {
    let mut last = None;
    recording
        .replay(&mut |event, _| last = Some(event))
        .unwrap();
    last.unwrap()
}

#[test]
fn vertices_can_be_in_the_memory() {
    let mut expected = draw(&[textured(FULL, FULL)]);
    expected.inputs[1].values = vec![[1.0, 0.2, 0.0, 1.0]; 4];
    let expected = Event::Draw(Box::new(expected));
    // All have the same color.
    let mut same = places();
    same[1].2 = 0;
    for arrays in [places(), same] {
        let (event, recording) = run_from_memory(&arrays, 4);
        assert_eq!(event, expected, "{arrays:?}");
        assert_eq!(last_event(&recording), expected);
    }
}

/// Quake 3 for Mac OS 9 has whole vertices in one array.
#[test]
fn arrays_can_have_several_parts() {
    let expected = run_from_memory(&places(), 4).0;
    let [position, (color, ..), _] = places();
    let formats = set(r::SE_VTX_FMT_0, &[0x803, 2]);
    let last = [formats, operation(0x34, &[4 << 16 | 0xfed])].concat();
    for arrays in [
        &[(VERTICES, WORDS, WORDS)][..],
        &[position, (color, 3, WORDS)],
    ] {
        let (event, recording) = run_with_arrays(arrays, last.clone());
        assert_eq!(event, expected, "{arrays:x?}");
        assert_eq!(last_event(&recording), event);
    }
}

/// Tiger's driver promises a color for faces with lights, and has no array for it.
#[test]
fn faces_with_lights_need_no_colors() {
    let arrays = [(VERTICES, 4, WORDS), (VERTICES + 4, 3, WORDS)];
    let run = |arrays: &[Place], sources| {
        let last = [
            set(r::SE_VTX_FMT_0, &[0x1843, 0]),
            set(r::SE_TCL_OUTPUT_VTX_COMP_SEL, &[0x101]),
            set(r::SE_TCL_LIGHT_MODEL_CTL_0, &[0x2169, sources, 0x000d_000d]),
            operation(0x34, &[4 << 16 | 0xfed]),
        ];
        run_with_arrays(arrays, last.concat()).0
    };
    let Event::Draw(draw) = run(&arrays, 0) else {
        panic!("nothing is drawn")
    };
    let inputs: Vec<_> = draw.inputs.iter().map(|input| input.index).collect();
    assert_eq!(inputs, [0, 8]);
    let first = corners(FULL)[0];
    assert_eq!(draw.inputs[0].values[0], [first[0], first[1], 0.0, 1.0]);
    assert_eq!(draw.inputs[1].values[0], [first[1], 0.0, 1.0, 1.0]);
    // Leopard's Chess has the same normal for all vertices, with four words.
    let same = [(VERTICES, 3, WORDS), (VERTICES + 8, 4, 0)];
    let Event::Draw(draw) = run(&same, 0) else {
        panic!("nothing is drawn")
    };
    assert_eq!(draw.inputs[0].values[0], [first[0], first[1], 0.0, 1.0]);
    let color = f32::from_bits(0xff_00_33_ff);
    assert_eq!(draw.inputs[1].values, [[0.0, 1.0, color, first[0]]; 4]);
    // The diffuse color comes from the vertices.
    let missing = "parts without an array (SE_VTX_NUM_ARRAYS)";
    let expected = Event::Undrawable(DrawError::Unsupported(missing));
    assert_eq!(run(&arrays, 0x200), expected);
}

/// The guest chooses all these numbers.
#[test]
fn vertices_without_memory_are_refused() {
    let end = stream::MEMORY as u32;
    // Coordinates with a stride of 7 words: the last ones end after 23 words.
    let last = end - 23 * 4;
    let nowhere = "vertices where there is no memory (SE_VTX_AOS_ADDR0)";
    let size = "arrays of this size (SE_VTX_AOS_ATTR01)";
    let overlap = "vertices that overlap (SE_VTX_AOS_ATTR01)";
    let run = |coordinates: Place, count| {
        let [position, color, _] = places();
        // The others exist for any number of vertices.
        let same = |(address, words, _)| (address, words, 0);
        let arrays = [same(position), same(color), coordinates];
        let (event, recording) = run_from_memory(&arrays, count);
        assert_eq!(last_event(&recording), event);
        event
    };
    assert!(matches!(run((last, 2, 7), 4), Event::Draw(_)));
    for (array, count, reason) in [
        ((last + 4, 2, 7), 4, nowhere),
        ((last, 2, 8), 4, nowhere),
        ((last, 2, 7), 5, nowhere),
        ((VERTICES, 2, 127), 0xffff, nowhere),
        ((!0 << 4, 2, 7), 4, nowhere),
        ((VERTICES, 2, 1), 4, overlap),
        ((VERTICES, 0, 7), 4, size),
        ((VERTICES, 3, 7), 4, size),
        ((VERTICES, 5, 7), 4, size),
        ((VERTICES, 127, 127), 4, size),
    ] {
        let expected = Event::Undrawable(DrawError::Unsupported(reason));
        assert_eq!(run(array, count), expected, "{array:x?} {count}");
    }
    // Two arrays for three parts, one that has more than all of them, and none
    let missing = "parts without an array (SE_VTX_NUM_ARRAYS)";
    for (arrays, reason) in [
        (&places()[..2], size),
        (&[(VERTICES, 13, 13)], size),
        (&[(VERTICES, 8, 8)], missing),
        (&[], missing),
    ] {
        let expected = Event::Undrawable(DrawError::Unsupported(reason));
        assert_eq!(run_from_memory(arrays, 4).0, expected, "{arrays:x?}");
    }
    let many = run_from_memory(&[places()[0]; 13], 4).0;
    assert!(matches!(
        many,
        Event::Undrawable(DrawError::Reserved { .. })
    ));
}

/// Quake 3 for Mac OS 9 sends its rectangles as these two triangles.
#[test]
fn vertices_can_have_indices() {
    const TRIANGLES: u32 = 0x7d4;
    const WIDE: u32 = 1 << 11;
    let run = |control: u32, indices: &[u32], arrays: &[Place]| {
        let body = [&[control], indices].concat();
        let (event, recording) = run_with_arrays(arrays, operation(0x36, &body));
        assert_eq!(last_event(&recording), event);
        event
    };
    let Event::Draw(mut expected) = run_from_memory(&places(), 4).0 else {
        panic!("nothing is drawn");
    };
    // Each triangle has the color of its last vertex, which comes first here.
    expected.indices = vec![2, 3, 0, 1, 2, 0];
    let expected = Event::Draw(expected);
    let narrow = [3, 0x2_0002, 0x1_0000];
    assert_eq!(run(6 << 16 | TRIANGLES, &narrow, &places()), expected);
    let wide = [3, 0, 2, 2, 0, 1];
    assert_eq!(run(6 << 16 | TRIANGLES | WIDE, &wide, &places()), expected);

    // Only the vertices with these numbers are read.
    let Event::Draw(draw) = run(3 << 16 | TRIANGLES, &[1 << 16 | 3, 3], &places()) else {
        panic!("nothing is drawn");
    };
    assert_eq!((draw.vertex_count, draw.indices), (2, vec![1, 1, 0]));
    let size = SIZE as f32;
    let positions = [[size, 0.0, 0.0, 1.0], [0.0, size, 0.0, 1.0]];
    assert_eq!(draw.inputs[0].values, positions);

    let short = Event::Undrawable(DrawError::ShortVertex);
    assert_eq!(run(6 << 16 | TRIANGLES, &narrow[..2], &places()), short);
    assert_eq!(
        run(6 << 16 | TRIANGLES | WIDE, &wide[..5], &places()),
        short
    );
}

/// The guest chooses the indices, too.
#[test]
fn indices_without_memory_are_refused() {
    let nowhere = "vertices where there is no memory (SE_VTX_AOS_ADDR0)";
    let last = stream::MEMORY as u32 - 23 * 4;
    let [position, color, _] = places();
    let same = |(address, words, _)| (address, words, 0);
    let run = |index: u32, coordinates| {
        let arrays = [same(position), same(color), coordinates];
        let body = [3 << 16 | 0xfd4, 0, index, 0];
        run_with_arrays(&arrays, operation(0x36, &body)).0
    };
    assert!(matches!(run(3, (last, 2, 7)), Event::Draw(_)));
    let expected = Event::Undrawable(DrawError::Unsupported(nowhere));
    for index in [4, 0xffff, 1 << 30, !0 - 1, !0] {
        assert_eq!(run(index, (last, 2, 7)), expected, "{index:x}");
    }
}

const DEPTHS: u32 = 0xc_0000;
const DEPTH_TEST: u32 = 1 << 8;
const WRITE_DEPTHS: u32 = 1 << 30;

/// Two triangles with the same depth, whose color has a byte for each component:
/// blue, green, red and alpha from the lowest on
fn flat([left, top, right, bottom]: [f32; 4], z: f32, color: u32) -> Vec<u32> {
    let mut body = vec![6 << 16 | 0x34];
    for (x, y) in [
        (left, top),
        (left, bottom),
        (right, bottom),
        (left, top),
        (right, bottom),
        (right, top),
    ] {
        body.extend(floats([x, y, z]));
        body.push(color);
    }
    [set(r::SE_VTX_FMT_0, &[0x801, 0]), operation(0x35, &body)].concat()
}

/// Without textures, and with this in `RB3D_CNTL`
fn plain(control: u32) -> Vec<u32> {
    [
        set(r::PP_CNTL, &[0x1000]),
        set(r::PP_TXCBLEND, &PLAIN),
        set(r::RB3D_CNTL, &[6 << 10 | control]),
    ]
    .concat()
}

const RED: [u8; 4] = [255, 0, 0, 255];
const GREEN: [u8; 4] = [0, 255, 0, 255];
const BLACK: [u8; 4] = [0; 4];
const RED_BYTES: u32 = 0xffff_0000;
const GREEN_BYTES: u32 = 0xff00_ff00;

/// The way of ATI's driver for Mac OS 9: a rectangle that goes past the vertex unit,
/// with three corners in pixels, a texture without coordinates, and without colors
fn clear_depths(format: u32, z: f32) -> Vec<u32> {
    let mut body = vec![0x3_0038];
    for [x, y] in [[0.0, 0.0], [0.0, SIZE as f32], [SIZE as f32; 2]] {
        body.extend(floats([x, y, z, 1.0]));
        body.extend(floats([1.0; 4]));
    }
    [
        set(r::SE_VAP_CNTL, &[0x0024_0000]),
        set(r::SE_VTE_CNTL, &[0x400]),
        set(r::PP_CNTL, &[0x1010]),
        set(r::PP_TXCBLEND, &TEXTURED),
        set(r::PP_TXFORMAT_X, &[0xff43_0400]),
        set(r::RB3D_CNTL, &[6 << 10 | DEPTH_TEST | 1 << 1]),
        set(r::RB3D_PLANEMASK, &[0]),
        set(r::RB3D_ZSTENCILCNTL, &[format | WRITE_DEPTHS | 7 << 4]),
        set(r::SE_VTX_FMT_0, &[0x1803, 0]),
        operation(0x35, &body),
        set(r::SE_VAP_CNTL, &[0x0024_0001]),
        set(r::SE_VTE_CNTL, &[0x143f]),
        set(r::RB3D_PLANEMASK, &[!0]),
    ]
    .concat()
}

#[test]
fn near_things_hide_far_ones() {
    for format in [0, 2] {
        let pixel = picture(&[
            set(r::RB3D_DEPTHOFFSET, &[DEPTHS, SIZE]),
            clear_depths(format, 1.0),
            plain(DEPTH_TEST),
            // Less or equal. The matrix turns depths around: 0.5 is nearer than -0.5.
            set(r::RB3D_ZSTENCILCNTL, &[format | WRITE_DEPTHS | 2 << 4]),
            flat([0.0, 0.0, 32.0, 64.0], 0.5, RED_BYTES),
            flat(FULL, -0.5, GREEN_BYTES),
        ]);
        assert_eq!([pixel(0, 0), pixel(31, 63)], [RED; 2]);
        assert_eq!([pixel(32, 0), pixel(63, 63)], [GREEN; 2]);
    }
}

/// Quake 3 for Mac OS 9 clears depths with this while it plays.
#[test]
fn a_command_clears_all_depths() {
    let clear = |format, value| {
        [
            plain(DEPTH_TEST),
            set(r::RB3D_DEPTHOFFSET, &[DEPTHS, SIZE]),
            set(r::RB3D_ZSTENCILCNTL, &[format | WRITE_DEPTHS | 2 << 4]),
            set(r::RB3D_DEPTHCLEARVALUE, &[value]),
            // With 256 pixels for each word
            operation(0x32, &[0, SIZE * SIZE / 256, 0]),
        ]
        .concat()
    };
    // The farthest depth, and a near one
    for (value, expected) in [(0xffff, GREEN), (0x1000, RED)] {
        let pixel = picture(&[
            clear(0, 0xffff),
            flat(FULL, 0.0, RED_BYTES),
            clear(0, value),
            flat(FULL, -0.5, GREEN_BYTES),
        ]);
        assert_eq!([pixel(0, 0), pixel(63, 63)], [expected; 2], "{value:x}");
    }
    let draw = draw(&[clear(2, 0x12ff_ffff)]);
    assert_eq!(draw.inputs[0].values[0][2], 1.0);
    assert_eq!(draw.stencil.unwrap().reference, 0x12);
}

/// Grapher in Mac OS X 10.4 has several windows. Each has its own part of the mask, and
/// all depths of a window are cleared from where its part begins.
#[test]
fn masks_of_depths_begin_where_a_register_says() {
    let clear = |mask, start| {
        [
            plain(DEPTH_TEST),
            set(r::RB3D_DEPTHOFFSET, &[DEPTHS, SIZE]),
            set(r::RB3D_ZSTENCILCNTL, &[WRITE_DEPTHS | 2 << 4]),
            set(r::RB3D_DEPTHCLEARVALUE, &[0xffff]),
            // The number itself, as it is what this test is about
            set(0x1c34, &[mask]),
            operation(0x32, &[start, SIZE * SIZE / 256, 0]),
        ]
    };
    let pixel = picture(&[
        clear(0, 0).concat(),
        flat(FULL, 0.0, RED_BYTES),
        clear(0x5a00, 0x5a00).concat(),
        flat(FULL, -0.5, GREEN_BYTES),
    ]);
    assert_eq!([pixel(0, 0), pixel(63, 63)], [GREEN; 2]);
    for (mask, start) in [(0, 16), (0x5a00, 0), (0x5a00, 0x5a10)] {
        let error = error(&clear(mask, start));
        assert!(matches!(error, DrawError::Unsupported(_)), "{start:x}");
    }
}

/// ATI's OpenGL for Mac OS 9 turns the direction of depths around in every second
/// picture of Unreal Tournament, and clears to the middle in both.
#[test]
fn depths_can_be_cleared_to_the_middle() {
    let clear = |format: u32, compare: u32, value| {
        [
            plain(DEPTH_TEST),
            set(r::RB3D_DEPTHOFFSET, &[DEPTHS, SIZE]),
            set(
                r::RB3D_ZSTENCILCNTL,
                &[format | WRITE_DEPTHS | compare << 4],
            ),
            // The number itself, as it is what this test is about
            set(0x1c30, &[value]),
            operation(0x32, &[0, SIZE * SIZE / 256, 0]),
        ]
        .concat()
    };
    // Less or equal, then greater or equal
    let pictures = [2, 4].map(|compare| {
        let pixel = picture(&[
            clear(0, compare, 0x7fff),
            // Nearer than the middle on the left, farther on the right
            flat([0.0, 0.0, 32.0, 64.0], 0.5, RED_BYTES),
            flat([32.0, 0.0, 64.0, 64.0], -0.5, GREEN_BYTES),
        ]);
        [pixel(10, 10), pixel(50, 50)]
    });
    assert_eq!(pictures, [[RED, BLACK], [BLACK, GREEN]]);
    // What the game writes, for depths with 24 bits
    let draw = draw(&[clear(2, 4, 0x007f_ffff)]);
    assert!((draw.inputs[0].values[0][2] - 0.5).abs() < 1e-6);
    assert_eq!(draw.stencil.unwrap().reference, 0);
}

#[test]
fn rectangles_have_a_fourth_corner() {
    let mut board = TestBoard::default();
    let commands = [setup(), clear_depths(0, 0.25)].concat();
    Card::default().run(&commands, &mut board);
    let draw = board.draw();
    assert_eq!(draw.indices, [0, 1, 2, 0, 2, 3]);
    let size = SIZE as f32;
    let corner = draw.inputs[0].values[3];
    assert_eq!(corner, [size, 0.0, 0.25, 1.0]);
    assert_eq!(draw.color_mask, [false; 4]);
    assert!(draw.depth.is_some_and(|depth| depth.write));
    assert_eq!(draw.ignored, [""; 0]);
}

#[test]
fn faces_can_be_hidden() {
    // Counterclockwise is the front. It goes, then the other ones.
    for (faces, expected) in [(0x0800_aac7, BLACK), (0x0800_aad9, RED), (0x0800_aac6, RED)] {
        let pixel = picture(&[
            plain(0),
            set(r::SE_CNTL, &[faces]),
            flat(FULL, 0.0, RED_BYTES),
        ]);
        assert_eq!(pixel(10, 20), expected, "{faces:x}");
    }
}

#[test]
fn some_components_can_stay() {
    let pixel = picture(&[
        plain(1 << 1),
        set(r::RB3D_PLANEMASK, &[0xff00_ff00]),
        flat(FULL, 0.0, 0xffff_ffff),
    ]);
    assert_eq!(pixel(5, 5), GREEN);
}

#[test]
fn stencils_and_shifts_come_from_the_registers() {
    use vblub_radeon::draw::{DepthFormat, StencilOperation};
    use vblub_radeon::spirv::Compare;
    let draw = draw(&[
        plain(1 << 7),
        set(
            r::RB3D_ZSTENCILCNTL,
            &[2 | 3 << 12 | 2 << 16 | 3 << 20 | 5 << 24],
        ),
        set(r::RB3D_STENCILREFMASK, &[0x1234_0056]),
        set(r::SE_CNTL, &[0x0804_aadf]),
        set(r::SE_ZBIAS_FACTOR, &floats([-1.0, -0.5])),
        flat(FULL, 0.0, RED_BYTES),
    ]);
    let depth = draw.depth.unwrap();
    assert_eq!(depth.format, DepthFormat::Stencil8Integer24);
    assert_eq!((depth.compare, depth.write), (Compare::Always, false));
    let stencil = draw.stencil.unwrap();
    let masks = [stencil.reference, stencil.compare_mask, stencil.write_mask];
    assert_eq!(masks, [0x56, 0x34, 0x12]);
    assert_eq!(stencil.front, stencil.back);
    assert_eq!(stencil.front.compare, Compare::Equal);
    assert_eq!(stencil.front.fail, StencilOperation::Replace);
    assert_eq!(stencil.front.depth_pass, StencilOperation::IncrementClamp);
    assert_eq!(stencil.front.depth_fail, StencilOperation::Invert);
    let bias = draw.depth_bias[0].unwrap();
    assert_eq!((bias.slope, bias.constant), (-1.0, -0.5));
}

#[test]
fn pixels_without_alpha_are_not_drawn() {
    let at = picture(&[
        rectangle(FULL, [0.0, 0.0, 1.0, 1.0], false),
        rectangle(FULL, [1.0, 0.0, 0.0, 0.0], false),
    ]);
    assert_eq!(at(5, 5), [0, 0, 255, 255]);
}

#[test]
fn windows_and_scissors_limit_the_target() {
    let area = |left, top, right, bottom| Area {
        left,
        top,
        right,
        bottom,
    };
    let rectangle = rectangle(FULL, [1.0; 4], false);
    let window = draw(std::slice::from_ref(&rectangle));
    assert_eq!(window.areas, [area(0, 0, SIZE, SIZE)]);
    let corners = set(r::RE_SCISSOR_TL_0, &[6 << 16 | 5, 100 << 16 | 40]);
    // Only when it is switched on
    let without = draw(&[corners.clone(), rectangle.clone()]);
    assert_eq!(without.areas, window.areas);
    let on = set(r::RE_AUX_SCISSOR_CNTL, &[1 << 28]);
    let with = draw(&[corners, on.clone(), rectangle.clone()]);
    assert_eq!(with.areas, [area(5, 6, 41, SIZE)]);
    let empty = set(r::RE_SCISSOR_TL_0, &[5, 4]);
    assert_eq!(draw(&[empty, on.clone(), rectangle.clone()]).areas, []);

    // The window can begin elsewhere. That limits what is drawn, but does not move it.
    let start = set(r::RE_TOP_LEFT, &[20 << 16 | 10]);
    let end = set(r::RE_WIDTH_HEIGHT, &[35 << 16 | 25]);
    let small = [start, end].concat();
    let with = draw(&[small.clone(), rectangle.clone()]);
    assert_eq!(with.areas, [area(10, 20, 26, 36)]);
    assert_eq!(with.viewport, window.viewport);
    assert_eq!(with.ignored, [""; 0]);
    let corners = set(r::RE_SCISSOR_TL_0, &[6 << 16 | 15, 30 << 16 | 40]);
    let with = draw(&[small, corners, on, rectangle]);
    assert_eq!(with.areas, [area(15, 20, 26, 31)]);
}

/// The renderer hashes a program only when it has another address.
#[test]
fn programs_stay_the_same_until_their_registers_change() {
    let mut commands = rectangle(FULL, [1.0; 4], false);
    let operation = commands.split_off(commands.len() - operation(0x29, &[0; 2 + 4 * 8]).len());
    let mut card = Card::default();
    card.run(&[setup(), commands].concat(), &mut TestBoard::default());
    let mut draw = |change: Vec<u32>| {
        let mut board = TestBoard::default();
        card.run(&[change, operation.clone()].concat(), &mut board);
        let draw = board.draw();
        (draw.fragment_program, draw.vertex_program)
    };
    let first = draw(vec![]);
    // Something else changes, and a stage and a unit that are off
    let others = [
        set(r::RB3D_BLENDCOLOR, &[0x1234_5678]),
        set(r::PP_TXCBLEND + 0x50, &[7; 4]),
        set(r::PP_TXFORMAT_X, &[3 << 16]),
    ];
    let again = draw(others.concat());
    assert!(Arc::ptr_eq(&first.0, &again.0) && Arc::ptr_eq(&first.1, &again.1));

    // Each register of the stage counts. What was there before is found again.
    for (n, change) in [1 << 19, 1 << 8, 1 << 19, 1 << 8].into_iter().enumerate() {
        let address = r::PP_TXCBLEND + n as u32 * 4;
        let changed = draw(set(address, &[PLAIN[n] ^ change]));
        assert_ne!(changed.0, first.0, "{n}");
        assert!(Arc::ptr_eq(&changed.1, &first.1));
        let back = draw(set(address, &[PLAIN[n]]));
        assert!(Arc::ptr_eq(&back.0, &first.0));
    }
    // A stage or a unit more
    let stage = draw(
        [
            set(r::PP_TXCBLEND + 0x10, &PLAIN),
            set(r::PP_CNTL, &[0x0080_3000]),
        ]
        .concat(),
    );
    assert_ne!(stage.0, first.0);
    let unit = |use_of: u32| {
        let on = set(r::PP_CNTL, &[0x0080_1010]);
        [on, set(r::PP_TXFORMAT_X, &[use_of << 16])].concat()
    };
    let [plain, projected] = [0, 3].map(|use_of| draw(unit(use_of)).0);
    assert_ne!(plain, projected);

    // The other way through the vertex unit has another program.
    let past = draw(set(r::SE_VAP_CNTL, &[0x0024_0000]));
    assert_ne!(past.1, first.1);
}

/// Quake 3 for Mac OS 9 draws what is behind a portal with one, as the viewer sees it.
#[test]
fn clip_planes_hide_what_is_behind_them() {
    // The viewer is 10 pixels further to the right than the corner of the model.
    let model = [
        set(r::SE_TCL_MATRIX_SEL_0, &[0x0a]),
        vectors(
            0xa8,
            &[
                [1.0, 0.0, 0.0, -10.0],
                [0.0, 1.0, 0.0, 0.0],
                [0.0, 0.0, 1.0, 0.0],
                [0.0, 0.0, 0.0, 1.0],
            ],
        ),
    ]
    .concat();
    let control = |bits: u32| set(r::SE_TCL_UCP_VERT_BLEND_CTL, &[bits]);
    let rectangle = || rectangle(FULL, [1.0; 4], false);
    // The first column that is drawn, with the third plane: X is at least `least`.
    let first = |least: f32, bits: u32| {
        let plane = vectors(0x62, &[[1.0, 0.0, 0.0, -least]]);
        let picture = picture(&[model.clone(), plane, control(bits), rectangle()]);
        let mut row = (0..SIZE).map(|x| picture(x, 40)[0]);
        let first = row.position(|value| value != 0);
        assert!(row.all(|value| value != 0));
        first
    };
    const THIRD: u32 = 1 << 4;
    assert_eq!(first(20.0, 0), Some(0));
    assert_eq!(first(20.0, THIRD), Some(30));
    assert_eq!(first(20.0, THIRD | 1 << 1), Some(20));
    // In clip coordinates, the middle is 0.
    assert_eq!(first(0.0, THIRD | 1 << 0), Some(32));
    assert_eq!(first(20.0, THIRD | 1 << 11), Some(0));
    assert_eq!(first(100.0, THIRD), None);

    // Nothing leads back from a matrix that makes everything flat. If it makes a point
    // of everything, there is nothing to hide.
    let ignored = |matrix: [[f32; 4]; 4]| {
        let matrix = vectors(0xa0, &matrix);
        let draw = draw(&[model.clone(), matrix, control(THIRD), rectangle()]);
        assert_eq!(draw.vertex_interface.clip_planes, 0);
        draw.ignored
    };
    let [x, w] = [[1.0, 0.0, 0.0, 0.0], [0.0, 0.0, 0.0, 1.0]];
    let expected = ["clip planes with a flat matrix (SE_TCL_MATRIX_SEL_2)"];
    assert_eq!(ignored([x, x, x, w]), expected);
    assert_eq!(ignored([w; 4]), [""; 0]);
}

/// The numbers have room for 32768 by 32768, and to read a few of those takes seconds. Each
/// draw also has a limit, see `too_large_draws_are_refused` in `radeon-vulkan`.
#[test]
fn textures_have_a_largest_size() {
    let textured = || textured(FULL, FULL);
    let again = |change: Vec<u32>| {
        let mut commands = textured();
        // The same rectangle once more, with the change before it
        let at = commands.len() - operation(0x29, &[0; 2 + 4 * 12]).len();
        commands.splice(at..at, change);
        let mut board = TestBoard::default();
        Card::default().run(&[setup(), commands].concat(), &mut board);
        board
    };
    // Sizes as powers of two, and all levels
    let sized = |sizes: u32| again(set(0x1c54, &[0x110b_0000, sizes << 8 | 0x46]));
    let texture = sized(0xbb).draw().textures.remove(0);
    let sizes = (texture.width, texture.height, texture.levels);
    assert_eq!(sizes, (2048, 2048, 12));
    let refused = DrawError::Unsupported("textures this large (PP_TXFORMAT)");
    for sizes in [0x0c, 0xc0, 0xff] {
        assert_eq!(sized(sizes).error(), refused);
    }
    // A unit that is off can have any.
    let off = [set(0x1c54, &[0x110f_0000, 0xff46]), set(r::PP_CNTL, &[0])].concat();
    assert_eq!(again(off).draw().textures, []);
    // Of any size, with the longest lines
    let texture = again(set(0x1d04, &[!0, !0])).draw().textures.remove(0);
    let sizes = (texture.width, texture.height, texture.pitch);
    assert_eq!(sizes, (2048, 2048, Some(4096)));
    assert_eq!(texture.size(), 32 << 20);
}

#[test]
fn surfaces_come_from_the_registers() {
    let draw = draw(&[textured(FULL, FULL)]);
    assert_eq!(draw.ignored, Vec::<&str>::new());
    let target = draw.targets[0];
    assert_eq!((target.address, target.pitch), (SCREEN, SIZE));
    assert!(target.layout.macro_tiled);
    assert_eq!(target.layout.swap, Swap::Bytes32);
    let texture = draw.textures[0];
    assert_eq!((texture.address, texture.pitch), (WINDOW, Some(SIZE)));
    assert_eq!((texture.width, texture.height), (SIZE, SIZE));
    assert!(texture.layout.macro_tiled);
    assert_eq!(texture.layout.swap, Swap::None);
}

/// ATI's RAVE for Mac OS 9 sends S, T and Q. Here each vertex has another Q.
#[test]
fn coordinates_can_have_three_parts() {
    let q = [1.0, 2.0, 4.0, 0.5];
    let mut body = vec![QUADS];
    for (([x, y], [s, t]), q) in corners(FULL).into_iter().zip(corners(FULL)).zip(q) {
        body.extend(floats([x, y, 0.0, 1.0]));
        body.extend(floats([1.0; 4]));
        body.extend(floats([s * q, t * q, q]));
    }
    const PROJECTED: u32 = 3 << 16;
    let commands = [
        setup(),
        textured(FULL, FULL),
        set(r::SE_VTX_FMT_0, &[0x1803, 3]),
        set(r::PP_TXFORMAT_X, &[0xff40_0400 | PROJECTED]),
        operation(0x35, &body),
    ];
    let mut board = TestBoard::default();
    Card::default().run(&commands.concat(), &mut board);
    let Some(Event::Draw(draw)) = board.events.pop() else {
        panic!("not drawn");
    };
    // A projection divides by the last one.
    let places = draw.inputs[2]
        .values
        .iter()
        .map(|[s, t, _, q]| [s / q, t / q]);
    assert_eq!(places.collect::<Vec<_>>(), corners(FULL));

    // An array of three where the format promises four stays unknown.
    let three = [(VERTICES, 7, WORDS)];
    let formats = |sets| set(r::SE_VTX_FMT_0, &[0x801, sets]);
    let last = |sets| [formats(sets), operation(0x34, &[4 << 16 | 0xfed])].concat();
    assert!(matches!(run_with_arrays(&three, last(3)).0, Event::Draw(_)));
    let parts = [
        (VERTICES, 3, WORDS),
        (VERTICES, 1, WORDS),
        (VERTICES, 3, WORDS),
    ];
    assert!(matches!(run_with_arrays(&parts, last(3)).0, Event::Draw(_)));
    assert!(matches!(
        run_with_arrays(&parts, last(4)).0,
        Event::Undrawable(_)
    ));
}

/// A vertex can have eight colors, and programs read four. Renderers take 16 inputs.
#[test]
fn colors_that_nobody_reads_are_left_out() {
    let mut body = vec![QUADS];
    for [x, y] in corners(FULL) {
        body.extend(floats([x, y, 0.0, 1.0]));
        body.extend([0xffff_ffff; 8]);
        body.extend(floats([x, y]));
    }
    let draw = draw(&[
        plain(0),
        set(r::SE_VTX_FMT_0, &[0x5555 << 11 | 3, 2]),
        operation(0x35, &body),
    ]);
    let inputs = draw.inputs.iter().map(|input| input.index);
    assert_eq!(inputs.collect::<Vec<_>>(), [0, 1, 9, 13, 14, 2]);
    assert_eq!(
        draw.inputs[5].values[1],
        [corners(FULL)[1][0], corners(FULL)[1][1], 0.0, 1.0]
    );
}

/// ATI's RAVE for Mac OS 9 has no depths where a game does not test them.
#[test]
fn positions_can_have_no_depth() {
    let vertices = |format: u32, z: &[f32]| {
        let mut body = vec![4 << 16 | 0x3d];
        for ([x, y], w) in corners(FULL).into_iter().zip([1.0, 0.5, 0.25, 2.0]) {
            body.extend(floats([x, y]));
            body.extend(z.iter().map(|z| z.to_bits()));
            body.push(f32::to_bits(w));
            body.push(RED_BYTES);
        }
        draw(&[
            // Pixels, already divided, with 1/w
            set(r::SE_VAP_CNTL, &[0x0024_0000]),
            set(r::SE_VTE_CNTL, &[0x33f]),
            plain(0),
            set(r::SE_VTX_FMT_0, &[format, 0]),
            operation(0x35, &body),
        ])
    };
    let draw = vertices(0x802, &[]);
    assert_eq!(draw.inputs[0].values[2], [64.0, 64.0, 0.0, 0.25]);
    assert_eq!(draw, vertices(0x803, &[0.0]));
}

/// Future Cop draws lines with ATI's RAVE.
#[test]
fn lines_and_points_are_drawn() {
    let some = |count: u32, kind: u32| {
        let mut body = vec![count << 16 | 0x30 | kind];
        for [x, y] in corners(FULL).into_iter().take(count as usize) {
            body.extend(floats([x, y, 0.0]));
            body.push(RED_BYTES);
        }
        let format = set(r::SE_VTX_FMT_0, &[0x801, 0]);
        [plain(0), format, operation(0x35, &body)]
    };
    let vertices = |kind| some(4, kind);
    for (kind, ends) in [(2, vec![0, 1, 2, 3]), (3, vec![0, 1, 1, 2, 2, 3])] {
        let draw = draw(&vertices(kind));
        assert_eq!(draw.topology, Topology::Lines);
        // The last vertex gives a flat color, and comes first here.
        let turned = draw
            .indices
            .as_chunks::<2>()
            .0
            .iter()
            .flat_map(|&[a, b]| [b, a]);
        assert_eq!(turned.collect::<Vec<_>>(), ends, "{kind}");
    }
    let draw = draw(&vertices(1));
    assert_eq!(draw.topology, Topology::Points);
    assert_eq!(draw.indices, [0, 1, 2, 3]);
    // An edge of a face, with a third corner that tells where the face is
    let draw = self::draw(&some(3, 10));
    assert_eq!(draw.topology, Topology::Lines);
    assert_eq!(draw.indices, [1, 0]);
}

#[test]
fn points_have_the_size_of_the_register() {
    let middle = SIZE as f32 / 2.0;
    let mut body = vec![1 << 16 | 0x31];
    body.extend(floats([middle, middle, 0.0]));
    body.push(RED_BYTES);
    let pixels = |change: &[u32]| {
        let picture = picture(&[
            plain(0),
            flat(FULL, 0.0, 0),
            set(r::SE_VTX_FMT_0, &[0x801, 0]),
            change.to_vec(),
            operation(0x35, &body),
        ]);
        let places = (0..SIZE * SIZE).map(|n| (n % SIZE, n / SIZE));
        places.filter(|&(x, y)| picture(x, y)[0] != 0).count()
    };
    // Six pixels, and one if nobody says it
    assert_eq!(pixels(&set(r::RE_POINTSIZE, &[6 * 16])), 36);
    assert_eq!(pixels(&[]), 1);
}

/// Flurry in Mac OS X 10.2 is red when red is chosen, and ATI's RAVE has the same order.
#[test]
fn colors_as_numbers_begin_with_blue() {
    const RED_FIRST: u32 = 1 << 6;
    for (format, color) in [
        (0x1801, &[0.25, 0.5, 1.0, 0.75][..]),
        (0x1001, &[0.25, 0.5, 1.0]),
    ] {
        for (order, expected) in [(0, [1.0, 0.5, 0.25]), (RED_FIRST, [0.25, 0.5, 1.0])] {
            let mut body = vec![QUADS | order];
            for [x, y] in corners(FULL) {
                body.extend(floats([x, y, 0.0]));
                body.extend(color.iter().map(|part: &f32| part.to_bits()));
            }
            let format = set(r::SE_VTX_FMT_0, &[format, 0]);
            let draw = draw(&[plain(0), format, operation(0x35, &body)]);
            assert_eq!(draw.inputs[1].values[0][..3], expected, "{order:x}");
        }
    }
}

#[test]
fn what_is_missing_is_named() {
    let rectangle = || rectangle(FULL, [1.0; 4], false);
    let with = |address, value| draw(&[set(address, &[value]), rectangle()]).ignored;
    // Alpha that does not change like the color, a pattern, and a bit of a component
    assert_eq!(with(r::SE_CNTL, 0x0800_a6d7).len(), 1);
    assert_eq!(with(r::RE_CNTL, 1).len(), 1);
    let masked = [
        rectangle(),
        set(r::RB3D_PLANEMASK, &[!1]),
        set(r::RB3D_CNTL, &[6 << 10 | 1 << 1]),
        operation(0x35, &[&[QUADS], &floats([0.0; 32])[..]].concat()),
    ];
    let mut board = TestBoard::default();
    Card::default().run(&[setup(), masked.concat()].concat(), &mut board);
    assert!(matches!(board.events.pop(), Some(Event::Draw(draw)) if draw.ignored.len() == 1));

    let unsupported = |commands: &[Vec<u32>]| {
        let error = error(commands);
        assert!(matches!(error, DrawError::Unsupported(_)), "{error:?}");
    };
    unsupported(&[set(r::PP_CNTL_X, &[1 << 12]), rectangle()]);
    unsupported(&[operation(0x35, &[3 << 16 | 0x24])]);
    // Depths as floating point numbers, and a stage that compares
    let nothing = operation(0x35, &[QUADS & 0xffff]);
    let vertices = |change: Vec<u32>| [rectangle(), change, nothing.clone()].concat();
    for change in [
        [
            set(r::RB3D_CNTL, &[6 << 10 | 1 << 8]),
            set(r::RB3D_ZSTENCILCNTL, &[3]),
        ]
        .concat(),
        set(r::PP_TXCBLEND, &[5 << 28]),
    ] {
        let mut board = TestBoard::default();
        Card::default().run(&[setup(), vertices(change)].concat(), &mut board);
        let last = board.events.pop();
        assert!(
            matches!(last, Some(Event::Undrawable(DrawError::Unsupported(_)))),
            "{last:?}"
        );
    }
    let mut board = TestBoard::default();
    let short = operation(0x35, &[QUADS, 0, 0]);
    Card::default().run(&[setup(), rectangle(), short].concat(), &mut board);
    let last = board.events.pop();
    assert_eq!(last, Some(Event::Undrawable(DrawError::ShortVertex)));
}

#[test]
fn matrices_are_in_states() {
    let mut card = Card::default();
    let mut board = TestBoard::default();
    let commands = [
        setup(),
        set(r::SE_TCL_VECTOR_DATA, &[7, 8]),
        set(r::SE_TCL_SCALAR_INDX, &[1 << 16 | 0x100]),
    ];
    card.run(&commands.concat(), &mut board);
    let before = vblub_state::save(&card);
    card.run(&set(r::SE_TCL_SCALAR_DATA, &[9]), &mut board);
    let state = vblub_state::save(&card);
    assert_ne!(state, before);
    let mut again = Card::default();
    vblub_state::restore(&mut again, &state).unwrap();
    assert_eq!(vblub_state::save(&again), state);
    let mut pictures = [card, again].map(|mut card| {
        let mut board = TestBoard::default();
        card.run(&rectangle(FULL, [1.0; 4], false), &mut board);
        board.draw()
    });
    let [first, second] = &mut pictures;
    assert_eq!(first, second);
}

/// Leopard's driver sets the highest bit for textures that end with the border's color.
#[test]
fn borders_can_be_whole() {
    let body: Vec<u32> = [&[QUADS], &floats([0.0; 48])[..]].concat();
    let wrap = |filter| {
        let last = [set(r::PP_TXFILTER, &[filter]), operation(0x35, &body)];
        let mut board = TestBoard::default();
        let commands = [setup(), textured(FULL, FULL), last.concat()].concat();
        Card::default().run(&commands, &mut board);
        let Some(Event::Draw(draw)) = board.events.pop() else {
            panic!("nothing is drawn");
        };
        [draw.textures[0].wrap[0], draw.textures[0].wrap[1]]
    };
    let both = 6 << 23 | 6 << 27;
    assert_eq!(wrap(both), [Wrap::ClampHalfToBorder; 2]);
    assert_eq!(wrap(both | 1 << 31), [Wrap::ClampToBorder; 2]);
}

/// A word of a vertex program for a result: the kind of register, its number, and the
/// components to write
fn result(code: u32, kind: u32, index: u32, mask: u32) -> u32 {
    code | kind << 8 | index << 13 | mask << 20
}

const TEMPORARY: u32 = 0;
const INPUT: u32 = 1;
const CONSTANT: u32 = 2;
/// The number counts on from the address.
const FROM_ADDRESS: u32 = 1 << 4;
const UNUSED: u32 = 9;

/// A word for an operand; 4 and 5 are the components that are zero and one.
fn operand(kind: u32, index: u32, components: [u32; 4]) -> u32 {
    let all = (0..4).map(|n| components[n] << (13 + 3 * n));
    all.fold(kind | index << 5, |all, part| all | part)
}

/// Every kind of result, and single numbers, which all come from the first operand
#[test]
fn vertex_programs_run() {
    const SAME: [u32; 4] = [0, 1, 2, 3];
    const NOTHING: [u32; 4] = [4; 4];
    const ADD: u32 = 3;
    const FLOOR: u32 = 13;
    const LIGHT: u32 = 0x44;
    const POWER: u32 = 0x45;
    const RECIPROCAL: u32 = 0x46;
    let zero = operand(CONSTANT, 0, NOTHING);
    let copy = |kind, index, mask, from| [result(ADD, kind, index, mask), from, zero, UNUSED];
    let math =
        |code, index, mask, from| [result(code, TEMPORARY, index, mask), from, UNUSED, UNUSED];
    let program = [
        copy(4, 0, 15, operand(INPUT, 0, SAME)),
        // The color is (2, 3, 4, 0.5): 4 ^ 3, as 2 is more than 0
        math(LIGHT, 0, 15, operand(INPUT, 2, [0, 2, 4, 1])),
        // 2 ^ 3
        math(POWER, 1, 1, operand(INPUT, 2, [0, 4, 1, 4])),
        // 1 / 0.5
        math(RECIPROCAL, 1, 2, operand(INPUT, 2, [3; 4])),
        [
            result(FLOOR, 3, 0, 1),
            operand(CONSTANT, 1, [2; 4]),
            zero,
            UNUSED,
        ],
        copy(5, 0, 7, operand(TEMPORARY, 0, SAME)),
        copy(5, 0, 8, operand(INPUT, 2, SAME)),
        copy(5, 1, 3, operand(TEMPORARY, 1, SAME)),
        copy(5, 1, 12, operand(CONSTANT | FROM_ADDRESS, 98, SAME)),
        copy(6, 3, 15, operand(CONSTANT, 1, SAME)),
        copy(7, 0, 1, operand(CONSTANT, 1, [1; 4])),
        copy(8, 0, 1, operand(CONSTANT, 1, [0; 4])),
    ];
    let vector = |first: u32, words: &[u32]| {
        let index = set(r::SE_TCL_VECTOR_INDX, &[1 << 16 | first]);
        [index, stream::feed(r::SE_TCL_VECTOR_DATA, words)].concat()
    };
    let last = program.len() as u32 - 1;
    let mut body = vec![QUADS | 1 << 6];
    for [x, y] in corners(FULL) {
        body.extend(floats([x, y, 0.0, 1.0]));
        body.extend(floats([2.0, 3.0, 4.0, 0.5]));
    }
    let draw = draw(&[
        plain(0),
        set(r::SE_VTX_FMT_0, &[0x1803, 0]),
        vector(
            0,
            &[floats([0.0; 4]), floats([7.0, 0.25, 1.75, 1.0])].concat(),
        ),
        // The constants 96 to 99 are in the second half.
        vector(
            0x100,
            &[[0; 4], [0; 4], [0; 4], floats([5.0, 6.0, 7.0, 8.0])].concat(),
        ),
        vector(0x80, program.as_flattened()),
        set(r::SE_VAP_CNTL, &[5]),
        set(r::SE_VAP_PROGRAM_CNTL_0, &[last << 20, 99 << 16]),
        set(r::SE_TCL_OUTPUT_VTX_COMP_SEL, &[0x0308_0301]),
        set(r::PP_CNTL, &[0x0060_1010]),
        set(r::PP_FOG_COLOR, &[4 << 25 | 0x0000_ff00]),
        set(r::PP_TXFORMAT, &[3 << 24 | 6]),
        operation(0x35, &body),
    ]);
    let mut inputs = [[0.0; 4]; 32];
    for input in &draw.inputs {
        inputs[usize::from(input.index)] = input.values[1];
    }
    let outputs = draw.vertex_program.run(&inputs, &draw.vertex_block[..256]);
    let of = |register: u8| {
        let (_, components) = draw
            .fragment_interface
            .registers
            .iter()
            .find(|r| r.0 == register)?;
        let Initial::Varying { index, .. } = components[0] else {
            return None;
        };
        let output = draw.vertex_interface.varyings[usize::from(index)].output;
        Some(outputs[usize::from(output)])
    };
    assert_eq!(outputs[0], [SIZE as f32, 0.0, 0.0, 1.0]);
    assert_eq!(of(6), Some([1.0, 2.0, 64.0, 0.5]));
    assert_eq!(of(11), Some([8.0, 2.0, 7.0, 8.0]));
    assert_eq!(of(0), Some([7.0, 0.25, 1.75, 1.0]));
    let Fog::Linear(varying) = draw.fragment_interface.fog else {
        panic!("no fog")
    };
    let output = draw.vertex_interface.varyings[usize::from(varying)].output;
    assert_eq!(outputs[usize::from(output)][3], 0.25);
    assert_eq!(draw.fragment_block[FRAGMENT_FOG][..3], [0.0, 1.0, 0.0]);
    assert!(draw.ignored.is_empty(), "{:?}", draw.ignored);
}

#[test]
fn pixels_can_be_counted() {
    let mut board = TestBoard::default();
    let commands = [
        set(r::RB3D_DEPTHPITCH, &[2 << 18 | SIZE]),
        set(r::RB3D_ZPASS_DATA, &[0]),
        set(r::RB3D_ZPASS_ADDR, &[0x40a_0420]),
    ];
    Card::default().run(&commands.concat(), &mut board);
    let count = Event::PixelCount {
        address: 0x40a_0420,
        is_first_pipe: true,
        swap: Swap::Bytes32,
    };
    assert_eq!(board.events, [Event::CountPixels, count]);
}
