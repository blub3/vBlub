//! What a guest does that wants to harm the host

mod device;
#[path = "../../radeon/tests/raster/mod.rs"]
mod raster;
#[path = "../../radeon/tests/stream/mod.rs"]
mod stream;

use device::Contents;
use vblub_radeon::card::Event;
use vblub_radeon::draw::{Area, DepthBias, Draw, DrawError};
use vblub_radeon::r300::registers as r;
use vblub_radeon_vulkan::{Error, Memory, Renderer};

const SIZE: u32 = 64;
const TEXTURE: u32 = 0x30_0000;

/// Loops within each other, each with as many rounds as possible, around one instruction
fn loops(depth: u32, rounds: u32) -> Vec<u32> {
    // Instruction n starts the loop that begins at n + 1. All end at the last one.
    let last = depth;
    let addresses: Vec<u32> = (0..depth)
        .map(|n| n | rounds << 8 | last << 16 | (n + 1) << 24)
        .collect();
    let mut code: Vec<[u32; 4]> = vec![stream::copy(1, 1); depth as usize];
    code.push(stream::copy(0, 0));
    [
        stream::vertex_program(&code),
        stream::set(r::VAP_PVS_FLOW_CNTL_ADDRS, &addresses),
        stream::set(r::VAP_PVS_FLOW_CNTL_LOOP_INDEX, &vec![0; depth as usize]),
        stream::set(
            r::VAP_PVS_FLOW_CNTL_OPC,
            &[(0..depth).fold(0, |all, n| all | 2 << (2 * n))],
        ),
    ]
    .concat()
}

/// 255 rounds in each of 8 levels would take longer than anybody lives.
#[test]
fn loops_in_loops_have_a_limit() {
    let is_draw = |depth, rounds| {
        let board = stream::triangle_with(&[loops(depth, rounds)]);
        matches!(board.events[..], [Event::Draw(_)])
    };
    assert!(is_draw(2, 40));
    assert!(!is_draw(4, 32) && !is_draw(8, 255));
}

/// The processor runs the program for the ends of wide lines, of which a draw can have
/// many.
#[test]
fn wide_lines_have_a_limit() {
    const LINES: u32 = 2;
    let events = |vertices: u32, depth, rounds| {
        let commands = [
            stream::setup(),
            loops(depth, rounds),
            // In sixths of a pixel, for each side of the line
            stream::set(r::GA_LINE_CNTL, &[12]),
            stream::embedded(LINES, vertices),
        ];
        stream::run(&commands.concat()).events
    };
    assert!(matches!(events(2000, 1, 40)[..], [Event::Draw(_)]));
    let refused = events(2000, 2, 100);
    assert!(
        matches!(refused[..], [Event::Undrawable(DrawError::Unsupported(_))]),
        "{} events",
        refused.len()
    );
}

/// A rectangle with this texture, on the whole target
fn textured(texture: u32, sizes: u32) -> Draw {
    let half = SIZE as f32 / 2.0;
    let commands = [
        stream::setup(),
        stream::set(
            r::VAP_VPORT_ALIAS,
            &stream::floats([half, half, half, half, 0.5, 0.5]),
        ),
        stream::set(r::US_CONFIG, &[1 << 3]),
        stream::set(r::US_TEX_INST, &[1 << 15]),
        stream::set(r::TX_ENABLE, &[1]),
        stream::set(r::TX_FILTER0, &[2 | 2 << 3 | 1 << 9 | 1 << 11]),
        stream::set(r::TX_FORMAT0, &[sizes]),
        stream::set(r::TX_FORMAT1, &[12 | 3 << 9 | 2 << 12 | 1 << 15]),
        stream::set(r::TX_OFFSET, &[texture]),
        stream::embedded(stream::TRIANGLES, 3),
    ];
    let mut draw = stream::run(&commands.concat()).draw();
    draw.areas = vec![Area {
        left: 0,
        top: 0,
        right: SIZE,
        bottom: SIZE,
    }];
    let corners = [[-0.9, -0.8], [0.8, -0.3], [-0.2, 0.9]];
    for (n, [x, y]) in corners.into_iter().enumerate() {
        draw.inputs[0].values[n] = [x, y, 0.5, 1.0];
    }
    draw
}

/// How many bytes of this process are in memory. Linux only, like the tests here.
fn resident() -> u64 {
    let all = std::fs::read_to_string("/proc/self/statm").unwrap();
    all.split(' ').nth(1).unwrap().parse::<u64>().unwrap() * 4096
}

/// Textures of one texel took 6 KB each, but counted 36 bytes: 83 GB until the limit.
#[test]
fn small_textures_have_a_limit() {
    if !device::is_alone_with_lavapipe("small_textures_have_a_limit", false) {
        return;
    }
    let mut renderer = Renderer::new(device::gpu().unwrap()).unwrap();
    let mut memory = raster::Memory::default();
    let mut draw = textured(TEXTURE, 0);
    let mut places = (0..).map(|n| TEXTURE + n * 32);
    let mut more = |count| {
        let before = resident();
        for address in places.by_ref().take(count) {
            draw.textures[0].address = address;
            renderer.draw(&draw, &mut Contents(&mut memory)).unwrap();
        }
        resident().saturating_sub(before)
    };
    let (first, later) = (more(2048), more(2 * 2048));
    assert!(first > 4 << 20, "{first} bytes for the first ones");
    assert!(later < first / 2, "{first} bytes, and {later} later");
}

/// A texture with new contents each time, and draws that go through the memory: images
/// that are replaced must not stay.
#[test]
fn replaced_textures_do_not_stay() {
    if !device::is_alone_with_lavapipe("replaced_textures_do_not_stay", false) {
        return;
    }
    let mut renderer = Renderer::new(device::gpu().unwrap()).unwrap();
    let mut memory = raster::Memory::default();
    // 256 times 256 texels
    let draw = textured(TEXTURE, 255 | 255 << 11);
    let mut more = |count| {
        let before = resident();
        for n in 0..count {
            memory.write_all(TEXTURE, &[n as u8 + 1; 64]);
            renderer.draw(&draw, &mut Contents(&mut memory)).unwrap();
        }
        resident().saturating_sub(before)
    };
    more(20);
    let grown = more(200);
    assert!(grown < 200 * 256 * 256, "{grown} bytes more");
}

/// Another processor writes to a texture while a draw reads it for the first unit, and
/// then for the second one.
struct Changing<'a>(Contents<'a>, u8);

impl Memory for Changing<'_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.0.read(address, to);
        if address == TEXTURE {
            self.1 += 1;
            to.fill(self.1);
        }
    }

    fn write(&mut self, address: u32, from: &[u8]) {
        self.0.write(address, from);
    }

    fn is_on_card(&self, address: u32) -> bool {
        self.0.is_on_card(address)
    }
}

#[test]
fn a_texture_can_change_between_two_units() {
    if !device::is_alone_with_lavapipe("a_texture_can_change_between_two_units", true) {
        return;
    }
    let mut renderer = Renderer::new(device::gpu().unwrap()).unwrap();
    let mut memory = raster::Memory::default();
    let mut memory = Changing(Contents(&mut memory), 0);
    let mut draw = textured(TEXTURE, 7 | 7 << 11);
    let mut second = draw.textures[0];
    second.unit = 1;
    draw.textures.push(second);
    for _ in 0..3 {
        renderer.draw(&draw, &mut memory).unwrap();
    }
}

/// The guest can put anything into registers with floats.
#[test]
fn numbers_that_are_none_do_not_reach_vulkan() {
    if !device::is_alone_with_lavapipe("numbers_that_are_none_do_not_reach_vulkan", true) {
        return;
    }
    let mut renderer = Renderer::new(device::gpu().unwrap()).unwrap();
    let mut memory = raster::Memory::default();
    let plain = textured(TEXTURE, 7 | 7 << 11);
    let changes: [fn(&mut Draw, f32); 9] = [
        |draw, bad| draw.viewport.scale[0] = bad,
        |draw, bad| draw.viewport.scale[1] = bad,
        |draw, bad| draw.viewport.scale[2] = bad,
        |draw, bad| draw.viewport.offset[0] = bad,
        |draw, bad| draw.viewport.offset[1] = bad,
        |draw, bad| draw.viewport.offset[2] = bad,
        |draw, bad| draw.line_width = bad,
        |draw, bad| draw.blend_constant = [bad; 4],
        |draw, bad| {
            draw.depth_bias = [Some(DepthBias {
                constant: bad,
                slope: bad,
            }); 2];
        },
    ];
    for change in changes {
        for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, f32::MAX] {
            let mut draw = plain.clone();
            change(&mut draw, bad);
            let result = renderer.draw(&draw, &mut Contents(&mut memory));
            assert!(matches!(result, Ok(()) | Err(Error::Unsupported(_))));
        }
    }
}
