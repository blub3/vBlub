//! The chip between the network card and the cable. Software reaches its 16-bit
//! registers over two wires (IEEE 802.3, clause 22).
//!
//! This one is a Broadcom BCM5201, which many Power Macs G4 have. Darwin's
//! AppleGMACEthernet driver shows what is asked of it.

use vblub_state::{Reader, State, StateError, Writer};

const CONTROL: usize = 0;
const STATUS: usize = 1;
const IDENTIFIER: usize = 2;
const ADVERTISED: usize = 4;
const PARTNER: usize = 5;
const EXPANSION: usize = 6;
/// Only the BCM5201 has this one: what speed is in use
const AUXILIARY_STATUS: usize = 0x18;

// Control
const RESET: u16 = 1 << 15;
const FAST: u16 = 1 << 13;
const NEGOTIATE: u16 = 1 << 12;
const POWER_DOWN: u16 = 1 << 11;
/// Does its work at once
const NEGOTIATE_AGAIN: u16 = 1 << 9;
const FULL_DUPLEX: u16 = 1 << 8;

// Status
/// 10 and 100 Mbit/s, both with half and full duplex; can negotiate; has
/// further registers
const ABILITIES: u16 = 0x7809;
const NEGOTIATED: u16 = 1 << 5;
const LINK: u16 = 1 << 2;

/// The same speeds as `ABILITIES`, for `ADVERTISED` and `PARTNER`
const ALL_SPEEDS: u16 = 0x01e1;
const ACKNOWLEDGED: u16 = 1 << 14;

#[derive(Debug, PartialEq)]
pub struct Phy {
    registers: [u16; 32],
}

impl Default for Phy {
    fn default() -> Self {
        let mut registers = [0; 32];
        registers[CONTROL] = FAST | NEGOTIATE;
        registers[IDENTIFIER..][..2].copy_from_slice(&[0x0040, 0x6212]);
        registers[ADVERTISED] = ALL_SPEEDS;
        Self { registers }
    }
}

impl Phy {
    /// `cable` tells whether somebody is at its other end.
    pub fn read(&self, register: usize, cable: bool) -> u16 {
        let control = self.registers[CONTROL];
        let link = cable && control & POWER_DOWN == 0;
        let negotiated = link && control & NEGOTIATE != 0;
        match register {
            STATUS => {
                let link = if link { LINK } else { 0 };
                ABILITIES | link | if negotiated { NEGOTIATED } else { 0 }
            }
            PARTNER if negotiated => ACKNOWLEDGED | ALL_SPEEDS,
            EXPANSION => negotiated.into(),
            AUXILIARY_STATUS if link => self.speed(),
            PARTNER | AUXILIARY_STATUS => 0,
            _ => self.registers[register],
        }
    }

    /// Bit 0 for full duplex, bit 1 for 100 Mbit/s
    fn speed(&self) -> u16 {
        let control = self.registers[CONTROL];
        if control & NEGOTIATE == 0 {
            return u16::from(control & FAST != 0) << 1 | u16::from(control & FULL_DUPLEX != 0);
        }
        // The other side can do everything, so the best that is offered counts.
        let offered = self.registers[ADVERTISED] >> 5 & 15;
        offered.checked_ilog2().unwrap_or(0) as u16
    }

    pub fn write(&mut self, register: usize, value: u16) {
        match register {
            CONTROL if value & RESET != 0 => *self = Self::default(),
            CONTROL => self.registers[CONTROL] = value & !NEGOTIATE_AGAIN,
            STATUS | PARTNER | EXPANSION | AUXILIARY_STATUS => {}
            _ if (IDENTIFIER..IDENTIFIER + 2).contains(&register) => {}
            // Mostly settings for its power and lights
            _ => self.registers[register] = value,
        }
    }
}

impl State for Phy {
    fn save(&self, to: &mut Writer) {
        let Self { registers } = self;
        to.section("phy", 1, |to| to.u16s(registers));
    }

    fn restore(&mut self, from: &mut Reader) -> Result<(), StateError> {
        from.section("phy", 1, |from, _| {
            self.registers = from.u16s()?;
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn link_follows_the_cable() {
        let mut phy = Phy::default();
        assert_eq!(
            (phy.read(STATUS, false), phy.read(PARTNER, false)),
            (0x7809, 0)
        );
        assert_eq!(phy.read(AUXILIARY_STATUS, false), 0);
        assert_eq!(
            (phy.read(STATUS, true), phy.read(PARTNER, true)),
            (0x782d, 0x41e1)
        );
        phy.write(CONTROL, POWER_DOWN | NEGOTIATE);
        assert_eq!(phy.read(STATUS, true), 0x7809);
        phy.write(CONTROL, RESET | POWER_DOWN);
        assert_eq!(phy, Phy::default());
        // What cannot be written
        for register in [STATUS, 2, 3, PARTNER, EXPANSION, AUXILIARY_STATUS] {
            phy.write(register, 0x5555);
        }
        assert_eq!(phy, Phy::default());
    }

    #[test]
    fn speed_is_the_best_offered_or_the_chosen_one() {
        let mut phy = Phy::default();
        for (offered, speed) in [(0x1e1, 3), (0xe1, 2), (0x61, 1), (0x21, 0), (1, 0)] {
            phy.write(ADVERTISED, offered);
            assert_eq!(phy.read(AUXILIARY_STATUS, true), speed);
        }
        for (control, speed) in [(0, 0), (FULL_DUPLEX, 1), (FAST, 2), (FAST | FULL_DUPLEX, 3)] {
            phy.write(CONTROL, control);
            assert_eq!(phy.read(AUXILIARY_STATUS, true), speed);
            assert_eq!(phy.read(STATUS, true), 0x780d);
        }
    }
}
