//! The card as a device, driven like a driver does it

mod bus;

use std::sync::Arc;

use bus::{Setup, bytes as stored, hold, words};
use vblub_ppc::Ram;
use vblub_radeon::device::registers as r;
use vblub_radeon::device::{Chip, Held, Notice, Radeon, Space};
use vblub_state::testing::transfer;

#[test]
fn the_card_tells_what_it_is_and_where() {
    let mut card = Setup::default();
    card.radeon.set_bases(0x9000_0000, 0xa000_0000);
    assert_eq!(card.read(r::PCI_ID), 0x4e44_1002);
    assert_eq!(card.read(r::CONFIG_APER_0_BASE), 0x9000_0000);
    assert_eq!(card.read(r::CONFIG_APER_1_BASE), 0x9400_0000);
    assert_eq!(card.read(r::CONFIG_REG_1_BASE), 0xa000_8000);
    // From the PCI configuration, too
    card.radeon.set_agp_command(0x0100_0102);
    assert_eq!(card.read(r::AGP_STATUS), 0x2f00_0207);
    assert_eq!(card.read(r::AGP_COMMAND), 0x0100_0102);
    // Firmware leaves the size of the memory here.
    let bytes = Chip::R300.memory_bytes();
    card.write(r::CONFIG_MEMSIZE, bytes + 5);
    assert_eq!(card.read(r::CONFIG_MEMSIZE), bytes);
    assert_eq!(card.host.notices, []);
}

#[test]
fn registers_take_bytes_and_halves() {
    let mut card = Setup::default();
    card.write(r::BIOS_4_SCRATCH, 0x1122_3344);
    card.write_bytes(r::BIOS_4_SCRATCH + 1, &[0xaa]);
    card.write_bytes(r::BIOS_4_SCRATCH + 2, &[0xbb, 0xcc]);
    assert_eq!(card.read(r::BIOS_4_SCRATCH), 0xccbb_aa44);
    assert_eq!(card.read_bytes::<2>(r::BIOS_4_SCRATCH + 3), [0xcc, 0]);
    // Several registers at once
    card.write_bytes(r::BIOS_4_SCRATCH, &[1, 2, 3, 4, 5, 6, 7, 8]);
    assert_eq!(card.read(r::BIOS_5_SCRATCH), 0x0807_0605);
    // The 3D part has the same access.
    card.write_bytes(0x4e40, &[1, 2, 3, 4]);
    card.write_bytes(0x4e42, &[9]);
    assert_eq!(card.read(0x4e40), 0x0409_0201);
}

#[test]
fn each_half_of_the_registers_has_its_byte_order() {
    let mut card = Setup::default();
    card.write(r::BIOS_0_SCRATCH, 0x1122_3344);
    for (order, first, second) in [
        (0, 0x44, 0x44),
        (1, 0x11, 0x11),
        (2, 0x44, 0x11),
        (3, 0x11, 0x44),
    ] {
        // Through a port, where the order never changes
        card.write_port(0, r::CONFIG_CNTL);
        card.write_port(4, order << 4);
        assert_eq!(card.read_bytes(r::BIOS_0_SCRATCH), [first], "{order}");
        let other = 0x8000 + r::BIOS_0_SCRATCH;
        assert_eq!(card.read_bytes(other), [second], "{order}");
    }
    // Order 3: the first half is swapped, for reads and writes alike.
    card.write_bytes(r::BIOS_0_SCRATCH, &[1, 2, 3, 4]);
    card.write_bytes(r::BIOS_0_SCRATCH + 3, &[9]);
    assert_eq!(card.read_bytes(0x8000 + r::BIOS_0_SCRATCH), [9, 3, 2, 1]);
}

/// The guest writes to memory without asking. A register then says that there is work.
#[test]
fn register_writes_may_bring_new_contents() {
    let mut card = Setup::default();
    let version = |card: &Setup| card.radeon.memory().contents_version();
    let before = version(&card);
    card.read(r::BIOS_0_SCRATCH);
    assert_eq!(version(&card), before);
    card.write(r::CP_RB_WPTR, 0);
    let written = version(&card);
    assert_ne!(written, before);
    card.write_port(0, r::CP_RB_WPTR);
    assert_ne!(version(&card), written);
}

#[test]
fn ports_reach_all_registers_and_the_memory() {
    let mut card = Setup::default();
    card.write_port(0, r::SURFACE0_INFO);
    card.write_port(4, 77);
    assert_eq!(card.read(r::SURFACE0_INFO), 77);
    assert_eq!(card.read_port(4), 77);
    card.write_port(r::BIOS_1_SCRATCH, 5);
    assert_eq!(card.read(r::BIOS_1_SCRATCH), 5);
    // The memory: bit 31 of the index
    card.write_port(0, 1 << 31 | 0x1000);
    card.write_port(4, 0x0403_0201);
    assert_eq!(stored(&card.radeon, 0x1000, 4), [1, 2, 3, 4]);
    assert_eq!(card.read_port(4), 0x0403_0201);
    // Behind its end, and the data port itself
    for index in [u32::MAX, r::MM_DATA, 0x8000 + r::MM_DATA] {
        card.write_port(0, index);
        card.write_port(4, 1);
        assert_eq!(card.read_port(4), 0, "{index:#x}");
    }
}

/// As the program in a Radeon 9000's ROM does it. Mac OS 9 keeps small pictures at
/// the end of the memory that it finds.
#[test]
fn half_of_the_channels_show_half_of_the_memory() {
    const STEP: u32 = 4 << 20;
    let found = |chip: Chip, control: u32| {
        let bytes = chip.memory_bytes();
        let cells = Arc::new(Ram::new(bytes as usize));
        let mut card = Setup {
            radeon: Radeon::with_memory(chip, cells, bytes),
            ..Setup::default()
        };
        card.write(r::MEM_CNTL, control);
        let places = (0..bytes).step_by(STEP as usize);
        for place in places.clone() {
            card.write(r::MM_INDEX, 1 << 31 | place);
            card.write(r::MM_DATA, !place);
        }
        let mut is_right = |place: &u32| {
            card.write(r::MM_INDEX, 1 << 31 | place);
            card.read(r::MM_DATA) == !place
        };
        places.filter(|place| is_right(place)).count() as u32 * STEP
    };
    assert_eq!(found(Chip::Rv250, 0x2e00_2e00), 32 << 20);
    assert_eq!(found(Chip::Rv250, 0x2e00_2e01), 64 << 20);
    assert_eq!(found(Chip::R300, 0x22), 128 << 20);
    assert_eq!(found(Chip::R300, 0), 128 << 20);
}

#[test]
fn both_apertures_show_the_memory() {
    let mut card = Setup::default();
    let second = 0x400_0000;
    card.write_memory(0x100, &[1, 2, 3, 4]);
    let mut bytes = [0; 4];
    card.read_memory(second + 0x100, &mut bytes);
    assert_eq!(bytes, [1, 2, 3, 4]);
    // The first in units of 32 bits, the second of 16
    card.write(r::SURFACE_CNTL, 1 << 21 | 1 << 22);
    card.read_memory(0x100, &mut bytes);
    assert_eq!(bytes, [4, 3, 2, 1]);
    card.read_memory(second + 0x100, &mut bytes);
    assert_eq!(bytes, [2, 1, 4, 3]);
    card.write_memory(0x101, &[7]);
    assert_eq!(stored(&card.radeon, 0x100, 4), [1, 2, 7, 4]);
    // One behind the other
    card.write(r::SURFACE_CNTL, 0);
    card.write(r::HOST_PATH_CNTL, 1 << 23);
    card.write_memory(second, &[5]);
    assert_eq!(stored(&card.radeon, second, 1)[0], 5);
    assert_eq!(stored(&card.radeon, 0, 1)[0], 0);
}

#[test]
fn tiled_surfaces_look_linear_to_the_machine() {
    let mut card = Setup::default();
    // From 1 MB on, 64 KB with lines of 512 bytes in macro tiles, and swapped
    // in units of 32 bits
    let start = 1 << 20;
    card.write(r::SURFACE2_LOWER_BOUND, start);
    card.write(r::SURFACE2_UPPER_BOUND, start + 0xffff);
    card.write(r::SURFACE2_INFO, (512 / 8) | 1 << 16 | 1 << 21);
    // The first pixel of line 1 is in the third block of 32 bytes, and that of
    // line 8 in the third tile. See the tests of the tiling itself.
    card.write_memory(start + 512, &[1, 2, 3, 4]);
    card.write_memory(start + 8 * 512 + 256, &[5]);
    assert_eq!(stored(&card.radeon, start + 64, 4), [4, 3, 2, 1]);
    // Bank bits for y = 8 and x = 256: 16 and 32 in units of 32 bytes
    let place = start + 3 * 2048 + (16 | 32) * 32;
    assert_eq!(stored(&card.radeon, place, 4), [0, 0, 0, 5]);
    let mut back = [0; 4];
    card.read_memory(start + 512, &mut back);
    assert_eq!(back, [1, 2, 3, 4]);
    // Neither next to it nor when it is switched off
    card.write_memory(start - 4, &[6]);
    card.write(r::SURFACE_CNTL, 1 << 8);
    card.write_memory(start + 512, &[7]);
    assert_eq!(stored(&card.radeon, start - 4, 1)[0], 6);
    assert_eq!(stored(&card.radeon, start + 512, 1)[0], 7);
}

/// ATI's driver for Mac OS 9 writes video like that, with lines of 1280 bytes.
#[test]
fn older_chips_count_lines_of_surfaces_in_16_bytes() {
    let bytes = 1 << 21;
    let cells = Arc::new(Ram::new(bytes as usize));
    let mut card = Setup {
        radeon: Radeon::with_memory(Chip::Rv250, cells, bytes),
        ..Setup::default()
    };
    let start = 1 << 20;
    card.write(r::SURFACE0_LOWER_BOUND, start);
    card.write(r::SURFACE0_UPPER_BOUND, start + 0x7_ffff);
    card.write(r::SURFACE0_INFO, 0x50 | 1 << 16);
    // The second line is in the third block. Tiles have eight lines, and a row of them
    // has five, so the sixth begins with the ninth line.
    card.write_memory(start + 1280, &[1]);
    card.write_memory(start + 8 * 1280, &[2]);
    assert_eq!(stored(&card.radeon, start + 64, 1), [1]);
    let place = start + 5 * 2048 + 16 * 32;
    assert_eq!(stored(&card.radeon, place, 1), [2]);
    // Depths have lines of 16 bytes in a block. The third line is in the next block.
    for (kind, block) in [(2, 80), (3, 2), (4, 2), (5, 2)] {
        card.write(r::SURFACE0_INFO, 0x50 | kind << 16);
        card.write_memory(start + 1280, &[3]);
        card.write_memory(start + 2 * 1280, &[4]);
        assert_eq!(stored(&card.radeon, start + 16, 1), [3], "{kind}");
        assert_eq!(stored(&card.radeon, start + block * 32, 1), [4], "{kind}");
    }
}

#[test]
fn addresses_lead_to_the_card_and_to_the_machine() {
    let mut card = Setup::default();
    card.host.store(0x5000, &[0xaaaa]);
    card.host.store(0x1_0000, &[0xbbbb]);
    card.radeon.memory().store(0x5000, &[0xcc]);
    // At first, the card's memory starts at 0.
    assert_eq!(card.seen_by_card(0x5000), 0xcc);
    // As drivers do it: the memory where the machine sees it, then AGP
    card.write(r::MC_FB_LOCATION, 0x97ff_9000);
    card.write(r::MC_AGP_LOCATION, 0x9fff_9800);
    card.write(r::AGP_BASE, 0x8000_0000);
    assert_eq!(card.seen_by_card(0x9000_5000), 0xcc);
    assert_eq!(card.seen_by_card(0x9800_5000), 0xaaaa);
    assert_eq!(card.seen_by_card(0x5000), 0xaaaa);
    card.store_as_card(0x9801_0004, &[1, 2, 3, 4]);
    assert_eq!(card.host.word(0x1_0004), 0x0403_0201);
    // Across the end of an area: the last bytes on the card and the first of
    // AGP
    card.store_as_card(0x97ff_fffe, &[1, 2, 3, 4]);
    assert_eq!(stored(&card.radeon, 0x7ff_fffe, 2), [1, 2]);
    assert_eq!(card.host.memory[..2], [3, 4]);
    // A card that must not use the bus
    card.write(r::BUS_CNTL, 1 << 6);
    assert_eq!(card.seen_by_card(0x9800_5000), 0);
    assert_eq!(card.seen_by_card(0x9000_5000), 0xcc);
}

#[test]
fn pages_come_from_the_card_s_table() {
    let mut card = Setup::default();
    card.host.store(0x2000, &[0x7000, 0x5000, 0x9000]);
    card.host.store(0x5ffc, &[0x11]);
    card.host.store(0x9000, &[0x22]);
    card.write(r::AIC_PT_BASE, 0x2000);
    card.write(r::AIC_LO_ADDR, 0xc000_0000);
    card.write(r::AIC_HI_ADDR, 0xc000_2fff);
    assert_eq!(card.seen_by_card(0xc000_1ffc), 0);
    card.write(r::AIC_CNTL, 1);
    assert_eq!(card.seen_by_card(0xc000_1ffc), 0x11);
    assert_eq!(card.seen_by_card(0xc000_2000), 0x22);
    card.store_as_card(0xc000_1ffe, &[1, 2, 3, 4]);
    assert_eq!(card.host.word(0x5ffc), 0x0201_0011);
    assert_eq!(card.host.word(0x9000), 0x0000_0403);
    // The page after the last
    assert_eq!(card.seen_by_card(0xc000_3000), 0);
}

#[test]
fn the_memory_controller_is_ready() {
    let mut card = Setup::default();
    assert_eq!(card.read(r::MC_STATUS) & 0x1f, 0x1f);
    // Its registers behind an index, which allows writing with bit 8
    card.write(r::MC_IND_INDEX, 0x24);
    card.write(r::MC_IND_DATA, 5);
    assert_eq!(card.read(r::MC_IND_DATA), 0);
    card.write(r::MC_IND_INDEX, 0x124);
    card.write(r::MC_IND_DATA, 5);
    assert_eq!(card.read(r::MC_IND_DATA), 5);
    assert_eq!(card.host.notices, []);
    card.write(r::MC_IND_INDEX, 0x103);
    card.write(r::MC_IND_DATA, 6);
    card.read(r::MC_IND_DATA);
    let expected = Notice::UnknownRegister {
        space: Space::MemoryController,
        address: 3,
        written: Some(6),
    };
    assert_eq!(card.host.notices, [expected]);
}

#[test]
fn unknown_registers_are_reported_once() {
    let mut card = Setup::default();
    card.write(0x0400, 5);
    assert_eq!(card.read(0x0400), 5);
    card.write(0x0400, 6);
    card.read(0x0404);
    card.read(0x8404);
    let unknown = |address, written| Notice::UnknownRegister {
        space: Space::Direct,
        address,
        written,
    };
    let expected = [unknown(0x400, Some(5)), unknown(0x404, None)];
    assert_eq!(card.host.notices, expected);
    assert_eq!(r::name(0x400), None);
    assert_eq!(r::name(0xf8), Some("CONFIG_MEMSIZE"));
}

#[test]
fn the_state_can_be_saved() {
    let mut card = Setup::default();
    card.radeon.set_bases(1 << 28, 2 << 28);
    card.write(r::MM_INDEX, 0x1234);
    card.write(0x0400, 5);
    card.write(0x4e40, 6);
    card.write(r::MC_FB_LOCATION, 0x97ff_9000);
    let mut other = Setup::default();
    transfer(&card.radeon, &mut other.radeon);
    assert_eq!(other.read(r::MM_INDEX), 0x1234);
    assert_eq!(other.read(r::CONFIG_APER_0_BASE), 1 << 28);
    assert_eq!(words(&mut other, &[0x400, 0x4e40]), [5, 6]);
    assert_eq!(other.host.notices, []);
    // The map is made from the registers again.
    other.store_as_card(0x9000_0000, &[8]);
    assert_eq!(stored(&other.radeon, 0, 1)[0], 8);
}

/// Pages that the machine may use directly look the same through the card, and
/// changes of the registers behind that are announced.
#[test]
fn plain_pages_are_like_accesses_through_the_card() {
    const PAGE: u32 = 0x1000;
    const SECOND: u32 = 0x400_0000;
    let mut card = Setup::default();
    let numbers: Vec<u8> = (0..0x1_0000_u32).flat_map(u32::to_le_bytes).collect();
    card.radeon.memory().store(0, &numbers);
    card.radeon.memory().store(SECOND, &numbers[4..]);
    // Each step has the plain pages of both apertures, a bit each.
    let steps = [
        (r::SURFACE_CNTL, 0, [0xff, 0xff]),
        (r::SURFACE_CNTL, 1 << 21, [0, 0xff]),
        (r::SURFACE_CNTL, 1 << 22, [0xff, 0]),
        (r::SURFACE_CNTL, 0, [0xff, 0xff]),
        // One behind the other
        (r::HOST_PATH_CNTL, 1 << 23, [0xff, 0xff]),
        (r::HOST_PATH_CNTL, 0, [0xff, 0xff]),
        // It begins with the last byte of a page, and ends with the first.
        (r::SURFACE3_UPPER_BOUND, 4 * PAGE, [0xe0, 0xe0]),
        (r::SURFACE3_LOWER_BOUND, 2 * PAGE - 1, [0xe1, 0xe1]),
        (r::SURFACE3_INFO, 8 | 1 << 16, [0xe1, 0xe1]),
        (r::SURFACE_CNTL, 1 << 8, [0xff, 0xff]),
        (r::SURFACE_CNTL, 0, [0xe1, 0xe1]),
        (r::SURFACE3_UPPER_BOUND, 0, [0xff, 0xff]),
    ];
    // What processors that run see. They keep pages, so it must wait for them.
    let permits = card.radeon.permits().clone();
    let seen = || {
        let offsets = [0, SECOND].map(|aperture| (0..8).map(move |n| aperture + n * PAGE + 5));
        let offsets = offsets.into_iter().flatten();
        offsets.map(|offset| {
            (
                offset,
                [false, true].map(|write| permits.find(offset, write)),
            )
        })
    };
    for (register, value, expected) in steps {
        let old = card.read(register);
        let before: Vec<_> = seen().collect();
        card.write(register, value);
        assert!(seen().eq(before), "{register:#x} is seen too early");
        assert_eq!(card.radeon.has_view_change(), old != value);
        assert_eq!(card.radeon.take_view_change(), old != value);
        assert!(!card.radeon.has_view_change() && !card.radeon.take_view_change());
        for (offset, pages) in seen() {
            let expected = [false, true].map(|write| card.radeon.plain_page(offset, write));
            assert_eq!(pages, expected, "{register:#x} {offset:#x}");
        }
        for (aperture, expected) in [0, SECOND].into_iter().zip(expected) {
            for n in 0..8 {
                let offset = aperture + n * PAGE;
                let place = card.radeon.plain_page(offset + 5, true);
                assert_eq!(place.is_some(), expected >> n & 1 != 0, "{register:#x} {n}");
                if let Some(place) = place {
                    let mut seen = vec![0; PAGE as usize];
                    card.read_memory(offset, &mut seen);
                    assert!(seen == stored(&card.radeon, place, PAGE as usize));
                }
            }
        }
    }
}

/// Nobody may read a page while a renderer has newer pixels for it, or write to
/// one of which it has a copy, without asking.
#[test]
fn held_pages_are_settled_before_accesses() {
    const PAGE: u32 = 0x1000;
    let mut card = Setup::default();
    // The card's memory starts at address 0 for its parts.
    let hold_page = |card: &Setup, held| hold(card.radeon.memory(), PAGE, held);
    let settled = |card: &mut Setup| std::mem::take(&mut card.host.settled);
    let permits = card.radeon.permits().clone();
    let plain = |card: &Setup| {
        let pages = [false, true].map(|write| card.radeon.plain_page(PAGE, write));
        assert_eq!([false, true].map(|write| permits.find(PAGE, write)), pages);
        pages
    };
    let some = Some(PAGE);

    assert_eq!(plain(&card), [some; 2]);
    hold_page(&card, Held::Copy);
    assert!(card.radeon.take_view_change());
    assert_eq!(plain(&card), [some, None]);
    hold_page(&card, Held::Newer);
    assert_eq!(plain(&card), [None; 2]);
    assert!(card.radeon.take_view_change());
    // Nobody has the page any more.
    hold_page(&card, Held::No);
    hold_page(&card, Held::Newer);
    assert!(!card.radeon.take_view_change());
    // Reading goes on while somebody has a copy.
    hold_page(&card, Held::No);
    assert_eq!(permits.find(PAGE, false), some);
    hold_page(&card, Held::Copy);
    assert!(!card.radeon.take_view_change());
    hold_page(&card, Held::Newer);
    assert!(card.radeon.take_view_change());
    let mut byte = [0];
    card.read_memory(PAGE + 5, &mut byte);
    assert_eq!(
        (byte, settled(&mut card)),
        ([7], vec![(PAGE + 5..PAGE + 6, false)])
    );
    card.read_memory(PAGE + 5, &mut byte);
    assert_eq!(settled(&mut card), []);
    card.write_memory(PAGE + 5, &[1]);
    assert_eq!(settled(&mut card), [(PAGE + 5..PAGE + 6, true)]);
    card.write_memory(PAGE + 5, &[2]);
    assert_eq!(settled(&mut card), []);
    // Less strict than before
    assert!(!card.radeon.take_view_change());

    // The card's own parts, over the start of the page
    hold_page(&card, Held::Newer);
    assert_eq!(card.seen_by_card(PAGE - 2), 0x0707_0000);
    assert_eq!(settled(&mut card), [(PAGE - 2..PAGE + 2, false)]);
    card.store_as_card(PAGE, &[1, 2]);
    assert_eq!(settled(&mut card), [(PAGE..PAGE + 2, true)]);
    // Through registers, where the highest bit selects the memory
    hold_page(&card, Held::Newer);
    card.write(r::MM_INDEX, 1 << 31 | PAGE);
    assert_eq!(card.read(r::MM_DATA), 0x0707_0707);
    card.write(r::MM_DATA, 3);
    assert_eq!(stored(&card.radeon, PAGE, 5), [3, 0, 0, 0, 7]);
    // Each of the four bytes is an access.
    assert_eq!(settled(&mut card).len(), 2);
    hold_page(&card, Held::Newer);
    card.radeon.memory().release();
    assert_eq!(plain(&card), [some; 2]);
}

/// Processors keep the permits of a card that starts again, or goes on as another
/// one was.
#[test]
fn permits_follow_a_restart_and_a_saved_card() {
    const PAGE: u32 = 0x1000;
    let find = |card: &Setup| [false, true].map(|write| card.radeon.permits().find(PAGE, write));
    let mut card = Setup::default();
    let permits = card.radeon.permits().clone();
    let old = vblub_state::save(&card.radeon);
    card.write(r::SURFACE_CNTL, 1 << 20);
    card.radeon.take_view_change();
    assert_eq!(find(&card), [None; 2]);
    let swapped = vblub_state::save(&card.radeon);
    for (state, expected) in [(&old, Some(PAGE)), (&swapped, None)] {
        vblub_state::restore(&mut card.radeon, state).unwrap();
        assert_eq!(find(&card), [expected; 2]);
    }
    hold(card.radeon.memory(), PAGE, Held::Newer);
    card.radeon.restart();
    assert_eq!(find(&card), [Some(PAGE); 2]);
    assert!(std::sync::Arc::ptr_eq(&permits, card.radeon.permits()));
}
