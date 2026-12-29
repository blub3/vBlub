//! Command packets for the 2D engine (R5xx guide, 6.2.2)

use super::{Host, MAX_WAITING, Operation, Parts, Rect, Source, coordinate, coordinates, halves};
use super::{r, size, swapped};
use crate::card::{Broken, Event};

/// Opcodes of type-3 packets for this engine, without the highest bit. That says
/// whether settings come first (R5xx guide, 6.2).
mod opcode {
    pub const PAINT: u8 = 0x11;
    pub const BITBLT: u8 = 0x12;
    pub const HOSTDATA_BLT: u8 = 0x14;
    pub const POLYLINE: u8 = 0x15;
    pub const POLYSCANLINES: u8 = 0x18;
    pub const NEXTCHAR: u8 = 0x19;
    pub const PAINT_MULTI: u8 = 0x1a;
    pub const BITBLT_MULTI: u8 = 0x1b;
    pub const TRANS_BITBLT: u8 = 0x1c;
    pub const PLY_NEXTSCAN: u8 = 0x1d;
    pub const SET_SCISSORS: u8 = 0x1e;
}

impl Parts {
    /// Executes a command for this engine. Returns whether it is one.
    pub fn run_2d(&mut self, opcode: u8, body: &[u32], host: &mut dyn Host) -> bool {
        let mut words = body.iter().copied();
        let has_settings = opcode >> 7 != 0;
        let done = match opcode & 0x7f {
            opcode::SET_SCISSORS if !has_settings => {
                self.take_registers(&[r::SC_TOP_LEFT, r::SC_BOTTOM_RIGHT], &mut words, host)
            }
            kind @ (opcode::PAINT
            | opcode::BITBLT
            | opcode::HOSTDATA_BLT
            | opcode::POLYLINE
            | opcode::POLYSCANLINES..=opcode::PLY_NEXTSCAN) => {
                let settings = match has_settings {
                    true => self.take_settings(&mut words, host),
                    false => Some(()),
                };
                settings.and_then(|()| self.take_operations(kind, &mut words, host))
            }
            _ => return false,
        };
        if done.is_none() {
            host.event(
                Event::Broken(Broken::ShortPacket { opcode }),
                &mut self.memory,
            );
        }
        self.go_on_drawing(host);
        true
    }

    /// Writes words of a packet to registers. `None` if there are too few.
    fn take_registers(
        &mut self,
        registers: &[u32],
        words: &mut impl Iterator<Item = u32>,
        host: &mut dyn Host,
    ) -> Option<()> {
        for &register in registers {
            let value = words.next()?;
            self.bank.write(register, value, u32::MAX);
            self.write_2d(register, value, host);
        }
        Some(())
    }

    /// The part `SETTINGS` of a packet: what the first word announces
    fn take_settings(
        &mut self,
        words: &mut impl Iterator<Item = u32>,
        host: &mut dyn Host,
    ) -> Option<()> {
        let control = words.next()?;
        self.bank.set(r::DP_GUI_MASTER_CNTL, control);
        self.set_control(control);
        let optional: [(u32, &[u32]); _] = [
            (0, &[r::SRC_PITCH_OFFSET]),
            (1, &[r::DST_PITCH_OFFSET]),
            (2, &[r::SRC_SC_BOTTOM_RIGHT]),
            (3, &[r::SC_TOP_LEFT, r::SC_BOTTOM_RIGHT]),
        ];
        for (bit, registers) in optional {
            if control >> bit & 1 != 0 {
                self.take_registers(registers, words, host)?;
            }
        }
        const BACK: u32 = r::DP_BRUSH_BKGD_CLR;
        const FRONT: u32 = r::DP_BRUSH_FRGD_CLR;
        let brush: &[u32] = match control >> 4 & 0xf {
            0 => &[BACK, FRONT, r::BRUSH_DATA0, r::BRUSH_DATA1],
            1 => &[FRONT, r::BRUSH_DATA0, r::BRUSH_DATA1],
            6 => &[BACK, FRONT, r::BRUSH_DATA0],
            7 => &[FRONT, r::BRUSH_DATA0],
            12 | 13 => &[FRONT],
            _ => &[],
        };
        self.take_registers(brush, words, host)?;
        if control >> 4 & 0xf == 10 {
            let bytes = self.setup_2d(host).to.bytes;
            for n in 0..16 * bytes {
                self.take_registers(&[r::BRUSH_DATA0 + n * 4], words, host)?;
            }
        }
        if control >> 31 != 0 {
            self.take_registers(&[r::BRUSH_Y_X], words, host)?;
        }
        Some(())
    }

    /// The part `DATA_BLOCK` of a packet
    fn take_operations(
        &mut self,
        opcode: u8,
        words: &mut dyn Iterator<Item = u32>,
        host: &mut dyn Host,
    ) -> Option<()> {
        let mut words = words.peekable();
        match opcode {
            opcode::PAINT => {
                while let Some(first) = words.next() {
                    let to = coordinates(first);
                    let end = coordinates(words.next()?);
                    let size = [0, 1].map(|n| (end[n] - to[n]).max(0) as u32);
                    self.later_rect(Rect {
                        to,
                        size,
                        ..Rect::default()
                    });
                }
            }
            opcode::PAINT_MULTI => {
                while let Some(first) = words.next() {
                    self.later_rect(Rect {
                        to: swapped(coordinates(first)),
                        size: swapped(size(words.next()?)),
                        ..Rect::default()
                    });
                }
            }
            opcode::BITBLT | opcode::BITBLT_MULTI | opcode::TRANS_BITBLT => {
                if opcode == opcode::TRANS_BITBLT {
                    let registers = [r::CLR_CMP_CNTL, r::CLR_CMP_CLR_SRC, r::CLR_CMP_CLR_DST];
                    self.take_registers(&registers, &mut words, host)?;
                }
                while let Some(first) = words.next() {
                    let source = swapped(coordinates(first));
                    let to = swapped(coordinates(words.next()?));
                    self.later_rect(Rect {
                        to,
                        size: swapped(size(words.next()?)),
                        source,
                        // Guess: the microcode takes care of overlaps, as the
                        // corners in the packet are always the same.
                        upwards: to[1] > source[1],
                    });
                }
            }
            opcode::HOSTDATA_BLT => {
                let colors = [r::DP_SRC_FRGD_CLR, r::DP_SRC_BKGD_CLR];
                self.take_registers(&colors, &mut words, host)?;
                while words.peek().is_some() {
                    self.take_picture(true, &mut words, host)?;
                }
            }
            opcode::NEXTCHAR => self.take_picture(false, &mut words, host)?,
            opcode::POLYLINE => {
                let mut from = coordinates(words.next()?);
                for word in words {
                    let to = coordinates(word);
                    self.later(Operation::Line { from, to });
                    from = to;
                }
            }
            opcode::POLYSCANLINES => {
                for _ in 0..words.next()? {
                    let count = words.next()? & 0x3fff;
                    self.take_scan(Some(count), &mut words)?;
                }
            }
            _ => self.take_scan(None, &mut words)?,
        }
        Some(())
    }

    fn later_rect(&mut self, rect: Rect) {
        self.later(Operation::Rect(rect));
    }

    fn later(&mut self, operation: Operation) {
        // Only a processor that writes packets itself without ever waiting can
        // reach the limit.
        if self.engine.waiting.len() < MAX_WAITING {
            self.engine.waiting.push_back(operation);
        }
    }

    /// Lines of one height, as many as there are or `count`
    fn take_scan(
        &mut self,
        count: Option<u32>,
        words: &mut dyn Iterator<Item = u32>,
    ) -> Option<()> {
        let [top, height] = halves(words.next()?);
        let mut left = count.unwrap_or(u32::MAX);
        while left > 0 {
            let Some(ends) = words.next() else {
                return count.is_none().then_some(());
            };
            let [start, end] = coordinates(ends);
            self.later_rect(Rect {
                to: [start, coordinate(top)],
                size: [(end - start).max(0) as u32, height & 0x3fff],
                ..Rect::default()
            });
            left -= 1;
        }
        Some(())
    }

    /// A picture within a packet: place, size, perhaps the number of words, and
    /// they themselves
    fn take_picture(
        &mut self,
        counted: bool,
        words: &mut dyn Iterator<Item = u32>,
        host: &mut dyn Host,
    ) -> Option<()> {
        let to = coordinates(words.next()?);
        let size = size(words.next()?);
        let count = if counted {
            words.next()? & 0x3fff
        } else {
            u32::MAX
        };
        let setup = self.setup_2d(host);
        let rect = Rect {
            to,
            size,
            ..Rect::default()
        };
        // Not from memory, whatever the settings say: that could take long.
        if let Source::Host { .. } = setup.source {
            self.draw_rect(&setup, rect, host);
        }
        let mut left = count;
        while left > 0
            && let Some(word) = words.next()
        {
            self.take_host_data(word, host);
            left -= 1;
        }
        self.engine.upload = None;
        (left == 0 || !counted).then_some(())
    }
}
