//! Saving a whole machine and getting it back.
//!
//! A saved machine is `vBlubMac`, the length of the state (32 bits,
//! little-endian), the state as `vblub-state` describes it, and the contents of
//! RAM, ROM and the graphics card. These come in chunks of 1 MB. Each starts with
//! one bit for every page of 4 KB, the lowest first, that tells whether the
//! page contains anything but zeros. Those pages follow, then the CRC-32 of the
//! chunk.

use crate::{Clock, Machine};
use std::{
    error::Error,
    fmt,
    io::{self, Read, Write},
    sync::atomic::Ordering,
};
use vblub_ppc::{Bus, Ram, Reservation};
use vblub_state::{Problem, Reader, State, StateError, Writer, crc32};

const MAGIC: [u8; 8] = *b"vBlubMac";
const PAGE: usize = 4096;
const PAGES_PER_CHUNK: usize = 256;
const CHUNK: usize = PAGE * PAGES_PER_CHUNK;
/// Bytes with one bit per page
const MAP: usize = PAGES_PER_CHUNK / 8;
/// The largest state. A file can claim any length, and this much is read before anything
/// else about it is checked. An ordinary state has less than 1 MB, but what the guest did
/// not fetch yet is in there, too:
///
/// - 134 MB if it asked the disc drive for as much as one command can
/// - 33 MB of vertices that a Radeon waits with
/// - 16 MB for the largest ROM of a card
///
/// All else has less than 10 MB together. Only the text for the serial ports has no end,
/// so a machine with too much of it cannot be saved, instead of never opening again.
const MAX_STATE: u32 = 256 << 20;

/// Why a machine could not be restored
#[derive(Debug)]
pub enum RestoreError {
    /// The host could not read it.
    Io(io::Error),
    /// It is damaged, or belongs to a different machine.
    State(StateError),
}

impl fmt::Display for RestoreError {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        match self {
            Self::Io(error) => write!(f, "reading failed: {error}"),
            Self::State(error) => error.fmt(f),
        }
    }
}

impl Error for RestoreError {}

impl From<StateError> for RestoreError {
    fn from(error: StateError) -> Self {
        Self::State(error)
    }
}

impl From<io::Error> for RestoreError {
    fn from(error: io::Error) -> Self {
        if error.kind() == io::ErrorKind::UnexpectedEof {
            return Self::State(outside_sections(Problem::TooShort));
        }
        Self::Io(error)
    }
}

fn outside_sections(problem: Problem) -> StateError {
    StateError {
        section: "",
        problem,
    }
}

/// The machine without the contents of its memories
struct Parts<'a>(&'a mut Machine);

impl State for Parts<'_> {
    fn save(&self, to: &mut Writer) {
        let Machine {
            cpu,
            board,
            clock:
                Clock {
                    // The same as that of the board
                    now: _,
                    instructions,
                    instructions_per_tick: _,
                },
            second,
            // It only remembers what it can find again.
            translator: _,
            colleague: _,
        } = &*self.0;
        // One processor is still saved as in the first version.
        let version = if second.is_some() { 2 } else { 1 };
        to.section("machine", version, |to| {
            cpu.save(to);
            to.u32(*instructions);
            if let Some(second) = second {
                second.save(to);
                to.u32(board.resets());
            }
            board.save(to);
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        let machine = &mut *self.0;
        from.section("machine", 2, |from, version| {
            let has_second = machine.second.is_some();
            from.check_same((version == 2) == has_second, "number of processors")?;
            machine.cpu.restore(from)?;
            let clock = &mut machine.clock;
            clock.instructions = from.u32()?;
            let inside_tick = clock.instructions < clock.instructions_per_tick.get();
            from.check(inside_tick, "instructions since the last tick")?;
            if let Some(second) = &mut machine.second {
                second.restore(from)?;
                let resets = from.u32()?;
                from.check(resets < 4, "processors to reset")?;
                machine.board.set_resets(resets);
            }
            machine.board.restore(from)?;
            machine.clock.now = machine.board.now();
            Ok(())
        })
    }
}

impl Machine {
    /// Waits until the drives have written everything that the guest wanted so
    /// far. Until then, their images can still change while the machine does
    /// not run.
    pub fn flush_drives(&mut self) -> io::Result<()> {
        self.board.flush_drives()
    }

    /// Writes everything that [`restore`](Self::restore) needs, except the
    /// contents of the drives. Their images are flushed, and have to be kept as
    /// they are now, together with this. To be called between two calls of
    /// [`run`](Self::run).
    ///
    /// `to` gets large pieces and needs no buffer.
    pub fn save(&mut self, to: &mut impl Write) -> io::Result<()> {
        self.board.flush_drives()?;
        self.board.settle_graphics();
        // The restored machine starts without translated code and translations
        // too. So there is nothing left that one processor could tell the other.
        self.clear_translators();
        self.board.take_notices();
        if self.colleague.is_some() {
            // The counters are not saved. The guest has to expect that a reservation
            // gets lost.
            self.cpu.reservation = Reservation::NONE;
            if let Some(second) = &mut self.second {
                second.cpu.reservation = Reservation::NONE;
            }
        }
        let state = vblub_state::save(&Parts(self));
        let length = u32::try_from(state.len()).ok();
        let length = length.filter(|length| *length <= MAX_STATE);
        let length = length.ok_or_else(|| io::Error::other("the state is too large"))?;
        to.write_all(&MAGIC)?;
        to.write_all(&length.to_le_bytes())?;
        to.write_all(&state)?;
        for (memory, bytes) in self.board.memories() {
            save_memory(memory, bytes, to)?;
        }
        Ok(())
    }

    /// Turns this machine into the one that was saved. It needs the same size of
    /// RAM, as many processors, and drives in the same places, with the contents they had then. Its
    /// firmware is replaced, and whether it translates code does not matter.
    ///
    /// This consumes the machine because one that is restored in part must not
    /// run. Reads exactly what `save` wrote; `from` gets large requests and
    /// needs no buffer.
    ///
    /// Keys that were held stay pressed: see [`Keyboard::release_all`].
    ///
    /// [`Keyboard::release_all`]: crate::Keyboard::release_all
    pub fn restore(mut self, from: &mut impl Read) -> Result<Self, RestoreError> {
        let mut magic = [0; MAGIC.len()];
        from.read_exact(&mut magic)?;
        if magic != MAGIC {
            return Err(outside_sections(Problem::NotAState).into());
        }
        let mut length = [0; 4];
        from.read_exact(&mut length)?;
        let length = u32::from_le_bytes(length);
        if length > MAX_STATE {
            return Err(outside_sections(Problem::Invalid("length of the state")).into());
        }
        // A damaged length must not reserve memory.
        let mut state = Vec::new();
        let mut contents = from.take(length.into());
        contents.read_to_end(&mut state)?;
        vblub_state::restore(&mut Parts(&mut self), &state)?;
        for (memory, bytes) in self.board.memories() {
            restore_memory(memory, bytes, from)?;
        }
        self.clear_translators();
        Ok(self)
    }

    fn clear_translators(&mut self) {
        let second = self.second.as_mut().and_then(|s| s.translator.as_mut());
        for translator in self.translator.iter_mut().chain(second) {
            translator.clear();
        }
    }
}

/// The page at `start`, whose bytes are in the order of their addresses. The
/// last page of a RAM of unusual size is copied, and filled up with zeros.
fn read_page(memory: &Ram, start: usize, bytes: u32) -> [u8; PAGE] {
    let mut data = [0; PAGE];
    let cells = data.as_chunks_mut().0.iter_mut();
    if let Some(page) = memory.page(start as u32) {
        for (data, cell) in cells.zip(page) {
            *data = cell.load(Ordering::Relaxed).to_ne_bytes();
        }
    } else {
        for (data, address) in cells.zip((start as u32..bytes).step_by(8)) {
            *data = memory
                .read_u64(address)
                .expect("the cell exists")
                .to_be_bytes();
        }
    }
    data
}

fn save_memory(memory: &Ram, bytes: u32, to: &mut impl Write) -> io::Result<()> {
    let mut chunk = Vec::with_capacity(MAP + CHUNK + 4);
    for start in (0..bytes as usize).step_by(CHUNK) {
        chunk.clear();
        chunk.resize(MAP, 0);
        let pages = (start..bytes as usize).step_by(PAGE);
        for (page, start) in pages.take(PAGES_PER_CHUNK).enumerate() {
            let data = read_page(memory, start, bytes);
            if data != [0; PAGE] {
                chunk[page / 8] |= 1 << (page % 8);
                chunk.extend(data);
            }
        }
        chunk.extend(crc32(&chunk).to_le_bytes());
        to.write_all(&chunk)?;
    }
    Ok(())
}

fn restore_memory(memory: &Ram, bytes: u32, from: &mut impl Read) -> Result<(), RestoreError> {
    let mut chunk = Vec::with_capacity(MAP + CHUNK);
    for start in (0..bytes as usize).step_by(CHUNK) {
        chunk.clear();
        chunk.resize(MAP, 0);
        from.read_exact(&mut chunk)?;
        let map: [u8; MAP] = chunk[..].try_into().expect("the length is the same");
        let used: u32 = map.iter().map(|byte| byte.count_ones()).sum();
        chunk.resize(MAP + used as usize * PAGE, 0);
        from.read_exact(&mut chunk[MAP..])?;
        let mut checksum = [0; 4];
        from.read_exact(&mut checksum)?;
        if checksum != crc32(&chunk).to_le_bytes() {
            return Err(outside_sections(Problem::Damaged).into());
        }
        let mut contents = chunk[MAP..].as_chunks::<PAGE>().0.iter();
        let pages = (start..bytes as usize).step_by(PAGE);
        for (page, start) in pages.take(PAGES_PER_CHUNK).enumerate() {
            let is_used = map[page / 8] >> (page % 8) & 1 != 0;
            let new = if is_used { contents.next() } else { None };
            let new = new.unwrap_or(&[0; PAGE]);
            // Most of a new machine is right already.
            if read_page(memory, start, bytes) == *new {
                continue;
            }
            let addresses = (start as u32..bytes).step_by(8);
            for (address, cell) in addresses.zip(new.as_chunks().0) {
                let value = u64::from_be_bytes(*cell);
                memory.write_u64(address, value).expect("the cell exists");
            }
        }
    }
    Ok(())
}
