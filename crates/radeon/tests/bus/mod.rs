//! A slot for the card, for the tests

#![allow(dead_code, reason = "each test file uses other parts of this module")]

use std::ops::Range;

use vblub_radeon::card;
use vblub_radeon::device::{Bus, Held, Host, Memory, Notice, PixelCopy, Pixels, Radeon};
use vblub_radeon::tiling::Tiling;

pub const HOST_BYTES: usize = 1 << 20;

/// A machine with memory from address 0 on. AGP addresses are the same with
/// the highest bit set.
pub struct TestHost {
    pub memory: Vec<u8>,
    pub events: Vec<card::Event>,
    pub notices: Vec<Notice>,
    /// What somebody who holds a part of the card's memory was asked for
    pub settled: Vec<(Range<u32>, bool)>,
    /// If this host does copies itself: those that it did
    pub copies: Option<Vec<PixelCopy>>,
    /// The answer to how many pixels were drawn
    pub counted: Option<u32>,
    /// How many bytes of textures each event needs
    pub bytes: u64,
}

impl Default for TestHost {
    fn default() -> Self {
        Self {
            memory: vec![0; HOST_BYTES],
            events: Vec::new(),
            counted: None,
            bytes: 0,
            notices: Vec::new(),
            settled: Vec::new(),
            copies: None,
        }
    }
}

const AGP: u32 = 1 << 31;

impl TestHost {
    pub fn store(&mut self, address: u32, words: &[u32]) {
        for (n, word) in words.iter().enumerate() {
            let at = address as usize + n * 4;
            self.memory[at..at + 4].copy_from_slice(&word.to_le_bytes());
        }
    }

    pub fn word(&self, address: u32) -> u32 {
        let bytes = &self.memory[address as usize..][..4];
        u32::from_le_bytes(bytes.try_into().unwrap())
    }
}

/// Bytes in the card's memory
pub fn bytes(radeon: &Radeon, at: u32, count: usize) -> Vec<u8> {
    let mut bytes = vec![0; count];
    radeon.memory().load(at, &mut bytes);
    bytes
}

/// All of the card's memory
pub fn all(radeon: &Radeon) -> Vec<u8> {
    bytes(radeon, 0, radeon.memory().bytes() as usize)
}

fn host_address(bus: Bus, address: u32) -> usize {
    (if bus == Bus::Agp {
        address ^ AGP
    } else {
        address
    }) as usize
}

impl Host for TestHost {
    fn read(&mut self, bus: Bus, address: u32, to: &mut [u8]) {
        for (n, byte) in to.iter_mut().enumerate() {
            let at = host_address(bus, address.wrapping_add(n as u32));
            *byte = self.memory.get(at).copied().unwrap_or(0);
        }
    }

    fn write(&mut self, bus: Bus, address: u32, from: &[u8]) {
        for (n, &byte) in from.iter().enumerate() {
            let at = host_address(bus, address.wrapping_add(n as u32));
            if let Some(to) = self.memory.get_mut(at) {
                *to = byte;
            }
        }
    }

    fn has(&mut self, bus: Bus, address: u32, count: usize) -> bool {
        host_address(bus, address) + count <= self.memory.len()
    }

    fn event(&mut self, event: card::Event, memory: &mut Memory) {
        memory.note_work(self.bytes);
        self.events.push(event);
    }

    fn counted(&mut self, _: &Memory) -> Option<u32> {
        self.counted
    }

    fn notice(&mut self, notice: Notice) {
        self.notices.push(notice);
    }

    /// Reads all pixels before it writes the first one.
    fn copy(&mut self, copy: &PixelCopy, memory: &Memory) -> bool {
        let Some(copies) = &mut self.copies else {
            return false;
        };
        let places = |pixels: &Pixels| {
            let tiling = Tiling::new(pixels.layout, 4, pixels.pitch);
            let [left, top] = pixels.at;
            let lines = (top..top + copy.size[1]).flat_map(|y| {
                let line = left..left + copy.size[0];
                line.map(move |x| (x, y))
            });
            let places = lines.map(|(x, y)| memory.on_card(pixels.address + tiling.offset(x, y)));
            places.collect::<Option<Vec<_>>>()
        };
        let (Some(from), Some(to)) = (places(&copy.from), places(&copy.to)) else {
            return false;
        };
        let picture = |pixels: &Pixels| (pixels.address, pixels.pitch, pixels.layout);
        let is_within = picture(&copy.from) == picture(&copy.to);
        if !is_within && from.iter().any(|place| to.contains(place)) {
            return false;
        }
        let read = |place: &usize| {
            let mut pixel = [0; 4];
            memory.load(*place as u32, &mut pixel);
            pixel
        };
        let pixels: Vec<_> = from.iter().map(read).collect();
        for (place, pixel) in to.into_iter().zip(pixels) {
            memory.store(place as u32, &pixel);
        }
        copies.push(*copy);
        true
    }

    /// Whoever holds something here puts sevens there, and lets go of it if it
    /// changes.
    fn settle(&mut self, places: Range<u32>, write: bool, memory: &Memory) {
        let held = if write { Held::No } else { Held::Copy };
        for page in places.start / 4096..places.end.div_ceil(4096) {
            if !memory.is_settled(page * 4096, false) {
                memory.store(page * 4096, &[7; 4096]);
            }
            if !memory.is_settled(page * 4096, write) {
                memory.hold(page * 4096, held);
            }
        }
        self.settled.push((places, write));
    }
}

/// Holds a page like a renderer that draws there.
pub fn hold(memory: &Memory, place: u32, held: Held) {
    memory.reserve(&[(place..place + 1, held)]);
    memory.hold(place, held);
    memory.end_reservation();
}

#[derive(Default)]
pub struct Setup {
    pub radeon: Radeon,
    pub host: TestHost,
    pub now: u64,
}

impl Setup {
    pub fn read_bytes<const N: usize>(&mut self, offset: u32) -> [u8; N] {
        let mut bytes = [0; N];
        let Self { radeon, host, now } = self;
        radeon.read_registers(offset, &mut bytes, *now, host);
        bytes
    }

    pub fn write_bytes(&mut self, offset: u32, bytes: &[u8]) {
        let Self { radeon, host, now } = self;
        radeon.write_registers(offset, bytes, *now, host);
    }

    pub fn read(&mut self, address: u32) -> u32 {
        u32::from_le_bytes(self.read_bytes(address))
    }

    pub fn write(&mut self, address: u32, value: u32) {
        self.write_bytes(address, &value.to_le_bytes());
    }

    /// Reads from the area with the card's memory.
    pub fn read_memory(&mut self, offset: u32, to: &mut [u8]) {
        self.radeon.read_memory(offset, to, &mut self.host);
    }

    pub fn write_memory(&mut self, offset: u32, from: &[u8]) {
        self.radeon.write_memory(offset, from, &mut self.host);
    }

    pub fn read_port(&mut self, port: u32) -> u32 {
        let mut bytes = [0; 4];
        let Self { radeon, host, now } = self;
        radeon.read_port(port, &mut bytes, *now, host);
        u32::from_le_bytes(bytes)
    }

    pub fn write_port(&mut self, port: u32, value: u32) {
        let Self { radeon, host, now } = self;
        radeon.write_port(port, &value.to_le_bytes(), *now, host);
    }
}

impl Setup {
    /// What the card's parts find at an address
    pub fn seen_by_card(&mut self, address: u32) -> u32 {
        let mut bytes = [0; 4];
        let Self { radeon, host, .. } = self;
        radeon.memory().read(address, &mut bytes, host);
        u32::from_le_bytes(bytes)
    }

    /// Writes with the address that the card's parts use.
    pub fn store_as_card(&mut self, address: u32, bytes: &[u8]) {
        let Self { radeon, host, .. } = self;
        radeon.memory_mut().write(address, bytes, host);
    }
}

pub fn words(card: &mut Setup, addresses: &[u32]) -> Vec<u32> {
    addresses.iter().map(|at| card.read(*at)).collect()
}
