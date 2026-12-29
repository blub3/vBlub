//! Reservations of processors that run at the same time.

use crate::memory::BusError;
use std::sync::atomic::{
    AtomicU64,
    Ordering::{Acquire, Relaxed, Release},
};

/// Set by `lwarx`, consumed by `stwcx.`.
///
/// `stwcx.` succeeds if memory still holds `value`. Real hardware watches for
/// stores instead, so it also fails when another processor stored the same
/// value again, and succeeds after a store by this processor to that word.
/// [`Counters`] find the first of these where it matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(C)]
pub struct Reservation {
    /// Physical address, always a multiple of 4 except in `NONE`
    pub address: u32,
    pub value: u32,
    /// See [`Counters::version`]; always 0 without them
    pub version: u64,
}

impl Reservation {
    pub const NONE: Self = Self {
        address: u32::MAX,
        value: 0,
        version: 0,
    };
}

impl Default for Reservation {
    fn default() -> Self {
        Self::NONE
    }
}

/// Count the words that `stwcx.` stored, for processors that run at the same
/// time.
///
/// Without them, `stwcx.` cannot see that others changed a word and changed it
/// back. For locks and numbers that is harmless, but systems also have lists
/// whose first element is taken like this: `lwarx` finds the element, a load its
/// successor, and `stwcx.` makes that the first one. If another processor
/// meanwhile takes both and returns the first, the successor is in use.
///
/// Plain stores are not counted. A processor that puts the same value back with
/// one of them goes unnoticed.
pub struct Counters {
    /// One for all lines of 32 bytes, the unit of the G4, with the same lower
    /// address bits. It is odd while a processor decides whether it may store.
    counters: Box<[Counter; Self::COUNT]>,
}

/// Alone in its cache line of the host, so that locks next to each other do not
/// get slower than they are
#[derive(Default)]
#[repr(C, align(64))]
struct Counter(AtomicU64);

impl Default for Counters {
    fn default() -> Self {
        let counters: Box<[Counter]> = (0..Self::COUNT).map(|_| Counter::default()).collect();
        let counters = counters.try_into().ok();
        Self {
            counters: counters.expect("the length is right"),
        }
    }
}

impl Counters {
    /// How many there are, a power of two
    pub const COUNT: usize = 1024;
    /// Bytes from one to the next
    pub const STRIDE: usize = size_of::<Counter>();
    /// Bytes of the guest that share one
    pub const LINE: u32 = 32;

    /// Where the first one is, for translated code. A counter has 64 bits.
    pub fn as_ptr(&self) -> *const AtomicU64 {
        self.counters.as_ptr().cast()
    }

    fn counter(&self, address: u32) -> &AtomicU64 {
        &self.counters[(address / Self::LINE) as usize % Self::COUNT].0
    }

    /// What `lwarx` has to remember. It asks for this before it reads the word:
    /// if the word changes in between, `stwcx.` fails without need, and the
    /// guest tries again.
    pub fn version(&self, address: u32) -> u64 {
        // If another processor is just deciding, its word is not stored yet, or
        // this version will be out of date.
        self.counter(address).load(Acquire) & !1
    }

    /// `stwcx.`: calls `exchange` if nobody has stored since the reservation,
    /// and returns whether it stored. Never waits for another processor.
    pub fn store(
        &self,
        held: Reservation,
        exchange: impl FnOnce() -> Result<bool, BusError>,
    ) -> Result<bool, BusError> {
        let counter = self.counter(held.address);
        let (free, taken) = (held.version, held.version | 1);
        if counter
            .compare_exchange(free, taken, Acquire, Relaxed)
            .is_err()
        {
            return Ok(false);
        }
        let result = exchange();
        let is_stored = matches!(result, Ok(true));
        counter.store(free + 2 * u64::from(is_stored), Release);
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn counters_find_words_that_changed_and_changed_back() {
        let counters = Counters::default();
        let held = |address| Reservation {
            address,
            value: 0,
            version: counters.version(address),
        };
        let store = |held, stored| counters.store(held, || Ok(stored)).unwrap();
        let (first, second, far) = (held(0x1000), held(0x101c), held(0x1020));
        // The value is another one, so nothing was stored.
        assert!(!store(first, false));
        assert!(store(first, true));
        // The same line. The value does not count any more.
        assert!(!store(first, true) && !store(second, true));
        assert!(store(far, true));
        assert!(store(held(0x1000), true));
        // An error gives the counter back.
        let error = Err(BusError { address: 0x1000 });
        assert_eq!(counters.store(held(0x1000), || error), error);
        assert!(store(held(0x1000), true));
    }

    #[test]
    fn nobody_stores_while_another_one_decides() {
        let counters = Counters::default();
        let held = |address| Reservation {
            address,
            value: 0,
            version: counters.version(address),
        };
        let before = held(0);
        let outer = counters.store(before, || {
            let inside = held(0);
            assert_eq!(inside, before);
            for held in [before, inside] {
                assert_eq!(counters.store(held, || unreachable!()), Ok(false));
            }
            Ok(true)
        });
        assert_eq!(outer, Ok(true));
        assert_eq!(counters.store(before, || unreachable!()), Ok(false));
    }

    #[test]
    fn counters_lie_where_translated_code_looks_for_them() {
        let counters = Counters::default();
        let start = counters.as_ptr().addr();
        for (address, n) in [(0, 0), (31, 0), (32, 1), (0x7fff, 1023), (0x1_0040, 2)] {
            let place = std::ptr::from_ref(counters.counter(address)).addr();
            assert_eq!(place, start + n * Counters::STRIDE, "{address:#x}");
        }
        assert_eq!(start % 64, 0);
    }
}
