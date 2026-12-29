//! Keyboard, pointer and gamepad ("Universal Serial Bus Device Class Definition for
//! Human Interface Devices", version 1.11; "HID Usage Tables").

use super::{Answer, Device, darwin::MouseDriver};
use std::{collections::VecDeque, mem};
use vblub_state::{Reader, State, StateError, Writer};

/// Maker, then keyboard, pointer and gamepad. **Warning:** pid.codes sets these numbers
/// aside for private tests. They are not unique, should not be used outside of tests, and
/// must not be used in a real device that is given to others. Here they exist only inside
/// a machine; vBlub should get numbers of its own.
const MAKER: u16 = 0x1209;
const PRODUCTS: [u16; 3] = [0x0001, 0x0002, 0x0003];
const CONTROL_PACKET: u8 = 64;
/// Buttons and the movement: a mouse's report in the protocol for firmware. The
/// full one also has the wheel.
const MOVEMENT_BYTES: usize = 3;
/// Milliseconds between two questions for new reports
const INTERVAL: u8 = 8;
/// If the guest does not listen, only the newest reports are kept.
const MAX_REPORTS: usize = 64;

/// The keyboard of appendix B.1, which firmware understands without reading
/// the description: 8 bits for modifiers, a free byte, six keys; five lights.
#[rustfmt::skip]
const KEYBOARD_REPORT: &[u8] = &[
    0x05, 0x01, 0x09, 0x06, 0xa1, 0x01, // Generic desktop, keyboard
    0x05, 0x07, 0x19, 0xe0, 0x29, 0xe7, 0x15, 0x00, 0x25, 0x01, // Modifiers
    0x75, 0x01, 0x95, 0x08, 0x81, 0x02,
    0x95, 0x01, 0x75, 0x08, 0x81, 0x01, // Free byte
    0x95, 0x05, 0x75, 0x01, 0x05, 0x08, 0x19, 0x01, 0x29, 0x05, 0x91, 0x02, // Lights
    0x95, 0x01, 0x75, 0x03, 0x91, 0x01,
    0x95, 0x06, 0x75, 0x08, 0x15, 0x00, 0x26, 0xff, 0x00, // Keys
    0x05, 0x07, 0x19, 0x00, 0x29, 0xff, 0x81, 0x00,
    0xc0,
];

/// A mouse that reports where it is and not how far it moved, so that the
/// guest's pointer follows the host's: buttons, X, Y, wheel. For some systems, X and
/// Y stay within `EDGES`.
///
/// Old systems like Mac OS 9 ignore such places. But they choose the protocol for
/// firmware first (appendix B.2), which Mac OS X never does. From then on, until
/// the machine restarts, this is a mouse that reports movements, in both
/// protocols: see `MOVEMENT_REPORT`.
#[rustfmt::skip]
const POINTER_REPORT: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, // Generic desktop, mouse
    0x09, 0x01, 0xa1, 0x00, // Pointer
    0x05, 0x09, 0x19, 0x01, 0x29, 0x03, 0x15, 0x00, 0x25, 0x01, // Three buttons
    0x95, 0x03, 0x75, 0x01, 0x81, 0x02,
    0x95, 0x01, 0x75, 0x05, 0x81, 0x01, // Free bits
    0x05, 0x01, 0x05, 0x01, 0x05, 0x01, 0x05, 0x01, 0x05, 0x01, // To be as long as the others
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xff, 0x7f, // X, Y: absolute
    0x35, 0x00, 0x46, 0xff, 0x7f, 0x75, 0x10, 0x95, 0x02, 0x81, 0x02,
    0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x35, 0x00, 0x45, 0x00, // Wheel: relative
    0x75, 0x08, 0x95, 0x01, 0x81, 0x06,
    0xc0, 0xc0,
];

/// The same for systems that take it for a pen, `MouseDriver::WholeForPens`: one
/// that is always near.
#[rustfmt::skip]
const PEN_REPORT: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, // Generic desktop, mouse
    0x09, 0x01, 0xa1, 0x00, // Pointer
    0x05, 0x09, 0x19, 0x01, 0x29, 0x03, 0x15, 0x00, 0x25, 0x01, // Three buttons
    0x95, 0x03, 0x75, 0x01, 0x81, 0x02,
    0x95, 0x01, 0x81, 0x01, // Free bit
    0x05, 0x0d, 0x09, 0x32, 0x81, 0x02, // A pen in range
    0x75, 0x03, 0x81, 0x01, // Free bits
    0x05, 0x01, // To be as long as the others
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x00, 0x26, 0xff, 0x7f, // X, Y: absolute
    0x35, 0x00, 0x46, 0xff, 0x7f, 0x75, 0x10, 0x95, 0x02, 0x81, 0x02,
    0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x35, 0x00, 0x45, 0x00, // Wheel: relative
    0x75, 0x08, 0x95, 0x01, 0x81, 0x06,
    0xc0, 0xc0,
];

/// The same with movements: buttons, X, Y, wheel. It is as long as the other,
/// because Mac OS 9 asks for the length only before it chooses.
#[rustfmt::skip]
const MOVEMENT_REPORT: &[u8] = &[
    0x05, 0x01, 0x09, 0x02, 0xa1, 0x01, // Generic desktop, mouse
    0x09, 0x01, 0xa1, 0x00, // Pointer
    0x05, 0x09, 0x19, 0x01, 0x29, 0x03, 0x15, 0x00, 0x25, 0x01, // Three buttons
    0x95, 0x03, 0x75, 0x01, 0x81, 0x02,
    0x95, 0x01, 0x75, 0x05, 0x81, 0x01, // Free bits
    0x05, 0x01, 0x05, 0x01, 0x05, 0x01, 0x05, 0x01, 0x05, 0x01, // To be as long as the others
    0x05, 0x01, 0x09, 0x30, 0x09, 0x31, 0x15, 0x81, 0x26, 0x7f, 0x00, // X, Y: relative
    0x35, 0x00, 0x46, 0x00, 0x00, 0x75, 0x08, 0x95, 0x02, 0x81, 0x06,
    0x09, 0x38, 0x15, 0x81, 0x25, 0x7f, 0x35, 0x00, 0x45, 0x00, // Wheel
    0x75, 0x08, 0x95, 0x01, 0x81, 0x06,
    0xc0, 0xc0,
];
const _: () = assert!(MOVEMENT_REPORT.len() == POINTER_REPORT.len());
// The system asks for the length before it is known which one it gets.
const _: () = assert!(PEN_REPORT.len() == POINTER_REPORT.len());

/// The bits in the first byte of a pointer's report
const BUTTONS: u8 = 7;
const PEN_IS_NEAR: u8 = 1 << 4;

/// A gamepad: two sticks, a cross, twelve buttons. Without numbers of reports,
/// so that old drivers understand it.
#[rustfmt::skip]
const GAMEPAD_REPORT: &[u8] = &[
    0x05, 0x01, 0x09, 0x05, 0xa1, 0x01, // Generic desktop, gamepad
    0x15, 0x00, 0x26, 0xff, 0x00, 0x75, 0x08, 0x95, 0x04, // X, Y, Z, Rz
    0x09, 0x30, 0x09, 0x31, 0x09, 0x32, 0x09, 0x35, 0x81, 0x02,
    0x25, 0x07, 0x35, 0x00, 0x46, 0x3b, 0x01, 0x65, 0x14, // Hat switch: 0 to 315 degrees
    0x75, 0x04, 0x95, 0x01, 0x09, 0x39, 0x81, 0x42,
    0x45, 0x00, 0x65, 0x00, 0x05, 0x09, 0x19, 0x01, 0x29, 0x0c, // Twelve buttons
    0x25, 0x01, 0x75, 0x01, 0x95, 0x0c, 0x81, 0x02,
    0xc0,
];

/// Mac OS X, from late versions of 10.4 on, takes the outer 7.5 % of an absolute
/// pointer's range, on each side, for places beyond the screen. These are the values
/// it shows at the edges.
const EDGES: [u16; 2] = [MARGIN, Pointer::MAX - MARGIN];
const MARGIN: u16 = (Pointer::MAX as u32 * 15 / 200) as u16;

/// What distinguishes the two devices for the USB
struct Kind {
    product: u16,
    name: &'static str,
    /// Subclass and protocol: whether firmware can use the simple report
    boot: [u8; 2],
    report: &'static [u8],
    report_bytes: u8,
}

const KEYBOARD: Kind = Kind {
    product: PRODUCTS[0],
    name: "vBlub Keyboard",
    boot: [1, 1],
    report: KEYBOARD_REPORT,
    report_bytes: 8,
};

const POINTER: Kind = Kind {
    product: PRODUCTS[1],
    name: "vBlub Pointer",
    boot: [1, 2],
    report: POINTER_REPORT,
    report_bytes: 6,
};

const GAMEPAD: Kind = Kind {
    product: PRODUCTS[2],
    name: "vBlub Gamepad",
    boot: [0, 0],
    report: GAMEPAD_REPORT,
    report_bytes: 6,
};

/// What follows a SETUP packet on endpoint 0
#[derive(Default)]
enum Stage {
    #[default]
    Idle,
    /// Data for the host, sent up to this position
    Send(Vec<u8>, usize),
    /// Data from the host, which have no effect
    Receive,
    /// The guest set this address, which counts after the confirmation.
    NewAddress(u8),
}

/// The part that all devices have in common
struct Core {
    kind: Kind,
    address: u8,
    configuration: u8,
    /// Whether full reports are used, not the simple ones of firmware
    protocol: u8,
    /// This is a mouse, and a system chose simple reports since the machine
    /// started: it reports movements.
    moves: bool,
    /// After so many times 4 ms without news, the last report comes again. Never if
    /// this is 0
    idle: u8,
    /// Frames since the last report
    quiet: u16,
    stage: Stage,
    halted: bool,
    reports: VecDeque<Vec<u8>>,
    latest: Vec<u8>,
}

fn text(content: &str) -> Vec<u8> {
    let mut bytes = vec![0, 3];
    bytes.extend(content.encode_utf16().flat_map(u16::to_le_bytes));
    bytes[0] = bytes.len() as u8;
    bytes
}

impl Core {
    fn new(kind: Kind) -> Self {
        Self {
            latest: vec![0; kind.report_bytes.into()],
            kind,
            address: 0,
            configuration: 0,
            protocol: 1,
            moves: false,
            idle: 0,
            quiet: 0,
            stage: Stage::Idle,
            halted: false,
            reports: VecDeque::new(),
        }
    }

    /// Without what it said to the system before, but with its keys and buttons
    fn restarted(kind: Kind, latest: Vec<u8>) -> Self {
        Self {
            latest,
            ..Self::new(kind)
        }
    }

    /// Whoever sets up the device learns what was pressed before. Real keyboards
    /// do so, which is how a system sees the keys held while it starts.
    fn tell_held(&mut self) {
        self.reports.clear();
        let is_held = if self.kind.boot == POINTER.boot {
            self.latest[0] & BUTTONS != 0
        } else if self.kind.boot == GAMEPAD.boot {
            self.latest != PadState::default().report()
        } else {
            self.latest.iter().any(|byte| *byte != 0)
        };
        if self.configuration != 0 && is_held {
            self.reports.push_back(self.latest.clone());
        }
    }

    fn push(&mut self, report: Vec<u8>) {
        self.latest.clone_from(&report);
        if self.configuration == 0 {
            return;
        }
        if self.reports.len() == MAX_REPORTS {
            self.reports.pop_front();
        }
        self.reports.push_back(report);
    }

    /// A millisecond passed.
    fn end_frame(&mut self) {
        self.quiet = self.quiet.saturating_add(1);
    }

    /// The report for the next question, if there is one. Mac OS 9 asks its keyboard
    /// to repeat every 24 ms, and depends on it: a timer that ends while it leaves the
    /// handler of another one is forgotten until a device interrupts. With nothing else
    /// to do, that took up to half a minute.
    fn next_report(&mut self) -> Option<Vec<u8>> {
        let repeats = self.idle != 0 && self.quiet >= u16::from(self.idle) * 4;
        let report = self.reports.pop_front();
        let report = report.or_else(|| repeats.then(|| self.latest.clone()))?;
        self.quiet = 0;
        Some(report)
    }

    fn hid_descriptor(&self) -> [u8; 9] {
        let length = self.kind.report.len() as u8;
        // Version 1.11, no country, one report description
        [9, 0x21, 0x11, 0x01, 0, 1, 0x22, length, 0]
    }

    fn descriptor(&self, kind: u8, index: u8) -> Option<Vec<u8>> {
        let ([maker_low, maker_high], [product_low, product_high]) =
            (MAKER.to_le_bytes(), self.kind.product.to_le_bytes());
        Some(match (kind, index) {
            #[rustfmt::skip]
            (1, 0) => vec![
                18, 1, 0x10, 0x01, // USB 1.1
                0, 0, 0, CONTROL_PACKET, // The class is in the interface.
                maker_low, maker_high, product_low, product_high, 0x00, 0x01,
                1, 2, 0, 1, // Names of maker and product; one configuration
            ],
            (2, 0) => {
                let [subclass, protocol] = self.kind.boot;
                // One interface, powered by the bus, 100 mA
                let mut all = vec![9, 2, 34, 0, 1, 1, 0, 0xa0, 50];
                all.extend([9, 4, 0, 0, 1, 3, subclass, protocol, 0]);
                all.extend(self.hid_descriptor());
                all.extend([7, 5, 0x81, 3, self.kind.report_bytes, 0, INTERVAL]);
                all
            }
            // US English
            (3, 0) => vec![4, 3, 0x09, 0x04],
            (3, 1) => text("vBlub"),
            (3, 2) => text(self.kind.name),
            (0x21, 0) => self.hid_descriptor().to_vec(),
            (0x22, 0) if self.moves => MOVEMENT_REPORT.to_vec(),
            (0x22, 0) => self.kind.report.to_vec(),
            _ => return None,
        })
    }

    /// Returns the data for the host, or None for an unknown request.
    fn request(&mut self, kind: u8, request: u8, value: u16) -> Option<Vec<u8>> {
        let [low, high] = value.to_le_bytes();
        let mut answer = vec![];
        match (kind, request) {
            // Status: of the device, an interface, an endpoint
            (0x80 | 0x81, 0) => answer = vec![0, 0],
            (0x82, 0) => answer = vec![self.halted.into(), 0],
            // Features: wake-up, which is not used, and a halted endpoint
            (0x00, 1 | 3) => {}
            (0x02, 1) => self.halted = false,
            (0x02, 3) => self.halted = true,
            (0x80 | 0x81, 6) => answer = self.descriptor(high, low)?,
            (0x80, 8) => answer = vec![self.configuration],
            (0x00, 9) if low <= 1 => {
                self.configuration = low;
                self.halted = false;
                self.tell_held();
            }
            // Alternatives of the interface: there is one.
            (0x81, 10) => answer = vec![0],
            (0x01, 11) if low == 0 => {}
            // Requests of the HID class
            (0xa1, 1) => answer.clone_from(&self.latest),
            (0xa1, 2) => answer = vec![self.idle],
            (0xa1, 3) => answer = vec![self.protocol],
            (0x21, 9) => {} // Lights of the keyboard
            (0x21, 10) => self.idle = high,
            (0x21, 11) if low <= 1 => {
                let is_new = self.protocol != low;
                self.protocol = low;
                if !self.moves && low == 0 && self.kind.boot == POINTER.boot {
                    self.moves = true;
                    // The place is no movement.
                    self.latest[1..].fill(0);
                }
                if is_new {
                    self.tell_held();
                }
            }
            _ => return None,
        }
        Some(answer)
    }
}

impl Device for Core {
    fn reset(&mut self) {
        self.address = 0;
        self.configuration = 0;
        self.protocol = 1;
        self.idle = 0;
        self.quiet = 0;
        self.stage = Stage::Idle;
        self.halted = false;
        self.reports.clear();
    }

    fn address(&self) -> u8 {
        self.address
    }

    fn setup(&mut self, packet: [u8; 8]) -> Answer {
        let [
            kind,
            request,
            value_low,
            value_high,
            _,
            _,
            count_low,
            count_high,
        ] = packet;
        let value = u16::from_le_bytes([value_low, value_high]);
        let count = u16::from_le_bytes([count_low, count_high]).into();
        // A SETUP packet is always accepted; an error shows afterwards.
        self.stage = if (kind, request) == (0, 5) {
            Stage::NewAddress(value_low & 0x7f)
        } else if let Some(mut data) = self.request(kind, request, value) {
            data.truncate(count);
            if kind & 0x80 != 0 {
                Stage::Send(data, 0)
            } else {
                Stage::Receive
            }
        } else {
            Stage::Idle
        };
        Answer::Data(vec![])
    }

    fn input(&mut self, endpoint: u8, limit: usize) -> Answer {
        match endpoint {
            0 => match &mut self.stage {
                Stage::Send(data, position) => {
                    let end = data.len().min(*position + limit);
                    let part = data[*position..end].to_vec();
                    *position = end;
                    Answer::Data(part)
                }
                Stage::Receive => Answer::Data(vec![]),
                Stage::NewAddress(address) => {
                    self.address = *address;
                    self.stage = Stage::Idle;
                    Answer::Data(vec![])
                }
                Stage::Idle => Answer::Stall,
            },
            1 if self.configuration != 0 && !self.halted => match self.next_report() {
                Some(mut report) => {
                    if self.moves {
                        report.truncate(MOVEMENT_BYTES + usize::from(self.protocol));
                    }
                    report.truncate(limit);
                    Answer::Data(report)
                }
                None => Answer::NotReady,
            },
            _ => Answer::Stall,
        }
    }

    fn output(&mut self, endpoint: u8, _: &[u8]) -> Answer {
        match self.stage {
            Stage::Send(..) | Stage::Receive if endpoint == 0 => Answer::Data(vec![]),
            _ => Answer::Stall,
        }
    }
}

pub struct Keyboard {
    core: Core,
    /// Bits for the keys e0 to e7: control, shift, option, command
    modifiers: u8,
    /// Other pressed keys, the oldest first
    keys: Vec<u8>,
}

impl Default for Keyboard {
    fn default() -> Self {
        Self {
            core: Core::new(KEYBOARD),
            modifiers: 0,
            keys: vec![],
        }
    }
}

impl Keyboard {
    /// After a restart of the machine. A person still holds the keys.
    pub(super) fn restart(&mut self) {
        self.core = Core::restarted(KEYBOARD, mem::take(&mut self.core.latest));
    }

    pub(crate) fn is_pressed(&self) -> bool {
        self.modifiers != 0 || !self.keys.is_empty()
    }

    pub(crate) fn is_held(&self, key: u8) -> bool {
        self.keys.contains(&key)
    }

    /// `key` is a number from the keyboard page of the usage tables.
    pub fn set_key(&mut self, key: u8, pressed: bool) {
        let old = (self.modifiers, self.keys.clone());
        if let 0xe0..=0xe7 = key {
            let bit = 1 << (key - 0xe0);
            self.modifiers = if pressed {
                self.modifiers | bit
            } else {
                self.modifiers & !bit
            };
        } else {
            self.keys.retain(|pressed| *pressed != key);
            if pressed {
                self.keys.push(key);
            }
        }
        if old != (self.modifiers, self.keys.clone()) {
            let mut report = vec![self.modifiers, 0];
            if self.keys.len() > 6 {
                // Too many keys at once
                report.extend([1; 6]);
            } else {
                report.extend(&self.keys);
                report.resize(8, 0);
            }
            self.core.push(report);
        }
    }

    /// Whether the guest uses the keyboard and knows all about it. Whoever types
    /// faster than it asks loses keys.
    pub fn is_settled(&self) -> bool {
        self.core.configuration != 0 && self.core.reports.is_empty()
    }

    pub fn release_all(&mut self) {
        for key in (0xe0..=0xe7).chain(self.keys.clone()) {
            self.set_key(key, false);
        }
    }
}

pub struct Pointer {
    core: Core,
    buttons: u8,
    position: [u16; 2],
    /// Whether the newest report is only a movement
    moved: bool,
    driver: MouseDriver,
}

impl Default for Pointer {
    fn default() -> Self {
        Self {
            core: Core::new(POINTER),
            buttons: 0,
            position: [0; 2],
            moved: false,
            driver: MouseDriver::default(),
        }
    }
}

impl Pointer {
    /// The largest coordinate: the right or lower edge of the screen
    pub const MAX: u16 = 0x7fff;
    /// The longest movement at once
    const MAX_WAY: i32 = 0x1000;

    /// After a restart of the machine. A person still holds the buttons. Where
    /// they were pressed is only known if this was no mouse with movements.
    pub(super) fn restart(&mut self) {
        if self.buttons == 0 {
            // The new system has to learn the place, even if it stays the same.
            self.position = [0; 2];
        }
        self.moved = false;
        self.driver = MouseDriver::default();
        self.core = Core::restarted(POINTER, self.report(0));
    }

    fn set_driver(&mut self, driver: MouseDriver) {
        self.driver = driver;
        self.core.kind.report = match driver {
            MouseDriver::WithEdges | MouseDriver::Whole => POINTER_REPORT,
            MouseDriver::WholeForPens => PEN_REPORT,
        };
    }

    /// Whether the guest uses this as a mouse that only knows how far it moved.
    /// Then `move_to` has no effect, and `move_by` is to be used.
    pub fn is_relative(&self) -> bool {
        self.core.moves
    }

    /// Moves a relative mouse to the right and down. What that means on the
    /// screen is up to the guest, which usually makes fast movements longer.
    pub fn move_by(&mut self, x: i32, y: i32) {
        if !self.is_relative() || [x, y] == [0; 2] {
            return;
        }
        let mut rest = [x, y].map(|way| way.clamp(-Self::MAX_WAY, Self::MAX_WAY));
        // Together with a movement that the guest has not seen
        if self.moved
            && let Some(last) = self.core.reports.pop_back()
        {
            // If the two cancel out, the report before is not a movement.
            self.moved = false;
            rest[0] += i32::from(last[1] as i8);
            rest[1] += i32::from(last[2] as i8);
        }
        while rest != [0; 2] {
            let step = rest.map(|way| way.clamp(-127, 127));
            rest = [rest[0] - step[0], rest[1] - step[1]];
            self.moved = true;
            self.push_movement(step, 0);
        }
    }

    fn push_movement(&mut self, [x, y]: [i32; 2], wheel: i8) {
        self.core
            .push(vec![self.buttons, x as u8, y as u8, wheel as u8, 0, 0]);
        // It moved only once.
        self.core.latest[1..].fill(0);
    }

    pub fn move_to(&mut self, x: u16, y: u16) {
        let position = [x.min(Self::MAX), y.min(Self::MAX)];
        if position == self.position || self.is_relative() {
            return;
        }
        self.position = position;
        // Of several movements that the guest has not seen, the last counts.
        let report = self.report(0);
        if self.moved {
            self.core.reports.pop_back();
        }
        self.moved = true;
        self.core.push(report);
    }

    #[cfg(test)]
    pub(super) fn newest(&self) -> &[u8] {
        &self.core.latest
    }

    pub(crate) fn is_pressed(&self) -> bool {
        self.buttons != 0
    }

    /// `button` is 0 for the first, 1 for the right, 2 for the middle one.
    pub fn set_button(&mut self, button: u8, pressed: bool) {
        let bit = 1 << button & 7;
        let buttons = if pressed {
            self.buttons | bit
        } else {
            self.buttons & !bit
        };
        if buttons != self.buttons {
            self.buttons = buttons;
            self.moved = false;
            if self.is_relative() {
                return self.push_movement([0; 2], 0);
            }
            let report = self.report(0);
            self.core.push(report);
        }
    }

    /// Positive steps scroll up.
    pub fn scroll(&mut self, steps: i8) {
        if steps != 0 {
            self.moved = false;
            let steps = steps.max(-127);
            if self.is_relative() {
                return self.push_movement([0; 2], steps);
            }
            let report = self.report(steps);
            self.core.push(report);
            self.core.latest[5] = 0;
        }
    }

    fn report(&self, wheel: i8) -> Vec<u8> {
        let max = u32::from(Self::MAX);
        let [first, last] = match self.driver {
            MouseDriver::WithEdges => EDGES.map(u32::from),
            MouseDriver::Whole | MouseDriver::WholeForPens => [0, max],
        };
        let [x, y] = self.position.map(|place| {
            let inside = (u32::from(place) * (last - first) + max / 2) / max;
            ((first + inside) as u16).to_le_bytes()
        });
        let mut bits = self.buttons & BUTTONS;
        if self.driver == MouseDriver::WholeForPens {
            bits |= PEN_IS_NEAR;
        }
        vec![bits, x[0], x[1], y[0], y[1], wheel as u8]
    }
}

/// What a person does with a gamepad
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PadState {
    /// The left stick to the right and down, then the right one. 128 is the
    /// middle.
    pub sticks: [u8; 4],
    /// Where the cross is pressed: 0 is up, then every 45 degrees to the right
    pub cross: Option<u8>,
    /// Bit 0 is the first of the twelve buttons.
    pub buttons: u16,
}

impl PadState {
    const NO_DIRECTION: u8 = 8;
    const BUTTONS: u16 = 0xfff;

    fn report(self) -> Vec<u8> {
        let cross = self.cross.filter(|cross| *cross < Self::NO_DIRECTION);
        let cross = u16::from(cross.unwrap_or(Self::NO_DIRECTION));
        let mut report = self.sticks.to_vec();
        report.extend((cross | (self.buttons & Self::BUTTONS) << 4).to_le_bytes());
        report
    }
}

/// Nobody touches it.
impl Default for PadState {
    fn default() -> Self {
        Self {
            sticks: [128; 4],
            cross: None,
            buttons: 0,
        }
    }
}

pub struct Gamepad {
    core: Core,
}

impl Default for Gamepad {
    fn default() -> Self {
        Self {
            core: Core::restarted(GAMEPAD, PadState::default().report()),
        }
    }
}

impl Gamepad {
    /// After a restart of the machine. A person still holds the buttons.
    pub(super) fn restart(&mut self) {
        self.core = Core::restarted(GAMEPAD, mem::take(&mut self.core.latest));
    }

    pub(crate) fn is_pressed(&self) -> bool {
        self.core.latest[4..] != PadState::default().report()[4..]
    }

    pub fn set(&mut self, state: PadState) {
        let report = state.report();
        if report == self.core.latest {
            return;
        }
        // Of several movements of the sticks that the guest has not seen, the
        // last counts, but no press of a button gets lost.
        let old = &self.core.reports;
        if old.len() > 1 && old.iter().rev().take(2).all(|old| old[4..] == report[4..]) {
            self.core.reports.pop_back();
        }
        self.core.push(report);
    }
}

macro_rules! delegate {
    ($type:ty $(, $more:item)?) => {
        impl $type {
            pub(super) fn end_frame(&mut self) {
                self.core.end_frame();
            }
        }

        impl Device for $type {
            $($more)?
            fn reset(&mut self) {
                self.core.reset();
            }
            fn address(&self) -> u8 {
                self.core.address()
            }
            fn setup(&mut self, request: [u8; 8]) -> Answer {
                self.core.setup(request)
            }
            fn input(&mut self, endpoint: u8, limit: usize) -> Answer {
                self.core.input(endpoint, limit)
            }
            fn output(&mut self, endpoint: u8, data: &[u8]) -> Answer {
                self.core.output(endpoint, data)
            }
        }
    };
}

delegate!(Keyboard);
delegate!(
    Pointer,
    // An update of the system can change its driver from one start to the next.
    fn before_configuration(&mut self, driver: &dyn Fn() -> MouseDriver) {
        self.set_driver(driver());
        if !self.is_relative() {
            self.core.latest = self.report(0);
        }
    }
);
delegate!(Gamepad);

/// As part of the state of a device, which has its own section
impl Core {
    fn save(&self, to: &mut Writer) {
        // The kind is the same for every device of a type.
        let Self {
            kind: _,
            address,
            configuration,
            protocol,
            // Only the pointer has it, and saves it.
            moves: _,
            idle,
            quiet,
            stage,
            halted,
            reports,
            latest,
        } = self;
        to.u8(*address);
        to.u8(*configuration);
        to.u8(*protocol);
        to.u8(*idle);
        to.u16(*quiet);
        match stage {
            Stage::Idle => to.u8(0),
            Stage::Send(data, position) => {
                to.u8(1);
                to.bytes(data);
                to.count(*position);
            }
            Stage::Receive => to.u8(2),
            Stage::NewAddress(address) => {
                to.u8(3);
                to.u8(*address);
            }
        }
        to.bool(*halted);
        to.count(reports.len());
        reports.iter().for_each(|report| to.bytes(report));
        to.bytes(latest);
    }

    /// Older versions did not repeat reports.
    fn restore(&mut self, from: &mut Reader, repeats: bool) -> Result<(), StateError> {
        let bytes = usize::from(self.kind.report_bytes);
        let report = |from: &mut Reader| {
            let report = from.bytes(bytes)?;
            from.check(report.len() == bytes, "length of a report")?;
            Ok(report)
        };
        self.address = from.u8()?;
        self.configuration = from.u8()?;
        self.protocol = from.u8()?;
        self.idle = from.u8()?;
        self.quiet = if repeats { from.u16()? } else { 0 };
        self.stage = match from.u8()? {
            0 => Stage::Idle,
            1 => {
                let data = from.bytes(u16::MAX.into())?;
                let position = from.count(data.len())?;
                Stage::Send(data, position)
            }
            2 => Stage::Receive,
            3 => Stage::NewAddress(from.u8()?),
            _ => return Err(from.invalid("stage of a USB request")),
        };
        self.halted = from.bool()?;
        self.reports.clear();
        for _ in 0..from.count(MAX_REPORTS)? {
            self.reports.push_back(report(from)?);
        }
        self.latest = report(from)?;
        Ok(())
    }
}

impl State for Keyboard {
    fn save(&self, to: &mut Writer) {
        let Self {
            core,
            modifiers,
            keys,
        } = self;
        to.section("keyboard", 2, |to| {
            core.save(to);
            to.u8(*modifiers);
            to.bytes(keys);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("keyboard", 2, |from, version| {
            self.core.restore(from, version > 1)?;
            self.modifiers = from.u8()?;
            self.keys = from.bytes(256)?;
            Ok(())
        })
    }
}

impl State for Gamepad {
    fn save(&self, to: &mut Writer) {
        to.section("gamepad", 2, |to| self.core.save(to));
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("gamepad", 2, |from, version| {
            self.core.restore(from, version > 1)
        })
    }
}

impl State for Pointer {
    fn save(&self, to: &mut Writer) {
        let Self {
            core,
            buttons,
            position,
            moved,
            driver,
        } = self;
        to.section("pointer", 4, |to| {
            core.save(to);
            to.u8(*buttons);
            to.u16s(position);
            to.bool(*moved);
            to.bool(core.moves);
            to.u8(match driver {
                MouseDriver::WithEdges => 0,
                MouseDriver::Whole => 1,
                MouseDriver::WholeForPens => 2,
            });
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("pointer", 4, |from, version| {
            self.core.restore(from, version > 3)?;
            self.buttons = from.u8()?;
            self.position = from.u16s()?;
            let inside = self.position.iter().all(|place| *place <= Self::MAX);
            from.check(inside, "position of the pointer")?;
            self.moved = from.bool()?;
            // The first version had no other kind of reports.
            self.core.moves = version > 1 && from.bool()?;
            // The first two always left out the edges.
            self.set_driver(match if version > 2 { from.u8()? } else { 0 } {
                0 => MouseDriver::WithEdges,
                1 => MouseDriver::Whole,
                2 => MouseDriver::WholeForPens,
                _ => return Err(from.invalid("driver of the pointer")),
            });
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vblub_state::testing;

    const CONFIGURE: [u8; 8] = [0, 9, 1, 0, 0, 0, 0, 0];
    const READ_DESCRIPTION: [u8; 8] = [0x80, 6, 0, 1, 0, 0, 18, 0];
    const SET_ADDRESS: [u8; 8] = [0, 5, 7, 0, 0, 0, 0, 0];

    /// Two reports wait, a key is held, and a description is half read.
    fn keyboard() -> Keyboard {
        let mut keyboard = Keyboard::default();
        keyboard.setup(CONFIGURE);
        keyboard.set_key(0xe1, true);
        keyboard.set_key(4, true);
        keyboard.setup(READ_DESCRIPTION);
        keyboard.input(0, 8);
        keyboard
    }

    /// The newest report is a movement.
    fn pointer() -> Pointer {
        let mut pointer = Pointer::default();
        pointer.setup(CONFIGURE);
        pointer.set_button(1, true);
        pointer.move_to(100, 200);
        pointer.setup(SET_ADDRESS);
        pointer
    }

    #[test]
    fn restored_keyboard_continues() {
        let mut original = keyboard();
        let mut copy = Keyboard::default();
        testing::transfer(&original, &mut copy);
        for keyboard in [&mut original, &mut copy] {
            // From the maker's number on
            let rest = vec![0x09, 0x12, 0x01, 0, 0, 1, 1, 2, 0, 1];
            assert_eq!(keyboard.input(0, 64), Answer::Data(rest));
            keyboard.set_key(4, false);
            assert!(!keyboard.is_settled());
            for report in [[2, 0, 0], [2, 0, 4], [2, 0, 0]] {
                let mut report = report.to_vec();
                report.resize(8, 0);
                assert_eq!(keyboard.input(1, 8), Answer::Data(report));
            }
            assert!(keyboard.is_settled() && !Keyboard::default().is_settled());
            assert_eq!(keyboard.input(1, 8), Answer::NotReady);
        }
    }

    #[test]
    fn restored_pointer_continues() {
        let mut original = pointer();
        let mut copy = Pointer::default();
        testing::transfer(&original, &mut copy);
        let [first, second] = [&mut original, &mut copy].map(|pointer| {
            assert_eq!(pointer.address(), 0);
            pointer.input(0, 0);
            assert_eq!(pointer.address(), 7);
            // It replaces the movement that the guest has not seen.
            pointer.move_to(300, 400);
            pointer.scroll(-1);
            let reports = [(); 4].map(|()| pointer.input(1, 6));
            assert_eq!(reports[3], Answer::NotReady);
            assert_ne!(reports[2], Answer::NotReady);
            reports
        });
        assert_eq!(first, second);
    }

    /// Each start decides anew, and a saved guest keeps what it had.
    #[test]
    fn reports_depend_on_the_driver() {
        let read = |pointer: &mut Pointer| {
            let Answer::Data(report) = pointer.input(1, 6) else {
                panic!("no report")
            };
            let place = |n| u16::from_le_bytes([report[n], report[n + 1]]);
            (report[0], [place(1), place(3)])
        };
        let mut pointer = Pointer::default();
        for (driver, bits, corner, description) in [
            (MouseDriver::Whole, 0, [0, Pointer::MAX], POINTER_REPORT),
            (MouseDriver::WithEdges, 0, EDGES, POINTER_REPORT),
            (MouseDriver::WholeForPens, 16, [0, Pointer::MAX], PEN_REPORT),
            (MouseDriver::default(), 0, EDGES, POINTER_REPORT),
        ] {
            pointer.restart();
            pointer.before_configuration(&|| driver);
            pointer.setup(CONFIGURE);
            // What is always there is no pressed button.
            assert_eq!(pointer.input(1, 6), Answer::NotReady);
            let mut copy = Pointer::default();
            testing::transfer(&pointer, &mut copy);
            for pointer in [&mut pointer, &mut copy] {
                pointer.setup([0x81, 6, 0, 0x22, 0, 0, 255, 0]);
                assert_eq!(pointer.input(0, 255), Answer::Data(description.to_vec()));
                pointer.move_to(0, Pointer::MAX);
                assert_eq!(read(pointer), (bits, corner));
                pointer.set_button(0, true);
                assert_eq!(read(pointer), (bits | 1, corner));
                pointer.set_button(0, false);
                assert_eq!(read(pointer), (bits, corner));
            }
        }
    }

    #[test]
    fn guest_can_choose_movements() {
        const SIMPLE: [u8; 8] = [0x21, 11, 0, 0, 0, 0, 0, 0];
        const FULL: [u8; 8] = [0x21, 11, 1, 0, 0, 0, 0, 0];
        let mut original = pointer();
        original.move_by(1, 1);
        assert!(!original.is_relative());
        original.setup(SIMPLE);
        assert!(original.is_relative());
        // Reports of the other kind are gone, and places mean nothing. Only the
        // button is still pressed.
        original.move_to(5, 5);
        assert_eq!(original.input(1, 6), Answer::Data(vec![2, 0, 0]));
        assert_eq!(original.input(1, 6), Answer::NotReady);

        original.move_by(100, -2);
        original.move_by(100, -3);
        original.set_button(1, false);
        original.move_by(-1, 0);
        let mut copy = Pointer::default();
        testing::transfer(&original, &mut copy);
        for pointer in [&mut original, &mut copy] {
            pointer.move_by(1, 0);
            pointer.move_by(3, 4);
            for report in [[2, 127, 251], [2, 73, 0], [0, 0, 0], [0, 3, 4]] {
                assert_eq!(pointer.input(1, 6), Answer::Data(report.to_vec()));
            }
            assert_eq!(pointer.input(1, 6), Answer::NotReady);
            // Also in the full protocol, after a reset of the bus
            pointer.reset();
            pointer.setup(CONFIGURE);
            pointer.setup([0x81, 6, 0, 0x22, 0, 0, 255, 0]);
            assert_eq!(
                pointer.input(0, 255),
                Answer::Data(MOVEMENT_REPORT.to_vec())
            );
            pointer.setup(FULL);
            pointer.move_by(-1, 2);
            pointer.scroll(-1);
            for report in [[0, 255, 2, 0], [0, 0, 0, 255]] {
                assert_eq!(pointer.input(1, 6), Answer::Data(report.to_vec()));
            }
        }
    }

    /// Mac OS 9 chooses the protocol for firmware after it switched the device on.
    #[test]
    fn restarted_devices_tell_what_is_held() {
        const SIMPLE: [u8; 8] = [0x21, 11, 0, 0, 0, 0, 0, 0];
        let mut keyboard = keyboard();
        keyboard.restart();
        // A bus reset, as each system does it
        for _ in 0..2 {
            assert_eq!(keyboard.input(1, 8), Answer::Stall);
            keyboard.setup(CONFIGURE);
            assert!(!keyboard.is_settled());
            keyboard.setup(SIMPLE);
            let report = Answer::Data(vec![2, 0, 4, 0, 0, 0, 0, 0]);
            assert_eq!(keyboard.input(1, 8), report);
            assert!(keyboard.is_settled());
            keyboard.reset();
        }

        let mut pointer = pointer();
        for simple in [true, false] {
            pointer.restart();
            assert!(!pointer.is_relative());
            pointer.setup(CONFIGURE);
            let mut report = pointer.report(0);
            if simple {
                pointer.setup(SIMPLE);
                report = vec![2, 0, 0];
            }
            pointer.move_by(0, 0);
            assert_eq!(pointer.input(1, 6), Answer::Data(report));
            assert_eq!(pointer.input(1, 6), Answer::NotReady);
        }
        pointer.set_button(1, false);
        pointer.restart();
        pointer.setup(CONFIGURE);
        assert_eq!(pointer.input(1, 6), Answer::NotReady);
    }

    #[test]
    fn gamepad_tells_buttons_and_the_last_movement() {
        let mut original = Gamepad::default();
        let state = |x, cross, buttons| PadState {
            sticks: [x, 128, 128, 128],
            cross,
            buttons,
        };
        original.setup(CONFIGURE);
        original.set(PadState::default());
        assert!(!original.is_pressed());
        assert_eq!(original.input(1, 6), Answer::NotReady);
        for x in [0, 10, 20] {
            original.set(state(x, None, 0));
        }
        assert!(!original.is_pressed());
        original.set(state(20, Some(2), 0x801));
        assert!(original.is_pressed());
        original.set(state(20, None, 0));

        let mut copy = Gamepad::default();
        testing::transfer(&original, &mut copy);
        for gamepad in [&mut original, &mut copy] {
            for [x, low, high] in [[0, 8, 0], [20, 8, 0], [20, 0x12, 0x80], [20, 8, 0]] {
                let report = vec![x, 128, 128, 128, low, high];
                assert_eq!(gamepad.input(1, 6), Answer::Data(report));
            }
            assert_eq!(gamepad.input(1, 6), Answer::NotReady);
            // A new system learns that the stick is not in the middle.
            gamepad.restart();
            gamepad.setup(CONFIGURE);
            let report = vec![20, 128, 128, 128, 8, 0];
            assert_eq!(gamepad.input(1, 6), Answer::Data(report));
        }
    }

    /// As Mac OS 9 asks for it: again every 24 ms, without the way that the mouse has
    /// moved already
    #[test]
    fn reports_are_repeated_if_the_guest_wants_it() {
        const REPEAT: [u8; 8] = [0x21, 10, 0, 6, 0, 0, 0, 0];
        const SIMPLE: [u8; 8] = [0x21, 11, 0, 0, 0, 0, 0, 0];
        const PERIOD: usize = 24;

        let mut pointer = Pointer::default();
        pointer.setup(CONFIGURE);
        pointer.setup(SIMPLE);
        pointer.set_button(0, true);
        pointer.move_by(3, 4);
        for report in [[1, 0, 0], [1, 3, 4]] {
            assert_eq!(pointer.input(1, 6), Answer::Data(report.to_vec()));
        }
        // Nobody asked for it yet.
        (0..5000).for_each(|_| pointer.end_frame());
        assert_eq!(pointer.input(1, 6), Answer::NotReady);

        pointer.setup(REPEAT);
        assert_eq!(pointer.input(1, 6), Answer::Data(vec![1, 0, 0]));
        (0..PERIOD / 2).for_each(|_| pointer.end_frame());
        let mut copy = Pointer::default();
        testing::transfer(&pointer, &mut copy);
        for pointer in [&mut pointer, &mut copy] {
            for frame in PERIOD / 2 + 1..=3 * PERIOD {
                pointer.end_frame();
                let answer = pointer.input(1, 6);
                let is_due = frame % PERIOD == 0;
                assert_eq!(answer != Answer::NotReady, is_due, "frame {frame}");
            }
            // News comes at once, and only once.
            pointer.move_by(1, 0);
            assert_eq!(pointer.input(1, 6), Answer::Data(vec![1, 1, 0]));
            assert_eq!(pointer.input(1, 6), Answer::NotReady);
        }

        let mut keyboard = Keyboard::default();
        keyboard.setup(CONFIGURE);
        keyboard.setup(REPEAT);
        (0..PERIOD).for_each(|_| keyboard.end_frame());
        assert!(keyboard.is_settled());
        assert_eq!(keyboard.input(1, 8), Answer::Data(vec![0; 8]));
        // A reset of the bus ends it.
        keyboard.reset();
        keyboard.setup(CONFIGURE);
        (0..5000).for_each(|_| keyboard.end_frame());
        assert_eq!(keyboard.input(1, 8), Answer::NotReady);
    }

    /// The descriptions have to fit the reports, and a driver has to be able to
    /// read them to their end.
    #[test]
    fn descriptions_fit_their_reports() {
        for (report, bytes) in [
            (KEYBOARD_REPORT, KEYBOARD.report_bytes),
            (POINTER_REPORT, POINTER.report_bytes),
            (PEN_REPORT, POINTER.report_bytes),
            (MOVEMENT_REPORT, MOVEMENT_BYTES as u8 + 1),
            (GAMEPAD_REPORT, GAMEPAD.report_bytes),
        ] {
            let (mut size, mut count, mut bits, mut depth) = (0u32, 0u32, 0u32, 0);
            let mut rest = report;
            while let [item, more @ ..] = rest {
                let (data, more) = more.split_at([0, 1, 2, 4][usize::from(item & 3)]);
                let value = data.first().copied().unwrap_or(0).into();
                match item & 0xfc {
                    0x74 => size = value,
                    0x94 => count = value,
                    0x80 => bits += size * count,
                    0xa0 => depth += 1,
                    0xc0 => depth -= 1,
                    _ => {}
                }
                rest = more;
            }
            assert_eq!((bits, depth), (u32::from(bytes) * 8, 0));
        }
        assert_eq!(PadState::default().report().len(), 6);
    }

    #[test]
    fn damaged_state_is_harmless() {
        testing::damage(&keyboard(), Keyboard::default, |keyboard| {
            keyboard.input(0, 8);
            keyboard.input(1, 8);
            keyboard.set_key(5, true);
            keyboard.release_all();
        });
        testing::damage(&pointer(), Pointer::default, |pointer| {
            pointer.input(0, 8);
            pointer.input(1, 8);
            pointer.move_to(1, 1);
            pointer.scroll(1);
            pointer.move_by(1, 1);
        });
        let mut gamepad = Gamepad::default();
        gamepad.setup(CONFIGURE);
        gamepad.set(PadState {
            buttons: 1,
            ..PadState::default()
        });
        testing::damage(&gamepad, Gamepad::default, |gamepad| {
            gamepad.input(0, 8);
            gamepad.input(1, 8);
            gamepad.set(PadState::default());
            gamepad.restart();
        });
    }
}
