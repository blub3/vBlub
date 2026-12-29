//! Memory translation: block address translation (BAT) registers, segments
//! and the hashed page table (PEM, chapter 7).
//!
//! Results are kept in the [TLB](crate::tlb); this is what happens when it
//! does not have the page.

use crate::{
    cpu::Cpu,
    exception::Exception,
    memory::{Bus, BusError},
    msr,
    tlb::Blocks,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Access {
    Fetch,
    Load,
    Store,
}

/// Where an effective address leads.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Translation {
    pub physical: u32,
    pub attributes: u32,
}

/// Storage attributes, in the position that BATs and page table entries have.
const WRITE_THROUGH: u32 = 0x40;
const CACHE_INHIBITED: u32 = 0x20;
const GUARDED: u32 = 0x08;
const ATTRIBUTES: u32 = 0x78;

impl Translation {
    /// Whether `dcbz` can work here.
    pub fn is_write_back(self) -> bool {
        self.attributes & (WRITE_THROUGH | CACHE_INHIBITED) == 0
    }
}

enum Fault {
    NoTranslation,
    Protection,
    /// Direct-store segments, which the G4 does not have.
    DirectStore,
    /// Instructions in a no-execute segment or guarded memory.
    NoExecute,
    Bus(BusError),
}

impl From<BusError> for Fault {
    fn from(error: BusError) -> Self {
        Self::Bus(error)
    }
}

impl Fault {
    fn into_exception(self, address: u32, access: Access) -> Exception {
        let cause = match self {
            Self::NoTranslation => 0x4000_0000,
            Self::Protection => 0x0800_0000,
            Self::DirectStore | Self::NoExecute if access == Access::Fetch => 0x1000_0000,
            Self::DirectStore | Self::NoExecute => 0x0400_0000,
            Self::Bus(error) => return error.into(),
        };
        match access {
            Access::Fetch => Exception::InstructionStorage { cause },
            Access::Load => Exception::DataStorage { address, cause },
            Access::Store => Exception::DataStorage {
                address,
                cause: cause | 0x0200_0000,
            },
        }
    }
}

const SR_DIRECT_STORE: u32 = 1 << 31;
const SR_SUPERVISOR_KEY: u32 = 1 << 30;
const SR_USER_KEY: u32 = 1 << 29;
const SR_NO_EXECUTE: u32 = 1 << 28;

const PTE_VALID: u32 = 1 << 31;
const PTE_SECONDARY: u32 = 1 << 6;
const PTE_REFERENCED: u32 = 1 << 8;
const PTE_CHANGED: u32 = 1 << 7;

impl Cpu {
    /// Physical address for data at `address`, or None if the access would raise
    /// an exception.
    pub fn data_address<B: Bus + ?Sized>(&self, bus: &B, address: u32, store: bool) -> Option<u32> {
        Some(self.data_translation(bus, address, store)?.0)
    }

    /// The same, and whether `dcbz` can work there.
    pub fn data_translation<B: Bus + ?Sized>(
        &self,
        bus: &B,
        address: u32,
        store: bool,
    ) -> Option<(u32, bool)> {
        let access = if store { Access::Store } else { Access::Load };
        let translation = self.translate(bus, address, access).ok()?;
        Some((translation.physical, translation.is_write_back()))
    }

    /// The same for an instruction.
    pub fn code_address<B: Bus + ?Sized>(&self, bus: &B, address: u32) -> Option<u32> {
        Some(self.translate(bus, address, Access::Fetch).ok()?.physical)
    }

    /// Finds the physical address behind `address`, and checks and records the
    /// access.
    #[inline(always)]
    pub(crate) fn translate<B: Bus + ?Sized>(
        &self,
        bus: &B,
        address: u32,
        access: Access,
    ) -> Result<Translation, Exception> {
        let enabled = match access {
            Access::Fetch => msr::IR,
            Access::Load | Access::Store => msr::DR,
        };
        if self.msr & enabled == 0 {
            return Ok(Translation {
                physical: address,
                attributes: 0,
            });
        }
        let user = self.msr & msr::PR != 0;
        let segment = self.sr[(address >> 28) as usize];
        match self.tlb.find(address, access, user, segment) {
            Some(translation) => Ok(translation),
            None => self.translate_slowly(bus, address, access),
        }
    }

    #[inline(never)]
    fn translate_slowly<B: Bus + ?Sized>(
        &self,
        bus: &B,
        address: u32,
        access: Access,
    ) -> Result<Translation, Exception> {
        if self.tlb.is_uncertain() {
            self.tlb.settle(&self.blocks());
            return self.translate(bus, address, access);
        }
        let result = match self.translate_block(address, access) {
            Some(result) => result,
            None => self.translate_page(bus, address, access),
        };
        let translation = result.map_err(|fault| fault.into_exception(address, access))?;
        let user = self.msr & msr::PR != 0;
        let segment = self.sr[(address >> 28) as usize];
        self.tlb.insert(address, access, user, segment, translation);
        Ok(translation)
    }

    /// What the translation of blocks depends on
    pub(crate) fn blocks(&self) -> Blocks {
        Blocks {
            instructions: self.ibat,
            data: self.dbat,
            all: self.uses_high_bats(self.hid0),
        }
    }

    fn translate_block(&self, address: u32, access: Access) -> Option<Result<Translation, Fault>> {
        let bats = match access {
            Access::Fetch => &self.ibat,
            Access::Load | Access::Store => &self.dbat,
        };
        let valid = if self.msr & msr::PR != 0 { 1 } else { 2 };
        let count = if self.uses_high_bats(self.hid0) { 8 } else { 4 };
        let (offset, lower) = bats[..count].iter().find_map(|&[upper, lower]| {
            // Address bits that the block's size leaves free
            let offset = (upper & 0x1ffc) << 15 | 0x1_ffff;
            let matches = (address ^ upper) & !offset == 0;
            (upper & valid != 0 && matches).then_some((offset, lower))
        })?;
        let allowed = match lower & 3 {
            0 => false,
            2 => true,
            _ => access != Access::Store,
        };
        Some(if allowed {
            Ok(Translation {
                physical: lower & !offset | address & offset,
                attributes: lower & ATTRIBUTES,
            })
        } else {
            Err(Fault::Protection)
        })
    }

    fn translate_page<B: Bus + ?Sized>(
        &self,
        bus: &B,
        address: u32,
        access: Access,
    ) -> Result<Translation, Fault> {
        let segment = self.sr[(address >> 28) as usize];
        if segment & SR_DIRECT_STORE != 0 {
            return Err(Fault::DirectStore);
        }
        if access == Access::Fetch && segment & SR_NO_EXECUTE != 0 {
            return Err(Fault::NoExecute);
        }
        let key_bit = if self.msr & msr::PR != 0 {
            SR_USER_KEY
        } else {
            SR_SUPERVISOR_KEY
        };
        let key = segment & key_bit != 0;
        let (vsid, page) = (segment & 0x00ff_ffff, address >> 12 & 0xffff);
        // Another processor may change an entry between reading it and setting
        // its referenced and changed bits; then the search starts again.
        loop {
            let (entry, lower) = self.find_page(bus, vsid, page)?;
            if access == Access::Fetch && lower & GUARDED != 0 {
                return Err(Fault::NoExecute);
            }
            let allowed = match (key, lower & 3) {
                (true, 0) => false,
                (true, 1) | (_, 3) => access != Access::Store,
                _ => true,
            };
            if !allowed {
                return Err(Fault::Protection);
            }
            let history = match access {
                Access::Store => PTE_REFERENCED | PTE_CHANGED,
                Access::Fetch | Access::Load => PTE_REFERENCED,
            };
            if lower & history == history
                || bus.compare_exchange_u32(entry + 4, lower, lower | history)?
            {
                return Ok(Translation {
                    physical: lower & 0xffff_f000 | address & 0xfff,
                    attributes: lower & ATTRIBUTES,
                });
            }
        }
    }

    /// Address and second word of the page table entry for a virtual page.
    fn find_page<B: Bus + ?Sized>(
        &self,
        bus: &B,
        vsid: u32,
        page: u32,
    ) -> Result<(u32, u32), Fault> {
        let primary = vsid & 0x7_ffff ^ page;
        let upper = PTE_VALID | vsid << 7 | page >> 10;
        for (hash, upper) in [(primary, upper), (!primary, upper | PTE_SECONDARY)] {
            let high = (hash >> 10 & self.sdr1 & 0x1ff) << 16;
            let group = self.sdr1 & 0xffff_0000 | high | (hash & 0x3ff) << 6;
            for entry in (group..).step_by(8).take(8) {
                if bus.read_u32(entry)? == upper {
                    return Ok((entry, bus.read_u32(entry + 4)?));
                }
            }
        }
        Err(Fault::NoTranslation)
    }
}

#[cfg(test)]
mod tests {
    use super::{Access::*, *};
    use crate::{PVR_7400, PVR_7455, hid0, memory::Ram, notices::Notices};

    const TABLE: u32 = 0x1_0000;
    const VSID: u32 = 0x12_3456;
    /// Segment 3, page 0x0abcd... of it: the low half is the offset.
    const ADDRESS: u32 = 0x3abc_d678;
    const NOT_FOUND: u32 = 0x4000_0000;
    const PROTECTED: u32 = 0x0800_0000;
    const STORE: u32 = 0x0200_0000;

    fn cpu() -> Cpu {
        let mut cpu = Cpu {
            msr: msr::IR | msr::DR,
            sdr1: TABLE,
            ..Cpu::default()
        };
        cpu.sr[3] = VSID;
        cpu
    }

    fn physical(cpu: &Cpu, ram: &Ram, address: u32, access: Access) -> Result<u32, Exception> {
        // A copy starts with an empty TLB.
        Ok(cpu.clone().translate(ram, address, access)?.physical)
    }

    fn data_fault<T>(address: u32, cause: u32) -> Result<T, Exception> {
        Err(Exception::DataStorage { address, cause })
    }

    /// Memory with one entry for the page of `ADDRESS`, at physical 0x77777000.
    /// Hashes worked out by hand: VSID 0x23456 ^ page 0xabcd = 0x29f9b, so with
    /// a 64 KB table the primary group is 0x39b and the secondary 0x064.
    fn table(secondary: bool, slot: u32, bits: u32) -> (Ram, u32) {
        let ram = Ram::new(0x2_0000);
        let group = if secondary { 0x064 } else { 0x39b };
        let entry = TABLE + group * 64 + slot * 8;
        let hash_bit = if secondary { 0x40 } else { 0 };
        ram.write_u32(entry, 1 << 31 | VSID << 7 | hash_bit | 0xabcd >> 10)
            .unwrap();
        ram.write_u32(entry + 4, 0x7777_7000 | bits).unwrap();
        (ram, entry + 4)
    }

    #[test]
    fn finds_pages_in_both_groups() {
        for (secondary, slot) in [(false, 0), (false, 7), (true, 0), (true, 7)] {
            let (ram, _) = table(secondary, slot, 2);
            for access in [Fetch, Load, Store] {
                assert_eq!(physical(&cpu(), &ram, ADDRESS, access), Ok(0x7777_7678));
            }
        }
    }

    #[test]
    fn missing_page_is_reported() {
        let (ram, _) = table(false, 0, 2);
        let next = ADDRESS + 0x1000;
        assert_eq!(
            physical(&cpu(), &ram, next, Load),
            data_fault(next, NOT_FOUND)
        );
        let store = physical(&cpu(), &ram, next, Store);
        assert_eq!(store, data_fault(next, NOT_FOUND | STORE));
        let fetch = physical(&cpu(), &ram, next, Fetch);
        let cause = NOT_FOUND;
        assert_eq!(fetch, Err(Exception::InstructionStorage { cause }));
        // The entry is there, but for another address space.
        let mut other = cpu();
        other.sr[3] ^= 1 << 20;
        assert_eq!(
            physical(&other, &ram, ADDRESS, Load),
            data_fault(ADDRESS, NOT_FOUND)
        );
    }

    #[test]
    fn larger_tables_use_more_of_the_hash() {
        // Mask 1: hash bit 10 selects between two 64 KB halves. It is set in
        // the primary hash 0x29f9b.
        let ram = Ram::new(0x4_0000);
        let entry = 0x2_0000 + 0x1_0000 + 0x39b * 64;
        ram.write_u32(entry, 1 << 31 | VSID << 7 | 0xabcd >> 10)
            .unwrap();
        ram.write_u32(entry + 4, 0x5555_5000 | 2).unwrap();
        let mut cpu = cpu();
        cpu.sdr1 = 0x2_0000 | 1;
        assert_eq!(physical(&cpu, &ram, ADDRESS, Load), Ok(0x5555_5678));
    }

    /// PEM table 7-13: what each key and PP combination allows.
    #[test]
    fn page_protection() {
        let rights = [
            // key, PP, load, store
            (false, 0, true, true),
            (false, 1, true, true),
            (false, 2, true, true),
            (false, 3, true, false),
            (true, 0, false, false),
            (true, 1, true, false),
            (true, 2, true, true),
            (true, 3, true, false),
        ];
        for (key, pp, load, store) in rights {
            for user in [false, true] {
                let (ram, _) = table(false, 0, pp);
                let mut cpu = cpu();
                if user {
                    cpu.msr |= msr::PR;
                }
                // The other mode gets the opposite key.
                let own = if user { 1 << 29 } else { 1 << 30 };
                cpu.sr[3] |= if key { own } else { own ^ 0x6000_0000 };
                let expect = |allowed, cause| {
                    if allowed {
                        Ok(0x7777_7678)
                    } else {
                        data_fault(ADDRESS, cause)
                    }
                };
                let result = physical(&cpu, &ram, ADDRESS, Load);
                assert_eq!(result, expect(load, PROTECTED), "key {key}, PP {pp}");
                let result = physical(&cpu, &ram, ADDRESS, Store);
                assert_eq!(
                    result,
                    expect(store, PROTECTED | STORE),
                    "key {key}, PP {pp}"
                );
            }
        }
    }

    #[test]
    fn accesses_leave_referenced_and_changed_bits() {
        let (ram, word) = table(false, 0, 1);
        let mut cpu = cpu();
        let bits = |ram: &Ram| ram.read_u32(word).unwrap() & 0x180;
        physical(&cpu, &ram, ADDRESS, Load).unwrap();
        assert_eq!(bits(&ram), 0x100);
        // A store that is not allowed does not change the page.
        cpu.sr[3] |= 1 << 30;
        physical(&cpu, &ram, ADDRESS, Store).unwrap_err();
        assert_eq!(bits(&ram), 0x100);
        cpu.sr[3] = VSID;
        physical(&cpu, &ram, ADDRESS, Store).unwrap();
        assert_eq!(bits(&ram), 0x180);
    }

    #[test]
    fn segments_and_guarded_pages_can_forbid_execution() {
        let cause = 0x1000_0000;
        let forbidden = Err(Exception::InstructionStorage { cause });
        let (ram, _) = table(false, 0, 2);
        let mut cpu = cpu();
        cpu.sr[3] |= 1 << 28;
        assert_eq!(physical(&cpu, &ram, ADDRESS, Fetch), forbidden);
        assert_eq!(physical(&cpu, &ram, ADDRESS, Load), Ok(0x7777_7678));
        cpu.sr[3] = VSID;
        let (ram, _) = table(false, 0, 2 | GUARDED);
        assert_eq!(physical(&cpu, &ram, ADDRESS, Fetch), forbidden);
        assert_eq!(physical(&cpu, &ram, ADDRESS, Load), Ok(0x7777_7678));
        cpu.sr[3] = 1 << 31;
        assert_eq!(physical(&cpu, &ram, ADDRESS, Fetch), forbidden);
        assert_eq!(
            physical(&cpu, &ram, ADDRESS, Load),
            data_fault(ADDRESS, 0x0400_0000)
        );
    }

    #[test]
    fn blocks_come_before_pages() {
        let (ram, _) = table(false, 0, 2);
        let mut cpu = cpu();
        // 256 KB at 0x3abc0000, for supervisor mode only
        cpu.dbat[2] = [0x3abc_0000 | 1 << 2 | 2, 0x1000_0000 | 2];
        assert_eq!(physical(&cpu, &ram, ADDRESS, Load), Ok(0x1000_d678));
        assert_eq!(physical(&cpu, &ram, ADDRESS, Fetch), Ok(0x7777_7678));
        assert_eq!(physical(&cpu, &ram, 0x3abf_ffff, Store), Ok(0x1003_ffff));
        let beyond = 0x3ac0_0000;
        assert_eq!(
            physical(&cpu, &ram, beyond, Load),
            data_fault(beyond, NOT_FOUND)
        );
        cpu.msr |= msr::PR;
        assert_eq!(physical(&cpu, &ram, ADDRESS, Load), Ok(0x7777_7678));
        cpu.dbat[2][0] |= 1;
        assert_eq!(physical(&cpu, &ram, ADDRESS, Load), Ok(0x1000_d678));
    }

    #[test]
    fn block_protection_and_size() {
        let ram = Ram::new(0x2_0000);
        let mut cpu = cpu();
        // 256 MB, the largest block
        cpu.dbat[0] = [0xf000_1ffe, 0x8000_0000];
        for (pp, load, store) in [
            (0, false, false),
            (1, true, false),
            (2, true, true),
            (3, true, false),
        ] {
            cpu.dbat[0][1] = 0x8000_0000 | pp;
            let address = 0xfedc_ba98;
            assert_eq!(physical(&cpu, &ram, address, Load).is_ok(), load, "PP {pp}");
            assert_eq!(
                physical(&cpu, &ram, address, Store).is_ok(),
                store,
                "PP {pp}"
            );
        }
        assert_eq!(physical(&cpu, &ram, 0xfedc_ba98, Load), Ok(0x8edc_ba98));
        // Registers 4-7 count only if HID0 says so.
        cpu.dbat[7] = [0x5000_0002, 0x6000_0002];
        assert!(physical(&cpu, &ram, 0x5000_0000, Load).is_err());
        cpu.hid0 = hid0::HIGH_BAT_EN;
        assert_eq!(physical(&cpu, &ram, 0x5000_0000, Load), Ok(0x6000_0000));
    }

    #[test]
    fn real_mode_does_not_translate() {
        let ram = Ram::new(8);
        let mut cpu = cpu();
        cpu.msr = msr::IR;
        assert_eq!(physical(&cpu, &ram, ADDRESS, Load), Ok(ADDRESS));
        cpu.msr = msr::DR;
        assert_eq!(physical(&cpu, &ram, ADDRESS, Fetch), Ok(ADDRESS));
    }

    /// What the processor's own TLB leads to, and a copy without entries
    fn both(cpu: &Cpu, ram: &Ram, access: Access) -> [Result<u32, Exception>; 2] {
        let used = cpu.translate(ram, ADDRESS, access);
        [
            used.map(|translation| translation.physical),
            physical(cpu, ram, ADDRESS, access),
        ]
    }

    fn execute(cpu: &mut Cpu, ram: &Ram, instruction: u32) {
        cpu.execute(crate::instruction::Instruction(instruction), ram)
            .unwrap();
    }

    fn move_to_spr(number: u32) -> u32 {
        31 << 26 | 3 << 21 | (number & 31) << 16 | (number >> 5) << 11 | 467 << 1
    }

    #[test]
    fn tlb_keeps_pages_until_tlbie() {
        const TLBIE_R4: u32 = 0x7c00_0264 | 4 << 11;
        let (old, new) = (Ok(0x7777_7678), Ok(0x5555_5678));
        for access in [Fetch, Load, Store] {
            let (ram, word) = table(false, 0, 2);
            let mut cpu = cpu();
            assert_eq!(both(&cpu, &ram, access), [old, old]);
            ram.write_u32(word, 0x5555_5002).unwrap();
            assert_eq!(both(&cpu, &ram, access), [old, new]);
            // Another class
            cpu.gpr[4] = ADDRESS ^ 0x2_0000;
            execute(&mut cpu, &ram, TLBIE_R4);
            assert_eq!(both(&cpu, &ram, access), [old, new]);
            // The same class; the upper bits do not count.
            cpu.gpr[4] = ADDRESS & 0x3_f000;
            execute(&mut cpu, &ram, TLBIE_R4);
            assert_eq!(both(&cpu, &ram, access), [new, new]);

            // The same class from another processor
            ram.write_u32(word, 0x7777_7002).unwrap();
            let mut notices = Notices::default();
            notices.add_translation(ADDRESS ^ 0x2_0000);
            cpu.obey(&notices);
            assert_eq!(both(&cpu, &ram, access), [new, old]);
            notices.add_translation(ADDRESS & 0x3_f000);
            cpu.obey(&notices);
            assert_eq!(both(&cpu, &ram, access), [old, old]);
        }
    }

    #[test]
    fn tlb_does_not_mix_pages_segments_or_modes() {
        let (ram, _) = table(false, 0, 2);
        let mut cpu = cpu();
        cpu.sr[3] |= SR_USER_KEY;
        let load = |cpu: &Cpu, address| cpu.translate(&ram, address, Load);
        load(&cpu, ADDRESS).unwrap();
        // Pages that share the entry
        for address in [ADDRESS ^ 1 << 20, ADDRESS ^ 1 << 28] {
            assert_eq!(load(&cpu, address), data_fault(address, NOT_FOUND));
        }
        // Same page, another offset
        assert_eq!(load(&cpu, 0x3abc_d004).unwrap().physical, 0x7777_7004);
        // mtsr 3, 3 to another address space and back, without tlbie
        for (segment, found) in [(VSID ^ 1 << 20, false), (VSID, true)] {
            cpu.gpr[3] = segment;
            execute(&mut cpu, &ram, 0x7c00_01a4 | 3 << 21 | 3 << 16);
            assert_eq!(load(&cpu, ADDRESS).is_ok(), found);
        }
        // Page protection 0: supervisor mode only, with this key
        let (ram, _) = table(false, 0, 0);
        cpu.sr[3] = VSID | SR_USER_KEY;
        cpu.clear_translations();
        cpu.translate(&ram, ADDRESS, Load).unwrap();
        cpu.msr |= msr::PR;
        let refused = cpu.translate(&ram, ADDRESS, Load);
        assert_eq!(refused, data_fault(ADDRESS, PROTECTED));
    }

    #[test]
    fn tlb_entries_of_loads_do_not_allow_stores() {
        let (ram, word) = table(false, 0, 2);
        let cpu = cpu();
        cpu.translate(&ram, ADDRESS, Load).unwrap();
        cpu.translate(&ram, ADDRESS, Fetch).unwrap();
        assert_eq!(ram.read_u32(word).unwrap() & 0x180, 0x100);
        cpu.translate(&ram, ADDRESS, Store).unwrap();
        assert_eq!(ram.read_u32(word).unwrap() & 0x180, 0x180);
        // The attributes stay with the page.
        let (ram, _) = table(false, 0, CACHE_INHIBITED | 2);
        cpu.clear_translations();
        for _ in 0..2 {
            let translation = cpu.translate(&ram, ADDRESS, Store).unwrap();
            assert!(!translation.is_write_back());
        }
    }

    /// Entries stay if BATs have the same values again when the next address is
    /// translated. The page table changes meanwhile, which only shows without
    /// the TLB.
    #[test]
    fn tlb_survives_blocks_that_come_back() {
        let (old, new) = (Ok(0x7777_7678), Ok(0x5555_5678));
        for (access, first) in [(Fetch, 528), (Load, 536), (Store, 536)] {
            for (upper, looks, expected) in [
                (0, false, old),
                (0x3abc_0006, false, old),
                // The block was in use, so the TLB changed.
                (0x3abc_0006, true, new),
                // Another block that does not matter here
                (0x5000_0002, true, new),
            ] {
                let (ram, word) = table(false, 0, 2);
                let mut cpu = cpu();
                assert_eq!(both(&cpu, &ram, access), [old, old]);
                ram.write_u32(word, 0x5555_5002).unwrap();
                for value in [upper, 0] {
                    cpu.gpr[3] = value;
                    execute(&mut cpu, &ram, move_to_spr(first));
                    if looks {
                        _ = cpu.translate(&ram, ADDRESS, access);
                    }
                }
                let result = cpu.translate(&ram, ADDRESS, access);
                let physical = result.map(|translation| translation.physical);
                assert_eq!(physical, expected, "{access:?} {upper:x} {looks}");
            }
        }
    }

    /// Changes to BATs, SDR1 and HID0 count from the next access on.
    #[test]
    fn registers_empty_the_tlb() {
        let (ram, _) = table(false, 0, 2);
        let page = Ok(0x7777_7678);
        let block = Ok(0x1000_d678);
        let mut cpu = cpu();
        for (access, first) in [(Fetch, 528), (Load, 536)] {
            assert_eq!(both(&cpu, &ram, access), [page, page]);
            // Lower half, then the upper half, which makes the block valid
            for (value, number, expected) in [
                (0x1000_0002, first + 1, page),
                (0x3abc_0006, first, block),
                (0, first, page),
            ] {
                cpu.gpr[3] = value;
                execute(&mut cpu, &ram, move_to_spr(number));
                assert_eq!(both(&cpu, &ram, access), [expected, expected]);
            }
        }
        // A fifth block, which HID0 switches on
        cpu.dbat[4] = [0x3abc_0006, 0x1000_0002];
        for (pvr, hid0, expected) in [
            (PVR_7455, hid0::HIGH_BAT_EN, block),
            (PVR_7455, 0, page),
            // A 7400 has no such block; the bit means DOZE.
            (PVR_7400, hid0::HIGH_BAT_EN, page),
        ] {
            (cpu.pvr, cpu.gpr[3]) = (pvr, hid0);
            execute(&mut cpu, &ram, move_to_spr(1008));
            assert_eq!(both(&cpu, &ram, Load), [expected, expected]);
        }
        cpu.gpr[3] = 0;
        execute(&mut cpu, &ram, move_to_spr(25));
        let missing = data_fault(ADDRESS, NOT_FOUND);
        assert_eq!(both(&cpu, &ram, Load), [missing, missing]);
    }
}
