//! Modes, vertical blanks, pictures and the monitor, as a driver uses them

mod bus;
mod stream;

use std::ops::Range;
use std::sync::Arc;

use bus::{Setup, hold};
use stream::{Random, set};
use vblub_ppc::Ram;
use vblub_radeon::card::{CP_IB_BASE, Event};
use vblub_radeon::device::registers as r;
use vblub_radeon::device::{
    Chip, Held, MONITOR_DESCRIPTION, Missing, Notice, Radeon, Shot, Space, clock,
};
use vblub_radeon::draw::{DrawError, Layout, MicroTiling, Swap};
use vblub_radeon::r200::registers as r200;
use vblub_radeon::tiling::Tiling;
use vblub_state::testing::{damage, transfer};

const WIDTH: u32 = 1024;
const HEIGHT: u32 = 768;
const LINES: u64 = 806;
/// A frame of the mode below: 1344 by 806 at 65 MHz
const FRAME: u64 = 1344 * LINES * 1000 / 65;
const BLANK: u32 = 1 << 0;
const PIXELS_8: u32 = 2 << 8;
const PIXELS_16: u32 = 4 << 8;
const PIXELS_32: u32 = 6 << 8;
const ON: u32 = 1 << 25 | 1 << 24;
/// In `CRTC_OFFSET_CNTL`: another picture does not wait for the vertical blank.
const FLIP_AT_LINE: u32 = 1 << 16;

fn write_clock(card: &mut Setup, n: u32, value: u32) {
    let index = card.read(r::CLOCK_CNTL_INDEX);
    // Only the byte with the number, like the X driver
    card.write_bytes(r::CLOCK_CNTL_INDEX, &[(n | 1 << 7) as u8]);
    card.write(r::CLOCK_CNTL_DATA, value);
    card.write(r::CLOCK_CNTL_INDEX, index);
}

fn read_clock(card: &mut Setup, n: u32) -> u32 {
    card.write_bytes(r::CLOCK_CNTL_INDEX, &[n as u8]);
    card.read(r::CLOCK_CNTL_DATA)
}

fn small() -> Setup {
    Setup {
        radeon: Radeon::new(1 << 22),
        ..Setup::default()
    }
}

fn with_mode(format: u32) -> Setup {
    set_mode(small(), format)
}

/// Sets 1024 by 768 at 60 Hz in the order of the X driver.
fn set_mode(mut card: Setup, format: u32) -> Setup {
    card.now = 5_000;
    card.write_bytes(r::CRTC_EXT_CNTL + 1, &[7]);
    card.write(r::CRTC_GEN_CNTL, format);
    card.write(r::CRTC_H_TOTAL_DISP, (1344 / 8 - 1) | (WIDTH / 8 - 1) << 16);
    card.write(
        r::CRTC_V_TOTAL_DISP,
        (LINES as u32 - 1) | (HEIGHT - 1) << 16,
    );
    card.write(r::DISPLAY_BASE_ADDR, 0);
    card.write(r::CRTC_OFFSET, 0);
    card.write(r::CRTC_PITCH, (WIDTH / 8) | (WIDTH / 8) << 16);
    // 65 MHz = 27 MHz * 260 / 27 / 4
    write_clock(&mut card, clock::VCLK_ECP_CNTL, 0);
    card.write(r::CLOCK_CNTL_INDEX, 3 << 8);
    write_clock(&mut card, clock::PPLL_REF_DIV, 27 << 18 | 1 << 15);
    write_clock(&mut card, clock::PPLL_DIV_0 + 3, 260 | 2 << 16);
    assert_eq!(read_clock(&mut card, clock::PPLL_REF_DIV) >> 15 & 1, 0);
    write_clock(&mut card, clock::VCLK_ECP_CNTL, 3);
    card.write(r::CRTC_GEN_CNTL, format | ON);
    card.write_bytes(r::CRTC_EXT_CNTL + 1, &[0]);
    assert_eq!(card.host.notices, []);
    card
}

fn set_palette(card: &mut Setup, color: impl Fn(u32) -> u32) {
    card.write(r::PALETTE_INDEX, 0);
    for n in 0..256 {
        card.write(r::PALETTE_DATA, color(n));
    }
}

fn picture(card: &mut Setup, head: usize) -> Option<Vec<u32>> {
    let mut pixels = vec![1; 3];
    let mut shot = Shot::default();
    card.radeon.take(head, &mut shot, &mut card.host);
    let [width, height] = shot.size()?;
    assert!(shot.finish(&mut pixels));
    assert_eq!(pixels.len(), (width * height) as usize);
    Some(pixels)
}

#[test]
fn lines_and_frames_follow_the_clock() {
    let mut card = with_mode(PIXELS_32);
    let start = card.now;
    let line = |card: &mut Setup| u64::from(card.read(r::CRTC_VLINE_CRNT_VLINE) >> 16);
    for expected in [0, 1, 400, 767, 768, 805] {
        // The middle of the line
        card.now = start + FRAME * (2 * expected + 1) / (2 * LINES);
        assert_eq!(line(&mut card), expected);
        let blank = u64::from(card.read(r::CRTC_STATUS) & 1);
        assert_eq!(blank, u64::from(expected >= 768));
    }
    assert_eq!(card.read(r::CRTC_CRNT_FRAME), 1);
    assert_eq!(card.read(r::CRTC_STATUS), 3);
    card.write(r::CRTC_STATUS, 2);
    assert_eq!(card.read(r::CRTC_STATUS), 1);
    // Long afterwards, without anyone who looks in between
    card.now = start + FRAME * 1_000_000;
    assert_eq!(line(&mut card), 0);
    assert_eq!(card.read(r::CRTC_CRNT_FRAME), 1_000_000);
    assert_eq!(card.read(r::CRTC_STATUS), 2);
}

/// Each size that the monitor describes with a timing of its own, set as a driver
/// would: from the description, with the nearest clock that the card can make
#[test]
fn the_card_shows_all_sizes_of_the_monitor() {
    let first = MONITOR_DESCRIPTION[0x36..0x5a].chunks(18);
    let more = MONITOR_DESCRIPTION[0x84..0xf0].chunks(18);
    let mut sizes = vec![];
    for timing in first.chain(more).filter(|timing| timing[0] != 0) {
        let clock = u64::from(u16::from_le_bytes([timing[0], timing[1]])) * 10;
        let [[width, right], [height, below]] = [2, 5].map(|at| {
            let high = u32::from(timing[at + 2]);
            [
                u32::from(timing[at]) | (high >> 4) << 8,
                u32::from(timing[at + 1]) | (high & 15) << 8,
            ]
        });
        let (pixels, lines) = (width + right, height + below);
        let mut card = Setup {
            radeon: Radeon::new(1 << 24),
            ..Setup::default()
        };
        card.write(r::CRTC_GEN_CNTL, PIXELS_32);
        card.write(
            r::CRTC_H_TOTAL_DISP,
            (pixels / 8 - 1) | (width / 8 - 1) << 16,
        );
        card.write(r::CRTC_V_TOTAL_DISP, (lines - 1) | (height - 1) << 16);
        card.write(r::CRTC_PITCH, (width / 8) | (width / 8) << 16);
        // The oscillator of 27 MHz, by 12, times this, by 2
        let multiplier = (clock * 12 * 2 + 13_500) / 27_000;
        card.write(r::CLOCK_CNTL_INDEX, 3 << 8);
        write_clock(&mut card, clock::PPLL_REF_DIV, 12 << 18);
        let divider = multiplier as u32 | 1 << 16;
        write_clock(&mut card, clock::PPLL_DIV_0 + 3, divider);
        write_clock(&mut card, clock::VCLK_ECP_CNTL, 3);
        card.write(r::CRTC_GEN_CNTL, PIXELS_32 | ON);
        card.write(r::GEN_INT_CNTL, BLANK);
        let blank = card.radeon.deadline().unwrap();
        card.radeon.update(blank, &mut card.host);
        card.write(r::GEN_INT_STATUS, BLANK);
        let frame = card.radeon.deadline().unwrap() - blank;
        // One link of DVI is too slow for 60 Hz at the largest width.
        let expected = if width == 2560 {
            18_546_000
        } else {
            16_690_000
        };
        assert!(frame.abs_diff(expected) < 200_000, "{width} {frame}");
        // The last pixel is there as well.
        let last = (width * height - 1) * 4;
        card.radeon.memory().store(last, &[3, 2, 1, 0]);
        let shown = picture(&mut card, 0).unwrap();
        assert_eq!(shown.len(), (width * height) as usize);
        assert_eq!(shown[shown.len() - 2..], [0, 0x01_0203]);
        // So is the cursor, close to the right edge.
        card.write(r::CRTC_GEN_CNTL, PIXELS_32 | ON | 1 << 16);
        card.write(r::CUR_OFFSET, 0xf0_0000);
        card.write(r::CUR_CLR0, 0x12_3456);
        card.write(r::CUR_HORZ_VERT_POSN, (width - 8) << 16 | 5);
        let shown = picture(&mut card, 0).unwrap();
        let line = &shown[(5 * width) as usize..][..width as usize];
        let is_cursor = |x: &usize| line[*x] == 0x12_3456;
        let columns: Vec<_> = (0..width as usize).filter(is_cursor).collect();
        assert_eq!(columns, Vec::from_iter(width as usize - 8..width as usize));
        assert_eq!(card.host.notices, []);
        sizes.push([width, height]);
    }
    let expected = [
        [1024, 768],
        [1280, 800],
        [1440, 900],
        [1680, 1050],
        [1920, 1080],
        [1920, 1200],
        [1720, 720],
        [2560, 1080],
    ];
    assert_eq!(sizes, expected);
}

#[test]
fn vertical_blanks_request_interrupts() {
    let mut card = with_mode(PIXELS_32);
    let start = card.now;
    assert_eq!(card.radeon.deadline(), None);
    card.write(r::GEN_INT_CNTL, BLANK);
    for frame in 0..5 {
        let deadline = card.radeon.deadline().unwrap();
        let expected = start + frame * FRAME + FRAME * u64::from(HEIGHT) / LINES;
        assert!(deadline.abs_diff(expected) < 10, "{deadline} {expected}");
        card.radeon.update(deadline - 1, &mut card.host);
        assert!(!card.radeon.interrupt());
        card.radeon.update(deadline, &mut card.host);
        assert!(card.radeon.interrupt());
        card.now = deadline;
        assert_eq!(card.read(r::CRTC_STATUS) & 1, 1);
        assert_ne!(card.read(r::GEN_INT_STATUS) & BLANK, 0);
        card.write(r::GEN_INT_STATUS, BLANK);
        assert!(!card.radeon.interrupt());
    }
    // Nothing comes from a head that is off.
    card.write(r::CRTC_GEN_CNTL, PIXELS_32);
    assert_eq!(card.radeon.deadline(), None);
}

#[test]
fn pictures_have_colors_from_the_palette() {
    let mut card = with_mode(PIXELS_8);
    card.write_bytes(r::PALETTE_INDEX, &[1]);
    card.write(r::PALETTE_DATA, 0x0012_3456);
    card.write(r::PALETTE_30_DATA, 0x3ff << 20 | 0x200);
    card.write(r::PALETTE_INDEX, 1 << 16);
    assert_eq!(card.read(r::PALETTE_DATA), 0x0012_3456);
    assert_eq!(card.read(r::PALETTE_30_DATA), 0x3ff0_0200);
    let last = (WIDTH * HEIGHT - 1) as usize;
    card.radeon.memory().store(last as u32 - 1, &[1, 2]);
    let pixels = picture(&mut card, 0).unwrap();
    assert_eq!(pixels[last - 2..], [0, 0x0012_3456, 0x00ff_0080]);
    // The other head has its own.
    card.write(r::DAC_CNTL2, 1 << 5);
    card.write(r::PALETTE_INDEX, 1 << 16);
    assert_eq!(card.read(r::PALETTE_DATA), 0x0001_0101);
    assert_eq!(picture(&mut card, 1), None);
    // Without a picture, the monitor is black.
    card.write_bytes(r::CRTC_EXT_CNTL + 1, &[4]);
    assert!(
        picture(&mut card, 0)
            .unwrap()
            .iter()
            .all(|pixel| *pixel == 0)
    );
}

#[test]
fn a_sleeping_display_is_black() {
    let mut card = with_mode(PIXELS_32);
    card.write_memory(0, &[0x55; 64]);
    // The ROMs' programs switch nothing on. Then Leopard's driver works, lets the
    // display sleep in two steps, and wakes it.
    let steps = [
        (0x0003_4148, true),
        (0x0003_0b0d, true),
        (0x0003_0b0b, false),
        (0x0003_0b0a, false),
        (0x0003_0b0c, true),
        (0x0003_0b0d, true),
        // The other head sleeps.
        (0x0003_070a, true),
    ];
    for (control, is_shown) in steps {
        card.write(r::FP_GEN_CNTL, control);
        let first = picture(&mut card, 0).unwrap()[0];
        assert_eq!(first != 0, is_shown, "{control:#x}");
    }
}

#[test]
fn pictures_have_several_formats() {
    let mut card = with_mode(PIXELS_16);
    let bytes = [0xff, 0x07, 0x1f, 0x80];
    card.radeon.memory().store(0, &bytes);
    assert_eq!(picture(&mut card, 0).unwrap()[..2], [0x00fcf8, 0x8000f8]);
    let mut card = with_mode(3 << 8);
    card.radeon.memory().store(0, &[0x01, 0x7c]);
    assert_eq!(picture(&mut card, 0).unwrap()[0], 0xf80008);
    let mut card = with_mode(5 << 8);
    let bytes = [1, 2, 3, 4, 5, 6];
    card.radeon.memory().store(0, &bytes);
    assert_eq!(picture(&mut card, 0).unwrap()[..2], [0x030201, 0x060504]);
    let mut card = with_mode(1 << 8);
    card.radeon.memory().store(0, &[0x1f]);
    assert_eq!(picture(&mut card, 0).unwrap()[..2], [0x010101, 0x0f0f0f]);
    // Tiles, with a corner to start from: the driver draws, the head reads.
    let mut card = with_mode(PIXELS_32);
    card.write(r::DEFAULT_SC_BOTTOM_RIGHT, 0x1fff_1fff);
    card.write(r::DP_GUI_MASTER_CNTL, 0x50f0_36d2);
    card.write(r::DST_PITCH_OFFSET, (WIDTH * 4 / 64) << 22 | 1 << 30);
    card.write(r::DP_BRUSH_FRGD_CLR, 0x00ab_cdef);
    card.write(r::DST_Y_X, 21 << 16 | 40);
    card.write(r::DST_HEIGHT_WIDTH, 1 << 16 | 2);
    card.write(r::CRTC_OFFSET_CNTL, 1 << 15 | 1 << 9);
    card.write(r::CRTC_TILE_X0_Y0, 20 << 16 | 39);
    let pixels = picture(&mut card, 0).unwrap();
    let line = &pixels[WIDTH as usize..];
    assert_eq!(line[..4], [0, 0x00ab_cdef, 0x00ab_cdef, 0]);
    assert_eq!(pixels.iter().filter(|pixel| **pixel != 0).count(), 2);
    assert_eq!(card.host.notices, []);
    card.write(r::CRTC_GEN_CNTL, ON | 9 << 8);
    let missing = Notice::Missing(Missing::DisplayedPixels);
    assert_eq!(card.host.notices, [missing]);
    assert!(picture(&mut card, 0).is_some());
}

#[test]
fn pictures_show_all_tiles() {
    let mut card = with_mode(PIXELS_32);
    let mut random = Random(0x0007_11e5);
    let contents: Vec<_> = (0..1 << 22).map(|_| random.next() as u8).collect();
    card.write_memory(0, &contents);
    card.write(r::PALETTE_INDEX, 0);
    let palette = [(); 256].map(|()| random.next() & 0xff_ffff);
    for color in palette {
        card.write(r::PALETTE_DATA, color);
    }
    // Also a pitch that is too small, where lines go on in the next tiles
    for (tiles, pitch) in [(0, WIDTH), (1, WIDTH), (2, WIDTH), (3, WIDTH), (3, 512)] {
        let layout = (tiles & 1) << 15 | tiles >> 1 << 13;
        card.write(r::CRTC_OFFSET_CNTL, FLIP_AT_LINE | layout);
        card.write(r::CRTC_PITCH, pitch / 8);
        card.write(r::CRTC_OFFSET, 0x1000);
        let layout = Layout {
            macro_tiled: tiles & 1 != 0,
            micro_tiled: [MicroTiling::Linear, MicroTiling::Tiled][tiles as usize >> 1],
            swap: Swap::None,
        };
        let tiling = Tiling::new(layout, 4, pitch * 4);
        let pixels = picture(&mut card, 0).unwrap();
        for (n, pixel) in (0..).zip(pixels) {
            let at = 0x1000 + tiling.offset(n % WIDTH, n / WIDTH) as usize;
            let part = |lane: usize| {
                let color = palette[usize::from(contents[at + lane])];
                color & 0xff << (lane * 8)
            };
            assert_eq!(pixel, part(2) | part(1) | part(0), "{tiles} {pitch} {n}");
        }
    }
}

/// The first pixel can be anywhere in a tile, and pixels can have other sizes.
#[test]
fn pictures_begin_within_tiles() {
    let mut card = with_mode(PIXELS_8);
    let mut random = Random(0x0c0_4e55);
    let contents: Vec<_> = (0..1 << 22).map(|_| random.next() as u8).collect();
    card.write_memory(0, &contents);
    card.write(r::PALETTE_INDEX, 0);
    let palette = [(); 256].map(|()| random.next() & 0xff_ffff);
    for color in palette {
        card.write(r::PALETTE_DATA, color);
    }
    let pitch = 2 * WIDTH;
    card.write(r::CRTC_PITCH, pitch / 8);
    for (tiles, [left, top]) in [(1, [5, 3]), (2, [33, 1]), (3, [255, 17]), (3, [256, 0])] {
        card.write(
            r::CRTC_OFFSET_CNTL,
            (tiles & 1) << 15 | tiles >> 1 << 13 | 1 << 9,
        );
        card.write(r::CRTC_TILE_X0_Y0, top << 16 | left);
        let layout = Layout {
            macro_tiled: tiles & 1 != 0,
            micro_tiled: [MicroTiling::Linear, MicroTiling::Tiled][tiles as usize >> 1],
            swap: Swap::None,
        };
        let tiling = Tiling::new(layout, 1, pitch);
        let pixels = picture(&mut card, 0).unwrap();
        for (n, pixel) in (0..).zip(pixels) {
            let at = tiling.offset(left + n % WIDTH, top + n / WIDTH) as usize;
            assert_eq!(
                pixel,
                palette[usize::from(contents[at])],
                "{tiles} {left} {n}"
            );
        }
    }
}

/// A shot that is taken again and again, and one that is new each time, must show
/// the same, whoever writes in between.
#[test]
fn shots_notice_all_changes() {
    let mut card = with_mode(PIXELS_32);
    card.write(r::CRTC_OFFSET_CNTL, FLIP_AT_LINE);
    let mut random = Random(0x5407);
    let mut shot = Shot::default();
    let mut pixels = Vec::new();
    // Pages that a processor may write to without asking
    let mut pages = Vec::new();
    let mut unchanged = 0;
    for n in 0..1500 {
        let mut any = |most: u32| random.next() % most;
        for _ in 0..any(4) {
            let place = any((1 << 22) - 64);
            match any(16) {
                0 => card.write_memory(place, &[n as u8; 40]),
                // The 2D part
                1 | 2 => {
                    card.write(r::DEFAULT_SC_BOTTOM_RIGHT, 0x1fff_1fff);
                    card.write(r::DP_GUI_MASTER_CNTL, 0x50f0_36d2);
                    card.write(r::DST_PITCH_OFFSET, (WIDTH * 4 / 64) << 22);
                    card.write(r::DP_BRUSH_FRGD_CLR, any(0x100_0000));
                    card.write(r::DST_Y_X, any(700) << 16 | any(900));
                    card.write(r::DST_HEIGHT_WIDTH, any(60) << 16 | any(100));
                }
                // Somebody draws there, and may have to give it back.
                3 | 4 => hold(card.radeon.memory(), place, Held::Newer),
                5 => hold(card.radeon.memory(), place, Held::Copy),
                6 if any(4) == 0 => set_palette(&mut card, |_| 0),
                6 => {
                    card.write(r::PALETTE_INDEX, any(256));
                    card.write(r::PALETTE_DATA, any(0x100_0000));
                }
                7 | 8 => card.write(r::CUR_HORZ_VERT_POSN, any(1100) << 16 | any(800)),
                9 => card.write(r::CUR_OFFSET, any(1 << 10) << 12),
                10 if any(4) == 0 => {
                    let format = [PIXELS_8, PIXELS_16, PIXELS_32][any(3) as usize];
                    let cursor = any(2) << 16 | [0, 2][any(2) as usize] << 20;
                    card.write(r::CRTC_GEN_CNTL, ON | format | cursor | any(2));
                }
                10 if any(4) == 0 => {
                    let layout = any(4) << 13 | any(2) << 15;
                    card.write(r::CRTC_OFFSET_CNTL, FLIP_AT_LINE | layout);
                }
                10 if any(4) == 0 => card.write(r::CRTC_OFFSET, any(8) << 12),
                11..=13 => pages.extend(card.radeon.permits().find(place, true)),
                _ => {}
            }
            // Before the processor goes on
            if card.radeon.take_view_change() {
                pages.clear();
            }
        }
        if any(2) == 0 {
            // The order matters for who gets pixels that somebody held.
            let is_first = any(2) == 0;
            let before = is_first.then(|| picture(&mut card, 0).unwrap());
            card.radeon.take(0, &mut shot, &mut card.host);
            let old = pixels.clone();
            let is_new = shot.finish(&mut pixels);
            assert!(is_new || old == pixels, "{n}");
            unchanged += u32::from(!is_new);
            let new = before.unwrap_or_else(|| picture(&mut card, 0).unwrap());
            assert!(new == pixels, "{n}");
        }
        // It may still use its pages after a shot, until it asks again.
        if !pages.is_empty() && any(2) == 0 {
            let page = pages[any(pages.len() as u32) as usize];
            card.radeon
                .memory()
                .store(page + any(4000), &[any(256) as u8; 90]);
        }
    }
    assert!(unchanged > 50, "{unchanged}");
}

#[test]
fn shots_read_nothing_if_nothing_changes() {
    let mut card = with_mode(PIXELS_32);
    let (mut shot, mut pixels) = (Shot::default(), Vec::new());
    for _ in 0..3 {
        card.radeon.take(0, &mut shot, &mut card.host);
        shot.finish(&mut pixels);
        card.radeon.take_view_change();
    }
    // Written past all who should notice. So only what is read again shows it.
    let [first, second] = [0, 100 * WIDTH * 4];
    card.radeon.memory().store(first, &[9; 4]);
    card.radeon.memory().store(second, &[9; 4]);
    card.radeon.take(0, &mut shot, &mut card.host);
    assert!(!shot.finish(&mut pixels));
    // The cursor moves without reading the picture.
    card.write(r::CRTC_GEN_CNTL, ON | PIXELS_32 | 1 << 16);
    card.write(r::CUR_OFFSET, 0x30_0000);
    card.write(r::CUR_CLR0, 0x12_3456);
    card.write(r::CUR_HORZ_VERT_POSN, 5 << 16 | 7);
    card.radeon.take(0, &mut shot, &mut card.host);
    assert!(shot.finish(&mut pixels));
    let at = |[x, y]: [u32; 2]| (y * WIDTH + x) as usize;
    assert_eq!(
        [[5, 7], [0, 0], [0, 100]].map(|place| pixels[at(place)]),
        [0x12_3456, 0, 0]
    );
    // One line changes, and only its page is read.
    card.write_memory(second + 8, &[1, 0, 0, 0]);
    card.radeon.take(0, &mut shot, &mut card.host);
    assert!(shot.finish(&mut pixels));
    assert_eq!(
        [[0, 0], [0, 100]].map(|place| pixels[at(place)]),
        [0, 0x09_0909]
    );
}

/// Games fade to black while they change the screen, and the system draws on.
/// Nobody has to finish that for a picture that is black anyway.
#[test]
fn black_pictures_do_not_ask_for_what_is_drawn() {
    let mut card = with_mode(PIXELS_32);
    let (mut shot, mut pixels) = (Shot::default(), Vec::new());
    let mut take = |card: &mut Setup| {
        card.radeon.take(0, &mut shot, &mut card.host);
        shot.finish(&mut pixels);
        pixels.clone()
    };
    card.write_memory(0, &[5; 4096]);
    assert_eq!(take(&mut card)[..2], [0x05_0505; 2]);
    set_palette(&mut card, |_| 0);
    hold(card.radeon.memory(), 0, Held::Newer);
    card.host.settled.clear();
    assert!(take(&mut card).iter().all(|&pixel| pixel == 0));
    assert_eq!(card.host.settled, []);
    // The colors come back, and nothing else happens.
    set_palette(&mut card, |n| n * 0x01_0101);
    assert_eq!(take(&mut card)[..2], [0x07_0707; 2]);
    assert_ne!(card.host.settled, []);
    // One color is enough, even one that nothing has.
    set_palette(&mut card, |n| u32::from(n == 200));
    hold(card.radeon.memory(), 0, Held::Newer);
    card.host.settled.clear();
    take(&mut card);
    assert_ne!(card.host.settled, []);
}

#[test]
fn cursors_lie_over_the_picture() {
    let mut card = with_mode(PIXELS_32);
    let store = |card: &mut Setup, at: usize, bytes: &[u8]| {
        card.radeon.memory().store(at as u32, bytes);
    };
    let at = |pixels: &[u32], x: u32, y: u32| pixels[(y * WIDTH + x) as usize];
    for y in 0..20 {
        for x in 0..80 {
            store(&mut card, ((y * WIDTH + x) * 4) as usize, &[100; 4]);
        }
    }
    const CURSOR: usize = 0x32_0000;
    store(&mut card, CURSOR, &[0, 0, 200, 255, 0, 50, 0, 128]);
    store(&mut card, CURSOR + 256 + 8, &[1, 2, 3, 255]);
    card.write(r::CRTC_GEN_CNTL, PIXELS_32 | ON | 1 << 16 | 2 << 20);
    card.write(r::CUR_HORZ_VERT_OFF, 1 << 31);
    card.write(r::CUR_HORZ_VERT_POSN, 1 << 31 | 10 << 16 | 5);
    card.write(r::CUR_OFFSET, CURSOR as u32);
    let pixels = picture(&mut card, 0).unwrap();
    assert_eq!(at(&pixels, 10, 5), 0x00c8_0000);
    assert_eq!(at(&pixels, 11, 5), 0x0032_6432);
    assert_eq!(at(&pixels, 12, 5), 0x0064_6464);
    assert_eq!(at(&pixels, 12, 6), 0x0003_0201);
    // One bit says whether the screen stays, and the color inverts it: the screen, a
    // white pixel, the screen inverted, and a color
    let colors = [
        0, 0, 0, 128, 255, 255, 255, 0, 255, 255, 255, 128, 3, 2, 1, 0,
    ];
    store(&mut card, CURSOR + 1024, &colors);
    card.write(r::CRTC_GEN_CNTL, PIXELS_32 | ON | 1 << 16 | 1 << 20);
    card.write(r::CUR_OFFSET, CURSOR as u32 + 1024);
    let pixels = picture(&mut card, 0).unwrap();
    let found = [10, 11, 12, 13].map(|x| at(&pixels, x, 5));
    assert_eq!(found, [0x64_6464, 0xff_ffff, 0x9b_9b9b, 0x01_0203]);
    assert_eq!(card.host.notices, []);
    // Colors that are not multiplied by their opacity: one that is not seen, a half
    // and a whole one
    let colors = [6, 7, 8, 0, 0, 200, 0, 128, 0, 0, 200, 255];
    store(&mut card, CURSOR + 512, &colors);
    card.write(r::CRTC_GEN_CNTL, PIXELS_32 | ON | 1 << 16 | 3 << 20);
    card.write(r::CUR_OFFSET, CURSOR as u32 + 512);
    let pixels = picture(&mut card, 0).unwrap();
    let expected = [0x64_6464, 0x32_9632, 0xc8_0000];
    assert_eq!([10, 11, 12].map(|x| at(&pixels, x, 5)), expected);
    card.write(r::CRTC_GEN_CNTL, PIXELS_32 | ON | 1 << 16 | 2 << 20);
    // Partly beyond the left and the upper edge
    card.write(r::CUR_HORZ_VERT_OFF, 1 << 31 | 2 << 16 | 1);
    card.write(r::CUR_HORZ_VERT_POSN, 1 << 31);
    card.write(r::CUR_OFFSET, CURSOR as u32 + 256);
    let pixels = picture(&mut card, 0).unwrap();
    assert_eq!(at(&pixels, 0, 0), 0x0003_0201);
    // Two colors, and one that inverts
    store(
        &mut card,
        CURSOR,
        &[0b0011_1111, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff],
    );
    store(&mut card, CURSOR + 8, &[0b0101_0000, 0, 0, 0, 0, 0, 0, 0]);
    card.write(r::CRTC_GEN_CNTL, PIXELS_32 | ON | 1 << 16);
    card.write(r::CUR_CLR0, 0x0011_1111);
    card.write(r::CUR_CLR1, 0x0022_2222);
    card.write(r::CUR_HORZ_VERT_OFF, 0);
    card.write(r::CUR_OFFSET, CURSOR as u32);
    let pixels = picture(&mut card, 0).unwrap();
    let expected = [0x11_1111, 0x22_2222, 0x64_6464, 0x9b_9b9b, 0x64_6464];
    assert_eq!(pixels[..5], expected);
    // Beyond all edges
    card.write(r::CUR_HORZ_VERT_POSN, 0x07ff_07ff);
    picture(&mut card, 0).unwrap();
}

/// Lets the processor write commands, which wait like those of the ring.
fn command(card: &mut Setup, words: &[u32]) {
    card.host.store(0x4000, words);
    card.write(r::BUS_CNTL, 0);
    card.write(r::CP_RB_BASE, 0x8000_4000);
    // Without reports of the read pointer, which would go to the picture
    card.write(r::CP_RB_CNTL, 1 << 31 | 1 << 27 | 9);
    card.write(r::CP_RB_RPTR_WR, 0);
    card.write(r::CP_CSQ_CNTL, 2 << 28);
    card.write(r::MC_AGP_LOCATION, 0x800f_8000);
    card.write(r::AGP_BASE, 0x8000_0000);
    card.write(r::CP_RB_WPTR, words.len() as u32);
}

/// Writes commands like the driver in Mac OS X 10.2.
fn push(card: &mut Setup, words: &[u32]) {
    for (n, word) in (0..).zip(words) {
        card.write(0x1000 + n * 4, *word);
    }
}

#[test]
fn flips_wait_for_the_vertical_blank() {
    let mut card = with_mode(PIXELS_32);
    card.radeon.memory().store(0x30_0000, &[7]);
    let first = |card: &mut Setup| picture(card, 0).unwrap()[0];
    let commands = [
        set(r::CRTC_OFFSET, &[0x30_0000]),
        set(r::WAIT_UNTIL, &[1]),
        set(r::SCRATCH_REG0, &[1]),
    ];
    command(&mut card, &commands.concat());
    assert_eq!(first(&mut card), 0);
    assert_eq!(card.read(r::CRTC_OFFSET), 1 << 30 | 0x30_0000);
    assert_eq!(card.read(r::SCRATCH_REG0), 0);
    assert_eq!(card.read(r::RBBM_STATUS) >> 31, 1);
    // ATI's driver for Mac OS 9 looks here whether both engines are idle.
    assert_eq!(card.read(r::WAIT_UNTIL) >> 16 & 3, 0);
    let blank = card.radeon.deadline().unwrap();
    assert!(blank > card.now + FRAME / 2);
    card.now = blank;
    card.radeon.update(blank, &mut card.host);
    assert_eq!(first(&mut card), 7);
    assert_eq!(card.read(r::CRTC_OFFSET), 0x30_0000);
    assert_eq!(card.read(r::SCRATCH_REG0), 1);
    assert_eq!(card.read(r::WAIT_UNTIL) >> 16 & 3, 3);
    assert_eq!(card.radeon.deadline(), None);
}

#[test]
fn flips_at_a_line_do_not_wait() {
    let mut card = with_mode(PIXELS_32);
    card.radeon.memory().store(0x30_0000, &[7]);
    // What ATI's driver for Mac OS 9 writes if a game does not want to wait
    card.write(r::CRTC_OFFSET_CNTL, FLIP_AT_LINE);
    let commands = [
        set(r::CRTC_OFFSET, &[0x30_0000]),
        set(r::WAIT_UNTIL, &[1]),
        set(r::SCRATCH_REG0, &[1]),
    ];
    command(&mut card, &commands.concat());
    assert_eq!(picture(&mut card, 0).unwrap()[0], 7);
    assert_eq!(card.read(r::CRTC_OFFSET), 0x30_0000);
    assert_eq!(card.read(r::SCRATCH_REG0), 1);
    assert_eq!(card.radeon.deadline(), None);
}

#[test]
fn commands_wait_for_lines() {
    // Outside of 100 to 199, or within
    for (inside, start_line, expected) in [
        (false, 150, 200),
        (false, 50, 50),
        (true, 50, 100),
        (true, 150, 150),
        (true, 300, 100),
    ] {
        let mut card = with_mode(PIXELS_32);
        let start = card.now;
        card.now = start + FRAME * (2 * start_line + 1) / (2 * LINES);
        let mode = if inside { 0 } else { 1 << 15 };
        let commands = [
            set(r::CRTC_GUI_TRIG_VLINE, &[100 | 199 << 16 | mode]),
            set(r::WAIT_UNTIL, &[1 << 3]),
            set(r::SCRATCH_REG0, &[1]),
        ];
        command(&mut card, &commands.concat());
        let waits = start_line != expected;
        assert_eq!(card.read(r::SCRATCH_REG0), u32::from(!waits));
        if let Some(deadline) = card.radeon.deadline() {
            assert!(waits);
            card.now = deadline;
            assert_eq!(card.read(r::SCRATCH_REG0), 1);
        }
        let line = card.read(r::CRTC_VLINE_CRNT_VLINE) >> 16;
        assert_eq!(u64::from(line), expected);
    }
    // A head that is off cannot hold up anything, also not later.
    let mut card = with_mode(PIXELS_32);
    let commands = [
        set(r::CRTC_GUI_TRIG_VLINE, &[100 | 199 << 16]),
        set(r::WAIT_UNTIL, &[1 << 3]),
        set(r::SCRATCH_REG0, &[1]),
    ];
    command(&mut card, &commands.concat());
    assert_eq!(card.read(r::SCRATCH_REG0), 0);
    card.write(r::CRTC_GEN_CNTL, 0);
    assert_eq!(card.read(r::SCRATCH_REG0), 1);
}

/// ATI's driver for Mac OS X 10.2 writes all commands for a Radeon 9000 itself,
/// and goes on while they wait for the screen.
#[test]
fn commands_from_the_processor_wait_in_their_order() {
    const BUFFERS: [u32; 3] = [0x4000, 0x5000, 0x6000];
    let mut card = with_mode(PIXELS_32);
    command(&mut card, &[]);
    card.write(r::CP_CSQ_CNTL, 1 << 28);
    let buffers = [
        [
            set(r::CRTC_GUI_TRIG_VLINE, &[100 | 199 << 16]),
            set(r::WAIT_UNTIL, &[1 << 3]),
            set(r::SCRATCH_REG0, &[1]),
        ]
        .concat(),
        set(r::SCRATCH_REG0, &[2]),
        set(r::SCRATCH_REG1, &[3]),
    ];
    for (at, words) in BUFFERS.into_iter().zip(&buffers) {
        card.host.store(at, words);
        let start = [0x8000_0000 + at, words.len() as u32];
        push(&mut card, &set(CP_IB_BASE, &start));
    }
    let scratch = |card: &mut Setup| [r::SCRATCH_REG0, r::SCRATCH_REG1].map(|n| card.read(n));
    assert_eq!(scratch(&mut card), [0, 0]);
    // Two buffers with three words each wait.
    assert_eq!(card.read(r::CP_CSQ_CNTL) & 0xff, 64 - 6);
    let state = vblub_state::save(&card.radeon);
    vblub_state::restore(&mut card.radeon, &state).unwrap();
    card.now = card.radeon.deadline().unwrap();
    assert_eq!(scratch(&mut card), [2, 3]);
    assert_eq!(card.read(r::CP_CSQ_CNTL) & 0xff, 64);
    assert_eq!(card.host.events, []);

    // A reset forgets them.
    card.now += FRAME;
    vblub_state::restore(&mut card.radeon, &state).unwrap();
    card.write(r::RBBM_SOFT_RESET, 1);
    assert_eq!(card.read(r::CP_CSQ_CNTL) & 0xff, 64);
}

fn radeon_9000() -> Radeon {
    let bytes = 1 << 22;
    Radeon::with_memory(Chip::Rv250, Arc::new(Ram::new(bytes as usize)), bytes)
}

/// The state as the first versions wrote it: one part has the version 1, and lacks
/// these bytes of its contents.
fn as_version_1(state: &[u8], name: &str, missing: Range<usize>) -> Vec<u8> {
    /// The length of a name and the name
    fn find(state: &[u8], name: &str) -> usize {
        let start = [&[name.len() as u8], name.as_bytes()].concat();
        let mut places = state.windows(start.len());
        places.position(|part| part == start).unwrap() + start.len()
    }
    /// After the name, there are the version (16 bits) and the length (64 bits).
    fn shorten(state: &mut [u8], at: usize, count: usize) {
        let length = &mut state[at + 2..at + 10];
        let old = u64::from_le_bytes(length.try_into().unwrap());
        length.copy_from_slice(&(old - count as u64).to_le_bytes());
    }
    let mut state = state[..state.len() - 4].to_vec();
    let at = find(&state, name);
    assert!(state[at] > 1 && state[at + 1] == 0);
    state[at] = 1;
    let whole = find(&state, "radeon card");
    shorten(&mut state, at, missing.len());
    shorten(&mut state, whole, missing.len());
    state.drain(at + 10 + missing.start..at + 10 + missing.end);
    let sum = vblub_state::crc32(&state);
    state.extend(sum.to_le_bytes());
    state
}

/// A machine with a Radeon 9000 as it was saved before it had a 3D part and a queue
/// for the commands that the processor writes.
fn before_the_queue(state: &[u8]) -> Vec<u8> {
    // Two numbers, a flag and the microcode
    let queue = 4 + 4 + 1 + 256 * 8;
    let state = as_version_1(state, "radeon ring", queue..queue + 8);
    let registers = 0x32fc - 0x1c14 + 4;
    let vectors = 0x200 * 16 + 2 * 8;
    let scalars = 0x200 * 4 + 8;
    let missing = registers..registers + vectors + scalars;
    as_version_1(&state, "radeon r200", missing)
}

/// A card that got a buffer with commands from the processor, and its state
fn saved_before(commands: &[u32]) -> (Setup, Vec<u8>) {
    let card = Setup {
        radeon: radeon_9000(),
        ..Setup::default()
    };
    let mut card = set_mode(card, PIXELS_32);
    command(&mut card, &[]);
    card.write(r::CP_CSQ_CNTL, 1 << 28);
    card.host.store(0x4000, commands);
    let start = [0x8000_0000 + 0x4000, commands.len() as u32];
    push(&mut card, &set(CP_IB_BASE, &start));
    let state = vblub_state::save(&card.radeon);
    (card, state)
}

/// What a card does with new commands after it got an older state
fn goes_on(card: &mut Setup) {
    push(card, &set(r::SCRATCH_REG1, &[7]));
    assert_eq!(card.read(r::SCRATCH_REG1), 7);
    assert_eq!(card.read(r::CP_CSQ_CNTL) & 0xff, 64);
    assert_eq!(card.host.events, []);
}

#[test]
fn machines_from_before_the_queue_go_on() {
    let (mut card, state) = saved_before(&set(r::SCRATCH_REG0, &[1]));
    card.radeon = radeon_9000();
    vblub_state::restore(&mut card.radeon, &before_the_queue(&state)).unwrap();
    assert_eq!(card.read(r::SCRATCH_REG0), 1);
    goes_on(&mut card);
}

/// A buffer waits for the screen.
#[test]
fn machines_from_before_the_queue_finish_what_waits() {
    let commands = [
        set(r::CRTC_GUI_TRIG_VLINE, &[100 | 199 << 16]),
        set(r::WAIT_UNTIL, &[1 << 3]),
        set(r::SCRATCH_REG0, &[1]),
    ];
    let (mut card, state) = saved_before(&commands.concat());
    card.radeon = radeon_9000();
    vblub_state::restore(&mut card.radeon, &before_the_queue(&state)).unwrap();
    assert_eq!(card.read(r::SCRATCH_REG0), 0);
    assert_eq!(card.read(r::CP_CSQ_CNTL) & 0xff, 64);
    // Now it waits in the queue.
    push(&mut card, &set(r::SCRATCH_REG1, &[2]));
    assert_eq!(card.read(r::SCRATCH_REG1), 0);
    card.now = card.radeon.deadline().unwrap();
    let scratch = [r::SCRATCH_REG0, r::SCRATCH_REG1].map(|n| card.read(n));
    assert_eq!(scratch, [1, 2]);
    goes_on(&mut card);
}

/// The arrays that exist, on the card and in the memory of the machine
#[test]
fn arrays_must_be_in_some_memory() {
    let card_bytes = 1 << 22;
    let host_bytes = bus::HOST_BYTES as u32;
    for (address, stride, count, exists) in [
        (0, 4, 4, true),
        (card_bytes - 64, 4, 4, true),
        (card_bytes - 60, 4, 4, false),
        (card_bytes - 64, 5, 4, false),
        (card_bytes - 64, 4, 5, false),
        (0, 127, 0xffff, false),
        (0x8000_0000 + host_bytes - 64, 4, 4, true),
        (0x8000_0000 + host_bytes - 60, 4, 4, false),
        (0x8000_0000 + host_bytes - 64, 4, 5, false),
        (!0xf, 4, 4, false),
    ] {
        let radeon = radeon_9000();
        let mut card = set_mode(
            Setup {
                radeon,
                ..Setup::default()
            },
            PIXELS_32,
        );
        command(&mut card, &[]);
        card.write(r::CP_CSQ_CNTL, 1 << 28);
        // Fixed vertices with only a position, for which everything else is as after
        // a reset
        push(&mut card, &set(r200::SE_VAP_CNTL, &[1]));
        push(&mut card, &set(r200::SE_VTX_FMT_0, &[3, 0]));
        let arrays = [1, 4 | stride << 8, address];
        push(&mut card, &set(r200::SE_VTX_NUM_ARRAYS, &arrays));
        push(&mut card, &stream::operation(0x34, &[count << 16 | 0xfed]));
        let missing = "vertices where there is no memory (SE_VTX_AOS_ADDR0)";
        let refused = Event::Undrawable(DrawError::Unsupported(missing));
        let is_refused = card.host.events.pop() == Some(refused);
        assert_eq!(is_refused, !exists, "{address:x} {stride} {count}");
    }
}

#[test]
fn clocks_report_that_they_are_ready() {
    let mut card = small();
    write_clock(&mut card, clock::PPLL_CNTL, 1 << 16 | 1);
    assert_eq!(read_clock(&mut card, clock::PPLL_CNTL), 1 << 16 | 1);
    assert_eq!(read_clock(&mut card, clock::CLK_PWRMGT_CNTL), 1 << 19);
    // Without permission
    card.write(r::CLOCK_CNTL_INDEX, clock::PPLL_CNTL);
    card.write(r::CLOCK_CNTL_DATA, 0);
    assert_eq!(read_clock(&mut card, clock::PPLL_CNTL), 1 << 16 | 1);
    read_clock(&mut card, 0x3f);
    let unknown = Notice::UnknownRegister {
        space: Space::Clock,
        address: 0x3f,
        written: None,
    };
    assert_eq!(card.host.notices, [unknown]);
}

/// I2C with the lines of a `GPIO_*_DDC` register
struct Lines<'a> {
    card: &'a mut Setup,
    register: u32,
}

impl Lines<'_> {
    fn drive(&mut self, data: bool, clock: bool) {
        // Zeros in the lower bits, and a one to pull down
        let value = u32::from(!data) << 16 | u32::from(!clock) << 17;
        self.card.write(self.register, value);
    }

    fn clock(&mut self, data: bool) -> bool {
        self.drive(data, false);
        self.drive(data, true);
        let value = self.card.read(self.register);
        assert_eq!(value >> 9 & 1, 1);
        self.drive(data, false);
        value >> 8 & 1 != 0
    }

    fn start(&mut self) {
        self.drive(true, false);
        self.drive(true, true);
        self.drive(false, true);
        self.drive(false, false);
    }

    fn stop(&mut self) {
        self.drive(false, false);
        self.drive(false, true);
        self.drive(true, true);
    }

    /// Returns whether someone acknowledged it.
    fn send(&mut self, byte: u8) -> bool {
        for n in (0..8).rev() {
            self.clock(byte >> n & 1 != 0);
        }
        !self.clock(true)
    }

    fn receive(&mut self, more: bool) -> u8 {
        let byte = (0..8).fold(0, |all, _| all << 1 | u8::from(self.clock(true)));
        self.clock(!more);
        byte
    }
}

#[test]
fn the_monitor_describes_itself() {
    let mut card = small();
    let mut lines = Lines {
        card: &mut card,
        register: r::GPIO_DVI_DDC,
    };
    for place in [0, 0x36] {
        lines.start();
        assert!(lines.send(0xa0));
        assert!(lines.send(place));
        lines.start();
        assert!(lines.send(0xa1));
        let count = MONITOR_DESCRIPTION.len() - place as usize;
        let bytes: Vec<_> = (1..=count).map(|n| lines.receive(n < count)).collect();
        lines.stop();
        assert_eq!(bytes, MONITOR_DESCRIPTION[place as usize..]);
    }
    // Nobody else is there.
    lines.start();
    assert!(!lines.send(0x6e));
    lines.stop();
    lines.register = r::GPIO_VGA_DDC;
    lines.start();
    assert!(!lines.send(0xa0));
    lines.stop();
    assert_ne!(card.read(r::FP_GEN_CNTL) & 1 << 8, 0);
    // The unit that does it alone finds nobody either.
    for control in [r::I2C_CNTL_0, r::DVI_I2C_CNTL_0] {
        card.write(control, 1 << 12 | 1 << 8);
        assert_eq!(card.read(control), 1 << 8 | 3);
    }
    assert_eq!(card.host.notices, []);
}

#[test]
fn the_state_can_be_saved() {
    let mut card = with_mode(PIXELS_32);
    card.write(r::GEN_INT_CNTL, BLANK);
    card.write(r::CRTC_OFFSET, 0x1000);
    card.write(r::GPIO_DVI_DDC, 1 << 16);
    let mut other = small();
    transfer(&card.radeon, &mut other.radeon);
    assert_eq!(card.radeon.deadline(), other.radeon.deadline());
    other.now = other.radeon.deadline().unwrap();
    assert_eq!(other.read(r::CRTC_OFFSET), 0x1000);
    assert!(other.radeon.interrupt());

    let mut tiny = Setup {
        radeon: Radeon::new(1 << 12),
        ..Setup::default()
    };
    tiny.write(r::CRTC_H_TOTAL_DISP, 0x0001_0001);
    tiny.write(r::CRTC_V_TOTAL_DISP, 0x0002_0003);
    tiny.write(r::CRTC_GEN_CNTL, ON | PIXELS_32 | 1 << 16);
    tiny.write(r::GEN_INT_CNTL, BLANK);
    let host = std::cell::RefCell::new(tiny.host);
    let fresh = || Radeon::new(1 << 12);
    damage(&tiny.radeon, fresh, |radeon| {
        let host = &mut *host.borrow_mut();
        for _ in 0..3 {
            if let Some(deadline) = radeon.deadline() {
                radeon.update(deadline, host);
            }
        }
        radeon.write_registers(r::GPIO_DVI_DDC, &[0; 4], u64::MAX, host);
    });
}

#[test]
fn any_registers_are_harmless() {
    let mut card = small();
    let mut random = Random(0x000c_10c5);
    for n in 0..30_000 {
        let register = match random.next() % 3 {
            0 => random.next() & 0xfc,
            1 => 0x200 + (random.next() & 0x1fc),
            _ => r::CLOCK_CNTL_INDEX,
        };
        card.write(register, random.next());
        card.read(random.next() & 0x3fc);
        // Something that is due already would be asked for again and again.
        assert!(card.radeon.deadline().is_none_or(|at| at > card.now));
        card.now += u64::from(random.next() % 10_000_000);
        if n % 500 == 0 {
            for head in 0..2 {
                let control = [r::CRTC_GEN_CNTL, r::CRTC2_GEN_CNTL][head];
                let format = 1 + random.next() % 7;
                card.write(control, ON | format << 8 | random.next() & 0x71_0000);
                picture(&mut card, head);
            }
        }
    }
}

/// Lines of tiles that begin anywhere, and whose pitch is no whole number of tiles. The
/// guest chooses all of that, and who shows the picture must not fail.
#[test]
fn any_pitch_of_tiles_is_harmless() {
    let mut card = with_mode(PIXELS_32);
    let mut random = Random(0x071c_4e55);
    let contents: Vec<_> = (0..1 << 22).map(|_| random.next() as u8).collect();
    card.write_memory(0, &contents);
    let mut shot = Shot::default();
    let mut pixels = vec![];
    for _ in 0..2000 {
        let mut any = |most: u32| random.next() % most;
        let [width, height] = [1 + any(64), 1 + any(40)];
        let pitch = width - 1 + any(40);
        let [left, top] = [any(80), any(80)];
        let (address, micro) = (any(64) << 11, any(2));
        card.write(r::CRTC_H_TOTAL_DISP, (1344 / 8 - 1) | (width - 1) << 16);
        card.write(
            r::CRTC_V_TOTAL_DISP,
            (LINES as u32 - 1) | (height - 1) << 16,
        );
        card.write(r::CRTC_PITCH, pitch);
        card.write(r::CRTC_TILE_X0_Y0, top << 16 | left);
        card.write(
            r::CRTC_OFFSET_CNTL,
            FLIP_AT_LINE | 1 << 15 | micro << 13 | 1 << 9,
        );
        card.write(r::CRTC_OFFSET, address);
        // The second time, one pixel is new.
        for _ in 0..2 {
            card.radeon.take(0, &mut shot, &mut card.host);
            shot.finish(&mut pixels);
            let layout = Layout {
                macro_tiled: true,
                micro_tiled: [MicroTiling::Linear, MicroTiling::Tiled][micro as usize],
                swap: Swap::None,
            };
            let tiling = Tiling::new(layout, 4, pitch * 8 * 4);
            let place =
                |n: u32| address + tiling.offset(left + n % (width * 8), top + n / (width * 8));
            assert_eq!(pixels.len(), (width * 8 * height) as usize);
            for (n, pixel) in (0..).zip(&pixels) {
                let expected = card.seen_by_card(place(n)) & 0xff_ffff;
                assert_eq!(*pixel, expected, "{width} {pitch} {left} {top} {n}");
            }
            // Before the processor goes on
            card.radeon.take_view_change();
            let changed = place(random.next() % (width * 8 * height));
            card.write_memory(changed, &random.next().to_le_bytes());
        }
    }
}
