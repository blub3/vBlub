//! Recordings of synthetic commands, and what their pictures must be, whoever
//! draws them: the program has a function `paint` for that.

use std::path::Path;

use super::paint;
use super::raster::{Drawn, Raster, png, replay};
use super::stream::*;
use vblub_radeon::card::Event;
use vblub_radeon::draw::Target;
use vblub_radeon::r300::Card;
use vblub_radeon::r300::registers as r;
use vblub_radeon::recording::{Recorder, Recording};

/// Width and height of the pictures
const SIZE: u32 = 64;
const WHITE: [f32; 4] = [1.0; 4];
const FIRST: u32 = 0x8_0000;
const SECOND: u32 = 0xa_0000;
/// Source alpha and one minus source alpha
const ALPHA: u32 = 1 | 5 << 16 | 6 << 24;
const ADD: u32 = 1 | 2 << 16 | 2 << 24;

/// [`setup`] for a small target, with x and y from -1 to 1 and y upwards
fn small() -> Vec<u32> {
    let half = SIZE as f32 / 2.0;
    [
        setup(),
        set(
            r::VAP_VPORT_ALIAS,
            &floats([half, half, -half, half, 0.5, 0.5]),
        ),
        set(r::SC_SCISSOR0, &[corner(0, 0), corner(SIZE - 1, SIZE - 1)]),
        to(FIRST),
    ]
    .concat()
}

/// Chooses a target with 32 bits.
fn to(address: u32) -> Vec<u32> {
    [
        set(r::RB3D_COLOROFFSET, &[address]),
        set(r::RB3D_COLORPITCH, &[SIZE | 6 << 21]),
    ]
    .concat()
}

type Vertex = ([f32; 4], [f32; 4]);

fn triangles(vertices: &[Vertex]) -> Vec<u32> {
    let mut body = vec![control(TRIANGLES, EMBEDDED, vertices.len() as u32)];
    for (position, color) in vertices {
        body.extend(floats(*position));
        body.extend(floats(*color));
    }
    operation(0x35, &body)
}

/// Two triangles with corners in the order left bottom, right bottom, right top,
/// left top
fn quad(vertices: [Vertex; 4]) -> Vec<u32> {
    let [a, b, c, d] = vertices;
    triangles(&[a, b, c, a, c, d])
}

/// A rectangle in clip coordinates
fn rectangle([left, bottom, right, top]: [f32; 4], z: f32, color: [f32; 4]) -> Vec<u32> {
    quad(
        [[left, bottom], [right, bottom], [right, top], [left, top]]
            .map(|[x, y]| ([x, y, z, 1.0], color)),
    )
}

/// The same with S in red and T in green. T is 0 at the top.
pub fn textured(area: [f32; 4]) -> Vec<u32> {
    let [left, bottom, right, top] = area;
    quad([
        ([left, bottom, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0]),
        ([right, bottom, 0.0, 1.0], [1.0, 1.0, 0.0, 1.0]),
        ([right, top, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]),
        ([left, top, 0.0, 1.0], [0.0, 0.0, 0.0, 1.0]),
    ])
}

/// Looks the color up in a texture with 32 bits and the nearest texel.
pub fn texture(address: u32, size: u32) -> Vec<u32> {
    // Alpha to red are components 3 to 0 in the order of the targets.
    let format = 12 | 3 << 9 | 2 << 12 | 1 << 15;
    [
        set(r::US_CONFIG, &[1 << 3]),
        set(r::US_TEX_INST, &[1 << 15]),
        set(r::TX_ENABLE, &[1]),
        // Clamp to edge
        set(r::TX_FILTER0, &[2 | 2 << 3 | 1 << 9 | 1 << 11]),
        set(r::TX_FORMAT0, &[(size - 1) | (size - 1) << 11]),
        set(r::TX_FORMAT1, &[format]),
        set(r::TX_OFFSET, &[address]),
    ]
    .concat()
}

fn no_texture() -> Vec<u32> {
    [set(r::TX_ENABLE, &[0]), fragment_copy(0)].concat()
}

/// Records commands, for a card with these words in its memory.
pub fn record(commands: &[Vec<u32>], memory: &[(u32, &[u32])]) -> Recording {
    let mut board = TestBoard::default();
    for (address, words) in memory {
        board.store(*address, words);
    }
    let mut card = Card::default();
    let mut recorder = Recorder::new(&card);
    recorder.run(
        &mut card,
        &[small(), commands.concat()].concat(),
        &mut board,
    );
    recorder.finish()
}

pub struct Picture {
    pub raster: Raster,
    target: Target,
}

impl Picture {
    fn at(&self, x: u32, y: u32) -> [u8; 4] {
        self.raster.picture(&self.target, x + 1, y + 1)[((x + 1) * (y + 1) - 1) as usize]
    }

    /// The pixels that are not black
    fn drawn(&self) -> Vec<(u32, u32)> {
        let pixels = self.raster.picture(&self.target, SIZE, SIZE);
        let places = (0..).zip(pixels).filter(|(_, color)| *color != [0; 4]);
        places.map(|(n, _)| (n % SIZE, n / SIZE)).collect()
    }
}

/// The last target after a recording has gone through a file
pub fn picture_of(recording: &Recording) -> Picture {
    let recording = Recording::from_bytes(&recording.to_bytes()).unwrap();
    let mut last = None;
    let raster = replay(&recording, &mut paint, &mut |_, event, drawn| {
        assert!(!matches!(event, Event::Undrawable(_)), "{event:?}");
        last = drawn.or(last);
    });
    let Drawn {
        target,
        width,
        height,
    } = last.unwrap();
    assert_eq!((width, height), (SIZE, SIZE));
    Picture {
        raster: raster.unwrap(),
        target,
    }
}

fn picture(commands: &[Vec<u32>]) -> Picture {
    let picture = picture_of(&record(commands, &[]));
    assert!(
        picture.raster.missing.is_empty(),
        "{:?}",
        picture.raster.missing
    );
    picture
}

#[test]
fn neighbours_share_each_pixel_once() {
    // Triangles around a point that is not in the middle of a pixel, or is
    for middle in [[0.1, -0.23], [1.0 / 64.0, 1.0 / 64.0], [0.0, 0.0]] {
        let corners = [[-0.5, -0.5], [0.5, -0.5], [0.5, 0.5], [-0.5, 0.5]];
        let color = [0.2, 0.4, 0.6, 1.0];
        let mut vertices = Vec::new();
        for n in 0..4 {
            for [x, y] in [middle, corners[n], corners[(n + 1) % 4]] {
                vertices.push(([x, y, 0.0, 1.0], color));
            }
        }
        let add = set(r::RB3D_BLENDCNTL, &[ADD]);
        let picture = picture(&[add, triangles(&vertices)]);
        for (x, y) in (0..SIZE).flat_map(|x| (0..SIZE).map(move |y| (x, y))) {
            let inside = (16..48).contains(&x) && (16..48).contains(&y);
            let expected = if inside { [51, 102, 153, 255] } else { [0; 4] };
            assert_eq!(picture.at(x, y), expected, "{x} {y} {middle:?}");
        }
    }
}

#[test]
fn y_goes_upwards_and_colors_change_evenly() {
    let vertices = [
        ([-1.0, -1.0, 0.0, 1.0], [0.0, 0.0, 0.0, 1.0]),
        ([1.0, -1.0, 0.0, 1.0], [1.0, 0.0, 0.0, 1.0]),
        ([1.0, 1.0, 0.0, 1.0], [1.0, 1.0, 0.0, 1.0]),
        ([-1.0, 1.0, 0.0, 1.0], [0.0, 1.0, 0.0, 1.0]),
    ];
    let picture = picture(&[quad(vertices)]);
    let part = |n: u32| ((n as f32 + 0.5) / SIZE as f32 * 255.0).round() as u8;
    for (x, y) in [(0, 0), (63, 0), (0, 63), (63, 63), (20, 40)] {
        assert_eq!(picture.at(x, y), [part(x), part(SIZE - 1 - y), 0, 255]);
    }
}

/// The right side is three times as far away as the left one.
#[test]
fn colors_follow_the_perspective() {
    let color = |red| [red, 0.0, 0.0, 1.0];
    let vertices = [
        ([-1.0, -1.0, 0.0, 1.0], color(0.0)),
        ([3.0, -3.0, 0.0, 3.0], color(1.0)),
        ([3.0, 3.0, 0.0, 3.0], color(1.0)),
        ([-1.0, 1.0, 0.0, 1.0], color(0.0)),
    ];
    let even = picture(&[quad(vertices)]);
    // At this share of the way in the window
    let way = |x: u32| (x as f32 + 0.5) / SIZE as f32;
    for x in [3, 32, 60] {
        let expected = way(x) / 3.0 / (1.0 - way(x) + way(x) / 3.0);
        let red = f32::from(even.at(x, 32)[0]) / 255.0;
        assert!((red - expected).abs() < 0.003, "{x}: {red} {expected}");
    }
}

/// Like OpenGL sees it: corners that go round counterclockwise on the screen
#[test]
fn front_faces_go_round_counterclockwise() {
    let area = [-1.0, -1.0, 1.0, 1.0];
    for (cull, seen) in [(0b001, false), (0b010, true), (0b101, true), (0b110, false)] {
        let picture = picture(&[set(r::SU_CULL_MODE, &[cull]), rectangle(area, 0.0, WHITE)]);
        assert_eq!(!picture.drawn().is_empty(), seen, "{cull:03b}");
    }
}

#[test]
fn nearer_things_hide_others_in_any_order() {
    let surface = [
        set(r::ZB_FORMAT, &[2]),
        set(r::ZB_DEPTHOFFSET, &[0xc_0000, SIZE]),
    ]
    .concat();
    // Fill the depth buffer, and then draw with "less".
    let clear = [
        set(r::ZB_CNTL, &[0b110, 7]),
        rectangle([-1.0, -1.0, 1.0, 1.0], 1.0, [0.0, 0.0, 0.0, 1.0]),
        set(r::ZB_CNTL, &[0b110, 1]),
    ]
    .concat();
    let near = rectangle([-1.0, -1.0, 0.25, 1.0], -0.5, [1.0, 0.0, 0.0, 1.0]);
    let far = rectangle([-0.25, -1.0, 1.0, 1.0], 0.5, [0.0, 1.0, 0.0, 1.0]);
    for things in [[near.clone(), far.clone()], [far, near]] {
        // One sample per pixel, or two, which have an order of their own
        for samples in [0, 1] {
            let samples = set(r::GB_AA_CONFIG, &[samples]);
            let commands = [samples, surface.clone(), clear.clone(), things.concat()];
            let picture = picture_of(&record(&commands, &[]));
            assert_eq!(picture.at(32, 32), [255, 0, 0, 255]);
            assert_eq!(picture.at(60, 32), [0, 255, 0, 255]);
        }
    }
}

/// As ATI's driver for Mac OS X does it for OpenGL's fog: the alpha of a color says how
/// much of the pixel is left. Here it is that of the only one.
#[test]
fn far_things_disappear_in_fog() {
    let picture = picture(&[
        set(r::GA_FOG_SCALE, &floats([-1.0, 1.0])),
        set(r::FG_FOG_COLOR_R, &[0, 0, 0x3ff]),
        set(r::FG_FOG_BLEND, &[1]),
        rectangle([-1.0, -1.0, 0.0, 1.0], 0.0, [1.0, 0.0, 0.0, 0.2]),
        rectangle([0.0, -1.0, 1.0, 1.0], 0.0, [1.0, 0.0, 0.0, 1.0]),
    ]);
    assert_eq!(picture.at(10, 32), [51, 0, 204, 51]);
    assert_eq!(picture.at(50, 32), [255, 0, 0, 255]);
}

/// How ATI's driver for Mac OS X reads pixels back
#[test]
fn bytes_are_swapped_on_the_way_to_the_host() {
    const HOST: u32 = 0x1000_0000;
    let area = [-1.0, -1.0, 1.0, 1.0];
    let half = [1.0, 0.0, 128.0 / 255.0, 0.0];
    let blue = [0.0, 0.0, 64.0 / 255.0, 1.0];
    // Format, swap, and a pixel as the host's processor reads it, big-endian
    let colors: [(u32, u32, &[u8]); 6] = [
        (6, 0, &[0xc0, 0x00, 0xff, 0xff]),
        (6, 2, &[0xff, 0xff, 0x00, 0xc0]),
        (6, 1, &[0x00, 0xc0, 0xff, 0xff]),
        (6, 3, &[0xff, 0xff, 0xc0, 0x00]),
        (4, 0, &[0x18, 0xf8]),
        (4, 1, &[0xf8, 0x18]),
    ];
    for (format, swap, expected) in colors {
        // The second draw also has to read what the first one wrote.
        let recording = record(
            &[
                set(r::RB3D_COLOROFFSET, &[HOST]),
                set(r::RB3D_COLORPITCH, &[SIZE | format << 21 | swap << 19]),
                rectangle(area, 0.0, half),
                set(r::RB3D_BLENDCNTL, &[ADD]),
                rectangle(area, 0.0, blue),
            ],
            &[],
        );
        let mut pixel = vec![0; expected.len()];
        let memory = picture_of(&recording).raster.memory;
        memory.read_all(HOST + (SIZE + 3) * pixel.len() as u32, &mut pixel);
        assert_eq!(pixel, expected, "format {format}, swap {swap}");
    }

    let depths: [(u32, u32, &[u8]); 4] = [
        (0, 0, &[0x00, 0x40]),
        (0, 1, &[0x40, 0x00]),
        (2, 0, &[0x00, 0x00, 0x00, 0x40]),
        (2, 2, &[0x40, 0x00, 0x00, 0x00]),
    ];
    for (format, swap, expected) in depths {
        let bytes = expected.len() as u32;
        let recording = record(
            &[
                set(r::ZB_FORMAT, &[format]),
                set(r::ZB_DEPTHOFFSET, &[HOST, SIZE | swap << 19]),
                set(r::ZB_CNTL, &[0b110, 7]),
                rectangle(area, -0.5, WHITE),
            ],
            &[],
        );
        let mut pixel = vec![0; expected.len()];
        let memory = picture_of(&recording).raster.memory;
        memory.read_all(HOST + (SIZE + 3) * bytes, &mut pixel);
        assert_eq!(pixel, expected, "format {format}, swap {swap}");
    }
}

/// The screen saver with the headlines clears its depths like this.
#[test]
fn an_empty_mask_means_the_depth_for_clearing() {
    let near = rectangle([-1.0, -1.0, 1.0, 1.0], -0.5, [1.0, 0.0, 0.0, 1.0]);
    let far = rectangle([-1.0, -1.0, 0.0, 1.0], 0.5, [0.0, 1.0, 0.0, 1.0]);
    // Blocks of 4 pixels and of 8, whose words clear four times as much
    for (samples, blocks, words) in [(0, 0, 8), (1, 0, 8), (0, 1, 2)] {
        let recording = record(
            &[
                set(r::GB_AA_CONFIG, &[samples]),
                set(r::ZB_FORMAT, &[2]),
                set(r::ZB_DEPTHOFFSET, &[0xc_0000, SIZE, 0xffff_ff05]),
                // Draws with "always", and leaves what is near everywhere.
                set(r::ZB_CNTL, &[0b110, 7]),
                near.clone(),
                set(r::GB_Z_PEQ_CONFIG, &[blocks]),
                set(r::ZB_ZMASK_PITCH, &[SIZE]),
                operation(0x32, &[0, words, 0]),
                set(r::ZB_BW_CNTL, &[1 << 2]),
                // "Less", and only where the stencil is 5, which only the clear
                // writes.
                set(r::ZB_CNTL, &[0b111, 1 | 2 << 3]),
                set(r::ZB_STENCILREFMASK, &[0xff05]),
                far.clone(),
            ],
            &[],
        );
        let picture = picture_of(&recording);
        assert_eq!(picture.at(10, 60), [0, 255, 0, 255], "{samples} {blocks}");
        assert_eq!(picture.at(10, 2), [0, 255, 0, 255], "{samples} {blocks}");
        assert_eq!(picture.at(50, 32), [255, 0, 0, 255], "{samples} {blocks}");
    }
}

#[test]
fn what_leaves_the_depth_range_is_cut_off() {
    // Z goes from -2 to 2, and the range is from -1 to 1.
    let vertices = [[-1.0, -1.0], [1.0, -1.0], [1.0, 1.0], [-1.0, 1.0]]
        .map(|[x, y]| ([x, y, x * 2.0, 1.0], WHITE));
    let drawn = picture(&[quad(vertices)]).drawn();
    assert!(drawn.iter().all(|(x, _)| (16..48).contains(x)));
    assert_eq!(drawn.len(), 32 * 64);

    // A corner behind the viewer: the triangle gets wider without an end, from
    // y -0.5 upwards. At y 0 its edges are at x -0.75 and 0.75.
    let behind = triangles(&[
        ([-0.5, -0.5, 0.0, 1.0], WHITE),
        ([0.5, -0.5, 0.0, 1.0], WHITE),
        ([0.0, 1.5, 0.0, -1.0], WHITE),
    ]);
    let drawn = picture(&[behind]).drawn();
    assert!(drawn.iter().all(|(_, y)| *y < 48));
    let line = drawn.iter().filter(|(_, y)| *y == 31).map(|(x, _)| *x);
    assert!(line.eq(8..56));
    assert!(drawn.contains(&(0, 0)) && drawn.contains(&(63, 0)));
}

#[test]
fn transparent_things_let_the_others_through() {
    let picture = picture(&[
        rectangle([-1.0, -1.0, 1.0, 1.0], 0.0, [0.0, 0.0, 1.0, 1.0]),
        set(r::RB3D_BLENDCNTL, &[ALPHA]),
        rectangle([-1.0, -1.0, 0.0, 1.0], 0.0, [1.0, 0.0, 0.0, 0.2]),
    ]);
    // Alpha is blended like the colors: 0.2 * 0.2 + 0.8
    assert_eq!(picture.at(10, 10), [51, 0, 204, 214]);
    assert_eq!(picture.at(40, 10), [0, 0, 255, 255]);
}

const TEXELS: [u32; 4] = [0xffff_0000, 0xff00_ff00, 0xff00_00ff, 0x8011_2233];

#[test]
fn textures_have_their_first_line_at_the_top() {
    // Lines are at least 32 bytes long.
    let mut lines = [0; 16];
    (lines[0], lines[1], lines[8], lines[9]) = (TEXELS[0], TEXELS[1], TEXELS[2], TEXELS[3]);
    let commands = [texture(0x1000, 2), textured([-1.0, -1.0, 1.0, 1.0])];
    let picture = picture_of(&record(&commands, &[(0x1000, &lines)]));
    assert!(
        picture.raster.missing.is_empty(),
        "{:?}",
        picture.raster.missing
    );
    assert_eq!(picture.at(31, 31), [255, 0, 0, 255]);
    assert_eq!(picture.at(32, 31), [0, 255, 0, 255]);
    assert_eq!(picture.at(31, 32), [0, 0, 255, 255]);
    assert_eq!(picture.at(32, 32), [0x11, 0x22, 0x33, 0x80]);
}

/// Something like windows: drawn into a texture first, and then that several
/// times to the screen. The recording has zeros for the texture.
fn windows() -> Recording {
    let shade = |red, green, blue| [red, green, blue, 1.0];
    let window = [
        to(SECOND),
        rectangle([-1.0, -1.0, 1.0, 1.0], 0.0, shade(0.8, 0.8, 0.8)),
        rectangle([-1.0, 0.75, 1.0, 1.0], 0.0, shade(0.2, 0.4, 0.8)),
        triangles(&[
            ([-0.6, -0.7, 0.0, 1.0], shade(1.0, 0.0, 0.0)),
            ([0.6, -0.7, 0.0, 1.0], shade(0.0, 1.0, 0.0)),
            ([0.0, 0.5, 0.0, 1.0], shade(0.0, 0.0, 1.0)),
        ]),
    ];
    let screen = [
        to(FIRST),
        rectangle([-1.0, -1.0, 1.0, 1.0], 0.0, shade(0.2, 0.4, 0.4)),
        texture(SECOND, SIZE),
        textured([-0.75, -0.25, 0.25, 0.75]),
        textured([-0.25, -0.75, 0.75, 0.25]),
        no_texture(),
        set(r::RB3D_BLENDCNTL, &[ALPHA]),
        rectangle([-1.0, -1.0, 1.0, -0.875], 0.0, [1.0, 1.0, 1.0, 0.5]),
    ];
    record(&[window.concat(), screen.concat()], &[])
}

#[test]
fn a_target_can_be_a_texture_afterwards() {
    let recording = windows();
    let picture = picture_of(&recording);
    assert!(
        picture.raster.missing.is_empty(),
        "{:?}",
        picture.raster.missing
    );
    assert_eq!(picture.target.address, FIRST);
    // The background, and the title bars of both windows
    assert_eq!(picture.at(2, 2), [51, 102, 102, 255]);
    assert_eq!(picture.at(10, 9), [51, 102, 204, 255]);
    assert_eq!(picture.at(26, 25), [51, 102, 204, 255]);
    // The second window covers the first one.
    assert_eq!(picture.at(38, 28), [204, 204, 204, 255]);

    // To look at, and for the example `replay`
    let folder = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let pixels = picture.raster.picture(&picture.target, SIZE, SIZE);
    std::fs::write(folder.join("windows.png"), png::encode(SIZE, SIZE, &pixels)).unwrap();
    std::fs::write(folder.join("windows.radeon"), recording.to_bytes()).unwrap();
}

/// What is drawn with several samples has a buffer of its own. A draw that
/// resolves makes a picture of it, in tiles, and its own colors do not matter.
#[test]
fn samples_become_a_picture() {
    // Not half an alpha: that is 127.5 of 255, and devices may round it either way.
    let (red, blue) = ([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 0.25]);
    let tiled = SIZE | 6 << 21 | 1 << 16 | 1 << 17;
    let recording = record(
        &[
            to(SECOND),
            set(r::RB3D_COLORPITCH, &[tiled]),
            set(r::GB_AA_CONFIG, &[1 | 2 << 1]),
            rectangle([-1.0, 0.0, 1.0, 1.0], 0.0, red),
            rectangle([-1.0, -1.0, 1.0, 0.0], 0.0, blue),
            set(r::RB3D_AARESOLVE_OFFSET, &[FIRST, SIZE, 1]),
            // Things that would change the colors
            set(r::RB3D_BLENDCNTL, &[ADD]),
            set(r::FG_ALPHA_FUNC, &[1 << 11]),
            // The right part, without the uppermost 16 lines
            rectangle([0.0, -1.0, 1.0, 0.5], 0.0, WHITE),
        ],
        &[],
    );
    let picture = picture_of(&recording);
    let target = picture.target;
    assert_eq!((target.address, target.pitch), (FIRST, SIZE));
    assert!(target.layout.macro_tiled);
    let drawn = picture.drawn();
    assert_eq!(drawn.len(), 32 * 48);
    assert!(drawn.iter().all(|&(x, y)| x >= 32 && y >= 16));
    for (place, color) in [
        ([32, 16], [255, 0, 0, 255]),
        ([63, 31], [255, 0, 0, 255]),
        ([32, 32], [0, 0, 255, 64]),
        ([63, 63], [0, 0, 255, 64]),
    ] {
        let [x, y] = place;
        assert_eq!(picture.at(x, y), color, "{place:?}");
    }
}

/// Chess clears its background like this from its second picture on.
#[test]
fn an_empty_mask_means_the_color_for_clearing() {
    let (red, blue) = ([1.0, 0.0, 0.0, 1.0], [0.0, 0.0, 1.0, 1.0]);
    let recording = record(
        &[
            set(r::GB_AA_CONFIG, &[1]),
            rectangle([-1.0, -1.0, 1.0, 1.0], 0.0, blue),
            set(r::RB3D_COLOR_CLEAR_VALUE, &[0x8000_ff00]),
            operation(0x38, &[0, SIZE * SIZE / 512, 0]),
            set(r::RB3D_CMASK_PITCH, &[SIZE]),
            set(r::RB3D_CCTL, &[0b11 << 9]),
            // Blending needs the color, and the second draw clears nothing again.
            set(r::RB3D_BLENDCNTL, &[ADD]),
            rectangle([-1.0, 0.0, 0.0, 1.0], 0.0, red),
            rectangle([-1.0, -1.0, 0.0, 0.0], 0.0, red),
        ],
        &[],
    );
    let picture = picture_of(&recording);
    assert_eq!(picture.at(10, 10), [255, 255, 0, 255]);
    assert_eq!(picture.at(10, 50), [255, 255, 0, 255]);
    for place in [[40, 0], [63, 63]] {
        assert_eq!(
            picture.at(place[0], place[1]),
            [0, 255, 0, 128],
            "{place:?}"
        );
    }
}

/// The way Leopard shows a finished picture: a point as large as the window,
/// from and to targets that announce swapped bytes
#[test]
fn a_point_can_show_a_picture() {
    let swapped = set(r::RB3D_COLORPITCH, &[SIZE | 6 << 21 | 2 << 19]);
    let red = [1.0, 0.0, 0.0, 1.0];
    let blue = [0.0, 0.0, 1.0, 1.0];
    let picture = picture(&[
        small(),
        swapped.clone(),
        rectangle([-1.0, 0.0, 1.0, 1.0], 0.0, red),
        rectangle([-1.0, -1.0, 1.0, 0.0], 0.0, blue),
        to(SECOND),
        swapped,
        texture(FIRST, SIZE),
        // Window coordinates without a division
        set(r::VAP_VTE_CNTL, &[0]),
        // The place on the point comes to temporary 0.
        set(r::GB_ENABLE, &[1 | 1 << 16]),
        set(r::RS_COUNT, &[2, 0]),
        set(r::RS_IP, &[1 << 16 | 4 << 19 | 5 << 22]),
        set(r::RS_INST, &[1 << 3]),
        set(r::GA_POINT_S0, &floats([0.0, 1.0, 1.0, 0.0])),
        // 32 by 64 pixels, in units of 1/6 pixel
        set(r::GA_POINT_SIZE, &[(64 * 6) | ((32 * 6) << 16)]),
        operation(
            0x35,
            &[
                vec![control(1, EMBEDDED, 1)],
                floats([32.0, 32.0, 0.0, 1.0]).to_vec(),
                floats([0.0; 4]).to_vec(),
            ]
            .concat(),
        ),
    ]);
    let drawn = picture.drawn();
    assert_eq!(drawn.len(), 32 * 64);
    assert!(drawn.iter().all(|(x, _)| (16..48).contains(x)));
    assert_eq!(picture.at(20, 10), [255, 0, 0, 255]);
    assert_eq!(picture.at(20, 50), [0, 0, 255, 255]);
}

#[test]
fn files_have_the_right_checksums() {
    assert_eq!(png::crc32(b"123456789"), 0xcbf4_3926);
    assert_eq!(png::adler32(b"Wikipedia"), 0x11e6_0398);
}

#[test]
fn filters_mix_texels() {
    let linear = set(r::TX_FILTER0, &[2 | 2 << 3 | 2 << 9 | 2 << 11]);
    let texels: &[u32] = &[0xff00_0000, 0xffff_0000, 0xff00_ff00, 0xffff_ff00];
    // Lines have at least 32 bytes.
    let lines = [&texels[..2], &[0; 6], &texels[2..]].concat();
    let commands = [texture(0x1000, 2), linear, textured([-1.0, -1.0, 1.0, 1.0])];
    let picture = picture_of(&record(&commands, &[(0x1000, &lines)]));
    // From a quarter to three quarters, and even outside of that
    assert_eq!(picture.at(5, 5), [0, 0, 0, 255]);
    assert_eq!(picture.at(58, 5), [255, 0, 0, 255]);
    let near = |x, y, expected: [i16; 4]| {
        let color = picture.at(x, y).map(i16::from);
        let mut pairs = color.into_iter().zip(expected);
        assert!(pairs.all(|(a, b)| (a - b).abs() <= 1), "{color:?}");
    };
    // The middle of a pixel, 0.5 to 31.5 of 32 between the texels
    near(16, 5, [4, 0, 0, 255]);
    near(39, 23, [187, 60, 0, 255]);
}
