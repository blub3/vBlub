//! Zilog 8530 serial controller (SCC user manual, chapter 5).
//!
//! Bytes arrive at once whatever speed the guest sets. DMA and interrupts for
//! changes of the modem lines, which never change, are missing.

use crate::board::Access;
use std::{collections::VecDeque, mem};
use vblub_state::{Reader, State, StateError, Writer};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Port {
    /// Channel A, the modem port
    A,
    /// Channel B, the printer port
    B,
}

// Read register 0
const RECEIVED: u8 = 1 << 0;
const TRANSMIT_EMPTY: u8 = 1 << 2;
const CARRIER: u8 = 1 << 3;
const CLEAR_TO_SEND: u8 = 1 << 5;
/// Read register 1
const ALL_SENT: u8 = 1 << 0;
// Write register 1
const TRANSMIT_INTERRUPT: u8 = 1 << 1;
const RECEIVE_INTERRUPT: u8 = 3 << 3;
const ON_FIRST_CHARACTER: u8 = 1 << 3;
const ON_ALL_CHARACTERS: u8 = 2 << 3;
// Write register 9
const VECTOR_INCLUDES_STATUS: u8 = 1 << 0;
const MASTER_INTERRUPT_ENABLE: u8 = 1 << 3;
const STATUS_HIGH: u8 = 1 << 4;
/// Write register 14: receive what is sent
const LOOPBACK: u8 = 1 << 4;

/// So many sent bytes wait for a guest that receives them itself. The chip has room
/// for three and loses the others.
const LOOPBACK_BYTES: usize = 4096;

#[derive(Default)]
struct Channel {
    /// Register that the next access to the control port means
    selected: usize,
    written: [u8; 16],
    input: VecDeque<u8>,
    output: Vec<u8>,
    /// The transmitter became empty and nobody took notice yet.
    transmit_pending: bool,
    /// In the mode for the first character only: it was already read.
    first_was_read: bool,
}

impl Channel {
    fn read_control(&mut self) -> u8 {
        match mem::take(&mut self.selected) {
            0 | 4 => {
                let received = if self.input.is_empty() { 0 } else { RECEIVED };
                received | TRANSMIT_EMPTY | CARRIER | CLEAR_TO_SEND
            }
            1 | 5 => ALL_SENT,
            8 => self.read_data(),
            // Registers 2 and 3 belong to the whole controller.
            // The time constant and the external interrupt mask
            n @ (12 | 13 | 15) => self.written[n],
            _ => 0,
        }
    }

    /// Returns the register that was written.
    fn write_control(&mut self, value: u8) -> usize {
        let register = mem::take(&mut self.selected);
        self.written[register] = value;
        match register {
            0 => {
                // "Point high" selects registers 8 to 15.
                let high = if value >> 3 & 7 == 1 { 8 } else { 0 };
                self.selected = usize::from(value & 7) + high;
                match value >> 3 & 7 {
                    4 => self.first_was_read = false,
                    5 => self.transmit_pending = false,
                    _ => {}
                }
            }
            8 => self.write_data(value),
            _ => {}
        }
        register
    }

    fn read_data(&mut self) -> u8 {
        self.first_was_read = true;
        self.input.pop_front().unwrap_or(0)
    }

    fn receive_interrupt(&self) -> bool {
        !self.input.is_empty()
            && match self.written[1] & RECEIVE_INTERRUPT {
                ON_FIRST_CHARACTER => !self.first_was_read,
                ON_ALL_CHARACTERS => true,
                _ => false,
            }
    }

    fn transmit_interrupt(&self) -> bool {
        self.transmit_pending && self.written[1] & TRANSMIT_INTERRUPT != 0
    }

    fn write_data(&mut self, value: u8) {
        if self.written[14] & LOOPBACK != 0 {
            if self.input.len() < LOOPBACK_BYTES {
                self.input.push_back(value);
            }
        } else {
            self.output.push(value);
        }
        // Sent already
        self.transmit_pending = true;
    }

    fn reset(&mut self) {
        self.selected = 0;
        self.written = [0; 16];
        self.transmit_pending = false;
        self.first_was_read = false;
    }
}

#[derive(Default)]
pub struct SerialController {
    /// B before A, as in the address map
    channels: [Channel; 2],
    /// Write registers 2 and 9, which both channels share
    vector: u8,
    master: u8,
}

impl SerialController {
    fn channel(&mut self, port: Port) -> &mut Channel {
        match port {
            Port::A => &mut self.channels[1],
            Port::B => &mut self.channels[0],
        }
    }

    pub fn take_output(&mut self, port: Port) -> Vec<u8> {
        mem::take(&mut self.channel(port).output)
    }

    pub fn receive(&mut self, port: Port, bytes: &[u8]) {
        self.channel(port).input.extend(bytes);
    }

    /// Whether a channel's interrupt line is asserted
    pub fn interrupts(&mut self, port: Port) -> bool {
        let enabled = self.master & MASTER_INTERRUPT_ENABLE != 0;
        let channel = self.channel(port);
        enabled && (channel.receive_interrupt() || channel.transmit_interrupt())
    }

    /// Read register 3: what each channel waits for, B in the low bits
    fn pending(&self) -> u8 {
        let bits = |channel: &Channel| {
            u8::from(channel.receive_interrupt()) << 2 | u8::from(channel.transmit_interrupt()) << 1
        };
        bits(&self.channels[1]) << 3 | bits(&self.channels[0])
    }

    /// Read register 2 of channel B: the vector with the most urgent reason
    fn vector_with_status(&self) -> u8 {
        let pending = self.pending();
        let status = [(5, 6), (4, 4), (2, 2), (1, 0)]
            .iter()
            .find(|(bit, _)| pending >> bit & 1 != 0)
            .map_or(3, |&(_, status)| status);
        if self.master & VECTOR_INCLUDES_STATUS == 0 {
            self.vector
        } else if self.master & STATUS_HIGH == 0 {
            self.vector & !0x0e | status << 1
        } else {
            // In reverse order at bits 4 to 6
            let reversed = (status & 1) << 2 | status & 2 | status >> 2;
            self.vector & !0x70 | reversed << 4
        }
    }

    fn read_control(&mut self, channel: usize) -> u8 {
        let shared = match (self.channels[channel].selected, channel) {
            (2, 0) => self.vector_with_status(),
            (2, _) => self.vector,
            (3, 1) => self.pending(),
            _ => return self.channels[channel].read_control(),
        };
        self.channels[channel].selected = 0;
        shared
    }

    fn write_control(&mut self, channel: usize, value: u8) {
        match self.channels[channel].write_control(value) {
            2 => self.vector = value,
            9 => {
                self.master = value & 0x3f;
                // Bit 7 resets channel A and bit 6 channel B.
                for (n, channel) in self.channels.iter_mut().enumerate() {
                    if value >> (6 + n) & 1 != 0 {
                        channel.reset();
                    }
                }
            }
            _ => {}
        }
    }

    /// Returns false if there is no such register.
    pub fn access(&mut self, offset: u32, access: Access) -> bool {
        // Control and data of each channel are 16 bytes apart.
        if offset & !0x30 != 0 || access.len() != 1 {
            return false;
        }
        let n = (offset >> 5) as usize;
        let channel = &mut self.channels[n];
        let is_data = offset & 0x10 != 0;
        match access {
            Access::Read(data) if is_data => data[0] = channel.read_data(),
            Access::Read(data) => data[0] = self.read_control(n),
            Access::Write(data) if is_data => channel.write_data(data[0]),
            Access::Write(data) => self.write_control(n, data[0]),
        }
        true
    }
}

impl State for Channel {
    fn save(&self, to: &mut Writer) {
        let Self {
            selected,
            written,
            input,
            output,
            transmit_pending,
            first_was_read,
        } = self;
        to.section("serial-channel", 1, |to| {
            to.count(*selected);
            to.u8s(written);
            to.bytes(&Vec::from_iter(input.iter().copied()));
            to.bytes(output);
            to.bool(*transmit_pending);
            to.bool(*first_was_read);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("serial-channel", 1, |from, _| {
            *self = Self {
                selected: from.count(self.written.len() - 1)?,
                written: from.u8s()?,
                input: from.bytes(usize::MAX)?.into(),
                output: from.bytes(usize::MAX)?,
                transmit_pending: from.bool()?,
                first_was_read: from.bool()?,
            };
            Ok(())
        })
    }
}

impl State for SerialController {
    fn save(&self, to: &mut Writer) {
        let Self {
            channels,
            vector,
            master,
        } = self;
        to.section("serial", 1, |to| {
            channels.iter().for_each(|channel| channel.save(to));
            to.u8(*vector);
            to.u8(*master);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("serial", 1, |from, _| {
            for channel in &mut self.channels {
                channel.restore(from)?;
            }
            self.vector = from.u8()?;
            self.master = from.u8()?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_state::testing;

    const CONTROL_A: u32 = 0x20;
    const DATA_A: u32 = 0x30;

    fn read(serial: &mut SerialController, offset: u32) -> u8 {
        let mut data = [0];
        assert!(serial.access(offset, Access::Read(&mut data)));
        data[0]
    }

    fn write(serial: &mut SerialController, offset: u32, value: u8) {
        assert!(serial.access(offset, Access::Write(&[value])));
    }

    #[test]
    fn channels_transfer_bytes_independently() {
        let mut serial = SerialController::default();
        assert_eq!(read(&mut serial, CONTROL_A) & RECEIVED, 0);
        serial.receive(Port::A, b"hi");
        assert_eq!(read(&mut serial, 0) & RECEIVED, 0);
        assert_eq!(read(&mut serial, CONTROL_A) & RECEIVED, RECEIVED);
        assert_eq!(
            [read(&mut serial, DATA_A), read(&mut serial, DATA_A)],
            *b"hi"
        );
        assert_eq!(read(&mut serial, CONTROL_A) & RECEIVED, 0);
        write(&mut serial, DATA_A, b'x');
        write(&mut serial, 0x10, b'y');
        assert_eq!(serial.take_output(Port::A), b"x");
        assert_eq!(serial.take_output(Port::B), b"y");
        assert_eq!(serial.take_output(Port::A), b"");
    }

    /// A guest that sends to itself and never reads
    #[test]
    fn bytes_that_nobody_reads_have_a_limit() {
        let mut serial = SerialController::default();
        write(&mut serial, CONTROL_A, 8 | 6);
        write(&mut serial, CONTROL_A, LOOPBACK);
        for _ in 0..1 << 22 {
            write(&mut serial, DATA_A, 0);
        }
        let waiting = serial.channel(Port::A).input.len();
        assert!(waiting < 1 << 20, "{waiting} bytes wait");
    }

    #[test]
    fn registers_are_selected_for_one_access() {
        let mut serial = SerialController::default();
        // Register 12 through "point high", then back at register 0
        for value in [8 | 4, 0x5a, 8 | 4] {
            write(&mut serial, CONTROL_A, value);
        }
        assert_eq!(read(&mut serial, CONTROL_A), 0x5a);
        assert_ne!(read(&mut serial, CONTROL_A) & TRANSMIT_EMPTY, 0);
        // Loopback, then a reset that ends it
        write(&mut serial, CONTROL_A, 8 | 6);
        write(&mut serial, CONTROL_A, LOOPBACK);
        write(&mut serial, DATA_A, 7);
        assert_eq!(read(&mut serial, DATA_A), 7);
        write(&mut serial, CONTROL_A, 8 | 1);
        write(&mut serial, CONTROL_A, 0xc0);
        write(&mut serial, DATA_A, 7);
        assert_eq!(serial.take_output(Port::A), [7]);
    }

    fn write_register(serial: &mut SerialController, control: u32, register: u8, value: u8) {
        let point_high = if register >= 8 { 8 } else { 0 };
        write(serial, control, point_high | register & 7);
        write(serial, control, value);
    }

    fn read_register(serial: &mut SerialController, control: u32, register: u8) -> u8 {
        write(serial, control, register);
        read(serial, control)
    }

    #[test]
    fn interrupts_follow_reception_and_transmission() {
        let mut serial = SerialController::default();
        serial.receive(Port::A, b"ab");
        write_register(
            &mut serial,
            CONTROL_A,
            1,
            ON_ALL_CHARACTERS | TRANSMIT_INTERRUPT,
        );
        assert!(!serial.interrupts(Port::A));
        let enable = MASTER_INTERRUPT_ENABLE | VECTOR_INCLUDES_STATUS;
        write_register(&mut serial, CONTROL_A, 9, enable);
        write_register(&mut serial, CONTROL_A, 2, 0x81);
        assert!(serial.interrupts(Port::A) && !serial.interrupts(Port::B));
        assert_eq!(read_register(&mut serial, CONTROL_A, 3), 1 << 5);
        assert_eq!(read_register(&mut serial, CONTROL_A, 2), 0x81);
        assert_eq!(read_register(&mut serial, 0, 2), 0x81 | 6 << 1);
        read(&mut serial, DATA_A);
        assert!(serial.interrupts(Port::A));
        read(&mut serial, DATA_A);
        assert!(!serial.interrupts(Port::A));
        assert_eq!(read_register(&mut serial, 0, 2), 0x81 | 3 << 1);

        write(&mut serial, DATA_A, b'x');
        assert!(serial.interrupts(Port::A));
        assert_eq!(read_register(&mut serial, CONTROL_A, 3), 1 << 4);
        // Command: reset the transmitter's interrupt
        write(&mut serial, CONTROL_A, 5 << 3);
        assert!(!serial.interrupts(Port::A));
    }

    #[test]
    fn first_character_interrupts_once() {
        let mut serial = SerialController::default();
        write_register(&mut serial, 0, 1, ON_FIRST_CHARACTER);
        write_register(&mut serial, 0, 9, MASTER_INTERRUPT_ENABLE);
        serial.receive(Port::B, b"abc");
        assert!(serial.interrupts(Port::B));
        read(&mut serial, 0x10);
        assert!(!serial.interrupts(Port::B));
        // Command: enable it for the next character
        write(&mut serial, 0, 4 << 3);
        assert!(serial.interrupts(Port::B));
        // A reset of the other channel changes nothing, one of this does.
        write_register(&mut serial, 0, 9, 0x80 | MASTER_INTERRUPT_ENABLE);
        assert!(serial.interrupts(Port::B));
        write_register(&mut serial, 0, 9, 0x40 | MASTER_INTERRUPT_ENABLE);
        assert!(!serial.interrupts(Port::B));
    }

    #[test]
    fn other_accesses_are_refused() {
        let mut serial = SerialController::default();
        assert!(!serial.access(0x40, Access::Write(&[0])));
        assert!(!serial.access(0x21, Access::Write(&[0])));
        assert!(!serial.access(0x20, Access::Write(&[0, 0])));
    }

    /// Port A has input and a sent byte that nobody noticed, port B has output
    /// that the host did not fetch and a selected register.
    fn example() -> SerialController {
        let mut serial = SerialController::default();
        let reasons = ON_FIRST_CHARACTER | TRANSMIT_INTERRUPT;
        write_register(&mut serial, CONTROL_A, 1, reasons);
        let enable = MASTER_INTERRUPT_ENABLE | VECTOR_INCLUDES_STATUS;
        write_register(&mut serial, CONTROL_A, 9, enable);
        write_register(&mut serial, CONTROL_A, 2, 0x81);
        write_register(&mut serial, 0, 12, 0x5a);
        serial.receive(Port::A, b"abc");
        assert_eq!(read(&mut serial, DATA_A), b'a');
        write(&mut serial, DATA_A, b'x');
        write(&mut serial, 0x10, b'y');
        write(&mut serial, 0, 8 | 4);
        serial
    }

    #[test]
    fn restored_ports_continue() {
        let mut original = example();
        let mut copy = SerialController::default();
        testing::transfer(&original, &mut copy);
        for serial in [&mut original, &mut copy] {
            assert_eq!(read(serial, 0), 0x5a);
            assert_eq!(read_register(serial, 0, 2), 0x81 | 4 << 1);
            assert!(serial.interrupts(Port::A) && !serial.interrupts(Port::B));
            write(serial, CONTROL_A, 5 << 3);
            assert!(!serial.interrupts(Port::A), "the first byte was read");
            write(serial, CONTROL_A, 4 << 3);
            assert!(serial.interrupts(Port::A));
            assert_eq!([read(serial, DATA_A), read(serial, DATA_A)], *b"bc");
            assert_eq!(serial.take_output(Port::A), b"x");
            assert_eq!(serial.take_output(Port::B), b"y");
        }
    }

    #[test]
    fn damaged_state_is_harmless() {
        testing::damage(&example(), SerialController::default, |serial| {
            for offset in [0, CONTROL_A, DATA_A] {
                write(serial, offset, 2);
                read(serial, offset);
            }
            serial.interrupts(Port::A);
        });
    }
}
