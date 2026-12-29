//! The Radeon in the AGP slot, used like a driver uses it.

#[path = "../../radeon/tests/stream/mod.rs"]
mod stream;

use std::{
    fmt::Display,
    ops::Range,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU32, Ordering::Relaxed},
    },
};
use stream::{EMBEDDED, TRIANGLES, control, setup, vertices};
use vblub_machine::{
    CardCells, CardMemory, CardProblem, CardRom, Draw, Event, Machine, Painter, Picture,
    TIME_BASE_HZ,
};
use vblub_ppc::Bus;
use vblub_radeon::device::{Held, clock, registers as r};
use vblub_radeon::r300::registers::{RB3D_COLORPITCH, VAP_PORT_DATA, VAP_VF_CNTL};
use vblub_state::Problem;

const CONFIG_ADDRESS: u32 = 0xf080_0000;
const CONFIG_DATA: u32 = 0xf0c0_0000;
const PORTS: u32 = 0xf000_0000;
const CARD: u32 = 1 << 16;
const BRIDGE: u32 = 1 << 11;

const MEMORY: u32 = 0x9000_0000;
const REGISTERS: u32 = 0xa000_0000;
const ROM: u32 = 0xa002_0000;
const PORT: u32 = 0x1000;
const MAC_IO: u32 = 0x8000_0000;
/// The interrupt controller's register for the AGP slot
const SOURCE: u32 = MAC_IO + 0x5_0000 + 0x30 * 0x20;
const TASK_PRIORITY: u32 = MAC_IO + 0x6_0080;

const BLANK: u32 = 1;
const ROM_BYTES: usize = 0x2_0000;

fn rom() -> CardRom {
    rom_of(0x4e44)
}

/// A ROM with nothing but its header
fn rom_of(device: u16) -> CardRom {
    let mut rom = vec![0x77; ROM_BYTES];
    rom[..2].copy_from_slice(&[0x55, 0xaa]);
    rom[0x18..0x24].copy_from_slice(b"\x1c\0\0\0PCIR\x02\x10\0\0");
    rom[0x22..0x24].copy_from_slice(&device.to_le_bytes());
    CardRom::new(rom).unwrap()
}

struct Host {
    machine: Machine,
}

impl Host {
    fn new() -> Self {
        Self::with(rom())
    }

    fn with(rom: CardRom) -> Self {
        // An endless loop at the reset vector
        let mut firmware = vec![0; 0x10_0000];
        firmware[0x100..0x104].copy_from_slice(&0x4800_0000u32.to_be_bytes());
        let machine = Machine::with_radeon(1 << 20, &firmware, rom).unwrap();
        Self { machine }
    }

    /// Everything has a place, and the interrupt is enabled.
    fn ready() -> Self {
        Self::ready_with(rom())
    }

    fn ready_with(rom: CardRom) -> Self {
        let host = Self::with(rom);
        for (register, value) in [(0x10, MEMORY), (0x14, PORT), (0x18, REGISTERS), (4, 7)] {
            host.configure(CARD | register, value);
        }
        for (register, value) in [(0x10, MAC_IO), (4, 2)] {
            host.write(0xf280_0000, 1 << 23 | register);
            host.write(0xf2c0_0000, value);
        }
        // Level, priority 8, vector 0x30, for the first processor
        host.write(SOURCE, 1 << 22 | 8 << 16 | 0x30);
        host.write(SOURCE + 0x10, 1);
        host.write(TASK_PRIORITY, 0);
        host
    }

    fn write(&self, address: u32, value: u32) {
        let value = value.swap_bytes();
        self.machine.board.write_u32(address, value).unwrap();
    }

    fn read(&self, address: u32) -> u32 {
        self.machine.board.read_u32(address).unwrap().swap_bytes()
    }

    fn configure(&self, address: u32, value: u32) {
        self.write(CONFIG_ADDRESS, address);
        self.write(CONFIG_DATA, value);
    }

    fn configuration(&self, address: u32) -> u32 {
        self.write(CONFIG_ADDRESS, address);
        self.read(CONFIG_DATA)
    }

    fn set(&self, register: u32, value: u32) {
        self.write(REGISTERS + register, value);
    }

    fn get(&self, register: u32) -> u32 {
        self.read(REGISTERS + register)
    }

    /// Writes registers instead of the packets for them.
    fn run(&self, mut packets: &[u32]) {
        while let [header, rest @ ..] = packets {
            let (values, next) = rest.split_at((header >> 16 & 0x3fff) as usize + 1);
            let step = if header >> 15 & 1 == 0 { 4 } else { 0 };
            for (n, value) in (0..).zip(values) {
                self.set((header & 0x1fff) * 4 + n * step, *value);
            }
            packets = next;
        }
    }

    fn draw_triangle(&self) {
        self.set(VAP_VF_CNTL, control(TRIANGLES, EMBEDDED, 3));
        for word in vertices(3) {
            self.set(VAP_PORT_DATA, word);
        }
    }

    fn set_clock(&self, n: u32, value: u32) {
        self.set(r::CLOCK_CNTL_INDEX, 3 << 8 | 1 << 7 | n);
        self.set(r::CLOCK_CNTL_DATA, value);
    }

    /// 640 by 480 with 32 bits per pixel. The memory looks like the
    /// processor's.
    fn set_mode(&self) {
        self.set(r::SURFACE_CNTL, 1 << 21);
        self.set(r::CRTC_H_TOTAL_DISP, 99 | 79 << 16);
        self.set(r::CRTC_V_TOTAL_DISP, 524 | 479 << 16);
        self.set(r::CRTC_PITCH, 80);
        self.set_clock(clock::PPLL_REF_DIV, 27 << 18);
        self.set_clock(clock::PPLL_DIV_0 + 3, 200 | 3 << 16);
        self.set_clock(clock::VCLK_ECP_CNTL, 3);
        self.set(r::CRTC_GEN_CNTL, 1 << 25 | 6 << 8);
    }

    /// Runs a bit, and says whether the processor sees an interrupt.
    fn is_interrupted(&mut self) -> bool {
        self.machine.run(100, |_, _| {}).unwrap();
        self.machine.cpu.external_interrupt
    }

    fn picture(&self) -> Option<Picture> {
        let mut picture = Picture::default();
        let on = self.machine.board.read_screen(&mut picture);
        on.then_some(picture)
    }

    fn save(&mut self) -> Vec<u8> {
        let mut saved = Vec::new();
        self.machine.save(&mut saved).unwrap();
        saved
    }

    /// What the machine reported
    fn events(&mut self) -> Vec<Event> {
        let mut events = Vec::new();
        self.machine.run(1, |_, event| events.push(event)).unwrap();
        events
    }
}

#[test]
fn configuration_describes_the_card() {
    let host = Host::new();
    assert_eq!(host.configuration(CARD), 0x4e44_1002);
    assert_eq!(host.configuration(CARD | 8), 0x0300_0000);
    assert_eq!(host.configuration(CARD | 0x3c) >> 8 & 0xff, 1);
    // Memory of 128 MB, 256 ports, 64 KB of registers, and the ROM
    let sizes = [
        (0x10, 0xf800_0008),
        (0x14, 0xffff_ff01),
        (0x18, 0xffff_0000),
        (0x1c, 0),
        (0x30, 0xfffe_0001),
    ];
    for (register, size) in sizes {
        host.configure(CARD | register, u32::MAX);
        assert_eq!(host.configuration(CARD | register), size, "{register:#x}");
    }
    // AGP and power management for the card, AGP for the bridge
    for (device, expected) in [(CARD, vec![2, 1]), (BRIDGE, vec![2])] {
        assert_ne!(host.configuration(device | 4) >> 20 & 1, 0);
        let mut at = host.configuration(device | 0x34) & 0xff;
        let mut kinds = Vec::new();
        while at != 0 {
            let header = host.configuration(device | at);
            kinds.push(header & 0xff);
            at = header >> 8 & 0xff;
        }
        assert_eq!(kinds, expected);
    }
    // The bridge is always idle, or Darwin would wait for that forever.
    host.configure(BRIDGE | 0x98, 0);
    assert_eq!(host.configuration(BRIDGE | 0x98) & 1, 1);
    // The simple card is gone.
    host.write(0xf280_0000, 1 << 16);
    assert_eq!(host.read(0xf2c0_0000), u32::MAX);
}

#[test]
fn the_rom_decides_about_the_card() {
    let mut host = Host::with(rom_of(0x4966));
    for register in [0, 0x2c] {
        assert_eq!(host.configuration(CARD | register), 0x4966_1002);
    }
    let saved = host.save();
    let again = Host::with(rom_of(0x4966)).machine;
    again.restore(&mut &saved[..]).unwrap();
    // Not another one, which already has another number on the bus
    let result = Host::new().machine.restore(&mut &saved[..]);
    let Err(vblub_machine::RestoreError::State(error)) = result else {
        panic!("it was accepted")
    };
    assert_eq!(error.problem, Problem::Mismatch("kind of a PCI device"));
}

/// The ROM of the Radeon 9000 draws through the second view of its memory, which
/// starts where 64 MB end.
#[test]
fn both_views_of_the_memory_can_be_reached() {
    for (device, bytes) in [(0x4966, 64 << 20), (0x4e44, 128 << 20)] {
        let mut host = Host::ready_with(rom_of(device));
        let second = host.get(r::CONFIG_APER_1_BASE);
        assert_eq!(second, MEMORY + (64 << 20));
        // The second swaps the bytes of 32 bits.
        host.set(r::SURFACE_CNTL, 1 << 8 | 2 << 22);
        host.write(second + 0x100, 0x1234_5678);
        assert_eq!(host.read(second + 0x100), 0x1234_5678);
        assert_eq!(host.read(MEMORY + 0x100), 0x7856_3412);
        // As long as they lie one behind the other, there may be nothing.
        host.set(r::HOST_PATH_CNTL, 1 << 23);
        host.write(second + 0x100, 5);
        let expected = if bytes == 64 << 20 { 0 } else { 5 };
        assert_eq!(host.read(second + 0x100), expected);
        assert_eq!(host.read(MEMORY + 0x100), 0x7856_3412);
        assert!(host.machine.board.direct_page(second, false).is_none());
        assert_eq!(host.events(), []);
    }
}

#[test]
fn every_area_can_be_reached() {
    let mut host = Host::ready();
    assert_eq!(host.get(r::CONFIG_APER_0_BASE), MEMORY);
    // The card shows its AGP capability in its registers, too.
    host.configure(CARD | 0x60, 0x0100_0102);
    assert_eq!(host.get(r::AGP_COMMAND), 0x0100_0102);
    assert_eq!(host.get(r::AGP_STATUS), host.configuration(CARD | 0x5c));
    host.set(r::BIOS_0_SCRATCH, 0x1234_5678);
    let port = PORTS + PORT;
    assert_eq!(host.read(port + r::BIOS_0_SCRATCH), 0x1234_5678);
    host.write(port + r::BIOS_0_SCRATCH, 5);
    assert_eq!(host.get(r::BIOS_0_SCRATCH), 5);
    // The memory directly, and through the ports
    host.write(MEMORY + 0x100, 0xabcd);
    host.write(port + r::MM_INDEX, 1 << 31 | 0x100);
    assert_eq!(host.read(port + r::MM_DATA), 0xabcd);

    // The ROM only when it is on
    let board = &host.machine.board;
    assert_eq!(board.read_u32(ROM), Ok(0));
    host.configure(CARD | 0x30, ROM | 1);
    assert_eq!(board.read_u16(ROM), Ok(0x55aa));
    assert_eq!(board.read_u8(ROM + ROM_BYTES as u32 - 1), Ok(0x77));
    assert_eq!(board.read_u32(ROM + ROM_BYTES as u32), Ok(0));

    // Nothing without the bits in the command register
    host.configure(CARD | 4, 0);
    for address in [MEMORY, REGISTERS, ROM, port] {
        assert_eq!(host.machine.board.read_u32(address), Ok(0));
    }
    host.configure(CARD | 4, 3);
    host.events();
    host.set(0x7ffc, 1);
    let problem = CardProblem::Register {
        address: 0x7ffc,
        write: true,
    };
    assert_eq!(host.events(), [Event::Graphics(problem)]);
}

#[test]
fn pictures_and_blanks_reach_the_machine() {
    let mut host = Host::ready();
    assert_eq!(host.picture(), None);
    assert_eq!(host.machine.board.screen_size(), None);
    host.set_mode();
    host.machine
        .board
        .write_u32(MEMORY + 4 * 641, 0x0012_3456)
        .unwrap();
    let picture = host.picture().unwrap();
    assert_eq!((picture.width, picture.height), (640, 480));
    assert_eq!(picture.pixels[640..643], [0, 0x0012_3456, 0]);
    assert_eq!(host.machine.board.screen_size(), Some([640, 480]));

    assert!(!host.is_interrupted());
    host.set(r::GEN_INT_CNTL, BLANK);
    // 800 by 525 at 25 MHz: a frame takes 16.8 ms.
    let mut blanks = 0;
    for _ in 0..1000 {
        host.machine.advance_time(TIME_BASE_HZ / 10_000);
        if host.is_interrupted() {
            blanks += 1;
            host.set(r::GEN_INT_STATUS, BLANK);
            assert!(!host.is_interrupted());
        }
    }
    assert!((5..=6).contains(&blanks), "{blanks}");
}

/// Counts the draws at the start of the target, and fails after some.
struct Counter {
    left: u32,
    /// Changes when the machine lets it go
    dropped: Arc<AtomicU32>,
}

impl Painter for Counter {
    fn draw(&mut self, draw: &Draw, memory: &mut CardMemory) -> bool {
        let address = draw.targets[0].address;
        let mut count = [0; 4];
        memory.read(address, &mut count);
        memory.write(address, &(u32::from_le_bytes(count) + 1).to_le_bytes());
        self.left -= 1;
        self.left > 0
    }
}

impl Drop for Counter {
    fn drop(&mut self) {
        self.dropped.fetch_add(1, Relaxed);
    }
}

#[test]
fn draws_reach_the_screen() {
    let dropped = Arc::new(AtomicU32::new(0));
    let counter = |left| {
        Box::new(Counter {
            left,
            dropped: dropped.clone(),
        })
    };
    let mut host = Host::ready();
    host.set_mode();
    host.set(r::MC_FB_LOCATION, 0x07ff_0000);
    // Do not wait for the vertical blank.
    host.set(r::CRTC_OFFSET_CNTL, 1 << 16);
    host.set(r::CRTC_OFFSET, 0x8_0000);
    host.run(&setup());
    host.events();
    let first_pixel = |host: &Host| host.picture().unwrap().pixels[0];
    let drawing = Event::Graphics(CardProblem::Drawing);

    // Nobody draws, and the machine says so once.
    host.draw_triangle();
    host.draw_triangle();
    assert_eq!(host.events(), [drawing]);
    assert_eq!(first_pixel(&host), 0);

    host.machine.board.set_painter(counter(100));
    host.draw_triangle();
    host.draw_triangle();
    assert_eq!(first_pixel(&host), 2);

    // Another machine goes on with its own painter, until that fails.
    let new = Host::new();
    new.machine.board.set_painter(counter(2));
    let saved = host.save();
    let mut other = Host {
        machine: new.machine.restore(&mut &saved[..]).unwrap(),
    };
    assert_eq!(first_pixel(&other), 2);
    for expected in [3, 4, 4, 4] {
        other.draw_triangle();
        assert_eq!(first_pixel(&other), expected);
    }
    assert_eq!(dropped.load(Relaxed), 1);

    // The reset button does not take it away.
    host.machine.restart();
    assert_eq!(dropped.load(Relaxed), 1);
    drop(host);
    assert_eq!(dropped.load(Relaxed), 2);
    other.events();
}

/// Notes why nothing was drawn.
struct Listener(Arc<Mutex<Vec<(&'static str, String)>>>);

impl Painter for Listener {
    fn draw(&mut self, _: &Draw, _: &mut CardMemory) -> bool {
        true
    }

    fn refused(&mut self, name: &'static str, reason: &dyn Display) {
        self.0.lock().unwrap().push((name, reason.to_string()));
    }
}

#[test]
fn painters_hear_why_nothing_is_drawn() {
    let mut host = Host::ready();
    let heard = Arc::new(Mutex::new(vec![]));
    host.machine
        .board
        .set_painter(Box::new(Listener(heard.clone())));
    host.run(&setup());
    host.events();
    // There is no such format of a target.
    host.set(RB3D_COLORPITCH, 64);
    host.draw_triangle();
    host.draw_triangle();
    let bad = Event::Graphics(CardProblem::BadCommands);
    assert_eq!(host.events(), [bad]);
    let heard = heard.lock().unwrap();
    assert_eq!(heard.len(), 2);
    let (name, reason) = &heard[0];
    assert!(
        reason.contains(name) && reason.len() > name.len(),
        "{heard:?}"
    );
}

/// The bridge translates the addresses of the card's AGP area.
#[test]
fn the_card_writes_through_the_agp_table() {
    const TABLE: u32 = 0x8000;
    const PAGE: u32 = 0x3_4000;
    const AGP: u32 = 0xc000_0000;
    let host = Host::ready();
    // The second page of the AGP space
    host.write(TABLE + 4, PAGE | 1);
    host.set(r::MC_FB_LOCATION, 0x07ff_0000);
    host.set(r::MC_AGP_LOCATION, 0x13ff_1000);
    host.set(r::AGP_BASE, AGP);
    host.set(r::BUS_CNTL, 0);
    host.set(r::CP_SCRATCH_ADDR, 0x1000_1020);
    host.set(r::CP_SCRATCH_UMSK, 1);
    host.set(r::SCRATCH_REG0, 1);
    assert_eq!(host.read(PAGE + 0x20), 0);
    for (register, value) in [(0x8c, TABLE | 1), (0x90, AGP), (0x94, 0x100)] {
        host.configure(BRIDGE | register, value);
    }
    host.set(r::SCRATCH_REG0, 0x1234_5678);
    let seen = host.read(PAGE + 0x20);
    assert!([0x1234_5678, 0x7856_3412].contains(&seen), "{seen:#x}");
    // An entry that is not valid
    host.write(TABLE + 4, PAGE);
    host.set(r::SCRATCH_REG0, 7);
    assert_eq!(host.read(PAGE + 0x20), seen);
}

#[test]
fn a_saved_machine_continues() {
    let mut host = Host::ready();
    host.set_mode();
    host.set(r::GEN_INT_CNTL, BLANK);
    let board = &host.machine.board;
    // At the start and near the end of the 128 MB, through both apertures
    board.write_u32(MEMORY + 8, 0x0055_6677).unwrap();
    host.set(r::HOST_PATH_CNTL, 1 << 23);
    host.write(MEMORY + 0x7ff_fff0, 99);
    host.machine.advance_time(TIME_BASE_HZ / 100);
    let saved = host.save();
    assert!(saved.len() < 1 << 20, "{}", saved.len());

    let machine = Host::new().machine.restore(&mut &saved[..]).unwrap();
    let mut other = Host { machine };
    assert_eq!(other.picture().unwrap().pixels[2], 0x0055_6677);
    assert_eq!(other.read(MEMORY + 0x7ff_fff0), 99);
    for host in [&mut host, &mut other] {
        // The rest of a frame
        assert!(!host.is_interrupted());
        host.machine.advance_time(TIME_BASE_HZ / 100);
        assert!(host.is_interrupted());
    }
    let _ = host.read(MEMORY + 0x7ff_fff0);
    assert!(host.save() == other.save());

    // The reset button
    other.machine.restart();
    assert_eq!(other.picture(), None);
    assert_eq!(other.configuration(CARD | 0x10), 8);
}

#[test]
fn machines_with_other_cards_refuse_each_other() {
    let simple = || Machine::new(1 << 20, &[0; 4]).unwrap();
    let mut saved = Vec::new();
    simple().save(&mut saved).unwrap();
    let results = [
        Host::new().machine.restore(&mut &saved[..]),
        simple().restore(&mut &Host::new().save()[..]),
    ];
    for result in results {
        let Err(vblub_machine::RestoreError::State(error)) = result else {
            panic!("it was accepted")
        };
        assert_eq!(error.problem, Problem::Mismatch("graphics card"));
        assert!(error.to_string().contains("graphics card"), "{error}");
    }
}

/// A program that writes to the memory while it changes the order of the bytes,
/// a surface, and the place of the memory. The translator must not go on with
/// pages from before.
#[test]
fn translated_code_follows_changes_of_the_memory() {
    const CODE: u32 = 0x1000;
    const MOVED: u32 = 0xb000_0000;
    let registers = REGISTERS + r::SURFACE_CNTL;
    let bound = REGISTERS + r::SURFACE0_UPPER_BOUND;
    // Address and value of each store, all with lwz, lwz, stw
    let stores = [
        (MEMORY + 0x10, 1),
        (registers, 1 << 21),
        (MEMORY + 0x14, 2),
        (registers, 0),
        (MEMORY + 0x18, 3),
        (REGISTERS + r::SURFACE0_INFO, 1 << 21),
        (bound, 0xffff),
        (MEMORY + 0x1c, 4),
        (bound, 0),
        (MEMORY + 0x20, 5),
        (CONFIG_ADDRESS, CARD | 0x10),
        (CONFIG_DATA, MOVED),
        (MOVED + 0x24, 6),
        (CONFIG_DATA, MEMORY),
        (MEMORY + 0x28, 7),
    ];
    let mut results = Vec::new();
    for translate in [false, true] {
        let mut host = Host::ready();
        let board = &host.machine.board;
        let mut code = Vec::new();
        for (n, (address, value)) in (0..).zip(stores) {
            // Registers are little-endian.
            let is_memory = value < 8;
            let value: u32 = if is_memory { value } else { value.swap_bytes() };
            let table = 0x2000 + 8 * n;
            board.write_u32(table, address).unwrap();
            board.write_u32(table + 4, value).unwrap();
            code.extend([
                32 << 26 | 3 << 21 | table,
                32 << 26 | 4 << 21 | (table + 4),
                36 << 26 | 4 << 21 | 3 << 16,
            ]);
        }
        code.push(0x4800_0000);
        for (address, word) in (CODE..).step_by(4).zip(&code) {
            board.write_u32(address, *word).unwrap();
        }
        host.machine.cpu.pc = CODE;
        host.machine.cpu.msr = 0;
        if translate && !host.machine.use_translator().unwrap() {
            return;
        }
        host.machine.run(code.len() as u32, |_, _| {}).unwrap();
        let board = &host.machine.board;
        assert!(board.direct_page(MEMORY, true).is_some());
        let words = (0x10..0x2c).step_by(4);
        let words = words.map(|at| board.read_u32(MEMORY + at).unwrap());
        results.push(words.collect::<Vec<_>>());
    }
    let expected = [1, 2 << 24, 3, 4 << 24, 5, 6, 7];
    assert_eq!(results, [expected, expected]);
}

/// Counts draws like [`Counter`], but keeps the number until somebody needs it.
#[derive(Default)]
struct Keeper {
    count: Option<u32>,
}

impl Keeper {
    const PLACE: u32 = 0x8_0000;
}

impl Painter for Keeper {
    fn draw(&mut self, _: &Draw, memory: &mut CardMemory) -> bool {
        let mut count = [0; 4];
        let page = Self::PLACE..Self::PLACE + 1;
        memory.card().reserve(&[(page, Held::Newer)]);
        memory.card().load(Self::PLACE, &mut count);
        let old = self.count.unwrap_or(u32::from_le_bytes(count));
        self.count = Some(old + 1);
        memory.card().hold(Self::PLACE, Held::Newer);
        memory.card().end_reservation();
        true
    }

    fn settle(&mut self, _: Range<u32>, write: bool, memory: &CardCells) -> bool {
        if let Some(count) = self.count {
            memory.store(Self::PLACE, &count.to_le_bytes());
        }
        if write {
            self.count = None;
        }
        memory.hold(Self::PLACE, if write { Held::No } else { Held::Copy });
        true
    }

    fn forget(&mut self) {
        self.count = None;
    }
}

/// A program that uses pixels between draws, while the painter keeps them. The
/// translator must not go on with a page that it got before.
#[test]
fn translated_code_sees_pictures_that_a_painter_keeps() {
    const CODE: u32 = 0x1000;
    const RESULTS: u32 = 0x6000;
    const PIXEL: u32 = MEMORY + Keeper::PLACE;
    enum Step {
        Load,
        Store(u32),
        Draw,
    }
    use Step::{Draw, Load, Store};
    let steps = [
        Load,
        Draw,
        Load,
        Load,
        Store(10),
        Load,
        Draw,
        Draw,
        Load,
        Store(20),
        Store(30),
        Draw,
        Store(40),
        Draw,
        Load,
    ];
    let mut results = Vec::new();
    for translate in [false, true] {
        let mut host = Host::ready();
        host.set(r::MC_FB_LOCATION, 0x07ff_0000);
        host.run(&setup());
        host.machine.board.set_painter(Box::new(Keeper::default()));
        let board = &host.machine.board;

        // Stores of registers and pixels, both little-endian, and loads
        let mut accesses = Vec::new();
        for step in &steps {
            match step {
                Load => accesses.push((PIXEL, None)),
                Store(value) => accesses.push((PIXEL, Some(*value))),
                Draw => {
                    let start = control(TRIANGLES, EMBEDDED, 3);
                    accesses.push((REGISTERS + VAP_VF_CNTL, Some(start)));
                    let port = REGISTERS + VAP_PORT_DATA;
                    accesses.extend(vertices(3).into_iter().map(|word| (port, Some(word))));
                }
            }
        }
        let mut code = Vec::new();
        let mut loads = 0;
        for (n, (address, value)) in (0..).zip(accesses) {
            let table = 0x2000 + 8 * n;
            board.write_u32(table, address).unwrap();
            code.push(32 << 26 | 3 << 21 | table);
            if let Some(value) = value {
                board.write_u32(table + 4, value.swap_bytes()).unwrap();
                code.push(32 << 26 | 4 << 21 | (table + 4));
                code.push(36 << 26 | 4 << 21 | 3 << 16);
            } else {
                code.push(32 << 26 | 4 << 21 | 3 << 16);
                code.push(36 << 26 | 4 << 21 | (RESULTS + 4 * loads));
                loads += 1;
            }
        }
        code.push(0x4800_0000);
        for (address, word) in (CODE..).step_by(4).zip(&code) {
            board.write_u32(address, *word).unwrap();
        }
        host.machine.cpu.pc = CODE;
        host.machine.cpu.msr = 0;
        if translate && !host.machine.use_translator().unwrap() {
            return;
        }
        host.machine.run(code.len() as u32, |_, _| {}).unwrap();
        let words = (0..loads).map(|n| host.read(RESULTS + 4 * n));
        results.push(words.collect::<Vec<_>>());

        // Its number must also reach a saved machine.
        host.draw_triangle();
        let saved = host.save();
        let other = Host::new().machine.restore(&mut &saved[..]).unwrap();
        assert_eq!(Host { machine: other }.read(PIXEL), 42);
    }
    let expected = [0, 1, 1, 10, 12, 41];
    assert_eq!(results, [expected, expected]);
}
