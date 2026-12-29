//! A simple graphics card without acceleration.
//!
//! It is the one from QEMU's documentation ("QEMU Standard VGA"), because
//! OpenBIOS has a driver for it: picture memory, and the registers of the
//! Bochs display interface that set the resolution. Only pictures with 32 bits
//! per pixel work, in the processor's byte order.

use crate::board::Access;
use std::ops::Range;
use vblub_ppc::{Bus, Ram};
use vblub_radeon::device::Shot;
use vblub_state::{Reader, State, StateError, Writer};

pub const MEMORY_BYTES: u32 = 16 << 20;
pub const REGISTER_BYTES: u32 = 0x1000;
/// The resolution that the firmware is told to use
pub const FIRMWARE_MODE: [u32; 3] = [1024, 768, 32];

/// Description of a monitor. There is none: it reads as zero.
const MONITOR: Range<u32> = 0..0x400;
/// The registers of a VGA card: palette, text mode and more
const VGA: Range<u32> = 0x400..0x420;
/// The display interface, 16 bits each
const INTERFACE: Range<u32> = 0x500..0x516;

/// The same registers as I/O ports
const VGA_PORTS: Range<u32> = 0x3c0..0x3e0;
const INDEX_PORT: u32 = 0x1ce;
const DATA_PORT: u32 = 0x1d0;

const ID: usize = 0;
const WIDTH: usize = 1;
const HEIGHT: usize = 2;
const DEPTH: usize = 3;
const ENABLE: usize = 4;
const LINE_WIDTH: usize = 6;
const X_OFFSET: usize = 8;
const Y_OFFSET: usize = 9;
const MEMORY_SIZE: usize = 10;

/// Version of the display interface
const VERSION: u16 = 0xb0c5;
const ENABLED: u16 = 1;

#[derive(Default)]
pub struct Display {
    registers: [u16; 11],
    /// Which register the data port means
    selected: u16,
}

/// What is on the screen
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Picture {
    pub width: usize,
    pub height: usize,
    /// Row by row from the top left; red, green and blue in the lower 24 bits
    pub pixels: Vec<u32>,
}

/// The screen for somebody who looks at it again and again. See
/// [`Board::watch_screen`](crate::Board::watch_screen).
#[derive(Default)]
pub struct WatchedScreen {
    pub(crate) picture: Picture,
    /// What the Radeon shows
    pub(crate) shot: Shot,
    /// Used to see whether the picture of the simple card changed
    pub(crate) next: Picture,
}

impl WatchedScreen {
    /// Empty if the screen is off
    pub fn picture(&self) -> &Picture {
        &self.picture
    }
}

impl Display {
    /// Returns false for registers that have no function here.
    pub fn access(&mut self, offset: u32, access: Access) -> bool {
        if INTERFACE.contains(&offset) {
            let offset = (offset - INTERFACE.start) as usize;
            return self.access_interface(offset, access);
        }
        if let Access::Read(data) = access {
            data.fill(0);
        }
        MONITOR.contains(&offset) || VGA.contains(&offset)
    }

    /// Returns None if the card has no such port.
    pub fn access_port(&mut self, port: u32, access: Access) -> Option<bool> {
        match port {
            INDEX_PORT => match access {
                Access::Read(data) if data.len() == 2 => {
                    data.copy_from_slice(&self.selected.to_le_bytes());
                }
                Access::Write(&[low, high]) => self.selected = u16::from_le_bytes([low, high]),
                _ => return Some(false),
            },
            DATA_PORT => {
                return Some(self.access_interface(2 * usize::from(self.selected), access));
            }
            _ if VGA_PORTS.contains(&port) => {
                return Some(self.access(VGA.start + port - VGA_PORTS.start, access));
            }
            _ => return None,
        }
        Some(true)
    }

    /// The registers are little-endian.
    fn access_interface(&mut self, offset: usize, access: Access) -> bool {
        let register = offset / 2;
        if !offset.is_multiple_of(2) || access.len() != 2 || register >= self.registers.len() {
            return false;
        }
        match access {
            Access::Read(data) => {
                let value = match register {
                    ID => VERSION,
                    MEMORY_SIZE => (MEMORY_BYTES >> 16) as u16,
                    _ => self.registers[register],
                };
                data.copy_from_slice(&value.to_le_bytes());
            }
            Access::Write(data) => {
                let value = u16::from_le_bytes([data[0], data[1]]);
                self.registers[register] = value;
                // A new width also sets the length of the lines in memory.
                if register == WIDTH {
                    self.registers[LINE_WIDTH] = value;
                }
            }
        }
        true
    }

    /// Width, height, distance of the rows, and the first pixel in memory, all in
    /// pixels. None if the screen is off or in a mode that does not work here.
    fn layout(&self) -> Option<[usize; 4]> {
        let register = |n: usize| usize::from(self.registers[n]);
        let (width, height) = (register(WIDTH), register(HEIGHT));
        let line = register(LINE_WIDTH).max(width);
        let first = register(Y_OFFSET) * line + register(X_OFFSET);
        let end = first + height * line;
        let on = self.registers[ENABLE] & ENABLED != 0 && self.registers[DEPTH] == 32;
        let usable = on && width * height != 0 && end <= MEMORY_BYTES as usize / 4;
        usable.then_some([width, height, line, first])
    }

    /// Width and height of the picture, if there is one
    pub fn size(&self) -> Option<[usize; 2]> {
        self.layout().map(|[width, height, ..]| [width, height])
    }

    /// Reads the picture from the card's memory. Returns false if there is none.
    pub fn picture(&self, memory: &Ram, picture: &mut Picture) -> bool {
        let Some([width, height, line, first]) = self.layout() else {
            return false;
        };
        (picture.width, picture.height) = (width, height);
        picture.pixels.clear();
        for row in 0..height {
            let start = first + row * line;
            picture.pixels.extend((start..start + width).map(|pixel| {
                let pixel = memory.read_u32(4 * pixel as u32);
                pixel.unwrap_or_default() & 0xff_ffff
            }));
        }
        true
    }
}

/// The picture memory belongs to the board and is not part of this.
impl State for Display {
    fn save(&self, to: &mut Writer) {
        let Self {
            registers,
            selected,
        } = self;
        to.section("display", 1, |to| {
            to.u16s(registers);
            to.u16(*selected);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("display", 1, |from, _| {
            *self = Self {
                registers: from.u16s()?,
                selected: from.u16()?,
            };
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use vblub_state::testing;

    fn write(display: &mut Display, port: u32, value: u16) {
        let known = display.access_port(port, Access::Write(&value.to_le_bytes()));
        assert_eq!(known, Some(true));
    }

    /// A small picture that starts in the middle of a line
    fn example() -> Display {
        let mut display = Display::default();
        for (register, value) in [
            (WIDTH, 3),
            (HEIGHT, 2),
            (DEPTH, 32),
            (ENABLE, ENABLED),
            (LINE_WIDTH, 5),
            (X_OFFSET, 1),
            (Y_OFFSET, 1),
        ] {
            write(&mut display, INDEX_PORT, register as u16);
            write(&mut display, DATA_PORT, value);
        }
        display
    }

    #[test]
    fn restored_display_shows_the_same() {
        let memory = Ram::new(MEMORY_BYTES as usize);
        for n in 0..20 {
            memory.write_u32(4 * n, n).unwrap();
        }
        let mut original = example();
        let mut copy = Display::default();
        testing::transfer(&original, &mut copy);
        for display in [&mut original, &mut copy] {
            let mut picture = Picture::default();
            assert!(display.picture(&memory, &mut picture));
            assert_eq!(picture.pixels, [6, 7, 8, 11, 12, 13]);
            // The selected register is still the vertical position.
            write(display, DATA_PORT, 0);
            assert!(display.picture(&memory, &mut picture));
            assert_eq!(picture.pixels, [1, 2, 3, 6, 7, 8]);
        }
    }

    #[test]
    fn damaged_state_is_harmless() {
        let memory = Ram::new(MEMORY_BYTES as usize);
        testing::damage(&example(), Display::default, |display| {
            display.picture(&memory, &mut Picture::default());
            display.access_port(DATA_PORT, Access::Write(&[1, 0]));
        });
    }
}
