//! Loads and stores.
//!
//! Like the G4, these allow any alignment for ordinary accesses. Registers
//! change only after every byte of an access has arrived, so an exception
//! leaves them as they were.

use super::ILLEGAL;
use crate::{
    cpu::Cpu, exception::Exception, instruction::Instruction, memory::Bus, mmu::Access,
    reservations::Reservation,
};

pub(super) fn require_word_alignment(address: u32) -> Result<(), Exception> {
    if address.is_multiple_of(4) {
        Ok(())
    } else {
        Err(Exception::Alignment { address })
    }
}

impl Cpu {
    pub(super) fn load_u8<B: Bus + ?Sized>(&self, bus: &B, address: u32) -> Result<u8, Exception> {
        let physical = self.translate(bus, address, Access::Load)?.physical;
        Ok(bus.read_u8(physical)?)
    }

    pub(super) fn load_u16<B: Bus + ?Sized>(
        &self,
        bus: &B,
        address: u32,
    ) -> Result<u16, Exception> {
        if !address.is_multiple_of(2) {
            return Ok(u16::from_be_bytes(self.load_bytes(bus, address)?));
        }
        let physical = self.translate(bus, address, Access::Load)?.physical;
        Ok(bus.read_u16(physical)?)
    }

    pub(super) fn load_u32<B: Bus + ?Sized>(
        &self,
        bus: &B,
        address: u32,
    ) -> Result<u32, Exception> {
        if !address.is_multiple_of(4) {
            return Ok(u32::from_be_bytes(self.load_bytes(bus, address)?));
        }
        let physical = self.translate(bus, address, Access::Load)?.physical;
        Ok(bus.read_u32(physical)?)
    }

    /// Bytes of a misaligned access, which may lie in two pages.
    fn load_bytes<B: Bus + ?Sized, const N: usize>(
        &self,
        bus: &B,
        address: u32,
    ) -> Result<[u8; N], Exception> {
        let mut bytes = [0; N];
        for (offset, byte) in (0..).zip(&mut bytes) {
            *byte = self.load_u8(bus, address.wrapping_add(offset))?;
        }
        Ok(bytes)
    }

    pub(super) fn store_u8<B: Bus + ?Sized>(
        &self,
        bus: &B,
        address: u32,
        value: u8,
    ) -> Result<(), Exception> {
        let physical = self.translate(bus, address, Access::Store)?.physical;
        Ok(bus.write_u8(physical, value)?)
    }

    pub(super) fn store_u16<B: Bus + ?Sized>(
        &self,
        bus: &B,
        address: u32,
        value: u16,
    ) -> Result<(), Exception> {
        if !address.is_multiple_of(2) {
            return self.store_bytes(bus, address, value.to_be_bytes());
        }
        let physical = self.translate(bus, address, Access::Store)?.physical;
        Ok(bus.write_u16(physical, value)?)
    }

    pub(super) fn store_u32<B: Bus + ?Sized>(
        &self,
        bus: &B,
        address: u32,
        value: u32,
    ) -> Result<(), Exception> {
        if !address.is_multiple_of(4) {
            return self.store_bytes(bus, address, value.to_be_bytes());
        }
        let physical = self.translate(bus, address, Access::Store)?.physical;
        Ok(bus.write_u32(physical, value)?)
    }

    fn store_bytes<B: Bus + ?Sized>(
        &self,
        bus: &B,
        address: u32,
        bytes: impl IntoIterator<Item = u8>,
    ) -> Result<(), Exception> {
        (0..)
            .zip(bytes)
            .try_for_each(|(offset, byte)| self.store_u8(bus, address.wrapping_add(offset), byte))
    }

    /// The fourteen basic loads and stores. `kind` is their common order in
    /// the immediate forms (opcodes 32-45) and the indexed forms; odd kinds
    /// also write the address back to `rA`.
    pub(super) fn load_store<B: Bus + ?Sized>(
        &mut self,
        kind: u32,
        i: Instruction,
        address: u32,
        bus: &B,
    ) -> Result<(), Exception> {
        let (d, a) = (i.rd(), i.ra());
        let update = kind % 2 == 1;
        let is_load = matches!(kind / 2, 0 | 1 | 4 | 5);
        if update && (a == 0 || is_load && a == d) {
            return Err(ILLEGAL);
        }
        let source = self.gpr[d];
        match kind / 2 {
            0 => self.gpr[d] = self.load_u32(bus, address)?,
            1 => self.gpr[d] = self.load_u8(bus, address)?.into(),
            2 => self.store_u32(bus, address, source)?,
            3 => self.store_u8(bus, address, source as u8)?,
            4 => self.gpr[d] = self.load_u16(bus, address)?.into(),
            5 => self.gpr[d] = self.load_u16(bus, address)? as i16 as u32,
            6 => self.store_u16(bus, address, source as u16)?,
            _ => return Err(ILLEGAL),
        }
        if update {
            self.gpr[a] = address;
        }
        Ok(())
    }

    /// `lwarx`
    pub(super) fn load_reserved<B: Bus + ?Sized>(
        &mut self,
        i: Instruction,
        address: u32,
        bus: &B,
    ) -> Result<(), Exception> {
        require_word_alignment(address)?;
        let address = self.translate(bus, address, Access::Load)?.physical;
        let version = bus.reservation_version(address);
        let value = bus.read_u32(address)?;
        self.reservation = Reservation {
            address,
            value,
            version,
        };
        self.gpr[i.rd()] = value;
        Ok(())
    }

    /// `stwcx.`: stores only if the reservation still holds.
    pub(super) fn store_conditional<B: Bus + ?Sized>(
        &mut self,
        i: Instruction,
        address: u32,
        bus: &B,
    ) -> Result<(), Exception> {
        require_word_alignment(address)?;
        let address = self.translate(bus, address, Access::Store)?.physical;
        let held = self.reservation;
        let stored = held.address == address && bus.store_reserved(held, self.gpr[i.rd()])?;
        self.reservation = Reservation::NONE;
        self.set_cr_field(0, u32::from(stored) << 1 | u32::from(self.xer.so));
        Ok(())
    }

    /// `lmw`: loads `rD` through `r31`.
    pub(super) fn load_multiple<B: Bus + ?Sized>(
        &mut self,
        i: Instruction,
        bus: &B,
    ) -> Result<(), Exception> {
        let address = self.gpr_or_zero(i.ra()).wrapping_add(i.simm());
        require_word_alignment(address)?;
        let mut loaded = self.gpr;
        for (offset, register) in (0..).step_by(4).zip(&mut loaded[i.rd()..]) {
            *register = self.load_u32(bus, address.wrapping_add(offset))?;
        }
        self.gpr = loaded;
        Ok(())
    }

    /// `stmw`: stores `rS` through `r31`.
    pub(super) fn store_multiple<B: Bus + ?Sized>(
        &mut self,
        i: Instruction,
        bus: &B,
    ) -> Result<(), Exception> {
        let address = self.gpr_or_zero(i.ra()).wrapping_add(i.simm());
        require_word_alignment(address)?;
        for (offset, register) in (0..).step_by(4).zip(&self.gpr[i.rd()..]) {
            self.store_u32(bus, address.wrapping_add(offset), *register)?;
        }
        Ok(())
    }

    /// `lswi`, `lswx`: four bytes per register from `rD` on, wrapping from
    /// `r31` to `r0`. Unfilled bytes of the last register become zero.
    pub(super) fn load_string<B: Bus + ?Sized>(
        &mut self,
        i: Instruction,
        address: u32,
        length: u32,
        bus: &B,
    ) -> Result<(), Exception> {
        let mut loaded = self.gpr;
        for offset in 0..length {
            let register = &mut loaded[(i.rd() + offset as usize / 4) % 32];
            let byte = u32::from(self.load_u8(bus, address.wrapping_add(offset))?);
            if offset % 4 == 0 {
                *register = 0;
            }
            *register |= byte << (24 - 8 * (offset % 4));
        }
        self.gpr = loaded;
        Ok(())
    }

    /// `stswi`, `stswx`
    pub(super) fn store_string<B: Bus + ?Sized>(
        &mut self,
        i: Instruction,
        address: u32,
        length: u32,
        bus: &B,
    ) -> Result<(), Exception> {
        let registers = (0..32).map(|n| self.gpr[(i.rd() + n) % 32]);
        let bytes = registers.flat_map(u32::to_be_bytes).take(length as usize);
        self.store_bytes(bus, address, bytes)
    }
}
