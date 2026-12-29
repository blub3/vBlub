//! Pages of a Radeon's memory that a processor uses without asking, while the
//! other one changes the card.

#[path = "../../../radeon/tests/stream/mod.rs"]
mod stream;

use super::*;
use crate::{
    WatchedScreen,
    graphics::{CardMemory, CardProblem, CardRom, Painter},
};
use std::{
    cell::RefCell,
    ops::Range,
    sync::{
        Mutex, MutexGuard, PoisonError,
        atomic::Ordering::{Acquire, Release},
    },
};
use stream::{EMBEDDED, TRIANGLES, control, corner, setup, vertices};
use vblub_radeon::{
    device::{self, Held, PixelCopy, clock, registers as r},
    draw::Draw,
    r300::registers::{
        RB3D_COLOROFFSET, RB3D_COLORPITCH, SC_SCISSOR0, SC_SCISSOR1, TX_ENABLE, TX_FILTER0,
        TX_FORMAT0, TX_FORMAT1, TX_OFFSET, US_CONFIG, US_TEX_INST, VAP_PORT_DATA, VAP_VF_CNTL,
    },
};
use vblub_radeon_vulkan::{Cells, Gpu, Renderer};

const MEMORY: u32 = 0x9000_0000;
const REGISTERS: u32 = 0xa000_0000;
const CONFIG_ADDRESS: u32 = 0xf080_0000;
const CONFIG_DATA: u32 = 0xf0c0_0000;
const CARD: u32 = 1 << 16;
/// So that a test ends if the threads wait for each other
const LIMIT: Duration = Duration::from_secs(20);

/// A board with a Radeon at its place, for processors with threads. Machines
/// refuse that still, except in trials.
fn board() -> Board {
    let board = board_for_turns();
    board.use_company(Company::default());
    board
}

fn board_for_turns() -> Board {
    let mut rom = vec![0; 4096];
    rom[..2].copy_from_slice(&[0x55, 0xaa]);
    rom[0x18..0x24].copy_from_slice(b"\x1c\0\0\0PCIR\x02\x10\x44\x4e");
    let board = Board::with_radeon(1 << 20, CardRom::new(rom).unwrap());
    for (register, value) in [(0x10, MEMORY), (0x18, REGISTERS), (4, 7u32)] {
        for (address, value) in [(CONFIG_ADDRESS, CARD | register), (CONFIG_DATA, value)] {
            board.write_u32(address, value.swap_bytes()).unwrap();
        }
    }
    board
}

fn place(board: &Board, number: usize) -> Place<'_> {
    let place = Place {
        board,
        company: board.company().unwrap(),
        number,
        has_stopped: AtomicBool::new(true),
        has_announced: AtomicBool::new(false),
    };
    place.go_on();
    place
}

fn set(place: &Place, register: u32, value: u32) {
    let address = REGISTERS + register;
    place.write_u32(address, value.swap_bytes()).unwrap();
}

/// Lets a painter draw, and tells the card before where its memory is, and what a
/// draw needs.
fn prepare_draws(set: impl Fn(u32, u32)) {
    set(r::MC_FB_LOCATION, 0x07ff_0000);
    let mut packets = &setup()[..];
    while let [header, rest @ ..] = packets {
        let (values, next) = rest.split_at((header >> 16 & 0x3fff) as usize + 1);
        let step = if header >> 15 & 1 == 0 { 4 } else { 0 };
        for (n, value) in (0..).zip(values) {
            set((header & 0x1fff) * 4 + n * step, *value);
        }
        packets = next;
    }
}

fn draw(set: impl Fn(u32, u32)) {
    set(VAP_VF_CNTL, control(TRIANGLES, EMBEDDED, 3));
    for word in vertices(3) {
        set(VAP_PORT_DATA, word);
    }
}

/// Shows the start of the memory, 640 by 480 with 32 bits for each pixel.
fn show_memory(place: &Place) {
    for (register, value) in [
        (r::CRTC_H_TOTAL_DISP, 99 | 79 << 16),
        (r::CRTC_V_TOTAL_DISP, 524 | 479 << 16),
        (r::CRTC_PITCH, 80),
    ] {
        set(place, register, value);
    }
    for (n, value) in [
        (clock::PPLL_REF_DIV, 27 << 18),
        (clock::PPLL_DIV_0 + 3, 200 | 3 << 16),
        (clock::VCLK_ECP_CNTL, 3),
    ] {
        set(place, r::CLOCK_CNTL_INDEX, 3 << 8 | 1 << 7 | n);
        set(place, r::CLOCK_CNTL_DATA, value);
    }
    set(place, r::CRTC_GEN_CNTL, 1 << 25 | 6 << 8);
}

/// Who has the lock of the devices may wait until the processor stands, so that
/// one must not wait for the lock.
#[test]
fn a_page_needs_no_lock_of_the_devices() {
    let board = &board();
    let (running, is_running) = mpsc::channel();
    let (ask, may_ask) = mpsc::channel();
    let (found, is_found) = mpsc::channel();
    thread::scope(|scope| {
        scope.spawn(move || {
            let place = place(board, 1);
            running.send(()).unwrap();
            may_ask.recv().unwrap();
            let page = place.direct_page(MEMORY, true).is_some();
            // Nobody listens any more if it took too long.
            let _ = found.send(page);
        });
        is_running.recv().unwrap();
        let answer = board.hold_devices(|| {
            ask.send(()).unwrap();
            is_found.recv_timeout(LIMIT)
        });
        assert_eq!(answer, Ok(true));
    });
}

/// One processor writes a word again and again, without asking as long as it may.
/// The other lets the card exchange bytes, or puts a surface there. From then on,
/// no word may come as it was before.
#[test]
fn nobody_uses_an_old_view_of_the_memory() {
    const WORD: u32 = 0x1122_3344;
    /// Between two looks at whether somebody calls
    const WRITES: usize = 20_000;
    const ROUNDS: u32 = 200;
    // Two ways to exchange the bytes of the first page, and how to end them
    let ways = [
        (r::SURFACE_CNTL, 1 << 21),
        (r::SURFACE0_UPPER_BOUND, 0xffff),
    ];
    let board = &board();
    set(&place(board, 0), r::SURFACE0_INFO, 1 << 21);
    let is_over = &AtomicBool::new(false);
    let (direct, asked) = &<(AtomicU64, AtomicU64)>::default();
    thread::scope(|scope| {
        scope.spawn(move || {
            let place = place(board, 1);
            let mut version = place.direct_pages_version();
            let mut page = None;
            let cell = (u64::from(WORD) << 32).to_be();
            while !is_over.load(Relaxed) {
                place.go_on();
                // As the translator does it before each slice
                if place.direct_pages_version() != version {
                    version = place.direct_pages_version();
                    page = None;
                }
                page = page.or_else(|| place.direct_page(MEMORY, true));
                let Some(page) = page else {
                    place.write_u32(MEMORY, WORD).unwrap();
                    asked.fetch_add(1, Relaxed);
                    continue;
                };
                for _ in 0..WRITES {
                    page[0].store(cell, Relaxed);
                    page[1].store(cell, Relaxed);
                }
                direct.fetch_add(1, Relaxed);
            }
        });
        let end = SetAtEnd(is_over);
        let place = place(board, 0);
        let [.., (memory, _)] = board.memories();
        // The second one is only written without asking.
        let [first, second, ..] = memory.page(0).unwrap() else {
            panic!("no memory")
        };
        let wait_for = |count: &AtomicU64| {
            let (before, start) = (count.load(Relaxed), Instant::now());
            while count.load(Relaxed) == before {
                assert!(start.elapsed() < LIMIT, "the other one does not go on");
                thread::yield_now();
            }
        };
        place.stand();
        for n in 0..ROUNDS {
            let (register, value) = ways[n as usize % 2];
            wait_for(direct);
            set(&place, register, value);
            // Whatever comes now comes through the card.
            place.stand();
            first.store(0, Relaxed);
            second.store(0, Relaxed);
            for _ in 0..20 {
                wait_for(asked);
                // The card writes byte by byte.
                let seen = first.load(Relaxed).to_ne_bytes();
                let mut bytes = seen.into_iter().zip(WORD.to_le_bytes());
                assert!(
                    bytes.all(|(seen, new)| [0, new].contains(&seen)),
                    "round {n}: {seen:x?}"
                );
            }
            assert_eq!(second.load(Relaxed), 0, "round {n}: an old page");
            set(&place, register, 0);
            place.stand();
        }
        drop(end);
    });
}

const PAGE: Range<u32> = 0..4096;
/// Numbers of 64 bits in it. The first ones belong to the processor, those from
/// `DRAWN` on to the painter.
const NUMBERS: usize = 512;
const DRAWN: usize = 256;

/// Counts its draws in all of its numbers in the page, like a renderer: it reads
/// the whole page, takes its time, and writes all of it back at once, or later.
#[derive(Default)]
struct Counting {
    /// The page, if it is not read again for the next draw
    kept: Option<Vec<u8>>,
    /// Whether that is newer than the memory
    is_newer: bool,
    draws: usize,
}

impl Counting {
    /// Long enough for some writes of the other processor
    fn take_time() {
        (0..400).for_each(|_| hint::spin_loop());
    }

    fn read(memory: &device::Memory) -> Vec<u8> {
        let mut page = vec![0; PAGE.len()];
        memory.load(PAGE.start, &mut page);
        page
    }

    fn change(page: &mut [u8]) {
        for number in &mut page.as_chunks_mut().0[DRAWN..] {
            *number = (u64::from_be_bytes(*number) + 1).to_be_bytes();
        }
    }
}

impl Painter for Counting {
    fn draw(&mut self, _: &Draw, memory: &mut CardMemory) -> bool {
        let memory = memory.card();
        self.draws += 1;
        if self.draws.is_multiple_of(3) {
            // The slow way: nothing stays here.
            memory.reserve(&[(PAGE, Held::Copy)]);
            self.settle(PAGE, true, memory);
            let mut page = Self::read(memory);
            Self::change(&mut page);
            Self::take_time();
            memory.store(PAGE.start, &page);
        } else {
            memory.reserve(&[(PAGE, Held::Newer)]);
            let page = self.kept.get_or_insert_with(|| Self::read(memory));
            Self::change(page);
            Self::take_time();
            self.is_newer = true;
            memory.hold(PAGE.start, Held::Newer);
        }
        memory.end_reservation();
        true
    }

    fn settle(&mut self, _: Range<u32>, write: bool, memory: &device::Memory) -> bool {
        if let Some(page) = &self.kept
            && std::mem::take(&mut self.is_newer)
        {
            Self::take_time();
            memory.store(PAGE.start, page);
        }
        if write {
            self.kept = None;
        }
        let held = self.kept.as_ref().map_or(Held::No, |_| Held::Copy);
        memory.hold(PAGE.start, held);
        true
    }
}

/// Draws a word to the same address each time.
struct Marking(u32);

impl Painter for Marking {
    fn draw(&mut self, _: &Draw, memory: &mut CardMemory) -> bool {
        memory.write(self.0, &[1; 4]);
        true
    }
}

/// Nobody can reserve the memory of the machine. So a painter must not write back
/// there what it read before, if another processor may have changed it since.
#[test]
fn nothing_is_drawn_beside_the_card_while_others_run() {
    const START: u32 = 0x1000_0000;
    let refused = [Event::Graphics(CardProblem::DrawingBesideOthers)];
    for (address, has_threads, is_drawn) in [
        (0x8000, false, true),
        (0x8000, true, false),
        (START, true, true),
        // The first half of the word is behind the end of the card.
        (START - 2, true, false),
    ] {
        let board = if has_threads {
            board()
        } else {
            board_for_turns()
        };
        board.set_painter(Box::new(Marking(address)));
        board.write_u32(0x8000, 0).unwrap();
        // `Place` is for threads.
        let set = |register, value: u32| {
            let address = REGISTERS + register;
            if has_threads {
                set(&place(&board, 0), register, value);
            } else {
                board.write_u32(address, value.swap_bytes()).unwrap();
            }
        };
        prepare_draws(set);
        set(r::MC_FB_LOCATION, 0x17ff_1000);
        set(r::BUS_CNTL, 0);
        board.take_events();
        draw(set);
        let place = if address < START / 2 {
            address & !3
        } else {
            MEMORY
        };
        let expected = if is_drawn { 0x0101_0101 } else { 0 };
        assert_eq!(board.read_u32(place), Ok(expected), "{address:x}");
        let events = if is_drawn { &[][..] } else { &refused };
        assert_eq!(board.take_events(), events, "{address:x}");
    }
}

/// A processor that writes numbers into a page and reads them again, without asking
/// as long as it may
#[derive(Default)]
struct Writer {
    is_over: AtomicBool,
    /// The last number that is in the memory, in its upper bits
    written: AtomicU64,
    /// Rounds without asking, and numbers that it had to ask for
    direct: AtomicU64,
    asked: AtomicU64,
}

impl Writer {
    /// Panics if a number gets lost. `at` tells where in the page each of them is.
    fn write(&self, board: &Board, start: u32, at: impl Fn(usize) -> usize) {
        const NUMBERS: usize = 32;
        /// Between two looks at whether somebody calls
        const WRITES: u64 = 20;
        let place = place(board, 1);
        // The first thread must not wait for ever if this one panics.
        let _end = SetAtEnd(&self.is_over);
        let mut version = place.direct_pages_version();
        let mut page = None;
        let mut last = [0; NUMBERS];
        let mut step = 0;
        while !self.is_over.load(Relaxed) {
            step += 1;
            place.go_on();
            if place.direct_pages_version() != version {
                version = place.direct_pages_version();
                page = None;
            }
            // As the translator, which first reads and then writes
            page = page.or_else(|| place.direct_page(start, true));
            let Some(page) = page else {
                let n = step as usize % NUMBERS;
                let address = start + 8 * at(n) as u32;
                assert_eq!(place.read_u64(address), Ok(last[n]), "number {n}, asked");
                last[n] = step << 8;
                place.write_u64(address, last[n]).unwrap();
                self.asked.fetch_add(1, Relaxed);
                continue;
            };
            for part in 0..WRITES {
                for (n, last) in last.iter_mut().enumerate() {
                    let seen = u64::from_be(page[at(n)].load(Relaxed));
                    assert_eq!(seen, *last, "number {n}, direct");
                    *last = step << 8 | part;
                    page[at(n)].store(last.to_be(), Relaxed);
                }
            }
            self.written.store(step, Release);
            self.direct.fetch_add(1, Relaxed);
        }
    }

    /// Waits until it wrote without asking since `before`.
    fn wait(&self, before: u64) {
        let start = Instant::now();
        while self.direct.load(Relaxed) == before {
            assert!(!self.is_over.load(Relaxed), "the other one failed");
            assert!(start.elapsed() < LIMIT, "the other one does not go on");
            thread::yield_now();
        }
    }
}

/// Looks at the screen, which must show at least what a [`Writer`] at the start of the
/// memory had written before.
fn look(board: &Board, screen: &mut WatchedScreen, before: u64) {
    board.watch_screen(screen);
    // The low half of the first number, without its last byte
    let seen = screen.picture().pixels[1].swap_bytes() >> 8;
    assert!(u64::from(seen) >= before, "{seen} is older than {before}");
}

/// Only pages that were written are read again for the screen. So a processor that has
/// one has to forget it when somebody begins to watch it, although nothing else happens.
#[test]
fn the_screen_shows_what_others_write() {
    let board = &board();
    let writer = &Writer::default();
    show_memory(&place(board, 0));
    thread::scope(|scope| {
        scope.spawn(|| writer.write(board, MEMORY, |n| n));
        let end = SetAtEnd(&writer.is_over);
        let place = place(board, 0);
        place.stand();
        let mut screen = WatchedScreen::default();
        for _ in 0..2000 {
            writer.wait(writer.direct.load(Relaxed));
            look(board, &mut screen, writer.written.load(Acquire));
            // The next access to the card is what tells the others.
            place.read_u32(REGISTERS + r::CRTC_GEN_CNTL).unwrap();
            place.stand();
        }
        drop(end);
    });
}

/// A processor writes numbers into a page and reads them again, without asking as
/// long as it may. The other one lets a painter draw into the rest of the page, looks
/// at the screen that shows it, and puts a surface there. No number may get lost, and
/// each look has to show what was written before.
#[test]
fn draws_lose_nothing_that_others_write() {
    const ROUNDS: usize = 3000;
    let board = &board();
    board.set_painter(Box::new(Counting::default()));
    let writer = &Writer::default();
    let start = place(board, 0);
    prepare_draws(|register, value| set(&start, register, value));
    show_memory(&start);
    drop(start);
    thread::scope(|scope| {
        scope.spawn(|| writer.write(board, MEMORY, |n| n));
        let end = SetAtEnd(&writer.is_over);
        let place = place(board, 0);
        place.stand();
        let mut screen = WatchedScreen::default();
        let mut draws = 0;
        for round in 0..ROUNDS {
            // It has the page again, most times.
            if round % 4 != 0 {
                writer.wait(writer.direct.load(Relaxed));
            }
            match round % 7 {
                0 | 3 | 5 | 6 => {
                    draw(|register, value| set(&place, register, value));
                    place.stand();
                    draws += 1;
                }
                1 | 4 => {
                    let before = writer.written.load(Acquire);
                    look(board, &mut screen, before);
                }
                _ => {
                    set(&place, r::SURFACE0_UPPER_BOUND, 0xffff);
                    place.stand();
                    set(&place, r::SURFACE0_UPPER_BOUND, 0);
                    place.stand();
                }
            }
        }
        for n in DRAWN..NUMBERS {
            let address = MEMORY + 8 * n as u32;
            assert_eq!(place.read_u64(address), Ok(draws), "draws in {n}");
        }
        drop(end);
    });
    let [direct, asked] = [&writer.direct, &writer.asked].map(|count| count.load(Relaxed));
    assert!(direct > ROUNDS as u64 / 2 && asked > 0);
}

/// Draws with Vulkan, as the program does it, and counts what it reads by address.
struct Drawing(Renderer, Arc<AtomicU64>);

/// A device, if there is one. From here to its end, a test is the only one with
/// devices, for the reason that the tests of `vblub-radeon-vulkan` give.
fn gpu() -> Option<Gpu> {
    static TURN: Mutex<()> = Mutex::new(());
    thread_local! {
        static MINE: RefCell<Option<MutexGuard<'static, ()>>> = const { RefCell::new(None) };
    }
    MINE.with_borrow_mut(|mine| {
        mine.get_or_insert_with(|| TURN.lock().unwrap_or_else(PoisonError::into_inner));
    });
    let gpu = Gpu::new().expect("Vulkan is there, but does not work");
    let is_required = std::env::var_os("VBLUB_VULKAN_REQUIRED").is_some();
    assert!(gpu.is_some() || !is_required, "there is no Vulkan device");
    gpu
}

struct Card<'a, 'b, 'c>(&'a mut CardMemory<'b, 'c>, &'a AtomicU64);

impl vblub_radeon_vulkan::Memory for Card<'_, '_, '_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.1.fetch_add(1, Relaxed);
        self.0.read(address, to);
    }

    fn write(&mut self, address: u32, from: &[u8]) {
        self.0.write(address, from);
    }

    fn card(&self) -> Option<&dyn Cells> {
        Some(self.0.card())
    }

    fn version(&self) -> Option<u64> {
        Some(self.0.card().contents_version())
    }
}

impl Painter for Drawing {
    fn draw(&mut self, draw: &Draw, memory: &mut CardMemory) -> bool {
        self.0.draw(draw, &mut Card(memory, &self.1)).unwrap();
        true
    }

    fn settle(&mut self, places: Range<u32>, write: bool, memory: &device::Memory) -> bool {
        self.0.settle(places, write, memory).unwrap();
        true
    }

    fn copy(&mut self, copy: &PixelCopy, memory: &device::Memory) -> Option<bool> {
        Some(self.0.copy_pixels(copy, memory).unwrap())
    }
}

/// Lines of the pictures for the renderer, 64 pixels of 32 bits each. Nothing is drawn
/// to the pixels 32 to 39 in the middle.
const LINES: u32 = 64;
const LINE: u32 = 64 * 4;

/// One of many ways to change the picture: draws with 32 or 16 bits that stay on the
/// device, those that go through the memory, and copies. `random` chooses places and
/// colors. Each draw has two rectangles, so that it goes around the middle.
fn change_picture(way: usize, random: u32, set: impl Fn(u32, u32)) {
    let [a, b, c, d] = random.to_le_bytes().map(u32::from);
    let (left, top) = (a % 24, b % 56);
    let (right, bottom) = (left + 1 + c % 8, top + 1 + d % 8);
    if way == 3 {
        let yx = |y: u32, x: u32| (y << 16) | x;
        // 32 bits, a plain copy from and to the default surface
        set(r::DP_GUI_MASTER_CNTL, 0x52cc_36f0);
        set(r::SRC_Y_X, yx(random >> 9 & 31, 0));
        set(r::DST_Y_X, yx(top, left));
        set(r::DST_HEIGHT_WIDTH, yx(bottom - top, right - left));
        return;
    }
    let (kind, wide) = if way == 1 { (4, 2) } else { (6, 1) };
    // One column more than there are does not fit on the device.
    let columns = if way == 2 { 65 } else { 64 * wide };
    set(SC_SCISSOR1, corner(columns - 1, LINES - 1));
    set(RB3D_COLORPITCH, (64 * wide) | (kind << 21));
    let [top, bottom] = [top, bottom].map(|y| 1.0 - y as f32 / 240.0);
    let color = [a, c, d].map(|part| part as f32 / 255.0);
    set(VAP_VF_CNTL, control(TRIANGLES, EMBEDDED, 12));
    for start in [0, 40] {
        // The right one is narrow enough to fit.
        let [left, right] = [left, right].map(|x| if start == 0 { x } else { 40 + x * 3 / 4 });
        let right = right.max(left + 1);
        let [left, right] = [left, right].map(|x| (x * wide) as f32 / 320.0 - 1.0);
        for [x, y] in [
            [left, top],
            [right, top],
            [left, bottom],
            [right, top],
            [right, bottom],
            [left, bottom],
        ] {
            for value in [x, y, 0.5, 1.0, color[0], color[1], color[2], 1.0] {
                set(VAP_PORT_DATA, f32::to_bits(value));
            }
        }
    }
}

fn prepare_picture(set: impl Fn(u32, u32) + Copy) {
    prepare_draws(set);
    set(SC_SCISSOR0, corner(0, 0));
    set(RB3D_COLOROFFSET, 0);
    set(r::DEFAULT_OFFSET, (LINE / 64) << 22);
    set(r::DEFAULT_SC_BOTTOM_RIGHT, 0x1fff_1fff);
    set(r::DP_CNTL, 3);
}

/// Gives the first lines of the picture this color, which stays on the device.
fn fill_picture(color: u32, lines: u32, set: impl Fn(u32, u32)) {
    set(SC_SCISSOR1, corner(63, lines - 1));
    set(RB3D_COLORPITCH, 64 | 6 << 21);
    set(VAP_VF_CNTL, control(TRIANGLES, EMBEDDED, 3));
    let [red, green] = [color >> 8, color & 0xff].map(|part| part as f32 / 255.0);
    for [x, y] in [[-1.0, 1.0], [3.0, 1.0], [-1.0, -3.0]] {
        for value in [x, y, 0.5, 1.0, red, green, 0.0, 1.0] {
            set(VAP_PORT_DATA, f32::to_bits(value));
        }
    }
}

/// The color of the first of two pixels, as [`fill_picture`] gets it
fn color_of(pixels: u64) -> u64 {
    let [_, green, red, ..] = pixels.to_be_bytes().map(u64::from);
    red << 8 | green
}

/// The same with the real renderer. The processor writes into the middle of the lines
/// that the other one draws to. In the end, the picture is the one that comes out
/// if nobody else runs.
#[test]
fn the_renderer_loses_nothing_that_others_write() {
    const ROUNDS: usize = 3000;
    let Some(first) = gpu() else {
        return;
    };
    // Any numbers that are the same each time
    let random = |round: usize| (round as u32 + 1).wrapping_mul(0x9e37_79b1).rotate_left(13);
    let way = |round: usize| (random(round) >> 5) as usize % 4;
    let picture = |board: &Board| -> Vec<u64> {
        let places = (0..LINES).flat_map(|y| (0..LINE).step_by(8).map(move |x| y * LINE + x));
        let places = places.filter(|place| !(128..160).contains(&(place % LINE)));
        let read = |place| board.read_u64(MEMORY + place).unwrap();
        places.map(read).collect()
    };

    let alone = board_for_turns();
    alone.set_painter(Box::new(Drawing(
        Renderer::new(first).unwrap(),
        Arc::default(),
    )));
    let set_alone = |register, value: u32| {
        alone
            .write_u32(REGISTERS + register, value.swap_bytes())
            .unwrap();
    };
    prepare_picture(set_alone);
    for round in 0..ROUNDS {
        change_picture(way(round), random(round), set_alone);
    }
    let expected = picture(&alone);
    drop(alone);

    let board = &board();
    let second = gpu().expect("it was there before");
    board.set_painter(Box::new(Drawing(
        Renderer::new(second).unwrap(),
        Arc::default(),
    )));
    let writer = &Writer::default();
    let start = place(board, 0);
    prepare_picture(|register, value| set(&start, register, value));
    show_memory(&start);
    let before = start.direct_pages_version();
    drop(start);
    thread::scope(|scope| {
        // Four numbers in each of eight lines
        let at = |n: usize| (n / 4 * LINE as usize + LINE as usize / 2) / 8 + n % 4;
        scope.spawn(move || writer.write(board, MEMORY + PAGE.end, at));
        let end = SetAtEnd(&writer.is_over);
        let place = place(board, 0);
        place.stand();
        let mut screen = WatchedScreen::default();
        for round in 0..ROUNDS {
            // It has the page again, most times.
            if round % 4 != 0 {
                writer.wait(writer.direct.load(Relaxed));
            }
            if round % 5 == 0 {
                board.watch_screen(&mut screen);
            }
            change_picture(way(round), random(round), |register, value| {
                set(&place, register, value);
            });
            place.stand();
        }
        drop(end);
    });
    assert_eq!(picture(board), expected);
    let halts = board.direct_pages_version().wrapping_sub(before);
    assert!(halts > ROUNDS as u32 / 10, "only {halts} times forgotten");
}

/// Lets one processor draw one color after the other, each brighter, and then ask for
/// the first pixel. The other one only reads the pixel `at` this place, without asking as
/// soon as it may. It must never see an older color than the last one that is drawn.
/// `draw` gets the number of the round and returns its color.
fn read_what_is_drawn(at: u32, draw: impl Fn(u32, &dyn Fn(u32, u32)) -> u32) {
    const ROUNDS: u32 = 2000;
    let Some(gpu) = gpu() else {
        return;
    };
    let board = &board();
    board.set_painter(Box::new(Drawing(
        Renderer::new(gpu).unwrap(),
        Arc::default(),
    )));
    let start = place(board, 0);
    prepare_picture(|register, value| set(&start, register, value));
    drop(start);
    let is_over = &AtomicBool::new(false);
    let (drawn, seen) = &<(AtomicU64, AtomicU64)>::default();
    thread::scope(|scope| {
        scope.spawn(move || {
            let _end = SetAtEnd(is_over);
            let place = place(board, 1);
            let mut version = place.direct_pages_version();
            let mut page = None;
            while !is_over.load(Relaxed) {
                place.go_on();
                if place.direct_pages_version() != version {
                    version = place.direct_pages_version();
                    page = None;
                }
                let least = drawn.load(Acquire);
                page = page.or_else(|| place.direct_page(MEMORY + at, false));
                let Some(page) = page else {
                    continue;
                };
                let pixels = page[(at % PAGE.end / 8) as usize].load(Relaxed);
                let color = color_of(u64::from_be(pixels));
                assert!(color >= least, "{color} is older than {least}");
                seen.store(color, Release);
            }
        });
        let end = SetAtEnd(is_over);
        let place = place(board, 0);
        for round in 1..=ROUNDS {
            let color = draw(round, &|register, value| set(&place, register, value));
            // From here on, nobody has the page, and the memory is older.
            drawn.store(color.into(), Release);
            place.read_u32(MEMORY).unwrap();
            let start = Instant::now();
            while seen.load(Acquire) < color.into() {
                place.go_on();
                assert!(!is_over.load(Relaxed), "the other one failed");
                assert!(start.elapsed() < LIMIT, "the other one does not go on");
                thread::yield_now();
            }
        }
        drop(end);
    });
}

/// A page may be read again once its newest pixels are in the memory, and not before.
#[test]
fn nobody_reads_a_page_before_its_pixels_are_there() {
    // The last line comes late.
    read_what_is_drawn((LINES - 1) * LINE, |round, set| {
        fill_picture(round, LINES, set);
        round
    });
}

/// A copy from a picture that begins within this one brings this one up to date in the
/// memory before it writes to it. Nobody may use the page meanwhile: the draw after
/// that finds its lines newer already, and asks nobody.
#[test]
fn nobody_reads_a_page_between_two_changes() {
    const COPIED: u32 = 8;
    let other = LINES / 2 * LINE;
    read_what_is_drawn(0, |round, set| {
        if round == 1 {
            set(RB3D_COLOROFFSET, other);
            fill_picture(0, LINES, set);
            set(RB3D_COLOROFFSET, 0);
            set(r::SRC_PITCH_OFFSET, (LINE / 64) << 22 | other >> 10);
        }
        fill_picture(2 * round - 1, LINES, set);
        // As in `change_picture`, but from the other picture
        set(r::DP_GUI_MASTER_CNTL, 0x52cc_36f1);
        set(r::SRC_Y_X, 0);
        set(r::DST_Y_X, 0);
        set(r::DST_HEIGHT_WIDTH, COPIED << 16 | 64);
        fill_picture(2 * round, COPIED, set);
        2 * round
    });
}

/// Draws a texture of 64 by 16 pixels to the start of the target.
fn draw_texture(set: impl Fn(u32, u32)) {
    set(VAP_VF_CNTL, control(TRIANGLES, EMBEDDED, 6));
    let corners = [[0, 0], [1, 0], [0, 1], [1, 0], [1, 1], [0, 1]];
    for [u, v] in corners.map(|corner| corner.map(|n| n as f32)) {
        let [x, y] = [u * 64.0 / 320.0 - 1.0, 1.0 - v * 16.0 / 240.0];
        for value in [x, y, 0.5, 1.0, u, v, 0.0, 1.0] {
            set(VAP_PORT_DATA, value.to_bits());
        }
    }
}

/// The renderer does not read textures again that seem to stay the same. A processor
/// has the page of one and writes to it now and then. Each draw has to show what was
/// written before.
#[test]
fn no_texture_is_stale() {
    const ROUNDS: usize = 4000;
    const TEXTURE: u32 = 0x4000;
    const TARGET: u32 = 0x8_0000;
    /// Each has a line of the texture.
    const NUMBERS: u32 = 16;
    let Some(gpu) = gpu() else {
        return;
    };
    let board = &board();
    let reads = Arc::new(AtomicU64::new(0));
    let renderer = Renderer::new(gpu).unwrap();
    board.set_painter(Box::new(Drawing(renderer, reads.clone())));
    let start = place(board, 0);
    prepare_draws(|register, value| set(&start, register, value));
    for (register, value) in [
        (US_CONFIG, 1 << 3),
        (US_TEX_INST, 1 << 15),
        (TX_ENABLE, 1),
        // The nearest texel, and no others behind the edge
        (TX_FILTER0, 2 | 2 << 3 | 1 << 9 | 1 << 11),
        (TX_FORMAT0, 63 | 15 << 11),
        (TX_FORMAT1, 12 | 3 << 9 | 2 << 12 | 1 << 15),
        (TX_OFFSET, TEXTURE),
    ] {
        set(&start, register, value);
    }
    drop(start);
    let [wanted, written, direct] = &[const { AtomicU64::new(0) }; 3];
    // Also if one of them panics
    let is_over = &AtomicBool::new(false);
    thread::scope(|scope| {
        scope.spawn(move || {
            let _end = SetAtEnd(is_over);
            let place = place(board, 1);
            let mut version = place.direct_pages_version();
            let mut page = None;
            let mut step = 0;
            while !is_over.load(Relaxed) {
                place.go_on();
                if place.direct_pages_version() != version {
                    version = place.direct_pages_version();
                    page = None;
                }
                if wanted.load(Relaxed) == step {
                    thread::yield_now();
                    continue;
                }
                step += 1;
                let at = step as u32 % NUMBERS * 256;
                page = page.or_else(|| place.direct_page(MEMORY + TEXTURE, true));
                match page {
                    Some(page) => {
                        page[at as usize / 8].store(step.to_be(), Relaxed);
                        direct.fetch_add(1, Relaxed);
                    }
                    None => {
                        place.write_u64(MEMORY + TEXTURE + at, step).unwrap();
                        // For the next one, whenever that comes
                        version = place.direct_pages_version();
                        page = place.direct_page(MEMORY + TEXTURE, true);
                    }
                }
                written.store(step, Release);
            }
        });
        let end = SetAtEnd(is_over);
        let place = place(board, 0);
        for round in 0..ROUNDS {
            let random = (round as u32 + 1).wrapping_mul(0x9e37_79b1) >> 16;
            // Some at once, so that it gets the page, and then a long time none
            if round % 64 < 12 && !random.is_multiple_of(4) {
                let new = wanted.fetch_add(1, Relaxed) + 1;
                // Otherwise it writes while this one draws.
                let start = Instant::now();
                while random & 16 == 0 && written.load(Acquire) < new {
                    place.stand();
                    assert!(!is_over.load(Relaxed) && start.elapsed() < LIMIT);
                    thread::yield_now();
                }
                place.go_on();
            }
            let before = written.load(Acquire);
            draw_texture(|register, value| set(&place, register, value));
            place.stand();
            place.go_on();
            let at = before as u32 % NUMBERS * 640 * 4;
            let seen = place.read_u64(MEMORY + TARGET + at).unwrap();
            assert!(seen >= before, "{seen} is older than {before}");
        }
        drop(end);
    });
    let [direct, reads] = [direct, &*reads].map(|count| count.load(Relaxed));
    assert!(direct > 20, "only {direct} writes without asking");
    assert!(reads < ROUNDS as u64 * 3 / 4, "read {reads} times");
}

/// Processors forget their pages only if one of them was given what the card needs.
#[test]
fn draws_only_wait_for_who_has_the_page() {
    let board = &board();
    board.set_painter(Box::new(Counting::default()));
    let place = place(board, 0);
    prepare_draws(|register, value| set(&place, register, value));
    draw(|register, value| set(&place, register, value));
    place.stand();
    let version = place.direct_pages_version();
    // Newer again after each read, but nobody has a page.
    for _ in 0..4 {
        place.read_u64(MEMORY).unwrap();
        draw(|register, value| set(&place, register, value));
        place.stand();
    }
    // Another one does not matter either.
    assert!(place.direct_page(MEMORY + PAGE.end, true).is_some());
    draw(|register, value| set(&place, register, value));
    place.stand();
    assert_eq!(place.direct_pages_version(), version);
    place.write_u64(MEMORY, 1).unwrap();
    assert!(place.direct_page(MEMORY, true).is_some());
    draw(|register, value| set(&place, register, value));
    place.stand();
    assert_eq!(place.direct_pages_version(), version + 1);
}

/// Also after a panic: the other thread would go on for ever.
struct SetAtEnd<'a>(&'a AtomicBool);

impl Drop for SetAtEnd<'_> {
    fn drop(&mut self) {
        self.0.store(true, Relaxed);
    }
}
