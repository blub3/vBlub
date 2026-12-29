//! The command processor, and what it needs from the 3D part of a chip.
//!
//! [`Card`] takes command words and register writes and turns them into
//! [`Event`]s, each of which goes to the [`Board`] at once, before the next
//! command is looked at. So the board's memory is, during a draw, as the
//! commands before it left it.

use std::ops::RangeInclusive;

use vblub_state::{Reader, State, StateError, Writer};

use crate::draw::{Draw, DrawError, Swap};

mod packets;

pub(crate) use packets::opcode;

use packets::{Buffer, Fill, MAX_DEPTH, Packets};

/// Units of [`Board::spend`] for a draw, without its vertices and pixels. So the
/// device does up to 16 in one go. While it does, nobody else gets at the
/// machine's devices, and the sound would have gaps after a few hundredths of a
/// second.
pub(crate) const DRAW_WORK: u32 = 1 << 17;

/// What the card needs from the board it sits on
pub trait Board {
    /// Copies bytes from an address of the card's own address space, into which
    /// both its memory and the host's are mapped. Bytes that do not exist must
    /// read as zero.
    fn read(&mut self, address: u32, to: &mut [u8]);

    /// Reads commands or indices, swapped as `CP_RB_CNTL` demands.
    fn read_commands(&mut self, address: u32, to: &mut [u32]) {
        for (n, word) in to.iter_mut().enumerate() {
            let mut bytes = [0; 4];
            self.read(address.wrapping_add(n as u32 * 4), &mut bytes);
            *word = u32::from_le_bytes(bytes);
        }
    }

    /// Reads words of vertices. `swap` is only for those outside the card's memory.
    /// That is a guess, as for the targets of draws: ATI's driver for Mac OS X
    /// asks for it, but has the right order in the card's memory.
    fn read_vertices(&mut self, address: u32, to: &mut [u32], swap: Swap) {
        for (n, word) in to.iter_mut().enumerate() {
            let mut bytes = [0; 4];
            self.read(address.wrapping_add(n as u32 * 4), &mut bytes);
            *word = swap.word(u32::from_le_bytes(bytes));
        }
    }

    /// Reads the vertices with these numbers: for each, the words of all arrays one
    /// after the other. Recordings have a piece for each vertex and array, so whoever
    /// reads more at once must not be asked by one.
    fn read_arrays(&mut self, arrays: &[Array], numbers: &[u32], to: &mut [u32], swap: Swap) {
        let mut left = to;
        for &number in numbers {
            for array in arrays {
                let (words, rest) = left.split_at_mut(array.words as usize);
                self.read_vertices(array.address_of(number), words, swap);
                left = rest;
            }
        }
    }

    /// Whether there is memory for the vertices with these numbers in all arrays. What
    /// does not exist would read as zero, and nobody would know why a picture is wrong.
    fn has_arrays(&mut self, _arrays: &[Array], _numbers: RangeInclusive<u32>) -> bool {
        true
    }

    /// Whether to stop between two commands of a buffer. The card goes on with
    /// [`Card::resume`].
    fn paused(&mut self) -> bool {
        false
    }

    /// Learns about work that does not show in what the card reads. A unit is
    /// about as much as a word of commands.
    fn spend(&mut self, _work: u32) {}

    /// What was copied into the card's memory since the last call, for a
    /// recording: addresses and bytes
    fn take_copies(&mut self) -> Vec<(u32, Vec<u8>)> {
        Vec::new()
    }

    fn event(&mut self, event: Event);
}

/// Where a part of each vertex is
#[derive(Clone, Copy, Debug)]
pub struct Array {
    pub address: u32,
    /// For each vertex
    pub words: u32,
    /// Words from one vertex to the next
    pub stride: u32,
}

impl Array {
    pub fn address_of(&self, vertex: u32) -> u32 {
        let offset = vertex.wrapping_mul(self.stride * 4);
        self.address.wrapping_add(offset)
    }

    /// The first byte of the vertices with these numbers, and how many there are up to
    /// the last one. The first may be behind all addresses.
    pub fn bytes(&self, numbers: &RangeInclusive<u32>) -> (u64, u64) {
        let [first, last] = [numbers.start(), numbers.end()].map(|n| u64::from(*n));
        let stride = u64::from(self.stride) * 4;
        let start = u64::from(self.address) + first * stride;
        let size = last.saturating_sub(first) * stride + u64::from(self.words) * 4;
        (start, size)
    }
}

/// Something for the board to do, or to report
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Draw(Box<Draw>),
    /// The commands ask for a draw that we cannot describe. Nothing else is
    /// affected: the card goes on with the next command.
    Undrawable(DrawError),
    /// A write to a register that is not part of the 3D state, or that also
    /// does something: ends of rendering and cache flushes
    Register {
        address: u32,
        value: u32,
    },
    /// To count from zero the pixels that are drawn from now on
    CountPixels,
    /// To write their number to this address
    PixelCount {
        address: u32,
        /// Whether the first pipe has to do so, which has all pixels here. The
        /// others got none.
        is_first_pipe: bool,
        /// If the address is outside the card's memory. Guess: the same as for
        /// depths. Mac OS X expects numbers like the processor writes them.
        swap: Swap,
    },
    /// A command that is not for the 3D part, or that we do not know
    Packet {
        opcode: u8,
        body: Vec<u32>,
    },
    /// Commands that cannot be right
    Broken(Broken),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Broken {
    /// An indirect buffer ends within a command.
    IncompletePacket,
    /// The next primitive starts before the last one has all its vertices.
    IncompletePrimitive,
    /// Indirect buffers start each other more deeply than the card can.
    NestedBuffers,
    /// Indices go to registers outside the 3D part.
    IndexTarget,
    /// A command is shorter than it must be.
    ShortPacket { opcode: u8 },
}

impl Broken {
    pub fn name(self) -> &'static str {
        match self {
            Self::IncompletePacket => "a buffer that ends within a command",
            Self::IncompletePrimitive => "a primitive without all its vertices",
            Self::NestedBuffers => "buffers that start each other too deeply",
            Self::IndexTarget => "indices for registers outside the 3D part",
            Self::ShortPacket { .. } => "a command that is too short",
        }
    }
}

/// The 3D part of a chip: its registers, and what the commands for it mean
pub trait ThreeD: Default {
    /// Stands for the kind of the 3D part in recordings.
    const NUMBER: u8;

    /// Whether a register is one of its own
    fn has(address: u32) -> bool;

    /// The value of a register, or nothing if the board has to know it
    fn read(&self, address: u32) -> Option<u32>;

    /// Writes a register, or passes it on to the board.
    fn write(&mut self, address: u32, value: u32, board: &mut dyn Board);

    /// Executes a command. Returns whether it is one for the 3D part.
    fn execute(&mut self, opcode: u8, body: &[u32], board: &mut dyn Board) -> bool;

    /// Forgets a primitive that is not complete.
    fn abort(&mut self);

    /// Saves the whole card. The oldest states mix both parts.
    fn save(card: &Card<Self>, to: &mut Writer);

    fn restore(card: &mut Card<Self>, from: &mut Reader) -> Result<(), StateError>;
}

/// The command processor, which is the same in all chips, and a 3D part
#[derive(Debug, Default)]
pub struct Card<T> {
    pub(crate) chip: T,
    /// Commands from the main stream
    packets: Packets,
    /// Address and size of both indirect buffers
    buffers: [[u32; 2]; 2],
    /// Buffers that are not finished. Each was started by the one before it.
    running: Vec<Buffer>,
    /// What comes before them
    fill: Option<Fill>,
}

pub const CP_IB2_BASE: u32 = 0x0730;
pub const CP_IB2_BUFSZ: u32 = 0x0734;
pub const CP_IB_BASE: u32 = 0x0738;
pub const CP_IB_BUFSZ: u32 = 0x073c;

impl<T: ThreeD> Card<T> {
    /// The value of a register of the 3D part, or nothing if the board has to
    /// know it
    pub fn read_register(&self, address: u32) -> Option<u32> {
        let address = address & !3;
        match address {
            CP_IB_BASE => Some(self.buffers[0][0]),
            CP_IB_BUFSZ => Some(self.buffers[0][1]),
            CP_IB2_BASE => Some(self.buffers[1][0]),
            CP_IB2_BUFSZ => Some(self.buffers[1][1]),
            _ => self.chip.read(address),
        }
    }

    /// Writes a register, as the host does it directly. If that starts a buffer
    /// of commands, they run.
    pub fn write_register(&mut self, address: u32, value: u32, board: &mut dyn Board) {
        self.write(address, value, board);
        self.resume(board);
    }

    /// Writes a register. A buffer that this starts still has to run.
    fn write(&mut self, address: u32, value: u32, board: &mut dyn Board) {
        let address = address & !3;
        match address {
            CP_IB_BASE => self.buffers[0][0] = value & !3,
            CP_IB2_BASE => self.buffers[1][0] = value & !3,
            CP_IB_BUFSZ | CP_IB2_BUFSZ => {
                let n = usize::from(address == CP_IB2_BUFSZ);
                self.buffers[n][1] = value & 0x007f_ffff;
                self.start_buffer(self.buffers[n], board);
            }
            _ => self.chip.write(address, value, board),
        }
    }

    /// Forgets commands and primitives that are not complete.
    pub(crate) fn abort(&mut self) {
        self.packets = Packets::default();
        self.running.clear();
        self.fill = None;
        self.chip.abort();
    }
}

impl<T: ThreeD> State for Card<T> {
    fn save(&self, to: &mut Writer) {
        T::save(self, to);
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        T::restore(self, from)
    }
}

/// For the saved states of the chips
impl<T> Card<T> {
    pub(crate) fn save_packets(&self, to: &mut Writer) {
        self.packets.save(to);
        self.buffers.iter().for_each(|buffer| to.u32s(buffer));
    }

    pub(crate) fn restore_packets(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.packets = Packets::restore(from)?;
        for buffer in &mut self.buffers {
            *buffer = from.u32s()?;
        }
        Ok(())
    }

    pub(crate) fn save_buffers(&self, to: &mut Writer) {
        to.count(self.running.len());
        self.running.iter().for_each(|buffer| buffer.save(to));
        to.option(self.fill.as_ref(), |to, fill| fill.save(to));
    }

    /// Old states can lack both or the second part.
    pub(crate) fn restore_buffers(
        &mut self,
        from: &mut Reader,
        [has_running, has_fill]: [bool; 2],
    ) -> Result<(), StateError> {
        let running = if has_running {
            from.count(MAX_DEPTH)?
        } else {
            0
        };
        self.running.clear();
        for _ in 0..running {
            self.running.push(Buffer::restore(from)?);
        }
        self.fill = if has_fill {
            from.option(Fill::restore)?
        } else {
            None
        };
        Ok(())
    }
}

pub(crate) fn save_words(words: &[u32], to: &mut Writer) {
    to.count(words.len());
    words.iter().for_each(|word| to.u32(*word));
}

pub(crate) fn restore_words(max: usize, from: &mut Reader) -> Result<Vec<u32>, StateError> {
    // Without reserving memory, as the number may be wrong
    (0..from.count(max)?).map(|_| from.u32()).collect()
}
