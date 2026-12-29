//! A guest that writes anything into the registers of a Radeon 9000: whole pictures with
//! everything that its 3D part can do, in which some numbers are wrong, while the
//! processor, the 2D part and the screen use the same memory.

mod device;
mod r200_picture;
#[path = "../../radeon/tests/raster/mod.rs"]
mod raster;
#[path = "../../radeon/tests/stream/mod.rs"]
mod stream;

use std::collections::BTreeMap;
use std::ops::Range;
use std::sync::Arc;
use std::time::{Duration, Instant};

use r200_picture::Picture;
use stream::{Random, feed, floats, operation, set};
use vblub_ppc::Ram;
use vblub_radeon::card::Event;
use vblub_radeon::device::{
    self as card, Bus, Chip, Host, Notice, PixelCopy, Radeon, Shot, clock, registers as d,
};
use vblub_radeon::draw::Draw;
use vblub_radeon::r200::registers as r;
use vblub_radeon_vulkan::{Cells, Error, Memory, Renderer};

const CARD_BYTES: u32 = 1 << 22;
const HOST_BYTES: u32 = 1 << 20;
/// Where the card finds the memory of the machine
const AGP: u32 = 0x8000_0000;
const SIZE: u32 = 64;

struct Machine {
    renderer: Renderer,
    memory: Plain,
    drawn: u32,
    /// Why nothing was drawn, and how often
    refused: BTreeMap<String, u32>,
    last_refusal: Option<String>,
    longest: Duration,
}

struct Seen<'a> {
    card: &'a mut card::Memory,
    host: &'a mut Plain,
}

/// The memory of the machine, for the card's own reads
struct Plain(Vec<u8>);

impl Host for Plain {
    fn read(&mut self, _bus: Bus, address: u32, to: &mut [u8]) {
        for (n, byte) in to.iter_mut().enumerate() {
            let at = (address & !AGP).wrapping_add(n as u32) as usize;
            *byte = self.0.get(at).copied().unwrap_or(0);
        }
    }

    fn write(&mut self, _bus: Bus, address: u32, from: &[u8]) {
        for (n, byte) in from.iter().enumerate() {
            let at = (address & !AGP).wrapping_add(n as u32) as usize;
            if let Some(to) = self.0.get_mut(at) {
                *to = *byte;
            }
        }
    }

    fn event(&mut self, _event: Event, _memory: &mut card::Memory) {}

    fn notice(&mut self, _notice: Notice) {}
}

impl Memory for Seen<'_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.card.read(address, to, self.host);
    }

    fn write(&mut self, address: u32, from: &[u8]) {
        self.card.write_drawn(address, from, self.host);
    }

    fn card(&self) -> Option<&dyn Cells> {
        Some(self.card)
    }

    fn version(&self) -> Option<u64> {
        Some(self.card.contents_version())
    }
}

impl Machine {
    fn new() -> Self {
        Self {
            renderer: Renderer::new(device::gpu().unwrap()).unwrap(),
            memory: Plain(vec![0; HOST_BYTES as usize]),
            drawn: 0,
            refused: BTreeMap::new(),
            last_refusal: None,
            longest: Duration::ZERO,
        }
    }

    /// Only what the guest itself is to blame for may go wrong. After anything else, the
    /// machine has no 3D part any more.
    fn note(&mut self, result: Result<(), Error>) {
        match result {
            Ok(()) => self.drawn += 1,
            Err(error @ (Error::TooLarge { .. } | Error::TooMuch | Error::Unsupported(_))) => {
                self.refuse(error.to_string());
            }
            Err(error) => panic!("{error}"),
        }
    }

    fn refuse(&mut self, reason: String) {
        self.last_refusal = Some(reason.clone());
        *self.refused.entry(reason).or_default() += 1;
    }

    fn draw(&mut self, draw: &Draw, memory: &mut card::Memory) {
        let start = Instant::now();
        let mut seen = Seen {
            card: memory,
            host: &mut self.memory,
        };
        let result = self.renderer.draw(draw, &mut seen);
        self.note(result);
        self.longest = self.longest.max(start.elapsed());
    }
}

impl Host for Machine {
    fn read(&mut self, bus: Bus, address: u32, to: &mut [u8]) {
        self.memory.read(bus, address, to);
    }

    fn write(&mut self, bus: Bus, address: u32, from: &[u8]) {
        self.memory.write(bus, address, from);
    }

    fn has(&mut self, _bus: Bus, address: u32, count: usize) -> bool {
        (address & !AGP) as usize + count <= self.memory.0.len()
    }

    fn event(&mut self, event: Event, memory: &mut card::Memory) {
        match event {
            Event::Draw(draw) => self.draw(&draw, memory),
            Event::Undrawable(error) => {
                self.refuse(error.to_string());
            }
            Event::Packet { opcode, .. } => {
                self.refuse(format!("packet {opcode:x}"));
            }
            Event::Broken(broken) => {
                self.refuse(format!("{broken:?}"));
            }
            _ => {}
        }
    }

    fn settle(&mut self, places: Range<u32>, write: bool, memory: &card::Memory) {
        self.renderer.settle(places, write, memory).unwrap();
    }

    fn copy(&mut self, copy: &PixelCopy, memory: &card::Memory) -> bool {
        self.renderer.copy_pixels(copy, memory).unwrap()
    }

    fn count_pixels(&mut self) {
        self.renderer.count_pixels();
    }

    fn counted(&mut self, _memory: &card::Memory) -> Option<u32> {
        let count = self.renderer.counted().unwrap();
        count.map(|count| count.try_into().unwrap_or(u32::MAX))
    }

    fn notice(&mut self, _notice: Notice) {}
}

struct Guest {
    radeon: Radeon,
    machine: Machine,
    now: u64,
    restored: u32,
    /// Whether the card goes on from a state with changed numbers. They stay: AGP memory
    /// at another place, or a flip that waits for a blank that never comes.
    is_damaged: bool,
    /// New pictures of the screen
    shown: u32,
    /// For each part that pictures have: those without a wrong number, those with one,
    /// and those without one on a damaged card
    parts: BTreeMap<&'static str, [Tally; 3]>,
}

/// How often something was drawn that should be
#[derive(Clone, Copy, Default)]
struct Tally {
    wanted: u32,
    drawn: u32,
    /// Of some of them, the pixels were counted: how many draws, and how many had some.
    counted: u32,
    visible: u32,
}

impl std::ops::AddAssign for Tally {
    fn add_assign(&mut self, other: Self) {
        self.wanted += other.wanted;
        self.drawn += other.drawn;
        self.counted += other.counted;
        self.visible += other.visible;
    }
}

fn radeon() -> Radeon {
    let memory = Arc::new(Ram::new(CARD_BYTES as usize));
    Radeon::with_memory(Chip::Rv250, memory, CARD_BYTES)
}

impl Guest {
    fn new() -> Self {
        let mut guest = Self {
            radeon: radeon(),
            machine: Machine::new(),
            now: 5_000,
            restored: 0,
            is_damaged: false,
            shown: 0,
            parts: BTreeMap::new(),
        };
        for (address, value) in [
            (d::BUS_CNTL, 0),
            (d::CP_RB_BASE, AGP),
            (d::CP_RB_CNTL, 1 << 31 | 1 << 27 | 9),
            (d::CP_RB_RPTR_WR, 0),
            // The processor writes the commands itself.
            (d::CP_CSQ_CNTL, 1 << 28),
            (d::MC_AGP_LOCATION, 0x800f_8000),
            (d::AGP_BASE, AGP),
            (d::DISPLAY_BASE_ADDR, 0),
        ] {
            guest.write(address, value);
        }
        guest.turn_on();
        guest
    }

    fn write(&mut self, address: u32, value: u32) {
        let (bytes, now) = (value.to_le_bytes(), self.now);
        self.radeon
            .write_registers(address, &bytes, now, &mut self.machine);
    }

    fn push(&mut self, words: &[u32]) {
        for (n, word) in (0..).zip(words) {
            self.write(0x1000 + n % 0x80 * 4, *word);
        }
    }
}

/// Pictures, textures and arrays: on the card, at its end, behind it, in the machine
const PLACES: [u32; 12] = [
    0,
    0x1_0000,
    0x1_0800,
    0x2_0000,
    0x4_0000,
    0x4_4000,
    CARD_BYTES - 0x4000,
    CARD_BYTES - 16,
    CARD_BYTES,
    AGP,
    AGP + 0x1000,
    AGP + HOST_BYTES - 64,
];

fn some_place(random: &mut Random) -> u32 {
    let place = PLACES[random.next() as usize % PLACES.len()];
    match random.next() % 8 {
        0 => place.wrapping_add(random.next() % 0x4000),
        1 => random.next(),
        _ => place,
    }
}

fn some_float(random: &mut Random) -> u32 {
    let small = |random: &mut Random| (random.next() % 2001) as f32 / 1000.0 - 1.0;
    let value = match random.next() % 16 {
        0 => f32::NAN,
        1 => f32::INFINITY,
        2 => f32::NEG_INFINITY,
        3 => f32::MAX,
        4 => f32::MIN_POSITIVE / 2.0,
        5 => return random.next(),
        6 => 0.0,
        7 | 8 => small(random) * 1e6,
        9..=11 => small(random) * SIZE as f32,
        _ => small(random),
    };
    value.to_bits()
}

/// A number with one other bit, or another number
fn other(random: &mut Random, old: u32) -> u32 {
    match random.next() % 8 {
        0 => random.next(),
        1 => some_float(random),
        2 => some_place(random),
        3 => [0, !0, 1, 0x8000_0000][random.next() as usize % 4],
        _ => old ^ 1 << (random.next() % 32),
    }
}

/// The first registers of a picture, as ATI's driver for Mac OS X sets them
fn setup(random: &mut Random) -> Vec<u32> {
    let half = SIZE as f32 / 2.0;
    let place = |random: &mut Random| PLACES[random.next() as usize % 6];
    let tiles = random.next() % 4;
    let mut same = [[0.0; 4]; 4];
    (0..4).for_each(|n| same[n][n] = 1.0);
    let vectors = |first: u32, values: &[[f32; 4]]| {
        let values: Vec<u32> = values.iter().flat_map(|value| floats(*value)).collect();
        let index = set(r::SE_TCL_VECTOR_INDX, &[1 << 16 | first]);
        [index, feed(r::SE_TCL_VECTOR_DATA, &values)].concat()
    };
    let to_clip = [
        [1.0 / half, 0.0, 0.0, -1.0],
        [0.0, -1.0 / half, 0.0, 1.0],
        [0.0, 0.0, -1.0, 0.0],
        [0.0, 0.0, 0.0, 1.0],
    ];
    [
        set(r::SE_VAP_CNTL, &[0x0024_0001]),
        set(r::SE_CNTL, &[0x0800_aadf]),
        set(r::RE_CNTL, &[0x0554_000a]),
        set(r::SE_VTE_CNTL, &[0x143f]),
        set(r::SE_TCL_MATRIX_SEL_0, &[0x1310_0d0a, 0x120f_0c09]),
        set(r::SE_TCL_MATRIX_SEL_2, &[0x110e_0b08]),
        vectors(0xa0, &to_clip),
        vectors(0xa4, &same),
        vectors(0xa8, &same),
        vectors(0x5c, &[[0.1, 0.05, 0.0, 1.0]]),
        vectors(0x60, &[[1.0, 0.0, 0.0, -9.0]; 6]),
        vectors(0xb0, &[[0.5; 4]; 4]),
        vectors(0x28, &[[0.2; 4]; 0x34]),
        set(
            r::SE_VPORT_XSCALE,
            &floats([half, half, -half, half, 0.5, 0.5]),
        ),
        set(r::RE_WIDTH_HEIGHT, &[(SIZE - 1) | (SIZE - 1) << 16]),
        set(r::PP_CNTL_X, &[0]),
        set(r::SE_VAP_CNTL_STATUS, &[0]),
        set(r::RB3D_ROPCNTL, &[0]),
        set(r::RB3D_PLANEMASK, &[!0]),
        set(r::PP_MISC, &[0x500]),
        set(r::PP_TFACTOR, &[!0; 6]),
        set(r::RB3D_BLENDCOLOR, &[0, 0x2721_0000, 0x2721_0000]),
        set(r::RB3D_COLOROFFSET, &[place(random)]),
        set(
            r::RB3D_COLORPITCH,
            &[SIZE | tiles << 16 | (random.next() % 4) << 18],
        ),
        set(r::RB3D_DEPTHOFFSET, &[place(random), SIZE]),
        set(r::RB3D_ZSTENCILCNTL, &[2 | 7 << 4 | 1 << 30]),
        set(r::RB3D_STENCILREFMASK, &[0xffff_0001]),
        set(r::SE_TCL_OUTPUT_VTX_COMP_SEL, &[0x101]),
        set(r::SE_TCL_TEX_PROC_CTL_0, &[0, 0]),
        set(r::RB3D_DEPTHMASKOFFSET, &[0]),
    ]
    .concat()
}

/// Four corners or more, with colors, normals or textures, in one of the ways to draw:
/// the registers, then the command
fn picture(random: &mut Random) -> [Vec<u32>; 2] {
    let mut words = vec![];
    let units = random.next() % 3;
    let format = random.next() % 4;
    // Position with four numbers, and a color with four or a normal
    let has_light = random.next().is_multiple_of(3);
    let kind = if has_light { 0x1843 } else { 0x1803 };
    let combine: [u32; 4] = match units {
        0 => [4 << 10, 0x11000, 4 << 10, 0x11000],
        _ => [0x144, 0x11000, 0x144, 0x11000],
    };
    words.extend(set(r::PP_CNTL, &[0x0080_1000 | ((1 << units) - 1) << 4]));
    let tests = (random.next() % 4) << 7;
    words.extend(set(
        r::RB3D_CNTL,
        &[6 << 10 | tests | u32::from(random.next().is_multiple_of(2))],
    ));
    words.extend(set(
        r::SE_VTX_FMT_0,
        &[kind, ((1 << (3 * units)) - 1) & 0x24],
    ));
    words.extend(set(r::PP_TXCBLEND, &combine));
    let lights = if has_light { 0x2169 } else { 0 };
    let on = random.next() & 0x000d_000d;
    words.extend(set(r::SE_TCL_LIGHT_MODEL_CTL_0, &[lights, 0, on]));
    words.extend(set(
        r::SE_TCL_UCP_VERT_BLEND_CTL,
        &[random.next() & 0xfc & random.next()],
    ));
    for unit in 0..units {
        // With and without a size of its own: levels and a border
        let texel = [0, 1, 3, 4, 5, 6, 7, 22][random.next() as usize % 8];
        let texel = texel | [0xc0, 0x40, 0x6640][random.next() as usize % 3];
        let filter = [0x1100_0000, random.next()][random.next() as usize % 2];
        let at = |first: u32| first + unit * r::TEXTURE_STEP;
        words.extend(set(at(r::PP_TXFILTER), &[filter, texel, 0xff43_0400]));
        let size = (SIZE - 1) | (SIZE - 1) << 16;
        words.extend(set(at(r::PP_TXSIZE), &[size, SIZE * 4 - 32]));
        let place = PLACES[random.next() as usize % 6] | (random.next() % 4) << 2;
        words.extend(set(r::PP_TXOFFSET + unit * r::OFFSET_STEP, &[place]));
    }
    let vertices = 3 + random.next() % 10;
    let mut data = vec![];
    for _ in 0..vertices {
        let mut any = |most: f32| (random.next() % 1000) as f32 / 1000.0 * most;
        data.extend(floats([any(64.0), any(64.0), any(1.0), 1.0]));
        if has_light {
            data.extend(floats([any(2.0) - 1.0, any(2.0) - 1.0, any(1.0)]));
        }
        data.extend(floats([any(1.0), any(1.0), any(1.0), any(1.0)]));
        for _ in 0..units {
            data.extend(floats([any(64.0), any(64.0), 0.0, 1.0]));
        }
        if random.next().is_multiple_of(40) {
            let at = random.next() as usize % data.len();
            data[at] = some_float(random);
        }
    }
    let topology = [4, 5, 6, 13, 13, 4, 1 + random.next() % 15][random.next() as usize % 7];
    let control = |walk: u32| vertices << 16 | 0x300 | walk << 4 | topology;
    // Whole vertices in one array
    let size = data.len() as u32 / vertices;
    let place = [AGP + 0x1000, 0x4_4000, AGP + 0x2000][random.next() as usize % 3];
    let arrays = [1 | 0x8000, size | size << 8, place];
    words.extend(set(r::SE_VTX_NUM_ARRAYS, &arrays));
    let draw = match format {
        0 => operation(0x34, &[control(2)]),
        1 => {
            let count = vertices.div_ceil(2) as usize;
            let indices = (0..count).map(|_| random.next() & 0xf_000f);
            let body: Vec<_> = std::iter::once(control(1)).chain(indices).collect();
            operation(0x36, &body)
        }
        _ => operation(0x35, &[vec![control(3)], data].concat()),
    };
    [words, draw]
}

/// Constants for lights, matrices and planes
fn some_constants(random: &mut Random) -> Vec<u32> {
    let (index, data) = match random.next() % 4 {
        0 => (r::SE_TCL_SCALAR_INDX, r::SE_TCL_SCALAR_DATA),
        _ => (r::SE_TCL_VECTOR_INDX, r::SE_TCL_VECTOR_DATA),
    };
    let values: Vec<_> = (0..4).map(|_| some_float(random)).collect();
    let first = 1 << 16 | (random.next() % 0x200);
    [set(index, &[first]), feed(data, &values)].concat()
}

const KNOWN: [u32; 40] = [
    r::PP_MISC,
    r::RB3D_DEPTHOFFSET,
    r::RB3D_DEPTHPITCH,
    r::RB3D_ZSTENCILCNTL,
    r::RB3D_DEPTHCLEARVALUE,
    r::PP_CNTL,
    r::RB3D_CNTL,
    r::RB3D_COLOROFFSET,
    r::RE_WIDTH_HEIGHT,
    r::RB3D_COLORPITCH,
    r::SE_CNTL,
    r::RE_CNTL,
    r::RE_SCISSOR_TL_0,
    r::RE_SCISSOR_BR_0,
    r::RB3D_STENCILREFMASK,
    r::RB3D_ROPCNTL,
    r::RB3D_PLANEMASK,
    r::SE_VPORT_XSCALE,
    r::SE_ZBIAS_FACTOR,
    r::SE_ZBIAS_CONSTANT,
    r::SE_VAP_CNTL,
    r::SE_VTX_FMT_0,
    r::SE_VTX_FMT_1,
    r::SE_VTE_CNTL,
    r::SE_VTX_NUM_ARRAYS,
    r::SE_VTX_AOS_ATTR01,
    r::SE_VAP_CNTL_STATUS,
    r::SE_TCL_MATRIX_SEL_0,
    r::SE_TCL_MATRIX_SEL_1,
    r::SE_TCL_MATRIX_SEL_2,
    r::SE_TCL_OUTPUT_VTX_COMP_SEL,
    r::SE_TCL_LIGHT_MODEL_CTL_0,
    r::SE_TCL_LIGHT_MODEL_CTL_1,
    r::SE_TCL_PER_LIGHT_CTL_0,
    r::SE_TCL_UCP_VERT_BLEND_CTL,
    r::RE_TOP_LEFT,
    r::RE_AUX_SCISSOR_CNTL,
    r::RB3D_BLENDCOLOR,
    r::RB3D_ABLENDCNTL,
    r::RB3D_CBLENDCNTL,
];

fn some_register(random: &mut Random) -> u32 {
    let (first, count) = match random.next() % 5 {
        0 => (0x2c00, 0x60),
        1 => (0x2f00, 0x18),
        2 => (0x1c14, 0x6a),
        _ => return KNOWN[random.next() as usize % KNOWN.len()],
    };
    first + random.next() % count * 4
}

/// Fills or copies with the 2D part, often from or to a picture of the 3D part
fn some_copy(random: &mut Random) -> Vec<u32> {
    let mut any = |most: u32| random.next() % most;
    let picture = |any: &mut dyn FnMut(u32) -> u32| {
        let place = PLACES[any(6) as usize];
        place >> 10 | (SIZE * 4 / 64) << 22 | any(4) << 30
    };
    let is_fill = any(2) == 0;
    let (from, to) = (picture(&mut any), picture(&mut any));
    [
        set(d::DEFAULT_SC_BOTTOM_RIGHT, &[0x1fff_1fff]),
        set(
            d::DP_GUI_MASTER_CNTL,
            &[if is_fill { 0x50f0_36d3 } else { 0x52cc_36f3 }],
        ),
        set(d::SRC_PITCH_OFFSET, &[from]),
        set(d::DST_PITCH_OFFSET, &[to]),
        set(d::DP_BRUSH_FRGD_CLR, &[any(!0)]),
        set(d::SRC_Y_X, &[any(64) << 16 | any(64)]),
        set(d::DST_Y_X, &[any(64) << 16 | any(64)]),
        set(d::DST_HEIGHT_WIDTH, &[(1 + any(64)) << 16 | (1 + any(64))]),
    ]
    .concat()
}

impl Guest {
    fn read(&mut self, address: u32) -> u32 {
        let mut bytes = [0; 4];
        let now = self.now;
        self.radeon
            .read_registers(address, &mut bytes, now, &mut self.machine);
        u32::from_le_bytes(bytes)
    }

    /// A picture that has much at once: a right one, or one with a wrong number
    fn draw_much(&mut self, random: &mut Random) {
        let mut picture = Picture::new(random);
        let is_wrong = random.next().is_multiple_of(2);
        if is_wrong {
            picture.spoil(random);
        }
        self.push(&picture.registers);
        // After the clears, which can be at the same place
        for (address, words) in &picture.memory {
            let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
            if address & AGP != 0 {
                self.machine.write(Bus::Agp, *address, &bytes);
            } else {
                self.radeon
                    .write_memory(*address, &bytes, &mut self.machine);
            }
        }
        // Only one can count.
        let is_counted = picture.after.is_empty() && random.next().is_multiple_of(4);
        if is_counted {
            self.machine.renderer.count_pixels();
        }
        let before = self.machine.drawn;
        self.machine.last_refusal = None;
        self.push(&picture.draw);
        let is_drawn = self.machine.drawn > before;
        if !is_drawn && !is_wrong && !self.is_damaged {
            let reason = self.machine.last_refusal.as_deref();
            println!(
                "right, but not drawn: {}",
                reason.unwrap_or("no draw at all")
            );
        }
        let mut news = Tally {
            wanted: 1,
            drawn: is_drawn.into(),
            ..Tally::default()
        };
        if is_counted {
            let count = self.machine.renderer.counted().unwrap();
            news.counted = is_drawn.into();
            news.visible = (is_drawn && count != Some(0)).into();
        }
        self.push(&picture.after);
        let kind = match (is_wrong, self.is_damaged) {
            (true, _) => 1,
            (false, false) => 0,
            (false, true) => 2,
        };
        for part in picture.parts.iter().chain(&["all"]) {
            self.parts.entry(part).or_default()[kind] += news;
        }
        // The simple ones begin with their own registers.
        let commands = setup(random);
        self.push(&commands);
    }

    fn step(&mut self, random: &mut Random, shot: &mut Shot, pixels: &mut Vec<u32>) {
        // Each needs programs of its own, which takes most of the time.
        if random.next().is_multiple_of(6) {
            self.draw_much(random);
        } else {
            self.draw_simply(random);
        }
        self.do_more(random, shot, pixels);
    }

    fn draw_simply(&mut self, random: &mut Random) {
        if random.next().is_multiple_of(4) {
            let commands = setup(random);
            self.push(&commands);
        }
        let [first, draw] = picture(random);
        self.push(&first);
        let mut before = vec![];
        for _ in 0..random.next() % 4 {
            if random.next().is_multiple_of(4) {
                let constants = some_constants(random);
                self.push(&constants);
            } else {
                let address = some_register(random);
                let old = self.read(address);
                let value = other(random, old);
                before.push((address, old));
                self.push(&set(address, &[value]));
            }
        }
        for _ in 0..1 + random.next() % 2 {
            self.push(&draw);
        }
        // Few of them stay wrong, or soon nothing would be drawn any more.
        for (address, old) in before.into_iter().rev() {
            if !random.next().is_multiple_of(50) {
                self.push(&set(address, &[old]));
            }
        }
    }

    /// Something else that uses the same memory
    fn do_more(&mut self, random: &mut Random, shot: &mut Shot, pixels: &mut Vec<u32>) {
        let place = random.next() % (CARD_BYTES - 64);
        let place = [place, PLACES[random.next() as usize % 6] + place % 0x4000];
        let place = place[random.next() as usize % 2];
        match random.next() % 12 {
            0 | 1 => {
                let bytes = [random.next() as u8; 40];
                self.radeon.write_memory(place, &bytes, &mut self.machine);
            }
            2 => {
                let mut bytes = [0; 40];
                self.radeon
                    .read_memory(place, &mut bytes, &mut self.machine);
            }
            3 | 4 => {
                let commands = some_copy(random);
                self.push(&commands);
            }
            5 => {
                self.radeon.take(0, shot, &mut self.machine);
                self.shown += u32::from(shot.finish(pixels));
            }
            6 => {
                let words: Vec<_> = (0..64).map(|_| some_float(random)).collect();
                let bytes: Vec<_> = words.iter().flat_map(|word| word.to_le_bytes()).collect();
                let at = 0x1000 + random.next() % 32 * 256;
                self.machine.write(Bus::Agp, AGP + at, &bytes);
            }
            7 => self.push(&operation(0x32, &[0, random.next() % 64, 0])),
            8 if random.next().is_multiple_of(4) => self.move_on(random),
            9 => {
                self.now += 20_000_000;
                self.radeon.update(self.now, &mut self.machine);
            }
            10 => {
                let commands = some_flip(random);
                self.push(&commands);
                self.radeon.take(0, shot, &mut self.machine);
                self.shown += u32::from(shot.finish(pixels));
            }
            _ => {}
        }
        // Commands take their time.
        for _ in 0..100 {
            let Some(deadline) = self.radeon.deadline() else {
                break;
            };
            self.now = self.now.max(deadline);
            self.radeon.update(self.now, &mut self.machine);
        }
        self.radeon.take_view_change();
    }
}

/// Shows another picture at the next vertical blank, or at once.
fn some_flip(random: &mut Random) -> Vec<u32> {
    let mut any = |most: u32| random.next() % most;
    let (lines, waits) = (any(40) | (any(40) + 10) << 16, (any(2) * 8) | any(2));
    let place = [PLACES[any(6) as usize], any(!0) & !7][any(5) as usize / 4];
    [
        set(
            d::CRTC_PITCH,
            &[[SIZE / 8, any(24), any(0x400)][any(3) as usize]],
        ),
        // Tiles, and flips that wait for a line or do not
        set(d::CRTC_OFFSET_CNTL, &[any(1 << 17) & 0x1_a200 | any(8)]),
        set(d::CRTC_TILE_X0_Y0, &[any(64) << 16 | any(64)]),
        set(d::CRTC_OFFSET, &[place]),
        set(d::CRTC_GUI_TRIG_VLINE, &[lines | any(2) << 15]),
        set(d::WAIT_UNTIL, &[waits]),
    ]
    .concat()
}

impl Guest {
    /// A monitor with [`SIZE`] by [`SIZE`] pixels of 32 bits, at 65 MHz
    fn turn_on(&mut self) {
        const ON: u32 = 1 << 25 | 1 << 24;
        const PIXELS: u32 = 6 << 8;
        self.write(d::CRTC_EXT_CNTL, 0);
        self.write(d::CRTC_H_TOTAL_DISP, (128 / 8 - 1) | (SIZE / 8 - 1) << 16);
        self.write(d::CRTC_V_TOTAL_DISP, 79 | (SIZE - 1) << 16);
        self.write(d::CRTC_PITCH, SIZE / 8);
        for (number, value) in [
            (clock::VCLK_ECP_CNTL, 0),
            (clock::PPLL_REF_DIV, 27 << 18 | 1 << 15),
            (clock::PPLL_DIV_0 + 3, 260 | 2 << 16),
            (clock::VCLK_ECP_CNTL, 3),
        ] {
            // The third divider, and permission to write
            self.write(d::CLOCK_CNTL_INDEX, 3 << 8 | 1 << 7 | number);
            self.write(d::CLOCK_CNTL_DATA, value);
        }
        self.write(d::CRTC_GEN_CNTL, PIXELS | ON);
        assert!(self.radeon.size(0).is_some(), "the monitor is off");
    }

    /// Goes on from a saved state, in which somebody may have changed some numbers.
    fn move_on(&mut self, random: &mut Random) {
        let renderer = &mut self.machine.renderer;
        let card = self.radeon.memory();
        renderer.settle(0..CARD_BYTES, false, card).unwrap();
        let mut state = vblub_state::save(&self.radeon);
        let end = state.len() - 4;
        let right = state.clone();
        for _ in 0..random.next() % 4 {
            let bytes = [1, 4, 8][random.next() as usize % 3];
            let at = 8 + random.next() as usize % (end - 8 - bytes);
            let value = [0, 1, u64::MAX, 0x7fff_ffff][random.next() as usize % 4];
            state[at..at + bytes].copy_from_slice(&value.to_le_bytes()[..bytes]);
        }
        let sum = vblub_state::crc32(&state[..end]);
        state[end..].copy_from_slice(&sum.to_le_bytes());
        // A card that is restored in part must not go on.
        let mut other = radeon();
        if vblub_state::restore(&mut other, &state).is_ok() {
            let mut bytes = vec![0; CARD_BYTES as usize];
            card.load(0, &mut bytes);
            other.memory().store(0, &bytes);
            self.radeon = other;
            self.is_damaged |= state != right;
            self.restored += 1;
        } else {
            self.radeon.memory().release();
        }
        self.machine.renderer.forget();
    }
}

/// `VBLUB_ATTACK` has the first seed and how many rounds there are, for longer runs.
#[test]
fn any_numbers_of_a_radeon_9000_are_harmless() {
    if !device::is_alone_with_lavapipe("any_numbers_of_a_radeon_9000_are_harmless", true) {
        return;
    }
    let wanted = std::env::var("VBLUB_ATTACK").unwrap_or("1 4".to_owned());
    let (first, rounds) = wanted.split_once(' ').unwrap();
    let (first, rounds): (u32, u32) = (first.parse().unwrap(), rounds.parse().unwrap());
    let mut drawn = 0;
    let mut parts = BTreeMap::<_, [Tally; 3]>::new();
    for seed in first..first + rounds {
        let mut guest = Guest::new();
        let mut random = Random(seed.wrapping_mul(0x9e37_79b9) | 1);
        let (mut shot, mut pixels) = (Shot::default(), vec![]);
        let commands = setup(&mut random);
        guest.push(&commands);
        for _ in 0..300 {
            guest.step(&mut random, &mut shot, &mut pixels);
        }
        let Guest {
            radeon,
            machine,
            restored,
            shown,
            parts: news,
            ..
        } = &mut guest;
        let memory = radeon.memory();
        machine
            .renderer
            .settle(0..CARD_BYTES, false, memory)
            .unwrap();
        let mut bytes = vec![0; CARD_BYTES as usize];
        memory.load(0, &mut bytes);
        let sum = vblub_state::crc32(&bytes);
        println!(
            "seed {seed}: {} draws, {restored} times restored, {shown} times shown, longest {:?}, sum {sum:08x}, {:?}",
            machine.drawn, machine.longest, machine.refused
        );
        drawn += machine.drawn;
        for (part, news) in news {
            let all = parts.entry(*part).or_default();
            (0..3).for_each(|n| all[n] += news[n]);
        }
    }
    println!("drawn, and with visible pixels among those that were counted:");
    for (part, [right, wrong, damaged]) in &parts {
        let of = |tally: &Tally| {
            let Tally {
                wanted,
                drawn,
                counted,
                visible,
            } = tally;
            format!("{drawn} of {wanted}, visible {visible} of {counted}")
        };
        println!(
            "{part}: right {}; wrong {}; right on a damaged card {}",
            of(right),
            of(wrong),
            of(damaged)
        );
    }
    // Most of the attack must get through.
    assert!(drawn > 100 * rounds, "{drawn}");
    let [all, _, _] = parts["all"];
    assert!(all.visible * 2 >= all.counted, "nobody sees them");
    for (part, [right, wrong, _]) in &parts {
        assert_eq!(right.drawn, right.wanted, "{part}");
        assert!(wrong.drawn * 2 >= wrong.wanted, "{part}");
    }
}
