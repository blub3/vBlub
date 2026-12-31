//! Pictures that stay on the device must look like those that go through the
//! card's memory after each draw, whoever uses that memory in between.

mod device;
mod pages;
#[path = "../../radeon/tests/raster/mod.rs"]
mod raster;
#[path = "../../radeon/tests/stream/mod.rs"]
mod stream;

use std::cell::{Cell, RefCell};
use std::ops::Range;

use device::gpu;
use pages::{PAGE, Pages};
use stream::Random;
use vblub_radeon::device::{Held, PixelCopy, Pixels};
use vblub_radeon::draw::{
    Area, Blend, BlendFactor, BlendFunction, BlendOperation, ColorFormat, Depth, DepthFormat, Draw,
    Layout, MicroTiling, Stencil, StencilFace, StencilOperation, Swap, Target, TextureFormat,
    TextureSource,
};
use vblub_radeon::r300::registers as r;
use vblub_radeon::shader::fragment::{Component, Register};
use vblub_radeon::spirv::{Compare, Position, TextureKind};
use vblub_radeon::tiling::Tiling;
use vblub_radeon_vulkan::{Cells, Error, Memory, Renderer};

/// Where the card's memory starts for its parts
const START: u32 = 0x1000_0000;
const BYTES: u32 = 0x4_0000;
/// Width and height of all pictures
const SIZE: u32 = 64;

struct Card {
    renderer: RefCell<Renderer>,
    cells: Cellular,
    /// Whether pictures stay on the device
    keeps: bool,
    settled: u32,
    /// Copies on the device
    copied: u32,
}

struct Cellular {
    /// What the memory says about changes, and how often it was read
    version: Cell<Option<u64>>,
    reads: Cell<u32>,
    /// What it says about a texture that it watches
    is_changed: Cell<bool>,
    bytes: RefCell<Vec<u8>>,
    pages: Pages,
}

impl Cells for Cellular {
    fn place(&self, address: u32, bytes: u32) -> Option<u32> {
        let place = address.checked_sub(START)?;
        (place as usize + bytes as usize <= self.bytes.borrow().len()).then_some(place)
    }

    fn load(&self, place: u32, to: &mut [u8]) {
        to.copy_from_slice(&self.bytes.borrow()[place as usize..][..to.len()]);
    }

    fn store(&self, place: u32, from: &[u8]) {
        self.bytes.borrow_mut()[place as usize..][..from.len()].copy_from_slice(from);
    }

    fn reserve(&self, pages: &[(Range<u32>, Held)]) {
        self.pages.reserve(pages);
    }

    fn end_reservation(&self) {
        self.pages.end_reservation();
    }

    fn is_reserved(&self, places: Range<u32>, held: Held) -> bool {
        self.pages.is_reserved(places, held)
    }

    fn hold(&self, place: u32, held: Held) {
        self.pages.hold(place, held);
    }

    fn has_changed(&self, _address: u32, _bytes: u32, _version: u64) -> bool {
        self.is_changed.get()
    }
}

/// As a draw sees it. Everything outside the card is zero.
struct Seen<'a>(&'a Cellular, bool);

impl Memory for Seen<'_> {
    fn version(&self) -> Option<u64> {
        self.0.version.get()
    }

    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.0.reads.update(|n| n + 1);
        match self.0.place(address, to.len() as u32) {
            Some(place) => self.0.load(place, to),
            None => to.fill(0),
        }
    }

    fn write(&mut self, address: u32, from: &[u8]) {
        if let Some(place) = self.0.place(address, from.len() as u32) {
            self.0.store(place, from);
        }
    }

    fn card(&self) -> Option<&dyn Cells> {
        self.1.then_some(self.0)
    }
}

impl Card {
    fn new(keeps: bool, bytes: &[u8]) -> Option<Self> {
        Some(Self {
            renderer: RefCell::new(Renderer::new(gpu()?).unwrap()),
            cells: Cellular {
                version: Cell::new(None),
                reads: Cell::new(0),
                is_changed: Cell::new(true),
                bytes: RefCell::new(bytes.to_vec()),
                pages: Pages::new(bytes.len() as u32),
            },
            keeps,
            settled: 0,
            copied: 0,
        })
    }

    fn draw(&mut self, draw: &Draw) {
        let mut memory = Seen(&self.cells, self.keeps);
        let result = self.renderer.borrow_mut().draw(draw, &mut memory);
        assert_eq!(result, Ok(()));
    }

    /// Like the machine: only asks the renderer if one of the pages is held.
    fn settle(&mut self, places: Range<u32>, write: bool) {
        let allowed = if write { Held::No } else { Held::Copy };
        if self.cells.pages.held(places.clone()) > allowed {
            let mut renderer = self.renderer.borrow_mut();
            renderer.settle(places.clone(), write, &self.cells).unwrap();
            self.settled += 1;
        }
        let held = self.cells.pages.held(places);
        assert!(held <= allowed, "{held:?} after settling");
    }

    fn read(&mut self, places: Range<u32>) -> Vec<u8> {
        let mut bytes = vec![0; places.len()];
        self.settle(places.clone(), false);
        self.cells.load(places.start, &mut bytes);
        bytes
    }

    fn write(&mut self, place: u32, bytes: &[u8]) {
        self.settle(place..place + bytes.len() as u32, true);
        self.cells.store(place, bytes);
    }
}

impl Card {
    /// Like the 2D part, which asks the renderer first
    fn copy(&mut self, copy: &PixelCopy) {
        if self.keeps {
            let mut renderer = self.renderer.borrow_mut();
            if renderer.copy_pixels(copy, &self.cells).unwrap() {
                self.copied += 1;
                return;
            }
        }
        let place = |pixels: &Pixels, [x, y]: [u32; 2]| {
            let tiling = Tiling::new(pixels.layout, 4, pixels.pitch);
            let at = tiling.offset(pixels.at[0] + x, pixels.at[1] + y);
            pixels.address - START + at
        };
        let lines = (0..copy.size[1]).flat_map(|y| (0..copy.size[0]).map(move |x| [x, y]));
        let pixels: Vec<_> = lines
            .map(|at| {
                let from = place(&copy.from, at);
                (at, self.read(from..from + 4))
            })
            .collect();
        for (at, pixel) in pixels {
            self.write(place(&copy.to, at), &pixel);
        }
    }
}

/// From and to pictures that draws use as well
fn some_copy(random: &mut Random) -> PixelCopy {
    // Those with 32 bits per pixel, except the one at the end of the memory
    let pictures = [
        (0, 64, layout(false, MicroTiling::Linear)),
        (0, 128, layout(false, MicroTiling::Linear)),
        (0x1_0000, 64, layout(true, MicroTiling::Linear)),
        (0x1_0000, 128, layout(true, MicroTiling::Tiled)),
        (0x2_0800, 64, layout(false, MicroTiling::Linear)),
    ];
    let size = [(); 2].map(|()| 1 + random.next() % (SIZE - 1));
    let mut any = || {
        let (place, pitch, layout) = pictures[random.next() as usize % pictures.len()];
        Pixels {
            address: START + place,
            pitch: pitch * 4,
            layout,
            at: size.map(|size| random.next() % (SIZE - size + 1)),
        }
    };
    let (from, mut to) = (any(), any());
    if random.next().is_multiple_of(3) {
        // Within one, where it is often over itself
        to = Pixels { at: to.at, ..from };
    }
    PixelCopy { from, to, size }
}

/// A rectangle in one color, or with a texture that has a texel for each pixel
fn rectangle(random: &mut Random, textured: bool) -> Draw {
    let [left, top] = [(); 2].map(|()| random.next() % SIZE);
    let mut end = |start| start + 1 + random.next() % (SIZE - start);
    let [right, bottom] = [end(left), end(top)];
    let half = SIZE as f32 / 2.0;
    let mut commands = vec![
        stream::setup(),
        stream::set(
            r::VAP_VPORT_ALIAS,
            &stream::floats([half, half, half, half, 0.5, 0.5]),
        ),
    ];
    if textured {
        commands.push(texture());
    }
    commands.push(stream::embedded(stream::TRIANGLES, 6));
    let mut draw = stream::run(&commands.concat()).draw();
    draw.areas = vec![Area {
        left: 0,
        top: 0,
        right: SIZE,
        bottom: SIZE,
    }];
    let color = random.next().to_le_bytes().map(|n| f32::from(n) / 255.0);
    let z = (random.next() % 16) as f32 / 16.0;
    let corners = [
        (left, top),
        (right, top),
        (right, bottom),
        (left, top),
        (right, bottom),
        (left, bottom),
    ];
    for (n, (x, y)) in corners.into_iter().enumerate() {
        let [x, y] = [x, y].map(|n| n as f32);
        draw.inputs[0].values[n] = [x / half - 1.0, y / half - 1.0, z, 1.0];
        draw.inputs[1].values[n] = if textured {
            [x / SIZE as f32, y / SIZE as f32, 0.0, 1.0]
        } else {
            color
        };
    }
    draw
}

/// Looks the color up, and takes the nearest texel.
fn texture() -> Vec<u32> {
    [
        stream::set(r::US_CONFIG, &[1 << 3]),
        stream::set(r::US_TEX_INST, &[1 << 15]),
        stream::set(r::TX_ENABLE, &[1]),
        stream::set(r::TX_FILTER0, &[2 | 2 << 3 | 1 << 9 | 1 << 11]),
        stream::set(r::TX_FORMAT0, &[(SIZE - 1) | (SIZE - 1) << 11]),
        // Alpha to red are components 3 to 0 in the order of the targets.
        stream::set(r::TX_FORMAT1, &[12 | 3 << 9 | 2 << 12 | 1 << 15]),
        stream::set(r::TX_OFFSET, &[START]),
    ]
    .concat()
}

fn layout(macro_tiled: bool, micro_tiled: MicroTiling) -> Layout {
    Layout {
        macro_tiled,
        micro_tiled,
        swap: Swap::None,
    }
}

/// Places, formats and layouts, some of which overlap
fn targets(from: Target) -> Vec<Target> {
    let linear = layout(false, MicroTiling::Linear);
    let tiled = layout(true, MicroTiling::Tiled);
    let target = |place, pitch, format, layout| Target {
        address: START + place,
        pitch,
        format,
        layout,
        ..from
    };
    let argb = ColorFormat::Argb8888;
    let mut targets = vec![
        target(0, 64, argb, linear),
        // The same place, but other pixels in it
        target(0, 128, argb, linear),
        target(0x1_0000, 64, argb, layout(true, MicroTiling::Linear)),
        target(0x1_0000, 128, argb, tiled),
        // Not from the start of a page
        target(0x2_0800, 64, argb, linear),
        // 16 bits, which not all devices keep
        target(0x2_4400, 64, ColorFormat::Rgb565, linear),
        target(0x2_5400, 64, ColorFormat::Argb1555, linear),
        // This goes through the memory after each draw.
        target(0x3_0000, 64, ColorFormat::Argb16161616, linear),
        // Partly behind the end of the memory: that stays the slow way.
        target(BYTES - 0x2000, 64, argb, linear),
    ];
    targets[7].float = true;
    targets
}

fn some_blend() -> Blend {
    let add = BlendFunction {
        operation: BlendOperation::Add,
        source: BlendFactor::One,
        destination: BlendFactor::One,
        clamp: true,
    };
    Blend {
        color: add,
        alpha: add,
    }
}

fn some_draw(random: &mut Random) -> Draw {
    let textured = random.next().is_multiple_of(2);
    let mut draw = rectangle(random, textured);
    let targets = targets(draw.targets[0]);
    let mut any = || targets[random.next() as usize % targets.len()];
    draw.targets[0] = any();
    if textured {
        // Often a picture that was drawn, also the one that is being drawn
        let from = any();
        let texture = &mut draw.textures[0];
        texture.address = from.address;
        texture.pitch = Some(from.pitch);
        texture.layout = from.layout;
    }
    if random.next().is_multiple_of(3) {
        draw.blend = Some(some_blend());
    }
    if random.next().is_multiple_of(4) {
        draw.logic_operation = Some((random.next() % 16) as u8);
    }
    if random.next().is_multiple_of(3) {
        // The third place is also one for colors, and the last one is in the lower
        // half of one.
        let place = [0x2_8000, 0x2_c000, 0x1_0000, 0x2000][random.next() as usize % 4];
        let formats = [
            DepthFormat::Integer24Stencil8,
            DepthFormat::Integer16,
            DepthFormat::Stencil8Integer24,
        ];
        draw.depth = Some(Depth {
            address: START + place,
            pitch: SIZE,
            format: formats[random.next() as usize % 3],
            layout: layout(false, MicroTiling::Linear),
            compare: Compare::LessOrEqual,
            write: true,
        });
    }
    if random.next().is_multiple_of(2) {
        draw.areas[0].bottom = SIZE / 2;
    }
    draw
}

#[test]
fn pictures_that_stay_are_those_of_the_memory() {
    // The last three found errors that others did not.
    for seed in [0x1234_5678, 1005, 1042, 2001] {
        compare(seed, 1500, false);
    }
}

/// All rectangles end between two pixels, so it must not matter how many samples
/// a pixel has.
#[test]
fn samples_stay_like_pixels() {
    for seed in [7, 8, 9, 10] {
        compare(seed, 1200, true);
    }
}

/// A large triangle, white on black
fn triangle(samples: u8) -> Draw {
    let mut draw = rectangle(&mut Random(1), false);
    draw.samples = samples;
    draw.targets[0].address = START;
    draw.targets[0].pitch = SIZE;
    draw.targets[0].layout = layout(false, MicroTiling::Linear);
    draw.indices.truncate(3);
    for (n, [x, y]) in [[-0.9, -0.8], [0.8, -0.3], [-0.2, 0.9]]
        .into_iter()
        .enumerate()
    {
        draw.inputs[0].values[n] = [x, y, 0.5, 1.0];
        draw.inputs[1].values[n] = [1.0; 4];
    }
    draw.depth = Some(Depth {
        address: START + 0x2_8000,
        pitch: SIZE,
        format: DepthFormat::Integer24Stencil8,
        layout: layout(false, MicroTiling::Linear),
        compare: Compare::Always,
        write: true,
    });
    draw
}

/// A depth that was in the card's memory is still equal to itself: also from one
/// draw to the next if pictures do not stay, and after somebody wrote beside it.
#[test]
fn depths_come_back_as_they_were() {
    let all = [0.25, 0.5, 0.7, 0.96875, 1.0 - f32::EPSILON];
    let formats = [
        (DepthFormat::Integer24Stencil8, 0),
        (DepthFormat::Stencil8Integer24, 3),
    ];
    let cases = all.iter().flat_map(|z| [(false, *z), (true, *z)]);
    for ((keeps, z), (format, stencil)) in cases.flat_map(|c| formats.map(|f| (c, f))) {
        let Some(mut card) = Card::new(keeps, &[0; BYTES as usize]) else {
            return;
        };
        let mut draw = triangle(1);
        let depth = draw.depth.unwrap();
        draw.vertex_interface.position = Position::Clip;
        (draw.viewport.scale[2], draw.viewport.offset[2]) = (1.0, 0.0);
        for value in &mut draw.inputs[0].values {
            value[2] = z;
        }
        // The first color stays, and the third one comes.
        for (compare, color, expected) in [
            (Compare::Always, 0.2, 0x33),
            (Compare::Less, 0.4, 0x33),
            (Compare::Equal, 0.6, 0x99),
        ] {
            draw.inputs[1].values.fill([color; 4]);
            draw.depth = Some(Depth {
                format,
                compare,
                ..depth
            });
            card.draw(&draw);
            // The stencil of the first pixel, where nobody draws
            card.write(depth.address - START + stencil, &[7]);
            let middle = (SIZE / 2 * SIZE + SIZE / 2) * 4;
            let found = card.read(middle..middle + 4);
            assert_eq!(
                found, [expected; 4],
                "keeps: {keeps}, {format:?}, {z}, {compare:?}"
            );
        }
    }
}

/// Small triangles between the pixels, with colors and depths that change. If the way
/// through the memory starts at the first pixel, too, the device rounds all of them alike.
#[test]
fn both_ways_round_alike_from_the_first_pixel() {
    let bytes = vec![0; BYTES as usize];
    let [Some(mut card), Some(mut simple)] = [true, false].map(|keeps| Card::new(keeps, &bytes))
    else {
        return;
    };
    for card in [&card, &simple] {
        card.renderer.borrow_mut().set_starts_at_first_pixel(true);
    }
    let mut random = Random(3);
    let mut any = || random.next() as u16 as f32 / 65536.0;
    for _ in 0..200 {
        let mut draw = triangle(1);
        let [left, top] = [any() * 1.5 - 1.0, any() * 1.5 - 1.0];
        for position in &mut draw.inputs[0].values {
            *position = [left + any() * 0.5, top + any() * 0.5, any(), 1.0];
        }
        for color in &mut draw.inputs[1].values {
            *color = [any(), any(), any(), any()];
        }
        card.draw(&draw);
        simple.draw(&draw);
    }
    let (kept, copied) = (card.read(0..BYTES), simple.read(0..BYTES));
    let differing = kept.iter().zip(&copied).filter(|(a, b)| a != b).count();
    assert_eq!(differing, 0);
    assert!(kept.iter().filter(|byte| **byte != 0).count() > 10_000);
}

/// More draws than the device has queries, with one and with several samples
#[test]
fn pixels_are_counted() {
    let Some(mut card) = Card::new(true, &vec![0; BYTES as usize]) else {
        return;
    };
    let counted = |card: &Card| card.renderer.borrow_mut().counted().unwrap();
    card.draw(&triangle(1));
    assert_eq!(counted(&card), None);
    let bytes = card.read(0..SIZE * SIZE * 4);
    let pixels = bytes.as_chunks::<4>().0.iter();
    let pixels = pixels.filter(|pixel| **pixel != [0; 4]).count() as u64;
    assert!(pixels > 500);
    card.renderer.borrow_mut().count_pixels();
    assert_eq!(counted(&card), Some(0));
    for n in 1..=2500 {
        card.draw(&triangle(1));
        if [1, 20, 2500].contains(&n) {
            assert_eq!(counted(&card), Some(n * pixels));
        }
    }
    // What was drawn before does not count, also if nobody asked for it.
    card.draw(&triangle(1));
    card.renderer.borrow_mut().count_pixels();
    let mut hidden = triangle(1);
    hidden.depth.as_mut().unwrap().compare = Compare::Never;
    card.draw(&hidden);
    assert_eq!(counted(&card), Some(0));
    card.draw(&triangle(2));
    let smooth = counted(&card).unwrap();
    assert!(smooth.abs_diff(pixels) < 10, "{smooth} {pixels}");
}

/// They change nothing, but a guest can ask how many pixels one could see.
#[test]
fn draws_without_targets_are_counted() {
    if !device::is_alone_with_lavapipe("draws_without_targets_are_counted", true) {
        return;
    }
    for stays in [true, false] {
        let Some(mut card) = Card::new(stays, &vec![0; BYTES as usize]) else {
            return;
        };
        let count = |card: &mut Card, draw: &Draw| {
            card.renderer.borrow_mut().count_pixels();
            card.draw(draw);
            card.renderer.borrow_mut().counted().unwrap().unwrap()
        };
        let mut draw = triangle(1);
        draw.depth = None;
        let pixels = count(&mut card, &draw);
        assert!(pixels > 500);
        let before = card.read(0..BYTES);
        draw.targets.clear();
        assert_eq!(count(&mut card, &draw), pixels, "{stays}");
        assert!(card.read(0..BYTES) == before);
    }
}

/// One program can write another color to each of four targets.
#[test]
fn draws_can_have_four_targets() {
    let linear = layout(false, MicroTiling::Linear);
    let tiled = layout(true, MicroTiling::Tiled);
    let argb = (ColorFormat::Argb8888, linear);
    // The first ones stay on the device.
    let same = [argb, (ColorFormat::Argb8888, tiled), argb, argb];
    let mixed = [
        (ColorFormat::Rgb565, linear),
        argb,
        (ColorFormat::Argb16161616, linear),
        (ColorFormat::Argb4444, linear),
    ];
    let bytes: Vec<_> = (0..BYTES).map(|n| (n * 7 % 251) as u8).collect();
    for formats in [same, mixed] {
        let mut random = Random(5);
        let mut raster = raster::Raster::default();
        raster.memory.write_all(START, &bytes);
        let mut cards = Vec::new();
        for keeps in [false, true] {
            let Some(card) = Card::new(keeps, &bytes) else {
                return;
            };
            cards.push(card);
        }
        for n in 0..12 {
            let mut draw = rectangle(&mut random, false);
            // In the last ones, all samples of a pixel are the same, as the
            // rectangles end between pixels.
            draw.samples = 1 + n / 6;
            let mut program = (*draw.fragment_program).clone();
            let alu = &mut program.nodes[0].alu;
            let show = alu[0];
            alu.clear();
            for target in 0..4 {
                let mut show = show;
                let read = |component: &mut Component| {
                    if let Component::Register(register, _) = component {
                        *register = Register::Constant(target);
                    }
                };
                let color = show.color.arguments.iter_mut();
                color.for_each(|argument| argument.components.iter_mut().for_each(read));
                let alpha = show.alpha.arguments.iter_mut();
                alpha.for_each(|argument| argument.components.iter_mut().for_each(read));
                show.color.target.as_mut().unwrap().index = target;
                show.alpha.target = Some(target);
                alu.push(show);
                let color = random.next().to_le_bytes().map(|n| f32::from(n) / 255.0);
                draw.fragment_block[usize::from(target)] = color;
            }
            draw.fragment_program = program.into();
            let from = draw.targets[0];
            draw.targets = (0..)
                .zip(formats)
                .map(|(index, (format, layout))| {
                    let address = START + u32::from(index) * 0x8000;
                    Target {
                        index,
                        address,
                        pitch: SIZE,
                        format,
                        layout,
                        ..from
                    }
                })
                .collect();
            draw.fragment_interface.targets = [true; 4];
            draw.depth = Some(Depth {
                address: START + 0x2_8000,
                pitch: SIZE,
                format: DepthFormat::Integer24Stencil8,
                layout: linear,
                compare: Compare::Always,
                write: true,
            });
            raster.draw(&draw);
            cards.iter_mut().for_each(|card| card.draw(&draw));
        }
        let mut expected = vec![0; BYTES as usize];
        raster.memory.read_all(START, &mut expected);
        for card in &mut cards {
            let seen = card.read(0..0x2_0000);
            // Components of 4, 5 and 6 bits must be the same, too.
            for (at, (a, b)) in seen.iter().zip(&expected).enumerate() {
                assert_eq!(a, b, "{at:x}, kept: {}", card.keeps);
            }
        }
        assert_ne!(expected[..0x2_0000], bytes[..0x2_0000]);
        // Reading had to ask for pixels only where they stayed on the device.
        let settled = [cards[0].settled > 0, cards[1].settled > 0];
        assert_eq!(settled, [false, formats == same]);
    }
}

/// Quake 3 in Mac OS 9 draws like that, some hundred times for each picture.
#[test]
fn colors_of_16_bits_need_no_memory() {
    // As wide as a macro tile
    const PITCH: u32 = 128;
    const BYTES_16: u32 = PITCH * SIZE * 2;
    let bytes: Vec<_> = (0..BYTES).map(|n| (n * 7 % 251) as u8).collect();
    for (format, widths) in [
        (ColorFormat::Argb1555, [5, 5, 5, 1]),
        (ColorFormat::Rgb565, [5, 6, 5, 0]),
    ] {
        let mut random = Random(11);
        let mut raster = raster::Raster::default();
        raster.memory.write_all(START, &bytes);
        let mut cards = Vec::new();
        for keeps in [true, false] {
            let Some(card) = Card::new(keeps, &bytes) else {
                return;
            };
            cards.push(card);
        }
        for n in 0..48 {
            let mut draw = rectangle(&mut random, false);
            draw.targets[0] = Target {
                address: START,
                pitch: PITCH,
                format,
                layout: layout(n >= 24, MicroTiling::Linear),
                ..draw.targets[0]
            };
            let is_blended = n % 24 >= 16;
            draw.blend = is_blended.then(some_blend);
            raster.draw(&draw);
            cards.iter_mut().for_each(|card| card.draw(&draw));
            // Blending builds on the bits that may differ, so it is looked at each time.
            if n % 8 != 7 && !is_blended {
                continue;
            }
            if cards[0].renderer.borrow().gpu().packs_colors() {
                assert_eq!(cards[0].cells.reads.get(), 0);
                assert!(cards[0].cells.pages.held(0..BYTES) == Held::Newer);
            }
            assert!(cards[1].cells.reads.get() > n);
            let [seen, simple] = [0, 1].map(|n| cards[n].read(0..BYTES_16));
            assert!(seen == simple, "{format:?} {n}");
            let mut expected = vec![0; BYTES_16 as usize];
            raster.memory.read_all(START, &mut expected);
            // What is blended may differ by the last bit of a component.
            let most = u16::from(is_blended);
            let pixels = seen.as_chunks().0.iter().zip(expected.as_chunks().0);
            for (at, (a, b)) in pixels.enumerate() {
                let [mut a, mut b] = [a, b].map(|pixel| u16::from_le_bytes(*pixel));
                for width in widths {
                    let part = |pixel: u16| pixel & ((1 << width) - 1);
                    let far = part(a).abs_diff(part(b));
                    assert!(far <= most, "{format:?} {n}, pixel {at}: {a:x} {b:x}");
                    (a, b) = (a >> width, b >> width);
                }
            }
            // So that the next ones begin with the same
            raster.memory.write_all(START, &seen);
        }
    }
}

/// Textures are read again only if the memory may have changed since they were the same.
#[test]
fn textures_are_read_when_the_memory_changes() {
    let bytes: Vec<_> = (0..BYTES).map(|n| (n % 251) as u8).collect();
    let mut random = Random(1);
    // To another place than the texture's
    let mut draw = rectangle(&mut random, true);
    draw.targets[0].address = START + 0x1_0000;
    let Some(mut card) = Card::new(true, &bytes) else {
        return;
    };
    // The version, a byte to write into the texture, and whether it is read
    let steps = [
        (Some(1), None, true),
        (Some(1), None, false),
        // The same contents with another number, and once more
        (Some(2), None, true),
        (Some(2), None, false),
        (Some(3), Some(7), true),
        (Some(3), None, false),
        // Nobody knows.
        (None, Some(9), true),
        (None, None, true),
    ];
    for (n, (version, new, is_read)) in steps.into_iter().enumerate() {
        card.cells.version.set(version);
        if let Some(new) = new {
            card.cells.bytes.borrow_mut()[..(SIZE * SIZE * 4) as usize].fill(new);
        }
        card.cells.reads.set(0);
        card.draw(&draw);
        assert_eq!(card.cells.reads.get() != 0, is_read, "step {n}");
        let seen = card.read(0x1_0000..0x1_0000 + SIZE * SIZE * 4);
        // Another card has never seen anything else.
        let now = card.cells.bytes.borrow().clone();
        let Some(mut fresh) = Card::new(true, &now) else {
            return;
        };
        fresh.draw(&draw);
        assert!(
            seen == fresh.read(0x1_0000..0x1_0000 + SIZE * SIZE * 4),
            "step {n}"
        );
    }
}

/// A texture that stays the same is not read any more, until the card says that it may
/// have changed. After a change, it has to stay the same for a while again.
#[test]
fn textures_that_stay_the_same_are_watched() {
    let mut draw = rectangle(&mut Random(1), true);
    draw.targets[0].address = START + 0x1_0000;
    let Some(mut card) = Card::new(true, &vec![0; BYTES as usize]) else {
        return;
    };
    // The first one makes it.
    const READS: usize = 4;
    for new in [2, 3] {
        card.cells.is_changed.set(true);
        card.cells.bytes.borrow_mut()[..(SIZE * SIZE * 4) as usize].fill(new);
        for n in 0..10 {
            // There are always new commands.
            let version = card.cells.version.get().unwrap_or(0);
            card.cells.version.set(Some(version + 1));
            card.cells.reads.set(0);
            card.draw(&draw);
            assert_eq!(card.cells.reads.get() != 0, n < READS, "draw {n} of {new}");
            // Only asked if it watches
            card.cells.is_changed.set(false);
        }
        let seen = card.read(0x1_0000..0x1_0000 + SIZE * SIZE * 4);
        assert!(seen.contains(&new) && !seen.contains(&(new - 1)));
    }
}

/// A triangle over everything, or beside it
fn everywhere(samples: u8, beside: bool) -> Draw {
    let mut draw = triangle(samples);
    let x = if beside { 3.0 } else { 0.0 };
    let corners = [[x - 1.0, -1.0], [x + 3.0, -1.0], [x - 1.0, 3.0]];
    let vertices = draw.inputs[0].values.iter_mut();
    for (position, [x, y]) in vertices.zip(corners.into_iter().cycle()) {
        *position = [x, y, 0.5, 1.0];
    }
    draw
}

fn stencil(compare: Compare, depth_pass: StencilOperation) -> Option<Stencil> {
    let face = StencilFace {
        compare,
        fail: StencilOperation::Keep,
        depth_fail: StencilOperation::Keep,
        depth_pass,
    };
    Some(Stencil {
        reference: 1,
        compare_mask: !0,
        write_mask: !0,
        front: face,
        back: face,
    })
}

/// What the renderer says if a draw may get wrong stencils
const UNKNOWN: &str = "different stencils from the card's memory, with several samples";
/// One more picture than the renderer keeps, each with a place of its own
const MANY: u32 = 33;

fn shade(n: u32) -> u8 {
    3 * (n as u8 + 1)
}

/// Fills a picture of its own, which is the first one behind those of [`triangle`] or a
/// later one.
fn elsewhere(n: u32) -> Draw {
    let mut draw = everywhere(1, false);
    draw.depth = None;
    draw.targets[0].address = START + BYTES + n * SIZE * SIZE * 4;
    draw.inputs[1].values.fill([f32::from(shade(n)) / 255.0; 4]);
    draw
}

/// A program sets a mask in the stencils, others make so many pictures that not all can
/// stay, and the program draws with its mask. With several samples the mask is only
/// on the device, so its picture must be one of those that stay.
#[test]
fn stencils_in_use_stay_when_there_are_many_pictures() {
    let mut mask = everywhere(2, false);
    mask.stencil = stencil(Compare::Always, StencilOperation::Replace);
    mask.color_mask = [false; 4];
    // The left half
    mask.areas[0].right = SIZE / 2;
    let mut test = everywhere(2, false);
    test.stencil = stencil(Compare::Equal, StencilOperation::Keep);
    // How many pictures there are before the mask, and after it
    for (before, after) in [(MANY - 2, 0), (MANY - 3, 1), (20, 13), (0, 20), (31, 20)] {
        let Some(mut card) = Card::new(true, &[0; 5 * BYTES as usize]) else {
            return;
        };
        (0..before).for_each(|n| card.draw(&elsewhere(n)));
        card.draw(&mask);
        (before..before + after).for_each(|n| card.draw(&elsewhere(n)));
        card.draw(&test);
        if card
            .renderer
            .borrow()
            .missing()
            .contains("several samples per pixel")
        {
            return;
        }
        let picture = card.read(0..SIZE * SIZE * 4);
        for (n, pixel) in picture.as_chunks::<4>().0.iter().enumerate() {
            let is_masked = (n as u32 % SIZE) < SIZE / 2;
            let expected = if is_masked { [255; 4] } else { [0; 4] };
            assert_eq!(*pixel, expected, "pixel {n}, {before} and {after} pictures");
        }
        assert!(!card.renderer.borrow().missing().contains(UNKNOWN));
        // The others are right too, whether they stayed or not.
        for n in 0..before + after {
            let place = BYTES + n * SIZE * SIZE * 4;
            let expected = shade(n);
            let picture = card.read(place..place + SIZE * SIZE * 4);
            let other = picture.iter().position(|byte| *byte != expected);
            let found = other.map(|at| (at, picture[at]));
            assert_eq!(found, None, "picture {n} of {before} and {after}");
        }
    }
}

/// There are more pictures than can stay, and each draw needs other ones: to draw to, as
/// a texture, or for a copy. Those that go are complete in the memory, and those that
/// come back too.
#[test]
fn many_pictures_take_turns() {
    const PICTURES: u32 = 3 * MANY / 2;
    const PICTURE: u32 = SIZE * SIZE * 4;
    for seed in 1..=4 {
        let mut random = Random(seed);
        let bytes: Vec<_> = (0..PICTURES * PICTURE)
            .map(|_| random.next() as u8)
            .collect();
        let [Some(mut card), Some(mut simple)] =
            [true, false].map(|keeps| Card::new(keeps, &bytes))
        else {
            return;
        };
        let mut most = 0;
        for n in 0..600 {
            // Some are needed again and again, others hardly ever.
            let mut any = || {
                let few = random.next().is_multiple_of(2);
                random.next() % if few { 6 } else { PICTURES }
            };
            let (from, to) = (any(), any());
            let mut draw = rectangle(&mut random, n % 3 == 0);
            draw.targets[0].address = START + to * PICTURE;
            draw.targets[0].pitch = SIZE;
            draw.targets[0].layout = layout(false, MicroTiling::Linear);
            draw.blend = (n % 5 == 0).then(some_blend);
            if let Some(texture) = draw.textures.first_mut() {
                texture.address = START + from * PICTURE;
            }
            let pixels = |picture, at| Pixels {
                address: START + picture * PICTURE,
                pitch: SIZE * 4,
                layout: layout(false, MicroTiling::Linear),
                at,
            };
            let copy = PixelCopy {
                from: pixels(from, [3, 5]),
                to: pixels(to, [20, 9]),
                size: [31, 40],
            };
            let place = random.next() % (PICTURES * PICTURE - 5000);
            let new = random.next().to_le_bytes();
            for card in [&mut card, &mut simple] {
                match n % 7 {
                    5 => card.copy(&copy),
                    6 if n % 2 == 0 => card.write(place, &new),
                    _ => card.draw(&draw),
                }
            }
            if n % 11 == 0 {
                let places = place..place + 5000;
                assert!(card.read(places.clone()) == simple.read(places), "{n}");
            }
            most = most.max(card.renderer.borrow().image_bytes());
        }
        assert!(card.copied > 20, "{}", card.copied);
        // Each counts as 256 KB. A draw can add its target and a copy of its texture.
        let count = most / (256 << 10);
        assert!((32..=70).contains(&count), "{count} images");
        let all = 0..PICTURES * PICTURE;
        assert!(card.read(all.clone()) == simple.read(all), "seed {seed}");
    }
}

/// Lines in the card's memory are often longer than what a program shows, and nobody
/// has set the stencils behind that. Nobody needs them either.
#[test]
fn only_stencils_that_a_draw_reaches_are_reported() {
    const SHOWN: u32 = SIZE - 8;
    for (inside, outside) in [(0, 7), (7, 0), (1, 200)] {
        for (reaches, wrong_line) in [(SHOWN, None), (SHOWN + 1, None), (SHOWN, Some(5))] {
            let mut bytes = vec![0; BYTES as usize];
            for (n, stencil) in bytes[0x2_8000..].iter_mut().step_by(4).enumerate() {
                let (x, y) = (n as u32 % SIZE, n as u32 / SIZE);
                let is_inside = x < SHOWN && wrong_line != Some(y);
                *stencil = if is_inside { inside } else { outside };
            }
            let Some(mut card) = Card::new(true, &bytes) else {
                return;
            };
            let mut test = everywhere(2, false);
            test.stencil = stencil(Compare::Equal, StencilOperation::Keep);
            test.stencil.as_mut().unwrap().reference = inside;
            test.areas[0].right = reaches;
            card.draw(&test);
            let is_missing = card.renderer.borrow().missing().contains(UNKNOWN);
            if card
                .renderer
                .borrow()
                .missing()
                .contains("several samples per pixel")
            {
                return;
            }
            assert_eq!(is_missing, reaches > SHOWN || wrong_line.is_some());
            if !is_missing {
                // Nobody has to search for what the next one reaches.
                let before = card.renderer.borrow().searches();
                card.draw(&test);
                assert_eq!(card.renderer.borrow().searches(), before);
                // The assumed stencils are the right ones, also if they are not 0.
                let picture = card.read(0..SIZE * SIZE * 4);
                for (n, pixel) in picture.as_chunks::<4>().0.iter().enumerate() {
                    let is_shown = (n as u32 % SIZE) < SHOWN;
                    assert_eq!(*pixel == [255; 4], is_shown, "pixel {n}");
                }
            }
        }
    }
}

/// Lines come from the memory in several parts, so all of them count and not only those
/// that came last.
#[test]
fn stencils_of_all_lines_count() {
    let Some(mut card) = Card::new(true, &[0; BYTES as usize]) else {
        return;
    };
    let mut test = everywhere(1, false);
    test.stencil = stencil(Compare::Always, StencilOperation::Keep);
    card.draw(&test);
    // Only the lower half is read again.
    let lower = 0x2_8000 + SIZE * SIZE * 2;
    card.write(lower, &[9; (SIZE * SIZE * 2) as usize]);
    test.samples = 2;
    test.stencil = stencil(Compare::Equal, StencilOperation::Keep);
    card.draw(&test);
    let renderer = card.renderer.borrow();
    if !renderer.missing().contains("several samples per pixel") {
        assert!(renderer.missing().contains(UNKNOWN));
    }
}

/// Unknown stencils are no reason to search for what draws reach that do not use them.
/// Who tests them later still hears of it.
#[test]
fn unknown_stencils_cost_only_who_needs_them() {
    let bytes: Vec<_> = (0..BYTES).map(|n| (n % 251) as u8).collect();
    let Some(mut card) = Card::new(true, &bytes) else {
        return;
    };
    let mut searches = |draw: &Draw| {
        let before = card.renderer.borrow().searches();
        card.draw(draw);
        let renderer = card.renderer.borrow();
        let is_missing = renderer.missing().contains(UNKNOWN);
        (renderer.searches() - before, is_missing)
    };
    assert_eq!(searches(&everywhere(2, false)), (1, false));
    for _ in 0..3 {
        assert_eq!(searches(&triangle(2)), (0, false));
    }
    let mut test = triangle(2);
    test.stencil = stencil(Compare::Equal, StencilOperation::Keep);
    assert_eq!(searches(&test), (1, true));
}

/// Nor are stencils that were unknown until somebody set them all. If only a part was
/// set, tests in the rest are still noticed.
#[test]
fn stencils_that_were_set_cost_nothing() {
    let bytes: Vec<_> = (0..BYTES).map(|n| (n % 251) as u8).collect();
    let mut fill = everywhere(2, false);
    fill.stencil = stencil(Compare::Always, StencilOperation::Replace);
    let mut test = triangle(2);
    test.stencil = stencil(Compare::Equal, StencilOperation::Keep);
    for (less, expected) in [(0, (0, false)), (SIZE / 2, (3, true))] {
        let Some(mut card) = Card::new(true, &bytes) else {
            return;
        };
        card.draw(&everywhere(2, false));
        for area in &mut fill.areas {
            area.bottom = SIZE - less;
        }
        card.draw(&fill);
        let before = card.renderer.borrow().searches();
        (0..3).for_each(|_| card.draw(&test));
        let renderer = card.renderer.borrow();
        let is_missing = renderer.missing().contains(UNKNOWN);
        assert_eq!((renderer.searches() - before, is_missing), expected);
    }
}

/// Stencils that were drawn without samples outlast a draw with samples that reaches no
/// pixel, though that one does not know them.
#[test]
fn stencils_outlast_samples_that_reach_nothing() {
    let bytes: Vec<_> = (0..BYTES).map(|n| (n % 251) as u8).collect();
    let mut fill = everywhere(1, false);
    fill.stencil = stencil(Compare::Always, StencilOperation::Replace);
    let mut test = triangle(1);
    test.stencil = stencil(Compare::Equal, StencilOperation::Keep);
    // Not 0.5, which is between two values: devices of different times may round it in
    // another way, see `samples_outlast_a_draw_without_them_elsewhere`.
    test.inputs[1].values.fill([0.4; 4]);
    for first in [None, Some(everywhere(2, false))] {
        let mut pictures = Vec::new();
        for beside in [None, Some(everywhere(2, true))] {
            let Some(mut card) = Card::new(true, &bytes) else {
                return;
            };
            let draws = [first.as_ref(), Some(&fill), beside.as_ref(), Some(&test)];
            draws.into_iter().flatten().for_each(|draw| card.draw(draw));
            pictures.push(card.read(0..SIZE * SIZE * 4));
        }
        assert!(pictures[0] == pictures[1]);
        let mut colors = pictures[0].chunks(4).collect::<Vec<_>>();
        colors.dedup();
        assert!(colors.len() > 2, "the test shows nothing");
    }
}

/// Samples get the stencil of the memory only if it is the same everywhere. Who
/// needs another one hears of that, but not who fills it first.
#[test]
fn unknown_stencils_are_reported() {
    let bytes: Vec<_> = (0..BYTES).map(|n| (n % 251) as u8).collect();
    let face = |compare, depth_pass| StencilFace {
        compare,
        fail: StencilOperation::Keep,
        depth_fail: StencilOperation::Keep,
        depth_pass,
    };
    let draw = |face, is_whole| {
        let mut draw = triangle(2);
        if is_whole {
            for (n, [x, y]) in [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]]
                .into_iter()
                .enumerate()
            {
                draw.inputs[0].values[n] = [x, y, 0.5, 1.0];
            }
        }
        draw.stencil = Some(Stencil {
            reference: 1,
            compare_mask: !0,
            write_mask: !0,
            front: face,
            back: face,
        });
        draw
    };
    let fill = face(Compare::Always, StencilOperation::Zero);
    let test = face(Compare::Equal, StencilOperation::Keep);
    // Without the last lines and columns, like a window in longer lines
    let shown = |face| {
        let mut draw = draw(face, true);
        for area in &mut draw.areas {
            (area.right, area.bottom) = (SIZE - 8, SIZE - 1);
        }
        draw
    };
    for (draws, is_missing) in [
        (vec![draw(test, false)], true),
        (vec![draw(fill, true), draw(test, false)], false),
        (vec![draw(fill, false), draw(test, false)], true),
        (vec![draw(fill, false)], false),
        (vec![shown(fill), shown(test)], false),
        (vec![shown(fill), draw(test, true)], true),
    ] {
        let Some(mut card) = Card::new(true, &bytes) else {
            return;
        };
        draws.iter().for_each(|one| card.draw(one));
        let renderer = card.renderer.borrow();
        if renderer.missing().contains("several samples per pixel") {
            return;
        }
        assert_eq!(renderer.missing().contains(UNKNOWN), is_missing);
    }
}

#[test]
fn edges_are_smooth() {
    let bytes = vec![0; BYTES as usize];
    let picture = 0..SIZE * SIZE * 4;
    let depth = 0x2_8000..0x2_8000 + SIZE * SIZE * 4;
    let pixels = |bytes: Vec<u8>| -> Vec<u32> {
        let pixels = bytes.as_chunks().0.iter();
        pixels.map(|bytes| u32::from_le_bytes(*bytes)).collect()
    };
    let Some(mut rough) = Card::new(true, &bytes) else {
        return;
    };
    rough.draw(&triangle(1));
    let rough = [&picture, &depth].map(|places| pixels(rough.read(places.clone())));
    for samples in [2, 3, 4, 6] {
        let mut card = Card::new(true, &bytes).unwrap();
        card.draw(&triangle(samples));
        if card
            .renderer
            .borrow()
            .missing()
            .contains("several samples per pixel")
        {
            continue;
        }
        let smooth = [&picture, &depth].map(|places| pixels(card.read(places.clone())));
        let (mut between, mut other) = (0, 0);
        for (&pixel, &rough) in smooth[0].iter().zip(&rough[0]) {
            if pixel == 0 || pixel == !0 {
                other += u32::from(pixel != rough);
            } else {
                between += 1;
            }
        }
        // Whole pixels are the same, except at the ends of thin corners.
        assert!(other < 5, "{samples} samples: {other}");
        // Around 160 pixels are at the edges.
        assert!((60..240).contains(&between), "{samples} samples: {between}");
        // Depth is not mixed.
        let known = |depth: &&u32| **depth != 0 && **depth != rough[1][32 * 64 + 28];
        assert_eq!(smooth[1].iter().find(known), None, "{samples} samples");

        // Another draw goes on with the samples, and one after a write from the
        // processor with the pixels.
        let mut nothing = triangle(samples);
        nothing.color_mask = [false; 4];
        card.draw(&nothing);
        assert_eq!(pixels(card.read(picture.clone())), smooth[0]);
        card.write(picture.start, &[9; 4]);
        card.draw(&nothing);
        let after = pixels(card.read(picture.clone()));
        assert_eq!((after[0], &after[1..]), (0x0909_0909, &smooth[0][1..]));
    }
}

/// A small draw without samples leaves those of other lines as they are, also if the
/// whole picture is only on the device.
#[test]
fn samples_outlast_a_draw_without_them_elsewhere() {
    let at = |samples, corners: [[f32; 2]; 3], color| {
        let mut draw = triangle(samples);
        // It has vertices that nobody uses, but that count for what it can reach.
        for (n, [x, y]) in corners
            .into_iter()
            .cycle()
            .take(draw.vertex_count)
            .enumerate()
        {
            draw.inputs[0].values[n] = [x, y, 0.5, 1.0];
            draw.inputs[1].values[n] = [color; 4];
        }
        draw
    };
    let whole = at(4, [[-1.0, -1.0], [3.0, -1.0], [-1.0, 3.0]], 0.0);
    let small = at(1, [[-0.9, 0.9], [-0.8, 0.9], [-0.9, 0.95]], 0.5);
    // Both devices exist at the same time. Each time a process starts to use Vulkan
    // again, the average of 2 white samples and 2 black ones may be rounded in another
    // way: from the 19th time on, NVIDIA's driver 620.73.04 makes 0x80 of it, not 0x7f.
    let cards = [(); 2].map(|()| Card::new(true, &[0; BYTES as usize]));
    let [Some(first), Some(second)] = cards else {
        return;
    };
    let mut pictures = Vec::new();
    for (mut card, small) in [(first, None), (second, Some(small))] {
        card.draw(&whole);
        card.draw(&triangle(4));
        small.iter().for_each(|small| card.draw(small));
        // The same samples get the same color again. Averages would get lighter.
        card.draw(&triangle(4));
        pictures.push(card.read(0..SIZE * SIZE * 4));
    }
    let lines = (SIZE * 56 * 4) as usize;
    assert!(pictures[0][..lines] == pictures[1][..lines]);
    assert!(pictures[0][lines..] != pictures[1][lines..]);
}

/// A rectangle over the whole width, down to a line, of which only so many lines count
fn lines(to: u32, allowed: u32) -> Draw {
    let mut draw = rectangle(&mut Random(7), false);
    draw.targets[0].address = START;
    draw.targets[0].pitch = SIZE;
    draw.areas[0].bottom = allowed;
    for position in &mut draw.inputs[0].values {
        let [x, y] = [0, 1].map(|n| position[n].signum());
        let bottom = to as f32 / (SIZE / 2) as f32 - 1.0;
        *position = [x, if y > 0.0 { bottom } else { -1.0 }, 0.5, 1.0];
    }
    draw
}

/// Only what draws reach is newer than the card's memory. One line more than before is
/// enough to need the search for that again.
#[test]
fn a_draw_with_more_room_counts_only_where_it_reaches() {
    let bytes: Vec<_> = (0..BYTES).map(|n| (n % 251) as u8).collect();
    let [Some(mut card), Some(mut simple)] = [true, false].map(|keeps| Card::new(keeps, &bytes))
    else {
        return;
    };
    // A page has 16 lines.
    for (draw, pages) in [
        (lines(16, 16), 1),
        (lines(8, 16), 1),
        (lines(8, 17), 1),
        (lines(8, SIZE), 1),
        (lines(17, 17), 2),
        (lines(8, SIZE), 2),
    ] {
        card.draw(&draw);
        simple.draw(&draw);
        let places = (0..BYTES).step_by(PAGE as usize);
        let held = places.map(|place| card.cells.pages.held(place..place + 1));
        let count = held.filter(|held| *held != Held::No).count();
        assert_eq!(count, pages);
    }
    assert!(card.read(0..BYTES) == simple.read(0..BYTES));
}

/// ATI's driver for Mac OS X clears a picture with an area of one column and one line too
/// much, and the depths begin right after the picture. Both stay on the device, and what
/// is drawn is the same as with the right area.
#[test]
fn clears_with_one_pixel_too_much_stay_on_the_device() {
    let bytes: Vec<_> = (0..BYTES).map(|n| (n % 251) as u8).collect();
    let [Some(mut card), Some(mut slow), Some(mut simple)] =
        [true, false, false].map(|keeps| Card::new(keeps, &bytes))
    else {
        return;
    };
    let picture = SIZE * SIZE * 4;
    let clear = |to, size| {
        let mut draw = lines(to, size);
        draw.areas[0].right = size;
        draw.depth = Some(Depth {
            address: START + picture,
            ..triangle(1).depth.unwrap()
        });
        draw
    };
    for to in [20, 40] {
        card.draw(&clear(to, SIZE + 1));
        slow.draw(&clear(to, SIZE + 1));
        simple.draw(&clear(to, SIZE));
        for place in [0, picture] {
            assert_ne!(card.cells.pages.held(place..place + 1), Held::No);
        }
    }
    let expected = simple.read(0..BYTES);
    assert!(card.read(0..BYTES) == expected);
    assert!(slow.read(0..BYTES) == expected);
}

/// The same driver clears the depths of a part at the lower edge with one line too much.
/// As it writes no colors, it does not matter that they would reach into the depths.
#[test]
fn clears_of_depths_at_the_lower_edge_stay_on_the_device() {
    let bytes: Vec<_> = (0..BYTES).map(|n| (n % 251) as u8).collect();
    let [Some(mut card), Some(mut simple)] = [true, false].map(|keeps| Card::new(keeps, &bytes))
    else {
        return;
    };
    let picture = SIZE * SIZE * 4;
    let mut both = lines(SIZE, SIZE);
    both.depth = Some(Depth {
        address: START + picture,
        ..triangle(1).depth.unwrap()
    });
    let mut clear = both.clone();
    clear.color_mask = [false; 4];
    clear.areas[0].top = SIZE - 10;
    clear.areas[0].bottom = SIZE + 1;
    for position in &mut clear.inputs[0].values {
        position[1] *= 2.0;
        position[2] = 0.25;
    }
    // The first time, the picture of the depths has to grow by a line.
    for (draw, has_grown) in [
        (&both, false),
        (&clear, false),
        (&both, true),
        (&clear, true),
    ] {
        card.draw(draw);
        simple.draw(draw);
        for place in [0, picture].into_iter().filter(|_| has_grown) {
            assert_ne!(card.cells.pages.held(place..place + 1), Held::No);
        }
    }
    assert!(card.read(0..BYTES) == simple.read(0..BYTES));
}

/// Each draw takes its texture from what the one before drew, into the same picture or
/// another one, and somebody may look in between.
#[test]
fn draws_see_what_the_last_one_drew() {
    let mut random = Random(9);
    let mut draws = vec![lines(SIZE, SIZE)];
    for n in 0..8 {
        let mut plain = rectangle(&mut random, false);
        let mut from_picture = rectangle(&mut random, true);
        let [from, to] = [[0, 0], [0, 0x1_0000], [0x1_0000, 0]][n % 3];
        for (draw, place) in [(&mut plain, from), (&mut from_picture, to)] {
            draw.targets[0].address = START + place;
            draw.targets[0].pitch = SIZE;
            draw.blend = Some(some_blend());
        }
        from_picture.textures[0].address = START + from;
        // Beside where it draws
        for coordinate in &mut from_picture.inputs[1].values {
            coordinate[0] += 5.0 / SIZE as f32;
        }
        draws.extend([plain.clone(), plain, from_picture]);
    }
    let bytes = vec![0; BYTES as usize];
    for look in [usize::MAX, 1, 2, 3] {
        let [Some(mut card), Some(mut simple)] =
            [true, false].map(|keeps| Card::new(keeps, &bytes))
        else {
            return;
        };
        for (n, draw) in draws.iter().enumerate() {
            card.draw(draw);
            simple.draw(draw);
            if (n + 1).is_multiple_of(look) {
                assert!(card.read(0..0x2_0000) == simple.read(0..0x2_0000), "{n}");
            }
        }
        assert!(card.read(0..BYTES) == simple.read(0..BYTES));
    }
}

/// Mac OS X puts the finished picture of a game with 16 bits on the screen as a texture.
#[test]
fn pictures_of_16_bits_are_textures_without_memory() {
    // As wide as a macro tile
    const PITCH: u32 = 128;
    let bytes: Vec<_> = (0..BYTES).map(|n| (n * 7 % 251) as u8).collect();
    let mut random = Random(5);
    for (format, seen_as, alpha) in [
        (
            ColorFormat::Argb1555,
            TextureFormat::X1Y5Z5W5,
            TextureSource::Component(3),
        ),
        (
            ColorFormat::Rgb565,
            TextureFormat::X5Y6Z5,
            TextureSource::One,
        ),
    ] {
        let [Some(mut card), Some(mut simple)] =
            [true, false].map(|keeps| Card::new(keeps, &bytes))
        else {
            return;
        };
        for _ in 0..8 {
            let mut game = rectangle(&mut random, false);
            game.targets[0] = Target {
                address: START,
                pitch: PITCH,
                format,
                layout: layout(true, MicroTiling::Linear),
                ..game.targets[0]
            };
            let mut screen = rectangle(&mut random, true);
            screen.targets[0].address = START + 0x1_0000;
            screen.targets[0].pitch = SIZE;
            let texture = &mut screen.textures[0];
            texture.format = seen_as;
            texture.pitch = Some(PITCH);
            texture.layout = game.targets[0].layout;
            texture.swizzle = [
                TextureSource::Component(2),
                TextureSource::Component(1),
                TextureSource::Component(0),
                alpha,
            ];
            for draw in [&game, &screen] {
                card.draw(draw);
                simple.draw(draw);
            }
        }
        if card.renderer.borrow().gpu().packs_colors() {
            assert_eq!(card.cells.reads.get(), 0);
        }
        let [seen, expected] = [&mut card, &mut simple].map(|card| card.read(0..BYTES));
        assert!(seen[..0x1_0000] == expected[..0x1_0000], "{format:?}");
        // Colors from the memory are rounded to 8 bits once more.
        let mut bytes = seen.iter().zip(&expected);
        assert!(bytes.all(|(a, b)| a.abs_diff(*b) <= 1), "{format:?}");
    }
}

/// Draws that follow each other can share a pass if they draw to the same, but not if
/// the same picture is another one of the four targets.
#[test]
fn a_picture_can_become_another_target() {
    let mut random = Random(3);
    let mut draws = [0, 1, 1, 0].map(|index| {
        let mut draw = rectangle(&mut random, false);
        draw.targets[0].address = START;
        draw.targets[0].pitch = SIZE;
        draw.targets[0].index = index;
        draw.fragment_interface.targets = std::array::from_fn(|n| n == usize::from(index));
        let mut program = (*draw.fragment_program).clone();
        for show in &mut program.nodes[0].alu {
            show.color.target.as_mut().unwrap().index = index;
            show.alpha.target = Some(index);
        }
        draw.fragment_program = program.into();
        // So each one counts for the result.
        draw.blend = Some(some_blend());
        draw
    });
    // The first one reaches everything, as a pass is not for more than it began with.
    for position in &mut draws[0].inputs[0].values {
        *position = [position[0].signum(), position[1].signum(), 0.5, 1.0];
    }
    // All devices exist at the same time, see `samples_outlast_a_draw_without_them_elsewhere`.
    let mut cards = Vec::new();
    for (keeps, count) in [(true, 4), (false, 4), (false, 3), (false, 1)] {
        let Some(card) = Card::new(keeps, &[0; BYTES as usize]) else {
            return;
        };
        cards.push((card, count));
    }
    let mut pictures = Vec::new();
    for (mut card, count) in cards {
        draws[..count].iter().for_each(|draw| card.draw(draw));
        pictures.push(card.read(0..SIZE * SIZE * 4));
    }
    assert!(pictures[0] == pictures[1]);
    assert!(pictures[1] != pictures[2] && pictures[2] != pictures[3]);
}

fn compare(seed: u32, steps: u32, is_smooth: bool) {
    let mut random = Random(seed);
    let mut samples = Random(!seed);
    // No numbers of 16 bits that are too large for floats
    let bytes: Vec<_> = (0..BYTES).map(|_| random.next() as u8 & 0x3f).collect();
    let Some(mut simple) = Card::new(false, &bytes) else {
        return;
    };
    let mut keeping = Card::new(true, &bytes).unwrap();
    let mut history = Vec::new();
    for n in 0..steps {
        let place = random.next() % (BYTES - 1);
        let most = if random.next().is_multiple_of(4) {
            20_000
        } else {
            16
        };
        let count = 1 + random.next() % most.min(BYTES - place);
        let area = place..place + count;
        match random.next() % 10 {
            0..=4 => {
                let mut draw = some_draw(&mut random);
                if is_smooth {
                    draw.samples = [1, 2, 2, 3, 4, 6][samples.next() as usize % 6];
                    // Each pixel has another stencil here, and those get lost.
                    if let Some(depth) = &mut draw.depth {
                        depth.format = DepthFormat::Integer16;
                    }
                }
                let (target, texture) = (draw.targets[0], draw.textures.first());
                history.push(format!(
                    "{n}: to {:x} {:?} from {:x?}, depth {:x?}",
                    target.address,
                    target.format,
                    texture.map(|t| t.address),
                    draw.depth.map(|d| d.address)
                ));
                simple.draw(&draw);
                keeping.draw(&draw);
            }
            5 => {
                history.push(format!("{n}: read {area:x?}"));
            }
            6 => {
                history.push(format!("{n}: write {area:x?}"));
                let new: Vec<_> = area.map(|_| random.next() as u8 & 0x3f).collect();
                simple.write(place, &new);
                keeping.write(place, &new);
                continue;
            }
            7 | 8 => {
                let copy = some_copy(&mut random);
                history.push(format!("{n}: {copy:x?}"));
                simple.copy(&copy);
                keeping.copy(&copy);
            }
            _ => {
                let to = random.next() % (BYTES - count);
                history.push(format!("{n}: copy {area:x?} to {to:x}"));
                for card in [&mut simple, &mut keeping] {
                    let bytes = card.read(area.clone());
                    card.write(to, &bytes);
                }
                continue;
            }
        }
        // Often nothing looks, so that more is only on the device
        let is_all = random.next().is_multiple_of(40);
        let area = if is_all { 0..BYTES } else { area };
        if is_all || random.next().is_multiple_of(4) {
            let (a, b) = (simple.read(area.clone()), keeping.read(area.clone()));
            let differing = a.iter().zip(&b).filter(|(a, b)| a != b).count();
            if let Some(first) = a.iter().zip(&b).position(|(a, b)| a != b) {
                let last = &history[history.len().saturating_sub(12)..];
                panic!(
                    "seed {seed}: {differing} bytes, the first at {:x}: {} instead of {}\n{}",
                    area.start as usize + first,
                    b[first],
                    a[first],
                    last.join("\n")
                );
            }
        }
    }
    assert_eq!(simple.settled, 0);
    assert!(keeping.settled > 100, "{}", keeping.settled);
    assert!(keeping.copied > 60, "{}", keeping.copied);
    let everything = 0..BYTES;
    assert!(simple.read(everything.clone()) == keeping.read(everything));
}

/// A texture gets new contents, and another one of the same draw is too large. The draw
/// before still needs the image with the old contents: without it, the process ended
/// with SIGSEGV. And the next draw must not use the new image, which was never filled.
#[test]
fn a_failed_draw_leaves_what_others_use() {
    if !device::is_alone_with_lavapipe("a_failed_draw_leaves_what_others_use", true) {
        return;
    }
    for keeps in [true, false] {
        // The large texture needs its bytes in the card's memory.
        let mut card = Card::new(keeps, &vec![0; 8 << 20]).unwrap();
        let mut draw = rectangle(&mut Random(1), true);
        draw.targets[0].address = START;
        draw.targets[0].pitch = SIZE;
        draw.targets[0].layout = layout(false, MicroTiling::Linear);
        draw.textures[0].address = START + 0x1_0000;
        card.draw(&draw);
        let bytes = SIZE * SIZE * 4;
        card.write(0x1_0000, &vec![0x55; bytes as usize]);
        // An R300 can have 2^15 layers (`TX_FORMAT0`, bits 22 to 25), but no device has
        // so many.
        let mut large = draw.textures[0];
        large.kind = TextureKind::Volume;
        (large.width, large.height, large.depth) = (1, 1, 1 << 15);
        large.pitch = None;
        for unit in [1, 0] {
            // The large one comes after the other one, and before it.
            let mut failing = draw.clone();
            (failing.textures[0].unit, large.unit) = (1 - unit, unit);
            failing.textures.insert(usize::from(unit), large);
            let mut memory = Seen(&card.cells, keeps);
            let result = card.renderer.borrow_mut().draw(&failing, &mut memory);
            assert!(
                matches!(result, Err(Error::TooLarge { .. })),
                "{result:?}, unit {unit}"
            );
        }
        card.draw(&draw);
        let picture = card.read(0..bytes);
        let drawn = picture.chunks(4).filter(|pixel| *pixel == [0x55; 4]);
        let empty = picture.chunks(4).filter(|pixel| *pixel == [0; 4]);
        let (drawn, empty) = (drawn.count(), empty.count());
        assert!(
            drawn > 0 && drawn + empty == (SIZE * SIZE) as usize,
            "{drawn} drawn"
        );
    }
}

/// Each size of a texture that is part of a kept picture needs a copy. Small ones counted
/// only their pixels, so there could be more than a hundred thousand.
#[test]
fn small_copies_have_a_limit() {
    if !device::is_alone_with_lavapipe("small_copies_have_a_limit", false) {
        return;
    }
    let mut card = Card::new(true, &[0; BYTES as usize]).unwrap();
    let linear = layout(false, MicroTiling::Linear);
    let mut draw = rectangle(&mut Random(1), false);
    draw.targets[0].pitch = SIZE;
    draw.targets[0].layout = linear;
    let mut reading = rectangle(&mut Random(1), true);
    reading.targets[0] = draw.targets[0];
    reading.targets[0].address = START;
    draw.targets[0].address = START + 0x1_0000;
    reading.textures[0].address = START + 0x1_0000;
    card.draw(&draw);
    let mut most = 0;
    for n in 0..1500 {
        let texture = &mut reading.textures[0];
        (texture.width, texture.height) = (n % SIZE + 1, n / SIZE + 1);
        texture.pitch = Some(SIZE);
        card.draw(&reading);
        // Each image counts 256 KB, and all together 256 MB.
        let bytes = card.renderer.borrow().image_bytes();
        assert!(
            bytes <= (256 << 20) + (4 << 18),
            "{bytes} bytes after {n} sizes"
        );
        most = most.max(bytes);
    }
    assert!(most > 200 << 20, "only {most} bytes, so it made no copies");
}
