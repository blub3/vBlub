//! The 2D engine: fills, copies, lines and pictures from the processor.
//!
//! Registers: `radeon_reg.h` of the X driver, and how that driver uses them.
//! Meaning of the fields and all packets: R5xx guide, 6.2.2. Many registers are
//! only other ways to write the same; [`Parts::write_2d`] sorts them into one
//! set, from which each operation starts.

use std::collections::VecDeque;
use std::ops::Range;

use vblub_state::{Reader, State, StateError, Writer};

use super::{Chip, Host, Missing, Parts, PixelCopy, Pixels, registers as r};
use crate::draw::{Layout, MicroTiling, Swap};
use crate::tiling::Tiling;

mod packets;

/// More operations than one packet can ask for
const MAX_WAITING: usize = 1 << 14;
/// Bytes of the longest line, and of a word that completes it
const MAX_LINE: usize = (1 << 16) + 4;

#[derive(Debug, Default)]
pub(super) struct Engine {
    /// What packets asked for and is still to do, in this order. Later packets
    /// wait for it.
    waiting: VecDeque<Operation>,
    upload: Option<Upload>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Operation {
    Rect(Rect),
    Line { from: [i32; 2], to: [i32; 2] },
}

/// Left, top, width and height. `source` is the left top corner to copy from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Rect {
    to: [i32; 2],
    size: [u32; 2],
    source: [i32; 2],
    /// Whether the last line comes first
    upwards: bool,
}

/// A rectangle whose pixels the processor sends
#[derive(Debug)]
struct Upload {
    rect: Rect,
    /// Lines that are finished
    done: u32,
    /// What came and is not drawn yet
    bytes: VecDeque<u8>,
    /// Bits of the first byte that belong to the line before
    used: u32,
}

/// Where pixels come from or go to
#[derive(Clone, Copy, Debug)]
struct Surface {
    address: u32,
    /// Of a pixel
    bytes: u32,
    pitch: u32,
    layout: Layout,
    tiling: Tiling,
    /// Outside the card's memory
    swap: Swap,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    None,
    Memory,
    Host { bytewise: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Brush {
    Solid,
    /// 8 by 8 bits
    Mono,
    /// 32 bits along a line
    Line,
    Color,
}

/// When pixels stay as they are (R5xx guide, 6.2.2.10). The guide contradicts
/// itself about equal pixels of the source; the X driver uses them for what is
/// transparent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Keep {
    Never,
    Always,
    Equal,
    Different,
}

/// All registers of one operation
#[derive(Debug)]
struct Setup {
    to: Surface,
    from: Surface,
    /// Left, top, right, bottom. The latter two are outside.
    clip: [i32; 4],
    source_clip: [i32; 2],
    source: Source,
    /// Whether the source has a bit for each pixel
    mono: bool,
    /// Whether pixels stay as they are where such a bit is not set
    transparent: bool,
    source_colors: [u32; 2],
    brush: Brush,
    brush_transparent: bool,
    brush_colors: [u32; 2],
    brush_at: [u32; 2],
    brush_data: [u32; 64],
    /// Whether bytes start with their lowest bit
    lowest_first: bool,
    rop: u8,
    keep_source: Keep,
    keep_target: Keep,
    /// If both have to agree
    keep_both: bool,
    /// Whether nothing happens but that the two colors change places. Mac OS 9
    /// selects text and lines of a list like this, and takes it back with the very
    /// same operation.
    exchange: bool,
    compare_colors: [u32; 2],
    compare_mask: u32,
    write_mask: u32,
}

impl Setup {
    /// Whether it changes all pixels, whatever their colors
    fn is_opaque(&self) -> bool {
        self.keep_source == Keep::Never && self.keep_target == Keep::Never && !self.exchange
    }

    /// Those that a pixel has
    fn all_bits(&self) -> u32 {
        u32::MAX >> (32 - self.to.bytes * 8)
    }

    /// Whether nothing depends on the pixels that are there before
    fn is_whole(&self) -> bool {
        let all = self.all_bits();
        self.is_opaque() && self.write_mask & all == all && !uses_target(self.rop)
    }

    /// Which columns of a rectangle are visible
    fn columns(&self, rect: &Rect) -> Range<i32> {
        let mut end = (self.clip[2] - rect.to[0]).min(rect.size[0] as i32);
        if self.source == Source::Memory {
            end = end.min(self.source_clip[0] - rect.source[0]);
        }
        (self.clip[0] - rect.to[0]).max(0)..end
    }
}

/// Lines of pixels, to use their memory again
#[derive(Default)]
struct Scratch {
    bytes: Vec<u8>,
    source: Vec<u32>,
    target: Vec<u32>,
    /// Which pixels to change
    draw: Vec<bool>,
}

/// A coordinate of 14 bits with its sign
fn coordinate(value: u32) -> i32 {
    (value << 18) as i32 >> 18
}

/// An edge for clipping. Only those with a set sign are negative.
fn edge(value: u32) -> i32 {
    if value >> 15 & 1 != 0 {
        coordinate(value)
    } else {
        (value & 0x3fff) as i32
    }
}

fn halves(value: u32) -> [u32; 2] {
    [value & 0xffff, value >> 16]
}

fn coordinates(value: u32) -> [i32; 2] {
    halves(value).map(coordinate)
}

fn size(value: u32) -> [u32; 2] {
    halves(value).map(|size| size & 0x3fff)
}

fn swapped<T>([a, b]: [T; 2]) -> [T; 2] {
    [b, a]
}

/// Microsoft's code for combinations: bit `n` of it is the result, where `n`
/// has a bit each for pattern, source and destination.
fn combine(rop: u8, pattern: u32, source: u32, target: u32) -> u32 {
    match rop {
        0x00 => 0,
        0x55 => !target,
        0x5a => pattern ^ target,
        0x66 => source ^ target,
        0xaa => target,
        0xcc => source,
        0xf0 => pattern,
        0xff => u32::MAX,
        _ => (0..8).filter(|n| rop >> n & 1 != 0).fold(0, |all, n| {
            let side = |bit: u32, value: u32| if n >> bit & 1 != 0 { value } else { !value };
            all | side(2, pattern) & side(1, source) & side(0, target)
        }),
    }
}

fn uses_source(rop: u8) -> bool {
    (rop >> 2 ^ rop) & 0x33 != 0
}

fn uses_target(rop: u8) -> bool {
    (rop >> 1 ^ rop) & 0x55 != 0
}

impl Keep {
    fn new(bits: u32) -> Self {
        match bits & 7 {
            1 => Self::Always,
            4 => Self::Equal,
            5 => Self::Different,
            _ => Self::Never,
        }
    }

    fn applies(self, equal: bool) -> bool {
        match self {
            Self::Never => false,
            Self::Always => true,
            Self::Equal => equal,
            Self::Different => !equal,
        }
    }
}

impl Surface {
    /// `pitch` has bytes, and the kinds of tiles in its highest bits.
    fn new(address: u32, pitch: u32, bytes: u32, swap: Swap, chip: Chip) -> Self {
        let layout = Layout {
            macro_tiled: pitch >> 30 & 1 != 0,
            micro_tiled: if pitch >> 31 != 0 {
                chip.micro_tiles()
            } else {
                MicroTiling::Linear
            },
            swap: Swap::None,
        };
        let pitch = pitch & 0xffff;
        Self {
            address,
            bytes,
            pitch,
            layout,
            tiling: Tiling::new(layout, bytes, pitch),
            swap,
        }
    }

    fn pixels(self, at: [i32; 2]) -> Option<Pixels> {
        let [x, y] = at.map(u32::try_from);
        Some(Pixels {
            address: self.address,
            pitch: self.pitch,
            layout: self.layout,
            at: [x.ok()?, y.ok()?],
        })
    }

    /// Pieces of a line that are next to each other in memory: their addresses
    /// and numbers of bytes. Positions outside the picture lead to what is next
    /// to it, like on the card.
    fn pieces(self, at: [i32; 2], width: u32) -> impl Iterator<Item = (u32, usize)> {
        let [x, y] = at.map(|value| value as u32);
        let mut done = 0;
        std::iter::from_fn(move || {
            let x = x.wrapping_add(done);
            let left = width - done;
            let count = if self.tiling.is_linear() {
                left
            } else {
                left.min(self.tiling.run(x))
            };
            done += count;
            let address = self.address.wrapping_add(self.tiling.offset(x, y));
            (count > 0).then_some((address, (count * self.bytes) as usize))
        })
    }
}

fn pixels_from(bytes: &[u8], size: u32, to: &mut Vec<u32>) {
    to.clear();
    to.extend(bytes.chunks_exact(size as usize).map(|bytes| {
        let lanes = bytes.iter().rev();
        lanes.fold(0, |all, byte| all << 8 | u32::from(*byte))
    }));
}

fn bytes_from(pixels: &[u32], size: u32, to: &mut Vec<u8>) {
    to.clear();
    for pixel in pixels {
        to.extend_from_slice(&pixel.to_le_bytes()[..size as usize]);
    }
}

impl Setup {
    /// The color of the brush at a place, if there is one
    fn brush(&self, x: i32, y: i32) -> Option<u32> {
        let [x, y] = [x, y].map(|value| value as u32);
        let across = x.wrapping_add(self.brush_at[0]);
        let bit = match self.brush {
            Brush::Solid => return Some(self.brush_colors[1]),
            Brush::Color => {
                let down = y.wrapping_add(self.brush_at[1]) & 7;
                let at = (down * 8 + (across & 7)) * self.to.bytes;
                let word = self.brush_data[at as usize / 4];
                return Some(word >> (at % 4 * 8));
            }
            Brush::Mono => (y.wrapping_add(self.brush_at[1]) & 7) * 8 + (across & 7),
            Brush::Line => across & 31,
        };
        // The lowest bit is the left pixel, whatever `lowest_first` says of the
        // source: ATI's driver for Mac OS 9 mirrors each byte of a pattern and
        // asks for the highest bit first. Guess: lines do the same.
        let word = self.brush_data[bit as usize / 32];
        let set = word >> (bit & 31) & 1 != 0;
        (set || !self.brush_transparent).then_some(self.brush_colors[usize::from(set)])
    }

    /// The `n`th pixel of a byte
    fn bit(&self, byte: u32, n: u32) -> bool {
        let n = n & 7;
        byte >> (if self.lowest_first { n } else { 7 - n }) & 1 != 0
    }
}

impl Parts {
    /// Takes over what registers of the 2D engine mean. They already have their
    /// values.
    pub fn write_2d(&mut self, address: u32, value: u32, host: &mut dyn Host) {
        let xy = halves(value);
        match address {
            r::SRC_PITCH_OFFSET => self.set_surface(r::SRC_OFFSET, r::SRC_PITCH, value),
            r::DST_PITCH_OFFSET | r::DST_PITCH_OFFSET_C => {
                self.set_surface(r::DST_OFFSET, r::DST_PITCH, value);
            }
            r::SRC_TILES => self.bank.write(r::SRC_PITCH, value << 30, 3 << 30),
            r::DST_TILES => self.bank.write(r::DST_PITCH, value << 30, 3 << 30),
            r::SRC_Y_X => self.set_pair([r::SRC_X, r::SRC_Y], xy),
            r::SRC_X_Y => self.set_pair([r::SRC_Y, r::SRC_X], xy),
            r::DST_Y_X => self.set_pair([r::DST_X, r::DST_Y], xy),
            r::DST_X_Y => self.set_pair([r::DST_Y, r::DST_X], xy),
            r::DST_HEIGHT_Y => self.set_pair([r::DST_Y, r::DST_HEIGHT], xy),
            r::DST_WIDTH => self.start_rect(host),
            r::DST_HEIGHT_WIDTH | r::DST_HEIGHT_WIDTH_BW => {
                self.set_pair([r::DST_WIDTH, r::DST_HEIGHT], xy);
                self.start_rect(host);
            }
            r::DST_WIDTH_HEIGHT => {
                self.set_pair([r::DST_HEIGHT, r::DST_WIDTH], xy);
                self.start_rect(host);
            }
            r::DST_HEIGHT_WIDTH_8 => {
                let size = [value >> 16 & 0xff, value >> 24];
                self.set_pair([r::DST_WIDTH, r::DST_HEIGHT], size);
                self.start_rect(host);
            }
            r::DST_WIDTH_X | r::DST_WIDTH_X_INCY => {
                self.set_pair([r::DST_X, r::DST_WIDTH], xy);
                self.start_rect(host);
            }
            r::DST_LINE_END => {
                let [from, to] = [r::DST_LINE_START, r::DST_LINE_END];
                let [from, to] = [from, to].map(|register| coordinates(self.bank.get(register)));
                self.draw_line(from, to, host);
            }
            r::DP_GUI_MASTER_CNTL => self.set_control(value),
            r::DP_GUI_MASTER_CNTL_C => {
                self.bank.set(r::DP_GUI_MASTER_CNTL, value);
                self.set_control(value);
            }
            // Guess: these have the fields of the Rage 128.
            r::DP_DATATYPE => {
                let fields = (value & 0xf) << 8 | (value >> 8 & 0xf) << 4 | (value >> 16 & 3) << 12;
                self.change_control(0x3ff0, fields);
            }
            r::DP_MIX => {
                self.change_control(0x07ff_0000, value & 0x00ff_0000 | (value >> 8 & 7) << 24);
            }
            r::DP_CNTL_XDIR_YDIR_YMAJOR => {
                let forward = value >> 31 | (value >> 15 & 1) << 1;
                self.bank.write(r::DP_CNTL, forward, 3);
            }
            r::SC_TOP_LEFT | r::SC_TOP_LEFT_C => self.set_pair([r::SC_LEFT, r::SC_TOP], xy),
            r::SC_BOTTOM_RIGHT | r::SC_BOTTOM_RIGHT_C => {
                self.set_pair([r::SC_RIGHT, r::SC_BOTTOM], xy);
            }
            r::SRC_SC_BOTTOM_RIGHT => {
                self.set_pair([r::SRC_SC_RIGHT, r::SRC_SC_BOTTOM], xy);
            }
            r::HOST_DATA0..=r::HOST_DATA_LAST => {
                self.take_host_data(value, host);
                if address == r::HOST_DATA_LAST {
                    self.engine.upload = None;
                }
            }
            _ => {}
        }
    }

    fn set_pair(&mut self, registers: [u32; 2], values: [u32; 2]) {
        for (register, value) in registers.into_iter().zip(values) {
            self.bank.write(register, value, u32::MAX);
        }
    }

    /// Splits the usual form: units of 1 KB, units of 64 bytes, kinds of tiles.
    /// Guess: the separate register for the pitch has the kinds in the same
    /// place.
    fn set_surface(&mut self, offset: u32, pitch: u32, value: u32) {
        self.bank.set(offset, value << 10);
        let tiles = value & 0xc000_0000;
        self.bank.set(pitch, tiles | (value >> 22 & 0xff) << 6);
    }

    /// Defaults apply to all that the driver does not announce here.
    fn set_control(&mut self, value: u32) {
        let without = |bit: u32| value >> bit & 1 == 0;
        let default = self.bank.get(r::DEFAULT_OFFSET);
        let corner = halves(self.bank.get(r::DEFAULT_SC_BOTTOM_RIGHT));
        if without(0) {
            self.set_surface(r::SRC_OFFSET, r::SRC_PITCH, default);
        }
        if without(1) {
            self.set_surface(r::DST_OFFSET, r::DST_PITCH, default);
        }
        if without(2) {
            self.set_pair([r::SRC_SC_RIGHT, r::SRC_SC_BOTTOM], corner);
        }
        if without(3) {
            self.set_pair([r::SC_LEFT, r::SC_TOP], [0; 2]);
            self.set_pair([r::SC_RIGHT, r::SC_BOTTOM], corner);
        }
        if !without(28) {
            self.bank.set(r::CLR_CMP_CNTL, 0);
        }
        // The mask for comparing colors stays: ATI's driver for Mac OS 9 sets it before
        // a copy with this bit.
        if !without(30) {
            self.bank.set(r::DP_WRITE_MASK, u32::MAX);
        }
    }

    fn change_control(&mut self, mask: u32, value: u32) {
        self.bank.write(r::DP_GUI_MASTER_CNTL, value, mask);
    }

    /// Bytes of a pixel, if we know such pixels
    fn pixel_bytes(&self) -> Option<u32> {
        match self.bank.get(r::DP_GUI_MASTER_CNTL) >> 8 & 0xf {
            2 | 7..=9 => Some(1),
            3 | 4 | 11 | 12 | 15 => Some(2),
            6 | 14 => Some(4),
            _ => None,
        }
    }

    /// Bits of a pixel from the processor
    fn source_depth(&self) -> u32 {
        if self.bank.get(r::DP_GUI_MASTER_CNTL) >> 12 & 3 < 2 {
            1
        } else {
            self.pixel_bytes().unwrap_or(4) * 8
        }
    }

    fn setup_2d(&mut self, host: &mut dyn Host) -> Setup {
        let bank = &self.bank;
        let control = bank.get(r::DP_GUI_MASTER_CNTL);
        let bytes = self.pixel_bytes();
        let mut missing = bytes.is_none().then_some(Missing::PixelsIn2d);
        let bytes = bytes.unwrap_or(4);
        let surface = |offset, pitch, swap| {
            let swap = Swap::from_bits(bank.get(swap));
            Surface::new(bank.get(offset), bank.get(pitch), bytes, swap, bank.chip())
        };
        let edges = |registers: [u32; 2]| registers.map(|register| edge(bank.get(register)));
        let [left, top] = edges([r::SC_LEFT, r::SC_TOP]);
        let [right, bottom] = edges([r::SC_RIGHT, r::SC_BOTTOM]);

        let rop = (control >> 16) as u8;
        let compare = bank.get(r::CLR_CMP_CNTL);
        let from = compare >> 24 & 3;
        let [mut keep_source, mut keep_target] = [compare, compare >> 8].map(Keep::new);
        // ATI's driver for Mac OS 9 shows what this does. Which part of it means what
        // is not known, so nothing else is taken for it.
        let exchange = !uses_source(rop) && compare & 0x0300_0707 == 0x0300_0505;
        if exchange {
            [keep_source, keep_target] = [Keep::Never; 2];
        } else if from == 0 {
            keep_source = Keep::Never;
        } else if from == 1 {
            keep_target = Keep::Never;
        }
        if from != 0 && compare & 7 == 7 {
            missing = Some(Missing::ColorFlip);
        }
        let source = match control >> 24 & 7 {
            _ if !uses_source(rop) && keep_source == Keep::Never => Source::None,
            3 => Source::Host { bytewise: false },
            4 => Source::Host { bytewise: true },
            _ => Source::Memory,
        };
        let (brush, brush_transparent) = match control >> 4 & 0xf {
            0 => (Brush::Mono, false),
            1 => (Brush::Mono, true),
            6 => (Brush::Line, false),
            7 => (Brush::Line, true),
            10 => (Brush::Color, false),
            _ => (Brush::Solid, false),
        };
        let origin = bank.get(r::BRUSH_Y_X);
        let setup = Setup {
            to: surface(r::DST_OFFSET, r::DST_PITCH, r::DST_SWAP),
            from: surface(r::SRC_OFFSET, r::SRC_PITCH, r::SRC_SWAP),
            clip: [left, top, right, bottom],
            source_clip: edges([r::SRC_SC_RIGHT, r::SRC_SC_BOTTOM]),
            source,
            mono: control >> 12 & 3 < 2,
            transparent: control >> 12 & 3 == 1,
            source_colors: [r::DP_SRC_BKGD_CLR, r::DP_SRC_FRGD_CLR].map(|at| bank.get(at)),
            brush,
            brush_transparent,
            brush_colors: [r::DP_BRUSH_BKGD_CLR, r::DP_BRUSH_FRGD_CLR].map(|at| bank.get(at)),
            brush_at: [origin & 0x1f, origin >> 8 & 0x1f],
            brush_data: std::array::from_fn(|n| bank.get(r::BRUSH_DATA0 + n as u32 * 4)),
            lowest_first: control >> 14 & 1 != 0,
            rop,
            keep_source,
            keep_target,
            keep_both: from == 2,
            exchange,
            compare_colors: [r::CLR_CMP_CLR_SRC, r::CLR_CMP_CLR_DST].map(|at| bank.get(at)),
            compare_mask: bank.get(r::CLR_CMP_MASK),
            write_mask: bank.get(r::DP_WRITE_MASK),
        };
        if let Some(missing) = missing {
            self.miss(missing, host);
        }
        setup
    }

    /// Starts what the registers describe.
    fn start_rect(&mut self, host: &mut dyn Host) {
        let setup = self.setup_2d(host);
        let get = |register| self.bank.get(register);
        // Data from the host always comes forward: ATI's OpenGL for Mac OS 9 uploads
        // textures without a word about it, also right after a copy that ran backwards.
        let is_upload = matches!(setup.source, Source::Host { .. });
        let forward = [0, 1].map(|bit| is_upload || get(r::DP_CNTL) >> bit & 1 != 0);
        let size = [r::DST_WIDTH, r::DST_HEIGHT].map(get);
        // Backwards, it starts with the right or lower corner.
        let corner = |registers: [u32; 2]| {
            [0, 1].map(|n| {
                let at = coordinate(get(registers[n]));
                if forward[n] {
                    at
                } else {
                    at + 1 - size[n] as i32
                }
            })
        };
        let rect = Rect {
            to: corner([r::DST_X, r::DST_Y]),
            size,
            source: corner([r::SRC_X, r::SRC_Y]),
            upwards: !forward[1],
        };
        // The M56 register reference says this of `DST_HEIGHT_WIDTH_8`. Guess: it
        // is the same for the others.
        let height = if forward[1] {
            size[1]
        } else {
            size[1].wrapping_neg()
        };
        let next = get(r::DST_Y).wrapping_add(height);
        self.bank.write(r::DST_Y, next, u32::MAX);
        self.draw_rect(&setup, rect, host);
    }

    fn draw_rect(&mut self, setup: &Setup, rect: Rect, host: &mut dyn Host) {
        self.engine.upload = None;
        if let Source::Host { .. } = setup.source {
            if !rect.size.contains(&0) {
                self.engine.upload = Some(Upload {
                    rect,
                    done: 0,
                    bytes: VecDeque::new(),
                    used: 0,
                });
            }
            return;
        }
        if setup.columns(&rect).is_empty() {
            return;
        }
        // Only what is visible, as the rest may be a lot
        let mut height = rect.size[1] as i32;
        if setup.source == Source::Memory {
            height = height.min(setup.source_clip[1] - rect.source[1]).max(0);
        }
        let first = (setup.clip[1] - rect.to[1]).clamp(0, height);
        let end = (setup.clip[3] - rect.to[1]).clamp(first, height);
        if self.offer_copy(setup, &rect, first..end, host) {
            return;
        }
        let mut scratch = Scratch::default();
        for n in first..end {
            let is_last = n + 1 == end;
            let n = if rect.upwards { first + end - 1 - n } else { n };
            self.draw_row(setup, &rect, n as u32, (&[], 0), &mut scratch, host);
            // A rectangle can be larger than all of the card's memory. The rest comes
            // before all commands after it, like the rest of a packet.
            if self.ring.is_tired() && !is_last && self.engine.waiting.len() < MAX_WAITING {
                let rest = Operation::Rect(rect.after_row(n));
                self.engine.waiting.push_front(rest);
                return;
            }
        }
    }

    /// Lets the host do these lines, if they are nothing but a copy. Returns
    /// whether it did.
    fn offer_copy(
        &mut self,
        setup: &Setup,
        rect: &Rect,
        lines: Range<i32>,
        host: &mut dyn Host,
    ) -> bool {
        let is_copy = setup.source == Source::Memory && !setup.mono && setup.rop == 0xcc;
        // A recording wants the pixels.
        if !(is_copy && setup.is_whole() && setup.to.bytes == 4) || self.memory.watches_copies() {
            return false;
        }
        let columns = setup.columns(rect);
        let end = lines.end.min(setup.source_clip[1] - rect.source[1]);
        if columns.is_empty() || lines.start >= end {
            return false;
        }
        let start = [columns.start, lines.start];
        let [from, to] = [rect.source, rect.to].map(|at| [at[0] + start[0], at[1] + start[1]]);
        // In the wrong order, a line is read after it was written.
        let distance = to[1] - from[1];
        let repeats = distance != 0 && rect.upwards != (distance > 0);
        let is_near = distance.abs() < end - lines.start;
        if setup.from.address == setup.to.address && repeats && is_near {
            return false;
        }
        let (Some(from), Some(to)) = (setup.from.pixels(from), setup.to.pixels(to)) else {
            return false;
        };
        let size = [columns.len() as u32, (end - lines.start) as u32];
        if !host.copy(&PixelCopy { from, to, size }, &self.memory) {
            return false;
        }
        for _ in 0..size[1] {
            self.ring.spend(size[0] / 4 + 1);
        }
        true
    }

    /// Draws line `n` of a rectangle. `data` is the line's source if it comes
    /// from the processor, starting with its first bit in the first byte.
    fn draw_row(
        &mut self,
        setup: &Setup,
        rect: &Rect,
        n: u32,
        (data, used): (&[u8], u32),
        scratch: &mut Scratch,
        host: &mut dyn Host,
    ) {
        let y = rect.to[1] + n as i32;
        let source_y = rect.source[1] + n as i32;
        if !(setup.clip[1]..setup.clip[3]).contains(&y) {
            return;
        }
        if setup.source == Source::Memory && source_y >= setup.source_clip[1] {
            return;
        }
        let Range { start: first, end } = setup.columns(rect);
        if first >= end {
            return;
        }
        let count = (end - first) as u32;
        self.ring.spend(count / 4 + 1);

        let to = [rect.to[0] + first, y];
        let from = [rect.source[0] + first, source_y];
        let size = setup.to.bytes;
        let Scratch {
            bytes,
            source,
            target,
            draw,
        } = scratch;

        let opaque = setup.is_opaque();
        let all = setup.all_bits();
        let whole = setup.is_whole();
        draw.clear();
        draw.resize(count as usize, true);

        // Colors of the source
        match setup.source {
            Source::None => {}
            Source::Memory if setup.mono => {
                // Guess: a line of bits starts at the pitch, as with colors.
                let pitch = self.bank.get(r::SRC_PITCH) & 0xffff;
                let line = (from[1] as u32).wrapping_mul(pitch);
                let start = setup.from.address.wrapping_add(line);
                let start = start.wrapping_add((from[0] >> 3) as u32);
                let skip = (from[0] & 7) as u32;
                bytes.resize((skip + count).div_ceil(8) as usize, 0);
                self.memory.read(start, bytes, host);
                expand(setup, bytes, skip, count, source, draw);
            }
            Source::Host { .. } if setup.mono => {
                expand(setup, data, used + first as u32, count, source, draw);
            }
            Source::Memory => {
                self.read_pixels(setup.from, from, count, bytes, host);
                if whole && setup.rop == 0xcc {
                    return self.write_pixels(setup.to, to, count, bytes, host);
                }
                pixels_from(bytes, size, source);
            }
            Source::Host { .. } => {
                // Lines of colors always start with a byte.
                let data = &data[first as usize * size as usize..][..(count * size) as usize];
                pixels_from(data, size, source);
            }
        }
        let transparent = setup.mono && setup.transparent && setup.source != Source::None
            || setup.brush_transparent;
        if whole && !transparent {
            target.clear();
            target.resize(count as usize, 0);
        } else {
            self.read_pixels(setup.to, to, count, bytes, host);
            pixels_from(bytes, size, target);
        }

        if !opaque {
            let compare_mask = setup.compare_mask & all;
            let equal = |a: u32, b: u32| (a ^ b) & compare_mask == 0;
            for (n, draw) in draw.iter_mut().enumerate() {
                let [reference, target_reference] = setup.compare_colors;
                let from = source.get(n).copied().unwrap_or(0);
                let by_source = setup.keep_source.applies(equal(from, reference));
                let by_target = setup
                    .keep_target
                    .applies(equal(target[n], target_reference));
                *draw &= !if setup.keep_both {
                    by_source && by_target
                } else {
                    by_source || by_target
                };
            }
        }
        if setup.exchange {
            let mask = setup.compare_mask & all;
            let [one, other] = setup.compare_colors;
            for target in target.iter_mut() {
                let new = if (*target ^ one) & mask == 0 {
                    other
                } else if (*target ^ other) & mask == 0 {
                    one
                } else {
                    continue;
                };
                *target = *target & !setup.write_mask | new & setup.write_mask;
            }
            bytes_from(target, size, bytes);
            return self.write_pixels(setup.to, to, count, bytes, host);
        }
        let solid = (setup.brush == Brush::Solid).then_some(setup.brush_colors[1]);
        for (n, target) in target.iter_mut().enumerate() {
            let pattern = solid.or_else(|| setup.brush(to[0] + n as i32, y));
            let (true, Some(pattern)) = (draw[n], pattern) else {
                continue;
            };
            let from = source.get(n).copied().unwrap_or(0);
            let result = combine(setup.rop, pattern, from, *target);
            *target = *target & !setup.write_mask | result & setup.write_mask;
        }
        bytes_from(target, size, bytes);
        self.write_pixels(setup.to, to, count, bytes, host);
    }

    fn read_pixels(
        &self,
        surface: Surface,
        at: [i32; 2],
        count: u32,
        to: &mut Vec<u8>,
        host: &mut dyn Host,
    ) {
        to.resize((count * surface.bytes) as usize, 0);
        let mut left = &mut to[..];
        for (address, bytes) in surface.pieces(at, count) {
            let (now, later) = left.split_at_mut(bytes);
            self.memory.read_swapped(address, now, surface.swap, host);
            left = later;
        }
    }

    fn write_pixels(
        &mut self,
        surface: Surface,
        at: [i32; 2],
        count: u32,
        from: &[u8],
        host: &mut dyn Host,
    ) {
        let mut left = from;
        for (address, bytes) in surface.pieces(at, count) {
            let (now, later) = left.split_at(bytes);
            self.memory.write_swapped(address, now, surface.swap, host);
            left = later;
        }
    }

    /// Draws a line without its last pixel, like the X driver expects it. The
    /// pattern goes on over all lines of a packet.
    fn draw_line(&mut self, from: [i32; 2], to: [i32; 2], host: &mut dyn Host) {
        let mut setup = self.setup_2d(host);
        setup.source = Source::None;
        let distance = [0, 1].map(|n| (to[n] - from[n]).abs());
        let step = [0, 1].map(|n| (to[n] - from[n]).signum());
        let major = usize::from(distance[1] > distance[0]);
        let minor = 1 - major;
        let mut at = from;
        // Guess: ties go to the pixel that is nearer to the start.
        let mut error = 2 * distance[minor] - distance[major];
        let start = self.bank.get(r::DST_LINE_PATCOUNT) & 31;
        let mut scratch = Scratch::default();
        for n in 0..distance[major] {
            // Patterns for lines depend on the place in the line, others on that
            // in the picture.
            if setup.brush == Brush::Line {
                setup.brush_at[0] = (start as i32 + n - at[0]) as u32;
            }
            let point = Rect {
                to: at,
                size: [1, 1],
                ..Rect::default()
            };
            self.draw_row(&setup, &point, 0, (&[], 0), &mut scratch, host);
            if error > 0 {
                at[minor] += step[minor];
                error -= 2 * distance[major];
            }
            error += 2 * distance[minor];
            at[major] += step[major];
        }
        self.ring.spend(distance[major] as u32 / 8 + 1);
        let next = start.wrapping_add(distance[major] as u32) & 31;
        self.bank.write(r::DST_LINE_PATCOUNT, next, 31);
    }

    /// Takes 4 bytes of a picture from the processor, the lowest first.
    fn take_host_data(&mut self, word: u32, host: &mut dyn Host) {
        let Some(mut upload) = self.engine.upload.take() else {
            return;
        };
        // Also for the words of a packet: Mac OS 9's driver relies on that.
        let swap = Swap::from_bits(self.bank.get(r::RBBM_GUICNTL));
        upload.bytes.extend(swap.word(word).to_le_bytes());
        let mut setup = None;
        let mut scratch = Scratch::default();
        while upload.done < upload.rect.size[1] {
            // Most words do not finish a line. That is quick to see.
            let bits = upload.bytes.len() as u32 * 8;
            if bits < upload.used + upload.rect.size[0] * self.source_depth() {
                break;
            }
            let setup = setup.get_or_insert_with(|| self.setup_2d(host));
            let Source::Host { bytewise } = setup.source else {
                // The driver changed its mind.
                return;
            };
            let end = upload.used + upload.rect.size[0] * self.source_depth();
            let data: &[u8] = upload.bytes.make_contiguous();
            let line = upload.done;
            let data = (data, upload.used);
            self.draw_row(setup, &upload.rect, line, data, &mut scratch, host);
            upload.done += 1;
            let bytes = if bytewise { end.div_ceil(8) } else { end / 8 };
            upload.used = if bytewise { 0 } else { end % 8 };
            upload.bytes.drain(..bytes as usize);
        }
        if upload.done < upload.rect.size[1] {
            self.engine.upload = Some(upload);
        }
    }

    /// Whether packets asked for something that is still to do
    pub fn is_drawing(&self) -> bool {
        !self.engine.waiting.is_empty()
    }

    /// Goes on with what packets asked for, as long as there is time.
    pub fn go_on_drawing(&mut self, host: &mut dyn Host) {
        if self.engine.waiting.is_empty() {
            return;
        }
        let setup = self.setup_2d(host);
        while !self.ring.is_tired()
            && let Some(operation) = self.engine.waiting.pop_front()
        {
            match operation {
                Operation::Rect(rect) => self.draw_rect(&setup, rect, host),
                Operation::Line { from, to } => self.draw_line(from, to, host),
            }
        }
    }
}

/// Makes colors out of bits, starting with number `first`.
fn expand(
    setup: &Setup,
    bits: &[u8],
    first: u32,
    count: u32,
    source: &mut Vec<u32>,
    draw: &mut [bool],
) {
    source.clear();
    for (n, draw) in (first..first + count).zip(draw) {
        let byte = bits.get(n as usize / 8).copied().unwrap_or(0);
        let set = setup.bit(u32::from(byte), n);
        source.push(setup.source_colors[usize::from(set)]);
        *draw &= set || !setup.transparent;
    }
}

impl Engine {
    pub fn reset(&mut self) {
        *self = Self::default();
    }
}

impl Rect {
    /// What is left to do after row `n`
    fn after_row(self, n: i32) -> Self {
        let mut rest = self;
        if self.upwards {
            rest.size[1] = n as u32;
        } else {
            rest.size[1] -= n as u32 + 1;
            rest.to[1] += n + 1;
            rest.source[1] += n + 1;
        }
        rest
    }

    fn save(&self, to: &mut Writer) {
        let Self {
            to: place,
            size,
            source,
            upwards,
        } = self;
        to.u32s(&place.map(|at| at as u32));
        to.u32s(size);
        to.u32s(&source.map(|at| at as u32));
        to.bool(*upwards);
    }

    fn restore(from: &mut Reader) -> Result<Self, StateError> {
        let rect = Self {
            to: from.u32s()?.map(|at| at as i32),
            size: from.u32s()?,
            source: from.u32s()?.map(|at| at as i32),
            upwards: from.bool()?,
        };
        // One more bit than registers have, for the other corner
        let near = |at: &i32| (-0x8000..0x8000).contains(at);
        let fine = rect.to.iter().chain(&rect.source).all(near)
            && rect.size.iter().all(|size| *size < 1 << 14);
        from.check(fine, "rectangle to draw")?;
        Ok(rect)
    }
}

impl State for Engine {
    fn save(&self, to: &mut Writer) {
        let Self { waiting, upload } = self;
        to.section("radeon 2d engine", 1, |to| {
            to.count(waiting.len());
            for operation in waiting {
                to.bool(matches!(operation, Operation::Line { .. }));
                match operation {
                    Operation::Rect(rect) => rect.save(to),
                    Operation::Line { from, to: end } => {
                        to.u32s(&from.map(|at| at as u32));
                        to.u32s(&end.map(|at| at as u32));
                    }
                }
            }
            to.option(upload.as_ref(), |to, upload| {
                let Upload {
                    rect,
                    done,
                    bytes,
                    used,
                } = upload;
                rect.save(to);
                to.u32(*done);
                to.count(bytes.len());
                bytes.iter().for_each(|byte| to.u8(*byte));
                to.u32(*used);
            });
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("radeon 2d engine", 1, |from, _version| {
            self.waiting.clear();
            for _ in 0..from.count(MAX_WAITING)? {
                self.waiting.push_back(if from.bool()? {
                    let [start, end]: [[i32; 2]; 2] = [
                        from.u32s()?.map(|at| at as i32),
                        from.u32s()?.map(|at| at as i32),
                    ];
                    let near = |at: &i32| (-0x2000..0x2000).contains(at);
                    from.check(start.iter().chain(&end).all(near), "line to draw")?;
                    Operation::Line {
                        from: start,
                        to: end,
                    }
                } else {
                    Operation::Rect(Rect::restore(from)?)
                });
            }
            self.upload = from.option(|from| {
                let rect = Rect::restore(from)?;
                let done = from.u32()?;
                let bytes = from.bytes(MAX_LINE)?.into();
                let used = from.u32()?;
                from.check(done < rect.size[1] && used < 8, "picture to draw")?;
                from.check(rect.size[0] > 0, "picture to draw")?;
                Ok(Upload {
                    rect,
                    done,
                    bytes,
                    used,
                })
            })?;
            Ok(())
        })
    }
}
