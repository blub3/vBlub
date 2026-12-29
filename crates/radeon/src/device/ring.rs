//! The command processor: where commands come from, and how the driver learns
//! how far they are (R5xx guide, chapter 5 and 11.1)
//!
//! Commands run at once when the driver writes the end of the ring, but only
//! so many in one go. [`Radeon::update`](super::Radeon::update) goes on.

use std::collections::VecDeque;

use vblub_state::{Reader, State, StateError, Writer};

use super::bank::Bank;
use super::memory::Memory;
use super::{Host, registers as r};
use crate::draw::Swap;

/// Work for one go. A unit is about a word of commands or four pixels.
const WORK: u32 = 1 << 21;

/// Words to read at a time
pub(super) const CHUNK: usize = 256;

/// Words that the processor may write itself while others wait. A driver that
/// looks how much room there is stays far below this.
const MAX_PUSHED: usize = 1 << 16;

#[derive(Debug)]
pub(super) struct Ring {
    /// `CP_RB_RPTR`: the next word to read
    pub read: u32,
    /// What the driver was told
    reported: u32,
    /// What is left for this go
    work: u32,
    /// Whether commands ran since the last time that all were done
    pub was_busy: bool,
    /// Commands that the processor wrote itself, and that have not run yet
    pushed: VecDeque<u32>,
    /// Memory for the microcode: the driver loads it, and that is all. Its
    /// words have 40 bits.
    microcode: Box<[[u32; 2]; 256]>,
}

impl Default for Ring {
    fn default() -> Self {
        Self {
            read: 0,
            reported: 0,
            work: 0,
            was_busy: false,
            pushed: VecDeque::new(),
            microcode: Box::new([[0; 2]; 256]),
        }
    }
}

impl Ring {
    pub fn start(&mut self) {
        self.work = WORK;
    }

    pub fn spend(&mut self, work: u32) {
        self.work = self.work.saturating_sub(work);
    }

    pub fn is_tired(&self) -> bool {
        self.work == 0
    }

    /// Takes a command that the processor writes itself. Returns whether there
    /// was room for it.
    pub fn push(&mut self, word: u32) -> bool {
        let has_room = self.pushed.len() < MAX_PUSHED;
        if has_room {
            self.pushed.push_back(word);
        }
        has_room
    }

    pub fn has_pushed(&self) -> bool {
        !self.pushed.is_empty()
    }

    pub fn take_pushed(&mut self) -> Option<u32> {
        let word = self.pushed.pop_front()?;
        self.spend(1);
        self.was_busy = true;
        Some(word)
    }

    /// Guess: the driver sees room for 64 words in an empty queue.
    pub fn room(&self) -> u32 {
        64 - self.pushed.len().min(64) as u32
    }

    /// Whether the ring has commands that the card may read
    pub fn has_commands(&self, bank: &Bank) -> bool {
        let mode = bank.get(r::CP_CSQ_CNTL) >> 28;
        // The other register, if one of its bits says so
        let alternative = bank.get(r::CP_CSQ_MODE);
        let on = if alternative & (1 << 31 | 1 << 29 | 1 << 27) != 0 {
            alternative >> 30 == 3
        } else {
            matches!(mode, 2 | 4 | 6 | 8)
        };
        let running = bank.get(r::CP_ME_CNTL) >> 30 & 1 != 0;
        on && running && self.read != bank.get(r::CP_RB_WPTR) & last_word(bank)
    }

    /// Reads commands without going past them. Returns their number.
    pub fn read_commands(
        &mut self,
        to: &mut [u32; CHUNK],
        bank: &Bank,
        memory: &Memory,
        host: &mut dyn Host,
    ) -> usize {
        let last = last_word(bank);
        let end = bank.get(r::CP_RB_WPTR) & last;
        self.read &= last;
        let end = if end < self.read { last + 1 } else { end };
        let count = (end - self.read).min(CHUNK as u32) as usize;
        let address = bank.get(r::CP_RB_BASE).wrapping_add(self.read * 4);
        memory.read_words(address, &mut to[..count], swap(bank), host);
        count
    }

    pub fn advance(&mut self, bank: &Bank) {
        self.read = (self.read + 1) & last_word(bank);
        self.spend(1);
        self.was_busy = true;
    }

    /// Writes how far the card has read to the place that the driver chose.
    pub fn report(&mut self, bank: &Bank, memory: &mut Memory, host: &mut dyn Host) {
        let no_update = bank.get(r::CP_RB_CNTL) >> 27 & 1 != 0;
        if self.read != self.reported && !no_update {
            let address = bank.get(r::CP_RB_RPTR_ADDR);
            let word = Swap::from_bits(address).word(self.read);
            memory.write(address & !3, &word.to_le_bytes(), host);
        }
        self.reported = self.read;
    }

    pub fn reset(&mut self) {
        self.read = 0;
        self.reported = 0;
        self.was_busy = false;
        self.pushed.clear();
    }

    pub fn microcode(&self, n: u32) -> [u32; 2] {
        self.microcode[n as usize % 256]
    }

    pub fn load_microcode(&mut self, n: u32, word: [u32; 2]) {
        self.microcode[n as usize % 256] = word;
    }
}

/// How to swap commands that come from the machine's memory
pub(super) fn swap(bank: &Bank) -> Swap {
    Swap::from_bits(bank.get(r::CP_RB_CNTL) >> 16)
}

/// The number of words in the ring, minus one
fn last_word(bank: &Bank) -> u32 {
    let size = (bank.get(r::CP_RB_CNTL) & 0x3f).clamp(2, 22);
    (2 << size) - 1
}

impl State for Ring {
    fn save(&self, to: &mut Writer) {
        let Self {
            read,
            reported,
            work: _,
            was_busy,
            pushed,
            microcode,
        } = self;
        to.section("radeon ring", 2, |to| {
            to.u32(*read);
            to.u32(*reported);
            to.bool(*was_busy);
            microcode.iter().for_each(|word| to.u32s(word));
            to.count(pushed.len());
            pushed.iter().for_each(|word| to.u32(*word));
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("radeon ring", 2, |from, version| {
            self.read = from.u32()?;
            from.check(self.read < 1 << 23, "read pointer of the ring")?;
            self.reported = from.u32()?;
            self.was_busy = from.bool()?;
            for word in self.microcode.iter_mut() {
                *word = from.u32s()?;
            }
            // Version 1 lost what had to wait.
            let count = match version {
                1 => 0,
                _ => from.count(MAX_PUSHED)?,
            };
            self.pushed = (0..count).map(|_| from.u32()).collect::<Result<_, _>>()?;
            Ok(())
        })
    }
}

/// A transfer by one of the DMA engines (R5xx guide, 5.7)
#[derive(Clone, Copy, Debug)]
pub(super) struct Transfer {
    pub from: u32,
    pub to: u32,
    pub command: u32,
}

impl Transfer {
    pub fn bytes(self) -> u32 {
        self.command & 0x1f_ffff
    }

    pub fn reads_registers(self) -> bool {
        self.command >> 26 & 1 != 0
    }

    pub fn writes_registers(self) -> bool {
        self.command >> 27 & 1 != 0
    }

    /// Distances from one word to the next. Guess: the bits stop the counting,
    /// as an ordinary copy has none of them set.
    pub fn steps(self) -> [u32; 2] {
        [28, 29].map(|bit| if self.command >> bit & 1 != 0 { 0 } else { 4 })
    }

    /// Both exchanges one after the other
    pub fn swap(self, word: u32) -> u32 {
        let [from, to] = [22, 24].map(|at| Swap::from_bits(self.command >> at));
        to.word(from.word(word))
    }

    /// Whether bytes are only copied from memory to memory
    pub fn is_plain(self) -> bool {
        self.command >> 22 & 0xff == 0
    }
}
