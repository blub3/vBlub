//! The whole machine, running a firmware of our own.

#[path = "../../ppc/tests/support/mod.rs"]
mod support;

use std::path::Path;
use support::Program;
use vblub_machine::{Event, ImageError, Machine, Port, TIME_BASE_HZ};

fn firmware() -> Program {
    let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/guest/firmware.rs");
    let options = [
        "-Copt-level=2",
        "-Clink-arg=--image-base=0xfff00000",
        "-Clink-arg=--section-start=.reset=0xfff00100",
        "-Clink-arg=--section-start=.external=0xfff00500",
        "-Clink-arg=-Ttext=0xfff10000",
    ];
    Program::compile("firmware", &source, &options)
}

#[test]
fn firmware_finds_devices_and_uses_the_serial_port() {
    let mut machine = Machine::new(1 << 20, firmware().elf()).unwrap();
    machine.board.set_clock(0x1234_5678);
    let mut events = Vec::new();
    machine.run(200_000, |_, event| events.push(event)).unwrap();
    let output = machine.board.take_serial_output(Port::A);
    assert_eq!(String::from_utf8_lossy(&output), "00000017 00080000 QEMU\n");
    assert_eq!(events, [Event::UnknownFirmwareItem { key: 0x1234 }]);

    machine.board.send_serial_input(Port::A, b"hello\r");
    events.clear();
    machine
        .run(3_000_000, |_, event| events.push(event))
        .unwrap();
    let output = String::from_utf8(machine.board.take_serial_output(Port::A)).unwrap();
    let numbers = output.strip_prefix("HELLO").unwrap().split(' ');
    let numbers: Vec<_> = numbers
        .map(|n| u32::from_str_radix(n, 16).unwrap())
        .collect();
    let [version, time, via_ticks, time_base_ticks] = numbers[..] else {
        panic!("{output}");
    };
    assert_eq!((version, time), (0x0c, 0x1234_5678));
    // The guest waits for so many ticks.
    assert!((55_000..55_010).contains(&time_base_ticks), "{output}");
    // The VIA counts 783,360 times per second, the time base with every fourth tick of the bus.
    let bus_clock = f64::from(time_base_ticks) * 4.0 * 783_360.0 / f64::from(via_ticks);
    assert!((bus_clock - 1e8).abs() < 1e5, "{bus_clock}");

    // Now it sleeps, and each character wakes it through an interrupt.
    for byte in *b"abc" {
        assert!(machine.cpu.is_napping());
        machine.board.send_serial_input(Port::A, &[byte]);
        machine.run(200_000, |_, event| events.push(event)).unwrap();
        assert_eq!(machine.board.take_serial_output(Port::A), [byte + 1]);
    }
    assert_eq!(events, []);
    machine.board.send_serial_input(Port::A, b"!");
    machine.run(200_000, |_, event| events.push(event)).unwrap();
    assert_eq!(machine.board.take_serial_output(Port::A), b"\"");

    // It sleeps until the power management unit reports the next second.
    assert!(machine.cpu.is_napping());
    machine.advance_time(TIME_BASE_HZ / 2);
    machine.run(200_000, |_, event| events.push(event)).unwrap();
    assert!(machine.cpu.is_napping());
    machine.advance_time(TIME_BASE_HZ / 2);
    let stop = machine.run(200_000, |_, event| events.push(event));
    assert_eq!(stop.unwrap_err().address, 0xf600_0000);
    let expected = [
        Event::PowerOff,
        Event::UnknownRegister {
            address: 0x8007_fffc,
            write: true,
        },
        Event::Unmapped {
            address: 0xf600_0000,
            write: false,
        },
    ];
    assert_eq!(events, expected);
}

#[test]
fn machine_starts_again() {
    for translate in [false, true] {
        let mut machine = Machine::new(1 << 20, firmware().elf()).unwrap();
        if translate && !machine.use_translator().unwrap() {
            continue;
        }
        let greeting = b"00000017 00080000 QEMU\n";
        for _ in 0..3 {
            let mut events = Vec::new();
            machine.run(200_000, |_, event| events.push(event)).unwrap();
            assert_eq!(machine.board.take_serial_output(Port::A), greeting);
            assert!(!events.contains(&Event::Restart));
            machine.board.send_serial_input(Port::A, b"#");
            machine.run(200_000, |_, event| events.push(event)).unwrap();
            // It is reported each time.
            assert_eq!(events.last(), Some(&Event::Restart));
            machine.restart();
        }
    }
}

#[test]
fn unsuitable_files_are_refused() {
    let load = |file: &[u8]| Machine::new(1 << 20, file).err();
    let good = firmware();
    assert_eq!(load(good.elf()), None);
    assert_eq!(load(&[0; 1 << 20]), None);
    let too_large = ImageError::DoesNotFit {
        address: 0xfff0_0000,
    };
    assert_eq!(load(&[0; (1 << 20) + 1]), Some(too_large));
    // Cut off anywhere, the file must not cause a panic.
    for length in (4..good.elf().len()).step_by(97) {
        let _ = load(&good.elf()[..length]);
    }
    assert_eq!(load(&good.elf()[..20]), Some(ImageError::InvalidElf));
    let mut wrong = good.elf().to_vec();
    wrong[5] = 1; // little-endian
    assert_eq!(load(&wrong), Some(ImageError::InvalidElf));
}
