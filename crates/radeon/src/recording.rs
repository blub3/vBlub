//! Records what goes into a [`Card`] and replays it without the machine around
//! it, to find out why something is drawn wrong.
//!
//! A recording holds the state of the card at its start, then in their order
//! the commands, the register writes, everything that the card read from
//! memory, what was copied into the card's memory, and the contents of textures
//! when a draw needs them. The latter come from the memory of the card, so they
//! lack what the draws change there if nobody draws. It is saved in the format of [`vblub_state`], whose sections have versions.

use std::collections::BTreeMap;
use std::error::Error;
use std::fmt;
use std::ops::RangeInclusive;

use vblub_state::{Reader, State, StateError, Writer};

use crate::card::{Array, Board, Card, Event, ThreeD, restore_words, save_words};
use crate::draw::{Swap, Texture};
use crate::r200::R200;
use crate::r300::R300;
use crate::spirv::TEXTURE_UNITS;

/// Larger textures are not recorded. The largest that a card with 128 MB can
/// sensibly use have 32 MB.
const MAX_TEXTURE_BYTES: u64 = 1 << 26;

#[derive(Clone, Debug, PartialEq)]
enum Entry {
    Commands(Vec<u32>),
    Register {
        address: u32,
        value: u32,
    },
    Read {
        address: u32,
        bytes: Vec<u8>,
    },
    /// Commands or vertices, after bytes were swapped
    ReadWords {
        address: u32,
        words: Vec<u32>,
    },
    /// A draw, with the textures whose contents are new
    Draw(Vec<Contents>),
    /// The board wanted a break. Before that and since the last entry, the card has
    /// asked this often and got none. Without this number, a replay would pause at
    /// the first question. Commands in between that neither read nor draw would run
    /// after the pause, and what comes next would not fit.
    Pause(u32),
    /// Copies into the card's memory before the next event
    Copies(Vec<Contents>),
}

#[derive(Clone, Debug, PartialEq)]
struct Contents {
    address: u32,
    bytes: Vec<u8>,
}

/// What a [`Recorder`] recorded
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Recording {
    /// [`ThreeD::NUMBER`]
    kind: u8,
    /// The card's state at the start
    card: Vec<u8>,
    entries: Vec<Entry>,
}

/// Stands between a card and whoever drives it.
pub struct Recorder {
    recording: Recording,
    /// Where the last contents of a texture are: the entry and the place in it,
    /// by address and size
    textures: BTreeMap<(u32, usize), (usize, usize)>,
    /// Memory that the entries need, roughly
    bytes: usize,
    /// How often the board wanted no break since the last entry
    asked: u32,
}

impl Recorder {
    /// Starts a recording at the card's current state.
    pub fn new<T: ThreeD>(card: &Card<T>) -> Self {
        Self {
            recording: Recording {
                kind: T::NUMBER,
                card: vblub_state::save(card),
                entries: Vec::new(),
            },
            textures: BTreeMap::new(),
            bytes: 0,
            asked: 0,
        }
    }

    /// How much memory the recording needs, roughly
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    fn add(&mut self, entry: Entry) {
        let contents = match &entry {
            Entry::Commands(words) | Entry::ReadWords { words, .. } => words.len() * 4,
            Entry::Read { bytes, .. } => bytes.len(),
            Entry::Draw(all) | Entry::Copies(all) => {
                let one = |contents: &Contents| size_of::<Contents>() + contents.bytes.len();
                all.iter().map(one).sum()
            }
            Entry::Register { .. } | Entry::Pause(_) => 0,
        };
        self.bytes += size_of::<Entry>() + contents;
        self.recording.entries.push(entry);
        self.asked = 0;
    }

    /// Like [`Card::run`]
    pub fn run<T: ThreeD>(
        &mut self,
        card: &mut Card<T>,
        words: &[u32],
        board: &mut dyn Board,
    ) -> usize {
        self.add(Entry::Commands(words.to_vec()));
        card.run(words, &mut Observed { to: self, board })
    }

    /// Like [`Card::write_register`]
    pub fn write_register<T: ThreeD>(
        &mut self,
        card: &mut Card<T>,
        address: u32,
        value: u32,
        board: &mut dyn Board,
    ) {
        self.add(Entry::Register { address, value });
        card.write_register(address, value, &mut Observed { to: self, board });
    }

    pub fn finish(self) -> Recording {
        self.recording
    }

    /// Adds a draw with the contents of its textures, unless they are the same
    /// as before.
    fn draw(&mut self, textures: &[Texture], board: &mut dyn Board) {
        let entries = &self.recording.entries;
        let mut new = Vec::new();
        for texture in textures {
            let size = texture.size();
            if size > MAX_TEXTURE_BYTES {
                continue;
            }
            let address = texture.address;
            let mut bytes = vec![0; size as usize];
            board.read(address, &mut bytes);
            let key = (address, bytes.len());
            let last = self.textures.get(&key);
            let last = last.and_then(|&(entry, n)| match entries.get(entry) {
                Some(Entry::Draw(textures)) => textures.get(n),
                // This draw, which is not among the entries yet
                _ => new.get(n),
            });
            if last.is_none_or(|last: &Contents| last.bytes != bytes) {
                self.textures.insert(key, (entries.len(), new.len()));
                new.push(Contents { address, bytes });
            }
        }
        self.add(Entry::Draw(new));
    }
}

/// A board that also writes down what the card reads from it
struct Observed<'a> {
    to: &'a mut Recorder,
    board: &'a mut dyn Board,
}

impl Observed<'_> {
    fn read_words(&mut self, address: u32, words: &[u32]) {
        let words = words.to_vec();
        self.to.add(Entry::ReadWords { address, words });
    }
}

impl Board for Observed<'_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        self.board.read(address, to);
        let bytes = to.to_vec();
        let entry = Entry::Read { address, bytes };
        self.to.add(entry);
    }

    fn read_commands(&mut self, address: u32, to: &mut [u32]) {
        self.board.read_commands(address, to);
        self.read_words(address, to);
    }

    fn read_vertices(&mut self, address: u32, to: &mut [u32], swap: Swap) {
        self.board.read_vertices(address, to, swap);
        self.read_words(address, to);
    }

    fn has_arrays(&mut self, arrays: &[Array], numbers: RangeInclusive<u32>) -> bool {
        self.board.has_arrays(arrays, numbers)
    }

    fn paused(&mut self) -> bool {
        let paused = self.board.paused();
        if paused {
            self.to.add(Entry::Pause(self.to.asked));
        } else {
            self.to.asked += 1;
        }
        paused
    }

    fn spend(&mut self, work: u32) {
        self.board.spend(work);
    }

    fn event(&mut self, event: Event) {
        let copies = self.board.take_copies();
        if !copies.is_empty() {
            let copies = copies.into_iter();
            let copies = copies.map(|(address, bytes)| Contents { address, bytes });
            self.to.add(Entry::Copies(copies.collect()));
        }
        if let Event::Draw(draw) = &event {
            self.to.draw(&draw.textures, self.board);
        }
        self.board.event(event);
    }
}

/// Why a recording cannot be replayed
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReplayError {
    /// The state of the card in it cannot be restored.
    State(StateError),
    /// The card did not read or draw what it had while recording. So it works
    /// differently than the version that recorded this, or the recording is from
    /// before version 5 and does not say where the board wanted a break. The rest
    /// was not replayed.
    Diverged {
        /// Number of the entry where this happened
        entry: usize,
        /// How many entries the recording has
        count: usize,
    },
}

impl fmt::Display for ReplayError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::State(error) => write!(f, "state of the card: {error}"),
            Self::Diverged { entry, count } => write!(
                f,
                "the card does something else at entry {entry} of {count}; the rest was not replayed"
            ),
        }
    }
}

impl Error for ReplayError {}

/// Contents of the memory while a recording is replayed
#[derive(Debug, Default)]
pub struct Textures<'a> {
    contents: BTreeMap<(u32, u64), &'a [u8]>,
    copies: &'a [Contents],
}

impl Textures<'_> {
    /// The bytes from the address of the texture on, unless it was too large
    /// to be recorded
    pub fn get(&self, texture: &Texture) -> Option<&[u8]> {
        let key = (texture.address, texture.size());
        self.contents.get(&key).copied()
    }

    /// What was copied into the card's memory since the last event, in this
    /// order: addresses and bytes
    pub fn copies(&self) -> impl Iterator<Item = (u32, &[u8])> {
        self.copies.iter().map(|copy| (copy.address, &*copy.bytes))
    }
}

impl Recording {
    /// The contents of a file with this recording
    pub fn to_bytes(&self) -> Vec<u8> {
        vblub_state::save(self)
    }

    pub fn from_bytes(bytes: &[u8]) -> Result<Self, StateError> {
        let mut recording = Self::default();
        vblub_state::restore(&mut recording, bytes)?;
        Ok(recording)
    }

    /// Does everything again and passes on the events, together with the
    /// contents that textures have at that time.
    pub fn replay(&self, each: &mut dyn FnMut(Event, &Textures)) -> Result<(), ReplayError> {
        match self.kind {
            R200::NUMBER => self.replay_on(Card::<R200>::default(), each),
            _ => self.replay_on(Card::<R300>::default(), each),
        }
    }

    fn replay_on<T: ThreeD>(
        &self,
        mut card: Card<T>,
        each: &mut dyn FnMut(Event, &Textures),
    ) -> Result<(), ReplayError> {
        vblub_state::restore(&mut card, &self.card).map_err(ReplayError::State)?;
        let mut player = Player {
            entries: &self.entries,
            next: 0,
            asked: 0,
            diverged: None,
            textures: Textures::default(),
            each,
        };
        while let Some(entry) = self.entries.get(player.next) {
            player.advance();
            match entry {
                Entry::Commands(words) => {
                    card.run(words, &mut player);
                }
                Entry::Register { address, value } => {
                    card.write_register(*address, *value, &mut player);
                }
                _ => player.diverge(),
            }
            if let Some(entry) = player.diverged {
                let count = self.entries.len();
                return Err(ReplayError::Diverged { entry, count });
            }
        }
        Ok(())
    }
}

/// The board of a replay
struct Player<'a, 'b> {
    entries: &'a [Entry],
    next: usize,
    /// How often the card has asked for a break since the last entry
    asked: u32,
    diverged: Option<usize>,
    textures: Textures<'a>,
    each: &'b mut dyn FnMut(Event, &Textures),
}

impl Player<'_, '_> {
    fn advance(&mut self) {
        self.next += 1;
        self.asked = 0;
    }

    /// Notes that the entry before the next one is not the expected one.
    fn diverge(&mut self) {
        self.diverged.get_or_insert(self.next.saturating_sub(1));
    }
}

impl Board for Player<'_, '_> {
    fn read(&mut self, address: u32, to: &mut [u8]) {
        let entry = self.entries.get(self.next);
        self.advance();
        match entry {
            Some(Entry::Read { address: a, bytes }) if *a == address && bytes.len() == to.len() => {
                to.copy_from_slice(bytes);
            }
            _ => {
                self.diverge();
                to.fill(0);
            }
        }
    }

    fn read_vertices(&mut self, address: u32, to: &mut [u32], swap: Swap) {
        if let Some(Entry::Read { .. }) = self.entries.get(self.next) {
            // From before the board knew how to swap
            let mut bytes = vec![0; to.len() * 4];
            self.read(address, &mut bytes);
            for (word, bytes) in to.iter_mut().zip(bytes.as_chunks().0) {
                *word = swap.word(u32::from_le_bytes(*bytes));
            }
        } else {
            self.read_commands(address, to);
        }
    }

    fn read_commands(&mut self, address: u32, to: &mut [u32]) {
        let entry = self.entries.get(self.next);
        self.advance();
        match entry {
            Some(Entry::ReadWords { address: a, words })
                if *a == address && words.len() == to.len() =>
            {
                to.copy_from_slice(words);
            }
            _ => {
                self.diverge();
                // Packets that do nothing, so that the card soon stops
                to.fill(2 << 30);
            }
        }
    }

    /// If they were missing, nothing was read there.
    fn has_arrays(&mut self, arrays: &[Array], numbers: RangeInclusive<u32>) -> bool {
        let next = self.entries.get(self.next);
        arrays.first().is_some_and(|array| {
            let first = array.address_of(*numbers.start());
            matches!(next, Some(Entry::ReadWords { address, .. }) if *address == first)
        })
    }

    fn paused(&mut self) -> bool {
        let paused =
            matches!(self.entries.get(self.next), Some(&Entry::Pause(n)) if n == self.asked);
        if paused {
            self.advance();
        } else {
            self.asked += 1;
        }
        // There is nothing useful to go on with after a difference.
        paused || self.diverged.is_some()
    }

    fn event(&mut self, event: Event) {
        self.textures.copies = &[];
        if let Some(Entry::Copies(copies)) = self.entries.get(self.next) {
            self.textures.copies = copies;
            self.advance();
        }
        if matches!(event, Event::Draw(_)) {
            let entry = self.entries.get(self.next);
            self.advance();
            match entry {
                Some(Entry::Draw(textures)) => {
                    for Contents { address, bytes } in textures {
                        let key = (*address, bytes.len() as u64);
                        self.textures.contents.insert(key, bytes);
                    }
                }
                _ => self.diverge(),
            }
        }
        if self.diverged.is_some() {
            return;
        }
        (self.each)(event, &self.textures);
    }
}

fn save_contents(all: &[Contents], to: &mut Writer) {
    to.count(all.len());
    for Contents { address, bytes } in all {
        to.u32(*address);
        to.bytes(bytes);
    }
}

fn restore_contents(most: usize, from: &mut Reader) -> Result<Vec<Contents>, StateError> {
    let all = (0..from.count(most)?).map(|_| {
        Ok(Contents {
            address: from.u32()?,
            bytes: from.bytes(usize::MAX)?,
        })
    });
    all.collect()
}

impl State for Recording {
    fn save(&self, to: &mut Writer) {
        let Self {
            kind,
            card,
            entries,
        } = self;
        to.section("radeon recording", 5, |to| {
            to.u8(*kind);
            to.bytes(card);
            to.count(entries.len());
            for entry in entries {
                match entry {
                    Entry::Commands(words) => {
                        to.u8(0);
                        save_words(words, to);
                    }
                    Entry::Register { address, value } => {
                        to.u8(1);
                        to.u32s(&[*address, *value]);
                    }
                    Entry::Read { address, bytes } => {
                        to.u8(2);
                        to.u32(*address);
                        to.bytes(bytes);
                    }
                    Entry::ReadWords { address, words } => {
                        to.u8(3);
                        to.u32(*address);
                        save_words(words, to);
                    }
                    Entry::Draw(textures) => {
                        to.u8(4);
                        save_contents(textures, to);
                    }
                    Entry::Pause(asked) => {
                        to.u8(5);
                        to.u32(*asked);
                    }
                    Entry::Copies(copies) => {
                        to.u8(6);
                        save_contents(copies, to);
                    }
                }
            }
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("radeon recording", 5, |from, version| {
            // Only the 9700 existed before.
            self.kind = if version < 4 {
                R300::NUMBER
            } else {
                from.u8()?
            };
            from.check(
                [R300::NUMBER, R200::NUMBER].contains(&self.kind),
                "kind of card",
            )?;
            self.card = from.bytes(usize::MAX)?;
            let count = from.count(usize::MAX)?;
            let entries = (0..count).map(|_| {
                Ok(match from.u8()? {
                    0 => Entry::Commands(restore_words(usize::MAX, from)?),
                    1 => {
                        let [address, value] = from.u32s()?;
                        Entry::Register { address, value }
                    }
                    2 => Entry::Read {
                        address: from.u32()?,
                        bytes: from.bytes(usize::MAX)?,
                    },
                    3 => Entry::ReadWords {
                        address: from.u32()?,
                        words: restore_words(usize::MAX, from)?,
                    },
                    4 => Entry::Draw(restore_contents(TEXTURE_UNITS, from)?),
                    // At the first question, which is right for all but some that
                    // wait for the screen
                    5 if version < 5 => Entry::Pause(0),
                    5 => Entry::Pause(from.u32()?),
                    6 => Entry::Copies(restore_contents(usize::MAX, from)?),
                    _ => return Err(from.invalid("kind of an entry")),
                })
            });
            self.entries = entries.collect::<Result<_, _>>()?;
            Ok(())
        })
    }
}
