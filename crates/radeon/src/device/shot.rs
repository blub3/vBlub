//! What a head shows, taken again and again.
//!
//! Whoever watches a screen asks many times per second, and mostly little or
//! nothing has changed. So a [`Shot`] keeps the lines as they were, and
//! [`Radeon::take`] only reads those whose pages were written since. Colors are
//! made from them later, when nobody waits for the card any more.

use std::ops::Range;

use super::bank::Bank;
use super::display::{Palette, narrow, of};
use super::{Host, Parts, Radeon, registers as r};
use crate::draw::{Layout, MicroTiling, Swap};
use crate::tiling::Tiling;

/// Bytes of the longest line of tiles, with 2047 times 8 pixels of 32 bits and 16
/// lines
const MOST_TILES: usize = 2048 * 8 * 4 * 16;

/// Kinds of cursors (M56 register reference, `D1CURSOR_MODE`): two bits per pixel,
/// colors with one bit, and colors with an opacity that they are multiplied with
/// already, or not yet. The last one is that of Mac OS X, the second that of the
/// Radeon 9000's driver for Mac OS 9.
const TWO_BITS: u32 = 0;
const AND_BIT: u32 = 1;
const SEPARATE_OPACITY: u32 = 3;
pub(super) const CURSOR_KINDS: std::ops::RangeInclusive<u32> = TWO_BITS..=SEPARATE_OPACITY;

#[derive(Default)]
pub struct Shot {
    /// `None` if the head is off
    view: Option<View>,
    cursor: Option<Cursor>,
    /// When it was taken
    version: u64,
    /// The lines of the picture in memory, but without tiles
    bytes: Vec<u8>,
    /// Which of them are new since [`finish`](Shot::finish)
    changed: Vec<bool>,
    /// Whether the head was turned on or off, or has another mode
    is_other: bool,
    /// To use the memory again
    line: Vec<u8>,
    tiles: Tiles,
}

/// Everything besides the pixels
#[derive(Clone, Debug, PartialEq, Eq)]
struct View {
    source: Source,
    palette: Palette,
}

/// Where the pixels come from
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Source {
    head: usize,
    width: u32,
    height: u32,
    /// `None` for a black picture
    surface: Option<Surface>,
    /// Whether each line is shown twice
    is_doubled: bool,
}

/// Where a head finds its picture
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Surface {
    address: u32,
    tiling: Tiling,
    format: u32,
    /// Bits of a pixel, and pixels between two lines
    depth: u32,
    pitch: u32,
    /// The first pixel to show
    corner: [u32; 2],
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Cursor {
    left: u32,
    top: u32,
    /// Columns to leave out on the left
    columns: u32,
    kind: u32,
    colors: [u32; 2],
    /// Its lines, with `pitch` bytes each
    bytes: Vec<u8>,
}

/// The tiles that a line is in
#[derive(Default)]
struct Tiles {
    /// Where they are in the picture
    bytes: Range<u32>,
    contents: Vec<u8>,
    /// The surface, first pixel and width that `starts` belongs to
    known: Option<(Tiling, u32, u32)>,
    /// For the lines of two rows of tiles: where the pieces of a line start in its
    /// row, once somebody has asked. All other rows are like these.
    starts: Vec<Vec<u32>>,
}

impl Tiles {
    /// Where the pieces of a line are in `contents`
    fn starts(&mut self, tiling: Tiling, first: u32, y: u32, width: u32) -> &[u32] {
        if self.known != Some((tiling, first, width)) {
            self.known = Some((tiling, first, width));
            self.starts.clear();
            let lines = 2 * tiling.height_unit() as usize;
            self.starts.resize(lines, Vec::new());
        }
        let line = y as usize % self.starts.len();
        let starts = &mut self.starts[line];
        if starts.is_empty() {
            let start = tiling.lines(y, y + 1).start;
            let mut x = first;
            while x < first + width {
                starts.push(tiling.offset(x, y).wrapping_sub(start));
                x += tiling.run(x);
            }
        }
        starts
    }
}

impl Radeon {
    /// Brings a shot of a head, 0 or 1, up to date.
    ///
    /// From then on, [`plain_page`](Self::plain_page) forbids to write to the
    /// pages of the picture, but not before
    /// [`take_view_change`](Self::take_view_change) says so: whoever has such a
    /// page may be writing right now.
    pub fn take(&self, head: usize, shot: &mut Shot, host: &mut dyn Host) {
        self.parts.take(head, shot, host);
    }
}

impl View {
    /// Whether all colors are black, whatever the memory has
    fn is_black(&self) -> bool {
        self.palette.iter().all(|&color| color == 0)
    }
}

impl Source {
    fn line_bytes(&self) -> usize {
        let depth = self.surface.map_or(0, |surface| surface.depth);
        (self.width * depth).div_ceil(8) as usize
    }

    /// The lines in memory
    fn lines(&self) -> u32 {
        self.height.div_ceil(if self.is_doubled { 2 } else { 1 })
    }
}

impl Surface {
    /// `None` for formats that we do not know
    fn new(head: usize, offset: u32, bank: &Bank) -> Option<Self> {
        let get = |register| bank.get(of(head, register));
        let format = get(r::CRTC_GEN_CNTL) >> 8 & 0xf;
        // Bits of a pixel. The first is guessed to be the left one for 4 bits.
        let depth = match format {
            1 => 4,
            2 => 8,
            3 | 4 => 16,
            5 => 24,
            6 => 32,
            _ => return None,
        };
        let control = get(r::CRTC_OFFSET_CNTL);
        let pitch = (get(r::CRTC_PITCH) & 0x7ff) * 8;
        let layout = Layout {
            macro_tiled: control >> 15 & 1 != 0,
            micro_tiled: if control >> 13 & 1 != 0 {
                bank.chip().micro_tiles()
            } else {
                MicroTiling::Linear
            },
            swap: Swap::None,
        };
        let corner = get(r::CRTC_TILE_X0_Y0);
        let base = get(r::DISPLAY_BASE_ADDR);
        Some(Self {
            address: base.wrapping_add(offset & 0x07ff_ffff),
            tiling: Tiling::new(layout, depth / 8, pitch * depth / 8),
            format,
            depth,
            pitch,
            corner: if control >> 9 & 1 != 0 {
                [corner & 0xffff, corner >> 16]
            } else {
                [0; 2]
            },
        })
    }

    /// 24 bits are not a size for tiles.
    fn is_linear(&self) -> bool {
        self.tiling.is_linear() || self.depth == 24 || self.depth == 4
    }

    /// Where the bytes of a line are in the picture, together with others if it
    /// has tiles. `None` if they are not all in one place, as the lines are
    /// longer than the pitch, or than the whole tiles in it.
    fn place(&self, y: u32, width: u32) -> Option<Range<u32>> {
        let [first, y] = [self.corner[0], self.corner[1] + y];
        if self.is_linear() {
            let line = y.wrapping_mul(self.pitch * self.depth / 8);
            let start = line.wrapping_add(first * self.depth / 8);
            return Some(start..start.checked_add((width * self.depth).div_ceil(8))?);
        }
        let bytes = self.tiling.lines(y, y + 1);
        let [line, pitch] = [first + width, self.pitch].map(|pixels| pixels * self.depth / 8);
        let unit = self.tiling.line_unit();
        (line <= pitch / unit * unit && bytes.len() <= MOST_TILES).then_some(bytes)
    }
}

impl Parts {
    fn take(&self, head: usize, shot: &mut Shot, host: &mut dyn Host) {
        let view = self.view(head);
        let source = view.as_ref().map(|view| view.source);
        let has_same_source = shot.view.as_ref().map(|view| view.source) == source;
        let has_same_view = shot.view == view;
        shot.view = view;
        let Some(source) = source else {
            if !has_same_source {
                *shot = Shot {
                    is_other: true,
                    ..Shot::default()
                };
            }
            return;
        };
        if !has_same_source {
            shot.is_other = true;
            shot.version = 0;
            shot.bytes.clear();
            let bytes = source.line_bytes() * source.lines() as usize;
            shot.bytes.resize(bytes, 0);
        }
        if !has_same_view {
            shot.changed.clear();
            shot.changed.resize(source.lines() as usize, true);
        }
        // Mac OS X makes all colors black while a game changes the screen, and draws
        // on. Asking for that would make the drawing wait, for a picture that nobody
        // sees. With other colors, all that was written until then is read.
        let is_black = shot.view.as_ref().is_some_and(View::is_black);
        if let Some(surface) = &source.surface
            && !is_black
        {
            self.take_lines(surface, source.width, shot, host);
        }
        let cursor = source.surface.and_then(|_| self.cursor(head, host));
        if shot.cursor != cursor {
            for cursor in [&shot.cursor, &cursor].into_iter().flatten() {
                let end = cursor.top + cursor.lines().len() as u32;
                let lines = if source.is_doubled {
                    cursor.top / 2..end.div_ceil(2)
                } else {
                    cursor.top..end
                };
                let shown = shot.changed.iter_mut().skip(lines.start as usize);
                shown.take(lines.len()).for_each(|line| *line = true);
            }
            shot.cursor = cursor;
        }
    }

    fn view(&self, n: usize) -> Option<View> {
        let [width, height] = self.size(n)?;
        let control = self.bank.get(of(n, r::CRTC_GEN_CNTL));
        let is_blank = if n == 0 {
            self.bank.get(r::CRTC_EXT_CNTL) >> 10 & 1 != 0
        } else {
            control >> 23 & 1 != 0
        };
        let surface = Surface::new(n, self.display.offset(n), &self.bank);
        Some(View {
            source: Source {
                head: n,
                width,
                height,
                surface: surface.filter(|_| !is_blank && !self.is_output_blank(n)),
                is_doubled: control & 1 != 0,
            },
            palette: *self.display.palette(n),
        })
    }

    /// Whether the DVI connector, where the monitor is, shows this head as black.
    /// `RADEON_FP_BLANK_EN` and `R200_FP_SOURCE_SEL_CRTC2` in the X driver's
    /// radeon_reg.h.
    ///
    /// Leopard sets this while the display sleeps, and leaves the head as it is. It
    /// also switches the connector off, but that is no sign: it is off as well when
    /// the ROM's program and the loader of the system draw.
    fn is_output_blank(&self, head: usize) -> bool {
        let control = self.bank.get(r::FP_GEN_CNTL);
        let source = usize::from(control >> 10 & 3 == 1);
        control >> 1 & 1 != 0 && source == head
    }

    fn take_lines(&self, surface: &Surface, width: u32, shot: &mut Shot, host: &mut dyn Host) {
        let Shot {
            version,
            bytes,
            changed,
            line,
            tiles,
            ..
        } = shot;
        tiles.bytes = 0..0;
        // Nothing may stay of the last time: with a tiny pitch, no line has tiles.
        tiles.contents.clear();
        // Lines that share their tiles have the same answer.
        let mut last = (None, true);
        let count = (width * surface.depth).div_ceil(8) as usize;
        for ((y, old), changed) in (0..).zip(bytes.chunks_exact_mut(count)).zip(changed) {
            let place = surface.place(y, width);
            if place.is_none() || last.0 != place {
                let is_new = place.as_ref().is_none_or(|place| {
                    let address = surface.address.wrapping_add(place.start);
                    self.memory
                        .has_changed(address, place.len() as u32, *version)
                });
                last = (place, is_new);
            }
            if !last.1 {
                continue;
            }
            self.read_line(surface, y, width, line, tiles, host);
            if old != &line[..] {
                old.copy_from_slice(line);
                *changed = true;
            }
        }
        *version = self.memory.next_version();
    }

    fn read_line(
        &self,
        surface: &Surface,
        y: u32,
        width: u32,
        to: &mut Vec<u8>,
        tiles: &mut Tiles,
        host: &mut dyn Host,
    ) {
        let [first, y] = [surface.corner[0], surface.corner[1] + y];
        to.clear();
        to.resize((width * surface.depth).div_ceil(8) as usize, 0);
        if surface.is_linear() {
            let line = y.wrapping_mul(surface.pitch * surface.depth / 8);
            let line = line.wrapping_add(first * surface.depth / 8);
            let address = surface.address.wrapping_add(line);
            return self.memory.read(address, to, host);
        }
        let size = surface.depth / 8;
        // All lines of these tiles at once, as single pieces take much longer
        let bytes = surface.tiling.lines(y, y + 1);
        if tiles.bytes != bytes {
            // More than that is not a line, but a strange pitch.
            let count = bytes.len().min(MOST_TILES);
            tiles.contents.resize(count, 0);
            let address = surface.address.wrapping_add(bytes.start);
            self.memory.read(address, &mut tiles.contents, host);
            tiles.bytes = bytes;
        }
        if surface.place(y, width).is_some() && tiles.bytes.end < u32::MAX {
            let contents = std::mem::take(&mut tiles.contents);
            let mut left = &mut to[..];
            let mut x = first;
            for &start in tiles.starts(surface.tiling, first, y, width) {
                let run = surface.tiling.run(x);
                let count = ((run * size) as usize).min(left.len());
                let (part, rest) = left.split_at_mut(count);
                let from = &contents[start as usize..][..count];
                if count == 32 {
                    // Nearly always. A copy whose size is known is much faster.
                    part[..32].copy_from_slice(&from[..32]);
                } else {
                    part.copy_from_slice(from);
                }
                left = rest;
                x += run;
            }
            tiles.contents = contents;
            return;
        }
        // Lines that are longer than the pitch
        let mut x = 0;
        while x < width {
            let count = surface.tiling.run(first + x).min(width - x);
            let place = surface.tiling.offset(first + x, y);
            let part = &mut to[(x * size) as usize..][..(count * size) as usize];
            let start = place.wrapping_sub(tiles.bytes.start) as usize;
            match tiles.contents.get(start..start.saturating_add(part.len())) {
                Some(bytes) => part.copy_from_slice(bytes),
                // Beside the tiles, for a line that is longer than the pitch
                None => {
                    let address = surface.address.wrapping_add(place);
                    self.memory.read(address, part, host);
                }
            }
            x += count;
        }
    }

    /// The cursor of a head, if it is on
    fn cursor(&self, n: usize, host: &mut dyn Host) -> Option<Cursor> {
        let get = |register| self.bank.get(of(n, register));
        let control = get(r::CRTC_GEN_CNTL);
        if control >> 16 & 1 == 0 {
            return None;
        }
        let place = get(r::CUR_HORZ_VERT_POSN);
        let skip = get(r::CUR_HORZ_VERT_OFF);
        let base = get(r::DISPLAY_BASE_ADDR);
        let address = base.wrapping_add(get(r::CUR_OFFSET) & 0x7fff_ffff);
        let mut cursor = Cursor {
            // Guess: 12 bits, as a picture can be 4096 pixels wide
            left: place >> 16 & 0xfff,
            top: place & 0x7ff,
            columns: skip >> 16 & 0x3f,
            kind: control >> 20 & 7,
            colors: [r::CUR_CLR0, r::CUR_CLR1].map(get),
            bytes: Vec::new(),
        };
        // Lines are left out at the end: the address already leaves out those at
        // the top.
        let lines = 64 - (skip & 0x3f) as usize;
        cursor.bytes.resize(lines * cursor.pitch(), 0);
        self.memory.read(address, &mut cursor.bytes, host);
        Some(cursor)
    }
}

impl Cursor {
    fn pitch(&self) -> usize {
        if self.kind == TWO_BITS { 16 } else { 256 }
    }

    fn lines(&self) -> std::slice::ChunksExact<'_, u8> {
        self.bytes.chunks_exact(self.pitch())
    }

    /// Puts its part of a line there.
    fn draw(&self, y: u32, line: &mut [u32]) {
        let own = y.checked_sub(self.top);
        let Some(bytes) = own.and_then(|own| self.lines().nth(own as usize)) else {
            return;
        };
        let targets = line.iter_mut().skip(self.left as usize);
        for (x, pixel) in (self.columns as usize..64).zip(targets) {
            if self.kind != TWO_BITS {
                let color = u32::from_le_bytes(std::array::from_fn(|n| bytes[x * 4 + n]));
                *pixel = match self.kind {
                    // What the highest bit leaves of the screen gets inverted by the
                    // color, so black shows the screen.
                    AND_BIT => {
                        let left = if color >> 31 != 0 { *pixel } else { 0 };
                        (left ^ color) & 0xff_ffff
                    }
                    SEPARATE_OPACITY => blend(*pixel, multiplied(color)),
                    _ => blend(*pixel, color),
                };
                continue;
            }
            // Guess: 8 bytes that say what to keep, 8 to invert or to select a
            // color, and the left pixel in the highest bit
            let bit = |at: usize| bytes[at + x / 8] >> (7 - x % 8) & 1 != 0;
            *pixel = match (bit(0), bit(8)) {
                (false, color) => self.colors[usize::from(color)] & 0xff_ffff,
                (true, false) => *pixel,
                (true, true) => !*pixel & 0xff_ffff,
            };
        }
    }
}

impl Shot {
    /// Width and height, or `None` if the head is off
    pub fn size(&self) -> Option<[u32; 2]> {
        let source = &self.view.as_ref()?.source;
        Some([source.width, source.height])
    }

    /// Brings pixels as `0xRRGGBB`, line by line, up to date. They must be those
    /// of the last call. Returns whether they are different now.
    pub fn finish(&mut self, pixels: &mut Vec<u32>) -> bool {
        let is_other = std::mem::take(&mut self.is_other);
        let Some(View { source, palette }) = &self.view else {
            pixels.clear();
            return is_other;
        };
        if is_other {
            pixels.clear();
            pixels.resize(source.width as usize * source.height as usize, 0);
        }
        let Some(surface) = &source.surface else {
            return is_other;
        };
        if !self.changed.contains(&true) {
            return is_other;
        }
        let mixed = Mixed::new(palette);
        for (y, line) in (0..).zip(pixels.chunks_exact_mut(source.width as usize)) {
            let from = if source.is_doubled { y / 2 } else { y } as usize;
            if !self.changed[from] {
                continue;
            }
            let count = source.line_bytes();
            let bytes = &self.bytes[from * count..][..count];
            colors(surface.format, palette, &mixed, bytes, line);
            if let Some(cursor) = &self.cursor {
                cursor.draw(y, line);
            }
        }
        self.changed.fill(false);
        true
    }
}

/// Makes the colors of a line.
fn colors(format: u32, palette: &Palette, mixed: &Mixed, bytes: &[u8], line: &mut [u32]) {
    match format {
        1 => {
            for (n, pixel) in line.iter_mut().enumerate() {
                let byte = bytes[n / 2];
                let index = if n & 1 == 0 { byte >> 4 } else { byte & 0xf };
                *pixel = narrow(palette[usize::from(index)]);
            }
        }
        2 => {
            for (pixel, byte) in line.iter_mut().zip(bytes) {
                *pixel = narrow(palette[usize::from(*byte)]);
            }
        }
        3 | 4 => {
            for (pixel, bytes) in line.iter_mut().zip(bytes.as_chunks().0) {
                let value = u16::from_le_bytes(*bytes);
                // Colors select the entries that are filled up with zeros.
                let [red, green] = if format == 3 {
                    [value >> 7 & 0xf8, value >> 2 & 0xf8]
                } else {
                    [value >> 8 & 0xf8, value >> 3 & 0xfc]
                };
                *pixel = mixed.color([red, green, value << 3 & 0xf8].map(|part| part as u8));
            }
        }
        5 => {
            for (pixel, [blue, green, red]) in line.iter_mut().zip(bytes.as_chunks().0) {
                *pixel = mixed.color([*red, *green, *blue]);
            }
        }
        _ => {
            for (pixel, [blue, green, red, _]) in line.iter_mut().zip(bytes.as_chunks().0) {
                *pixel = mixed.color([*red, *green, *blue]);
            }
        }
    }
}

/// A palette for pixels whose red, green and blue each select an entry. It has
/// what each of them adds to the result.
struct Mixed([[u32; 256]; 3]);

impl Mixed {
    fn new(palette: &Palette) -> Self {
        let part = |shift: u32| std::array::from_fn(|n| narrow(palette[n] & 0x3ff << shift));
        Self([20, 10, 0].map(part))
    }

    fn color(&self, parts: [u8; 3]) -> u32 {
        let [red, green, blue] = parts.map(usize::from);
        self.0[0][red] | self.0[1][green] | self.0[2][blue]
    }
}

fn multiplied(color: u32) -> u32 {
    let opacity = color >> 24;
    [16, 8, 0].into_iter().fold(opacity, |all, shift| {
        let part = (color >> shift & 0xff) * opacity;
        (all << 8) | ((part + 127) / 255)
    })
}

/// Puts a color on another one. It is already multiplied by its opacity.
fn blend(below: u32, above: u32) -> u32 {
    let rest = 255 - (above >> 24);
    [16, 8, 0].into_iter().fold(0, |all, shift| {
        let [below, above] = [below, above].map(|color| color >> shift & 0xff);
        all << 8 | (above + (below * rest + 127) / 255).min(255)
    })
}
