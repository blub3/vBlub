//! Special-purpose registers and other supervisor instructions.

use super::{ILLEGAL, PRIVILEGED};
use crate::{
    cpu::{Cpu, OTHER_SPRS, Xer},
    exception::Exception,
    hid0,
    instruction::Instruction,
    memory::Bus,
    msr,
};

/// Position of a register that only stores its value.
fn other_spr(number: u32) -> Result<usize, Exception> {
    OTHER_SPRS
        .iter()
        .position(|spr| u32::from(*spr) == number)
        .ok_or(ILLEGAL)
}

/// Which BAT register of a pair array `number` means, counted from `first`.
fn bat_index(number: u32, first: u32) -> (usize, usize) {
    let n = (number - first) as usize;
    (n / 2, n % 2)
}

impl Cpu {
    pub(super) fn require_supervisor(&self) -> Result<(), Exception> {
        if self.msr & msr::PR == 0 {
            Ok(())
        } else {
            Err(PRIVILEGED)
        }
    }

    /// Registers whose number has bit 0x10 belong to supervisor mode.
    fn check_spr_access(&self, number: u32) -> Result<(), Exception> {
        if number & 0x10 != 0 {
            self.require_supervisor()
        } else {
            Ok(())
        }
    }

    pub(super) fn read_spr(&self, number: u32) -> Result<u32, Exception> {
        self.check_spr_access(number)?;
        Ok(match number {
            1 => self.xer.bits(),
            8 => self.lr,
            9 => self.ctr,
            18 => self.dsisr,
            19 => self.dar,
            22 => self.decrementer,
            25 => self.sdr1,
            26 => self.srr0,
            27 => self.srr1,
            // The 7400 makes no difference between `mftb` and `mfspr` (MPC7410
            // 2.3.5.1, p. 2-68). For the 7450 family, the lists of registers only
            // name `mftb` (MPC7450 p. 2-6, p. 2-95), but the table of times has
            // "mfspr (Time Base)" (p. 6-42). That it is illegal is a guess.
            268 | 269 if self.is_7400() => self.read_time_base(number)?,
            272..=279 => self.sprg[number as usize - 272],
            287 => self.pvr,
            528..=535 | 560..=567 => {
                let (bat, half) = ibat(number);
                self.ibat[bat][half]
            }
            536..=543 | 568..=575 => {
                let (bat, half) = dbat(number);
                self.dbat[bat][half]
            }
            // User mode reads the performance monitor through these copies.
            928..=943 => self.other_sprs[other_spr(number + 16)?],
            1008 => self.hid0,
            // The thermometer. The manual of the 7450 family has none, but two
            // systems for Macs with a 7455 need it: the kernel of Mac OS X 10.2
            // reads THRM3 when it returns from exceptions, and Mac OS 9.2.2 waits
            // until THRM1 says that a comparison is finished. So THRM1 and THRM2
            // always say: finished, cooler than the limit. THRM3 says: off.
            1020 | 1021 => 1 << 30,
            1022 => 0,
            1023 => self.pir,
            _ => self.other_sprs[other_spr(number)?],
        })
    }

    pub(super) fn write_spr(&mut self, number: u32, value: u32) -> Result<(), Exception> {
        self.check_spr_access(number)?;
        match number {
            1 => self.xer = Xer::from_bits(value),
            8 => self.lr = value,
            9 => self.ctr = value,
            18 => self.dsisr = value,
            19 => self.dar = value,
            22 => {
                // Software can also cause the interrupt by setting the sign.
                if self.decrementer >> 31 == 0 && value >> 31 != 0 {
                    self.decrementer_pending = true;
                }
                self.decrementer = value;
            }
            25 => {
                self.sdr1 = value;
                self.tlb.clear();
            }
            26 => self.srr0 = value,
            27 => self.srr1 = value,
            272..=279 => self.sprg[number as usize - 272] = value,
            // Time base, lower and upper half
            284 => self.time_base = self.time_base & !0xffff_ffff | u64::from(value),
            285 => self.time_base = self.time_base & 0xffff_ffff | u64::from(value) << 32,
            528..=535 | 560..=567 => {
                let (bat, half) = ibat(number);
                self.tlb.expect_blocks(|| self.blocks());
                self.ibat[bat][half] = value;
            }
            536..=543 | 568..=575 => {
                let (bat, half) = dbat(number);
                self.tlb.expect_blocks(|| self.blocks());
                self.dbat[bat][half] = value;
            }
            1008 => {
                self.tlb.expect_blocks(|| self.blocks());
                self.hid0 = value & !(hid0::ICFI | hid0::DCFI);
            }
            // Limits of the thermometer make no difference.
            1020..=1022 => {}
            1023 => self.pir = value,
            // Cache control: invalidating and flushing finish at once.
            1014 => self.other_sprs[other_spr(number)?] = value & !(1 << 23),
            1017 => self.other_sprs[other_spr(number)?] = value & !(1 << 21 | 1 << 11),
            1018 => self.other_sprs[other_spr(number)?] = value & !(1 << 11 | 1 << 10),
            _ => self.other_sprs[other_spr(number)?] = value,
        }
        Ok(())
    }

    /// `mftb`, which user mode may use.
    pub(super) fn read_time_base(&self, number: u32) -> Result<u32, Exception> {
        match number {
            268 => Ok(self.time_base as u32),
            269 => Ok((self.time_base >> 32) as u32),
            _ => Err(ILLEGAL),
        }
    }

    /// The supervisor instructions with primary opcode 31. Returns false for
    /// other instructions.
    pub(super) fn supervisor_instruction<B: Bus + ?Sized>(
        &mut self,
        i: Instruction,
        bus: &B,
    ) -> Result<bool, Exception> {
        let operation = i.extended_opcode();
        if !matches!(operation, 83 | 146 | 210 | 242 | 306 | 566 | 595 | 659) {
            return Ok(false);
        }
        self.require_supervisor()?;
        let direct = i.ra() & 15;
        let indirect = (self.gpr[i.rb()] >> 28) as usize;
        match operation {
            83 => self.gpr[i.rd()] = self.msr,                     // mfmsr
            146 => self.msr = self.gpr[i.rd()] & msr::IMPLEMENTED, // mtmsr
            210 => self.sr[direct] = self.gpr[i.rd()],             // mtsr
            242 => self.sr[indirect] = self.gpr[i.rd()],           // mtsrin
            595 => self.gpr[i.rd()] = self.sr[direct],             // mfsr
            659 => self.gpr[i.rd()] = self.sr[indirect],           // mfsrin
            // tlbie
            306 => {
                let address = self.gpr[i.rb()];
                self.tlb.drop_class(address);
                bus.announce_translation(address);
            }
            _ => bus.wait_for_others(), // tlbsync
        }
        Ok(true)
    }
}

fn ibat(number: u32) -> (usize, usize) {
    match number {
        560.. => bat_index(number, 560 - 8),
        _ => bat_index(number, 528),
    }
}

fn dbat(number: u32) -> (usize, usize) {
    match number {
        568.. => bat_index(number, 568 - 8),
        _ => bat_index(number, 536),
    }
}
