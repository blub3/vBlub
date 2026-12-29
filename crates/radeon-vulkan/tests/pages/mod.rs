//! Who holds the pages of a card's memory, for memories without a card. Like the
//! real one, it does not let anybody hold a page that was not reserved before.

use std::cell::RefCell;
use std::ops::Range;

use vblub_radeon::device::Held;

pub const PAGE: u32 = 4096;

pub struct Pages {
    held: RefCell<Vec<Held>>,
    reserved: RefCell<Vec<(Range<u32>, Held)>>,
}

impl Pages {
    pub fn new(bytes: u32) -> Self {
        Self {
            held: RefCell::new(vec![Held::No; bytes.div_ceil(PAGE) as usize]),
            reserved: RefCell::default(),
        }
    }

    /// The strictest one of all these places
    pub fn held(&self, places: Range<u32>) -> Held {
        let pages = (places.start / PAGE) as usize..places.end.div_ceil(PAGE) as usize;
        let held = self.held.borrow()[pages].iter().copied().max();
        held.unwrap_or_default()
    }

    fn reserved(&self, page: u32) -> Held {
        let reserved = self.reserved.borrow();
        let here = reserved.iter().filter(|(pages, _)| pages.contains(&page));
        here.map(|(_, held)| *held).max().unwrap_or_default()
    }

    pub fn hold(&self, place: u32, held: Held) {
        let page = place / PAGE;
        let old = std::mem::replace(&mut self.held.borrow_mut()[page as usize], held);
        assert!(
            held <= old.max(self.reserved(page)),
            "page {page:#x} was not reserved: {old:?} becomes {held:?}"
        );
    }

    /// Only once for each draw or copy
    pub fn reserve(&self, places: &[(Range<u32>, Held)]) {
        let mut reserved = self.reserved.borrow_mut();
        assert!(reserved.is_empty(), "twice");
        reserved.extend(places.iter().map(|(places, held)| {
            let pages = places.start / PAGE..places.end.div_ceil(PAGE);
            (pages, *held)
        }));
    }

    pub fn end_reservation(&self) {
        self.reserved.borrow_mut().clear();
    }

    pub fn is_reserved(&self, places: Range<u32>, held: Held) -> bool {
        (places.start / PAGE..places.end.div_ceil(PAGE)).all(|page| {
            let place = page * PAGE;
            self.held(place..place + 1).max(self.reserved(page)) >= held
        })
    }
}
