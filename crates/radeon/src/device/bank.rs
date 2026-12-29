//! What the registers outside the 3D part hold

use vblub_state::{Reader, State, StateError, Writer};

use super::Chip;
use super::registers::{self as r, Register};

const WORDS: usize = (r::BYTES / 4) as usize;

/// Every register has a place here, even those that nobody knows: they read as
/// they were written, which is the best guess for most.
#[derive(Debug)]
pub(super) struct Bank {
    values: Box<[u32; WORDS]>,
    chip: Chip,
}

impl Default for Bank {
    fn default() -> Self {
        let mut values = Box::new([0; WORDS]);
        for register in r::ALL {
            values[register.address as usize / 4] = register.reset;
        }
        Self {
            values,
            chip: Chip::default(),
        }
    }
}

impl Bank {
    pub fn new(chip: Chip) -> Self {
        let mut bank = Self {
            chip,
            ..Self::default()
        };
        bank.set(r::MEM_CNTL, chip.memory_width());
        // The card's memory from 0 on
        bank.set(r::MC_FB_LOCATION, (chip.memory_bytes() - 1) & 0xffff_0000);
        bank
    }

    pub fn chip(&self) -> Chip {
        self.chip
    }

    pub fn get(&self, address: u32) -> u32 {
        self.values[address as usize / 4 % WORDS]
    }

    pub fn set(&mut self, address: u32, value: u32) {
        self.values[address as usize / 4 % WORDS] = value;
    }

    /// Changes the bits of `mask` as far as the register allows it.
    pub fn write(&mut self, address: u32, value: u32, mask: u32) {
        let mask = mask & r::find(address).map_or(u32::MAX, |Register { writable, .. }| *writable);
        self.set(address, self.get(address) & !mask | value & mask);
    }
}

impl State for Bank {
    /// Few registers are used, so only those that are not zero are saved.
    fn save(&self, to: &mut Writer) {
        let Self { values, chip: _ } = self;
        let used = || (0..).zip(&**values).filter(|(_, value)| **value != 0);
        to.section("radeon registers", 1, |to| {
            to.count(used().count());
            for (n, value) in used() {
                to.u32(n);
                to.u32(*value);
            }
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("radeon registers", 1, |from, _version| {
            self.values.fill(0);
            for _ in 0..from.count(WORDS)? {
                let place = self.values.get_mut(from.u32()? as usize);
                let place = place.ok_or_else(|| from.invalid("number of a register"))?;
                *place = from.u32()?;
            }
            Ok(())
        })
    }
}
