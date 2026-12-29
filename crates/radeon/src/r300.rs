//! What is special to the R300, the chip of the Radeon 9700: its registers and
//! programs, and how a [`Draw`](crate::draw::Draw) comes out of them

mod clear;
mod describe;
mod fragment_code;
mod immediate;
mod link;
pub mod registers;
mod resolve;
pub(crate) mod vertex_code;
mod vertices;

pub use fragment_code::FragmentCode;
pub use vertex_code::VertexCode;

use std::sync::Arc;

use vblub_state::{Reader, StateError, Writer};

use crate::card::{
    self, Board, Broken, DRAW_WORK, Event, ThreeD, opcode, restore_words, save_words,
};
use crate::draw::{Draw, DrawError, Swap};
use crate::shader::DecodeError;
use crate::shader::fragment::FragmentProgram;
use crate::shader::vertex::VertexProgram;
use clear::{Emptied, clear, clear_depths};
use describe::describe;
use registers as r;

/// The card with this chip
pub type Card = card::Card<R300>;

/// Vertex program memory, with one unused gap like on the card (R5xx guide,
/// 7.4.10): 256 instructions, constants from 512, clip planes from 1024
const VECTORS: usize = 1032;
const FIRST_CONSTANT: usize = 512;
const FIRST_CLIP_PLANE: usize = 1024;
const INSTRUCTIONS: usize = 256;
const REGISTERS: usize = ((r::END - r::FIRST) / 4) as usize;

/// A primitive that still waits for indices or vertices from the commands
#[derive(Debug)]
struct Waiting {
    /// `VAP_VF_CNTL`
    control: u32,
    /// Number of words it needs
    words: usize,
    data: Vec<u32>,
}

/// The largest number of words that a primitive can wait for: 65535 vertices of
/// 127 words
const MAX_WAITING: usize = 0xffff * 0x7f;

#[derive(Debug)]
pub struct R300 {
    registers: Box<[u32; REGISTERS]>,
    vectors: Box<[[u32; 4]; VECTORS]>,
    /// Next vector to write, and the component in it
    vector: (usize, usize),
    waiting: Option<Waiting>,
    /// Parts of the mask for clearing colors
    cleared: Emptied,
    /// The same for depths
    cleared_depths: Emptied,
    /// Decoded programs, until something they consist of changes. Decoding them
    /// again gives the same, so they are not saved.
    vertex_program: Option<Result<Arc<VertexProgram>, DecodeError>>,
    fragment_program: Option<Result<Arc<FragmentProgram>, DecodeError>>,
}

impl Default for R300 {
    fn default() -> Self {
        let mut chip = Self {
            registers: Box::new([0; REGISTERS]),
            vectors: Box::new([[0; 4]; VECTORS]),
            vector: (0, 0),
            waiting: None,
            cleared: Emptied::default(),
            cleared_depths: Emptied::default(),
            vertex_program: None,
            fragment_program: None,
        };
        // Defaults that the R3xx guide gives and that are not zero. "None" in
        // the guide means that a register starts with anything; here with zero.
        for (address, value) in [
            (r::VAP_CNTL, 9 << 18),
            (r::VAP_VF_MAX_VTX_INDX, 0x00ff_ffff),
            (r::SU_DEPTH_SCALE, 0x3f80_0000),
            (r::SU_REG_DEST, 0xf),
            (r::RB3D_COLOR_CHANNEL_MASK, 0xf),
            (r::RB3D_BLENDCNTL, 0x4),
            (r::GB_TILE_CONFIG, 0x11),
        ] {
            chip.registers[index(address)] = value;
        }
        for target in 0..4 {
            chip.registers[index(r::RB3D_COLORPITCH + target * 4)] = 6 << 21;
        }
        chip
    }
}

fn event(draw: Result<Draw, DrawError>) -> Event {
    match draw {
        Ok(draw) => Event::Draw(Box::new(draw)),
        Err(error) => Event::Undrawable(error),
    }
}

fn index(address: u32) -> usize {
    ((address - r::FIRST) / 4) as usize
}

impl ThreeD for R300 {
    const NUMBER: u8 = 0;

    fn has(address: u32) -> bool {
        (r::FIRST..r::END).contains(&address)
    }

    fn read(&self, address: u32) -> Option<u32> {
        let address = without_alias(address);
        Self::has(address).then(|| self.register(address))
    }

    fn write(&mut self, address: u32, value: u32, board: &mut dyn Board) {
        let address = without_alias(address);
        match address {
            r::VAP_PORT_DATA..r::VAP_VF_CNTL | r::VAP_PORT_DATA_IDX_128 => {
                // Between the ports and `VAP_VF_CNTL`
                if address == r::VAP_CNTL {
                    self.registers[index(address)] = value;
                } else {
                    self.data(value, board);
                }
            }
            r::FIRST..r::END => {
                let old = std::mem::replace(&mut self.registers[index(address)], value);
                if old != value {
                    self.after_change(address);
                }
                self.after_write(address, value, board);
            }
            _ => board.event(Event::Register { address, value }),
        }
    }

    fn execute(&mut self, opcode: u8, body: &[u32], board: &mut dyn Board) -> bool {
        match (opcode, body) {
            // Hierarchical Z only speeds up what we do anyway.
            (opcode::CLEAR_HIZ, _) => {}
            // Start, number of words and value, as Mesa has it. Zero makes the mask empty.
            (opcode::CLEAR_CMASK, &[start, count, 0]) => {
                self.cleared.add(start, count & 0x3fff);
            }
            (opcode::CLEAR_ZMASK, &[start, count, 0]) => {
                self.cleared_depths.add(start, count & 0x3fff);
            }
            // `VAP_VTX_FMT` has no use on the R300.
            (
                opcode::DRAW_VBUF | opcode::DRAW_IMMD | opcode::DRAW_INDX,
                [_, control, data @ ..],
            )
            | (
                opcode::DRAW_VBUF_2 | opcode::DRAW_IMMD_2 | opcode::DRAW_INDX_2 | opcode::DRAW_128,
                [control, data @ ..],
            ) => {
                self.write(r::VAP_VF_CNTL, *control, board);
                for &word in data {
                    self.data(word, board);
                }
            }
            // Guess: the packet writes the registers from `VAP_VTX_NUM_ARRAYS`
            // on, which are in the same order.
            (opcode::LOAD_VBPNTR, body) => {
                for (n, &value) in body.iter().take(VERTEX_ARRAY_REGISTERS).enumerate() {
                    self.write(r::VAP_VTX_NUM_ARRAYS + n as u32 * 4, value, board);
                }
            }
            (
                opcode::DRAW_VBUF
                | opcode::DRAW_IMMD
                | opcode::DRAW_INDX
                | opcode::DRAW_VBUF_2
                | opcode::DRAW_IMMD_2
                | opcode::DRAW_INDX_2
                | opcode::DRAW_128,
                _,
            ) => board.event(Event::Broken(Broken::ShortPacket { opcode })),
            _ => return false,
        }
        true
    }

    fn abort(&mut self) {
        self.waiting = None;
    }

    fn save(card: &Card, to: &mut Writer) {
        let R300 {
            registers,
            vectors,
            vector,
            waiting,
            cleared,
            cleared_depths,
            vertex_program: _,
            fragment_program: _,
        } = &card.chip;
        to.section("radeon", 6, |to| {
            to.u32s(registers);
            vectors.iter().for_each(|vector| to.u32s(vector));
            to.count(vector.0);
            to.count(vector.1);
            card.save_packets(to);
            to.option(waiting.as_ref(), |to, waiting| {
                let Waiting {
                    control,
                    words,
                    data,
                } = waiting;
                to.u32(*control);
                to.count(*words);
                save_words(data, to);
            });
            card.save_buffers(to);
            cleared.save(to);
            cleared_depths.save(to);
        });
    }

    fn restore(card: &mut Card, from: &mut Reader) -> Result<(), StateError> {
        from.section("radeon", 6, |from, version| {
            *card.chip.registers = from.u32s()?;
            for vector in card.chip.vectors.iter_mut() {
                *vector = from.u32s()?;
            }
            card.chip.vector = (from.count(0x7ff)?, from.count(3)?);
            card.restore_packets(from)?;
            card.chip.waiting = from.option(|from| {
                let control = from.u32()?;
                let words = from.count(MAX_WAITING)?;
                let data = restore_words(MAX_WAITING, from)?;
                from.check(data.len() < words, "words of a primitive")?;
                Ok(Waiting {
                    control,
                    words,
                    data,
                })
            })?;
            // Version 1 always finished the buffers.
            card.restore_buffers(from, [version >= 2, version >= 3])?;
            // Before version 6, only the start of each mask could be empty.
            let mut emptied = |since| {
                let mut emptied = Emptied::default();
                match version {
                    6.. => return Emptied::restore(from),
                    version if version >= since => emptied.add(0, from.u32()?),
                    _ => {}
                }
                Ok(emptied)
            };
            card.chip.cleared = emptied(4)?;
            card.chip.cleared_depths = emptied(5)?;
            card.chip.vertex_program = None;
            card.chip.fragment_program = None;
            Ok(())
        })
    }
}

impl R300 {
    /// Forgets the programs that a register belongs to. Drivers write the same ones
    /// again before most draws, which changes nothing.
    fn after_change(&mut self, address: u32) {
        match address {
            r::VAP_PVS_CODE_CNTL_0
            | r::VAP_PVS_FLOW_CNTL_OPC
            | r::VAP_PVS_FLOW_CNTL_ADDRS..r::VAP_PVS_CODE_CNTL_0 => self.vertex_program = None,
            r::US_CONFIG..r::US_OUT_FMT | r::US_ALU_RGB_ADDR..r::US_ALU_INST_END => {
                self.fragment_program = None;
            }
            _ => {}
        }
    }

    fn after_write(&mut self, address: u32, value: u32, board: &mut dyn Board) {
        match address {
            r::VAP_VF_CNTL => self.start_primitive(value, board),
            r::VAP_VTX_ST_END_OF_PKT => {
                if let Some((control, data)) = self.take_vertices() {
                    self.draw(control, &data, board);
                }
            }
            r::VAP_VTX_ST_POS_0_X_4..r::VAP_VTX_ST_END_OF_PKT => {
                self.after_vertex_write(address, value);
            }
            r::VAP_PVS_VECTOR_INDX => self.vector = (value as usize & 0x7ff, 0),
            r::VAP_PVS_VECTOR_DATA | r::VAP_PVS_VECTOR_DATA_128 => self.write_vector(value),
            r::RB3D_DSTCACHE_CTLSTAT | r::ZB_ZCACHE_CTLSTAT | r::TX_INVALTAGS => {
                board.event(Event::Register { address, value })
            }
            r::ZB_ZPASS_DATA => board.event(Event::CountPixels),
            r::ZB_ZPASS_ADDR => board.event(Event::PixelCount {
                address: value & !3,
                // Drivers add up what the pipes write one after the other.
                is_first_pipe: self.register(r::SU_REG_DEST) & 1 != 0,
                swap: Swap::from_bits(self.register(r::ZB_DEPTHPITCH) >> 19),
            }),
            _ => {}
        }
    }

    /// Writes a component of the vector memory and goes on to the next one.
    /// Each part of the memory starts again at its end.
    fn write_vector(&mut self, value: u32) {
        let (vector, component) = self.vector;
        if let Some(place) = self.vectors.get_mut(vector) {
            let old = std::mem::replace(&mut place[component], value);
            if vector < INSTRUCTIONS && old != value {
                self.vertex_program = None;
            }
        }
        self.vector = match (component, vector) {
            (0..3, _) => (vector, component + 1),
            (_, 255) => (0, 0),
            (_, 767) => (FIRST_CONSTANT, 0),
            (_, 1030) => (FIRST_CLIP_PLANE, 0),
            _ => ((vector + 1) & 0x7ff, 0),
        };
    }

    fn start_primitive(&mut self, control: u32, board: &mut dyn Board) {
        if self.waiting.take().is_some() {
            board.event(Event::Broken(Broken::IncompletePrimitive));
        }
        let vertices = (control >> 16) as usize;
        let words = match control >> 4 & 3 {
            _ if control & 0xf == 0 => return,
            // Indices of 32 or 16 bits
            1 if control >> 11 & 1 != 0 => vertices,
            1 => vertices.div_ceil(2),
            3 => vertices * (self.register(r::VAP_VTX_SIZE) as usize & 0x7f),
            // As many as come before the register for the end
            0 => MAX_WAITING,
            _ => 0,
        };
        if words == 0 {
            self.draw(control, &[], board);
        } else {
            self.waiting = Some(Waiting {
                control,
                words,
                data: Vec::new(),
            });
        }
    }

    /// A word for the primitive that waits. Without one it is lost: that is
    /// what remains of primitives that draw nothing.
    fn data(&mut self, word: u32, board: &mut dyn Board) {
        if self.waits_for_vertices() {
            return;
        }
        if let Some(waiting) = &mut self.waiting {
            waiting.data.push(word);
        }
        if let Some(done) = self.waiting.take_if(|w| w.data.len() >= w.words) {
            self.draw(done.control, &done.data, board);
        }
    }

    fn draw(&mut self, control: u32, data: &[u32], board: &mut dyn Board) {
        let offset = self.register(r::RB3D_CMASK_OFFSET);
        if let Some(words) = self.cleared.at(offset)
            && let Some(fill) = clear(self, words)
        {
            self.cleared.remove(offset);
            board.spend(DRAW_WORK);
            board.event(event(fill));
        }
        let offset = self.register(r::ZB_ZMASK_OFFSET);
        if let Some(words) = self.cleared_depths.at(offset)
            && let Some(fill) = clear_depths(self, words)
        {
            self.cleared_depths.remove(offset);
            board.spend(DRAW_WORK);
            board.event(event(fill));
        }
        board.spend(DRAW_WORK + (control >> 16));
        let draw = describe(self, control, data, board);
        board.event(event(draw));
    }

    /// The value of a register between `FIRST` and `END`
    pub(crate) fn register(&self, address: u32) -> u32 {
        self.registers[index(address)]
    }

    pub(crate) fn float(&self, address: u32) -> f32 {
        f32::from_bits(self.register(address))
    }

    pub(crate) fn registers_from<const N: usize>(&self, address: u32) -> [u32; N] {
        let start = index(address);
        std::array::from_fn(|n| self.registers[start + n])
    }

    pub(crate) fn vector(&self, n: usize) -> [f32; 4] {
        self.vectors[n].map(f32::from_bits)
    }

    pub(crate) fn vertex_program(&mut self) -> Result<Arc<VertexProgram>, DecodeError> {
        if let Some(program) = &self.vertex_program {
            return program.clone();
        }
        let code = VertexCode {
            memory: &self.vectors[..INSTRUCTIONS],
            code_control: self.register(r::VAP_PVS_CODE_CNTL_0),
            flow_opcodes: self.register(r::VAP_PVS_FLOW_CNTL_OPC),
            flow_addresses: self.registers_from(r::VAP_PVS_FLOW_CNTL_ADDRS),
            flow_loops: self.registers_from(r::VAP_PVS_FLOW_CNTL_LOOP_INDEX),
        };
        let program = code.decode().map(Arc::new);
        self.vertex_program.insert(program).clone()
    }

    pub(crate) fn fragment_program(&mut self) -> Result<Arc<FragmentProgram>, DecodeError> {
        if let Some(program) = &self.fragment_program {
            return program.clone();
        }
        let code = FragmentCode {
            config: self.register(r::US_CONFIG),
            code_offset: self.register(r::US_CODE_OFFSET),
            code_addresses: self.registers_from(r::US_CODE_ADDR),
            textures: &self.registers_from(r::US_TEX_INST),
            color_addresses: &self.registers_from(r::US_ALU_RGB_ADDR),
            alpha_addresses: &self.registers_from(r::US_ALU_ALPHA_ADDR),
            color_instructions: &self.registers_from(r::US_ALU_RGB_INST),
            alpha_instructions: &self.registers_from(r::US_ALU_ALPHA_INST),
        };
        let program = code.decode().map(Arc::new);
        self.fragment_program.insert(program).clone()
    }
}

fn without_alias(address: u32) -> u32 {
    const VIEWPORT_BYTES: u32 = 6 * 4;
    match address.checked_sub(r::VAP_VPORT_ALIAS) {
        Some(offset) if offset < VIEWPORT_BYTES => r::VAP_VPORT_XSCALE + offset,
        _ => address,
    }
}

/// `VAP_VTX_NUM_ARRAYS`, then 8 pairs of arrays with 3 registers each
const VERTEX_ARRAY_REGISTERS: usize = 1 + 8 * 3;
