//! The sound chip, used like a driver uses it.

use std::sync::{Arc, Mutex};
use vblub_machine::{Machine, Speaker, TIME_BASE_HZ};
use vblub_ppc::Bus;

const MAC_IO: u32 = 0x8000_0000;
const OUTPUT: u32 = MAC_IO + 0x8800;
const CHIP: u32 = MAC_IO + 0x1_4000;
const INTERRUPTS: u32 = MAC_IO + 0x4_0000;
const LIST: u32 = 0x1000;
const SOUND: u32 = 0x2000;
const NO_VECTOR: u32 = 0xff;

#[derive(Clone, Default)]
struct Recorder(Arc<Mutex<Vec<[i16; 2]>>>);

impl Speaker for Recorder {
    fn play(&mut self, frames: &[[i16; 2]], rate: u32) {
        assert_eq!(rate, 44100);
        self.0.lock().unwrap().extend(frames);
    }
}

fn write(machine: &Machine, address: u32, value: u32) {
    let board = &machine.board;
    board.write_u32(address, value.swap_bytes()).unwrap();
}

fn read(machine: &Machine, address: u32) -> u32 {
    machine.board.read_u32(address).unwrap().swap_bytes()
}

fn new_machine() -> (Machine, Recorder) {
    let machine = Machine::new(1 << 20, &[0; 4]).unwrap();
    let recorder = Recorder::default();
    machine.board.connect_speaker(Box::new(recorder.clone()));
    for (register, value) in [(0x10, MAC_IO), (4, 6)] {
        write(&machine, 0xf280_0000, 1 << 23 | register);
        write(&machine, 0xf2c0_0000, value);
    }
    (machine, recorder)
}

/// Plays 441 frames, 10 ms, again and again, with an interrupt after each time.
fn start(machine: &Machine) {
    for n in 0..441 {
        machine.board.write_u32(SOUND + 4 * n, n << 16 | n).unwrap();
    }
    for (n, value) in [0x3c_06e4, SOUND, LIST].into_iter().enumerate() {
        write(machine, LIST + 4 * n as u32, value);
    }
    // Interrupt 9: vector 0x55, priority 8, for the first processor
    write(machine, INTERRUPTS + 0x1_0000 + 9 * 0x20, 8 << 16 | 0x55);
    write(machine, INTERRUPTS + 0x1_0010 + 9 * 0x20, 1);
    write(machine, INTERRUPTS + 0x2_0080, 0);
    write(machine, OUTPUT + 0xc, LIST);
    write(machine, OUTPUT, 0x8000_8000);
}

/// Lets so many milliseconds pass, and counts the interrupts.
fn run(machine: &mut Machine, milliseconds: u32) -> u32 {
    let mut count = 0;
    for _ in 0..milliseconds {
        machine.advance_time(TIME_BASE_HZ / 1000);
        let vector = read(machine, INTERRUPTS + 0x2_00a0);
        if vector == 0x55 {
            count += 1;
            write(machine, INTERRUPTS + 0x2_00b0, 0);
        } else {
            assert_eq!(vector, NO_VECTOR);
        }
    }
    count
}

#[test]
fn driver_plays_sound() {
    let (mut machine, recorder) = new_machine();
    start(&machine);
    assert_eq!(run(&mut machine, 100), 10);
    let frames = std::mem::take(&mut *recorder.0.lock().unwrap());
    let expected = (0..4410).map(|n| [n % 441; 2]);
    assert!(frames.into_iter().eq(expected));
    // The driver stops the channel.
    write(&machine, OUTPUT, 0x8000_0000);
    assert_eq!(run(&mut machine, 20), 0);
    assert!(recorder.0.lock().unwrap().is_empty());
}

/// Headphones stay plugged in, and the speaker stays connected.
#[test]
fn restart_ends_the_sound() {
    let (mut machine, recorder) = new_machine();
    start(&machine);
    run(&mut machine, 5);
    machine.restart();
    recorder.0.lock().unwrap().clear();
    for (register, value) in [(0x10, MAC_IO), (4, 6)] {
        write(&machine, 0xf280_0000, 1 << 23 | register);
        write(&machine, 0xf2c0_0000, value);
    }
    run(&mut machine, 20);
    assert!(recorder.0.lock().unwrap().is_empty());
    assert_eq!(read(&machine, CHIP + 0x20), 0x40_3104);
    start(&machine);
    run(&mut machine, 10);
    assert_eq!(recorder.0.lock().unwrap().len(), 441);
}
