//! What is special to the R200 family, with the Radeon 9000's RV250: its registers,
//! and how a [`Draw`](crate::draw::Draw) comes out of them.
//!
//! That is what ATI's drivers use for programs of OpenGL and RAVE that have no programs
//! for pixels: vertices within the commands or from the memory, the fixed way through the
//! vertex unit, past it, or programs of its own, and combinations of textures and colors.
//! Draws that need more are reported.

mod depth;
mod describe;
mod lights;
mod programs;
pub mod registers;
mod stages;
mod vertex_code;
mod vertex_unit;
mod vertices;

use std::mem;

use vblub_state::{Reader, StateError, Writer};

use crate::card::{self, Board, Broken, DRAW_WORK, Event, ThreeD, opcode};
use crate::draw::Swap;
use describe::describe;
use programs::Programs;
use registers::{self as r, FIRST, GROUPS, LAST, without_alias};
use vertices::Source;

/// The card with such a chip
pub type Card = card::Card<R200>;

const REGISTERS: usize = ((LAST - FIRST) / 4 + 1) as usize;
/// `VS_MAX` in Mesa is 0x1c0. The next power of two is as much as an index can be.
const VECTORS: usize = 0x200;
/// As with the vectors. Mesa puts the shininess of the material at 0x100.
const SCALARS: usize = 0x200;
/// Of the front. That of the back follows.
const SHININESS: usize = 0x100;

#[derive(Debug)]
pub struct R200 {
    /// From the first group to the last, with the gaps
    registers: Box<[u32; REGISTERS]>,
    /// Matrices and other values for the vertex unit
    vectors: Box<[[u32; 4]; VECTORS]>,
    /// Next vector to write, and the component in it
    vector: (usize, usize),
    /// Single numbers for the vertex unit, and the next one to write
    scalars: Box<[u32; SCALARS]>,
    scalar: usize,
    /// Programs of the last draws. Making them again gives the same, so they are not
    /// saved.
    programs: Programs,
}

impl Default for R200 {
    fn default() -> Self {
        let mut registers = Box::new([0; REGISTERS]);
        registers[index(r::RB3D_DEPTHCLEARVALUE)] = !0;
        Self {
            registers,
            vectors: Box::new([[0; 4]; VECTORS]),
            vector: (0, 0),
            scalars: Box::new([0; SCALARS]),
            scalar: 0,
            programs: Programs::default(),
        }
    }
}

fn index(address: u32) -> usize {
    ((address - FIRST) / 4) as usize
}

impl ThreeD for R200 {
    const NUMBER: u8 = 1;

    fn has(address: u32) -> bool {
        let mut groups = GROUPS.iter();
        groups.any(|&(first, last)| (first..=last).contains(&address))
    }

    fn read(&self, address: u32) -> Option<u32> {
        Self::has(address).then(|| self.register(without_alias(address)))
    }

    fn write(&mut self, address: u32, value: u32, board: &mut dyn Board) {
        if !Self::has(address) {
            return board.event(Event::Register { address, value });
        }
        let address = without_alias(address);
        self.registers[index(address)] = value;
        match address {
            r::SE_TCL_VECTOR_INDX => self.vector = (value as usize % VECTORS, 0),
            r::SE_TCL_VECTOR_DATA => self.write_vector(value),
            r::SE_TCL_SCALAR_INDX => self.scalar = value as usize % SCALARS,
            r::SE_TCL_SCALAR_DATA => {
                self.scalars[self.scalar] = value;
                let step = self.register(r::SE_TCL_SCALAR_INDX) >> 16 & 0xff;
                self.scalar = (self.scalar + step as usize) % SCALARS;
            }
            r::RB3D_ZPASS_DATA => board.event(Event::CountPixels),
            r::RB3D_ZPASS_ADDR => board.event(Event::PixelCount {
                address: value & !3,
                is_first_pipe: true,
                swap: Swap::from_bits(self.register(r::RB3D_DEPTHPITCH) >> 18),
            }),
            _ => {}
        }
    }

    fn execute(&mut self, opcode: u8, body: &[u32], board: &mut dyn Board) -> bool {
        match (opcode, body) {
            // The first word is the format of the vertices for an R100.
            (opcode::DRAW_IMMD, [_, control, data @ ..])
            | (opcode::DRAW_IMMD_2, [control, data @ ..]) => {
                self.draw(*control, Source::Commands(data), board);
            }
            (opcode::DRAW_VBUF_2, [control, ..]) => self.draw(*control, Source::Memory, board),
            (opcode::DRAW_INDX_2, [control, indices @ ..]) => {
                self.draw(*control, Source::Indices(indices), board);
            }
            (opcode::CLEAR_ZMASK, &[start, words, 0]) => {
                if let Some(result) = depth::clear(self, start, words) {
                    board.spend(DRAW_WORK);
                    board.event(match result {
                        Ok(draw) => Event::Draw(Box::new(draw)),
                        Err(error) => Event::Undrawable(error),
                    });
                }
            }
            (
                opcode::DRAW_IMMD | opcode::DRAW_IMMD_2 | opcode::DRAW_VBUF_2 | opcode::DRAW_INDX_2,
                _,
            ) => board.event(Event::Broken(Broken::ShortPacket { opcode })),
            _ => return false,
        }
        true
    }

    fn abort(&mut self) {}

    fn save(card: &Card, to: &mut Writer) {
        let R200 {
            registers,
            vectors,
            vector,
            scalars,
            scalar,
            programs: _,
        } = &card.chip;
        to.section("radeon r200", 3, |to| {
            to.u32s(registers);
            vectors.iter().for_each(|vector| to.u32s(vector));
            to.count(vector.0);
            to.count(vector.1);
            to.u32s(scalars);
            to.count(*scalar);
            card.save_packets(to);
            card.save_buffers(to);
        });
    }

    fn restore(card: &mut Card, from: &mut Reader) -> Result<(), StateError> {
        from.section("radeon r200", 3, |from, version| {
            *card.chip.registers = from.u32s()?;
            if version >= 2 {
                for vector in card.chip.vectors.iter_mut() {
                    *vector = from.u32s()?;
                }
                card.chip.vector = (from.count(VECTORS - 1)?, from.count(3)?);
            } else {
                card.chip.replace_aliases();
            }
            // Before version 3, these were lost. Only lights use them.
            if version >= 3 {
                *card.chip.scalars = from.u32s()?;
                card.chip.scalar = from.count(SCALARS - 1)?;
            } else {
                *card.chip.scalars = [0; SCALARS];
                card.chip.scalar = 0;
            }
            card.restore_packets(from)?;
            card.restore_buffers(from, [true; 2])
        })
    }
}

impl R200 {
    /// In version 1 of the states, registers with two addresses were two registers,
    /// and vectors were lost. Drivers write those again with the next window.
    fn replace_aliases(&mut self) {
        for address in (FIRST..=LAST).step_by(4) {
            let real = without_alias(address);
            if real != address {
                self.registers[index(real)] = self.registers[index(address)];
            }
        }
        *self.vectors = [[0; 4]; VECTORS];
        self.vector = (0, 0);
    }

    /// `control` is `SE_VF_CNTL`.
    fn draw(&mut self, control: u32, source: Source, board: &mut dyn Board) {
        board.spend(DRAW_WORK + (control >> 16));
        let mut programs = mem::take(&mut self.programs);
        let result = describe(self, &mut programs, control, source, board);
        self.programs = programs;
        board.event(match result {
            Ok(draw) => Event::Draw(Box::new(draw)),
            Err(error) => Event::Undrawable(error),
        });
    }

    /// Writes a component of the vector memory and goes on to the next one.
    fn write_vector(&mut self, value: u32) {
        let (vector, component) = self.vector;
        self.vectors[vector][component] = value;
        self.vector = if component < 3 {
            (vector, component + 1)
        } else {
            let step = self.register(r::SE_TCL_VECTOR_INDX) >> 16 & 0xff;
            ((vector + step as usize) % VECTORS, 0)
        };
    }

    /// The value of a register between `FIRST` and `LAST`
    fn register(&self, address: u32) -> u32 {
        self.registers[index(address)]
    }

    fn scalar(&self, n: usize) -> f32 {
        f32::from_bits(self.scalars[n % SCALARS])
    }

    fn vector(&self, n: usize) -> [f32; 4] {
        self.vectors[n % VECTORS].map(f32::from_bits)
    }
}
