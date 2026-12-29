//! What a processor tells the others on its bus.

/// Pages of changed code that are kept one by one
const MAX_PAGES: usize = 256;
const PAGE: u32 = 0xffff_f000;

/// The translations and the code that processors have to forget because
/// another one executed `tlbie` or `icbi`
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Notices {
    /// One bit for each class of pages that `tlbie` names, see `Tlb`
    classes: u64,
    /// Physical pages, and one bit for each of their cache lines
    code: Vec<(u32, u128)>,
    /// There were too many of them, so all code may have changed.
    all_code: bool,
}

impl Notices {
    pub fn is_empty(&self) -> bool {
        self.classes == 0 && self.code.is_empty() && !self.all_code
    }

    /// Adds the page of a `tlbie`, by effective address.
    pub fn add_translation(&mut self, address: u32) {
        self.classes |= 1 << (address >> 12 & 63);
    }

    /// Adds the cache line of an `icbi`, by physical address.
    pub fn add_code(&mut self, physical: u32) {
        if self.all_code {
            return;
        }
        let (page, line) = (physical & PAGE, 1 << (physical >> 5 & 127));
        if let Some((last, lines)) = self.code.last_mut()
            && *last == page
        {
            *lines |= line;
        } else if self.code.len() < MAX_PAGES {
            self.code.push((page, line));
        } else {
            self.code.clear();
            self.all_code = true;
        }
    }

    /// One effective address in each class whose translations changed
    pub fn translations(&self) -> impl Iterator<Item = u32> {
        (0..64)
            .filter(|class| self.classes >> class & 1 != 0)
            .map(|class| class << 12)
    }

    /// The physical pages with changed code, and one bit for each of their
    /// cache lines. None if all code may have changed.
    pub fn code(&self) -> Option<&[(u32, u128)]> {
        (!self.all_code).then_some(&self.code)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_name_classes_and_lines() {
        let mut notices = Notices::default();
        assert!(notices.is_empty());
        for address in [0x0000_1234, 0x7004_1000, 0xffff_ffff] {
            notices.add_translation(address);
        }
        for physical in [0x2000, 0x2fe4, 0x3020, 0x2040] {
            notices.add_code(physical);
        }
        assert!(!notices.is_empty());
        assert!(notices.translations().eq([0x1000, 0x3_f000]));
        let code = [(0x2000, 1 << 127 | 1), (0x3000, 2), (0x2000, 4)];
        assert_eq!(notices.code(), Some(&code[..]));
    }

    #[test]
    fn too_much_changed_code_means_all() {
        let mut notices = Notices::default();
        for n in 0..MAX_PAGES as u32 {
            notices.add_code(n << 12);
            notices.add_code(n << 12 | 32);
        }
        assert_eq!(notices.code().unwrap().len(), MAX_PAGES);
        notices.add_code(0x7000_0000);
        assert_eq!(notices.code(), None);
        notices.add_code(0);
        assert_eq!(notices.code(), None);
        assert!(!notices.is_empty());
    }
}
