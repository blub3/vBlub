//! What processors may do with the card's memory without asking the card. They
//! look here while they run, so there is no lock: whoever changes the card may
//! wait until they stand.
//!
//! A page becomes free at any time, but only after its pixels are in the memory.
//! Before the card touches a page that it forbids, all processors have to forget
//! it, and none of them may run meanwhile: a [halt](Halt). That is only necessary
//! if one of them was given the page. So each page has marks for that, in the same
//! byte as what is allowed:
//!
//! - A processor only gets a page by changing the byte from "allowed" to "allowed
//!   and given" in one step, or by finding it like that.
//! - The card forbids a page in one step, too, and sees the marks from before.
//! - Marks only go away while nobody runs, and then all forget their pages.
//!
//! All steps at one byte have an order that everybody agrees on. If the processor
//! was first, the card sees the mark, and halts. If the card was first, the
//! processor's step fails, and it sees that the page is forbidden. It can not get
//! the page from an old value either: if that has no mark, it has to change it,
//! which only works with the newest one. If it has one, the card sees that mark as
//! well, or it was from before a halt, and after that nobody finds such old values.
//!
//! The [`View`] has no marks, so it only changes in a halt.

use std::sync::{
    OnceLock,
    atomic::{
        AtomicU8, AtomicU32, AtomicU64,
        Ordering::{AcqRel, Acquire, Relaxed},
    },
};

use super::aperture::View;
use super::memory::PAGE;

/// Bits for each page
pub(super) const READ: u8 = 1;
pub(super) const WRITE: u8 = 2;
/// How much higher the bits are that tell which of these somebody was given
const GIVEN: u32 = 2;

/// Waits until no processor runs and calls the function. Before they go on, they
/// forget all pages. Whoever calls it does not run, and has the lock of the card.
pub type Halt = Box<dyn Fn(&mut dyn FnMut()) + Send + Sync>;

pub struct Permits {
    pages: Box<[AtomicU8]>,
    /// The pages with marks, one bit each, so that nobody has to look at all
    given: Box<[AtomicU64]>,
    halt: OnceLock<Halt>,
    view: [AtomicU32; View::WORDS],
}

impl Permits {
    /// Everything is allowed, as nobody has anything of the memory.
    pub(super) fn new(bytes: u32) -> Self {
        let pages = (0..bytes.div_ceil(PAGE)).map(|_| AtomicU8::new(READ | WRITE));
        Self {
            pages: pages.collect(),
            given: (0..bytes.div_ceil(PAGE).div_ceil(64))
                .map(|_| AtomicU64::new(0))
                .collect(),
            halt: OnceLock::new(),
            view: Default::default(),
        }
    }

    /// Where in the card's memory the 4 KB page of the memory area at `offset`
    /// is, if a processor may use it directly, also for writes if `write` is set.
    /// The answer is good until the processor stands.
    pub fn find(&self, offset: u32, write: bool) -> Option<u32> {
        let view = View::from_words(self.view.each_ref().map(|word| word.load(Relaxed)));
        let place = view.plain_page(offset & !(PAGE - 1))?;
        self.give(place, write).then_some(place)
    }

    /// For processors with threads. Without it, there is always just one that
    /// could use a page, and it is at the card as long as that does something.
    /// Then it is enough if it forgets its pages afterwards.
    ///
    /// # Panics
    /// If there is one already.
    pub fn set_halt(&self, halt: Halt) {
        assert!(self.halt.set(halt).is_ok(), "one way to halt is enough");
    }

    pub(super) fn halt(&self) -> Option<&Halt> {
        self.halt.get()
    }

    /// Whether the page is allowed. Then it has a mark from now on.
    fn give(&self, place: u32, write: bool) -> bool {
        let n = (place / PAGE) as usize;
        let Some(page) = self.pages.get(n) else {
            return true;
        };
        let wanted = if write { WRITE } else { READ };
        let mark = wanted << GIVEN;
        // Who sees that a page is free also sees its pixels.
        let mut now = page.load(Acquire);
        loop {
            if now & wanted == 0 {
                return false;
            }
            if now & mark != 0 {
                return true;
            }
            match page.compare_exchange_weak(now, now | mark, AcqRel, Acquire) {
                Ok(_) => break,
                Err(newer) => now = newer,
            }
        }
        // Marks go away while nobody runs, so not between these two steps.
        self.given[n / 64].fetch_or(1 << (n % 64), Relaxed);
        true
    }

    pub(super) fn allows(&self, place: u32, write: bool) -> bool {
        let wanted = if write { WRITE } else { READ };
        let page = self.pages.get((place / PAGE) as usize);
        page.is_none_or(|page| page.load(Acquire) & wanted != 0)
    }

    /// Returns whether a processor may still use the page in a way that is
    /// forbidden now, until the next halt.
    pub(super) fn set(&self, page: usize, allowed: u8) -> bool {
        let page = &self.pages[page];
        let mut old = page.load(Relaxed);
        while let Err(newer) =
            page.compare_exchange_weak(old, old >> GIVEN << GIVEN | allowed, AcqRel, Relaxed)
        {
            old = newer;
        }
        old >> GIVEN & !allowed != 0
    }

    /// All processors forget their pages. Nobody runs.
    pub(super) fn take_back(&self) {
        for (word, first) in self.given.iter().zip((0..).step_by(64)) {
            let mut marked = word.swap(0, Relaxed);
            while marked != 0 {
                let page = first + marked.trailing_zeros() as usize;
                self.pages[page].fetch_and(READ | WRITE, Relaxed);
                marked &= marked - 1;
            }
        }
    }

    /// Shows the memory in another way. Nobody runs.
    pub(super) fn show(&self, view: &View) {
        for (word, new) in self.view.iter().zip(view.to_words()) {
            word.store(new, Relaxed);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        hint,
        sync::atomic::{AtomicBool, AtomicU32, Ordering::Release},
        thread,
    };

    /// A processor asks for a page just when the card forbids it. If it gets the
    /// page, the card knows.
    #[test]
    fn nobody_gets_a_page_unnoticed() {
        const ROUNDS: u32 = 200_000;
        const N: usize = 70;
        let permits = &Permits::new(100 * PAGE);
        let place = N as u32 * PAGE;
        let rounds = &[const { AtomicU32::new(0) }; 2];
        let has_page = &AtomicBool::new(false);
        // Waits until the other one is as far.
        let meet = |number: usize, round| {
            rounds[number].store(round, Release);
            let mut looks = 0_u32;
            while rounds[1 - number].load(Acquire) < round {
                looks += 1;
                if looks > 10_000 {
                    thread::yield_now();
                }
                hint::spin_loop();
            }
        };
        let wait = |count| (0..count).for_each(|_| hint::spin_loop());
        // A panic would let the other thread wait for ever.
        let (mut both, mut neither, mut wrong) = (0, 0, 0);
        thread::scope(|scope| {
            scope.spawn(move || {
                for round in 0..ROUNDS {
                    meet(0, 2 * round + 1);
                    wait(round % 7);
                    has_page.store(permits.give(place, round % 2 == 0), Relaxed);
                    meet(0, 2 * round + 2);
                }
            });
            for round in 0..ROUNDS {
                meet(1, 2 * round + 1);
                wait(round / 7 % 7);
                let is_used = permits.set(N, 0);
                meet(1, 2 * round + 2);
                // The other one does nothing until the next round.
                let has_page = has_page.load(Acquire);
                both += u32::from(has_page && is_used);
                neither += u32::from(!has_page && !is_used);
                permits.take_back();
                let is_clean = permits.pages[N].load(Relaxed) == 0;
                wrong += u32::from(has_page != is_used || !is_clean);
                permits.set(N, READ | WRITE);
            }
        });
        assert_eq!(wrong, 0);
        // Otherwise they never met.
        assert!(both > 0 && neither > 0, "{both} {neither}");
    }

    #[test]
    fn only_what_is_used_matters() {
        let permits = Permits::new(2 * PAGE);
        assert!(permits.give(PAGE, false));
        assert!(!permits.set(1, READ));
        assert!(!permits.give(PAGE, true) && permits.give(PAGE, false));
        assert!(permits.set(1, 0));
        // As long as nobody has forgotten it
        assert!(!permits.set(1, READ | WRITE) && permits.set(1, 0));
        permits.take_back();
        assert!(!permits.set(1, 0));
        assert!(!permits.set(1, READ | WRITE) && permits.give(PAGE, true));
        assert!(permits.set(1, READ));
    }
}
