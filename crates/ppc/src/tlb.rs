//! The translation cache (TLB).
//!
//! Like the real one, it may keep a translation after software changed the
//! page table, until `tlbie` names the page. Block translations are kept here
//! too, so it belongs to one set of values in their registers. Mac OS 9 writes
//! these registers for every task, mostly the same values again, and does so
//! while no address is translated. So they are compared only when the next one
//! is.

use crate::mmu::{Access, Translation};
use std::cell::Cell;

/// `tlbie` drops everything whose page number ends in the same six bits, as
/// on the G4: Darwin empties the whole TLB with 64 of them.
const CLASSES: u32 = 64;
/// Entries for each kind of access, a multiple of `CLASSES`
const ENTRIES: usize = 256;

const PAGE: u32 = 0xffff_f000;
/// In a tag, next to the page address. Without `VALID`, an entry is empty.
const VALID: u32 = 1;
const USER: u32 = 2;
/// Not in the tag of any entry, so that none is found
const UNCERTAIN: u32 = 4;

/// The registers for blocks: for instructions, for data, and whether the upper
/// four of each count
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct Blocks {
    pub instructions: [[u32; 2]; 8],
    pub data: [[u32; 2]; 8],
    pub all: bool,
}

#[derive(Clone, Copy, Default)]
struct Entry {
    tag: u32,
    /// The segment register, so that writing one needs no other action
    segment: u32,
    /// Where the page starts
    target: Translation,
}

type Entries = [Cell<Entry>; ENTRIES];

/// Not part of the processor's visible state: copies start empty, and two
/// processors that differ only here are equal.
pub struct Tlb {
    fetch: Entries,
    load: Entries,
    /// Only pages whose changed bit is set already
    store: Entries,
    /// `UNCERTAIN` since a register for blocks was written, otherwise 0
    state: Cell<u32>,
    /// What the entries belong to, if the state is uncertain
    blocks: Cell<Blocks>,
}

fn index(address: u32) -> usize {
    (address >> 12) as usize % ENTRIES
}

fn tag(address: u32, user: bool) -> u32 {
    address & PAGE | VALID | if user { USER } else { 0 }
}

impl Tlb {
    #[inline(always)]
    fn entry(&self, address: u32, access: Access) -> &Cell<Entry> {
        let entries = match access {
            Access::Fetch => &self.fetch,
            Access::Load => &self.load,
            Access::Store => &self.store,
        };
        &entries[index(address)]
    }

    #[inline(always)]
    pub(crate) fn find(
        &self,
        address: u32,
        access: Access,
        user: bool,
        segment: u32,
    ) -> Option<Translation> {
        let entry = self.entry(address, access).get();
        let tag = tag(address, user) | self.state.get();
        (entry.tag == tag && entry.segment == segment).then_some(Translation {
            physical: entry.target.physical | address & !PAGE,
            ..entry.target
        })
    }

    pub(crate) fn insert(
        &self,
        address: u32,
        access: Access,
        user: bool,
        segment: u32,
        translation: Translation,
    ) {
        self.entry(address, access).set(Entry {
            tag: tag(address, user),
            segment,
            target: Translation {
                physical: translation.physical & PAGE,
                ..translation
            },
        });
    }

    /// Has to be called before a register for blocks changes, with the values
    /// until now.
    pub(crate) fn expect_blocks(&self, now: impl FnOnce() -> Blocks) {
        if self.state.get() == 0 {
            self.state.set(UNCERTAIN);
            self.blocks.set(now());
        }
    }

    /// Whether `expect_blocks` was called since the last `settle`
    pub(crate) fn is_uncertain(&self) -> bool {
        self.state.get() != 0
    }

    /// Keeps the entries only if they belong to these blocks.
    pub(crate) fn settle(&self, blocks: &Blocks) {
        if self.blocks.get() != *blocks {
            self.clear();
        }
        self.state.set(0);
    }

    /// `tlbie`
    pub(crate) fn drop_class(&self, address: u32) {
        let class = (address >> 12 & (CLASSES - 1)) as usize;
        for entries in [&self.fetch, &self.load, &self.store] {
            for entry in entries.iter().skip(class).step_by(CLASSES as usize) {
                entry.take();
            }
        }
    }

    pub(crate) fn clear(&self) {
        for entry in self.fetch.iter().chain(&self.load).chain(&self.store) {
            entry.take();
        }
    }
}

impl Default for Tlb {
    fn default() -> Self {
        let empty = || std::array::from_fn(|_| Cell::default());
        Self {
            fetch: empty(),
            load: empty(),
            store: empty(),
            state: Cell::new(0),
            blocks: Cell::default(),
        }
    }
}

impl Clone for Tlb {
    fn clone(&self) -> Self {
        Self::default()
    }
}

impl PartialEq for Tlb {
    fn eq(&self, _: &Self) -> bool {
        true
    }
}

impl Eq for Tlb {}

impl std::fmt::Debug for Tlb {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tlb")
    }
}
