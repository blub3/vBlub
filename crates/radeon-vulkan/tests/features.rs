//! What the desktop does not use, and the reference rasterizer lacks. The tests say
//! themselves what must be there, after the documents.

mod device;
#[path = "../../radeon/tests/raster/mod.rs"]
mod raster;
#[path = "../../radeon/tests/stream/mod.rs"]
mod stream;

use device::{Contents, gpu};
use vblub_radeon::draw::{
    Area, ColorFormat, Depth, DepthFormat, Draw, Fill, Filter, Layout, MicroTiling, Stencil,
    StencilFace, StencilOperation as Op, Swap, TextureSource, Topology, Wrap,
};
use vblub_radeon::r300::registers as r;
use vblub_radeon::spirv::{Clamp, Compare, FRAGMENT_BIASES, FRAGMENT_KEYS, TextureKind};
use vblub_radeon_vulkan::Renderer;

/// Width and height of the pictures
const SIZE: u32 = 64;
const PICTURE: u32 = 0x10_0000;
const DEPTH: u32 = 0x20_0000;
const TEXTURE: u32 = 0x30_0000;
const LINEAR: Layout = Layout {
    macro_tiled: false,
    micro_tiled: MicroTiling::Linear,
    swap: Swap::None,
};

/// Left, top, right and bottom, the depth, and the color or the place in the
/// texture
type Rectangle = ([u32; 4], f32, [f32; 4]);

struct Card {
    renderer: Renderer,
    memory: raster::Memory,
}

impl Card {
    fn new() -> Option<Self> {
        Some(Self {
            renderer: Renderer::new(gpu()?).unwrap(),
            memory: raster::Memory::default(),
        })
    }

    fn draw(&mut self, draw: &Draw) {
        let result = self.renderer.draw(draw, &mut Contents(&mut self.memory));
        assert_eq!(result, Ok(()));
    }

    fn lacks(&self, what: &str) -> bool {
        self.renderer.missing().contains(what)
    }

    fn fill(&mut self, address: u32, value: impl Fn(u32, u32) -> u32) {
        for (x, y) in pixels() {
            let bytes = value(x, y).to_le_bytes();
            self.memory.write_all(address + (y * SIZE + x) * 4, &bytes);
        }
    }

    fn at(&self, address: u32, x: u32, y: u32) -> u32 {
        let mut bytes = [0; 4];
        self.memory
            .read_all(address + (y * SIZE + x) * 4, &mut bytes);
        u32::from_le_bytes(bytes)
    }

    /// Pixels that are not black
    fn drawn(&self) -> Vec<(u32, u32)> {
        let is_drawn = |&(x, y): &(u32, u32)| self.at(PICTURE, x, y) != 0;
        pixels().filter(is_drawn).collect()
    }
}

fn pixels() -> impl Iterator<Item = (u32, u32)> {
    (0..SIZE).flat_map(|y| (0..SIZE).map(move |x| (x, y)))
}

/// Commands before a draw to a picture of this size, with y downwards
fn begin() -> Vec<u32> {
    let half = SIZE as f32 / 2.0;
    [
        stream::setup(),
        stream::set(
            r::VAP_VPORT_ALIAS,
            &stream::floats([half, half, half, half, 0.5, 0.5]),
        ),
        stream::set(r::RB3D_COLOROFFSET, &[PICTURE]),
        stream::set(r::RB3D_COLORPITCH, &[SIZE | 6 << 21]),
    ]
    .concat()
}

fn vertices(draw: &mut Draw, vertices: &[([f32; 2], f32, [f32; 4])]) {
    let place = |[x, y]: [f32; 2], z| {
        let [x, y] = [x, y].map(|n| n / SIZE as f32 * 2.0 - 1.0);
        [x, y, z * 2.0 - 1.0, 1.0]
    };
    draw.vertex_count = vertices.len();
    draw.indices = (0..vertices.len() as u32).collect();
    draw.inputs[0].values = vertices.iter().map(|(at, z, _)| place(*at, *z)).collect();
    draw.inputs[1].values = vertices.iter().map(|(.., value)| *value).collect();
}

fn rectangles(all: &[Rectangle], more: &[Vec<u32>]) -> Draw {
    let commands = [
        begin(),
        more.concat(),
        stream::embedded(stream::TRIANGLES, 6),
    ];
    let mut draw = stream::run(&commands.concat()).draw();
    draw.areas = vec![Area {
        left: 0,
        top: 0,
        right: SIZE,
        bottom: SIZE,
    }];
    let corners = all.iter().flat_map(|(sides, z, value)| {
        let [left, top, right, bottom] = sides.map(|n| n as f32);
        let corners = [
            [left, top],
            [right, top],
            [right, bottom],
            [left, top],
            [right, bottom],
            [left, bottom],
        ];
        corners.map(|at| (at, *z, *value))
    });
    vertices(&mut draw, &corners.collect::<Vec<_>>());
    draw
}

const WHITE: [f32; 4] = [1.0; 4];
const ALL: [u32; 4] = [0, 0, SIZE, SIZE];

/// Rectangles whose values are places in a texture with 4 bytes per texel, without
/// a filter
fn textured(all: &[Rectangle], kind: TextureKind, size: u32) -> Draw {
    let more = [
        stream::set(r::US_CONFIG, &[1 << 3]),
        stream::set(r::US_TEX_INST, &[1 << 15]),
        stream::set(r::TX_ENABLE, &[1]),
        stream::set(r::TX_FILTER0, &[1 << 9 | 1 << 11]),
        stream::set(r::TX_FORMAT0, &[(size - 1) | (size - 1) << 11]),
        stream::set(r::TX_FORMAT1, &[12 | 3 << 9 | 2 << 12 | 1 << 15]),
        stream::set(r::TX_OFFSET, &[TEXTURE]),
    ];
    let mut draw = rectangles(all, &more);
    let texture = &mut draw.textures[0];
    texture.kind = kind;
    texture.pitch = None;
    texture.swizzle = [2, 1, 0, 3].map(TextureSource::Component);
    draw.fragment_interface.textures[0] = Some(kind);
    draw
}

fn passes(compare: Compare, new: u32, old: u32) -> bool {
    match compare {
        Compare::Never => false,
        Compare::Less => new < old,
        Compare::Equal => new == old,
        Compare::LessOrEqual => new <= old,
        Compare::Greater => new > old,
        Compare::NotEqual => new != old,
        Compare::GreaterOrEqual => new >= old,
        Compare::Always => true,
    }
}

fn change(operation: Op, old: u8, reference: u8) -> u8 {
    match operation {
        Op::Keep => old,
        Op::Zero => 0,
        Op::Replace => reference,
        Op::IncrementClamp => old.saturating_add(1),
        Op::DecrementClamp => old.saturating_sub(1),
        Op::Invert => !old,
        Op::IncrementWrap => old.wrapping_add(1),
        Op::DecrementWrap => old.wrapping_sub(1),
    }
}

/// All comparisons and operations, with masks, for stencils and depths that are
/// different everywhere
#[test]
fn stencils_choose_pixels_and_change() {
    let Some(mut card) = Card::new() else { return };
    const COMPARES: [Compare; 8] = [
        Compare::Never,
        Compare::Less,
        Compare::Equal,
        Compare::LessOrEqual,
        Compare::Greater,
        Compare::NotEqual,
        Compare::GreaterOrEqual,
        Compare::Always,
    ];
    const OPERATIONS: [Op; 8] = [
        Op::Keep,
        Op::Zero,
        Op::Replace,
        Op::IncrementClamp,
        Op::DecrementClamp,
        Op::Invert,
        Op::IncrementWrap,
        Op::DecrementWrap,
    ];
    let half = 1 << 23;
    let old_depth = |y: u32| {
        if y.is_multiple_of(2) {
            half / 2
        } else {
            half * 3 / 2
        }
    };
    let old_stencil = |x: u32, y: u32| (x * 4 + y / 2 % 4) as u8;
    for (n, compare) in COMPARES.into_iter().enumerate() {
        for shift in 0..8 {
            let operation = |more: usize| OPERATIONS[(n + shift + more) % 8];
            let front = StencilFace {
                compare,
                fail: operation(0),
                depth_fail: operation(3),
                depth_pass: operation(5),
            };
            // The back must not matter in one half of the rounds, nor the front in
            // the other.
            let other = StencilFace {
                compare: COMPARES[(n + 4) % 8],
                fail: operation(1),
                depth_fail: operation(4),
                depth_pass: operation(6),
            };
            let is_back = shift.is_multiple_of(2);
            let stencil = Stencil {
                reference: 0x5a,
                compare_mask: [0xff, 0xf0][shift / 4],
                write_mask: [0xff, 0x3c][shift % 4 / 2],
                front: if is_back { other } else { front },
                back: if is_back { front } else { other },
            };
            let mut draw = rectangles(&[(ALL, 0.5, WHITE)], &[]);
            // With y downwards, these corners go round with a positive area.
            draw.front_positive = !is_back;
            draw.depth = Some(Depth {
                address: DEPTH,
                pitch: SIZE,
                format: DepthFormat::Integer24Stencil8,
                layout: LINEAR,
                compare: Compare::Less,
                write: true,
            });
            draw.stencil = Some(stencil);
            card.fill(PICTURE, |_, _| 0);
            card.fill(DEPTH, |x, y| {
                old_depth(y) << 8 | u32::from(old_stencil(x, y))
            });
            card.renderer.count_pixels();
            card.draw(&draw);
            let mut count = 0;
            for (x, y) in pixels() {
                let (old, depth) = (old_stencil(x, y), old_depth(y));
                let masked = |value: u8| u32::from(value & stencil.compare_mask);
                let passes = passes(compare, masked(stencil.reference), masked(old));
                let is_nearer = half < depth;
                let operation = match (passes, is_nearer) {
                    (false, _) => front.fail,
                    (true, false) => front.depth_fail,
                    (true, true) => front.depth_pass,
                };
                let new = change(operation, old, stencil.reference);
                let mask = stencil.write_mask;
                let new = old & !mask | new & mask;
                let is_drawn = passes && is_nearer;
                count += u64::from(is_drawn);
                let value = card.at(DEPTH, x, y);
                assert_eq!(value as u8, new, "{x} {y} {stencil:?} {is_back}");
                let expected = if is_drawn { half } else { depth };
                assert!(
                    (value >> 8).abs_diff(expected) <= 1,
                    "{value:x} {expected:x}"
                );
                let color = if is_drawn { !0 } else { 0 };
                assert_eq!(card.at(PICTURE, x, y), color, "{x} {y} {stencil:?}");
            }
            assert_eq!(card.renderer.counted(), Ok(Some(count)));
        }
    }
}

#[test]
fn lines_have_a_pixel_per_step() {
    let Some(mut card) = Card::new() else { return };
    let ends = [
        // To the right, down, and in a diagonal, all through centers of pixels
        [[4.5, 10.5], [20.5, 10.5]],
        [[30.5, 4.5], [30.5, 24.5]],
        [[40.5, 40.5], [52.5, 52.5]],
    ];
    let mut draw = rectangles(&[(ALL, 0.5, WHITE)], &[]);
    draw.topology = Topology::Lines;
    vertices(
        &mut draw,
        &ends
            .as_flattened()
            .iter()
            .map(|at| (*at, 0.5, WHITE))
            .collect::<Vec<_>>(),
    );
    card.draw(&draw);
    // Whether the last pixel belongs to a line is not the same everywhere.
    let mut expected: Vec<_> = (4..20).map(|x| (x, 10)).collect();
    expected.extend((4..24).map(|y| (30, y)));
    expected.extend((40..52).map(|n| (n, n)));
    let drawn = card.drawn();
    let optional = [(20, 10), (30, 24), (52, 52)];
    assert!(expected.iter().all(|at| drawn.contains(at)), "{drawn:?}");
    let known = |at: &(u32, u32)| expected.contains(at) || optional.contains(at);
    assert!(drawn.iter().all(known), "{drawn:?}");
}

#[test]
fn wide_lines_have_more_pixels() {
    let Some(mut card) = Card::new() else { return };
    let mut draw = rectangles(&[(ALL, 0.5, WHITE)], &[]);
    draw.topology = Topology::Lines;
    draw.line_width = 5.0;
    vertices(
        &mut draw,
        &[([10.5, 20.5], 0.5, WHITE), ([40.5, 20.5], 0.5, WHITE)],
    );
    card.draw(&draw);
    if card.lacks("wide lines") {
        return;
    }
    let lines = |x: u32| {
        (0..SIZE)
            .filter(|y| card.at(PICTURE, x, *y) != 0)
            .collect::<Vec<_>>()
    };
    assert_eq!(lines(25), [18, 19, 20, 21, 22]);
}

#[test]
fn faces_can_be_drawn_as_lines() {
    let Some(mut card) = Card::new() else { return };
    let mut draw = rectangles(&[([10, 10, 50, 40], 0.5, WHITE)], &[]);
    draw.fill = [Fill::Lines; 2];
    card.draw(&draw);
    if card.lacks("faces that are not solid") {
        return;
    }
    // The sides are there, and the middles of both triangles are empty.
    let near = |x: u32, y: u32| {
        (y - 1..=y + 1).any(|y| (x - 1..=x + 1).any(|x| card.at(PICTURE, x, y) != 0))
    };
    assert!(near(30, 10) && near(50, 25) && near(30, 40) && near(10, 25));
    assert!(!near(40, 18) && !near(20, 32));
}

/// Each texel of each face is found in the direction that all graphics APIs
/// have for it.
#[test]
fn cube_maps_have_six_faces() {
    let Some(mut card) = Card::new() else { return };
    const EDGE: u32 = 4;
    let value = |face: u32, x: u32, y: u32| (face + 1) << 16 | (x + 1) << 8 | (y + 1);
    let mut all = Vec::new();
    let mut expected = Vec::new();
    for face in 0..6 {
        for (x, y) in (0..EDGE).flat_map(|y| (0..EDGE).map(move |x| (x, y))) {
            let [s, t] = [x, y].map(|n| (n as f32 + 0.5) / EDGE as f32 * 2.0 - 1.0);
            let direction = match face {
                0 => [1.0, -t, -s],
                1 => [-1.0, -t, s],
                2 => [s, 1.0, t],
                3 => [s, -1.0, -t],
                4 => [s, -t, 1.0],
                _ => [-s, -t, -1.0],
            };
            let n = expected.len() as u32;
            let [left, top] = [n % 16 * 4, n / 16 * 4];
            let [a, b, c] = direction;
            all.push(([left, top, left + 4, top + 4], 0.5, [a, b, c, 1.0]));
            expected.push(value(face, x, y));
        }
    }
    let mut draw = textured(&all, TextureKind::Cube, EDGE);
    // Colors are not less than zero otherwise.
    draw.vertex_interface.varyings[0].color = Clamp::None;
    let level = draw.textures[0].levels().next().unwrap();
    assert_eq!(level.layers, 6);
    for face in 0..6 {
        for (x, y) in (0..EDGE).flat_map(|y| (0..EDGE).map(move |x| (x, y))) {
            let start = TEXTURE + level.layer_bytes as u32 * face;
            let at = start + y * level.pitch + x * 4;
            card.memory.write_all(at, &value(face, x, y).to_le_bytes());
        }
    }
    card.draw(&draw);
    for (n, expected) in (0..).zip(expected) {
        let found = card.at(PICTURE, n % 16 * 4 + 1, n / 16 * 4 + 2);
        assert_eq!(found, expected, "texel {n}: {found:x} {expected:x}");
    }
}

#[test]
fn volumes_have_layers() {
    let Some(mut card) = Card::new() else { return };
    let parts = (0..8).map(|n| {
        let r = (n as f32 + 0.5) / 8.0;
        ([n * 8, 0, n * 8 + 8, SIZE], 0.5, [0.5, 0.5, r, 1.0])
    });
    let mut draw = textured(&parts.collect::<Vec<_>>(), TextureKind::Volume, 4);
    draw.textures[0].depth = 8;
    let level = draw.textures[0].levels().next().unwrap();
    assert_eq!(level.layers, 8);
    for layer in 0..8 {
        let color = [layer as u8 * 30 + 1; 4].repeat(level.layer_bytes as usize / 4);
        card.memory
            .write_all(TEXTURE + level.layer_bytes as u32 * layer, &color);
    }
    card.draw(&draw);
    for n in 0..8 {
        let expected = [n as u8 * 30 + 1; 4];
        assert_eq!(card.at(PICTURE, n * 8 + 4, 30).to_le_bytes(), expected);
    }
}

/// Every level of a texture has its own color. So the color tells which one was
/// used.
#[test]
fn smaller_things_take_smaller_levels() {
    let Some(mut card) = Card::new() else { return };
    const EDGE: u32 = 256;
    let color = |level: u32| level * 30 + 10;
    // From texels per pixel, more bias, filter between levels, and largest level to
    // the level that must be used, in quarters
    let cases = [
        (1.0, 0.0, Some(Filter::Nearest), 0, 0),
        (2.0, 0.0, Some(Filter::Nearest), 0, 4),
        (4.0, 0.0, Some(Filter::Nearest), 0, 8),
        (4.0, 0.0, None, 0, 0),
        (4.0, 1.0, Some(Filter::Nearest), 0, 12),
        (4.0, -1.0, Some(Filter::Nearest), 0, 4),
        (1.0, 0.0, Some(Filter::Nearest), 3, 12),
        (4.0, 0.0, None, 1, 4),
        (4.0, 0.5, Some(Filter::Linear), 0, 10),
        (2.0, 0.25, Some(Filter::Linear), 0, 5),
        (0.25, 0.0, Some(Filter::Linear), 0, 0),
    ];
    for (scale, bias, mipmap, largest, quarters) in cases {
        let mut draw = textured(&[(ALL, 0.5, WHITE)], TextureKind::Plane, EDGE);
        let far = scale * SIZE as f32 / EDGE as f32;
        let places = [
            [0.0; 2],
            [far, 0.0],
            [far; 2],
            [0.0; 2],
            [far; 2],
            [0.0, far],
        ];
        draw.inputs[1].values = places.map(|[s, t]| [s, t, 0.0, 1.0]).to_vec();
        let texture = &mut draw.textures[0];
        texture.levels = 9;
        texture.minify = Filter::Linear;
        texture.level_bias = bias;
        draw.fragment_interface.biased = 1;
        draw.fragment_block[FRAGMENT_BIASES][0] = bias;
        texture.mipmap = mipmap;
        texture.largest_level = largest;
        for (n, level) in (0..).zip(texture.levels().take(9)) {
            let bytes = vec![color(n) as u8; level.bytes() as usize];
            card.memory.write_all(TEXTURE + level.offset as u32, &bytes);
        }
        card.draw(&draw);
        let found = card.at(PICTURE, 32, 32) as u8;
        let expected = color(0) + quarters * 30 / 4;
        let what = format!("{scale} {bias} {mipmap:?} {largest}");
        assert!(
            u32::from(found).abs_diff(expected) <= 2,
            "{what}: {found} {expected}"
        );
    }
}

/// All 16 operations on any old and new color, in pictures of 8 bits and fewer
#[test]
fn logic_operations_change_bits() {
    let Some(mut card) = Card::new() else { return };
    let parts = (0..16u32).map(|n| {
        let channel = |bit: u32| (n >> bit & 1) as f32;
        let mut color = [channel(0), channel(1), channel(2), channel(3)];
        // Half of them all or nothing, as most programs use them
        if n % 2 == 1 {
            let level = n as f32 / 17.0;
            color = [level, 1.0 - level, level * level, 0.3 + level / 2.0];
        }
        ([n * 4, 0, n * 4 + 4, SIZE], 0.5, color)
    });
    let mut draw = rectangles(&parts.collect::<Vec<_>>(), &[]);
    let old = |x: u32, y: u32| (y * SIZE + x).wrapping_mul(0x9e37_79b9);
    let formats = [
        (ColorFormat::Argb8888, !0),
        (ColorFormat::Rgb565, 0xffff),
        (ColorFormat::Argb1555, 0xffff),
        (ColorFormat::Argb4444, 0xffff),
    ];
    for (format, all) in formats {
        draw.targets[0].format = format;
        let at = |card: &Card, x: u32, y: u32| {
            let place = (y * SIZE + x) * format.bytes();
            let word = card.at(PICTURE, place / 4 % SIZE, place / 4 / SIZE);
            word >> (place % 4 * 8) & all
        };
        draw.logic_operation = None;
        card.fill(PICTURE, |_, _| 0);
        card.draw(&draw);
        let new: Vec<_> = (0..SIZE).map(|x| at(&card, x, 0)).collect();
        assert!(new.iter().collect::<std::collections::BTreeSet<_>>().len() > 8);
        for code in 0..16 {
            draw.logic_operation = Some(code);
            card.fill(PICTURE, old);
            let before: Vec<_> = pixels().map(|(x, y)| at(&card, x, y)).collect();
            card.draw(&draw);
            for ((x, y), old) in pixels().zip(before) {
                let new = new[x as usize];
                let expected = [!new & !old, !new & old, new & !old, new & old];
                let bits = expected.iter().enumerate();
                let bits = bits.filter(|(bit, _)| code >> bit & 1 != 0);
                let expected = bits.fold(0, |all, (_, bits)| all | bits) & all;
                let found = at(&card, x, y);
                assert_eq!(found, expected, "{format:?} {code:x}: {new:x} {old:x}");
            }
        }
    }
    // There are many triangles, which may lie over each other.
    let is_said = card.lacks("logic operations of parts of a draw that lie over each other");
    assert!(is_said);
    assert!(!card.lacks("logic operations, as no unit is left"));
}

/// What lies around a texture, compared with the reference
#[test]
fn textures_have_an_outside() {
    let Some(mut card) = Card::new() else { return };
    const WRAPS: [Wrap; 8] = [
        Wrap::Repeat,
        Wrap::Mirror,
        Wrap::ClampToEdge,
        Wrap::MirrorOnceToEdge,
        Wrap::ClampHalfToBorder,
        Wrap::MirrorOnceHalfToBorder,
        Wrap::ClampToBorder,
        Wrap::MirrorOnceToBorder,
    ];
    const EDGE: u32 = 8;
    let mut raster = raster::Raster::default();
    for y in 0..EDGE {
        for x in 0..EDGE {
            let texel = (y * EDGE + x + 1).wrapping_mul(0x9e37_79b9).to_le_bytes();
            let at = TEXTURE + (y * EDGE + x) * 4;
            card.memory.write_all(at, &texel);
            raster.memory.write_all(at, &texel);
        }
    }
    let mut draw = textured(&[(ALL, 0.5, WHITE)], TextureKind::Plane, EDGE);
    draw.vertex_interface.varyings[0].color = Clamp::None;
    // From -1.55 to 2.45: no pixel is just between two texels.
    for (value, at) in draw.inputs[1].values.clone().iter().zip(0..) {
        let [x, y, ..] = draw.inputs[0].values[at];
        draw.inputs[1].values[at] = [x * 2.0 + 0.45, y * 2.0 + 0.45, value[2], value[3]];
    }
    let borders = [0, !0, 0xff00_0000, 0x8040_20c0, 0x00ff_1234];
    for (n, &border) in borders.iter().enumerate() {
        for (first, &wrap) in WRAPS.iter().enumerate() {
            for filter in [Filter::Nearest, Filter::Linear] {
                let is_linear = filter == Filter::Linear;
                // Others are not exact, and the renderer says so.
                let has_seam =
                    |wrap| [Wrap::MirrorOnceHalfToBorder, Wrap::MirrorOnceToBorder].contains(&wrap);
                let other = WRAPS[(first * 3 + n) % 8];
                if is_linear && [wrap, other].into_iter().any(has_seam) {
                    continue;
                }
                let texture = &mut draw.textures[0];
                texture.wrap = [wrap, other, wrap];
                texture.border = border;
                (texture.magnify, texture.minify) = (filter, filter);
                card.draw(&draw);
                raster.draw(&draw);
                for (x, y) in pixels() {
                    let mut bytes = [0; 4];
                    raster
                        .memory
                        .read_all(PICTURE + (y * SIZE + x) * 4, &mut bytes);
                    let seen = card.at(PICTURE, x, y).to_le_bytes();
                    let most = if is_linear { 3 } else { 1 };
                    let is_same = seen.iter().zip(bytes).all(|(a, b)| a.abs_diff(b) <= most);
                    assert!(
                        is_same,
                        "{x} {y} {wrap:?} {other:?} {filter:?} {border:x}: {seen:?} {bytes:?}"
                    );
                }
            }
        }
    }
    assert!(
        !card
            .renderer
            .missing()
            .iter()
            .any(|what| what.contains("border"))
    );
}

#[test]
fn texels_with_the_key_are_not_drawn() {
    let Some(mut card) = Card::new() else { return };
    const EDGE: u32 = 8;
    let mut draw = textured(&[(ALL, 0.5, WHITE)], TextureKind::Plane, EDGE);
    for (value, at) in draw.inputs[1].values.clone().iter().zip(0..) {
        let [x, y, ..] = draw.inputs[0].values[at];
        draw.inputs[1].values[at] = [x / 2.0 + 0.5, y / 2.0 + 0.5, value[2], value[3]];
    }
    // Every third texel has the key, and the others nearly.
    let texel = |n: u32| 0x8040_20c0 + u32::from(!n.is_multiple_of(3)) * (1 << (n % 4 * 8));
    for n in 0..EDGE * EDGE {
        card.memory
            .write_all(TEXTURE + n * 4, &texel(n).to_le_bytes());
    }
    draw.fragment_interface.keyed = 1;
    let key = draw.textures[0].key_color(0x8040_20c0).unwrap();
    draw.fragment_block[FRAGMENT_KEYS] = key;
    card.draw(&draw);
    let mut raster = raster::Raster::default();
    let mut texels = vec![0; (EDGE * EDGE * 4) as usize];
    card.memory.read_all(TEXTURE, &mut texels);
    raster.memory.write_all(TEXTURE, &texels);
    raster.draw(&draw);
    let mut drawn = 0;
    for (x, y) in pixels() {
        let mut bytes = [0; 4];
        let at = PICTURE + (y * SIZE + x) * 4;
        raster.memory.read_all(at, &mut bytes);
        let color = card.at(PICTURE, x, y);
        assert_eq!(color, u32::from_le_bytes(bytes), "{x} {y}");
        drawn += u32::from(color != 0);
    }
    // 22 of 64 have it.
    assert_eq!(drawn, SIZE * SIZE * 42 / 64);
}

/// Half of the color at the edge is that of the border.
#[test]
fn filtered_textures_can_end_in_the_middle_of_edge_and_border() {
    let Some(mut card) = Card::new() else { return };
    let mut draw = textured(&[(ALL, 0.5, [-3.0, 0.5, 0.0, 1.0])], TextureKind::Plane, 8);
    draw.vertex_interface.varyings[0].color = Clamp::None;
    card.memory.write_all(TEXTURE, &[200; 256]);
    let texture = &mut draw.textures[0];
    texture.wrap = [Wrap::ClampHalfToBorder; 3];
    texture.border = 0x6428_0000;
    (texture.magnify, texture.minify) = (Filter::Linear, Filter::Linear);
    card.draw(&draw);
    let seen = card.at(PICTURE, 5, 5).to_le_bytes();
    let expected = [100u8, 100, 120, 150];
    let is_same = seen.iter().zip(expected).all(|(a, b)| a.abs_diff(b) <= 2);
    assert!(is_same, "{seen:?}");
}

/// Where a texture gets smaller in one direction only, this filter takes a larger
/// level and more texels of it. Devices may choose a little differently.
#[test]
fn anisotropic_filters_keep_larger_levels() {
    let Some(mut card) = Card::new() else { return };
    const EDGE: u32 = 512;
    let color = |level: u32| level * 24 + 10;
    // A pixel has one texel in S, and 8 in T.
    let (s, t) = (SIZE as f32 / EDGE as f32, 1.0);
    let mut draw = textured(&[(ALL, 0.5, WHITE)], TextureKind::Plane, EDGE);
    let places = [[0.0; 2], [s, 0.0], [s, t], [0.0; 2], [s, t], [0.0, t]];
    draw.inputs[1].values = places.map(|[s, t]| [s, t, 0.0, 1.0]).to_vec();
    let texture = &mut draw.textures[0];
    texture.levels = 10;
    texture.magnify = Filter::Linear;
    texture.mipmap = Some(Filter::Linear);
    for (n, level) in (0..).zip(texture.levels().take(10)) {
        let bytes = vec![color(n) as u8; level.bytes() as usize];
        card.memory.write_all(TEXTURE + level.offset as u32, &bytes);
    }
    // The most texels, and the level
    let cases = [
        (Filter::Linear, 1, 3),
        (Filter::Anisotropic, 1, 3),
        (Filter::Anisotropic, 2, 2),
        (Filter::Anisotropic, 4, 1),
        (Filter::Anisotropic, 8, 0),
        (Filter::Anisotropic, 16, 0),
    ];
    for (filter, most, level) in cases {
        let texture = &mut draw.textures[0];
        (texture.minify, texture.anisotropy) = (filter, most);
        card.draw(&draw);
        let found = u32::from(card.at(PICTURE, 32, 32) as u8);
        let what = format!("{filter:?} {most}: {found}, not {}", color(level));
        assert!(found.abs_diff(color(level)) <= 12, "{what}");
    }
}
