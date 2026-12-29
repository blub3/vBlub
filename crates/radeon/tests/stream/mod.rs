//! Command streams for the tests, and a board that notes what comes out

#![allow(dead_code, reason = "each test file uses other parts of this module")]

use std::ops::RangeInclusive;

use vblub_radeon::card::{Array, Board, Event};
use vblub_radeon::draw::{Draw, DrawError};
use vblub_radeon::r300::Card;
use vblub_radeon::r300::registers as r;

pub const MEMORY: usize = 1 << 20;

/// Memory from address 0 on
pub struct TestBoard {
    pub memory: Vec<u8>,
    pub events: Vec<Event>,
}

impl Default for TestBoard {
    fn default() -> Self {
        Self {
            memory: vec![0; MEMORY],
            events: Vec::new(),
        }
    }
}

impl Board for TestBoard {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        for (n, byte) in to.iter_mut().enumerate() {
            let at = address.wrapping_add(n as u32) as usize;
            *byte = self.memory.get(at).copied().unwrap_or(0);
        }
    }

    fn has_arrays(&mut self, arrays: &[Array], numbers: RangeInclusive<u32>) -> bool {
        let mut parts = arrays.iter().map(|array| array.bytes(&numbers));
        parts.all(|(start, size)| start + size <= MEMORY as u64)
    }

    fn event(&mut self, event: Event) {
        self.events.push(event);
    }
}

impl TestBoard {
    pub fn store(&mut self, address: u32, words: &[u32]) {
        for (n, word) in words.iter().enumerate() {
            let at = address as usize + n * 4;
            self.memory[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }

    /// The only event, which must be a draw
    pub fn draw(&mut self) -> Draw {
        match &std::mem::take(&mut self.events)[..] {
            [Event::Draw(draw)] => (**draw).clone(),
            other => panic!("{other:?}"),
        }
    }

    /// The only event, which must be a failure
    pub fn error(&mut self) -> DrawError {
        match std::mem::take(&mut self.events)[..] {
            [Event::Undrawable(error)] => error,
            ref other => panic!("{other:?}"),
        }
    }
}

/// Packet of type 0: values for registers from an address on
pub fn set(address: u32, values: &[u32]) -> Vec<u32> {
    let mut packet = vec![((values.len() as u32 - 1) << 16) | (address / 4)];
    packet.extend(values);
    packet
}

/// Packet of type 0: values for the same register
pub fn feed(address: u32, values: &[u32]) -> Vec<u32> {
    let mut packet = set(address, values);
    packet[0] |= 1 << 15;
    packet
}

/// Packet of type 3
pub fn operation(opcode: u8, body: &[u32]) -> Vec<u32> {
    let mut packet = vec![3 << 30 | (body.len() as u32 - 1) << 16 | u32::from(opcode) << 8];
    packet.extend(body);
    packet
}

pub fn floats<const N: usize>(values: [f32; N]) -> [u32; N] {
    values.map(f32::to_bits)
}

/// `add o[to].xyzw, i[from].xyzw, 0`
pub fn copy(to: u32, from: u32) -> [u32; 4] {
    [
        0x00f0_0203 | to << 13,
        0x00d1_0001 | from << 5,
        0x0124_8001,
        0,
    ]
}

pub fn vertex_program(instructions: &[[u32; 4]]) -> Vec<u32> {
    let mut stream = set(r::VAP_PVS_VECTOR_INDX, &[0]);
    stream.extend(feed(r::VAP_PVS_VECTOR_DATA, instructions.as_flattened()));
    let last = instructions.len() as u32 - 1;
    stream.extend(set(r::VAP_PVS_CODE_CNTL_0, &[last << 20]));
    stream
}

/// Color and alpha of a temporary to target 0
pub fn fragment_copy(temporary: u32) -> Vec<u32> {
    [
        set(r::US_CONFIG, &[0]),
        set(r::US_CODE_OFFSET, &[0]),
        set(r::US_CODE_ADDR, &[0; 4]),
        set(r::US_ALU_RGB_ADDR, &[temporary | 7 << 26]),
        set(r::US_ALU_ALPHA_ADDR, &[temporary | 1 << 24]),
        // t.rgb * 1 + 0 and t.a * 1 + 0
        set(r::US_ALU_RGB_INST, &[21 << 7 | 20 << 14]),
        set(r::US_ALU_ALPHA_INST, &[9 | 17 << 7 | 16 << 14]),
    ]
    .concat()
}

/// One element for `VAP_PROG_STREAM_CNTL`
pub const LAST: u32 = 1 << 13;
/// All components as they are, all written
pub const PLAIN: u32 = 0xf688;

/// Everything for drawing colored vertices of 8 floats, position and color, to
/// a target of 640 by 480 pixels with 32 bits
pub fn setup() -> Vec<u32> {
    [
        vertex_program(&[copy(0, 0), copy(1, 1)]),
        set(r::VAP_PROG_STREAM_CNTL, &[3 | (3 | 1 << 8 | LAST) << 16]),
        set(r::VAP_PROG_STREAM_CNTL_EXT, &[PLAIN | PLAIN << 16]),
        set(r::VAP_VTX_SIZE, &[8]),
        set(r::VAP_OUT_VTX_FMT_0, &[0b11, 0]),
        set(
            r::VAP_VPORT_ALIAS,
            &floats([320.0, 320.0, -240.0, 240.0, 0.5, 0.5]),
        ),
        set(r::VAP_VTE_CNTL, &[0x43f]),
        set(r::SU_DEPTH_SCALE, &floats([16_777_215.0])),
        // Gouraud shading
        set(r::GA_COLOR_CONTROL, &[0xaaaa | 3 << 16]),
        // One color, to temporary 0
        set(r::RS_COUNT, &[1 << 7, 0]),
        set(r::RS_IP, &[0]),
        set(r::RS_INST, &[1 << 14]),
        set(r::SC_SCISSOR0, &[corner(0, 0), corner(639, 479)]),
        set(r::SC_CLIP_RULE, &[0xffff]),
        set(r::SC_SCREENDOOR, &[0xff_ffff]),
        fragment_copy(0),
        // C0 to C3 are blue, green, red and alpha.
        set(r::US_OUT_FMT, &[3 << 8 | 2 << 10 | 1 << 12]),
        set(r::RB3D_COLOROFFSET, &[0x8_0000]),
        set(r::RB3D_COLORPITCH, &[640 | 6 << 21]),
    ]
    .concat()
}

/// A corner of a scissor rectangle
pub fn corner(x: u32, y: u32) -> u32 {
    (x + 1440) | (y + 1440) << 13
}

pub const TRIANGLES: u32 = 4;
pub const FROM_INDICES: u32 = 1 << 4;
pub const FROM_ARRAYS: u32 = 2 << 4;
pub const EMBEDDED: u32 = 3 << 4;

pub fn control(kind: u32, walk: u32, count: u32) -> u32 {
    kind | walk | count << 16
}

/// Vertices for [`setup`]; the first component of the position is the number.
pub fn vertices(count: u32) -> Vec<u32> {
    let vertex = |n: u32| {
        let n = n as f32;
        floats([n, 0.5, 0.25, 1.0, n / 256.0, 0.0, 1.0, 1.0])
    };
    (0..count).flat_map(vertex).collect()
}

/// A primitive with its vertices in the commands
pub fn embedded(kind: u32, count: u32) -> Vec<u32> {
    let mut body = vec![control(kind, EMBEDDED, count)];
    body.extend(vertices(count));
    operation(0x35, &body)
}

pub fn run(stream: &[u32]) -> TestBoard {
    let mut board = TestBoard::default();
    Card::default().run(stream, &mut board);
    board
}

/// Draws a triangle after [`setup`] and more commands.
pub fn triangle_with(more: &[Vec<u32>]) -> TestBoard {
    run(&[setup(), more.concat(), embedded(TRIANGLES, 3)].concat())
}

/// Numbers that look random (xorshift)
pub struct Random(pub u32);

impl Random {
    pub fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 17;
        self.0 ^= self.0 << 5;
        self.0
    }
}
