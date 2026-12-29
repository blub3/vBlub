//! Programs for a machine with two processors.

// Not every test needs all of them.
#![allow(dead_code)]

use vblub_machine::Machine;
use vblub_ppc::{Bus, Cpu};

pub const RAM_BYTES: u32 = 1 << 20;
pub const CODE: u32 = 0x1000;
/// What both processors use
pub const SHARED: u32 = 0x8000;
/// The first instruction of the second processor
pub const RESET: u32 = 0x100;
pub const EXTERNAL: u32 = 0x500;
/// KeyLargo
pub const MAC_IO: u32 = 0x8000_0000;

pub const HERE: u32 = 0x4800_0000;
pub const RFI: u32 = 0x4c00_0064;
pub const ISYNC: u32 = 0x4c00_012c;
pub const SYNC: u32 = 0x7c00_04ac;
pub const BLR: u32 = 0x4e80_0020;

pub fn memory(opcode: u32, register: u32, offset: u32, base: u32) -> u32 {
    opcode << 26 | register << 21 | base << 16 | offset
}

pub fn lwz(register: u32, offset: u32, base: u32) -> u32 {
    memory(32, register, offset, base)
}

pub fn stw(register: u32, offset: u32, base: u32) -> u32 {
    memory(36, register, offset, base)
}

pub fn addi(to: u32, from: u32, value: u32) -> u32 {
    memory(14, to, value & 0xffff, from)
}

/// An instruction with opcode 31 and registers in the usual places
pub fn extended(operation: u32, d: u32, a: u32, b: u32) -> u32 {
    31 << 26 | d << 21 | a << 16 | b << 11 | operation << 1
}

pub fn lwarx(register: u32, address: u32) -> u32 {
    extended(20, register, 0, address)
}

pub fn stwcx(register: u32, address: u32) -> u32 {
    extended(150, register, 0, address) | 1
}

pub fn mftb(register: u32) -> u32 {
    extended(371, register, 268 & 31, 268 >> 5)
}

pub fn branch(words: i32) -> u32 {
    18 << 26 | (4 * words) as u32 & 0x03ff_fffc
}

/// A branch on a bit of the first condition field
pub fn branch_if(bit: u32, set: bool, words: i32) -> u32 {
    let options = if set { 12 } else { 4 };
    16 << 26 | options << 21 | bit << 16 | (4 * words) as u32 & 0xfffc
}

/// Decrements the counter and branches if it is not zero.
pub fn bdnz(words: i32) -> u32 {
    16 << 26 | 16 << 21 | (4 * words) as u32 & 0xfffc
}

pub const LESS: u32 = 0;
pub const EQUAL: u32 = 2;

pub fn write(machine: &Machine, address: u32, words: &[u32]) {
    for (address, word) in (address..).step_by(4).zip(words) {
        machine.board.write_u32(address, *word).unwrap();
    }
}

pub fn read(machine: &Machine, address: u32) -> u32 {
    machine.board.read_u32(address).unwrap()
}

/// Most devices have their lowest byte first.
pub fn write_device(machine: &Machine, address: u32, value: u32) {
    let result = machine.board.write_u32(address, value.swap_bytes());
    result.unwrap();
}

/// The reset line of the second processor
pub const RESET_LINE: u32 = MAC_IO + 0x72;

/// Pulls the reset line of the second processor, as systems do.
pub fn start_second(machine: &Machine) {
    for value in [4, 0] {
        machine.board.write_u8(RESET_LINE, value).unwrap();
    }
}

/// Where KeyLargo is, and that it answers. A restart forgets that.
pub fn place_mac_io(machine: &Machine) {
    for (register, value) in [(0x10, MAC_IO), (4, 2)] {
        write_device(machine, 0xf280_0000, 1 << 23 | register);
        write_device(machine, 0xf2c0_0000, value);
    }
}

/// A machine whose second processor waits. The first one starts at `CODE`, the
/// second one jumps there from its reset handler.
pub fn machine(translate: bool, code: &[u32]) -> Machine {
    let mut machine = Machine::new(RAM_BYTES, &[0; 4]).unwrap();
    machine.add_processor().unwrap();
    if translate {
        assert!(machine.use_translator().unwrap());
    }
    write(&machine, CODE, code);
    write(&machine, RESET, &[branch(((CODE - RESET) / 4) as i32)]);
    place_mac_io(&machine);
    (machine.cpu.pc, machine.cpu.msr) = (CODE, 0);
    machine
}

pub fn set(machine: &mut Machine, change: impl Fn(u32, &mut Cpu)) {
    change(0, &mut machine.cpu);
    change(1, machine.second_cpu().unwrap());
}
