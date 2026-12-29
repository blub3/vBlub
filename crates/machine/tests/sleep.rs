//! Sleep and waking up, as Darwin does it.

use vblub_machine::{Machine, PVR_7400, TIME_BASE_HZ};
use vblub_ppc::Bus;

const MAC_IO: u32 = 0x8000_0000;
const VIA: u32 = MAC_IO + 0x1_6000;
const HARDWARE_STATE: u32 = 0xf800_0070;
const CONTINUE: u32 = 0x3000;

/// Sends a command to the power management unit, byte by byte, with both sides
/// waiting for each other as the driver does.
fn send(machine: &Machine, message: &[u8]) {
    let board = &machine.board;
    // Register B, its directions, shift register, and control
    let (b, directions, shift, control) = (VIA, VIA + 0x400, VIA + 0x1400, VIA + 0x1600);
    board.write_u8(directions, 0x10).unwrap();
    board.write_u8(b, 0x10).unwrap();
    for &byte in message {
        board.write_u8(control, 0x1c).unwrap();
        board.write_u8(shift, byte).unwrap();
        board.write_u8(b, 0).unwrap();
        while board.read_u8(b).unwrap() & 8 != 0 {}
        board.write_u8(b, 0x10).unwrap();
        while board.read_u8(b).unwrap() & 8 == 0 {}
    }
}

fn sleeping_machine() -> Machine {
    let mut machine = Machine::new(1 << 20, &[0; 4]).unwrap();
    for (register, value) in [(0x10, MAC_IO), (4, 6)] {
        let write = |address, value: u32| {
            let bytes = value.swap_bytes();
            machine.board.write_u32(address, bytes).unwrap();
        };
        write(0xf280_0000, 1 << 23 | register);
        write(0xf2c0_0000, value);
    }
    send(&machine, b"\x7fMATT");
    machine.board.write_u32(HARDWARE_STATE, 1).unwrap();
    machine.board.write_u32(0x80, CONTINUE).unwrap();
    // li r3,1 and an endless loop
    machine.board.write_u32(CONTINUE, 0x3860_0001).unwrap();
    machine.board.write_u32(CONTINUE + 4, 0x4800_0000).unwrap();
    machine.cpu.msr = 1 << 18;
    machine.cpu.hid0 = 1 << 21;
    machine.cpu.gpr[3] = 7;
    assert!(machine.cpu.is_napping());
    machine
}

fn run(machine: &mut Machine) {
    machine.run(10, |_, event| panic!("{event:?}")).unwrap();
}

#[test]
fn keys_and_buttons_wake_the_machine() {
    for button in [false, true] {
        let mut machine = sleeping_machine();
        // Time and movements do not.
        for _ in 0..3 {
            machine.advance_time(TIME_BASE_HZ);
            machine.board.use_pointer(|pointer| pointer.move_to(5, 5));
            run(&mut machine);
            assert!(machine.cpu.is_napping() && machine.cpu.gpr[3] == 7);
        }
        let mut saved = Vec::new();
        if button {
            let board = &machine.board;
            board.use_pointer(|pointer| pointer.set_button(0, true));
        } else {
            let board = &machine.board;
            board.use_keyboard(|keyboard| keyboard.set_key(4, true));
        }
        machine.save(&mut saved).unwrap();
        let empty = Machine::new(1 << 20, &[0; 4]).unwrap();
        machine = empty.restore(&mut &saved[..]).unwrap();
        run(&mut machine);
        assert!(!machine.cpu.is_napping());
        assert_eq!((machine.cpu.pc, machine.cpu.gpr[3]), (CONTINUE + 4, 1));
        assert_eq!(machine.board.read_u32(HARDWARE_STATE), Ok(2));
    }
}

/// The machine still has the processor that it was built with. What the guest
/// wrote into its number is gone.
#[test]
fn the_processor_is_the_same_after_sleep_and_restart() {
    const NUMBER: u32 = 0x400;
    let change = |machine: &mut Machine| (machine.cpu.pvr, machine.cpu.pir) = (PVR_7400, NUMBER);
    let mut machine = sleeping_machine();
    change(&mut machine);
    let board = &machine.board;
    board.use_keyboard(|keyboard| keyboard.set_key(4, true));
    run(&mut machine);
    assert!(!machine.cpu.is_napping());
    assert_eq!((machine.cpu.pvr, machine.cpu.pir), (PVR_7400, 0));

    let mut machine = Machine::new(1 << 20, &[0; 4]).unwrap();
    change(&mut machine);
    machine.restart();
    assert_eq!((machine.cpu.pvr, machine.cpu.pir), (PVR_7400, 0));
}

/// Mac OS X naps while it has nothing to do. That is something else.
#[test]
fn keys_do_not_reset_a_machine_that_only_naps() {
    let mut machine = sleeping_machine();
    machine.board.write_u32(HARDWARE_STATE, 2).unwrap();
    let board = &machine.board;
    board.use_keyboard(|keyboard| keyboard.set_key(4, true));
    run(&mut machine);
    assert!(machine.cpu.is_napping() && machine.cpu.gpr[3] == 7);
}
