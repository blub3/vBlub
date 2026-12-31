//! The 2D engine, driven through its registers and by packets

mod bus;
mod stream;

use std::sync::Arc;
use std::time::{Duration, Instant};

use bus::{Setup, all, bytes};
use stream::{Random, operation, set};
use vblub_ppc::Ram;
use vblub_radeon::card::{Broken, Event};
use vblub_radeon::device::registers as r;
use vblub_radeon::device::{Chip, Missing, Notice, PixelCopy, Radeon};
use vblub_state::testing::{damage, transfer};

/// Pixels of the card in a line, and bytes in 32 bits per pixel
const WIDTH: u32 = 64;
const PITCH: u32 = WIDTH * 4;
/// A second picture
const OTHER: u32 = 0x1_0000;
const WHITE: u32 = 0x00ff_ffff;

// Fields of the control register
const SRC_GIVEN: u32 = 1 << 0;
const DST_GIVEN: u32 = 1 << 1;
const CLIP_GIVEN: u32 = 1 << 3;
const MONO_BRUSH: u32 = 0 << 4;
const MONO_BRUSH_CLEAR: u32 = 1 << 4;
const LINE_BRUSH: u32 = 6 << 4;
const COLOR_BRUSH: u32 = 10 << 4;
const SOLID: u32 = 13 << 4;
const NO_BRUSH: u32 = 15 << 4;
const PIXELS_8: u32 = 2 << 8;
const PIXELS_16: u32 = 4 << 8;
const PIXELS_32: u32 = 6 << 8;
const SRC_MONO: u32 = 0 << 12;
const SRC_MONO_CLEAR: u32 = 1 << 12;
const SRC_COLOR: u32 = 3 << 12;
const LOWEST_FIRST: u32 = 1 << 14;
const PATTERN: u32 = 0xf0 << 16;
const COPY: u32 = 0xcc << 16;
const XOR_PATTERN: u32 = 0x5a << 16;
const XOR_SOURCE: u32 = 0x66 << 16;
const FROM_MEMORY: u32 = 2 << 24;
const FROM_HOST: u32 = 3 << 24;
const FROM_HOST_BYTES: u32 = 4 << 24;
const PLAIN: u32 = 1 << 28 | 1 << 30;

const FILL: u32 = SOLID | PIXELS_32 | SRC_COLOR | PATTERN | PLAIN;

fn surface(offset: u32, pitch: u32) -> u32 {
    ((pitch / 64) << 22) | (offset / 1024)
}

fn yx(y: u32, x: u32) -> u32 {
    y << 16 | (x & 0xffff)
}

impl Setup {
    /// Like a driver after a mode is set
    fn with_picture() -> Self {
        let mut card = Self {
            radeon: Radeon::new(1 << 18),
            ..Self::default()
        };
        card.write(r::DEFAULT_OFFSET, surface(0, PITCH));
        card.write(r::DEFAULT_SC_BOTTOM_RIGHT, 0x1fff_1fff);
        card.write(r::DP_CNTL, 3);
        card
    }

    fn fill(&mut self, color: u32, [x, y]: [u32; 2], [width, height]: [u32; 2]) {
        self.write(r::DP_GUI_MASTER_CNTL, FILL);
        self.write(r::DP_BRUSH_FRGD_CLR, color);
        self.write(r::DST_Y_X, yx(y, x));
        self.write(r::DST_WIDTH_HEIGHT, yx(width, height));
    }

    fn pixel(&self, x: u32, y: u32) -> u32 {
        self.word_at(y * PITCH + x * 4)
    }

    fn word_at(&self, at: u32) -> u32 {
        let bytes = bytes(&self.radeon, at, 4);
        u32::from_le_bytes(bytes.try_into().unwrap())
    }

    /// The pixels that are not zero, a letter each
    fn picture(&self, width: u32, height: u32) -> Vec<String> {
        let letter = |x, y| match self.pixel(x, y) {
            0 => '.',
            WHITE => '#',
            other => char::from_u32(other).unwrap_or('?'),
        };
        let lines = (0..height).map(|y| (0..width).map(|x| letter(x, y)).collect());
        lines.collect()
    }

    /// Runs a command as if the ring had it.
    fn command(&mut self, opcode: u8, body: &[u32]) {
        self.write(r::CP_CSQ_CNTL, 1 << 28);
        for word in operation(opcode, body) {
            self.write(0x1000, word);
        }
    }
}

const A: u32 = 'a' as u32;
const B: u32 = 'b' as u32;

#[test]
fn fills_have_edges_and_limits() {
    let mut card = Setup::with_picture();
    card.fill(WHITE, [1, 1], [3, 2]);
    assert_eq!(card.picture(6, 4), ["......", ".###..", ".###..", "......"]);
    // Limits on the target, partly outside of the picture
    card.write(r::DP_GUI_MASTER_CNTL, FILL | CLIP_GIVEN);
    card.write(r::SC_TOP_LEFT, yx(0, 0));
    card.write(r::SC_BOTTOM_RIGHT, yx(2, 2));
    card.write(r::DP_BRUSH_FRGD_CLR, A);
    card.write(r::DST_X_Y, yx(-5i32 as u32 & 0x3fff, -7i32 as u32));
    card.write(r::DST_HEIGHT_WIDTH, yx(100, 100));
    assert_eq!(card.picture(6, 4), ["aa....", "aa##..", ".###..", "......"]);
    // The next one ignores them, as it does not mention them.
    card.fill(B, [5, 0], [1, 4]);
    assert_eq!(card.picture(6, 4), ["aa...b", "aa##.b", ".###.b", ".....b"]);
}

#[test]
fn fills_can_follow_each_other() {
    let mut card = Setup::with_picture();
    card.fill(WHITE, [1, 0], [1, 1]);
    card.write(r::DST_WIDTH_X_INCY, yx(2, 2));
    card.write(r::DST_WIDTH_X_INCY, yx(1, 0));
    card.write(r::DST_HEIGHT_WIDTH_8, 1 << 24 | 4 << 16);
    assert_eq!(card.picture(5, 4), [".#...", "..##.", "#....", "####."]);
}

#[test]
fn pixels_have_several_sizes() {
    let mut card = Setup::with_picture();
    for (kind, bytes, line) in [(PIXELS_8, 1, 0), (PIXELS_16, 2, 1)] {
        card.write(r::DP_GUI_MASTER_CNTL, FILL & !(15 << 8) | kind | DST_GIVEN);
        card.write(r::DST_PITCH_OFFSET, surface(OTHER, 64));
        card.write(r::DP_BRUSH_FRGD_CLR, 0x1234_5678);
        card.write(r::DST_Y_X, yx(line, 1));
        card.write(r::DST_WIDTH_HEIGHT, yx(2, 1));
        let expected = if bytes == 1 { 0x0078_7800 } else { 0x5678_0000 };
        assert_eq!(card.word_at(OTHER + line * 64), expected);
    }
    assert_eq!(card.word_at(OTHER + 68), 0x5678);
    // Only some bits of a pixel
    card.write(r::DP_GUI_MASTER_CNTL, FILL & !PLAIN);
    card.write(r::DP_WRITE_MASK, 0x00ff_0000);
    card.write(r::DST_Y_X, 0);
    card.write(r::DST_WIDTH_HEIGHT, yx(1, 1));
    assert_eq!(card.pixel(0, 0), 0x0034_0000);
    assert_eq!(card.host.notices, []);
    // Three bytes are not supported.
    card.write(r::DP_GUI_MASTER_CNTL, FILL & !(15 << 8) | 5 << 8);
    card.write(r::DST_WIDTH_HEIGHT, yx(1, 1));
    assert_eq!(card.host.notices, [Notice::Missing(Missing::PixelsIn2d)]);
}

#[test]
fn copies_may_overlap() {
    for (down, right) in [(false, false), (false, true), (true, false), (true, true)] {
        let mut card = Setup::with_picture();
        for y in 0..8 {
            for x in 0..8 {
                card.fill(1 + y * 8 + x, [x + 4, y + 4], [1, 1]);
            }
        }
        // By one or two pixels. The order has to fit, as for the X driver.
        let (y, x) = (if down { 5 } else { 3 }, if right { 6 } else { 2 });
        let last = |start: u32, backwards| if backwards { start + 7 } else { start };
        card.write(
            r::DP_GUI_MASTER_CNTL,
            NO_BRUSH | PIXELS_32 | SRC_COLOR | COPY | FROM_MEMORY | PLAIN,
        );
        card.write(r::DP_CNTL, u32::from(!right) | u32::from(!down) << 1);
        card.write(r::SRC_Y_X, yx(last(4, down), last(4, right)));
        card.write(r::DST_Y_X, yx(last(y, down), last(x, right)));
        card.write(r::DST_HEIGHT_WIDTH, yx(8, 8));
        for (n, (line, column)) in (1..).zip((0..8).flat_map(|y| (0..8).map(move |x| (y, x)))) {
            assert_eq!(card.pixel(x + column, y + line), n, "{down} {right}");
        }
    }
}

/// ATI's driver for Mac OS X brings compressed textures as single bytes. On this chip
/// micro tiles have two lines of 16 bytes, whatever size pixels have.
#[test]
fn micro_tiles_of_the_r200_are_wide() {
    let cells = Arc::new(Ram::new(1 << 18));
    let mut card = Setup {
        radeon: Radeon::with_memory(Chip::Rv250, cells, 1 << 18),
        ..Setup::default()
    };
    let words: Vec<u8> = (0..32_u32).flat_map(u32::to_le_bytes).collect();
    card.radeon.memory().store(OTHER, &words);
    let control = SRC_GIVEN | DST_GIVEN | NO_BRUSH | PIXELS_8 | SRC_COLOR | COPY | FROM_MEMORY;
    card.write(r::DP_GUI_MASTER_CNTL, control | PLAIN);
    for (register, value) in [
        (r::SC_RIGHT, WIDTH),
        (r::SC_BOTTOM, WIDTH),
        (r::SRC_SC_RIGHT, WIDTH),
        (r::SRC_SC_BOTTOM, WIDTH),
        (r::DP_WRITE_MASK, u32::MAX),
        (r::SRC_OFFSET, OTHER),
        (r::SRC_PITCH, 32),
        (r::DST_OFFSET, 0x2000),
        (r::DST_PITCH, 32),
        (r::DST_TILES, 2),
        (r::SRC_Y_X, 0),
        (r::DST_Y_X, 0),
        (r::DST_HEIGHT_WIDTH, yx(2, 32)),
    ] {
        card.write(register, value);
    }
    let found: Vec<u32> = (0..16).map(|n| card.word_at(0x2000 + 4 * n)).collect();
    let expected = [0..4, 8..12, 4..8, 12..16].into_iter().flatten();
    assert_eq!(found, expected.collect::<Vec<_>>());
}

#[test]
fn copies_change_the_tiles() {
    let mut card = Setup::with_picture();
    card.fill(A, [0, 0], [16, 16]);
    card.fill(B, [3, 5], [2, 2]);
    // To tiles of both kinds, and back
    let copy = NO_BRUSH | PIXELS_32 | SRC_COLOR | COPY | FROM_MEMORY | PLAIN;
    let tiled = surface(OTHER, PITCH) | 3 << 30;
    card.write(r::DP_GUI_MASTER_CNTL, copy | DST_GIVEN);
    card.write(r::DST_PITCH_OFFSET, tiled);
    card.write(r::SRC_Y_X, 0);
    card.write(r::DST_Y_X, 0);
    card.write(r::DST_HEIGHT_WIDTH, yx(16, 16));
    // The second line follows after 16 bytes there, and all is in one tile.
    assert_eq!(card.word_at(OTHER + 16), A);
    let tile = (0..512).map(|n| card.word_at(OTHER + n * 4));
    assert_eq!(tile.filter(|pixel| *pixel != 0).count(), 256);
    card.write(r::DP_GUI_MASTER_CNTL, copy | SRC_GIVEN);
    card.write(r::SRC_PITCH_OFFSET, tiled);
    card.write(r::DST_Y_X, yx(20, 0));
    card.write(r::DST_HEIGHT_WIDTH, yx(16, 16));
    for (x, y) in (0..16).flat_map(|x| (0..16).map(move |y| (x, y))) {
        assert_eq!(card.pixel(x, y), card.pixel(x, y + 20));
    }
}

#[test]
fn the_host_can_copy() {
    let copy = NO_BRUSH | PIXELS_32 | SRC_COLOR | COPY | FROM_MEMORY | PLAIN;
    let mut random = Random(0xc0_97e5);
    let mut cards = [(); 2].map(|()| Setup::with_picture());
    let contents: Vec<_> = (0..1 << 18).map(|_| random.next() as u8).collect();
    for card in &mut cards {
        card.write_memory(0, &contents);
    }
    cards[1].host.copies = Some(Vec::new());
    for n in 0..600 {
        // Often within one picture, and over itself
        let mut picture = || surface([0, OTHER][random.next() as usize % 2], PITCH);
        let mut pictures = [picture(), picture()];
        for picture in &mut pictures {
            *picture |= [0, 0, 1, 3][random.next() as usize % 4] << 30;
        }
        // Another kind of copy, now and then
        let control = match random.next() % 16 {
            0 => copy ^ PIXELS_32 ^ PIXELS_16,
            1 => copy ^ COPY ^ 0x66 << 16,
            _ => copy,
        };
        let mut any = |most| random.next() % most;
        let values = [
            (
                r::DP_GUI_MASTER_CNTL,
                control | SRC_GIVEN | DST_GIVEN | CLIP_GIVEN,
            ),
            (r::SRC_PITCH_OFFSET, pictures[0]),
            (r::DST_PITCH_OFFSET, pictures[1]),
            (r::SC_TOP_LEFT, yx(any(8), any(8))),
            (r::SC_BOTTOM_RIGHT, yx(20 + any(40), 20 + any(40))),
            (r::DP_CNTL, any(4)),
            (r::SRC_Y_X, yx(20 + any(24), 20 + any(24))),
            (r::DST_Y_X, yx(20 + any(24), 20 + any(24))),
            (r::DST_HEIGHT_WIDTH, yx(1 + any(20), 1 + any(20))),
        ];
        for card in &mut cards {
            values.iter().for_each(|&(at, value)| card.write(at, value));
        }
        assert!(
            all(&cards[0].radeon) == all(&cards[1].radeon),
            "{n}: {values:x?}"
        );
    }
    let copies = cards[1].host.copies.take().unwrap();
    assert!(copies.len() > 200, "{}", copies.len());
    let is_within = |copy: &&PixelCopy| copy.from.address == copy.to.address;
    assert!(copies.iter().filter(is_within).count() > 50);
}

#[test]
fn colors_can_be_transparent() {
    let mut card = Setup::with_picture();
    card.fill(A, [0, 0], [4, 1]);
    card.fill(B, [1, 0], [1, 1]);
    card.fill(WHITE, [0, 2], [4, 1]);
    card.write(
        r::DP_GUI_MASTER_CNTL,
        NO_BRUSH | PIXELS_32 | SRC_COLOR | COPY | FROM_MEMORY | 1 << 30,
    );
    card.write(r::CLR_CMP_CLR_SRC, A);
    card.write(r::CLR_CMP_CNTL, 1 << 24 | 4);
    let copy = |card: &mut Setup| {
        card.write(r::SRC_Y_X, 0);
        card.write(r::DST_Y_X, yx(2, 0));
        card.write(r::DST_HEIGHT_WIDTH, yx(1, 4));
    };
    copy(&mut card);
    assert_eq!(card.picture(4, 3)[2], "#b##");
    // The color that is there decides.
    card.write(r::CLR_CMP_CLR_DST, B);
    card.write(r::CLR_CMP_CNTL, 4 << 8);
    copy(&mut card);
    assert_eq!(card.picture(4, 3)[2], "abaa");
    card.write(r::CLR_CMP_CLR_DST, A);
    card.write(r::CLR_CMP_CNTL, 5 << 8);
    copy(&mut card);
    assert_eq!(card.picture(4, 3)[2], "abaa");
    card.write(r::CLR_CMP_CNTL, 1 << 24 | 7);
    copy(&mut card);
    assert_eq!(card.host.notices, [Notice::Missing(Missing::ColorFlip)]);
}

/// Mac OS 9 draws the icon of an open disk like this.
#[test]
fn one_byte_can_tell_what_is_transparent() {
    let mut card = Setup::with_picture();
    let seen = 0xff00_0000 | A;
    card.fill(seen, [0, 0], [2, 1]);
    card.fill(B, [2, 0], [2, 1]);
    card.fill(WHITE, [0, 2], [4, 1]);
    card.write(r::CLR_CMP_MASK, 0xff00_0000);
    card.write(
        r::DP_GUI_MASTER_CNTL,
        NO_BRUSH | PIXELS_32 | SRC_COLOR | COPY | FROM_MEMORY | 1 << 30,
    );
    card.write(r::CLR_CMP_CLR_SRC, 0);
    card.write(r::CLR_CMP_CNTL, 1 << 24 | 4);
    card.write(r::SRC_Y_X, 0);
    card.write(r::DST_Y_X, yx(2, 0));
    card.write(r::DST_HEIGHT_WIDTH, yx(1, 4));
    let drawn = [0, 1, 2, 3].map(|x| card.pixel(x, 2));
    assert_eq!(drawn, [seen, seen, WHITE, WHITE]);
}

/// Mac OS 9 selects text like this, and takes it back in the same way.
#[test]
fn two_colors_can_change_places() {
    let mut card = Setup::with_picture();
    card.fill(A, [0, 0], [3, 2]);
    card.fill(B, [1, 0], [1, 1]);
    card.write(r::DP_GUI_MASTER_CNTL, FILL | FROM_MEMORY | 1 << 30);
    card.write(r::DP_BRUSH_FRGD_CLR, WHITE);
    card.write(r::CLR_CMP_CLR_SRC, WHITE);
    card.write(r::CLR_CMP_CLR_DST, A);
    card.write(r::CLR_CMP_CNTL, 3 << 24 | 5 << 8 | 5);
    for expected in [["#b#.", "###."], ["aba.", "aaa."]] {
        card.write(r::DST_Y_X, 0);
        card.write(r::DST_HEIGHT_WIDTH, yx(2, 4));
        assert_eq!(card.picture(4, 2), expected);
    }
}

#[test]
fn brushes_repeat_and_can_be_combined() {
    let mut card = Setup::with_picture();
    let brush = |card: &mut Setup, kind: u32| {
        card.write(r::DP_GUI_MASTER_CNTL, FILL & !(15 << 4) | kind);
        card.write(r::DST_Y_X, 0);
        card.write(r::DST_HEIGHT_WIDTH, yx(3, 10));
    };
    card.write(r::DP_BRUSH_BKGD_CLR, B);
    card.write(r::DP_BRUSH_FRGD_CLR, A);
    // The lowest bit is the left pixel, with either order for the source.
    card.write(r::BRUSH_DATA0, 0x0000_8003);
    brush(&mut card, MONO_BRUSH_CLEAR);
    assert_eq!(
        card.picture(10, 3),
        ["aa......aa", ".......a..", ".........."]
    );
    card.write(r::BRUSH_Y_X, 7 << 8 | 1);
    card.write(r::BRUSH_DATA0, 0x0000_01c0);
    brush(&mut card, MONO_BRUSH | LOWEST_FIRST);
    assert_eq!(
        card.picture(10, 3),
        ["bbbbbbbbbb", "bbbbbaabbb", "bbbbbbbabb"]
    );
    card.write(r::BRUSH_Y_X, 0);
    // One color for each of 64 pixels
    for n in 0..64 {
        card.write(r::BRUSH_DATA0 + n * 4, 0x30 + n);
    }
    brush(&mut card, COLOR_BRUSH);
    assert_eq!(
        card.picture(10, 3),
        ["0123456701", "89:;<=>?89", "@ABCDEFG@A"]
    );
    // Twice the same by exclusive or
    for _ in 0..2 {
        card.write(r::DP_GUI_MASTER_CNTL, FILL & !PATTERN | XOR_PATTERN);
        card.write(r::DP_BRUSH_FRGD_CLR, 0x55);
        card.write(r::DST_Y_X, 0);
        card.write(r::DST_HEIGHT_WIDTH, yx(3, 10));
    }
    assert_eq!(card.picture(10, 1), ["0123456701"]);
}

#[test]
fn the_processor_sends_letters() {
    // Bits in lines that start with a byte, then without gaps
    for (source, words) in [
        (FROM_HOST_BYTES, [0b1010_1000_0101_0000_1111_1000, 0]),
        (FROM_HOST, [0b0010_1000_1011_1110, 0]),
    ] {
        let mut card = Setup::with_picture();
        let control = NO_BRUSH | PIXELS_32 | SRC_MONO | COPY | source | PLAIN;
        card.write(r::DP_GUI_MASTER_CNTL, control);
        card.write(r::DP_SRC_FRGD_CLR, WHITE);
        card.write(r::DP_SRC_BKGD_CLR, A);
        card.write(r::DST_Y_X, 0);
        card.write(r::DST_HEIGHT_WIDTH, yx(3, 5));
        card.write(r::HOST_DATA0, words[0]);
        card.write(r::HOST_DATA_LAST, words[1]);
        let picture = card.picture(6, 3);
        if source == FROM_HOST_BYTES {
            assert_eq!(picture, ["#####.", "a#a#a.", "#a#a#."]);
        } else {
            assert_eq!(picture[..2], ["#a###.", "##aaa."]);
        }
        // Nothing takes more.
        card.write(r::HOST_DATA0, u32::MAX);
        assert_eq!(card.picture(6, 3), picture);
    }
}

/// ATI's OpenGL for Mac OS 9 does not say in which direction its textures come, also
/// when the last copy ran backwards.
#[test]
fn what_the_processor_sends_comes_forward() {
    for direction in 0..4 {
        let mut card = Setup::with_picture();
        card.write(r::DP_CNTL, direction);
        let control = NO_BRUSH | PIXELS_32 | SRC_COLOR | COPY | FROM_HOST | PLAIN;
        card.write(r::DP_GUI_MASTER_CNTL, control);
        card.write(r::DST_Y_X, yx(2, 4));
        card.write(r::DST_HEIGHT_WIDTH, yx(2, 2));
        for word in 1..=4 {
            card.write(r::HOST_DATA0, word);
        }
        let pixels = [(4, 2), (5, 2), (4, 3), (5, 3)].map(|(x, y)| card.pixel(x, y));
        assert_eq!(pixels, [1, 2, 3, 4], "{direction}");
    }
}

#[test]
fn the_processor_sends_colors() {
    let mut card = Setup::with_picture();
    let control = NO_BRUSH | PIXELS_16 | SRC_COLOR | COPY | FROM_HOST | PLAIN;
    card.write(r::DP_GUI_MASTER_CNTL, control | CLIP_GIVEN);
    card.write(r::SC_TOP_LEFT, yx(0, 1));
    card.write(r::SC_BOTTOM_RIGHT, yx(9, 3));
    // A Mac sends its pixels with this.
    card.write(r::RBBM_GUICNTL, 1);
    card.write(r::DST_Y_X, 0);
    card.write(r::DST_HEIGHT_WIDTH, yx(2, 4));
    for word in [0x0201_0403, 0x0605_0807, 0x1211_1413, 0x1615_1817] {
        card.write(r::HOST_DATA0, word);
    }
    assert_eq!(card.pixel(0, 0), 0x0102_0000);
    assert_eq!(card.pixel(1, 0), 0x0000_0708);
    assert_eq!(card.pixel(0, 1), 0x1112_0000);
    assert_eq!(card.pixel(1, 1), 0x0000_1718);
}

#[test]
fn lines_leave_out_their_end() {
    let mut card = Setup::with_picture();
    let line = |card: &mut Setup, from: [u32; 2], to: [u32; 2]| {
        card.write(r::DST_LINE_START, yx(from[1], from[0]));
        card.write(r::DST_LINE_END, yx(to[1], to[0]));
    };
    card.write(r::DP_GUI_MASTER_CNTL, FILL);
    card.write(r::DP_BRUSH_FRGD_CLR, WHITE);
    line(&mut card, [0, 0], [6, 3]);
    line(&mut card, [6, 0], [6, 3]);
    line(&mut card, [2, 3], [0, 3]);
    line(&mut card, [4, 3], [4, 3]);
    let expected = ["##....#", "..##..#", "....###", ".##...."];
    assert_eq!(card.picture(7, 4), expected);
    // Dashes: the pattern goes on from one line to the next.
    let mut card = Setup::with_picture();
    card.write(
        r::DP_GUI_MASTER_CNTL,
        FILL & !SOLID | LINE_BRUSH | LOWEST_FIRST,
    );
    card.write(r::DP_BRUSH_FRGD_CLR, WHITE);
    card.write(r::DP_BRUSH_BKGD_CLR, A);
    card.write(r::BRUSH_DATA0, 0x3333_3333);
    line(&mut card, [0, 0], [5, 0]);
    line(&mut card, [0, 1], [5, 1]);
    assert_eq!(card.picture(6, 2), ["##aa#.", "#aa##."]);
}

#[test]
fn packets_do_the_same() {
    let mut card = Setup::with_picture();
    card.command(0x9a, &[FILL, WHITE, yx(1, 0), yx(2, 1), yx(0, 1), yx(1, 1)]);
    assert_eq!(card.picture(4, 2), [".##.", "#..."]);
    card.command(0x91, &[FILL, A, yx(2, 0), yx(4, 2)]);
    assert_eq!(card.picture(4, 4), [".##.", "#...", "aa..", "aa.."]);
    let copy = PIXELS_32 | SRC_COLOR | COPY | FROM_MEMORY | PLAIN | NO_BRUSH;
    // Down by one line, over itself
    card.command(0x92, &[copy, yx(0, 0), yx(0, 1), yx(4, 3)]);
    assert_eq!(card.picture(4, 4), [".##.", ".##.", "#...", "aa.."]);
    card.command(
        0x9c,
        &[
            copy & !PLAIN,
            1 << 24 | 4,
            0,
            0,
            yx(0, 0),
            yx(0, 3),
            yx(4, 1),
        ],
    );
    assert_eq!(card.picture(4, 4)[3], "a##.");
    // The same settings go on without the highest bit. Leopard moves windows
    // like this.
    let one = yx(1, 1);
    card.command(0x1b, &[yx(1, 0), yx(3, 0), one]);
    card.command(0x1b, &[yx(1, 0), yx(3, 1), one, yx(0, 2), yx(2, 2), one]);
    assert_eq!(card.picture(4, 4), [".###", ".###", "#.#.", "a##."]);
    assert_eq!(card.host.events, []);

    let mut card = Setup::with_picture();
    let letters = PIXELS_32 | SRC_MONO_CLEAR | COPY | FROM_HOST_BYTES | PLAIN | NO_BRUSH;
    let letter = 0b1010_0000_0100_0000_1010_0000;
    card.command(
        0x94,
        &[
            letters,
            WHITE,
            0,
            yx(0, 0),
            yx(3, 3),
            1,
            letter,
            yx(0, 4),
            yx(3, 3),
            1,
            letter,
        ],
    );
    card.command(0x19, &[yx(1, 8), yx(1, 3), 0xe0]);
    let expected = ["#.#.#.#....", ".#...#..###", "#.#.#.#...."];
    assert_eq!(card.picture(11, 3), expected);

    // Mac OS 9 sends its pixels with their highest byte first, and says so.
    let mut card = Setup::with_picture();
    let colors = PIXELS_32 | SRC_COLOR | COPY | FROM_HOST | PLAIN | NO_BRUSH;
    card.write(r::RBBM_GUICNTL, 2);
    let pixels = [0x3322_1100, 0x7766_5544];
    let picture = [colors, 0, 0, yx(0, 0), yx(1, 2), 2, pixels[0], pixels[1]];
    card.command(0x94, &picture);
    assert_eq!(card.pixel(0, 0), 0x0011_2233);
    assert_eq!(card.pixel(1, 0), 0x4455_6677);

    let mut card = Setup::with_picture();
    card.command(0x95, &[FILL, WHITE, yx(0, 0), yx(0, 3), yx(2, 3), yx(2, 0)]);
    assert_eq!(card.picture(5, 3), ["####.", "...#.", ".###."]);
    let scans = [1, 2, yx(1, 0), yx(2, 0), yx(5, 4)];
    card.command(0x98, &[&[FILL, A], &scans[..]].concat());
    card.command(0x1e, &[yx(0, 0), yx(2, 1)]);
    card.command(0x1d, &[yx(3, 1), yx(9, 0)]);
    assert_eq!(card.picture(5, 3), ["aa##a", "a..#.", ".###."]);
    assert_eq!(card.host.events, []);

    card.command(0x92, &[copy, 0, 0]);
    let short = Event::Broken(Broken::ShortPacket { opcode: 0x92 });
    assert_eq!(card.host.events, [short]);
}

/// A packet whose work takes several goes
fn with_much_to_do() -> Setup {
    let mut card = Setup::with_picture();
    let mut body = vec![FILL, WHITE];
    for n in 0..40 {
        body.extend([yx(n, 0), yx(0x1fff, 0x1ff)]);
    }
    card.command(0x9a, &body);
    card
}

#[test]
fn long_work_has_breaks_and_can_be_saved() {
    let mut card = with_much_to_do();
    assert_eq!(card.read(r::RBBM_STATUS) >> 31, 1);
    let mut other = Setup {
        radeon: Radeon::new(1 << 18),
        ..Setup::default()
    };
    let memory = all(&card.radeon);
    other.radeon.memory().store(0, &memory);
    transfer(&card.radeon, &mut other.radeon);
    for card in [&mut card, &mut other] {
        let mut goes = 0;
        while let Some(now) = card.radeon.deadline() {
            card.now = now;
            card.radeon.update(now, &mut card.host);
            goes += 1;
            assert!(goes < 100);
        }
        assert!(goes > 1);
        assert_eq!(card.read(r::RBBM_STATUS), 64);
    }
    assert!(all(&card.radeon) == all(&other.radeon));
    // A reset forgets the work.
    let mut card = with_much_to_do();
    card.write(r::RBBM_SOFT_RESET, 1 << 5);
    assert_eq!(card.radeon.deadline(), None);
}

/// One rectangle can have as much work as many packets.
#[test]
fn large_rectangles_have_breaks() {
    // As long as lines can be here
    const LONG: u32 = 255 * 64;
    const LINES: u32 = 4096;
    let picture = |line: u32| [line as u8, (line >> 8) as u8, 7, 9];
    let new = || {
        let mut card = Setup {
            radeon: Radeon::new((LONG * LINES).next_multiple_of(1 << 20)),
            ..Setup::with_picture()
        };
        card.write(r::DEFAULT_OFFSET, surface(0, LONG));
        card.write(r::DEFAULT_SC_BOTTOM_RIGHT, 0x1fff_1fff);
        for line in 0..LINES {
            let pixels = picture(line).repeat(LONG as usize / 4);
            card.radeon.memory().store(line * LONG, &pixels);
        }
        card
    };
    let finish = |card: &mut Setup| {
        let mut goes = 0;
        while let Some(now) = card.radeon.deadline() {
            card.now = now;
            card.radeon.update(now, &mut card.host);
            goes += 1;
        }
        goes
    };
    let line = |card: &Setup, line: u32| {
        let pixels = bytes(&card.radeon, line * LONG, LONG as usize);
        let first = [pixels[0], pixels[1], pixels[2], pixels[3]];
        assert!(pixels.chunks(4).all(|pixel| pixel == first), "line {line}");
        first
    };
    let everything = yx(LONG / 4, 0x3fff);

    // Each line exactly once, or it would be as before
    let mut card = new();
    card.write(r::DP_GUI_MASTER_CNTL, FILL & !PATTERN | XOR_PATTERN);
    card.write(r::DP_BRUSH_FRGD_CLR, u32::MAX);
    card.write(r::DST_Y_X, 0);
    card.write(r::DST_WIDTH_HEIGHT, everything);
    let mut other = Setup {
        radeon: Radeon::new((LONG * LINES).next_multiple_of(1 << 20)),
        ..Setup::default()
    };
    other.radeon.memory().store(0, &all(&card.radeon));
    transfer(&card.radeon, &mut other.radeon);
    for card in [&mut card, &mut other] {
        // 8191 lines are visible, with 1021 units of work each. A go has 2^21, and the
        // access that started it had two.
        assert_eq!(finish(card), 2);
        for n in 0..LINES {
            assert_eq!(line(card, n), picture(n).map(|byte| !byte));
        }
    }

    // Each line together with the one below or above, which must not have changed yet.
    // Two goes are enough.
    for upwards in [false, true] {
        let mut card = new();
        let control = FILL & !PATTERN & !SOLID | NO_BRUSH | XOR_SOURCE | FROM_MEMORY;
        card.write(r::DP_GUI_MASTER_CNTL, control);
        let [from, to] = if upwards {
            card.write(r::DP_CNTL, 1);
            [LINES - 2, LINES - 1]
        } else {
            [1, 0]
        };
        card.write(r::SRC_Y_X, yx(from, 0));
        card.write(r::DST_Y_X, yx(to, 0));
        card.write(r::DST_WIDTH_HEIGHT, yx(LONG / 4, LINES - 1));
        finish(&mut card);
        for n in 0..LINES {
            let other = match upwards {
                true => n.checked_sub(1),
                false => Some(n + 1).filter(|n| *n < LINES),
            };
            let other = other.map_or([0; 4], picture);
            let expected = std::array::from_fn(|byte| picture(n)[byte] ^ other[byte]);
            assert_eq!(line(&card, n), expected, "line {n}, upwards: {upwards}");
        }
    }
}

#[test]
fn damaged_states_are_refused_or_harmless() {
    // A picture that waits for its rest
    let fresh = || Radeon::new(1 << 12);
    let mut small = Setup {
        radeon: fresh(),
        ..Setup::default()
    };
    small.write(r::DP_GUI_MASTER_CNTL, FILL & !PATTERN | FROM_HOST | COPY);
    small.write(r::DST_HEIGHT_WIDTH, yx(9, 9));
    small.write(r::HOST_DATA0, 5);
    let host = std::cell::RefCell::new(small.host);
    damage(&small.radeon, fresh, |radeon| {
        let host = &mut *host.borrow_mut();
        for _ in 0..12 {
            radeon.write_registers(r::HOST_DATA0, &[1, 2, 3, 4], 1, host);
        }
    });
}

#[test]
fn copies_from_the_bus_reach_the_card() {
    let mut card = Setup::with_picture();
    card.host.store(0x8000, &[1, 2, 3, 4]);
    card.write(r::BUS_CNTL, 0);
    // The card's memory is not at 0 here.
    card.write(r::MC_FB_LOCATION, 0x9003_9000);
    card.write(r::DEFAULT_OFFSET, surface(0x9000_0000, PITCH));
    let copy = NO_BRUSH | PIXELS_32 | SRC_COLOR | COPY | FROM_MEMORY | PLAIN;
    card.write(r::DP_GUI_MASTER_CNTL, copy | SRC_GIVEN);
    card.write(r::SRC_PITCH_OFFSET, surface(0x8000, 64));
    card.write(r::SRC_Y_X, 0);
    card.write(r::DST_Y_X, 0);
    card.write(r::DST_HEIGHT_WIDTH, yx(1, 4));
    assert_eq!([0, 1, 2, 3].map(|x| card.pixel(x, 0)), [1, 2, 3, 4]);
}

/// The way of ATI's driver for Mac OS X
#[test]
fn copies_can_swap_what_is_outside_the_card() {
    let mut card = Setup::with_picture();
    card.host.store(0x8000, &[0x0102_0304, 0x1112_1314]);
    card.write(r::BUS_CNTL, 0);
    card.write(r::MC_FB_LOCATION, 0x9003_9000);
    card.write(r::DEFAULT_OFFSET, surface(0x9000_0000, PITCH));
    card.write(r::SRC_SWAP, 2);
    let copy = |bits| NO_BRUSH | bits | SRC_COLOR | COPY | FROM_MEMORY | PLAIN;
    let mut rect = |control, from, to, tiles, x, width| {
        card.write(r::DP_GUI_MASTER_CNTL, control | SRC_GIVEN | DST_GIVEN);
        card.write(r::SRC_OFFSET, from);
        card.write(r::SRC_PITCH, 64);
        card.write(r::DST_OFFSET, to);
        card.write(r::DST_PITCH, PITCH);
        card.write(r::SRC_TILES, 0);
        card.write(r::DST_TILES, tiles);
        card.write(r::SRC_Y_X, yx(0, x));
        card.write(r::DST_Y_X, 0);
        card.write(r::DST_HEIGHT_WIDTH, yx(1, width));
        card.word_at(0)
    };
    assert_eq!(
        rect(copy(PIXELS_32), 0x8000, 0x9000_0000, 0, 0, 2),
        0x0403_0201
    );
    // Bytes from the middle of a word
    let bytes = rect(copy(PIXELS_8), 0x8000, 0x9000_0000, 0, 1, 4);
    assert_eq!(bytes, 0x1104_0302);
    // Nothing is swapped within the card.
    card.write(r::DST_SWAP, 2);
    let mut rect = |from, to, tiles| {
        card.write(
            r::DP_GUI_MASTER_CNTL,
            copy(PIXELS_32) | SRC_GIVEN | DST_GIVEN,
        );
        card.write(r::SRC_OFFSET, from);
        card.write(r::DST_OFFSET, to);
        card.write(r::DST_PITCH, PITCH);
        card.write(r::DST_TILES, tiles);
        card.write(r::SRC_Y_X, 0);
        card.write(r::DST_Y_X, 0);
        card.write(r::DST_HEIGHT_WIDTH, yx(4, 1));
    };
    rect(0x9000_0000, 0x9000_0000 + OTHER, 2);
    rect(0x9000_0000, 0x9000, 0);
    assert_eq!(card.word_at(OTHER), 0x1104_0302);
    assert_eq!(card.host.word(0x9000), 0x0203_0411);
    // Two bytes in the middle of a word. Those around stay.
    let control = copy(PIXELS_8) | SRC_GIVEN | DST_GIVEN;
    card.write(r::DP_GUI_MASTER_CNTL, control);
    card.write(r::SRC_OFFSET, 0x9000_0000 + OTHER);
    card.write(r::DST_OFFSET, 0x9000);
    card.write(r::SRC_Y_X, 0);
    card.write(r::DST_Y_X, yx(0, 1));
    card.write(r::DST_HEIGHT_WIDTH, yx(1, 2));
    assert_eq!(card.host.word(0x9000), 0x0202_0311);
    assert_eq!(card.host.notices, []);
}

#[test]
fn any_registers_are_harmless() {
    let mut card = Setup::with_picture();
    let mut random = Random(0x0dd_ba11);
    for n in 0..20_000 {
        let register = match random.next() % 4 {
            0 => 0x1400 + (random.next() & 0x3fc),
            1 => r::HOST_DATA0 + (random.next() & 0x1c),
            2 => 0x15ac + random.next() % 40 * 4,
            _ => 0x1600 + (random.next() & 0x1fc),
        };
        // Mostly small sizes, for the test's sake
        let value = match random.next() % 3 {
            0 => random.next() & 0x003f_003f,
            1 => random.next() & 0x3fff_00ff,
            _ => random.next(),
        };
        if n % 64 == 0 {
            // Otherwise, large copies take most of the time.
            card.write(r::DEFAULT_SC_BOTTOM_RIGHT, 0x0100_0100);
            card.write(r::DP_GUI_MASTER_CNTL, random.next() & !8);
        }
        card.write(register, value);
        if n % 64 < 32 {
            card.command(random.next() as u8 | 0x90, &set(value, &[register, value]));
        }
        card.host.events.clear();
    }
}

/// Each of these rectangles has 8191 lines without a visible pixel. All lines together took
/// more than five seconds, in which nothing else of the machine could go on.
#[test]
fn lines_that_nobody_sees_take_no_time() {
    const RECTANGLES: u32 = 5000;
    const COPY: u32 = 15 << 4 | 6 << 8 | 3 << 12 | 0xcc << 16 | 2 << 24;
    // No width, and a source that begins behind its end
    let empty = [0, yx(0, 0x3fff)];
    let outside = [0x1fff, 0, yx(1, 0x3fff)];
    let mut card = Setup::with_picture();
    card.write(r::DEFAULT_SC_BOTTOM_RIGHT, 0x1fff_1fff);
    let before = all(&card.radeon);
    let start = Instant::now();
    for _ in 0..20 {
        card.command(
            0x9a,
            &[&[FILL, WHITE], &empty.repeat(RECTANGLES as usize)[..]].concat(),
        );
        card.command(
            0x9b,
            &[&[COPY], &outside.repeat(RECTANGLES as usize)[..]].concat(),
        );
        while let Some(now) = card.radeon.deadline() {
            card.now = now;
            card.radeon.update(now, &mut card.host);
        }
    }
    let time = start.elapsed();
    assert!(time < Duration::from_secs(1), "{time:?}");
    assert!(all(&card.radeon) == before);
}
