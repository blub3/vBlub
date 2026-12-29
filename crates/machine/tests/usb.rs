//! The USB controller and its devices, used like a driver uses them.

use vblub_machine::{Machine, TIME_BASE_HZ};
use vblub_ppc::Bus;

const REGISTERS: u32 = 0x9000_0000;
const CONTROL: u32 = 4;
const COMMAND: u32 = 8;
const STATUS: u32 = 0xc;
const ENABLE: u32 = 0x10;
const PORTS: [u32; 2] = [0x54, 0x58];

// Places in RAM
const AREA: u32 = 0x1000;
const ENDPOINT: u32 = 0x2000;
const POLL_ENDPOINT: u32 = 0x2020;
const TRANSFERS: u32 = 0x3000;
const BUFFER: u32 = 0x4000;

const PERIODIC: u32 = 1 << 2;
const CONTROL_LIST: u32 = 1 << 4;
const OPERATIONAL: u32 = 2 << 6;

// Transfers: direction, toggle, short packets allowed
const SETUP: u32 = 2 << 24;
const OUT: u32 = 1 << 19 | 3 << 24;
const IN: u32 = 2 << 19 | 3 << 24;
const SHORT: u32 = 1 << 18;

const DONE: u32 = 1 << 1;
const HUB: u32 = 1 << 6;

struct Host {
    machine: Machine,
}

impl Host {
    /// A machine whose controller runs, with both ports reset
    fn new() -> Self {
        let machine = Machine::new(1 << 20, &[0; 4]).unwrap();
        let host = Self { machine };
        host.start();
        host
    }

    fn start(&self) {
        for (register, value) in [(0x10, REGISTERS), (4, 2)] {
            let address: u32 = 1 << 13 | register;
            self.write(0xf280_0000, address);
            self.write(0xf2c0_0000, value);
        }
        // Like any driver, it forgets what the one before left behind.
        self.set(COMMAND, 1);
        (0..32).for_each(|slot| self.write(AREA + 4 * slot, 0));
        self.set(0x18, AREA);
        self.set(CONTROL, OPERATIONAL | CONTROL_LIST | PERIODIC);
        for port in PORTS {
            self.set(port, 1 << 4);
        }
    }

    fn read(&self, address: u32) -> u32 {
        self.machine.board.read_u32(address).unwrap().swap_bytes()
    }

    fn write(&self, address: u32, value: u32) {
        let value = value.swap_bytes();
        self.machine.board.write_u32(address, value).unwrap();
    }

    fn get(&self, register: u32) -> u32 {
        self.read(REGISTERS + register)
    }

    fn set(&self, register: u32, value: u32) {
        self.write(REGISTERS + register, value);
    }

    fn bytes(&self, address: u32, count: u32) -> Vec<u8> {
        let byte = |address| self.machine.board.read_u8(address).unwrap();
        (address..address + count).map(byte).collect()
    }

    fn put(&self, address: u32, bytes: &[u8]) {
        for (address, byte) in (address..).zip(bytes) {
            self.machine.board.write_u8(address, *byte).unwrap();
        }
    }

    fn frames(&mut self, count: u32) {
        for _ in 0..count {
            self.machine.advance_time(TIME_BASE_HZ / 1000);
        }
    }

    /// Queues transfers of flags, address and length at an endpoint.
    fn queue(&self, endpoint: u32, flags: u32, transfers: &[(u32, u32, u32)]) {
        let mut place = TRANSFERS + (endpoint - ENDPOINT) * 8;
        self.write(endpoint, flags);
        self.write(endpoint + 8, place);
        self.write(endpoint + 12, 0);
        for &(flags, address, length) in transfers {
            let end = if length == 0 { 0 } else { address + length - 1 };
            let start = if length == 0 { 0 } else { address };
            for (offset, value) in [(0, flags), (4, start), (8, place + 16), (12, end)] {
                self.write(place + offset, value);
            }
            place += 16;
        }
        self.write(endpoint + 4, place);
    }

    /// The finished transfers, the first one first, with their condition codes
    fn finished(&self) -> Vec<(u32, u32)> {
        assert_ne!(self.get(STATUS) & DONE, 0, "nothing is finished");
        let mut next = self.read(AREA + 0x84) & !1;
        self.set(STATUS, DONE);
        let mut list = vec![];
        while next != 0 {
            list.push((next, self.read(next) >> 28));
            next = self.read(next + 8);
        }
        list.reverse();
        list
    }

    /// A control request that reads up to `length` bytes, or writes none.
    /// Returns the data, or the condition code of the transfer that failed.
    fn request(&mut self, address: u32, setup: [u8; 8]) -> Result<Vec<u8>, u32> {
        let length = u16::from_le_bytes([setup[6], setup[7]]).into();
        self.put(BUFFER, &setup);
        let mut transfers = vec![(SETUP, BUFFER, 8)];
        if setup[0] & 0x80 != 0 {
            transfers.push((IN | SHORT, BUFFER + 16, length));
            transfers.push((OUT, 0, 0));
        } else {
            transfers.push((IN, 0, 0));
        }
        self.queue(ENDPOINT, address | 64 << 16, &transfers);
        self.set(0x20, ENDPOINT);
        self.set(COMMAND, 2);
        self.frames(2);
        let finished = self.finished();
        if let Some((_, code)) = finished.iter().find(|(_, code)| *code != 0) {
            return Err(*code);
        }
        assert_eq!(finished.len(), transfers.len());
        let next = self.read(TRANSFERS + 16 + 4);
        let count = match next {
            0 if setup[0] & 0x80 != 0 => length,
            0 => 0,
            next => next - (BUFFER + 16),
        };
        Ok(self.bytes(BUFFER + 16, count))
    }

    /// Gives the device behind a port an address and switches it on.
    fn configure(&mut self, port: usize) -> u32 {
        // Only one device may have address 0.
        self.set(PORTS[1 - port], 1);
        let address = 5 + port as u32;
        let none = Ok(vec![]);
        assert_eq!(self.request(0, [0, 5, address as u8, 0, 0, 0, 0, 0]), none);
        assert_eq!(self.request(address, [0, 9, 1, 0, 0, 0, 0, 0]), none);
        address
    }

    /// Asks for `count` reports at the periodic endpoint.
    fn poll(&self, address: u32, bytes: u32, count: u32) {
        let transfers: Vec<_> = (0..count)
            .map(|n| (2 << 19 | SHORT, BUFFER + 0x100 + 16 * n, bytes))
            .collect();
        let flags = address | 1 << 7 | 2 << 11 | bytes << 16;
        self.queue(POLL_ENDPOINT, flags, &transfers);
        for slot in 0..32 {
            self.write(AREA + 4 * slot, POLL_ENDPOINT);
        }
    }

    fn report(&self, n: u32, bytes: u32) -> Vec<u8> {
        self.bytes(BUFFER + 0x100 + 16 * n, bytes)
    }
}

#[test]
fn frames_are_counted_while_the_controller_runs() {
    let mut host = Host::new();
    host.frames(3);
    assert_eq!(host.get(0x3c), 3);
    assert_eq!(host.read(AREA + 0x80), 3);
    assert_ne!(host.get(STATUS) & 1 << 2, 0);
    host.set(CONTROL, 3 << 6);
    host.frames(3);
    assert_eq!(host.get(0x3c), 3);
    // The number has 16 bits; an interrupt tells when the top one changes.
    host.set(CONTROL, OPERATIONAL);
    host.frames(0x7ffc);
    assert_eq!(host.get(STATUS) & 1 << 5, 0);
    host.frames(1);
    assert_eq!(host.get(0x3c), 0x8000);
    assert_ne!(host.get(STATUS) & 1 << 5, 0);
}

#[test]
fn ports_report_what_changed() {
    let host = Host::new();
    assert_eq!(host.get(0x48) & 0xff, 2);
    for port in PORTS {
        // Connected, enabled, powered; connection changed, reset done
        assert_eq!(host.get(port), 0x11_0103);
        host.set(port, 0x11_0000);
        assert_eq!(host.get(port), 0x103);
        host.set(port, 1 << 2);
        assert_eq!(host.get(port), 0x107);
        host.set(port, 1 << 3);
        assert_eq!(host.get(port), 0x4_0103);
        host.set(port, 1);
        assert_eq!(host.get(port), 0x4_0101);
    }
    assert_ne!(host.get(STATUS) & HUB, 0);
}

/// The firmware has used the controller already when a system starts it anew.
#[test]
fn reset_of_the_bus_connects_the_devices_again() {
    let mut host = Host::new();
    let address = host.configure(0);
    host.set(PORTS[0], 0x1f_0000);
    host.set(CONTROL, 0);
    assert_eq!(host.get(PORTS[0]), 0x1_0101);
    host.set(STATUS, u32::MAX);
    host.set(CONTROL, OPERATIONAL | CONTROL_LIST);
    assert_ne!(host.get(STATUS) & HUB, 0);
    host.set(PORTS[0], 1 << 4);
    let configuration = [0x80, 8, 0, 0, 0, 0, 1, 0];
    assert!(host.request(address, configuration).is_err());
    assert_eq!(host.request(0, configuration), Ok(vec![0]));
}

/// The request limits the answer, even if the buffer is larger.
#[test]
fn answers_are_not_longer_than_asked() {
    let mut host = Host::new();
    let address = host.configure(0);
    host.put(BUFFER, &[0x80, 6, 0, 2, 0, 0, 9, 0]);
    let transfers = [(SETUP, BUFFER, 8), (IN | SHORT, BUFFER + 16, 64)];
    host.queue(ENDPOINT, address | 64 << 16, &transfers);
    host.set(0x20, ENDPOINT);
    host.set(COMMAND, 2);
    host.frames(1);
    assert_eq!(host.read(TRANSFERS + 16 + 4), BUFFER + 16 + 9);
}

#[test]
fn reset_by_software_leaves_the_ports() {
    let host = Host::new();
    host.set(0x20, ENDPOINT);
    host.set(COMMAND, 1);
    assert_eq!(host.get(CONTROL), 3 << 6);
    assert_eq!(
        (host.get(0x18), host.get(0x20), host.get(COMMAND)),
        (0, 0, 0)
    );
    assert_eq!(host.get(PORTS[0]), 0x11_0103);
}

#[test]
fn descriptions_can_be_read() {
    let mut host = Host::new();
    for (port, report_bytes, boot) in [(0, 8, [1, 1]), (1, 6, [1, 2])] {
        host.set(PORTS[port], 1 << 4);
        let address = host.configure(port);
        let device = host.request(address, [0x80, 6, 0, 1, 0, 0, 18, 0]).unwrap();
        assert_eq!((device.len(), device[0], device[1]), (18, 18, 1));
        // Asks for more than there is; the data come in several packets.
        let all = host
            .request(address, [0x80, 6, 0, 2, 0, 0, 255, 0])
            .unwrap();
        assert_eq!(all.len(), usize::from(all[2]));
        assert_eq!(all[14..17], [3, boot[0], boot[1]]);
        assert_eq!(all[27..32], [7, 5, 0x81, 3, report_bytes]);
        // Only a part
        let part = host.request(address, [0x80, 6, 0, 2, 0, 0, 9, 0]).unwrap();
        assert_eq!(part, all[..9]);
        let length = all[25];
        let report = host.request(address, [0x81, 6, 0, 0x22, 0, 0, length, 0]);
        let report = report.unwrap();
        assert_eq!(report.len(), length.into());
        assert_eq!((report[0], report.last()), (5, Some(&0xc0)));
        let name = host
            .request(address, [0x80, 6, 2, 3, 0, 0, 255, 0])
            .unwrap();
        assert_eq!(name.len(), usize::from(name[0]));
        assert_eq!(name[2..6], [b'v', 0, b'B', 0]);
        assert_eq!(
            host.request(address, [0x80, 8, 0, 0, 0, 0, 1, 0]),
            Ok(vec![1])
        );
    }
}

#[test]
fn errors_stop_the_endpoint() {
    let mut host = Host::new();
    let address = host.configure(0);
    const STALLED: u32 = 4;
    const NO_RESPONSE: u32 = 5;
    let unknown = [0x80, 6, 0, 9, 0, 0, 1, 0];
    assert_eq!(host.request(address, unknown), Err(STALLED));
    assert_eq!(host.read(ENDPOINT + 8) & 1, 1);
    // The device itself goes on.
    let status = [0x80, 0, 0, 0, 0, 0, 2, 0];
    assert_eq!(host.request(address, status), Ok(vec![0, 0]));
    assert_eq!(host.request(99, status), Err(NO_RESPONSE));
    host.set(PORTS[0], 1);
    assert_eq!(host.request(address, status), Err(NO_RESPONSE));
}

#[test]
fn keys_arrive_in_order() {
    let mut host = Host::new();
    let address = host.configure(0);
    host.poll(address, 8, 5);
    host.frames(3);
    assert_eq!(host.get(STATUS) & DONE, 0);
    host.machine.board.use_keyboard(|keyboard| {
        keyboard.set_key(0xe1, true);
        keyboard.set_key(4, true);
        keyboard.set_key(4, true); // Again: no change
        keyboard.set_key(5, true);
        keyboard.set_key(4, false);
        keyboard.release_all();
    });
    // One report per frame
    host.frames(1);
    assert_eq!(host.report(0, 8), [2, 0, 0, 0, 0, 0, 0, 0]);
    assert_eq!(host.report(1, 8), [0; 8]);
    host.frames(4);
    assert_eq!(host.report(1, 8), [2, 0, 4, 0, 0, 0, 0, 0]);
    assert_eq!(host.report(2, 8), [2, 0, 4, 5, 0, 0, 0, 0]);
    assert_eq!(host.report(3, 8), [2, 0, 5, 0, 0, 0, 0, 0]);
    assert_eq!(host.report(4, 8), [0, 0, 5, 0, 0, 0, 0, 0]);
    host.poll(address, 8, 1);
    host.frames(1);
    assert_eq!(host.report(0, 8), [0; 8]);
    // Seven keys at once cannot be told apart.
    host.poll(address, 8, 7);
    host.machine.board.use_keyboard(|keyboard| {
        (4..11).for_each(|key| keyboard.set_key(key, true));
    });
    host.frames(7);
    assert_eq!(host.report(5, 8), [0, 0, 4, 5, 6, 7, 8, 9]);
    assert_eq!(host.report(6, 8), [0, 0, 1, 1, 1, 1, 1, 1]);
}

#[test]
fn pointer_keeps_clicks_where_they_were() {
    // Mac OS X shows 2457 (7.5 % of the range) at the left edge and 30310 at
    // the right one.
    let mut host = Host::new();
    let address = host.configure(1);
    host.machine.board.use_pointer(|pointer| {
        pointer.move_to(1, 1);
        pointer.move_to(0, 0xffff);
        pointer.set_button(0, true);
        pointer.move_to(5, 6);
        pointer.move_to(0x4000, 1000);
        pointer.set_button(0, false);
        pointer.scroll(-3);
    });
    host.poll(address, 6, 5);
    host.frames(6);
    let report = |buttons, x: u16, y: u16, wheel| {
        let ([x0, x1], [y0, y1]) = (x.to_le_bytes(), y.to_le_bytes());
        [buttons, x0, x1, y0, y1, wheel]
    };
    assert_eq!(host.report(0, 6), report(0, 2457, 30310, 0));
    assert_eq!(host.report(1, 6), report(1, 2457, 30310, 0));
    assert_eq!(host.report(2, 6), report(1, 16384, 3307, 0));
    assert_eq!(host.report(3, 6), report(0, 16384, 3307, 0));
    assert_eq!(host.report(4, 6), report(0, 16384, 3307, 0xfd));
}

/// The buffer may consist of two pages that do not follow each other.
#[test]
fn buffer_continues_in_the_page_of_its_end() {
    let mut host = Host::new();
    let address = host.configure(0);
    host.poll(address, 8, 1);
    let transfer = TRANSFERS + (POLL_ENDPOINT - ENDPOINT) * 8;
    host.write(transfer + 4, 0x8ffd);
    host.write(transfer + 12, 0xa004);
    host.machine
        .board
        .use_keyboard(|keyboard| keyboard.set_key(4, true));
    host.frames(1);
    assert_eq!(host.bytes(0x8ffd, 3), [0, 0, 4]);
    assert_eq!(host.bytes(0x9000, 1), [0]);
    assert_eq!(host.read(transfer + 4), 0);
    host.machine
        .board
        .use_keyboard(|keyboard| keyboard.set_key(5, true));
    host.poll(address, 8, 1);
    host.write(transfer + 4, 0x8ffd);
    host.write(transfer + 12, 0xa004);
    host.frames(1);
    assert_eq!(host.bytes(0xa000, 5), [5, 0, 0, 0, 0]);
}

#[test]
fn short_packet_is_an_error_unless_allowed() {
    const TOO_LITTLE: u32 = 9;
    let mut host = Host::new();
    let address = host.configure(0);
    let press = |host: &Host, key| {
        host.machine
            .board
            .use_keyboard(|keyboard| keyboard.set_key(key, true));
    };
    let flags = address | 1 << 7 | 2 << 11 | 64 << 16;
    for (key, allowed, code) in [(4, SHORT, 0), (5, 0, TOO_LITTLE)] {
        press(&host, key);
        host.poll(address, 8, 0);
        host.queue(POLL_ENDPOINT, flags, &[(2 << 19 | allowed, BUFFER, 20)]);
        host.frames(2);
        let transfer = TRANSFERS + (POLL_ENDPOINT - ENDPOINT) * 8;
        assert_eq!(host.finished(), [(transfer, code)]);
        assert_eq!(host.read(transfer + 4), BUFFER + 8);
        assert_eq!(host.read(POLL_ENDPOINT + 8) & 1, u32::from(code != 0));
    }
}

#[test]
fn finished_transfers_wait_for_the_driver() {
    let mut host = Host::new();
    let address = host.configure(0);
    host.set(STATUS, u32::MAX);
    host.poll(address, 8, 3);
    let first = TRANSFERS + (POLL_ENDPOINT - ENDPOINT) * 8;
    let press = |host: &Host, key| {
        host.machine
            .board
            .use_keyboard(|keyboard| keyboard.set_key(key, true));
    };
    press(&host, 4);
    host.frames(2);
    // The driver does not look yet; two more must not replace the first.
    press(&host, 5);
    press(&host, 6);
    host.frames(4);
    assert_eq!(host.finished(), [(first, 0)]);
    // Bit 0 says that another enabled interrupt waits, too.
    host.set(ENABLE, 1 << 2);
    host.frames(1);
    assert_eq!(host.read(AREA + 0x84), first + 32 + 1);
    assert_eq!(host.finished(), [(first + 16, 0), (first + 32, 0)]);
}

#[test]
fn halted_endpoint_does_nothing() {
    let mut host = Host::new();
    let address = host.configure(0);
    host.poll(address, 8, 1);
    let transfer = host.read(POLL_ENDPOINT + 8);
    host.write(POLL_ENDPOINT + 8, transfer | 1);
    host.machine
        .board
        .use_keyboard(|keyboard| keyboard.set_key(4, true));
    host.frames(2);
    assert_eq!(host.read(POLL_ENDPOINT + 8), transfer | 1);
    host.write(POLL_ENDPOINT + 8, transfer);
    host.frames(1);
    assert_eq!(host.report(0, 8), [0, 0, 4, 0, 0, 0, 0, 0]);
}

/// Data packets alternate between two kinds; the endpoint remembers the next.
#[test]
fn packets_alternate() {
    let mut host = Host::new();
    let address = host.configure(0);
    host.poll(address, 8, 3);
    let first = host.read(POLL_ENDPOINT + 8);
    for (n, carry) in [(1, 2), (2, 0), (3, 2)] {
        host.machine
            .board
            .use_keyboard(|keyboard| keyboard.set_key(3 + n, true));
        host.frames(1);
        assert_eq!(
            host.read(POLL_ENDPOINT + 8),
            (first + 16 * u32::from(n)) | carry
        );
    }
}

#[test]
fn interrupt_reaches_the_processor_side() {
    let mut host = Host::new();
    // The interrupt controller's line 0x1c: vector 0x41, priority 8, level
    let controller = 0xa000_0000 + 0x4_0000;
    for (register, value) in [(0x10, 0xa000_0000), (4, 2)] {
        host.write(0xf280_0000, 1 << 23 | register);
        host.write(0xf2c0_0000, value);
    }
    host.write(
        controller + 0x1_0000 + 0x1c * 0x20,
        1 << 22 | 8 << 16 | 0x41,
    );
    host.write(controller + 0x1_0010 + 0x1c * 0x20, 1);
    host.write(controller + 0x2_0080, 0);
    let acknowledge = controller + 0x2_00a0;
    host.set(STATUS, u32::MAX);
    host.set(ENABLE, 1 << 31 | DONE);
    host.frames(1);
    assert_ne!(host.read(acknowledge), 0x41);
    let address = host.configure(0);
    host.poll(address, 8, 1);
    host.machine
        .board
        .use_keyboard(|keyboard| keyboard.set_key(4, true));
    host.frames(2);
    assert_eq!(host.read(acknowledge), 0x41);
}

/// A list that leads out of RAM stops the controller but not the emulator.
#[test]
fn bad_address_is_reported() {
    let mut host = Host::new();
    host.set(0x20, 0x7fff_fff0);
    host.set(COMMAND, 2);
    host.frames(2);
    assert_ne!(host.get(STATUS) & 1 << 4, 0);
    // So does a list that never ends, without being an error.
    let mut host = Host::new();
    host.write(ENDPOINT + 12, ENDPOINT);
    host.set(0x20, ENDPOINT);
    host.set(COMMAND, 2);
    host.frames(2);
    assert_eq!(host.get(STATUS) & 1 << 4, 0);
}

/// Somebody who starts without extensions holds the shift key over the restart.
/// A keyboard knows its keys by itself and tells the next system.
#[test]
fn held_keys_and_buttons_survive_a_restart() {
    let mut host = Host::new();
    host.configure(0);
    let board = host.machine.board.clone();
    board.use_keyboard(|keyboard| {
        [0xe1, 6, 7]
            .into_iter()
            .for_each(|key| keyboard.set_key(key, true));
    });
    board.use_pointer(|pointer| {
        pointer.move_to(0x4000, 1000);
        pointer.set_button(0, true);
    });
    host.machine.restart();
    // Before the new system asks
    board.use_keyboard(|keyboard| keyboard.set_key(7, false));

    host.start();
    let address = host.configure(0);
    host.poll(address, 8, 2);
    host.frames(3);
    assert_eq!(host.report(0, 8), [2, 0, 6, 0, 0, 0, 0, 0]);
    // Only once
    assert_eq!(host.finished().len(), 1);
    board.use_keyboard(|keyboard| keyboard.release_all());
    host.poll(address, 8, 2);
    host.frames(3);
    assert_eq!(host.report(1, 8), [0; 8]);

    host.start();
    let address = host.configure(1);
    host.poll(address, 6, 2);
    host.frames(3);
    assert_eq!(host.report(0, 6), [1, 0, 0x40, 0xeb, 0x0c, 0]);
    board.use_pointer(|pointer| pointer.set_button(0, false));

    // What was released is not told.
    host.machine.restart();
    for port in [0, 1] {
        host.start();
        let address = host.configure(port);
        host.set(STATUS, DONE);
        host.poll(address, 8, 1);
        host.frames(3);
        assert_eq!(host.get(STATUS) & DONE, 0);
    }
}
