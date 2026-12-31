//! The command processor, driven like a driver does it

mod bus;
mod stream;

use bus::{Setup, all};
use stream::{
    FROM_ARRAYS, Random, TRIANGLES, control, corner, embedded, feed, operation, set, setup,
};
use vblub_radeon::card::{Broken, Event};
use vblub_radeon::device::registers as r;
use vblub_radeon::device::{Missing, Notice, Radeon};
use vblub_radeon::r300::registers::{self as card, VAP_VF_CNTL};
use vblub_radeon::recording::Textures;
use vblub_state::save;
use vblub_state::testing::{damage, transfer};

const RING: u32 = 0x1_0000;
/// In 64-bit words, as a power of two: 1024 words
const RING_SIZE: u32 = 9;
const RING_WORDS: u32 = 1024;
const POINTER: u32 = 0x2_0000;
const FENCES: u32 = 0x2_0020;
const BUFFER: u32 = 0x3_0000;
/// Where the card sees the machine's memory
const AGP: u32 = 0xc000_0000;

const SOFTWARE: u32 = 1 << 25;
const FIRE: u32 = 1 << 26;
const GUI_IDLE: u32 = 1 << 19;

struct Driver {
    card: Setup,
    end: u32,
}

impl Driver {
    /// Starts the ring in the way of the DRM.
    fn new() -> Self {
        Self::with(Setup::default())
    }

    fn with(mut card: Setup) -> Self {
        // Reset everything, then see that nothing is left to do.
        card.write(r::RBBM_SOFT_RESET, 0x7f);
        card.write(r::RBBM_SOFT_RESET, 0);
        assert_eq!(card.read(r::RBBM_STATUS), 64);
        // The card's memory, then AGP
        card.write(r::MC_FB_LOCATION, 0x97ff_9000);
        card.write(r::MC_AGP_LOCATION, 0xc3ff_c000);
        card.write(r::AGP_BASE, 0x8000_0000);
        card.write(r::BUS_CNTL, 0);
        card.write(r::CP_ME_RAM_ADDR, 0);
        for n in 0..256 {
            card.write(r::CP_ME_RAM_DATAH, n & 0x3f);
            card.write(r::CP_ME_RAM_DATAL, n * 3);
        }
        card.write(r::CP_RB_BASE, AGP + RING);
        card.write(r::CP_RB_WPTR_DELAY, 0);
        let end = card.read(r::CP_RB_RPTR);
        card.write(r::CP_RB_WPTR, end);
        card.write(r::CP_RB_RPTR_ADDR, AGP + POINTER);
        // Updates every 512 words, and the byte order of a Mac
        card.write(r::CP_RB_CNTL, 2 << 16 | 8 << 8 | RING_SIZE);
        card.write(r::CP_SCRATCH_ADDR, AGP + FENCES);
        card.write(r::CP_SCRATCH_UMSK, 0b111);
        card.write(r::CP_CSQ_CNTL, 4 << 28);
        assert_eq!(card.host.notices, []);
        Self { card, end }
    }

    fn put(&mut self, words: &[u32]) {
        for word in words {
            let at = RING + self.end * 4;
            self.card.host.store(at, &[word.swap_bytes()]);
            self.end = (self.end + 1) % RING_WORDS;
        }
    }

    fn submit(&mut self, words: &[u32]) {
        self.put(words);
        self.card.write(r::CP_RB_WPTR, self.end);
    }

    fn store(&mut self, address: u32, words: &[u32]) {
        let words: Vec<_> = words.iter().map(|word| word.swap_bytes()).collect();
        self.card.host.store(address, &words);
    }
}

#[test]
fn a_fence_tells_that_commands_are_done() {
    let mut driver = Driver::new();
    driver.submit(
        &[
            set(r::ISYNC_CNTL, &[0b11_0011]),
            set(r::SCRATCH_REG1, &[0x1234]),
        ]
        .concat(),
    );
    let card = &mut driver.card;
    assert_eq!(card.host.word(FENCES + 4), 0x1234);
    assert_eq!(card.host.word(POINTER), 4);
    assert_eq!(card.read(r::CP_RB_RPTR), 4);
    assert_eq!(card.read(r::ISYNC_CNTL), 0b11_0011);
    assert_eq!(card.read(r::RBBM_STATUS), 64);
    // Not all of them are written to memory.
    driver.submit(&set(r::SCRATCH_REG3, &[5]));
    assert_eq!(driver.card.host.word(FENCES + 12), 0);
    assert_eq!(driver.card.read(r::SCRATCH_REG3), 5);
}

/// UniNorth cannot take what an AGP card writes. So ATI's driver for Mac OS X
/// reads through AGP, and has the card write through its own table.
#[test]
fn fences_go_through_the_table_of_the_card() {
    let mut driver = Driver::new();
    driver.card.host.store(0x4000, &[0x7000, 0x9000]);
    driver.card.write(r::AIC_PT_BASE_R300, 0x4000);
    driver.card.write(r::AIC_LO_ADDR, 0x0800_0000);
    driver.card.write(r::AIC_HI_ADDR, 0x0800_1fff);
    driver.card.write(r::AIC_CNTL, 1);
    driver.card.write(r::CP_SCRATCH_ADDR, 0x0800_1040);
    driver.card.write(r::CP_SCRATCH_UMSK, 0xff);
    driver.submit(&[set(r::SCRATCH_REG0, &[7]), set(r::SCRATCH_REG7, &[8])].concat());
    assert_eq!(driver.card.host.word(0x9040), 7);
    assert_eq!(driver.card.host.word(0x905c), 8);
    assert_eq!(driver.card.host.notices, []);
}

/// Whoever asks for the number of visible pixels gets an answer, also if nobody
/// counts them. Only the first pipe has some.
#[test]
fn counts_of_pixels_arrive() {
    let mut driver = Driver::new();
    let commands = [
        set(card::ZB_ZPASS_DATA, &[0]),
        set(card::ZB_ZPASS_ADDR, &[AGP + FENCES + 0x40]),
        set(card::SU_REG_DEST, &[1 << 3]),
        set(card::ZB_ZPASS_ADDR, &[AGP + FENCES + 0x44]),
        set(card::SU_REG_DEST, &[1]),
        set(card::ZB_ZPASS_ADDR, &[AGP + FENCES + 0x48]),
    ];
    // Numbers as the card has them, and swapped like depths
    let cases = [
        (0, None, 1),
        (0, Some(0), 0),
        (0, Some(77), 77),
        (2, Some(77), 77 << 24),
    ];
    for (swap, counted, expected) in cases {
        driver.card.host.counted = counted;
        for n in 0..3 {
            driver.store(FENCES + 0x40 + n * 4, &[!0]);
        }
        driver.submit(&set(card::ZB_DEPTHPITCH, &[swap << 19]));
        driver.submit(&commands.concat());
        let words = [0x40, 0x44, 0x48].map(|at| driver.card.host.word(FENCES + at));
        assert_eq!(words, [expected, 0, expected]);
    }
}

/// What the ring, a buffer and the processor draw is in a recording.
#[test]
fn the_card_can_be_recorded() {
    let mut driver = Driver::new();
    driver.card.radeon.start_recording();
    let mut buffer = setup();
    buffer.extend(embedded(TRIANGLES, 3));
    driver.store(BUFFER, &buffer);
    driver.submit(&set(r::SCRATCH_REG0, &[1]));
    driver.submit(&set(card::CP_IB_BASE, &[AGP + BUFFER, buffer.len() as u32]));
    driver.submit(&embedded(TRIANGLES, 3));
    let recording = driver.card.radeon.take_recording().unwrap();
    assert!(driver.card.radeon.take_recording().is_none());
    let draws = |events: &[Event]| {
        let draws = events
            .iter()
            .filter(|event| matches!(event, Event::Draw(_)));
        draws.cloned().collect::<Vec<_>>()
    };
    let mut events = Vec::new();
    let result = recording.replay(&mut |event, _| events.push(event));
    result.unwrap();
    let expected = draws(&driver.card.host.events);
    assert_eq!(expected.len(), 2);
    assert_eq!(draws(&events), expected);
}

/// ATI's driver for Mac OS X asks to swap the bytes of all vertices, also of those
/// that lie in the card's memory in the right order.
#[test]
fn only_vertices_outside_the_card_are_swapped() {
    let mut driver = Driver::new();
    driver.card.radeon.start_recording();
    let place = 0x1122_3344;
    driver.store(BUFFER, &[place]);
    let inside = driver.card.radeon.memory();
    inside.store(0x100, &place.to_le_bytes());
    for address in [AGP + BUFFER, 0x9000_0100] {
        let stream = [
            setup(),
            set(card::VAP_CNTL_STATUS, &[2]),
            // One number, which is also the last element
            set(card::VAP_PROG_STREAM_CNTL, &[1 << 13]),
            operation(0x2f, &[1, 1, address]),
            operation(0x34, &[control(1, FROM_ARRAYS, 1)]),
        ];
        driver.submit(&stream.concat());
    }
    let first = |event: &Event| match event {
        Event::Draw(draw) => Some(draw.inputs[0].values[0][0].to_bits()),
        _ => None,
    };
    let seen: Vec<_> = driver.card.host.events.iter().filter_map(first).collect();
    assert_eq!(seen, [place; 2]);
    let recording = driver.card.radeon.take_recording().unwrap();
    let mut replayed = Vec::new();
    let mut note = |event, _: &Textures| replayed.extend(first(&event));
    recording.replay(&mut note).unwrap();
    assert_eq!(replayed, [place; 2]);
}

/// What the 2D engine changes in the card's memory comes with the next event.
#[test]
fn recordings_have_copies() {
    let mut driver = Driver::new();
    driver.card.radeon.start_recording();
    driver.card.host.store(0x5000, &[1, 2, 3, 4]);
    let card = &mut driver.card;
    card.write(r::MC_FB_LOCATION, 0x97ff_9000);
    // Source, plain copy, 32 bits, no brush
    card.write(
        r::DP_GUI_MASTER_CNTL,
        1 | 2 | 15 << 4 | 6 << 8 | 3 << 12 | 0xcc << 16 | 2 << 24 | 1 << 28 | 1 << 30,
    );
    card.write(r::SRC_OFFSET, 0x5000);
    card.write(r::SRC_PITCH, 64);
    card.write(r::DST_OFFSET, 0x9000_0100);
    card.write(r::DST_PITCH, 64);
    card.write(r::DP_CNTL, 3);
    card.write(r::SC_BOTTOM_RIGHT, 0x1fff_1fff);
    card.write(r::SRC_SC_BOTTOM_RIGHT, 0x1fff_1fff);
    card.write(r::DST_HEIGHT_WIDTH, 1 << 16 | 4);
    driver.submit(&set(r::SCRATCH_REG0, &[1]));
    let recording = driver.card.radeon.take_recording().unwrap();
    let mut copies = Vec::new();
    let mut note = |_, textures: &Textures| {
        copies.extend(textures.copies().map(|(at, bytes)| (at, bytes.to_vec())));
    };
    recording.replay(&mut note).unwrap();
    let words = [1_u32, 2, 3, 4].map(u32::to_le_bytes).concat();
    assert_eq!(copies, [(0x9000_0100, words)]);
}

#[test]
fn the_ring_starts_again_at_its_end() {
    let mut driver = Driver::new();
    for n in 0..RING_WORDS {
        driver.submit(&[0x8000_0000, 0x8000_0000, r::SCRATCH_REG0 / 4, n]);
        assert_eq!(driver.card.host.word(FENCES), n);
        assert_eq!(driver.card.host.word(POINTER), driver.end);
    }
    assert_eq!(driver.card.host.events, []);
    // Without telling
    driver
        .card
        .write(r::CP_RB_CNTL, 2 << 16 | 1 << 27 | RING_SIZE);
    driver.submit(&[0x8000_0000]);
    assert_eq!(driver.card.host.word(POINTER), 0);
    assert_eq!(driver.card.read(r::CP_RB_RPTR), 1);
}

#[test]
fn commands_request_interrupts() {
    let mut driver = Driver::new();
    driver.card.write(r::GEN_INT_CNTL, SOFTWARE);
    driver.submit(&set(r::SCRATCH_REG3, &[1]));
    let card = &mut driver.card;
    // Status without permission
    assert_eq!(card.read(r::GEN_INT_STATUS), GUI_IDLE);
    assert!(!card.radeon.interrupt());
    driver.submit(&set(r::GEN_INT_STATUS, &[FIRE]));
    let card = &mut driver.card;
    assert_eq!(card.read(r::GEN_INT_STATUS), SOFTWARE | GUI_IDLE);
    assert!(card.radeon.interrupt());
    card.write(r::GEN_INT_STATUS, SOFTWARE);
    assert!(!card.radeon.interrupt());
    assert_eq!(card.read(r::GEN_INT_STATUS), GUI_IDLE);
    card.write(r::GEN_INT_CNTL, GUI_IDLE);
    assert!(card.radeon.interrupt());
}

#[test]
fn buffers_hold_draws() {
    let mut driver = Driver::new();
    // The first buffer starts a second one, then draws.
    let second = setup();
    driver.store(BUFFER + 0x8000, &second);
    let first = [
        set(
            r::CP_RB_BASE + 0x30, // CP_IB2_BASE
            &[AGP + BUFFER + 0x8000, second.len() as u32],
        ),
        embedded(TRIANGLES, 3),
    ]
    .concat();
    driver.store(BUFFER, &first);
    driver.submit(
        &[
            set(r::CP_RB_BASE + 0x38, &[AGP + BUFFER, first.len() as u32]),
            set(r::SCRATCH_REG0, &[7]),
        ]
        .concat(),
    );
    let events = &driver.card.host.events;
    assert!(matches!(events[..], [Event::Draw(_)]), "{events:?}");
    assert_eq!(driver.card.host.word(FENCES), 7);
}

/// The machine's other devices must get their turn between draws, also if those
/// are small. If they have large textures that were not there before, they need more.
#[test]
fn many_draws_take_several_goes() {
    let most = [0, 1 << 20, 64 << 20, 256 << 20].map(draws_in_a_go);
    assert_eq!(most, [16, 15, 2, 1]);
}

/// The most draws in one go, if each needs so many bytes of new textures
fn draws_in_a_go(bytes: u64) -> usize {
    const DRAWS: usize = 40;
    let mut driver = Driver::new();
    let mut words = setup();
    words.extend(set(card::SC_SCISSOR0, &[corner(0, 0), corner(7, 7)]));
    for _ in 0..DRAWS {
        words.extend(embedded(TRIANGLES, 3));
    }
    driver.store(BUFFER, &words);
    driver.card.host.bytes = bytes;
    driver.submit(&set(
        r::CP_RB_BASE + 0x38,
        &[AGP + BUFFER, words.len() as u32],
    ));
    let (mut count, mut most) = (0, 0);
    loop {
        let new = driver.card.host.events.len() - count;
        most = most.max(new);
        count += new;
        if !go_on(&mut driver.card) {
            break;
        }
    }
    assert_eq!(count, DRAWS);
    most
}

#[test]
fn nothing_runs_before_the_ring_is_on() {
    let mut driver = Driver::new();
    driver.card.write(r::CP_CSQ_CNTL, 0);
    driver.submit(&set(r::SCRATCH_REG0, &[7]));
    assert_eq!(driver.card.read(r::CP_RB_RPTR), 0);
    // The other register for the mode has precedence.
    driver.card.write(r::CP_CSQ_MODE, 1 << 31);
    assert_eq!(driver.card.read(r::CP_RB_RPTR), 0);
    driver.card.write(r::CP_CSQ_MODE, 3 << 30);
    assert_eq!(driver.card.read(r::CP_RB_RPTR), 2);
    // The read pointer can be set together with the other.
    driver
        .card
        .write(r::CP_RB_CNTL, 1 << 31 | 2 << 16 | RING_SIZE);
    driver.card.write(r::CP_RB_RPTR_WR, 100);
    driver.card.write(r::CP_RB_WPTR, 100);
    assert_eq!(driver.card.read(r::CP_RB_RPTR), 100);
}

#[test]
fn endless_commands_leave_time_for_the_machine() {
    let mut driver = Driver::new();
    // A ring that moves its own end, so that it is never reached
    let ahead = |to: u32| set(r::CP_RB_WPTR, &[to]);
    for part in 0..4 {
        driver.put(&ahead(RING_WORDS / 4 * part + 200));
        driver.put(&vec![0x8000_0000; RING_WORDS as usize / 4 - 2]);
    }
    driver.card.write(r::CP_RB_WPTR, 10);
    let card = &mut driver.card;
    assert_eq!(card.read(r::RBBM_STATUS) >> 31, 0);

    driver.end = 0;
    for part in 0..4 {
        driver.put(&ahead((RING_WORDS / 4 * (part + 1) + 200) % RING_WORDS));
        driver.put(&vec![0x8000_0000; RING_WORDS as usize / 4 - 2]);
    }
    driver.card.write(r::CP_RB_WPTR, 300);
    let card = &mut driver.card;
    assert_eq!(card.read(r::RBBM_STATUS) >> 31, 1);
    assert_eq!(card.read(r::CP_STAT) >> 31, 1);
    let deadline = card.radeon.deadline().unwrap();
    assert!(deadline > card.now);
    card.radeon.update(deadline, &mut card.host);
    assert!(card.radeon.deadline().is_some());
    card.write(r::RBBM_SOFT_RESET, 1);
    assert_eq!(card.read(r::RBBM_STATUS), 64);
    assert_eq!(card.radeon.deadline(), None);
}

/// Words that take one go and a bit
const MUCH: u32 = (1 << 21) + 1000;

/// A driver with a buffer that takes several goes
fn driver_with_much_to_do(size: u32, card: Setup) -> Driver {
    let mut driver = Driver::with(card);
    // Mostly from where there is no memory
    let mut words = vec![0x8000_0000; 100];
    words.extend(operation(0x10, &[0; 9]));
    driver.store(BUFFER, &words);
    let start = set(r::CP_RB_BASE + 0x38, &[AGP + BUFFER, size]);
    driver.submit(&[start, set(r::SCRATCH_REG0, &[7])].concat());
    driver
}

#[test]
fn the_state_can_be_saved_within_a_buffer() {
    let mut driver = driver_with_much_to_do(2 * MUCH, Setup::default());
    let card = &mut driver.card;
    assert_eq!(card.host.word(FENCES), 0);
    let mut other = Setup::default();
    other.host.memory.clone_from(&card.host.memory);
    transfer(&card.radeon, &mut other.radeon);
    for card in [card, &mut other] {
        for _ in 0..10 {
            let Some(now) = card.radeon.deadline() else {
                break;
            };
            card.now = now;
            card.radeon.update(now, &mut card.host);
        }
        assert_eq!(card.host.word(FENCES), 7);
        assert_eq!(card.read(r::CP_RB_RPTR), 5);
        assert_eq!(card.read(r::GEN_INT_STATUS), GUI_IDLE);
        // Zeros are packets that write to register 0.
        assert_eq!(card.host.events, []);
    }
    // Microcode is kept too.
    other.write(r::CP_ME_RAM_RADDR, 5);
    assert_eq!(other.read(r::CP_ME_RAM_DATAH), 5);
    assert_eq!(other.read(r::CP_ME_RAM_DATAL), 15);
    assert_eq!(other.read(r::CP_ME_RAM_DATAL), 18);
}

/// Goes on once, if there is something left.
fn go_on(card: &mut Setup) -> bool {
    let Some(now) = card.radeon.deadline() else {
        return false;
    };
    card.now = now;
    card.radeon.update(now, &mut card.host);
    true
}

/// A buffer that starts another one of 8 million words again and again: it
/// would take hours, but the machine can pause, be saved and stop at any time.
#[test]
fn a_buffer_cannot_hold_up_the_machine() {
    let start = |size: u32| {
        let mut driver = Driver::new();
        let again = set(r::CP_RB_BASE + 0x30, &[AGP + 0xf_0000, size]);
        let words: Vec<_> = (1..=1000)
            .flat_map(|n| [again.clone(), set(r::SCRATCH_REG1, &[n])].concat())
            .collect();
        driver.store(BUFFER, &words);
        let buffer = [AGP + BUFFER, words.len() as u32];
        driver.submit(
            &[
                set(r::CP_RB_BASE + 0x38, &buffer),
                set(r::SCRATCH_REG0, &[7]),
            ]
            .concat(),
        );
        driver.card
    };
    let compare = |mut card: Setup, goes: usize| {
        // Not at the start of anything
        assert!(go_on(&mut card));
        let mut other = Setup::default();
        other.host.memory.clone_from(&card.host.memory);
        transfer(&card.radeon, &mut other.radeon);
        for _ in 0..goes {
            assert_eq!(go_on(&mut card), go_on(&mut other));
            assert_eq!(save(&card.radeon), save(&other.radeon));
            assert!(card.host.memory == other.host.memory);
        }
        card
    };
    // 4 goes for each of the inner buffers
    let mut card = compare(start(0x007f_ffff), 9);
    assert_eq!(card.host.word(FENCES), 0);
    assert_eq!(card.host.word(FENCES + 4), 2);
    card.write(r::RBBM_SOFT_RESET, 1);
    assert_eq!(card.radeon.deadline(), None);
    // The same with an end
    let card = compare(start(5000), 5);
    assert_eq!(card.host.word(FENCES), 7);
    assert_eq!(card.host.word(FENCES + 4), 1000);
    assert_eq!(card.radeon.deadline(), None);
}

/// A single packet can start millions of draws.
#[test]
fn draws_from_memory_leave_time_for_the_machine() {
    let mut driver = Driver::new();
    let points = control(1, FROM_ARRAYS, 0xffff);
    driver.store(BUFFER, &vec![points; 1 << 16]);
    let target = 1 << 31 | (VAP_VF_CNTL / 4);
    let fill = operation(0x33, &[target, AGP + BUFFER, 0x007f_ffff]);
    let arrays = operation(0x2f, &[1, 8 | 8 << 8, AGP + BUFFER]);
    driver.submit(&[setup(), arrays, fill].concat());
    for _ in 0..3 {
        let card = &mut driver.card;
        let events = std::mem::take(&mut card.host.events);
        assert!(events.iter().all(|event| matches!(event, Event::Draw(_))));
        let draws = events.len();
        assert!((1..100).contains(&draws), "{draws}");
        assert!(go_on(card));
    }
}

#[test]
fn damaged_states_are_refused_or_harmless() {
    let fresh = || Radeon::new(1 << 12);
    let card = Setup {
        radeon: fresh(),
        ..Setup::default()
    };
    let driver = driver_with_much_to_do(MUCH, card);
    let host = std::cell::RefCell::new(driver.card.host);
    damage(&driver.card.radeon, fresh, |radeon| {
        radeon.update(1, &mut *host.borrow_mut());
        radeon.deadline();
        radeon.interrupt();
    });
}

#[test]
fn the_processor_can_write_commands_itself() {
    let mut card = Setup::default();
    card.write(r::CP_CSQ_CNTL, 1 << 28);
    for (n, word) in (0..).zip(set(r::SCRATCH_REG0, &[1, 2, 3])) {
        card.write(0x1000 + n * 4, word);
    }
    assert_eq!(card.read(r::SCRATCH_REG2), 3);
    card.write(0x1300, 5);
    card.write(0x1304, 5);
    let missing = Notice::Missing(Missing::PushedBuffers);
    assert_eq!(card.host.notices, [missing]);
}

#[test]
fn dma_copies_without_commands() {
    let mut driver = Driver::new();
    let card = &mut driver.card;
    for (at, byte) in (0x8001..).zip(0..12_000u32) {
        card.host.memory[at] = byte as u8;
    }
    let copy = |card: &mut Setup, from, to, command| {
        for (register, value) in [
            (r::CP_GUI_SRC_ADDR, from),
            (r::CP_GUI_DST_ADDR, to),
            (r::CP_GUI_COMMAND, command),
        ] {
            card.write(register, value);
        }
    };
    copy(card, AGP + 0x8001, 0x9000_0003, 11_999);
    let memory = all(&card.radeon);
    assert_eq!(memory[3..12_002], card.host.memory[0x8001..0x8001 + 11_999]);
    assert_eq!(memory[12_002], 0);
    // Words with exchanged bytes to registers, then one register to memory
    card.host.store(0x8000, &[0x0102_0304, 0x0506_0708]);
    copy(card, AGP + 0x8000, r::BIOS_0_SCRATCH, 1 << 27 | 2 << 22 | 8);
    assert_eq!(card.read(r::BIOS_0_SCRATCH), 0x0403_0201);
    assert_eq!(card.read(r::BIOS_1_SCRATCH), 0x0807_0605);
    copy(card, r::BIOS_0_SCRATCH, AGP + 0x9000, 1 << 26 | 1 << 28 | 8);
    assert_eq!(card.host.word(0x9000), 0x0403_0201);
    assert_eq!(card.host.word(0x9004), 0x0403_0201);
    // DMA that starts itself, and to the 3D part
    copy(card, AGP + 0x8000, r::CP_GUI_COMMAND, 1 << 27 | 0x1f_ffff);
    copy(card, AGP + 0x8000, 0x4000, 1 << 27 | 8);
    let missing = Notice::Missing(Missing::DmaWithRenderer);
    assert!(card.host.notices.contains(&missing));
}

#[test]
fn any_commands_are_harmless() {
    let mut driver = Driver::new();
    let mut random = Random(0x1234_5678);
    for _ in 0..300 {
        let words: Vec<u32> = (0..100)
            .flat_map(|_| match random.next() % 4 {
                0 => vec![random.next()],
                1 => set(random.next() & 0x1ffc, &[random.next()]),
                2 => feed(random.next() & 0x7fc, &[random.next(), random.next()]),
                _ => operation(random.next() as u8, &[random.next(), random.next() % 64]),
            })
            .take(500)
            .collect();
        driver.submit(&words);
        driver.card.now += 1000;
        let card = &mut driver.card;
        card.radeon.update(card.now, &mut card.host);
        card.host.events.clear();
        // What the driver needs for going on
        card.write(r::RBBM_SOFT_RESET, 1);
        driver.end = 0;
        driver.card.write(r::CP_RB_BASE, RING);
        driver.card.write(r::MC_FB_LOCATION, 0x97ff_9000);
        driver.card.write(r::CP_CSQ_MODE, 0);
        driver.card.write(r::CP_CSQ_CNTL, 4 << 28);
    }
}

#[test]
fn nested_buffers_are_reported() {
    let mut driver = Driver::new();
    let start = |register| set(register, &[AGP + BUFFER, 3]);
    driver.store(BUFFER, &start(r::CP_RB_BASE + 0x38));
    driver.submit(&start(r::CP_RB_BASE + 0x38));
    let nested = Event::Broken(Broken::NestedBuffers);
    assert_eq!(driver.card.host.events, [nested]);
}
