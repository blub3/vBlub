//! A monitor's description of itself (VESA E-EDID, structure 1.3), and the two
//! lines on which a driver reads it: I2C with an EEPROM at address 0x50, "DDC2B"

use vblub_state::{Reader, State, StateError, Writer};

/// The EEPROM's address, before the bit for the direction
const ADDRESS: u8 = 0x50;

/// A size with its timing, which a monitor describes in 18 bytes
struct Mode {
    /// In units of 10 kHz
    clock: u32,
    size: [u32; 2],
    total: [u32; 2],
    /// Pixels and lines from the picture to the sync, and of the sync itself
    front: [u32; 2],
    sync: [u32; 2],
    millimeters: [u32; 2],
    /// Whether the sync of the lines is positive. That of the frames never is.
    is_positive: bool,
}

/// 1024 by 768 pixels at 60 Hz are what this monitor likes best. A system that is
/// installed or starts for the first time takes this.
const PREFERRED: Mode = Mode {
    clock: 6500,
    size: [1024, 768],
    total: [1344, 806],
    front: [24, 3],
    sync: [136, 6],
    millimeters: [320, 240],
    is_positive: false,
};

/// What it can do besides, for wide screens: with reduced blanking (VESA CVT 1.1),
/// as one link of DVI has at most 165 MHz
const WIDE: [Mode; 7] = [
    wide(7100, [1280, 800], 823, 6),
    wide(8875, [1440, 900], 926, 6),
    wide(11900, [1680, 1050], 1080, 6),
    wide(13850, [1920, 1080], 1111, 5),
    wide(15400, [1920, 1200], 1235, 6),
    // Half of 3440 by 1440 in both directions
    wide(8350, [1720, 720], 741, 10),
    // 54 Hz: one link is not enough for 60
    wide(16250, [2560, 1080], 1108, 10),
];

const fn wide(clock: u32, size: [u32; 2], lines: u32, sync: u32) -> Mode {
    Mode {
        clock,
        size,
        total: [size[0] + 160, lines],
        front: [48, 3],
        sync: [32, sync],
        // As dense as the usual one
        millimeters: [size[0] * 320 / 1024, size[1] * 320 / 1024],
        is_positive: true,
    }
}

impl Mode {
    const fn describe(&self) -> [u8; 18] {
        let Self {
            clock,
            size: [width, height],
            total: [pixels, lines],
            front,
            sync,
            millimeters: [across, down],
            is_positive,
        } = *self;
        let (right, below) = (pixels - width, lines - height);
        assert!(clock <= 16_500 && front[1] < 16 && sync[1] < 16);
        [
            clock as u8,
            (clock >> 8) as u8,
            width as u8,
            right as u8,
            (width >> 8 << 4 | right >> 8) as u8,
            height as u8,
            below as u8,
            (height >> 8 << 4 | below >> 8) as u8,
            front[0] as u8,
            sync[0] as u8,
            (front[1] << 4 | sync[1]) as u8,
            (front[0] >> 8 << 6 | sync[0] >> 8 << 4) as u8,
            across as u8,
            down as u8,
            (across >> 8 << 4 | down >> 8) as u8,
            0,
            0,
            0x18 | (is_positive as u8) << 1,
        ]
    }
}

/// A usual size at 60 Hz, whose timing the driver knows
const fn standard([width, height]: [u32; 2]) -> [u8; 2] {
    let shape = if width * 3 == height * 4 {
        1
    } else {
        assert!(width * 4 == height * 5);
        2
    };
    [(width / 8 - 31) as u8, shape << 6]
}

const BLOCK: usize = 128;

/// The first block, and one with more timings (CEA-861)
pub const DESCRIPTION: [u8; 2 * BLOCK] = describe();

const fn describe() -> [u8; 2 * BLOCK] {
    let parts: [&[u8]; 13] = [
        &[0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0],
        // Manufacturer "VBL", a product number, no serial number, made in 2026,
        // version 1.3
        &[0x58, 0x4c, 0x01, 0x00, 0, 0, 0, 0, 1, 36, 1, 3],
        // Digital, 32 by 24 cm, gamma 2.2, RGB with a preferred timing
        &[0x80, 32, 24, 120, 0x0a],
        // sRGB's primaries and white
        &[0xee, 0x91, 0xa3, 0x54, 0x4c, 0x99, 0x26, 0x0f, 0x50, 0x54],
        // 640x480, 800x600 and 1024x768 at 60 Hz
        &[0x21, 0x08, 0x00],
        &standard([1280, 1024]),
        &standard([1600, 1200]),
        // No further standard timings
        &[1; 12],
        &PREFERRED.describe(),
        &WIDE[0].describe(),
        // 53 to 61 Hz, 31 to 75 kHz, up to 170 MHz
        &[
            0, 0, 0, 0xfd, 0, 53, 61, 31, 75, 17, 0, 0x0a, 0x20, 0x20, 0x20, 0x20, 0x20, 0x20,
        ],
        b"\0\0\0\xfc\0vBlub\n       ",
        // One more block
        &[1],
    ];
    let mut bytes = [0; 2 * BLOCK];
    let mut at = 0;
    let mut part = 0;
    while part < parts.len() {
        put(&mut bytes, at, parts[part]);
        at += parts[part].len();
        part += 1;
    }
    assert!(at == BLOCK - 1);
    // Version 3, timings from the fourth byte on, and nothing else
    put(&mut bytes, BLOCK, &[2, 3, 4, 0]);
    let mut n = 1;
    while n < WIDE.len() {
        put(&mut bytes, BLOCK + 4 + (n - 1) * 18, &WIDE[n].describe());
        n += 1;
    }
    finish(&mut bytes, 0);
    finish(&mut bytes, BLOCK);
    bytes
}

const fn put(bytes: &mut [u8], at: usize, part: &[u8]) {
    let mut n = 0;
    while n < part.len() {
        bytes[at + n] = part[n];
        n += 1;
    }
}

/// The last byte makes the sum of a block zero.
const fn finish(bytes: &mut [u8], block: usize) {
    let mut sum: u8 = 0;
    let mut n = 0;
    while n < BLOCK - 1 {
        sum = sum.wrapping_add(bytes[block + n]);
        n += 1;
    }
    bytes[block + BLOCK - 1] = sum.wrapping_neg();
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Idle,
    /// Bytes from the driver: address, place to read from, and more
    Address,
    Place,
    Data,
    Send,
}

const PHASES: [Phase; 5] = [
    Phase::Idle,
    Phase::Address,
    Phase::Place,
    Phase::Data,
    Phase::Send,
];

#[derive(Debug)]
pub(super) struct Monitor {
    /// The lines as they are, which is low if anyone pulls them down
    clock: bool,
    data: bool,
    /// Whether the monitor pulls down the data line
    pulls: bool,
    phase: Phase,
    /// Clocks in the current byte. The ninth acknowledges it.
    clocks: u8,
    byte: u8,
    place: u8,
}

impl Default for Monitor {
    fn default() -> Self {
        Self {
            clock: true,
            data: true,
            pulls: false,
            phase: Phase::Idle,
            clocks: 0,
            byte: 0,
            place: 0,
        }
    }
}

impl Monitor {
    /// Levels of the data and the clock line
    pub fn lines(&self) -> [bool; 2] {
        [self.data, self.clock]
    }

    /// Takes over what the driver does with the lines: `false` pulls down.
    pub fn drive(&mut self, data: bool, clock: bool) {
        let (old_clock, old_data) = (self.clock, self.data);
        self.clock = clock;
        self.data = data && !self.pulls;
        match (old_clock, clock) {
            // Data changes while the clock is high: start or stop
            (true, true) if old_data != self.data => {
                self.phase = if old_data {
                    Phase::Address
                } else {
                    Phase::Idle
                };
                self.clocks = 0;
            }
            (false, true) if self.phase != Phase::Idle => {
                if self.clocks < 8 && self.phase != Phase::Send {
                    self.byte = self.byte << 1 | u8::from(self.data);
                } else if self.clocks == 8 && self.data {
                    // Not acknowledged: the driver has enough.
                    self.phase = Phase::Idle;
                }
                self.clocks += 1;
            }
            (true, false) => {
                self.pulls = self.after_clock();
                self.data = data && !self.pulls;
            }
            _ => {}
        }
    }

    /// Whether to pull down the data line for the next clock
    fn after_clock(&mut self) -> bool {
        match (self.phase, self.clocks) {
            (Phase::Idle, _) => false,
            (Phase::Send, 8) => false,
            (_, 8) => self.take_byte(),
            (phase, clocks) => {
                if clocks >= 9 {
                    self.clocks = 0;
                }
                if phase != Phase::Send {
                    return false;
                }
                if self.clocks == 0 {
                    self.byte = DESCRIPTION[self.place as usize % DESCRIPTION.len()];
                    self.place = self.place.wrapping_add(1);
                }
                self.byte >> (7 - self.clocks) & 1 == 0
            }
        }
    }

    /// Whether to acknowledge the byte
    fn take_byte(&mut self) -> bool {
        self.phase = match self.phase {
            Phase::Address if self.byte == ADDRESS << 1 => Phase::Place,
            Phase::Address if self.byte == ADDRESS << 1 | 1 => Phase::Send,
            Phase::Place => {
                self.place = self.byte;
                Phase::Data
            }
            // Nobody can write to it.
            Phase::Data => Phase::Data,
            _ => Phase::Idle,
        };
        self.phase != Phase::Idle
    }
}

impl State for Monitor {
    fn save(&self, to: &mut Writer) {
        let Self {
            clock,
            data,
            pulls,
            phase,
            clocks,
            byte,
            place,
        } = self;
        to.section("radeon monitor", 1, |to| {
            to.bool(*clock);
            to.bool(*data);
            to.bool(*pulls);
            to.u8(*phase as u8);
            to.u8(*clocks);
            to.u8(*byte);
            to.u8(*place);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("radeon monitor", 1, |from, _version| {
            self.clock = from.bool()?;
            self.data = from.bool()?;
            self.pulls = from.bool()?;
            let phase = PHASES.get(from.u8()? as usize);
            self.phase = *phase.ok_or_else(|| from.invalid("phase of the monitor"))?;
            self.clocks = from.u8()?;
            from.check(self.clocks <= 9, "clocks of the monitor")?;
            self.byte = from.u8()?;
            self.place = from.u8()?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_description_is_valid() {
        for block in DESCRIPTION.chunks(BLOCK) {
            assert_eq!(block.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0);
        }
        assert_eq!(DESCRIPTION[0x12..0x14], [1, 3]);
        // As it always was, for systems that know this monitor
        let usual = [
            0x64, 0x19, 0x00, 0x40, 0x41, 0x00, 0x26, 0x30, 0x18, 0x88, 0x36, 0x00, 0x40, 0xf0,
            0x10, 0, 0, 0x18,
        ];
        assert_eq!(DESCRIPTION[0x36..0x48], usual);
        assert_eq!(DESCRIPTION[0x6c..0x72], *b"\0\0\0\xfc\0v");
        assert_eq!(DESCRIPTION[0x7e], 1);
        assert_eq!(DESCRIPTION[0x80..0x84], [2, 3, 4, 0]);
        // 1680 of 1840 pixels, 1050 of 1080 lines, 119 MHz
        let wide = [
            0x7c, 0x2e, 0x90, 0xa0, 0x60, 0x1a, 0x1e, 0x40, 0x30, 0x20, 0x36, 0,
        ];
        assert_eq!(DESCRIPTION[0x84 + 18..][..12], wide);
    }

    /// Every system takes its sizes from here, and the first one that is described in
    /// full when it starts for the first time.
    #[test]
    fn the_first_block_has_these_sizes() {
        let block = &DESCRIPTION[..BLOCK];
        assert_eq!(block[..8], [0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0]);
        assert_eq!(block.iter().fold(0u8, |a, b| a.wrapping_add(*b)), 0);
        // 640x480, 800x600 and 1024x768 at 60 Hz
        assert_eq!(block[0x23..0x26], [0x21, 0x08, 0]);

        let standard: Vec<[u32; 3]> = block[0x26..0x36]
            .chunks(2)
            .filter(|timing| *timing != [1, 1])
            .map(|timing| {
                let width = (u32::from(timing[0]) + 31) * 8;
                let height = match timing[1] >> 6 {
                    0 => width * 10 / 16,
                    1 => width * 3 / 4,
                    2 => width * 4 / 5,
                    _ => width * 9 / 16,
                };
                [width, height, 60 + u32::from(timing[1] & 0x3f)]
            })
            .collect();
        assert_eq!(standard, [[1280, 1024, 60], [1600, 1200, 60]]);

        let full: Vec<[u32; 2]> = block[0x36..0x7e]
            .chunks(18)
            .filter(|part| part[..2] != [0, 0])
            .map(|part| {
                let size = |low: usize, high: usize| {
                    u32::from(part[low]) | u32::from(part[high] >> 4) << 8
                };
                [size(2, 4), size(5, 7)]
            })
            .collect();
        assert_eq!(full, [[1024, 768], [1280, 800]]);
        // The first of them is the preferred one.
        assert_eq!(block[0x18] & 2, 2);
    }

    /// CVT 1.1: at least 460 microseconds without a picture, and steps of 250 kHz
    #[test]
    fn timings_follow_the_standard() {
        let [_, _, _, _, _, slowest, fastest, low, high, most, ..] = DESCRIPTION[0x5a..] else {
            panic!("a range");
        };
        for mode in WIDE.iter().chain([&PREFERRED]) {
            let [pixels, lines] = mode.total.map(f64::from);
            let hertz = f64::from(mode.clock) * 1e4;
            let (line, frame) = (hertz / pixels, hertz / pixels / lines);
            let expected = if mode.size[0] == 2560 { 54.0 } else { 60.0 };
            assert!(
                (expected - 0.2..expected + 0.05).contains(&frame),
                "{frame}"
            );
            assert!((f64::from(slowest)..=f64::from(fastest)).contains(&frame));
            assert!((f64::from(low)..=f64::from(high)).contains(&(line / 1e3)));
            assert!(mode.clock <= u32::from(most) * 1000);
            if !mode.is_positive {
                continue;
            }
            let height = f64::from(mode.size[1]);
            assert!((lines - height) / line >= 459e-6, "{height}");
            assert_eq!(mode.clock % 25, 0);
            assert_eq!(mode.size[0] % 8, 0);
        }
    }
}
