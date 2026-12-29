//! The graphics card, used like a driver uses it.

use vblub_machine::{Board, Machine, Picture};
use vblub_ppc::Bus;

const CONFIG_ADDRESS: u32 = 0xf280_0000;
const CONFIG_DATA: u32 = 0xf2c0_0000;
const SLOT: u32 = 1 << 16;
const PORTS: u32 = 0xf200_0000;
const MEMORY: u32 = 0x9000_0000;
/// Directly after the picture memory, where OpenBIOS puts them
const REGISTERS: u32 = MEMORY + 0x100_0000;
/// The display interface in the registers
const INTERFACE: u32 = REGISTERS + 0x500;

fn read_config(board: &Board, register: u32) -> u32 {
    let address = SLOT | register;
    board
        .write_u32(CONFIG_ADDRESS, address.swap_bytes())
        .unwrap();
    board.read_u32(CONFIG_DATA).unwrap().swap_bytes()
}

fn write_config(board: &Board, register: u32, value: u32) {
    let address = SLOT | register;
    board
        .write_u32(CONFIG_ADDRESS, address.swap_bytes())
        .unwrap();
    board.write_u32(CONFIG_DATA, value.swap_bytes()).unwrap();
}

/// A board whose graphics card is switched on
fn board() -> Board {
    let board = Board::new(1 << 20);
    write_config(&board, 0x10, MEMORY);
    write_config(&board, 0x18, REGISTERS);
    write_config(&board, 4, 2);
    board
}

fn set(board: &Board, register: u32, value: u16) {
    let address = INTERFACE + 2 * register;
    board.write_u16(address, value.swap_bytes()).unwrap();
}

fn set_mode(board: &Board, width: u16, height: u16) {
    for (register, value) in [(1, width), (2, height), (3, 32), (4, 0x41)] {
        set(board, register, value);
    }
}

fn screen(board: &Board) -> Option<Picture> {
    let mut picture = Picture::default();
    board.read_screen(&mut picture).then_some(picture)
}

#[test]
fn configuration_describes_the_card() {
    let board = Board::new(1 << 20);
    assert_eq!(read_config(&board, 0), 0x1111_1234);
    assert_eq!(read_config(&board, 8), 0x0300_0002);
    let sizes = [0xff00_0000, 0, 0xffff_f000, 0, 0, 0];
    for (register, size) in (0x10..).step_by(4).zip(sizes) {
        write_config(&board, register, u32::MAX);
        assert_eq!(read_config(&board, register), size);
    }
    // Nothing answers before the guest switches the memory on.
    write_config(&board, 0x10, MEMORY);
    board.write_u32(MEMORY, 1).unwrap();
    write_config(&board, 4, 2);
    assert_eq!(board.read_u32(MEMORY), Ok(0));
    board.write_u32(MEMORY, 2).unwrap();
    write_config(&board, 4, 0);
    assert_eq!(board.read_u32(MEMORY), Ok(0));
}

#[test]
fn picture_memory_moves_and_ends() {
    let board = board();
    let last = 0xff_fff8;
    board
        .write_u64(MEMORY + last, 0x0123_4567_89ab_cdef)
        .unwrap();
    board.write_u8(MEMORY + last + 1, 0xff).unwrap();
    assert_eq!(board.read_u32(REGISTERS), Ok(0));
    assert_eq!(board.read_u16(INTERFACE), Ok(0xb0c5u16.swap_bytes()));
    assert_eq!(board.read_u32(REGISTERS + 0x1000), Ok(0));
    assert_eq!(board.read_u32(MEMORY - 4), Ok(0));
    write_config(&board, 0x10, 0xb000_0000);
    assert_eq!(board.read_u32(MEMORY + last), Ok(0));
    assert_eq!(
        board.read_u64(0xb000_0000 + last),
        Ok(0x01ff_4567_89ab_cdef)
    );
}

#[test]
fn screen_shows_the_memory() {
    let board = board();
    assert_eq!(screen(&board), None);
    set_mode(&board, 3, 2);
    for n in 0..20 {
        board.write_u32(MEMORY + 4 * n, 0xff00_0000 | n).unwrap();
    }
    let pixels = |board: &Board| {
        let picture = screen(board).unwrap();
        assert_eq!((picture.width, picture.height), (3, 2));
        picture.pixels
    };
    // The top byte is not part of the colour.
    assert_eq!(pixels(&board), [0, 1, 2, 3, 4, 5]);
    // Longer lines, and a part further right and down
    set(&board, 6, 5);
    assert_eq!(pixels(&board), [0, 1, 2, 5, 6, 7]);
    set(&board, 8, 1);
    set(&board, 9, 2);
    assert_eq!(pixels(&board), [11, 12, 13, 16, 17, 18]);
    // A new width sets the length of the lines, too.
    set(&board, 1, 3);
    assert_eq!(pixels(&board), [7, 8, 9, 10, 11, 12]);
    // Off, or a depth that does not work
    set(&board, 4, 0);
    assert_eq!(screen(&board), None);
    set(&board, 4, 1);
    set(&board, 3, 8);
    assert_eq!(screen(&board), None);
}

#[test]
fn screen_must_fit_into_the_memory() {
    let board = board();
    set_mode(&board, 2048, 2048);
    assert!(screen(&board).is_some());
    set(&board, 9, 1);
    assert_eq!(screen(&board), None);
    set_mode(&board, 0, 2048);
    assert_eq!(screen(&board), None);
}

#[test]
fn ports_reach_the_same_registers() {
    let board = board();
    let select = |register: u16| {
        let port = PORTS + 0x1ce;
        board.write_u16(port, register.swap_bytes()).unwrap();
        assert_eq!(board.read_u16(port), Ok(register.swap_bytes()));
    };
    let data = PORTS + 0x1d0;
    select(0);
    assert_eq!(board.read_u16(data), Ok(0xb0c5u16.swap_bytes()));
    select(10);
    assert_eq!(board.read_u16(data), Ok(256u16.swap_bytes()));
    select(1);
    board.write_u16(data, 640u16.swap_bytes()).unwrap();
    assert_eq!(board.read_u16(INTERFACE + 2), Ok(640u16.swap_bytes()));
    // The palette is accepted; registers beyond the last are not there.
    board.write_u8(PORTS + 0x3c8, 0).unwrap();
    select(11);
    assert_eq!(board.read_u16(data), Ok(0));
    assert_eq!(board.read_u8(PORTS + 0x60), Ok(0));
}

#[test]
fn firmware_learns_where_its_console_is() {
    let machine = Machine::new(1 << 20, &[0; 4]).unwrap();
    let on_serial = || {
        machine.board.write_u16(0xf000_0510, 4).unwrap();
        machine.board.read_u8(0xf000_0512).unwrap()
    };
    assert_eq!(on_serial(), 1);
    machine.board.use_screen();
    assert_eq!(on_serial(), 0);
}
