//! Command packets, "PM4" (R5xx guide, chapter 6)

use vblub_state::{Reader, StateError, Writer};

use super::{Board, Broken, Card, Event, ThreeD, restore_words, save_words};

/// Opcodes of type-3 packets for the 3D part (6.2.1; Mesa has the numbers of
/// those that the guide leaves out)
pub mod opcode {
    pub const NOP: u8 = 0x10;
    pub const DRAW_VBUF: u8 = 0x28;
    pub const DRAW_IMMD: u8 = 0x29;
    pub const DRAW_INDX: u8 = 0x2a;
    pub const LOAD_VBPNTR: u8 = 0x2f;
    pub const INDX_BUFFER: u8 = 0x33;
    pub const DRAW_VBUF_2: u8 = 0x34;
    pub const DRAW_IMMD_2: u8 = 0x35;
    pub const DRAW_INDX_2: u8 = 0x36;
    pub const CLEAR_HIZ: u8 = 0x37;
    /// Only Mesa names this one.
    pub const CLEAR_CMASK: u8 = 0x38;
    pub const CLEAR_ZMASK: u8 = 0x32;
    pub const DRAW_128: u8 = 0x39;
}

/// The main stream can start an indirect buffer, and that a second one.
pub(super) const MAX_DEPTH: usize = 2;
/// Header and as many words as a header can announce
const MAX_WORDS: usize = 1 + (1 << 14);
/// Words of an indirect buffer to read at a time
const CHUNK: usize = 1024;

/// The space of registers starts again behind this. (Guess: a header can go
/// further.)
const REGISTER_BYTES: u32 = 0x8000;

/// Collects words until something can be done.
#[derive(Debug, Default)]
pub(super) struct Packets {
    /// A packet that is only useful as a whole
    words: Vec<u32>,
    writes: Writes,
}

/// What is left of a packet that writes registers. Each word of it takes effect
/// at once.
#[derive(Clone, Copy, Debug, Default)]
struct Writes {
    address: u32,
    left: u32,
    /// Distance to the next register
    step: u32,
}

/// What a word leads to
enum Step {
    More,
    Write { address: u32, value: u32 },
    Packet(Vec<u32>),
}

/// Words in the packet that starts with this one
fn length(header: u32) -> usize {
    match header >> 30 {
        1 => 3,
        2 => 1,
        _ => (header >> 16 & 0x3fff) as usize + 2,
    }
}

impl Packets {
    fn push(&mut self, word: u32) -> Step {
        let writes = &mut self.writes;
        if writes.left > 0 {
            let address = writes.address;
            writes.address = (writes.address + writes.step) % REGISTER_BYTES;
            writes.left -= 1;
            return Step::Write {
                address,
                value: word,
            };
        }
        if self.words.is_empty() && word >> 30 == 0 {
            self.writes = Writes {
                address: (word & 0x1fff) * 4,
                left: length(word) as u32 - 1,
                step: if word >> 15 & 1 != 0 { 0 } else { 4 },
            };
            return Step::More;
        }
        self.words.push(word);
        if self.words.len() < length(self.words[0]) {
            return Step::More;
        }
        Step::Packet(std::mem::take(&mut self.words))
    }

    fn is_between_packets(&self) -> bool {
        self.words.is_empty() && self.writes.left == 0
    }

    /// Takes the memory of a finished packet for the next one.
    fn reuse(&mut self, mut packet: Vec<u32>) {
        if self.words.capacity() == 0 && packet.capacity() <= CHUNK {
            packet.clear();
            self.words = packet;
        }
    }

    pub fn save(&self, to: &mut Writer) {
        let Self { words, writes } = self;
        let Writes {
            address,
            left,
            step,
        } = *writes;
        save_words(words, to);
        to.u32s(&[address, left, step]);
    }

    pub fn restore(from: &mut Reader) -> Result<Self, StateError> {
        let words = restore_words(MAX_WORDS, from)?;
        if let Some(&header) = words.first() {
            from.check(words.len() < length(header), "length of a packet")?;
        }
        let [address, left, step] = from.u32s()?;
        let fine = address < REGISTER_BYTES && left < 1 << 15 && step <= 4;
        from.check(fine, "packet with registers")?;
        let writes = Writes {
            address,
            left,
            step,
        };
        Ok(Self { words, writes })
    }
}

/// An indirect buffer that is being executed
#[derive(Debug)]
pub(super) struct Buffer {
    /// Next word to read
    address: u32,
    /// Words left
    left: u32,
    packets: Packets,
}

impl Buffer {
    pub fn save(&self, to: &mut Writer) {
        let Self {
            address,
            left,
            packets,
        } = self;
        to.u32(*address);
        to.u32(*left);
        packets.save(to);
    }

    pub fn restore(from: &mut Reader) -> Result<Self, StateError> {
        Ok(Self {
            address: from.u32()?,
            left: from.u32()?,
            packets: Packets::restore(from)?,
        })
    }
}

/// Registers that a packet fills from memory
#[derive(Debug)]
pub(super) struct Fill {
    /// Next word to read
    source: u32,
    /// Words left
    left: u32,
    /// Register for the next word
    target: u32,
    /// Distance to the next register
    step: u32,
    /// Whether some registers were not of the 3D part
    strange: bool,
}

impl Fill {
    pub fn save(&self, to: &mut Writer) {
        let Self {
            source,
            left,
            target,
            step,
            strange,
        } = *self;
        to.u32s(&[source, left, target, step]);
        to.bool(strange);
    }

    pub fn restore(from: &mut Reader) -> Result<Self, StateError> {
        let [source, left, target, step] = from.u32s()?;
        from.check(
            target < REGISTER_BYTES && step <= 4,
            "registers from memory",
        )?;
        Ok(Self {
            source,
            left,
            target,
            step,
            strange: from.bool()?,
        })
    }
}

impl<T: ThreeD> Card<T> {
    /// Goes on with what is not finished, then runs commands of the main
    /// stream, with all buffers that they start. A command may be split between
    /// calls.
    ///
    /// Returns how many of the words it took. If the board pauses, these are not
    /// all, or [`is_running`](Self::is_running) tells that a buffer is not
    /// finished.
    pub fn run(&mut self, words: &[u32], board: &mut dyn Board) -> usize {
        self.resume(board);
        for (n, &word) in words.iter().enumerate() {
            if self.is_running() || board.paused() {
                return n;
            }
            self.push(word, board);
            self.resume(board);
        }
        words.len()
    }

    /// Takes a word of the main stream. Buffers must be finished before the
    /// next one.
    fn push(&mut self, word: u32, board: &mut dyn Board) {
        match self.packets.push(word) {
            Step::More => {}
            Step::Write { address, value } => self.write(address, value, board),
            Step::Packet(packet) => {
                self.execute(&packet, board);
                self.packets.reuse(packet);
            }
        }
    }

    /// Whether a buffer is not finished
    pub fn is_running(&self) -> bool {
        self.fill.is_some() || !self.running.is_empty()
    }

    pub(super) fn start_buffer(&mut self, [address, left]: [u32; 2], board: &mut dyn Board) {
        if self.running.len() >= MAX_DEPTH {
            return board.event(Event::Broken(Broken::NestedBuffers));
        }
        self.running.push(Buffer {
            address,
            left,
            packets: Packets::default(),
        });
    }

    /// Goes on with buffers, until all are finished or the board pauses.
    pub fn resume(&mut self, board: &mut dyn Board) {
        let mut chunk = [0; CHUNK];
        while self.is_running() {
            if board.paused() {
                return;
            }
            if let Some(fill) = &self.fill {
                let words = &mut chunk[..fill.left.min(CHUNK as u32) as usize];
                board.read_commands(fill.source, words);
                self.fill_registers(words, board);
                continue;
            }
            let Some(buffer) = self.running.last() else {
                return;
            };
            if buffer.left == 0 {
                if !buffer.packets.is_between_packets() {
                    board.event(Event::Broken(Broken::IncompletePacket));
                }
                self.running.pop();
                continue;
            }
            let words = &mut chunk[..buffer.left.min(CHUNK as u32) as usize];
            board.read_commands(buffer.address, words);
            self.run_chunk(words, board);
        }
    }

    /// Writes words to registers, until there are none left or the board pauses.
    fn fill_registers(&mut self, words: &[u32], board: &mut dyn Board) {
        for &word in words {
            let Some(fill) = &mut self.fill else {
                return;
            };
            let target = fill.target;
            fill.source = fill.source.wrapping_add(4);
            fill.left -= 1;
            fill.target = (target + fill.step) % REGISTER_BYTES;
            // Only for the 3D part: other registers could start more work.
            if T::has(target) {
                self.write(target, word, board);
            } else {
                fill.strange = true;
            }
            if board.paused() {
                break;
            }
        }
        if let Some(fill) = self.fill.take_if(|fill| fill.left == 0)
            && fill.strange
        {
            board.event(Event::Broken(Broken::IndexTarget));
        }
    }

    /// Executes words of the innermost buffer, until something else has to be
    /// done first or the board pauses.
    fn run_chunk(&mut self, words: &[u32], board: &mut dyn Board) {
        let depth = self.running.len();
        for &word in words {
            let Some(buffer) = self.running.last_mut() else {
                return;
            };
            buffer.address = buffer.address.wrapping_add(4);
            buffer.left -= 1;
            match buffer.packets.push(word) {
                Step::More => continue,
                Step::Write { address, value } => self.write(address, value, board),
                Step::Packet(packet) => {
                    self.execute(&packet, board);
                    if let Some(buffer) = self.running.get_mut(depth - 1) {
                        buffer.packets.reuse(packet);
                    }
                }
            }
            if self.running.len() != depth || self.fill.is_some() || board.paused() {
                return;
            }
        }
    }

    fn execute(&mut self, packet: &[u32], board: &mut dyn Board) {
        let Some((&header, body)) = packet.split_first() else {
            return;
        };
        match header >> 30 {
            1 => {
                for (shift, &value) in [0, 11].into_iter().zip(body) {
                    self.write((header >> shift & 0x7ff) * 4, value, board);
                }
            }
            // Those of type 0 do not get here.
            0 | 2 => {}
            _ => self.execute_operation((header >> 8) as u8, body, board),
        }
    }

    fn execute_operation(&mut self, opcode: u8, body: &[u32], board: &mut dyn Board) {
        match (opcode, body) {
            (opcode::NOP, _) => {}
            (opcode::INDX_BUFFER, &[target, base, size, ..]) => {
                let same = target >> 31 != 0;
                let skip = target >> 16 & 7;
                self.buffers[1] = [base & !3, size & 0x007f_ffff];
                let [base, size] = self.buffers[1];
                if self.fill.is_some() {
                    return board.event(Event::Broken(Broken::NestedBuffers));
                }
                // The size includes the skipped words.
                let left = size.saturating_sub(skip);
                self.fill = (left > 0).then_some(Fill {
                    source: base.wrapping_add(skip * 4),
                    left,
                    target: (target & 0x1fff) * 4,
                    step: if same { 0 } else { 4 },
                    strange: false,
                });
            }
            (opcode::INDX_BUFFER, _) => board.event(Event::Broken(Broken::ShortPacket { opcode })),
            _ if self.chip.execute(opcode, body, board) => {}
            _ => board.event(Event::Packet {
                opcode,
                body: body.to_vec(),
            }),
        }
    }
}
