//! The card's memory, and the addresses that its parts use.
//!
//! These parts share one space of 32-bit addresses. The memory controller
//! places the card's memory in it (`MC_FB_LOCATION`) and an area for AGP
//! (`MC_AGP_LOCATION`). Another one can go through a table of pages
//! (`AIC_CNTL`). All other addresses are those of the PCI bus.

use std::{
    cell::{Cell, RefCell},
    ops::{Range, RangeInclusive},
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering::Relaxed},
    },
};

use vblub_ppc::Ram;
use vblub_state::{Reader, State, StateError, Writer};

use super::Host;
use super::aperture::View;
use super::bank::Bank;
use super::permits::{self, Permits};
use super::registers as r;
use crate::card::Array;
use crate::draw::Swap;

/// Pages of the card's table have this size, whatever the processor uses.
pub(super) const PAGE: u32 = 4096;

/// How the card reaches an address outside of it
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bus {
    /// Through the AGP aperture of the bridge, which has its own table
    Agp,
    Pci,
}

/// Whether pixels of a page are also in a picture outside of the card's memory,
/// where a renderer draws
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum Held {
    #[default]
    No,
    /// The same as here, so whoever holds it must know what is written.
    Copy,
    /// Newer ones than here, so nobody may use the page as it is.
    Newer,
}

/// Whether writes to a page get noticed, for those who read it again and again
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Watch {
    /// The processor may write without asking.
    #[default]
    No,
    /// It should not any more, but may not know yet.
    Asked,
    Yes,
}

#[derive(Default)]
struct Page {
    held: Cell<Held>,
    /// How a renderer will hold it, or could, in what it does now
    reserved: Cell<Held>,
    watch: Cell<Watch>,
    /// The version when it was last different, if it is watched. Pixels that
    /// become newer elsewhere count, too.
    changed: Cell<u64>,
}

impl Page {
    /// What processors may do without asking
    fn allowed(&self) -> u8 {
        match (self.held.get().max(self.reserved.get()), self.watch.get()) {
            (Held::Newer, _) => 0,
            (Held::Copy, _) | (Held::No, Watch::Yes) => permits::READ,
            (Held::No, _) => permits::READ | permits::WRITE,
        }
    }
}

/// Goes on with each look at what has changed. All cards share it, so that a
/// card which starts again has no old numbers.
static VERSION: AtomicU64 = AtomicU64::new(1);

/// The next one for [`Memory::contents_version`]. All cards share it, too.
static CONTENTS: AtomicU64 = AtomicU64::new(0);

/// As many bytes of textures are a unit of work. A new texture with 256 by 256 is about a
/// tenth of a draw then, and one go can have about 128 MB.
const BYTES_OF_WORK: u64 = 64;

pub struct Memory {
    /// Shared with the machine, whose processors use it without asking the card
    cells: Arc<Ram>,
    bytes: u32,
    map: Map,
    /// What the card's parts wrote into its memory, if a recording wants to
    /// know. Pieces that follow each other are one.
    copies: Option<Vec<(u32, Vec<u8>)>>,
    pages: Box<[Page]>,
    /// What follows from them, for the processors
    permits: Arc<Permits>,
    /// Those with [`Watch::Asked`]
    asked: RefCell<Vec<u32>>,
    /// Those that are [reserved](Self::reserve)
    reserved: RefCell<Vec<u32>>,
    /// Whether a processor may still use a page that is forbidden now
    is_stricter: Cell<bool>,
    contents: Cell<u64>,
    /// The version when addresses last changed their meaning
    moved: Cell<u64>,
    /// See [`note_work`](Self::note_work)
    work: Cell<u32>,
}

/// What the registers say about addresses
#[derive(Clone, Debug, PartialEq, Eq)]
struct Map {
    card: RangeInclusive<u32>,
    agp: RangeInclusive<u32>,
    agp_base: u32,
    paged: RangeInclusive<u32>,
    pages: u32,
    /// Whether the card may use the bus by itself
    master: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    Card(u32),
    Host(Bus, u32),
    Nowhere,
}

impl Map {
    fn new(bank: &Bank) -> Self {
        // Start and end in units of 64 KB
        let area = |register| {
            let value = bank.get(register);
            value << 16..=value | 0xffff
        };
        let paged = if bank.get(r::AIC_CNTL) & 1 != 0 {
            bank.get(r::AIC_LO_ADDR) & !(PAGE - 1)..=bank.get(r::AIC_HI_ADDR) | (PAGE - 1)
        } else {
            no_area()
        };
        Self {
            card: area(r::MC_FB_LOCATION),
            agp: area(r::MC_AGP_LOCATION),
            agp_base: bank.get(r::AGP_BASE),
            paged,
            pages: match bank.get(r::AIC_PT_BASE_R300) {
                0 => bank.get(r::AIC_PT_BASE),
                table => table,
            },
            master: bank.get(r::BUS_CNTL) >> 6 & 1 == 0,
        }
    }
}

/// The start of the words that some bytes are in, and room for these words
fn whole_words(address: u32, bytes: usize) -> (u32, Vec<u8>) {
    let before = address % 4;
    let bytes = (before as usize + bytes).next_multiple_of(4);
    (address - before, vec![0; bytes])
}

#[expect(clippy::reversed_empty_ranges, reason = "it is meant to be empty")]
fn no_area() -> RangeInclusive<u32> {
    1..=0
}

impl Memory {
    /// The `permits` may come from the time before the card started again.
    pub(super) fn new(cells: Arc<Ram>, permits: Arc<Permits>, bytes: u32, bank: &Bank) -> Self {
        permits.show(&View::new(bank));
        let memory = Self {
            permits,
            cells,
            bytes,
            map: Map::new(bank),
            copies: None,
            pages: (0..bytes.div_ceil(PAGE)).map(|_| Page::default()).collect(),
            asked: RefCell::default(),
            reserved: RefCell::default(),
            is_stricter: Cell::new(false),
            contents: Cell::new(CONTENTS.fetch_add(1, Relaxed)),
            moved: Cell::new(VERSION.load(Relaxed)),
            work: Cell::new(0),
        };
        memory.release();
        memory
    }

    /// While this number is the same, commands find the same bytes at the same
    /// addresses, on the card and outside of it. The guest writes without asking, but
    /// new commands only get here through a register, and those before them must not
    /// depend on whether they come before or after such a write.
    pub fn contents_version(&self) -> u64 {
        self.contents.get()
    }

    /// Whoever draws had to handle so many bytes of textures for it, which takes longer than
    /// the commands and pixels let expect. Everything else of the machine waits meanwhile,
    /// so there must be a break after a while.
    pub fn note_work(&self, bytes: u64) {
        let work = u32::try_from(bytes / BYTES_OF_WORK).unwrap_or(u32::MAX);
        self.work.set(self.work.get().saturating_add(work));
    }

    /// The work since the last call, in the units of the ring
    pub(super) fn take_work(&self) -> u32 {
        self.work.take()
    }

    /// To call when bytes, or what addresses mean, may have changed
    pub(super) fn note_change(&self) {
        self.contents.set(CONTENTS.fetch_add(1, Relaxed));
    }

    /// What processors may do without asking, always as this memory says
    pub fn permits(&self) -> &Arc<Permits> {
        &self.permits
    }

    /// To call after every change of who holds or watches a page. Returns whether a
    /// processor may still use it in a way that is forbidden now.
    fn permit(&self, page: usize) -> bool {
        self.permits.set(page, self.pages[page].allowed())
    }

    /// Announces how a renderer will [hold](Self::hold) pages, or that it reads them
    /// and writes all of them back (`Copy`). To call before it reads any of them, and
    /// once for all: afterwards, no processor uses them against that. It lasts until
    /// [`end_reservation`](Self::end_reservation).
    pub fn reserve(&self, places: &[(Range<u32>, Held)]) {
        let mut reserved = self.reserved.borrow_mut();
        let mut is_used = false;
        for (places, held) in places {
            let pages = places.start / PAGE..places.end.div_ceil(PAGE);
            for n in pages.start..pages.end.min(self.pages.len() as u32) {
                let page = &self.pages[n as usize];
                if page.reserved.get() >= *held {
                    continue;
                }
                if page.reserved.replace(*held) == Held::No {
                    reserved.push(n);
                }
                is_used |= self.permit(n as usize);
            }
        }
        if !is_used {
            return;
        }
        match self.permits.halt() {
            Some(halt) => halt(&mut || self.permits.take_back()),
            None => self.is_stricter.set(true),
        }
    }

    /// From now on, only what somebody [holds](Self::hold) is forbidden.
    pub fn end_reservation(&self) {
        for n in self.reserved.borrow_mut().drain(..) {
            self.pages[n as usize].reserved.set(Held::No);
            self.permit(n as usize);
        }
    }

    /// Whether somebody holds or has reserved these pages at least like that, so that
    /// no processor uses them against it
    pub fn is_reserved(&self, places: Range<u32>, held: Held) -> bool {
        let pages = places.start / PAGE..places.end.div_ceil(PAGE);
        let mut pages = pages.filter_map(|n| self.pages.get(n as usize));
        pages.all(|page| page.held.get().max(page.reserved.get()) >= held)
    }

    /// Says who has the contents of the page at this place. `Host::settle` gets
    /// all accesses that this does not allow. If it allows more than before, the
    /// newest pixels are in the memory. If it allows less, the page is
    /// [reserved](Self::reserve).
    pub fn hold(&self, place: u32, held: Held) {
        let n = (place / PAGE) as usize;
        let Some(page) = self.pages.get(n) else {
            return;
        };
        let old = page.held.replace(held);
        debug_assert!(
            held <= old.max(page.reserved.get()),
            "page {n:#x} was not reserved: {old:?} becomes {held:?}"
        );
        self.permit(n);
        if old.max(held) == Held::Newer {
            page.changed.set(VERSION.load(Relaxed));
        }
        if old < held && held == Held::Newer {
            self.note_change();
        }
    }

    /// Forgets that anyone holds something.
    pub fn release(&self) {
        for (n, page) in self.pages.iter().enumerate() {
            page.held.set(Held::No);
            page.reserved.set(Held::No);
            page.watch.set(Watch::No);
            self.permit(n);
        }
        self.asked.borrow_mut().clear();
        self.reserved.borrow_mut().clear();
    }

    /// Whether something at this address may be different since `version`. From
    /// now on, writes get noticed there. That is only worth it for what is read
    /// often and rarely written, as processors have to forget their pages for it.
    pub fn has_changed(&self, address: u32, bytes: u32, version: u64) -> bool {
        let last = address.checked_add(bytes.saturating_sub(1));
        let place = |address| self.on_card(address);
        let (Some(first), Some(last)) = (place(address), last.and_then(place)) else {
            return true;
        };
        let mut changed = self.moved.get() >= version;
        for n in first / PAGE as usize..=last / PAGE as usize {
            let page = &self.pages[n];
            if page.watch.get() == Watch::No {
                page.watch.set(Watch::Asked);
                self.asked.borrow_mut().push(n as u32);
            }
            changed |= page.watch.get() != Watch::Yes || page.changed.get() >= version;
        }
        changed
    }

    /// To call after reading what has changed. Returns the version to ask with
    /// the next time.
    pub fn next_version(&self) -> u64 {
        VERSION.fetch_add(1, Relaxed) + 1
    }

    /// Whether an access to this page may happen at once
    pub fn is_settled(&self, place: u32, write: bool) -> bool {
        self.permits.allows(place, write)
    }

    /// Forbids unnoticed writes to pages that somebody watches from now on. Returns
    /// whether a processor may still use a page that is forbidden, so that it
    /// has to forget it.
    pub(super) fn is_stricter(&self) -> bool {
        // Nearly always, this is all. Every access to a register asks.
        let is_asked = !self.asked.borrow().is_empty();
        (is_asked && self.watch_asked()) || self.is_stricter.get()
    }

    /// The same for the pages that somebody has just begun to watch
    #[cold]
    fn watch_asked(&self) -> bool {
        self.asked.borrow_mut().retain(|&n| {
            let page = &self.pages[n as usize];
            page.watch.set(Watch::Yes);
            // Until now it could be written unnoticed.
            page.changed.set(VERSION.load(Relaxed));
            self.permit(n as usize)
        });
        !self.asked.borrow().is_empty()
    }

    /// To call when nobody runs, and all forget their pages.
    pub(super) fn take_back(&self) {
        // What is watched may have been written until now.
        self.is_stricter();
        self.is_stricter.set(false);
        self.asked.borrow_mut().clear();
        self.permits.take_back();
    }

    /// To call before every access to the memory
    pub(super) fn settle(&self, place: u32, count: usize, write: bool, host: &mut dyn Host) {
        if count == 0 || place >= self.bytes {
            return;
        }
        let end = place.saturating_add(count as u32).min(self.bytes);
        let mut pages = place / PAGE..end.div_ceil(PAGE);
        if pages
            .clone()
            .all(|page| self.is_settled(page * PAGE, write))
        {
            return;
        }
        for n in pages.start as usize..pages.end as usize {
            let watch = &self.pages[n].watch;
            if write && watch.get() == Watch::Yes {
                watch.set(Watch::No);
                self.permit(n);
            }
        }
        if !pages.all(|page| self.is_settled(page * PAGE, write)) {
            host.settle(place..end, write, self);
        }
    }

    /// Whether to remember for [`take_copies`](Self::take_copies) what is
    /// written
    pub(super) fn watch_copies(&mut self, on: bool) {
        if on != self.copies.is_some() {
            self.copies = on.then(Vec::new);
        }
    }

    pub(super) fn watches_copies(&self) -> bool {
        self.copies.is_some()
    }

    /// Addresses and bytes of all that [`write`](Self::write) put on the card
    /// since the last call
    pub(super) fn take_copies(&mut self) -> Vec<(u32, Vec<u8>)> {
        self.copies.as_mut().map(std::mem::take).unwrap_or_default()
    }

    fn remember(&mut self, address: u32, new: &[u8]) {
        let Some(copies) = &mut self.copies else {
            return;
        };
        match copies.last_mut() {
            Some((start, bytes)) if start.wrapping_add(bytes.len() as u32) == address => {
                bytes.extend(new);
            }
            _ => copies.push((address, new.to_vec())),
        }
    }

    /// The memory on the card
    pub fn cells(&self) -> &Arc<Ram> {
        &self.cells
    }

    /// The size of the memory on the card
    pub fn bytes(&self) -> u32 {
        self.bytes
    }

    /// To call when one of the registers changes that the map depends on
    pub(super) fn update(&mut self, bank: &Bank) {
        let map = Map::new(bank);
        if map != self.map {
            self.map = map;
            self.moved.set(VERSION.load(Relaxed));
        }
        self.note_change();
    }

    /// Copies from an address of the card's parts. Bytes that do not exist are
    /// zero.
    pub fn read(&self, address: u32, to: &mut [u8], host: &mut dyn Host) {
        let mut at = address;
        let mut left = to;
        while !left.is_empty() {
            let (place, count) = self.find(at, left.len(), host);
            let (now, later) = left.split_at_mut(count);
            match place {
                Place::Card(place) => {
                    self.settle(place, count, false, host);
                    self.load(place, now);
                }
                Place::Host(bus, address) => host.read(bus, address, now),
                Place::Nowhere => now.fill(0),
            }
            at = at.wrapping_add(count as u32);
            left = later;
        }
    }

    pub fn write(&mut self, address: u32, from: &[u8], host: &mut dyn Host) {
        self.note_change();
        let mut at = address;
        let mut left = from;
        while !left.is_empty() {
            let (place, count) = self.find(at, left.len(), host);
            let (now, later) = left.split_at(count);
            match place {
                Place::Card(place) => {
                    self.settle(place, count, true, host);
                    self.store(place, now);
                    self.remember(at, now);
                }
                Place::Host(bus, address) => host.write(bus, address, now),
                Place::Nowhere => {}
            }
            at = at.wrapping_add(count as u32);
            left = later;
        }
    }

    /// Writes what a draw changed. Recordings do not need it, as they have the
    /// draw.
    pub fn write_drawn(&mut self, address: u32, from: &[u8], host: &mut dyn Host) {
        let copies = self.copies.take();
        self.write(address, from, host);
        self.copies = copies;
    }

    /// Reads like [`read`](Self::read). `swap` is only for what comes from
    /// outside the card.
    pub(super) fn read_swapped(
        &self,
        address: u32,
        to: &mut [u8],
        swap: Swap,
        host: &mut dyn Host,
    ) {
        if swap == Swap::None || self.map.card.contains(&address) {
            return self.read(address, to, host);
        }
        let (start, mut words) = whole_words(address, to.len());
        self.read(start, &mut words, host);
        for (byte, n) in to.iter_mut().zip((address % 4) as usize..) {
            *byte = words[n ^ swap.lanes() as usize];
        }
    }

    /// Writes like [`write`](Self::write). `swap` is only for what goes outside
    /// the card.
    pub(super) fn write_swapped(
        &mut self,
        address: u32,
        from: &[u8],
        swap: Swap,
        host: &mut dyn Host,
    ) {
        if swap == Swap::None || self.map.card.contains(&address) {
            return self.write(address, from, host);
        }
        let (start, mut words) = whole_words(address, from.len());
        if start != address || words.len() != from.len() {
            // The bytes around stay as they are, also if a processor writes them now.
            for (byte, n) in from.iter().zip(address % 4..) {
                let to = start.wrapping_add(n ^ swap.lanes());
                self.write(to, std::slice::from_ref(byte), host);
            }
            return;
        }
        for (byte, n) in from.iter().zip((address % 4) as usize..) {
            words[n ^ swap.lanes() as usize] = *byte;
        }
        self.write(start, &words, host);
    }

    /// Reads words for the command processor. `swap` is only for those that
    /// come from outside the card (R5xx guide, 11.1, `BUF_SWAP`).
    pub(super) fn read_words(&self, address: u32, to: &mut [u32], swap: Swap, host: &mut dyn Host) {
        // Vertices come a few words at a time, and clearing more takes longer than
        // reading them.
        if to.len() <= 16 {
            return self.read_words_by::<64>(address, to, swap, host);
        }
        self.read_words_by::<1024>(address, to, swap, host);
    }

    fn read_words_by<const BYTES: usize>(
        &self,
        address: u32,
        to: &mut [u32],
        swap: Swap,
        host: &mut dyn Host,
    ) {
        let mut bytes = [0; BYTES];
        let mut at = address;
        for words in to.chunks_mut(bytes.len() / 4) {
            let bytes = &mut bytes[..words.len() * 4];
            self.read(at, bytes, host);
            for (word, bytes) in words.iter_mut().zip(bytes.as_chunks().0) {
                *word = u32::from_le_bytes(*bytes);
                if !self.map.card.contains(&at) {
                    *word = swap.word(*word);
                }
                at = at.wrapping_add(4);
            }
        }
    }

    /// Reads the words of an array for these vertices.
    pub(super) fn read_array<'a>(
        &self,
        array: &Array,
        numbers: &[u32],
        to: impl Iterator<Item = &'a mut [u32]>,
        swap: Swap,
        host: &mut dyn Host,
    ) {
        let bytes = array.words as usize * 4;
        // If all are on the card and close together, one look at the pages is enough.
        let mut near = Vec::new();
        let mut start = 0;
        if let Some((place, count)) = self.array_on_card(array, numbers)
            && count <= 1024 + 4 * bytes * numbers.len()
        {
            self.settle(place, count, false, host);
            near.resize(count, 0);
            self.load(place, &mut near);
            start = self.map.card.start() + place;
        }
        // The same for the machine's memory, where it saves the way there for each
        let mut is_outside = false;
        if near.is_empty()
            && let Some((first, count)) = self.array_outside(array, numbers)
            && count <= 1024 + 4 * bytes * numbers.len()
        {
            near.resize(count, 0);
            self.read(first, &mut near, host);
            start = first;
            is_outside = true;
        }
        for (&number, to) in numbers.iter().zip(to) {
            let address = array.address_of(number);
            if near.is_empty() {
                self.read_words(address, to, swap, host);
                continue;
            }
            let at = (address - start) as usize;
            for (word, bytes) in to.iter_mut().zip(near[at..at + bytes].as_chunks().0) {
                *word = u32::from_le_bytes(*bytes);
                if is_outside {
                    *word = swap.word(*word);
                }
            }
        }
    }

    /// The addresses of the first and the last byte that these vertices have in an
    /// array, if the addresses do not start again at zero in between
    fn array_ends(array: &Array, numbers: &[u32]) -> Option<(u32, u32)> {
        let (first, last) = (*numbers.iter().min()?, *numbers.iter().max()?);
        let start = array.address;
        let from = start.checked_add(first.checked_mul(array.stride * 4)?)?;
        let to = start.checked_add(last.checked_mul(array.stride * 4)?)?;
        let to = to.checked_add((array.words * 4).checked_sub(1)?)?;
        Some((from, to))
    }

    /// The address and size of the same, if none of it is an address of the card's
    /// memory
    fn array_outside(&self, array: &Array, numbers: &[u32]) -> Option<(u32, usize)> {
        let (from, to) = Self::array_ends(array, numbers)?;
        let card = &self.map.card;
        let is_outside = to < *card.start() || from > *card.end();
        is_outside.then_some((from, (to - from) as usize + 1))
    }

    /// The place and size of all that these vertices have in an array, if it is in
    /// the card's memory
    fn array_on_card(&self, array: &Array, numbers: &[u32]) -> Option<(u32, usize)> {
        let (from, to) = Self::array_ends(array, numbers)?;
        let place = self.on_card(from)?;
        Some((place as u32, self.on_card(to)? - place + 1))
    }

    /// Where an address leads, and how many of `wanted` bytes from there are
    /// next to each other
    fn find(&self, address: u32, wanted: usize, host: &mut dyn Host) -> (Place, usize) {
        let map = &self.map;
        if map.card.contains(&address) {
            let place = address - map.card.start();
            let after = (map.card.end() - address) as usize;
            return (Place::Card(place), wanted.min(after.saturating_add(1)));
        }
        // Areas start and end with a page.
        let count = wanted.min((PAGE - address % PAGE) as usize);
        let place = if !map.master {
            Place::Nowhere
        } else if map.agp.contains(&address) {
            let offset = address - map.agp.start();
            Place::Host(Bus::Agp, map.agp_base.wrapping_add(offset))
        } else if map.paged.contains(&address) {
            // The table has an address for each page, little-endian.
            let page = (address - map.paged.start()) / PAGE;
            let mut entry = [0; 4];
            host.read(Bus::Pci, map.pages.wrapping_add(page * 4), &mut entry);
            let page = u32::from_le_bytes(entry) & !(PAGE - 1);
            Place::Host(Bus::Pci, page | (address % PAGE))
        } else {
            Place::Host(Bus::Pci, address)
        };
        (place, count)
    }

    /// Whether there is memory for all these bytes
    pub(super) fn has(&self, address: u32, count: u64, host: &mut dyn Host) -> bool {
        let mut at = u64::from(address);
        let end = at + count;
        if end > 1 << 32 {
            return false;
        }
        while at < end {
            let (place, count) = self.find(at as u32, (end - at) as usize, host);
            let exists = match place {
                Place::Card(place) => place as usize + count <= self.bytes as usize,
                Place::Host(bus, address) => host.has(bus, address, count),
                Place::Nowhere => false,
            };
            if !exists {
                return false;
            }
            at += count as u64;
        }
        true
    }

    /// Whether processors have threads, so that they may use the machine's memory
    /// while the card draws. Nobody can reserve that.
    pub fn others_run(&self) -> bool {
        self.permits.halt().is_some()
    }

    /// Where on the card an address leads, if it does
    pub fn on_card(&self, address: u32) -> Option<usize> {
        let area = &self.map.card;
        let place = area.contains(&address).then(|| address - area.start())? as usize;
        (place < self.bytes as usize).then_some(place)
    }

    /// Copies from the memory on the card, as it is there. Bytes behind its end
    /// are zero.
    pub fn load(&self, mut place: u32, to: &mut [u8]) {
        let mut left = to;
        while !left.is_empty() {
            let cells = self.cells_from(place);
            let whole = left.as_chunks_mut().0;
            let count = whole.len().min(cells.len()) * 8;
            for (to, cell) in whole.iter_mut().zip(cells) {
                *to = cell.load(Relaxed).to_ne_bytes();
            }
            // What is in the way of whole cells: bytes up to the next one
            let count = if count == 0 {
                let count = left.len().min(8 - place as usize % 8);
                if self.cells.copy_to(place, &mut left[..count]).is_err() {
                    left[..count].fill(0);
                }
                count
            } else {
                count
            };
            place = place.wrapping_add(count as u32);
            left = &mut left[count..];
        }
    }

    /// Copies to the memory on the card. Bytes behind its end are lost.
    pub fn store(&self, mut place: u32, from: &[u8]) {
        self.note_change();
        let mut left = from;
        while !left.is_empty() {
            let cells = self.cells_from(place);
            let whole = left.as_chunks().0;
            let count = whole.len().min(cells.len()) * 8;
            for (from, cell) in whole.iter().zip(cells) {
                cell.store(u64::from_ne_bytes(*from), Relaxed);
            }
            let count = if count == 0 {
                let count = left.len().min(8 - place as usize % 8);
                let _ = self.cells.load(place, &left[..count]);
                count
            } else {
                count
            };
            place = place.wrapping_add(count as u32);
            left = &left[count..];
        }
    }

    /// The cells from here to the end of the page, if one starts here. Copying
    /// them in a row is much faster than one by one.
    fn cells_from(&self, place: u32) -> &[AtomicU64] {
        let page = self.cells.page(place).filter(|_| place.is_multiple_of(8));
        page.map_or(&[], |page| &page[(place % PAGE / 8) as usize..])
    }
}

impl State for Memory {
    /// Neither the contents, nor what follows from the registers
    fn save(&self, to: &mut Writer) {
        let Self {
            cells: _,
            bytes,
            map: _,
            copies: _,
            // Whoever holds something gives it back before.
            pages: _,
            permits: _,
            asked: _,
            reserved: _,
            is_stricter: _,
            contents: _,
            moved: _,
            // Belongs to a go that has ended.
            work: _,
        } = self;
        to.section("radeon memory", 1, |to| to.count(*bytes as usize));
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        self.note_change();
        from.section("radeon memory", 1, |from, _version| {
            let size = from.count(self.bytes as usize)?;
            from.check(size == self.bytes as usize, "size of the card's memory")
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every byte outside of the card says where it is.
    #[derive(Default)]
    struct Outside {
        settled: u32,
        reads: u32,
    }

    impl Host for Outside {
        fn read(&mut self, _bus: Bus, address: u32, to: &mut [u8]) {
            self.reads += 1;
            for (n, byte) in to.iter_mut().enumerate() {
                *byte = (address.wrapping_add(n as u32) % 239) as u8;
            }
        }
        fn write(&mut self, _bus: Bus, _address: u32, _from: &[u8]) {}
        fn event(&mut self, _event: crate::card::Event, _memory: &mut Memory) {}
        fn settle(&mut self, places: std::ops::Range<u32>, _write: bool, memory: &Memory) {
            self.settled += 1;
            (places.start / PAGE..places.end.div_ceil(PAGE))
                .for_each(|page| memory.hold(page * PAGE, Held::No));
        }
        fn notice(&mut self, _notice: super::super::Notice) {}
    }

    /// The card's memory from 0x4000_0000 on, each word with its number
    fn numbered(bytes: u32) -> (Memory, Bank) {
        let mut bank = Bank::new(crate::device::Chip::R300);
        bank.set(
            r::MC_FB_LOCATION,
            0x4000 | (0x4000 + ((bytes - 1) >> 16)) << 16,
        );
        let cells = Arc::new(Ram::new(bytes as usize));
        let memory = Memory::new(cells, Arc::new(Permits::new(bytes)), bytes, &bank);
        for place in (0..bytes).step_by(4) {
            memory.store(place, &(place / 4).to_le_bytes());
        }
        (memory, bank)
    }

    /// Like a renderer that draws there
    fn hold(memory: &Memory, place: u32, held: Held) {
        memory.reserve(&[(place..place + 1, held)]);
        memory.hold(place, held);
        memory.end_reservation();
    }

    #[test]
    fn arrays_are_like_their_vertices() {
        const BYTES: u32 = 0x4_0000;
        const CARD: u32 = 0x4000_0000;
        let (memory, _) = numbered(BYTES);
        let numbers: Vec<Vec<u32>> = vec![
            vec![7, 5, 6, 40],
            vec![3],
            (0..90).collect(),
            vec![0, 5000],
            vec![2, u32::MAX],
        ];
        for (address, is_near) in [
            (CARD + 0x100, true),
            (CARD + 0x1ff4, true),
            // Behind the end of the memory, and of the card's addresses
            (CARD + BYTES - 0x50, false),
            // Before the card's addresses, across a page and into them
            (CARD - 0x3010, false),
            (CARD - 0x40, false),
            (0x5000_0000, false),
            (u32::MAX - 0x4f, false),
        ] {
            for (words, stride) in [(3, 3), (2, 9), (1, 0), (0, 4)] {
                let array = Array {
                    address: address & !3,
                    words,
                    stride,
                };
                for numbers in &numbers {
                    let size = words as usize;
                    let mut seen = vec![1; size * numbers.len()];
                    let mut expected = seen.clone();
                    let host = &mut Outside::default();
                    hold(&memory, array.address_of(5) % BYTES, Held::Newer);
                    let to = seen.chunks_exact_mut(size.max(1));
                    memory.read_array(&array, numbers, to, Swap::Bytes32, host);
                    if is_near && size != 0 && numbers[0] == 7 {
                        assert_eq!(host.settled, 1, "{array:x?}");
                    }
                    if address == CARD - 0x3010 && size != 0 && numbers.len() == 90 {
                        let pages = if stride == 9 {
                            2
                        } else {
                            1 + u32::from(stride == 3)
                        };
                        assert_eq!(host.reads, pages, "{array:x?}");
                    }
                    for (n, to) in numbers.iter().zip(expected.chunks_exact_mut(size.max(1))) {
                        memory.read_words(array.address_of(*n), to, Swap::Bytes32, host);
                    }
                    assert_eq!(seen, expected, "{array:x?} {numbers:?}");
                }
            }
        }
    }

    #[test]
    fn the_version_tells_what_may_have_changed() {
        let (mut memory, bank) = numbered(0x1_0000);
        let host = &mut Outside::default();
        type Change = fn(&mut Memory, &Bank, &mut Outside);
        let changes: [(bool, Change); 8] = [
            (false, |memory, _, host| {
                memory.read(0x4000_0000, &mut [0; 8], host);
            }),
            (false, |memory, _, _| hold(memory, 0, Held::Copy)),
            (true, |memory, _, _| memory.store(8, &[1])),
            (true, |memory, _, host| {
                memory.write(0x4000_0000, &[1], host)
            }),
            // To the machine's memory
            (true, |memory, _, host| memory.write(0x100, &[1], host)),
            (true, |memory, bank, _| memory.update(bank)),
            (true, |memory, _, _| hold(memory, 0, Held::Newer)),
            // It was before.
            (false, |memory, _, _| hold(memory, 0, Held::Newer)),
        ];
        for (n, (is_change, change)) in changes.into_iter().enumerate() {
            let before = memory.contents_version();
            change(&mut memory, &bank, host);
            let is_other = memory.contents_version() != before;
            assert_eq!(is_other, is_change, "change {n}");
        }
    }

    /// Pages of the memory know nothing of the addresses that lead there.
    #[test]
    fn other_places_count_as_changes() {
        let (mut memory, mut bank) = numbered(0x3_0000);
        let address = 0x4000_0000;
        let mut version = 0;
        let mut look = |memory: &Memory| {
            // The second is where the first one leads later, so that is watched before.
            let next = address + 0x1_0000;
            let changed = [address, next].map(|at| memory.has_changed(at, 8, version));
            memory.take_back();
            version = memory.next_version();
            changed
        };
        look(&memory);
        look(&memory);
        assert_eq!(look(&memory), [false; 2]);
        // The same once more
        memory.update(&bank);
        assert_eq!(look(&memory), [false; 2]);
        let area = bank.get(r::MC_FB_LOCATION);
        bank.set(r::MC_FB_LOCATION, area - 1);
        memory.update(&bank);
        assert_eq!(look(&memory), [true; 2]);
        assert_eq!(look(&memory), [false; 2]);
    }

    #[test]
    fn copies_may_start_and_end_anywhere() {
        // One page, and a part of another
        const BYTES: u32 = 2 * PAGE - 16;
        let cells = Arc::new(Ram::new(BYTES as usize));
        let permits = Arc::new(Permits::new(BYTES));
        let bank = Bank::new(crate::device::Chip::R300);
        let memory = Memory::new(cells, permits, BYTES, &bank);
        let mut expected: Vec<u8> = (0..BYTES).map(|n| (n % 251) as u8).collect();
        memory.store(0, &expected);
        expected.resize(BYTES as usize + 100, 0);
        for start in [
            0,
            3,
            8,
            PAGE - 5,
            PAGE - 8,
            PAGE,
            BYTES - 9,
            BYTES - 1,
            BYTES,
        ] {
            for count in [0, 1, 7, 8, 9, 40, 90] {
                let area = start as usize..start as usize + count;
                let mut seen = vec![0xff; count];
                memory.load(start, &mut seen);
                assert_eq!(seen, expected[area.clone()], "{start} {count}");
                let new: Vec<u8> = (0..count).map(|n| (n + count) as u8).collect();
                memory.store(start, &new);
                expected[area].copy_from_slice(&new);
                expected[BYTES as usize..].fill(0);
                let mut all = vec![0; expected.len()];
                memory.load(0, &mut all);
                assert!(all == expected, "{start} {count}");
            }
        }
    }
}
