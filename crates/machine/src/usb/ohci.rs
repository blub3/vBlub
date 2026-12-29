//! A USB host controller ("OpenHCI: Open Host Controller Interface
//! Specification for USB", release 1.0a; section numbers refer to it).
//!
//! The driver keeps lists of endpoints in RAM, each with a queue of transfers.
//! The controller works through them once per millisecond, a frame. Transfers
//! with guaranteed timing (isochronous) are left out: our devices have none.

use super::{Answer, Device, Gamepad, Handed, HandedPorts, Keyboard, Plugged, Pointer};
use crate::{TIME_BASE_HZ, board::Access, dbdma::Memory};
use std::mem;
use vblub_state::{Reader, State, StateError, Writer};

pub const REGISTER_BYTES: u32 = 0x1000;
const TICKS_PER_FRAME: u64 = TIME_BASE_HZ as u64 / 1000;

// Offsets of the registers (7)
const REVISION: u32 = 0x00;
const CONTROL: u32 = 0x04;
const COMMAND: u32 = 0x08;
const INTERRUPT_STATUS: u32 = 0x0c;
const INTERRUPT_ENABLE: u32 = 0x10;
const INTERRUPT_DISABLE: u32 = 0x14;
const COMMUNICATION_AREA: u32 = 0x18;
const PERIODIC_CURRENT: u32 = 0x1c;
const CONTROL_HEAD: u32 = 0x20;
const CONTROL_CURRENT: u32 = 0x24;
const BULK_HEAD: u32 = 0x28;
const BULK_CURRENT: u32 = 0x2c;
const DONE_HEAD: u32 = 0x30;
const FRAME_INTERVAL: u32 = 0x34;
const FRAME_REMAINING: u32 = 0x38;
const FRAME_NUMBER: u32 = 0x3c;
const PERIODIC_START: u32 = 0x40;
const LOW_SPEED_LIMIT: u32 = 0x44;
const HUB_A: u32 = 0x48;
const HUB_B: u32 = 0x4c;
const HUB_STATUS: u32 = 0x50;
const PORT_1: u32 = 0x54;

// Control
const PERIODIC_ENABLE: u32 = 1 << 2;
const CONTROL_ENABLE: u32 = 1 << 4;
const BULK_ENABLE: u32 = 1 << 5;
const STATE: u32 = 3 << 6;
const RESETTING: u32 = 0;
const OPERATIONAL: u32 = 2 << 6;
const SUSPENDED: u32 = 3 << 6;
const WAKEUP_ENABLE: u32 = 1 << 10;
const RESUMING: u32 = 1 << 6;

// Command
const HOST_RESET: u32 = 1;
const CONTROL_FILLED: u32 = 1 << 1;
const BULK_FILLED: u32 = 1 << 2;

// Interrupts
const DONE_WRITTEN: u32 = 1 << 1;
const FRAME_STARTED: u32 = 1 << 2;
const RESUME_NOTICED: u32 = 1 << 3;
const UNRECOVERABLE: u32 = 1 << 4;
const FRAME_OVERFLOW: u32 = 1 << 5;
const HUB_CHANGED: u32 = 1 << 6;
const MASTER_ENABLE: u32 = 1 << 31;

/// Ports always have power, and nothing reports an overload.
const HUB_DESCRIPTION: u32 = 1 << 12 | 1 << 9;

// Port status
const CONNECTED: u32 = 1;
const PORT_ENABLED: u32 = 1 << 1;
const PORT_SUSPENDED: u32 = 1 << 2;
const PORT_POWERED: u32 = 1 << 8;
const PORT_SLOW: u32 = 1 << 9;
/// The same bits 16 places higher tell that one changed.
const CHANGE: u32 = 16;
const RESET_DONE: u32 = 1 << 20;
const PORT_CHANGES: u32 = 0x1f << CHANGE;
/// After a reset of the bus the hub notices its devices again.
const NEW_PORT: u32 = PORT_POWERED | CONNECTED | CONNECTED << CHANGE;
// What writing ones to the port status does
const DISABLE_PORT: u32 = 1;
const ENABLE_PORT: u32 = 1 << 1;
const SUSPEND_PORT: u32 = 1 << 2;
const RESUME_PORT: u32 = 1 << 3;
const RESET_PORT: u32 = 1 << 4;

// Offsets in the communication area (4.4)
const AREA_FRAME_NUMBER: u32 = 0x80;
const AREA_DONE_HEAD: u32 = 0x84;

// Endpoint descriptor (4.2)
const SKIP: u32 = 1 << 14;
const ISOCHRONOUS: u32 = 1 << 15;
/// In the pointer to the first transfer
const HALTED: u32 = 1;
const TOGGLE_CARRY: u32 = 2;
const POINTER: u32 = !0xf;

// Transfer descriptor (4.3.1)
const SHORT_ALLOWED: u32 = 1 << 18;
const TOGGLE: u32 = 1 << 24;
/// The toggle is that of the transfer, not that of the endpoint.
const OWN_TOGGLE: u32 = 1 << 25;
const NO_DELAYED_INTERRUPT: u32 = 7;

// Condition codes (4.3.3)
const NO_ERROR: u32 = 0;
const STALLED: u32 = 4;
const NO_RESPONSE: u32 = 5;
const TOO_MUCH_DATA: u32 = 8;
const TOO_LITTLE_DATA: u32 = 9;

/// So much can be done in a frame, as a limit against lists that lead in circles: an
/// endpoint, a packet and 32 bytes of data count as one. That is much more than a real
/// bus has time for, but takes clearly less than a frame.
const WORK_PER_FRAME: u32 = 1500;

/// What may still be done
struct Work {
    /// In this frame
    left: u32,
    /// Looking for the driver takes as long as many frames. Once is enough for all
    /// frames that are due.
    may_search: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Token {
    Setup,
    Out,
    In,
}

/// How a transfer ended
enum Progress {
    /// The device was not ready: try again in the next frame.
    Waiting,
    Finished,
}

/// An address that is not in RAM: the controller stops.
struct BadAddress;

const KEYBOARD_PORT: usize = 0;
const POINTER_PORT: usize = 1;
const GAMEPAD_PORT: usize = 2;

pub struct Controller<P = Own> {
    control: u32,
    command: u32,
    status: u32,
    enabled: u32,
    area: u32,
    control_head: u32,
    bulk_head: u32,
    done_head: u32,
    /// Frames until the driver wants to know about finished transfers
    done_delay: u32,
    frame_interval: u32,
    frame_number: u16,
    periodic_start: u32,
    low_speed_limit: u32,
    remote_wakeup: u32,
    /// When the next frame starts
    next_frame: Option<u64>,
    /// Port status registers
    ports: Vec<u32>,
    plugged: P,
}

/// The devices that vBlub itself makes
#[derive(Default)]
pub struct Own {
    keyboard: Keyboard,
    pointer: Pointer,
    /// With it, there is a third port.
    gamepad: Option<Gamepad>,
}

impl Plugged for Own {
    fn device(&mut self, port: usize) -> Option<&mut dyn Device> {
        Some(match port {
            KEYBOARD_PORT => &mut self.keyboard,
            POINTER_PORT => &mut self.pointer,
            _ => self.gamepad.as_mut()?,
        })
    }

    fn is_slow(&self, _: usize) -> bool {
        false
    }

    fn end_frame(&mut self) {
        self.keyboard.end_frame();
        self.pointer.end_frame();
        if let Some(gamepad) = &mut self.gamepad {
            gamepad.end_frame();
        }
    }

    fn restart(&mut self) {
        self.keyboard.restart();
        self.pointer.restart();
        if let Some(gamepad) = &mut self.gamepad {
            gamepad.restart();
        }
    }
}

impl Default for Controller<Own> {
    fn default() -> Self {
        Self::with(Own::default(), POINTER_PORT + 1)
    }
}

impl Default for Controller<HandedPorts> {
    fn default() -> Self {
        Self::with(HandedPorts::default(), HandedPorts::PORTS)
    }
}

impl<P: Plugged> Controller<P> {
    fn with(plugged: P, ports: usize) -> Self {
        let mut new = Self {
            control: RESETTING,
            command: 0,
            status: 0,
            enabled: 0,
            area: 0,
            control_head: 0,
            bulk_head: 0,
            done_head: 0,
            done_delay: NO_DELAYED_INTERRUPT,
            frame_interval: 0x2edf,
            frame_number: 0,
            periodic_start: 0,
            low_speed_limit: 0x628,
            remote_wakeup: 0,
            next_frame: None,
            ports: vec![0; ports],
            plugged,
        };
        (0..ports).for_each(|port| new.ports[port] = new.new_port(port));
        new
    }

    /// The status of a port after a reset of the bus
    fn new_port(&mut self, port: usize) -> u32 {
        let slow = if self.plugged.is_slow(port) {
            PORT_SLOW
        } else {
            0
        };
        match self.plugged.device(port) {
            Some(_) => NEW_PORT | slow,
            None => PORT_POWERED,
        }
    }
}

fn read_words<const N: usize>(memory: &Memory, address: u32) -> Result<[u32; N], BadAddress> {
    let mut words = [0; N];
    for (address, word) in (address..).step_by(4).zip(&mut words) {
        let mut bytes = [0; 4];
        memory.read(address, &mut bytes).ok_or(BadAddress)?;
        *word = u32::from_le_bytes(bytes);
    }
    Ok(words)
}

fn write_word(memory: &Memory, address: u32, value: u32) -> Result<(), BadAddress> {
    memory
        .write(address, &value.to_le_bytes())
        .ok_or(BadAddress)
}

/// The bytes a transfer still has to move. They may lie in two pages of 4 KB
/// that do not follow each other: that of the first and that of the last byte.
struct Buffer {
    next: u32,
    last: u32,
}

impl Buffer {
    fn len(&self) -> usize {
        if self.next == 0 {
            return 0;
        }
        let (first, last) = (self.next & 0xfff, self.last & 0xfff);
        let same_page = self.next >> 12 == self.last >> 12;
        let end = if same_page { last } else { 0x1000 + last };
        (end + 1).saturating_sub(first) as usize
    }

    /// Address of the byte `offset` places after the next
    fn address(&self, offset: usize) -> u32 {
        let position = (self.next & 0xfff) + offset as u32;
        if position < 0x1000 {
            self.next + offset as u32
        } else {
            self.last & !0xfff | (position & 0xfff)
        }
    }

    fn read(&self, memory: &Memory, count: usize) -> Result<Vec<u8>, BadAddress> {
        let mut data = vec![0; count];
        for (offset, byte) in data.iter_mut().enumerate() {
            let byte = std::slice::from_mut(byte);
            memory.read(self.address(offset), byte).ok_or(BadAddress)?;
        }
        Ok(data)
    }

    fn write(&self, memory: &Memory, data: &[u8]) -> Result<(), BadAddress> {
        for (offset, byte) in data.iter().enumerate() {
            memory
                .write(self.address(offset), &[*byte])
                .ok_or(BadAddress)?;
        }
        Ok(())
    }

    /// Moves on. After the last byte the next address is zero.
    fn advance(&mut self, count: usize) {
        self.next = if count == self.len() {
            0
        } else {
            self.address(count)
        };
    }
}

impl Controller<Own> {
    pub fn keyboard(&mut self) -> &mut Keyboard {
        &mut self.plugged.keyboard
    }

    pub fn pointer(&mut self) -> &mut Pointer {
        &mut self.plugged.pointer
    }

    pub fn gamepad(&mut self) -> Option<&mut Gamepad> {
        self.plugged.gamepad.as_mut()
    }

    /// Before the machine starts, because the number of ports is fixed.
    pub fn add_gamepad(&mut self) {
        self.plugged.gamepad = Some(Gamepad::default());
        self.ports.resize(GAMEPAD_PORT + 1, NEW_PORT);
    }
}

impl Controller<HandedPorts> {
    /// Puts a device into a port, or takes away what is there.
    pub fn plug(&mut self, port: usize, device: Option<Handed>) {
        let had_device = self.ports[port] & CONNECTED != 0;
        let changes = self.ports[port] & PORT_CHANGES;
        if let Some(mut old) = mem::replace(&mut self.plugged.0[port], device) {
            old.reset();
        }
        let is_connected = self.plugged.0[port].is_some();
        self.ports[port] = self.new_port(port) | changes;
        if !had_device && !is_connected {
            return;
        }
        self.ports[port] |= CONNECTED << CHANGE;
        self.report_ports();
        // The guest sleeps when nothing is plugged in.
        if self.control & STATE == SUSPENDED && self.control & WAKEUP_ENABLE != 0 {
            self.control = self.control & !STATE | RESUMING;
            self.status |= RESUME_NOTICED;
        }
    }

    pub fn is_free(&self, port: usize) -> bool {
        self.plugged.0[port].is_none()
    }
}

impl<P: Plugged> Controller<P> {
    pub fn interrupt(&self) -> bool {
        self.enabled & MASTER_ENABLE != 0 && self.status & self.enabled != 0
    }

    pub fn deadline(&self) -> Option<u64> {
        self.next_frame
    }

    /// Returns false for registers that do not exist.
    pub fn access(&mut self, offset: u32, access: Access, now: u64) -> bool {
        if !offset.is_multiple_of(4) {
            return false;
        }
        match access {
            Access::Read(data) => {
                let (value, known) = match self.read(offset, now) {
                    Some(value) => (value, true),
                    None => (0, false),
                };
                let Ok(data) = <&mut [u8; 4]>::try_from(data) else {
                    return false;
                };
                *data = value.to_le_bytes();
                known
            }
            Access::Write(data) => <[u8; 4]>::try_from(data)
                .is_ok_and(|data| self.write(offset, u32::from_le_bytes(data), now)),
        }
    }

    fn read(&self, offset: u32, now: u64) -> Option<u32> {
        Some(match offset {
            REVISION => 0x10,
            CONTROL => self.control,
            COMMAND => self.command,
            INTERRUPT_STATUS => self.status,
            INTERRUPT_ENABLE | INTERRUPT_DISABLE => self.enabled,
            COMMUNICATION_AREA => self.area,
            // Lists are always finished when the driver looks.
            PERIODIC_CURRENT | CONTROL_CURRENT | BULK_CURRENT => 0,
            CONTROL_HEAD => self.control_head,
            BULK_HEAD => self.bulk_head,
            DONE_HEAD => self.done_head,
            FRAME_INTERVAL => self.frame_interval,
            FRAME_REMAINING => self.frame_remaining(now),
            FRAME_NUMBER => self.frame_number.into(),
            PERIODIC_START => self.periodic_start,
            LOW_SPEED_LIMIT => self.low_speed_limit,
            HUB_A => HUB_DESCRIPTION | self.ports.len() as u32,
            HUB_B => 0,
            HUB_STATUS => self.remote_wakeup,
            _ => *self.ports.get(port_index(offset)?)?,
        })
    }

    /// Bit times, 12 per microsecond, until the next frame
    fn frame_remaining(&self, now: u64) -> u32 {
        let ticks = self.next_frame.map_or(0, |next| next.saturating_sub(now));
        let ticks = ticks.min(TICKS_PER_FRAME);
        let length = u64::from(self.frame_interval & 0x3fff);
        let toggle = self.frame_interval & 1 << 31;
        toggle | (ticks * length / TICKS_PER_FRAME) as u32
    }

    fn write(&mut self, offset: u32, value: u32, now: u64) -> bool {
        match offset {
            CONTROL => self.set_control(value & 0x7ff, now),
            COMMAND if value & HOST_RESET != 0 => self.reset(),
            COMMAND => self.command |= value & (CONTROL_FILLED | BULK_FILLED),
            INTERRUPT_STATUS => self.status &= !value,
            INTERRUPT_ENABLE => self.enabled |= value & 0xc000_007f,
            INTERRUPT_DISABLE => self.enabled &= !value,
            COMMUNICATION_AREA => self.area = value & !0xff,
            CONTROL_HEAD => self.control_head = value & POINTER,
            BULK_HEAD => self.bulk_head = value & POINTER,
            FRAME_INTERVAL => self.frame_interval = value & 0xffff_3fff,
            PERIODIC_START => self.periodic_start = value & 0x3fff,
            LOW_SPEED_LIMIT => self.low_speed_limit = value & 0xfff,
            HUB_STATUS => {
                const WAKEUP: u32 = 1 << 15;
                const CLEAR_WAKEUP: u32 = 1 << 31;
                if value & CLEAR_WAKEUP != 0 {
                    self.remote_wakeup = 0;
                }
                self.remote_wakeup |= value & WAKEUP;
            }
            // Read-only, or without a function here
            REVISION | PERIODIC_CURRENT | CONTROL_CURRENT | BULK_CURRENT | DONE_HEAD
            | FRAME_REMAINING | FRAME_NUMBER | HUB_A | HUB_B => {}
            _ => {
                let port = port_index(offset).filter(|port| *port < self.ports.len());
                let Some(port) = port else {
                    return false;
                };
                self.write_port(port, value);
                self.report_ports();
            }
        }
        true
    }

    fn set_control(&mut self, value: u32, now: u64) {
        let old = mem::replace(&mut self.control, value) & STATE;
        match value & STATE {
            OPERATIONAL if old != OPERATIONAL => {
                self.next_frame = Some(now + TICKS_PER_FRAME);
                self.report_ports();
            }
            OPERATIONAL => {}
            state => {
                self.next_frame = None;
                if state == RESETTING {
                    for port in 0..self.ports.len() {
                        if let Some(device) = self.plugged.device(port) {
                            device.reset();
                        }
                        self.ports[port] = self.new_port(port);
                    }
                }
            }
        }
    }

    /// Power-on
    pub fn restart(&mut self) {
        self.plugged.restart();
        *self = Self::with(mem::take(&mut self.plugged), self.ports.len());
    }

    /// The reset by software (7.1.3), which leaves the hub alone
    fn reset(&mut self) {
        let ports = mem::take(&mut self.ports);
        *self = Self {
            control: SUSPENDED,
            ports,
            ..Self::with(mem::take(&mut self.plugged), 0)
        };
    }

    fn report_ports(&mut self) {
        if self.ports.iter().any(|port| port & PORT_CHANGES != 0) {
            self.status |= HUB_CHANGED;
        }
    }

    /// Works through the frames up to now.
    pub fn update(&mut self, now: u64, memory: &Memory) {
        let mut work = Work {
            left: 0,
            may_search: true,
        };
        let late = self.next_frame.map_or(0, |frame| now.saturating_sub(frame));
        if late > MOST_LATE {
            self.skip_frames((late - MOST_LATE).div_ceil(TICKS_PER_FRAME));
        }
        while let Some(frame) = self.next_frame.filter(|frame| *frame <= now) {
            self.next_frame = Some(frame + TICKS_PER_FRAME);
            work.left = WORK_PER_FRAME;
            match self.run_frame(&mut work, memory) {
                Ok(()) if work.left > 0 => {}
                // Making up for all that are late could take longer than they do, and
                // then there would be more and more.
                Ok(()) => self.skip_frames((now - frame) / TICKS_PER_FRAME),
                Err(BadAddress) => {
                    self.status |= UNRECOVERABLE;
                    self.next_frame = None;
                }
            }
        }
    }

    /// Lets frames pass in which nothing is transferred.
    fn skip_frames(&mut self, count: u64) {
        let old = u64::from(self.frame_number);
        self.frame_number = (old + count) as u16;
        if (old + count) >> 15 != old >> 15 {
            self.status |= FRAME_OVERFLOW;
        }
        if self.done_delay != NO_DELAYED_INTERRUPT {
            self.done_delay = u64::from(self.done_delay).saturating_sub(count) as u32;
        }
        if let Some(next) = &mut self.next_frame {
            *next += count * TICKS_PER_FRAME;
        }
    }

    fn run_frame(&mut self, work: &mut Work, memory: &Memory) -> Result<(), BadAddress> {
        self.write_done_head(memory)?;
        let old = self.frame_number;
        self.frame_number = old.wrapping_add(1);
        if (old ^ self.frame_number) >> 15 != 0 {
            self.status |= FRAME_OVERFLOW;
        }
        // The upper half becomes zero.
        write_word(
            memory,
            self.area + AREA_FRAME_NUMBER,
            self.frame_number.into(),
        )?;
        self.status |= FRAME_STARTED;

        if self.control & PERIODIC_ENABLE != 0 {
            let slot = u32::from(self.frame_number) & 31;
            let [head] = read_words(memory, self.area + 4 * slot)?;
            self.run_list(head & POINTER, true, work, memory)?;
        }
        for (enable, filled) in [(CONTROL_ENABLE, CONTROL_FILLED), (BULK_ENABLE, BULK_FILLED)] {
            if self.control & enable != 0 && self.command & filled != 0 {
                self.command &= !filled;
                let head = if enable == CONTROL_ENABLE {
                    self.control_head
                } else {
                    self.bulk_head
                };
                if self.run_list(head, false, work, memory)? {
                    self.command |= filled;
                }
            }
        }
        self.plugged.end_frame();
        Ok(())
    }

    /// Hands the finished transfers to the driver (6.4.4).
    fn write_done_head(&mut self, memory: &Memory) -> Result<(), BadAddress> {
        if self.done_delay == NO_DELAYED_INTERRUPT {
            return Ok(());
        }
        if self.done_delay > 0 {
            self.done_delay -= 1;
            return Ok(());
        }
        // The driver has not seen the last list yet.
        if self.status & DONE_WRITTEN != 0 {
            return Ok(());
        }
        let others = u32::from(self.status & self.enabled != 0);
        write_word(memory, self.area + AREA_DONE_HEAD, self.done_head | others)?;
        self.done_head = 0;
        self.done_delay = NO_DELAYED_INTERRUPT;
        self.status |= DONE_WRITTEN;
        Ok(())
    }

    /// Serves each endpoint of a list, with one transfer if it is periodic. Returns
    /// whether there was something to do, or may be more.
    fn run_list(
        &mut self,
        head: u32,
        is_periodic: bool,
        work: &mut Work,
        memory: &Memory,
    ) -> Result<bool, BadAddress> {
        let mut address = head;
        let mut busy = false;
        while address != 0 {
            if work.left == 0 {
                return Ok(true);
            }
            work.left -= 1;
            let [flags, tail, _, next] = read_words(memory, address)?;
            if flags & (SKIP | ISOCHRONOUS) == 0 {
                while work.left > 0 {
                    let [first] = read_words(memory, address + 8)?;
                    if first & HALTED != 0 || first & POINTER == tail & POINTER {
                        break;
                    }
                    busy = true;
                    let progress = self.run_transfer(address, flags, first, work, memory)?;
                    if is_periodic || matches!(progress, Progress::Waiting) {
                        break;
                    }
                }
            }
            address = next & POINTER;
        }
        Ok(busy)
    }

    fn run_transfer(
        &mut self,
        endpoint: u32,
        endpoint_flags: u32,
        head: u32,
        work: &mut Work,
        memory: &Memory,
    ) -> Result<Progress, BadAddress> {
        let transfer = head & POINTER;
        let [mut flags, next, following, last] = read_words(memory, transfer)?;
        let mut buffer = Buffer { next, last };
        let token = match (endpoint_flags >> 11 & 3, flags >> 19 & 3) {
            (1, _) | (0 | 3, 1) => Token::Out,
            (2, _) | (0 | 3, 2) => Token::In,
            _ => Token::Setup,
        };
        let mut toggle = if flags & OWN_TOGGLE != 0 {
            flags & TOGGLE != 0
        } else {
            head & TOGGLE_CARRY != 0
        };
        let packet = (endpoint_flags >> 16 & 0x7ff).max(1) as usize;
        let number = (endpoint_flags >> 7 & 0xf) as u8;
        let port = (0..self.ports.len()).find(|port| {
            let device = self.plugged.device(*port);
            let address = device.map(|device| u32::from(device.address()));
            self.ports[*port] & PORT_ENABLED != 0 && address == Some(endpoint_flags & 0x7f)
        });

        let code = 'transfer: {
            let Some(device) = port.and_then(|port| self.plugged.device(port)) else {
                break 'transfer NO_RESPONSE;
            };
            let limit = if device.takes_transfers() {
                usize::MAX
            } else {
                packet
            };
            loop {
                let count = buffer.len().min(limit);
                let is_over = work.left == 0;
                work.left = work.left.saturating_sub(1 + count as u32 / 32);
                let answer = match token {
                    // The rest comes in the next frame.
                    _ if is_over => Answer::NotReady,
                    Token::In => device.input(number, count),
                    Token::Out => device.output(number, &buffer.read(memory, count)?),
                    Token::Setup => match <[u8; 8]>::try_from(buffer.read(memory, count)?) {
                        Ok(request) => {
                            // SET_CONFIGURATION
                            let switches_on = request[..2] == [0, 9] && request[2] != 0;
                            if switches_on && !mem::replace(&mut work.may_search, false) {
                                Answer::NotReady
                            } else {
                                if switches_on {
                                    device.before_configuration(&|| {
                                        super::darwin::mouse_driver(memory)
                                    });
                                }
                                device.setup(request)
                            }
                        }
                        Err(_) => Answer::Stall,
                    },
                };
                let data = match answer {
                    Answer::Data(data) => data,
                    Answer::NotReady => {
                        // What was moved so far stays done.
                        write_word(memory, transfer + 4, buffer.next)?;
                        flags = flags & !TOGGLE | OWN_TOGGLE | if toggle { TOGGLE } else { 0 };
                        write_word(memory, transfer, flags)?;
                        return Ok(Progress::Waiting);
                    }
                    Answer::Stall => break 'transfer STALLED,
                    Answer::Silent => break 'transfer NO_RESPONSE,
                };
                let moved = if token == Token::In {
                    data.len()
                } else {
                    count
                };
                // A packet that is not full ends a transfer, even an empty one.
                let packets = if moved < count {
                    moved / packet + 1
                } else {
                    moved.div_ceil(packet).max(1)
                };
                toggle ^= !packets.is_multiple_of(2);
                if token != Token::In {
                    buffer.advance(count);
                } else if data.len() > count {
                    break 'transfer TOO_MUCH_DATA;
                } else {
                    buffer.write(memory, &data)?;
                    if data.len() < count {
                        buffer.advance(data.len());
                        break 'transfer if flags & SHORT_ALLOWED != 0 {
                            NO_ERROR
                        } else {
                            TOO_LITTLE_DATA
                        };
                    }
                    buffer.advance(count);
                }
                if buffer.len() == 0 {
                    break NO_ERROR;
                }
            }
        };

        // The transfer moves from the endpoint's queue to the finished ones.
        flags = flags & 0x00ff_ffff | OWN_TOGGLE | code << 28 | if toggle { TOGGLE } else { 0 };
        write_word(memory, transfer, flags)?;
        write_word(memory, transfer + 4, buffer.next)?;
        write_word(memory, transfer + 8, self.done_head)?;
        self.done_head = transfer;
        self.done_delay = self
            .done_delay
            .min(if code == NO_ERROR { flags >> 21 & 7 } else { 0 });
        let carry = if toggle { TOGGLE_CARRY } else { 0 };
        let halted = if code == NO_ERROR { 0 } else { HALTED };
        write_word(memory, endpoint + 8, following & POINTER | carry | halted)?;
        Ok(Progress::Finished)
    }

    fn write_port(&mut self, port: usize, value: u32) {
        if value & RESET_PORT != 0
            && let Some(device) = self.plugged.device(port)
        {
            device.reset();
        }
        let status = &mut self.ports[port];
        *status &= !(value & PORT_CHANGES);
        // Whoever wants something from an empty port learns that it is empty.
        if *status & CONNECTED == 0 {
            if value & (ENABLE_PORT | SUSPEND_PORT | RESET_PORT) != 0 {
                *status |= CONNECTED << CHANGE;
            }
            return;
        }
        if value & DISABLE_PORT != 0 {
            *status &= !PORT_ENABLED;
        }
        if value & ENABLE_PORT != 0 {
            *status |= PORT_ENABLED;
        }
        if value & SUSPEND_PORT != 0 && *status & PORT_ENABLED != 0 {
            *status |= PORT_SUSPENDED;
        }
        if value & RESUME_PORT != 0 && *status & PORT_SUSPENDED != 0 {
            *status &= !PORT_SUSPENDED;
            *status |= PORT_SUSPENDED << CHANGE;
        }
        // A reset takes 10 ms in reality; here it is over at once.
        if value & RESET_PORT != 0 {
            *status &= !PORT_SUSPENDED;
            *status |= PORT_ENABLED | RESET_DONE;
        }
    }
}

fn port_index(offset: u32) -> Option<usize> {
    Some(offset.checked_sub(PORT_1)? as usize / 4)
}

/// So late, a machine makes up for each frame that it missed, as it should if its host was
/// slow. The program gives it at most 100 ms at once, and more only if somebody holds
/// it up. Older frames are only counted.
const MOST_LATE: u64 = 2 * TIME_BASE_HZ as u64;

/// A frame later than this cannot be, and would make sums overflow.
const LATEST_FRAME: u64 = u64::MAX / 2;

impl<P: Plugged> Controller<P> {
    /// All registers but those of the ports. `news` are interrupts that only the
    /// saved machine gets.
    fn save_registers(&self, news: u32, to: &mut Writer) {
        let Self {
            control,
            command,
            status,
            enabled,
            area,
            control_head,
            bulk_head,
            done_head,
            done_delay,
            frame_interval,
            frame_number,
            periodic_start,
            low_speed_limit,
            remote_wakeup,
            next_frame,
            ports: _,
            plugged: _,
        } = self;
        to.u32(*control);
        to.u32(*command);
        to.u32(*status | news);
        to.u32(*enabled);
        to.u32(*area);
        to.u32(*control_head);
        to.u32(*bulk_head);
        to.u32(*done_head);
        to.u32(*done_delay);
        to.u32(*frame_interval);
        to.u16(*frame_number);
        to.u32(*periodic_start);
        to.u32(*low_speed_limit);
        to.u32(*remote_wakeup);
        to.option(*next_frame, Writer::u64);
    }

    fn restore_registers(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.control = from.u32()?;
        self.command = from.u32()?;
        self.status = from.u32()?;
        self.enabled = from.u32()?;
        self.area = from.u32()?;
        self.control_head = from.u32()?;
        self.bulk_head = from.u32()?;
        self.done_head = from.u32()?;
        self.done_delay = from.u32()?;
        self.frame_interval = from.u32()?;
        self.frame_number = from.u16()?;
        self.periodic_start = from.u32()?;
        self.low_speed_limit = from.u32()?;
        self.remote_wakeup = from.u32()?;
        self.next_frame = from.option(Reader::u64)?;

        // The registers never hold other addresses.
        from.check(self.area & 0xff == 0, "communication area")?;
        let heads = self.control_head | self.bulk_head | self.done_head;
        from.check(heads & !POINTER == 0, "address of a list")?;
        from.check(self.done_delay <= NO_DELAYED_INTERRUPT, "delay")?;
        let next = self.next_frame.unwrap_or(0);
        from.check(next <= LATEST_FRAME, "start of the next frame")
    }
}

impl State for Controller<Own> {
    fn save(&self, to: &mut Writer) {
        let Own {
            keyboard,
            pointer,
            gamepad,
        } = &self.plugged;
        to.section("usb", 2, |to| {
            self.save_registers(0, to);
            for port in &self.ports[..GAMEPAD_PORT] {
                to.u32(*port);
            }
            keyboard.save(to);
            pointer.save(to);
            to.bool(gamepad.is_some());
            if let Some(gamepad) = gamepad {
                to.u32(self.ports[GAMEPAD_PORT]);
                gamepad.save(to);
            }
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("usb", 2, |from, version| {
            self.restore_registers(from)?;
            let ports: [u32; GAMEPAD_PORT] = from.u32s()?;
            self.ports[..GAMEPAD_PORT].copy_from_slice(&ports);
            self.plugged.keyboard.restore(from)?;
            self.plugged.pointer.restore(from)?;
            // The first version knew no gamepad.
            let has_gamepad = version > 1 && from.bool()?;
            from.check_same(has_gamepad == self.plugged.gamepad.is_some(), "gamepad")?;
            if let Some(gamepad) = &mut self.plugged.gamepad {
                self.ports[GAMEPAD_PORT] = from.u32()?;
                gamepad.restore(from)?;
            }
            Ok(())
        })
    }
}

/// Devices of the computer are not saved: they stay with the running machine,
/// and for the saved one they were pulled out.
impl State for Controller<HandedPorts> {
    fn save(&self, to: &mut Writer) {
        to.section("usb devices", 1, |to| {
            let has_devices = self.ports.iter().any(|port| port & CONNECTED != 0);
            self.save_registers(if has_devices { HUB_CHANGED } else { 0 }, to);
            for port in &self.ports {
                let news = (*port & CONNECTED) << CHANGE;
                to.u32(PORT_POWERED | *port & PORT_CHANGES | news);
            }
        });
    }

    /// Only for a controller without devices
    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("usb devices", 1, |from, _| {
            self.restore_registers(from)?;
            self.ports = from.u32s::<{ HandedPorts::PORTS }>()?.to_vec();
            let is_empty = |port: &u32| port & !PORT_CHANGES == PORT_POWERED;
            from.check(self.ports.iter().all(is_empty), "port of a USB device")?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            Handed, Order, Speed,
            handed::{self, tests::Made},
            printer::{self, Printer},
        },
        *,
    };
    use vblub_ppc::{Bus, Ram};
    use vblub_state::testing;

    const RAM_BYTES: u32 = 0x4000;
    const AREA: u32 = 0x1000;
    /// Endpoints: requests, and reports of the pointer
    const REQUESTS: u32 = 0x2000;
    const REPORTS: u32 = 0x2010;
    const TRANSFERS: u32 = 0x2100;
    const DATA: u32 = 0x3000;

    const SETUP: u32 = 0;
    const OUT: u32 = 1;
    const IN: u32 = 2;

    struct Setup<P = Own> {
        ram: Ram,
        controller: Controller<P>,
        now: u64,
        /// How many transfers there were
        transfers: u32,
    }

    impl<P: Plugged> Setup<P>
    where
        Controller<P>: Default + State,
    {
        fn memory(ram: &Ram) -> Memory<'_> {
            Memory {
                ram,
                bytes: RAM_BYTES,
            }
        }

        fn put(&self, address: u32, words: &[u32]) {
            for (address, word) in (address..).step_by(4).zip(words) {
                let written = write_word(&Self::memory(&self.ram), address, *word);
                assert!(written.is_ok());
            }
        }

        fn get(&self, address: u32) -> u32 {
            self.ram.read_u32(address).unwrap().swap_bytes()
        }

        fn write(&mut self, register: u32, value: u32) {
            let access = Access::Write(&value.to_le_bytes());
            assert!(self.controller.access(register, access, self.now));
        }

        /// Adds a transfer to an endpoint's queue, whose end is always empty.
        fn queue(&mut self, endpoint: u32, token: u32, address: u32, bytes: u32) {
            let transfer = self.get(endpoint + 4);
            self.transfers += 1;
            let next = TRANSFERS + 16 * self.transfers;
            // Report it two frames later.
            let flags = token << 19 | 2 << 21 | SHORT_ALLOWED;
            let (first, last) = if bytes == 0 {
                (0, 0)
            } else {
                (address, address + bytes - 1)
            };
            self.put(transfer, &[flags, first, next, last]);
            self.put(endpoint + 4, &[next]);
            self.write(COMMAND, CONTROL_FILLED);
        }

        fn frame(&mut self) {
            self.now += TICKS_PER_FRAME;
            self.controller.update(self.now, &Self::memory(&self.ram));
        }

        fn prepare() -> Self {
            let mut setup = Self {
                ram: Ram::new(RAM_BYTES as usize),
                controller: Controller::default(),
                now: 1000,
                transfers: 0,
            };
            // Packets of 8 bytes at address 0, endpoint 0; then endpoint 1
            setup.put(REQUESTS, &[8 << 16, TRANSFERS, TRANSFERS, 0]);
            let last = TRANSFERS + 0xf00;
            setup.put(REPORTS, &[8 << 16 | 1 << 7 | 2 << 11, last, last, 0]);
            (0..32).for_each(|n| setup.put(AREA + 4 * n, &[REPORTS]));
            setup.write(COMMUNICATION_AREA, AREA);
            setup.write(CONTROL_HEAD, REQUESTS);
            setup.write(INTERRUPT_ENABLE, MASTER_ENABLE | DONE_WRITTEN);
            let lists = PERIODIC_ENABLE | CONTROL_ENABLE;
            setup.write(CONTROL, OPERATIONAL | lists);
            setup
        }

        /// A new machine with the same RAM and the saved controller
        fn restored(&self) -> Self {
            let ram = Ram::new(RAM_BYTES as usize);
            for address in (0..RAM_BYTES).step_by(4) {
                let word = self.ram.read_u32(address).unwrap();
                ram.write_u32(address, word).unwrap();
            }
            let mut controller = Controller::<P>::default();
            testing::transfer(&self.controller, &mut controller);
            Self {
                ram,
                controller,
                ..*self
            }
        }
    }

    impl Setup {
        fn new() -> Self {
            let mut setup = Self::prepare();
            setup.write(PORT_1 + 4 * POINTER_PORT as u32, RESET_PORT);
            setup
        }

        /// Half of a description was read, the finished transfers are not
        /// reported yet, and a movement waits for the next question.
        fn example() -> Self {
            let mut setup = Self::new();
            setup.put(DATA, &[0x0001_0900, 0]);
            setup.queue(REQUESTS, SETUP, DATA, 8);
            setup.queue(REQUESTS, IN, 0, 0);
            setup.frame();
            setup.controller.pointer().move_to(Pointer::MAX, 0);
            setup.put(DATA, &[0x0100_0680, 0x0012_0000]);
            setup.queue(REQUESTS, SETUP, DATA, 8);
            setup.queue(REQUESTS, IN, DATA + 0x100, 8);
            setup.frame();
            assert_eq!(setup.get(REQUESTS + 8) & POINTER, setup.get(REQUESTS + 4));
            assert_eq!(setup.get(DATA + 0x100), 0x0110_0112);
            assert!(!setup.controller.interrupt());
            setup
        }
    }

    #[test]
    fn restored_controller_continues_transfers() {
        let mut original = Setup::example();
        let mut copy = original.restored();
        for setup in [&mut original, &mut copy] {
            setup.queue(REQUESTS, IN, DATA + 0x108, 10);
            setup.queue(REQUESTS, OUT, 0, 0);
            setup.frame();
            assert_eq!(setup.get(DATA + 0x108) & 0xffff, 0x1209);
            setup.queue(REPORTS, IN, DATA + 0x200, 6);
            setup.frame();
            // The right edge
            assert_eq!(setup.get(DATA + 0x200) >> 8 & 0xffff, 0x7fff - 2457);
            assert!(setup.controller.interrupt());
            assert_ne!(setup.get(AREA + AREA_DONE_HEAD), 0);
            assert_eq!(
                setup.controller.deadline(),
                Some(setup.now + TICKS_PER_FRAME)
            );
        }
        for address in (0..RAM_BYTES).step_by(4) {
            assert_eq!(original.get(address), copy.get(address), "{address:#x}");
        }
        let states = [&original, &copy].map(|setup| vblub_state::save(&setup.controller));
        assert!(states[0] == states[1]);
    }

    #[test]
    fn gamepad_has_a_port_of_its_own() {
        let mut setup = Setup::new();
        let ports = |setup: &Setup| setup.controller.read(HUB_A, setup.now).unwrap() & 0xff;
        assert_eq!(ports(&setup), 2);
        let port = PORT_1 + 4 * GAMEPAD_PORT as u32;
        assert_eq!(setup.controller.read(port, setup.now), None);

        setup.controller.add_gamepad();
        assert_eq!(ports(&setup), 3);
        assert_eq!(setup.controller.read(port, setup.now), Some(NEW_PORT));
        // Only this port is in use, so the gamepad answers at address 0.
        setup.write(PORT_1 + 4 * POINTER_PORT as u32, DISABLE_PORT);
        setup.write(port, RESET_PORT);
        setup.put(DATA, &[0x0100_0680, 0x0012_0000]);
        setup.queue(REQUESTS, SETUP, DATA, 8);
        setup.queue(REQUESTS, IN, DATA + 0x100, 18);
        setup.frame();
        assert_eq!(setup.get(DATA + 0x108), 0x0003_1209);

        let state = vblub_state::save(&setup.controller);
        let mut copy = Controller::<Own>::default();
        assert!(vblub_state::restore(&mut copy, &state).is_err());
        let mut copy = Controller::<Own>::default();
        copy.add_gamepad();
        vblub_state::restore(&mut copy, &state).unwrap();
        assert_eq!(
            copy.read(port, setup.now),
            Some(PORT_POWERED | CONNECTED | PORT_ENABLED | NEW_PORT | RESET_DONE)
        );
        // The guest finds it again after a restart.
        copy.restart();
        assert_eq!(copy.read(port, setup.now), Some(NEW_PORT));
        assert!(copy.gamepad().is_some());
    }

    /// The same lists for the other controller. Endpoint 1 is one for a stick.
    fn handed_setup() -> (Setup<HandedPorts>, Made) {
        let (device, made) = handed::tests::made(Speed::Full);
        let mut setup = Setup::<HandedPorts>::prepare();
        let port = PORT_1 + 4;
        assert_eq!(setup.controller.read(port, setup.now), Some(PORT_POWERED));
        // There is nothing to reset, which counts as news about the port.
        setup.write(port, RESET_PORT);
        let empty = PORT_POWERED | CONNECTED << CHANGE;
        assert_eq!(setup.controller.read(port, setup.now), Some(empty));
        setup.write(port, CONNECTED << CHANGE);
        setup.write(INTERRUPT_STATUS, u32::MAX);
        setup.write(INTERRUPT_ENABLE, HUB_CHANGED);

        setup.controller.plug(1, Some(device));
        assert!(setup.controller.interrupt());
        assert_eq!(setup.controller.read(port, setup.now), Some(NEW_PORT));
        setup.write(port, RESET_PORT);
        setup.write(port, PORT_CHANGES);
        setup.write(INTERRUPT_STATUS, u32::MAX);
        (setup, made)
    }

    #[test]
    fn whole_transfers_go_to_a_real_device() {
        let (mut setup, made) = handed_setup();
        setup.put(REPORTS, &[64 << 16 | 1 << 7 | 2 << 11]);
        setup.queue(REPORTS, IN, DATA + 0x200, 0x100);
        setup.frame();
        setup.frame();
        let (number, order) = made.take();
        let (endpoint, length) = (1, 0x100);
        assert_eq!(order, Order::Receive { endpoint, length });
        assert_ne!(setup.get(REPORTS + 8) & POINTER, setup.get(REPORTS + 4));
        // Two whole packets and a part of one: the next has the other toggle.
        made.answer(number, Ok(vec![7; 140]));
        setup.frame();
        let head = setup.get(REPORTS + 8);
        assert_eq!(head, setup.get(REPORTS + 4) | TOGGLE_CARRY);
        assert_eq!(setup.get(DATA + 0x200 + 136), 0x0707_0707);
        assert_eq!(setup.get(DATA + 0x200 + 140), 0);

        // The device is gone in the middle of a transfer.
        setup.queue(REPORTS, IN, DATA + 0x400, 64);
        setup.frame();
        let (number, _) = made.take();
        setup.controller.plug(1, None);
        assert_eq!(made.take().1, Order::Cancel(number));
        let port = setup.controller.read(PORT_1 + 4, setup.now);
        assert_eq!(port, Some(PORT_POWERED | CONNECTED << CHANGE));
        setup.frame();
        assert_eq!(setup.get(REPORTS + 8) & HALTED, HALTED);
        setup.controller.plug(1, None);
    }

    #[test]
    fn saved_machine_has_lost_the_device() {
        let (setup, made) = handed_setup();
        let mut copy = setup.restored();
        assert!(copy.controller.interrupt());
        let port = copy.controller.read(PORT_1 + 4, copy.now);
        assert_eq!(port, Some(PORT_POWERED | CONNECTED << CHANGE));
        assert!(copy.controller.is_free(1));
        // The machine that went on still has it.
        assert!(!setup.controller.is_free(1) && !setup.controller.interrupt());
        assert!(made.take_all().is_empty());
        copy.controller.restart();
        let port = copy.controller.read(PORT_1 + 4, copy.now);
        assert_eq!(port, Some(PORT_POWERED));
    }

    #[test]
    fn new_device_wakes_the_bus() {
        let mut setup = Setup::<HandedPorts>::prepare();
        setup.write(INTERRUPT_ENABLE, RESUME_NOTICED);
        for (wakeup, state) in [(0, SUSPENDED), (WAKEUP_ENABLE, RESUMING)] {
            setup.write(CONTROL, SUSPENDED | wakeup);
            setup.controller.plug(0, None);
            assert_eq!(setup.controller.control & STATE, SUSPENDED);
            let (device, _) = handed::tests::made(Speed::Low);
            setup.controller.plug(0, Some(device));
            assert_eq!(setup.controller.control & STATE, state);
            assert_eq!(setup.controller.interrupt(), state == RESUMING);
            assert_ne!(setup.controller.ports[0] & PORT_SLOW, 0);
            setup.write(CONTROL, SUSPENDED);
            setup.controller.plug(0, None);
        }
    }

    /// The kernel in RAM decides, when the pointer is switched on.
    #[test]
    fn pointer_learns_the_driver() {
        let mut setup = Setup::new();
        let text = b"Darwin Kernel Version 8.0.0: Sat Mar 26";
        setup.ram.load(RAM_BYTES - 64, text).unwrap();
        for (request, corner) in [(0x0000_0900, 0x7fff - 2457), (0x0001_0900, 0x7fff)] {
            setup.put(DATA, &[request, 0]);
            setup.queue(REQUESTS, SETUP, DATA, 8);
            setup.queue(REQUESTS, IN, 0, 0);
            setup.frame();
            setup.controller.pointer().move_to(0, 0);
            setup.controller.pointer().move_to(Pointer::MAX, 0);
            let report = setup.controller.pointer().newest();
            assert_eq!(u16::from_le_bytes([report[1], report[2]]), corner);
        }
    }

    /// Every byte is printed once, though the printer is slow and runs out of
    /// paper in the middle.
    #[test]
    fn printer_gets_every_byte_once() {
        const PAPERS: u32 = REPORTS + 0x10;
        const TEXT: u32 = DATA + 0x100;
        const ANSWER: u32 = DATA + 0x20;
        let printer = Printer::default();
        let device = Handed::new(Speed::Full, Box::new(printer.clone()));
        let mut setup = Setup::<HandedPorts>::prepare();
        setup.controller.plug(1, Some(device));
        setup.write(PORT_1 + 4, RESET_PORT);
        let last = TRANSFERS + 0xe00;
        setup.put(REQUESTS, &[64 << 16]);
        let to_printer = 64 << 16 | 1 << 11 | u32::from(printer::PAPER) << 7;
        setup.put(PAPERS, &[to_printer, last, last, 0]);
        setup.write(BULK_HEAD, PAPERS);
        setup.write(CONTROL, OPERATIONAL | CONTROL_ENABLE | BULK_ENABLE);

        // Until the queue is empty, or halted
        let finish = |setup: &mut Setup<HandedPorts>, endpoint| {
            for _ in 0..100 {
                setup.write(COMMAND, BULK_FILLED | CONTROL_FILLED);
                setup.frame();
                let head = setup.get(endpoint + 8);
                if head & HALTED != 0 || head & POINTER == setup.get(endpoint + 4) {
                    return head & HALTED == 0;
                }
            }
            panic!("the printer does not answer")
        };
        let bytes = |setup: &Setup<HandedPorts>, count: usize| -> Vec<u8> {
            let words = (0..count.div_ceil(4) as u32).map(|n| setup.get(ANSWER + 4 * n));
            words.flat_map(u32::to_le_bytes).take(count).collect()
        };
        let ask = |setup: &mut Setup<HandedPorts>, request: [u8; 8]| {
            let [first, second] = [0, 4].map(|n| {
                let word = request[n..n + 4].try_into().unwrap();
                u32::from_le_bytes(word)
            });
            setup.put(DATA, &[first, second]);
            setup.queue(REQUESTS, SETUP, DATA, 8);
            let count = second >> 16;
            if count > 0 {
                setup.queue(REQUESTS, IN, ANSWER, count);
                setup.queue(REQUESTS, OUT, 0, 0);
            } else {
                setup.queue(REQUESTS, IN, 0, 0);
            }
            assert!(finish(setup, REQUESTS), "{request:x?}");
            bytes(setup, count as usize)
        };
        let state = [0xa1, 1, 0, 0, 0, 0, 1, 0];

        let device = ask(&mut setup, [0x80, 6, 0, 1, 0, 0, 18, 0]);
        assert_eq!(device, printer::DEVICE);
        let configuration = ask(&mut setup, [0x80, 6, 0, 2, 0, 0, 25, 0]);
        assert_eq!(configuration, printer::CONFIGURATION);
        ask(&mut setup, [0, 9, 1, 0, 0, 0, 0, 0]);
        let name = ask(&mut setup, [0xa1, 0, 0, 0, 0, 0, 41, 0]);
        assert_eq!(name[..2], [0, 41]);
        assert_eq!(&name[2..], printer::NAME);

        // Whole packets and parts. Two are the same, and both have to be printed.
        let parts = [512, 100, 700, 700, 488];
        let mut text: Vec<u8> = (0..2500u32).map(|n| (n * n / 7) as u8).collect();
        text.copy_within(612..1312, 1312);
        for (address, word) in (TEXT..).step_by(4).zip(text.chunks(4)) {
            setup.put(address, &[u32::from_le_bytes(word.try_into().unwrap())]);
        }
        printer.set_paper(Some(2));
        let mut place = 0;
        for (n, count) in parts.into_iter().enumerate() {
            setup.queue(PAPERS, OUT, TEXT + place, count);
            let is_printed = finish(&mut setup, PAPERS);
            assert_eq!(is_printed, n != 2);
            if !is_printed {
                assert_eq!(printer.printed(), text[..place as usize]);
                assert_eq!(ask(&mut setup, state), [printer::NO_PAPER]);
                printer.set_paper(None);
                ask(&mut setup, [2, 1, 0, 0, printer::PAPER, 0, 0, 0]);
                // What a driver does: from the start, and the same once more
                setup.put(PAPERS + 8, &[setup.get(PAPERS + 4)]);
                setup.queue(PAPERS, OUT, TEXT + place, count);
                assert!(finish(&mut setup, PAPERS));
                assert_eq!(ask(&mut setup, state), [printer::READY]);
            }
            place += count;
            assert!(printer.printed() == text[..place as usize], "part {n}");
        }
        assert_eq!(printer.printed().len(), text.len());
    }

    #[test]
    fn packets_of_no_size_end() {
        let mut setup = Setup::new();
        setup.put(REQUESTS, &[0]);
        setup.put(DATA, &[0x0100_0680, 0x0012_0000]);
        setup.queue(REQUESTS, SETUP, DATA, 8);
        setup.queue(REQUESTS, IN, DATA + 0x100, 18);
        setup.frame();
    }

    /// An endpoint and a transfer that both name themselves as the next one. Finished
    /// transfers get the address of the last finished one, which is the same.
    #[test]
    fn circles_do_not_stop_the_machine() {
        let mut setup = Setup::new();
        // Set a rate that nobody uses: the answer without data can be fetched for ever.
        setup.put(DATA, &[0x0000_0a21, 0]);
        setup.queue(REQUESTS, SETUP, DATA, 8);
        // Reporting this one later would open the circle.
        for _ in 0..10 {
            setup.frame();
        }
        let circle = TRANSFERS + 0x800;
        let flags = OUT << 19 | NO_DELAYED_INTERRUPT << 21;
        for next in [circle + 16, circle] {
            setup.put(circle, &[flags, 0, next, 0]);
            setup.put(REQUESTS, &[8 << 16, circle + 16, circle, REQUESTS]);
            setup.write(COMMAND, CONTROL_FILLED);
            setup.frame();
        }
        assert_eq!(setup.controller.done_head, circle);
        // It took a minute and a half to make up for so many frames.
        let number = setup.controller.frame_number;
        setup.now += 999 * TICKS_PER_FRAME;
        let start = std::time::Instant::now();
        setup.frame();
        assert!(start.elapsed().as_secs() < 5);
        assert_eq!(setup.controller.frame_number, number.wrapping_add(1000));
        assert_eq!(
            setup.controller.deadline(),
            Some(setup.now + TICKS_PER_FRAME)
        );

        // The guest finds a way out.
        let end = TRANSFERS + 0xa00;
        setup.put(REQUESTS, &[8 << 16, end, end, 0]);
        setup.put(DATA, &[0x0100_0680, 0x0012_0000]);
        setup.queue(REQUESTS, SETUP, DATA, 8);
        setup.queue(REQUESTS, IN, DATA + 0x100, 8);
        setup.frame();
        assert_eq!(setup.get(DATA + 0x100), 0x0110_0112);
    }

    #[test]
    fn skipped_frames_are_counted() {
        for (first, count, is_over) in [(0x7ff0, 15, false), (0x7ff0, 16, true), (5, 65536, true)] {
            let mut setup = Setup::new();
            let next = setup.controller.next_frame.unwrap();
            setup.controller.frame_number = first;
            setup.controller.done_delay = 6;
            setup.controller.skip_frames(count);
            let Controller {
                frame_number,
                status,
                done_delay,
                next_frame,
                ..
            } = setup.controller;
            assert_eq!(frame_number, first.wrapping_add(count as u16));
            assert_eq!(status & FRAME_OVERFLOW != 0, is_over);
            assert_eq!(
                (done_delay, next_frame),
                (0, Some(next + count * TICKS_PER_FRAME))
            );
        }
    }

    /// Each frame reads this many endpoints, and has requests and reports to do.
    fn busy(endpoints: u32) -> Setup {
        const FIRST: u32 = DATA + 0x400;
        let mut setup = Setup::example();
        setup.queue(REQUESTS, IN, DATA + 0x108, 10);
        for n in 0..endpoints {
            let at = FIRST + 16 * n;
            let next = if n + 1 < endpoints { at + 16 } else { REPORTS };
            setup.put(at, &[SKIP, 0, 0, next]);
        }
        (0..32).for_each(|n| setup.put(AREA + 4 * n, &[FIRST]));
        setup
    }

    /// Somebody held the machine up, and it makes up for each frame.
    #[test]
    fn a_late_machine_loses_no_frame() {
        for late in [1, 100, 1000, MOST_LATE / TICKS_PER_FRAME] {
            let [mut on_time, mut later] = [busy(100), busy(100)];
            (0..late).for_each(|_| on_time.frame());
            later.now += (late - 1) * TICKS_PER_FRAME;
            later.frame();
            let states = [&on_time, &later].map(|setup| vblub_state::save(&setup.controller));
            assert!(states[0] == states[1], "{late} frames");
            for at in (0..RAM_BYTES).step_by(4) {
                assert_eq!(on_time.get(at), later.get(at), "{late} frames, {at:#x}");
            }
        }
    }

    /// Only a saved machine that somebody made has such a controller. Making up for all
    /// would take for ever.
    #[test]
    fn frames_of_long_ago_are_skipped() {
        for late in [
            MOST_LATE / TICKS_PER_FRAME + 1,
            1 << 40,
            LATEST_FRAME / TICKS_PER_FRAME,
        ] {
            let mut setup = busy(190);
            let number = setup.controller.frame_number;
            // The first one is a frame after the time of this setup.
            setup.now += (late - 1) * TICKS_PER_FRAME;
            let start = std::time::Instant::now();
            setup.frame();
            assert!(start.elapsed().as_secs() < 5, "{:?}", start.elapsed());
            let controller = &setup.controller;
            assert_eq!(controller.frame_number, number.wrapping_add(late as u16));
            assert_eq!(controller.deadline(), Some(setup.now + TICKS_PER_FRAME));
            // The last ones did the work.
            let [head, tail] = [8, 4].map(|at| setup.get(REQUESTS + at) & POINTER);
            assert_eq!(head, tail);
        }
    }

    /// More than fits into a frame goes on in the next one.
    #[test]
    fn long_transfers_take_several_frames() {
        let mut setup = Setup::new();
        setup.put(DATA, &[0x0000_0a21, 0]);
        setup.queue(REQUESTS, SETUP, DATA, 8);
        setup.frame();
        // The smallest packets, and as many as the last page has
        setup.put(REQUESTS, &[1 << 16]);
        setup.queue(REQUESTS, OUT, DATA, 0x1000);
        let transfer = setup.get(REQUESTS + 8) & POINTER;
        let mut places = vec![];
        while setup.get(REQUESTS + 8) & POINTER == transfer {
            setup.frame();
            places.push(setup.get(transfer + 4));
        }
        let head = setup.get(REQUESTS + 8) & !TOGGLE_CARRY;
        assert_eq!(head, setup.get(REQUESTS + 4));
        assert_eq!(setup.get(transfer) >> 28, NO_ERROR);
        // One for the endpoint of the pointer, and one for this
        let first = DATA + WORK_PER_FRAME - 2;
        assert_eq!(places, [first, first + WORK_PER_FRAME - 2, 0]);
    }

    /// Each time, the whole kernel is searched.
    #[test]
    fn a_frame_asks_for_the_driver_once() {
        let mut setup = Setup::new();
        setup.put(DATA, &[0x0001_0900, 0]);
        for _ in 0..3 {
            setup.queue(REQUESTS, SETUP, DATA, 8);
        }
        for left in [2, 1, 0] {
            setup.frame();
            let [head, tail] = [8, 4].map(|at| setup.get(REQUESTS + at) & POINTER);
            assert_eq!((tail - head) / 16, left);
        }
    }

    #[test]
    fn damaged_state_is_harmless() {
        let mut setup = Setup::example();
        setup.queue(REQUESTS, IN, DATA + 0x108, 10);
        let now = setup.now;
        testing::damage(
            &setup.controller,
            Controller::<Own>::default,
            |controller| {
                controller.interrupt();
                controller.access(FRAME_REMAINING, Access::Read(&mut [0; 4]), now);
                let memory = Setup::<Own>::memory(&setup.ram);
                controller.update(now + TICKS_PER_FRAME, &memory);
                controller.update(LATEST_FRAME, &memory);
            },
        );
    }
}
