//! UniNorth's own registers. They control clocks, power and bus timing, which
//! have no effect here, so they only keep what was written. The firmware looks
//! at one after sleep.

use crate::board::{Access, Outcome};
use vblub_state::{Reader, State, StateError, Writer};

const VERSION: u32 = 0x00;
/// UniNorth 1.0.7, as OpenBIOS says in its device tree
const VERSION_1_0_7: u32 = 7;

/// Here the system leaves a note for the firmware: it sleeps, or it runs.
const HARDWARE_STATE: u32 = 0x70;
const SLEEPING: u32 = 1;
const RUNNING: u32 = 2;

/// Registers that Apple's AppleUniN driver names: clock control, power
/// management, arbitration, state of the hardware, address acknowledge, clocks
/// that are stopped (two), reset of the memory controller, and PCI timeout
const STORED: [u32; 9] = [
    0x20,
    0x30,
    0x40,
    HARDWARE_STATE,
    0x100,
    0x150,
    0x160,
    0x170,
    0x2160,
];
const HARDWARE_STATE_INDEX: usize = 3;

#[derive(Default)]
pub struct UniNorth {
    stored: [[u8; 4]; STORED.len()],
}

impl UniNorth {
    /// Whether the system sleeps, with everything it needs in RAM
    pub fn sleeps(&self) -> bool {
        self.stored[HARDWARE_STATE_INDEX] == SLEEPING.to_be_bytes()
    }

    pub fn wake(&mut self) {
        self.stored[HARDWARE_STATE_INDEX] = RUNNING.to_be_bytes();
    }

    pub fn access(&mut self, offset: u32, access: Access) -> Outcome {
        let register = STORED.iter().position(|&stored| stored == offset);
        match (access, register) {
            (Access::Read(data), _) if offset == VERSION && data.len() == 4 => {
                data.copy_from_slice(&VERSION_1_0_7.to_be_bytes());
            }
            (Access::Read(data), Some(n)) if data.len() == 4 => {
                data.copy_from_slice(&self.stored[n]);
            }
            (Access::Write(data), Some(n)) if data.len() == 4 => {
                self.stored[n].copy_from_slice(data);
            }
            _ => return Outcome::UnknownRegister,
        }
        Outcome::Done
    }
}

impl State for UniNorth {
    fn save(&self, to: &mut Writer) {
        let Self { stored } = self;
        to.section("uni-north", 1, |to| {
            stored.iter().for_each(|register| to.u8s(register));
        });
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("uni-north", 1, |from, _| {
            for register in &mut self.stored {
                *register = from.u8s()?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use vblub_state::testing;

    fn example() -> UniNorth {
        let mut uni_north = UniNorth::default();
        for (n, offset) in (1..).zip(STORED) {
            uni_north.access(offset, Access::Write(&[n, 0, 0, 2 * n]));
        }
        uni_north
    }

    #[test]
    fn registers_come_back() {
        let mut copy = UniNorth::default();
        testing::transfer(&example(), &mut copy);
        for (n, offset) in (1..).zip(STORED) {
            let mut data = [0; 4];
            copy.access(offset, Access::Read(&mut data));
            assert_eq!(data, [n, 0, 0, 2 * n]);
        }
    }

    #[test]
    fn firmware_learns_about_sleep() {
        let mut uni_north = UniNorth::default();
        assert!(!uni_north.sleeps());
        uni_north.access(HARDWARE_STATE, Access::Write(&[0, 0, 0, 1]));
        assert!(uni_north.sleeps());
        uni_north.wake();
        assert!(!uni_north.sleeps());
    }

    #[test]
    fn damaged_state_is_harmless() {
        testing::damage(&example(), UniNorth::default, |_| {});
    }
}
